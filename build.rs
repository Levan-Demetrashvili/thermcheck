//! Embeds the app icon and version information into ThermCheck.exe, so File
//! Explorer, the taskbar, Task Manager and "Properties > Details" show them.
//!
//! The icon is drawn by src/icon.rs (the same code the window and tray use) and
//! compiled with GNU `windres`. If `windres` can't be found the build still works,
//! with a warning, and the exe just has the default icon.
//! Set WINDRES to point at a specific windres.exe.

#[path = "src/icon.rs"]
#[allow(dead_code)]
mod icon;

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const ICON_SIZES: [u32; 8] = [16, 20, 24, 32, 40, 48, 64, 256];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/icon.rs");
    println!("cargo:rerun-if-env-changed=WINDRES");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let ico = out.join("ThermCheck.ico");
    fs::write(&ico, icon::ico(&ICON_SIZES)).expect("write icon");
    // Also put a copy next to the exe (<target>/<profile>/) for the installer script.
    // OUT_DIR is <target>/<profile>/build/<package>[-/]<hash>/out (the layout varies by Cargo version).
    if let Some(profile_dir) =
        out.ancestors().find(|p| p.file_name().is_some_and(|n| n == "build")).and_then(Path::parent)
    {
        let _ = fs::copy(&ico, profile_dir.join("ThermCheck.ico"));
    }

    if env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("gnu") {
        println!("cargo:warning=resources are only embedded for the GNU toolchain; the exe will use the default icon");
        return;
    }
    let Some(windres) = find_windres() else {
        println!("cargo:warning=windres not found; the exe will use the default icon (set WINDRES to fix)");
        return;
    };

    let rc = out.join("resources.rc");
    fs::write(&rc, resource_script(&ico)).expect("write resources.rc");
    let obj = out.join("resources.o");

    let mut cmd = Command::new(&windres);
    // windres runs the C preprocessor (gcc) that sits next to it.
    if let Some(dir) = windres.parent() {
        let path = env::var_os("PATH").unwrap_or_default();
        let mut dirs = vec![dir.to_path_buf()];
        dirs.extend(env::split_paths(&path));
        cmd.env("PATH", env::join_paths(dirs).expect("PATH"));
    }
    let status = cmd
        .arg("--input")
        .arg(&rc)
        .arg("--output")
        .arg(&obj)
        .args(["--input-format=rc", "--output-format=coff", "--target=pe-x86-64"])
        .status()
        .unwrap_or_else(|e| panic!("couldn't run {}: {e}", windres.display()));
    assert!(status.success(), "windres failed ({status}) on {}", rc.display());

    println!("cargo:rustc-link-arg-bins={}", obj.display());
}

fn find_windres() -> Option<PathBuf> {
    if let Some(p) = env::var_os("WINDRES") {
        return Some(PathBuf::from(p));
    }
    let on_path = env::var_os("PATH")
        .map(|p| env::split_paths(&p).map(|d| d.join("windres.exe")).find(|f| f.is_file()))
        .unwrap_or_default();
    on_path.or_else(|| {
        ["C:/msys64/ucrt64/bin/windres.exe", "C:/msys64/mingw64/bin/windres.exe"]
            .iter()
            .map(PathBuf::from)
            .find(|p| p.is_file())
    })
}

fn resource_script(ico: &Path) -> String {
    let version = env::var("CARGO_PKG_VERSION").expect("version");
    let nums: Vec<String> = version
        .split(|c: char| !c.is_ascii_digit())
        .filter_map(|s| s.parse::<u16>().ok())
        .chain(std::iter::repeat(0))
        .take(4)
        .map(|n| n.to_string())
        .collect();
    let nums = nums.join(",");
    let desc = env::var("CARGO_PKG_DESCRIPTION").unwrap_or_default().replace('"', "'");
    let ico = ico.display().to_string().replace('\\', "/");
    format!(
        r#"1 ICON "{ico}"
1 VERSIONINFO
FILEVERSION {nums}
PRODUCTVERSION {nums}
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "ThermCheck"
      VALUE "FileDescription", "ThermCheck"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "ThermCheck"
      VALUE "OriginalFilename", "ThermCheck.exe"
      VALUE "ProductName", "ThermCheck"
      VALUE "ProductVersion", "{version}"
      VALUE "Comments", "{desc}"
      VALUE "LegalCopyright", "MIT License"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#
    )
}
