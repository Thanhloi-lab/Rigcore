use std::os::windows::process::CommandExt;
use std::process::Command;

const TASK_NAME: &str = "RigCore";
const LEGACY_TASK_NAME: &str = "JonsboUnifiedRS";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn task_exists(name: &str) -> bool {
    let Ok(out) = Command::new("schtasks")
        .args(["/Query", "/TN", name])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return false;
    };
    out.status.success()
}

fn delete_task(name: &str) -> Result<(), String> {
    let out = Command::new("schtasks")
        .args(["/Delete", "/TN", name, "/F"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| e.to_string())?;

    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

pub fn is_autostart_enabled() -> bool {
    task_exists(TASK_NAME)
}

pub fn is_legacy_autostart_enabled() -> bool {
    task_exists(LEGACY_TASK_NAME)
}

pub fn remove_legacy_autostart() -> Result<(), String> {
    if !task_exists(LEGACY_TASK_NAME) {
        return Ok(());
    }
    delete_task(LEGACY_TASK_NAME)
}

pub fn set_autostart_enabled(enable: bool) -> Result<(), String> {
    if enable {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let tr = format!("\"{}\" --minimized", exe.display());
        let out = Command::new("schtasks")
            .args([
                "/Create",
                "/TN",
                TASK_NAME,
                "/TR",
                &tr,
                "/SC",
                "ONLOGON",
                "/RL",
                "HIGHEST",
                "/F",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| e.to_string())?;

        if out.status.success() {
            let _ = remove_legacy_autostart();
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
        }
    } else {
        if !is_autostart_enabled() {
            return Ok(());
        }
        delete_task(TASK_NAME)
    }
}
