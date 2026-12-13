//! Tiny file logger and crash handler.
//!
//! Everything goes to `%APPDATA%\ThermCheck\thermcheck.log` (rotated at
//! 1 MB). A panic anywhere is written there with a backtrace; a panic on the
//! UI thread also shows a plain message box instead of vanishing silently.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::storage::data_dir;

const MAX_LOG_BYTES: u64 = 1024 * 1024;

pub fn log_path() -> PathBuf {
    data_dir().join("thermcheck.log")
}

/// Append one line to `path`, moving the file to `.old` once it passes `max_bytes`.
pub fn append(path: &Path, max_bytes: u64, level: &str, msg: &str) {
    if fs::metadata(path).is_ok_and(|m| m.len() > max_bytes) {
        let _ = fs::rename(path, path.with_extension("log.old"));
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let ts = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
        let _ = writeln!(f, "{ts} {level:<5} {msg}");
    }
}

pub fn info(msg: &str) {
    append(&log_path(), MAX_LOG_BYTES, "INFO", msg);
}

pub fn error(msg: &str) {
    append(&log_path(), MAX_LOG_BYTES, "ERROR", msg);
}

/// Install the panic hook. `gui` = show a message box for UI-thread crashes.
pub fn install_panic_hook(gui: bool) {
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current().name().unwrap_or("unnamed").to_string();
        let msg = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "unknown error".into());
        let location = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        let bt = std::backtrace::Backtrace::force_capture();
        error(&format!("PANIC in thread '{thread}' at {location}: {msg}\n{bt}"));
        if gui && thread == "main" {
            show_crash_box(&msg);
        }
    }));
}

fn show_crash_box(msg: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
    let text = format!(
        "ThermCheck ran into a problem and has to close.\n\n{msg}\n\nDetails were saved to:\n{}",
        log_path().display()
    );
    let text = crate::win::wide(&text);
    let title = crate::win::wide("ThermCheck");
    unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), MB_OK | MB_ICONERROR) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_appends_and_rotates() {
        let dir = std::env::temp_dir().join(format!("ld-log-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("test.log");
        append(&path, 200, "INFO", "first line");
        append(&path, 200, "ERROR", "second line");
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("INFO  first line") && text.contains("ERROR second line"));
        assert_eq!(text.lines().count(), 2);
        // push it past the limit: the next write rotates to .old
        append(&path, 200, "INFO", &"x".repeat(300));
        append(&path, 200, "INFO", "after rotation");
        assert!(path.with_extension("log.old").exists());
        assert_eq!(fs::read_to_string(&path).unwrap().lines().count(), 1);
        let _ = fs::remove_dir_all(&dir);
    }
}
