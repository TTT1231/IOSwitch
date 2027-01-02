//! hosts 文件里改写了哪些平台的域名。内核也读这个文件，所以从 IOSwitch 打开的应用一样会连到写的 IP：
//! 写本机的直接连本机，写公网的由节点去连。

use std::{
    fs, io,
    net::IpAddr,
    path::{Path, PathBuf},
};

use ioswitch_terminal::claude_policy;
use serde::Serialize;

/// 连同子域名一起看，Claude 的另外用 `claude_policy::DOMAINS`
const SITES: [&str; 5] = [
    "openai.com",
    "chatgpt.com",
    "oaistatic.com",
    "oaiusercontent.com",
    "antigravity.google",
];

/// Google 只看登录和 Gemini 用到的：去广告的 hosts 常写 `google.com` 下面的广告域名，不能算进来
const GOOGLE: [&str; 10] = [
    "google.com",
    "www.google.com",
    "accounts.google.com",
    "gemini.google.com",
    "aistudio.google.com",
    "www.googleapis.com",
    "oauth2.googleapis.com",
    "generativelanguage.googleapis.com",
    "cloudcode-pa.googleapis.com",
    "daily-cloudcode-pa.googleapis.com",
];

/// 改写了一个域名的一行
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Mapping {
    pub domain: String,
    pub ip: IpAddr,
    /// 从 1 开始
    pub line: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Hosts {
    /// 文件在哪，界面告诉用户去改哪个文件
    pub file: PathBuf,
    /// 按行的先后
    pub mappings: Vec<Mapping>,
    /// 文件在，但读不了
    pub unreadable: bool,
}

/// Windows 的 hosts 文件
pub fn system_file() -> PathBuf {
    PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()))
        .join(r"System32\drivers\etc\hosts")
}

pub fn read(file: &Path) -> Hosts {
    let (mappings, unreadable) = match fs::read(file) {
        // 注释可能是 GBK 的
        Ok(bytes) => (parse(&String::from_utf8_lossy(&bytes)), false),
        Err(error) => (vec![], error.kind() != io::ErrorKind::NotFound),
    };
    Hosts {
        file: file.into(),
        mappings,
        unreadable,
    }
}

fn parse(text: &str) -> Vec<Mapping> {
    let text = text.trim_start_matches('\u{feff}');
    let mut found = vec![];
    for (index, line) in text.lines().enumerate() {
        let mut words = line.split('#').next().unwrap_or("").split_whitespace();
        let Some(ip) = words.next().and_then(|ip| ip.parse::<IpAddr>().ok()) else {
            continue;
        };
        for name in words {
            let domain = name.trim_end_matches('.').to_ascii_lowercase();
            if watched(&domain) {
                found.push(Mapping {
                    domain,
                    ip,
                    line: index + 1,
                });
            }
        }
    }
    found
}

fn watched(domain: &str) -> bool {
    let within = |site: &&str| {
        domain
            .strip_suffix(*site)
            .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
    };
    GOOGLE.contains(&domain) || SITES.iter().chain(&claude_policy::DOMAINS).any(within)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(text: &str) -> Vec<(String, String, usize)> {
        parse(text)
            .into_iter()
            .map(|m| (m.domain, m.ip.to_string(), m.line))
            .collect()
    }

    #[test]
    fn mappings_carry_domain_ip_and_line() {
        let text = "\u{feff}127.0.0.1 claude.ai\r\n\
            # 0.0.0.0 chatgpt.com\r\n\
            \r\n\
            \t0.0.0.0\tlocal.test API.OpenAI.com. chatgpt.com # claude.com\r\n\
            ::1 accounts.google.com\r\n\
            claude.ai 127.0.0.1\r\n";
        let row = |domain: &str, ip: &str, line| (domain.to_string(), ip.to_string(), line);
        assert_eq!(
            found(text),
            [
                row("claude.ai", "127.0.0.1", 1),
                row("api.openai.com", "0.0.0.0", 4),
                row("chatgpt.com", "0.0.0.0", 4),
                row("accounts.google.com", "::1", 5),
            ]
        );
    }

    #[test]
    fn other_domains_are_left_out() {
        for domain in [
            "localhost",
            "notclaude.ai",
            "claude.ai.example.com",
            "adservice.google.com",
            "host.docker.internal",
        ] {
            assert_eq!(found(&format!("127.0.0.1 {domain}")), [], "{domain}");
        }
    }

    #[test]
    fn comments_in_other_encodings_do_not_hide_mappings() {
        let dir = std::env::temp_dir().join(format!("ioswitch-hosts-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("hosts");
        // “代理”的 GBK 编码
        fs::write(&file, b"# \xb4\xfa\xc0\xed\n127.0.0.1 claude.ai\n").unwrap();
        let hosts = read(&file);
        assert_eq!(hosts.mappings[0].line, 2);
        assert!(!hosts.unreadable);
        assert!(!read(&dir.join("missing")).unreadable, "没有文件就是没改写");
        assert!(read(&dir).unreadable, "读不了要说明");
        fs::remove_dir_all(&dir).unwrap();
    }
}
