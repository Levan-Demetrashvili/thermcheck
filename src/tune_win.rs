//! GPU voltage tuning: the Windows and NVIDIA side.
//!
//! The normal app never has the rights to change the card. Turning tuning on
//! starts a second copy of ThermCheck as administrator (Windows asks first),
//! which runs `tune::guard` and nothing else. The two talk through named events
//! and an exit code, so the only things the app can say to it are "keep" and "stop".
//!
//! Only NVIDIA's documented driver library (NVML) is used: no kernel driver.

use std::ffi::{c_void, CString};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_CANCELLED, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows_sys::Win32::System::SystemInformation::GetTickCount64;
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetExitCodeProcess, OpenEventW, OpenProcess, ResetEvent, SetEvent, WaitForSingleObject,
    EVENT_MODIFY_STATE,
};

use crate::engine::lock;
use crate::tune::{self, End, Gpu, GpuError, Limits, Profile, Session};
use crate::win::{self, wide};

/// Standard "may wait on this" access right.
const SYNCHRONIZE: u32 = 0x0010_0000;

// ============================================================================
// NVML
// ============================================================================

const NVML_CLOCK_GRAPHICS: u32 = 0;
const NVML_PSTATE_0: u32 = 0;
const NVML_TEMPERATURE_GPU: u32 = 0;

/// nvmlClockOffset_v1_t
#[repr(C)]
struct ClockOffset {
    version: u32,
    clock_type: u32,
    pstate: u32,
    offset_mhz: i32,
    min_mhz: i32,
    max_mhz: i32,
}

impl ClockOffset {
    fn graphics(offset_mhz: i32) -> Self {
        // NVML_STRUCT_VERSION(ClockOffset, 1)
        let version = std::mem::size_of::<ClockOffset>() as u32 | (1 << 24);
        ClockOffset {
            version,
            clock_type: NVML_CLOCK_GRAPHICS,
            pstate: NVML_PSTATE_0,
            offset_mhz,
            min_mhz: 0,
            max_mhz: 0,
        }
    }
}

type Device = *mut c_void;
type OffsetFn = unsafe extern "C" fn(Device, *mut ClockOffset) -> i32;

pub struct Nvml {
    device: Device,
    shutdown: unsafe extern "C" fn() -> i32,
    get_offsets: OffsetFn,
    set_offsets: OffsetFn,
    max_clock: unsafe extern "C" fn(Device, u32, *mut u32) -> i32,
    temperature: unsafe extern "C" fn(Device, u32, *mut u32) -> i32,
    lock_clocks: unsafe extern "C" fn(Device, u32, u32) -> i32,
    unlock_clocks: unsafe extern "C" fn(Device) -> i32,
}

fn check(code: i32) -> Result<(), GpuError> {
    match code {
        0 => Ok(()),
        // invalid value, not supported, function not found, struct version mismatch, deprecated
        2 | 3 | 13 | 25 | 26 => Err(GpuError::Unsupported),
        4 => Err(GpuError::NoPermission),
        _ => Err(GpuError::Other),
    }
}

/// Load a function from nvml.dll in System32 only. The guard runs as administrator,
/// so it must never pick up a file someone placed next to ThermCheck.exe.
fn nvml_fn<T: Copy>(name: &str) -> Result<T, GpuError> {
    const { assert!(std::mem::size_of::<T>() == std::mem::size_of::<usize>()) };
    let c = CString::new(name).map_err(|_| GpuError::Unsupported)?;
    unsafe {
        let dll = LoadLibraryExW(wide("nvml.dll").as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if dll.is_null() {
            return Err(GpuError::Unsupported);
        }
        let f = GetProcAddress(dll, c.as_ptr() as *const u8).ok_or(GpuError::Unsupported)?;
        Ok(std::mem::transmute_copy::<_, T>(&f))
    }
}

impl Nvml {
    /// Fails cleanly without an NVIDIA card, or with a driver too old to have
    /// the functions we need (all are looked up before anything is called).
    pub fn open() -> Result<Self, GpuError> {
        let init: unsafe extern "C" fn() -> i32 = nvml_fn("nvmlInit_v2")?;
        let handle: unsafe extern "C" fn(u32, *mut Device) -> i32 = nvml_fn("nvmlDeviceGetHandleByIndex_v2")?;
        let mut n = Nvml {
            device: std::ptr::null_mut(),
            shutdown: nvml_fn("nvmlShutdown")?,
            get_offsets: nvml_fn("nvmlDeviceGetClockOffsets")?,
            set_offsets: nvml_fn("nvmlDeviceSetClockOffsets")?,
            max_clock: nvml_fn("nvmlDeviceGetMaxClockInfo")?,
            temperature: nvml_fn("nvmlDeviceGetTemperature")?,
            lock_clocks: nvml_fn("nvmlDeviceSetGpuLockedClocks")?,
            unlock_clocks: nvml_fn("nvmlDeviceResetGpuLockedClocks")?,
        };
        if let Err(e) = check(unsafe { init() }) {
            std::mem::forget(n); // not initialized, so nothing to shut down
            return Err(e);
        }
        check(unsafe { handle(0, &mut n.device) })?;
        Ok(n)
    }

    fn offsets(&self) -> Result<ClockOffset, GpuError> {
        let mut o = ClockOffset::graphics(0);
        check(unsafe { (self.get_offsets)(self.device, &mut o) })?;
        Ok(o)
    }
}

impl Drop for Nvml {
    fn drop(&mut self) {
        unsafe { (self.shutdown)() };
    }
}

impl Gpu for Nvml {
    fn limits(&self) -> Result<Limits, GpuError> {
        let o = self.offsets()?;
        let mut max_clock = 0;
        check(unsafe { (self.max_clock)(self.device, NVML_CLOCK_GRAPHICS, &mut max_clock) })?;
        Ok(Limits { min_shift: o.min_mhz, max_shift: o.max_mhz, max_clock })
    }

    fn shift(&self) -> Result<i32, GpuError> {
        Ok(self.offsets()?.offset_mhz)
    }

    fn temp_c(&self) -> Result<u32, GpuError> {
        let mut t = 0;
        check(unsafe { (self.temperature)(self.device, NVML_TEMPERATURE_GPU, &mut t) })?;
        Ok(t)
    }

    fn set_shift(&self, mhz: i32) -> Result<(), GpuError> {
        // Last line of defence, right before the driver call
        if mhz.abs() > tune::MAX_SHIFT_MHZ {
            return Err(GpuError::Unsupported);
        }
        let mut o = ClockOffset::graphics(mhz);
        check(unsafe { (self.set_offsets)(self.device, &mut o) })
    }

    fn set_cap(&self, max_mhz: u32) -> Result<(), GpuError> {
        check(unsafe { (self.lock_clocks)(self.device, 0, max_mhz) })
    }

    fn clear_cap(&self) -> Result<(), GpuError> {
        check(unsafe { (self.unlock_clocks)(self.device) })
    }
}

// ============================================================================
// Events shared by the app and its guard
// ============================================================================

/// A Windows handle that closes itself.
struct Handle(HANDLE);

// Event and process handles may be used from any thread.
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}

impl Handle {
    fn new(h: HANDLE) -> Option<Handle> {
        (!h.is_null()).then_some(Handle(h))
    }

    /// True once an event is set / a process has ended.
    fn signaled(&self, wait_ms: u32) -> bool {
        unsafe { WaitForSingleObject(self.0, wait_ms) == WAIT_OBJECT_0 }
    }

    fn set(&self) {
        unsafe { SetEvent(self.0) };
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

struct Events {
    applied: Handle,
    keep: Handle,
    stop: Handle,
}

impl Events {
    fn name(app_pid: u32, what: &str) -> Vec<u16> {
        wide(&format!(r"Local\ThermCheck.Tune.{app_pid}.{what}"))
    }

    /// App side. Events left over from an earlier session are cleared.
    fn create(app_pid: u32) -> Option<Events> {
        let make = |what: &str| {
            // manual reset, initially not set
            let h = unsafe { CreateEventW(std::ptr::null(), 1, 0, Self::name(app_pid, what).as_ptr()) };
            let h = Handle::new(h)?;
            unsafe { ResetEvent(h.0) };
            Some(h)
        };
        Some(Events { applied: make("applied")?, keep: make("keep")?, stop: make("stop")? })
    }

    /// Guard side.
    fn open(app_pid: u32) -> Option<Events> {
        let open =
            |what: &str, access: u32| Handle::new(unsafe { OpenEventW(access, 0, Self::name(app_pid, what).as_ptr()) });
        Some(Events {
            applied: open("applied", EVENT_MODIFY_STATE)?,
            keep: open("keep", SYNCHRONIZE)?,
            stop: open("stop", SYNCHRONIZE)?,
        })
    }
}

// ============================================================================
// Guard process (administrator)
// ============================================================================

struct WinSession {
    app: Handle,
    events: Events,
}

impl WinSession {
    fn open(app_pid: u32) -> Option<WinSession> {
        let app = Handle::new(unsafe { OpenProcess(SYNCHRONIZE, 0, app_pid) })?;
        Some(WinSession { app, events: Events::open(app_pid)? })
    }
}

impl Session for WinSession {
    fn now_ms(&self) -> u64 {
        unsafe { GetTickCount64() } // keeps counting while the computer sleeps
    }
    fn wait(&self, ms: u64) {
        // returns early when the user clicks "Turn off"
        if self.events.stop.signaled(0) {
            std::thread::sleep(Duration::from_millis(ms));
        } else {
            self.events.stop.signaled(ms as u32);
        }
    }
    fn app_alive(&self) -> bool {
        // anything but "still running" counts as gone
        unsafe { WaitForSingleObject(self.app.0, 0) == WAIT_TIMEOUT }
    }
    fn stop_requested(&self) -> bool {
        self.events.stop.signaled(0)
    }
    fn kept(&self) -> bool {
        self.events.keep.signaled(0)
    }
    fn on_battery(&self) -> bool {
        win::battery().on_battery
    }
    fn applied(&self) {
        self.events.applied.set();
    }
}

/// `--gpu-tune <profile> <app pid>`: returns the exit code.
pub fn guard_main(profile: Profile, app_pid: u32) -> i32 {
    let Some(session) = WinSession::open(app_pid) else { return End::Setup.code() };
    let end = match Nvml::open() {
        Ok(gpu) => tune::guard(&gpu, &session, profile),
        Err(_) => End::Unsupported,
    };
    end.code()
}

/// `--gpu-tune-reset`: factory settings, whoever changed them.
pub fn reset_main() -> i32 {
    let end = match Nvml::open() {
        // A card that can't be tuned can't have been tuned either
        Ok(gpu) if gpu.shift() == Err(GpuError::Unsupported) => End::Unsupported,
        Ok(gpu) if tune::reset(&gpu, &|ms| std::thread::sleep(Duration::from_millis(ms))) => End::Stopped,
        Ok(_) => End::ResetFailed,
        Err(_) => End::Unsupported,
    };
    end.code()
}

// ============================================================================
// App side
// ============================================================================

#[derive(Clone, Default)]
pub enum State {
    #[default]
    Off,
    /// Waiting for the administrator prompt or the driver
    Busy(&'static str),
    Trial {
        profile: Profile,
        since: Instant,
    },
    On {
        profile: Profile,
    },
}

/// How a session went, for the UI to show and remember.
pub struct Report {
    pub message: String,
    pub failed: bool,
    /// Block this profile from now on
    pub block: Option<Profile>,
}

#[derive(Default)]
struct Inner {
    state: State,
    events: Option<Arc<Events>>,
    report: Option<Report>,
}

/// The app's handle on tuning. Cheap to clone; all calls return at once.
#[derive(Clone, Default)]
pub struct Tuner(Arc<Mutex<Inner>>);

enum Launch {
    Started(Handle),
    Declined,
    Failed,
}

/// Start another copy of this program as administrator (shows the Windows prompt).
fn launch_admin(params: &str) -> Launch {
    use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
    use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;
    let Ok(exe) = std::env::current_exe() else { return Launch::Failed };
    let (verb, file, params) = (wide("runas"), wide(&exe.to_string_lossy()), wide(params));
    unsafe {
        CoInitializeEx(std::ptr::null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32);
        let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask = SEE_MASK_NOCLOSEPROCESS;
        info.lpVerb = verb.as_ptr();
        info.lpFile = file.as_ptr();
        info.lpParameters = params.as_ptr();
        info.nShow = SW_HIDE;
        if ShellExecuteExW(&mut info) == 0 {
            return if GetLastError() == ERROR_CANCELLED { Launch::Declined } else { Launch::Failed };
        }
        Handle::new(info.hProcess).map_or(Launch::Failed, Launch::Started)
    }
}

fn exit_code(process: &Handle) -> Option<End> {
    let mut code = 0;
    if unsafe { GetExitCodeProcess(process.0, &mut code) } == 0 {
        return None;
    }
    End::from_code(code)
}

/// Checks (200 ms each) without a sign of life before the guard counts as frozen: 20 s.
/// Counted in checks, not clock time, so a sleeping computer doesn't look frozen.
const FROZEN_AFTER: u32 = 100;

/// Wait for the guard to end. `None` if it crashed, was killed, or froze (which
/// happens when the graphics driver itself hangs).
fn follow(guard: &Handle, events: &Events, frozen_after: u32, on_applied: impl FnOnce()) -> Option<End> {
    let mut on_applied = Some(on_applied);
    let mut silent = 0;
    while !guard.signaled(200) {
        if events.applied.signaled(0) {
            unsafe { ResetEvent(events.applied.0) };
            silent = 0;
            if let Some(f) = on_applied.take() {
                f();
            }
        } else {
            silent += 1;
            if silent >= frozen_after {
                events.stop.set(); // if it ever wakes up, it cleans up and leaves
                return None;
            }
        }
    }
    exit_code(guard)
}

/// How long "Set back to normal" may take once Windows has given permission.
const RESET_TIMEOUT_MS: u32 = 20_000;

/// Wait for a process to end. `None` if it crashed, or is still busy after
/// `timeout_ms` (which happens when the graphics driver itself hangs).
fn wait_for_end(process: &Handle, timeout_ms: u32) -> Option<End> {
    if process.signaled(timeout_ms) {
        exit_code(process)
    } else {
        None
    }
}

/// What to tell the user when the guard has ended. `None` means it crashed or was killed.
fn report(end: Option<End>, profile: Option<Profile>) -> Report {
    let end = end.unwrap_or(End::ResetFailed);
    Report {
        message: end.message().into(),
        failed: end != End::Stopped,
        block: profile.filter(|_| end.blames_profile()),
    }
}

impl Tuner {
    pub fn state(&self) -> State {
        lock(&self.0).state.clone()
    }

    pub fn take_report(&self) -> Option<Report> {
        lock(&self.0).report.take()
    }

    fn set_state(&self, s: State) {
        lock(&self.0).state = s;
    }

    fn finish(&self, r: Report) {
        let mut g = lock(&self.0);
        g.state = State::Off;
        g.events = None;
        g.report = Some(r);
    }

    /// The user confirmed the trial.
    pub fn keep(&self) {
        let mut g = lock(&self.0);
        if let State::Trial { profile, .. } = g.state {
            if let Some(e) = &g.events {
                e.keep.set();
                g.state = State::On { profile };
            }
        }
    }

    pub fn stop(&self) {
        let mut g = lock(&self.0);
        if let Some(e) = &g.events {
            e.stop.set();
            g.state = State::Busy("Setting your graphics card back to normal…");
        }
    }

    /// Claim the tuner for one job; false if one is already running.
    fn begin(&self, what: &'static str) -> bool {
        let mut g = lock(&self.0);
        if !matches!(g.state, State::Off) {
            return false;
        }
        g.state = State::Busy(what);
        true
    }

    /// `ended` gets the outcome on a background thread, even while the window is hidden.
    pub fn start(
        &self,
        profile: Profile,
        repaint: impl Fn() + Send + 'static,
        ended: impl FnOnce(&Report) + Send + 'static,
    ) {
        if !self.begin("Waiting for you to click Yes in the Windows message…") {
            return;
        }
        let me = self.clone();
        std::thread::spawn(move || {
            let r = me.run(profile, &repaint);
            ended(&r);
            me.finish(r);
            repaint();
        });
    }

    fn run(&self, profile: Profile, repaint: &dyn Fn()) -> Report {
        let refuse = |message: &str| Report { message: message.into(), failed: true, block: None };
        // Ask the card first (read-only), so nobody gets an admin prompt for nothing
        let allowed = Nvml::open().and_then(|g| g.limits()).is_ok_and(|l| tune::plan(profile, &l).is_ok());
        if !allowed {
            return refuse(End::Unsupported.message());
        }
        let pid = std::process::id();
        let Some(events) = Events::create(pid).map(Arc::new) else { return refuse(End::Setup.message()) };
        let process = match launch_admin(&format!("--gpu-tune {} {pid}", profile.id())) {
            Launch::Started(p) => p,
            Launch::Declined => return refuse("You didn't give permission, so nothing was changed."),
            Launch::Failed => return refuse(End::Setup.message()),
        };
        lock(&self.0).events = Some(events.clone());
        let end = follow(&process, &events, FROZEN_AFTER, || {
            self.set_state(State::Trial { profile, since: Instant::now() });
            repaint();
        });
        report(end, Some(profile))
    }

    /// Restore factory settings even if another app changed them.
    pub fn reset(&self, repaint: impl Fn() + Send + 'static) {
        if !self.begin("Setting your graphics card back to normal…") {
            return;
        }
        let me = self.clone();
        std::thread::spawn(move || {
            let r = match launch_admin("--gpu-tune-reset") {
                Launch::Started(p) => report(wait_for_end(&p, RESET_TIMEOUT_MS), None),
                Launch::Declined => Report {
                    message: "You didn't give permission, so nothing was changed.".into(),
                    failed: true,
                    block: None,
                },
                Launch::Failed => Report { message: End::Setup.message().into(), failed: true, block: None },
            };
            me.finish(r);
            repaint();
        });
    }

    #[cfg(test)]
    pub fn in_state(s: State) -> Tuner {
        let t = Tuner::default();
        t.set_state(s);
        t
    }
}

#[cfg(test)]
mod tests {
    //! Real Windows events and processes, but only ever the simulated graphics card.
    //! Nothing here opens NVML or asks for administrator rights.
    use super::*;
    use crate::tune::sim::SimGpu;

    #[test]
    fn nvml_struct_matches_the_official_header() {
        assert_eq!(std::mem::size_of::<ClockOffset>(), 24);
        assert_eq!(std::mem::offset_of!(ClockOffset, offset_mhz), 12);
        assert_eq!(ClockOffset::graphics(45).version, 0x0100_0018);
    }

    #[test]
    fn nvml_codes() {
        assert_eq!(check(0), Ok(()));
        assert_eq!(check(2), Err(GpuError::Unsupported));
        assert_eq!(check(3), Err(GpuError::Unsupported));
        assert_eq!(check(4), Err(GpuError::NoPermission));
        assert_eq!(check(15), Err(GpuError::Other));
        assert_eq!(check(999), Err(GpuError::Other));
    }

    /// Each test gets its own event names by using a made-up app pid, with a real
    /// process handle that the test controls.
    fn session(fake_pid: u32, app: Handle) -> (Events, WinSession) {
        let events = Events::create(fake_pid).unwrap();
        (events, WinSession { app, events: Events::open(fake_pid).unwrap() })
    }

    fn own_process() -> Handle {
        Handle::new(unsafe { OpenProcess(SYNCHRONIZE, 0, std::process::id()) }).unwrap()
    }

    #[test]
    fn stop_button_reaches_the_guard_through_windows_events() {
        let (ui, s) = session(4_000_000_001, own_process());
        let guard = std::thread::spawn(move || {
            let gpu = SimGpu::default();
            // a plugged-in state isn't guaranteed on every machine, so skip that check
            struct PluggedIn(WinSession);
            impl Session for PluggedIn {
                fn now_ms(&self) -> u64 {
                    self.0.now_ms()
                }
                fn wait(&self, ms: u64) {
                    self.0.wait(ms)
                }
                fn app_alive(&self) -> bool {
                    self.0.app_alive()
                }
                fn stop_requested(&self) -> bool {
                    self.0.stop_requested()
                }
                fn kept(&self) -> bool {
                    self.0.kept()
                }
                fn on_battery(&self) -> bool {
                    false
                }
                fn applied(&self) {
                    self.0.applied()
                }
            }
            let end = tune::guard(&gpu, &PluggedIn(s), Profile::UndervoltLight);
            (end, gpu.is_factory())
        });
        assert!(ui.applied.signaled(10_000), "the guard reports that the trial began");
        ui.keep.set();
        ui.stop.set();
        assert_eq!(guard.join().unwrap(), (End::Stopped, true));
    }

    #[test]
    fn a_new_session_clears_signals_left_by_the_previous_guard() {
        let pid = 4_000_000_006;
        let old = Events::create(pid).unwrap();
        for signal in [&old.applied, &old.keep, &old.stop] {
            signal.set();
            assert!(signal.signaled(0));
        }

        // Keep the old handles alive so the new session reopens the same events.
        let new = Events::create(pid).unwrap();
        assert!(!new.applied.signaled(0));
        assert!(!new.keep.signaled(0));
        assert!(!new.stop.signaled(0));
    }

    #[test]
    fn keeping_and_stopping_a_trial_notify_the_guard_and_update_the_ui_state() {
        let (events, guard) = session(4_000_000_007, own_process());
        let profile = Profile::OvervoltLight;
        let tuner = Tuner::in_state(State::Trial { profile, since: Instant::now() });
        lock(&tuner.0).events = Some(Arc::new(events));

        tuner.keep();
        assert!(guard.kept());
        assert!(!guard.stop_requested());
        assert!(matches!(tuner.state(), State::On { profile: active } if active == profile));

        tuner.stop();
        assert!(guard.stop_requested());
        assert!(matches!(tuner.state(), State::Busy(_)));
        tuner.finish(report(Some(End::Stopped), Some(profile)));
        assert!(matches!(tuner.state(), State::Off));
        assert!(!tuner.take_report().unwrap().failed);
        assert!(tuner.take_report().is_none());
    }

    #[test]
    fn a_frozen_guard_is_noticed_and_told_to_stop() {
        // our own process stands in for a guard that never ends
        let events = Events::create(4_000_000_005).unwrap();
        events.applied.set();
        let mut began = false;
        assert_eq!(follow(&own_process(), &events, 3, || began = true), None);
        assert!(began && events.stop.signaled(0));
    }

    #[test]
    fn a_frozen_reset_gives_up_and_asks_for_a_restart() {
        // our own process stands in for a reset that never ends
        let end = wait_for_end(&own_process(), 50);
        assert_eq!(end, None);
        let r = report(end, None);
        assert!(r.failed && r.block.is_none() && r.message.contains("restart"));
    }

    #[test]
    fn guard_notices_when_the_app_process_ends() {
        let mut child = std::process::Command::new("cmd").args(["/c", "exit 0"]).spawn().unwrap();
        let app = Handle::new(unsafe { OpenProcess(SYNCHRONIZE, 0, child.id()) }).unwrap();
        let (_ui, s) = session(4_000_000_002, app);
        child.wait().unwrap();
        assert!(!s.app_alive());
        let (_ui, s) = session(4_000_000_003, own_process());
        assert!(s.app_alive());
    }

    #[test]
    fn guard_refuses_to_run_without_the_app() {
        // no such process or events: it must stop before touching any hardware
        assert_eq!(guard_main(Profile::UndervoltLight, 4_000_000_004), End::Setup.code());
    }

    #[test]
    fn a_vanished_guard_tells_the_user_to_restart() {
        let r = report(None, Some(Profile::UndervoltLight));
        assert!(r.message.contains("restart"));
        assert_eq!(r.block, Some(Profile::UndervoltLight));
        let r = report(Some(End::Stopped), Some(Profile::UndervoltLight));
        assert!(!r.failed && r.block.is_none());
        assert!(report(Some(End::NotConfirmed), Some(Profile::UndervoltLight)).block.is_none());
    }

    #[test]
    fn one_job_at_a_time() {
        let t = Tuner::default();
        assert!(t.begin("x"));
        assert!(!t.begin("y"));
        t.finish(report(Some(End::Stopped), None));
        assert!(t.take_report().is_some());
        assert!(t.begin("z"));
        // keep/stop without a session do nothing
        t.keep();
        t.stop();
        assert!(matches!(t.state(), State::Busy("z")));
    }
}
