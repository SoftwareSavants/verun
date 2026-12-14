//! Detached per-session / per-PTY process shim.
//!
//! Spawned by Verun with `--spec <path>`, this binary detaches into its own
//! session (`setsid`), binds a Unix domain socket, spawns the requested PTY or
//! piped child process, and retains a monotonic-offset output ring buffer so
//! Verun can update or restart and reattach without interrupting running agents,
//! Claude terminal TUIs, shells, or dev servers.

use std::process::ExitCode;

#[cfg(unix)]
fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let mut spec_path = None;
    while let Some(arg) = args.next() {
        if arg == "--spec" {
            spec_path = args.next().map(std::path::PathBuf::from);
        }
    }
    let Some(spec_path) = spec_path else {
        eprintln!("verun-shim: expected --spec <path>");
        return ExitCode::from(2);
    };

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("verun-shim: failed to start runtime: {e}");
            return ExitCode::from(1);
        }
    };

    match rt.block_on(verun_lib::shim::run_from_spec_file(&spec_path)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("verun-shim: {e}");
            ExitCode::from(1)
        }
    }
}

#[cfg(not(unix))]
fn main() -> ExitCode {
    eprintln!("verun-shim: this build target does not support Unix domain sockets.");
    ExitCode::from(2)
}
