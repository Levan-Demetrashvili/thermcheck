//! Settings (JSON) and history (JSON lines), stored in %APPDATA%\ThermCheck.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::rules::{Finding, YELLOW};
use crate::sampler::Snapshot;

pub fn data_dir() -> PathBuf {
    let base = std::env::var("APPDATA").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from("."));
    let dir = base.join("ThermCheck");
    let _ = fs::create_dir_all(&dir);
    dir
}

pub fn settings_path() -> PathBuf {
    data_dir().join("settings.json")
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    /// Background checks while minimized to the tray
    pub monitor: bool,
    pub check_minutes: u32,
    pub notify: bool,
    /// 3 = only red, 2 = red + yellow
    pub notify_level: u8,
    /// relaxed / normal / strict
    pub sensitivity: String,
    pub close_to_tray: bool,
    /// system / light / dark
    pub appearance: String,
    pub keep_days: u32,
    /// GPU tuning levels that failed on this computer (see `tune::is_blocked`)
    pub gpu_failed: Vec<String>,
    /// GPU tuning level on trial right now. Still here at the next start = the computer crashed.
    pub gpu_trial: Option<String>,
    /// Settings format; files without it predate the 15-minute default.
    #[serde(default)]
    pub version: u32,
}

const SETTINGS_VERSION: u32 = 2;

impl Default for Settings {
    fn default() -> Self {
        Settings {
            version: SETTINGS_VERSION,
            monitor: true,
            check_minutes: 15,
            notify: true,
            notify_level: 3,
            sensitivity: "normal".into(),
            close_to_tray: true,
            appearance: "system".into(),
            keep_days: 14,
            gpu_failed: vec![],
            gpu_trial: None,
        }
    }
}

impl Settings {
    pub fn load() -> Self {
        Self::load_from(&settings_path())
    }

    /// Load (and upgrade, saving the upgrade) settings from a file.
    pub fn load_from(path: &std::path::Path) -> Self {
        let text = fs::read_to_string(path).ok();
        let (s, migrated) = Self::parse(text.as_deref());
        if migrated {
            s.save_logged(path);
        }
        s
    }

    /// Parse settings JSON, upgrading older files. Returns (settings, was_upgraded).
    pub fn parse(text: Option<&str>) -> (Self, bool) {
        let Some(mut s) = text.and_then(|t| serde_json::from_str::<Settings>(t).ok()) else {
            return (Settings::default(), false);
        };
        if s.version >= SETTINGS_VERSION {
            return (s, false);
        }
        // The old default was a check every 3 minutes; move it to the new 15-minute default.
        if s.check_minutes == 3 {
            s.check_minutes = 15;
        }
        s.version = SETTINGS_VERSION;
        (s, true)
    }

    pub fn block_gpu_level(&mut self, id: &str) {
        if !self.gpu_failed.iter().any(|f| f == id) {
            self.gpu_failed.push(id.to_string());
        }
    }

    /// A trial that never finished means the computer or the app crashed during
    /// it: block that level. Returns true if that happened.
    pub fn block_crashed_gpu_trial(&mut self) -> bool {
        let Some(id) = self.gpu_trial.take() else { return false };
        self.block_gpu_level(&id);
        true
    }

    /// Remember on disk that a trial is about to start. On an error the trial must
    /// not start: a crash during it would go unnoticed.
    pub fn begin_gpu_trial(&mut self, id: &str, path: &Path) -> io::Result<()> {
        self.gpu_trial = Some(id.into());
        let saved = self.save_to(path);
        if saved.is_err() {
            self.gpu_trial = None;
        }
        saved
    }

    /// Tuning ended and the app is still here to say so: forget the trial, and
    /// block the level if it was at fault.
    pub fn end_gpu_tuning(&mut self, block: Option<&str>, path: &Path) {
        let was_trial = self.gpu_trial.take().is_some();
        if let Some(id) = block {
            self.block_gpu_level(id);
        }
        if was_trial || block.is_some() {
            self.save_logged(path);
        }
    }

    pub fn save(&self) {
        self.save_logged(&settings_path());
    }

    /// For saves where carrying on is fine if the disk refuses.
    fn save_logged(&self, path: &Path) {
        if let Err(e) = self.save_to(path) {
            crate::log::error(&format!("couldn't save settings: {e}"));
        }
    }

    /// Write atomically: a temp file renamed over the old one, so a crash
    /// mid-write never leaves a half-written settings file.
    pub fn save_to(&self, path: &Path) -> io::Result<()> {
        let tmp = path.with_extension("json.tmp");
        let json = serde_json::to_string_pretty(self)?;
        // Flushed to the disk itself, so it survives the computer freezing right after
        let mut f = File::create(&tmp)?;
        f.write_all(json.as_bytes())?;
        f.sync_all()?;
        drop(f); // Windows won't rename an open file
        fs::rename(&tmp, path)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Sample {
    pub t: f64,
    pub cpu: f32,
    pub ram: f32,
    pub dgpu: f32,
    pub temp: Option<f32>,
    pub on_battery: bool,
    pub drain_w: Option<f32>,
    pub top_app: String,
    /// How much of the processor `top_app` used (%). 0 in samples saved before this existed.
    #[serde(default)]
    pub top_cpu: f32,
}

/// An app's share of the work over a period of history.
#[derive(Clone, Debug, PartialEq)]
pub struct BusyApp {
    pub name: String,
    /// Minutes it was the busiest app
    pub minutes: u32,
    /// Its average processor use during those minutes (%)
    pub avg_cpu: f32,
}

/// Minutes where the busiest app used less than this are "nothing was busy".
const BUSY_MIN_CPU: f32 = 3.0;

/// Rank apps by total processor work (cpu% × minutes) while they were the
/// busiest app. Deterministic: ties are broken by name, so the result never
/// flickers between redraws.
pub fn busiest_apps<'a>(samples: impl IntoIterator<Item = &'a Sample>, n: usize) -> Vec<BusyApp> {
    let mut work: std::collections::BTreeMap<&str, (f32, u32)> = Default::default();
    for s in samples {
        if s.top_app.is_empty() || s.top_cpu < BUSY_MIN_CPU {
            continue;
        }
        let e = work.entry(s.top_app.as_str()).or_default();
        e.0 += s.top_cpu;
        e.1 += 1;
    }
    let mut v: Vec<(&str, f32, u32)> = work.into_iter().map(|(k, (w, m))| (k, w, m)).collect();
    v.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    v.into_iter()
        .take(n)
        .map(|(name, w, m)| BusyApp { name: name.to_string(), minutes: m, avg_cpu: w / m as f32 })
        .collect()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Event {
    pub t: f64,
    pub id: String,
    pub severity: u8,
    pub title: String,
    pub why: String,
}

/// Samples (one a minute) and recorded problems. Kept in memory and appended
/// to JSON-lines files so nothing is lost if the app is killed.
pub struct History {
    dir: PathBuf,
    pub samples: Vec<Sample>,
    pub events: Vec<Event>,
}

fn read_lines<T: for<'de> Deserialize<'de>>(path: &PathBuf) -> Vec<T> {
    let Ok(f) = File::open(path) else { return vec![] };
    BufReader::new(f).lines().map_while(Result::ok).filter_map(|l| serde_json::from_str(&l).ok()).collect()
}

fn append_line<T: Serialize>(path: &PathBuf, item: &T) {
    if let (Ok(mut f), Ok(line)) =
        (OpenOptions::new().create(true).append(true).open(path), serde_json::to_string(item))
    {
        let _ = writeln!(f, "{line}");
    }
}

fn rewrite<T: Serialize>(path: &PathBuf, items: &[T]) {
    let tmp = path.with_extension("tmp");
    if let Ok(mut f) = File::create(&tmp) {
        for i in items {
            if let Ok(line) = serde_json::to_string(i) {
                let _ = writeln!(f, "{line}");
            }
        }
        drop(f);
        let _ = fs::rename(&tmp, path);
    }
}

impl History {
    pub fn load() -> Self {
        Self::load_from(data_dir())
    }

    pub fn load_from(dir: PathBuf) -> Self {
        let samples = read_lines(&dir.join("samples.jsonl"));
        let events = read_lines(&dir.join("events.jsonl"));
        History { dir, samples, events }
    }

    pub fn add_sample(&mut self, s: &Snapshot, top_app: String, top_cpu: f32) {
        let sample = Sample {
            t: s.time,
            cpu: s.cpu_total,
            ram: s.ram_percent,
            dgpu: s.dgpu_util.unwrap_or(0.0),
            temp: s.dgpu_temp.or(s.board_temp_c),
            on_battery: s.on_battery,
            drain_w: s.drain_w,
            top_app,
            top_cpu,
        };
        append_line(&self.dir.join("samples.jsonl"), &sample);
        self.samples.push(sample);
    }

    /// Store yellow/red findings unless the same one was stored within `repeat_after` seconds.
    /// Returns the ones that were new.
    pub fn record(&mut self, findings: &[Finding], now: f64, repeat_after: f64) -> Vec<Finding> {
        let mut new = vec![];
        for f in findings.iter().filter(|f| f.severity >= YELLOW) {
            let last = self.events.iter().rev().find(|e| e.id == f.id).map(|e| e.t);
            if last.is_none_or(|t| now - t > repeat_after) {
                let e = Event {
                    t: now,
                    id: f.id.clone(),
                    severity: f.severity,
                    title: f.title.clone(),
                    why: f.why.clone(),
                };
                append_line(&self.dir.join("events.jsonl"), &e);
                self.events.push(e);
                new.push(f.clone());
            }
        }
        new
    }

    pub fn prune(&mut self, keep_days: u32, now: f64) {
        let cutoff = now - keep_days as f64 * 86400.0;
        let (ns, ne) = (self.samples.len(), self.events.len());
        self.samples.retain(|s| s.t >= cutoff);
        self.events.retain(|e| e.t >= cutoff);
        if self.samples.len() != ns {
            rewrite(&self.dir.join("samples.jsonl"), &self.samples);
        }
        if self.events.len() != ne {
            rewrite(&self.dir.join("events.jsonl"), &self.events);
        }
    }

    pub fn clear(&mut self) {
        self.samples.clear();
        self.events.clear();
        let _ = fs::remove_file(self.dir.join("samples.jsonl"));
        let _ = fs::remove_file(self.dir.join("events.jsonl"));
    }
}

// --- Start with Windows ------------------------------------------------------
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_NAME: &str = "ThermCheck";

pub fn get_autostart() -> bool {
    use winreg::{enums::HKEY_CURRENT_USER, RegKey};
    RegKey::predef(HKEY_CURRENT_USER).open_subkey(RUN_KEY).and_then(|k| k.get_value::<String, _>(RUN_NAME)).is_ok()
}

pub fn set_autostart(enabled: bool) -> std::io::Result<()> {
    use winreg::{enums::*, RegKey};
    let key = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(RUN_KEY, KEY_SET_VALUE)?;
    if enabled {
        let exe = std::env::current_exe()?;
        key.set_value(RUN_NAME, &format!("\"{}\" --tray", exe.display()))
    } else {
        match key.delete_value(RUN_NAME) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::{Finding, RED};

    #[test]
    fn history_dedupes_and_persists() {
        let dir = std::env::temp_dir().join(format!("ld-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let f = Finding { id: "x".into(), severity: RED, title: "t".into(), why: "w".into(), fixes: vec![] };
        let mut h = History::load_from(dir.clone());
        assert_eq!(h.record(std::slice::from_ref(&f), 1000.0, 1800.0).len(), 1);
        assert_eq!(h.record(std::slice::from_ref(&f), 1100.0, 1800.0).len(), 0); // too soon
        assert_eq!(h.record(std::slice::from_ref(&f), 3000.0, 1800.0).len(), 1);
        let h2 = History::load_from(dir.clone());
        assert_eq!(h2.events.len(), 2);
        let mut h3 = h2;
        h3.prune(1, 3000.0 + 86400.0 - 1500.0);
        assert_eq!(h3.events.len(), 1);
        assert_eq!(History::load_from(dir.clone()).events.len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_tolerate_missing_fields() {
        let s: Settings = serde_json::from_str(r#"{"monitor": false}"#).unwrap();
        assert!(!s.monitor);
        assert_eq!(s.check_minutes, 15);
    }

    #[test]
    fn crashed_gpu_trial_blocks_that_level() {
        let mut s = Settings::default();
        assert!(!s.block_crashed_gpu_trial());
        for _ in 0..2 {
            s.gpu_trial = Some("undervolt-medium".into());
            assert!(s.block_crashed_gpu_trial());
        }
        assert_eq!((s.gpu_trial, s.gpu_failed), (None, vec!["undervolt-medium".to_string()]));
    }

    #[test]
    fn a_trial_that_cannot_be_remembered_is_refused() {
        // the folder doesn't exist, so the save fails
        let path = std::env::temp_dir().join(format!("ld-missing-{}", std::process::id())).join("settings.json");
        let mut s = Settings::default();
        assert!(s.begin_gpu_trial("undervolt-light", &path).is_err());
        assert_eq!(s, Settings::default(), "nothing started, so nothing to remember");
    }

    #[test]
    fn rename_failure_refuses_a_trial_even_when_the_temp_file_can_be_written() {
        let dir = temp_dir("trial-rename-failure");
        let path = dir.join("settings.json");
        fs::create_dir(&path).unwrap();
        fs::write(path.join("sentinel"), "original").unwrap();
        let mut s = Settings::default();

        assert!(s.begin_gpu_trial("undervolt-light", &path).is_err());
        assert!(path.with_extension("json.tmp").is_file(), "fixture must reach the rename step");
        assert_eq!(s, Settings::default());
        assert_eq!(fs::read_to_string(path.join("sentinel")).unwrap(), "original");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_fault_after_the_trial_marker_is_cleared_still_blocks_the_level_on_disk() {
        let dir = temp_dir("kept-tuning-fault");
        let path = dir.join("settings.json");
        let mut s = Settings { check_minutes: 30, ..Settings::default() };

        s.begin_gpu_trial("overvolt-light", &path).unwrap();
        s.end_gpu_tuning(None, &path); // The user kept the trial, so it is no longer pending.
        let kept = Settings::load_from(&path);
        assert_eq!(kept.gpu_trial, None);
        assert!(kept.gpu_failed.is_empty());

        s.end_gpu_tuning(Some("overvolt-light"), &path);
        let saved = Settings::load_from(&path);
        assert_eq!(saved.gpu_trial, None);
        assert_eq!(saved.gpu_failed, ["overvolt-light"]);
        assert_eq!(saved.check_minutes, 30);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn default_check_is_every_15_minutes() {
        assert_eq!(Settings::default().check_minutes, 15);
        assert_eq!(Settings::parse(None), (Settings::default(), false));
    }

    #[test]
    fn old_settings_move_from_3_to_15_minutes_once() {
        // Old file with the old default -> upgraded
        let (s, migrated) = Settings::parse(Some(r#"{"check_minutes": 3, "notify": false}"#));
        assert!(migrated);
        assert_eq!(s.check_minutes, 15);
        assert!(!s.notify, "other choices are kept");
        // Old file where the user picked something else -> kept
        let (s, _) = Settings::parse(Some(r#"{"check_minutes": 5}"#));
        assert_eq!(s.check_minutes, 5);
        // New file where the user deliberately picked 3 -> kept
        let (s, migrated) = Settings::parse(Some(r#"{"check_minutes": 3, "version": 2}"#));
        assert!(!migrated);
        assert_eq!(s.check_minutes, 3);
    }

    fn sample(t: f64, app: &str, cpu: f32) -> Sample {
        Sample {
            t,
            cpu,
            ram: 0.0,
            dgpu: 0.0,
            temp: None,
            on_battery: false,
            drain_w: None,
            top_app: app.into(),
            top_cpu: cpu,
        }
    }

    #[test]
    fn busiest_apps_is_stable_and_weighted() {
        let samples = vec![
            sample(0.0, "Brave", 40.0),
            sample(60.0, "Discord", 5.0),
            sample(120.0, "Discord", 5.0),
            sample(180.0, "Windows audio", 0.3), // idle minute: ignored
            sample(240.0, "Windows audio", 0.4),
            sample(300.0, "Windows audio", 0.2),
            sample(360.0, "VS Code", 10.0),
            sample(420.0, "Steam", 10.0), // ties with VS Code on work
        ];
        let top = busiest_apps(&samples, 3);
        let names: Vec<&str> = top.iter().map(|b| b.name.as_str()).collect();
        // Discord, Steam and VS Code all did 10 units of work: ties go alphabetically
        assert_eq!(names, ["Brave", "Discord", "Steam"]);
        // same answer every time (no HashMap ordering)
        for _ in 0..50 {
            assert_eq!(busiest_apps(&samples, 3), top);
        }
        assert_eq!(top[1].minutes, 2);
        assert!(busiest_apps(&[sample(0.0, "x", 0.5)], 3).is_empty());
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ld-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn settings_save_and_load_round_trip() {
        let dir = temp_dir("settings");
        let path = dir.join("settings.json");
        let s = Settings { check_minutes: 30, sensitivity: "strict".into(), notify: false, ..Settings::default() };
        s.save_to(&path).unwrap();
        assert_eq!(Settings::load_from(&path), s);
        assert!(!path.with_extension("json.tmp").exists(), "temp file is renamed away");
        // a missing or broken file falls back to defaults
        assert_eq!(Settings::load_from(&dir.join("missing.json")), Settings::default());
        fs::write(&path, "{ not json").unwrap();
        assert_eq!(Settings::load_from(&path), Settings::default());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn old_settings_file_is_upgraded_on_disk() {
        let dir = temp_dir("upgrade");
        let path = dir.join("settings.json");
        fs::write(&path, r#"{"check_minutes": 3}"#).unwrap();
        assert_eq!(Settings::load_from(&path).check_minutes, 15);
        let on_disk: Settings = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!((on_disk.check_minutes, on_disk.version), (15, SETTINGS_VERSION));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn history_skips_corrupt_lines() {
        let dir = temp_dir("corrupt");
        fs::write(
            dir.join("samples.jsonl"),
            "garbage\n{\"t\":1.0,\"cpu\":5.0,\"ram\":1.0,\"dgpu\":0.0,\"temp\":null,\"on_battery\":false,\"drain_w\":null,\"top_app\":\"A\"}\n{\"t\":\n",
        )
        .unwrap();
        let h = History::load_from(dir.clone());
        assert_eq!(h.samples.len(), 1);
        assert_eq!(h.samples[0].top_cpu, 0.0, "old samples default top_cpu to 0");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn history_ignores_tips_and_clear_removes_files() {
        let dir = temp_dir("clear");
        let mut h = History::load_from(dir.clone());
        let tip = Finding {
            id: "tip".into(),
            severity: crate::rules::INFO,
            title: "t".into(),
            why: "w".into(),
            fixes: vec![],
        };
        assert!(h.record(&[tip], 10.0, 1800.0).is_empty());
        let snap = crate::ui::tests_support::demo_snapshot();
        h.add_sample(&snap, "Brave".into(), 20.0);
        assert!(dir.join("samples.jsonl").exists());
        h.clear();
        assert!(h.samples.is_empty() && !dir.join("samples.jsonl").exists());
        assert!(History::load_from(dir.clone()).samples.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn busiest_apps_edge_cases() {
        assert!(busiest_apps(&[], 3).is_empty());
        let s = vec![sample(0.0, "A", 10.0), sample(60.0, "B", 50.0), sample(120.0, "", 90.0)];
        let top = busiest_apps(&s, 1);
        assert_eq!(top.len(), 1);
        assert_eq!(top[0], BusyApp { name: "B".into(), minutes: 1, avg_cpu: 50.0 });
    }

    #[test]
    fn prune_keeps_recent_entries() {
        let dir = temp_dir("prune");
        let mut h = History::load_from(dir.clone());
        let mut snap = crate::ui::tests_support::demo_snapshot();
        for days_ago in [20.0, 10.0, 1.0] {
            snap.time = 100.0 * 86400.0 - days_ago * 86400.0;
            h.add_sample(&snap, "A".into(), 5.0);
        }
        h.prune(14, 100.0 * 86400.0);
        assert_eq!(h.samples.len(), 2);
        assert_eq!(History::load_from(dir.clone()).samples.len(), 2, "pruning is saved");
        let _ = fs::remove_dir_all(&dir);
    }
}
