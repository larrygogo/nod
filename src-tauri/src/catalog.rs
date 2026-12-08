//! What the window knows about every plugin: name, description, icon, settings (the form is built from these) and
//! badges that state what the plugin can see or do.

use crate::plugins::external;
use crate::plugins::form::{b, f, p, Field, Plugin, L};

pub fn catalog(lang: &str) -> Vec<Plugin> {
    let l = L(lang);
    let zh = lang != "en";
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
          vec![b("info", l.t("令牌存系统钥匙串", "Token kept in the system keychain")), b("warn", l.t("approve 后无法撤回", "Approvals cannot be withdrawn"))], &l.doc("forges")),
        p("gitea", "forge", "Gitea / Forgejo",
          l.t("自建 Gitea / Forgejo（含 Codeberg），需要访问令牌。", "Connects to self-hosted Gitea or Forgejo, or Codeberg, with an access token."),
          "gitea",
          vec![
              f("url", l.t("地址", "Address"), "text").ph("https://gitea.example.com"),
              f("token", l.t("访问令牌", "Access token"), "password")
                  .help(l.t("在「设置 → 应用」创建，权限勾选 read:user、write:repository、write:issue。", "Create it under Settings → Applications with read:user, write:repository and write:issue.")),
          ],
          vec![b("info", l.t("令牌存系统钥匙串", "Token kept in the system keychain"))], &l.doc("forges")),
    ];
    // ------------------------------------------------------------ review engines
    v.extend(
        crate::reviewer::registry::BUILTIN
            .iter()
            .map(|e| (e.plugin)(&l)),
    );
    v.extend([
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
    ]);
    // ------------------------------------------------------------ notifications
    v.extend(
        crate::notify::registry::BUILTIN
            .iter()
            .map(|c| (c.plugin)(&l)),
    );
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
