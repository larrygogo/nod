//! "Fix it" buttons on a failed check: open a terminal running the sign-in command, or the page that explains it.

use crate::config::Config;
use crate::doctor;

/// What a fix button does.
#[derive(Debug, PartialEq)]
pub(crate) enum Fix {
    /// Run this command line in a new terminal window, with these extra environment variables.
    Terminal(String, Vec<(String, String)>),
    Url(String),
}

/// Run a command in a new terminal window, so the user can sign in interactively.
pub(crate) fn open_terminal(cmdline: &str, env: &[(String, String)]) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        // A console of its own (not `start`, which takes a quoted first argument as the title and an unquoted one as
        // the program to run). raw_arg: cmd parses its command line itself; Rust's quoting would get in the way.
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
        std::process::Command::new("cmd")
            .raw_arg(format!("/k {cmdline}"))
            .envs(env.iter().map(|(k, v)| (k, v)))
            .creation_flags(CREATE_NEW_CONSOLE)
            .spawn()
            .map(|_| ())
    }
    #[cfg(target_os = "macos")]
    {
        // Terminal.app does not inherit our environment: set the variables in the script itself.
        let prefix: String = env
            .iter()
            .map(|(k, v)| format!("{k}={} ", quote_arg(v)))
            .collect();
        let esc = format!("{prefix}{cmdline}")
            .replace('\\', "\\\\")
            .replace('"', "\\\"");
        std::process::Command::new("osascript")
            .args([
                "-e",
                &format!("tell application \"Terminal\" to do script \"{esc}\""),
                "-e",
                "tell application \"Terminal\" to activate",
            ])
            .spawn()
            .map(|_| ())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let script = format!("{cmdline}; exec \"${{SHELL:-sh}}\"");
        let tries: [&[&str]; 5] = [
            &["x-terminal-emulator", "-e", "sh", "-c"],
            &["gnome-terminal", "--", "sh", "-c"],
            &["konsole", "-e", "sh", "-c"],
            &["xfce4-terminal", "-x", "sh", "-c"],
            &["xterm", "-e", "sh", "-c"],
        ];
        for t in tries {
            if crate::util::which(t[0]).is_some() {
                return std::process::Command::new(t[0])
                    .args(&t[1..])
                    .arg(&script)
                    .envs(env.iter().map(|(k, v)| (k, v)))
                    .spawn()
                    .map(|_| ());
            }
        }
        Err(std::io::Error::other("no terminal emulator found"))
    }
}

pub(crate) fn quote_arg(s: &str) -> String {
    if !s.is_empty() && !s.contains([' ', '"', '\'', '&', '(', ')', ';', '$', '|', '<', '>']) {
        s.to_string()
    } else if cfg!(windows) {
        format!("\"{}\"", s.replace('"', ""))
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// The terminal command (or web page) for a fix action.
pub(crate) fn fix_target(action: &str, cfg: &Config) -> Option<Fix> {
    let zh = cfg.language != "en";
    Some(match action {
        doctor::FIX_CLAUDE_LOGIN => {
            let dir = crate::review::expand_path(&cfg.review.claude_config_dir);
            let env = if dir.is_empty() {
                vec![]
            } else {
                vec![("CLAUDE_CONFIG_DIR".to_string(), dir)]
            };
            Fix::Terminal(quote_arg(&cfg.review.claude), env)
        }
        doctor::FIX_CODEX_LOGIN => Fix::Terminal(
            format!("{} login", quote_arg(&cfg.review.codex.exe)),
            vec![],
        ),
        doctor::FIX_ANTIGRAVITY_LOGIN => {
            Fix::Terminal(quote_arg(&cfg.review.antigravity.exe), vec![])
        }
        doctor::FIX_KIMI_LOGIN => {
            Fix::Terminal(format!("{} login", quote_arg(&cfg.review.kimi.exe)), vec![])
        }
        doctor::FIX_INSTALL_CODEX => Fix::Url("https://developers.openai.com/codex/cli".into()),
        doctor::FIX_INSTALL_ANTIGRAVITY => Fix::Url("https://antigravity.google/docs/cli".into()),
        doctor::FIX_INSTALL_KIMI => {
            Fix::Url("https://moonshotai.github.io/kimi-code/en/guides/getting-started".into())
        }
        doctor::FIX_INSTALL_GIT => Fix::Url("https://git-scm.com/downloads".into()),
        doctor::FIX_INSTALL_CLAUDE => {
            Fix::Url("https://docs.claude.com/en/docs/claude-code/setup".into())
        }
        doctor::FIX_FEISHU_DOCS => Fix::Url(format!(
            "https://github.com/larrygogo/nod/blob/main/docs/feishu-setup{}.md",
            if zh { ".zh-CN" } else { "" }
        )),
        _ => return None,
    })
}

/// Start a fix: one of a fixed set of commands, completed only from the saved configuration (the claude path).
#[tauri::command]
pub(crate) fn fix(action: String) -> Result<(), String> {
    let c = crate::config_store::load_saved(false).unwrap_or_default();
    match fix_target(&action, &c) {
        Some(Fix::Terminal(cmd, env)) => open_terminal(&cmd, &env).map_err(|e| e.to_string()),
        Some(Fix::Url(url)) => {
            tauri_plugin_opener::open_url(url, None::<&str>).map_err(|e| e.to_string())
        }
        None => Err(format!("unknown action {action}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fix_actions() {
        let mut c = Config::default();
        assert_eq!(
            fix_target(doctor::FIX_CLAUDE_LOGIN, &c),
            Some(Fix::Terminal("claude".into(), vec![]))
        );
        c.review.claude = "/opt/my tools/claude".into();
        c.review.claude_config_dir = "/p/alt".into();
        let Some(Fix::Terminal(cmd, env)) = fix_target(doctor::FIX_CLAUDE_LOGIN, &c) else {
            panic!("terminal expected")
        };
        assert!(cmd.starts_with(['"', '\'']) && cmd.contains("my tools"));
        assert_eq!(
            env,
            vec![("CLAUDE_CONFIG_DIR".to_string(), "/p/alt".to_string())]
        );
        assert!(
            matches!(fix_target(doctor::FIX_FEISHU_DOCS, &c), Some(Fix::Url(u)) if u.ends_with("feishu-setup.zh-CN.md"))
        );
        assert!(fix_target("nope", &c).is_none());
    }

    /// The Windows fix must open a console running exactly the command (regression: `start Nod …` ran a
    /// program called Nod instead).
    /// Ignored by default: it really opens a console window, which pops up on the desktop at every `cargo test`.
    /// Run it on purpose with `cargo test windows_terminal_runs_the_command -- --ignored`.
    #[cfg(windows)]
    #[test]
    #[ignore = "opens a real console window"]
    fn windows_terminal_runs_the_command() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("ran.txt");
        let cmd = format!("echo %RW_TEST%> \"{}\" & exit", out.display());
        open_terminal(&cmd, &[("RW_TEST".into(), "hello there".into())]).unwrap();
        for _ in 0..100 {
            if out.exists() && std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0) > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let text = std::fs::read_to_string(&out).unwrap_or_default();
        assert_eq!(text.trim(), "hello there");
    }
}
