//! Scene -> single texture ("atlas") export. The scene's AABB becomes the atlas bounds.

use std::io::Cursor;
use std::sync::Arc;

use image::{ImageFormat, RgbaImage, imageops::FilterType};
use serde::Serialize;

use crate::scene::decode;

pub struct ExportItem {
    pub name: String,
    pub bytes: Arc<[u8]>,
    pub center: [f32; 2],
    pub size: [f32; 2],
    pub rotation: f32,
}

#[derive(Serialize)]
struct AtlasMeta {
    width: u32,
    height: u32,
    /// Pixels per world unit.
    scale: f32,
    /// World position of the atlas' top-left pixel.
    world_origin: [f32; 2],
    items: Vec<AtlasItem>,
}

#[derive(Serialize)]
struct AtlasItem {
    name: String,
    /// Axis-aligned bounds of the (possibly rotated) item, in atlas pixels.
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    center: [f32; 2],
    size: [f32; 2],
    rotation_deg: f32,
}

fn rot(v: [f32; 2], a: f32) -> [f32; 2] {
    let (s, c) = a.sin_cos();
    [v[0] * c - v[1] * s, v[0] * s + v[1] * c]
}

fn corners(it: &ExportItem) -> [[f32; 2]; 4] {
    let (hx, hy) = (it.size[0] / 2.0, it.size[1] / 2.0);
    [[-hx, -hy], [hx, -hy], [hx, hy], [-hx, hy]].map(|c| {
        let r = rot(c, it.rotation);
        [it.center[0] + r[0], it.center[1] + r[1]]
    })
}

/// Premultiplied bilinear sample. Returns [r*a, g*a, b*a (0..255), a (0..1)].
fn sample(img: &RgbaImage, u: f32, v: f32) -> [f32; 4] {
    let (w, h) = img.dimensions();
    let u = u.clamp(0.0, (w - 1) as f32);
    let v = v.clamp(0.0, (h - 1) as f32);
    let (x0, y0) = (u.floor() as u32, v.floor() as u32);
    let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
    let (fx, fy) = (u - x0 as f32, v - y0 as f32);
    let mut out = [0.0f32; 4];
    for (x, y, wgt) in [
        (x0, y0, (1.0 - fx) * (1.0 - fy)),
        (x1, y0, fx * (1.0 - fy)),
        (x0, y1, (1.0 - fx) * fy),
        (x1, y1, fx * fy),
    ] {
        let p = img.get_pixel(x, y).0;
        let a = p[3] as f32 / 255.0;
        out[0] += p[0] as f32 * a * wgt;
        out[1] += p[1] as f32 * a * wgt;
        out[2] += p[2] as f32 * a * wgt;
        out[3] += a * wgt;
    }
    out
}

pub struct AtlasOutput {
    /// Encoded image (PNG or WebP).
    pub image: Vec<u8>,
    /// Per-item rectangles inside the atlas.
    pub json: String,
    pub width: u32,
    pub height: u32,
}

pub fn export_atlas(
    items: Vec<ExportItem>,
    format: ImageFormat,
    scale: f32,
    max_side: u32,
) -> Result<AtlasOutput, String> {
    if items.is_empty() {
        return Err("nothing to export".into());
    }

    // AABB of the whole scene.
    let (mut min, mut max) = ([f32::MAX; 2], [f32::MIN; 2]);
    for it in &items {
        for c in corners(it) {
            for k in 0..2 {
                min[k] = min[k].min(c[k]);
                max[k] = max[k].max(c[k]);
            }
        }
    }
    let (ww, wh) = (max[0] - min[0], max[1] - min[1]);
    let mut scale = scale.max(0.001);
    let longest = ww.max(wh) * scale;
    if longest > max_side as f32 {
        scale *= max_side as f32 / longest;
    }
    // small epsilon so float noise on rotated items doesn't add a stray pixel row
    let pw = (((ww * scale) - 1e-3).ceil() as u32).max(1);
    let ph = (((wh * scale) - 1e-3).ceil() as u32).max(1);
    let mut canvas = RgbaImage::new(pw, ph); // transparent

    let mut meta_items = Vec::new();

    for it in &items {
        let mut src = decode(&it.bytes)?.into_rgba8();

        // Pre-shrink so heavy downscales don't alias.
        let tw = ((it.size[0] * scale).round() as u32).max(1);
        let th = ((it.size[1] * scale).round() as u32).max(1);
        if tw < src.width() && th < src.height() {
            src = image::imageops::resize(&src, tw, th, FilterType::Lanczos3);
        }
        let (sw, sh) = (src.width() as f32, src.height() as f32);

        // Pixel-space bounds of this item.
        let (mut bmin, mut bmax) = ([f32::MAX; 2], [f32::MIN; 2]);
        for c in corners(it) {
            for k in 0..2 {
                let p = (c[k] - min[k]) * scale;
                bmin[k] = bmin[k].min(p);
                bmax[k] = bmax[k].max(p);
            }
        }
        meta_items.push(AtlasItem {
            name: it.name.clone(),
            x: bmin[0],
            y: bmin[1],
            w: bmax[0] - bmin[0],
            h: bmax[1] - bmin[1],
            center: [(it.center[0] - min[0]) * scale, (it.center[1] - min[1]) * scale],
            size: [it.size[0] * scale, it.size[1] * scale],
            rotation_deg: it.rotation.to_degrees(),
        });

        let x0 = bmin[0].floor().max(0.0) as u32;
        let y0 = bmin[1].floor().max(0.0) as u32;
        let x1 = (bmax[0].ceil() as u32).min(pw - 1);
        let y1 = (bmax[1].ceil() as u32).min(ph - 1);
        let (s, c) = it.rotation.sin_cos();
        let (hw, hh) = (it.size[0] / 2.0, it.size[1] / 2.0);

        for y in y0..=y1 {
            for x in x0..=x1 {
                let wx = min[0] + (x as f32 + 0.5) / scale - it.center[0];
                let wy = min[1] + (y as f32 + 0.5) / scale - it.center[1];
                // inverse rotation into item-local space
                let lx = wx * c + wy * s;
                let ly = -wx * s + wy * c;
                if lx.abs() > hw || ly.abs() > hh {
                    continue;
                }
                let u = (lx + hw) / it.size[0] * sw - 0.5;
                let v = (ly + hh) / it.size[1] * sh - 0.5;
                let [pr, pg, pb, sa] = sample(&src, u, v);
                if sa <= 0.0 {
                    continue;
                }
                // "over" operator, premultiplied.
                let d = canvas.get_pixel_mut(x, y);
                let da = d.0[3] as f32 / 255.0;
                let out_a = sa + da * (1.0 - sa);
                let blend = |s_p: f32, d_c: u8| {
                    let d_p = d_c as f32 * da;
                    ((s_p + d_p * (1.0 - sa)) / out_a).round().clamp(0.0, 255.0) as u8
                };
                d.0 = [
                    blend(pr, d.0[0]),
                    blend(pg, d.0[1]),
                    blend(pb, d.0[2]),
                    (out_a * 255.0).round().clamp(0.0, 255.0) as u8,
                ];
            }
        }
    }

    let mut image = Vec::new();
    canvas
        .write_to(&mut Cursor::new(&mut image), format)
        .map_err(|e| e.to_string())?;

    let meta = AtlasMeta {
        width: pw,
        height: ph,
        scale,
        world_origin: min,
        items: meta_items,
    };
    let json = serde_json::to_string_pretty(&meta).map_err(|e| e.to_string())?;
    Ok(AtlasOutput { image, json, width: pw, height: ph })
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    fn png(w: u32, h: u32, color: [u8; 4]) -> Arc<[u8]> {
        let img = RgbaImage::from_pixel(w, h, Rgba(color));
        let mut buf = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png).unwrap();
        buf.into()
    }

    fn render(items: Vec<ExportItem>, scale: f32, max_side: u32) -> RgbaImage {
        let out = export_atlas(items, ImageFormat::Png, scale, max_side).unwrap();
        assert!(out.json.contains("\"items\""));
        image::load_from_memory(&out.image).unwrap().into_rgba8()
    }

    fn item(bytes: Arc<[u8]>, center: [f32; 2], size: [f32; 2], rotation: f32) -> ExportItem {
        ExportItem { name: "t".into(), bytes, center, size, rotation }
    }

    #[test]
    fn atlas_is_scene_aabb() {
        let red = png(8, 8, [255, 0, 0, 255]);
        let blue = png(8, 8, [0, 0, 255, 255]);
        let items = vec![
            item(red, [0.0, 0.0], [100.0, 50.0], 0.0),
            item(blue, [200.0, 0.0], [100.0, 100.0], 0.0),
        ];
        let out = render(items, 1.0, 8192);
        assert_eq!(out.dimensions(), (300, 100));
        assert_eq!(out.get_pixel(50, 50).0, [255, 0, 0, 255]);
        assert_eq!(out.get_pixel(50, 5).0[3], 0); // empty corner stays transparent
        assert_eq!(out.get_pixel(250, 50).0, [0, 0, 255, 255]);
    }

    #[test]
    fn rotated_item_swaps_bounds() {
        let green = png(4, 4, [0, 255, 0, 255]);
        let items = vec![item(green, [10.0, 10.0], [100.0, 50.0], std::f32::consts::FRAC_PI_2)];
        let out = render(items, 1.0, 8192);
        assert_eq!(out.dimensions(), (50, 100));
        assert_eq!(out.get_pixel(25, 50).0, [0, 255, 0, 255]);
    }

    #[test]
    fn scale_is_clamped_to_max_side() {
        let c = png(4, 4, [1, 2, 3, 255]);
        let items = vec![item(c, [0.0, 0.0], [1000.0, 500.0], 0.0)];
        let out = render(items, 1.0, 256);
        assert_eq!(out.dimensions(), (256, 128));
    }
}
