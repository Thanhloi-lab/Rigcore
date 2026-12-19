use std::fs;
use std::path::{Component, Path};

use chrono::Local;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::curve::{import_fancontrol_json_str, FanControlConfig};

fn default_schema_version() -> u32 {
    1
}

#[derive(Debug, Error)]
pub enum FanProfileError {
    #[error("Không tìm thấy profile quạt: {0}")]
    NotFound(String),
    #[error("Lỗi I/O profile quạt: {0}")]
    Io(#[from] std::io::Error),
    #[error("Định dạng profile quạt không hợp lệ: {0}")]
    InvalidFormat(String),
    #[error("Profile quạt rỗng (không có dữ liệu kênh điều khiển): {0}")]
    EmptyProfile(String),
    #[error(
        "Profile dành cho chip '{profile_chip}', không khớp với phần cứng hiện tại '{hardware_chip}'"
    )]
    ChipMismatch {
        profile_chip: String,
        hardware_chip: String,
    },
    #[error("Kênh #{channel} vượt quá số kênh phần cứng hỗ trợ ({max_channels})")]
    ChannelOutOfRange { channel: usize, max_channels: usize },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FanProfileFile {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub name: String,
    #[serde(default)]
    pub chip_name: Option<String>,
    #[serde(default)]
    pub chip_slug: Option<String>,
    #[serde(default)]
    pub control_count: Option<usize>,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    pub fan_control: FanControlConfig,
}

#[derive(Debug, Clone)]
pub struct FanProfileSummary {
    pub file_name: String,
    pub name: String,
    pub chip_name: Option<String>,
    pub valid: bool,
    pub error: Option<String>,
}

fn validate_single_file_name(file_name: &str) -> Result<(), FanProfileError> {
    let trimmed = file_name.trim();
    if trimmed.is_empty() {
        return Err(FanProfileError::InvalidFormat(
            "Tên file profile không được để trống".to_string(),
        ));
    }
    let mut comps = Path::new(file_name).components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) => Ok(()),
        _ => Err(FanProfileError::InvalidFormat(format!(
            "Tên file profile không hợp lệ: {file_name}"
        ))),
    }
}

/// Convert a display name into a Windows-safe filename stem (without `.json`).
pub fn sanitize_profile_stem(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.trim().chars() {
        let forbidden = matches!(
            ch,
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'
        ) || ch.is_control();
        if forbidden {
            out.push('_');
        } else {
            out.push(ch);
        }
    }
    let cleaned = out.trim_matches(|c: char| c.is_whitespace() || c == '.');
    if cleaned.is_empty() {
        "profile".to_string()
    } else {
        cleaned.to_string()
    }
}

/// Generate a unique `.json` filename in `dir` that never overwrites existing files.
pub fn unique_profile_filename(dir: &Path, base_name: &str) -> String {
    let stem = sanitize_profile_stem(base_name);
    let first = format!("{stem}.json");
    if !dir.join(&first).exists() {
        return first;
    }
    let mut suffix = 2usize;
    loop {
        let candidate = format!("{stem}_{suffix}.json");
        if !dir.join(&candidate).exists() {
            return candidate;
        }
        suffix += 1;
    }
}

/// Scan `*.json` files in `dir`, returning summaries sorted by filename.
/// Corrupted or incompatible files remain in the list with `valid = false`.
pub fn list_profiles_in_dir(dir: &Path) -> Vec<FanProfileSummary> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };

    let mut items = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let is_json = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("json"));
        if !is_json {
            continue;
        }

        let file_name = entry.file_name().to_string_lossy().into_owned();
        let fallback_name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&file_name)
            .to_string();

        match load_profile_from_dir(dir, &file_name) {
            Ok(profile) => items.push(FanProfileSummary {
                file_name,
                name: profile.name,
                chip_name: profile.chip_name,
                valid: true,
                error: None,
            }),
            Err(err) => items.push(FanProfileSummary {
                file_name,
                name: fallback_name,
                chip_name: None,
                valid: false,
                error: Some(err.to_string()),
            }),
        }
    }

    items.sort_by(|a, b| {
        a.file_name
            .to_ascii_lowercase()
            .cmp(&b.file_name.to_ascii_lowercase())
            .then_with(|| a.file_name.cmp(&b.file_name))
    });
    items
}

pub fn load_profile_from_dir(
    dir: &Path,
    file_name: &str,
) -> Result<FanProfileFile, FanProfileError> {
    validate_single_file_name(file_name)?;
    let path = dir.join(file_name);
    if !path.is_file() {
        return Err(FanProfileError::NotFound(file_name.to_string()));
    }

    let raw = fs::read_to_string(&path)?;
    let clean = raw.trim_start_matches('\u{feff}').trim();
    if clean.is_empty() {
        return Err(FanProfileError::EmptyProfile(file_name.to_string()));
    }

    let profile: FanProfileFile = serde_json::from_str(clean)
        .map_err(|e| FanProfileError::InvalidFormat(format!("{file_name}: {e}")))?;

    if profile.schema_version != 1 {
        return Err(FanProfileError::InvalidFormat(format!(
            "{file_name}: schema_version {} không được hỗ trợ",
            profile.schema_version
        )));
    }
    if profile.name.trim().is_empty() {
        return Err(FanProfileError::InvalidFormat(format!(
            "{file_name}: thiếu tên profile"
        )));
    }
    if profile.fan_control.channels.is_empty() && profile.fan_control.curves.is_empty() {
        return Err(FanProfileError::EmptyProfile(file_name.to_string()));
    }

    Ok(profile)
}

pub fn create_unique_profile_in_dir(
    dir: &Path,
    base_name: &str,
    profile: &mut FanProfileFile,
) -> Result<String, FanProfileError> {
    fs::create_dir_all(dir)?;
    let file_name = unique_profile_filename(dir, base_name);
    let now = Local::now().to_rfc3339();
    if profile.created_at.is_none() {
        profile.created_at = Some(now.clone());
    }
    profile.updated_at = Some(now);
    profile.schema_version = 1;

    let json = serde_json::to_string_pretty(profile)
        .map_err(|e| FanProfileError::InvalidFormat(e.to_string()))?;
    fs::write(dir.join(&file_name), json)?;
    Ok(file_name)
}

pub fn save_existing_profile_in_dir(
    dir: &Path,
    file_name: &str,
    profile: &mut FanProfileFile,
) -> Result<(), FanProfileError> {
    validate_single_file_name(file_name)?;
    fs::create_dir_all(dir)?;
    let now = Local::now().to_rfc3339();
    if profile.created_at.is_none() {
        profile.created_at = Some(now.clone());
    }
    profile.updated_at = Some(now);
    profile.schema_version = 1;

    let json = serde_json::to_string_pretty(profile)
        .map_err(|e| FanProfileError::InvalidFormat(e.to_string()))?;
    fs::write(dir.join(file_name), json)?;
    Ok(())
}

pub fn delete_profile_in_dir(dir: &Path, file_name: &str) -> Result<(), FanProfileError> {
    validate_single_file_name(file_name)?;
    let path = dir.join(file_name);
    if !path.is_file() {
        return Err(FanProfileError::NotFound(file_name.to_string()));
    }
    fs::remove_file(path)?;
    Ok(())
}

pub fn import_profile_file_into_dir(
    dir: &Path,
    src_path: &Path,
) -> Result<(String, FanProfileFile, String), FanProfileError> {
    if !src_path.is_file() {
        return Err(FanProfileError::NotFound(src_path.display().to_string()));
    }
    let raw = fs::read_to_string(src_path)?;
    let clean = raw.trim_start_matches('\u{feff}');
    if clean.trim().is_empty() {
        return Err(FanProfileError::InvalidFormat(
            "File import rỗng".to_string(),
        ));
    }

    let fallback_stem = src_path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Imported Profile")
        .to_string();

    if let Ok(mut profile) = serde_json::from_str::<FanProfileFile>(clean) {
        if profile.schema_version == 1 && !profile.fan_control.channels.is_empty() {
            if profile.name.trim().is_empty() {
                profile.name = fallback_stem.clone();
            }
            let base_name = profile.name.clone();
            let file_name = create_unique_profile_in_dir(dir, &base_name, &mut profile)?;
            let summary = format!(
                "Đã import profile '{}' ({} kênh) thành '{file_name}'",
                profile.name,
                profile.fan_control.channels.len()
            );
            return Ok((file_name, profile, summary));
        }
    }

    match import_fancontrol_json_str(clean) {
        Ok(res) => {
            if res.channels.is_empty() {
                return Err(FanProfileError::InvalidFormat(
                    "File FanControl không chứa kênh nào".to_string(),
                ));
            }
            let control_count = Some(res.channels.len());
            let chip_name = res
                .detected_chip_slug
                .as_deref()
                .map(|s| s.to_ascii_uppercase());
            let mut profile = FanProfileFile {
                schema_version: 1,
                name: fallback_stem.clone(),
                chip_name,
                chip_slug: res.detected_chip_slug,
                control_count,
                created_at: None,
                updated_at: None,
                fan_control: FanControlConfig {
                    enabled: res.channels.iter().any(|c| c.enabled),
                    restore_bios_on_sensor_loss: true,
                    channels: res.channels,
                    curves: res.curves,
                },
            };
            let file_name = create_unique_profile_in_dir(dir, &fallback_stem, &mut profile)?;
            let summary = format!("{} (lưu thành '{file_name}')", res.summary);
            Ok((file_name, profile, summary))
        }
        Err(fc_err) => Err(FanProfileError::InvalidFormat(format!(
            "Không phải file FanProfile hoặc FanControl userConfig.json hợp lệ ({fc_err})"
        ))),
    }
}

pub fn validate_profile_against_hardware(
    profile: &FanProfileFile,
    hw_chip_slug: &str,
    hw_chip_name: &str,
    hw_control_count: usize,
) -> Result<(), FanProfileError> {
    if profile.fan_control.channels.is_empty() {
        return Err(FanProfileError::EmptyProfile(profile.name.clone()));
    }
    if let Some(ref slug) = profile.chip_slug {
        if !slug.trim().is_empty() && !slug.eq_ignore_ascii_case(hw_chip_slug) {
            return Err(FanProfileError::ChipMismatch {
                profile_chip: profile
                    .chip_name
                    .clone()
                    .unwrap_or_else(|| slug.clone()),
                hardware_chip: hw_chip_name.to_string(),
            });
        }
    }
    for ch in &profile.fan_control.channels {
        if ch.channel_index >= hw_control_count {
            return Err(FanProfileError::ChannelOutOfRange {
                channel: ch.channel_index,
                max_channels: hw_control_count,
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fan::curve::FanChannelConfig;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempTestDir {
        path: PathBuf,
    }

    impl TempTestDir {
        fn new(prefix: &str) -> Self {
            let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
            let pid = std::process::id();
            let path = std::env::temp_dir().join(format!("jonsbo_profile_test_{prefix}_{pid}_{seq}"));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create temp test dir");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempTestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn sample_profile(name: &str, chip_slug: Option<&str>, ch_indices: &[usize]) -> FanProfileFile {
        FanProfileFile {
            schema_version: 1,
            name: name.to_string(),
            chip_name: chip_slug.map(|s| s.to_ascii_uppercase()),
            chip_slug: chip_slug.map(str::to_string),
            control_count: Some(ch_indices.len()),
            created_at: None,
            updated_at: None,
            fan_control: FanControlConfig {
                enabled: true,
                restore_bios_on_sensor_loss: true,
                channels: ch_indices
                    .iter()
                    .copied()
                    .map(FanChannelConfig::default_for_index)
                    .collect(),
                curves: FanControlConfig::default().curves,
            },
        }
    }

    #[test]
    fn sanitize_and_unique_profile_creation_never_overwrites() {
        assert_eq!(sanitize_profile_stem("Gaming / OC: #1*"), "Gaming _ OC_ #1_");
        assert_eq!(sanitize_profile_stem("  ...  "), "profile");

        let tmp = TempTestDir::new("unique");
        let mut p1 = sample_profile("gaming", Some("nct6799d"), &[0, 1]);
        let mut p2 = sample_profile("gaming", Some("nct6799d"), &[0, 1, 2]);
        let mut p3 = sample_profile("gaming", Some("nct6799d"), &[0]);

        let f1 = create_unique_profile_in_dir(tmp.path(), "gaming", &mut p1).unwrap();
        let f2 = create_unique_profile_in_dir(tmp.path(), "gaming", &mut p2).unwrap();
        let f3 = create_unique_profile_in_dir(tmp.path(), "gaming", &mut p3).unwrap();

        assert_eq!(f1, "gaming.json");
        assert_eq!(f2, "gaming_2.json");
        assert_eq!(f3, "gaming_3.json");

        // Verify original file contents were preserved intact
        let loaded1 = load_profile_from_dir(tmp.path(), &f1).unwrap();
        let loaded2 = load_profile_from_dir(tmp.path(), &f2).unwrap();
        let loaded3 = load_profile_from_dir(tmp.path(), &f3).unwrap();
        assert_eq!(loaded1.fan_control.channels.len(), 2);
        assert_eq!(loaded2.fan_control.channels.len(), 3);
        assert_eq!(loaded3.fan_control.channels.len(), 1);
    }

    #[test]
    fn import_profile_file_and_fancontrol_user_config() {
        let tmp = TempTestDir::new("import");
        let profiles_dir = tmp.path().join("fan_profiles");

        // 1. Import a native FanProfileFile (with UTF-8 BOM)
        let native_src = tmp.path().join("Quiet Mode.json");
        let native_prof = sample_profile("Quiet Mode", Some("nct6799d"), &[0, 1, 2]);
        let raw_with_bom = format!(
            "\u{feff}{}",
            serde_json::to_string_pretty(&native_prof).unwrap()
        );
        fs::write(&native_src, raw_with_bom).unwrap();

        let (fname1, prof1, _msg1) =
            import_profile_file_into_dir(&profiles_dir, &native_src).unwrap();
        assert_eq!(fname1, "Quiet Mode.json");
        assert_eq!(prof1.fan_control.channels.len(), 3);

        // Importing again creates Quiet Mode_2.json without overwriting
        let (fname2, _prof2, _msg2) =
            import_profile_file_into_dir(&profiles_dir, &native_src).unwrap();
        assert_eq!(fname2, "Quiet Mode_2.json");

        // 2. Import FanControl userConfig fixture
        let fc_src = tmp.path().join("MyRig.json");
        let fc_json = r#"{
            "FanControl": {
                "Controls": [
                    {
                        "NickName": "Top Fan",
                        "Identifier": "/lpc/it8688e/control/0",
                        "Enable": true,
                        "ManualControl": false,
                        "Calibration": [[20, 600, false], [100, 1800, false]]
                    }
                ],
                "FanCurves": []
            }
        }"#;
        fs::write(&fc_src, fc_json).unwrap();
        let (fc_fname, fc_prof, _fc_msg) =
            import_profile_file_into_dir(&profiles_dir, &fc_src).unwrap();
        assert_eq!(fc_fname, "MyRig.json");
        assert_eq!(fc_prof.name, "MyRig");
        assert_eq!(fc_prof.chip_slug.as_deref(), Some("it8688e"));
        assert_eq!(fc_prof.control_count, Some(1));

        // 3. Also test real D:\legacy\userConfig.json if present on this machine
        let legacy_path = Path::new(r"D:\legacy\userConfig.json");
        if legacy_path.is_file() {
            let (leg_fname, leg_prof, _leg_msg) =
                import_profile_file_into_dir(&profiles_dir, legacy_path).unwrap();
            assert_eq!(leg_fname, "userConfig.json");
            assert_eq!(leg_prof.chip_slug.as_deref(), Some("nct6799d"));
            assert_eq!(leg_prof.fan_control.channels.len(), 7);
        }
    }

    #[test]
    fn import_invalid_files_rejected_without_creating_garbage() {
        let tmp = TempTestDir::new("invalid_import");
        let profiles_dir = tmp.path().join("fan_profiles");

        let bad_json = tmp.path().join("broken.json");
        fs::write(&bad_json, "{ not valid json").unwrap();
        assert!(matches!(
            import_profile_file_into_dir(&profiles_dir, &bad_json),
            Err(FanProfileError::InvalidFormat(_))
        ));

        let wrong_schema = tmp.path().join("v99.json");
        fs::write(
            &wrong_schema,
            r#"{"schema_version": 99, "name": "Old", "fan_control": {"channels": []}}"#,
        )
        .unwrap();
        assert!(matches!(
            import_profile_file_into_dir(&profiles_dir, &wrong_schema),
            Err(FanProfileError::InvalidFormat(_))
        ));

        let empty_channels = tmp.path().join("empty.json");
        fs::write(
            &empty_channels,
            r#"{"schema_version": 1, "name": "Empty", "fan_control": {"channels": []}}"#,
        )
        .unwrap();
        assert!(matches!(
            import_profile_file_into_dir(&profiles_dir, &empty_channels),
            Err(FanProfileError::InvalidFormat(_))
        ));

        // Ensure no directory or garbage file was created in profiles_dir
        assert!(!profiles_dir.exists());
    }

    #[test]
    fn list_save_delete_and_validate_hardware() {
        let tmp = TempTestDir::new("ops");
        let mut prof = sample_profile("Balanced", Some("nct6799d"), &[0, 1, 2]);
        let fname = create_unique_profile_in_dir(tmp.path(), "Balanced", &mut prof).unwrap();

        // Write a corrupted file alongside the valid one
        fs::write(tmp.path().join("corrupt.json"), "{bad").unwrap();

        let list = list_profiles_in_dir(tmp.path());
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].file_name, "Balanced.json");
        assert!(list[0].valid);
        assert_eq!(list[1].file_name, "corrupt.json");
        assert!(!list[1].valid);
        assert!(list[1].error.is_some());

        // Hardware validation checks
        assert!(validate_profile_against_hardware(&prof, "nct6799d", "Nuvoton NCT6799D", 7).is_ok());
        assert!(matches!(
            validate_profile_against_hardware(&prof, "it8688e", "ITE IT8688E", 7),
            Err(FanProfileError::ChipMismatch { .. })
        ));
        assert!(matches!(
            validate_profile_against_hardware(&prof, "nct6799d", "Nuvoton NCT6799D", 2),
            Err(FanProfileError::ChannelOutOfRange {
                channel: 2,
                max_channels: 2
            })
        ));
        let empty_prof = sample_profile("Empty", Some("nct6799d"), &[]);
        assert!(matches!(
            validate_profile_against_hardware(&empty_prof, "nct6799d", "Nuvoton NCT6799D", 7),
            Err(FanProfileError::EmptyProfile(_))
        ));

        // Update existing and delete
        prof.name = "Balanced v2".to_string();
        save_existing_profile_in_dir(tmp.path(), &fname, &mut prof).unwrap();
        let reloaded = load_profile_from_dir(tmp.path(), &fname).unwrap();
        assert_eq!(reloaded.name, "Balanced v2");

        delete_profile_in_dir(tmp.path(), &fname).unwrap();
        assert!(matches!(
            load_profile_from_dir(tmp.path(), &fname),
            Err(FanProfileError::NotFound(_))
        ));
    }
}
