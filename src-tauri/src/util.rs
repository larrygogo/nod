//! Logging and child processes (with timeouts, tracking and whole-tree kill).

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};

use crate::paths;

// ---------------------------------------------------------------- logging

struct Logger {
    file: Option<File>,
    path: Option<std::path::PathBuf>,
    /// When the file was (re)opened. The app and its worker share the log, and either may move it aside; reopening
    /// by name every half minute makes the other one follow within that time instead of writing into the old copy.
    opened: std::time::Instant,
    stderr: bool,
}

const LOG_MAX: u64 = 5_000_000;

/// Move a full log aside (one old copy is kept). Checked at start-up and again while running, since the app and its
/// worker can run for weeks.
fn rotate(path: &std::path::Path) {
    if fs::metadata(path)
        .map(|m| m.len() > LOG_MAX)
        .unwrap_or(false)
    {
        let _ = fs::rename(path, path.with_extension("log.1"));
    }
}

static LOGGER: OnceLock<Mutex<Logger>> = OnceLock::new();
static VERBOSE: AtomicBool = AtomicBool::new(false);

pub fn debug_enabled() -> bool {
    VERBOSE.load(Ordering::Relaxed)
}

pub fn setup_logging(verbose: bool, to_file: bool) {
    let file = if to_file {
        let dir = paths::data_dir();
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("autoreview.log");
        rotate(&path);
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .ok()
            .map(|f| (f, path))
    } else {
        None
    };
    let (file, path) = match file {
        Some((f, p)) => (Some(f), Some(p)),
        None => (None, None),
    };
    // A detached daemon's stderr goes to daemon.out; don't duplicate the log file there.
    let stderr = !to_file || std::io::IsTerminal::is_terminal(&std::io::stderr());
    if LOGGER
        .set(Mutex::new(Logger {
            file,
            path,
            opened: std::time::Instant::now(),
            stderr,
        }))
        .is_ok()
    {
        VERBOSE.store(verbose, Ordering::Relaxed);
    }
}

pub fn log(level: &str, msg: &str) {
    let Some(l) = LOGGER.get() else {
        if level != "DEBUG" {
            eprintln!("{level} {msg}");
        }
        return;
    };
    let mut l = l.lock().unwrap_or_else(|e| e.into_inner());
    if level == "DEBUG" && !debug_enabled() {
        return;
    }
    let line = format!(
        "{} {level} {msg}\n",
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
    );
    if l.opened.elapsed() > Duration::from_secs(30) {
        if let Some(p) = l.path.clone() {
            l.file = None;
            rotate(&p);
            l.file = OpenOptions::new().create(true).append(true).open(&p).ok();
        }
        l.opened = std::time::Instant::now();
    }
    if let Some(f) = l.file.as_mut() {
        let _ = f.write_all(line.as_bytes());
    }
    if l.stderr {
        // A detached daemon may have no usable stderr; never fail because of logging.
        let _ = std::io::stderr().write_all(line.as_bytes());
    }
}

#[macro_export]
macro_rules! info { ($($t:tt)*) => { $crate::util::log("INFO", &format!($($t)*)) } }
#[macro_export]
macro_rules! warn { ($($t:tt)*) => { $crate::util::log("WARN", &format!($($t)*)) } }
#[macro_export]
macro_rules! error { ($($t:tt)*) => { $crate::util::log("ERROR", &format!($($t)*)) } }
#[macro_export]
macro_rules! debug { ($($t:tt)*) => { $crate::util::log("DEBUG", &format!($($t)*)) } }

// ---------------------------------------------------------------- processes

#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Review subprocesses that are currently running, keyed by PR, so a "direct approve" can stop them.
fn active() -> &'static Mutex<HashMap<String, u32>> {
    static A: OnceLock<Mutex<HashMap<String, u32>>> = OnceLock::new();
    A.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Reviews that run inside this process, with no child to kill (the API engine), keyed by PR: whether a stop was
/// asked for. The review checks [`stop_requested`] between its requests.
fn in_process() -> &'static Mutex<HashMap<String, bool>> {
    static A: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();
    A.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Registers an in-process review for `key` until dropped.
pub struct InProcess(String);

pub fn track_in_process(key: &str) -> InProcess {
    in_process().lock().unwrap().insert(key.to_string(), false);
    InProcess(key.to_string())
}

impl Drop for InProcess {
    fn drop(&mut self) {
        in_process().lock().unwrap().remove(&self.0);
    }
}

/// Whether [`abort`] was called for the in-process review of `key`.
pub fn stop_requested(key: &str) -> bool {
    in_process()
        .lock()
        .unwrap()
        .get(key)
        .copied()
        .unwrap_or(false)
}

/// Whether a review process for `key` is currently running.
#[cfg(test)]
pub fn abort_target_exists(key: &str) -> bool {
    active().lock().unwrap().contains_key(key) || in_process().lock().unwrap().contains_key(key)
}

/// Reviews stopped on purpose (a direct approval; "*" = the worker is exiting): their engine's error is not a reason
/// to try the backup engine.
fn aborted() -> &'static Mutex<std::collections::HashSet<String>> {
    static A: OnceLock<Mutex<std::collections::HashSet<String>>> = OnceLock::new();
    A.get_or_init(Default::default)
}

/// Whether the review of `key` was stopped on purpose since [`clear_aborted`]; forgets it.
pub fn take_aborted(key: &str) -> bool {
    let mut a = aborted().lock().unwrap();
    a.remove(key) || a.contains("*")
}

/// Whether the review of `key` was stopped on purpose, without forgetting it (the engine checks before going on;
/// the fallback decision still sees it).
pub fn was_aborted(key: &str) -> bool {
    let a = aborted().lock().unwrap();
    a.contains(key) || a.contains("*")
}

/// A new review of `key` starts: an earlier stop no longer counts.
pub fn clear_aborted(key: &str) {
    aborted().lock().unwrap().remove(key);
}

/// Stop the tracked review process for `key` (and everything it started), or ask the in-process one to stop.
/// Returns whether one was running.
pub fn abort(key: &str) -> bool {
    let inside = match in_process().lock().unwrap().get_mut(key) {
        Some(stop) => {
            *stop = true;
            true
        }
        None => false,
    };
    let pid = active().lock().unwrap().get(key).copied();
    let running = match pid {
        Some(pid) => {
            kill_tree(pid);
            true
        }
        None => inside,
    };
    if running {
        aborted().lock().unwrap().insert(key.to_string());
    }
    running
}

/// Stop every tracked review process (the worker is exiting).
pub fn abort_all() {
    aborted().lock().unwrap().insert("*".into());
    for stop in in_process().lock().unwrap().values_mut() {
        *stop = true;
    }
    let pids: Vec<u32> = active().lock().unwrap().values().copied().collect();
    for pid in pids {
        kill_tree(pid);
    }
}

pub fn kill_tree(pid: u32) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }
    #[cfg(unix)]
    {
        // Children are started in their own process group (see `hide`), so kill the whole group.
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{pid}")])
            .status();
    }
}

/// No console window on Windows; own process group on Unix (so the whole tree can be killed).
pub fn hide(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd
}

#[derive(Debug)]
pub struct Output {
    pub status: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

pub struct RunOpts<'a> {
    pub cwd: Option<&'a Path>,
    pub stdin: Option<&'a str>,
    pub timeout: Duration,
    pub env: Option<&'a HashMap<String, String>>,
    pub track: Option<&'a str>,
}

impl Default for RunOpts<'_> {
    fn default() -> Self {
        RunOpts {
            cwd: None,
            stdin: None,
            timeout: Duration::from_secs(300),
            env: None,
            track: None,
        }
    }
}

// Keep draining both pipes after overflow so a child can finish. A partial diff or
// verdict must fail the call before any downstream parser can accept it.
pub const STDOUT_LIMIT: usize = 16 * 1024 * 1024;
pub const STDERR_LIMIT: usize = 2 * 1024 * 1024;
pub const LOG_LINE_LIMIT: usize = 16 * 1024;

fn capture(mut reader: impl Read, limit: usize) -> std::io::Result<String> {
    let mut bytes = Vec::new();
    reader
        .by_ref()
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        drop(bytes);
        std::io::copy(&mut reader, &mut std::io::sink())?;
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("child output exceeded {limit} bytes"),
        ));
    }
    Ok(String::from_utf8(bytes)
        .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
}

pub fn reader(
    reader: impl Read + Send + 'static,
    limit: usize,
) -> thread::JoinHandle<std::io::Result<String>> {
    thread::spawn(move || capture(reader, limit))
}

pub fn collect_output(handle: thread::JoinHandle<std::io::Result<String>>) -> Result<String> {
    Ok(handle
        .join()
        .map_err(|_| anyhow::anyhow!("child output reader stopped"))??)
}

/// Read bounded lines and discard the rest of an oversized frame through its newline.
/// A caller can skip a bad diagnostic, or reject a broken protocol message.
pub fn bounded_lines(
    reader: impl Read,
    limit: usize,
) -> impl Iterator<Item = std::io::Result<String>> {
    use std::io::{BufRead, BufReader, Error, ErrorKind};
    let mut input = BufReader::new(reader);
    std::iter::from_fn(move || {
        let mut buf = Vec::new();
        let n = input
            .by_ref()
            .take(limit as u64 + 2)
            .read_until(b'\n', &mut buf)
            .ok()?;
        if n == 0 {
            return None;
        }
        if buf.last() == Some(&b'\n') {
            buf.pop();
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
        } else if n > limit {
            input.skip_until(b'\n').ok()?;
        }
        if buf.len() > limit {
            return Some(Err(Error::new(
                ErrorKind::InvalidData,
                format!("line exceeded {limit} bytes"),
            )));
        }
        Some(
            String::from_utf8(buf)
                .map_err(|_| Error::new(ErrorKind::InvalidData, "invalid UTF-8 in child output")),
        )
    })
}

pub fn run_raw(args: &[&str], opts: RunOpts) -> Result<Output> {
    let mut cmd = Command::new(args[0]);
    cmd.args(&args[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(d) = opts.cwd {
        cmd.current_dir(d);
    }
    if let Some(env) = opts.env {
        cmd.env_clear().envs(env);
    }
    hide(&mut cmd);
    let mut child: Child = cmd
        .spawn()
        .with_context(|| format!("cannot start `{}`", args[0]))?;
    if let Some(key) = opts.track {
        active().lock().unwrap().insert(key.to_string(), child.id());
    }
    let input = opts.stdin.unwrap_or("").to_string();
    let mut stdin = child.stdin.take();
    let writer = thread::spawn(move || {
        if let Some(s) = stdin.as_mut() {
            let _ = s.write_all(input.as_bytes());
        }
        drop(stdin);
    });
    let out = reader(child.stdout.take().unwrap(), STDOUT_LIMIT);
    let err = reader(child.stderr.take().unwrap(), STDERR_LIMIT);
    let start = Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s.code(),
            Ok(None) => {}
            Err(e) => {
                // stop the process and forget it, or "direct approve" would later try to stop a stale pid
                kill_tree(child.id());
                let _ = child.kill();
                if let Some(key) = opts.track {
                    active().lock().unwrap().remove(key);
                }
                return Err(e.into());
            }
        }
        if start.elapsed() > opts.timeout {
            kill_tree(child.id());
            let _ = child.kill();
            timed_out = true;
            break child.wait().ok().and_then(|s| s.code());
        }
        thread::sleep(Duration::from_millis(50));
    };
    if let Some(key) = opts.track {
        active().lock().unwrap().remove(key);
    }
    let _ = writer.join();
    Ok(Output {
        status,
        stdout: collect_output(out)?,
        stderr: collect_output(err)?,
        timed_out,
    })
}

/// Run and return stdout; non-zero exit or timeout is an error.
pub fn run(args: &[&str], opts: RunOpts) -> Result<String> {
    let timeout = opts.timeout;
    let o = run_raw(args, opts)?;
    if o.timed_out {
        bail!(
            "`{}` did not finish within {}s",
            args.join(" "),
            timeout.as_secs()
        );
    }
    if o.status != Some(0) {
        let msg = if o.stderr.trim().is_empty() {
            o.stdout.trim()
        } else {
            o.stderr.trim()
        };
        let head: String = args.iter().take(4).copied().collect::<Vec<_>>().join(" ");
        bail!("`{head}` exited {:?}: {}", o.status, truncate(msg, 800));
    }
    Ok(o.stdout)
}

pub fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        s.chars().take(n).collect::<String>() + "…"
    }
}

/// The last `n` characters of `s`: a PR discussion is cut from the start, since its newest comments matter most.
pub fn keep_last(s: &str, n: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    chars[chars.len().saturating_sub(n)..].iter().collect()
}

/// What a CLI said went wrong, short enough for a log line and a notification. reviewer::classify reads it to decide
/// on the backup engine and on waiting out a quota, so it must be the engine's own last word:
/// - Codex prints a banner, echoes the whole prompt (the PR text and discussion, which may hold "error:" lines of
///   their own), retries ("ERROR: Reconnecting... 1/5"), and ends with what failed ("ERROR: unexpected status 401
///   Unauthorized …"): that last line, when it is an ERROR line that is not a retry;
/// - Gemini prints a JSON object `{"error": {"message": …}}`: its message;
/// - otherwise the end of the output on one line, where an error is, not the start. An ERROR line with more output
///   after it may be one echoed from the PR text, or the engine's own followed by a line like "tokens used: 0": it
///   and what follows count, the echo before it does not.
pub fn cli_error(out: &str, n: usize) -> String {
    let t = out.trim();
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(t) {
        if let Some(m) = v["error"]["message"].as_str().or(v["error"].as_str()) {
            return truncate(m.trim(), n);
        }
    }
    let last = t
        .lines()
        .map(str::trim)
        .rfind(|l| l.starts_with("ERROR") && !l.contains("Reconnecting"));
    let tail = match last {
        Some(l) if t.ends_with(l) => return truncate(l, n),
        Some(l) => t.rfind(l).map_or(t, |i| &t[i..]),
        None => t,
    };
    keep_last(tail.trim(), n)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn hhmm(ts: f64) -> String {
    use chrono::TimeZone;
    chrono::Local
        .timestamp_opt(ts as i64, 0)
        .single()
        .map(|t| t.format("%H:%M").to_string())
        .unwrap_or_default()
}

/// A local time for a message: "15:30" today, "11-20 15:30" on another day.
pub fn clock(ts: f64) -> String {
    use chrono::TimeZone;
    let Some(t) = chrono::Local.timestamp_opt(ts as i64, 0).single() else {
        return String::new();
    };
    if t.date_naive() == chrono::Local::now().date_naive() {
        t.format("%H:%M").to_string()
    } else {
        t.format("%m-%d %H:%M").to_string()
    }
}

pub fn which(name: &str) -> Option<std::path::PathBuf> {
    let p = Path::new(name);
    if p.components().count() > 1 {
        return p.exists().then(|| p.to_path_buf());
    }
    let exts: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or(".EXE;.CMD;.BAT".into())
            .split(';')
            .map(|s| s.to_lowercase())
            .collect()
    } else {
        vec![String::new()]
    };
    for dir in std::env::split_paths(&std::env::var_os("PATH")?) {
        for ext in &exts {
            let cand = dir.join(format!("{name}{ext}"));
            if cand.is_file() {
                return Some(cand);
            }
        }
        let cand = dir.join(name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

/// The environment a child process (a review engine, a plugin) runs with: everything except variables that look like credentials, minus `keep`
/// (the engine's own login, e.g. OPENAI_API_KEY for Codex).
pub fn safe_env(keep: &[&str]) -> std::collections::HashMap<String, String> {
    let secret = |k: &str| {
        let u = k.to_uppercase();
        if keep.iter().any(|x| x.eq_ignore_ascii_case(k)) {
            return false;
        }
        [
            "TOKEN",
            "SECRET",
            "PASSWORD",
            "API_KEY",
            "APIKEY",
            "CREDENTIAL",
        ]
        .iter()
        .any(|w| u.contains(w))
            || [
                "GH_", "GITHUB_", "GITLAB_", "GITEA_", "LARK", "FEISHU", "NOD_",
            ]
            .iter()
            .any(|p| u.starts_with(p))
    };
    std::env::vars().filter(|(k, _)| !secret(k)).collect()
}

#[cfg(test)]
mod output_tests {
    use super::*;

    #[test]
    fn rejects_partial_output_and_resumes_after_oversized_lines() {
        assert_eq!(capture(&b"abcd"[..], 4).unwrap(), "abcd");
        assert!(capture(&b"abcde"[..], 4).is_err());
        let mut lines = bounded_lines(&b"abcd\r\n123456789\nok\n\xff\nend"[..], 4);
        assert_eq!(lines.next().unwrap().unwrap(), "abcd");
        assert!(lines.next().unwrap().is_err());
        assert_eq!(lines.next().unwrap().unwrap(), "ok");
        assert!(lines.next().unwrap().is_err());
        assert_eq!(lines.next().unwrap().unwrap(), "end");
        assert!(lines.next().is_none());
    }
}
