//! User configuration, stored as TOML via serde.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Config {
    pub recent_files: Vec<PathBuf>,
    pub max_recent: usize,
    pub snap_enabled: bool,
    /// Snap distance, in screen pixels.
    pub snap_threshold_px: f32,
    /// Spacing between background dots, in world units.
    pub dot_spacing: f32,
    /// Imported images larger than this (longest side, world units) are scaled down.
    pub import_max_side: f32,
    /// Images are downscaled to this size for the GPU texture (originals are kept for export/save).
    pub max_texture_side: u32,
    /// Atlas export: pixels per world unit.
    pub atlas_scale: f32,
    /// Atlas export: the output is scaled down to fit this size.
    pub atlas_max_side: u32,
    pub zoom_speed: f32,
    /// Rotation step (degrees) while holding Shift.
    pub rotation_snap_deg: f32,
    /// Linux: run through XWayland even in a Wayland session. winit's native Wayland backend
    /// has no file drag-and-drop, so this is what makes dropping images work (e.g. on KDE).
    pub force_x11: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            recent_files: Vec::new(),
            max_recent: 10,
            snap_enabled: true,
            snap_threshold_px: 8.0,
            dot_spacing: 50.0,
            import_max_side: 600.0,
            max_texture_side: 4096,
            atlas_scale: 1.0,
            // wasm32 only has 4 GiB of address space
            atlas_max_side: if cfg!(target_arch = "wasm32") { 4096 } else { 8192 },
            zoom_speed: 0.002,
            rotation_snap_deg: 15.0,
            force_x11: true,
        }
    }
}

impl Config {
    #[cfg(not(target_arch = "wasm32"))]
    pub fn path() -> Option<PathBuf> {
        directories::ProjectDirs::from("", "", "refboard")
            .map(|d| d.config_dir().join("config.toml"))
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn load() -> Self {
        Self::path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| toml::from_str(&s).ok())
            .unwrap_or_default()
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn save(&self) {
        let Some(path) = Self::path() else { return };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = toml::to_string_pretty(self) {
            let _ = std::fs::write(path, text);
        }
    }

    /// The web build has no config file: defaults every time.
    #[cfg(target_arch = "wasm32")]
    pub fn load() -> Self {
        Self::default()
    }

    #[cfg(target_arch = "wasm32")]
    pub fn save(&self) {}

    pub fn push_recent(&mut self, path: PathBuf) {
        self.recent_files.retain(|p| p != &path);
        self.recent_files.insert(0, path);
        self.recent_files.truncate(self.max_recent);
        self.save();
    }
}
