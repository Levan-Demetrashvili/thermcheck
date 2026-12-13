//! Background thread: samples the computer, runs check-ups and the monitor.
//!
//! The UI never touches the Sampler. It sends `Cmd`s and reads `Shared`.

use std::collections::VecDeque;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::names::friendly;
use crate::rules::{self, Finding};
use crate::sampler::{Sampler, Snapshot, SortBy};
use crate::storage::{History, Settings};

/// Don't alert about the same thing within 30 minutes.
const REPEAT_ALERT_AFTER: f64 = 30.0 * 60.0;
/// Live chart keeps ~5 minutes at one point every 2 s.
const LIVE_POINTS: usize = 150;

pub enum Cmd {
    Check,
    Visible(bool),
    Stop,
}

pub struct CheckResult {
    pub snap: Snapshot,
    pub findings: Vec<Finding>,
    pub at: chrono::DateTime<chrono::Local>,
}

pub struct Shared {
    pub latest: Option<Snapshot>,
    /// (time, cpu %, ram %, dGPU %)
    pub live: VecDeque<(f64, f32, f32, f32)>,
    pub check: Option<CheckResult>,
    pub checking: bool,
    pub settings: Settings,
    pub history: History,
    pub error: Option<String>,
}

pub type SharedRef = Arc<Mutex<Shared>>;

/// Lock a mutex even if another thread panicked while holding it: the data is
/// plain numbers and lists, so carrying on is always better than crashing.
pub fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn new_shared() -> SharedRef {
    Arc::new(Mutex::new(Shared {
        latest: None,
        live: VecDeque::with_capacity(LIVE_POINTS),
        check: None,
        checking: false,
        settings: Settings::load(),
        history: History::load(),
        error: None,
    }))
}

pub fn spawn(shared: SharedRef, repaint: impl Fn() + Send + 'static) -> Sender<Cmd> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("engine".into())
        .spawn(move || loop {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&shared, &rx, &repaint)));
            match result {
                Ok(()) => break, // asked to stop / UI closed
                Err(_) => {
                    crate::log::error("engine crashed; restarting in 5 s");
                    lock(&shared).checking = false;
                    std::thread::sleep(Duration::from_secs(5));
                }
            }
        })
        .expect("spawn engine thread");
    tx
}

fn notify(title: &str, body: &str) {
    let _ = notify_rust::Notification::new().appname("ThermCheck").summary(title).body(body).show();
}

fn run(shared: &SharedRef, rx: &Receiver<Cmd>, repaint: &impl Fn()) {
    let mut sampler = Sampler::new();
    std::thread::sleep(Duration::from_millis(1000)); // baseline for per-process CPU
    let mut visible = true;
    let mut want_check = false;
    let mut last_sample = Instant::now();
    let mut last_history: Option<Instant> = None;
    let mut last_prune: Option<Instant> = None;
    let mut last_auto = Instant::now();
    // Per-app processor use summed over the current history minute
    let mut minute = MinuteTally::default();

    loop {
        if want_check {
            // make sure the CPU measurement window isn't tiny
            let gap = last_sample.elapsed();
            if gap < Duration::from_millis(1500) {
                std::thread::sleep(Duration::from_millis(1500) - gap);
            }
        }
        let check = std::mem::take(&mut want_check);
        let snap = sampler.sample(check);
        last_sample = Instant::now();
        minute.add(&snap);

        let mut alert: Option<(String, String)> = None;
        let monitor = {
            let mut sh = crate::engine::lock(shared);
            let sensitivity = sh.settings.sensitivity.clone();
            sh.live.push_back((snap.time, snap.cpu_total, snap.ram_percent, snap.dgpu_util.unwrap_or(0.0)));
            while sh.live.len() > LIVE_POINTS {
                sh.live.pop_front();
            }
            if check {
                let findings = rules::check(&snap, &sensitivity);
                sh.history.record(&findings, snap.time, REPEAT_ALERT_AFTER);
                sh.check = Some(CheckResult { snap: snap.clone(), findings, at: chrono::Local::now() });
                sh.checking = false;
            }
            if last_history.is_none_or(|t| t.elapsed() >= Duration::from_secs(60)) {
                last_history = Some(Instant::now());
                let (top, top_cpu) = minute.take_busiest();
                sh.history.add_sample(&snap, top, top_cpu);
            }
            if last_prune.is_none_or(|t| t.elapsed() >= Duration::from_secs(6 * 3600)) {
                last_prune = Some(Instant::now());
                let days = sh.settings.keep_days;
                sh.history.prune(days, snap.time);
            }
            if sh.settings.monitor && last_auto.elapsed() >= Duration::from_secs(sh.settings.check_minutes as u64 * 60)
            {
                last_auto = Instant::now();
                let findings = rules::check(&snap, &sensitivity);
                let new = sh.history.record(&findings, snap.time, REPEAT_ALERT_AFTER);
                let loud: Vec<&Finding> = new.iter().filter(|f| f.severity >= sh.settings.notify_level).collect();
                if let Some(first) = loud.first() {
                    if sh.settings.notify && !visible {
                        let extra = if loud.len() > 1 { format!(" (+{} more)", loud.len() - 1) } else { String::new() };
                        let body: String = first.why.chars().take(200).collect();
                        alert = Some((format!("{}{}", first.title, extra), body));
                    }
                }
            }
            sh.latest = Some(snap);
            sh.settings.monitor
        };
        if let Some((title, body)) = alert {
            notify(&title, &body);
        }
        repaint();

        let interval = Duration::from_secs(if visible {
            2
        } else if monitor {
            10
        } else {
            30
        });
        let mut handle = |cmd: Cmd| -> bool {
            match cmd {
                Cmd::Check => want_check = true,
                Cmd::Visible(v) => visible = v,
                Cmd::Stop => return false,
            }
            true
        };
        match rx.recv_timeout(interval) {
            Ok(cmd) => {
                if !handle(cmd) {
                    return;
                }
                while let Ok(cmd) = rx.try_recv() {
                    if !handle(cmd) {
                        return;
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// Averages each app's processor use over a minute, so History records the app
/// that was busy for the whole minute, not whoever spiked at one instant.
#[derive(Default)]
struct MinuteTally {
    cpu: std::collections::BTreeMap<String, f32>,
    samples: u32,
}

impl MinuteTally {
    fn add(&mut self, snap: &Snapshot) {
        self.samples += 1;
        for a in snap.top(SortBy::Cpu, 25) {
            if a.cpu > 0.0 {
                *self.cpu.entry(friendly(&a.name)).or_default() += a.cpu;
            }
        }
    }

    /// (friendly name, average cpu %) of the busiest app, then start a new minute.
    fn take_busiest(&mut self) -> (String, f32) {
        let n = self.samples.max(1) as f32;
        let best = self
            .cpu
            .iter()
            .max_by(|a, b| a.1.total_cmp(b.1).then_with(|| b.0.cmp(a.0)))
            .map(|(name, sum)| (name.clone(), sum / n))
            .unwrap_or_default();
        *self = MinuteTally::default();
        best
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sampler::AppUsage;

    fn snap_with(apps: &[(&str, f32)]) -> Snapshot {
        let mut s = crate::ui::tests_support::demo_snapshot();
        s.apps = apps
            .iter()
            .map(|(n, c)| (n.to_string(), AppUsage { name: n.to_string(), cpu: *c, count: 1, ..Default::default() }))
            .collect();
        s
    }

    #[test]
    fn minute_tally_picks_the_steadily_busy_app() {
        let mut m = MinuteTally::default();
        // Brave is busy all minute; Discord spikes once
        for i in 0..30 {
            let discord = if i == 29 { 60.0 } else { 0.0 };
            m.add(&snap_with(&[("brave.exe", 20.0), ("Discord.exe", discord)]));
        }
        let (name, cpu) = m.take_busiest();
        assert_eq!(name, "Brave");
        assert!((cpu - 20.0).abs() < 0.01);
        assert_eq!(m.take_busiest(), (String::new(), 0.0), "tally resets each minute");
    }

    #[test]
    fn minute_tally_ties_and_idle() {
        let mut m = MinuteTally::default();
        assert_eq!(m.take_busiest(), (String::new(), 0.0), "empty minute");
        m.add(&snap_with(&[("zeta.exe", 10.0), ("alpha.exe", 10.0), ("System Idle Process", 90.0)]));
        let (name, cpu) = m.take_busiest();
        assert_eq!(name, "alpha", "ties go alphabetically; idle never wins");
        assert_eq!(cpu, 10.0);
    }

    #[test]
    fn lock_survives_a_poisoned_mutex() {
        let m = std::sync::Arc::new(Mutex::new(5));
        let m2 = m.clone();
        let _ = std::thread::spawn(move || {
            let _g = m2.lock().unwrap();
            panic!("poison it");
        })
        .join();
        assert!(m.is_poisoned());
        *lock(&m) += 1;
        assert_eq!(*lock(&m), 6);
    }
}
