//! Scene file format (rkyv) and image decoding helpers.

#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;

use eframe::egui::{self, ColorImage, TextureHandle, TextureOptions};
use image::{DynamicImage, ImageDecoder, ImageReader, imageops::FilterType, metadata::Orientation};
use rkyv::{Archive, Deserialize, Serialize, rancor::Error, util::AlignedVec};

const MAGIC: &[u8; 8] = b"RBOARD01";

#[derive(Archive, Serialize, Deserialize, Clone)]
pub struct SceneFile {
    pub camera_pan: [f32; 2],
    pub camera_zoom: f32,
    /// Back-to-front order.
    pub items: Vec<ItemData>,
}

#[derive(Archive, Serialize, Deserialize, Clone)]
pub struct ItemData {
    pub name: String,
    /// The original, still-encoded file (PNG, JPEG, WebP, ...). Nothing is re-encoded.
    pub bytes: Vec<u8>,
    pub center: [f32; 2],
    pub size: [f32; 2],
    pub rotation: f32,
}

pub fn scene_to_bytes(scene: &SceneFile) -> Result<Vec<u8>, String> {
    let payload = rkyv::to_bytes::<Error>(scene).map_err(|e| e.to_string())?;
    let mut out = Vec::with_capacity(MAGIC.len() + payload.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&payload);
    Ok(out)
}

pub fn scene_from_bytes(data: &[u8]) -> Result<SceneFile, String> {
    if data.len() < MAGIC.len() || &data[..MAGIC.len()] != MAGIC {
        return Err("not a Reference Board scene file".into());
    }
    // rkyv needs aligned input; a plain slice doesn't guarantee that.
    let mut aligned = AlignedVec::<16>::with_capacity(data.len() - MAGIC.len());
    aligned.extend_from_slice(&data[MAGIC.len()..]);
    rkyv::from_bytes::<SceneFile, Error>(&aligned).map_err(|e| e.to_string())
}

/// Write to a temp file first so a crash never leaves a half-written scene.
#[cfg(not(target_arch = "wasm32"))]
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("rboard.tmp");
    std::fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

/// Decode any format the `image` crate supports, honouring EXIF orientation.
pub fn decode(bytes: &[u8]) -> Result<DynamicImage, String> {
    let reader = ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    let mut decoder = reader.into_decoder().map_err(|e| e.to_string())?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut img = DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?;
    img.apply_orientation(orientation);
    Ok(img)
}

/// Decode and upload as a GPU texture. Returns the texture and the *original* pixel size.
pub fn make_texture(
    ctx: &egui::Context,
    name: &str,
    bytes: &[u8],
    max_side: u32,
) -> Result<(TextureHandle, [u32; 2]), String> {
    let mut rgba = decode(bytes)?.into_rgba8();
    let orig = [rgba.width(), rgba.height()];
    let longest = orig[0].max(orig[1]);
    if longest > max_side {
        let k = max_side as f32 / longest as f32;
        let nw = ((orig[0] as f32 * k).round() as u32).max(1);
        let nh = ((orig[1] as f32 * k).round() as u32).max(1);
        rgba = image::imageops::resize(&rgba, nw, nh, FilterType::Lanczos3);
    }
    let size = [rgba.width() as usize, rgba.height() as usize];
    let color = ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
    Ok((ctx.load_texture(name, color, TextureOptions::LINEAR), orig))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scene_roundtrip() {
        let scene = SceneFile {
            camera_pan: [12.0, -3.5],
            camera_zoom: 1.75,
            items: vec![ItemData {
                name: "a.png".into(),
                bytes: vec![1, 2, 3, 4, 5],
                center: [1.0, 2.0],
                size: [30.0, 40.0],
                rotation: 0.5,
            }],
        };
        let bytes = scene_to_bytes(&scene).unwrap();
        let back = scene_from_bytes(&bytes).unwrap();
        assert_eq!(back.camera_zoom, 1.75);
        assert_eq!(back.items[0].bytes, vec![1, 2, 3, 4, 5]);
        assert_eq!(back.items[0].rotation, 0.5);
    }

    #[test]
    fn rejects_garbage() {
        assert!(scene_from_bytes(b"definitely not a scene").is_err());
    }
}
