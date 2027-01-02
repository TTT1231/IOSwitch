//! 档案代理的环境变量：新环境怎么构造，已有环境和档案代理比有什么出入。
//! 受管终端和普通连接按同一套规则准备环境，脚本执行完后也按它复核。
//! Windows 的环境变量名不分大小写，Git Bash 里可以同时导出 `http_proxy` 和 `HTTP_PROXY`，
//! 所以比较时不分大小写，每种写法分别检查。提示只写变量名，不写值，值里可能有代理密码。

use std::ffi::{OsStr, OsString};

use serde::{Deserialize, Serialize};

use crate::{account, commands, vscode};

/// 新环境里由 IOSwitch 设定的变量
pub const SET: [&str; 12] = [
    "http_proxy",
    "https_proxy",
    "no_proxy",
    "NODE_USE_ENV_PROXY",
    "npm_config_proxy",
    "npm_config_https_proxy",
    "npm_config_noproxy",
    "pnpm_config_http_proxy",
    "pnpm_config_https_proxy",
    "pnpm_config_noproxy",
    "PIP_PROXY",
    "CARGO_HTTP_PROXY",
];
/// 可能抢先生效的变量，只在新环境里清除
pub const CLEARED: [&str; 2] = ["all_proxy", "ftp_proxy"];
/// 用环境变量盖过 Git 配置文件里的代理。Git 按最具体的网址选代理，
/// 很多人只给 GitHub 设，所以单独盖一次
const GIT_PROXIES: [&str; 2] = ["http.proxy", "http.https://github.com.proxy"];
/// 不让 Git 和 Cargo 查证书有没有被吊销。查询不走代理，会被断网保护拦下，HTTPS 就连不上。
/// curl 没有这样的变量，由 `cli/ssh/curl.exe` 加参数
const GIT_REVOCATION: &str = "http.schannelCheckRevoke";
const CARGO_REVOCATION: &str = "CARGO_HTTP_CHECK_REVOKE";
/// Codex 的数据目录，每个账号一个
pub const CODEX_HOME: &str = "CODEX_HOME";
/// 单独指定 Codex 的数据库放哪。留着它，几个账号会用同一个数据库
pub const CODEX_SQLITE: &str = "CODEX_SQLITE_HOME";
/// 电脑上给 Codex 设的登录，会盖过账号自己的登录
pub const CODEX_LOGINS: [&str; 2] = ["CODEX_ACCESS_TOKEN", "CODEX_API_KEY"];
/// Claude Code 的数据目录，每个账号一个
pub const CLAUDE_HOME: &str = "CLAUDE_CONFIG_DIR";
/// 用 API 控制台的账号登录时，Claude Code 把登录存在这里，不跟着 [`CLAUDE_HOME`]。
/// 默认在 `%APPDATA%\Anthropic`，几个账号会共用
pub const CLAUDE_PROFILES: &str = "ANTHROPIC_CONFIG_DIR";
/// 电脑上给 Claude Code 设的登录和服务地址，会盖过账号自己的登录。别的代理工具常设这些
pub const CLAUDE_LOGINS: [&str; 17] = [
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    CLAUDE_PROFILES,
    "ANTHROPIC_CUSTOM_HEADERS",
    "ANTHROPIC_FEDERATION_RULE_ID",
    "ANTHROPIC_IDENTITY_TOKEN_FILE",
    "ANTHROPIC_ORGANIZATION_ID",
    "ANTHROPIC_PROFILE",
    "ANTHROPIC_WORKSPACE_ID",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_USE_ANTHROPIC_AWS",
    "CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_FOUNDRY",
    "CLAUDE_CODE_USE_MANTLE",
    "CLAUDE_CODE_USE_VERTEX",
];
/// 只放行本机，访问本机服务不经过内核
pub const NO_PROXY: &str = "localhost,127.0.0.1";
/// 普通连接留在子 Shell 里的来源标记，只用于显示和避免重复嵌套，不代表受管
pub const CONNECTION: &str = "IOSWITCH_CONNECTION";
/// 启动脚本用的内部变量。脚本用完就删，新环境构造时也清掉，不让子进程继承
pub const INTERNAL: [&str; 12] = [
    "IOSWITCH_CHECK",
    "IOSWITCH_REPORT",
    "IOSWITCH_TICKET",
    "IOSWITCH_BADGE",
    "IOSWITCH_CWD",
    "IOSWITCH_RC",
    "IOSWITCH_SSH",
    "IOSWITCH_TZ",
    "IOSWITCH_LANG",
    "IOSWITCH_CLAUDE",
    "IOSWITCH_CODEX",
    commands::LATER,
];

pub fn proxy_url(port: u16) -> String {
    format!("http://127.0.0.1:{port}")
}

/// 环境里的 `http_proxy` 是本机代理时的端口
pub fn profile_port(value: &str) -> Option<u16> {
    let address = value.trim().trim_end_matches('/');
    address.strip_prefix("http://127.0.0.1:")?.parse().ok()
}

/// 档案代理的目标值。npm、pnpm、pip 和 Cargo 优先用自己配置文件里的代理，
/// 只有它们专用的变量能盖过去。Cargo 还会用 Git 配置文件里的
pub fn targets(port: u16) -> [(&'static str, String); 12] {
    let proxy = proxy_url(port);
    [
        ("http_proxy", proxy.clone()),
        ("https_proxy", proxy.clone()),
        ("no_proxy", NO_PROXY.into()),
        // Node.js 的内置 fetch 和默认 HTTP(S) Agent 需要显式启用环境代理
        ("NODE_USE_ENV_PROXY", "1".into()),
        ("npm_config_proxy", proxy.clone()),
        ("npm_config_https_proxy", proxy.clone()),
        ("npm_config_noproxy", NO_PROXY.into()),
        // pnpm 11 起不再读 npm 的变量
        ("pnpm_config_http_proxy", proxy.clone()),
        ("pnpm_config_https_proxy", proxy.clone()),
        ("pnpm_config_noproxy", NO_PROXY.into()),
        ("PIP_PROXY", proxy.clone()),
        ("CARGO_HTTP_PROXY", proxy),
    ]
}

/// 只有某个工具读的变量。缺了不影响别的程序，手动配置代理时不要求有
fn is_tool_only(name: &str) -> bool {
    name.starts_with("npm_config_")
        || name.starts_with("pnpm_config_")
        || ["PIP_PROXY", "CARGO_HTTP_PROXY"].contains(&name)
}

/// 代理变量的全部写法。PowerShell 和 Cmd 不分大小写，Git Bash 要小写和大写分别清
pub fn all_names() -> Vec<String> {
    let mut names = vec![];
    for name in CLEARED.iter().chain(SET.iter()) {
        for variant in [name.to_string(), name.to_uppercase(), name.to_lowercase()] {
            if !names.contains(&variant) {
                names.push(variant);
            }
        }
    }
    names
}

pub(crate) fn is_proxy_name(key: &str) -> bool {
    SET.iter()
        .chain(CLEARED.iter())
        .any(|name| key.eq_ignore_ascii_case(name))
}

fn is_internal(key: &str) -> bool {
    key.eq_ignore_ascii_case(CONNECTION)
        || INTERNAL.iter().any(|name| key.eq_ignore_ascii_case(name))
}

fn is_git_config(key: &str) -> bool {
    let key = key.to_ascii_uppercase();
    key == "GIT_CONFIG_COUNT"
        || key.starts_with("GIT_CONFIG_KEY_")
        || key.starts_with("GIT_CONFIG_VALUE_")
}

/// Git 从环境变量读的配置。保留原有的其他项，最后加上档案代理：同名的后一项生效
fn git_config(base: &[(OsString, OsString)], port: u16) -> Vec<(OsString, OsString)> {
    let get = |name: &str| {
        base.iter()
            .find(|(key, _)| key.to_string_lossy().eq_ignore_ascii_case(name))
            .map(|(_, value)| value.clone())
    };
    let count = get("GIT_CONFIG_COUNT")
        .and_then(|count| count.to_string_lossy().trim().parse::<usize>().ok())
        .unwrap_or(0);
    let mut items: Vec<(OsString, OsString)> = (0..count)
        .map_while(|index| {
            Some((
                get(&format!("GIT_CONFIG_KEY_{index}"))?,
                get(&format!("GIT_CONFIG_VALUE_{index}"))?,
            ))
        })
        .filter(|(key, _)| {
            let key = key.to_string_lossy();
            !GIT_PROXIES
                .iter()
                .chain([&GIT_REVOCATION])
                .any(|name| key.eq_ignore_ascii_case(name))
        })
        .collect();
    items.extend(GIT_PROXIES.map(|name| (name.into(), proxy_url(port).into())));
    items.push((GIT_REVOCATION.into(), "false".into()));
    let mut env = vec![("GIT_CONFIG_COUNT".into(), items.len().to_string().into())];
    for (index, (key, value)) in items.into_iter().enumerate() {
        env.push((format!("GIT_CONFIG_KEY_{index}").into(), key));
        env.push((format!("GIT_CONFIG_VALUE_{index}").into(), value));
    }
    env
}

/// 以 `base` 为底构造新环境：去掉各种写法的代理项和内部变量，再加上档案代理。
/// PATH、开发工具变量和其他初始化结果原样保留
pub fn build<I, K, V>(base: I, port: u16) -> Vec<(OsString, OsString)>
where
    I: IntoIterator<Item = (K, V)>,
    K: Into<OsString>,
    V: Into<OsString>,
{
    let mut env: Vec<(OsString, OsString)> = base
        .into_iter()
        .map(|(key, value)| (key.into(), value.into()))
        .collect();
    let git = git_config(&env, port);
    env.retain(|(key, _)| {
        let key = key.to_string_lossy();
        !is_proxy_name(&key)
            && !is_internal(&key)
            && !is_git_config(&key)
            && !key.eq_ignore_ascii_case(CARGO_REVOCATION)
            && !key.eq_ignore_ascii_case(CODEX_SQLITE)
            && !CLAUDE_LOGINS
                .iter()
                .chain(&CODEX_LOGINS)
                .any(|name| key.eq_ignore_ascii_case(name))
            && !account::is_own(&key)
            && !key.eq_ignore_ascii_case(vscode::NODE)
            && !key.eq_ignore_ascii_case(vscode::INSIDE)
    });
    env.extend(git);
    env.push((CARGO_REVOCATION.into(), "false".into()));
    env.extend(
        targets(port)
            .into_iter()
            .map(|(key, value)| (key.into(), value.into())),
    );
    env
}

/// 环境里的一项，不分大小写，没有时是空的
pub(crate) fn value<'a>(env: &'a [(OsString, OsString)], name: &str) -> &'a OsStr {
    env.iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map_or(OsStr::new(""), |(_, value)| value)
}

/// 加上几个变量，同名的换掉。空的 `TZ` 是清掉它：留一个空的，Git Bash 会当成 UTC
pub fn overlay(env: &mut Vec<(OsString, OsString)>, extra: &[(String, String)]) {
    env.retain(|(key, _)| {
        let key = key.to_string_lossy();
        !extra.iter().any(|(name, _)| key.eq_ignore_ascii_case(name))
    });
    env.extend(
        extra
            .iter()
            .filter(|(key, value)| key != "TZ" || !value.is_empty())
            .map(|(key, value)| (key.into(), value.into())),
    );
}

/// 已有的代理设置和档案代理比较的结果
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Fit {
    /// 没有代理设置
    Unset,
    /// 和档案代理完全一致
    Matched,
    /// 没有冲突，但缺了几项
    Partial,
    /// 有指向别处或扩大绕过范围的设置
    Conflict,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Problem {
    /// 指向其他代理
    OtherProxy,
    /// 缺这一项
    Missing,
    /// 额外的绕过范围或通配符
    Bypass,
    /// 关闭了 Node 的环境代理
    NodeOff,
    /// 可能抢先生效的变量
    Overriding,
    /// 同名不同大小写的写法值不一样
    Inconsistent,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Issue {
    /// 环境里实际的变量名，保留原来的大小写
    pub name: String,
    pub problem: Problem,
}

impl Issue {
    /// 给用户看的一句话：哪个变量、有什么影响。不含变量的值
    pub fn describe(&self) -> String {
        let name = &self.name;
        match self.problem {
            Problem::OtherProxy => format!("{name} 指向其他代理，请求可能改走其他代理"),
            Problem::Missing => format!("{name} 没有设置，部分程序可能直接联网"),
            Problem::Bypass => format!("{name} 有额外的绕过范围，相关请求可能直接联网"),
            Problem::NodeOff => format!("{name} 关闭了环境代理，Node 可能不走代理"),
            Problem::Overriding => format!("{name} 可能盖过档案代理"),
            Problem::Inconsistent => format!("{name} 有几种大小写写法，值不一致"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Assessment {
    pub fit: Fit,
    pub issues: Vec<Issue>,
}

fn same_proxy(value: &str, target: &str) -> bool {
    value
        .trim()
        .trim_end_matches('/')
        .eq_ignore_ascii_case(target)
}

fn bypass_items(value: &str) -> Vec<String> {
    value
        .split([',', ';'])
        .map(|item| item.trim().to_ascii_lowercase())
        .filter(|item| !item.is_empty())
        .collect()
}

/// 比较 `env` 和档案代理。`env` 可以是整个环境，也可以只有代理相关的几项
pub fn assess<K: AsRef<str>, V: AsRef<str>>(env: &[(K, V)], port: u16) -> Assessment {
    let mut issues = vec![];
    let mut missing = vec![];
    let mut seen_any = false;
    let entries = |name: &str| -> Vec<(&str, &str)> {
        env.iter()
            .filter(|(key, _)| key.as_ref().eq_ignore_ascii_case(name))
            .map(|(key, value)| (key.as_ref(), value.as_ref()))
            .collect()
    };
    let allowed = bypass_items(NO_PROXY);
    for (name, target) in targets(port) {
        let found = entries(name);
        if found.is_empty() {
            if !is_tool_only(name) {
                missing.push(name);
            }
            continue;
        }
        let values: Vec<&str> = found.iter().map(|(_, value)| value.trim()).collect();
        if values.windows(2).any(|pair| pair[0] != pair[1]) {
            issues.push(Issue {
                name: found[0].0.into(),
                problem: Problem::Inconsistent,
            });
        }
        for (key, value) in found {
            match name {
                _ if is_tool_only(name) => {
                    if !value.trim().is_empty()
                        && !same_proxy(value, &target)
                        && bypass_items(value) != bypass_items(&target)
                    {
                        seen_any = true;
                        issues.push(Issue {
                            name: key.into(),
                            problem: Problem::Overriding,
                        });
                    }
                }
                "http_proxy" | "https_proxy" => {
                    if value.trim().is_empty() {
                        missing.push(name);
                    } else {
                        seen_any = true;
                        if !same_proxy(value, &target) {
                            issues.push(Issue {
                                name: key.into(),
                                problem: Problem::OtherProxy,
                            });
                        }
                    }
                }
                "no_proxy" => {
                    let items = bypass_items(value);
                    if items.iter().any(|item| !allowed.contains(item)) {
                        seen_any = true;
                        issues.push(Issue {
                            name: key.into(),
                            problem: Problem::Bypass,
                        });
                    } else if items.len() < allowed.len() {
                        missing.push(name);
                    }
                }
                _ => {
                    if value.trim() != "1" {
                        issues.push(Issue {
                            name: key.into(),
                            problem: Problem::NodeOff,
                        });
                    }
                }
            }
        }
    }
    for name in CLEARED {
        for (key, value) in entries(name) {
            if !value.trim().is_empty() {
                seen_any = true;
                issues.push(Issue {
                    name: key.into(),
                    problem: Problem::Overriding,
                });
            }
        }
    }
    missing.dedup();
    let fit = if !issues.is_empty() {
        Fit::Conflict
    } else if missing.is_empty() {
        Fit::Matched
    } else if !seen_any && missing.contains(&"http_proxy") && missing.contains(&"https_proxy") {
        Fit::Unset
    } else {
        Fit::Partial
    };
    if fit == Fit::Partial {
        issues.extend(missing.into_iter().map(|name| Issue {
            name: name.into(),
            problem: Problem::Missing,
        }));
    }
    Assessment { fit, issues }
}

/// 只挑出代理相关的变量。报告给等待方时，别的变量不带出去
pub fn proxy_entries<I, K, V>(env: I) -> Vec<(String, String)>
where
    I: IntoIterator<Item = (K, V)>,
    K: Into<OsString>,
    V: Into<OsString>,
{
    env.into_iter()
        .map(|(key, value)| {
            (
                key.into().to_string_lossy().into_owned(),
                value.into().to_string_lossy().into_owned(),
            )
        })
        .filter(|(key, _)| is_proxy_name(key))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
        items
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    fn full(port: u16) -> Vec<(String, String)> {
        targets(port)
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect()
    }

    #[test]
    fn empty_environment_is_unset() {
        let env = pairs(&[("PATH", "C:\\bin")]);
        assert_eq!(assess(&env, 7890).fit, Fit::Unset);
    }

    #[test]
    fn same_proxy_matches_regardless_of_case_and_trailing_slash() {
        let env = pairs(&[
            ("HTTP_PROXY", "HTTP://127.0.0.1:7890/"),
            ("https_proxy", "http://127.0.0.1:7890"),
            ("NO_PROXY", "127.0.0.1, localhost"),
            ("node_use_env_proxy", "1"),
        ]);
        let result = assess(&env, 7890);
        assert_eq!(result.fit, Fit::Matched, "{result:?}");
        assert_eq!(assess(&full(7890), 7890).fit, Fit::Matched);
    }

    #[test]
    fn other_proxy_and_bypass_are_conflicts_named_without_values() {
        let env = pairs(&[
            ("http_proxy", "http://user:pass@10.0.0.1:8080"),
            ("https_proxy", "http://127.0.0.1:7890"),
            ("NO_PROXY", "*"),
            ("ALL_PROXY", "socks5://10.0.0.1:1080"),
            ("npm_config_proxy", "http://10.0.0.1:3128"),
            ("NODE_USE_ENV_PROXY", "0"),
        ]);
        let result = assess(&env, 7890);
        assert_eq!(result.fit, Fit::Conflict);
        let found: Vec<(&str, Problem)> = result
            .issues
            .iter()
            .map(|issue| (issue.name.as_str(), issue.problem))
            .collect();
        for expected in [
            ("http_proxy", Problem::OtherProxy),
            ("NO_PROXY", Problem::Bypass),
            ("ALL_PROXY", Problem::Overriding),
            ("npm_config_proxy", Problem::Overriding),
            ("NODE_USE_ENV_PROXY", Problem::NodeOff),
        ] {
            assert!(found.contains(&expected), "缺少 {expected:?}：{found:?}");
        }
        let text: String = result.issues.iter().map(Issue::describe).collect();
        assert!(
            !text.contains("pass") && !text.contains("10.0.0.1"),
            "{text}"
        );
    }

    #[test]
    fn bash_case_variants_are_checked_separately() {
        let mut env = full(7890);
        env.push(("HTTP_PROXY".into(), "http://127.0.0.1:1".into()));
        let result = assess(&env, 7890);
        assert_eq!(result.fit, Fit::Conflict);
        assert!(
            result
                .issues
                .iter()
                .any(|issue| issue.name == "HTTP_PROXY" && issue.problem == Problem::OtherProxy)
        );
        assert!(
            result
                .issues
                .iter()
                .any(|issue| issue.problem == Problem::Inconsistent)
        );
    }

    #[test]
    fn missing_items_are_partial() {
        let env = pairs(&[("http_proxy", "http://127.0.0.1:7890")]);
        let result = assess(&env, 7890);
        assert_eq!(result.fit, Fit::Partial);
        let missing: Vec<&str> = result
            .issues
            .iter()
            .filter(|issue| issue.problem == Problem::Missing)
            .map(|issue| issue.name.as_str())
            .collect();
        assert_eq!(missing, ["https_proxy", "no_proxy", "NODE_USE_ENV_PROXY"]);
    }

    #[test]
    fn build_replaces_every_spelling_and_keeps_the_rest() {
        let base = pairs(&[
            ("Path", "C:\\bin"),
            ("HTTP_PROXY", "http://wrong:1"),
            ("All_Proxy", "socks5://wrong:2"),
            ("npm_config_noproxy", "*"),
            ("IOSWITCH_CONNECTION", "v1:a:b"),
            ("ioswitch_ticket", "x"),
            ("PIP_PROXY", "http://wrong:3"),
            ("cargo_http_check_revoke", "true"),
            ("Anthropic_Api_Key", "x"),
            ("Codex_Access_Token", "x"),
            ("JAVA_HOME", "C:\\jdk"),
        ]);
        let env: Vec<_> = build(base, 7890)
            .into_iter()
            .filter(|(key, _)| !is_git_config(&key.to_string_lossy()))
            .collect();
        let keys: Vec<String> = env
            .iter()
            .map(|(key, _)| key.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            keys,
            [
                "Path",
                "JAVA_HOME",
                "CARGO_HTTP_CHECK_REVOKE",
                "http_proxy",
                "https_proxy",
                "no_proxy",
                "NODE_USE_ENV_PROXY",
                "npm_config_proxy",
                "npm_config_https_proxy",
                "npm_config_noproxy",
                "pnpm_config_http_proxy",
                "pnpm_config_https_proxy",
                "pnpm_config_noproxy",
                "PIP_PROXY",
                "CARGO_HTTP_PROXY"
            ]
        );
        let text: Vec<(String, String)> = env
            .iter()
            .map(|(key, value)| {
                (
                    key.to_string_lossy().into_owned(),
                    value.to_string_lossy().into_owned(),
                )
            })
            .collect();
        assert_eq!(assess(&text, 7890).fit, Fit::Matched);
    }

    /// 原有的 Git 配置保留，旧的代理项去掉，再构造一次也不会越加越多
    #[test]
    fn git_proxy_is_appended_to_existing_config() {
        let base = pairs(&[
            ("GIT_CONFIG_COUNT", "2"),
            ("GIT_CONFIG_KEY_0", "http.proxy"),
            ("GIT_CONFIG_VALUE_0", "http://wrong:1"),
            ("GIT_CONFIG_KEY_1", "core.longpaths"),
            ("GIT_CONFIG_VALUE_1", "true"),
        ]);
        let once = build(base, 7890);
        for env in [once.clone(), build(once, 7890)] {
            let mut git: Vec<(String, String)> = env
                .into_iter()
                .map(|(key, value)| {
                    (
                        key.to_string_lossy().into_owned(),
                        value.to_string_lossy().into_owned(),
                    )
                })
                .filter(|(key, _)| is_git_config(key))
                .collect();
            git.sort();
            let proxy = "http://127.0.0.1:7890";
            assert_eq!(
                git,
                pairs(&[
                    ("GIT_CONFIG_COUNT", "4"),
                    ("GIT_CONFIG_KEY_0", "core.longpaths"),
                    ("GIT_CONFIG_KEY_1", "http.proxy"),
                    ("GIT_CONFIG_KEY_2", "http.https://github.com.proxy"),
                    ("GIT_CONFIG_KEY_3", "http.schannelCheckRevoke"),
                    ("GIT_CONFIG_VALUE_0", "true"),
                    ("GIT_CONFIG_VALUE_1", proxy),
                    ("GIT_CONFIG_VALUE_2", proxy),
                    ("GIT_CONFIG_VALUE_3", "false"),
                ])
            );
        }
    }

    #[test]
    fn profile_port_needs_a_local_proxy() {
        assert_eq!(profile_port(" http://127.0.0.1:7890/ "), Some(7890));
        for other in ["", "http://10.0.0.1:7890", "socks5://127.0.0.1:7890"] {
            assert_eq!(profile_port(other), None, "{other}");
        }
    }

    /// 手动配置代理时不要求有 npm 和 pip 的变量，但指向别处要提醒
    #[test]
    fn tool_variables_are_optional_but_must_not_point_elsewhere() {
        let mut env: Vec<_> = full(7890)
            .into_iter()
            .filter(|(key, _)| !is_tool_only(key))
            .collect();
        assert_eq!(assess(&env, 7890).fit, Fit::Matched);
        env.push(("PIP_PROXY".into(), "http://10.0.0.1:1".into()));
        assert_eq!(
            assess(&env, 7890).issues,
            [Issue {
                name: "PIP_PROXY".into(),
                problem: Problem::Overriding
            }]
        );
    }

    #[test]
    fn proxy_entries_drop_unrelated_variables() {
        let env = pairs(&[("PATH", "x"), ("Https_Proxy", "y"), ("SECRET_TOKEN", "z")]);
        assert_eq!(proxy_entries(env), [("Https_Proxy".into(), "y".into())]);
    }

    #[test]
    fn every_name_has_upper_and_lower_case() {
        let names = all_names();
        for name in [
            "all_proxy",
            "ALL_PROXY",
            "http_proxy",
            "HTTP_PROXY",
            "NODE_USE_ENV_PROXY",
            "node_use_env_proxy",
        ] {
            assert!(names.contains(&name.to_string()), "{name}");
        }
    }
}
