//! 用户目录下原来的 `.claude` 和 `.codex` 里有没有账号信息。在用户目录里运行时，它们会被当成项目的配置，
//! 里面的登录、服务地址和代理会让几个账号都用错。只有技能、插件、Hooks 和普通设置的，和别的项目一样，不用拦。

use std::{fs, io, path::Path};

use serde_json::{Map, Value};

/// Claude Code 的设置里管登录的几项。官方文档的 settings reference 里，项目的设置能写的都在这里
const CLAUDE: [&str; 9] = [
    "apiKeyHelper",
    "awsAuthRefresh",
    "awsCredentialExport",
    "customHeadersHelper",
    "forceLoginGatewayUrl",
    "forceLoginMethod",
    "forceLoginOrgUUID",
    "gcpAuthRefresh",
    "proxyAuthHelper",
];
/// `.claude.json` 里登录过才有的
const SIGNED_IN: [&str; 2] = ["oauthAccount", "primaryApiKey"];
/// Codex 的配置里管登录、服务地址和代理的，写在哪一层都算
const CODEX: [&str; 9] = [
    "_base_url",
    "_bearer_token",
    "_proxy",
    "api_key",
    "auth",
    "forced_",
    "http_headers",
    "model_provider",
    "profile",
];

/// 用户在外面登录过 Claude Code，或者设置里写着登录和代理
pub fn claude(home: &Path) -> bool {
    let dir = home.join(".claude");
    exists(&dir.join(".credentials.json"))
        || json(&home.join(".claude.json"), |all| {
            SIGNED_IN.iter().any(|name| all.contains_key(*name))
        })
        || ["settings.json", "settings.local.json"]
            .iter()
            .any(|file| json(&dir.join(file), names_account))
}

/// 用户在外面登录过 Codex，或者配置里写着登录和代理
pub fn codex(home: &Path) -> bool {
    let dir = home.join(".codex");
    let own = |text: &str| {
        text.lines()
            .map(|line| line.split('#').next().unwrap_or(line).to_lowercase())
            .any(|line| CODEX.iter().any(|name| line.contains(name)))
    };
    exists(&dir.join("auth.json")) || read(&dir.join("config.toml"), own)
}

fn names_account(all: &Map<String, Value>) -> bool {
    let env = all.get("env").and_then(Value::as_object);
    let mut env = env.into_iter().flat_map(Map::keys);
    CLAUDE.iter().any(|name| all.contains_key(*name)) || env.any(|name| is_account(name))
}

/// 环境变量管的是登录、服务地址或代理
fn is_account(name: &str) -> bool {
    let name = name.to_uppercase();
    let starts = [
        "ANTHROPIC_",
        "AWS_",
        "CLAUDE_CODE_OAUTH",
        "CLAUDE_CODE_SKIP_",
        "CLAUDE_CODE_USE_",
        "CLAUDE_CONFIG_DIR",
    ];
    let ends = ["_KEY", "_PROXY", "_SECRET", "_TOKEN", "_URL"];
    starts.iter().any(|own| name.starts_with(own)) || ends.iter().any(|own| name.ends_with(own))
}

fn exists(file: &Path) -> bool {
    match file.symlink_metadata() {
        Ok(_) => true,
        Err(error) => error.kind() != io::ErrorKind::NotFound,
    }
}

/// 没有这个文件不算，读不了的算
fn read(file: &Path, own: impl Fn(&str) -> bool) -> bool {
    match fs::read_to_string(file) {
        Ok(text) => own(&text),
        Err(error) => error.kind() != io::ErrorKind::NotFound,
    }
}

/// 写坏了的分不清，也算
fn json(file: &Path, own: impl Fn(&Map<String, Value>) -> bool) -> bool {
    read(file, |text| {
        let text = text.trim_start_matches('\u{feff}');
        match serde_json::from_str(text) {
            _ if text.trim().is_empty() => false,
            Ok(Value::Object(all)) => own(&all),
            _ => true,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_accounts_count() {
        let home = std::env::temp_dir().join(format!("ioswitch-own-{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        assert!(!claude(&home) && !codex(&home), "没有文件夹");
        for folder in [r".claude\skills\a", r".claude\plugins", r".codex\skills\a"] {
            fs::create_dir_all(home.join(folder)).unwrap();
            fs::write(home.join(folder).join("SKILL.md"), "ANTHROPIC_API_KEY").unwrap();
        }
        fs::write(home.join(r".codex\hooks.json"), "{}").unwrap();
        assert!(!claude(&home) && !codex(&home), "技能、插件和 Hooks 不算");

        let settings = r".claude\settings.json";
        for (file, text, counts) in [
            (settings, "", false),
            (
                settings,
                r#"{"autoUpdatesChannel":"latest","hooks":{}}"#,
                false,
            ),
            (
                settings,
                r#"{"env":{"CLAUDE_CODE_MAX_OUTPUT_TOKENS":"1"}}"#,
                false,
            ),
            (settings, r#"{"env":{"https_proxy":"x"}}"#, true),
            (settings, r#"{"env":{"ANTHROPIC_BASE_URL":"x"}}"#, true),
            (settings, r#"{"apiKeyHelper":"x"}"#, true),
            (settings, "写坏了", true),
            (
                r".claude\settings.local.json",
                r#"{"permissions":{"allow":["Bash(npm test)"]}}"#,
                false,
            ),
            (
                r".claude\settings.local.json",
                r#"{"env":{"ANTHROPIC_AUTH_TOKEN":"x"}}"#,
                true,
            ),
            (r".claude\.credentials.json", "{}", true),
            (".claude.json", r#"{"numStartups":1}"#, false),
            (".claude.json", r#"{"oauthAccount":{}}"#, true),
        ] {
            fs::write(home.join(file), text).unwrap();
            assert_eq!(claude(&home), counts, "{file}：{text}");
            fs::remove_file(home.join(file)).unwrap();
        }
        for (file, text, counts) in [
            (
                "config.toml",
                "model = \"x\" # api_key\n[features]\nhooks = true\n",
                false,
            ),
            ("config.toml", "[model_providers.x]\n", true),
            ("config.toml", "chatgpt_base_url = \"x\"\n", true),
            ("auth.json", "{}", true),
        ] {
            let file = home.join(".codex").join(file);
            fs::write(&file, text).unwrap();
            assert_eq!(codex(&home), counts, "{text}");
            fs::remove_file(file).unwrap();
        }
        fs::remove_dir_all(home).unwrap();
    }
}
