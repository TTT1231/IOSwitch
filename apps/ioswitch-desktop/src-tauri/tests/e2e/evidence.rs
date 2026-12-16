//! 受管终端的请求证据。DNS 缓存和 UDP 端点只作辅助观测。

use ioswitch_desktop_lib::network::{Connection, Endpoint, UdpEndpoint, observe::DnsCacheEntry};
use std::{collections::HashSet, net::Ipv4Addr};

/// 这里只读取 `Get-DnsClientCache` 的结果：它证明某个名字在快照时仍在缓存中，
/// 不是查询日志，也不能单独归因到某个进程；其他进程同样可能写入缓存。
pub fn dns_evidence(
    domains: &[String],
    before: &Result<Vec<DnsCacheEntry>, String>,
    after: &Result<Vec<DnsCacheEntry>, String>,
) -> String {
    match (before, after) {
        (Err(before_error), Err(after_error)) => {
            if before_error == after_error {
                format!("未执行（{before_error}）")
            } else {
                format!("未执行（测试前：{before_error}；测试后：{after_error}）")
            }
        }
        (Err(before_error), Ok(after_entries)) => {
            let mut lines = vec![format!("测试前快照未执行（{before_error}）")];
            for domain in domains {
                lines.push(format!(
                    "目标 {domain}：测试前 未执行；测试后 {}",
                    describe_dns(after_entries, domain)
                ));
            }
            lines.push("新增缓存条目：未执行（缺少测试前缓存快照）".into());
            lines.join("\n")
        }
        (Ok(before_entries), Err(after_error)) => {
            let mut lines = vec![];
            for domain in domains {
                lines.push(format!(
                    "目标 {domain}：测试前 {}；测试后 未执行（{after_error}）",
                    describe_dns(before_entries, domain)
                ));
            }
            lines.push("新增缓存条目：未执行（测试后缓存快照失败）".into());
            lines.join("\n")
        }
        (Ok(before_entries), Ok(after_entries)) => {
            let mut lines = vec![];
            for domain in domains {
                lines.push(format!(
                    "目标 {domain}：测试前 {}；测试后 {}",
                    describe_dns(before_entries, domain),
                    describe_dns(after_entries, domain),
                ));
            }
            lines.push(new_dns_summary(before_entries, after_entries, domains));
            lines.join("\n")
        }
    }
}

fn describe_dns(entries: &[DnsCacheEntry], domain: &str) -> String {
    let mut parts: Vec<String> = vec![];
    for entry in entries.iter().filter(|entry| entry.name == domain) {
        let data = if entry.data.is_empty() {
            "无数据".to_string()
        } else {
            entry.data.join(", ")
        };
        let part = format!("缓存 {data}（TTL {}s）", entry.ttl);
        if !parts.contains(&part) {
            parts.push(part);
        }
    }
    if parts.is_empty() {
        "未观察到".into()
    } else {
        parts.join("；")
    }
}

const MAX_NEW_DNS_ENTRIES: usize = 20;

fn dns_key(entry: &DnsCacheEntry) -> (String, Vec<String>) {
    let mut data = entry.data.clone();
    data.sort();
    (entry.name.clone(), data)
}

fn new_dns_summary(
    before: &[DnsCacheEntry],
    after: &[DnsCacheEntry],
    domains: &[String],
) -> String {
    let known: HashSet<(String, Vec<String>)> = before.iter().map(dns_key).collect();
    let mut seen = HashSet::new();
    let mut added = vec![];
    for entry in after {
        let key = dns_key(entry);
        // TTL 每次快照都会递减，不能把 TTL 变化算作新增条目。
        if known.contains(&key) || !seen.insert(key) {
            continue;
        }
        added.push(entry);
    }
    if added.is_empty() {
        return "新增缓存条目：无".into();
    }
    let total = added.len();
    let mut items: Vec<String> = added
        .iter()
        .take(MAX_NEW_DNS_ENTRIES)
        .map(|entry| {
            let data = if entry.data.is_empty() {
                "无数据".to_string()
            } else {
                entry.data.join(", ")
            };
            let target = if domains.contains(&entry.name) {
                "（目标）"
            } else {
                ""
            };
            format!("{}{target} → {data}（TTL {}s）", entry.name, entry.ttl)
        })
        .collect();
    if total > MAX_NEW_DNS_ENTRIES {
        items.push(format!("… 另有 {} 条未列出", total - MAX_NEW_DNS_ENTRIES));
    }
    format!("新增缓存条目（共 {total} 条）：{}", items.join("；"))
}

/// 把一次命令进程树的 UDP 本地端点整理成证据文本。UDP 无连接，
/// 这里没有远端目标；非回环/通配本地端点只作提示，不改变用例判定。
pub fn udp_evidence(udp: &Result<Vec<UdpEndpoint>, String>) -> String {
    match udp {
        Err(error) => format!("观测失败（{error}）"),
        Ok(rows) if rows.is_empty() => "未观察到进程树中的本地 UDP 端点（不含远端目标）".into(),
        Ok(rows) => {
            let endpoints = rows
                .iter()
                .map(|row| format!("PID {} → {}", row.pid, row.local))
                .collect::<Vec<_>>()
                .join("；");
            let outside: Vec<String> = rows
                .iter()
                .filter(|row| !row.local.ip().is_loopback())
                .map(|row| format!("PID {} → {}", row.pid, row.local))
                .collect();
            let mut lines = vec![format!("本地 UDP 端点（不含远端目标）：{endpoints}")];
            if !outside.is_empty() {
                lines.push(format!(
                    "提示：出现非回环/通配本地 UDP 端点（{}）；UDP 端点没有远端目标，不能据此判断线路或泄露。",
                    outside.join("；")
                ));
            }
            lines.join("\n")
        }
    }
}

/// 这些固定用例只发起外部 HTTPS 请求。出现额外 TCP 对端就不能证明只使用了 Listener。
pub fn check_listener(
    rows: Vec<Connection>,
    endpoint: Option<Endpoint>,
) -> Result<Vec<Connection>, String> {
    let at = endpoint.ok_or("档案已停止")?;
    if rows.is_empty() {
        return Err("没有采集到测试进程的 TCP 连接，无法核对线路".into());
    }
    for row in &rows {
        if row.peer != (Ipv4Addr::LOCALHOST, at.proxy_port).into() {
            let kind = if row.peer.ip().is_loopback() {
                "其他本机端口"
            } else {
                "非回环地址"
            };
            return Err(format!(
                "PID {} 连接了{kind}（端口 {}），请检查工具的代理设置",
                row.pid,
                row.peer.port()
            ));
        }
    }
    Ok(rows)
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
    fn empty_samples_and_extra_peers_cannot_pass() {
        let at = Some(Endpoint {
            proxy_port: 52001,
            controller_port: 52002,
            core_pid: 7,
        });
        let listener = connection("127.0.0.1:52001");
        assert!(check_listener(vec![listener], at).is_ok());
        assert!(check_listener(vec![], at).is_err());
        for other in [
            "127.0.0.1:52002",
            "127.0.0.1:7897",
            "192.0.2.1:443",
            "[2001:db8::1]:443",
        ] {
            assert!(check_listener(vec![listener, connection(other)], at).is_err());
        }
    }
}

#[cfg(test)]
mod observations {
    use super::*;

    fn entry(name: &str, ttl: u64, data: &[&str]) -> DnsCacheEntry {
        DnsCacheEntry {
            name: name.into(),
            ttl,
            data: data.iter().map(|value| (*value).into()).collect(),
        }
    }

    #[test]
    fn dns_evidence_reports_target_cache_and_new_entries() {
        let before: Result<Vec<DnsCacheEntry>, String> = Ok(vec![
            entry("api.ipify.org", 42, &["203.0.113.1"]),
            entry("other.test", 30, &["192.0.2.2"]),
        ]);
        let after: Result<Vec<DnsCacheEntry>, String> = Ok(vec![
            entry("api.ipify.org", 37, &["203.0.113.1"]),
            entry("other.test", 25, &["192.0.2.2"]),
            entry("unexpected.test", 60, &["192.0.2.9"]),
        ]);
        let text = dns_evidence(&["api.ipify.org".into()], &before, &after);
        assert!(text.contains(
            "目标 api.ipify.org：测试前 缓存 203.0.113.1（TTL 42s）；测试后 缓存 203.0.113.1（TTL 37s）"
        ));
        // TTL 递减不算新增；新增条目只来自测试后快照里多出来的名字/数据。
        assert!(text.contains("新增缓存条目（共 1 条）：unexpected.test → 192.0.2.9（TTL 60s）"));
        assert!(!text.contains("other.test"));
    }

    #[test]
    fn dns_evidence_marks_new_target_entry_and_missing_observations() {
        let before: Result<Vec<DnsCacheEntry>, String> = Ok(vec![]);
        let after: Result<Vec<DnsCacheEntry>, String> =
            Ok(vec![entry("api.ipify.org", 55, &["203.0.113.1"])]);
        let text = dns_evidence(&["api.ipify.org".into()], &before, &after);
        assert!(
            text.contains(
                "目标 api.ipify.org：测试前 未观察到；测试后 缓存 203.0.113.1（TTL 55s）"
            )
        );
        assert!(
            text.contains(
                "新增缓存条目（共 1 条）：api.ipify.org（目标） → 203.0.113.1（TTL 55s）"
            )
        );

        let unavailable: Result<Vec<DnsCacheEntry>, String> =
            Err("Get-DnsClientCache 不可用".into());
        assert_eq!(
            dns_evidence(&["api.ipify.org".into()], &unavailable, &unavailable),
            "未执行（Get-DnsClientCache 不可用）"
        );
    }

    #[test]
    fn udp_evidence_lists_local_endpoints_and_hints_non_loopback() {
        let empty: Result<Vec<UdpEndpoint>, String> = Ok(vec![]);
        assert!(udp_evidence(&empty).contains("未观察到"));

        let rows: Result<Vec<UdpEndpoint>, String> = Ok(vec![
            UdpEndpoint {
                pid: 7,
                local: "127.0.0.1:5353".parse().unwrap(),
            },
            UdpEndpoint {
                pid: 8,
                local: "0.0.0.0:5354".parse().unwrap(),
            },
        ]);
        let text = udp_evidence(&rows);
        assert!(text.contains(
            "本地 UDP 端点（不含远端目标）：PID 7 → 127.0.0.1:5353；PID 8 → 0.0.0.0:5354"
        ));
        assert!(text.contains("提示：出现非回环/通配本地 UDP 端点"));

        let failed: Result<Vec<UdpEndpoint>, String> = Err("GetExtendedUdpTable 失败".into());
        assert_eq!(
            udp_evidence(&failed),
            "观测失败（GetExtendedUdpTable 失败）"
        );
    }
}
