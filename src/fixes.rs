//! Actions behind the Fix buttons. Every function returns a message for the user.

use std::os::windows::process::CommandExt;
use std::process::Command;

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use crate::names::{friendly, is_protected};
use crate::rules::Action;
use crate::win;

const GPU_PREF_KEY: &str = r"Software\Microsoft\DirectX\UserGpuPreferences";

pub fn run(action: &Action) -> String {
    match action {
        Action::Kill { name, pids } => close_app(name, pids),
        Action::Open(uri) => {
            let ok = Command::new("explorer").arg(uri).creation_flags(win::CREATE_NO_WINDOW).spawn().is_ok();
            if ok {
                "Opened Settings.".into()
            } else {
                "Couldn't open Settings.".into()
            }
        }
        Action::PowerMode(guid) => {
            if win::set_power_mode(guid) {
                format!("Power mode set to {}.", win::power_mode_name(Some(guid)))
            } else {
                "Couldn't change the power mode. Change it in Settings > System > Power & battery.".into()
            }
        }
        Action::GpuPref { name, pids } => set_power_saving_gpu(name, pids),
        Action::Restart => {
            let ok = Command::new("shutdown")
                .args(["/r", "/t", "60"])
                .creation_flags(win::CREATE_NO_WINDOW)
                .status()
                .is_ok_and(|s| s.success());
            if ok {
                "The computer will restart in 1 minute. To cancel, run: shutdown /a".into()
            } else {
                "Couldn't schedule the restart.".into()
            }
        }
    }
}

fn load(pids: &[u32], exe: bool) -> System {
    let pids: Vec<Pid> = pids.iter().map(|p| Pid::from_u32(*p)).collect();
    let mut sys = System::new();
    let kind =
        if exe { ProcessRefreshKind::nothing().with_exe(UpdateKind::Always) } else { ProcessRefreshKind::nothing() };
    sys.refresh_processes_specifics(ProcessesToUpdate::Some(&pids), true, kind);
    sys
}

fn close_app(name: &str, pids: &[u32]) -> String {
    let n = friendly(name);
    if is_protected(name) || pids.contains(&std::process::id()) {
        return format!("{n} is part of Windows and shouldn't be closed.");
    }
    let sys = load(pids, false);
    let (mut closed, mut failed) = (0, 0);
    for p in sys.processes().values() {
        // the PID may have been reused since the scan
        if !p.name().to_string_lossy().eq_ignore_ascii_case(name) {
            continue;
        }
        if p.kill() {
            closed += 1;
        } else {
            failed += 1;
        }
    }
    match (closed, failed) {
        (0, 0) => format!("{n} had already closed."),
        (_, 0) => format!("Closed {n}."),
        _ => format!(
            "Closed part of {n}, but {failed} process(es) need administrator rights. Close it normally or restart \
             the computer."
        ),
    }
}

/// Same as Settings > Display > Graphics > [app] > Power saving.
fn set_power_saving_gpu(name: &str, pids: &[u32]) -> String {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;
    let n = friendly(name);
    let sys = load(pids, true);
    let Some(exe) = sys.processes().values().find_map(|p| p.exe().map(|e| e.to_string_lossy().to_string())) else {
        return format!("Couldn't find where {n} is installed. Use the Graphics settings page instead.");
    };
    match RegKey::predef(HKEY_CURRENT_USER).create_subkey(GPU_PREF_KEY) {
        Ok((key, _)) if key.set_value(&exe, &"GpuPreference=1;").is_ok() => {
            format!("{n} will use the power-saving GPU from its next start. Close and reopen it.")
        }
        _ => "Couldn't save the graphics preference.".into(),
    }
}

#[cfg(test)]
mod tests {
    //! Only the refusal paths are tested here: nothing is closed or changed.
    use super::*;

    #[test]
    fn refuses_to_close_windows_processes() {
        let msg = run(&Action::Kill { name: "svchost.exe".into(), pids: vec![123] });
        assert!(msg.contains("part of Windows"));
    }

    #[test]
    fn refuses_to_close_itself() {
        let msg = close_app("whatever.exe", &[std::process::id()]);
        assert!(msg.contains("shouldn't be closed"));
    }

    #[test]
    fn reused_pid_with_another_name_is_left_alone() {
        // PID 4 is always the Windows "System" process: the name doesn't match, so nothing happens
        assert_eq!(close_app("notepad.exe", &[4]), "notepad had already closed.");
        assert_eq!(close_app("notepad.exe", &[0xFFFF_FFF0]), "notepad had already closed.");
    }

    #[test]
    fn bad_power_mode_is_reported_not_applied() {
        assert!(run(&Action::PowerMode("not-a-guid".into())).starts_with("Couldn't change the power mode"));
    }

    #[test]
    fn gpu_preference_without_a_running_process_explains_itself() {
        let msg = run(&Action::GpuPref { name: "ghost.exe".into(), pids: vec![0xFFFF_FFF0] });
        assert!(msg.contains("Couldn't find where ghost is installed"));
    }
}
