//! A hidden companion waits for the desktop process. A normal exit, an installer
//! shutdown and a user ending the task must leave the application closed.
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, OpenProcess, WaitForSingleObject, INFINITE,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
};

pub const WATCH: &str = "--watch-desktop";
const RECOVERED: &str = "--recovered";

fn companion() -> io::Result<Command> {
    let mut command = Command::new(std::env::current_exe()?);
    crate::util::hide(&mut command);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Ok(command)
}

pub fn arm() -> io::Result<()> {
    if crate::paths::isolated() || cfg!(debug_assertions) {
        return Ok(());
    }
    let mut command = companion()?;
    command.arg(WATCH).arg(std::process::id().to_string());
    if std::env::args().any(|arg| arg == RECOVERED) {
        command.arg(RECOVERED);
    }
    command.spawn()?;
    Ok(())
}

fn restart(code: u32, recovered: bool, uptime: Duration) -> bool {
    // Fail-fast, access violation, heap corruption, stack overflow, out of memory,
    // illegal instruction and an unhandled C++ exception.
    matches!(
        code,
        0xc0000409 | 0xc0000005 | 0xc0000374 | 0xc00000fd | 0xc0000017 | 0xc000001d | 0xe06d7363
    ) && (!recovered || uptime >= Duration::from_secs(300))
}

fn wait_for_exit(pid: u32) -> io::Result<u32> {
    // SAFETY: the returned process handle is owned by this watcher. Waiting on this
    // handle continues to refer to this instance even if Windows reuses the PID.
    unsafe {
        let raw = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        );
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let process = OwnedHandle::from_raw_handle(raw);
        let mut code = 0;
        if WaitForSingleObject(process.as_raw_handle(), INFINITE) != 0
            || GetExitCodeProcess(process.as_raw_handle(), &mut code) == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(code)
    }
}

pub fn watch(args: &[String]) -> io::Result<()> {
    let Some(pid) = args.get(1).and_then(|arg| arg.parse().ok()) else {
        return Ok(());
    };
    let started = Instant::now();
    let code = wait_for_exit(pid)?;
    if restart(
        code,
        args.iter().any(|arg| arg == RECOVERED),
        started.elapsed(),
    ) {
        // Give the old worker time to observe EOF and release daemon.lock.
        std::thread::sleep(Duration::from_secs(2));
        companion()?.args(["--hidden", RECOVERED]).spawn()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observe_real_process_exit_code() {
        if std::env::var_os("NOD_TEST_FAIL_FAST").is_some() {
            // Wait for the parent to close the pipe, then return a simulated exit status.
            let _ = std::io::Read::read(&mut std::io::stdin(), &mut [0]);
            std::process::exit(0xc0000409_u32 as i32);
        }
        let mut child = companion()
            .unwrap()
            .args(["--exact", "recovery::tests::observe_real_process_exit_code"])
            .env("NOD_TEST_FAIL_FAST", "1")
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        drop(child.stdin.take());
        let code = wait_for_exit(child.id()).unwrap();
        child.wait().unwrap();
        assert_eq!(code, 0xc0000409);
        assert!(restart(code, false, Duration::ZERO));
    }

    #[test]
    fn restart_only_after_crashes_and_break_short_restart_loops() {
        let short = Duration::from_secs(2);
        for code in [0, 1, 2, 0xc000013a, 0x40010004] {
            assert!(!restart(code, false, short));
        }
        assert!(restart(0xc0000409, false, short));
        assert!(!restart(0xc0000409, true, short));
        assert!(restart(0xc0000409, true, Duration::from_secs(301)));
    }
}
