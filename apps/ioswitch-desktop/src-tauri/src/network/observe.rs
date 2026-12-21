//! 验收用：读本机 DNS 缓存，从内核日志里找请求走的线路。
//! DNS 缓存只能说明名字解析过，分不出是哪个进程查的。

use std::{os::windows::process::CommandExt, path::Path, process::Command};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use super::Connection;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DnsCacheEntry {
    pub name: String,
    pub ttl: u64,
    pub data: Vec<String>,
}

/// 读取 Windows DNS 缓存，失败时返回原因
pub fn dns_cache_snapshot(powershell: &Path) -> Result<Vec<DnsCacheEntry>, String> {
    let script = "[Console]::OutputEncoding = [Text.Encoding]::UTF8\n\
$ErrorActionPreference = 'Stop'\n\
Get-DnsClientCache | Select-Object Entry, TimeToLive, Data | ConvertTo-Json -Compress -Depth 4";
    let output = Command::new(powershell)
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|error| format!("无法运行 PowerShell 读取 DNS 缓存：{error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            "读取 Windows DNS 缓存失败".into()
        } else {
            stderr
        });
    }
    let text = String::from_utf8_lossy(&output.stdout);
    parse_dns_cache(&text)
}

fn parse_dns_cache(text: &str) -> Result<Vec<DnsCacheEntry>, String> {
    let text = text.trim().trim_start_matches('\u{feff}');
    if text.is_empty() {
        return Ok(vec![]);
    }
    let value: Value = serde_json::from_str(text)
        .map_err(|error| format!("DNS 缓存响应不是有效 JSON：{error}"))?;
    let items: Vec<&Value> = match &value {
        Value::Array(items) => items.iter().collect(),
        Value::Object(_) => vec![&value],
        _ => return Err("DNS 缓存响应格式不对".into()),
    };
    let mut entries = vec![];
    for item in items {
        let Some(name) = item["Entry"].as_str().filter(|name| !name.is_empty()) else {
            continue;
        };
        let ttl = item["TimeToLive"].as_u64().unwrap_or(0);
        let data = match &item["Data"] {
            Value::String(value) => vec![value.clone()],
            Value::Array(values) => values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            _ => vec![],
        };
        entries.push(DnsCacheEntry {
            name: name.trim_end_matches('.').to_ascii_lowercase(),
            ttl,
            data,
        });
    }
    entries.sort_by(|left, right| {
        left.name
            .cmp(&right.name)
            .then_with(|| left.data.cmp(&right.data))
            .then_with(|| right.ttl.cmp(&left.ttl))
    });
    entries.dedup();
    Ok(entries)
}

/// 绑定订阅节点时，Mihomo 在线路名后面加方括号写出当前节点
pub fn is_profile_proxy(route: &str) -> bool {
    if route == "profile-proxy" {
        return true;
    }
    let Some(member) = route
        .strip_prefix("profile-proxy[")
        .and_then(|s| s.strip_suffix(']'))
    else {
        return false;
    };
    !member.trim().is_empty()
        && !matches!(member, "REJECT" | "DIRECT" | "COMPATIBLE" | "PASS")
        && !member.contains("] using ")
}

/// 后台出口探测和别的应用也访问同样的域名，所以按本次命令进程树的源端口认
pub fn profile_request<'a>(
    log: &'a str,
    target: &str,
    rows: &[Connection],
) -> Option<(Connection, &'a str)> {
    rows.iter().find_map(|row| {
        let key = format!(
            "[TCP] 127.0.0.1:{} --> {target}:443 match Match using ",
            row.local_port
        );
        let line = log.lines().rev().find(|line| {
            line.trim_end_matches('"')
                .split_once(&key)
                .is_some_and(|(_, route)| is_profile_proxy(route))
        })?;
        Some((*row, line))
    })
}

#[cfg(test)]
mod attribution {
    use super::*;

    fn connection(peer: &str) -> Connection {
        Connection {
            pid: 42,
            local_port: 51111,
            peer: peer.parse().unwrap(),
        }
    }

    #[test]
    fn background_exit_probe_is_not_a_client_request() {
        let rows = [connection("127.0.0.1:52001")];
        let matched = |line: &str| profile_request(line, "api.ipify.org", &rows).is_some();
        let record = "[TCP] 127.0.0.1:51111 --> api.ipify.org:443 match Match using profile-proxy";
        assert!(matched(record));
        assert!(matched(&format!("{record}[中转 04]")));
        for member in ["DIRECT", "REJECT", "COMPATIBLE", "PASS", ""] {
            assert!(!matched(&format!("{record}[{member}]")));
        }
        assert!(!matched(&format!("{record}[中转 04] using DIRECT")));
        assert!(!matched(&record.replace("51111", "51112")));
        assert!(!matched(
            &record.replace("api.ipify.org", "other.api.ipify.org")
        ));
        assert!(!matched(&record.replace("profile-proxy", "DIRECT")));
        assert!(!matched(
            &record.replace("profile-proxy", "profile-proxy-alt")
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::{DnsCacheEntry, parse_dns_cache};

    #[test]
    fn parses_single_and_multiple_cache_entries() {
        let single = r#"{"Entry":"API.IPIFY.ORG.","TimeToLive":42,"Data":"203.0.113.1"}"#;
        assert_eq!(
            parse_dns_cache(single).unwrap(),
            vec![DnsCacheEntry {
                name: "api.ipify.org".into(),
                ttl: 42,
                data: vec!["203.0.113.1".into()],
            }]
        );

        let multiple = r#"[{"Entry":"a.test","TimeToLive":1,"Data":["192.0.2.1","192.0.2.2"]},{"Entry":"b.test","TimeToLive":0,"Data":null}]"#;
        assert_eq!(parse_dns_cache(multiple).unwrap().len(), 2);
        assert!(parse_dns_cache("").unwrap().is_empty());
        assert!(parse_dns_cache("not json").is_err());
    }
}
