//! Embeds `packaging/assets/rdptab.ico` (resource ID `1`) and Win32 `VERSIONINFO` metadata
//! into `rdptab.exe` using the native Windows SDK `rc.exe` (zero extra Cargo dependencies).

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../packaging/assets/rdptab.ico");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let ico_path = manifest_dir
        .join("..")
        .join("..")
        .join("packaging")
        .join("assets")
        .join("rdptab.ico");
    let ico_abs = fs::canonicalize(&ico_path).unwrap_or(ico_path);
    let ico_str = ico_abs.to_string_lossy();
    let ico_clean = ico_str
        .strip_prefix(r"\\?\")
        .unwrap_or(&ico_str)
        .replace('\\', "\\\\");

    let pkg_ver = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.1.0".to_owned());
    let (maj, min, pat) = parse_ver_triple(&pkg_ver);

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let rc_path = out_dir.join("rdptab.rc");
    let res_path = out_dir.join("rdptab.res");

    let rc_content = format!(
        r#"1 ICON "{ico_clean}"

1 VERSIONINFO
FILEVERSION {maj},{min},{pat},0
PRODUCTVERSION {maj},{min},{pat},0
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904B0"
        BEGIN
            VALUE "CompanyName", "BlueBlock\0"
            VALUE "FileDescription", "RDPTab - Fast Native Tabbed RDP Client\0"
            VALUE "FileVersion", "{pkg_ver}\0"
            VALUE "InternalName", "rdptab\0"
            VALUE "LegalCopyright", "Dual-licensed under MIT OR Apache-2.0\0"
            VALUE "OriginalFilename", "rdptab.exe\0"
            VALUE "ProductName", "RDPTab\0"
            VALUE "ProductVersion", "{pkg_ver}\0"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x0409, 1200
    END
END
"#
    );

    fs::write(&rc_path, rc_content).expect("write rdptab.rc");

    let rc_exe = find_rc_exe().unwrap_or_else(|| {
        panic!(
            "Windows SDK rc.exe not found in PATH or Windows Kits; install the Windows 10/11 SDK"
        )
    });

    let status = Command::new(&rc_exe)
        .args(["/nologo", "/fo"])
        .arg(&res_path)
        .arg(&rc_path)
        .status()
        .unwrap_or_else(|e| panic!("failed to invoke {}: {e}", rc_exe.display()));
    assert!(
        status.success(),
        "rc.exe failed with exit code {:?}",
        status.code()
    );

    println!("cargo:rustc-link-arg-bin=rdptab={}", res_path.display());
}

fn parse_ver_triple(ver: &str) -> (u16, u16, u16) {
    let core = ver.split('-').next().unwrap_or(ver);
    let mut parts = core.split('.');
    let maj = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let min = parts.next().and_then(|s| s.parse().ok()).unwrap_or(1);
    let pat = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    (maj, min, pat)
}

fn find_rc_exe() -> Option<PathBuf> {
    if let Ok(path_var) = env::var("PATH") {
        for dir in env::split_paths(&path_var) {
            let cand = dir.join("rc.exe");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }

    let kits_bin = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    if kits_bin.is_dir()
        && let Ok(entries) = fs::read_dir(kits_bin)
    {
        let mut versions: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        versions.sort();
        versions.reverse();
        for ver_dir in versions {
            let cand = ver_dir.join("x64").join("rc.exe");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }

    None
}
