use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use thiserror::Error;
use zip::unstable::write::FileOptionsExt;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use super::schema::SchemeConfig;

/// Password used by Jonsbo `CompressWithPassword` / `ExtractZipWithPassword` (`DeviceDetailsViewModel.cs`)
pub const VMAX_ZIP_PASSWORD: &str = "vmax2025";

#[derive(Debug, Error)]
pub enum ThemePackageError {
    #[error("Lỗi I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("Lỗi giải nén/nén ZIP (.vmax): {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error("Lỗi phân tích JSON SchemeConfig: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Không tìm thấy file .json cấu hình bên trong gói .vmax")]
    MissingConfigJson,
}

#[derive(Debug, Clone)]
pub struct LoadedTheme {
    pub config: SchemeConfig,
    pub source_path: PathBuf,
    pub base_dir: PathBuf,
}

/// Load either a loose `.json` `SchemeConfig` or an encrypted/plain `.vmax`/`.JONSBO` package.
pub fn load_theme(path: &Path, extract_root: &Path) -> Result<LoadedTheme, ThemePackageError> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    if ext == "json" {
        let raw = fs::read_to_string(path)?;
        let mut config = SchemeConfig::from_json_str(&raw)?;
        let base_dir = path.parent().unwrap_or_else(|| Path::new(".")).to_path_buf();
        resolve_media_paths(&mut config, &base_dir);
        return Ok(LoadedTheme {
            config,
            source_path: path.to_path_buf(),
            base_dir,
        });
    }

    import_vmax(path, extract_root)
}

/// Extract `.vmax` / `.JONSBO` zip archive (trying ZipCrypto password `"vmax2025"`, or plaintext fallback).
pub fn import_vmax(archive_path: &Path, extract_root: &Path) -> Result<LoadedTheme, ThemePackageError> {
    let stem = archive_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("imported_theme");
    let target_dir = extract_root.join(sanitize_folder_name(stem));
    fs::create_dir_all(&target_dir)?;

    let file = File::open(archive_path)?;
    let mut archive = ZipArchive::new(file)?;

    for i in 0..archive.len() {
        let is_plain = match archive.by_index_decrypt(i, VMAX_ZIP_PASSWORD.as_bytes()) {
            Ok(_) => false,
            Err(zip::result::ZipError::UnsupportedArchive(_)) => true,
            Err(e) => return Err(ThemePackageError::Zip(e)),
        };
        let mut entry = if is_plain {
            archive.by_index(i)?
        } else {
            archive.by_index_decrypt(i, VMAX_ZIP_PASSWORD.as_bytes())?
        };

        let Some(rel_path) = entry.enclosed_name().map(|p| p.to_path_buf()) else {
            continue;
        };
        let out_path = target_dir.join(&rel_path);

        if entry.is_dir() {
            fs::create_dir_all(&out_path)?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut out_file = File::create(&out_path)?;
            std::io::copy(&mut entry, &mut out_file)?;
        }
    }

    let json_path = find_first_json(&target_dir).ok_or(ThemePackageError::MissingConfigJson)?;
    let raw = fs::read_to_string(&json_path)?;
    let mut config = SchemeConfig::from_json_str(&raw)?;
    let base_dir = json_path.parent().unwrap_or(&target_dir).to_path_buf();
    resolve_media_paths(&mut config, &target_dir);

    Ok(LoadedTheme {
        config,
        source_path: archive_path.to_path_buf(),
        base_dir,
    })
}

/// Export a theme + its referenced media files as a `.vmax` archive encrypted with `"vmax2025"`.
pub fn export_vmax(config: &SchemeConfig, out_path: &Path) -> Result<(), ThemePackageError> {
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent)?;
    }

    let mut export_cfg = config.clone();
    let mut assets_to_pack: Vec<(String, PathBuf)> = Vec::new();

    if let Some(ref vid) = config.background_video_file {
        let p = Path::new(vid);
        if p.is_file() {
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "background.mp4".to_string());
            export_cfg.background_video_file = Some(name.clone());
            assets_to_pack.push((name, p.to_path_buf()));
        }
    }

    if let Some(ref img) = config.background_image {
        let p = Path::new(img);
        if p.is_file() {
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "background.png".to_string());
            export_cfg.background_image = Some(name.clone());
            assets_to_pack.push((name, p.to_path_buf()));
        }
    }

    for item in &mut export_cfg.display_images {
        if let Some(ref p_str) = item.image_file_name {
            let p = Path::new(p_str);
            if p.is_file() {
                let name = p
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "overlay.png".to_string());
                assets_to_pack.push((name.clone(), p.to_path_buf()));
                item.image_file_name = Some(name);
            }
        }
    }

    let file = File::create(out_path)?;
    let mut writer = ZipWriter::new(file);
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .with_deprecated_encryption(VMAX_ZIP_PASSWORD.as_bytes());

    let theme_name = if export_cfg.name.trim().is_empty() {
        "Theme".to_string()
    } else {
        sanitize_folder_name(&export_cfg.name)
    };

    writer.start_file(format!("{theme_name}.json"), options)?;
    let json_bytes = export_cfg.to_json_pretty()?.into_bytes();
    writer.write_all(&json_bytes)?;

    for (entry_name, disk_path) in assets_to_pack {
        writer.start_file(entry_name, options)?;
        let mut f = File::open(disk_path)?;
        let mut buf = Vec::new();
        f.read_to_end(&mut buf)?;
        writer.write_all(&buf)?;
    }

    writer.finish()?;
    Ok(())
}

/// Resolve missing absolute paths (from imported theme machines) against files inside `base_dir`
/// or `%LOCALAPPDATA%\JONSBO-AIO` fallback directories.
pub fn resolve_media_paths(cfg: &mut SchemeConfig, base_dir: &Path) {
    if let Some(ref p) = cfg.background_video_file {
        if let Some(resolved) = resolve_single_asset(p, base_dir) {
            cfg.background_video_file = Some(resolved.to_string_lossy().into_owned());
        }
    }
    if let Some(ref p) = cfg.background_image {
        if let Some(resolved) = resolve_single_asset(p, base_dir) {
            cfg.background_image = Some(resolved.to_string_lossy().into_owned());
        }
    }
    for img in &mut cfg.display_images {
        if let Some(ref p) = img.image_file_name {
            if let Some(resolved) = resolve_single_asset(p, base_dir) {
                img.image_file_name = Some(resolved.to_string_lossy().into_owned());
            }
        }
    }
}

fn resolve_single_asset(raw_path: &str, base_dir: &Path) -> Option<PathBuf> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let direct = PathBuf::from(trimmed);
    if direct.is_file() {
        return Some(direct);
    }

    // Check by filename recursively under `base_dir` (and Jonsbo resource folders)
    let file_name = Path::new(trimmed).file_name()?.to_str()?;
    if let Some(found) = find_file_by_name(base_dir, file_name) {
        return Some(found);
    }

    if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
        let res_dir = PathBuf::from(local_app)
            .join("JONSBO-AIO")
            .join("Resource");
        if let Some(found) = find_file_by_name(&res_dir, file_name) {
            return Some(found);
        }
    }
    None
}

fn find_file_by_name(dir: &Path, target_name: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file() {
            if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                if name.eq_ignore_ascii_case(target_name) {
                    return Some(p);
                }
            }
        } else if p.is_dir() {
            if let Some(found) = find_file_by_name(&p, target_name) {
                return Some(found);
            }
        }
    }
    None
}

fn find_first_json(dir: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    let mut subdirs = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file()
            && p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("json"))
        {
            return Some(p);
        } else if p.is_dir() {
            subdirs.push(p);
        }
    }
    for sub in subdirs {
        if let Some(found) = find_first_json(&sub) {
            return Some(found);
        }
    }
    None
}

fn sanitize_folder_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_real_workspace_themes() {
        let Some(sample_dir) = std::env::var_os("RIGCORE_SAMPLE_THEME_DIR").map(PathBuf::from)
        else {
            return;
        };
        let nyancat_path = sample_dir.join("NyanCat.json");
        if nyancat_path.is_file() {
            let raw = fs::read_to_string(&nyancat_path).unwrap();
            let cfg = SchemeConfig::from_json_str(&raw).unwrap();
            assert_eq!(cfg.name, "NyanCat");
            assert_eq!(cfg.width, Some(1920.0));
            assert_eq!(cfg.height, Some(462.0));
            assert!(!cfg.display_texts.is_empty());
        }

        let h01_path = sample_dir.join("916H01.json");
        if h01_path.is_file() {
            let raw = fs::read_to_string(&h01_path).unwrap();
            let cfg = SchemeConfig::from_json_str(&raw).unwrap();
            assert_eq!(cfg.name, "916H01");
            assert_eq!(cfg.r#type, 1);
        }
    }

    #[test]
    fn vmax_roundtrip_encrypt_decrypt() {
        let tmp = std::env::temp_dir().join("jonsbo_rs_vmax_test");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let fake_bg = tmp.join("bg.png");
        fs::write(&fake_bg, b"PNG_DATA_DUMMY").unwrap();

        let mut cfg = SchemeConfig::default();
        cfg.name = "TestTheme".to_string();
        cfg.background_image = Some(fake_bg.to_string_lossy().into_owned());
        cfg.display_texts.push(super::super::schema::DisplayTextInfo::default());

        let vmax_path = tmp.join("sample.vmax");
        export_vmax(&cfg, &vmax_path).unwrap();
        assert!(vmax_path.is_file());

        let extract_dir = tmp.join("extracted");
        let loaded = import_vmax(&vmax_path, &extract_dir).unwrap();
        assert_eq!(loaded.config.name, "TestTheme");
        assert_eq!(loaded.config.display_texts.len(), 1);
        assert!(Path::new(loaded.config.background_image.as_deref().unwrap()).is_file());

        let _ = fs::remove_dir_all(&tmp);
    }
}
