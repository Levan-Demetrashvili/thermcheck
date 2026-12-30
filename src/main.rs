#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! ThermCheck: explains in plain words why a Windows laptop or PC is slow, hot or
//! loud, and offers one-click fixes.
//!
//! Usage:  ThermCheck.exe            open the window
//!         ThermCheck.exe --tray     start hidden in the system tray
//!         ThermCheck.exe --page live   open on a page (checkup, live, tuning, history, settings)
//!         ThermCheck.exe --probe    print one snapshot and its findings (debugging)
//!         ThermCheck.exe --help     all options

mod engine;
mod fixes;
mod icon;
mod log;
mod names;
mod rules;
mod sampler;
mod storage;
mod tune;
mod tune_win;
mod ui;
mod win;

fn probe() {
    let mut s = sampler::Sampler::new();
    std::thread::sleep(std::time::Duration::from_millis(1500));
    let t = std::time::Instant::now();
    let snap = s.sample(true);
    println!("sample took {:?}", t.elapsed());
    let mut dbg = snap.clone();
    dbg.apps.clear();
    println!("{dbg:#?}");
    for a in snap.top(sampler::SortBy::Cpu, 5) {
        println!("cpu  {:<28} {:>5.1}%  x{}", a.name, a.cpu, a.count);
    }
    for a in snap.top(sampler::SortBy::Gpu, 3) {
        println!("gpu  {:<28} {:>5.1}% (dGPU {:.1}%)", a.name, a.gpu, a.dgpu);
    }
    for f in rules::check(&snap, "normal") {
        println!("[{}] {} — {}", f.severity, f.title, f.why);
    }
}

const HELP: &str = "ThermCheck - explains why your laptop or PC is slow, hot or loud.

Usage: ThermCheck.exe [options]

  (no options)     open the window and run a check-up
  --tray           start hidden in the system tray
  --page <name>    open on a page: checkup, live, tuning, history, settings
  --probe          print one snapshot and its findings, then exit
  --version        print the version, then exit
  --help           show this help";

#[derive(Debug, PartialEq)]
enum Cli {
    Gui {
        tray: bool,
        page: String,
    },
    Probe,
    Version,
    Help,
    /// Internal: the administrator copy that guards GPU tuning
    GpuTune {
        profile: tune::Profile,
        app_pid: u32,
    },
    /// Internal: restore the GPU's factory settings
    GpuTuneReset,
}

const PAGES: [&str; 5] = ["checkup", "live", "tuning", "history", "settings"];

/// Parse command-line arguments (without the program name). Unknown options
/// are an error so typos don't silently do nothing.
fn parse_args<I: IntoIterator<Item = String>>(args: I) -> Result<Cli, String> {
    let mut tray = false;
    let mut page = String::new();
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--probe" => return Ok(Cli::Probe),
            "--version" | "-V" => return Ok(Cli::Version),
            "--help" | "-h" | "/?" => return Ok(Cli::Help),
            "--gpu-tune" => {
                let profile = it.next().as_deref().and_then(tune::Profile::from_id).ok_or("unknown tuning level")?;
                let app_pid = it.next().and_then(|p| p.parse().ok()).ok_or("--gpu-tune needs a process ID")?;
                return Ok(Cli::GpuTune { profile, app_pid });
            }
            "--gpu-tune-reset" => return Ok(Cli::GpuTuneReset),
            "--tray" => tray = true,
            "--page" => {
                let p = it.next().ok_or("--page needs a page name")?.to_lowercase();
                if !PAGES.contains(&p.as_str()) {
                    return Err(format!("unknown page '{p}' (use one of: {})", PAGES.join(", ")));
                }
                page = p;
            }
            other => return Err(format!("unknown option '{other}'")),
        }
    }
    Ok(Cli::Gui { tray, page })
}

/// Let `--version`/`--help`/`--probe` print to the terminal they were run from
/// (the release build is a windowed app with no console of its own).
fn attach_console() {
    use windows_sys::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

fn main() -> eframe::Result<()> {
    let cli = match parse_args(std::env::args().skip(1)) {
        Ok(cli) => cli,
        Err(e) => {
            attach_console();
            eprintln!("{e}\n\n{HELP}");
            log::error(&format!("bad command line: {e}"));
            std::process::exit(2);
        }
    };
    let (start_hidden, start_page) = match cli {
        Cli::Probe => {
            attach_console();
            probe();
            return Ok(());
        }
        Cli::Version => {
            attach_console();
            println!("ThermCheck {}", ui::VERSION);
            return Ok(());
        }
        Cli::Help => {
            attach_console();
            println!("{HELP}");
            return Ok(());
        }
        Cli::GpuTune { profile, app_pid } => std::process::exit(tune_win::guard_main(profile, app_pid)),
        Cli::GpuTuneReset => std::process::exit(tune_win::reset_main()),
        Cli::Gui { tray, page } => (tray, page),
    };

    log::install_panic_hook(true);
    let listener = match ui::claim_single_instance() {
        ui::Instance::First(listener) => listener,
        ui::Instance::AlreadyRunning => return Ok(()), // it has been asked to show itself
    };
    log::info(&format!("ThermCheck {} starting{}", ui::VERSION, if start_hidden { " in the tray" } else { "" }));

    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title(ui::APP_NAME)
            .with_inner_size([1180.0, 800.0])
            .with_min_inner_size([920.0, 600.0])
            .with_icon(eframe::egui::IconData { rgba: icon::rgba(64), width: 64, height: 64 }),
        ..Default::default()
    };
    let result = eframe::run_native(
        ui::APP_NAME,
        options,
        Box::new(move |cc| Ok(Box::new(ui::App::new(cc, listener, start_hidden, &start_page)))),
    );
    match &result {
        Ok(()) => log::info("ThermCheck closed"),
        Err(e) => log::error(&format!("window system error: {e}")),
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Cli, String> {
        parse_args(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn no_args_opens_the_window() {
        assert_eq!(parse(&[]), Ok(Cli::Gui { tray: false, page: String::new() }));
    }

    #[test]
    fn tray_and_page_combine() {
        assert_eq!(parse(&["--tray", "--page", "Live"]), Ok(Cli::Gui { tray: true, page: "live".into() }));
        for p in PAGES {
            assert!(parse(&["--page", p]).is_ok());
        }
    }

    #[test]
    fn info_modes() {
        assert_eq!(parse(&["--probe"]), Ok(Cli::Probe));
        assert_eq!(parse(&["--version"]), Ok(Cli::Version));
        assert_eq!(parse(&["-h"]), Ok(Cli::Help));
        assert_eq!(parse(&["/?"]), Ok(Cli::Help));
    }

    #[test]
    fn tuning_accepts_only_known_levels() {
        let profile = tune::Profile::UndervoltLight;
        assert_eq!(parse(&["--gpu-tune", "undervolt-light", "42"]), Ok(Cli::GpuTune { profile, app_pid: 42 }));
        assert_eq!(parse(&["--gpu-tune-reset"]), Ok(Cli::GpuTuneReset));
        for bad in [&["--gpu-tune"][..], &["--gpu-tune", "+500", "42"], &["--gpu-tune", "undervolt-light"]] {
            assert!(parse(bad).is_err());
        }
        assert!(parse(&["--gpu-tune", "undervolt-light", "-1"]).is_err());
    }

    #[test]
    fn tuning_parses_the_full_unsigned_process_id_without_truncating() {
        let profile = tune::Profile::OvervoltMedium;
        let max = u32::MAX.to_string();
        let overflow = (u64::from(u32::MAX) + 1).to_string();
        assert_eq!(parse(&["--gpu-tune", profile.id(), &max]), Ok(Cli::GpuTune { profile, app_pid: u32::MAX }));
        assert_eq!(parse(&["--gpu-tune", profile.id(), &overflow]).unwrap_err(), "--gpu-tune needs a process ID");
    }

    #[test]
    fn bad_args_are_rejected_with_a_reason() {
        assert!(parse(&["--page"]).unwrap_err().contains("needs a page"));
        assert!(parse(&["--page", "nope"]).unwrap_err().contains("unknown page"));
        assert!(parse(&["--trya"]).unwrap_err().contains("unknown option"));
    }
}
