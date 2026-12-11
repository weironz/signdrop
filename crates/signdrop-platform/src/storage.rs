use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use directories::ProjectDirs;
use image::RgbaImage;
use serde::Serialize;
use serde::de::DeserializeOwned;
use signdrop_core::{AppConfig, SignatureMeta, TemplateMemory, encode_png};
use uuid::Uuid;

/// Zero-DB lightweight atomic local storage (JSON + native transparent PNG files).
///
/// Supports both standard OS AppData directories and Portable Mode (when a `portable.marker`
/// file or `data/` directory sits next to the executable).
#[derive(Debug, Clone)]
pub struct LocalStorage {
    root: PathBuf,
    portable: bool,
}

impl LocalStorage {
    pub fn open_default() -> Result<Self> {
        if let Ok(exe) = std::env::current_exe()
            && let Some(exe_dir) = exe.parent()
        {
            let marker = exe_dir.join("portable.marker");
            let local_data = exe_dir.join("data");
            if marker.exists() || local_data.exists() {
                return Self::open_at(local_data, true);
            }
        }

        let dirs = ProjectDirs::from("com", "signdrop", "SignDrop")
            .context("could not resolve OS application data directory")?;
        Self::open_at(dirs.data_local_dir().to_path_buf(), false)
    }

    pub fn open_at(root: PathBuf, portable: bool) -> Result<Self> {
        fs::create_dir_all(root.join("signatures"))
            .context("failed to create signatures storage directory")?;
        fs::create_dir_all(root.join("templates"))
            .context("failed to create templates storage directory")?;
        Ok(Self { root, portable })
    }

    pub fn root_dir(&self) -> &Path {
        &self.root
    }

    pub fn is_portable(&self) -> bool {
        self.portable
    }

    pub fn models_dir(&self) -> PathBuf {
        self.root.join("models")
    }

    /// Return `<exe_dir>/models` if bundled PP-OCRv6 Tiny weights are shipped alongside the binary.
    pub fn bundled_models_dir() -> Option<PathBuf> {
        let exe = std::env::current_exe().ok()?;
        let dir = exe.parent()?.join("models");
        if dir.join("ppocrv6_tiny_fp16_det.mnn").exists()
            && dir.join("ppocrv6_tiny_fp16_rec.mnn").exists()
            && dir.join("ppocrv6_dict.txt").exists()
        {
            Some(dir)
        } else {
            None
        }
    }

    fn config_path(&self) -> PathBuf {
        self.root.join("config.json")
    }

    fn signatures_index_path(&self) -> PathBuf {
        self.root.join("signatures").join("index.json")
    }

    fn signature_png_path(&self, id: &str) -> PathBuf {
        self.root.join("signatures").join(format!("{id}.png"))
    }

    fn templates_path(&self) -> PathBuf {
        self.root.join("templates").join("learned_templates.json")
    }

    pub fn load_config(&self) -> AppConfig {
        read_json_or_default(&self.config_path())
    }

    pub fn save_config(&self, cfg: &AppConfig) -> Result<()> {
        atomic_write_json(&self.config_path(), cfg)
    }

    pub fn list_signatures(&self) -> Vec<SignatureMeta> {
        read_json_or_default(&self.signatures_index_path())
    }

    pub fn load_signature_image(&self, id: &str) -> Result<RgbaImage> {
        let path = self.signature_png_path(id);
        let img = image::open(&path)
            .with_context(|| format!("failed to open signature image {}", path.display()))?;
        Ok(img.to_rgba8())
    }

    pub fn save_signature(&self, name: &str, img: &RgbaImage) -> Result<SignatureMeta> {
        let id = Uuid::new_v4().to_string();
        let png_bytes = encode_png(img)?;
        atomic_write_bytes(&self.signature_png_path(&id), &png_bytes)?;

        let meta = SignatureMeta {
            id,
            name: name.trim().to_string(),
            width: img.width(),
            height: img.height(),
            created_at: crate::today_date_string(),
        };

        let mut list = self.list_signatures();
        list.push(meta.clone());
        atomic_write_json(&self.signatures_index_path(), &list)?;
        Ok(meta)
    }

    pub fn rename_signature(&self, id: &str, new_name: &str) -> Result<Option<SignatureMeta>> {
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let mut list = self.list_signatures();
        let mut updated = None;
        for m in &mut list {
            if m.id == id {
                m.name = trimmed.to_string();
                updated = Some(m.clone());
                break;
            }
        }
        if updated.is_some() {
            atomic_write_json(&self.signatures_index_path(), &list)?;
        }
        Ok(updated)
    }

    pub fn delete_signature(&self, id: &str) -> Result<()> {
        let mut list = self.list_signatures();
        list.retain(|m| m.id != id);
        atomic_write_json(&self.signatures_index_path(), &list)?;
        let png = self.signature_png_path(id);
        if png.exists() {
            let _ = fs::remove_file(png);
        }
        Ok(())
    }

    pub fn load_templates(&self) -> Vec<TemplateMemory> {
        read_json_or_default(&self.templates_path())
    }

    pub fn upsert_template(&self, tpl: TemplateMemory) -> Result<()> {
        let mut list = self.load_templates();
        if let Some(existing) = list.iter_mut().find(|t| t.fingerprint == tpl.fingerprint) {
            *existing = tpl;
        } else {
            list.push(tpl);
            if list.len() > 100 {
                list.remove(0);
            }
        }
        atomic_write_json(&self.templates_path(), &list)
    }
}

fn read_json_or_default<T: DeserializeOwned + Default>(path: &Path) -> T {
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn atomic_write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value).context("failed to serialize JSON")?;
    atomic_write_bytes(path, &bytes)
}

/// Write-Temp-Then-Rename atomic persistence (prevents half-written JSON/PNG corruption).
pub fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp_name = format!(
        "{}.tmp.{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("data"),
        Uuid::new_v4()
    );
    let tmp_path = path.with_file_name(tmp_name);

    {
        let mut f = File::create(&tmp_path)
            .with_context(|| format!("failed to create temp file {}", tmp_path.display()))?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }

    // On Windows, `fs::rename` fails if destination exists on older Win32 semantics unless removed or replaced.
    if let Err(err) = fs::rename(&tmp_path, path) {
        if path.exists() {
            fs::remove_file(path)?;
            fs::rename(&tmp_path, path)?;
        } else {
            let _ = fs::remove_file(&tmp_path);
            return Err(err)
                .with_context(|| format!("failed to atomically replace {}", path.display()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn atomic_storage_roundtrip_config_signature_and_template() {
        let dir = std::env::temp_dir().join(format!("signdrop-test-{}", Uuid::new_v4()));
        let storage = LocalStorage::open_at(dir.clone(), true).unwrap();

        let cfg = AppConfig {
            ink_color_hex: "#16325C".into(),
            ..Default::default()
        };
        storage.save_config(&cfg).unwrap();
        assert_eq!(storage.load_config().ink_color_hex, "#16325C");

        let sig = RgbaImage::from_pixel(64, 32, Rgba([18, 20, 24, 255]));
        let meta = storage.save_signature("默认签名", &sig).unwrap();
        assert_eq!(storage.list_signatures().len(), 1);
        let loaded = storage.load_signature_image(&meta.id).unwrap();
        assert_eq!(loaded.dimensions(), (64, 32));

        storage
            .upsert_template(TemplateMemory {
                fingerprint: "tpl-25-abcd".into(),
                title_keywords: vec!["薪资确认单".into()],
                aspect_ratio: 2.0,
                sig_x_ratio: 0.85,
                sig_y_ratio: 0.72,
                sig_scale_pct: 12.5,
                date_x_ratio: 0.80,
                date_y_ratio: 0.92,
                updated_at: "2026-12-11".into(),
            })
            .unwrap();
        assert_eq!(storage.load_templates().len(), 1);

        let _ = fs::remove_dir_all(dir);
    }
}
