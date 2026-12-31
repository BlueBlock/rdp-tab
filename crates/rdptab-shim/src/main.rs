//! Minimal console-subsystem shim (distributed as `rdptab.com` next to `rdptab.exe`).
//!
//! Because Windows `PATHEXT` resolves `.COM` before `.EXE`, typing `rdptab ...` in PowerShell,
//! CMD, or automation scripts runs this shim synchronously with native stdout/stderr piping and
//! exit codes, while double-clicking or launching `rdptab.exe` from the Start Menu or Desktop
//! never flashes a console window.

use std::env;
use std::process::{Command, ExitCode, Stdio};

fn main() -> ExitCode {
    let Ok(self_exe) = env::current_exe() else {
        eprintln!("rdptab.com: unable to locate current executable path");
        return ExitCode::from(2);
    };
    let Some(dir) = self_exe.parent() else {
        eprintln!("rdptab.com: executable has no parent directory");
        return ExitCode::from(2);
    };
    let target = dir.join("rdptab.exe");

    let status = Command::new(&target)
        .args(env::args_os().skip(1))
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status();

    match status {
        Ok(s) => {
            let code = s.code().unwrap_or(2);
            ExitCode::from(u8::try_from(code.clamp(0, 255)).unwrap_or(2))
        }
        Err(err) => {
            eprintln!("rdptab.com: failed to launch {}: {err}", target.display());
            ExitCode::from(2)
        }
    }
}
