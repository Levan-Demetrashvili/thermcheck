//! GPU voltage tuning: the rules that keep it safe. No Windows or NVIDIA calls
//! here (those are in `tune_win.rs`), so all of it is tested on simulated hardware.
//!
//! How it works: a graphics card has a factory curve that says how much voltage
//! each clock speed gets. The driver can shift that curve sideways by some MHz:
//! - shifted up, each speed runs at the voltage of a slower one (undervolting);
//! - shifted down, each speed gets the voltage of a faster one (overvolting).
//!
//! The curve's highest voltage never changes, so this can't push the card past
//! the maximum voltage its maker allows. Nothing here can raise that maximum.
//!
//! Safety rules, all enforced by `guard`, which runs in a separate process:
//! - only the fixed profiles below exist, and the driver's own limits apply too;
//! - undervolting always caps the top speed first, so it is never an overclock;
//! - a change is undone after `TRIAL_MS` unless the user confirms it;
//! - it is undone on heat, battery power, sleep, any read error, any unexpected
//!   value, or when ThermCheck closes or crashes;
//! - nothing is ever applied at startup.

pub const TRIAL_MS: u64 = 60_000;
/// Undo the tuning at this GPU temperature (°C).
pub const MAX_TEMP_C: u32 = 88;
/// No profile may shift the curve further than this, whatever the driver allows.
pub const MAX_SHIFT_MHZ: i32 = 135;
const POLL_MS: u64 = 1_000;
/// A longer pause than this between two checks means the computer was asleep.
const SLEEP_GAP_MS: u64 = 15_000;
const RESET_ATTEMPTS: u32 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    UndervoltLight,
    UndervoltMedium,
    UndervoltStrong,
    OvervoltLight,
    OvervoltMedium,
}

impl Profile {
    pub const ALL: [Profile; 5] = [
        Profile::UndervoltLight,
        Profile::UndervoltMedium,
        Profile::UndervoltStrong,
        Profile::OvervoltLight,
        Profile::OvervoltMedium,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Profile::UndervoltLight => "undervolt-light",
            Profile::UndervoltMedium => "undervolt-medium",
            Profile::UndervoltStrong => "undervolt-strong",
            Profile::OvervoltLight => "overvolt-light",
            Profile::OvervoltMedium => "overvolt-medium",
        }
    }

    pub fn from_id(id: &str) -> Option<Profile> {
        Self::ALL.into_iter().find(|p| p.id() == id)
    }

    pub fn name(self) -> &'static str {
        match self {
            Profile::UndervoltLight => "Light undervolt",
            Profile::UndervoltMedium => "Medium undervolt",
            Profile::UndervoltStrong => "Strong undervolt",
            Profile::OvervoltLight => "Light overvolt",
            Profile::OvervoltMedium => "Medium overvolt",
        }
    }

    /// Just the strength, for lists that already say which kind it is.
    pub fn level(self) -> &'static str {
        self.name().split(' ').next().unwrap_or_default()
    }

    /// What to expect, in everyday words.
    pub fn about(self) -> &'static str {
        match self {
            Profile::UndervoltLight => "Less heat, about the same speed.",
            Profile::UndervoltMedium => "Less heat and noise, a little slower.",
            Profile::UndervoltStrong => "Least heat and noise, slower games.",
            Profile::OvervoltLight => "Try this first if games crash.",
            Profile::OvervoltMedium => "If games still crash.",
        }
    }

    /// The technical version, shown only when hovering over the button.
    pub fn expert_note(self) -> String {
        let kind = if self.is_undervolt() { "undervolt" } else { "overvolt" };
        let cap = self.cap_percent().map(|c| format!(", top clock {c}% of maximum")).unwrap_or_default();
        format!("For experts: {kind}, voltage curve {:+} MHz{cap}", self.shift_mhz())
    }

    pub fn is_undervolt(self) -> bool {
        self.shift_mhz() > 0
    }

    /// How far the voltage curve moves.
    pub fn shift_mhz(self) -> i32 {
        match self {
            Profile::UndervoltLight => 45,
            Profile::UndervoltMedium => 90,
            Profile::UndervoltStrong => 135,
            Profile::OvervoltLight => -45,
            Profile::OvervoltMedium => -90,
        }
    }

    /// Top speed as a percentage of the card's maximum (undervolting only).
    pub fn cap_percent(self) -> Option<u32> {
        match self {
            Profile::UndervoltLight => Some(90),
            Profile::UndervoltMedium => Some(85),
            Profile::UndervoltStrong => Some(80),
            _ => None,
        }
    }
}

/// Is this profile blocked because it, or a milder one of the same kind, failed before?
pub fn is_blocked(p: Profile, failed: &[String]) -> bool {
    failed
        .iter()
        .filter_map(|id| Profile::from_id(id))
        .any(|f| f.is_undervolt() == p.is_undervolt() && f.shift_mhz().abs() <= p.shift_mhz().abs())
}

/// What the driver says this card accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub min_shift: i32,
    pub max_shift: i32,
    pub max_clock: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan {
    pub shift: i32,
    pub cap_mhz: Option<u32>,
}

/// Turn a profile into exact numbers for this card, or refuse.
pub fn plan(p: Profile, l: &Limits) -> Result<Plan, End> {
    let shift = p.shift_mhz();
    // Implausible numbers mean the driver can't be trusted here
    if !(300..=6000).contains(&l.max_clock) || l.min_shift > 0 || l.max_shift < 0 {
        return Err(End::Unsupported);
    }
    if shift.abs() > MAX_SHIFT_MHZ || shift < l.min_shift || shift > l.max_shift {
        return Err(End::Unsupported);
    }
    let cap_mhz = p.cap_percent().map(|pct| {
        let cap = (l.max_clock * pct / 100).min(l.max_clock - shift.unsigned_abs());
        cap / 15 * 15 // clocks move in 15 MHz steps
    });
    Ok(Plan { shift, cap_mhz })
}

/// Why the guard stopped (or never started). Passed between processes as an exit code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    Stopped,
    NotConfirmed,
    AppClosed,
    Slept,
    OnBattery,
    TooHot,
    Fault,
    AlreadyTuned,
    Unsupported,
    NoPermission,
    Setup,
    /// The factory settings could not be confirmed. The only outcome that needs a restart.
    ResetFailed,
}

impl End {
    const ALL: [End; 12] = [
        End::Stopped,
        End::NotConfirmed,
        End::AppClosed,
        End::Slept,
        End::OnBattery,
        End::TooHot,
        End::Fault,
        End::AlreadyTuned,
        End::Unsupported,
        End::NoPermission,
        End::Setup,
        End::ResetFailed,
    ];

    /// Exit codes start at 40, so a crash (1, 101, 0xC0000005...) can't look like one.
    pub fn code(self) -> i32 {
        40 + Self::ALL.iter().position(|e| *e == self).unwrap_or(0) as i32
    }

    pub fn from_code(code: u32) -> Option<End> {
        Self::ALL.into_iter().find(|e| e.code() as u32 == code)
    }

    /// Should this profile be blocked from now on?
    pub fn blames_profile(self) -> bool {
        matches!(self, End::Fault | End::ResetFailed)
    }

    pub fn message(self) -> &'static str {
        match self {
            End::Stopped => "Done. Your graphics card is back to normal.",
            End::NotConfirmed => "You didn't choose Keep it, so your graphics card is back to normal.",
            End::AppClosed => "ThermCheck was closed, so your graphics card is back to normal.",
            End::Slept => "Your computer went to sleep, so your graphics card is back to normal. You can turn it on again.",
            End::OnBattery => "This only works while the charger is plugged in. Your graphics card is running normally.",
            End::TooHot => "Your graphics card got very hot, so it was set back to normal. Let it cool down, then try again.",
            End::Fault => {
                "Something didn't look right, so your graphics card was set back to normal. This option is now turned off, \
                 because it doesn't suit your computer."
            }
            End::AlreadyTuned => {
                "Another app, such as MSI Afterburner, has already changed your graphics card. Undo it in that app, or \
                 click Set back to normal below."
            }
            End::Unsupported => {
                "Your graphics card doesn't allow this, so nothing was changed. Updating your NVIDIA driver may help."
            }
            End::NoPermission => {
                "Your graphics card didn't accept the change. It is running normally."
            }
            End::Setup => {
                "Something went wrong before starting, so nothing was changed. Please try again."
            }
            End::ResetFailed => {
                "We couldn't make sure your graphics card is back to normal. Please save your work and restart your \
                 computer. That fixes it."
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuError {
    Unsupported,
    NoPermission,
    Other,
}

impl From<GpuError> for End {
    fn from(e: GpuError) -> End {
        match e {
            GpuError::Unsupported => End::Unsupported,
            GpuError::NoPermission => End::NoPermission,
            GpuError::Other => End::Fault,
        }
    }
}

/// The few things tuning needs from a graphics card.
pub trait Gpu {
    fn limits(&self) -> Result<Limits, GpuError>;
    fn shift(&self) -> Result<i32, GpuError>;
    fn temp_c(&self) -> Result<u32, GpuError>;
    fn set_shift(&self, mhz: i32) -> Result<(), GpuError>;
    fn set_cap(&self, max_mhz: u32) -> Result<(), GpuError>;
    fn clear_cap(&self) -> Result<(), GpuError>;
}

/// The guard's view of the outside world.
pub trait Session {
    /// Milliseconds since some fixed moment, including time spent asleep.
    fn now_ms(&self) -> u64;
    fn wait(&self, ms: u64);
    fn app_alive(&self) -> bool;
    fn stop_requested(&self) -> bool;
    fn kept(&self) -> bool;
    fn on_battery(&self) -> bool;
    /// Tell the app that the change is in place and the trial has begun.
    /// Repeated after every check, so the app notices if the guard freezes.
    fn applied(&self);
}

/// Back to factory settings: curve first, speed cap last, so an undervolted
/// curve is never left without its cap. True once the driver confirms it.
pub fn reset(gpu: &dyn Gpu, pause: &dyn Fn(u64)) -> bool {
    for attempt in 0..RESET_ATTEMPTS {
        if attempt > 0 {
            pause(500);
        }
        let shift_ok = gpu.set_shift(0).is_ok() && gpu.shift() == Ok(0);
        // Cards without speed caps can't have one left over
        if shift_ok && matches!(gpu.clear_cap(), Ok(()) | Err(GpuError::Unsupported)) {
            return true;
        }
    }
    false
}

/// Restores factory settings when dropped, so even a panic in the guard does it.
struct ResetOnDrop<'a> {
    gpu: &'a dyn Gpu,
    session: &'a dyn Session,
    armed: bool,
}

impl ResetOnDrop<'_> {
    /// The driver refused the very first change, so there is nothing to undo.
    fn refused(mut self, why: GpuError) -> End {
        self.armed = false;
        why.into()
    }

    fn finish(mut self, why: End) -> End {
        self.armed = false;
        if reset(self.gpu, &|ms| self.session.wait(ms)) {
            why
        } else {
            End::ResetFailed
        }
    }
}

impl Drop for ResetOnDrop<'_> {
    fn drop(&mut self) {
        if self.armed {
            reset(self.gpu, &|ms| self.session.wait(ms));
        }
    }
}

/// Apply a profile and stand guard until something ends it. Whatever the reason,
/// the card is back at factory settings on return, except for `ResetFailed`.
pub fn guard(gpu: &dyn Gpu, session: &dyn Session, profile: Profile) -> End {
    // --- Checks that change nothing
    let plan = match gpu.limits().map_err(End::from).and_then(|l| plan(profile, &l)) {
        Ok(p) => p,
        // Nothing was applied, so a failed read here doesn't count against the profile
        Err(End::Fault) => return End::Unsupported,
        Err(e) => return e,
    };
    match gpu.shift() {
        Ok(0) => {}
        Ok(_) => return End::AlreadyTuned,
        Err(_) => return End::Unsupported,
    }
    if session.on_battery() {
        return End::OnBattery;
    }
    match gpu.temp_c() {
        Ok(t) if t >= MAX_TEMP_C => return End::TooHot,
        Ok(_) => {}
        Err(_) => return End::Unsupported, // no temperature, no tuning
    }
    if !session.app_alive() {
        return End::AppClosed;
    }
    if session.stop_requested() {
        return End::Stopped;
    }

    // --- Apply: speed cap first, then the curve
    let undo = ResetOnDrop { gpu, session, armed: true };
    if let Some(cap) = plan.cap_mhz {
        match gpu.set_cap(cap) {
            Ok(()) => {}
            Err(e @ (GpuError::Unsupported | GpuError::NoPermission)) => return undo.refused(e),
            Err(e) => return undo.finish(e.into()),
        }
    }
    match gpu.set_shift(plan.shift) {
        Ok(()) => {}
        Err(e @ (GpuError::Unsupported | GpuError::NoPermission)) if plan.cap_mhz.is_none() => return undo.refused(e),
        Err(e) => return undo.finish(e.into()),
    }
    if gpu.shift() != Ok(plan.shift) {
        return undo.finish(End::Fault);
    }
    session.applied();

    // --- Watch
    let started = session.now_ms();
    let mut last = started;
    let mut kept = false;
    loop {
        session.wait(POLL_MS);
        let now = session.now_ms();
        let slept = now.saturating_sub(last) > SLEEP_GAP_MS;
        last = now;
        // The user's own stop comes first, then "slept" before the hardware
        // checks: waking up can reset the card, which isn't the profile's fault.
        if session.stop_requested() {
            return undo.finish(End::Stopped);
        }
        if !session.app_alive() {
            return undo.finish(End::AppClosed);
        }
        if slept {
            return undo.finish(End::Slept);
        }
        if gpu.shift() != Ok(plan.shift) {
            return undo.finish(End::Fault);
        }
        match gpu.temp_c() {
            Ok(t) if t >= MAX_TEMP_C => return undo.finish(End::TooHot),
            Ok(_) => {}
            Err(_) => return undo.finish(End::Fault),
        }
        if session.on_battery() {
            return undo.finish(End::OnBattery);
        }
        kept = kept || session.kept();
        if !kept && now.saturating_sub(started) >= TRIAL_MS {
            return undo.finish(End::NotConfirmed);
        }
        session.applied();
    }
}

/// Words that must never appear in the app outside the expert notes.
#[cfg(test)]
pub(crate) const JARGON: [&str; 7] = ["mhz", "curve", "clock", "factory", "profile", "trial", "administrator"];

#[cfg(test)]
pub(crate) mod sim {
    //! A pretend graphics card and a pretend user, for tests.
    use super::*;
    use std::cell::{Cell, RefCell};

    pub struct SimGpu {
        pub limits: Limits,
        pub shift: Cell<i32>,
        pub cap: Cell<Option<u32>>,
        pub temp: Cell<u32>,
        /// Every write, in order
        pub log: RefCell<Vec<String>>,
        /// Make the next N curve writes fail
        pub fail_shift_writes: Cell<u32>,
        pub fail_cap: Cell<Option<GpuError>>,
        pub fail_temp: Cell<bool>,
        /// The driver says OK but ignores the new curve
        pub ignore_shift: Cell<bool>,
        pub panic_on_temp: Cell<bool>,
    }

    impl Default for SimGpu {
        fn default() -> Self {
            SimGpu {
                limits: Limits { min_shift: -1000, max_shift: 1000, max_clock: 3105 },
                shift: Cell::new(0),
                cap: Cell::new(None),
                temp: Cell::new(60),
                log: RefCell::default(),
                fail_shift_writes: Cell::new(0),
                fail_cap: Cell::new(None),
                fail_temp: Cell::new(false),
                ignore_shift: Cell::new(false),
                panic_on_temp: Cell::new(false),
            }
        }
    }

    impl SimGpu {
        pub fn is_factory(&self) -> bool {
            self.shift.get() == 0 && self.cap.get().is_none()
        }

        pub fn untouched(&self) -> bool {
            self.log.borrow().is_empty()
        }
    }

    impl Gpu for SimGpu {
        fn limits(&self) -> Result<Limits, GpuError> {
            Ok(self.limits)
        }
        fn shift(&self) -> Result<i32, GpuError> {
            Ok(self.shift.get())
        }
        fn temp_c(&self) -> Result<u32, GpuError> {
            if self.panic_on_temp.get() && self.shift.get() != 0 {
                panic!("simulated crash");
            }
            if self.fail_temp.get() {
                return Err(GpuError::Other);
            }
            Ok(self.temp.get())
        }
        fn set_shift(&self, mhz: i32) -> Result<(), GpuError> {
            self.log.borrow_mut().push(format!("shift {mhz}"));
            if self.fail_shift_writes.get() > 0 {
                self.fail_shift_writes.set(self.fail_shift_writes.get() - 1);
                return Err(GpuError::Other);
            }
            if !self.ignore_shift.get() {
                self.shift.set(mhz);
            }
            Ok(())
        }
        fn set_cap(&self, max_mhz: u32) -> Result<(), GpuError> {
            self.log.borrow_mut().push(format!("cap {max_mhz}"));
            if let Some(e) = self.fail_cap.get() {
                return Err(e);
            }
            self.cap.set(Some(max_mhz));
            Ok(())
        }
        fn clear_cap(&self) -> Result<(), GpuError> {
            self.log.borrow_mut().push("uncap".into());
            self.cap.set(None);
            Ok(())
        }
    }

    type Script<'a> = Box<dyn Fn(&SimSession, u64) + 'a>;

    /// Runs on simulated time. `script` is called on every wait with the
    /// current time in ms, and can change anything.
    pub struct SimSession<'a> {
        pub now: Cell<u64>,
        pub alive: Cell<bool>,
        pub stop: Cell<bool>,
        pub keep: Cell<bool>,
        pub battery: Cell<bool>,
        pub applied_at: Cell<Option<u64>>,
        pub script: Script<'a>,
    }

    impl<'a> SimSession<'a> {
        pub fn new(script: impl Fn(&SimSession, u64) + 'a) -> Self {
            SimSession {
                now: Cell::new(0),
                alive: Cell::new(true),
                stop: Cell::new(false),
                keep: Cell::new(false),
                battery: Cell::new(false),
                applied_at: Cell::new(None),
                script: Box::new(script),
            }
        }
    }

    impl Session for SimSession<'_> {
        fn now_ms(&self) -> u64 {
            self.now.get()
        }
        fn wait(&self, ms: u64) {
            self.now.set(self.now.get() + ms);
            assert!(self.now.get() < 100_000_000, "the guard never stopped");
            (self.script)(self, self.now.get());
        }
        fn app_alive(&self) -> bool {
            self.alive.get()
        }
        fn stop_requested(&self) -> bool {
            self.stop.get()
        }
        fn kept(&self) -> bool {
            self.keep.get()
        }
        fn on_battery(&self) -> bool {
            self.battery.get()
        }
        fn applied(&self) {
            if self.applied_at.get().is_none() {
                self.applied_at.set(Some(self.now.get()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::sim::{SimGpu, SimSession};
    use super::*;

    const LIMITS: Limits = Limits { min_shift: -1000, max_shift: 1000, max_clock: 3105 };

    #[test]
    fn plans_stay_inside_every_limit_on_any_card() {
        for max_clock in (300..=6000).step_by(7) {
            let l = Limits { max_clock, ..LIMITS };
            for p in Profile::ALL {
                let plan = plan(p, &l).unwrap();
                assert!(plan.shift.abs() <= MAX_SHIFT_MHZ);
                assert_eq!(plan.cap_mhz.is_some(), plan.shift > 0, "undervolting always has a cap");
                if let Some(cap) = plan.cap_mhz {
                    assert!(cap > 0);
                    assert!(cap as i32 + plan.shift <= max_clock as i32, "never faster than the factory maximum");
                }
            }
        }
        assert_eq!(plan(Profile::UndervoltStrong, &LIMITS), Ok(Plan { shift: 135, cap_mhz: Some(2475) }));
        assert_eq!(plan(Profile::OvervoltLight, &LIMITS), Ok(Plan { shift: -45, cap_mhz: None }));
    }

    #[test]
    fn plans_refuse_what_the_driver_does_not_allow() {
        let tight = Limits { min_shift: -50, max_shift: 50, ..LIMITS };
        assert!(plan(Profile::UndervoltLight, &tight).is_ok());
        assert_eq!(plan(Profile::UndervoltMedium, &tight), Err(End::Unsupported));
        assert_eq!(plan(Profile::OvervoltMedium, &tight), Err(End::Unsupported));
        for l in [
            Limits { min_shift: 0, max_shift: 0, ..LIMITS },
            Limits { max_clock: 0, ..LIMITS },
            Limits { max_clock: u32::MAX, ..LIMITS },
            Limits { min_shift: 10, ..LIMITS },
            Limits { max_shift: -10, ..LIMITS },
        ] {
            for p in Profile::ALL {
                assert_eq!(plan(p, &l), Err(End::Unsupported), "{p:?} {l:?}");
            }
        }
    }

    #[test]
    fn plans_accept_driver_boundaries_but_refuse_outside_them() {
        let low = Limits { min_shift: -45, max_shift: 45, max_clock: 300 };
        for p in [Profile::UndervoltLight, Profile::OvervoltLight] {
            assert!(plan(p, &low).is_ok(), "{p:?}: exact offset and clock limits");
            assert!(plan(p, &Limits { max_clock: 6000, ..low }).is_ok());
            for max_clock in [299, 6001] {
                assert_eq!(plan(p, &Limits { max_clock, ..low }), Err(End::Unsupported));
            }
        }
        assert_eq!(plan(Profile::UndervoltLight, &Limits { max_shift: 44, ..low }), Err(End::Unsupported));
        assert_eq!(plan(Profile::OvervoltLight, &Limits { min_shift: -44, ..low }), Err(End::Unsupported));
    }

    #[test]
    fn unconfirmed_changes_are_undone_after_the_trial() {
        for p in Profile::ALL {
            let gpu = SimGpu::default();
            let s = SimSession::new(|_, _| {});
            assert_eq!(guard(&gpu, &s, p), End::NotConfirmed);
            assert!(gpu.is_factory());
            assert_eq!(s.applied_at.get(), Some(0));
            assert_eq!(s.now.get(), TRIAL_MS);
        }
    }

    #[test]
    fn cap_goes_on_first_and_comes_off_last() {
        let gpu = SimGpu::default();
        guard(&gpu, &SimSession::new(|_, _| {}), Profile::UndervoltLight);
        assert_eq!(*gpu.log.borrow(), ["cap 2790", "shift 45", "shift 0", "uncap"]);
    }

    #[test]
    fn kept_tuning_runs_until_the_user_stops_it() {
        let gpu = SimGpu::default();
        let s = SimSession::new(|s, now| {
            s.keep.set(now >= 10_000);
            if now == 3_600_000 {
                assert_eq!(gpu.shift.get(), 90, "still on after an hour");
                s.stop.set(true);
            }
        });
        assert_eq!(guard(&gpu, &s, Profile::UndervoltMedium), End::Stopped);
        assert_eq!(s.now.get(), 3_600_000);
        assert!(gpu.is_factory());
    }

    /// Run a kept session, break something after two minutes, and expect a clean
    /// stop at the very next check.
    fn breaks_with(expected: End, trouble: impl Fn(&SimGpu, &SimSession)) {
        for p in Profile::ALL {
            let gpu = SimGpu::default();
            let s = SimSession::new(|s, now| {
                s.keep.set(true);
                if now == 120_000 {
                    trouble(&gpu, s);
                }
            });
            assert_eq!(guard(&gpu, &s, p), expected, "{p:?}");
            assert!(gpu.is_factory(), "{p:?}");
        }
    }

    #[test]
    fn any_trouble_restores_factory_settings() {
        breaks_with(End::AppClosed, |_, s| s.alive.set(false));
        breaks_with(End::OnBattery, |_, s| s.battery.set(true));
        breaks_with(End::TooHot, |g, _| g.temp.set(MAX_TEMP_C));
        breaks_with(End::Fault, |g, _| g.fail_temp.set(true));
        breaks_with(End::Fault, |g, _| g.shift.set(0)); // the driver restarted
        breaks_with(End::Fault, |g, _| g.shift.set(200)); // another app changed it
    }

    #[test]
    fn waking_from_sleep_restores_without_blaming_the_profile() {
        breaks_with(End::Slept, |g, s| {
            s.now.set(s.now.get() + 3_600_000);
            g.shift.set(0); // waking up reset the card
        });
        assert!(!End::Slept.blames_profile());
        assert!(End::Fault.blames_profile());
    }

    #[test]
    fn unsafe_starting_conditions_change_nothing() {
        let check = |expected: End, prepare: &dyn Fn(&SimGpu, &SimSession)| {
            let gpu = SimGpu::default();
            let s = SimSession::new(|_, _| {});
            prepare(&gpu, &s);
            assert_eq!(guard(&gpu, &s, Profile::UndervoltLight), expected);
            assert!(gpu.untouched(), "{expected:?}: {:?}", gpu.log.borrow());
            assert_eq!(s.applied_at.get(), None);
        };
        check(End::OnBattery, &|_, s| s.battery.set(true));
        check(End::TooHot, &|g, _| g.temp.set(95));
        check(End::Unsupported, &|g, _| g.fail_temp.set(true));
        check(End::AlreadyTuned, &|g, _| g.shift.set(100));
        check(End::AppClosed, &|_, s| s.alive.set(false));
        check(End::Stopped, &|_, s| s.stop.set(true));
    }

    #[test]
    fn failed_writes_are_rolled_back() {
        // no speed cap: the curve must never be raised
        let gpu = SimGpu::default();
        gpu.fail_cap.set(Some(GpuError::NoPermission));
        assert_eq!(guard(&gpu, &SimSession::new(|_, _| {}), Profile::UndervoltLight), End::NoPermission);
        assert_eq!(*gpu.log.borrow(), ["cap 2790"], "refused, so nothing to undo");
        assert!(gpu.is_factory());
        // the curve write fails
        let gpu = SimGpu::default();
        gpu.fail_shift_writes.set(1);
        assert_eq!(guard(&gpu, &SimSession::new(|_, _| {}), Profile::UndervoltLight), End::Fault);
        assert!(gpu.is_factory());
        // the driver claims success but didn't do it
        let gpu = SimGpu::default();
        gpu.ignore_shift.set(true);
        let s = SimSession::new(|_, _| {});
        assert_eq!(guard(&gpu, &s, Profile::OvervoltLight), End::Fault);
        assert_eq!(s.applied_at.get(), None);
        assert!(gpu.is_factory());
    }

    #[test]
    fn one_keep_signal_is_enough_to_outlast_the_trial() {
        let gpu = SimGpu::default();
        let stop_at = TRIAL_MS + 2 * POLL_MS;
        let s = SimSession::new(|s, now| {
            s.keep.set(now == TRIAL_MS - POLL_MS);
            s.stop.set(now == stop_at);
        });
        assert_eq!(guard(&gpu, &s, Profile::UndervoltLight), End::Stopped);
        assert_eq!(s.now.get(), stop_at);
        assert!(gpu.is_factory());
    }

    #[test]
    fn reset_retries_and_reports_honestly() {
        let gpu = SimGpu::default();
        gpu.shift.set(90);
        gpu.fail_shift_writes.set(RESET_ATTEMPTS - 1);
        assert!(reset(&gpu, &|_| {}));
        assert!(gpu.is_factory());

        let gpu = SimGpu::default();
        let s = SimSession::new(|s, _| {
            gpu.fail_shift_writes.set(1000);
            s.stop.set(true);
        });
        assert_eq!(guard(&gpu, &s, Profile::UndervoltLight), End::ResetFailed);
        assert!(gpu.cap.get().is_some(), "the speed cap stays while the curve is still shifted");
    }

    #[test]
    fn reset_preserves_the_cap_when_the_driver_silently_ignores_the_reset() {
        let gpu = SimGpu::default();
        let s = SimSession::new(|s, _| {
            gpu.ignore_shift.set(true);
            s.stop.set(true);
        });
        assert_eq!(guard(&gpu, &s, Profile::UndervoltLight), End::ResetFailed);
        assert_ne!(gpu.shift.get(), 0);
        assert!(gpu.cap.get().is_some(), "the shifted curve must still be capped");
    }

    #[test]
    fn a_crash_inside_the_guard_still_restores() {
        let gpu = SimGpu::default();
        let s = SimSession::new(|_, _| gpu.panic_on_temp.set(true));
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| guard(&gpu, &s, Profile::UndervoltLight)));
        assert!(r.is_err());
        assert!(gpu.is_factory());
    }

    #[test]
    fn failed_levels_block_stronger_ones_of_the_same_kind() {
        let failed = vec!["undervolt-medium".to_string(), "nonsense".to_string()];
        assert!(!is_blocked(Profile::UndervoltLight, &failed));
        assert!(is_blocked(Profile::UndervoltMedium, &failed));
        assert!(is_blocked(Profile::UndervoltStrong, &failed));
        assert!(!is_blocked(Profile::OvervoltLight, &failed));
        assert!(!is_blocked(Profile::OvervoltMedium, &[]));
    }

    #[test]
    fn everything_people_read_is_in_plain_words() {
        let texts = End::ALL.iter().map(|e| e.message()).chain(Profile::ALL.iter().flat_map(|p| [p.name(), p.about()]));
        for text in texts {
            assert!(!text.is_empty());
            for word in JARGON {
                assert!(!text.to_lowercase().contains(word), "'{word}' in: {text}");
            }
        }
    }

    #[test]
    fn ids_and_exit_codes_round_trip() {
        for p in Profile::ALL {
            assert_eq!(Profile::from_id(p.id()), Some(p));
        }
        for e in End::ALL {
            assert_eq!(End::from_code(e.code() as u32), Some(e));
        }
        for crash in [0, 1, 2, 101, 0xC000_0005, 0xC000_013A] {
            assert_eq!(End::from_code(crash), None, "a crash must not look like a clean exit");
        }
    }
}
