//! 真实业务命令只在 ioswitch 的受管 PowerShell 里执行，附着模式核对原进程链。
use crate::{
    evidence::{check_listener, dns_evidence, udp_evidence},
    terminal,
    verdict::Verdict::{self, *},
};
use ioswitch_desktop_lib::network::{
    CommandOutput, Connection, Endpoint, Manager,
    observe::{dns_cache_snapshot, profile_request},
    run_observed,
};
use serde_json::json;
use std::{
    fs,
    io::{Read, Seek, SeekFrom, Write},
    net::Ipv4Addr,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};

const IP: &str = "api.ipify.org";
pub const BASIC: &[&str] = &[
    "curl",
    "child",
    "git-query",
    "npm-query",
    "python",
    "fetch",
    "https",
    "powershell",
];
pub const SMOKE: &[&str] = &["env", "explicit", "curl", "child", "clone", "npm"];
pub const EXTRA: &[&str] = &[
    "git-query",
    "npm-query",
    "python",
    "fetch",
    "https",
    "powershell",
    "cmd",
    "job",
    "pnpm",
    "pip",
];

fn hosts(case: &str) -> &'static [&'static str] {
    match case {
        "env" => &[],
        "git-query" | "clone" => &["github.com"],
        "npm-query" | "npm" | "pnpm" => &["registry.npmjs.org"],
        "pip" => &["pypi.org", "files.pythonhosted.org"],
        _ => &[IP],
    }
}

pub struct Shell<'a> {
    pub pwsh: &'a Path,
    pub at: Endpoint,
    pub exit: Ipv4Addr,
    pub log: &'a Path,
    pub manager: Option<&'a Manager>,
}

#[derive(serde::Serialize, Default)]
struct Evidence {
    code: Option<i32>,
    routes: Vec<String>,
    dns: Option<String>,
    udp: Option<String>,
}

pub struct Report {
    pub work: PathBuf,
    /// 线路由本机模拟。终端和报告的每条结果都要标明。
    pub simulated: bool,
    file: fs::File,
    passed: usize,
    failed: usize,
    missing: usize,
}

impl Report {
    pub fn new(work: PathBuf, file: fs::File) -> Self {
        Self {
            work,
            simulated: false,
            file,
            passed: 0,
            failed: 0,
            missing: 0,
        }
    }

    fn record(&mut self, name: &str, verdict: Verdict, reason: &str, details: serde_json::Value) {
        let mark = if self.simulated { "（模拟）" } else { "" };
        println!("{}{mark}  {name}  {reason}", verdict.label());
        match verdict {
            Passed => self.passed += 1,
            Failed => self.failed += 1,
            Unexecuted => self.missing += 1,
        }
        let entry = json!({
            "case": name, "status": verdict, "simulated": self.simulated, "reason": reason, "details": details,
            "timestamp_ms": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis()
        });
        if writeln!(self.file, "{entry}").is_err() {
            eprintln!("失败  无法写入验收报告");
            self.failed += 1;
        }
    }

    pub fn step(&mut self, name: &str, verdict: Verdict, reason: &str) {
        self.record(name, verdict, reason, serde_json::Value::Null);
    }

    pub fn result(&self) -> Verdict {
        println!(
            "{}通过 {}，失败 {}，未执行 {}",
            if self.simulated {
                "模拟线路："
            } else {
                ""
            },
            self.passed,
            self.failed,
            self.missing
        );
        if self.failed > 0 {
            Failed
        } else if self.missing > 0 || self.passed == 0 {
            Unexecuted
        } else {
            Passed
        }
    }

    pub fn check(&mut self, shell: &Shell<'_>, phase: &str, case: &str) -> Verdict {
        let started = Instant::now();
        let mut evidence = Evidence::default();
        let dir = self.work.join(format!(
            "client-{}",
            self.passed + self.failed + self.missing
        ));
        let (verdict, reason) = match fs::create_dir(&dir) {
            Ok(()) => {
                let outcome = shell.request(case, &dir, &mut evidence);
                if fs::remove_dir_all(&dir).is_err() {
                    (Failed, "未能清理下载目录".to_string())
                } else {
                    outcome
                }
            }
            Err(_) => (Unexecuted, "无法创建临时工作目录".to_string()),
        };
        self.record(
            &format!("{phase}/{case}"),
            verdict,
            &reason,
            json!({
                "endpoint": shell.at,
                "duration_ms": started.elapsed().as_millis(),
                "evidence": evidence
            }),
        );
        verdict
    }
}

impl Shell<'_> {
    #[cfg(feature = "desktop-e2e")]
    pub fn probe(&self, dir: &Path) -> (Verdict, String) {
        self.request("curl", dir, &mut Evidence::default())
    }

    fn active(&self) -> bool {
        if let Some(manager) = self.manager {
            manager.state().endpoint == Some(self.at)
        } else {
            terminal().is_ok_and(|inspection| inspection.at == self.at)
        }
    }

    fn run(&self, case: &str, dir: &Path) -> Result<CommandOutput, ()> {
        let work = dir.to_string_lossy().replace('\'', "''");
        let command = format!(
            "$case='{case}'\n$work='{work}'\n$listener='http://127.0.0.1:{}'\n{}",
            self.at.proxy_port,
            include_str!("client.ps1")
        );
        let args = ["-NoProfile", "-NonInteractive", "-Command", &command].map(String::from);
        let timeout = Duration::from_secs(75);
        if let Some(manager) = self.manager {
            manager
                .run_command(self.pwsh.to_str().ok_or(())?, &args, timeout)
                .map_err(|_| ())
        } else {
            let mut cmd = Command::new(self.pwsh);
            cmd.args(args);
            run_observed(cmd, timeout, || true).map_err(|_| ())
        }
    }

    fn request(&self, case: &str, dir: &Path, evidence: &mut Evidence) -> (Verdict, String) {
        if !self.active() {
            return (Failed, "档案或内核已变化".into());
        }
        let targets = hosts(case);
        let before = (!targets.is_empty()).then(|| dns_cache_snapshot(self.pwsh));
        let offset = fs::metadata(self.log).map(|m| m.len());
        let Ok(out) = self.run(case, dir) else {
            return (Failed, "命令启动失败、超时或档案停止".into());
        };
        evidence.code = out.code;
        if let Some(before) = before {
            let domains = targets.iter().map(|s| s.to_string()).collect::<Vec<_>>();
            evidence.dns = Some(dns_evidence(
                &domains,
                &before,
                &dns_cache_snapshot(self.pwsh),
            ));
            evidence.udp = Some(udp_evidence(&out.udp));
        }
        if !self.active() {
            return (Failed, "命令运行时档案或内核已变化".into());
        }
        if out.code == Some(2) {
            return (Unexecuted, "缺少命令或依赖".into());
        }
        if out.code == Some(3) {
            return (Failed, "PowerShell 代理环境与受管入口不符".into());
        }
        let expected = if case == "offline" {
            "blocked".into()
        } else if targets == [IP] {
            self.exit.to_string()
        } else {
            "ok".into()
        };
        if out.code != Some(0) {
            return (
                Failed,
                format!("命令失败，退出码 {}", out.code.unwrap_or(-1)),
            );
        }
        if out.stdout.trim() != expected {
            return (Failed, "出口或命令响应不符".into());
        }
        if targets.is_empty() {
            return (Passed, "代理环境正确".into());
        }
        let Ok(rows) = out.connections else {
            return (Unexecuted, "TCP 采样不可用".into());
        };
        if rows.is_empty() {
            return (Unexecuted, "缺少本次进程树的 TCP 样本".into());
        }
        let rows = match check_listener(rows, Some(self.at)) {
            Ok(rows) => rows,
            Err(reason) => return (Failed, reason),
        };
        let Ok(offset) = offset else {
            return (Unexecuted, "缺少内核日志起始位置".into());
        };
        let until = Instant::now() + Duration::from_secs(3);
        loop {
            let log = read_log(self.log, offset).unwrap_or_default();
            evidence.routes.clear();
            for host in targets {
                match request_route(&log, host, &rows, case == "offline") {
                    Ok(Some(line)) => evidence.routes.push(line),
                    Ok(None) => (),
                    Err(reason) => return (Failed, reason.into()),
                }
            }
            if evidence.routes.len() == targets.len() {
                return (Passed, evidence.routes.join("，"));
            }
            if Instant::now() >= until {
                return (
                    Unexecuted,
                    "缺少匹配本次源端口和目标的 profile-proxy 日志".into(),
                );
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
}

fn request_route(
    log: &str,
    host: &str,
    rows: &[Connection],
    offline: bool,
) -> Result<Option<String>, &'static str> {
    let mut rejected = None;
    for row in rows {
        let key = format!("127.0.0.1:{} --> {host}:443 ", row.local_port);
        for line in log.lines().filter(|s| s.contains(&key)) {
            if let Some((_, route)) = line.trim_end_matches('"').split_once(" using ")
                && !ioswitch_desktop_lib::network::observe::is_profile_proxy(route)
            {
                return Err("本次连接出现了档案之外的线路");
            }
            if line.contains("[TCP] dial profile-proxy ") {
                rejected = Some(*row);
            }
        }
    }
    let (row, suffix) = if offline {
        (rejected, " 连接失败")
    } else {
        (profile_request(log, host, rows).map(|(row, _)| row), "")
    };
    Ok(row.map(|r| {
        format!(
            "PID {} 源端口 {} → {} → {host} → profile-proxy{suffix}",
            r.pid, r.local_port, r.peer
        )
    }))
}

fn read_log(path: &Path, offset: u64) -> std::io::Result<String> {
    let mut log = fs::File::open(path)?;
    if log.metadata()?.len() >= offset {
        log.seek(SeekFrom::Start(offset))?;
    }
    let mut bytes = Vec::new();
    log.read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn full_suite_adds_every_terminal_check_once() {
        let all: HashSet<_> = SMOKE.iter().chain(EXTRA).copied().collect();
        assert_eq!(all.len(), SMOKE.len() + EXTRA.len());
        assert!(BASIC.iter().all(|name| all.contains(name)));
        assert!(all.contains("explicit"));
        for case in all {
            assert!(include_str!("client.ps1").contains(&format!("'{case}'")));
        }
    }

    #[test]
    fn both_download_hosts_and_the_failed_relay_need_their_own_evidence() {
        let rows = [Connection {
            pid: 10,
            local_port: 45001,
            peer: "127.0.0.1:42000".parse().unwrap(),
        }];
        let log = "[TCP] 127.0.0.1:45001 --> pypi.org:443 match Match using profile-proxy";
        let targets = hosts("pip");
        assert_eq!(targets.len(), 2);
        assert!(
            request_route(log, targets[0], &rows, false)
                .unwrap()
                .is_some()
        );
        assert!(
            request_route(log, targets[1], &rows, false)
                .unwrap()
                .is_none()
        );
        assert!(
            request_route(
                &log.replace("profile-proxy", "DIRECT"),
                targets[0],
                &rows,
                false
            )
            .is_err()
        );
        assert!(
            request_route(log, targets[0], &rows, true)
                .unwrap()
                .is_none()
        );
        let failure = "[TCP] dial profile-proxy (match Match/) 127.0.0.1:45001 --> pypi.org:443 error: closed";
        assert!(
            request_route(failure, targets[0], &rows, true)
                .unwrap()
                .is_some()
        );
        assert!(
            request_route(&failure.replace("45001", "45002"), targets[0], &rows, true)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn report_preserves_each_result_and_never_passes_missing_evidence() {
        let path = env!("CARGO_MANIFEST_DIR");
        let file = std::env::temp_dir().join(format!(
            "ioswitch-report-{:x}.jsonl",
            getrandom::u64().unwrap()
        ));
        let mut report = Report::new(path.into(), fs::File::create_new(&file).unwrap());
        assert_eq!(report.result(), Unexecuted);
        report.step("一次", Passed, "正常");
        assert_eq!(report.result(), Passed);
        report.step("二次", Unexecuted, "缺少证据");
        assert_eq!(report.result(), Unexecuted);
        report.step("三次", Failed, "线路异常");
        report.step("重跑", Passed, "正常");
        assert_eq!(report.result(), Failed);
        drop(report);
        let text = fs::read_to_string(&file).unwrap();
        fs::remove_file(&file).unwrap();
        let rows: Vec<_> = text
            .lines()
            .map(|s| serde_json::from_str::<serde_json::Value>(s).unwrap())
            .collect();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[1]["status"], "unexecuted");
        assert_eq!(rows[2]["status"], "failed");
    }
}
