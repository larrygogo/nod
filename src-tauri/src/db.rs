//! The local database, `nod.db` in the data directory. It holds the configuration, every account's PRs, the small
//! queues the window hands the worker (PRs to review, approvals, wake-ups) and a few app-wide values (paused, the
//! worker's heartbeat, the last alert). SQLite in WAL mode, so the window and the worker process use it at once.
//!
//! Files from before (config.toml, state*.json, track*.txt, app.json, alert.json, github-*.json) are read in
//! wherever they turn up, and kept where they were with `.bak` added; secrets stay in the system keychain.

#[cfg(test)]
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};

use crate::paths;
#[cfg(test)]
use crate::record::{parse_entry, Entry};

/// The app's database. Tests get one of their own, never the installation's.
pub fn path() -> PathBuf {
    if cfg!(test) {
        return std::env::temp_dir()
            .join(format!("nod-test-{}", std::process::id()))
            .join("nod.db");
    }
    paths::data_dir().join("nod.db")
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS kv (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS prs (
    account TEXT NOT NULL, key TEXT NOT NULL, entry TEXT NOT NULL, PRIMARY KEY (account, key));
CREATE TABLE IF NOT EXISTS review_feedback (
    event TEXT PRIMARY KEY, account TEXT NOT NULL, key TEXT NOT NULL, repo TEXT NOT NULL,
    head TEXT NOT NULL, run_id TEXT NOT NULL, issue TEXT NOT NULL,
    prev TEXT NOT NULL, actor TEXT NOT NULL, action TEXT NOT NULL, label TEXT NOT NULL,
    evidence TEXT NOT NULL, guidance TEXT NOT NULL, anchor TEXT NOT NULL,
    created REAL NOT NULL, expires REAL NOT NULL);
CREATE INDEX IF NOT EXISTS feedback_issue ON review_feedback(account,key,run_id,issue);
CREATE INDEX IF NOT EXISTS feedback_lessons ON review_feedback(account,repo,action,expires);
CREATE TRIGGER IF NOT EXISTS feedback_pr_removed AFTER DELETE ON prs
    BEGIN DELETE FROM review_feedback WHERE account=OLD.account AND key=OLD.key; END;
CREATE TRIGGER IF NOT EXISTS feedback_changed AFTER INSERT ON review_feedback
    BEGIN INSERT INTO kv VALUES('view_version',hex(randomblob(16)))
        ON CONFLICT(key) DO UPDATE SET value=excluded.value; END;
CREATE TRIGGER IF NOT EXISTS feedback_deleted AFTER DELETE ON review_feedback
    BEGIN INSERT INTO kv VALUES('view_version',hex(randomblob(16)))
        ON CONFLICT(key) DO UPDATE SET value=excluded.value; END;
CREATE TABLE IF NOT EXISTS review_runs (
    id TEXT PRIMARY KEY, account TEXT NOT NULL, key TEXT NOT NULL, head TEXT NOT NULL,
    branch TEXT NOT NULL, dry_run INTEGER NOT NULL, generation INTEGER NOT NULL,
    state TEXT NOT NULL, started REAL NOT NULL, deadline REAL NOT NULL,
    attempt_limit INTEGER NOT NULL, request_limit INTEGER NOT NULL, requests INTEGER NOT NULL DEFAULT 0,
    snapshot TEXT, manifest TEXT, merge_base TEXT, version INTEGER NOT NULL DEFAULT 1);
CREATE INDEX IF NOT EXISTS review_runs_pr ON review_runs(account,key,state);
CREATE TABLE IF NOT EXISTS review_tasks (
    run_id TEXT NOT NULL, task_id TEXT NOT NULL, attempt INTEGER NOT NULL,
    generation INTEGER NOT NULL, input_hash TEXT NOT NULL, state TEXT NOT NULL,
    started REAL NOT NULL, finished REAL, requests INTEGER NOT NULL DEFAULT 0,
    route INTEGER NOT NULL DEFAULT 0, engine TEXT, model TEXT,
    input_tokens INTEGER, output_tokens INTEGER,
    cached_tokens INTEGER, turns INTEGER, cost_usd REAL,
    partial_usage INTEGER NOT NULL DEFAULT 1, result TEXT,
    PRIMARY KEY (run_id,task_id,attempt));
CREATE TABLE IF NOT EXISTS review_evidence (
    id INTEGER PRIMARY KEY, run_id TEXT NOT NULL, task_id TEXT NOT NULL, attempt INTEGER NOT NULL,
    generation INTEGER NOT NULL, route INTEGER NOT NULL, request INTEGER NOT NULL,
    engine TEXT, model TEXT, recheck INTEGER NOT NULL, at REAL NOT NULL, ranges TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS review_evidence_task ON review_evidence(run_id,task_id,attempt,route);
CREATE TRIGGER IF NOT EXISTS review_run_retired AFTER UPDATE OF state ON review_runs
    WHEN OLD.state='active' AND NEW.state!='active'
    BEGIN
        UPDATE review_tasks SET result=NULL,
            state=CASE WHEN state='running' THEN 'cancelled' ELSE state END
            WHERE run_id=NEW.id;
    END;
CREATE TRIGGER IF NOT EXISTS review_queue_retired AFTER UPDATE OF state ON review_runs
    WHEN OLD.state='active' AND NEW.state!='active'
    BEGIN
        UPDATE review_tasks SET state='cancelled' WHERE run_id=NEW.id AND state='queued';
    END;
CREATE TRIGGER IF NOT EXISTS review_pr_updated AFTER UPDATE OF entry ON prs
    WHEN json_valid(NEW.entry)
    BEGIN
        UPDATE review_runs SET state=CASE
            WHEN id IS NOT json_extract(NEW.entry,'$.run_id') THEN 'cancelled'
            WHEN json_extract(NEW.entry,'$.status') IN ('reviewed','awaiting_ci','posted') THEN 'completed'
            WHEN json_extract(NEW.entry,'$.status')='failed' THEN 'failed'
            ELSE 'cancelled' END
        WHERE account=NEW.account AND key=NEW.key AND state='active'
          AND (id IS NOT json_extract(NEW.entry,'$.run_id')
               OR json_extract(NEW.entry,'$.status') NOT IN ('reviewing','queued','retry')
               OR json_extract(NEW.entry,'$.aborted')=1);
    END;
CREATE TRIGGER IF NOT EXISTS review_run_removed AFTER DELETE ON review_runs
    BEGIN DELETE FROM review_tasks WHERE run_id=OLD.id;
        DELETE FROM review_evidence WHERE run_id=OLD.id;
    END;
CREATE TRIGGER IF NOT EXISTS review_pr_removed AFTER DELETE ON prs
    BEGIN DELETE FROM review_runs WHERE account=OLD.account AND key=OLD.key; END;
CREATE TABLE IF NOT EXISTS review_notes (
    run_id TEXT NOT NULL, task_id TEXT NOT NULL, note TEXT NOT NULL, result TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (run_id,task_id));
CREATE TRIGGER IF NOT EXISTS review_notes_removed AFTER DELETE ON review_runs
    BEGIN DELETE FROM review_notes WHERE run_id=OLD.id; END;
CREATE TABLE IF NOT EXISTS review_effects (
    id TEXT PRIMARY KEY, account TEXT NOT NULL, key TEXT NOT NULL, head TEXT NOT NULL,
    scope TEXT NOT NULL, intent TEXT NOT NULL, state TEXT NOT NULL, receipt TEXT,
    checks INTEGER NOT NULL DEFAULT 0, check_at REAL NOT NULL DEFAULT 0,
    UNIQUE(account, key, head, scope));
CREATE UNIQUE INDEX IF NOT EXISTS pending_review_effect ON review_effects(account, key, head)
    WHERE state IN ('sending', 'attention');
CREATE TABLE IF NOT EXISTS queue (
    id INTEGER PRIMARY KEY AUTOINCREMENT, account TEXT NOT NULL, kind TEXT NOT NULL, line TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS queue_by_account ON queue (account, kind);
CREATE INDEX IF NOT EXISTS active_prs ON prs(account)
    WHERE CASE WHEN json_valid(entry) THEN json_extract(entry, '$.status') END IN ('queued','reviewing');
CREATE INDEX IF NOT EXISTS recent_prs ON prs(
    CASE WHEN json_valid(entry) THEN max(
        coalesce(json_extract(entry, '$.posted_at'),0),
        coalesce(json_extract(entry, '$.queued_at'),0),
        coalesce(json_extract(entry, '$.direct_at'),0)) END DESC, account, key)
    WHERE CASE WHEN json_valid(entry) THEN json_extract(entry, '$.title') END <> '';
CREATE TRIGGER IF NOT EXISTS view_run_request AFTER UPDATE OF requests ON review_runs
    BEGIN INSERT INTO kv VALUES('view_version',hex(randomblob(16)))
    ON CONFLICT(key) DO UPDATE SET value=excluded.value; END;
CREATE TRIGGER IF NOT EXISTS view_run_state AFTER UPDATE OF state ON review_runs
    BEGIN INSERT INTO kv VALUES('view_version',hex(randomblob(16)))
    ON CONFLICT(key) DO UPDATE SET value=excluded.value; END;
CREATE TRIGGER IF NOT EXISTS view_effect_insert AFTER INSERT ON review_effects
    BEGIN INSERT INTO kv VALUES('view_version',hex(randomblob(16)))
    ON CONFLICT(key) DO UPDATE SET value=excluded.value; END;
CREATE TRIGGER IF NOT EXISTS view_effect_update AFTER UPDATE ON review_effects
    BEGIN INSERT INTO kv VALUES('view_version',hex(randomblob(16)))
    ON CONFLICT(key) DO UPDATE SET value=excluded.value; END;
CREATE TRIGGER IF NOT EXISTS view_effect_delete AFTER DELETE ON review_effects
    BEGIN INSERT INTO kv VALUES('view_version',hex(randomblob(16)))
    ON CONFLICT(key) DO UPDATE SET value=excluded.value; END;
CREATE TRIGGER IF NOT EXISTS view_config_insert AFTER INSERT ON kv WHEN new.key='config'
    BEGIN INSERT INTO kv VALUES('view_version',hex(randomblob(16)))
    ON CONFLICT(key) DO UPDATE SET value=excluded.value; END;
CREATE TRIGGER IF NOT EXISTS view_config_update AFTER UPDATE ON kv WHEN new.key='config'
    BEGIN INSERT INTO kv VALUES('view_version',hex(randomblob(16)))
    ON CONFLICT(key) DO UPDATE SET value=excluded.value; END;
CREATE TRIGGER IF NOT EXISTS view_config_delete AFTER DELETE ON kv WHEN old.key='config'
    BEGIN INSERT INTO kv VALUES('view_version',hex(randomblob(16)))
    ON CONFLICT(key) DO UPDATE SET value=excluded.value; END;
";

/// What the window hands an account's worker.
pub mod kind {
    /// `repo#n` to review (`!`: again if it failed, `!!`: from scratch); kept while the PR is open.
    pub const TRACK: &str = "track";
    pub const LINKED: &str = "linked";
    /// `repo#n sha` to approve, `withdraw repo#n` to dismiss Nod's approvals.
    pub const APPROVE: &str = "approve";
    /// Poll now instead of at the next round.
    pub const WAKE: &str = "wake";
}

/// A connection to the database at `path`, with its tables in place.
pub fn open_at(path: &Path) -> Result<Connection> {
    if let Some(d) = path.parent() {
        fs::create_dir_all(d)?;
    }
    let c = Connection::open(path)?;
    // it may hold secrets the keychain could not take
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    c.busy_timeout(Duration::from_secs(10))?;
    c.pragma_update(None, "journal_mode", "WAL")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for p in [
            path.to_path_buf(),
            {
                let mut s = path.as_os_str().to_os_string();
                s.push("-wal");
                PathBuf::from(s)
            },
            {
                let mut s = path.as_os_str().to_os_string();
                s.push("-shm");
                PathBuf::from(s)
            },
        ] {
            if p.exists() {
                let _ = fs::set_permissions(&p, fs::Permissions::from_mode(0o600));
            }
        }
    }
    c.pragma_update(None, "synchronous", "NORMAL")?;
    c.execute_batch(SCHEMA)?;
    Ok(c)
}

/// A connection to the app's database. The first one in a process reads in the files left from before.
pub fn open() -> Result<Connection> {
    static IMPORTED: Mutex<bool> = Mutex::new(false);
    let mut c = open_at(&path())?;
    let mut done = IMPORTED.lock().unwrap_or_else(|e| e.into_inner());
    // tests never touch the installation's files
    if !*done && !cfg!(test) {
        match import_files(&mut c) {
            Ok(_) => *done = true,
            Err(e) => crate::warn!("reading in the files from before: {e:#}"),
        }
    }
    Ok(c)
}

/// A connection to the database at `path`: the app's (old files read in) or another one (tests).
pub fn connect(path: &Path) -> Result<Connection> {
    if path == self::path() {
        open()
    } else {
        open_at(path)
    }
}

// ---------------------------------------------------------------- values

pub fn get(c: &Connection, key: &str) -> Option<String> {
    match c
        .query_row("SELECT value FROM kv WHERE key = ?1", [key], |r| r.get(0))
        .optional()
    {
        Ok(v) => v,
        Err(e) => {
            crate::warn!("reading database key {key:?}: {e}");
            None
        }
    }
}

pub fn set(c: &Connection, key: &str, value: &str) -> Result<()> {
    c.execute(
        "INSERT INTO kv (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

/// A value of the app's database.
pub fn value(key: &str) -> Option<String> {
    open().ok().and_then(|c| get(&c, key))
}

pub fn set_value(key: &str, value: &str) -> Result<()> {
    set(&open()?, key, value)
}

pub fn remove_value(key: &str) -> Result<()> {
    open()?.execute("DELETE FROM kv WHERE key = ?1", [key])?;
    Ok(())
}

/// The saved configuration (TOML), if any.
pub fn config_text() -> Option<String> {
    value("config")
}

pub fn save_config_text(text: &str) -> Result<()> {
    set_value("config", text)
}

// ---------------------------------------------------------------- PRs

/// The PRs of a state.json from before the database, each as the JSON stored per PR. Null fields (written by other
/// versions) are dropped, so reading the record later does not fail on them.
fn state_entries(text: &str) -> Result<Vec<(String, String)>> {
    let v: serde_json::Value = serde_json::from_str(text)?;
    let Some(prs) = v.get("prs").and_then(|p| p.as_object()) else {
        return Ok(vec![]);
    };
    Ok(prs
        .iter()
        .filter(|(_, e)| e.is_object())
        .map(|(k, e)| {
            let mut e = e.clone();
            if let Some(o) = e.as_object_mut() {
                o.retain(|_, x| !x.is_null());
            }
            (k.clone(), e.to_string())
        })
        .collect())
}

/// An account's PRs as stored (JSON per PR); unreadable ones are skipped.
pub fn load_raw(c: &Connection, account: &str) -> Result<Vec<(String, String)>> {
    let mut st = c.prepare("SELECT key, entry FROM prs WHERE account = ?1")?;
    let rows = st
        .query_map([account], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<Vec<(String, String)>>>()?;
    Ok(rows)
}

/// An account's PRs.
#[cfg(test)]
pub fn load_prs(c: &Connection, account: &str) -> Result<HashMap<String, Entry>> {
    Ok(load_raw(c, account)?
        .into_iter()
        .filter_map(|(k, e)| parse_entry(&e).ok().map(|e| (k, e)))
        .collect())
}

/// A single read transaction keeps the version and the rows it describes together.
pub fn view_version(c: &Connection) -> Result<String> {
    Ok(c.query_row(
        "SELECT coalesce((SELECT value FROM kv WHERE key='view_version'),'initial')",
        [],
        |r| r.get(0),
    )?)
}

/// Count across the configured accounts, including work outside the window's most recent 100 PRs.
pub fn active_count(c: &Connection, accounts: &str) -> Result<usize> {
    let count: i64 = c.query_row(
        "SELECT count(*) FROM prs WHERE account IN (SELECT value FROM json_each(?1))
        AND CASE WHEN json_valid(entry) THEN json_extract(entry, '$.status') END IN ('queued','reviewing')",
        [accounts], |r| r.get(0))?;
    Ok(count as usize)
}

/// Stream one record at a time in display order. A rejected record doesn't consume a slot.
pub fn recent<T>(
    c: &Connection,
    accounts: &str,
    limit: usize,
    mut project: impl FnMut(&str, &str, &str) -> Option<T>,
) -> Result<Vec<T>> {
    let mut st = c.prepare(
        "SELECT account, key, entry FROM prs INDEXED BY recent_prs
         WHERE account IN (SELECT value FROM json_each(?1))
           AND CASE WHEN json_valid(entry) THEN json_extract(entry, '$.title') END <> ''
         ORDER BY CASE WHEN json_valid(entry) THEN max(
            coalesce(json_extract(entry, '$.posted_at'),0),
            coalesce(json_extract(entry, '$.queued_at'),0),
            coalesce(json_extract(entry, '$.direct_at'),0)) END DESC, account, key",
    )?;
    let mut rows = st.query([accounts])?;
    let mut result = Vec::new();
    while result.len() < limit {
        let Some(r) = rows.next()? else { break };
        if let Some(item) = project(
            r.get_ref(0)?.as_str()?,
            r.get_ref(1)?.as_str()?,
            r.get_ref(2)?.as_str()?,
        ) {
            result.push(item);
        }
    }
    Ok(result)
}

pub fn review(c: &Connection, account: &str, key: &str) -> Result<Option<String>> {
    Ok(c.query_row(
        "SELECT entry FROM prs WHERE account=?1 AND key=?2",
        [account, key],
        |r| r.get(0),
    )
    .optional()?)
}

/// Write the PRs that changed (key, JSON) and drop the removed ones, in one go.
pub fn write_prs(
    c: &mut Connection,
    account: &str,
    changed: &[(&str, &str)],
    removed: &[&str],
) -> Result<()> {
    let tx = c.transaction()?;
    write_prs_in(&tx, account, changed, removed)?;
    tx.commit()?;
    Ok(())
}

pub(crate) fn write_prs_in(
    tx: &rusqlite::Transaction<'_>,
    account: &str,
    changed: &[(&str, &str)],
    removed: &[&str],
) -> Result<()> {
    {
        let mut up = tx.prepare(
            "INSERT INTO prs (account, key, entry) VALUES (?1, ?2, ?3)
             ON CONFLICT (account, key) DO UPDATE SET entry = excluded.entry",
        )?;
        for (k, e) in changed {
            up.execute(params![account, k, e])?;
        }
        let mut del = tx.prepare("DELETE FROM prs WHERE account = ?1 AND key = ?2")?;
        for k in removed {
            del.execute(params![account, k])?;
        }
    }
    if !changed.is_empty() || !removed.is_empty() {
        tx.execute(
            "INSERT OR REPLACE INTO kv VALUES('view_version',hex(randomblob(16)))",
            [],
        )?;
    }
    Ok(())
}

// ---------------------------------------------------------------- queues

pub fn push(c: &Connection, account: &str, kind: &str, lines: &[String]) -> Result<()> {
    let mut st = c.prepare("INSERT INTO queue (account, kind, line) VALUES (?1, ?2, ?3)")?;
    for l in lines {
        st.execute(params![account, kind, l])?;
    }
    Ok(())
}

pub fn pending(c: &Connection, account: &str, kind: &str) -> Result<Vec<(i64, String)>> {
    let mut query =
        c.prepare("SELECT id, line FROM queue WHERE account = ?1 AND kind = ?2 ORDER BY id")?;
    let rows = query.query_map(params![account, kind], |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Take everything queued for the account of this kind, oldest first.
pub fn take(c: &mut Connection, account: &str, kind: &str) -> Result<Vec<String>> {
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let lines = {
        let mut st =
            tx.prepare("SELECT line FROM queue WHERE account = ?1 AND kind = ?2 ORDER BY id")?;
        let lines = st
            .query_map(params![account, kind], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        lines
    };
    tx.execute(
        "DELETE FROM queue WHERE account = ?1 AND kind = ?2",
        params![account, kind],
    )?;
    tx.commit()?;
    Ok(lines)
}

/// Hand the account's worker lines of a kind, and wake it.
pub fn hand_over(db: &Path, account: &str, kind: &str, lines: &[String]) -> Result<()> {
    let mut c = connect(db)?;
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    push(&tx, account, kind, lines)?;
    push(&tx, account, self::kind::WAKE, &[String::new()])?;
    tx.commit()?;
    Ok(())
}

// ---------------------------------------------------------------- files from before

/// `p` renamed out of the way with `.bak` added (a number after it when that name is taken).
fn keep_aside(p: &Path) {
    let name = p.file_name().unwrap_or_default().to_string_lossy();
    let mut to = p.with_file_name(format!("{name}.bak"));
    let mut n = 1;
    while to.exists() {
        n += 1;
        to = p.with_file_name(format!("{name}.bak{n}"));
    }
    if let Err(e) = fs::rename(p, &to) {
        crate::warn!("could not set {} aside: {e}", p.display());
    }
}

/// The account of a `state*.json` / `track*.txt` name: the original GitHub account had no suffix.
fn account_of(stem: &str, base: &str) -> Option<String> {
    if stem == base {
        Some("github".into())
    } else {
        stem.strip_prefix(&format!("{base}-"))
            .filter(|a| !a.is_empty())
            .map(str::to_string)
    }
}

/// Read in the files from before that are there now (any time: the rename from revwarden and the import from
/// pr-autoreview drop them later), then set them aside. Reading one in again replaces what it holds.
pub fn import_files(c: &mut Connection) -> Result<Vec<String>> {
    import_from(c, &paths::config_file(), &paths::data_dir())
}

pub fn import_from(c: &mut Connection, config: &Path, data: &Path) -> Result<Vec<String>> {
    let mut done = vec![];
    if config.exists() {
        let text = fs::read_to_string(config)?;
        set(c, "config", text.trim_start_matches('\u{feff}'))?;
        keep_aside(config);
        done.push(config.display().to_string());
    }
    let mut files: Vec<(PathBuf, Option<String>)> = vec![];
    if let Ok(rd) = fs::read_dir(data) {
        for e in rd.flatten() {
            files.push((e.path(), None));
        }
    }
    let dry = data.join("dry-run").join("state.json");
    if dry.exists() {
        files.push((dry, Some("dry-run".into())));
    }
    for (p, account) in files {
        if !p.is_file() {
            continue;
        }
        let name = p
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let (stem, ext) = name.rsplit_once('.').unwrap_or((&name, ""));
        let read = || match fs::read_to_string(&p) {
            Ok(text) => Some(text),
            Err(e) => {
                crate::warn!("could not read {} for import: {e}", p.display());
                None
            }
        };
        let took = match ext {
            "json" if account.is_some() || account_of(stem, "state").is_some() => {
                let Some(text) = read() else { continue };
                let account = account
                    .clone()
                    .or_else(|| account_of(stem, "state"))
                    .unwrap();
                let entries = state_entries(&text)?;
                let changed: Vec<(&str, &str)> = entries
                    .iter()
                    .map(|(k, e)| (k.as_str(), e.as_str()))
                    .collect();
                write_prs(c, &account, &changed, &[])?;
                true
            }
            // the window's hand-overs, and lists a worker had moved aside while reading them
            "txt" | "polling" | "approve" | "taking" if account_of(stem, "track").is_some() => {
                let Some(text) = read() else { continue };
                let account = account_of(stem, "track").unwrap();
                let kind = if matches!(ext, "approve" | "taking") {
                    kind::APPROVE
                } else {
                    kind::TRACK
                };
                let lines: Vec<String> = text
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(str::to_string)
                    .collect();
                push(c, &account, kind, &lines)?;
                true
            }
            "wake" if account_of(stem, "track").is_some() => {
                let _ = fs::remove_file(&p);
                continue;
            }
            "json" if stem == "app" => {
                let Some(text) = read() else { continue };
                let v: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
                if let Some(p) = v["paused"].as_bool() {
                    set(c, "paused", if p { "1" } else { "0" })?;
                }
                true
            }
            "json" if stem == "alert" => {
                let Some(text) = read() else { continue };
                set(c, "alert", text.trim())?;
                true
            }
            "json" if stem == "heartbeat" => {
                let _ = fs::remove_file(&p);
                continue;
            }
            "json" if stem.starts_with("github-") => {
                let Some(text) = read() else { continue };
                set(
                    c,
                    &format!("github-tokens.{}", &stem["github-".len()..]),
                    text.trim(),
                )?;
                true
            }
            _ => false,
        };
        if took {
            keep_aside(&p);
            done.push(p.display().to_string());
        }
    }
    for d in &done {
        crate::info!("read into the database: {d}");
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The files of an installation from before go into the database once and stay behind as backups.
    #[test]
    fn files_from_before_are_read_in_once() {
        let dir = tempfile::tempdir().unwrap();
        let (cfg, data) = (dir.path().join("config.toml"), dir.path().join("data"));
        fs::create_dir_all(data.join("dry-run")).unwrap();
        fs::write(&cfg, "\u{feff}language = \"en\"\n").unwrap();
        fs::write(
            data.join("state.json"),
            r#"{"prs": {"o/r#1": {"title": "one", "status": "posted", "error": null}}}"#,
        )
        .unwrap();
        fs::write(
            data.join("state-work.json"),
            r#"{"prs": {"o/r#2": {"title": "two"}}}"#,
        )
        .unwrap();
        fs::write(data.join("track-work.txt"), "o/r#2!\n\no/r#3\n").unwrap();
        fs::write(data.join("track.approve"), "o/r#1 abc\n").unwrap();
        fs::write(data.join("app.json"), r#"{"paused": true}"#).unwrap();
        fs::write(
            data.join("dry-run").join("state.json"),
            r#"{"prs": {"o/r#9": {}}}"#,
        )
        .unwrap();
        fs::write(data.join("autoreview.log"), "kept").unwrap();

        let mut c = open_at(&dir.path().join("nod.db")).unwrap();
        let done = import_from(&mut c, &cfg, &data).unwrap();
        assert_eq!(done.len(), 7);
        assert_eq!(get(&c, "config").as_deref(), Some("language = \"en\"\n"));
        assert_eq!(get(&c, "paused").as_deref(), Some("1"));
        assert_eq!(load_prs(&c, "github").unwrap()["o/r#1"].title, "one");
        assert_eq!(load_prs(&c, "work").unwrap()["o/r#2"].title, "two");
        assert!(load_prs(&c, "dry-run").unwrap().contains_key("o/r#9"));
        assert_eq!(
            take(&mut c, "work", kind::TRACK).unwrap(),
            vec!["o/r#2!", "o/r#3"]
        );
        assert_eq!(
            take(&mut c, "github", kind::APPROVE).unwrap(),
            vec!["o/r#1 abc"]
        );
        assert!(
            take(&mut c, "work", kind::TRACK).unwrap().is_empty(),
            "taken once"
        );
        assert!(dir.path().join("config.toml.bak").exists() && !cfg.exists());
        assert!(data.join("state.json.bak").exists());
        assert!(data.join("autoreview.log").exists(), "logs are not data");

        // nothing left to read in: a second start changes nothing
        assert!(import_from(&mut c, &cfg, &data).unwrap().is_empty());
        // a file that turns up later (the rename from the old app) is read in, and its backup gets its own name
        fs::write(&cfg, "language = \"zh-CN\"\n").unwrap();
        import_from(&mut c, &cfg, &data).unwrap();
        assert_eq!(get(&c, "config").as_deref(), Some("language = \"zh-CN\"\n"));
        assert!(dir.path().join("config.toml.bak2").exists());
    }

    /// Only what changed is written; a removed PR goes.
    #[test]
    fn view_filters_before_limiting_and_tracks_only_changes_to_the_view() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = open_at(&dir.path().join("view.db")).unwrap();
        let initial = view_version(&conn).unwrap();
        set(&conn, "heartbeat", "{}").unwrap();
        assert_eq!(view_version(&conn).unwrap(), initial);
        set(&conn, "config", "").unwrap();
        let cfg = view_version(&conn).unwrap();
        assert_ne!(cfg, initial);
        set(&conn, "config", "language='en'").unwrap();
        let updated = view_version(&conn).unwrap();
        assert_ne!(cfg, updated);
        write_prs(
            &mut conn,
            "a",
            &[
                (
                    "one",
                    r#"{"title":"old","queued_at":2,"status":"reviewing"}"#,
                ),
                ("two", r#"{"title":"new","posted_at":3,"direct_at":5}"#),
                ("missing", r#"{"queued_at":6,"status":"queued"}"#),
                (
                    "legacy",
                    r#"{"title":"legacy","posted_at":null,"queued_at":4}"#,
                ),
                ("bad", "invalid json"),
            ],
            &[],
        )
        .unwrap();
        assert_ne!(updated, view_version(&conn).unwrap());
        write_prs(
            &mut conn,
            "b",
            &[(
                "two",
                r#"{"title":"other","direct_at":9,"status":"queued"}"#,
            )],
            &[],
        )
        .unwrap();
        let accounts = r#"["a"]"#;
        assert_eq!(active_count(&conn, accounts).unwrap(), 2);
        assert_eq!(
            recent(&conn, accounts, 2, |_, key, _| Some(key.to_owned())).unwrap(),
            ["two", "legacy"]
        );
        assert!(review(&conn, "b", "two")
            .unwrap()
            .unwrap()
            .contains("other"));
        assert!(review(&conn, "b", "one").unwrap().is_none());
        let version = view_version(&conn).unwrap();
        write_prs(&mut conn, "a", &[], &["two"]).unwrap();
        assert_ne!(version, view_version(&conn).unwrap());
        assert_eq!(
            recent(&conn, accounts, 1, |_, key, _| Some(key.to_owned())).unwrap(),
            ["legacy"]
        );
    }

    #[test]
    fn prs_are_written_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = open_at(&dir.path().join("nod.db")).unwrap();
        write_prs(
            &mut c,
            "a",
            &[("o/r#1", r#"{"title":"x"}"#), ("o/r#2", "{}")],
            &[],
        )
        .unwrap();
        write_prs(&mut c, "a", &[("o/r#1", r#"{"title":"y"}"#)], &["o/r#2"]).unwrap();
        write_prs(&mut c, "b", &[("o/r#1", "{}")], &[]).unwrap();
        let a = load_prs(&c, "a").unwrap();
        assert_eq!((a.len(), a["o/r#1"].title.as_str()), (1, "y"));
        assert_eq!(load_prs(&c, "b").unwrap().len(), 1);
    }

    #[test]
    fn state_with_nulls_and_unknown_fields_loads() {
        let s = state_entries(r#"{"prs":{"a/b#1":{"status":"posted","reasons":null,"event":null,"future_field":1,
            "verdict":{"summary":"s","findings":[],"approve_recommended":true,"unable_reason":"","_meta":{"duration_s":3,"cost_usd":null}}}}}"#)
            .unwrap();
        assert_eq!(s.len(), 1);
        let e = parse_entry(&s[0].1).unwrap();
        assert_eq!(e.status, "posted");
        assert!(e.reasons.is_empty() && e.extra.contains_key("future_field"));
    }

    #[test]
    fn view_version_bumps_for_effects_feedback_delete_and_run_state() {
        let dir = tempfile::tempdir().unwrap();
        let c = open_at(&dir.path().join("triggers.db")).unwrap();
        c.execute(
            "INSERT INTO review_runs(id,account,key,head,branch,dry_run,generation,state,started,deadline,attempt_limit,request_limit)
             VALUES('r1','a','o/r#1','h1','main',0,1,'active',0,100,1,1)",
            [],
        )
        .unwrap();
        let v0 = view_version(&c).unwrap();
        c.execute("UPDATE review_runs SET state='completed' WHERE id='r1'", [])
            .unwrap();
        let v1 = view_version(&c).unwrap();
        assert_ne!(v0, v1);

        c.execute(
            "INSERT INTO review_effects(id,account,key,head,scope,intent,state)
             VALUES('e1','a','o/r#1','h1','s','i','sending')",
            [],
        )
        .unwrap();
        let v2 = view_version(&c).unwrap();
        assert_ne!(v1, v2);
        c.execute("UPDATE review_effects SET state='sent' WHERE id='e1'", [])
            .unwrap();
        let v3 = view_version(&c).unwrap();
        assert_ne!(v2, v3);
        c.execute("DELETE FROM review_effects WHERE id='e1'", [])
            .unwrap();
        let v4 = view_version(&c).unwrap();
        assert_ne!(v3, v4);

        c.execute(
            "INSERT INTO review_feedback(event,account,key,repo,head,run_id,issue,prev,actor,action,label,evidence,guidance,anchor,created,expires)
             VALUES('ev1','a','o/r#1','o/r','h1','r1','i1','','u','mark','fp','','','',0,100)",
            [],
        )
        .unwrap();
        let v5 = view_version(&c).unwrap();
        assert_ne!(v4, v5);
        c.execute("DELETE FROM review_feedback WHERE event='ev1'", [])
            .unwrap();
        assert_ne!(v5, view_version(&c).unwrap());
    }

    #[test]
    fn hand_over_writes_payload_and_wake() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("hand.db");
        hand_over(&p, "a", kind::TRACK, &["o/r#1".into()]).unwrap();
        let mut c = open_at(&p).unwrap();
        assert_eq!(take(&mut c, "a", kind::TRACK).unwrap(), vec!["o/r#1"]);
        assert_eq!(take(&mut c, "a", kind::WAKE).unwrap(), vec![""]);
    }
}
