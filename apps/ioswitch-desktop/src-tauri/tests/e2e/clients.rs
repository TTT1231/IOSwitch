//! 真实业务命令只在 ioswitch 的受管 PowerShell 里执行，附着模式核对原进程链。
use crate::{
    evidence::{self, Cache, DnsReply, DnsSeen, Fetched, Site, check_listener, udp_evidence},
    terminal,
    verdict::Verdict::{self, *},
};
use ioswitch_desktop_lib::network::{
    CommandOutput, Connection, Endpoint, Manager, ipcheck, observe::profile_request, run_observed,
};
use serde_json::json;
use std::{
    fs,
    io::{Read, Seek, SeekFrom, Write},
    net::{IpAddr, Ipv4Addr},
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
    udp: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stderr: Option<String>,
}

/// 汇总时分开写的三部分。
#[derive(Clone, Copy)]
enum Part {
    Business = 0,
    Ip = 1,
    Dns = 2,
}

pub struct Report {
    pub work: PathBuf,
    /// 线路由本机模拟。终端和报告的每条结果都要标明。
    pub simulated: bool,
    file: fs::File,
    passed: usize,
    failed: usize,
    missing: usize,
    runs: usize,
    parts: [Option<Verdict>; 3],
    checked_phases: Vec<String>,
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
            runs: 0,
            parts: [None; 3],
            checked_phases: vec![],
        }
    }

    fn record(&mut self, name: &str, verdict: Verdict, reason: &str, details: serde_json::Value) {
        self.record_in(Part::Business, name, verdict, reason, details);
    }

    fn record_in(
        &mut self,
        part: Part,
        name: &str,
        verdict: Verdict,
        reason: &str,
        details: serde_json::Value,
    ) {
        let mark = if self.simulated { "（模拟）" } else { "" };
        println!("{}{mark}  {name}  {reason}", verdict.label());
        match verdict {
            Passed => self.passed += 1,
            Failed => self.failed += 1,
            Unexecuted => self.missing += 1,
        }
        let slot = &mut self.parts[part as usize];
        *slot = Some(slot.map_or(verdict, |v| v.worse(verdict)));
        self.write(json!({
            "case": name, "status": verdict, "simulated": self.simulated, "reason": reason, "details": details,
            "timestamp_ms": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis()
        }));
    }

    /// 地区检查的结果取决于第三方检测网站和节点能不能访问它们，和 IOSwitch 无关。
    /// 拿不到数据时只提醒，不算未执行；查到不支持的地区照常算失败。分项汇总仍记为未执行
    fn record_region(
        &mut self,
        part: Part,
        name: &str,
        verdict: Verdict,
        reason: &str,
        details: serde_json::Value,
    ) {
        if verdict != Unexecuted {
            return self.record_in(part, name, verdict, reason, details);
        }
        let slot = &mut self.parts[part as usize];
        *slot = Some(slot.map_or(Unexecuted, |v| v.worse(Unexecuted)));
        self.note(name, &format!("没拿到第三方检测结果：{reason}"), details);
    }

    pub fn step(&mut self, name: &str, verdict: Verdict, reason: &str) {
        self.record(name, verdict, reason, serde_json::Value::Null);
    }

    /// 只提醒，不计入通过、失败、未执行。
    fn note(&mut self, name: &str, text: &str, details: serde_json::Value) {
        println!("提醒  {name}  {text}");
        self.write(json!({ "case": name, "status": "note", "reason": text, "details": details }));
    }

    fn write(&mut self, entry: serde_json::Value) {
        if writeln!(self.file, "{entry}").is_err() {
            eprintln!("失败  无法写入验收报告");
            self.failed += 1;
        }
    }

    /// 分开写业务回归和真实网络验收，避免只看退出码就当成真实线路通过。
    /// 最后一行 JSON 供程序读取，不计入通过、失败、未执行。
    pub fn summary(&mut self, suite: &str) {
        let expected: &[&str] = if suite == "--full" {
            &["主节点", "换节点", "切回原节点"]
        } else {
            &["主节点"]
        };
        // 即使前一轮已失败，也要明确哪些节点根本没测。缺轮只影响对应的网络分项。
        if !self.simulated {
            for &phase in expected {
                if self.checked_phases.iter().any(|p| p == phase) {
                    continue;
                }
                for (part, label) in [(Part::Ip, "出口检测"), (Part::Dns, "DNS 检测")] {
                    self.record_in(
                        part,
                        &format!("{phase}/{label}"),
                        Unexecuted,
                        "流程没有到达本轮检测",
                        serde_json::Value::Null,
                    );
                }
            }
        }
        let business = if suite != "--ip" {
            self.parts[Part::Business as usize].unwrap_or(Unexecuted)
        } else {
            Unexecuted
        };
        let (ip, dns) = if self.simulated {
            (Unexecuted, Unexecuted)
        } else {
            (
                self.parts[Part::Ip as usize].unwrap_or(Unexecuted),
                self.parts[Part::Dns as usize].unwrap_or(Unexecuted),
            )
        };
        let network = if self.simulated {
            Unexecuted
        } else {
            business.worse(ip).worse(dns)
        };
        println!(
            "\n线路类型        {}\n业务回归        {}\n真实出口检测    {}\n真实 DNS 检测   {}\n真实网络验收    {}",
            if self.simulated {
                "模拟线路"
            } else {
                "真实线路"
            },
            business.label(),
            ip.label(),
            dns.label(),
            network.label()
        );
        self.write(json!({
            "simulated": self.simulated,
            "business_regression": business,
            "checked_phases": self.checked_phases,
            "real_ip_check": ip,
            "real_dns_check": dns,
            "real_network_acceptance": network
        }));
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
        self.runs += 1;
        let dir = self.work.join(format!("client-{}", self.runs));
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

    fn run(
        &self,
        case: &str,
        extra: &str,
        dir: &Path,
        timeout: Duration,
    ) -> Result<CommandOutput, ()> {
        let command = script(case, extra, dir, self.at.proxy_port);
        let args = ["-NoProfile", "-NonInteractive", "-Command", &command].map(String::from);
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
        let offset = fs::metadata(self.log).map(|m| m.len());
        let Ok(out) = self.run(case, "", dir, Duration::from_secs(75)) else {
            return (Failed, "命令启动失败、超时或档案停止".into());
        };
        evidence.code = out.code;
        if !targets.is_empty() {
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
            let reason = format!("命令失败，退出码 {}", out.code.unwrap_or(-1));
            evidence.stderr = Some(stderr_tail(&out.stderr)).filter(|s| !s.is_empty());
            // 失败时也核对已经采到的连接和日志，留下证据；有错误线路就写明。
            if let (Ok(rows), Ok(offset)) = (out.connections, offset)
                && !rows.is_empty()
            {
                let rows = match check_listener(rows, Some(self.at)) {
                    Ok(rows) => rows,
                    Err(other) => return (Failed, format!("{reason}；{other}")),
                };
                let log = read_log(self.log, offset).unwrap_or_default();
                for host in targets {
                    match request_route(&log, host, &rows, true) {
                        Ok(Some(line)) => evidence.routes.push(line),
                        Ok(None) => {}
                        Err(other) => return (Failed, format!("{reason}；{other}")),
                    }
                }
            }
            return (Failed, reason);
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

/// 受管 PowerShell 执行的脚本。调用方只传固定用例名、地址和临时工作目录。
fn script(case: &str, extra: &str, dir: &Path, proxy_port: u16) -> String {
    let work = dir.to_string_lossy().replace('\'', "''");
    let extra = extra.replace('\'', "''");
    format!(
        "$case='{case}'\n$work='{work}'\n$extra='{extra}'\n$listener='http://127.0.0.1:{proxy_port}'\n{}",
        include_str!("client.ps1")
    )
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

fn curl_route(
    log: &str,
    host: &str,
    rows: &[Connection],
    port: Option<u16>,
) -> Result<Option<String>, &'static str> {
    // 仍检查整批是否出现错误线路，但成功证据必须来自这次 curl。
    request_route(log, host, rows, false)?;
    let Some(row) = rows.iter().find(|r| Some(r.local_port) == port) else {
        return Ok(None);
    };
    request_route(log, host, std::slice::from_ref(row), false)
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

// ---------- IP 和 DNS 检测 ----------

const CLIENTS: [(&str, &str); 2] = [("curl", "get-curl"), ("Node", "get-node")];
/// 只查有没有在本机解析域名。看到的 DNS 服务器取决于节点，和用哪个程序无关，不重复查地区。
const LOCAL_ONLY: [(&str, &str); 2] = [("Python", "get-python"), ("PowerShell", "get-powershell")];

/// 一轮请求收齐的证据：命令输出、进程树连接和内核日志。中途出错也照样返回。
#[derive(Default)]
struct Round {
    rows: Option<Vec<Fetched>>,
    /// 明确的问题，例如连了档案入口以外的地址、日志里走了别的线路。
    failed: Vec<String>,
    /// 缺证据，例如命令没跑完、输出格式不对、没有 TCP 样本。
    unexecuted: Vec<String>,
    /// 缺依赖或代理环境不符时重试也没用。
    final_: bool,
    routes: Vec<(String, String)>,
    /// 内核日志里找不到 `profile-proxy` 记录的完整 URL。同一域名下的不同查询不能共用证据。
    absent: Vec<String>,
}

/// 一次 IP 或 DNS 用例的结果，含重试。
struct Fetch {
    rows: Option<Vec<Fetched>>,
    problems: Vec<(Verdict, String)>,
    routes: Vec<String>,
    absent: Vec<String>,
}

fn url_host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split(['/', ':']).next().unwrap_or(rest)
}

fn token(len: usize) -> String {
    const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    (0..len)
        .map(|_| {
            CHARS[(getrandom::u64().unwrap_or_default() % CHARS.len() as u64) as usize] as char
        })
        .collect()
}

/// 无效的结果重试一次，限流不重试。整批没有结果时全部重试。
fn retry_targets(first: &Round, urls: &[String], valid: &dyn Fn(&Fetched) -> bool) -> Vec<usize> {
    if first.final_ {
        return vec![];
    }
    match &first.rows {
        Some(rows) => rows
            .iter()
            .enumerate()
            .filter(|(_, r)| !r.limited() && !valid(r))
            .map(|(i, _)| i)
            .collect(),
        None => (0..urls.len()).collect(),
    }
}

/// 合并两轮。明确的问题都保留；第一轮缺的证据，第二轮补上了才去掉。
/// 每次尝试都留着自己的正文，DNS 能合并两次看到的服务器。重试的地址以第二轮的响应为准，
/// 线路也只认第二轮的日志：第一轮的连接替第二轮作不了证。
fn merge(first: Round, second: Option<Round>, retry: &[usize], urls: &[String]) -> Fetch {
    let mut problems: Vec<(Verdict, String)> =
        first.failed.iter().map(|r| (Failed, r.clone())).collect();
    let mut rows = first.rows.clone();
    let mut routes = first.routes.clone();
    let mut absent = first.absent.clone();
    let mut unexecuted = first.unexecuted.clone();
    if let Some(second) = second {
        problems.extend(second.failed.iter().map(|r| (Failed, r.clone())));
        if let Some(again) = &second.rows {
            let mut merged = rows
                .take()
                .unwrap_or_else(|| urls.iter().map(|u| Fetched::missing(u)).collect());
            for (k, &i) in retry.iter().enumerate() {
                merged[i].attempts.extend(again[k].attempts.iter().cloned());
            }
            rows = Some(merged);
            // 整批重试成功后，第一轮“命令失败”之类的问题不再适用。
            if first.rows.is_none() && second.unexecuted.is_empty() {
                unexecuted.clear();
            }
            // 第一轮缺日志的目标，只有还在用第一轮响应的才算数；重试的目标看第二轮。
            let kept: Vec<&str> = (0..urls.len())
                .filter(|i| !retry.contains(i))
                .map(|i| urls[i].as_str())
                .collect();
            absent.retain(|h| kept.contains(&h.as_str()));
            for url in second.absent {
                if !absent.contains(&url) {
                    absent.push(url);
                }
            }
        }
        unexecuted.extend(second.unexecuted);
        routes.extend(second.routes);
    }
    unexecuted.dedup();
    problems.extend(unexecuted.into_iter().map(|r| (Unexecuted, r)));
    Fetch {
        rows,
        problems,
        routes: routes.into_iter().map(|(_, line)| line).collect(),
        absent,
    }
}

/// 把额外问题并进检查结果。失败优先，多项都列出。
fn settle((verdict, reason): evidence::Judged, problems: &[(Verdict, String)]) -> evidence::Judged {
    let worst = problems.iter().fold(verdict, |v, p| v.worse(p.0));
    let mut parts = vec![];
    if verdict == worst && !reason.is_empty() {
        parts.push(reason.clone());
    }
    parts.extend(
        problems
            .iter()
            .filter(|p| p.0 == worst)
            .map(|p| p.1.clone()),
    );
    if parts.is_empty() {
        parts.push(reason);
    }
    (worst, parts.join("；"))
}

/// 一个客户端两次 `dnsdetection` 请求看到的服务器，含重试。
fn dns_seen(client: &'static str, session: String, fetch: &Fetch) -> DnsSeen {
    let replies = match &fetch.rows {
        Some(rows) => rows
            .iter()
            .map(|r| evidence::dns_reply(r, &session))
            .collect(),
        None => vec![DnsReply::failed("没有返回")],
    };
    DnsSeen {
        client,
        session,
        replies,
    }
}

fn labeled(client: &str, problems: &[(Verdict, String)]) -> Vec<(Verdict, String)> {
    problems
        .iter()
        .map(|(v, r)| (*v, format!("{client}：{r}")))
        .collect()
}

impl Report {
    fn scratch(&mut self) -> Option<PathBuf> {
        self.runs += 1;
        let dir = self.work.join(format!("ip-{}", self.runs));
        fs::create_dir(&dir).ok().map(|()| dir)
    }

    fn round(&mut self, shell: &Shell<'_>, case: &str, urls: &[String]) -> Round {
        let mut round = Round::default();
        let Some(dir) = self.scratch() else {
            round.unexecuted.push("无法创建临时工作目录".into());
            return round;
        };
        round.collect(shell, case, urls, &dir);
        if fs::remove_dir_all(&dir).is_err() {
            round.failed.push("未能清理临时目录".into());
        }
        round
    }

    /// 由受管 PowerShell 依次访问 `urls`，每个地址一次。`valid` 判为无效的再重试一次。
    fn fetch(
        &mut self,
        shell: &Shell<'_>,
        case: &str,
        urls: &[String],
        valid: &dyn Fn(&Fetched) -> bool,
    ) -> Fetch {
        let first = self.round(shell, case, urls);
        let retry = retry_targets(&first, urls, valid);
        let second = (!retry.is_empty()).then(|| {
            let again: Vec<String> = retry.iter().map(|&i| urls[i].clone()).collect();
            self.round(shell, case, &again)
        });
        merge(first, second, &retry, urls)
    }

    /// 只读查询本机 DNS 缓存里有没有这些随机域名。
    fn cache(&mut self, shell: &Shell<'_>, domains: &[String]) -> Cache {
        let Some(dir) = self.scratch() else {
            return Cache::Unusable("无法创建临时工作目录".into());
        };
        let out = shell.run(
            "dns-cache",
            &domains.join(" "),
            &dir,
            Duration::from_secs(60),
        );
        let _ = fs::remove_dir_all(&dir);
        match out {
            Ok(out) if out.code == Some(0) => evidence::parse_cache(&out.stdout, domains),
            _ => Cache::Unusable("缓存查询出错".into()),
        }
    }

    /// Python 和 PowerShell 各访问一个随机域名，查本机有没有解析过它。模拟线路下不跑。
    /// 只要请求经过档案线路就有证据，检测网站返回什么不影响结果。
    pub fn local_dns(&mut self, shell: &Shell<'_>, phase: &str) {
        if self.simulated {
            return;
        }
        let mut caches = vec![];
        let mut problems = vec![];
        let mut requests = vec![];
        for (client, case) in LOCAL_ONLY {
            let domains = [format!("{}-{}.ipleak.net", token(40), token(10))];
            let urls = domains
                .clone()
                .map(|d| format!("https://{d}/dnsdetection/"));
            let fetch = self.fetch(shell, case, &urls, &|r| r.status() != 0);
            let cache = self.cache(shell, &domains);
            problems.extend(labeled(client, &fetch.problems));
            problems.extend(fetch.absent.iter().map(|url| {
                (
                    Unexecuted,
                    format!("{client}：{url} 缺少 profile-proxy 日志"),
                )
            }));
            requests.push(json!({
                "client": client, "requests": fetch.rows, "routes": fetch.routes, "cache": format!("{cache:?}")
            }));
            caches.push((client, cache));
        }
        let (verdict, reason) = settle(evidence::judge_local(&caches, &[]), &problems);
        self.record_in(
            Part::Dns,
            &format!("{phase}/DNS 检测/本机 DNS（Python、PowerShell）"),
            verdict,
            &reason,
            json!({ "requests": requests }),
        );
    }

    /// 档案出口地区、网站出口地区、DNS 地区、本机 DNS 四项。模拟线路下不跑。
    pub fn ip_checks(&mut self, shell: &Shell<'_>, phase: &str) {
        if self.simulated {
            return;
        }
        let exit = IpAddr::V4(shell.exit);
        let mut requests = vec![];

        let mut sites = vec![];
        let mut site_problems = vec![];
        let trace_ok = |r: &Fetched| evidence::parse_trace(r.status(), r.body()).is_some();
        let urls = ipcheck::CLAUDE_SITES.map(|h| format!("https://{h}/cdn-cgi/trace"));
        for (client, case) in CLIENTS {
            let fetch = self.fetch(shell, case, &urls, &trace_ok);
            site_problems.extend(labeled(client, &fetch.problems));
            site_problems.extend(
                fetch
                    .absent
                    .iter()
                    .map(|h| (Unexecuted, format!("{client}：{h} 缺少 profile-proxy 日志"))),
            );
            for (i, host) in ipcheck::CLAUDE_SITES.into_iter().enumerate() {
                let row = fetch.rows.as_ref().map(|rows| &rows[i]);
                sites.push(Site {
                    client,
                    host: host.into(),
                    trace: row.and_then(|r| evidence::parse_trace(r.status(), r.body())),
                    route_verified: fetch.problems.is_empty() && !fetch.absent.contains(&urls[i]),
                    limited: row.is_some_and(Fetched::limited),
                    attempts: row.map_or(0, |r| r.attempts.len()),
                });
            }
            requests.push(json!({ "client": client, "kind": "trace", "requests": fetch.rows, "routes": fetch.routes }));
        }

        let mut seen = vec![];
        let mut caches = vec![];
        let mut local_problems = vec![];
        let mut dns_problems = vec![];
        let mut late = 0;
        for (client, case) in CLIENTS {
            // 两个客户端各用自己的会话，否则后一个会读到前一个的结果。
            let session = token(40);
            let domains =
                [token(10), token(10)].map(|label| format!("{session}-{label}.ipleak.net"));
            let urls = domains
                .clone()
                .map(|d| format!("https://{d}/dnsdetection/"));
            let dns_ok = |r: &Fetched| evidence::dns_reply(r, &session).problem.is_none();
            let fetch = self.fetch(shell, case, &urls, &dns_ok);
            caches.push((client, self.cache(shell, &domains)));
            let mut problems = labeled(client, &fetch.problems);
            problems.extend(fetch.absent.iter().map(|url| {
                (
                    Unexecuted,
                    format!("{client}：{url} 缺少 profile-proxy 日志"),
                )
            }));
            local_problems.extend(problems.iter().cloned());
            dns_problems.extend(problems);
            let seen_now = dns_seen(client, session, &fetch);
            if let [first, second] = seen_now.replies.as_slice() {
                late += second
                    .servers
                    .iter()
                    .filter(|ip| !first.servers.contains(ip))
                    .count();
            }
            requests.push(json!({
                "client": client, "kind": "dns", "requests": fetch.rows, "routes": fetch.routes,
                "replies": seen_now.replies
            }));
            seen.push(seen_now);
        }

        let servers = evidence::dns_servers(&seen);
        let loc = evidence::baseline_loc(exit, &sites);
        let mut ips = servers.clone();
        if loc.is_none() && !ips.contains(&exit) {
            ips.push(exit);
        }
        let mut geo = vec![];
        let mut exit_problems = vec![];
        if !ips.is_empty() {
            let urls: Vec<_> = ips
                .iter()
                .map(|ip| format!("https://ipleak.net/json/{ip}"))
                .collect();
            let geo_ok = |r: &Fetched| {
                r.url
                    .rsplit('/')
                    .next()
                    .and_then(|ip| ip.parse().ok())
                    .and_then(|ip| evidence::parse_geo(r.status(), r.body(), ip))
                    .is_some()
            };
            let fetch = self.fetch(shell, "get-curl", &urls, &geo_ok);
            let problems = labeled("IPLeak 地区查询", &fetch.problems);
            if loc.is_none() {
                exit_problems.extend(problems.iter().cloned());
            }
            dns_problems.extend(problems);
            for (i, ip) in ips.iter().enumerate() {
                if fetch.absent.contains(&urls[i]) {
                    let missing = (
                        Unexecuted,
                        format!("IPLeak 地区查询：{ip} 缺少 profile-proxy 日志"),
                    );
                    if loc.is_none() && *ip == exit {
                        exit_problems.push(missing.clone());
                    }
                    if servers.contains(ip) {
                        dns_problems.push(missing);
                    }
                }
                let row = fetch.rows.as_ref().map(|rows| &rows[i]);
                geo.push((
                    *ip,
                    row.and_then(|r| evidence::parse_geo(r.status(), r.body(), *ip)),
                ));
            }
            requests.push(json!({ "client": "curl", "kind": "geo", "requests": fetch.rows, "routes": fetch.routes, "geo": geo }));
        }

        let (code, source) = match &loc {
            Some(loc) => (Some(loc.clone()), "Cloudflare"),
            None => (
                geo.iter()
                    .find(|(ip, _)| *ip == exit)
                    .and_then(|(_, g)| g.as_ref())
                    .map(|g| g.country.clone()),
                "IPLeak",
            ),
        };
        let profile = evidence::judge_profile(code.as_deref(), source);
        let profile = settle(profile, &exit_problems);
        let site = settle(evidence::judge_sites(&sites), &site_problems);
        let dns = settle(evidence::judge_dns(&seen, &geo), &dns_problems);
        let local = settle(evidence::judge_local(&caches, &[]), &local_problems);

        let sites_json: Vec<_> = sites
            .iter()
            .map(|s| json!({ "client": s.client, "host": s.host, "trace": s.trace, "route_verified": s.route_verified, "limited": s.limited, "attempts": s.attempts }))
            .collect();
        self.record_region(
            Part::Ip,
            &format!("{phase}/IP 检测/档案出口地区"),
            profile.0,
            &profile.1,
            json!({ "exit": exit, "loc": code, "source": source }),
        );
        self.record_region(
            Part::Ip,
            &format!("{phase}/IP 检测/网站出口地区"),
            site.0,
            &site.1,
            json!({ "sites": sites_json, "regions_effective": evidence::REGIONS_EFFECTIVE }),
        );
        self.record_region(Part::Dns, &format!("{phase}/DNS 检测/DNS 地区"), dns.0, &dns.1, json!({
                "servers": servers, "geo": geo,
                "seen": seen.iter().map(|s| json!({ "client": s.client, "session": s.session, "servers": s.servers() })).collect::<Vec<_>>()
            }));
        self.record_in(
            Part::Dns,
            &format!("{phase}/DNS 检测/本机 DNS"),
            local.0,
            &local.1,
            json!({ "caches": caches.iter().map(|(c, cache)| json!({ "client": c, "cache": format!("{cache:?}") })).collect::<Vec<_>>() }),
        );
        for text in evidence::ip_notes(exit, code.as_deref(), &sites, &geo, &servers) {
            self.note(&format!("{phase}/IP 检测"), &text, serde_json::Value::Null);
        }
        let attempts: Vec<&serde_json::Value> = requests
            .iter()
            .filter_map(|r| r["requests"].as_array())
            .flatten()
            .filter_map(|r| r["attempts"].as_array())
            .flatten()
            .collect();
        let limited = attempts.iter().filter(|a| a["status"] == 429).count();
        let retried = requests
            .iter()
            .filter_map(|r| r["requests"].as_array())
            .flatten()
            .filter(|r| r["attempts"].as_array().is_some_and(|a| a.len() > 1))
            .count();
        let v4 = servers.iter().filter(|ip| ip.is_ipv4()).count();
        self.note(
            &format!("{phase}/IP 检测/统计"),
            &format!(
                "第三方请求 {} 次，重试 {retried} 个地址，限流 {limited} 次；DNS 服务器 IPv4 {v4} 个、IPv6 {} 个，第二次请求多出 {late} 个",
                attempts.len(),
                servers.len() - v4
            ),
            json!({ "requests": requests }),
        );
        self.desktop_check(shell, phase);
        self.checked_phases.push(phase.to_owned());
    }
}

impl Report {
    /// 桌面端激活后自己跑的检查。等它查完，按出口和 DNS 分别记下，与当前内核和出口核对。
    /// 它由 ioswitch 经档案入口发请求，和上面 curl、Node 的检测互不依赖。
    fn desktop_check(&mut self, shell: &Shell<'_>, phase: &str) {
        let until = Instant::now() + Duration::from_secs(120);
        let check = loop {
            match shell.manager.map(Manager::state).and_then(|state| {
                state
                    .ip_check
                    .filter(|check| state.endpoint == Some(shell.at) && check.exit == shell.exit)
            }) {
                Some(check) if check.status != ipcheck::Status::Checking => break Some(check),
                Some(_) if Instant::now() < until => thread::sleep(Duration::from_millis(500)),
                _ => break None,
            }
        };
        let parts = [
            (Part::Ip, "桌面端检查/出口", false),
            (Part::Dns, "桌面端检查/DNS", true),
        ];
        for (part, name, dns) in parts {
            let name = &format!("{phase}/{name}");
            let Some(check) = &check else {
                self.record_in(
                    part,
                    name,
                    Unexecuted,
                    "检查没有开始或没有按时结束",
                    serde_json::Value::Null,
                );
                continue;
            };
            let items: Vec<_> = check
                .items
                .iter()
                .filter(|i| (i.name == "DNS") == dns)
                .collect();
            let required: &[&str] = if dns { &["DNS"] } else { &["出口", "Claude"] };
            let complete = required
                .iter()
                .all(|name| items.iter().any(|item| item.name == *name));
            let verdict = items
                .iter()
                .map(|i| match i.status {
                    ipcheck::Status::Passed => Passed,
                    ipcheck::Status::Failed => Failed,
                    _ => Unexecuted,
                })
                .fold(if complete { Passed } else { Unexecuted }, Verdict::worse);
            let mut reason = items
                .iter()
                .map(|i| {
                    let mut text = format!("{} {}", i.name, i.regions.join("、"));
                    if dns {
                        text.push_str(&format!("（{} 个服务器）", i.hosts.len()));
                    }
                    if let Some(problem) = &i.problem {
                        text.push_str(&format!("，{problem}"));
                    }
                    text
                })
                .collect::<Vec<_>>()
                .join("；");
            let details = json!({ "exit": check.exit, "items": items });
            if complete {
                // 检查本身做完了，个别项没拿到第三方数据
                self.record_region(part, name, verdict, &reason, details);
            } else {
                reason.push_str("（桌面端检查缺项）");
                self.record_in(part, name, verdict, &reason, details);
            }
        }
    }
}

impl Round {
    fn collect(&mut self, shell: &Shell<'_>, case: &str, urls: &[String], dir: &Path) {
        if !shell.active() {
            self.failed.push("档案或内核已变化".into());
            self.final_ = true;
            return;
        }
        let offset = fs::metadata(shell.log).map(|m| m.len());
        let timeout = Duration::from_secs(20 + 20 * urls.len() as u64);
        let out = match shell.run(case, &urls.join(" "), dir, timeout) {
            Ok(out) => out,
            Err(()) if shell.active() => {
                self.unexecuted.push("命令无法启动或超时".into());
                return;
            }
            Err(()) => {
                self.failed.push("命令运行时档案停止".into());
                self.final_ = true;
                return;
            }
        };
        // 命令失败也照样核对已经采到的连接和日志，有错误线路就判失败。
        match out.code {
            Some(0) => {
                self.rows = evidence::parse_fetched(&out.stdout, urls);
                if self.rows.is_none() {
                    self.unexecuted.push("命令输出格式不对".into());
                }
            }
            Some(2) => {
                self.unexecuted.push("缺少命令".into());
                self.final_ = true;
            }
            Some(3) => {
                self.failed.push("PowerShell 代理环境与受管入口不符".into());
                self.final_ = true;
            }
            code => self.unexecuted.push(format!(
                "命令失败，退出码 {}{}",
                code.unwrap_or(-1),
                stderr_tail(&out.stderr)
            )),
        }
        if !shell.active() {
            self.failed.push("命令运行时档案或内核已变化".into());
            self.final_ = true;
            return;
        }
        let rows = match out.connections {
            Ok(rows) if !rows.is_empty() => rows,
            Ok(_) if out.code != Some(0) => return,
            Ok(_) => {
                self.unexecuted.push("缺少本次进程树的 TCP 样本".into());
                return;
            }
            Err(_) => {
                self.unexecuted.push("TCP 采样不可用".into());
                return;
            }
        };
        let rows = match check_listener(rows, Some(shell.at)) {
            Ok(rows) => rows,
            Err(reason) => {
                self.failed.push(reason);
                return;
            }
        };
        let Ok(offset) = offset else {
            self.unexecuted.push("缺少内核日志起始位置".into());
            return;
        };
        let until = Instant::now() + Duration::from_secs(3);
        loop {
            let log = read_log(shell.log, offset).unwrap_or_default();
            self.routes.clear();
            let mut absent = vec![];
            for (i, url) in urls.iter().enumerate() {
                let host = url_host(url);
                let attempt = self
                    .rows
                    .as_ref()
                    .and_then(|batch| batch[i].attempts.last());
                let port = attempt.and_then(|a| a.local_port);
                // Node 的每批目标域名都不同。curl 逐个查地区，同一域名可能对应多个地址。
                let result = if case == "get-curl" && self.rows.is_some() {
                    curl_route(&log, host, &rows, port)
                } else {
                    request_route(&log, host, &rows, false)
                };
                match result {
                    Ok(Some(line)) => self.routes.push((url.clone(), line)),
                    Ok(None) => absent.push(url.clone()),
                    Err(reason) => {
                        self.failed.push(format!("{host}：{reason}"));
                        return;
                    }
                }
            }
            if absent.is_empty() {
                return;
            }
            if Instant::now() >= until {
                // 命令失败时找不到日志是预料之中的，缺证据已经记过了。
                if out.code == Some(0) {
                    self.absent = absent;
                }
                return;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
}

/// 失败原因的最后一段，例如 curl 的错误码，方便事后排查。
fn stderr_tail(stderr: &str) -> String {
    let text = stderr.trim();
    if text.is_empty() {
        return String::new();
    }
    let tail: String = text
        .chars()
        .rev()
        .take(200)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("（{}）", tail.replace(['\r', '\n'], " "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn full_summary_does_not_credit_checks_to_unvisited_nodes() {
        for (suite, phases, missing, dns) in [
            ("--smoke", vec!["主节点"], 0, Passed),
            ("--full", vec!["主节点"], 4, Passed),
            ("--full", vec!["主节点"], 4, Failed),
            ("--full", vec!["主节点", "换节点"], 2, Passed),
            ("--full", vec!["主节点", "换节点", "切回原节点"], 0, Passed),
        ] {
            let file = std::env::temp_dir().join(format!(
                "ioswitch-summary-{:x}.jsonl",
                getrandom::u64().unwrap()
            ));
            let mut report =
                Report::new(std::env::temp_dir(), fs::File::create_new(&file).unwrap());
            report.step("激活", Passed, "");
            for &phase in &phases {
                report.checked_phases.push(phase.into());
                report.record_in(Part::Ip, phase, Passed, "", serde_json::Value::Null);
                report.record_in(Part::Dns, phase, dns, "", serde_json::Value::Null);
            }
            report.summary(suite);
            assert_eq!(report.missing, missing);
            let expected = if missing > 0 { Unexecuted } else { Passed };
            assert_eq!(report.result(), expected.worse(dns));
            drop(report);
            let rows = fs::read_to_string(&file).unwrap();
            fs::remove_file(file).unwrap();
            let entries: Vec<serde_json::Value> = rows
                .lines()
                .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
                .collect();
            let summary = entries.last().unwrap();
            assert_eq!(summary["checked_phases"], json!(phases));
            assert_eq!(summary["business_regression"], "passed");
            assert_eq!(summary["real_ip_check"], json!(expected));
            assert_eq!(summary["real_dns_check"], json!(expected.worse(dns)));
            assert_eq!(
                summary["real_network_acceptance"],
                json!(expected.worse(dns))
            );
            if missing > 0 {
                assert!(entries.iter().any(
                    |row| row["case"] == "切回原节点/DNS 检测" && row["status"] == "unexecuted"
                ));
            }
        }
    }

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

    fn row(url: &str, status: u16, error: Option<&str>, body: &str) -> Fetched {
        Fetched {
            url: url.into(),
            attempts: vec![evidence::Attempt {
                status,
                ms: 1,
                local_port: None,
                error: error.map(String::from),
                body: body.into(),
            }],
        }
    }

    const TRACE: &str = "ip=203.0.113.7\nloc=TW\n";

    #[test]
    fn invalid_results_are_retried_once_and_rate_limits_are_not() {
        let urls: Vec<String> = [
            "https://a.test/x",
            "https://b.test/x",
            "https://c.test/x",
            "https://d.test/x",
        ]
        .map(String::from)
        .to_vec();
        let valid = |r: &Fetched| evidence::parse_trace(r.status(), r.body()).is_some();
        let first = Round {
            rows: Some(vec![
                row(&urls[0], 200, None, TRACE),
                row(&urls[1], 200, Some("curl 18"), TRACE),
                row(&urls[2], 200, None, "<html>Just a moment...</html>"),
                row(&urls[3], 429, None, ""),
            ]),
            ..Round::default()
        };
        let retry = retry_targets(&first, &urls, &valid);
        assert_eq!(retry, vec![1, 2], "传输中断和人机验证页重试，429 不重试");
        let second = Round {
            rows: Some(vec![
                row(&urls[1], 200, Some("curl 18"), TRACE),
                row(&urls[2], 200, None, TRACE),
            ]),
            routes: vec![("b.test".into(), "b".into())],
            ..Round::default()
        };
        let fetch = merge(first, Some(second), &retry, &urls);
        let rows = fetch.rows.unwrap();
        assert_eq!(
            rows.iter().map(|r| r.attempts.len()).collect::<Vec<_>>(),
            [1, 2, 2, 1]
        );
        assert!(!valid(&rows[1]), "两次都中断仍无效");
        assert!(valid(&rows[2]), "第二次成功就用第二次的正文");
        assert!(fetch.problems.is_empty());

        // 缺依赖或代理环境不符时不重试。
        let final_ = Round {
            final_: true,
            ..Round::default()
        };
        assert!(retry_targets(&final_, &urls, &valid).is_empty());
    }

    #[test]
    fn same_host_queries_cannot_share_route_evidence() {
        let rows = [45001, 45002].map(|local_port| Connection {
            pid: 10,
            local_port,
            peer: "127.0.0.1:42000".parse().unwrap(),
        });
        let log = "[TCP] 127.0.0.1:45001 --> geo.test:443 match Match using profile-proxy";
        assert!(
            curl_route(log, "geo.test", &rows, Some(45001))
                .unwrap()
                .is_some()
        );
        for port in [None, Some(45002), Some(45003)] {
            assert!(curl_route(log, "geo.test", &rows, port).unwrap().is_none());
        }
        let urls = ["https://geo.test/a", "https://geo.test/b"].map(String::from);
        let first = Round {
            rows: Some(vec![
                row(&urls[0], 503, None, ""),
                row(&urls[1], 200, None, ""),
            ]),
            absent: urls.to_vec(),
            ..Round::default()
        };
        let second = Round {
            rows: Some(vec![row(&urls[0], 200, None, "")]),
            ..Round::default()
        };
        assert_eq!(merge(first, Some(second), &[0], &urls).absent, urls[1..]);
    }

    #[test]
    fn merging_keeps_failures_and_drops_only_resolved_gaps() {
        let urls = vec![
            "https://a.test/x".to_string(),
            "https://b.test/x".to_string(),
        ];
        let valid = |r: &Fetched| r.status() == 200;
        // 第一轮命令失败、日志里已有错误线路；第二轮成功。错误线路仍要判失败。
        let first = Round {
            failed: vec!["a.test：本次连接出现了档案之外的线路".into()],
            unexecuted: vec!["命令失败，退出码 1".into()],
            ..Round::default()
        };
        let retry = retry_targets(&first, &urls, &valid);
        assert_eq!(retry, vec![0, 1]);
        let second = Round {
            rows: Some(vec![
                row(&urls[0], 200, None, ""),
                row(&urls[1], 200, None, ""),
            ]),
            ..Round::default()
        };
        let fetch = merge(first, Some(second), &retry, &urls);
        assert_eq!(
            fetch.problems,
            vec![(Failed, "a.test：本次连接出现了档案之外的线路".to_string())]
        );

        // 第一轮缺日志的目标，第二轮找到了才去掉。
        let first = Round {
            rows: Some(vec![
                row(&urls[0], 503, None, ""),
                row(&urls[1], 200, None, ""),
            ]),
            absent: vec!["https://a.test/x".into(), "https://b.test/x".into()],
            ..Round::default()
        };
        let retry = retry_targets(&first, &urls, &valid);
        let second = Round {
            rows: Some(vec![row(&urls[0], 200, None, "")]),
            routes: vec![("a.test".into(), "a".into())],
            ..Round::default()
        };
        let fetch = merge(first, Some(second), &retry, &urls);
        assert_eq!(fetch.absent, vec!["https://b.test/x".to_string()]);

        // 两轮都没有结果时，缺证据保留。
        let first = Round {
            unexecuted: vec!["命令输出格式不对".into()],
            ..Round::default()
        };
        let second = Round {
            unexecuted: vec!["命令输出格式不对".into()],
            ..Round::default()
        };
        let fetch = merge(first, Some(second), &[0, 1], &urls);
        assert!(fetch.rows.is_none());
        assert_eq!(
            fetch.problems,
            vec![(Unexecuted, "命令输出格式不对".to_string())]
        );
    }

    #[test]
    fn retry_keeps_dns_servers_seen_in_the_first_reply() {
        // 第一次返回香港和一条坏数据，所以要重试；重试只返回日本，或者超时。
        // 两种情况香港都要去查地区并判失败，不能因为重试被丢掉。
        const S: &str = "abcdefghijklmnopqrstuvwxyz0123456789abcd";
        let urls: Vec<String> = ["https://s-a.test/", "https://s-b.test/"]
            .map(String::from)
            .to_vec();
        let body = |ips: &str| format!(r#"{{"session":"{S}","ip":[{ips}]}}"#);
        let hk: IpAddr = "203.0.113.99".parse().unwrap();
        let jp: IpAddr = "203.0.113.20".parse().unwrap();
        let geo = |country: &str| {
            Some(evidence::Geo {
                country: country.into(),
                place: None,
                isp: None,
                asn: None,
                timezone: None,
            })
        };
        let valid = |r: &Fetched| evidence::dns_reply(r, S).problem.is_none();
        for (name, retried) in [
            (
                "重试成功",
                row(&urls[0], 200, None, &body(r#""203.0.113.20""#)),
            ),
            ("重试超时", row(&urls[0], 200, Some("curl 28"), "")),
        ] {
            let first = Round {
                rows: Some(vec![
                    row(&urls[0], 200, None, &body(r#""203.0.113.99",{}"#)),
                    row(&urls[1], 200, None, &body(r#""203.0.113.20""#)),
                ]),
                ..Round::default()
            };
            let retry = retry_targets(&first, &urls, &valid);
            assert_eq!(retry, vec![0], "{name}：有坏数据的那次要重试");
            let second = Round {
                rows: Some(vec![retried]),
                ..Round::default()
            };
            let fetch = merge(first, Some(second), &retry, &urls);
            let seen = [dns_seen("curl", S.into(), &fetch)];
            assert!(
                evidence::dns_servers(&seen).contains(&hk),
                "{name}：第一次看到的香港要去查地区"
            );
            let judged = evidence::judge_dns(&seen, &[(hk, geo("HK")), (jp, geo("JP"))]);
            assert_eq!(judged.0, Failed, "{name}：{}", judged.1);
        }

        // 对照：第一次会话不符时，它的地址一个都不算。
        let first = Round {
            rows: Some(vec![
                row(
                    &urls[0],
                    200,
                    None,
                    r#"{"session":"other","ip":["203.0.113.99"]}"#,
                ),
                row(&urls[1], 200, None, &body(r#""203.0.113.20""#)),
            ]),
            ..Round::default()
        };
        let retry = retry_targets(&first, &urls, &valid);
        let second = Round {
            rows: Some(vec![row(&urls[0], 200, None, &body(r#""203.0.113.20""#))]),
            ..Round::default()
        };
        let fetch = merge(first, Some(second), &retry, &urls);
        let seen = [dns_seen("curl", S.into(), &fetch)];
        assert_eq!(evidence::dns_servers(&seen), vec![jp]);
        assert_eq!(evidence::judge_dns(&seen, &[(jp, geo("JP"))]).0, Passed);
    }

    #[test]
    fn retried_targets_need_route_evidence_from_their_own_round() {
        let urls: Vec<String> = ["https://a.test/x", "https://b.test/x"]
            .map(String::from)
            .to_vec();
        let valid = |r: &Fetched| r.status() == 200;
        // 第一次 503 但日志齐全；重试 200，这次的源端口没有日志。
        // 采用的是重试的响应，第一次的日志替它作不了证，算缺证据。
        let first = Round {
            rows: Some(vec![
                row(&urls[0], 503, None, ""),
                row(&urls[1], 200, None, ""),
            ]),
            routes: vec![
                ("a.test".into(), "第一轮的 a".into()),
                ("b.test".into(), "b".into()),
            ],
            ..Round::default()
        };
        let retry = retry_targets(&first, &urls, &valid);
        assert_eq!(retry, vec![0]);
        let second = Round {
            rows: Some(vec![row(&urls[0], 200, None, "")]),
            absent: vec!["https://a.test/x".into()],
            ..Round::default()
        };
        let fetch = merge(first, Some(second), &retry, &urls);
        assert_eq!(fetch.absent, vec!["https://a.test/x".to_string()]);
        assert!(fetch.problems.is_empty());

        // 对照：重试的日志齐全就不缺证据；没重试的目标仍看第一轮。
        let first = Round {
            rows: Some(vec![
                row(&urls[0], 503, None, ""),
                row(&urls[1], 200, None, ""),
            ]),
            routes: vec![("a.test".into(), "第一轮的 a".into())],
            absent: vec!["https://b.test/x".into()],
            ..Round::default()
        };
        let second = Round {
            rows: Some(vec![row(&urls[0], 200, None, "")]),
            routes: vec![("a.test".into(), "第二轮的 a".into())],
            ..Round::default()
        };
        let fetch = merge(first, Some(second), &[0], &urls);
        assert_eq!(fetch.absent, vec!["https://b.test/x".to_string()]);
    }

    #[test]
    fn hosts_come_from_urls() {
        assert_eq!(url_host("https://claude.ai/cdn-cgi/trace"), "claude.ai");
        assert_eq!(
            url_host("https://ipleak.net/json/2001:db8::1"),
            "ipleak.net"
        );
        assert_eq!(url_host("http://127.0.0.1:8080/x"), "127.0.0.1");
    }

    /// 本机回环服务，按路径给出构造的响应。
    fn loopback() -> (u16, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use std::io::{BufRead, BufReader};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits = std::sync::Arc::new(std::sync::Mutex::new(vec![]));
        let seen = hits.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let seen = seen.clone();
                thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut first = String::new();
                    let _ = reader.read_line(&mut first);
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                            break;
                        }
                    }
                    let path = first.split(' ').nth(1).unwrap_or_default().to_string();
                    let reply = match path.as_str() {
                        // 声明 200 字节，只发了一部分就断开。
                        "/trunc" => format!("HTTP/1.1 200 OK\r\nContent-Length: 200\r\nConnection: close\r\n\r\n{TRACE}"),
                        "/limit" => "HTTP/1.1 429 Too Many Requests\r\nContent-Length: 100\r\nConnection: close\r\n\r\nslow".into(),
                        "/moved" => "HTTP/1.1 302 Found\r\nLocation: /ok\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
                        _ => format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{TRACE}", TRACE.len()),
                    };
                    seen.lock().unwrap().push(path);
                    let mut stream = stream;
                    let _ = stream.write_all(reply.as_bytes());
                    let _ = stream.flush();
                    let _ = stream.shutdown(std::net::Shutdown::Both);
                });
            }
        });
        (port, hits)
    }

    /// 用真实的 client.ps1 和各客户端访问回环服务。回环地址在 no_proxy 里，不经代理。
    #[test]
    fn client_script_keeps_status_transport_errors_and_empty_bodies() {
        let pwsh = ioswitch_desktop_lib::app::powershell().expect("需要 PowerShell 7");
        let (port, hits) = loopback();
        let urls: Vec<String> = ["/ok", "/trunc", "/limit", "/moved"]
            .map(|p| format!("http://127.0.0.1:{port}{p}"))
            .to_vec();
        for case in ["get-curl", "get-node", "get-python", "get-powershell"] {
            hits.lock().unwrap().clear();
            let dir = std::env::temp_dir()
                .join(format!("ioswitch-loopback-{:x}", getrandom::u64().unwrap()));
            fs::create_dir(&dir).unwrap();
            let listener = "http://127.0.0.1:9";
            let mut command = Command::new(pwsh);
            command
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    &script(case, &urls.join(" "), &dir, 9),
                ])
                .env("http_proxy", listener)
                .env("https_proxy", listener)
                .env("no_proxy", "localhost,127.0.0.1")
                .env("NODE_USE_ENV_PROXY", "1")
                .env("npm_config_proxy", listener)
                .env("npm_config_https_proxy", listener)
                .env("npm_config_noproxy", "localhost,127.0.0.1")
                .env("PIP_PROXY", listener);
            for name in ["all_proxy", "ftp_proxy"] {
                command.env_remove(name);
            }
            let out = command.output().unwrap();
            let _ = fs::remove_dir_all(&dir);
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert_eq!(
                out.status.code(),
                Some(0),
                "{case}: {stdout} {}",
                String::from_utf8_lossy(&out.stderr)
            );
            let rows = evidence::parse_fetched(&stdout, &urls)
                .unwrap_or_else(|| panic!("{case}: {stdout}"));
            assert!(
                rows.iter().all(|r| r.attempts.len() == 1),
                "{case}: 脚本每个地址只请求一次"
            );
            if case == "get-curl" {
                let ports: HashSet<_> = rows
                    .iter()
                    .filter_map(|r| r.attempts[0].local_port)
                    .collect();
                assert_eq!(ports.len(), urls.len());
                assert!(!ports.contains(&0));
            }
            assert!(
                evidence::parse_trace(rows[0].status(), rows[0].body()).is_some(),
                "{case}: 正常结果"
            );
            assert!(
                rows[1].attempts[0].error.is_some(),
                "{case}: 正文不完整要记下传输错误"
            );
            assert_eq!(rows[1].status(), 0, "{case}");
            if case == "get-powershell" {
                assert_eq!(rows[2].status(), 0, "PowerShell 正文中断时没有状态码");
            } else {
                assert!(rows[2].limited(), "{case}: 429 后正文中断仍算限流");
            }
            assert_eq!(rows[3].status(), 302, "{case}: 不跟随跳转");
            assert_eq!(rows[3].body(), "", "{case}: 空正文是空字符串");
            let hits = hits.lock().unwrap().clone();
            assert_eq!(
                hits,
                ["/ok", "/trunc", "/limit", "/moved"],
                "{case}: 没有跟随跳转或重复请求"
            );
        }
    }
}
