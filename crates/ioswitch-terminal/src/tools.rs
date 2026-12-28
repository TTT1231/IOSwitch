//! 有的工具先认自己配置文件里的代理，也没有环境变量能盖过去。打开终端时找出来提醒。
//! 能盖过去的在 [`crate::env`]，Claude Code 见 [`crate::claude`]。

use std::path::{Path, PathBuf};

use crate::env::{self, Fit};

/// 配置里指定了别的代理或绕过代理的工具
#[derive(Debug, PartialEq, Eq)]
pub struct Found {
    pub tool: &'static str,
    pub file: PathBuf,
}

/// `var` 读环境变量，`port` 是档案代理的端口
pub fn check(var: impl Fn(&str) -> Option<PathBuf>, port: u16) -> Vec<Found> {
    let dir = |name: &str, below: &str| var(name).map(|dir| dir.join(below));
    let codex = dir("CODEX_HOME", ".env").or_else(|| dir("USERPROFILE", r".codex\.env"));
    // curl 按这个顺序找，只读第一个
    let curl = [
        "CURL_HOME",
        "XDG_CONFIG_HOME",
        "HOME",
        "USERPROFILE",
        "APPDATA",
    ]
    .iter()
    .flat_map(|name| [".curlrc", "_curlrc"].map(|file| dir(name, file)))
    .flatten()
    .find(|file| file.is_file());
    let uv = var("UV_CONFIG_FILE").or_else(|| dir("APPDATA", r"uv\uv.toml"));
    [("Codex", codex), ("curl", curl), ("uv", uv)]
        .into_iter()
        .filter_map(|(tool, file)| {
            let file = file?;
            let text = std::fs::read_to_string(&file).ok()?;
            conflicts(&text, port).then_some(Found { tool, file })
        })
        .collect()
}

/// 敲 `codex` 时换成了别的账号，打开终端时查的不是它的配置，再查一次
pub fn codex(home: &Path, port: u16) -> Vec<Found> {
    check(
        |name| (name == env::CODEX_HOME).then(|| home.to_owned()),
        port,
    )
}

/// 三种文件都是一行一项。认 `HTTPS_PROXY=…`、`proxy = "…"`、`-x …`、`https-proxy = "…"` 这些写法
fn conflicts(text: &str, port: u16) -> bool {
    let entries: Vec<(&str, &str)> = text
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let line = line.strip_prefix("export ").unwrap_or(line);
            let line = line.trim_start_matches('-');
            let at = line.find(|c: char| c == '=' || c == ':' || c.is_whitespace())?;
            let name = match line[..at].to_ascii_lowercase().replace('_', "-").as_str() {
                "http-proxy" => "http_proxy",
                // curl 的 socks5、preproxy 和 proxy 一样，都改走别处
                "https-proxy" | "proxy" | "x" | "preproxy" | "socks4" | "socks4a" | "socks5"
                | "socks5-hostname" => "https_proxy",
                "no-proxy" | "noproxy" => "no_proxy",
                _ => return None,
            };
            let value = line[at..]
                .trim_start_matches(|c: char| c == '=' || c == ':' || c.is_whitespace())
                .trim_matches(['"', '\'', '[', ']']);
            Some((name, value))
        })
        .collect();
    env::assess(&entries, port).fit == Fit::Conflict
}

/// 出现提示符前打印的提醒
pub fn text(found: &[Found]) -> Option<String> {
    if found.is_empty() {
        return None;
    }
    let mut text =
        String::from("这些工具的配置里写了别的代理，在这里也会用它，不走档案。要走档案请删掉：");
    for Found { tool, file } in found {
        text.push_str(&format!("\n  {tool}  {}", file.display()));
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_proxies_are_found_in_each_format() {
        for text in [
            "OPENAI_API_KEY=x\nHTTPS_PROXY=http://127.0.0.1:7897\n",
            "export http_proxy='http://10.0.0.1:1'",
            "NO_PROXY=*",
            "proxy = \"http://127.0.0.1:7897\"",
            "-x 10.0.0.1:1",
            "socks5-hostname=127.0.0.1:1080",
            "noproxy = \"*\"",
            "https-proxy = \"http://127.0.0.1:7897\"",
        ] {
            assert!(conflicts(text, 7890), "{text}");
        }
    }

    #[test]
    fn the_profile_proxy_and_comments_are_fine() {
        for text in [
            "",
            "HTTPS_PROXY=http://127.0.0.1:7890",
            "# proxy = http://10.0.0.1:1",
            "#HTTPS_PROXY=http://10.0.0.1:1",
            "NO_PROXY=localhost",
            "user-agent = \"proxy\"",
            "ALL_PROXY=socks5://10.0.0.1:1",
        ] {
            assert!(!conflicts(text, 7890), "{text}");
        }
    }

    #[test]
    fn files_follow_each_tools_own_lookup() {
        let root = std::env::temp_dir().join(format!("ioswitch-tools-{}", std::process::id()));
        let write = |file: &str, text: &str| {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            path
        };
        let codex = write(r"home\.codex\.env", "HTTPS_PROXY=http://10.0.0.1:1");
        // 先找到的没有代理，curl 就不再看后面的
        write(r"xdg\.curlrc", "silent");
        write(r"home\.curlrc", "proxy = 10.0.0.1:1");
        let uv = write(r"data\uv\uv.toml", "http-proxy = \"http://10.0.0.1:1\"");
        let var = |name: &str| {
            let dir = match name {
                "USERPROFILE" => "home",
                "XDG_CONFIG_HOME" => "xdg",
                "APPDATA" => "data",
                _ => return None,
            };
            Some(root.join(dir))
        };
        let found = check(var, 7890);
        let expected = [("Codex", codex), ("uv", uv)].map(|(tool, file)| Found { tool, file });
        assert_eq!(found, expected);
        assert!(text(&found).unwrap().contains(r".codex\.env"));
        let own = super::codex(&root.join(r"home\.codex"), 7890);
        assert_eq!(own[..], found[..1]);
        assert_eq!(text(&[]), None);
        let _ = std::fs::remove_dir_all(root);
    }
}
