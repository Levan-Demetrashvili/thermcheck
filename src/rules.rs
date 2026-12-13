//! The rules: raw numbers in, plain-language findings out.
//!
//! Each finding has a stable `id` so the background monitor doesn't nag about
//! the same thing twice.

use crate::names::{friendly, is_browser, is_idle, is_protected, system_busy_reason};
use crate::sampler::{AppUsage, Snapshot, SortBy};
use crate::win;

pub const RED: u8 = 3;
pub const YELLOW: u8 = 2;
pub const INFO: u8 = 1;
pub const OK: u8 = 0;

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Kill { name: String, pids: Vec<u32> },
    Open(String),
    PowerMode(String),
    GpuPref { name: String, pids: Vec<u32> },
    Restart,
}

#[derive(Clone, Debug)]
pub struct Fix {
    pub label: String,
    pub action: Action,
    /// Question shown before running; None = run right away.
    pub confirm: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Finding {
    pub id: String,
    pub severity: u8,
    pub title: String,
    pub why: String,
    pub fixes: Vec<Fix>,
}

impl Finding {
    fn new(id: impl Into<String>, severity: u8, title: impl Into<String>, why: impl Into<String>) -> Self {
        Finding { id: id.into(), severity, title: title.into(), why: why.into(), fixes: vec![] }
    }
    fn fix(mut self, f: Option<Fix>) -> Self {
        self.fixes.extend(f);
        self
    }
}

pub struct Thresholds {
    app_cpu: f32,
    ram: f32,
    browser_gb: f32,
    dgpu: f32,
    disk_busy: f32,
    drain_w: f32,
}

pub fn thresholds(sensitivity: &str) -> Thresholds {
    match sensitivity {
        "relaxed" => {
            Thresholds { app_cpu: 55.0, ram: 92.0, browser_gb: 5.0, dgpu: 35.0, disk_busy: 95.0, drain_w: 40.0 }
        }
        "strict" => Thresholds { app_cpu: 20.0, ram: 75.0, browser_gb: 2.0, dgpu: 5.0, disk_busy: 70.0, drain_w: 22.0 },
        _ => Thresholds { app_cpu: 35.0, ram: 85.0, browser_gb: 3.0, dgpu: 15.0, disk_busy: 85.0, drain_w: 30.0 },
    }
}

pub fn kill_fix(a: &AppUsage) -> Option<Fix> {
    if is_protected(&a.name) {
        return None;
    }
    let n = friendly(&a.name);
    let windows = if a.count > 1 { format!(" ({} processes)", a.count) } else { String::new() };
    Some(Fix {
        label: format!("Close {n}"),
        action: Action::Kill { name: a.name.clone(), pids: a.pids.clone() },
        confirm: Some(format!("Close {n}{windows}?\n\nAny unsaved work in {n} will be lost.")),
    })
}

fn gpu_fix(a: &AppUsage) -> Fix {
    let n = friendly(&a.name);
    Fix {
        label: format!("Make {n} use the power-saving GPU"),
        action: Action::GpuPref { name: a.name.clone(), pids: a.pids.clone() },
        confirm: Some(format!(
            "Tell Windows to run {n} on the integrated (power-saving) GPU?\n\nTakes effect the next time {n} starts."
        )),
    }
}

fn open_fix(label: &str, uri: &str) -> Option<Fix> {
    Some(Fix { label: label.into(), action: Action::Open(uri.into()), confirm: None })
}

fn mode_fix(label: &str, guid: &str) -> Option<Fix> {
    Some(Fix { label: label.into(), action: Action::PowerMode(guid.into()), confirm: None })
}

pub fn check(s: &Snapshot, sensitivity: &str) -> Vec<Finding> {
    let t = thresholds(sensitivity);
    let mut f: Vec<Finding> = Vec::new();
    let apps = s.top(SortBy::Cpu, 12);

    // --- Windows' own background work (explain, don't kill) ------------------
    let mut busy_system: Vec<&str> = vec![];
    for a in &apps {
        if let Some(reason) = system_busy_reason(&a.name) {
            if a.cpu > 12.0 {
                busy_system.push(&a.name);
                f.push(Finding::new(
                    format!("system:{}", a.name),
                    YELLOW,
                    format!("{} is using {:.0}% of your processor", friendly(&a.name), a.cpu),
                    reason,
                ));
            }
        }
    }

    // --- One app hogging the CPU ---------------------------------------------
    for a in apps.iter().take(3) {
        if busy_system.contains(&a.name.as_str()) || is_idle(&a.name) || a.cpu < t.app_cpu {
            continue;
        }
        let sev = if a.cpu >= t.app_cpu + 20.0 || s.cpu_total > 85.0 { RED } else { YELLOW };
        let n = friendly(&a.name);
        let why = if is_protected(&a.name) {
            format!(
                "{n} is part of Windows, so it shouldn't be closed. This is often caused by a driver or a stuck \
                 background task; restarting the computer usually fixes it."
            )
        } else {
            "When one app uses this much of the processor, everything else waits for it, the computer heats up \
             and the fans spin faster."
                .to_string()
        };
        f.push(
            Finding::new(format!("cpu:{}", a.name), sev, format!("{n} is using {:.0}% of your processor", a.cpu), why)
                .fix(kill_fix(a)),
        );
    }
    if s.cpu_total > 90.0 && !f.iter().any(|x| x.id.starts_with("cpu:")) {
        let names: Vec<String> = apps.iter().take(3).map(|a| friendly(&a.name)).collect();
        f.push(Finding::new(
            "cpu:total",
            RED,
            format!("Your processor is {:.0}% busy", s.cpu_total),
            format!("Many things are running at once. The biggest are: {}.", names.join(", ")),
        ));
    }

    // --- Memory --------------------------------------------------------------
    if s.ram_percent >= t.ram {
        let heavy = s.top(SortBy::Ram, 3);
        let names: Vec<String> =
            heavy.iter().map(|a| format!("{} ({:.1} GB)", friendly(&a.name), a.ram_mb / 1024.0)).collect();
        f.push(
            Finding::new(
                "ram:full",
                if s.ram_percent > 92.0 { RED } else { YELLOW },
                format!("Memory is {:.0}% full ({:.1} of {:.0} GB)", s.ram_percent, s.ram_used_gb, s.ram_total_gb),
                format!(
                    "Windows has started moving data to the much slower disk, so switching apps and opening tabs \
                     feels sluggish. Biggest users: {}.",
                    names.join(", ")
                ),
            )
            .fix(heavy.first().and_then(|a| kill_fix(a))),
        );
    }
    let mut browsers: Vec<&AppUsage> = s.apps.values().filter(|a| is_browser(&a.name)).collect();
    browsers.sort_by(|a, b| b.ram_mb.total_cmp(&a.ram_mb));
    for a in browsers {
        if a.ram_mb / 1024.0 >= t.browser_gb {
            let n = friendly(&a.name);
            f.push(
                Finding::new(
                    format!("browser:{}", a.name),
                    YELLOW,
                    format!("{n} is using {:.1} GB of memory", a.ram_mb / 1024.0),
                    format!(
                        "{n} runs every tab and extension as a separate process ({} right now). Close tabs you \
                         don't need, or turn on 'Memory Saver' / 'Sleeping tabs' in its settings so unused tabs \
                         stop using memory.",
                        a.count
                    ),
                )
                .fix(kill_fix(a)),
            );
        }
    }

    // --- Discrete GPU --------------------------------------------------------
    let dgpu_users: Vec<&AppUsage> =
        s.top(SortBy::DGpu, 4).into_iter().filter(|a| a.dgpu > 0.5 && !is_protected(&a.name)).collect();
    match (&s.dgpu_name, s.dgpu_util) {
        (Some(gpu_name), Some(util)) if util >= t.dgpu => {
            let who = dgpu_users.first().map(|a| friendly(&a.name)).unwrap_or_else(|| "an app".into());
            let temp = s.dgpu_temp.map(|t| format!(", {t:.0}°C")).unwrap_or_default();
            let watts = s.dgpu_power_w.map(|w| format!(", drawing {w:.0} W")).unwrap_or_default();
            let tail = if s.on_battery {
                " You're on battery, so this is draining it fast."
            } else {
                " If you're playing a game or editing video, this is expected."
            };
            let mut finding = Finding::new(
                "gpu:dgpu_busy",
                if s.on_battery { RED } else { YELLOW },
                format!("Your {gpu_name} is {util:.0}% busy{temp}{watts}"),
                format!(
                    "Most of it comes from {who}. The gaming GPU is the main reason gaming laptops and PCs get loud and \
                     hot during everyday work.{tail}"
                ),
            );
            if let Some(a) = dgpu_users.first() {
                finding.fixes.push(gpu_fix(a));
            }
            f.push(finding.fix(open_fix("Open graphics settings", "ms-settings:display-advancedgraphics")));
        }
        _ if s.dgpu_awake && s.on_battery => {
            if let Some(a) = dgpu_users.first() {
                f.push(
                    Finding::new(
                        "gpu:dgpu_awake",
                        YELLOW,
                        format!("{} is keeping your gaming GPU awake", friendly(&a.name)),
                        "Even light use stops the NVIDIA GPU from sleeping, which costs several watts of battery. \
                         Browsers, Discord and game launchers often do this.",
                    )
                    .fix(Some(gpu_fix(a))),
                );
            }
        }
        _ => {}
    }
    if s.display_on_dgpu && s.on_battery {
        f.push(Finding::new(
            "gpu:ultimate",
            RED,
            "Your screen is running on the gaming GPU (dGPU / Ultimate mode)",
            "In this mode the NVIDIA card can never sleep, which roughly halves battery life. In Armoury Crate \
             or G-Helper, switch the GPU mode to 'Standard' or 'Optimized' (it needs a restart).",
        ));
    }

    // --- Heat & throttling ---------------------------------------------------
    if let Some(perf) = s.cpu_perf {
        if s.cpu_total > 60.0 && perf < 55.0 {
            if s.on_battery || s.power_mode.as_deref() == Some(win::EFFICIENCY) {
                f.push(
                    Finding::new(
                        "heat:power_limited",
                        YELLOW,
                        "Your processor is held back to save power",
                        format!(
                            "It's running at about {perf:.0}% of its normal speed while busy. That's on purpose on \
                             battery or in 'Best power efficiency' mode. Plug in the charger or pick a faster power \
                             mode if you need full speed."
                        ),
                    )
                    .fix(mode_fix("Switch to Balanced power mode", win::BALANCED)),
                );
            } else {
                f.push(Finding::new(
                    "heat:throttling",
                    RED,
                    "Your processor is slowing itself down to cool off",
                    format!(
                        "It's busy but only running at about {perf:.0}% of its normal speed. That means it's too \
                         hot. Keep the vents clear (a laptop shouldn't sit on a bed or sofa; raising its back a little \
                         helps), and clean dust out of the vents and fans if it's been a year or more."
                    ),
                ));
            }
        }
    }
    if let Some(t) = s.dgpu_temp.filter(|t| *t >= 87.0) {
        f.push(Finding::new(
            "heat:gpu",
            RED,
            format!("Your graphics card is very hot ({t:.0}°C)"),
            "Above about 87°C it starts slowing down. Make sure the vents at the back and sides aren't blocked.",
        ));
    }
    if let Some(t) = s.board_temp_c.filter(|t| *t >= 85.0) {
        f.push(Finding::new(
            "heat:board",
            RED,
            format!("Inside the computer is very hot ({t:.0}°C)"),
            "Keep the vents clear and use it on a hard, flat surface.",
        ));
    }

    // --- Disk ----------------------------------------------------------------
    if let Some(busy) = s.disk_busy.filter(|b| *b >= t.disk_busy) {
        let heavy: Vec<String> = s
            .top(SortBy::Disk, 3)
            .into_iter()
            .filter(|a| a.disk_mbps > 1.0)
            .map(|a| format!("{} ({:.0} MB/s)", friendly(&a.name), a.disk_mbps))
            .collect();
        let who = if heavy.is_empty() { "several apps".to_string() } else { heavy.join(", ") };
        f.push(Finding::new(
            "disk:busy",
            YELLOW,
            format!("Your disk is {busy:.0}% busy"),
            format!("Apps have to wait for the disk, so things open slowly. Most of it: {who}."),
        ));
    }
    if s.disk_free_pct < 10.0 {
        f.push(
            Finding::new(
                "disk:full",
                if s.disk_free_pct < 5.0 { RED } else { YELLOW },
                format!("Drive C: is almost full ({:.0} GB free)", s.disk_free_gb),
                "Windows needs free space for memory overflow and updates; below about 10% it gets slow. Storage \
                 Sense can clear temporary files and old updates safely.",
            )
            .fix(open_fix("Open Storage settings", "ms-settings:storagesense")),
        );
    }

    // --- Battery & power mode ------------------------------------------------
    if let Some(w) = s.drain_w.filter(|w| s.on_battery && *w >= t.drain_w) {
        let hours = s
            .battery_mins_left
            .map(|m| format!(" At this rate the battery lasts about {:.1} hours.", m / 60.0))
            .unwrap_or_default();
        f.push(
            Finding::new(
                "battery:drain",
                if w >= t.drain_w + 15.0 { RED } else { YELLOW },
                format!("Battery is draining fast ({w:.0} W)"),
                format!("Normal office work on this kind of laptop uses about 10-20 W.{hours}"),
            )
            .fix(mode_fix("Switch to Best power efficiency", win::EFFICIENCY)),
        );
    }
    if s.on_battery && s.power_mode.as_deref() == Some(win::PERFORMANCE) {
        f.push(
            Finding::new(
                "battery:perf_mode",
                YELLOW,
                "You're on battery in 'Best performance' mode",
                "This mode keeps the processor at high speed and drains the battery faster.",
            )
            .fix(mode_fix("Switch to Best power efficiency", win::EFFICIENCY)),
        );
    }
    if !s.on_battery && s.power_mode.as_deref() == Some(win::EFFICIENCY) && s.cpu_total > 50.0 {
        f.push(
            Finding::new(
                "power:eff_plugged",
                INFO,
                "You're plugged in but in 'Best power efficiency' mode",
                "The processor is being held back even though you have the charger connected.",
            )
            .fix(mode_fix("Switch to Balanced", win::BALANCED)),
        );
    }
    if let Some(p) = s.battery_pct.filter(|p| s.on_battery && *p <= 15.0) {
        f.push(Finding::new(
            "battery:low",
            YELLOW,
            format!("Battery is at {p:.0}%"),
            "Windows slows things down to save power when the battery is low. Plug in the charger.",
        ));
    }

    // --- Housekeeping --------------------------------------------------------
    if s.uptime_days >= 7.0 {
        f.push(
            Finding::new(
                "system:uptime",
                INFO,
                format!("Not restarted in {:.0} days", s.uptime_days),
                "Sleep isn't the same as restarting. A restart clears memory that apps forgot to give back and \
                 finishes pending updates.",
            )
            .fix(Some(Fix {
                label: "Restart in 1 minute".into(),
                action: Action::Restart,
                confirm: Some(
                    "Restart the computer in 1 minute?\n\nSave your work first. You can cancel with: shutdown /a"
                        .into(),
                ),
            })),
        );
    }
    if s.swap_percent > 60.0 && s.ram_percent < t.ram {
        f.push(Finding::new(
            "ram:swap",
            INFO,
            "Windows has moved a lot of memory to disk",
            "Something used a lot of memory earlier. Apps you haven't used for a while may be slow to switch back \
             to. A restart clears this.",
        ));
    }
    if s.startup_apps > 8 {
        f.push(
            Finding::new(
                "system:startup",
                INFO,
                format!("{} apps start with Windows", s.startup_apps),
                "Each one slows down startup and keeps running in the background. Turn off the ones you don't need \
                 right away.",
            )
            .fix(open_fix("Open Startup apps", "ms-settings:startupapps")),
        );
    }

    // De-duplicate and sort: worst first (stable, so rule order breaks ties)
    let mut seen = std::collections::HashSet::new();
    f.retain(|x| seen.insert(x.id.clone()));
    f.sort_by_key(|x| std::cmp::Reverse(x.severity));
    f
}

/// Overall headline for a check-up: (severity, headline, sub-line).
pub fn verdict(findings: &[Finding]) -> (u8, String, String) {
    let Some(first) = findings.first() else {
        return (OK, "Everything looks normal".into(), "Nothing is slowing your computer down right now.".into());
    };
    let n = findings.iter().filter(|x| x.severity >= YELLOW).count();
    match first.severity {
        RED => (RED, "Found what's slowing you down".into(), first.title.clone()),
        YELLOW => (YELLOW, format!("{n} thing{} worth a look", if n == 1 { "" } else { "s" }), first.title.clone()),
        _ => (INFO, "Running fine".into(), "A few small tips below.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn snap() -> Snapshot {
        Snapshot {
            time: 0.0,
            cpu_total: 10.0,
            cpu_perf: Some(100.0),
            cpu_threads: 16,
            ram_percent: 40.0,
            ram_used_gb: 6.0,
            ram_total_gb: 16.0,
            swap_percent: 5.0,
            disk_busy: Some(5.0),
            disk_free_pct: 50.0,
            disk_free_gb: 200.0,
            apps: HashMap::new(),
            igpu_name: Some("AMD Radeon 780M".into()),
            igpu_util: Some(2.0),
            dgpu_name: Some("NVIDIA RTX 5060".into()),
            dgpu_util: Some(0.0),
            dgpu_awake: false,
            display_on_dgpu: false,
            dgpu_temp: None,
            dgpu_power_w: None,
            board_temp_c: Some(40.0),
            on_battery: false,
            battery_pct: Some(80.0),
            battery_mins_left: None,
            drain_w: None,
            power_mode: Some(win::BALANCED.into()),
            uptime_days: 1.0,
            startup_apps: 3,
        }
    }

    fn with_app(mut s: Snapshot, a: AppUsage) -> Snapshot {
        s.apps.insert(a.name.clone(), a);
        s
    }

    fn app(name: &str) -> AppUsage {
        AppUsage { name: name.into(), count: 1, pids: vec![99999], ..Default::default() }
    }

    fn ids(f: &[Finding]) -> Vec<String> {
        f.iter().map(|x| x.id.clone()).collect()
    }

    fn has(f: &[Finding], id: &str) -> bool {
        f.iter().any(|x| x.id == id)
    }

    fn no_kill(f: &[Finding]) -> bool {
        f.iter().all(|x| x.fixes.iter().all(|fx| !matches!(fx.action, Action::Kill { .. })))
    }

    #[test]
    fn healthy_laptop_has_no_findings() {
        assert!(check(&snap(), "normal").is_empty());
        assert_eq!(verdict(&[]).0, OK);
    }

    #[test]
    fn cpu_hog_offers_close_with_confirmation() {
        let mut s = with_app(snap(), AppUsage { cpu: 60.0, ..app("x.exe") });
        s.cpu_total = 70.0;
        let f = check(&s, "normal");
        let hog = f.iter().find(|x| x.id == "cpu:x.exe").expect("hog finding");
        assert!(matches!(hog.fixes[0].action, Action::Kill { .. }));
        assert!(hog.fixes[0].confirm.is_some());
    }

    #[test]
    fn windows_update_is_explained_not_killed() {
        let mut s = with_app(snap(), AppUsage { cpu: 40.0, ..app("TiWorker.exe") });
        s.cpu_total = 50.0;
        let f = check(&s, "normal");
        assert!(has(&f, "system:TiWorker.exe"), "{:?}", ids(&f));
        assert!(!has(&f, "cpu:TiWorker.exe"));
        assert!(no_kill(&f));
    }

    #[test]
    fn protected_process_never_gets_close_button() {
        let mut s = with_app(snap(), AppUsage { cpu: 50.0, ..app("svchost.exe") });
        s.cpu_total = 60.0;
        assert!(no_kill(&check(&s, "normal")));
    }

    #[test]
    fn browser_memory() {
        let s = with_app(snap(), AppUsage { ram_mb: 4500.0, count: 40, ..app("chrome.exe") });
        assert!(has(&check(&s, "normal"), "browser:chrome.exe"));
    }

    #[test]
    fn dgpu_on_battery_is_red_with_gpu_fix() {
        let mut s = with_app(snap(), AppUsage { dgpu: 35.0, gpu: 35.0, ..app("chrome.exe") });
        s.on_battery = true;
        s.dgpu_util = Some(40.0);
        s.dgpu_awake = true;
        let f = check(&s, "normal");
        let g = f.iter().find(|x| x.id == "gpu:dgpu_busy").unwrap();
        assert_eq!(g.severity, RED);
        assert!(matches!(g.fixes[0].action, Action::GpuPref { .. }));
    }

    #[test]
    fn system_process_on_dgpu_is_not_blamed() {
        let mut s = with_app(snap(), AppUsage { dgpu: 2.0, ..app("System") });
        s.on_battery = true;
        s.dgpu_util = Some(2.0);
        s.dgpu_awake = true;
        assert!(!has(&check(&s, "normal"), "gpu:dgpu_awake"));
    }

    #[test]
    fn ultimate_mode_on_battery() {
        let mut s = snap();
        s.on_battery = true;
        s.display_on_dgpu = true;
        assert!(has(&check(&s, "normal"), "gpu:ultimate"));
    }

    #[test]
    fn throttling_vs_power_limited() {
        let mut s = snap();
        s.cpu_total = 80.0;
        s.cpu_perf = Some(40.0);
        assert!(has(&check(&s, "normal"), "heat:throttling"));
        s.on_battery = true;
        assert!(has(&check(&s, "normal"), "heat:power_limited"));
    }

    #[test]
    fn battery_drain_and_perf_mode() {
        let mut s = snap();
        s.on_battery = true;
        s.drain_w = Some(50.0);
        s.power_mode = Some(win::PERFORMANCE.into());
        let f = check(&s, "normal");
        assert!(has(&f, "battery:drain") && has(&f, "battery:perf_mode"));
    }

    #[test]
    fn disk_full_and_uptime_sorted_worst_first() {
        let mut s = snap();
        s.disk_free_pct = 3.0;
        s.disk_free_gb = 10.0;
        s.uptime_days = 12.0;
        let f = check(&s, "normal");
        assert!(has(&f, "disk:full") && has(&f, "system:uptime"));
        let sev: Vec<u8> = f.iter().map(|x| x.severity).collect();
        let mut sorted = sev.clone();
        sorted.sort_by(|a, b| b.cmp(a));
        assert_eq!(sev, sorted);
    }

    #[test]
    fn sensitivity_changes_threshold() {
        let mut s = with_app(snap(), AppUsage { cpu: 25.0, ..app("x.exe") });
        s.cpu_total = 30.0;
        assert!(!has(&check(&s, "normal"), "cpu:x.exe"));
        assert!(has(&check(&s, "strict"), "cpu:x.exe"));
    }

    #[test]
    fn parse_engine_instance() {
        assert_eq!(
            win::parse_engine_instance("pid_1234_luid_0x00000000_0x0000D1A2_phys_0_eng_0_engtype_3D"),
            Some((1234, "luid_0x00000000_0x0000d1a2".to_string(), "3d".to_string()))
        );
        assert_eq!(win::parse_engine_instance("garbage"), None);
    }

    #[test]
    fn guid_roundtrip() {
        for g in [win::EFFICIENCY, win::BALANCED, win::PERFORMANCE] {
            assert_eq!(win::Guid::parse(g).unwrap().to_string_lower(), g);
        }
    }

    /// A laptop with a bit of everything going on, all near the thresholds.
    fn heavy() -> Snapshot {
        let mut s = snap();
        s.cpu_total = 60.0;
        s.ram_percent = 80.0;
        s.on_battery = true;
        s.dgpu_util = Some(10.0);
        s.dgpu_awake = true;
        s.drain_w = Some(26.0);
        s.disk_busy = Some(75.0);
        let s = with_app(s, AppUsage { cpu: 30.0, disk_mbps: 40.0, ..app("x.exe") });
        let s = with_app(s, AppUsage { ram_mb: 2600.0, count: 20, ..app("chrome.exe") });
        with_app(s, AppUsage { dgpu: 8.0, gpu: 8.0, ..app("Discord.exe") })
    }

    #[test]
    fn thresholds_get_stricter_and_unknown_means_normal() {
        let (r, n, st) = (thresholds("relaxed"), thresholds("normal"), thresholds("strict"));
        for (a, b, c) in [
            (r.app_cpu, n.app_cpu, st.app_cpu),
            (r.ram, n.ram, st.ram),
            (r.browser_gb, n.browser_gb, st.browser_gb),
            (r.dgpu, n.dgpu, st.dgpu),
            (r.disk_busy, n.disk_busy, st.disk_busy),
            (r.drain_w, n.drain_w, st.drain_w),
        ] {
            assert!(a > b && b > c, "{a} > {b} > {c}");
        }
        assert_eq!(thresholds("whatever").app_cpu, n.app_cpu);
    }

    #[test]
    fn stricter_sensitivity_never_reports_less() {
        let h = heavy();
        let count = |level: &str| check(&h, level).len();
        assert!(count("relaxed") <= count("normal"));
        assert!(count("normal") <= count("strict"));
        assert!(count("strict") > count("relaxed"));
    }

    #[test]
    fn finding_ids_are_unique() {
        for level in ["relaxed", "normal", "strict"] {
            let f = check(&heavy(), level);
            let mut ids = ids(&f);
            let n = ids.len();
            ids.sort();
            ids.dedup();
            assert_eq!(ids.len(), n, "{level}");
        }
    }

    #[test]
    fn risky_fixes_always_ask_first() {
        let mut s = heavy();
        s.uptime_days = 10.0;
        s.ram_percent = 95.0;
        for f in check(&s, "strict") {
            for fx in &f.fixes {
                let risky = matches!(fx.action, Action::Kill { .. } | Action::GpuPref { .. } | Action::Restart);
                assert_eq!(risky, fx.confirm.is_some(), "{} / {}", f.id, fx.label);
            }
        }
    }

    #[test]
    fn verdict_wording() {
        let f = |sev| Finding::new("x", sev, "Title", "why");
        assert_eq!(verdict(&[f(RED)]).1, "Found what's slowing you down");
        assert_eq!(verdict(&[f(RED)]).2, "Title");
        assert_eq!(verdict(&[f(YELLOW)]).1, "1 thing worth a look");
        assert_eq!(verdict(&[f(YELLOW), f(YELLOW)]).1, "2 things worth a look");
        assert_eq!(verdict(&[f(INFO)]), (INFO, "Running fine".into(), "A few small tips below.".into()));
    }

    #[test]
    fn kill_fix_wording_and_protection() {
        assert!(kill_fix(&app("svchost.exe")).is_none());
        let fx = kill_fix(&AppUsage { count: 3, ..app("chrome.exe") }).unwrap();
        assert_eq!(fx.label, "Close Google Chrome");
        assert!(fx.confirm.as_deref().unwrap().contains("(3 processes)"));
        let single = kill_fix(&app("x.exe")).unwrap();
        assert!(!single.confirm.unwrap().contains("processes"));
    }

    #[test]
    fn full_memory_names_the_biggest_users() {
        let mut s = with_app(snap(), AppUsage { ram_mb: 6000.0, ..app("Code.exe") });
        s.ram_percent = 95.0;
        let f = check(&s, "normal");
        let ram = f.iter().find(|x| x.id == "ram:full").unwrap();
        assert_eq!(ram.severity, RED);
        assert!(ram.why.contains("VS Code"));
        assert!(matches!(&ram.fixes[0].action, Action::Kill { name, .. } if name == "Code.exe"));
    }

    #[test]
    fn many_small_apps_still_explain_a_busy_processor() {
        let mut s = snap();
        for i in 0..8 {
            s = with_app(s, AppUsage { cpu: 11.0, ..app(&format!("app{i}.exe")) });
        }
        s.cpu_total = 95.0;
        assert!(has(&check(&s, "normal"), "cpu:total"));
    }

    #[test]
    fn idle_process_is_never_blamed() {
        let mut s = with_app(snap(), AppUsage { cpu: 90.0, ..app("System Idle Process") });
        s.cpu_total = 10.0;
        assert!(check(&s, "strict").iter().all(|f| !f.title.contains("Idle")));
    }

    #[test]
    fn gpu_notes_only_matter_on_battery() {
        let mut s = with_app(snap(), AppUsage { dgpu: 2.0, ..app("Discord.exe") });
        s.dgpu_awake = true;
        s.dgpu_util = Some(2.0);
        s.display_on_dgpu = true;
        let plugged = check(&s, "normal");
        assert!(!has(&plugged, "gpu:dgpu_awake") && !has(&plugged, "gpu:ultimate"));
        s.on_battery = true;
        let battery = check(&s, "normal");
        assert!(has(&battery, "gpu:dgpu_awake") && has(&battery, "gpu:ultimate"));
    }

    #[test]
    fn busy_dgpu_plugged_in_is_only_yellow() {
        let mut s = with_app(snap(), AppUsage { dgpu: 50.0, gpu: 50.0, ..app("game.exe") });
        s.dgpu_util = Some(60.0);
        s.dgpu_awake = true;
        let g = check(&s, "normal").into_iter().find(|x| x.id == "gpu:dgpu_busy").unwrap();
        assert_eq!(g.severity, YELLOW);
        assert!(g.why.contains("expected"));
    }

    #[test]
    fn heat_thresholds() {
        let mut s = snap();
        s.dgpu_temp = Some(80.0);
        s.board_temp_c = Some(70.0);
        assert!(check(&s, "normal").is_empty());
        s.dgpu_temp = Some(90.0);
        s.board_temp_c = Some(86.0);
        let f = check(&s, "normal");
        assert!(has(&f, "heat:gpu") && has(&f, "heat:board"));
    }

    #[test]
    fn low_battery_only_when_unplugged() {
        let mut s = snap();
        s.battery_pct = Some(10.0);
        assert!(!has(&check(&s, "normal"), "battery:low"));
        s.on_battery = true;
        assert!(has(&check(&s, "normal"), "battery:low"));
    }

    #[test]
    fn efficiency_mode_while_plugged_in_and_busy() {
        let mut s = snap();
        s.power_mode = Some(win::EFFICIENCY.into());
        s.cpu_total = 60.0;
        let f = check(&s, "normal");
        let e = f.iter().find(|x| x.id == "power:eff_plugged").unwrap();
        assert_eq!(e.fixes[0].action, Action::PowerMode(win::BALANCED.into()));
    }

    #[test]
    fn startup_apps_and_swap_tips() {
        let mut s = snap();
        s.startup_apps = 8;
        assert!(!has(&check(&s, "normal"), "system:startup"));
        s.startup_apps = 9;
        s.swap_percent = 70.0;
        let f = check(&s, "normal");
        assert!(has(&f, "system:startup") && has(&f, "ram:swap"));
        // when memory is actually full, the swap tip is replaced by the real problem
        s.ram_percent = 95.0;
        let f = check(&s, "normal");
        assert!(has(&f, "ram:full") && !has(&f, "ram:swap"));
    }

    #[test]
    fn busy_disk_names_who_is_using_it() {
        let mut s = with_app(snap(), AppUsage { disk_mbps: 120.0, ..app("OneDrive.exe") });
        s.disk_busy = Some(99.0);
        let d = check(&s, "normal").into_iter().find(|x| x.id == "disk:busy").unwrap();
        assert!(d.why.contains("OneDrive") && d.why.contains("120 MB/s"));
    }

    #[test]
    fn small_drain_is_fine_big_drain_is_red() {
        let mut s = snap();
        s.on_battery = true;
        s.drain_w = Some(15.0);
        assert!(!has(&check(&s, "normal"), "battery:drain"));
        s.drain_w = Some(60.0);
        let d = check(&s, "normal").into_iter().find(|x| x.id == "battery:drain").unwrap();
        assert_eq!(d.severity, RED);
    }
}
