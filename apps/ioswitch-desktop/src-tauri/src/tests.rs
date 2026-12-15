//! 测试页的固定用例，覆盖真实环境验收的 B01 到 B12。
//! 用例不接受外部传入的命令，只运行这里写好的检查。

use std::{
    collections::HashSet,
    io::{self, Read, Write},
    net::{Ipv4Addr, TcpListener},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use serde::Serialize;

use crate::network::{Endpoint, Manager, Status, system};

const CASES: [(&str, &str, &str); 12] = [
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
    ("B12", "第二个档案的 B01 到 B04", "依次运行 B01 到 B04"),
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
    pub switched_profiles: HashSet<String>,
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
        let profile = state.profile.clone().unwrap_or_default();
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
                        "尚未切换过档案，未执行".into(),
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
                if !self.context.switched_profiles.contains(&profile) {
                    return Ok(self.result(
                        id,
                        title,
                        command,
                        Verdict::Unexecuted,
                        "需要先切换到另一个档案，未执行".into(),
                        None,
                        None,
                        started,
                        None,
                    ));
                }
                let mut verdict = Verdict::Passed;
                let mut output = String::new();
                let mut routes = vec![];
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
                Ok(self.result(
                    id,
                    title,
                    command,
                    verdict,
                    output.trim_end().into(),
                    (!routes.is_empty()).then(|| routes.join("\n")),
                    None,
                    started,
                    None,
                ))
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
        let offset = self.manager.log_offset();
        let output = match self.manager.run_command("pwsh", &args, timeout) {
            Ok(output) => output,
            Err(error) => {
                let state = self.manager.state();
                let verdict = if state.status != Status::Running {
                    Verdict::Unexecuted
                } else {
                    Verdict::Failed
                };
                return self.result(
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
            }
        };
        let mut text = output.stdout.trim().to_string();
        if !output.stderr.trim().is_empty() {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str("[stderr]\n");
            text.push_str(output.stderr.trim());
        }
        if unexecuted_exit == output.code {
            return self.result(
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
            let deadline = Instant::now() + Duration::from_secs(3);
            let found = loop {
                let text = self.manager.log_since(offset);
                let found = targets.iter().all(|target| {
                    text.lines()
                        .any(|line| line.contains(target) && line.contains(expected_route))
                });
                if found {
                    break true;
                }
                if Instant::now() >= deadline {
                    break false;
                }
                thread::sleep(Duration::from_millis(100));
            };
            let text = self.manager.log_since(offset);
            let mut lines = vec![];
            for target in &targets {
                if let Some(line) = text
                    .lines()
                    .filter(|line| line.contains(target) && line.contains(expected_route))
                    .last()
                {
                    if !lines.contains(&line.to_string()) {
                        lines.push(line.to_string());
                    }
                }
            }
            route = (!lines.is_empty()).then(|| lines.join("\n"));
            if !found {
                verdict = Verdict::Failed;
                detail = Some(format!("内核日志里没有看到 {expected_route} 线路"));
            }
        }
        self.result(
            id,
            title,
            command,
            verdict,
            text,
            route,
            output.code,
            started,
            detail,
        )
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
        }
    }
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

fn b11_script(host_file: &PathBuf) -> String {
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
