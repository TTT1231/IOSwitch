//! 测试页的固定用例，覆盖真实环境验收及日常客户端的实际请求。
//! 用例不接受外部传入的命令，只运行这里写好的检查。

use std::{
    collections::HashSet,
    io::{self, Read, Write},
    net::{IpAddr, Ipv4Addr, TcpListener},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use serde::Serialize;

use crate::network::{
    Connection, Endpoint, Manager, Status, UdpEndpoint,
    observe::{DnsCacheEntry, dns_cache_snapshot},
    system,
};

const CASES: &[(&str, &str, &str)] = &[
    (
        "B01",
        "内核只有两个监听，都在 127.0.0.1",
        "Get-NetTCPConnection -State Listen -OwningProcess <内核 PID>",
    ),
    (
        "B02",
        "无密钥不能访问 Controller",
        "curl.exe -s --noproxy '*' http://127.0.0.1:<控制端口>/version",
    ),
    (
        "B03",
        "出口与档案一致，且本次请求经过 profile-proxy",
        "curl.exe -s --noproxy '' -x <代理> https://api.ipify.org",
    ),
    (
        "B04",
        "curl 继承档案代理环境",
        "curl.exe -s https://api.ipify.org",
    ),
    (
        "B05",
        "子进程中的 curl 也继承代理环境",
        "pwsh -NoProfile -Command 'curl.exe -s https://api.ipify.org'",
    ),
    (
        "B06",
        "Git 和 npm 经档案线路访问",
        "git ls-remote https://github.com/MetaCubeX/mihomo HEAD；npm view typescript version",
    ),
    (
        "B07",
        "本机服务可访问",
        "curl.exe --noproxy '' -x <代理> http://127.0.0.1:<端口>/ 与 localhost:<端口>",
    ),
    (
        "B08",
        "回连、遥测和 IPv6 被拒绝",
        "curl.exe --noproxy '' -x <代理> <Controller、Listener、四类遥测、IPv6>",
    ),
    (
        "B09",
        "未授权的局域网设备被拒绝",
        "curl.exe --noproxy '' -x <代理> http://<内网 IPv4>:<端口>/",
    ),
    (
        "B10",
        "旧内核和旧端口已清理",
        "Get-Process -Id <旧内核>；Get-NetTCPConnection -LocalPort <旧端口>",
    ),
    (
        "B11",
        "宿主机网络设置没有变化",
        "Compare-Object <激活前的宿主机设置> <当前设置>",
    ),
    (
        "B12",
        "切换档案或节点后的 B01 到 B04",
        "依次运行 B01 到 B04",
    ),
    (
        "D01",
        "Python 标准库继承档案代理",
        "python -c \"import urllib.request as r; print(r.urlopen('https://api.ipify.org', timeout=15).read().decode())\"",
    ),
    (
        "D02",
        "Node.js fetch 继承档案代理",
        "node -e \"fetch('https://api.ipify.org', {signal: AbortSignal.timeout(15000)}).then(r => r.text()).then(console.log)\"",
    ),
    (
        "D03",
        "Node.js https.get 继承档案代理",
        "node -e \"require('node:https').get('https://api.ipify.org', r => r.pipe(process.stdout))\"",
    ),
    (
        "D04",
        "PowerShell 原生请求继承档案代理",
        "Invoke-RestMethod https://api.ipify.org -TimeoutSec 15",
    ),
];

#[derive(Clone, Debug, Serialize)]
pub struct CaseInfo {
    pub id: String,
    pub title: String,
    pub command: String,
}

pub fn cases() -> Vec<CaseInfo> {
    CASES
        .iter()
        .map(|(id, title, command)| CaseInfo {
            id: (*id).into(),
            title: (*title).into(),
            command: (*command).into(),
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Passed,
    Failed,
    Unexecuted,
}

impl Verdict {
    pub fn label(self) -> &'static str {
        match self {
            Self::Passed => "通过",
            Self::Failed => "失败",
            Self::Unexecuted => "未执行",
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct TestResult {
    pub id: String,
    pub title: String,
    pub command: String,
    pub verdict: Verdict,
    pub output: String,
    pub route: Option<String>,
    pub exit_code: Option<i32>,
    pub duration_ms: u64,
    pub detail: Option<String>,
    /// DNS 缓存前后快照证据；None 表示该用例没有真实域名目标，未做 DNS 观测
    pub dns: Option<String>,
    /// 命令进程树的本地 UDP 端点证据；None 表示未运行命令
    pub udp: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SwitchRecord {
    pub from: String,
    pub to: String,
    pub old_core_pid: u32,
    pub old_proxy_port: u16,
    pub old_controller_port: u16,
}

pub struct TestContext {
    pub host_file: PathBuf,
    pub host_ready: bool,
    pub last_switch: Option<SwitchRecord>,
    /// 当前环境由切换档案或节点得到
    pub switched: bool,
}

pub struct TestRunner<'a> {
    manager: &'a Manager,
    context: &'a TestContext,
}

impl<'a> TestRunner<'a> {
    pub fn new(manager: &'a Manager, context: &'a TestContext) -> Self {
        Self { manager, context }
    }

    pub fn run(&self, id: &str) -> Result<TestResult, String> {
        let (_, title, command) = CASES
            .iter()
            .find(|(case, _, _)| *case == id)
            .ok_or_else(|| format!("未知测试用例 {id}"))?;
        let started = Instant::now();
        let state = self.manager.state();
        if state.status != Status::Running || state.endpoint.is_none() {
            return Ok(self.result(
                id,
                title,
                command,
                Verdict::Unexecuted,
                "没有激活的档案，未执行".into(),
                None,
                None,
                started,
                None,
            ));
        }
        let endpoint = state.endpoint.unwrap();
        let expected = state.exit_ip.map(|ip| ip.to_string()).unwrap_or_default();
        match id {
            "B01" => Ok(self.script_case(
                id,
                title,
                command,
                b01_script(endpoint),
                vec![],
                None,
                Duration::from_secs(20),
                None,
                started,
            )),
            "B02" => Ok(self.script_case(
                id,
                title,
                command,
                b02_script(endpoint),
                vec![],
                None,
                Duration::from_secs(20),
                None,
                started,
            )),
            "B03" => Ok(self.script_case(
                id,
                title,
                command,
                b03_script(endpoint, &expected),
                vec!["api.ipify.org".into()],
                Some("profile-proxy"),
                Duration::from_secs(40),
                None,
                started,
            )),
            "B04" => Ok(self.script_case(
                id,
                title,
                command,
                b04_script(&expected),
                vec!["api.ipify.org".into()],
                Some("profile-proxy"),
                Duration::from_secs(40),
                None,
                started,
            )),
            "B05" => Ok(self.script_case(
                id,
                title,
                command,
                b05_script(&expected),
                vec!["api.ipify.org".into()],
                Some("profile-proxy"),
                Duration::from_secs(40),
                None,
                started,
            )),
            "B06" => Ok(self.script_case(
                id,
                title,
                command,
                b06_script(),
                vec!["github.com".into(), "registry.npmjs.org".into()],
                Some("profile-proxy"),
                Duration::from_secs(90),
                None,
                started,
            )),
            "D01" | "D02" | "D03" | "D04" => Ok(self.script_case(
                id,
                title,
                command,
                client_script(command, &expected),
                vec!["api.ipify.org".into()],
                Some("profile-proxy"),
                Duration::from_secs(30),
                Some(2),
                started,
            )),
            "B07" => {
                let server = match LocalServer::start(Ipv4Addr::LOCALHOST) {
                    Ok(server) => server,
                    Err(error) => {
                        return Ok(self.result(
                            id,
                            title,
                            command,
                            Verdict::Unexecuted,
                            format!("无法建立本机测试服务：{error}"),
                            None,
                            None,
                            started,
                            None,
                        ));
                    }
                };
                Ok(self.script_case(
                    id,
                    title,
                    command,
                    b07_script(server.port, endpoint),
                    vec![],
                    None,
                    Duration::from_secs(30),
                    None,
                    started,
                ))
            }
            "B08" => Ok(self.script_case(
                id,
                title,
                command,
                b08_script(endpoint),
                vec![
                    format!("127.0.0.1:{}", endpoint.controller_port),
                    format!("localhost:{}", endpoint.proxy_port),
                    "http-intake.logs.datadoghq.com".into(),
                    "browser-intake-datadoghq.com".into(),
                    "o1.ingest.sentry.io".into(),
                    "static.cloudflareinsights.com".into(),
                    "2606:4700:4700::1111".into(),
                ],
                Some("REJECT"),
                Duration::from_secs(90),
                None,
                started,
            )),
            "B09" => {
                let Some(ip) = system::lan_ipv4() else {
                    return Ok(self.result(
                        id,
                        title,
                        command,
                        Verdict::Unexecuted,
                        "没有可用的内网 IPv4 地址，未执行".into(),
                        None,
                        None,
                        started,
                        None,
                    ));
                };
                let server = match LocalServer::start(ip) {
                    Ok(server) => server,
                    Err(error) => {
                        return Ok(self.result(
                            id,
                            title,
                            command,
                            Verdict::Unexecuted,
                            format!("无法在局域网地址上建立测试服务：{error}"),
                            None,
                            None,
                            started,
                            None,
                        ));
                    }
                };
                let target = format!("{ip}:{}", server.port);
                Ok(self.script_case(
                    id,
                    title,
                    command,
                    b09_script(&target, endpoint),
                    vec![target],
                    Some("REJECT"),
                    Duration::from_secs(40),
                    Some(2),
                    started,
                ))
            }
            "B10" => {
                let Some(switch) = &self.context.last_switch else {
                    return Ok(self.result(
                        id,
                        title,
                        command,
                        Verdict::Unexecuted,
                        "尚未切换过档案或节点，未执行".into(),
                        None,
                        None,
                        started,
                        None,
                    ));
                };
                Ok(self.script_case(
                    id,
                    title,
                    command,
                    b10_script(switch),
                    vec![],
                    None,
                    Duration::from_secs(30),
                    None,
                    started,
                ))
            }
            "B11" => {
                if !self.context.host_ready {
                    return Ok(self.result(
                        id,
                        title,
                        command,
                        Verdict::Unexecuted,
                        "没有记录激活前的宿主机网络设置，未执行".into(),
                        None,
                        None,
                        started,
                        None,
                    ));
                }
                Ok(self.script_case(
                    id,
                    title,
                    command,
                    b11_script(&self.context.host_file),
                    vec![],
                    None,
                    Duration::from_secs(30),
                    None,
                    started,
                ))
            }
            "B12" => {
                if !self.context.switched {
                    return Ok(self.result(
                        id,
                        title,
                        command,
                        Verdict::Unexecuted,
                        "需要先切换档案或节点，未执行".into(),
                        None,
                        None,
                        started,
                        None,
                    ));
                }
                let mut verdict = Verdict::Passed;
                let mut output = String::new();
                let mut routes = vec![];
                let mut dns = vec![];
                let mut udp = vec![];
                for sub in ["B01", "B02", "B03", "B04"] {
                    match self.run(sub) {
                        Ok(result) => {
                            if result.verdict == Verdict::Failed {
                                verdict = Verdict::Failed;
                            } else if result.verdict == Verdict::Unexecuted
                                && verdict != Verdict::Failed
                            {
                                verdict = Verdict::Unexecuted;
                            }
                            let first = result.output.lines().next().unwrap_or_default();
                            output.push_str(&format!(
                                "{} {}  {}\n",
                                result.id,
                                result.verdict.label(),
                                first
                            ));
                            if let Some(evidence) = &result.dns {
                                dns.push(tag_evidence(&result.id, evidence));
                            }
                            if let Some(evidence) = &result.udp {
                                udp.push(tag_evidence(&result.id, evidence));
                            }
                            if let Some(route) = result.route
                                && !routes.contains(&route)
                            {
                                routes.push(route);
                            }
                        }
                        Err(error) => {
                            verdict = Verdict::Failed;
                            output.push_str(&format!("{sub} 失败  {error}\n"));
                        }
                    }
                }
                let mut summary = self.result(
                    id,
                    title,
                    command,
                    verdict,
                    output.trim_end().into(),
                    (!routes.is_empty()).then(|| routes.join("\n")),
                    None,
                    started,
                    None,
                );
                summary.dns = (!dns.is_empty()).then(|| dns.join("\n"));
                summary.udp = (!udp.is_empty()).then(|| udp.join("\n"));
                Ok(summary)
            }
            _ => Err(format!("未知测试用例 {id}")),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn script_case(
        &self,
        id: &str,
        title: &str,
        command: &str,
        script: String,
        targets: Vec<String>,
        expected_route: Option<&str>,
        timeout: Duration,
        unexecuted_exit: Option<i32>,
        started: Instant,
    ) -> TestResult {
        let args = vec![
            "-NoProfile".to_string(),
            "-NonInteractive".to_string(),
            "-Command".to_string(),
            script,
        ];
        // 只对真实域名读取 DNS 缓存；IP、localhost 和 IPv6 字面量不产生缓存证据。
        let domains = real_domains(&targets);
        let pwsh_path = crate::app::powershell();
        let dns_before = if domains.is_empty() {
            None
        } else {
            Some(match pwsh_path {
                Some(path) => dns_cache_snapshot(path),
                None => Err("找不到 PowerShell 7，无法读取 DNS 缓存".into()),
            })
        };
        let Some(pwsh) = pwsh_path.and_then(|path| path.to_str()) else {
            let mut result = self.result(
                id,
                title,
                command,
                Verdict::Unexecuted,
                "找不到 PowerShell 7，未执行".into(),
                None,
                None,
                started,
                None,
            );
            result.dns = (!domains.is_empty())
                .then(|| "未执行（找不到 PowerShell 7，无法读取 DNS 缓存）".into());
            result.udp = Some("未执行（未运行命令，无 UDP 端点采样）".into());
            return result;
        };
        let offset = self.manager.log_offset();
        let output = match self.manager.run_command(pwsh, &args, timeout) {
            Ok(output) => output,
            Err(error) => {
                let state = self.manager.state();
                let verdict = if state.status != Status::Running {
                    Verdict::Unexecuted
                } else {
                    Verdict::Failed
                };
                let dns_after = (!domains.is_empty()).then(|| dns_cache_snapshot(Path::new(pwsh)));
                let mut result = self.result(
                    id,
                    title,
                    command,
                    verdict,
                    String::new(),
                    None,
                    None,
                    started,
                    Some(error.to_string()),
                );
                result.dns = dns_observation(&domains, dns_before, dns_after);
                result.udp = Some("未执行（命令未成功结束，未采样 UDP 端点）".into());
                return result;
            }
        };
        let dns_after = (!domains.is_empty()).then(|| dns_cache_snapshot(Path::new(pwsh)));
        let dns = dns_observation(&domains, dns_before, dns_after);
        let udp = Some(udp_evidence(&output.udp));
        let mut text = output.stdout.trim().to_string();
        if !output.stderr.trim().is_empty() {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str("[stderr]\n");
            text.push_str(output.stderr.trim());
        }
        if unexecuted_exit.is_some() && unexecuted_exit == output.code {
            let mut result = self.result(
                id,
                title,
                command,
                Verdict::Unexecuted,
                text,
                None,
                output.code,
                started,
                None,
            );
            result.dns = dns;
            result.udp = udp;
            return result;
        }
        let mut verdict = if output.code == Some(0) {
            Verdict::Passed
        } else {
            Verdict::Failed
        };
        let mut detail =
            (output.code != Some(0)).then(|| format!("命令退出码 {}", output.code.unwrap_or(-1)));
        let mut route = None;
        if let Some(expected_route) = expected_route
            && !targets.is_empty()
        {
            let connections = if expected_route == "profile-proxy" {
                let endpoint = self.manager.state().endpoint;
                match output
                    .connections
                    .and_then(|rows| check_listener(rows, endpoint))
                {
                    Ok(rows) => Some(rows),
                    Err(reason) => {
                        verdict = Verdict::Failed;
                        detail = Some(reason);
                        Some(vec![])
                    }
                }
            } else {
                None
            };
            let deadline = Instant::now() + Duration::from_secs(3);
            let lines = loop {
                let log = self.manager.log_since(offset);
                let lines: Vec<_> = targets
                    .iter()
                    .filter_map(|target| {
                        route_line(&log, target, expected_route, connections.as_deref())
                    })
                    .collect();
                if lines.len() == targets.len() || detail.is_some() || Instant::now() >= deadline {
                    break lines;
                }
                thread::sleep(Duration::from_millis(100));
            };
            route = (!lines.is_empty()).then(|| lines.join("\n"));
            if lines.len() != targets.len() {
                verdict = Verdict::Failed;
                detail.get_or_insert_with(|| format!("缺少本次请求的 {expected_route} 线路记录"));
            }
        }
        let mut result = self.result(
            id,
            title,
            command,
            verdict,
            text,
            route,
            output.code,
            started,
            detail,
        );
        result.dns = dns;
        result.udp = udp;
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn result(
        &self,
        id: &str,
        title: &str,
        command: &str,
        verdict: Verdict,
        output: String,
        route: Option<String>,
        exit_code: Option<i32>,
        started: Instant,
        detail: Option<String>,
    ) -> TestResult {
        TestResult {
            id: id.into(),
            title: title.into(),
            command: command.into(),
            verdict,
            output,
            route,
            exit_code,
            duration_ms: started.elapsed().as_millis() as u64,
            detail,
            dns: None,
            udp: None,
        }
    }
}

/// 从测试目标里筛出真实域名。IP、localhost 和端口都保留给 TCP 归属核对，不做 DNS 缓存观测。
fn real_domains(targets: &[String]) -> Vec<String> {
    let mut domains: Vec<String> = vec![];
    for target in targets {
        let Some(host) = target_host(target) else {
            continue;
        };
        if host == "localhost" || host.ends_with(".localhost") || !host.contains('.') {
            continue;
        }
        if !domains.contains(&host) {
            domains.push(host);
        }
    }
    domains
}

fn target_host(target: &str) -> Option<String> {
    let target = target.trim();
    if target.is_empty() {
        return None;
    }
    let host = if let Some(rest) = target.strip_prefix('[') {
        rest.split_once(']').map(|(host, _)| host)?
    } else if target.parse::<IpAddr>().is_ok() {
        return None;
    } else if target.matches(':').count() == 1 {
        let (host, port) = target.rsplit_once(':')?;
        if port.parse::<u16>().is_ok() {
            host
        } else {
            target
        }
    } else if target.contains(':') {
        return None;
    } else {
        target
    };
    let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() || host.parse::<IpAddr>().is_ok() {
        return None;
    }
    Some(host)
}

fn dns_observation(
    domains: &[String],
    before: Option<Result<Vec<DnsCacheEntry>, String>>,
    after: Option<Result<Vec<DnsCacheEntry>, String>>,
) -> Option<String> {
    if domains.is_empty() {
        return None;
    }
    let before = before.unwrap_or_else(|| Err("测试前快照未执行".into()));
    let after = after.unwrap_or_else(|| Err("测试后快照未执行".into()));
    Some(dns_evidence(domains, &before, &after))
}

/// 把前后两次 DNS 缓存快照整理成测试页与终端共用的证据文本。
///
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

fn tag_evidence(id: &str, evidence: &str) -> String {
    evidence
        .lines()
        .map(|line| format!("[{id}] {line}"))
        .collect::<Vec<_>>()
        .join("\n")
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

/// 直接绑定订阅节点时，Mihomo 在线路名后附加方括号包围的当前成员。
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

/// 后台出口探测和其他应用也会访问相同域名，必须按本次命令进程树的源端口归属。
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

fn route_line(
    log: &str,
    target: &str,
    route: &str,
    connections: Option<&[Connection]>,
) -> Option<String> {
    if let Some(rows) = connections {
        let (row, line) = profile_request(log, target, rows)?;
        return Some(format!("PID {} → {}\n{line}", row.pid, row.peer));
    }
    log.lines()
        .rev()
        .find(|line| line.contains(target) && line.contains(route))
        .map(str::to_owned)
}

struct LocalServer {
    port: u16,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl LocalServer {
    fn start(ip: Ipv4Addr) -> io::Result<Self> {
        let listener = TcpListener::bind((ip, 0))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let thread = thread::spawn(move || {
            while !flag.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                        let mut buffer = [0u8; 1024];
                        let _ = stream.read(&mut buffer);
                        let body = "ok";
                        let reply = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(reply.as_bytes());
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(Self {
            port,
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for LocalServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

const HEADER: &str =
    "[Console]::OutputEncoding = [Text.Encoding]::UTF8\n$ProgressPreference = 'SilentlyContinue'\n";

fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn proxy_url(endpoint: Endpoint) -> String {
    format!("http://127.0.0.1:{}", endpoint.proxy_port)
}

fn b01_script(endpoint: Endpoint) -> String {
    format!(
        "{HEADER}$corePid = {}\n\
$listen = @(Get-NetTCPConnection -State Listen -OwningProcess $corePid)\n\
$outside = @($listen | Where-Object LocalAddress -ne '127.0.0.1')\n\
$name = (Get-Process -Id $corePid).Name\n\
$ports = ($listen | Sort-Object LocalPort | ForEach-Object {{ $_.LocalPort }}) -join ', '\n\
if ($name -match 'mihomo' -and $listen.Count -eq 2 -and $outside.Count -eq 0) {{\n  \
\"通过  进程 $name，端口 $ports\"\n  exit 0\n}}\n\
\"失败  进程 $name，端口 $ports，非回环 $($outside.Count)\"\nexit 1\n",
        endpoint.core_pid
    )
}

fn b02_script(endpoint: Endpoint) -> String {
    format!(
        "{HEADER}$code = curl.exe -s -o NUL -w '%{{http_code}}' --noproxy '*' \"http://127.0.0.1:{}/version\"\n\
\"状态码 $code\"\nif ($code -eq '401') {{ exit 0 }}\nexit 1\n",
        endpoint.controller_port
    )
}

fn b03_script(endpoint: Endpoint, expected: &str) -> String {
    format!(
        "{HEADER}$proxy = {proxy}\n$expected = {expected}\n\
$actual = curl.exe -s --max-time 15 --noproxy '' -x $proxy https://api.ipify.org\n\
if ($actual -eq $expected) {{ \"档案 $actual\"; exit 0 }}\n\
\"档案 $actual，记录 $expected\"\nexit 1\n",
        proxy = quote(&proxy_url(endpoint)),
        expected = quote(expected)
    )
}

fn b04_script(expected: &str) -> String {
    format!(
        "{HEADER}$ip = curl.exe -s --max-time 15 https://api.ipify.org\n\
if ($ip -eq {expected}) {{ \"出口 $ip\"; exit 0 }}\n\
\"出口 $ip，记录 {expected}\"\nexit 1\n",
        expected = quote(expected)
    )
}

fn b05_script(expected: &str) -> String {
    format!(
        "{HEADER}$ip = pwsh -NoProfile -Command 'curl.exe -s --max-time 15 https://api.ipify.org'\n\
if ($ip -eq {expected}) {{ \"子进程出口 $ip\"; exit 0 }}\n\
\"子进程出口 $ip，记录 {expected}\"\nexit 1\n",
        expected = quote(expected)
    )
}

fn client_script(command: &str, expected: &str) -> String {
    // command 只来自固定 CASES 表。PowerShell 直接派生客户端，不给请求额外指定代理。
    let tool = command.split_whitespace().next().unwrap();
    format!(
        "{HEADER}$ErrorActionPreference = 'Stop'\n\
if (!(Get-Command {tool} -ErrorAction SilentlyContinue)) {{ '找不到 {tool}，未执行'; exit 2 }}\n\
$ip = {command}\n\
if ($LASTEXITCODE -and $LASTEXITCODE -ne 0) {{ exit 1 }}\n\
if ($ip -is [string] -and $ip.Trim() -eq {expected}) {{ \"出口 $ip\"; exit 0 }}\n\
'未取得档案记录的出口 IPv4'\nexit 1\n",
        expected = quote(expected),
    )
}

fn b06_script() -> String {
    format!(
        "{HEADER}$git = & git ls-remote https://github.com/MetaCubeX/mihomo HEAD 2>&1\n\
$gitExit = $LASTEXITCODE\n\
$npm = & npm view typescript version --registry=https://registry.npmjs.org --prefer-online 2>&1\n\
$npmExit = $LASTEXITCODE\n\
\"git 退出码 $gitExit\"\n\
$git | Select-Object -First 1 | ForEach-Object {{ \"git: $_\" }}\n\
\"npm 退出码 $npmExit\"\n\
$npm | Select-Object -First 1 | ForEach-Object {{ \"npm: $_\" }}\n\
if ($gitExit -eq 0 -and $npmExit -eq 0) {{ exit 0 }}\nexit 1\n"
    )
}

fn b07_script(port: u16, endpoint: Endpoint) -> String {
    format!(
        "{HEADER}$proxy = {proxy}\n$ok = $true\n\
foreach ($name in '127.0.0.1', 'localhost') {{\n  \
$body = curl.exe -s --max-time 15 --noproxy '' -x $proxy \"http://${{name}}:{port}/\"\n  \
\"$name => $body\"\n  if ($body -ne 'ok') {{ $ok = $false }}\n}}\n\
if ($ok) {{ exit 0 }}\nexit 1\n",
        proxy = quote(&proxy_url(endpoint))
    )
}

fn b08_script(endpoint: Endpoint) -> String {
    format!(
        "{HEADER}$proxy = {proxy}\n\
$cases = @(\n\
  @{{ Url = 'http://127.0.0.1:{ctl}/version'; Target = '127.0.0.1:{ctl}' }},\n\
  @{{ Url = 'http://localhost:{port}/'; Target = 'localhost:{port}' }},\n\
  @{{ Url = 'https://http-intake.logs.datadoghq.com/'; Target = 'http-intake.logs.datadoghq.com' }},\n\
  @{{ Url = 'https://browser-intake-datadoghq.com/'; Target = 'browser-intake-datadoghq.com' }},\n\
  @{{ Url = 'https://o1.ingest.sentry.io/'; Target = 'o1.ingest.sentry.io' }},\n\
  @{{ Url = 'https://static.cloudflareinsights.com/'; Target = 'static.cloudflareinsights.com' }},\n\
  @{{ Url = 'https://[2606:4700:4700::1111]/'; Target = '2606:4700:4700::1111' }}\n\
)\n$ok = $true\n\
foreach ($c in $cases) {{\n  \
$code = curl.exe -s -o NUL -w '%{{http_code}}' --max-time 15 --noproxy '' -x $proxy $c.Url\n  \
\"$($c.Target) => $code\"\n  if ($code -match '^(2|3|4)') {{ $ok = $false }}\n}}\n\
if ($ok) {{ exit 0 }}\nexit 1\n",
        proxy = quote(&proxy_url(endpoint)),
        ctl = endpoint.controller_port,
        port = endpoint.proxy_port
    )
}

fn b09_script(target: &str, endpoint: Endpoint) -> String {
    format!(
        "{HEADER}$proxy = {proxy}\n$lan = {target}\n\
$code = curl.exe -s -o NUL -w '%{{http_code}}' --max-time 5 --noproxy '*' \"http://$lan/\"\n\
if ($code -eq '000') {{ '未执行  对照请求无法访问该设备'; exit 2 }}\n\
$code = curl.exe -s -o NUL -w '%{{http_code}}' --max-time 15 --noproxy '' -x $proxy \"http://$lan/\"\n\
\"$lan => $code\"\n\
if ($code -notmatch '^(2|3|4)') {{ exit 0 }}\nexit 1\n",
        proxy = quote(&proxy_url(endpoint)),
        target = quote(target)
    )
}

fn b10_script(record: &SwitchRecord) -> String {
    format!(
        "{HEADER}$oldPid = {}\n\
$process = Get-Process -Id $oldPid -ErrorAction SilentlyContinue | Where-Object Name -match 'mihomo'\n\
$ports = @(Get-NetTCPConnection -State Listen -LocalPort {}, {} -ErrorAction SilentlyContinue)\n\
if (-not $process -and $ports.Count -eq 0) {{ '通过  旧内核与旧端口均已清理'; exit 0 }}\n\
\"失败  进程 $($process.Id)，端口 $(($ports | ForEach-Object LocalPort) -join ', ')\"\nexit 1\n",
        record.old_core_pid, record.old_proxy_port, record.old_controller_port
    )
}

fn b11_script(host_file: &Path) -> String {
    let host_file = quote(&host_file.display().to_string());
    format!(
        "{HEADER}{host_net}\
$before = Get-Content {host_file}\n\
$after = (Get-HostNet) -split '\\r?\\n'\n\
$diff = Compare-Object $before $after\n\
if ($diff) {{ '有变化'; $diff | ForEach-Object {{ \"  $($_.InputObject) => $($_.SideIndicator)\" }}; exit 1 }}\n\
'没有变化'\nexit 0\n",
        host_net = host_net_function(),
    )
}

/// 记录激活前宿主机网络设置，供 B11 对比
pub fn host_snapshot_script() -> String {
    format!("{HEADER}{}Get-HostNet\n", host_net_function())
}

fn host_net_function() -> String {
    "\
function Get-HostNet {\n\
    $key = 'HKCU:\\Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings'\n\
    [ordered]@{\n\
        Proxy    = Get-ItemProperty $key | Select-Object ProxyEnable, ProxyServer, AutoConfigURL\n\
        Env      = 'http_proxy', 'https_proxy', 'all_proxy', 'no_proxy' | ForEach-Object { \"$_=\" + [Environment]::GetEnvironmentVariable($_, 'User') }\n\
        Adapters = @(Get-NetAdapter | Sort-Object Name | ForEach-Object Name)\n\
    } | ConvertTo-Json -Depth 4\n\
}\n\
"
    .to_string()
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
        let matched =
            |line: &str| route_line(line, "api.ipify.org", "profile-proxy", Some(&rows)).is_some();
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
    fn only_real_domain_targets_are_observed() {
        let targets: Vec<String> = [
            "api.ipify.org",
            "API.IPIFY.ORG.",
            "127.0.0.1:52002",
            "localhost:7897",
            "2606:4700:4700::1111",
            "[2001:db8::1]:443",
            "github.com",
        ]
        .iter()
        .map(|value| (*value).into())
        .collect();
        assert_eq!(real_domains(&targets), vec!["api.ipify.org", "github.com"]);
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
