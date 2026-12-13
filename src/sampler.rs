//! Collects a snapshot of what the computer is doing right now.
//!
//! One Sampler is reused: per-process CPU and disk numbers are differences
//! between two consecutive calls to `sample()`.

use std::collections::HashMap;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use sysinfo::{Disks, ProcessRefreshKind, ProcessesToUpdate, System};

use crate::names;
use crate::win::{self, Adapter, CounterSet};

#[derive(Clone, Debug, Default)]
pub struct AppUsage {
    pub name: String,
    /// % of the whole processor (0-100)
    pub cpu: f32,
    pub ram_mb: f32,
    pub count: u32,
    pub pids: Vec<u32>,
    /// % of the busiest GPU engine, summed over the app's processes
    pub gpu: f32,
    /// same, on the discrete (NVIDIA) GPU only
    pub dgpu: f32,
    pub disk_mbps: f32,
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub time: f64,
    pub cpu_total: f32,
    /// % of nominal clock; >100 boosting, low = slowed down
    pub cpu_perf: Option<f32>,
    pub cpu_threads: usize,
    pub ram_percent: f32,
    pub ram_used_gb: f32,
    pub ram_total_gb: f32,
    pub swap_percent: f32,
    pub disk_busy: Option<f32>,
    pub disk_free_pct: f32,
    pub disk_free_gb: f32,
    pub apps: HashMap<String, AppUsage>,
    pub igpu_name: Option<String>,
    pub igpu_util: Option<f32>,
    pub dgpu_name: Option<String>,
    pub dgpu_util: Option<f32>,
    pub dgpu_awake: bool,
    pub display_on_dgpu: bool,
    pub dgpu_temp: Option<f32>,
    pub dgpu_power_w: Option<f32>,
    pub board_temp_c: Option<f32>,
    pub on_battery: bool,
    pub battery_pct: Option<f32>,
    pub battery_mins_left: Option<f32>,
    pub drain_w: Option<f32>,
    pub power_mode: Option<String>,
    pub uptime_days: f32,
    pub startup_apps: u32,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum SortBy {
    Cpu,
    Ram,
    Gpu,
    DGpu,
    Disk,
}

impl Snapshot {
    pub fn top(&self, by: SortBy, n: usize) -> Vec<&AppUsage> {
        let key = |a: &AppUsage| match by {
            SortBy::Cpu => a.cpu,
            SortBy::Ram => a.ram_mb,
            SortBy::Gpu => a.gpu,
            SortBy::DGpu => a.dgpu,
            SortBy::Disk => a.disk_mbps,
        };
        let mut v: Vec<&AppUsage> = self.apps.values().filter(|a| !names::is_idle(&a.name)).collect();
        v.sort_by(|a, b| key(b).total_cmp(&key(a)));
        v.truncate(n);
        v
    }
}

pub fn now_secs() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

pub struct Sampler {
    sys: System,
    disks: Disks,
    counters: Option<CounterSet>,
    dgpu: Option<Adapter>,
    igpu: Option<Adapter>,
    own_pid: u32,
    last_sample: Instant,
    slow_at: Option<Instant>,
    slow_drain: Option<f32>,
    slow_mode: Option<String>,
    slow_startup: u32,
}

impl Sampler {
    pub fn new() -> Self {
        let counters = CounterSet::new(&[
            ("engine", r"\GPU Engine(*)\Utilization Percentage"),
            ("perf", r"\Processor Information(_Total)\% Processor Performance"),
            ("disk_idle", r"\PhysicalDisk(_Total)\% Idle Time"),
            ("thermal", r"\Thermal Zone Information(*)\Temperature"),
        ]);
        let adapters = win::list_adapters();
        let mut s = Sampler {
            sys: System::new(),
            disks: Disks::new_with_refreshed_list(),
            counters,
            dgpu: adapters.iter().find(|a| a.is_discrete()).cloned(),
            igpu: adapters.iter().find(|a| !a.is_discrete()).cloned(),
            own_pid: std::process::id(),
            last_sample: Instant::now(),
            slow_at: None,
            slow_drain: None,
            slow_mode: None,
            slow_startup: 0,
        };
        s.refresh_processes();
        s.sys.refresh_cpu_usage();
        s
    }

    fn refresh_processes(&mut self) {
        self.sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing().with_cpu().with_memory().with_disk_usage(),
        );
    }

    /// Slow-changing values (power mode, startup apps, drain), at most every 30 s.
    fn refresh_slow(&mut self, on_battery: bool, force: bool) {
        if !force && self.slow_at.is_some_and(|t| t.elapsed().as_secs() < 30) {
            return;
        }
        self.slow_at = Some(Instant::now());
        self.slow_mode = win::get_power_mode();
        self.slow_startup = count_startup_apps();
        self.slow_drain = if on_battery { win::battery_drain_watts() } else { None };
    }

    pub fn sample(&mut self, force_slow: bool) -> Snapshot {
        let elapsed = self.last_sample.elapsed().as_secs_f32().max(0.2);
        self.last_sample = Instant::now();
        if let Some(c) = &self.counters {
            c.collect();
        }
        self.sys.refresh_cpu_usage();
        self.sys.refresh_memory();
        self.refresh_processes();
        let threads = self.sys.cpus().len().max(1);

        let mut apps: HashMap<String, AppUsage> = HashMap::new();
        let mut pid_to_app: HashMap<u32, String> = HashMap::new();
        for (pid, p) in self.sys.processes() {
            let pid = pid.as_u32();
            if pid == self.own_pid {
                continue; // don't report ThermCheck itself
            }
            let name = p.name().to_string_lossy().to_string();
            let name = if name.is_empty() { "unknown".to_string() } else { name };
            let a = apps.entry(name.clone()).or_insert_with(|| AppUsage { name: name.clone(), ..Default::default() });
            a.cpu += p.cpu_usage() / threads as f32;
            a.ram_mb += p.memory() as f32 / 1_048_576.0;
            a.count += 1;
            a.pids.push(pid);
            let du = p.disk_usage();
            a.disk_mbps += (du.read_bytes + du.written_bytes) as f32 / elapsed / 1_048_576.0;
            pid_to_app.insert(pid, name);
        }

        // GPU: per adapter take the busiest engine type (what Task Manager shows)
        let mut per_engine: HashMap<(String, String), f32> = HashMap::new();
        let mut per_pid: HashMap<(u32, String), HashMap<String, f32>> = HashMap::new();
        if let Some(c) = &self.counters {
            for (inst, val) in c.read("engine") {
                if let Some((pid, luid, etype)) = win::parse_engine_instance(&inst) {
                    *per_engine.entry((luid.clone(), etype.clone())).or_default() += val as f32;
                    *per_pid.entry((pid, luid)).or_default().entry(etype).or_default() += val as f32;
                }
            }
        }
        let adapter_util = |ad: &Option<Adapter>| -> Option<f32> {
            let ad = ad.as_ref()?;
            let max = per_engine.iter().filter(|((l, _), _)| *l == ad.luid_key).map(|(_, v)| *v).fold(0.0f32, f32::max);
            Some(max.min(100.0))
        };

        let dgpu_luid = self.dgpu.as_ref().map(|a| a.luid_key.clone());
        let mut display_on_dgpu = false;
        for ((pid, luid), engines) in &per_pid {
            let Some(name) = pid_to_app.get(pid) else { continue };
            let busiest = engines.values().copied().fold(0.0f32, f32::max);
            if let Some(a) = apps.get_mut(name) {
                a.gpu += busiest;
                if dgpu_luid.as_deref() == Some(luid.as_str()) {
                    a.dgpu += busiest;
                    if name.eq_ignore_ascii_case("dwm.exe") && busiest > 0.05 {
                        display_on_dgpu = true;
                    }
                }
            }
        }
        // No integrated GPU visible at all = laptop is in dGPU-only ("Ultimate") mode
        if self.dgpu.is_some() && self.igpu.is_none() {
            display_on_dgpu = true;
        }
        let dgpu_util = adapter_util(&self.dgpu);
        let dgpu_awake = self.dgpu.is_some() && dgpu_util.unwrap_or(0.0) > 0.5;
        let nv = if dgpu_awake && self.dgpu.as_ref().is_some_and(|a| a.vendor == "NVIDIA") {
            win::nvidia_details()
        } else {
            None
        };

        let (board_temp, cpu_perf, disk_busy) = match &self.counters {
            Some(c) => {
                let t = c.read("thermal").values().copied().fold(f64::MIN, f64::max) - 273.15;
                let board = (10.0..120.0).contains(&t).then_some(t as f32);
                let idle = c.read_one("disk_idle");
                (board, c.read_one("perf").map(|v| v as f32), idle.map(|i| (100.0 - i.min(100.0)).max(0.0) as f32))
            }
            None => (None, None, None),
        };

        let bat = win::battery();
        self.refresh_slow(bat.on_battery, force_slow);

        let total = self.sys.total_memory() as f32;
        let avail = self.sys.available_memory() as f32;
        let swap_total = self.sys.total_swap() as f32;
        self.disks.refresh(true);
        let sys_drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into()).to_uppercase();
        let (free, size) = self
            .disks
            .list()
            .iter()
            .find(|d| d.mount_point().to_string_lossy().to_uppercase().starts_with(&sys_drive))
            .map(|d| (d.available_space() as f32, d.total_space() as f32))
            .unwrap_or((1.0, 1.0));
        let gb = 1024.0f32 * 1024.0 * 1024.0;

        Snapshot {
            time: now_secs(),
            cpu_total: self.sys.global_cpu_usage(),
            cpu_perf,
            cpu_threads: threads,
            ram_percent: if total > 0.0 { (total - avail) / total * 100.0 } else { 0.0 },
            ram_used_gb: (total - avail) / gb,
            ram_total_gb: total / gb,
            swap_percent: if swap_total > 0.0 { self.sys.used_swap() as f32 / swap_total * 100.0 } else { 0.0 },
            disk_busy,
            disk_free_pct: if size > 0.0 { free / size * 100.0 } else { 100.0 },
            disk_free_gb: free / gb,
            apps,
            igpu_name: self.igpu.as_ref().map(|a| a.name.clone()),
            igpu_util: adapter_util(&self.igpu),
            dgpu_name: self.dgpu.as_ref().map(|a| a.name.clone()),
            dgpu_util,
            dgpu_awake,
            display_on_dgpu,
            dgpu_temp: nv.as_ref().and_then(|n| n.temp),
            dgpu_power_w: nv.as_ref().and_then(|n| n.power_w),
            board_temp_c: board_temp,
            on_battery: bat.on_battery,
            battery_pct: bat.percent,
            battery_mins_left: bat.secs_left.map(|s| s as f32 / 60.0),
            drain_w: self.slow_drain,
            power_mode: self.slow_mode.clone(),
            uptime_days: System::uptime() as f32 / 86400.0,
            startup_apps: self.slow_startup,
        }
    }
}

/// Enabled entries in the Run keys (respecting Task Manager's on/off switches)
/// plus shortcuts in the Startup folder.
pub fn count_startup_apps() -> u32 {
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    use winreg::RegKey;
    let mut count = 0;
    let run = r"Software\Microsoft\Windows\CurrentVersion\Run";
    let approved = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        let root = RegKey::predef(root);
        let mut disabled = std::collections::HashSet::new();
        if let Ok(k) = root.open_subkey(approved) {
            for (name, value) in k.enum_values().flatten() {
                if value.bytes.first().is_some_and(|b| b % 2 == 1) {
                    disabled.insert(name);
                }
            }
        }
        if let Ok(k) = root.open_subkey(run) {
            count += k.enum_values().flatten().filter(|(n, _)| !disabled.contains(n)).count() as u32;
        }
    }
    if let Ok(appdata) = std::env::var("APPDATA") {
        let dir = std::path::Path::new(&appdata).join(r"Microsoft\Windows\Start Menu\Programs\Startup");
        if let Ok(rd) = std::fs::read_dir(dir) {
            count += rd
                .flatten()
                .filter(|e| {
                    let n = e.file_name().to_string_lossy().to_lowercase();
                    n.ends_with(".lnk") || n.ends_with(".exe") || n.ends_with(".bat")
                })
                .count() as u32;
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap_with(apps: &[(&str, f32, f32)]) -> Snapshot {
        let mut s = crate::ui::tests_support::demo_snapshot();
        s.apps = apps
            .iter()
            .map(|(n, cpu, ram)| {
                (n.to_string(), AppUsage { name: n.to_string(), cpu: *cpu, ram_mb: *ram, ..Default::default() })
            })
            .collect();
        s
    }

    #[test]
    fn top_sorts_limits_and_skips_idle() {
        let s = snap_with(&[
            ("a.exe", 5.0, 100.0),
            ("b.exe", 50.0, 10.0),
            ("System Idle Process", 95.0, 0.0),
            ("c.exe", 20.0, 900.0),
        ]);
        let cpu: Vec<&str> = s.top(SortBy::Cpu, 10).iter().map(|a| a.name.as_str()).collect();
        assert_eq!(cpu, ["b.exe", "c.exe", "a.exe"]);
        let ram: Vec<&str> = s.top(SortBy::Ram, 1).iter().map(|a| a.name.as_str()).collect();
        assert_eq!(ram, ["c.exe"]);
        assert!(s.top(SortBy::Cpu, 0).is_empty());
    }

    #[test]
    fn now_is_a_sensible_unix_time() {
        let t = now_secs();
        assert!(t > 1_700_000_000.0 && t < 4_000_000_000.0);
    }

    #[test]
    fn real_sample_is_consistent() {
        // read-only: one real snapshot of this machine
        let mut s = Sampler::new();
        let snap = s.sample(false);
        assert!((0.0..=100.0).contains(&snap.ram_percent));
        assert!(snap.ram_total_gb > 0.5);
        assert!((0.0..=100.0).contains(&snap.disk_free_pct));
        assert!(snap.cpu_threads >= 1);
        assert!(!snap.apps.is_empty());
        assert!(!snap.apps.values().any(|a| a.pids.contains(&std::process::id())), "never reports itself");
        for a in snap.apps.values() {
            assert!(a.cpu >= 0.0 && a.ram_mb >= 0.0 && a.count as usize == a.pids.len());
        }
    }
}
