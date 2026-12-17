//! Windows release builds abort immediately on allocation failure. Prepare the file and
//! dump thread ahead of time so the failing thread only needs stack storage.
use std::alloc::{GlobalAlloc, Layout, System};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::mem::size_of_val;
use std::os::windows::io::AsRawHandle;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use windows_sys::Win32::System::{
    Diagnostics::Debug::{MiniDumpNormal, MiniDumpWriteDump, RtlCaptureStackBackTrace},
    LibraryLoader::GetModuleHandleW,
    ProcessStatus::{
        GetPerformanceInfo, GetProcessMemoryInfo, PERFORMANCE_INFORMATION,
        PROCESS_MEMORY_COUNTERS_EX,
    },
    Threading::{GetCurrentProcess, GetCurrentThreadId, Sleep},
};

struct Reporter {
    log: File,
    base: usize,
    writer: std::thread::Thread,
}

static REPORTER: OnceLock<Reporter> = OnceLock::new();
static STARTED: AtomicBool = AtomicBool::new(false);
static FINISHED: AtomicBool = AtomicBool::new(false);

pub fn install(role: &str) -> std::io::Result<()> {
    let dir = crate::paths::data_dir().join("crashes");
    std::fs::create_dir_all(&dir)?;
    let log = dir.join(format!("{role}.log"));
    if log.metadata().is_ok_and(|m| m.len() > 256 * 1024) {
        let _ = std::fs::rename(&log, log.with_extension("log.1"));
    }
    let log = OpenOptions::new().create(true).append(true).open(log)?;
    let dump = dir.join(format!("{role}.dmp"));
    let writer = std::thread::Builder::new()
        .name("minidump".into())
        .spawn(move || {
            loop {
                std::thread::park();
                if STARTED.load(Ordering::Acquire) {
                    break;
                }
            }
            // A normal minidump contains thread stacks and module information. Keep one per role.
            let saved = File::create(dump).and_then(|file| {
                // SAFETY: both the process and file handles remain valid throughout this synchronous call.
                let ok = unsafe {
                    MiniDumpWriteDump(
                        GetCurrentProcess(),
                        std::process::id(),
                        file.as_raw_handle(),
                        MiniDumpNormal,
                        null(),
                        null(),
                        null(),
                    )
                };
                if ok == 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
            if let Some(r) = REPORTER.get() {
                let _ = writeln!(
                    &r.log,
                    "minidump={}",
                    saved.err().and_then(|e| e.raw_os_error()).unwrap_or(0)
                );
            }
            FINISHED.store(true, Ordering::Release);
        })?;
    // SAFETY: a null module name selects the executable of this process.
    let base = unsafe { GetModuleHandleW(null()) } as usize;
    let _ = REPORTER.set(Reporter {
        log,
        base,
        writer: writer.thread().clone(),
    });
    if cfg!(panic = "abort") {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            record("panic", 0, 0);
            previous(info);
        }));
    }
    Ok(())
}

pub(crate) fn process_memory() -> Option<PROCESS_MEMORY_COUNTERS_EX> {
    let mut process = PROCESS_MEMORY_COUNTERS_EX::default();
    // SAFETY: the caller owns the Win32 buffer and supplies its full size.
    let ok = unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&raw mut process).cast(),
            size_of_val(&process) as u32,
        )
    };
    (ok != 0).then_some(process)
}

fn record(reason: &str, size: usize, align: usize) {
    let Some(r) = REPORTER.get() else { return };
    if STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let process = process_memory().unwrap_or_default();
    let mut system = PERFORMANCE_INFORMATION::default();
    let mut frames = [null_mut(); 48];
    // SAFETY: output buffers have the Win32 layouts and lengths supplied below.
    let (tid, depth) = unsafe {
        GetPerformanceInfo(&mut system, size_of_val(&system) as u32);
        let count =
            RtlCaptureStackBackTrace(0, frames.len() as u32, frames.as_mut_ptr(), null_mut());
        (GetCurrentThreadId(), count as usize)
    };
    let mut log = &r.log;
    let _=writeln!(log, "unix={} version={} pid={} tid={tid} reason={reason} requested={size} alignment={align} private={} peak_commit={} system_commit_pages={} limit_pages={} page_size={} base={:#x}",
        crate::util::now(),env!("CARGO_PKG_VERSION"),std::process::id(),process.PrivateUsage,process.PeakPagefileUsage,system.CommitTotal,system.CommitLimit,system.PageSize,r.base);
    for frame in frames.iter().take(depth) {
        let _ = write!(log, " {:#x}", (*frame as usize).wrapping_sub(r.base));
    }
    let _ = writeln!(log);
    r.writer.unpark();
    // Bound the delay even if DbgHelp needs a lock held by this thread.
    for _ in 0..500 {
        if FINISHED.load(Ordering::Acquire) {
            break;
        }
        // SAFETY: Sleep has no pointer arguments.
        unsafe { Sleep(10) };
    }
}

struct CheckedSystem;

#[global_allocator]
static ALLOCATOR: CheckedSystem = CheckedSystem;

fn check(p: *mut u8, size: usize, align: usize) -> *mut u8 {
    if p.is_null() {
        record("allocation_failed", size, align);
    }
    p
}

// SAFETY: all requests, layouts and returned pointers pass through to System unchanged.
unsafe impl GlobalAlloc for CheckedSystem {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        check(unsafe { System.alloc(l) }, l.size(), l.align())
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        check(unsafe { System.alloc_zeroed(l) }, l.size(), l.align())
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        check(unsafe { System.realloc(p, l, n) }, n, l.align())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dump_and_log_from_isolated_process() {
        // An isolated process owns the allocator hook and its one-shot writer.
        if std::env::var_os("NOD_TEST_DUMP").is_some() {
            install("probe").unwrap();
            check(null_mut(), 123456, 16);
            assert!(FINISHED.load(Ordering::Acquire));
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "diagnostics::tests::dump_and_log_from_isolated_process",
            ])
            .env("NOD_TEST_DUMP", "1")
            .env("NOD_HOME", dir.path())
            .status()
            .unwrap();
        assert!(status.success());
        let report = dir.path().join("crashes");
        let log = std::fs::read_to_string(report.join("probe.log")).unwrap();
        assert!(log.contains("requested=123456 alignment=16"));
        assert!(log.contains("minidump=0"));
        let mut signature = [0; 4];
        std::io::Read::read_exact(
            &mut File::open(report.join("probe.dmp")).unwrap(),
            &mut signature,
        )
        .unwrap();
        assert_eq!(&signature, b"MDMP");
    }
}
