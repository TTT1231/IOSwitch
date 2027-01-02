//! 验收用：从内核的输出里找请求走的线路。

use std::{
    borrow::Cow,
    fs::File,
    io::{BufRead, BufReader, Write},
    path::Path,
    thread,
    time::{Duration, Instant},
};

use super::{Connection, Endpoint, Error, controller, core_error, forwards};

/// 从管理接口实时接收转发记录，写进 `file`，内核停了就结束。
/// 正式使用时内核的输出不写盘，附着到桌面上验收时用它
pub fn follow(at: Endpoint, secret: &str, file: &Path) -> Result<(), Error> {
    let stream = controller::open(at, Some(secret), "GET", "/logs?level=info", None)?;
    let mut output = File::create(file).map_err(core_error)?;
    thread::spawn(move || {
        for line in BufReader::new(stream).lines().map_while(Result::ok) {
            // 前面几行是响应头
            let Ok(line) = serde_json::from_str::<serde_json::Value>(&line) else {
                continue;
            };
            let text = line["payload"].as_str().unwrap_or_default();
            if text.contains(" --> ") && writeln!(output, "{}", without_program(text)).is_err() {
                return;
            }
        }
    });
    // 内核收到请求后才开始发，之前的收不到。发一个本机请求，看到它的记录才算接上
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        let _ = forwards(at.proxy_port);
        if file.metadata().is_ok_and(|meta| meta.len() > 0) {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(50));
    }
    Err(Error::Core("没有收到内核的转发记录".into()))
}

/// 内核在来源后面写了是哪个程序，例如 `127.0.0.1:51111(curl.exe) --> `。验收只认端口，去掉它
pub(super) fn without_program(line: &str) -> Cow<'_, str> {
    let found = || {
        let (head, rest) = line.split_once(" --> ")?;
        let (at, _) = head
            .strip_suffix(')')?
            .rmatch_indices("127.0.0.1:")
            .next()?;
        let end = at + head[at..].find('(')?;
        Some(format!("{} --> {rest}", &head[..end]))
    };
    found().map_or(Cow::Borrowed(line), Cow::Owned)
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
    fn program_names_are_left_out() {
        for (line, expected) in [
            (
                "[TCP] 127.0.0.1:5(app (1).exe) --> a.test:443 match Match using x",
                "[TCP] 127.0.0.1:5 --> a.test:443 match Match using x",
            ),
            (
                "[TCP] dial x (match Match/) 127.0.0.1:5(curl.exe) --> a.test:443 error: y",
                "[TCP] dial x (match Match/) 127.0.0.1:5 --> a.test:443 error: y",
            ),
            (
                "[TCP] dial x (match Match/) 127.0.0.1:5 --> a.test:443 error: (y)",
                "[TCP] dial x (match Match/) 127.0.0.1:5 --> a.test:443 error: (y)",
            ),
            ("[DNS] x", "[DNS] x"),
        ] {
            assert_eq!(without_program(line), expected);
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
