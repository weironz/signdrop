use std::process::Command;
use std::time::Duration;

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Force-terminate any other running SignDrop instances (excluding the current PID).
///
/// Ensures single-instance behavior when launching a new window or applying an update.
pub fn terminate_other_instances() {
    let my_pid = std::process::id();

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;

        let filter = format!("PID ne {my_pid}");
        let mut killed_any = false;

        for exe_name in ["SignDrop.exe", "signdrop-desktop.exe"] {
            if let Ok(output) = Command::new("taskkill")
                .args(["/F", "/T", "/FI", &filter, "/IM", exe_name])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
                && output.status.success()
            {
                let stdout = String::from_utf8_lossy(&output.stdout);
                // `taskkill` returns 0 even when no matching process is found (printing INFO),
                // so check for actual termination before sleeping briefly.
                if !stdout.trim().is_empty()
                    && (stdout.contains("SUCCESS") || stdout.contains("PID"))
                {
                    killed_any = true;
                }
            }
        }

        if killed_any {
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    #[cfg(unix)]
    {
        for exe_name in ["SignDrop", "signdrop-desktop"] {
            if let Ok(output) = Command::new("pgrep").args(["-x", exe_name]).output()
                && output.status.success()
            {
                let text = String::from_utf8_lossy(&output.stdout);
                for line in text.lines() {
                    if let Ok(pid) = line.trim().parse::<u32>()
                        && pid != my_pid
                    {
                        let _ = Command::new("kill").args(["-9", &pid.to_string()]).status();
                    }
                }
            }
        }
    }
}
