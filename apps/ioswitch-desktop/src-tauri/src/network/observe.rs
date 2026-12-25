//! 验收用：从内核日志里找请求走的线路。

use super::Connection;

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
mod tests {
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
