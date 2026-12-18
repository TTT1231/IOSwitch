//! 真实业务命令只在 ioswitch 的受管 PowerShell 里执行，附着模式核对原进程链。
use crate::{
    evidence::{self, Cache, DnsSeen, Fetched, Site, check_listener, udp_evidence},
    terminal,
    verdict::Verdict::{self, *},
};
use ioswitch_desktop_lib::network::{
    CommandOutput, Connection, Endpoint, Manager, observe::profile_request, run_observed,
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
    pub fn summary(&mut self, business: bool) {
        let real = |v: Option<Verdict>| v.unwrap_or(Unexecuted);
        let business = if business {
            real(self.parts[Part::Business as usize])
        } else {
            Unexecuted
        };
        let (ip, dns) = if self.simulated {
            (Unexecuted, Unexecuted)
        } else {
            (
                real(self.parts[Part::Ip as usize]),
                real(self.parts[Part::Dns as usize]),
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
        let work = dir.to_string_lossy().replace('\'', "''");
        let extra = extra.replace('\'', "''");
        let command = format!(
            "$case='{case}'\n$work='{work}'\n$extra='{extra}'\n$listener='http://127.0.0.1:{}'\n{}",
            self.at.proxy_port,
            include_str!("client.ps1")
        );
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

// ---------- IP 和 DNS 检测 ----------

const SITES: [&str; 4] = [
    "claude.ai",
    "api.anthropic.com",
    "chatgpt.com",
    "api.openai.com",
];
const CLIENTS: [(&str, &str); 2] = [("curl", "get-curl"), ("Node", "get-node")];

/// 一次 IP 或 DNS 用例收齐的证据。中途出错也照样返回，由调用方统一判定。
#[derive(Default)]
struct Fetch {
    rows: Option<Vec<Fetched>>,
    /// 线路核对失败、命令没跑完等，影响用到这次结果的检查。
    problem: Option<(Verdict, String)>,
    routes: Vec<String>,
    /// 找不到内核日志或 TCP 采样的目标。
    missing: Vec<String>,
}

fn token(len: usize) -> String {
    const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    (0..len)
        .map(|_| {
            CHARS[(getrandom::u64().unwrap_or_default() % CHARS.len() as u64) as usize] as char
        })
        .collect()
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

impl Report {
    fn scratch(&mut self) -> Option<PathBuf> {
        self.runs += 1;
        let dir = self.work.join(format!("ip-{}", self.runs));
        fs::create_dir(&dir).ok().map(|()| dir)
    }

    /// 由受管 PowerShell 依次访问 `urls`，再核对进程树只连了档案入口、内核日志里每个目标都经过 `profile-proxy`。
    fn fetch(&mut self, shell: &Shell<'_>, case: &str, urls: &[String], hosts: &[String]) -> Fetch {
        let mut fetch = Fetch::default();
        let Some(dir) = self.scratch() else {
            fetch.problem = Some((Unexecuted, "无法创建临时工作目录".into()));
            return fetch;
        };
        fetch.collect(shell, case, urls, hosts, &dir);
        if fs::remove_dir_all(&dir).is_err() {
            fetch.problem = Some((Failed, "未能清理临时目录".into()));
        }
        fetch
    }

    /// 只读查询本机 DNS 缓存里有没有这两个随机域名。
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

    /// 档案出口地区、网站出口地区、DNS 地区、本机 DNS 四项。模拟线路下不跑。
    pub fn ip_checks(&mut self, shell: &Shell<'_>) {
        let exit = IpAddr::V4(shell.exit);
        let mut requests = vec![];

        let mut sites = vec![];
        let mut site_problems = vec![];
        for (client, case) in CLIENTS {
            let urls = SITES.map(|h| format!("https://{h}/cdn-cgi/trace"));
            let fetch = self.fetch(shell, case, &urls, &SITES.map(String::from));
            site_problems.extend(
                fetch
                    .problem
                    .iter()
                    .map(|(v, r)| (*v, format!("{client}：{r}"))),
            );
            site_problems.extend(
                fetch
                    .missing
                    .iter()
                    .map(|m| (Unexecuted, format!("{client}：{m}"))),
            );
            for (i, host) in SITES.iter().enumerate() {
                let row = fetch.rows.as_ref().map(|rows| &rows[i]);
                sites.push(Site {
                    client,
                    host: (*host).into(),
                    trace: row.and_then(|r| evidence::parse_trace(r.status(), &r.body)),
                    limited: row.is_some_and(Fetched::limited),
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
            let fetch = self.fetch(shell, case, &urls, &domains);
            caches.push((client, self.cache(shell, &domains)));
            if let Some((verdict, reason)) = &fetch.problem {
                let item = (*verdict, format!("{client}：{reason}"));
                local_problems.push(item.clone());
                dns_problems.push(item);
            }
            local_problems.extend(
                fetch
                    .missing
                    .iter()
                    .map(|m| (Unexecuted, format!("{client}：{m}"))),
            );
            let replies = match &fetch.rows {
                Some(rows) => rows
                    .iter()
                    .map(|r| evidence::parse_dns_reply(r.status(), &r.body, &session))
                    .collect(),
                None => vec![Err("没有返回".into())],
            };
            let seen_now = DnsSeen {
                client,
                session,
                replies,
            };
            if let [Ok(first), Ok(second)] = seen_now.replies.as_slice() {
                late += second.iter().filter(|ip| !first.contains(ip)).count();
            }
            requests.push(json!({
                "client": client, "kind": "dns", "requests": fetch.rows, "routes": fetch.routes,
                "replies": seen_now.replies.iter().map(|r| match r {
                    Ok(ips) => json!(ips), Err(e) => json!({ "error": e })
                }).collect::<Vec<_>>()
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
        let mut geo_problem = None;
        if !ips.is_empty() {
            let urls: Vec<_> = ips
                .iter()
                .map(|ip| format!("https://ipleak.net/json/{ip}"))
                .collect();
            let fetch = self.fetch(shell, "get-curl", &urls, &["ipleak.net".into()]);
            geo_problem = fetch
                .problem
                .clone()
                .or_else(|| fetch.missing.first().map(|m| (Unexecuted, m.clone())))
                .map(|(v, r)| (v, format!("IPLeak 地区查询：{r}")));
            for (i, ip) in ips.iter().enumerate() {
                let row = fetch.rows.as_ref().map(|rows| &rows[i]);
                geo.push((
                    *ip,
                    row.and_then(|r| evidence::parse_geo(r.status(), &r.body, *ip)),
                ));
            }
            requests.push(json!({ "client": "curl", "kind": "geo", "requests": fetch.rows, "routes": fetch.routes, "geo": geo }));
        }
        let geo_problems: Vec<_> = geo_problem.into_iter().collect();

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
        let profile = settle(profile, if loc.is_none() { &geo_problems } else { &[] });
        let site = settle(evidence::judge_sites(&sites), &site_problems);
        dns_problems.extend(geo_problems.iter().cloned());
        let dns = settle(evidence::judge_dns(&seen, &geo), &dns_problems);
        let local = settle(evidence::judge_local(&caches, &[]), &local_problems);

        let sites_json: Vec<_> = sites
            .iter()
            .map(|s| json!({ "client": s.client, "host": s.host, "trace": s.trace, "limited": s.limited }))
            .collect();
        self.record_in(
            Part::Ip,
            "IP 检测/档案出口地区",
            profile.0,
            &profile.1,
            json!({ "exit": exit, "loc": code, "source": source }),
        );
        self.record_in(
            Part::Ip,
            "IP 检测/网站出口地区",
            site.0,
            &site.1,
            json!({ "sites": sites_json, "regions_effective": evidence::REGIONS_EFFECTIVE }),
        );
        self.record_in(Part::Dns, "DNS 检测/DNS 地区", dns.0, &dns.1, json!({
                "servers": servers, "geo": geo,
                "seen": seen.iter().map(|s| json!({ "client": s.client, "session": s.session, "servers": s.servers() })).collect::<Vec<_>>()
            }));
        self.record_in(
            Part::Dns,
            "DNS 检测/本机 DNS",
            local.0,
            &local.1,
            json!({ "caches": caches.iter().map(|(c, cache)| json!({ "client": c, "cache": format!("{cache:?}") })).collect::<Vec<_>>() }),
        );
        for text in evidence::ip_notes(exit, code.as_deref(), &sites, &geo, &servers) {
            self.note("IP 检测", &text, serde_json::Value::Null);
        }
        let total: usize = requests
            .iter()
            .filter_map(|r| r["requests"].as_array())
            .flatten()
            .filter_map(|r| r["attempts"].as_array())
            .map(Vec::len)
            .sum();
        let limited = requests
            .iter()
            .filter_map(|r| r["requests"].as_array())
            .flatten()
            .filter_map(|r| r["attempts"].as_array())
            .flatten()
            .filter(|a| a["status"] == 429)
            .count();
        let v4 = servers.iter().filter(|ip| ip.is_ipv4()).count();
        self.note(
            "IP 检测/统计",
            &format!(
                "第三方请求 {total} 次，限流 {limited} 次；DNS 服务器 IPv4 {v4} 个、IPv6 {} 个，第二次请求多出 {late} 个",
                servers.len() - v4
            ),
            json!({ "requests": requests }),
        );
    }
}

impl Fetch {
    fn collect(
        &mut self,
        shell: &Shell<'_>,
        case: &str,
        urls: &[String],
        hosts: &[String],
        dir: &Path,
    ) {
        if !shell.active() {
            self.problem = Some((Failed, "档案或内核已变化".into()));
            return;
        }
        let offset = fs::metadata(shell.log).map(|m| m.len());
        let timeout = Duration::from_secs(20 + 35 * urls.len() as u64);
        let out = match shell.run(case, &urls.join(" "), dir, timeout) {
            Ok(out) => out,
            Err(()) if shell.active() => {
                self.problem = Some((Unexecuted, "命令无法启动或超时".into()));
                return;
            }
            Err(()) => {
                self.problem = Some((Failed, "命令运行时档案停止".into()));
                return;
            }
        };
        match out.code {
            Some(0) => {}
            Some(2) => {
                self.problem = Some((Unexecuted, "缺少 curl 或 Node".into()));
                return;
            }
            Some(3) => {
                self.problem = Some((Failed, "PowerShell 代理环境与受管入口不符".into()));
                return;
            }
            code => {
                self.problem = Some((
                    Unexecuted,
                    format!("命令失败，退出码 {}", code.unwrap_or(-1)),
                ));
                return;
            }
        }
        self.rows = evidence::parse_fetched(&out.stdout, urls);
        if self.rows.is_none() {
            self.problem = Some((Unexecuted, "命令输出格式不对".into()));
        }
        if !shell.active() {
            self.problem = Some((Failed, "命令运行时档案或内核已变化".into()));
            return;
        }
        let rows = match out.connections {
            Ok(rows) if !rows.is_empty() => rows,
            Ok(_) => {
                self.missing.push("缺少本次进程树的 TCP 样本".into());
                return;
            }
            Err(_) => {
                self.missing.push("TCP 采样不可用".into());
                return;
            }
        };
        let rows = match check_listener(rows, Some(shell.at)) {
            Ok(rows) => rows,
            Err(reason) => {
                self.problem = Some((Failed, reason));
                return;
            }
        };
        let Ok(offset) = offset else {
            self.missing.push("缺少内核日志起始位置".into());
            return;
        };
        let until = Instant::now() + Duration::from_secs(3);
        loop {
            let log = read_log(shell.log, offset).unwrap_or_default();
            self.routes.clear();
            let mut absent = vec![];
            for host in hosts {
                match request_route(&log, host, &rows, false) {
                    Ok(Some(line)) => self.routes.push(line),
                    Ok(None) => absent.push(host.clone()),
                    Err(reason) => {
                        self.problem = Some((Failed, format!("{host}：{reason}")));
                        return;
                    }
                }
            }
            if absent.is_empty() {
                return;
            }
            if Instant::now() >= until {
                self.missing.extend(
                    absent
                        .into_iter()
                        .map(|h| format!("{h} 缺少 profile-proxy 日志")),
                );
                return;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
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
