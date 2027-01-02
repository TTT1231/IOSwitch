//! 电脑上留下的变量里，代理之外还会影响连接的：信任哪些证书、Node.js 多加载什么、Claude Code 用哪个模型。
//! 开发时也会自己设，所以打开终端时只提醒，不删。会盖过账号登录的直接清掉，见 [`crate::env`]。
//! 和代理一样只写变量名，不写值。

/// 关掉 Node.js 的证书校验。桌面应用里没有地方提醒，直接去掉
pub const NODE_TLS: &str = "NODE_TLS_REJECT_UNAUTHORIZED";

/// 换掉或增加信任的证书
const CERTIFICATES: [(&str, &str); 8] = [
    ("NODE_EXTRA_CA_CERTS", "Node.js 程序会多信任里面的证书"),
    ("SSL_CERT_FILE", "Codex、Python 等程序会改用它指定的证书"),
    ("SSL_CERT_DIR", "Codex、Python 等程序会改用它指定的证书"),
    ("REQUESTS_CA_BUNDLE", "Python 程序会改用它指定的证书"),
    ("CURL_CA_BUNDLE", "curl 和 Python 程序会改用它指定的证书"),
    ("PIP_CERT", "pip 会改用它指定的证书"),
    ("GIT_SSL_CAINFO", "Git 会改用它指定的证书"),
    ("CODEX_CA_CERTIFICATE", "Codex 会改用它指定的证书"),
];
/// 中转工具常留下的模型名，账号自己的服务里没有
const MODELS: [&str; 8] = [
    "ANTHROPIC_MODEL",
    "ANTHROPIC_DEFAULT_MODEL",
    "ANTHROPIC_DEFAULT_FABLE_MODEL",
    "ANTHROPIC_DEFAULT_OPUS_MODEL",
    "ANTHROPIC_DEFAULT_SONNET_MODEL",
    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
    "ANTHROPIC_SMALL_FAST_MODEL",
    "CLAUDE_CODE_SUBAGENT_MODEL",
];
/// 官方的模型除了 `claude-` 开头的，还能写这些简称
const ALIASES: [&str; 8] = [
    "default", "best", "inherit", "fable", "opus", "sonnet", "haiku", "opusplan",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    User,
    Machine,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Found {
    pub name: &'static str,
    /// 存在 Windows 哪里。都没有的是启动配置或者打开它的程序设的
    pub places: Vec<Place>,
    pub effect: &'static str,
}

/// `var` 读现在的变量，`saved` 读 Windows 里存着的
pub fn check(
    var: impl Fn(&str) -> Option<String>,
    saved: impl Fn(Place, &str) -> Option<String>,
) -> Vec<Found> {
    let var = |name: &str| var(name).filter(|value| !value.trim().is_empty());
    let mut found = vec![];
    let mut add = |name, effect| {
        let now = var(name);
        let places = [Place::User, Place::Machine];
        let same = |place: &Place| saved(*place, name) == now;
        found.push(Found {
            name,
            places: places.into_iter().filter(same).collect(),
            effect,
        });
    };
    // Node.js 只认 0
    if var(NODE_TLS).as_deref() == Some("0") {
        add(NODE_TLS, "Node.js 程序不校验证书，连到冒充的网站也发现不了");
    }
    // Git 不看值，设了就算
    if var("GIT_SSL_NO_VERIFY").is_some() {
        add(
            "GIT_SSL_NO_VERIFY",
            "Git 不校验证书，连到冒充的网站也发现不了",
        );
    }
    if var("npm_config_strict_ssl").is_some_and(|value| value.trim() == "false") {
        add(
            "npm_config_strict_ssl",
            "npm 不校验证书，连到冒充的网站也发现不了",
        );
    }
    for (name, effect) in CERTIFICATES {
        // conda 每次激活都会设成它自带的证书，不是留下的
        let conda = name.strip_prefix("SSL_CERT_");
        let conda = conda.map(|kind| format!("__CONDA_OPENSSL_CERT_{kind}_SET"));
        if var(name).is_some() && conda.and_then(|mark| var(&mark)).is_none() {
            add(name, effect);
        }
    }
    if let Some(effect) = var("NODE_OPTIONS").and_then(|value| node_options(&value)) {
        add("NODE_OPTIONS", effect);
    }
    for name in MODELS {
        if var(name).is_some_and(|value| !is_official(&value)) {
            add(
                name,
                "Claude Code 会用它指定的模型，账号里没有这个模型就会报错",
            );
        }
    }
    found
}

/// 只看会加载别的代码和改证书来源的，调内存这类不提
fn node_options(value: &str) -> Option<&'static str> {
    let flags: Vec<String> = value
        .split_whitespace()
        .map(|item| item.trim_matches('"').split('=').next().unwrap_or_default())
        // Node.js 里横线和下划线一样
        .map(|flag| flag.replace('_', "-"))
        .collect();
    let has = |names: &[&str]| flags.iter().any(|flag| names.contains(&flag.as_str()));
    if has(&[
        "-r",
        "--require",
        "--import",
        "--loader",
        "--experimental-loader",
    ]) {
        return Some("Node.js 程序启动时会先运行它指定的代码");
    }
    has(&["--use-openssl-ca", "--use-system-ca"]).then_some("Node.js 程序会改变信任哪些证书")
}

fn is_official(model: &str) -> bool {
    let model = model.trim().to_ascii_lowercase();
    // 后面可以写上下文长度，例如 `opus[1m]`
    let model = model.split('[').next().unwrap_or_default();
    model.starts_with("claude-") || ALIASES.contains(&model)
}

/// 出现提示符前打印的提醒
pub fn text(found: &[Found]) -> Option<String> {
    if found.is_empty() {
        return None;
    }
    let mut text =
        String::from("这些环境变量在这里也生效，IOSwitch 没有改。不是自己要用的，请删掉：");
    for Found {
        name,
        places,
        effect,
    } in found
    {
        let place = match places[..] {
            [] => "启动配置或打开终端的程序设的",
            [Place::User] => "用户变量",
            [Place::Machine] => "系统变量",
            _ => "用户变量和系统变量",
        };
        text.push_str(&format!("\n  {name}（{place}）  {effect}"));
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    type Vars<'a> = &'a [(&'a str, &'a str)];

    fn look(vars: Vars, user: Vars, machine: Vars) -> Vec<Found> {
        let get = |vars: Vars, name: &str| {
            let found = vars.iter().find(|(key, _)| *key == name);
            found.map(|(_, value)| value.to_string())
        };
        check(
            |name| get(vars, name),
            |place, name| match place {
                Place::User => get(user, name),
                Place::Machine => get(machine, name),
            },
        )
    }

    fn names(vars: Vars) -> Vec<&'static str> {
        look(vars, &[], &[]).iter().map(|one| one.name).collect()
    }

    #[test]
    fn harmless_values_are_not_mentioned() {
        let fine = [
            (NODE_TLS, "1"),
            ("npm_config_strict_ssl", "true"),
            ("NODE_EXTRA_CA_CERTS", ""),
            (
                "NODE_OPTIONS",
                "--max-old-space-size=8192 --no-warnings --dns-result-order=ipv4first",
            ),
            ("ANTHROPIC_MODEL", "opus[1m]"),
            ("ANTHROPIC_DEFAULT_HAIKU_MODEL", "claude-haiku-4-5"),
            ("SSL_CERT_FILE", r"C:\conda\Library\ssl\cacert.pem"),
            ("__CONDA_OPENSSL_CERT_FILE_SET", "1"),
            ("JAVA_HOME", r"C:\jdk"),
        ];
        assert_eq!(names(&fine), [""; 0]);
        assert_eq!(text(&[]), None);
    }

    #[test]
    fn risky_values_are_found() {
        let risky = [
            (NODE_TLS, "0"),
            ("GIT_SSL_NO_VERIFY", "1"),
            ("npm_config_strict_ssl", "false"),
            ("SSL_CERT_FILE", r"C:\ca.pem"),
            ("NODE_OPTIONS", "--max-old-space-size=8192 --use_openssl_ca"),
            ("ANTHROPIC_MODEL", "glm-4.6"),
        ];
        assert_eq!(names(&risky), risky.map(|(name, _)| name));
        for value in [
            r#"--require "C:\a b\hook.js""#,
            "-r ./x.js",
            "--import=x",
            "--experimental-loader x",
        ] {
            assert_eq!(names(&[("NODE_OPTIONS", value)]), ["NODE_OPTIONS"]);
        }
    }

    /// 启动配置改成了别的值，就不能说是 Windows 里存的那个
    #[test]
    fn the_source_is_where_the_same_value_is_saved() {
        let now = [
            (NODE_TLS, "0"),
            ("NODE_EXTRA_CA_CERTS", r"C:\a-secret.pem"),
            ("SSL_CERT_FILE", r"C:\b-secret.pem"),
            ("PIP_CERT", r"C:\c-secret.pem"),
        ];
        let user = [(NODE_TLS, "0"), ("SSL_CERT_FILE", r"C:\old.pem"), now[3]];
        let found = look(&now, &user, &now[1..2]);
        let places: Vec<_> = found.iter().map(|one| one.places.clone()).collect();
        assert_eq!(
            places,
            [
                vec![Place::User],
                vec![Place::Machine],
                vec![],
                vec![Place::User]
            ]
        );
        let shown = text(&found).unwrap();
        for part in [
            "NODE_TLS_REJECT_UNAUTHORIZED（用户变量）",
            "NODE_EXTRA_CA_CERTS（系统变量）",
            "SSL_CERT_FILE（启动配置或打开终端的程序设的）",
        ] {
            assert!(shown.contains(part), "{shown}");
        }
        assert!(!shown.contains("secret"), "{shown}");
        let both = look(&now[..1], &user, &now[..1]);
        assert!(text(&both).unwrap().contains("用户变量和系统变量"));
    }
}
