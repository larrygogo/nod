//! The plugin catalog (what the window shows and builds its forms from) and the host that runs third-party plugins.
//! The adapters that make them look like built-in code hosts, review engines and notification channels live with
//! those (`forge::external`, `reviewer::external`, `notify::external`).

pub mod external;
pub mod form;

#[cfg(test)]
use std::path::PathBuf;

use anyhow::{anyhow, Result};

use crate::config::Config;
use external::Host;

/// The running host of third-party plugin `name`, which must be of `kind`.
pub fn host(cfg: &Config, name: &str, kind: &str) -> Result<Host> {
    let m = external::find(name)?;
    if m.kind != kind {
        return Err(anyhow!("plugin {name} is a {} plugin, not {kind}", m.kind));
    }
    Ok(Host::new(
        m,
        external::settings_of(cfg, name),
        &cfg.language,
    ))
}

/// The example plugin shipped with Nod (examples/plugins/notify-log), for tests.
#[cfg(test)]
pub fn example_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../examples/plugins")
}

#[cfg(test)]
pub(crate) use tests::script_plugin;

#[cfg(test)]
mod tests {
    use super::*;
    use external::{discover_in, Manifest};
    use serde_json::json;
    use std::path::Path;
    use std::time::Duration;

    /// A Python that really runs (on Windows `python3` may be the Microsoft Store stub).
    fn python() -> Option<String> {
        ["python3", "python", "py"]
            .iter()
            .find(|p| {
                std::process::Command::new(p)
                    .arg("--version")
                    .output()
                    .is_ok_and(|o| o.status.success())
            })
            .map(|p| p.to_string())
    }

    fn example() -> Manifest {
        let (ok, bad) = discover_in(&example_dir());
        assert!(bad.is_empty(), "{bad:?}");
        ok.into_iter().find(|m| m.name == "notify-log").unwrap()
    }

    fn with_python(mut m: Manifest) -> Option<Manifest> {
        m.command[0] = python()?;
        Some(m)
    }

    #[test]
    fn the_example_plugin_receives_notifications() {
        let Some(m) = with_python(example()) else {
            eprintln!("python not found: skipped");
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("events.jsonl");
        let h = Host::new(m, json!({"path": log}), "en");
        assert_eq!(h.call("notify.test", json!({})).unwrap(), json!("written"));
        h.call(
            "notify.send",
            json!({"kind": "approve", "key": "a/b#1", "title": "Approved", "text": "ok", "url": "https://x"}),
        )
        .unwrap();
        let text = std::fs::read_to_string(&log).unwrap();
        assert_eq!(text.lines().count(), 2);
        assert!(text.contains("\"key\": \"a/b#1\"") || text.contains("\"key\":\"a/b#1\""));
    }

    pub(crate) fn script_plugin(dir: &Path, body: &str) -> Option<Manifest> {
        let py = python()?;
        std::fs::write(dir.join("p.py"), body).unwrap();
        Some(Manifest {
            name: "bad".into(),
            kind: "notify".into(),
            display_name: "bad".into(),
            description: String::new(),
            version: String::new(),
            command: vec![py, "p.py".into()],
            settings: vec![],
            capabilities: Default::default(),
            timeout_s: 2,
            dir: dir.to_path_buf(),
        })
    }

    #[test]
    fn misbehaving_plugins_fail_calls_not_the_app() {
        let d = tempfile::tempdir().unwrap();
        // crashes on start
        let Some(mut m) = script_plugin(
            d.path(),
            "import sys\nsys.stderr.write('boom\\n')\nsys.exit(3)\n",
        ) else {
            return;
        };
        // a cold Python start can take longer than the 2 s used below for "never answers" (seen on CI)
        m.timeout_s = 20;
        let err = Host::new(m, json!({}), "en")
            .call("notify.test", json!({}))
            .unwrap_err()
            .to_string();
        assert!(err.contains("exited") && err.contains("boom"), "{err}");
        // prints garbage
        let mut m = script_plugin(
            d.path(),
            "import sys\nfor l in sys.stdin:\n    print('hello')\n    sys.stdout.flush()\n",
        )
        .unwrap();
        m.timeout_s = 20;
        let err = Host::new(m, json!({}), "en")
            .call("notify.test", json!({}))
            .unwrap_err()
            .to_string();
        assert!(err.contains("not JSON-RPC"), "{err}");
        // never answers
        let m = script_plugin(
            d.path(),
            "import sys, time\nfor l in sys.stdin:\n    time.sleep(60)\n",
        )
        .unwrap();
        let t = std::time::Instant::now();
        let err = Host::new(m, json!({}), "en")
            .call("notify.test", json!({}))
            .unwrap_err()
            .to_string();
        assert!(err.contains("no answer"), "{err}");
        assert!(t.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn broken_manifests_are_reported_not_loaded() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("broken");
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(
            p.join("plugin.toml"),
            "name = \"x y\"\nkind = \"notify\"\ndisplay_name = \"X\"\ncommand = [\"x\"]\n",
        )
        .unwrap();
        let (ok, bad) = discover_in(d.path());
        assert!(ok.is_empty());
        assert_eq!(bad[0].0, "broken");
    }
}
