//! Environment check: every prerequisite, with a plain explanation and a fix the app can start for the user.

use std::time::Duration;

use serde::Serialize;

use crate::config::{Config, ForgeAccount};
use crate::notify::Notifier;
use crate::util::{run_raw, which, RunOpts};

/// What the "fix" button does. The window maps these to actions (open a terminal running a login, open a page…).
pub const FIX_INSTALL_GIT: &str = "install_git";
pub const FIX_INSTALL_CLAUDE: &str = "install_claude";
pub const FIX_CLAUDE_LOGIN: &str = "claude_login";
pub const FIX_SETTINGS: &str = "settings";
pub const FIX_PLUGINS: &str = "plugins";
pub const FIX_INSTALL_CODEX: &str = "install_codex";
pub const FIX_CODEX_LOGIN: &str = "codex_login";
pub const FIX_INSTALL_ANTIGRAVITY: &str = "install_antigravity";
pub const FIX_ANTIGRAVITY_LOGIN: &str = "antigravity_login";
pub const FIX_INSTALL_KIMI: &str = "install_kimi";
pub const FIX_KIMI_LOGIN: &str = "kimi_login";
pub const FIX_FEISHU_DOCS: &str = "feishu_docs";

#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct Check {
    pub id: &'static str,
    pub name: String,
    pub ok: bool,
    /// not fatal
    pub warn: bool,
    pub detail: String,
    pub fix: String,
    pub action: Option<&'static str>,
    /// The code-host account the check is about (several accounts can be checked at once).
    pub account: Option<String>,
    /// An engine failure of the kind the backup engine takes over at review time (not installed, signed out: what
    /// `reviewer::classify` calls Unavailable). Any other failure ends the review without trying the backup, so the
    /// window must not promise it.
    pub fallback: bool,
}

impl Check {
    fn detail_account(&mut self, id: &str) -> &mut Self {
        self.account = Some(id.to_string());
        self
    }
    /// For failures that are this kind by where they happen (the program is not there at all).
    fn backup_takes_over(&mut self) -> &mut Self {
        self.fallback = !self.ok;
        self
    }
    /// For failures known only by what the engine printed: the same words decide at review time, so ask the same
    /// classifier. A sign-in check can fail for many reasons (a wrong model name, a timeout); only "signed out" or
    /// "out of quota" makes the review switch to the backup engine.
    fn backup_if(&mut self, printed: &str) -> &mut Self {
        self.fallback = !self.ok
            && crate::reviewer::classify(printed, crate::util::now())
                != crate::reviewer::Trouble::Other;
        self
    }
}

fn l(lang: &str, zh: &str, en: &str) -> String {
    if lang == "en" { en } else { zh }.to_string()
}

fn out(args: &[&str], secs: u64) -> (bool, String) {
    match run_raw(
        args,
        RunOpts {
            timeout: Duration::from_secs(secs),
            ..Default::default()
        },
    ) {
        Ok(o) => (
            o.status == Some(0) && !o.timed_out,
            format!("{}{}", o.stdout, o.stderr),
        ),
        Err(e) => (false, e.to_string()),
    }
}

pub struct Ctx<'a> {
    lang: &'a str,
    v: Vec<Check>,
}

impl<'a> Ctx<'a> {
    pub fn new(lang: &'a str) -> Ctx<'a> {
        Ctx { lang, v: vec![] }
    }

    pub fn done(self) -> Vec<Check> {
        self.v
    }
}

impl Ctx<'_> {
    fn push(
        &mut self,
        id: &'static str,
        name: (&str, &str),
        ok: bool,
        detail: impl Into<String>,
        fix: Option<((&str, &str), &'static str)>,
    ) -> &mut Check {
        let (fix, action) = match fix {
            Some(((zh, en), a)) => (l(self.lang, zh, en), Some(a)),
            None => (String::new(), None),
        };
        self.v.push(Check {
            id,
            name: l(self.lang, name.0, name.1),
            ok,
            warn: false,
            detail: detail.into(),
            fix,
            action,
            account: None,
            fallback: false,
        });
        self.v.last_mut().unwrap()
    }
}

/// The GitHub and Claude Code part of the check (needs no configuration).
fn git_check(c: &mut Ctx) {
    let lang = c.lang;
    let git = which("git");
    c.push(
        "git",
        ("git", "git"),
        git.is_some(),
        git.map(|p| p.display().to_string())
            .unwrap_or_else(|| l(lang, "没有找到", "not found")),
        Some((("安装 git", "Install git"), FIX_INSTALL_GIT)),
    );
    if c.v.last_mut().unwrap().ok {
        c.v.last_mut().unwrap().fix.clear();
        c.v.last_mut().unwrap().action = None;
    }
}

/// A GitHub account: signed in with Nod's OAuth App, and the sign-in still accepted.
fn github_check(c: &mut Ctx, acc: &ForgeAccount) {
    let lang = c.lang;
    let name = ("GitHub 登录", "GitHub sign-in");
    let gh = crate::forge::github::Gh::new(acc);
    if gh.pat.is_some() {
        // a personal access token replaces the sign-in: only whether it works matters
        let ch = match crate::forge::Forge::current_user(&gh) {
            Ok(me) => c.push(
                "github",
                name,
                true,
                l(lang, "令牌有效：", "token works: ") + &me,
                None,
            ),
            Err(e) => {
                let msg = format!("{e:#}");
                let fix = if crate::forge::is_network(&msg) {
                    (
                        "连不上 GitHub，检查网络后重试",
                        "Cannot reach GitHub; check the network, then check again",
                    )
                } else {
                    ("令牌无效或权限不够（需要 repo），在「插件」页重新填写", "The token is invalid or lacks the repo scope; enter it again on the plugin page")
                };
                c.push(
                    "github",
                    name,
                    false,
                    crate::util::truncate(&msg, 200),
                    Some((fix, FIX_PLUGINS)),
                )
            }
        };
        ch.detail_account(&acc.id);
        return;
    }
    if gh.session.client_id.trim().is_empty() {
        c.push(
            "github",
            name,
            false,
            l(
                lang,
                "没有配置 OAuth App 的 Client ID",
                "no OAuth App client ID is configured",
            ),
            Some((
                (
                    "在「插件」页填写 Client ID",
                    "Fill in the Client ID on the GitHub plugin page",
                ),
                FIX_PLUGINS,
            )),
        )
        .detail_account(&acc.id);
        return;
    }
    if crate::forge::github_auth::load(&acc.id).is_none() {
        c.push(
            "github",
            name,
            false,
            l(lang, "还没有登录", "not signed in"),
            Some((
                (
                    "在「插件」页点「登录 GitHub」",
                    "Click \"Sign in to GitHub\" on the GitHub plugin page",
                ),
                FIX_PLUGINS,
            )),
        )
        .detail_account(&acc.id);
        return;
    }
    let me = match crate::forge::Forge::current_user(&gh) {
        Ok(me) => me,
        Err(e) => {
            let msg = format!("{e:#}");
            let (detail, fix) = if crate::forge::is_network(&msg) {
                (
                    crate::util::truncate(&msg, 200),
                    (
                        "连不上 GitHub，检查网络后重试",
                        "Cannot reach GitHub; check the network or proxy, then check again",
                    ),
                )
            } else if msg.contains(crate::forge::github_auth::SIGNIN_REQUIRED) {
                (
                    l(lang, "登录已失效", "the sign-in is no longer valid"),
                    (
                        "在「插件」页的 GitHub 里重新登录",
                        "Sign in again on the GitHub plugin page",
                    ),
                )
            } else {
                (
                    crate::util::truncate(&msg, 200),
                    (
                        "在「插件」页的 GitHub 里重新登录",
                        "Sign in again on the GitHub plugin page",
                    ),
                )
            };
            c.push("github", name, false, detail, Some((fix, FIX_PLUGINS)))
                .detail_account(&acc.id);
            return;
        }
    };
    c.push(
        "github",
        name,
        true,
        l(lang, "已登录：", "signed in as ") + &me,
        None,
    )
    .detail_account(&acc.id);
}
/// What is wrong with `review.claude_config_dir`, if anything: Claude would read its sign-in from a folder that
/// cannot hold one (2026-11-24: the home folder was entered, and every review failed to authenticate).
fn config_dir_problem(lang: &str, raw: &str, home: &std::path::Path) -> Option<String> {
    if raw.trim().is_empty() {
        return None;
    }
    let dir = std::path::PathBuf::from(crate::review::expand_path(raw.trim()));
    let same = |a: &std::path::Path, b: &std::path::Path| {
        let n = |p: &std::path::Path| {
            p.to_string_lossy()
                .trim_end_matches(['/', '\\'])
                .replace('\\', "/")
                .to_lowercase()
        };
        n(a) == n(b)
    };
    if same(&dir, home) {
        Some(l(
            lang,
            "这是用户目录，不是 Claude 的配置目录。用终端里的账号就留空，用别的账号就填那个账号的配置目录",
            "This is your home folder, not a Claude config directory. Leave it empty for the account you use in a terminal, or enter the other account's config directory",
        ))
    } else if !dir.is_dir() {
        Some(format!(
            "{} {}",
            dir.display(),
            l(
                lang,
                "不存在。用终端里的账号就留空",
                "does not exist. Leave it empty for the account you use in a terminal",
            )
        ))
    } else {
        None
    }
}

fn claude_check(c: &mut Ctx, claude: &str, cfg: &Config, live_claude: bool) {
    let lang = c.lang;
    if let Some(why) = config_dir_problem(
        lang,
        &cfg.review.claude_config_dir,
        &crate::paths::home_dir(),
    ) {
        c.push(
            "claude_config_dir",
            ("Claude 配置目录", "Claude config directory"),
            false,
            why,
            Some((
                ("在插件设置里改", "Change it in the plugin settings"),
                FIX_PLUGINS,
            )),
        );
    }
    match which(claude) {
        None => {
            c.push(
                "claude",
                ("Claude Code", "Claude Code"),
                false,
                format!("{claude:?} {}", l(lang, "没有找到", "not found")),
                Some((
                    (
                        "安装 Claude Code，或在插件设置里填写程序路径",
                        "Install Claude Code, or set its program path in the plugin settings",
                    ),
                    FIX_INSTALL_CLAUDE,
                )),
            )
            .backup_takes_over();
        }
        Some(exe) => {
            let exe = exe.to_string_lossy().to_string();
            let (ok, ver) = out(&[&exe, "--version"], 30);
            c.push(
                "claude",
                ("Claude Code", "Claude Code"),
                ok,
                format!("{exe} {}", ver.trim()),
                (!ok).then_some((
                    ("重新安装 Claude Code", "Reinstall Claude Code"),
                    FIX_INSTALL_CLAUDE,
                )),
            );
            if ok && live_claude {
                let (good, detail) = match crate::reviewer::probe::claude_login(&exe, cfg) {
                    Ok(model) => (true, format!("model {model}")),
                    Err(e) => (false, e.to_string()),
                };
                let detail_raw = detail.clone();
                c.push(
                    "claude_login",
                    ("Claude 登录", "Claude sign-in"),
                    good,
                    detail,
                    (!good).then_some((
                        (
                            "在终端运行 claude 并登录",
                            "Run claude once in a terminal and sign in (opens one for you)",
                        ),
                        FIX_CLAUDE_LOGIN,
                    )),
                )
                .backup_if(&detail_raw);
            }
        }
    }
}

/// The git and Claude Code part of the check.
#[cfg(test)]
pub fn tools(lang: &str, claude: &str, cfg: &Config, live_claude: bool) -> Vec<Check> {
    let mut c = Ctx { lang, v: vec![] };
    git_check(&mut c);
    claude_check(&mut c, claude, cfg, live_claude);
    c.v
}

/// Everything the configuration uses: git, every enabled code-host account, every review engine in use.
pub fn all(cfg: &Config, live: bool) -> Vec<Check> {
    let mut c = Ctx {
        lang: &cfg.language,
        v: vec![],
    };
    git_check(&mut c);
    for acc in cfg.accounts().iter().filter(|a| a.enabled) {
        forge_check(&mut c, acc, cfg);
    }
    for e in cfg.enabled_engines() {
        engine_check(&mut c, cfg, &e, live);
    }
    c.v
}

fn forge_fix(msg: &str) -> (&'static str, &'static str) {
    if msg.contains("invalid peer certificate: UnknownIssuer") {
        crate::i18n::UNKNOWN_ISSUER_FIX
    } else if crate::forge::is_network(msg) {
        (
            "连不上，检查地址、网络或代理后再试",
            "Cannot connect; check the address, network or proxy, then check again",
        )
    } else {
        (
            "检查令牌是否正确、是否过期、权限是否够",
            "Check that the token is right, not expired and has enough scopes",
        )
    }
}

/// One code-host account.
pub fn forge_check(c: &mut Ctx, acc: &ForgeAccount, cfg: &Config) {
    if let Err(e) = cfg.validate_account(acc) {
        let name = crate::reviewer::platform(&acc.kind);
        c.push(
            "forge",
            (name, name),
            false,
            e.to_string(),
            Some((crate::i18n::FORGE_ACCOUNT_FIX, FIX_PLUGINS)),
        )
        .detail_account(&acc.id);
        return;
    }
    if acc.kind == "github" {
        github_check(c, acc);
        return;
    }
    let lang = c.lang;
    let name = crate::reviewer::platform(&acc.kind);
    let id: &'static str = "forge";
    match crate::forge::make(acc, cfg).and_then(|f| f.current_user()) {
        Ok(me) => {
            c.push(
                id,
                (name, name),
                true,
                l(lang, "已登录：", "signed in as ") + &me,
                None,
            )
            .detail_account(&acc.id);
        }
        Err(e) => {
            let msg = format!("{e:#}");
            c.push(
                id,
                (name, name),
                false,
                crate::util::truncate(&msg, 200),
                Some((forge_fix(&msg), FIX_PLUGINS)),
            )
            .detail_account(&acc.id);
        }
    }
}

/// One review engine.
pub fn engine_check(c: &mut Ctx, cfg: &Config, engine: &str, live: bool) {
    let lang = c.lang;
    // an extra OpenAI-compatible endpoint: the API check, on its settings
    if engine.starts_with("api:") {
        let Some(a) = cfg.api_for(engine) else {
            c.push(
                "engine",
                (engine, engine),
                false,
                l(lang, "没有这个引擎", "no such engine"),
                None,
            );
            return;
        };
        let mut c2 = cfg.clone();
        c2.review.api = a.clone();
        return engine_check(c, &c2, "api", live);
    }
    match engine {
        "claude" => claude_check(c, &cfg.review.claude, cfg, live),
        "codex" | "antigravity" | "kimi" => {
            let (exe, name, install, login): (&str, &str, &str, &str) = match engine {
                "codex" => (
                    &cfg.review.codex.exe,
                    "Codex CLI",
                    FIX_INSTALL_CODEX,
                    FIX_CODEX_LOGIN,
                ),
                "antigravity" => (
                    &cfg.review.antigravity.exe,
                    "Antigravity CLI",
                    FIX_INSTALL_ANTIGRAVITY,
                    FIX_ANTIGRAVITY_LOGIN,
                ),
                _ => (
                    &cfg.review.kimi.exe,
                    "Kimi Code",
                    FIX_INSTALL_KIMI,
                    FIX_KIMI_LOGIN,
                ),
            };
            let Some(path) = which(exe) else {
                c.push(
                    "engine",
                    (name, name),
                    false,
                    format!("{exe:?} {}", l(lang, "没有找到", "not found")),
                    Some((
                        (
                            "安装它，或在插件设置里填写程序路径",
                            "Install it, or set its path in the plugin settings",
                        ),
                        install,
                    )),
                )
                .backup_takes_over();
                return;
            };
            let p = path.to_string_lossy().to_string();
            let (ok, ver) = out(&[&p, "--version"], 30);
            if !ok {
                c.push(
                    "engine",
                    (name, name),
                    false,
                    crate::util::truncate(ver.trim(), 200),
                    Some((("重新安装", "Reinstall it"), install)),
                );
                return;
            }
            // `codex login status` reads the local sign-in, no model call: checked even without `live`, so a backup
            // engine that is signed out is not promised to take over
            // CODEX_API_KEY in the environment signs `codex exec` in (reviewer::codex keeps it) while `login status` still
            // says "Not logged in": with the key set there is nothing to check here
            let env_key = std::env::var("CODEX_API_KEY").is_ok_and(|k| !k.trim().is_empty());
            if engine == "codex" && !env_key {
                let (signed, text) = out(&[&p, "login", "status"], 30);
                c.push(
                    "engine_login",
                    ("Codex 登录", "Codex sign-in"),
                    signed,
                    crate::util::truncate(text.trim(), 200),
                    (!signed).then_some((
                        (
                            "在终端里登录 Codex（会打开一个终端窗口）",
                            "Sign in to Codex in a terminal (opens one for you)",
                        ),
                        login,
                    )),
                )
                .backup_if(&text);
            }
            c.push(
                "engine",
                (name, name),
                true,
                format!("{p} {}", ver.trim()),
                None,
            );
            if engine == "antigravity" && !cfg.review.antigravity.allow_approve {
                let ch = c.push(
                    "engine_isolation",
                    ("Antigravity 隔离", "Antigravity isolation"),
                    true,
                    l(
                        lang,
                        "没有系统沙箱：它的结论只评论、不自动 approve",
                        "No OS sandbox: its verdicts comment but never approve",
                    ),
                    None,
                );
                ch.warn = true;
            }
        }
        "api" => {
            let a = &cfg.review.api;
            let name = if a.name.is_empty() {
                l(lang, "模型 API", "Model API")
            } else {
                a.name.clone()
            };
            if a.model.is_empty() {
                c.push(
                    "engine",
                    (&name, &name),
                    false,
                    l(lang, "没有填写模型", "no model set"),
                    Some((
                        (
                            "在插件设置里填写模型名",
                            "Set the model in the plugin settings",
                        ),
                        FIX_PLUGINS,
                    )),
                );
                return;
            }
            let req = crate::reviewer::api::models_request(a, Duration::from_secs(20));
            match req.call() {
                Ok(res) if (300..400).contains(&res.status()) && a.protocol == "google" => {
                    c.push(
                        "engine",
                        (&name, &name),
                        false,
                        l(
                            lang,
                            "请填写重定向后的 Gemini 接口地址",
                            "Enter the final Gemini endpoint without redirects",
                        ),
                        Some((("检查接口地址", "Check the base URL"), FIX_PLUGINS)),
                    );
                }
                Ok(_) => {
                    c.push(
                        "engine",
                        (&name, &name),
                        true,
                        format!("{} · {}", a.base_url, a.model),
                        None,
                    );
                }
                // 401 at review time reads "HTTP 401" and the backup engine takes over; a 403 does not (it may be a
                // permission on one model, reviewer::classify does not count it)
                Err(ureq::Error::Status(code @ (401 | 403), _)) => {
                    let ch = c.push(
                        "engine",
                        (&name, &name),
                        false,
                        l(lang, "密钥被拒绝", "the key was rejected"),
                        Some((("检查 API 密钥", "Check the API key"), FIX_PLUGINS)),
                    );
                    if code == 401 {
                        ch.backup_takes_over();
                    }
                }
                // some compatible servers have no /models: reachable is good enough
                Err(ureq::Error::Status(code, response)) => {
                    if matches!(code, 400 | 405) {
                        let text = response.into_string().unwrap_or_default();
                        if let Some(hint) = crate::reviewer::api::native_gemini_hint(a, code, &text)
                        {
                            c.push(
                                "engine",
                                (&name, &name),
                                false,
                                format!("HTTP {code} · {}", crate::i18n::t(lang, hint)),
                                Some((("检查 Gemini 接口", "Check Gemini endpoint"), FIX_PLUGINS)),
                            );
                            return;
                        }
                    }
                    c.push(
                        "engine",
                        (&name, &name),
                        true,
                        format!("{} · {}", a.base_url, a.model),
                        None,
                    );
                }
                Err(e) => {
                    c.push(
                        "engine",
                        (&name, &name),
                        false,
                        crate::util::truncate(&e.to_string(), 200),
                        Some((
                            ("检查接口地址和网络", "Check the base URL and the network"),
                            FIX_PLUGINS,
                        )),
                    );
                }
            }
        }
        e if e.starts_with("ext:") => {
            let name = e.trim_start_matches("ext:");
            match crate::plugins::external::find(name) {
                Ok(m) => {
                    c.push(
                        "engine",
                        (&m.display_name, &m.display_name),
                        true,
                        l(lang, "第三方插件已安装", "third-party plugin installed"),
                        None,
                    );
                }
                Err(err) => {
                    c.push(
                        "engine",
                        (name, name),
                        false,
                        format!("{err:#}"),
                        Some((
                            (
                                "重新安装这个插件，或换一个审查引擎",
                                "Reinstall the plugin, or choose another engine",
                            ),
                            FIX_PLUGINS,
                        )),
                    );
                }
            }
        }
        other => {
            c.push(
                "engine",
                (other, other),
                false,
                l(lang, "未知的审查引擎", "unknown review engine"),
                Some((
                    (
                        "在插件里重新选择审查引擎",
                        "Choose the review engine again under Plugins",
                    ),
                    FIX_PLUGINS,
                )),
            );
        }
    }
}

#[allow(dead_code)]
fn _assert_object_safe(_: &dyn Notifier) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_issuer_has_specific_advice_before_generic_connection_errors() {
        let msg = "GET /user: Connection Failed: tls connection init failed: invalid peer certificate: UnknownIssuer";
        assert_eq!(forge_fix(msg), crate::i18n::UNKNOWN_ISSUER_FIX);
        assert!(forge_fix("Connection Failed: timed out")
            .1
            .contains("network"));
        assert!(forge_fix("GET /user: HTTP 401: Unauthorized")
            .1
            .contains("token"));
    }

    #[test]
    fn a_config_dir_that_cannot_hold_a_sign_in_is_named() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path();
        assert_eq!(config_dir_problem("zh-CN", "", home), None);
        // the home folder, however it is written
        let h = home.to_string_lossy().to_string();
        assert!(config_dir_problem("zh-CN", &h, home)
            .unwrap()
            .contains("用户目录"));
        assert!(config_dir_problem("en", &format!("{h}/"), home).is_some());
        // a profile folder that exists is fine; one that does not is named
        let prof = home.join(".claude");
        assert!(config_dir_problem("en", &prof.to_string_lossy(), home)
            .unwrap()
            .contains("does not exist"));
        std::fs::create_dir(&prof).unwrap();
        assert_eq!(
            config_dir_problem("en", &prof.to_string_lossy(), home),
            None
        );
    }

    #[test]
    fn gemini_native_only_relay_is_not_reported_as_healthy_on_v1() {
        let f = crate::forge::http::fake::serve(vec![(
            "GET /v1/models",
            400,
            "restricted to native AGY harness protocols; use GET /v1beta/models".into(),
        )]);
        let mut cfg = Config::default();
        cfg.review.api.model = "gemini-4-neon-high".into();
        cfg.review.api.protocol = "google".into();
        cfg.review.api.base_url = format!("{}/v1", f.url);
        let mut ctx = Ctx::new("en");
        engine_check(&mut ctx, &cfg, "api", true);
        let checks = ctx.done();
        assert!(checks
            .iter()
            .any(|ch| !ch.ok && ch.detail.contains("/v1beta")));
    }

    #[test]
    fn missing_claude_offers_install() {
        let cfg = Config::default();
        let v = tools("en", "definitely-not-a-claude-binary", &cfg, false);
        let c = v.iter().find(|c| c.id == "claude").unwrap();
        assert!(!c.ok);
        assert_eq!(c.action, Some(FIX_INSTALL_CLAUDE));
        assert!(c.detail.contains("not found"));
    }

    /// The overview says "reviews go to the backup engine" only for failures the backup really takes over at review
    /// time: a program that is not installed (reviewer::classify: Unavailable) yes; an API engine without a model
    /// (its review error is classified Other, so the review fails) no.
    /// A sign-in check that failed is marked by what the engine printed, with the classifier the review uses:
    /// signed out or out of quota hands over to the backup; a wrong model name or anything else does not.
    #[test]
    fn sign_in_failures_are_marked_by_what_was_printed() {
        let mut c = Ctx::new("en");
        c.push(
            "claude_login",
            ("x", "x"),
            false,
            "Not logged in · Please run /login",
            None,
        )
        .backup_if("Not logged in · Please run /login");
        c.push(
            "claude_login",
            ("x", "x"),
            false,
            "\"model: nope not_found_error\"",
            None,
        )
        .backup_if("\"model: nope not_found_error\"");
        c.push("claude_login", ("x", "x"), true, "model x", None)
            .backup_if("model x");
        let v = c.done();
        assert!(v[0].fallback);
        assert!(!v[1].fallback);
        assert!(
            !v[2].fallback,
            "a passing check is never a failure the backup takes over"
        );
    }

    #[test]
    fn only_failures_the_backup_takes_over_say_so() {
        let mut cfg = Config::default();
        cfg.review.codex.exe = "definitely-not-a-codex-binary".into();
        let mut c = Ctx::new("en");
        engine_check(&mut c, &cfg, "codex", false);
        let v = c.done();
        assert!(!v[0].ok && v[0].fallback);
        assert_eq!(
            crate::reviewer::classify("Codex CLI (\"x\") not found on PATH", 0.0),
            crate::reviewer::Trouble::Unavailable
        );

        cfg.review.api.model.clear();
        let mut c = Ctx::new("en");
        engine_check(&mut c, &cfg, "api", false);
        let v = c.done();
        assert!(!v[0].ok && !v[0].fallback);
        assert_eq!(
            crate::reviewer::classify("review.api.model is not set", 0.0),
            crate::reviewer::Trouble::Other
        );
    }

    #[test]
    fn bad_host_settings_are_reported_for_that_account_without_connecting() {
        let mut cfg = Config::default();
        cfg.forges = cfg.accounts();
        cfg.forges.push(ForgeAccount {
            id: "work".into(),
            kind: "gitlab".into(),
            url: "https://example.org?token=secret".into(),
            enabled: true,
            ..Default::default()
        });
        let mut c = Ctx::new("en");
        forge_check(&mut c, &cfg.forges[1], &cfg);
        let ch = &c.v[0];
        assert!(!ch.ok && ch.action == Some(FIX_PLUGINS));
        assert_eq!(ch.account.as_deref(), Some("work"));
        assert!(ch.detail.contains("forges.work") && !ch.detail.contains("secret"));
    }

    /// An older configuration (the implicit `github` account, used with `gh` before) shows "not signed in" with a
    /// way forward, instead of failing.
    #[test]
    fn github_account_without_sign_in() {
        crate::secrets::use_fake();
        let cfg = Config::default();
        let mut acc = cfg
            .accounts()
            .into_iter()
            .find(|a| a.kind == "github")
            .unwrap();
        acc.settings
            .insert("client_id".into(), toml::Value::String("Iv1.x".into()));
        let mut c = Ctx::new("en");
        forge_check(&mut c, &acc, &cfg);
        let ch = &c.v[0];
        assert!(!ch.ok && ch.detail == "not signed in" && ch.action == Some(FIX_PLUGINS));
        assert_eq!(ch.account.as_deref(), Some("github"));

        if crate::forge::github_auth::DEFAULT_CLIENT_ID.is_empty() {
            acc.settings.clear();
            let mut c = Ctx::new("en");
            forge_check(&mut c, &acc, &cfg);
            assert!(c.v[0].detail.contains("client ID"));
        }
    }
}
