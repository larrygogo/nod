//! What the window knows about every plugin: name, description, icon, settings (the form is built from these) and
//! badges that state what the plugin can see or do.

use serde::Serialize;

use super::external;

#[derive(Debug, Clone, Serialize)]
pub struct Field {
    /// Config path for engines and channels (`review.codex.model`); a field of the account for code hosts (`url`).
    pub key: String,
    pub label: String,
    /// text | password | number | bool | select
    pub kind: String,
    pub options: Vec<(String, String)>,
    pub placeholder: String,
    pub help: String,
    /// Stored in the system keychain; the window never receives the value.
    pub secret: bool,
    /// Works when left as it is (detected or defaulted): first-run setup folds it away.
    pub optional: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Badge {
    /// good | warn | info
    pub tone: &'static str,
    pub text: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Plugin {
    /// `github`, `codex`, `feishu`, `ext:<name>` …
    pub id: String,
    /// forge | engine | notify
    pub kind: String,
    pub name: String,
    pub description: String,
    /// Icon name the window knows (brand or generic).
    pub icon: String,
    pub builtin: bool,
    pub fields: Vec<Field>,
    pub badges: Vec<Badge>,
    /// Setup guide.
    pub help_url: String,
    /// Could not be loaded (external plugins).
    pub error: Option<String>,
}

struct L<'a>(&'a str);
impl L<'_> {
    fn t(&self, zh: &str, en: &str) -> String {
        if self.0 == "en" { en } else { zh }.to_string()
    }
}

fn f(key: &str, label: String, kind: &str) -> Field {
    Field {
        key: key.into(),
        label,
        kind: kind.into(),
        options: vec![],
        placeholder: String::new(),
        help: String::new(),
        secret: kind == "password",
        optional: false,
    }
}

impl Field {
    fn ph(mut self, p: &str) -> Self {
        self.placeholder = p.into();
        self
    }
    fn help(mut self, h: String) -> Self {
        self.help = h;
        self
    }
    fn opt(mut self) -> Self {
        self.optional = true;
        self
    }
    fn options(mut self, o: &[(&str, &str)]) -> Self {
        self.options = o
            .iter()
            .map(|(v, l)| (v.to_string(), l.to_string()))
            .collect();
        self
    }
}

fn b(tone: &'static str, text: String) -> Badge {
    Badge { tone, text }
}

#[allow(clippy::too_many_arguments)]
fn p(
    id: &str,
    kind: &str,
    name: &str,
    description: String,
    icon: &str,
    fields: Vec<Field>,
    badges: Vec<Badge>,
    help_url: &str,
) -> Plugin {
    Plugin {
        id: id.into(),
        kind: kind.into(),
        name: name.into(),
        description,
        icon: icon.into(),
        builtin: true,
        fields,
        badges,
        help_url: help_url.into(),
        error: None,
    }
}

const DOCS: &str = "https://github.com/larrygogo/nod/blob/main/docs";

pub fn catalog(lang: &str) -> Vec<Plugin> {
    let l = L(lang);
    let zh = lang != "en";
    let doc = |name: &str| format!("{DOCS}/{name}{}.md", if zh { ".zh-CN" } else { "" });
    let mut v = vec![
        // ------------------------------------------------------------ code hosts
        p("github", "forge", "GitHub",
          l.t("一键登录，以你的身份审查。也可以填个人访问令牌。", "Sign in with one click; Nod reviews as you. A personal access token works too."),
          "github",
          vec![
              f("url", l.t("Enterprise 地址", "Enterprise address"), "text").ph(&l.t("github.com 留空", "empty for github.com")).opt(),
              f("settings.client_id", l.t("Enterprise Client ID", "Enterprise client ID"), "text").ph("Ov23li…").opt(),
              f("token", l.t("个人访问令牌", "Personal access token"), "password").ph("ghp_…")
                  .help(l.t("填了就不用登录。需要 repo 权限。", "Replaces the sign-in. Needs the repo scope.")).opt(),
          ],
          vec![], "https://docs.github.com/en/apps/oauth-apps/using-oauth-apps/authorizing-oauth-apps"),
        p("gitee", "forge", "Gitee",
          l.t("用私人令牌连接 Gitee。", "Connects to Gitee with a personal access token."),
          "gitee",
          vec![
              f("token", l.t("私人令牌", "Personal access token"), "password")
                  .help(l.t("在「设置 → 私人令牌」生成，勾选 user_info、projects、pull_requests。", "Generate it under Settings → Personal access tokens with user_info, projects and pull_requests.")),
              f("url", l.t("地址", "Address"), "text").ph("https://gitee.com"),
          ],
          vec![b("info", l.t("令牌存系统钥匙串", "Token kept in the system keychain")), b("warn", l.t("approve 后无法撤回", "Approvals cannot be withdrawn"))], &doc("forges")),
        p("gitea", "forge", "Gitea / Forgejo",
          l.t("自建 Gitea / Forgejo（含 Codeberg），需要访问令牌。", "Connects to self-hosted Gitea or Forgejo, or Codeberg, with an access token."),
          "gitea",
          vec![
              f("url", l.t("地址", "Address"), "text").ph("https://gitea.example.com"),
              f("token", l.t("访问令牌", "Access token"), "password")
                  .help(l.t("在「设置 → 应用」创建，权限勾选 read:user、write:repository、write:issue。", "Create it under Settings → Applications with read:user, write:repository and write:issue.")),
          ],
          vec![b("info", l.t("令牌存系统钥匙串", "Token kept in the system keychain"))], &doc("forges")),
        // ------------------------------------------------------------ review engines
        p("claude", "engine", "Claude Code",
          l.t("用你自己的 Claude 订阅。", "Anthropic's Claude Code on your own subscription."),
          "claude",
          vec![
              f("review.claude", l.t("程序路径", "Program"), "text").ph("claude").opt(),
              f("review.claude_config_dir", l.t("Claude 配置目录", "Claude config directory"), "text")
                  .ph(&l.t("留空：用终端里登录的账号", "Empty: the account you signed in with in a terminal"))
                  .help(l.t(
                      "只在想让 Nod 用另一个 Claude 账号时填：那个账号的配置目录（通常是 ~/.claude），不是用户目录。",
                      "Only to use another Claude account: that account's config directory (normally ~/.claude), not your home folder.",
                  )).opt(),
              f("review.model", l.t("模型", "Model"), "text").ph(&l.t("默认", "Default")).opt(),
          ],
          vec![b("good", l.t("读整个仓库", "Reads the whole repository")), b("good", l.t("只读，不能执行命令", "Read-only, no commands"))],
          "https://docs.claude.com/en/docs/claude-code/setup"),
        p("codex", "engine", "OpenAI Codex",
          l.t("用你自己的 OpenAI 账号，在系统只读沙箱里运行。", "OpenAI's Codex CLI on your own account, in its read-only OS sandbox."),
          "openai",
          vec![
              f("review.codex.exe", l.t("程序路径", "Program"), "text").ph("codex").opt(),
              f("review.codex.model", l.t("模型", "Model"), "text").ph(&l.t("默认", "Default")).opt(),
          ],
          vec![b("good", l.t("读整个仓库", "Reads the whole repository")), b("good", l.t("只读沙箱，不能联网", "Read-only sandbox, no network"))],
          "https://developers.openai.com/codex/cli"),
        p("antigravity", "engine", "Antigravity",
          l.t("Google 的 Antigravity CLI，以只读模式运行。没有系统沙箱保证只读，所以默认只评论、不 approve；打开下面的开关后也会 approve。", "Google's Antigravity CLI in read-only mode. No OS sandbox enforces that, so by default it comments but never approves; turn on the switch below to let it approve."),
          "antigravity",
          vec![
              f("review.antigravity.exe", l.t("程序路径", "Program"), "text").ph("agy").opt(),
              f("review.antigravity.model", l.t("模型", "Model"), "text").ph(&l.t("默认", "Default")).opt(),
              f("review.antigravity.allow_approve", l.t("允许自动 approve（隔离较弱）", "Allow auto-approval (weaker isolation)"), "bool").opt(),
          ],
          vec![b("good", l.t("读整个仓库", "Reads the whole repository")), b("warn", l.t("无系统沙箱", "No OS sandbox"))],
          "https://antigravity.google/docs/cli"),
        p("kimi", "engine", "Kimi Code",
          l.t("用你自己的 Kimi Code 账号。", "Moonshot's Kimi Code CLI on your own account."),
          "kimi",
          vec![
              f("review.kimi.exe", l.t("程序路径", "Program"), "text").ph("kimi").opt(),
              f("review.kimi.model", l.t("模型", "Model"), "text").ph(&l.t("默认", "Default"))
                  .help(l.t("填 Kimi Code 配置里的模型别名。", "An alias from Kimi Code's config.")).opt(),
          ],
          vec![b("good", l.t("读整个仓库", "Reads the whole repository")), b("good", l.t("只读，不能执行命令", "Read-only, no commands"))],
          "https://moonshotai.github.io/kimi-code/"),
        p("api", "engine", l.t("模型 API", "Model API").as_str(),
          l.t(
              "直接调用模型接口，支持 OpenAI、OpenAI Responses、Anthropic、Google GenAI 四种协议；DeepSeek、Kimi、通义千问、Ollama 等兼容服务走 OpenAI 协议。接口不支持工具调用时只看代码改动。",
              "Calls a model's API directly over the OpenAI, OpenAI Responses, Anthropic or Google GenAI protocol; DeepSeek, Kimi, Qwen, Ollama and other compatible services use the OpenAI one. An endpoint without tool calls reviews only the changes.",
          ),
          "api",
          vec![
              f("review.api.protocol", l.t("协议", "Protocol"), "select")
                  .options(&[("openai", "OpenAI"), ("openai-responses", "OpenAI Responses"), ("anthropic", "Anthropic"), ("google", "Google GenAI")]),
              f("review.api.base_url", l.t("接口地址", "Base URL"), "text").ph("https://api.deepseek.com/v1")
                  .help(l.t("Ollama 填 http://localhost:11434/v1", "For Ollama: http://localhost:11434/v1")),
              f("review.api.model", l.t("模型", "Model"), "text").ph("deepseek-chat"),
              f("review.api.key", l.t("API 密钥", "API key"), "password").ph(&l.t("本地模型可留空", "May be empty for local models")).opt(),
              f("review.api.params", l.t("额外请求参数（JSON，可选）", "Extra request parameters (JSON, optional)"), "text")
                  .ph(r#"{"temperature": 0.2, "top_p": 0.9}"#)
                  .help(l.t(
                      "合并进每次请求。默认发 temperature 0，模型不接受时自动去掉；写 null 表示不发某个参数，如 {\"temperature\": null}。",
                      "Merged into every request. temperature 0 is sent by default and dropped when the model refuses it; null leaves a parameter out, as in {\"temperature\": null}.",
                  )).opt(),
          ],
          vec![b("good", l.t("按需读仓库（只读）", "Reads the repository as needed (read-only)")), b("good", l.t("不执行命令", "Runs no commands"))], ""),
        // ------------------------------------------------------------ notifications
        p("system", "notify", l.t("系统通知", "Desktop notifications").as_str(),
          l.t("审查完成或出错时弹系统通知，点击打开 PR。", "A desktop notification when a review is posted or something fails; click it to open the PR."),
          "bell", vec![], vec![], ""),
        p("feishu", "notify", l.t("飞书应用", "Feishu / Lark app").as_str(),
          l.t("每个 PR 一张卡片，原地刷新。", "One card per PR, updated in place."),
          "feishu",
          vec![
              f("notify.feishu.app_id", "App ID".into(), "text").ph("cli_…"),
              f("notify.feishu.app_secret", "App Secret".into(), "password"),
              f("notify.feishu.recipient", l.t("接收人", "Recipient"), "text").ph("you@example.com")
                  .help(l.t("填登录飞书用的邮箱、open_id（ou_ 开头）或 union_id（on_ 开头）。", "Your Feishu / Lark sign-in email, an open_id (ou_…) or a union_id (on_…).")),
              f("notify.feishu.domain", l.t("开放平台地址", "Open platform URL"), "text")
                  .help(l.t("Lark 国际版填 https://open.larksuite.com", "Lark: https://open.larksuite.com")).opt(),
          ],
          vec![b("good", l.t("可在卡片上直接通过", "Approve from the card"))], &doc("feishu-setup")),
        p("feishu_bot", "notify", l.t("飞书群机器人", "Feishu / Lark group bot").as_str(),
          l.t("群里的自定义机器人，粘贴它的 Webhook 地址即可，不用建应用。", "Paste a group custom bot's webhook address; no app needed."),
          "feishu",
          vec![
              f("notify.feishu_bot.url", "Webhook".into(), "password").ph("https://open.feishu.cn/open-apis/bot/v2/hook/…"),
              f("notify.feishu_bot.secret", l.t("签名校验密钥（可选）", "Signature secret (optional)"), "password"),
          ],
          vec![b("info", l.t("仅通知", "Notifications only"))], ""),
        p("dingtalk", "notify", l.t("钉钉", "DingTalk").as_str(),
          l.t("群自定义机器人，建议开启加签。", "A custom group robot. Choose the signing (加签) security setting."),
          "dingtalk",
          vec![
              f("notify.dingtalk.url", "Webhook".into(), "password").ph("https://oapi.dingtalk.com/robot/send?access_token=…"),
              f("notify.dingtalk.secret", l.t("加签密钥（SEC 开头）", "Signing secret (starts with SEC)"), "password"),
          ],
          vec![b("info", l.t("仅通知", "Notifications only"))], ""),
        p("wecom", "notify", l.t("企业微信", "WeCom").as_str(),
          l.t("群机器人的 Webhook 地址。", "A group robot: group settings → robots → add, then copy its webhook address."),
          "wecom",
          vec![f("notify.wecom.url", "Webhook".into(), "password").ph("https://qyapi.weixin.qq.com/cgi-bin/webhook/send?key=…")],
          vec![b("info", l.t("仅通知", "Notifications only"))], ""),
        p("slack", "notify", "Slack",
          l.t("Slack 的 Incoming Webhook。", "A Slack incoming webhook."),
          "slack",
          vec![f("notify.slack.url", "Webhook".into(), "password").ph("https://hooks.slack.com/services/…")],
          vec![b("info", l.t("仅通知", "Notifications only"))], "https://api.slack.com/messaging/webhooks"),
        p("webhook", "notify", "Webhook",
          l.t("飞书、钉钉、企业微信、Slack、Discord、Teams、Telegram 等常用应用的地址自动用它们的消息格式，其他地址收到 JSON。", "Feishu, DingTalk, WeCom, Slack, Discord, Teams, Telegram and other common apps get their own message format; any other address gets JSON."),
          "webhook",
          vec![
              f("notify.webhook.url", l.t("地址", "URL"), "text").ph("https://"),
              f("notify.webhook.secret", l.t("签名密钥（可选）", "Signing secret (optional)"), "password"),
          ],
          vec![], &format!("{DOCS}/webhook.md")),
    ];
    let (ok, bad) = external::discover();
    for m in ok {
        let mut fields: Vec<Field> = m
            .settings
            .iter()
            .map(|s| {
                let label = if !zh && !s.label_en.is_empty() {
                    s.label_en.clone()
                } else {
                    s.label.clone()
                };
                let key = if m.kind == "forge" {
                    format!("settings.{}", s.key)
                } else {
                    format!("plugins.{}.{}", m.name, s.key)
                };
                let mut fl = f(&key, label, &s.r#type)
                    .ph(&s.placeholder)
                    .help(s.help.clone());
                fl.options = s.options.iter().map(|o| (o.clone(), o.clone())).collect();
                fl
            })
            .collect();
        if m.kind == "forge" {
            fields.insert(0, f("url", l.t("地址", "Address"), "text"));
            fields.insert(1, f("token", l.t("令牌", "Token"), "password"));
        }
        let mut badges = vec![b("info", l.t("第三方插件", "Third-party plugin"))];
        if m.kind == "engine" {
            badges.push(if m.capabilities.isolation == "strong" {
                b(
                    "good",
                    l.t("声明为只读沙箱", "Declares a read-only sandbox"),
                )
            } else {
                b(
                    "warn",
                    l.t(
                        "未声明隔离，不会自动 approve",
                        "Isolation not declared; never approves",
                    ),
                )
            });
        }
        v.push(Plugin {
            id: format!("ext:{}", m.name),
            kind: m.kind.clone(),
            name: m.display_name.clone(),
            description: m.description.clone(),
            icon: "plugin".into(),
            builtin: false,
            fields,
            badges,
            help_url: String::new(),
            error: None,
        });
    }
    for (folder, err) in bad {
        v.push(Plugin {
            id: format!("ext:{folder}"),
            kind: "invalid".into(),
            name: folder,
            description: String::new(),
            icon: "plugin".into(),
            builtin: false,
            fields: vec![],
            badges: vec![],
            help_url: String::new(),
            error: Some(err),
        });
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_builtin_is_described_and_its_fields_exist_in_the_config() {
        let cfg = serde_json::to_value(crate::config::Config::default()).unwrap();
        let ids: Vec<String> = catalog("en")
            .iter()
            .filter(|p| p.builtin)
            .map(|p| p.id.clone())
            .collect();
        for k in crate::config::FORGES.iter().chain(&crate::config::ENGINES) {
            assert!(ids.contains(&k.to_string()), "{k} missing from the catalog");
        }
        for c in crate::config::CHANNELS.iter().filter(|c| **c != "none") {
            assert!(ids.contains(&c.to_string()), "{c} missing from the catalog");
        }
        for p in catalog("zh-CN")
            .iter()
            .filter(|p| p.builtin && p.kind != "forge")
        {
            for fl in &p.fields {
                let mut v = &cfg;
                for part in fl.key.split('.') {
                    v = &v[part];
                }
                assert!(!v.is_null(), "{}: {} is not a config path", p.id, fl.key);
            }
        }
    }
}
