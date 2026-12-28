//! Thin wrappers over the Windows APIs ThermCheck needs.
//!
//! PDH (performance counters), DXGI (graphics adapters), NVML (NVIDIA driver)
//! and the power-mode overlay functions are loaded at runtime with
//! LoadLibrary/GetProcAddress, so the program builds with any Rust toolchain
//! and still starts on machines that lack one of them (e.g. no NVIDIA GPU).
#![allow(non_snake_case, clippy::upper_case_acronyms)]

use std::collections::HashMap;
use std::ffi::{c_void, CString};
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::OnceLock;

use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn from_wide_ptr(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut n = 0;
    while *p.add(n) != 0 {
        n += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
}

/// Load `name` from `dll` as a function pointer of type `T`.
fn load<T: Copy>(dll: &str, name: &str) -> Option<T> {
    unsafe {
        let h = LoadLibraryW(wide(dll).as_ptr());
        if h.is_null() {
            return None;
        }
        let c = CString::new(name).ok()?;
        let f = GetProcAddress(h, c.as_ptr() as *const u8)?;
        Some(std::mem::transmute_copy::<_, T>(&f))
    }
}

/// Run a hidden PowerShell command and return stdout.
pub fn powershell(script: &str) -> Option<String> {
    let out = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

// ============================================================================
// PDH: performance counters
// ============================================================================

type PdhOpenQuery = unsafe extern "system" fn(*const u16, usize, *mut isize) -> u32;
type PdhAddCounter = unsafe extern "system" fn(isize, *const u16, usize, *mut isize) -> u32;
type PdhCollect = unsafe extern "system" fn(isize) -> u32;
type PdhGetArray = unsafe extern "system" fn(isize, u32, *mut u32, *mut u32, *mut c_void) -> u32;
type PdhClose = unsafe extern "system" fn(isize) -> u32;

struct PdhApi {
    open: PdhOpenQuery,
    add: PdhAddCounter,
    collect: PdhCollect,
    get_array: PdhGetArray,
    close: PdhClose,
}

fn pdh() -> Option<&'static PdhApi> {
    static API: OnceLock<Option<PdhApi>> = OnceLock::new();
    API.get_or_init(|| {
        Some(PdhApi {
            open: load("pdh.dll", "PdhOpenQueryW")?,
            add: load("pdh.dll", "PdhAddEnglishCounterW")?,
            collect: load("pdh.dll", "PdhCollectQueryData")?,
            get_array: load("pdh.dll", "PdhGetFormattedCounterArrayW")?,
            close: load("pdh.dll", "PdhCloseQuery")?,
        })
    })
    .as_ref()
}

#[repr(C)]
struct FmtValue {
    cstatus: u32,
    value: f64,
}

#[repr(C)]
struct FmtItem {
    name: *const u16,
    value: FmtValue,
}

const PDH_FMT_DOUBLE: u32 = 0x0000_0200;
const PDH_FMT_NOCAP100: u32 = 0x0000_8000;
const PDH_MORE_DATA: u32 = 0x8000_07D2;

/// A PDH query with several (possibly wildcard) counters. Reading these
/// counters does not wake a sleeping NVIDIA GPU.
pub struct CounterSet {
    query: isize,
    counters: HashMap<&'static str, isize>,
}

// The handles are plain values owned by this struct; PDH is thread-safe.
unsafe impl Send for CounterSet {}

impl CounterSet {
    pub fn new(paths: &[(&'static str, &str)]) -> Option<Self> {
        let api = pdh()?;
        let mut query = 0isize;
        if unsafe { (api.open)(std::ptr::null(), 0, &mut query) } != 0 {
            return None;
        }
        let mut counters = HashMap::new();
        for (name, path) in paths {
            let mut h = 0isize;
            if unsafe { (api.add)(query, wide(path).as_ptr(), 0, &mut h) } == 0 {
                counters.insert(*name, h);
            }
        }
        let cs = CounterSet { query, counters };
        cs.collect();
        Some(cs)
    }

    pub fn collect(&self) {
        if let Some(api) = pdh() {
            unsafe { (api.collect)(self.query) };
        }
    }

    /// `{instance name: value}` for a counter; values of duplicate instances are summed.
    pub fn read(&self, name: &str) -> HashMap<String, f64> {
        let mut out = HashMap::new();
        let (Some(api), Some(&h)) = (pdh(), self.counters.get(name)) else {
            return out;
        };
        let fmt = PDH_FMT_DOUBLE | PDH_FMT_NOCAP100;
        let (mut size, mut count) = (0u32, 0u32);
        let status = unsafe { (api.get_array)(h, fmt, &mut size, &mut count, std::ptr::null_mut()) };
        if status != PDH_MORE_DATA || size == 0 {
            return out;
        }
        // u64 buffer keeps the f64 fields 8-byte aligned
        let mut buf = vec![0u64; (size as usize).div_ceil(8) + 1];
        let status = unsafe { (api.get_array)(h, fmt, &mut size, &mut count, buf.as_mut_ptr() as *mut c_void) };
        if status != 0 {
            return out;
        }
        let items = buf.as_ptr() as *const FmtItem;
        for i in 0..count as usize {
            let item = unsafe { &*items.add(i) };
            if item.value.cstatus <= 1 {
                let key = unsafe { from_wide_ptr(item.name) };
                *out.entry(key).or_insert(0.0) += item.value.value;
            }
        }
        out
    }

    pub fn read_one(&self, name: &str) -> Option<f64> {
        self.read(name).into_values().next()
    }
}

impl Drop for CounterSet {
    fn drop(&mut self) {
        if let Some(api) = pdh() {
            unsafe { (api.close)(self.query) };
        }
    }
}

// ============================================================================
// DXGI: which graphics adapters exist
// ============================================================================

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Guid {
    pub d1: u32,
    pub d2: u16,
    pub d3: u16,
    pub d4: [u8; 8],
}

impl Guid {
    pub fn parse(s: &str) -> Option<Guid> {
        let h: String = s.chars().filter(|c| c.is_ascii_hexdigit()).collect();
        if h.len() != 32 {
            return None;
        }
        let b = |i: usize, n: usize| u64::from_str_radix(&h[i..i + n], 16).ok();
        let mut d4 = [0u8; 8];
        for (k, v) in d4.iter_mut().enumerate() {
            *v = b(16 + k * 2, 2)? as u8;
        }
        Some(Guid { d1: b(0, 8)? as u32, d2: b(8, 4)? as u16, d3: b(12, 4)? as u16, d4 })
    }

    pub fn to_string_lower(self) -> String {
        let d = self.d4;
        format!(
            "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            self.d1, self.d2, self.d3, d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]
        )
    }
}

#[derive(Clone, Debug)]
pub struct Adapter {
    pub name: String,
    pub vendor: &'static str,
    /// e.g. "luid_0x00000000_0x0000d1a2" (lower-case, as in PDH instance names)
    pub luid_key: String,
    pub dedicated_mb: u64,
}

impl Adapter {
    pub fn is_discrete(&self) -> bool {
        self.vendor == "NVIDIA" || (self.vendor == "AMD" && self.dedicated_mb >= 2048)
    }
}

#[repr(C)]
struct DxgiAdapterDesc1 {
    description: [u16; 128],
    vendor_id: u32,
    device_id: u32,
    sub_sys_id: u32,
    revision: u32,
    dedicated_video_memory: usize,
    dedicated_system_memory: usize,
    shared_system_memory: usize,
    luid_low: u32,
    luid_high: i32,
    flags: u32,
}

/// Look up a COM method by vtable slot.
unsafe fn vfn(obj: *mut c_void, slot: usize) -> usize {
    let vtbl = *(obj as *const *const usize);
    *vtbl.add(slot)
}

pub fn list_adapters() -> Vec<Adapter> {
    type CreateFactory = unsafe extern "system" fn(*const Guid, *mut *mut c_void) -> i32;
    type EnumAdapters1 = unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32;
    type GetDesc1 = unsafe extern "system" fn(*mut c_void, *mut DxgiAdapterDesc1) -> i32;
    type Release = unsafe extern "system" fn(*mut c_void) -> u32;

    // IID_IDXGIFactory1 {770aae78-f26f-4dba-a829-253c83d1b387}
    let iid = Guid { d1: 0x770AAE78, d2: 0xF26F, d3: 0x4DBA, d4: [0xA8, 0x29, 0x25, 0x3C, 0x83, 0xD1, 0xB3, 0x87] };
    let mut out = Vec::new();
    let Some(create) = load::<CreateFactory>("dxgi.dll", "CreateDXGIFactory1") else {
        return out;
    };
    unsafe {
        let mut factory: *mut c_void = std::ptr::null_mut();
        if create(&iid, &mut factory) != 0 || factory.is_null() {
            return out;
        }
        // IDXGIFactory1::EnumAdapters1 = slot 12; IDXGIAdapter1::GetDesc1 = slot 10; Release = slot 2
        let enum1: EnumAdapters1 = std::mem::transmute(vfn(factory, 12));
        let mut i = 0;
        loop {
            let mut adapter: *mut c_void = std::ptr::null_mut();
            if enum1(factory, i, &mut adapter) != 0 || adapter.is_null() {
                break;
            }
            i += 1;
            let mut d: DxgiAdapterDesc1 = std::mem::zeroed();
            let get_desc: GetDesc1 = std::mem::transmute(vfn(adapter, 10));
            let ok = get_desc(adapter, &mut d) == 0;
            let release: Release = std::mem::transmute(vfn(adapter, 2));
            release(adapter);
            if !ok || d.flags & 2 != 0 {
                continue; // software adapter (Microsoft Basic Render Driver)
            }
            let luid_key = format!("luid_0x{:08x}_0x{:08x}", d.luid_high as u32, d.luid_low);
            if out.iter().any(|a: &Adapter| a.luid_key == luid_key) {
                continue;
            }
            let len = d.description.iter().position(|&c| c == 0).unwrap_or(128);
            out.push(Adapter {
                name: String::from_utf16_lossy(&d.description[..len]).trim().to_string(),
                vendor: match d.vendor_id {
                    0x10DE => "NVIDIA",
                    0x1002 => "AMD",
                    0x8086 => "Intel",
                    0x1414 => "Microsoft",
                    _ => "Other",
                },
                luid_key,
                dedicated_mb: (d.dedicated_video_memory / 1_048_576) as u64,
            });
        }
        let release: Release = std::mem::transmute(vfn(factory, 2));
        release(factory);
    }
    out
}

/// "pid_1234_luid_0x0_0xd1a2_phys_0_eng_0_engtype_3D" -> (1234, "luid_0x..._0x...", "3d")
pub fn parse_engine_instance(instance: &str) -> Option<(u32, String, String)> {
    let low = instance.to_lowercase();
    let parts: Vec<&str> = low.split('_').collect();
    let pi = parts.iter().position(|p| *p == "pid")?;
    let pid = parts.get(pi + 1)?.parse().ok()?;
    let li = parts.iter().position(|p| *p == "luid")?;
    let luid = format!("luid_{}_{}", parts.get(li + 1)?, parts.get(li + 2)?);
    let etype = low.rsplit_once("engtype_").map(|x| x.1.to_string()).unwrap_or_default();
    Some((pid, luid, etype))
}

// ============================================================================
// NVML: NVIDIA temperature / power (only call when the GPU is already awake)
// ============================================================================

pub struct NvidiaInfo {
    pub temp: Option<f32>,
    pub power_w: Option<f32>,
}

pub fn nvidia_details() -> Option<NvidiaInfo> {
    type Init = unsafe extern "C" fn() -> i32;
    type Handle = unsafe extern "C" fn(u32, *mut *mut c_void) -> i32;
    type Temp = unsafe extern "C" fn(*mut c_void, u32, *mut u32) -> i32;
    type Power = unsafe extern "C" fn(*mut c_void, *mut u32) -> i32;
    let init: Init = load("nvml.dll", "nvmlInit_v2")?;
    let shutdown: Init = load("nvml.dll", "nvmlShutdown")?;
    let handle: Handle = load("nvml.dll", "nvmlDeviceGetHandleByIndex_v2")?;
    let temp_fn: Temp = load("nvml.dll", "nvmlDeviceGetTemperature")?;
    let power_fn: Option<Power> = load("nvml.dll", "nvmlDeviceGetPowerUsage");
    unsafe {
        if init() != 0 {
            return None;
        }
        let mut dev = std::ptr::null_mut();
        let mut info = NvidiaInfo { temp: None, power_w: None };
        if handle(0, &mut dev) == 0 {
            let mut t = 0u32;
            if temp_fn(dev, 0, &mut t) == 0 {
                info.temp = Some(t as f32);
            }
            if let Some(p) = power_fn {
                let mut mw = 0u32;
                if p(dev, &mut mw) == 0 {
                    info.power_w = Some(mw as f32 / 1000.0);
                }
            }
        }
        shutdown();
        Some(info)
    }
}

// ============================================================================
// Power: Windows power mode (Settings > System > Power & battery), battery
// ============================================================================

pub const EFFICIENCY: &str = "961cc777-2547-4f9d-8174-7d86181b8a7a";
pub const BALANCED: &str = "00000000-0000-0000-0000-000000000000";
pub const BETTER_PERFORMANCE: &str = "3af9b8d9-7c97-431d-ad78-34a8bfea439f";
pub const PERFORMANCE: &str = "ded574b5-45a0-4f42-8737-46345c09c238";

pub fn power_mode_name(guid: Option<&str>) -> &'static str {
    match guid {
        Some(EFFICIENCY) => "Best power efficiency",
        Some(BALANCED) => "Balanced",
        Some(BETTER_PERFORMANCE) => "Better performance",
        Some(PERFORMANCE) => "Best performance",
        _ => "Unknown",
    }
}

pub fn get_power_mode() -> Option<String> {
    type Get = unsafe extern "system" fn(*mut Guid) -> u32;
    let f: Get = load("powrprof.dll", "PowerGetEffectiveOverlayScheme")?;
    let mut g = Guid::default();
    (unsafe { f(&mut g) } == 0).then(|| g.to_string_lower())
}

pub fn set_power_mode(guid: &str) -> bool {
    type Set = unsafe extern "system" fn(Guid) -> u32;
    let (Some(f), Some(g)) = (load::<Set>("powrprof.dll", "PowerSetActiveOverlayScheme"), Guid::parse(guid)) else {
        return false;
    };
    unsafe { f(g) == 0 }
}

pub struct Battery {
    #[allow(dead_code)]
    pub present: bool,
    pub on_battery: bool,
    pub percent: Option<f32>,
    pub secs_left: Option<u32>,
}

pub fn battery() -> Battery {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    let mut s: SYSTEM_POWER_STATUS = unsafe { std::mem::zeroed() };
    if unsafe { GetSystemPowerStatus(&mut s) } == 0 {
        return Battery { present: false, on_battery: false, percent: None, secs_left: None };
    }
    let present = s.BatteryFlag != 128 && s.BatteryFlag != 255;
    Battery {
        present,
        on_battery: present && s.ACLineStatus == 0,
        percent: (present && s.BatteryLifePercent <= 100).then_some(s.BatteryLifePercent as f32),
        secs_left: (s.BatteryLifeTime != u32::MAX && s.ACLineStatus == 0).then_some(s.BatteryLifeTime),
    }
}

/// Discharge rate in watts from the battery driver (None when charging/unknown).
pub fn battery_drain_watts() -> Option<f32> {
    let out = powershell(
        "Get-CimInstance -Namespace root\\wmi -ClassName BatteryStatus | \
         Select-Object DischargeRate,Discharging | ConvertTo-Json -Compress",
    )?;
    let v: serde_json::Value = serde_json::from_str(&out).ok()?;
    let v = if v.is_array() { v.get(0)?.clone() } else { v };
    if !v.get("Discharging")?.as_bool()? {
        return None;
    }
    let rate = v.get("DischargeRate")?.as_f64()?;
    (rate > 0.0).then_some((rate / 1000.0) as f32)
}

// ============================================================================
// Window helpers (show/hide the main window from the tray)
// ============================================================================

pub fn show_window(hwnd: isize) {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    if hwnd == 0 {
        return;
    }
    let h = hwnd as *mut c_void;
    unsafe {
        ShowWindow(h, if IsIconic(h) != 0 { SW_RESTORE } else { SW_SHOW });
        SetForegroundWindow(h);
    }
}

pub fn window_visible(hwnd: isize) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible;
    hwnd != 0 && unsafe { IsWindowVisible(hwnd as *mut c_void) != 0 }
}

pub fn hide_window(hwnd: isize) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_HIDE};
    if hwnd != 0 {
        unsafe { ShowWindow(hwnd as *mut c_void, SW_HIDE) };
    }
}

pub fn find_window(title: &str) -> isize {
    use windows_sys::Win32::UI::WindowsAndMessaging::FindWindowW;
    unsafe { FindWindowW(std::ptr::null(), wide(title).as_ptr()) as isize }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guid_parsing_accepts_braces_and_upper_case() {
        let g = Guid::parse("{961CC777-2547-4F9D-8174-7D86181B8A7A}").unwrap();
        assert_eq!(g.to_string_lower(), EFFICIENCY);
        assert!(Guid::parse("xyz").is_none());
        assert!(Guid::parse("961cc777-2547-4f9d-8174").is_none());
        assert!(Guid::parse("").is_none());
    }

    #[test]
    fn power_mode_names() {
        assert_eq!(power_mode_name(Some(EFFICIENCY)), "Best power efficiency");
        assert_eq!(power_mode_name(Some(BALANCED)), "Balanced");
        assert_eq!(power_mode_name(Some(BETTER_PERFORMANCE)), "Better performance");
        assert_eq!(power_mode_name(Some(PERFORMANCE)), "Best performance");
        assert_eq!(power_mode_name(Some("1234")), "Unknown");
        assert_eq!(power_mode_name(None), "Unknown");
    }

    #[test]
    fn engine_instances_with_spaces_and_odd_input() {
        let (pid, luid, etype) =
            parse_engine_instance("pid_42_luid_0x00000000_0x0001575B_phys_0_eng_3_engtype_Compute 0").unwrap();
        assert_eq!((pid, luid.as_str(), etype.as_str()), (42, "luid_0x00000000_0x0001575b", "compute 0"));
        assert!(parse_engine_instance("pid_abc_luid_0x0_0x1").is_none());
        assert!(parse_engine_instance("pid_1_phys_0").is_none());
        assert!(parse_engine_instance("pid_1_luid_0x0").is_none());
    }

    #[test]
    fn wide_strings_are_nul_terminated() {
        assert_eq!(wide("ab"), vec![b'a' as u16, b'b' as u16, 0]);
        assert_eq!(wide(""), vec![0]);
        assert_eq!(wide("é").len(), 2);
    }

    #[test]
    fn discrete_gpu_detection() {
        let a = |vendor, mb| Adapter { name: String::new(), vendor, luid_key: String::new(), dedicated_mb: mb };
        assert!(a("NVIDIA", 4096).is_discrete());
        assert!(a("NVIDIA", 0).is_discrete());
        assert!(a("AMD", 8192).is_discrete());
        assert!(!a("AMD", 512).is_discrete(), "Radeon 780M style integrated GPU");
        assert!(!a("Intel", 128).is_discrete());
    }

    #[test]
    fn real_system_readers_do_not_crash() {
        // read-only calls against this machine; values vary, they just must not panic
        let _ = list_adapters();
        let _ = get_power_mode();
        let b = battery();
        if let Some(p) = b.percent {
            assert!((0.0..=100.0).contains(&p));
        }
        if let Some(cs) = CounterSet::new(&[("perf", r"\Processor Information(_Total)\% Processor Performance")]) {
            cs.collect();
            let _ = cs.read("perf");
            assert!(cs.read("not-a-counter").is_empty());
        }
    }
}
