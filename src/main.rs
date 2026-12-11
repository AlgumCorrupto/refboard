// No console window on Windows release builds.
#![cfg_attr(all(not(debug_assertions), target_os = "windows"), windows_subsystem = "windows")]

mod config;
mod export;
mod platform;
mod scene;

use std::path::PathBuf;
use std::sync::{Arc, mpsc};

use eframe::egui::{
    self, Align, Align2, Color32, Context, CursorIcon, FontId, Key, KeyboardShortcut, Modifiers,
    PointerButton, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, TextureHandle, Vec2, pos2, vec2,
};

use config::Config;
use image::ImageFormat;
use export::ExportItem;
use scene::{ItemData, SceneFile};

const HANDLE_HALF: f32 = 4.5; // drawn half-size of resize handles, screen px
const HANDLE_HIT: f32 = 10.0; // grab radius, screen px
const ROTATE_OFFSET: f32 = 30.0; // rotation handle distance above the top edge, screen px
const MIN_ITEM_SIZE: f32 = 4.0; // world units
const MIN_ZOOM: f32 = 0.02;
const MAX_ZOOM: f32 = 64.0;

// ───────────────────────────── math helpers ─────────────────────────────

fn rotate(v: Vec2, a: f32) -> Vec2 {
    let (s, c) = a.sin_cos();
    vec2(v.x * c - v.y * s, v.x * s + v.y * c)
}

/// Angle such that the "up" vector (0,-1) rotated by it points along `v`.
fn angle_of(v: Vec2) -> f32 {
    v.x.atan2(-v.y)
}

fn to_pos(v: Vec2) -> Pos2 {
    pos2(v.x, v.y)
}

// ───────────────────────────── data model ─────────────────────────────

#[derive(Clone)]
struct Item {
    id: u64,
    name: String,
    /// Original encoded file; this is what gets saved and exported.
    bytes: Arc<[u8]>,
    texture: TextureHandle,
    center: Vec2,
    size: Vec2,
    rotation: f32,
}

impl Item {
    fn to_world(&self, local: Vec2) -> Vec2 {
        self.center + rotate(local, self.rotation)
    }

    fn to_local(&self, world: Vec2) -> Vec2 {
        rotate(world - self.center, -self.rotation)
    }

    fn corners(&self) -> [Vec2; 4] {
        let h = self.size / 2.0;
        [vec2(-h.x, -h.y), vec2(h.x, -h.y), vec2(h.x, h.y), vec2(-h.x, h.y)]
            .map(|c| self.to_world(c))
    }

    fn aabb(&self) -> Rect {
        let cs = self.corners();
        let mut r = Rect::from_min_max(to_pos(cs[0]), to_pos(cs[0]));
        for c in &cs[1..] {
            r.extend_with(to_pos(*c));
        }
        r
    }

    fn contains(&self, world: Vec2) -> bool {
        let l = self.to_local(world);
        l.x.abs() <= self.size.x / 2.0 && l.y.abs() <= self.size.y / 2.0
    }

    fn to_export(&self) -> ExportItem {
        ExportItem {
            name: self.name.clone(),
            bytes: self.bytes.clone(),
            center: [self.center.x, self.center.y],
            size: [self.size.x, self.size.y],
            rotation: self.rotation,
        }
    }
}

#[derive(Clone, Copy)]
struct Camera {
    /// Screen-space offset of the world origin from the canvas centre.
    pan: Vec2,
    zoom: f32,
}

impl Camera {
    fn w2s(&self, rect: Rect, w: Vec2) -> Pos2 {
        rect.center() + self.pan + w * self.zoom
    }

    fn s2w(&self, rect: Rect, s: Pos2) -> Vec2 {
        (s - rect.center() - self.pan) / self.zoom
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Grab {
    Body,
    /// (-1|0|1, -1|0|1): which side(s) the handle sits on.
    Resize(i8, i8),
    Rotate,
}

#[derive(Clone, Copy)]
enum Drag {
    None,
    Move { id: u64, grab_world: Vec2, start_center: Vec2 },
    Resize { id: u64, hx: i8, hy: i8, anchor: Vec2, start_size: Vec2 },
    Rotate { id: u64, start_rot: f32, start_angle: f32 },
}

const HANDLES: [(i8, i8); 8] = [
    (-1, -1),
    (0, -1),
    (1, -1),
    (1, 0),
    (1, 1),
    (0, 1),
    (-1, 1),
    (-1, 0),
];

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
enum Action {
    Undo,
    Redo,
    Open,
    OpenPath(PathBuf),
    ClearRecent,
    Save,
    SaveAs,
    Import,
    Export,
    DeleteSelected,
    Duplicate,
    ZoomFit,
    ResetView,
    Quit,
}

/// Results coming back from background tasks (file dialogs, drops, export).
enum Msg {
    Files { files: Vec<(String, Vec<u8>)>, at: Vec2 },
    Scene { name: String, path: Option<PathBuf>, bytes: Vec<u8> },
    Saved { name: String, path: Option<PathBuf> },
    Status(String, bool),
    ExportDone(Result<String, String>),
    ExportCancelled,
}

/// Native: the file's path. Web: browsers don't expose one.
fn handle_path(h: &rfd::FileHandle) -> Option<PathBuf> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        Some(h.path().to_path_buf())
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = h;
        None
    }
}

struct Status {
    text: String,
    error: bool,
}

struct App {
    config: Config,
    items: Vec<Item>,
    selected: Option<u64>,
    cam: Camera,
    drag: Drag,
    drag_changed: bool,
    guide_x: Option<f32>,
    guide_y: Option<f32>,
    scene_path: Option<PathBuf>,
    dirty: bool,
    next_id: u64,
    status: Option<Status>,
    last_pointer: Option<Pos2>,
    canvas_rect: Rect,
    tx: mpsc::Sender<Msg>,
    rx: mpsc::Receiver<Msg>,
    exporting: bool,
    scene_name: Option<String>,
    last_title: String,
    undo_stack: Vec<Vec<Item>>,
    redo_stack: Vec<Vec<Item>>,
    /// Snapshot taken when a drag begins; committed to the undo stack only if the drag changed something.
    pending_undo: Option<Vec<Item>>,
    /// Bumped whenever a different document is loaded (history is discarded).
    doc_gen: u32,
}

// ───────────────────────────── app logic ─────────────────────────────

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let (tx, rx) = mpsc::channel();
        let mut app = Self {
            config: Config::load(),
            items: Vec::new(),
            selected: None,
            cam: Camera { pan: Vec2::ZERO, zoom: 1.0 },
            drag: Drag::None,
            drag_changed: false,
            guide_x: None,
            guide_y: None,
            scene_path: None,
            dirty: false,
            next_id: 1,
            status: None,
            last_pointer: None,
            canvas_rect: Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0)),
            tx,
            rx,
            exporting: false,
            scene_name: None,
            last_title: String::new(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            pending_undo: None,
            doc_gen: 0,
        };
        // `refboard some.rboard` or `refboard image.png ...`
        #[cfg(not(target_arch = "wasm32"))]
        for arg in std::env::args().skip(1) {
            let p = PathBuf::from(arg);
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            match std::fs::read(&p) {
                Ok(bytes) if p.extension().is_some_and(|e| e == "rboard") => {
                    app.load_scene(&cc.egui_ctx, name, Some(p), &bytes)
                }
                Ok(bytes) => app.import_files(&cc.egui_ctx, vec![(name, bytes)], Vec2::ZERO),
                Err(e) => app.set_status(format!("Couldn't read {name}: {e}"), true),
            }
        }
        app
    }

    fn set_status(&mut self, text: impl Into<String>, error: bool) {
        self.status = Some(Status { text: text.into(), error });
    }

    fn index_of(&self, id: u64) -> Option<usize> {
        self.items.iter().position(|i| i.id == id)
    }

    fn selected_index(&self) -> Option<usize> {
        self.selected.and_then(|id| self.index_of(id))
    }

    // ── import / load / save ──

    fn build_item(
        &mut self,
        ctx: &Context,
        name: String,
        bytes: Arc<[u8]>,
        center: Vec2,
        size: Option<Vec2>,
        rotation: f32,
    ) -> Result<Item, String> {
        let id = self.next_id;
        self.next_id += 1;
        let (texture, px) =
            scene::make_texture(ctx, &format!("item-{id}"), &bytes, self.config.max_texture_side)?;
        let size = size.unwrap_or_else(|| {
            let s = vec2(px[0] as f32, px[1] as f32);
            let k = (self.config.import_max_side / s.x.max(s.y)).min(1.0);
            s * k
        });
        Ok(Item { id, name, bytes, texture, center, size, rotation })
    }

    fn import_bytes(&mut self, ctx: &Context, name: String, bytes: Arc<[u8]>, at: Vec2) {
        match self.build_item(ctx, name.clone(), bytes, at, None, 0.0) {
            Ok(item) => {
                self.selected = Some(item.id);
                self.items.push(item);
                self.dirty = true;
            }
            Err(e) => self.set_status(format!("Couldn't import {name}: {e}"), true),
        }
    }

    fn import_files(&mut self, ctx: &Context, files: Vec<(String, Vec<u8>)>, at: Vec2) {
        for (n, (name, bytes)) in files.into_iter().enumerate() {
            let at = at + vec2(28.0, 28.0) * n as f32 / self.cam.zoom;
            self.import_bytes(ctx, name, bytes.into(), at);
        }
    }

    fn load_scene(&mut self, ctx: &Context, name: String, path: Option<PathBuf>, bytes: &[u8]) {
        let scene = match scene::scene_from_bytes(bytes) {
            Ok(s) => s,
            Err(e) => {
                self.set_status(format!("Couldn't open {name}: {e}"), true);
                return;
            }
        };
        self.items.clear();
        self.selected = None;
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.pending_undo = None;
        self.doc_gen += 1;
        let mut skipped = 0;
        for d in scene.items {
            let center = vec2(d.center[0], d.center[1]);
            let size = vec2(d.size[0], d.size[1]);
            match self.build_item(ctx, d.name, d.bytes.into(), center, Some(size), d.rotation) {
                Ok(item) => self.items.push(item),
                Err(_) => skipped += 1,
            }
        }
        self.cam = Camera {
            pan: vec2(scene.camera_pan[0], scene.camera_pan[1]),
            zoom: scene.camera_zoom.clamp(MIN_ZOOM, MAX_ZOOM),
        };
        if let Some(p) = &path {
            self.config.push_recent(p.clone());
        }
        self.scene_path = path;
        self.scene_name = Some(name.clone());
        self.dirty = false;
        if skipped > 0 {
            self.set_status(format!("Opened with {skipped} undecodable image(s) skipped"), true);
        } else {
            self.set_status(format!("Opened {name}"), false);
        }
    }

    fn open_dialog(&self, ctx: &Context) {
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        platform::spawn(async move {
            let Some(h) = rfd::AsyncFileDialog::new()
                .add_filter("Reference board", &["rboard"])
                .pick_file()
                .await
            else {
                return;
            };
            let bytes = h.read().await;
            let _ = tx.send(Msg::Scene { name: h.file_name(), path: handle_path(&h), bytes });
            ctx.request_repaint();
        });
    }

    fn import_dialog(&self, ctx: &Context) {
        let rect = self.canvas_rect;
        let at = self.cam.s2w(rect, rect.center());
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        platform::spawn(async move {
            let Some(handles) = rfd::AsyncFileDialog::new()
                .add_filter(
                    "Images",
                    &[
                        "png", "jpg", "jpeg", "webp", "gif", "bmp", "tif", "tiff", "tga", "qoi",
                        "ico", "hdr", "exr", "pnm", "dds",
                    ],
                )
                .pick_files()
                .await
            else {
                return;
            };
            let mut files = Vec::new();
            for h in handles {
                files.push((h.file_name(), h.read().await));
            }
            let _ = tx.send(Msg::Files { files, at });
            ctx.request_repaint();
        });
    }

    fn scene_bytes(&self) -> Result<Vec<u8>, String> {
        let scene = SceneFile {
            camera_pan: [self.cam.pan.x, self.cam.pan.y],
            camera_zoom: self.cam.zoom,
            items: self
                .items
                .iter()
                .map(|i| ItemData {
                    name: i.name.clone(),
                    bytes: i.bytes.to_vec(),
                    center: [i.center.x, i.center.y],
                    size: [i.size.x, i.size.y],
                    rotation: i.rotation,
                })
                .collect(),
        };
        scene::scene_to_bytes(&scene)
    }

    /// Ctrl+S. Native: overwrite the current file. Web (or no file yet): "Save As".
    fn save(&mut self, ctx: &Context) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(path) = self.scene_path.clone() {
            let result = self.scene_bytes().and_then(|b| scene::write_atomic(&path, &b));
            match result {
                Ok(()) => {
                    self.dirty = false;
                    self.set_status(format!("Saved {}", path.display()), false);
                    self.config.push_recent(path);
                }
                Err(e) => self.set_status(format!("Couldn't save: {e}"), true),
            }
            return;
        }
        self.save_as(ctx);
    }

    /// Native: a save dialog. Web: the browser downloads `board.rboard`.
    fn save_as(&mut self, ctx: &Context) {
        let bytes = match self.scene_bytes() {
            Ok(b) => b,
            Err(e) => {
                self.set_status(format!("Couldn't save: {e}"), true);
                return;
            }
        };
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        platform::spawn(async move {
            let Some(h) = rfd::AsyncFileDialog::new()
                .add_filter("Reference board", &["rboard"])
                .set_file_name("board.rboard")
                .save_file()
                .await
            else {
                return;
            };
            let msg = match h.write(&bytes).await {
                Ok(()) => Msg::Saved { name: h.file_name(), path: handle_path(&h) },
                Err(e) => Msg::Status(format!("Couldn't save: {e}"), true),
            };
            let _ = tx.send(msg);
            ctx.request_repaint();
        });
    }

    fn export_atlas(&mut self, ctx: &Context) {
        if self.items.is_empty() {
            self.set_status("Nothing to export", true);
            return;
        }
        if self.exporting {
            self.set_status("An export is already running", true);
            return;
        }
        self.exporting = true;
        self.set_status("Exporting atlas…", false);
        let items: Vec<ExportItem> = self.items.iter().map(Item::to_export).collect();
        let (scale, max_side) = (self.config.atlas_scale, self.config.atlas_max_side);
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        platform::spawn(async move {
            let msg = export_task(items, scale, max_side).await;
            let _ = tx.send(msg);
            ctx.request_repaint();
        });
    }

    fn poll_inbox(&mut self, ctx: &Context) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Files { files, at } => {
                    let (before, gen_before) = (self.items.clone(), self.doc_gen);
                    self.import_files(ctx, files, at);
                    self.commit_if_changed(before, gen_before);
                }
                Msg::Scene { name, path, bytes } => self.load_scene(ctx, name, path, &bytes),
                Msg::Saved { name, path } => {
                    if let Some(p) = path {
                        self.config.push_recent(p.clone());
                        self.scene_path = Some(p);
                    }
                    self.scene_name = Some(name.clone());
                    self.dirty = false;
                    self.set_status(format!("Saved {name}"), false);
                }
                Msg::Status(text, error) => self.set_status(text, error),
                Msg::ExportDone(result) => {
                    self.exporting = false;
                    match result {
                        Ok(text) => self.set_status(text, false),
                        Err(e) => self.set_status(format!("Export failed: {e}"), true),
                    }
                }
                Msg::ExportCancelled => {
                    self.exporting = false;
                    self.status = None;
                }
            }
        }
    }

    // ── undo / redo (snapshot based; images are shared via Arc/texture handles, so snapshots are cheap) ──

    const MAX_UNDO: usize = 100;

    fn push_undo(&mut self, snapshot: Vec<Item>) {
        self.undo_stack.push(snapshot);
        if self.undo_stack.len() > Self::MAX_UNDO {
            self.undo_stack.remove(0);
        }
        self.redo_stack.clear();
    }

    /// For add/remove operations: push `before` if the item count changed and no new document was loaded.
    fn commit_if_changed(&mut self, before: Vec<Item>, gen_before: u32) {
        if gen_before == self.doc_gen && before.len() != self.items.len() {
            self.push_undo(before);
        }
    }

    fn restore(&mut self, items: Vec<Item>) -> Vec<Item> {
        self.drag = Drag::None;
        self.drag_changed = false;
        self.pending_undo = None;
        self.guide_x = None;
        self.guide_y = None;
        let current = std::mem::replace(&mut self.items, items);
        if self.selected.is_some_and(|id| self.index_of(id).is_none()) {
            self.selected = None;
        }
        self.dirty = true;
        current
    }

    fn undo(&mut self) {
        if let Some(prev) = self.undo_stack.pop() {
            let current = self.restore(prev);
            self.redo_stack.push(current);
        }
    }

    fn redo(&mut self) {
        if let Some(next) = self.redo_stack.pop() {
            let current = self.restore(next);
            self.undo_stack.push(current);
        }
    }

    fn delete_selected(&mut self) {
        if let Some(i) = self.selected_index() {
            self.items.remove(i);
            self.selected = None;
            self.dirty = true;
        }
    }

    fn duplicate_selected(&mut self) {
        let Some(i) = self.selected_index() else { return };
        let src = &self.items[i];
        let id = self.next_id;
        self.next_id += 1;
        let copy = Item {
            id,
            name: src.name.clone(),
            bytes: src.bytes.clone(),
            texture: src.texture.clone(),
            center: src.center + vec2(24.0, 24.0) / self.cam.zoom,
            size: src.size,
            rotation: src.rotation,
        };
        self.items.push(copy);
        self.selected = Some(id);
        self.dirty = true;
    }

    fn zoom_fit(&mut self) {
        let Some(first) = self.items.first() else {
            self.cam = Camera { pan: Vec2::ZERO, zoom: 1.0 };
            return;
        };
        let mut bounds = first.aabb();
        for it in &self.items[1..] {
            bounds = bounds.union(it.aabb());
        }
        let avail = self.canvas_rect.size();
        let zoom = (avail.x / bounds.width().max(1.0))
            .min(avail.y / bounds.height().max(1.0))
            * 0.9;
        let zoom = zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        let c = bounds.center();
        self.cam = Camera { pan: -vec2(c.x, c.y) * zoom, zoom };
    }

    fn zoom_at(&mut self, rect: Rect, screen: Pos2, factor: f32) {
        let rel = screen - rect.center();
        let world = (rel - self.cam.pan) / self.cam.zoom;
        let zoom = (self.cam.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        self.cam.pan = rel - world * zoom;
        self.cam.zoom = zoom;
    }

    // ── hit testing ──

    fn handle_local(it: &Item, hx: i8, hy: i8) -> Vec2 {
        vec2(hx as f32 * it.size.x / 2.0, hy as f32 * it.size.y / 2.0)
    }

    fn rotate_handle_local(&self, it: &Item) -> Vec2 {
        vec2(0.0, -it.size.y / 2.0 - ROTATE_OFFSET / self.cam.zoom)
    }

    /// Handles of the selected item win over item bodies; bodies are tested top-down.
    fn pick(&self, rect: Rect, sp: Pos2) -> Option<(usize, Grab)> {
        if let Some(i) = self.selected_index() {
            let it = &self.items[i];
            let rp = self.cam.w2s(rect, it.to_world(self.rotate_handle_local(it)));
            if rp.distance(sp) <= HANDLE_HIT {
                return Some((i, Grab::Rotate));
            }
            for (hx, hy) in HANDLES {
                let hp = self.cam.w2s(rect, it.to_world(Self::handle_local(it, hx, hy)));
                if hp.distance(sp) <= HANDLE_HIT {
                    return Some((i, Grab::Resize(hx, hy)));
                }
            }
        }
        let w = self.cam.s2w(rect, sp);
        (0..self.items.len())
            .rev()
            .find(|&i| self.items[i].contains(w))
            .map(|i| (i, Grab::Body))
    }

    fn select_index(&mut self, i: usize) -> usize {
        let id = self.items[i].id;
        self.selected = Some(id);
        if i + 1 != self.items.len() {
            let it = self.items.remove(i);
            self.items.push(it); // bring to front
            self.dirty = true;
        }
        self.items.len() - 1
    }

    fn begin_drag(&mut self, rect: Rect, i: usize, grab: Grab, sp: Pos2) {
        self.pending_undo = Some(self.items.clone());
        let i = self.select_index(i);
        let it = &self.items[i];
        let w = self.cam.s2w(rect, sp);
        self.drag_changed = false;
        self.drag = match grab {
            Grab::Body => Drag::Move { id: it.id, grab_world: w, start_center: it.center },
            Grab::Resize(hx, hy) => Drag::Resize {
                id: it.id,
                hx,
                hy,
                anchor: it.to_world(-Self::handle_local(it, hx, hy)),
                start_size: it.size,
            },
            Grab::Rotate => Drag::Rotate {
                id: it.id,
                start_rot: it.rotation,
                start_angle: angle_of(w - it.center),
            },
        };
    }

    fn update_drag(&mut self, ctx: &Context, rect: Rect, sp: Pos2) {
        let mods = ctx.input(|i| i.modifiers);
        let w = self.cam.s2w(rect, sp);
        self.guide_x = None;
        self.guide_y = None;

        match self.drag {
            Drag::None => {}
            Drag::Move { id, grab_world, start_center } => {
                let Some(idx) = self.index_of(id) else { return };
                let mut center = start_center + (w - grab_world);
                if self.config.snap_enabled && !mods.command {
                    let size = self.items[idx].aabb().size();
                    let aabb = Rect::from_center_size(to_pos(center), size);
                    let thr = self.config.snap_threshold_px / self.cam.zoom;
                    let (dx, dy, gx, gy) = snap_aabb(&self.items, idx, aabb, thr);
                    center += vec2(dx, dy);
                    self.guide_x = gx;
                    self.guide_y = gy;
                }
                self.items[idx].center = center;
                self.drag_changed = true;
            }
            Drag::Resize { id, hx, hy, anchor, start_size } => {
                let Some(idx) = self.index_of(id) else { return };
                let rot = self.items[idx].rotation;
                let d = rotate(w - anchor, -rot);
                let mut nw = if hx != 0 { (hx as f32 * d.x).max(MIN_ITEM_SIZE) } else { start_size.x };
                let mut nh = if hy != 0 { (hy as f32 * d.y).max(MIN_ITEM_SIZE) } else { start_size.y };
                if !mods.shift {
                    // Default: keep the aspect ratio. Shift = free stretch.
                    let k = match (hx != 0, hy != 0) {
                        (true, true) => (nw / start_size.x).max(nh / start_size.y),
                        (true, false) => nw / start_size.x,
                        _ => nh / start_size.y,
                    };
                    let k = k.max(MIN_ITEM_SIZE / start_size.x.min(start_size.y));
                    nw = start_size.x * k;
                    nh = start_size.y * k;
                }
                let it = &mut self.items[idx];
                it.size = vec2(nw, nh);
                it.center = anchor + rotate(vec2(hx as f32 * nw / 2.0, hy as f32 * nh / 2.0), rot);
                self.drag_changed = true;
            }
            Drag::Rotate { id, start_rot, start_angle } => {
                let Some(idx) = self.index_of(id) else { return };
                let a = angle_of(w - self.items[idx].center);
                let mut r = start_rot + (a - start_angle);
                if mods.shift {
                    let step = self.config.rotation_snap_deg.to_radians();
                    r = (r / step).round() * step;
                }
                r = r.rem_euclid(std::f32::consts::TAU);
                if r > std::f32::consts::PI {
                    r -= std::f32::consts::TAU;
                }
                self.items[idx].rotation = r;
                self.drag_changed = true;
            }
        }
    }

    // ── per-frame UI ──

    fn handle_shortcuts(&mut self, ctx: &Context) -> Vec<Action> {
        let mut actions = Vec::new();
        let hit = |m: Modifiers, k: Key| {
            ctx.input_mut(|i| i.consume_shortcut(&KeyboardShortcut::new(m, k)))
        };
        if hit(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z) || hit(Modifiers::COMMAND, Key::Y) {
            actions.push(Action::Redo);
        } else if hit(Modifiers::COMMAND, Key::Z) {
            actions.push(Action::Undo);
        }
        if hit(Modifiers::COMMAND, Key::O) {
            actions.push(Action::Open);
        }
        if hit(Modifiers::COMMAND | Modifiers::SHIFT, Key::S) {
            actions.push(Action::SaveAs);
        } else if hit(Modifiers::COMMAND, Key::S) {
            actions.push(Action::Save);
        }
        if hit(Modifiers::COMMAND, Key::I) {
            actions.push(Action::Import);
        }
        if hit(Modifiers::COMMAND, Key::E) {
            actions.push(Action::Export);
        }
        if hit(Modifiers::COMMAND, Key::D) {
            actions.push(Action::Duplicate);
        }
        if hit(Modifiers::COMMAND, Key::Num0) {
            actions.push(Action::ResetView);
        }
        if !ctx.egui_wants_keyboard_input() {
            if ctx.input(|i| i.key_pressed(Key::Delete) || i.key_pressed(Key::Backspace)) {
                actions.push(Action::DeleteSelected);
            }
            if ctx.input(|i| i.key_pressed(Key::F)) {
                actions.push(Action::ZoomFit);
            }
        }
        actions
    }

    fn handle_drops(&mut self, ctx: &Context) {
        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        if dropped.is_empty() {
            return;
        }
        let rect = self.canvas_rect;
        let base = self
            .last_pointer
            .filter(|p| rect.contains(*p))
            .map(|p| self.cam.s2w(rect, p))
            .unwrap_or_else(|| self.cam.s2w(rect, rect.center()));

        #[cfg(not(target_arch = "wasm32"))]
        let mut images = Vec::new();

        for (n, f) in dropped.into_iter().enumerate() {
            let name = f
                .path()
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "image".into());
            let is_scene = f.path().extension().is_some_and(|e| e == "rboard");

            #[cfg(not(target_arch = "wasm32"))]
            match f.bytes() {
                Ok(bytes) if is_scene => {
                    let path = Some(f.path().to_path_buf());
                    let _ = self.tx.send(Msg::Scene { name, path, bytes });
                }
                Ok(bytes) => images.push((name, bytes)),
                Err(e) => self.set_status(format!("Couldn't read {name}: {e}"), true),
            }

            // Browsers can only read files asynchronously.
            #[cfg(target_arch = "wasm32")]
            {
                let (tx, ctx) = (self.tx.clone(), ctx.clone());
                let at = base + vec2(28.0, 28.0) * n as f32 / self.cam.zoom;
                platform::spawn(async move {
                    let msg = match f.bytes_async().await {
                        Ok(bytes) if is_scene => Msg::Scene { name, path: None, bytes },
                        Ok(bytes) => Msg::Files { files: vec![(name, bytes)], at },
                        Err(e) => Msg::Status(format!("Couldn't read {name}: {e}"), true),
                    };
                    let _ = tx.send(msg);
                    ctx.request_repaint();
                });
            }
            #[cfg(not(target_arch = "wasm32"))]
            let _ = n;
        }

        #[cfg(not(target_arch = "wasm32"))]
        if !images.is_empty() {
            let _ = self.tx.send(Msg::Files { files: images, at: base });
        }
    }

    fn run_action(&mut self, ctx: &Context, action: Action) {
        if matches!(action, Action::DeleteSelected | Action::Duplicate) {
            let (before, gen_before) = (self.items.clone(), self.doc_gen);
            self.run_action_inner(ctx, action);
            self.commit_if_changed(before, gen_before);
        } else {
            self.run_action_inner(ctx, action);
        }
    }

    fn run_action_inner(&mut self, ctx: &Context, action: Action) {
        match action {
            Action::Undo => self.undo(),
            Action::Redo => self.redo(),
            Action::Open => self.open_dialog(ctx),
            Action::OpenPath(p) => match std::fs::read(&p) {
                Ok(bytes) => {
                    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    self.load_scene(ctx, name, Some(p), &bytes);
                }
                Err(e) => self.set_status(format!("Couldn't open {}: {e}", p.display()), true),
            },
            Action::ClearRecent => {
                self.config.recent_files.clear();
                self.config.save();
            }
            Action::Save => self.save(ctx),
            Action::SaveAs => self.save_as(ctx),
            Action::Import => self.import_dialog(ctx),
            Action::Export => self.export_atlas(ctx),
            Action::DeleteSelected => self.delete_selected(),
            Action::Duplicate => self.duplicate_selected(),
            Action::ZoomFit => self.zoom_fit(),
            Action::ResetView => self.cam = Camera { pan: Vec2::ZERO, zoom: 1.0 },
            Action::Quit => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
        }
    }

    fn menu_bar(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("File", |ui| {
                if ui.add(egui::Button::new("Open…").shortcut_text("Ctrl+O")).clicked() {
                    actions.push(Action::Open);
                    ui.close();
                }
                #[cfg(not(target_arch = "wasm32"))]
                {
                ui.menu_button("Open Recent", |ui| {
                    if self.config.recent_files.is_empty() {
                        ui.add_enabled(false, egui::Button::new("(empty)"));
                    }
                    for p in &self.config.recent_files {
                        let label = p
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| p.display().to_string());
                        if ui.button(label).on_hover_text(p.display().to_string()).clicked() {
                            actions.push(Action::OpenPath(p.clone()));
                            ui.close();
                        }
                    }
                    if !self.config.recent_files.is_empty() {
                        ui.separator();
                        if ui.button("Clear recent").clicked() {
                            actions.push(Action::ClearRecent);
                            ui.close();
                        }
                    }
                });
                }
                ui.separator();
                if ui.add(egui::Button::new("Save Scene").shortcut_text("Ctrl+S")).clicked() {
                    actions.push(Action::Save);
                    ui.close();
                }
                if ui.add(egui::Button::new("Save Scene As…").shortcut_text("Ctrl+Shift+S")).clicked() {
                    actions.push(Action::SaveAs);
                    ui.close();
                }
                ui.separator();
                if ui.add(egui::Button::new("Import Image…").shortcut_text("Ctrl+I")).clicked() {
                    actions.push(Action::Import);
                    ui.close();
                }
                if ui
                    .add(egui::Button::new("Export Scene to Texture Atlas…").shortcut_text("Ctrl+E"))
                    .clicked()
                {
                    actions.push(Action::Export);
                    ui.close();
                }
                #[cfg(not(target_arch = "wasm32"))]
                {
                    ui.separator();
                    if ui.button("Quit").clicked() {
                        actions.push(Action::Quit);
                        ui.close();
                    }
                }
            });
            ui.menu_button("Edit", |ui| {
                let has_sel = self.selected.is_some();
                if ui
                    .add_enabled(!self.undo_stack.is_empty(), egui::Button::new("Undo").shortcut_text("Ctrl+Z"))
                    .clicked()
                {
                    actions.push(Action::Undo);
                    ui.close();
                }
                if ui
                    .add_enabled(!self.redo_stack.is_empty(), egui::Button::new("Redo").shortcut_text("Ctrl+Shift+Z"))
                    .clicked()
                {
                    actions.push(Action::Redo);
                    ui.close();
                }
                ui.separator();
                if ui
                    .add_enabled(has_sel, egui::Button::new("Duplicate").shortcut_text("Ctrl+D"))
                    .clicked()
                {
                    actions.push(Action::Duplicate);
                    ui.close();
                }
                if ui
                    .add_enabled(has_sel, egui::Button::new("Delete").shortcut_text("Del"))
                    .clicked()
                {
                    actions.push(Action::DeleteSelected);
                    ui.close();
                }
            });
            ui.menu_button("View", |ui| {
                if ui.checkbox(&mut self.config.snap_enabled, "Snap to image edges").changed() {
                    self.config.save();
                }
                ui.separator();
                if ui.add(egui::Button::new("Zoom to Fit").shortcut_text("F")).clicked() {
                    actions.push(Action::ZoomFit);
                    ui.close();
                }
                if ui.add(egui::Button::new("Reset View").shortcut_text("Ctrl+0")).clicked() {
                    actions.push(Action::ResetView);
                    ui.close();
                }
            });
        });
    }

    fn canvas(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let (rect, resp) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        self.canvas_rect = rect;
        if let Some(p) = ctx.input(|i| i.pointer.hover_pos()) {
            self.last_pointer = Some(p);
        }

        // Zoom (scroll wheel / pinch), centred on the cursor.
        if resp.hovered() {
            let (scroll, pinch) = ctx.input(|i| (i.smooth_scroll_delta.y, i.zoom_delta()));
            let factor = (scroll * self.config.zoom_speed).exp() * pinch;
            if (factor - 1.0).abs() > f32::EPSILON {
                if let Some(p) = resp.hover_pos() {
                    self.zoom_at(rect, p, factor);
                }
            }
        }

        // Pan (right or middle mouse).
        if resp.dragged_by(PointerButton::Secondary) || resp.dragged_by(PointerButton::Middle) {
            self.cam.pan += resp.drag_delta();
        }

        // Left mouse: select / move / resize / rotate.
        if resp.drag_started_by(PointerButton::Primary) {
            let origin = ctx.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos());
            if let Some(sp) = origin {
                match self.pick(rect, sp) {
                    Some((i, grab)) => self.begin_drag(rect, i, grab, sp),
                    None => {
                        self.selected = None;
                        self.drag = Drag::None;
                    }
                }
            }
        } else if resp.clicked_by(PointerButton::Primary) {
            if let Some(sp) = resp.interact_pointer_pos() {
                match self.pick(rect, sp) {
                    Some((i, _)) => {
                        self.select_index(i);
                    }
                    None => self.selected = None,
                }
            }
        }
        if resp.dragged_by(PointerButton::Primary) {
            if let Some(sp) = resp.interact_pointer_pos() {
                self.update_drag(&ctx, rect, sp);
            }
        }
        if resp.drag_stopped() {
            if self.drag_changed {
                if let Some(snapshot) = self.pending_undo.take() {
                    self.push_undo(snapshot);
                }
                self.dirty = true;
            }
            self.pending_undo = None;
            self.drag = Drag::None;
            self.drag_changed = false;
            self.guide_x = None;
            self.guide_y = None;
        }

        // Cursor feedback.
        let icon = match self.drag {
            Drag::Move { .. } | Drag::Rotate { .. } => Some(CursorIcon::Grabbing),
            Drag::Resize { hx, hy, .. } => Some(resize_icon(hx, hy)),
            Drag::None if resp.dragged_by(PointerButton::Secondary) => Some(CursorIcon::Grabbing),
            Drag::None => resp.hover_pos().and_then(|p| self.pick(rect, p)).map(|(_, g)| match g {
                Grab::Body => CursorIcon::Grab,
                Grab::Rotate => CursorIcon::Crosshair,
                Grab::Resize(hx, hy) => resize_icon(hx, hy),
            }),
        };
        if let Some(icon) = icon {
            ctx.set_cursor_icon(icon);
        }

        self.paint(ui, rect);
    }

    fn paint(&self, ui: &egui::Ui, rect: Rect) {
        let painter = ui.painter_at(rect);
        let visuals = ui.visuals();
        let accent = visuals.selection.stroke.color;
        painter.rect_filled(rect, 0.0, visuals.extreme_bg_color);

        // Dots on the grid vertices (instead of grid lines).
        let mut spacing = self.config.dot_spacing.max(1.0);
        while spacing * self.cam.zoom < 22.0 {
            spacing *= 2.0;
        }
        let (tl, br) = (self.cam.s2w(rect, rect.min), self.cam.s2w(rect, rect.max));
        let (gx0, gx1) = ((tl.x / spacing).floor() as i32, (br.x / spacing).ceil() as i32);
        let (gy0, gy1) = ((tl.y / spacing).floor() as i32, (br.y / spacing).ceil() as i32);
        let dot_color = visuals.weak_text_color().gamma_multiply(0.55);
        let mut dots = Vec::with_capacity(((gx1 - gx0 + 1) * (gy1 - gy0 + 1)).max(0) as usize);
        for gy in gy0..=gy1 {
            for gx in gx0..=gx1 {
                let p = self.cam.w2s(rect, vec2(gx as f32, gy as f32) * spacing);
                dots.push(Shape::circle_filled(p, 1.3, dot_color));
            }
        }
        painter.extend(dots);

        // Images.
        for it in &self.items {
            let mut mesh = egui::Mesh::with_texture(it.texture.id());
            let uvs = [pos2(0.0, 0.0), pos2(1.0, 0.0), pos2(1.0, 1.0), pos2(0.0, 1.0)];
            for (c, uv) in it.corners().into_iter().zip(uvs) {
                mesh.vertices.push(egui::epaint::Vertex {
                    pos: self.cam.w2s(rect, c),
                    uv,
                    color: Color32::WHITE,
                });
            }
            mesh.indices.extend([0, 1, 2, 0, 2, 3]);
            painter.add(Shape::mesh(mesh));
        }

        // Snap guides.
        let guide = Stroke::new(1.0, accent.gamma_multiply(0.8));
        if let Some(x) = self.guide_x {
            let sx = self.cam.w2s(rect, vec2(x, 0.0)).x;
            painter.line_segment([pos2(sx, rect.top()), pos2(sx, rect.bottom())], guide);
        }
        if let Some(y) = self.guide_y {
            let sy = self.cam.w2s(rect, vec2(0.0, y)).y;
            painter.line_segment([pos2(rect.left(), sy), pos2(rect.right(), sy)], guide);
        }

        // Selection gizmos.
        if let Some(i) = self.selected_index() {
            let it = &self.items[i];
            let outline: Vec<Pos2> = it.corners().iter().map(|c| self.cam.w2s(rect, *c)).collect();
            painter.add(Shape::closed_line(outline, Stroke::new(1.5, accent)));

            let fill = visuals.window_fill;
            let stroke = Stroke::new(1.5, accent);
            let top_mid = self.cam.w2s(rect, it.to_world(vec2(0.0, -it.size.y / 2.0)));
            let rot_pos = self.cam.w2s(rect, it.to_world(self.rotate_handle_local(it)));
            painter.line_segment([top_mid, rot_pos], Stroke::new(1.0, accent));
            painter.circle(rot_pos, HANDLE_HALF + 1.0, fill, stroke);

            for (hx, hy) in HANDLES {
                let p = self.cam.w2s(rect, it.to_world(Self::handle_local(it, hx, hy)));
                let r = Rect::from_center_size(p, Vec2::splat(HANDLE_HALF * 2.0));
                painter.rect(r, 1.5, fill, stroke, StrokeKind::Middle);
            }
        }

        // Empty-state hint and drop overlay.
        if self.items.is_empty() {
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                "Drop images here\n\nRight mouse: pan   ·   Scroll: zoom   ·   Left mouse: move / resize / rotate",
                FontId::proportional(16.0),
                visuals.weak_text_color(),
            );
        }
        if ui.ctx().input(|i| !i.raw.hovered_files.is_empty()) {
            painter.rect_filled(rect, 0.0, accent.gamma_multiply(0.12));
            painter.rect_stroke(rect.shrink(4.0), 6.0, Stroke::new(2.0, accent), StrokeKind::Inside);
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                "Drop to add",
                FontId::proportional(28.0),
                visuals.strong_text_color(),
            );
        }
    }
}

fn resize_icon(hx: i8, hy: i8) -> CursorIcon {
    match (hx, hy) {
        (-1, -1) | (1, 1) => CursorIcon::ResizeNwSe,
        (1, -1) | (-1, 1) => CursorIcon::ResizeNeSw,
        (0, _) => CursorIcon::ResizeVertical,
        _ => CursorIcon::ResizeHorizontal,
    }
}

/// Snap the moving AABB's edges to other items' edges. Returns (dx, dy, guide_x, guide_y).
fn snap_aabb(items: &[Item], skip: usize, aabb: Rect, thr: f32) -> (f32, f32, Option<f32>, Option<f32>) {
    let mut bx: Option<(f32, f32)> = None; // (delta, line position)
    let mut by: Option<(f32, f32)> = None;
    for (i, o) in items.iter().enumerate() {
        if i == skip {
            continue;
        }
        let ob = o.aabb();
        for c in [aabb.min.x, aabb.max.x] {
            for t in [ob.min.x, ob.max.x] {
                let d = t - c;
                if d.abs() < thr && bx.is_none_or(|b| d.abs() < b.0.abs()) {
                    bx = Some((d, t));
                }
            }
        }
        for c in [aabb.min.y, aabb.max.y] {
            for t in [ob.min.y, ob.max.y] {
                let d = t - c;
                if d.abs() < thr && by.is_none_or(|b| d.abs() < b.0.abs()) {
                    by = Some((d, t));
                }
            }
        }
    }
    (
        bx.map_or(0.0, |b| b.0),
        by.map_or(0.0, |b| b.0),
        bx.map(|b| b.1),
        by.map(|b| b.1),
    )
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();

        self.handle_drops(&ctx);
        self.poll_inbox(&ctx);
        let mut actions = self.handle_shortcuts(&ctx);

        egui::Panel::top("menu_bar").show(ui, |ui| self.menu_bar(ui, &mut actions));

        egui::Panel::bottom("status_bar").show(ui, |ui| {
            ui.horizontal(|ui| {
                if let Some(s) = &self.status {
                    let color = if s.error { ui.visuals().error_fg_color } else { ui.visuals().text_color() };
                    ui.colored_label(color, &s.text);
                } else {
                    ui.weak("Shift: free-stretch / 15° rotation   ·   Ctrl: disable snapping");
                }
                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                    ui.label(format!(
                        "{} image{}   ·   {:.0}%",
                        self.items.len(),
                        if self.items.len() == 1 { "" } else { "s" },
                        self.cam.zoom * 100.0
                    ));
                });
            });
        });

        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ui, |ui| self.canvas(ui));

        for a in actions {
            self.run_action(&ctx, a);
        }

        // Window title reflects the file and the dirty flag.
        let name = self.scene_name.clone().unwrap_or_else(|| "Untitled".into());
        let title = format!("{}{} — Reference Board", name, if self.dirty { " *" } else { "" });
        if title != self.last_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.last_title = title;
        }
    }
}

/// Ask where to save, render the atlas, write it (plus the JSON sidecar).
async fn export_task(items: Vec<ExportItem>, scale: f32, max_side: u32) -> Msg {
    let Some(h) = rfd::AsyncFileDialog::new()
        .add_filter("PNG", &["png"])
        .add_filter("WebP", &["webp"])
        .set_file_name("atlas.png")
        .save_file()
        .await
    else {
        return Msg::ExportCancelled;
    };
    let name = h.file_name();
    let format = if name.to_lowercase().ends_with(".webp") { ImageFormat::WebP } else { ImageFormat::Png };
    let out = match export::export_atlas(items, format, scale, max_side) {
        Ok(o) => o,
        Err(e) => return Msg::ExportDone(Err(e)),
    };
    if let Err(e) = h.write(&out.image).await {
        return Msg::ExportDone(Err(e.to_string()));
    }

    // Sidecar JSON: next to the image on native, a second download on the web.
    #[cfg(not(target_arch = "wasm32"))]
    let json_result = std::fs::write(h.path().with_extension("json"), &out.json).map_err(|e| e.to_string());
    #[cfg(target_arch = "wasm32")]
    let json_result = match rfd::AsyncFileDialog::new().set_file_name("atlas.json").save_file().await {
        Some(j) => j.write(out.json.as_bytes()).await.map_err(|e| e.to_string()),
        None => Ok(()),
    };
    match json_result {
        Ok(()) => Msg::ExportDone(Ok(format!("Exported {}×{} atlas ({name} + .json)", out.width, out.height))),
        Err(e) => Msg::ExportDone(Err(format!("atlas saved, but the .json failed: {e}"))),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn main() -> eframe::Result {
    // winit's Wayland backend can't receive dropped files; XWayland can. Opt out with
    // `force_x11 = false` in config.toml (drag-and-drop then only works on X11 sessions).
    #[cfg(all(unix, not(target_os = "macos")))]
    if Config::load().force_x11
        && std::env::var_os("WAYLAND_DISPLAY").is_some()
        && std::env::var_os("DISPLAY").is_some()
    {
        // SAFETY: called first thing in main, before any other threads exist.
        unsafe { std::env::remove_var("WAYLAND_DISPLAY") };
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 800.0])
            .with_title("Reference Board")
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native(
        "Reference Board",
        options,
        Box::new(|cc| Ok(Box::new(App::new(cc)))),
    )
}

#[cfg(target_arch = "wasm32")]
fn main() {
    use eframe::wasm_bindgen::JsCast as _;

    platform::spawn(async {
        let canvas = web_sys::window()
            .and_then(|w| w.document())
            .and_then(|d| d.get_element_by_id("the_canvas_id"))
            .and_then(|e| e.dyn_into::<web_sys::HtmlCanvasElement>().ok())
            .expect("index.html must contain <canvas id=\"the_canvas_id\">");

        let result = eframe::WebRunner::new()
            .start(canvas, eframe::WebOptions::default(), Box::new(|cc| Ok(Box::new(App::new(cc)))))
            .await;

        // Hide the "loading…" text once the app is up (or show what went wrong).
        if let Some(el) = web_sys::window()
            .and_then(|w| w.document())
            .and_then(|d| d.get_element_by_id("loading_text"))
        {
            match result {
                Ok(()) => el.remove(),
                Err(e) => el.set_inner_html(&format!("Failed to start: {e:?}")),
            }
        }
    });
}
