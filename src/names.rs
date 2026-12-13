//! Turning process names into words people understand.

const FRIENDLY: &[(&str, &str)] = &[
    // Browsers
    ("chrome.exe", "Google Chrome"),
    ("msedge.exe", "Microsoft Edge"),
    ("firefox.exe", "Firefox"),
    ("brave.exe", "Brave"),
    ("opera.exe", "Opera"),
    ("vivaldi.exe", "Vivaldi"),
    ("arc.exe", "Arc"),
    ("msedgewebview2.exe", "Edge WebView (used inside other apps)"),
    // Communication / media
    ("discord.exe", "Discord"),
    ("teams.exe", "Microsoft Teams"),
    ("ms-teams.exe", "Microsoft Teams"),
    ("zoom.exe", "Zoom"),
    ("slack.exe", "Slack"),
    ("telegram.exe", "Telegram"),
    ("whatsapp.exe", "WhatsApp"),
    ("spotify.exe", "Spotify"),
    ("outlook.exe", "Outlook"),
    ("olk.exe", "Outlook"),
    // Work / dev
    ("code.exe", "VS Code"),
    ("winword.exe", "Word"),
    ("excel.exe", "Excel"),
    ("powerpnt.exe", "PowerPoint"),
    ("notion.exe", "Notion"),
    ("obsidian.exe", "Obsidian"),
    ("node.exe", "Node.js"),
    ("python.exe", "Python"),
    ("pythonw.exe", "Python"),
    ("java.exe", "Java"),
    ("javaw.exe", "Java"),
    ("idea64.exe", "IntelliJ IDEA"),
    ("pycharm64.exe", "PyCharm"),
    ("devenv.exe", "Visual Studio"),
    ("cargo.exe", "Rust (cargo)"),
    ("rustc.exe", "Rust compiler"),
    ("docker desktop.exe", "Docker Desktop"),
    ("vmmem", "Virtual machine / WSL"),
    ("vmmemwsl", "WSL (Linux)"),
    ("photoshop.exe", "Photoshop"),
    ("adobe premiere pro.exe", "Premiere Pro"),
    ("resolve.exe", "DaVinci Resolve"),
    ("obs64.exe", "OBS Studio"),
    // Gaming
    ("steam.exe", "Steam"),
    ("steamwebhelper.exe", "Steam (store/browser)"),
    ("epicgameslauncher.exe", "Epic Games"),
    ("battle.net.exe", "Battle.net"),
    ("riotclientservices.exe", "Riot Client"),
    ("eadesktop.exe", "EA app"),
    ("xboxpcapp.exe", "Xbox app"),
    ("gamebar.exe", "Xbox Game Bar"),
    // Windows itself
    ("msmpeng.exe", "Windows Security (antivirus scan)"),
    ("mpdefendercoreservice.exe", "Windows Security"),
    ("tiworker.exe", "Windows Update (installing)"),
    ("trustedinstaller.exe", "Windows Update (installing)"),
    ("mousocoreworker.exe", "Windows Update"),
    ("usocoreworker.exe", "Windows Update"),
    ("wuauclt.exe", "Windows Update"),
    ("searchindexer.exe", "Windows Search (indexing files)"),
    ("searchhost.exe", "Windows Search"),
    ("mssense.exe", "Microsoft Defender for Endpoint"),
    ("onedrive.exe", "OneDrive (syncing files)"),
    ("explorer.exe", "File Explorer / taskbar"),
    ("dwm.exe", "Desktop Window Manager (draws the screen)"),
    ("svchost.exe", "Windows services"),
    ("system", "Windows core (drivers)"),
    ("memory compression", "Windows memory compression"),
    ("registry", "Windows registry"),
    ("audiodg.exe", "Windows audio"),
    ("wmiprvse.exe", "Windows management (WMI)"),
    ("compattelrunner.exe", "Windows compatibility telemetry"),
    ("widgets.exe", "Windows Widgets"),
    ("phoneexperiencehost.exe", "Phone Link"),
    // Laptop vendors / drivers
    ("armourycrate.exe", "ASUS Armoury Crate"),
    ("armourycrate.service.exe", "ASUS Armoury Crate service"),
    ("armourycratecontrolinterface.exe", "ASUS Armoury Crate"),
    ("asusoptimization.exe", "ASUS Optimization"),
    ("ghelper.exe", "G-Helper"),
    ("nvidia overlay.exe", "NVIDIA Overlay"),
    ("nvidia app.exe", "NVIDIA app"),
    ("nvcontainer.exe", "NVIDIA service"),
    ("radeonsoftware.exe", "AMD Software"),
    ("thermcheck.exe", "ThermCheck"),
];

/// Windows' own background work: explain it, never offer to kill it.
const SYSTEM_BUSY: &[(&str, &str)] = &[
    ("msmpeng.exe", "This is the built-in antivirus scanning files. It usually finishes within 10-30 minutes."),
    ("mpdefendercoreservice.exe", "This is the built-in antivirus. It usually calms down within a few minutes."),
    (
        "tiworker.exe",
        "Windows is installing updates. Keep the computer on and plugged in; it usually finishes in 10-30 minutes.",
    ),
    ("trustedinstaller.exe", "Windows is installing updates. Keep the computer on and plugged in and let it finish."),
    ("mousocoreworker.exe", "Windows is checking for or downloading updates. This is temporary."),
    ("usocoreworker.exe", "Windows is checking for or downloading updates. This is temporary."),
    (
        "searchindexer.exe",
        "Windows is building its search index (often after many new files). It calms down by itself.",
    ),
    ("compattelrunner.exe", "Windows is collecting compatibility data. It's temporary and safe to wait out."),
    ("onedrive.exe", "OneDrive is syncing files. It slows down once everything is uploaded."),
    ("wmiprvse.exe", "Some app is asking Windows lots of system questions. Usually temporary."),
];

const BROWSERS: &[&str] =
    &["chrome.exe", "msedge.exe", "firefox.exe", "brave.exe", "opera.exe", "vivaldi.exe", "arc.exe"];

/// Never offer to close these: closing them crashes Windows or is pointless.
const PROTECTED: &[&str] = &[
    "system",
    "system idle process",
    "idle",
    "registry",
    "memory compression",
    "secure system",
    "smss.exe",
    "csrss.exe",
    "wininit.exe",
    "winlogon.exe",
    "services.exe",
    "lsass.exe",
    "lsaiso.exe",
    "svchost.exe",
    "dwm.exe",
    "explorer.exe",
    "fontdrvhost.exe",
    "sihost.exe",
    "ctfmon.exe",
    "audiodg.exe",
    "conhost.exe",
    "msmpeng.exe",
    "mpdefendercoreservice.exe",
    "tiworker.exe",
    "trustedinstaller.exe",
    "searchindexer.exe",
    "spoolsv.exe",
    "wudfhost.exe",
    "dllhost.exe",
    "runtimebroker.exe",
    "taskhostw.exe",
    "startmenuexperiencehost.exe",
    "shellexperiencehost.exe",
    "searchhost.exe",
    "textinputhost.exe",
    "mssense.exe",
    "wmiprvse.exe",
    "thermcheck.exe",
];

pub fn friendly(exe: &str) -> String {
    let low = exe.to_lowercase();
    if let Some((_, v)) = FRIENDLY.iter().find(|(k, _)| *k == low) {
        return v.to_string();
    }
    if low.ends_with(".exe") {
        exe[..exe.len() - 4].to_string()
    } else {
        exe.to_string()
    }
}

pub fn system_busy_reason(exe: &str) -> Option<&'static str> {
    let low = exe.to_lowercase();
    SYSTEM_BUSY.iter().find(|(k, _)| *k == low).map(|(_, v)| *v)
}

pub fn is_browser(exe: &str) -> bool {
    BROWSERS.contains(&exe.to_lowercase().as_str())
}

pub fn is_protected(exe: &str) -> bool {
    PROTECTED.contains(&exe.to_lowercase().as_str())
}

pub fn is_idle(exe: &str) -> bool {
    matches!(exe.to_lowercase().as_str(), "system idle process" | "idle")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn friendly_names() {
        assert_eq!(friendly("chrome.exe"), "Google Chrome");
        assert_eq!(friendly("Discord.exe"), "Discord");
        assert_eq!(friendly("someapp.exe"), "someapp");
        assert!(is_protected("svchost.exe"));
        assert!(is_browser("Chrome.exe"));
        assert!(system_busy_reason("TiWorker.exe").is_some());
    }

    #[test]
    fn names_are_case_insensitive_and_only_strip_a_trailing_exe() {
        assert_eq!(friendly("CHROME.EXE"), "Google Chrome");
        assert_eq!(friendly("tool.EXE"), "tool");
        assert_eq!(friendly("my.exe.backup"), "my.exe.backup");
        assert_eq!(friendly("vmmem"), "Virtual machine / WSL");
        assert_eq!(friendly(""), "");
    }

    #[test]
    fn protection_and_idle() {
        assert!(is_protected("SvcHost.exe") && is_protected("System") && is_protected("ThermCheck.exe"));
        assert!(!is_protected("chrome.exe"));
        assert!(is_idle("System Idle Process") && is_idle("Idle") && !is_idle("System"));
        assert!(!is_browser("explorer.exe"));
        assert!(system_busy_reason("chrome.exe").is_none());
    }

    #[test]
    fn every_system_busy_process_is_also_protected_or_harmless() {
        // things we explain instead of closing must never get a Close button
        for (exe, _) in SYSTEM_BUSY {
            let harmless =
                matches!(*exe, "onedrive.exe" | "compattelrunner.exe" | "mousocoreworker.exe" | "usocoreworker.exe");
            assert!(is_protected(exe) || harmless, "{exe}");
        }
    }

    #[test]
    fn tables_are_lower_case_so_lookups_work() {
        for (k, _) in FRIENDLY.iter().chain(SYSTEM_BUSY.iter()) {
            assert_eq!(*k, k.to_lowercase());
        }
        for k in PROTECTED.iter().chain(BROWSERS.iter()) {
            assert_eq!(*k, k.to_lowercase());
        }
    }
}
