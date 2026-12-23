//! Claude Code 的 settings.json 里能设环境变量，会盖过终端里的档案代理，也没有环境变量能盖回来，
//! 只有命令行的 `--settings` 优先于它。`cli/claude` 里放了同名的程序，排在 PATH 前面：
//! 设置里提到代理时加上这个参数，再启动用户原来的 claude。用户的设置不改。
//! 这里只算参数，不启动进程；命令行的 `claude` 模块负责执行。

use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
};

use serde_json::{Map, Value, json};

use crate::{
    env::{NO_PROXY, proxy_url},
    ssh::other_dirs,
};

pub const NAME: &str = "claude";
const FLAG: &str = "--settings";
/// 这些子命令只认写在第一个的，前面加了参数就当成提问，或者拒绝启动
const FIRST_ONLY: [&str; 10] = [
    "attach",
    "daemon",
    "logs",
    "ps",
    "rc",
    "remote-control",
    "respawn",
    "rm",
    "self-hosted-runner",
    "stop",
];

/// `cli/claude`，和 ioswitch.exe 放在一起
pub fn dir(cli: &Path) -> PathBuf {
    cli.with_file_name(NAME)
}

/// 用户自己的 claude：PATH 里除了 `skip` 之外的第一个，再看官方安装程序放的位置。
/// npm 装的优先直接用里面的 exe，经过 cmd 会改坏带换行和引号的参数
pub fn find(path: &OsStr, home: &OsStr, skip: &Path) -> Option<PathBuf> {
    const FILES: [&str; 3] = [
        "claude.exe",
        r"node_modules\@anthropic-ai\claude-code\bin\claude.exe",
        "claude.cmd",
    ];
    other_dirs(path, skip)
        .chain(Some(Path::new(home).join(r".local\bin")).filter(|dir| dir.is_absolute()))
        .flat_map(|dir| FILES.map(|file| dir.join(file)))
        .find(|program| program.is_file())
}

fn value<'a>(env: &'a [(OsString, OsString)], name: &str) -> &'a OsStr {
    env.iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map_or(OsStr::new(""), |(_, value)| value)
}

/// 装了 Claude Code 就把 `cli/claude` 放到 PATH 最前。没装时不放，免得看起来像装了
pub fn attach(env: &mut Vec<(OsString, OsString)>, dir: &Path) {
    let path = value(env, "PATH").to_owned();
    if !dir.join("claude.exe").is_file()
        || std::env::split_paths(&path).any(|item| item == dir)
        || find(&path, value(env, "USERPROFILE"), dir).is_none()
    {
        return;
    }
    let mut front = dir.as_os_str().to_owned();
    front.push(";");
    front.push(path);
    env.retain(|(key, _)| !key.eq_ignore_ascii_case("PATH"));
    env.push(("PATH".into(), front));
}

/// 会给 Claude Code 设环境变量的文件：用户的，以及当前目录里项目的。实测它不找上级目录
pub fn settings(config: &Path, cwd: &Path) -> [PathBuf; 3] {
    let project = cwd.join(".claude");
    [
        config.join("settings.json"),
        project.join("settings.json"),
        project.join("settings.local.json"),
    ]
}

/// 提到代理就算，不管写在哪一项。多加一次参数没有坏处
pub fn mentions_proxy(text: &str) -> bool {
    text.to_ascii_lowercase().contains("_proxy")
}

/// 加了参数会失灵的子命令，只能提醒
pub fn unsupported(args: &[OsString]) -> bool {
    args.first()
        .is_some_and(|arg| FIRST_ONLY.iter().any(|name| arg == name))
}

/// 加上档案代理的参数。用户自己也给了 `--settings` 时合并成一份，Claude Code 只认最后一个。
/// `read` 读用户给的文件，读不了时原样交给 Claude Code，由它报错
pub fn plan(
    args: &[OsString],
    port: u16,
    read: impl Fn(&str) -> Option<String>,
) -> Option<Vec<OsString>> {
    let mut kept = vec![];
    let mut own = None;
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        let text = arg.to_string_lossy();
        if text == "--" {
            kept.push(arg.clone());
            kept.extend(rest.cloned());
            break;
        }
        if text == FLAG {
            own = rest
                .next()
                .map(|value| value.to_string_lossy().into_owned());
        } else if let Some(value) = text.strip_prefix(FLAG).and_then(|x| x.strip_prefix('=')) {
            own = Some(value.to_string());
        } else {
            kept.push(arg.clone());
        }
    }
    let mut settings = match own {
        None => Map::new(),
        Some(own) => {
            let text = if own.trim_start().starts_with('{') {
                own
            } else {
                read(&own)?
            };
            match serde_json::from_str(&text) {
                Ok(Value::Object(settings)) => settings,
                _ => return None,
            }
        }
    };
    let env = settings.entry("env").or_insert_with(|| json!({}));
    let env = env.as_object_mut()?;
    // 用户可能写了别的大小写，Windows 上后写的盖过先写的
    env.retain(|key, _| {
        !["http_proxy", "https_proxy", "no_proxy"]
            .iter()
            .any(|name| key.eq_ignore_ascii_case(name))
    });
    for (name, value) in [
        ("http_proxy", proxy_url(port)),
        ("https_proxy", proxy_url(port)),
        ("no_proxy", NO_PROXY.into()),
    ] {
        env.insert(name.into(), value.clone().into());
        env.insert(name.to_uppercase(), value.into());
    }
    let mut all = vec![FLAG.into(), Value::Object(settings).to_string().into()];
    all.extend(kept);
    Some(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(items: &[&str]) -> Vec<OsString> {
        items.iter().map(Into::into).collect()
    }

    fn parsed(args: &[OsString]) -> Value {
        assert_eq!(args[0], FLAG);
        serde_json::from_str(args[1].to_str().unwrap()).unwrap()
    }

    #[test]
    fn profile_proxy_is_added_in_every_spelling() {
        let all = plan(&args(&["-p", "你好 \"x\""]), 7890, |_| None).unwrap();
        assert_eq!(all[2..], args(&["-p", "你好 \"x\""]));
        let env = &parsed(&all)["env"];
        for name in ["http_proxy", "HTTPS_PROXY", "HTTP_PROXY", "https_proxy"] {
            assert_eq!(env[name], "http://127.0.0.1:7890", "{name}");
        }
        assert_eq!(env["NO_PROXY"], NO_PROXY);
    }

    #[test]
    fn own_settings_are_merged() {
        let own = r#"{"model":"opus","env":{"A":"1","Https_Proxy":"http://10.0.0.1:1"}}"#;
        let file = |path: &str| (path == "own.json").then(|| own.to_string());
        for given in [
            args(&["--settings", own, "-p", "x"]),
            args(&["-p", "x", "--settings=own.json"]),
        ] {
            let all = plan(&given, 7890, file).unwrap();
            assert_eq!(all[2..], args(&["-p", "x"]));
            let settings = parsed(&all);
            assert_eq!(settings["model"], "opus");
            assert_eq!(settings["env"]["A"], "1");
            assert_eq!(settings["env"]["https_proxy"], "http://127.0.0.1:7890");
            assert!(settings["env"].get("Https_Proxy").is_none());
        }
        assert!(plan(&args(&["--settings", "missing.json"]), 7890, file).is_none());
        // `--` 后面是给别的程序的参数
        let mcp = args(&["mcp", "add", "x", "--", "run", "--settings", "y"]);
        assert_eq!(plan(&mcp, 7890, file).unwrap()[2..], mcp);
    }

    #[test]
    fn some_commands_must_come_first() {
        assert!(unsupported(&args(&["remote-control", "--name", "x"])));
        for fine in [&[][..], &["-p", "logs"], &["auth", "login"], &["修复 bug"]] {
            assert!(!unsupported(&args(fine)), "{fine:?}");
        }
    }

    #[test]
    fn attaches_only_when_claude_is_installed() {
        let root = std::env::temp_dir().join(format!("ioswitch-claude-{}", std::process::id()));
        let (own, user) = (root.join("claude"), root.join("npm"));
        let nested = user.join(r"node_modules\@anthropic-ai\claude-code\bin");
        for dir in [&own, &nested] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(own.join("claude.exe"), "").unwrap();
        let home = root.join("home");
        let base: Vec<(OsString, OsString)> = vec![
            ("Path".into(), user.clone().into()),
            ("USERPROFILE".into(), home.clone().into()),
        ];
        let mut env = base.clone();
        attach(&mut env, &own);
        assert_eq!(env, base, "没装时也放进了 PATH");

        std::fs::write(user.join("claude.cmd"), "").unwrap();
        attach(&mut env, &own);
        let path = value(&env, "PATH").to_owned();
        let dirs: Vec<_> = std::env::split_paths(&path).collect();
        assert_eq!(dirs, [own.clone(), user.clone()]);
        let once = env.clone();
        attach(&mut env, &own);
        assert_eq!(env, once, "嵌套时越加越多");

        let found = || find(&path, home.as_os_str(), &own).unwrap();
        assert_eq!(found(), user.join("claude.cmd"));
        std::fs::write(nested.join("claude.exe"), "").unwrap();
        assert_eq!(found(), nested.join("claude.exe"));
        let _ = std::fs::remove_dir_all(root);
    }
}
