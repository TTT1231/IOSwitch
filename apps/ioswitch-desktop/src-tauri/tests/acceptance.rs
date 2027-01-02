//! 本机网络验收。使用真实的 Mihomo，其余服务由 support/mock.mjs 模拟。
//! 运行前设置 IOSWITCH_MIHOMO，缺少内核时测试失败，不跳过。
//! 用 `pnpm test:rust` 运行。每个用例要用独立进程，直接用 cargo test 时必须加 `-- --test-threads=1`。
#![cfg(windows)]

use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream, UdpSocket},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, Stdio},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use clean_env as _;
use ioswitch_desktop_lib::{
    app::{Core, ShellId, ShellPatch},
    network::{
        App, ControllerProbe, Endpoint, Error, Host, Manager, Profile, Settings, Shell, Stall,
        Status, clash::ClashConfig, ipcheck, observe, render,
    },
    proxies::ProxyInfo,
    terminals::{self, Finder, Window},
};
use ioswitch_log::{Log, Options};
use ioswitch_terminal::{lan::Net, process::Refused};
use serde_json::{Value as Json, json};
use serde_yaml_ng::Value as Yaml;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

const EXIT: &str = "203.0.113.24";
const NONE: [u32; 0] = [];
const TELEMETRY: [&str; 14] = [
    "http-intake.logs.datadoghq.com",
    "browser-intake-datadoghq.com",
    "o1.ingest.sentry.io",
    "static.cloudflareinsights.com",
    "statsig.anthropic.com",
    "api.statsig.com",
    "statsigapi.net",
    "api.statsigcdn.com",
    "featuregates.org",
    "featureassets.org",
    "assetsconfigcdn.org",
    "prodregistryv2.org",
    "beyondwickedmapping.org",
    "events.statsigapi.net",
];
/// 订阅地址里的路径和 token，以及跳转后的 token，编码前后都算
const ADDRESS_SECRETS: [&str; 7] = [
    "airport-secret",
    "abc%2B1",
    "abc+1",
    "moved%2B1",
    "moved+1",
    "令牌",
    "%E4%BB%A4%E7%89%8C",
];
type SecretCase = (fn() -> String, Option<(u16, u16)>);

fn core() -> PathBuf {
    let path = PathBuf::from(std::env::var("IOSWITCH_MIHOMO").expect("未设置 IOSWITCH_MIHOMO"));
    assert!(path.is_file(), "找不到内核 {}", path.display());
    path
}

/// 所有模拟服务共用一张自签证书，返回 (目录, DER)。
/// 目录按测试进程隔离，避免并行运行验收测试时互相覆盖证书和私钥。
fn cert() -> &'static (PathBuf, Vec<u8>) {
    static CERT: OnceLock<(PathBuf, Vec<u8>)> = OnceLock::new();
    CERT.get_or_init(|| {
        let dir =
            PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("cert-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let key = rcgen::generate_simple_self_signed(vec![
            "exit.test".into(),
            "check.test".into(),
            "1.1.1.1".into(),
            "8.8.8.8".into(),
        ])
        .unwrap();
        fs::write(dir.join("cert.pem"), key.cert.pem()).unwrap();
        fs::write(dir.join("key.pem"), key.signing_key.serialize_pem()).unwrap();
        (dir, key.cert.der().to_vec())
    })
}

/// 本机的内网地址，用来模拟局域网设备。先看去外网走哪张网卡：CI 的机器有时自带 192.168.0.1 的
/// 虚拟网卡，用它的地址会被当成本机虚拟机，问的是整个网段。UDP 的 connect 不发数据
fn lan_ip() -> Ipv4Addr {
    let own = |target: &str| {
        let socket = UdpSocket::bind("0.0.0.0:0").unwrap();
        socket.connect(target).ok()?;
        match socket.local_addr().unwrap().ip() {
            std::net::IpAddr::V4(ip) if ip.is_private() => Some(ip),
            _ => None,
        }
    };
    (own("1.1.1.1:9").or_else(|| own("192.168.0.1:9"))).expect("需要一个内网 IPv4 地址")
}

/// 信任模拟的局域网设备
fn trust_lan(manager: &Manager) {
    manager
        .set_trusted(vec![Net::one(lan_ip()).unwrap()])
        .unwrap();
}

struct World {
    mock: Child,
    ports: Json,
    dir: PathBuf,
    settings: Settings,
}

impl World {
    fn new() -> Self {
        Self::with_lan(None)
    }

    fn with_lan(lan: Option<Ipv4Addr>) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        // 进程号会重复使用，以前没删掉的目录里有旧档案，加上时间才不会撞上
        let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_millis();
        let dir = std::env::temp_dir().join(format!(
            "ioswitch-test-{}-{now}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        let mut mock = Command::new("node")
            // 模拟服务不需要窗口；测试进程临时离开控制台时也不会弹出来
            .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
            .arg(support("mock.mjs"))
            .arg(&cert().0)
            .args(lan.map(|ip| ip.to_string()))
            .stdout(Stdio::piped())
            .spawn()
            .expect("需要 node");
        let mut line = String::new();
        BufReader::new(mock.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let ports: Json = serde_json::from_str(&line).expect("模拟服务没有启动");

        let mut settings = Settings::new(core(), dir.join("run"), dir.join("core.log"));
        settings.log = Log::start(Options::new(dir.join("logs")));
        settings.exit_url = "https://exit.test/ip".into();
        settings.exit_ca = Some(cert().1.clone());
        settings.hide_console = true;
        settings.nameservers = ["1.1.1.1", "8.8.8.8"]
            .map(|ip| format!("https://{ip}/dns-query#profile-proxy&skip-cert-verify=true"))
            .to_vec();
        settings.system_dns = vec![format!("udp://127.0.0.1:{}", ports["dns"])];
        settings.timeout = Duration::from_secs(3);
        // 全新的 CI 机器第一次启动 Chrome 慢，核对实测要 16 到 39 秒，正式版的 20 秒不够
        settings.browser.check = Duration::from_secs(90);
        // 出口检查会经节点发请求，只在专门的用例里打开，免得干扰其他用例核对的请求
        settings.ip_check = None;
        // CI 的机器没装这个
        settings.claude_guard = std::sync::Arc::new(|| Some(true));
        // 不看开发的电脑上别的软件设的
        settings.claude_policy = std::sync::Arc::new(|| Ok(vec![]));
        // 模拟的局域网设备就在这台电脑上，不能当成自己的放行；断网保护的规则也不真的改
        settings.own_ips = std::sync::Arc::new(Vec::new);
        settings.lan_rule = std::sync::Arc::new(|_, _, _| Ok(()));
        // 受管终端的窗口助手，由 pnpm test:rust 先构建
        settings.cli = std::env::var_os("IOSWITCH_CLI").map(PathBuf::from);
        Self {
            mock,
            ports,
            dir,
            settings,
        }
    }

    fn port(&self, name: &str) -> u16 {
        self.ports[name].as_u64().unwrap() as u16
    }

    fn profile(&self, name: &str) -> Profile {
        let node = format!(
            "{{name: 出口, type: socks5, server: 127.0.0.1, port: {}}}",
            self.port("socks")
        );
        Profile {
            id: name.into(),
            name: name.into(),
            chain: vec![serde_yaml_ng::from_str::<Yaml>(&node).unwrap().into()],
            exit_ip: Some(EXIT.parse().unwrap()),
            proxy: None,
        }
    }

    /// 修改模拟服务的行为，返回到目前为止收到的请求
    fn control(&self, query: &str) -> Json {
        let url = format!("http://127.0.0.1:{}/?{query}", self.port("control"));
        let start = Instant::now();
        let (code, body) = curl(&["--noproxy", "*", &url]);
        serde_json::from_str(&body).unwrap_or_else(|error| {
            let (took, running) = (start.elapsed(), alive(self.mock.id()));
            panic!("模拟服务没有响应：{error}，状态 {code}，用时 {took:?}，进程还在 {running}")
        })
    }

    /// 内核到目前为止的输出
    fn core_log(&self) -> String {
        fs::read_to_string(self.dir.join("core.log")).unwrap()
    }

    /// 写进网络日志的事件
    fn logged(&self, name: &str) -> Vec<Json> {
        assert!(self.settings.log.flush(Duration::from_secs(20)));
        let text = self.log_files().concat();
        let events = text.lines().map(|line| serde_json::from_str(line).unwrap());
        events.filter(|line: &Json| line["event"] == name).collect()
    }

    /// 全部日志文件的内容
    fn log_files(&self) -> Vec<String> {
        let list = |dir: &Path| -> Vec<PathBuf> {
            let entries = fs::read_dir(dir).into_iter().flatten();
            entries.map(|entry| entry.unwrap().path()).collect()
        };
        let folders = list(&self.dir.join("logs"));
        let files = folders.iter().filter(|dir| dir.is_dir());
        files
            .flat_map(|dir| list(dir))
            .map(|file| fs::read_to_string(file).unwrap())
            .collect()
    }

    fn saw(&self, kind: &str, text: &str) -> bool {
        self.control("")[kind]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x.as_str().unwrap().contains(text))
    }

    fn app(&self, name: &str) -> App {
        App {
            name: name.into(),
            program: "node".into(),
            args: vec![
                support("app.mjs").display().to_string(),
                self.dir.join(name).display().to_string(),
            ],
            cwd: None,
            console: false,
        }
    }

    /// 读取模拟应用和它的子进程写下的记录
    fn app_dumps(&self, name: &str) -> [Json; 2] {
        ["json", "child.json"].map(|suffix| {
            let path = self.dir.join(format!("{name}.{suffix}"));
            let mut found = None;
            wait(|| {
                found = fs::read_to_string(&path)
                    .ok()
                    .and_then(|text| serde_json::from_str(&text).ok());
                found.is_some()
            });
            found.unwrap_or_else(|| panic!("模拟应用没有启动：{}", path.display()))
        })
    }

    /// 最近一次启动的档案目录
    fn run_dir(&self) -> PathBuf {
        fs::read_dir(&self.settings.runtime_dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .max_by_key(|dir| {
                fs::metadata(dir.join("active.yaml"))
                    .and_then(|meta| meta.modified())
                    .ok()
            })
            .unwrap()
    }

    /// 只有核对通过的档案才保存控制信息，激活失败时不应出现
    fn controller_saved(&self) -> bool {
        fs::read_dir(&self.settings.runtime_dir).is_ok_and(|mut dirs| {
            dirs.any(|dir| dir.unwrap().path().join("mihomo-controller.json").exists())
        })
    }

    fn running_config(&self) -> Yaml {
        serde_yaml_ng::from_str(&fs::read_to_string(self.run_dir().join("active.yaml")).unwrap())
            .unwrap()
    }

    fn secret(&self) -> String {
        self.running_config()["secret"].as_str().unwrap().into()
    }

    /// 经 Listener 请求，返回响应和本次新增的内核日志
    fn rejected(&self, at: Endpoint, url: &str, target: &str) {
        self.rejected_by("127.0.0.1", at, url, target);
    }

    /// `host` 是入口的本机地址，终端和网页版各一个
    fn rejected_by(&self, host: &str, at: Endpoint, url: &str, target: &str) {
        let read = || self.core_log();
        let before = read().len();
        let (code, body) = via_host(host, at, url);
        assert!(
            !matches!(code.as_bytes()[0], b'2' | b'4'),
            "{url} 没有被拒绝：{code} {body}"
        );
        assert!(body.is_empty(), "{url} 返回了内容：{body}");
        let hit = wait(|| {
            read()[before..]
                .lines()
                .any(|line| line.contains(target) && line.contains("REJECT"))
        });
        assert!(hit, "{url} 失败了（{code}），但不是规则拒绝的：{}", read());
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = self.mock.kill();
        let _ = self.mock.wait();
        remove(&self.dir);
    }
}

fn left(dir: &Path) -> Vec<PathBuf> {
    let mut files = vec![];
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            // 链接不跟过去，里面是用户自己的文件
            match entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                true => {
                    // 空文件夹也可能是删不掉的那个
                    if fs::read_dir(entry.path()).is_ok_and(|mut own| own.next().is_none()) {
                        files.push(entry.path());
                    }
                    dirs.push(entry.path());
                }
                false => files.push(entry.path()),
            }
        }
    }
    files.truncate(20);
    files
}

/// 当前文件夹在里面，或者命令行提到它的进程
fn holders(dir: &Path) -> Vec<String> {
    let name = dir.file_name().unwrap().to_string_lossy().into_owned();
    let all = processes();
    let mine = all.processes().values().filter_map(|process| {
        let at = ioswitch_terminal::links::folder(process.pid().as_u32()).unwrap_or_default();
        let line = format!("{:?}", process.cmd());
        let own = at.to_string_lossy().contains(&name) || line.contains(&name);
        own.then(|| format!("{:?} 在 {} {line}", process.pid(), at.display()))
    });
    mine.collect()
}

/// 进程刚退出时文件可能还被占用，删一次会留下一半。目录里有环境变量，不能留在本机。
/// 换了用户目录的程序会让 Windows 在里面建打不开的链接，要用软件删账号的那套才删得掉
fn remove(dir: &Path) {
    let mut why = String::new();
    let gone = wait(|| {
        if let Err(error) = ioswitch_terminal::erase::delete(dir) {
            why = error.to_string();
        }
        !dir.exists()
    });
    // 测试已经失败时保留原来的错误
    if gone || thread::panicking() {
        return;
    }
    let holders = holders(dir);
    let why = format!(
        "临时目录没有删掉（{why}）：{}，还剩 {:?}，可能占着它的：{holders:?}",
        dir.display(),
        left(dir)
    );
    // GitHub 的机器用完就扔，留下文件不要紧，留下没关掉的程序才算错
    assert!(
        std::env::var_os("GITHUB_ACTIONS").is_some() && holders.is_empty(),
        "{why}"
    );
    eprintln!("{why}");
}

fn support(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/support")
        .join(name)
}

fn wait(mut done: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(10);
    while Instant::now() < end {
        if done() {
            return true;
        }
        thread::sleep(Duration::from_millis(100));
    }
    false
}

/// 返回 (状态码, 响应体)，连接失败时状态码为 000
fn curl(args: &[&str]) -> (String, String) {
    let output = Command::new("curl.exe")
        .args(["-s", "-S", "-k", "-m", "8", "-w", "\n%{http_code}"])
        .args(args)
        .env_remove("http_proxy")
        .env_remove("https_proxy")
        .env_remove("all_proxy")
        .env_remove("no_proxy")
        .output()
        .unwrap();
    if !output.status.success() {
        // 只在用例失败时看得到，用来分清超时、拒绝和断开
        eprintln!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let (body, code) = text.rsplit_once('\n').unwrap();
    (code.into(), body.into())
}

fn via(at: Endpoint, url: &str) -> (String, String) {
    via_host("127.0.0.1", at, url)
}

fn via_host(host: &str, at: Endpoint, url: &str) -> (String, String) {
    curl(&[
        "--noproxy",
        "",
        "-x",
        &format!("http://{host}:{}", at.proxy_port),
        url,
    ])
}

fn controller(port: u16, path: &str, secret: Option<&str>) -> (String, Json) {
    let url = format!("http://127.0.0.1:{port}{path}");
    let auth = format!("Authorization: Bearer {}", secret.unwrap_or_default());
    let mut args = vec!["--noproxy", "*", &url];
    if secret.is_some() {
        args.extend(["-H", &auth]);
    }
    let (code, body) = curl(&args);
    (code, serde_json::from_str(&body).unwrap_or_default())
}

/// 用 netstat 独立核对监听者，返回 (本地地址, PID)
fn listeners() -> Vec<(String, u32)> {
    let output = Command::new("netstat")
        .args(["-ano", "-p", "TCP"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let cells: Vec<_> = line.split_whitespace().collect();
            (cells.len() == 5 && cells[2] == "0.0.0.0:0")
                .then(|| (cells[1].into(), cells[4].parse().unwrap()))
        })
        .collect()
}

fn processes() -> System {
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .with_cmd(UpdateKind::Always)
            .with_exe(UpdateKind::Always),
    );
    system
}

/// 进程退出后还会在系统的进程列表里短暂停留，所以要问系统它是否真的结束
/// 看到进程活着后一直持有它的句柄，否则它退出后进程号会被别的程序重用，误判成还活着
fn alive(pid: u32) -> bool {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::{
        Foundation::WAIT_TIMEOUT,
        System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
    };
    static SEEN: Mutex<BTreeMap<u32, OwnedHandle>> = Mutex::new(BTreeMap::new());
    let mut seen = SEEN.lock().unwrap();
    // SAFETY: 句柄检查后交给 OwnedHandle，只查询状态
    unsafe {
        let running =
            |process: &OwnedHandle| WaitForSingleObject(process.as_raw_handle(), 0) == WAIT_TIMEOUT;
        if let Some(process) = seen.get(&pid) {
            return running(process);
        }
        let process = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if process.is_null() {
            return false;
        }
        let process = OwnedHandle::from_raw_handle(process);
        let running = running(&process);
        if running {
            seen.insert(pid, process);
        }
        running
    }
}

/// 由本测试进程启动、仍在运行的内核
fn cores() -> Vec<u32> {
    let me = Pid::from_u32(std::process::id());
    let name = core().file_name().unwrap().to_owned();
    let system = processes();
    let owned = system
        .processes()
        .values()
        .filter(|p| p.parent() == Some(me) && p.name() == name);
    owned
        .map(|p| p.pid().as_u32())
        .filter(|pid| alive(*pid))
        .collect()
}

fn pid(dump: &Json) -> u32 {
    dump["pid"].as_u64().unwrap() as u32
}

fn activate(manager: &Manager, profile: &Profile, apps: &[App]) -> Endpoint {
    manager
        .activate(profile, apps)
        .unwrap_or_else(|e| panic!("激活失败：{e}"))
}

/// 出口检查访问模拟服务。各网站、IPLeak、IPPure 和补充的 DNS 检测都换成 check.test，
/// 避免和激活时的出口探测混淆
fn check_plan() -> ipcheck::Plan {
    let trace = |site: &str| format!("https://check.test/trace/{site}");
    let more = |name: &'static str, format| ipcheck::MoreDns {
        name,
        url: format!("https://check.test/{name}/{{label}}"),
        times: 2,
        format,
    };
    ipcheck::Plan {
        claude: ipcheck::CLAUDE_SITES.map(trace).into(),
        dns: "https://check.test/dnsdetection/{name}".into(),
        geo: "https://check.test/json/{ip}".into(),
        quality: "https://check.test/ippure".into(),
        security: vec!["https://check.test/ipapi/{ip}/{key}".into()],
        ipapi_key: None,
        more_dns: vec![
            more("browserleaks", ipcheck::DnsFormat::Browserleaks),
            more("surfshark", ipcheck::DnsFormat::Surfshark),
        ],
        google: [
            ("登录页", "login", ipcheck::GoogleFormat::Login),
            ("服务条款", "terms", ipcheck::GoogleFormat::Terms),
            ("首页", "youtube", ipcheck::GoogleFormat::YouTube),
        ]
        .map(|(name, page, format)| ipcheck::GooglePage {
            name,
            url: format!("https://check.test/google/{page}"),
            format,
        })
        .into(),
        rdap: "https://check.test/rdap/{ip}".into(),
        asn: "https://check.test/asn/{asn}".into(),
        map: "https://check.test/map/{query}".into(),
        gap: Duration::ZERO,
        hosts: PathBuf::new(),
    }
}

fn check_ips(item: &ipcheck::Item) -> Vec<std::net::IpAddr> {
    item.hosts.iter().map(|host| host.ip).collect()
}

/// 等检查结束，返回结果
fn settled(manager: &Manager) -> ipcheck::IpCheck {
    let mut found = None;
    wait(|| {
        found = manager
            .state()
            .ip_check
            .filter(|check| check.status != ipcheck::Status::Checking);
        found.is_some()
    });
    found.expect("出口检查没有结束")
}

/// 单独补查 ipapi.is 后，等风险标记那一项有了结果
fn security_settled(manager: &Manager) -> ipcheck::IpCheck {
    let mut found = None;
    wait(|| {
        found = manager.state().ip_check.filter(|check| {
            check.security.is_some()
                || check.security_problem.is_some()
                || check.security_key.is_some()
        });
        found.is_some()
    });
    found.expect("风险标记没有查完")
}

fn check_item<'a>(check: &'a ipcheck::IpCheck, name: &str) -> &'a ipcheck::Item {
    check
        .items
        .iter()
        .find(|item| item.name == name)
        .unwrap_or_else(|| panic!("检查结果里没有{name}：{check:?}"))
}

fn sub_rules(config: &Yaml) -> Vec<String> {
    let rules = config["sub-rules"]["ioswitch-profile"]
        .as_sequence()
        .unwrap();
    rules.iter().map(|x| x.as_str().unwrap().into()).collect()
}

/// 从运行配置的回连拒绝规则里取出端口列表。本机开着的内核多时，端口分在几条规则里
fn reject_ports(config: &Yaml) -> Vec<u16> {
    let mut ports: Vec<u16> = vec![];
    for rule in sub_rules(config) {
        if !rule.contains("DST-PORT,") || !rule.contains("DOMAIN,localhost") {
            continue;
        }
        let start = rule.find("DST-PORT,").unwrap() + "DST-PORT,".len();
        let end = start + rule[start..].find(')').unwrap();
        ports.extend(
            rule[start..end]
                .split('/')
                .map(|x| x.parse::<u16>().unwrap()),
        );
    }
    assert!(!ports.is_empty(), "缺少回连拒绝规则");
    ports.sort_unstable();
    ports
}

/// 生成只含一个出口节点的档案，其余字段与默认 socks5 档案一致
fn node_profile(name: &str, kind: &str, port: u16) -> Profile {
    let node = format!("{{name: 出口, type: {kind}, server: 127.0.0.1, port: {port}}}");
    Profile {
        id: name.into(),
        name: name.into(),
        chain: vec![serde_yaml_ng::from_str::<Yaml>(&node).unwrap().into()],
        exit_ip: None,
        proxy: None,
    }
}

fn subscription_profile(world: &World, name: &str, interval: u32, seed: bool) -> Profile {
    let file = world.dir.join("source.yaml");
    let source = format!(
        r#"
proxies:
  - {{name: SOCKS, type: socks5, server: 127.0.0.1, port: {}, dialer-proxy: relay}}
  - {{name: HTTP, type: http, server: 127.0.0.1, port: {}, dialer-proxy: relay}}
proxy-providers:
  selected:
    type: http
    url: http://127.0.0.1:{}/private-test-path
    path: ./original.yaml
    interval: {interval}
    proxy: DIRECT
    health-check: {{enable: true, url: http://127.0.0.1:{}/unrelated, interval: 1}}
  unused: {{type: http, url: http://127.0.0.1:{}/unused, interval: 1, proxy: DIRECT}}
proxy-groups:
  - {{name: relay, type: select, use: [selected], filter: '^中转 04$', empty-fallback: REJECT}}
rules: ['MATCH,DIRECT']
"#,
        world.port("socks"),
        world.port("http"),
        world.port("subscription"),
        world.port("subscription"),
        world.port("subscription"),
    );
    fs::write(&file, source).unwrap();
    if seed {
        let cache = format!(
            "proxies:\n  - {{name: 中转 04, type: http, server: 127.0.0.1, port: {}}}\n",
            world.port("relay_a")
        );
        fs::write(world.dir.join("original.yaml"), cache).unwrap();
    }
    let config = ClashConfig::load(&file, world.dir.clone()).unwrap();
    Profile {
        id: name.into(),
        name: name.into(),
        chain: config.chain(name).unwrap(),
        exit_ip: Some(EXIT.parse().unwrap()),
        proxy: None,
    }
}

#[test]
fn subscription_preserves_schedule_and_only_the_selected_chain() {
    let world = World::new();
    let profile = subscription_profile(&world, "SOCKS", 86400, true);
    let text = render(&world.settings, &profile, 17991, 17990, &"ab".repeat(32)).unwrap();
    let cfg: Yaml = serde_yaml_ng::from_str(&text).unwrap();
    let providers = cfg
        .get("proxy-providers")
        .and_then(Yaml::as_mapping)
        .expect("自动更新订阅在导入后丢失");
    assert_eq!(providers.len(), 1);
    let (id, provider) = providers.iter().next().unwrap();
    assert_eq!(provider["type"], "http");
    assert_eq!(provider["interval"], 86400);
    assert_eq!(provider["proxy"], "DIRECT");
    assert!(
        provider["url"]
            .as_str()
            .unwrap()
            .ends_with("/private-test-path")
    );
    assert!(
        provider["path"]
            .as_str()
            .unwrap()
            .starts_with("./providers/")
    );
    assert!(provider.get("health-check").is_none());
    assert_eq!(provider["override"]["ip-version"], "ipv4");
    assert_eq!(provider["override"]["udp"], false);
    assert_eq!(cfg["proxies"].as_sequence().unwrap().len(), 1);
    assert_eq!(cfg["proxies"][0]["dialer-proxy"], "profile-relay-1");
    let group = &cfg["proxy-groups"][0];
    assert_eq!(group["name"], "profile-relay-1");
    assert_eq!(group["use"][0], *id);
    assert_eq!(group["empty-fallback"], "REJECT");
    assert_eq!(
        cfg["sub-rules"]["ioswitch-profile"]
            .as_sequence()
            .unwrap()
            .last()
            .unwrap(),
        "MATCH,profile-proxy"
    );
    assert!(
        cfg["dns"]["nameserver"]
            .as_sequence()
            .unwrap()
            .iter()
            .all(|v| v.as_str().unwrap().contains("#profile-proxy"))
    );
}

/// 从外面打开的有没有被拦下。机器忙时进程还没创建完就被结束，启动的一方收到的是拒绝访问，也算拦下
fn blocked(started: std::io::Result<std::process::Child>) -> bool {
    match started {
        Ok(mut child) => wait(|| child.try_wait().unwrap().is_some()),
        Err(error) => error.raw_os_error() == Some(5),
    }
}

fn wait_for_subscription(world: &World, state: &str) {
    let before = world.control(&format!("subscription={state}"));
    let count = before["subscription"].as_array().unwrap().len();
    assert!(
        wait(|| {
            let events = world.control("");
            events["subscription"].as_array().unwrap()[count..]
                .iter()
                .any(|v| v == state)
        }),
        "未收到周期订阅请求 {state}"
    );
}

/// 只认这次业务请求对应的转发，后台出口探测或上一次同名请求不能代替它。
fn through_relay(events: &Json, start: usize, isp: &str, relay: &str, host: &str) -> bool {
    let target = format!("{host}:80");
    let mut routes = events["routes"].as_array().unwrap()[start..]
        .iter()
        .filter(|row| row["target"] == target);
    let matches = |row: &Json| row["isp"] == isp && row["relay"] == relay;
    routes.next().is_some_and(matches) && routes.all(matches)
}

#[test]
fn relay_evidence_must_belong_to_the_business_request() {
    let events = serde_json::json!({"routes": [
        {"target":"biz.test:80", "isp":"socks", "relay":"b"},
        {"target":"exit.test:443", "isp":"socks", "relay":"b"},
        {"target":"biz.test:80", "isp":"socks", "relay":null}
    ]});
    assert!(!through_relay(&events, 1, "socks", "b", "biz.test"));
    assert!(!through_relay(&events, 0, "socks", "b", "biz.test"));
    assert!(!through_relay(&events, 3, "socks", "b", "biz.test"));
}

fn assert_subscription_route(world: &World, at: Endpoint, isp: &str, relay: &str, host: &str) {
    let before = world.control("")["routes"].as_array().unwrap().len();
    let (code, body) = via(at, &format!("http://{host}/"));
    assert_eq!(code, "200", "{host}");
    assert_eq!(body, "via-upstream");
    let events = world.control("");
    assert!(
        through_relay(&events, before, isp, relay, host),
        "{host} 未经 {relay} 到 {isp}"
    );
    assert!(!world.saw("dns", host));
}

fn assert_chain_blocked(world: &World, at: Endpoint, host: &str) {
    let (code, body) = via(at, &format!("http://{host}/"));
    assert!(
        !code.starts_with('2') && body.is_empty(),
        "异常线路仍返回业务内容"
    );
    for kind in ["socks", "http", "dns", "direct"] {
        assert!(!world.saw(kind, host), "阻断时 {kind} 收到了 {host}");
    }
}

#[test]
fn subscription_live_updates_keep_isp_and_doh_on_chain() {
    for (name, isp) in [("SOCKS", "socks"), ("HTTP", "http")] {
        let world = World::new();
        let manager = Manager::new(world.settings.clone());
        let profile = subscription_profile(&world, name, 2, true);
        let original = world.dir.join("original.yaml");
        let saved = fs::read(&original).unwrap();
        let at = activate(&manager, &profile, &[]);
        assert_subscription_route(&world, at, isp, "a", "before.biz.test");
        wait_for_subscription(&world, "slow");
        assert_subscription_route(&world, at, isp, "a", "during.biz.test");
        world.control("subscription=b");
        let cfg = world.running_config();
        let provider = cfg["proxy-providers"]
            .as_mapping()
            .unwrap()
            .values()
            .next()
            .unwrap();
        let file = world.run_dir().join(provider["path"].as_str().unwrap());
        assert!(wait(|| fs::read_to_string(&file).is_ok_and(
            |data| data.contains(&world.port("relay_b").to_string())
        )));
        assert_subscription_route(&world, at, isp, "b", "after.biz.test");
        let before = world.control("")["routes"].as_array().unwrap().len();
        let domain = "refresh.doh.test";
        assert_eq!(dns_query(&world, at, domain).0, "200");
        assert!(world.saw("doh", domain) && !world.saw("dns", domain));
        let events = world.control("");
        let routes: Vec<_> = events["routes"].as_array().unwrap()[before..]
            .iter()
            .filter(|r| matches!(r["target"].as_str(), Some("1.1.1.1:443" | "8.8.8.8:443")))
            .collect();
        assert!(
            !routes.is_empty() && routes.iter().all(|r| r["isp"] == isp && r["relay"] == "b"),
            "更新后 DoH 未走新中转：{routes:?}"
        );
        assert!(!world.saw("subscription", "unexpected"));
        let log = world.core_log();
        let direct: Vec<_> = log
            .lines()
            .filter(|line| line.contains("using DIRECT"))
            .collect();
        let sub = format!("127.0.0.1:{} ", world.port("subscription"));
        // 除了下载订阅，只有启动时的就绪检查会直连，目标也在本机
        assert!(direct.iter().any(|line| line.contains(&sub)), "{direct:?}");
        assert!(
            direct.iter().all(|line| line.contains("--> 127.0.0.1:")),
            "{direct:?}"
        );
        assert!(!log.contains("private-test-path"));
        manager.stop().unwrap();
        assert_eq!(fs::read(&original).unwrap(), saved);

        // 内核下载到的新节点留给下次启动，来源缓存较旧或已经不可用都不影响
        let server = |chain: Vec<ioswitch_desktop_lib::network::clash::Hop>| {
            assert_eq!(chain.len(), 2);
            chain[1].node["port"].as_u64().unwrap() as u16
        };
        for live in [Some(profile.chain.clone()), None] {
            let chain = manager.line(name, name, live).unwrap();
            assert_eq!(server(chain), world.port("relay_b"));
        }
        let base = fs::read_to_string(world.run_dir().join("config.yaml")).unwrap();
        assert!(!base.contains("secret") && !base.contains("unused") && !base.contains("MATCH"));
    }
}

#[test]
fn subscription_failure_never_bypasses_relay_or_switches_to_similar_name() {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    let profile = subscription_profile(&world, "SOCKS", 1, true);
    let at = activate(&manager, &profile, &[]);
    let now = || {
        controller(
            at.controller_port,
            "/proxies/profile-relay-1",
            Some(&world.secret()),
        )
        .1["now"]
            .clone()
    };
    assert_eq!(now(), "中转 04");
    for state in ["down", "broken", "reset"] {
        wait_for_subscription(&world, state);
        assert_subscription_route(&world, at, "socks", "a", &format!("{state}.biz.test"));
    }
    world.control("fail_relay=a");
    assert_chain_blocked(&world, at, "refused.biz.test");
    world.control("fail_relay=none");
    for state in ["missing", "direct"] {
        wait_for_subscription(&world, state);
        assert!(wait(|| now() == "REJECT"), "订阅状态 {state} 没有阻断");
        assert_chain_blocked(&world, at, &format!("{state}.biz.test"));
        let domain = format!("dns-{state}.biz.test");
        assert_eq!(dns_query(&world, at, &domain).0, "500");
        assert!(!world.saw("dns", &domain) && !world.saw("doh", &domain));
        assert!(!world.saw("socks", "1.1.1.1:443") && !world.saw("socks", "8.8.8.8:443"));
        wait_for_subscription(&world, "b");
        assert!(wait(|| now() == "中转 04"));
        assert_subscription_route(
            &world,
            at,
            "socks",
            "b",
            &format!("recover-{state}.biz.test"),
        );
    }
    assert!(!world.core_log().contains("private-test-path"));
    assert_eq!(manager.state().endpoint.unwrap().core_pid, at.core_pid);
}

/// 更新失败后沿用旧中转，旧中转随后端口关闭或失去响应时只能阻断，不能绕过中转或直连
fn assert_dead_relay_stays_blocked(name: &str, isp: &str, dead: &str) {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    let at = activate(&manager, &subscription_profile(&world, name, 2, true), &[]);
    wait_for_subscription(&world, "reset");
    // 对照：更新失败后旧中转仍可用
    assert_subscription_route(&world, at, isp, "a", "alive.biz.test");

    world.control(dead);
    let before = world.control("");
    let offset = manager.log_offset();
    for url in ["http://dead.biz.test/", "https://dead-tls.biz.test/"] {
        let (code, body) = via(at, url);
        assert!(
            !code.starts_with('2') && body.is_empty(),
            "{name} {dead} {url}：{code} {body}"
        );
    }
    assert_eq!(dns_query(&world, at, "dead-dns.biz.test").0, "500");

    let after = world.control("");
    for kind in ["socks", "http", "doh", "dns", "direct"] {
        assert_eq!(
            after[kind], before[kind],
            "{name} {dead} 绕过中转到了 {kind}"
        );
    }
    let log = manager.log_since(offset);
    let download = format!("127.0.0.1:{} ", world.port("subscription"));
    assert!(log.contains("dead.biz.test") || log.contains("dead-tls.biz.test"));
    assert!(
        log.lines()
            .filter(|line| line.contains("using DIRECT"))
            .all(|line| line.contains(&download)),
        "{name} {dead} 出现订阅下载以外的直连"
    );
    // 线路不通只让请求失败，不结束应用和内核
    assert_eq!(manager.state().status, Status::Running);
}

// 每种组合要等请求超时，分开写才能并行
#[test]
fn subscription_dead_relay_closed_blocks_socks() {
    assert_dead_relay_stays_blocked("SOCKS", "socks", "close_relay=a");
}

#[test]
fn subscription_dead_relay_silent_blocks_socks() {
    assert_dead_relay_stays_blocked("SOCKS", "socks", "hang_relay=a");
}

#[test]
fn subscription_dead_relay_closed_blocks_http() {
    assert_dead_relay_stays_blocked("HTTP", "http", "close_relay=a");
}

#[test]
fn subscription_dead_relay_silent_blocks_http() {
    assert_dead_relay_stays_blocked("HTTP", "http", "hang_relay=a");
}

#[test]
fn subscription_status_reports_failure_until_next_success() {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    activate(
        &manager,
        &subscription_profile(&world, "SOCKS", 1, true),
        &[],
    );
    let status = || manager.state().subscriptions.remove(0);
    let first = status();
    assert!(first.updated.is_some() && first.failure.is_none() && !first.missing);

    world.control("subscription=down");
    assert!(wait(|| status().failure.is_some()), "没有提示更新失败");
    assert_eq!(status().failure.unwrap().reason, "订阅网站故障");
    // 失败不停档案
    assert_eq!(manager.state().status, Status::Running);

    world.control("subscription=b");
    assert!(
        wait(|| status().failure.is_none()),
        "更新成功后提示没有消失"
    );
    assert!(status().updated > first.updated);

    world.control("subscription=missing");
    assert!(wait(|| status().missing), "没有提示指定节点消失");
    world.control("subscription=b");
    assert!(wait(|| !status().missing));

    manager.stop().unwrap();
    assert!(manager.state().subscriptions.is_empty());
    // 停止后仍能查到历史，且不含订阅地址
    let failed = world.logged("subscription_refresh_failed");
    assert!(
        failed.iter().any(|line| line["error_code"] == "http_503"),
        "{failed:?}"
    );
    assert!(!world.logged("subscription_refreshed").is_empty());
    assert!(!world.log_files().concat().contains("private-test-path"));
}

/// 机场的节点名常带括号、横线等符号，内核和底稿都要准确选中它
#[test]
fn subscription_matches_names_with_symbols() {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    let mut profile = subscription_profile(&world, "SOCKS", 86400, true);
    let name = "🇹🇼 [IPLC] 台湾-04 (3x) #1 & a~b|c";
    let cache = world.dir.join("original.yaml");
    let text = fs::read_to_string(&cache).unwrap();
    let similar = text.replace("中转 04", "'台湾-04 备用'");
    let similar = similar.trim_start_matches("proxies:\n");
    fs::write(
        &cache,
        text.replace("中转 04", &format!("'{name}'")) + similar,
    )
    .unwrap();
    let file = world.dir.join("source.yaml");
    let source = fs::read_to_string(&file).unwrap();
    fs::write(&file, source.replace("^中转 04$", "IPLC")).unwrap();
    let config = ClashConfig::load(&file, world.dir.clone()).unwrap();
    profile.chain = config.chain("SOCKS").unwrap();

    let at = activate(&manager, &profile, &[]);
    assert_subscription_route(&world, at, "socks", "a", "symbols.biz.test");
    manager.stop().unwrap();
    profile.chain = manager.line("SOCKS", "SOCKS", None).unwrap();
    let at = activate(&manager, &profile, &[]);
    assert_subscription_route(&world, at, "socks", "a", "restored.biz.test");
}

/// 机场给同名节点换了协议，刷新后按新协议使用，不用激活第二次
#[test]
fn subscription_protocol_change_activates_first_time() {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    let mut profile = expired_profile(&world);
    profile.chain[1].node["type"] = "socks5".into();
    world.control("subscription=b");
    let at = activate(&manager, &profile, &[]);
    assert_subscription_route(&world, at, "socks", "b", "protocol.biz.test");
}

#[test]
fn subscription_refreshes_in_place_without_stopping_apps() {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    assert!(manager.refresh_subscriptions().is_err(), "没有档案时应拒绝");
    let profile = subscription_profile(&world, "SOCKS", 86400, true);
    let at = activate(&manager, &profile, &[world.app("app")]);
    let pids = world.app_dumps("app").map(|dump| pid(&dump));
    assert_subscription_route(&world, at, "socks", "a", "before.biz.test");

    world.control("subscription=reset");
    let error = manager.refresh_subscriptions().unwrap_err().to_string();
    assert!(
        error.contains("订阅更新失败") && !error.contains("private-test-path"),
        "{error}"
    );
    assert!(manager.state().subscriptions[0].failure.is_some());
    assert_subscription_route(&world, at, "socks", "a", "kept.biz.test");

    // 内核下载的中转换了参数：正在进行的长连接立即断开，重连走新的中转
    let (mut stream, _body) = long_stream(at);
    world.control("subscription=b");
    manager.refresh_subscriptions().unwrap();
    assert!(
        wait(|| stream.try_wait().unwrap().is_some()),
        "中转换了，旧连接没有断开"
    );
    assert_subscription_route(&world, at, "socks", "b", "after.biz.test");

    // 再更新一次，中转没变：长连接不断，例如 AI 正在流式回答
    let (mut stream, mut body) = long_stream(at);
    manager.refresh_subscriptions().unwrap();
    // 等过内核换节点的核对时间。模拟服务每 0.1 秒发一个字节，管道里不会有这么多存量
    thread::sleep(Duration::from_secs(2));
    body.read_exact(&mut [0; 30]).unwrap();
    assert!(
        stream.try_wait().unwrap().is_none(),
        "订阅没变，却断开了长连接"
    );
    stream.kill().unwrap();
    stream.wait().unwrap();
    assert!(manager.state().subscriptions[0].failure.is_none());
    assert_eq!(manager.state().endpoint, Some(at));
    assert!(pids.iter().all(|pid| alive(*pid)), "更新订阅不应停止应用");
}

/// 经档案入口一直在传数据的长连接，例如 AI 正在流式回答。读到第一个字节才返回
fn long_stream(at: Endpoint) -> (Child, ChildStdout) {
    let mut stream = Command::new("curl.exe")
        .args(["-s", "-N", "--noproxy", "", "-x"])
        .arg(format!("http://127.0.0.1:{}", at.proxy_port))
        .arg("http://long.test/slow")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut body = stream.stdout.take().unwrap();
    body.read_exact(&mut [0; 1]).unwrap();
    (stream, body)
}

/// 界面按前后两次的差算网速，要跟着正在传的长连接涨
#[test]
fn traffic_grows_while_a_stream_is_running() {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    assert!(manager.traffic().is_err(), "没有档案时应拒绝");
    let at = activate(&manager, &world.profile("socks"), &[]);
    let (mut stream, _body) = long_stream(at);
    let before = manager.traffic().unwrap();
    assert!(
        wait(|| manager.traffic().unwrap().down > before.down),
        "长连接在传数据，下载量没有涨"
    );
    stream.kill().unwrap();
    stream.wait().unwrap();
}

/// 比 `wait` 久，等后台连续几轮查出口
fn wait_long(mut done: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(40);
    while Instant::now() < end {
        if done() {
            return true;
        }
        thread::sleep(Duration::from_millis(200));
    }
    false
}

fn proxy(core: &Core, id: &str) -> ProxyInfo {
    let all = core.snapshot().proxies;
    all.into_iter().find(|it| it.id == id).expect("代理不见了")
}

fn import_file(core: &Core, file: &Path) -> String {
    let ids = core.import_proxies(&[], &file.display().to_string());
    ids.unwrap().remove(0)
}

fn node(name: &str, kind: &str, port: u16) -> String {
    format!("{{name: {name}, type: {kind}, server: 127.0.0.1, port: {port}}}")
}

fn proxies(nodes: &[String]) -> String {
    format!("proxies: [{}]", nodes.join(", "))
}

impl World {
    /// 没有 Clash Verge 时打开
    fn open(&self) -> Arc<Core> {
        Core::open(self.dir.clone(), None, None, self.settings.clone()).unwrap()
    }

    fn airport_url(&self) -> String {
        format!(
            "http://127.0.0.1:{}/airport-secret",
            self.port("subscription")
        )
    }

    /// 改变机场返回的内容
    fn airport(&self, body: &str) {
        let encoded: String = body.bytes().map(|byte| format!("%{byte:02X}")).collect();
        self.control(&format!("airport={encoded}"));
    }

    fn downloads(&self) -> usize {
        self.control("")["airport"].as_array().unwrap().len()
    }

    fn saved(&self) -> Json {
        serde_json::from_slice(&fs::read(self.dir.join("profiles.json")).unwrap()).unwrap()
    }

    /// 把代理的上次更新时间往前拨
    fn age(&self, minutes: u64) {
        let mut saved = self.saved();
        for proxy in saved["proxies"].as_array_mut().unwrap() {
            let at = proxy["updated"].as_u64().unwrap() - minutes * 60_000;
            proxy["updated"] = at.into();
        }
        fs::write(self.dir.join("profiles.json"), saved.to_string()).unwrap();
    }

    /// 凭据和订阅地址不能出现在日志里
    fn assert_logs_clean(&self) {
        for entry in fs::read_dir(&self.dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|it| it == "log") {
                let text = fs::read_to_string(&path).unwrap();
                assert_no_address(&text);
            }
        }
        assert!(self.settings.log.flush(Duration::from_secs(20)));
        for text in self.log_files() {
            assert_no_address(&text);
        }
    }

    /// 机场收到的订阅请求，包括跳转前后的
    fn airport_requests(&self) -> Vec<Json> {
        let events = self.control("");
        events["airport_requests"].as_array().unwrap().clone()
    }

    fn proxy_folders(&self) -> usize {
        fs::read_dir(self.dir.join("proxies")).map_or(0, |dirs| dirs.count())
    }
}

fn assert_no_address(text: &str) {
    for secret in ADDRESS_SECRETS {
        assert!(!text.contains(secret), "出现了订阅地址 {secret}：{text}");
    }
}

fn assert_snapshot_clean(core: &Core) {
    assert_no_address(&serde_json::to_string(&core.snapshot()).unwrap());
}

#[test]
fn proxies_can_be_imported_renamed_and_deleted() {
    let world = World::new();
    let clash = world.dir.join("clash");
    fs::create_dir_all(clash.join("profiles")).unwrap();
    let write = |file: &str, text: &str| fs::write(clash.join(file), text).unwrap();
    let socks = world.port("socks");
    write(
        "profiles.yaml",
        &format!(
            "current: r
items:
  - {{uid: r, type: remote, name: 机场, file: r.yaml, url: '{0}', updated: 1796906178, extra: {{upload: 1, download: 2, total: 10, expire: 1824287356}}, option: {{update_interval: 60, allow_auto_update: false}}}}
  - {{uid: d, type: remote, name: 默认, file: r.yaml, url: '{0}'}}
  - {{uid: l, type: local, name: isp1.yml, file: l.yaml}}
  - {{uid: s, type: script, name: x, file: x.js}}
",
            world.airport_url()
        ),
    );
    write(
        "profiles/r.yaml",
        &proxies(&[node("香港", "socks5", socks), node("直连", "direct", 1)]),
    );
    // 依赖覆写里的策略组，没启用过就解析不了
    let needs_overlay =
        proxies(&[node("自建", "socks5", socks).replace('}', ", dialer-proxy: 组}")]);
    write("profiles/l.yaml", &needs_overlay);
    write(
        "clash-verge.yaml",
        &proxies(&[
            node("香港", "socks5", socks),
            node("自己加的", "http", world.port("http")),
        ]),
    );
    let core = Core::open(
        world.dir.clone(),
        None,
        Some(clash.clone()),
        world.settings.clone(),
    )
    .unwrap();

    // 第一次打开自动导入正在使用的，带入周期、流量和用户自己加的节点
    let first = core.snapshot().proxies.remove(0);
    assert_eq!((first.name.as_str(), first.kind), ("机场", "url"));
    assert_eq!(first.host.as_deref(), Some("127.0.0.1"));
    assert_eq!((first.auto_update, first.interval_minutes), (false, 60));
    assert_eq!(first.updated, Some(1796906178000));
    let usage = first.usage.as_ref().unwrap();
    assert_eq!((usage.used, usage.total), (3, 10));
    let names = |proxy: &ProxyInfo| -> Vec<String> {
        proxy.nodes.iter().map(|node| node.name.clone()).collect()
    };
    assert_eq!(names(&first), ["香港", "自己加的"]);

    let uids = ["d".to_string(), "l".to_string()];
    let ids = core.import_proxies(&uids, "").unwrap();
    let default = proxy(&core, &ids[0]);
    assert_eq!(
        (default.auto_update, default.interval_minutes),
        (true, 1440)
    );
    let local = proxy(&core, &ids[1]);
    assert_eq!((local.name.as_str(), local.kind), ("isp1", "file"));
    assert!(core.snapshot().importable.is_empty());
    assert!(core.import_proxies(&uids, "").is_err(), "不能重复导入");
    // 没启用过的本地配置，原文件改动后跟着更新
    let more = needs_overlay.replace(']', &format!(", {}]", node("新加的", "socks5", socks)));
    write("profiles/l.yaml", &more);
    assert_eq!(names(&proxy(&core, &ids[1])), ["自建", "新加的"]);

    // 地址：名称取自响应头，撞名加序号。内容不对时什么都不留下
    let body = proxies(&[node("甲", "socks5", socks)]);
    world.airport(&body);
    let url = core.import_proxies(&[], &world.airport_url()).unwrap();
    let url = proxy(&core, &url[0]);
    assert_eq!(url.name, "机场 2");
    assert_eq!(url.usage.unwrap().expire, Some(1824287356));
    assert_eq!(world.control("")["airport"][0], "clash.meta");
    let folders = || fs::read_dir(world.dir.join("proxies")).unwrap().count();
    let count = folders();
    for (body, reason) in [
        ("dHJvamFuOi8vc2VjcmV0QGEudGVzdDo0NDM=", "不是 Clash 配置"),
        ("<html>login</html>", "不是 Clash 配置"),
        ("proxies: []", "没有可用节点"),
        ("down", "订阅网站故障"),
    ] {
        world.airport(body);
        let error = core.import_proxies(&[], &world.airport_url()).unwrap_err();
        assert!(error.contains(reason), "{error}");
        assert!(!error.contains("airport-secret"));
    }
    assert_eq!((folders(), core.snapshot().proxies.len()), (count, 4));

    // 文件：带引号的路径也认
    let file = world.dir.join("ISP1.yaml");
    fs::write(&file, &body).unwrap();
    let quoted = format!("\"{}\"", file.display());
    let own = core.import_proxies(&[], &quoted).unwrap().remove(0);
    assert_eq!(proxy(&core, &own).name, "ISP1 2", "不分大小写重名");
    fs::write(&file, "just text").unwrap();
    assert!(core.import_proxies(&[], &quoted).is_err());
    assert!(core.import_proxies(&[], "example.com").is_err());
    assert!(core.import_proxies(&[], "").is_err());

    // 改名和间隔
    assert!(core.save_proxy(&own, "机场", true, 1440).is_err());
    assert!(core.save_proxy(&own, "ISP1", true, 1440).is_err());
    assert!(core.save_proxy(&own, " ", true, 1440).is_err());
    assert!(core.save_proxy(&own, &"长".repeat(31), true, 1440).is_err());
    for minutes in [0, 1_000_000] {
        assert!(core.save_proxy(&url.id, "x", true, minutes).is_err());
    }
    core.save_proxy(&url.id, " 备用 ", false, 999_999).unwrap();
    let saved = proxy(&core, &url.id);
    assert_eq!(
        (
            saved.name.as_str(),
            saved.auto_update,
            saved.interval_minutes
        ),
        ("备用", false, 999_999)
    );

    // 有档案引用时后端拒绝删除
    let work = core.create_profile("工作", &url.id, "甲").unwrap();
    assert!(core.delete_proxy(&url.id).unwrap_err().contains("1 个档案"));
    core.set_line(&work, &own, "甲").unwrap();
    core.delete_proxy(&url.id).unwrap();
    assert!(!world.dir.join("proxies").join(&url.id).exists());

    let other = core.create_profile("依赖覆写", &ids[1], "自建").unwrap();
    let error = core.activate(&other).unwrap_err();
    assert!(error.contains("请先在 Clash Verge 中启用"), "{error}");

    let text = serde_json::to_string(&core.snapshot()).unwrap();
    assert!(!text.contains("airport-secret"), "快照带出了订阅地址");
    world.assert_logs_clean();
}

/// 一个代理给两个档案用不同的节点；两个代理里的同名节点各记各的出口
#[test]
fn proxies_are_shared_but_exits_are_not_mixed() {
    let world = World::new();
    let core = world.open();
    let write = |file: &str, body: String| {
        let path = world.dir.join(file);
        fs::write(&path, body).unwrap();
        import_file(&core, &path)
    };
    let (socks, http) = (world.port("socks"), world.port("http"));
    let a = write(
        "a.yaml",
        proxies(&[node("甲", "socks5", socks), node("乙", "http", http)]),
    );
    let b = write("b.yaml", proxies(&[node("甲", "http", http)]));
    let first = core.create_profile("一", &a, "甲").unwrap();
    let second = core.create_profile("二", &a, "乙").unwrap();
    let third = core.create_profile("三", &b, "甲").unwrap();

    core.activate(&first).unwrap();
    assert!(world.saw("socks", "exit.test") && !world.saw("http", "exit.test"));
    let old = core.snapshot().manager.endpoint.unwrap();
    core.activate(&second).unwrap();
    assert!(world.saw("http", "exit.test"));

    // 另一个代理的同名节点有自己的出口
    world.control("exit=198.51.100.7");
    core.activate(&third).unwrap();
    let error = core.activate(&first).unwrap_err();
    assert!(error.contains("198.51.100.7"), "{error}");
    world.control(&format!("exit={EXIT}"));
    core.activate(&first).unwrap();
    let exits = world.saved()["exits"].clone();
    assert_eq!(exits[format!("{a}/甲")]["ip"], EXIT);
    assert_eq!(exits[format!("{b}/甲")]["ip"], "198.51.100.7");

    // 换代理但节点同名，也是换线路：端口和密钥都换新
    world.control("exit=198.51.100.7");
    let previous = core.snapshot().manager.endpoint.unwrap();
    core.set_line(&first, &b, "甲").unwrap();
    let next = core.snapshot();
    assert_ne!(next.manager.endpoint.unwrap().proxy_port, old.proxy_port);
    let profile = next.profiles.iter().find(|it| it.id == first).unwrap();
    assert_eq!((&profile.proxy, profile.node.as_str()), (&b, "甲"));
    assert!(!alive(previous.core_pid));
    core.stop().unwrap();
    assert_eq!(cores(), NONE);
}

/// 下载不走代理环境变量；失败、超时都保留旧节点，报错和日志不含地址
#[test]
fn proxies_download_directly_and_keep_old_nodes_on_failure() {
    // SAFETY: 每个用例独占一个进程，此时还没有其他线程
    unsafe {
        for key in ["http_proxy", "https_proxy", "all_proxy"] {
            std::env::set_var(key, "http://127.0.0.1:1");
        }
        std::env::remove_var("no_proxy");
    }
    let mut world = World::new();
    world.settings.download_timeout = Duration::from_secs(1);
    let core = world.open();
    world.airport(&proxies(&[node("甲", "socks5", world.port("socks"))]));
    let id = core
        .import_proxies(&[], &world.airport_url())
        .unwrap()
        .remove(0);

    let first = proxy(&core, &id);
    for (body, reason) in [
        ("hang", "下载超时"),
        ("down", "订阅网站故障"),
        ("not yaml: [", "不是 Clash 配置"),
        ("proxies: []", "没有可用节点"),
    ] {
        world.airport(body);
        let error = core.update_proxy(&id).unwrap_err();
        assert!(error.contains(reason), "{error}");
        assert!(!error.contains("airport-secret"));
        let now = proxy(&core, &id);
        assert_eq!(now.failure.unwrap().reason, reason);
        assert_eq!((now.nodes.len(), now.updated), (1, first.updated));
        assert!(!now.updating);
    }
    world.airport(&proxies(&[node("乙", "socks5", world.port("socks"))]));
    core.update_proxy(&id).unwrap();
    let now = proxy(&core, &id);
    assert!(now.failure.is_none() && now.updated > first.updated);
    assert_eq!(now.nodes[0].name, "乙");

    let tried = world.logged("subscription_downloaded");
    assert!(tried.iter().any(|line| line["error_code"] == "timeout"));
    assert!(tried.iter().any(|line| line["result"] == "success"));
    world.assert_logs_clean();
}

/// 参数原样送到机场，直接写的中文编码后再发。导入和更新都一样
#[test]
fn proxies_address_keeps_parameters_and_chinese() {
    let world = World::new();
    let core = world.open();
    let socks = world.port("socks");
    let params = serde_json::json!({"token": "abc+1", "flag": "clash", "x": "a b"});
    let chinese = serde_json::json!({"token": "令牌", "名称": "香港"});
    let encoded =
        "/%E6%9C%BA%E5%9C%BA?token=%E4%BB%A4%E7%89%8C&%E5%90%8D%E7%A7%B0=%E9%A6%99%E6%B8%AF";
    let plain = "?token=abc%2B1&flag=clash&x=a+b";
    for (suffix, sent, path, params) in [
        (plain, plain, "", &params),
        ("/机场?token=令牌&名称=香港", encoded, "/机场", &chinese),
        // 从浏览器复制出来的是编码后的，不能再编码一遍
        (encoded, encoded, "/机场", &chinese),
    ] {
        let before = world.airport_requests().len();
        world.airport(&proxies(&[node("甲", "socks5", socks)]));
        let url = world.airport_url() + suffix;
        let id = core.import_proxies(&[], &url).unwrap().remove(0);
        assert_eq!(proxy(&core, &id).nodes[0].name, "甲");
        world.airport(&proxies(&[node("乙", "socks5", socks)]));
        core.update_proxy(&id).unwrap();
        assert_eq!(proxy(&core, &id).nodes[0].name, "乙");

        let requests = world.airport_requests();
        assert_eq!(requests.len(), before + 2);
        for request in &requests[before..] {
            assert_eq!(request["raw"], format!("/airport-secret{sent}"));
            assert_eq!(request["path"], format!("/airport-secret{path}"));
            assert_eq!(&request["params"], params);
        }
        assert_snapshot_clean(&core);
    }
    world.assert_logs_clean();
}

/// 跳转后的订阅能导入和更新，下次仍从填写的地址开始
#[test]
fn proxies_address_follows_redirects() {
    let world = World::new();
    let core = world.open();
    let socks = world.port("socks");
    for code in [301, 302] {
        let before = world.airport_requests().len();
        world.airport(&proxies(&[node("甲", "socks5", socks)]));
        let url = format!("{}/{code}?token=abc%2B1", world.airport_url());
        let id = core.import_proxies(&[], &url).unwrap().remove(0);
        assert_eq!(proxy(&core, &id).nodes[0].name, "甲");
        world.airport(&proxies(&[node("乙", "socks5", socks)]));
        core.update_proxy(&id).unwrap();
        assert_eq!(proxy(&core, &id).nodes[0].name, "乙");

        let requests = world.airport_requests();
        let seen: Vec<&str> = requests[before..]
            .iter()
            .map(|request| request["raw"].as_str().unwrap())
            .collect();
        let first = format!("/airport-secret/{code}?token=abc%2B1");
        let moved = "/airport-secret/moved?token=moved%2B1";
        assert_eq!(seen, [first.as_str(), moved, first.as_str(), moved]);
        assert_snapshot_clean(&core);
    }
    world.assert_logs_clean();
}

/// 首次导入失败什么都不留下，更新失败保留旧节点和更新时间。
/// 失败的响应里也带着可用的新节点，误用就会被发现
#[test]
fn proxies_address_failures_leave_nothing_and_keep_old_nodes() {
    let world = World::new();
    let socks = world.port("socks");
    let plain = world.airport_url() + "?token=abc%2B1";
    let moved = world.airport_url() + "/302?token=abc%2B1";
    let secure = format!(
        "https://127.0.0.1:{}/airport-secret?token=abc%2B1",
        world.port("tls")
    );
    let cases = [
        ("401", &plain, "订阅网站拒绝访问"),
        ("403", &plain, "订阅网站拒绝访问"),
        ("404", &plain, "订阅地址不存在"),
        ("429", &plain, "请求过于频繁"),
        ("cut", &plain, "连接中断"),
        ("403", &moved, "订阅网站拒绝访问"),
        ("cut", &moved, "连接中断"),
        ("", &secure, "证书无效"),
    ];
    let mut core = world.open();
    for (index, (fail, url, reason)) in cases.into_iter().enumerate() {
        let case = format!("第 {} 种：{fail} {reason}", index + 1);

        // 首次导入
        world.airport(&proxies(&[node("乙", "socks5", socks)]));
        world.control(&format!("airport_fail={fail}"));
        let count = (world.proxy_folders(), core.snapshot().proxies.len());
        let error = core.import_proxies(&[], url).expect_err(&case);
        assert!(error.contains(reason), "{case}：{error}");
        assert_no_address(&error);
        assert_eq!(
            (world.proxy_folders(), core.snapshot().proxies.len()),
            count,
            "{case}：留下了代理或目录"
        );
        assert_snapshot_clean(&core);

        // 先正常导入，再更新失败。证书无效的地址导入不了，所以导入后改成它
        world.airport(&proxies(&[node("甲", "socks5", socks)]));
        world.control("airport_fail=");
        let good = if *url == secure { &plain } else { url };
        let id = core.import_proxies(&[], good).unwrap().remove(0);
        if good != url {
            drop(core);
            let mut saved = world.saved();
            let all = saved["proxies"].as_array_mut().unwrap();
            let own = all.iter_mut().find(|it| it["id"] == id.as_str()).unwrap();
            assert_eq!(own["source"]["url"], good.as_str());
            own["source"]["url"] = url.as_str().into();
            fs::write(world.dir.join("profiles.json"), saved.to_string()).unwrap();
            core = world.open();
        }
        let before = proxy(&core, &id);
        assert!(before.updated.is_some() && before.failure.is_none());
        let file = world.dir.join("proxies").join(&id).join("source.yaml");
        let source = fs::read_to_string(&file).unwrap();

        world.airport(&proxies(&[node("乙", "socks5", socks)]));
        world.control(&format!("airport_fail={fail}"));
        let error = core.update_proxy(&id).expect_err(&case);
        assert!(error.contains(reason), "{case}：{error}");
        assert_no_address(&error);
        let now = proxy(&core, &id);
        assert_eq!(now.failure.unwrap().reason, reason, "{case}");
        assert_eq!((now.nodes.len(), now.nodes[0].name.as_str()), (1, "甲"));
        assert_eq!(now.updated, before.updated, "{case}：改了更新时间");
        assert!(!now.updating);
        assert_eq!(fs::read_to_string(&file).unwrap(), source, "{case}");
        let saved = world.saved();
        let all = saved["proxies"].as_array().unwrap();
        let own = all.iter().find(|it| it["id"] == id.as_str()).unwrap();
        assert_eq!(own["updated"].as_u64(), before.updated, "{case}");
        assert_snapshot_clean(&core);
    }
    let tried = world.logged("subscription_downloaded");
    let failed = tried.iter().filter(|line| line["result"] == "failed");
    assert_eq!(failed.count(), cases.len(), "{tried:?}");
    world.assert_logs_clean();
}

#[test]
fn proxies_update_only_when_due() {
    let world = World::new();
    world.airport(&proxies(&[node("甲", "socks5", world.port("socks"))]));
    let core = world.open();
    let id = core
        .import_proxies(&[], &world.airport_url())
        .unwrap()
        .remove(0);
    core.update_due(true);
    assert_eq!(world.downloads(), 1, "没到期不更新");
    drop(core);

    world.age(1441);
    let core = world.open();
    core.save_proxy(&id, "机场", false, 1440).unwrap();
    core.update_due(true);
    assert_eq!(world.downloads(), 1, "关闭后不更新");
    core.save_proxy(&id, "机场", true, 1440).unwrap();

    // 失败后不立即重试，重新打开时才立即更新
    world.airport("down");
    core.update_due(false);
    assert_eq!(world.downloads(), 2);
    core.update_due(false);
    assert_eq!(world.downloads(), 2, "失败后没有等待就重试");
    drop(core);
    world.airport(&proxies(&[node("乙", "socks5", world.port("socks"))]));
    let core = world.open();
    core.update_due(true);
    assert_eq!(world.downloads(), 3);
    let now = proxy(&core, &id);
    assert!(now.failure.is_none() && now.nodes[0].name == "乙");
    core.update_due(false);
    assert_eq!(world.downloads(), 3);
}

/// 更新后正在运行的档案原地用上新节点：不重启内核，不停应用，中转和自己加的节点都在
#[test]
fn proxies_update_running_line_in_place() {
    let world = World::new();
    let clash = world.dir.join("clash");
    fs::create_dir_all(clash.join("profiles")).unwrap();
    let write = |file: &str, text: &str| fs::write(clash.join(file), text).unwrap();
    write(
        "profiles.yaml",
        &format!(
            "current: r\nitems:\n  - {{uid: r, type: remote, name: 机场, file: r.yaml, url: '{}'}}\n",
            world.airport_url()
        ),
    );
    let relay = |port: &str| node("中转", "http", world.port(port));
    write("profiles/r.yaml", &proxies(&[relay("relay_a")]));
    let own = node("自建", "socks5", world.port("socks")).replace('}', ", dialer-proxy: 组}");
    write(
        "clash-verge.yaml",
        &format!(
            "{}\nproxy-groups: [{{name: 组, type: select, proxies: [中转]}}]\n",
            proxies(&[relay("relay_a"), own])
        ),
    );
    let core = Core::open(
        world.dir.clone(),
        None,
        Some(clash.clone()),
        world.settings.clone(),
    )
    .unwrap();
    let id = core.snapshot().proxies[0].id.clone();
    let work = core.create_profile("工作", &id, "自建").unwrap();
    core.activate(&work).unwrap();
    let at = core.snapshot().manager.endpoint.unwrap();
    let shell = core.launch("cmd").unwrap();
    assert_subscription_route(&world, at, "socks", "a", "before.biz.test");
    let config = world.running_config();
    let provider = &config["proxy-providers"]["profile-provider-1"];
    assert_eq!(provider["type"], "file");
    assert!(
        !fs::read_to_string(world.run_dir().join("active.yaml"))
            .unwrap()
            .contains("airport-secret")
    );

    // 更新时正在传输的长连接，例如 AI 正在流式回答。中转换了参数，旧连接多半已经不通，
    // 立即断开让程序重连，重连就走新的中转
    let (mut stream, _body) = long_stream(at);
    world.airport(&proxies(&[relay("relay_b")]));
    core.update_proxy(&id).unwrap();
    assert!(
        wait(|| stream.try_wait().unwrap().is_some()),
        "中转换了，旧连接没有断开"
    );
    assert_subscription_route(&world, at, "socks", "b", "after.biz.test");

    // 线路上的节点没变，只有别的节点变了：正在进行的连接不受影响
    let (mut stream, mut body) = long_stream(at);
    world.airport(&proxies(&[relay("relay_b"), node("别的", "http", 1)]));
    core.update_proxy(&id).unwrap();
    body.read_exact(&mut [0; 30]).unwrap();
    assert!(
        stream.try_wait().unwrap().is_none(),
        "别的节点变了，却断开了长连接"
    );
    stream.kill().unwrap();
    stream.wait().unwrap();
    let same = |core: &Core| {
        let state = core.snapshot().manager;
        assert_eq!(state.endpoint, Some(at), "内核重启了");
        assert!(alive(shell), "更新停掉了应用");
        state
    };
    let sub = same(&core).subscriptions.remove(0);
    assert!(sub.updated.is_some() && sub.failure.is_none() && !sub.missing);

    // 下载失败继续用旧节点，档案页能看到原因
    world.airport("down");
    assert!(core.refresh_subscription().is_err());
    assert!(same(&core).subscriptions[0].failure.is_some());
    assert_subscription_route(&world, at, "socks", "b", "kept.biz.test");

    // 节点没有了：请求被拒绝，不直连，也不换成别的节点。恢复后自动可用
    for body in [
        proxies(&[node("中转 2", "http", world.port("relay_a"))]),
        proxies(&[
            relay("relay_a").replace("http", "direct"),
            node("别的", "http", 1),
        ]),
    ] {
        let (mut stream, _rest) = long_stream(at);
        world.airport(&body);
        core.refresh_subscription().unwrap();
        assert!(same(&core).subscriptions[0].missing);
        assert_chain_blocked(&world, at, "missing.biz.test");
        // 已经建立的连接也立即断开，不再走原来的节点
        assert!(
            wait(|| stream.try_wait().unwrap().is_some()),
            "节点没了，旧连接没有断开"
        );
        world.airport(&proxies(&[relay("relay_a")]));
        core.update_proxy(&id).unwrap();
        assert!(!same(&core).subscriptions[0].missing);
        assert_subscription_route(&world, at, "socks", "a", "recovered.biz.test");
    }

    // 中转关系变了不能原地替换，保持原线路
    write(
        "clash-verge.yaml",
        &proxies(&[
            relay("relay_a"),
            node("自建", "socks5", world.port("socks")),
        ]),
    );
    assert_eq!(proxy(&core, &id).nodes.len(), 2);
    world.airport(&proxies(&[relay("relay_b")]));
    core.update_proxy(&id).unwrap();
    assert_subscription_route(&world, at, "socks", "a", "deferred.biz.test");
    core.activate(&work).unwrap();
    let next = core.snapshot().manager.endpoint.unwrap();
    let before = world.control("")["relay"].as_array().unwrap().len();
    assert_eq!(via(next, "http://flat.biz.test/").0, "200");
    let relays = world.control("")["relay"].as_array().unwrap().len();
    assert_eq!(relays, before, "下次激活应该用新的线路");
    core.stop().unwrap();
    assert!(!alive(shell));
    assert_eq!(cores(), NONE);
    world.assert_logs_clean();
}

/// 内核监视着 ioswitch 写入的节点文件，别人改了它，内核会直接换上。
/// 当作节点被换掉：立即停掉应用，不直连。原样重写不算改动
#[test]
fn proxies_file_tampering_stops_line() {
    let world = World::new();
    world.airport(&proxies(&[node("甲", "socks5", world.port("socks"))]));
    let core = world.open();
    let id = core
        .import_proxies(&[], &world.airport_url())
        .unwrap()
        .remove(0);
    let work = core.create_profile("工作", &id, "甲").unwrap();
    core.activate(&work).unwrap();
    let at = core.snapshot().manager.endpoint.unwrap();
    let shell = core.launch("cmd").unwrap();
    let file = world.run_dir().join("providers/profile-provider-0.yaml");
    let temp = file.with_extension("tmp");
    let replace = |data: &[u8]| {
        fs::write(&temp, data).unwrap();
        fs::rename(&temp, &file).unwrap();
    };
    replace(&fs::read(&file).unwrap());
    thread::sleep(Duration::from_secs(2));
    let state = core.snapshot().manager;
    assert_eq!(state.status, Status::Running, "{:?}", state.error);
    assert_eq!(via(at, "http://same.tamper.test/").0, "200");

    replace(proxies(&[node("甲", "http", world.port("http"))]).as_bytes());
    assert!(
        wait(|| core.snapshot().manager.status == Status::Failed),
        "节点文件被改了还在运行"
    );
    let error = core.snapshot().manager.error.unwrap();
    assert!(error.contains("节点配置被改动"), "{error}");
    assert!(wait(|| !alive(shell)), "应用没有停");
    assert!(wait(|| cores().is_empty()), "内核没有停");
    assert!(!world.saw("direct", "") && !world.saw("dns", "tamper.test"));
}

/// 机场换了密钥：旧连接不断也不通。更新订阅后旧连接立即断开，不用等到超时；
/// 新连接用新密钥，不沿用旧通道。内核经线路访问 DoH 的通道也一样，不会让下一次解析卡住
#[test]
fn proxies_key_change_closes_old_connections() {
    let world = World::new();
    // 像真实的 DoH 一样复用通道，换密钥后这条通道也会不断也不通
    world.control("doh_keep=on");
    let line = |key: &str| {
        proxies(&[
            format!(
                "{{name: 中转, type: http, server: 127.0.0.1, port: {}, username: u, password: {key}}}",
                world.port("relay_k")
            ),
            node("出口", "socks5", world.port("socks")).replace('}', ", dialer-proxy: 中转}"),
        ])
    };
    world.airport(&line("k1"));
    let core = world.open();
    let id = core
        .import_proxies(&[], &world.airport_url())
        .unwrap()
        .remove(0);
    let work = core.create_profile("工作", &id, "出口").unwrap();
    core.activate(&work).unwrap();
    let at = core.snapshot().manager.endpoint.unwrap();
    let shell = core.launch("cmd").unwrap();
    assert_subscription_route(&world, at, "socks", "k", "before.key.test");
    assert_eq!(dns_query(&world, at, "before.doh.key.test").0, "200");
    let (mut stream, _body) = long_stream(at);

    // 机场换了密钥，还没更新订阅：新连接被拒绝，旧连接卡住
    world.control("relay_key=k2");
    let (code, _) = via(at, "http://stale.key.test/");
    assert!(!code.starts_with('2'), "旧密钥还能连上");
    thread::sleep(Duration::from_secs(1));
    assert!(
        stream.try_wait().unwrap().is_none(),
        "旧连接应该卡住而不是断开"
    );

    world.airport(&line("k2"));
    core.update_proxy(&id).unwrap();
    assert!(
        wait(|| stream.try_wait().unwrap().is_some()),
        "更新后旧连接还挂着"
    );
    assert_subscription_route(&world, at, "socks", "k", "after.key.test");
    // 旧的 DoH 通道留着的话，这次解析要卡满内核的 5 秒超时才失败
    let started = Instant::now();
    let (code, reply) = dns_query(&world, at, "after.doh.key.test");
    assert_eq!(code, "200", "{reply}");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "更新后第一次解析卡了 {:?}",
        started.elapsed()
    );
    assert_only_doh(&world, "after.doh.key.test");
    let state = core.snapshot().manager;
    assert_eq!(state.endpoint, Some(at), "内核重启了");
    assert!(alive(shell), "更新停掉了应用");
    assert!(!world.saw("direct", "") && !world.saw("dns", "key.test"));
    core.stop().unwrap();
    assert_eq!(cores(), NONE);
}

/// 每秒查一次出口的线路，用来看连不上时怎么处理
struct Stalling {
    world: World,
    core: Arc<Core>,
    at: Endpoint,
    shell: u32,
    /// 激活后机场收到过的下载次数
    downloads: usize,
}

impl Stalling {
    fn start() -> Self {
        let mut world = World::new();
        world.settings.exit_interval = Duration::from_secs(1);
        world.settings.latency_url = "http://probe.test/".into();
        world.airport(&relayed(&world, "relay_a"));
        let core = world.open();
        let id = core
            .import_proxies(&[], &world.airport_url())
            .unwrap()
            .remove(0);
        let work = core.create_profile("工作", &id, "出口").unwrap();
        core.activate(&work).unwrap();
        let at = core.snapshot().manager.endpoint.unwrap();
        let shell = core.launch("cmd").unwrap();
        let downloads = world.downloads();
        Self {
            world,
            core,
            at,
            shell,
            downloads,
        }
    }

    fn stalled(&self) -> Option<Stall> {
        self.core.snapshot().manager.stalled
    }

    fn assert_running(&self) {
        let state = self.core.snapshot().manager;
        assert_eq!(state.status, Status::Running, "{:?}", state.error);
        assert_eq!(state.endpoint, Some(self.at), "内核重启了");
        assert!(alive(self.shell), "停掉了应用");
    }

    fn finish(self) {
        for kind in ["direct", "dns"] {
            assert!(!self.world.saw(kind, "stall.test"), "{kind} 收到了业务请求");
        }
        assert!(!self.world.saw("direct", ""));
        self.core.stop().unwrap();
        assert_eq!(cores(), NONE);
    }
}

/// 出口节点不通、机场节点通：只提示，不更新订阅
#[test]
fn proxies_stalled_exit_does_not_update() {
    let line = Stalling::start();
    line.world.control("socks=off");
    assert!(
        wait_long(|| line.stalled() == Some(Stall::Exit)),
        "没有提示出口节点连不上"
    );
    assert_eq!(
        line.world.downloads(),
        line.downloads,
        "出口节点的问题不该更新订阅"
    );
    line.world.control("socks=on");
    assert!(wait_long(|| line.stalled().is_none()), "恢复后提示没有消失");
    line.assert_running();
    line.finish();
}

/// 机场节点不通：每次连不上只提前更新一次，没换来能用的节点就提示
#[test]
fn proxies_stalled_line_updates_early_once() {
    let line = Stalling::start();
    let (world, downloads) = (&line.world, line.downloads);

    // 提前更新时下载失败：继续用旧节点，提示连不上和更新失败
    world.control("fail_relay=a");
    world.airport("down");
    assert!(
        wait_long(|| line.stalled() == Some(Stall::Node)),
        "没有提示节点连不上"
    );
    assert_eq!(world.downloads(), downloads + 1);
    let subs = line.core.snapshot().manager.subscriptions;
    assert!(
        subs.iter().any(|sub| sub.failure.is_some()),
        "没有提示订阅更新失败"
    );
    world.airport(&relayed(world, "relay_a"));
    world.control("fail_relay=none");
    assert!(wait_long(|| line.stalled().is_none()));
    line.assert_running();

    // 下载成功但机场节点没变：提示连不上，这次连不上期间不再提前更新
    world.control("fail_relay=a");
    assert!(wait_long(|| line.stalled() == Some(Stall::Node)));
    thread::sleep(Duration::from_secs(4));
    assert_eq!(
        world.downloads(),
        downloads + 2,
        "同一次连不上更新了不止一次"
    );
    world.control("fail_relay=none");
    assert!(wait_long(|| line.stalled().is_none()));
    line.assert_running();
    line.finish();
}

/// 机场节点不通，提前更新换来了新参数就自动用上，不提示；节点没了就断网
#[test]
fn proxies_stalled_line_follows_the_update() {
    let line = Stalling::start();
    let (world, at, downloads) = (&line.world, line.at, line.downloads);

    world.control("fail_relay=a");
    world.airport(&relayed(world, "relay_b"));
    assert!(wait_long(|| world.downloads() == downloads + 1));
    assert!(
        wait_long(|| {
            let host = format!("moved-{}.stall.test", world.downloads());
            via(at, &format!("http://{host}/")).0 == "200"
        }),
        "换了中转没有恢复"
    );
    assert_subscription_route(world, at, "socks", "b", "after.stall.test");
    thread::sleep(Duration::from_secs(3));
    assert_eq!(line.stalled(), None);
    line.assert_running();

    // 机场节点没了：断网，不再提示连不上
    world.control("fail_relay=b");
    world.airport(&proxies(&[node("别的", "http", 1)]));
    assert!(
        wait_long(|| {
            let state = line.core.snapshot().manager;
            state.subscriptions.iter().any(|sub| sub.missing)
        }),
        "节点没了没有断网"
    );
    assert_eq!(line.stalled(), None);
    assert_chain_blocked(world, at, "gone.stall.test");
    line.assert_running();
    line.finish();
}

/// 出口节点的参数被订阅更新改变时接受新 IP，没变而 IP 变了照旧停应用
#[test]
fn proxies_exit_may_change_only_with_its_parameters() {
    let mut world = World::new();
    world.settings.exit_interval = Duration::from_secs(1);
    let exit = |kind: &str, port: &str| proxies(&[node("出口", kind, world.port(port))]);
    world.airport(&exit("socks5", "socks"));
    let core = world.open();
    let id = core
        .import_proxies(&[], &world.airport_url())
        .unwrap()
        .remove(0);
    let work = core.create_profile("工作", &id, "出口").unwrap();
    core.activate(&work).unwrap();
    let at = core.snapshot().manager.endpoint;
    let shell = core.launch("cmd").unwrap();
    let saved = || world.saved()["exits"][format!("{id}/出口")].clone();
    let old = saved();
    assert_eq!(old["ip"], EXIT);

    world.airport(&exit("http", "http"));
    core.update_proxy(&id).unwrap();
    world.control("exit=198.51.100.7");
    let next = Some("198.51.100.7".parse().unwrap());
    assert!(
        wait(|| core.snapshot().manager.exit_ip == next),
        "没有接受新的出口：{:?}",
        core.snapshot().manager.error
    );
    assert_eq!(core.snapshot().manager.endpoint, at);
    assert!(alive(shell));
    core.snapshot();
    assert_eq!(saved()["ip"], "198.51.100.7");
    assert_ne!(saved()["print"], old["print"]);

    // 参数不变，出口又变了
    world.control("exit=198.51.100.8");
    assert!(
        wait(|| core.snapshot().manager.status == Status::Failed),
        "没有发现出口变化"
    );
    assert!(wait(|| !alive(shell)));
    assert!(core.activate(&work).is_err(), "重试也要求与记录一致");

    // 没有运行时更新过参数，下次启动接受新 IP
    world.airport(&exit("socks5", "socks"));
    core.update_proxy(&id).unwrap();
    core.activate(&work).unwrap();
    assert_eq!(saved()["ip"], "198.51.100.8");
    core.stop().unwrap();
    assert_eq!(cores(), NONE);
}

/// 内核自己更新的订阅当出口时，规则相同
#[test]
fn subscription_exit_may_change_with_its_parameters() {
    let mut world = World::new();
    world.settings.exit_interval = Duration::from_secs(1);
    world.control("subscription=edge");
    let mut profile = subscription_profile(&world, "SOCKS", 86400, true);
    let cache = proxies(&[node("中转 04", "socks5", world.port("socks"))]);
    fs::write(world.dir.join("original.yaml"), cache).unwrap();
    let config = ClashConfig::load(&world.dir.join("source.yaml"), world.dir.clone()).unwrap();
    profile.chain = config.chain("中转 04").unwrap();
    world.settings.ip_check = Some(check_plan());
    let manager = Manager::new(world.settings.clone());
    let at = activate(&manager, &profile, &[]);
    let old = manager.exit().unwrap();
    assert_eq!(settled(&manager).exit, old.ip);
    manager.refresh_subscriptions().unwrap();
    world.control("exit=198.51.100.7");
    let next = Some("198.51.100.7".parse().unwrap());
    assert!(wait(|| manager.state().exit_ip == next), "没有接受新出口");
    assert_eq!(manager.state().endpoint, Some(at));
    assert_ne!(manager.exit().unwrap().print, old.print);
    assert!(
        wait(|| manager.state().ip_check.is_some_and(|check| {
            Some(check.exit) == next && check.status == ipcheck::Status::Passed
        })),
        "出口换了要重新检查"
    );
    world.control("exit=198.51.100.8");
    assert!(wait(|| manager.state().status == Status::Failed));
}

/// 激活后在后台检查出口和 DNS 地区，不挡激活和应用，请求都经档案线路
#[test]
fn ip_check_runs_after_activation_without_blocking_it() {
    let mut world = World::new();
    world.settings.ip_check = Some(check_plan());
    world.control("check_delay=1500");
    let manager = Manager::new(world.settings.clone());
    activate(&manager, &world.profile("A"), &[world.app("app")]);
    let state = manager.state();
    assert_eq!(state.status, Status::Running);
    assert_eq!(
        state.ip_check.as_ref().map(|check| check.status),
        Some(ipcheck::Status::Checking),
        "激活不等检查"
    );
    world.app_dumps("app");

    let check = settled(&manager);
    assert_eq!(check.status, ipcheck::Status::Passed, "{check:?}");
    assert_eq!(check.exit, EXIT.parse::<Ipv4Addr>().unwrap());
    let names: Vec<_> = check.items.iter().map(|item| item.name).collect();
    assert_eq!(names, ["出口", "Claude", "DNS"]);
    assert!(check.items.iter().all(|item| item.regions == ["JP"]));
    let exit = &check_item(&check, "出口").hosts;
    assert_eq!(exit.len(), 1);
    assert_eq!(exit[0].ip, EXIT.parse::<std::net::IpAddr>().unwrap());
    assert_eq!(
        exit[0].isp.as_deref(),
        Some("Mock ISP"),
        "出口的服务商来自 IPPure"
    );
    assert_eq!(exit[0].asn, Some(64500));
    assert_eq!(check.quality.as_ref().map(|q| q.score), Some(6));
    let dns = &check_item(&check, "DNS").hosts;
    assert_eq!(
        check_ips(check_item(&check, "DNS")),
        ["198.51.100.53".parse::<std::net::IpAddr>().unwrap()]
    );
    assert_eq!(dns[0].seen_by, ["browserleaks", "surfshark", "ipleak"]);
    assert_eq!(dns[0].isp.as_deref(), Some("Mock DNS"));
    let events = world.control("");
    let paths: Vec<_> = events["check"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap())
        .collect();
    let mut traces: Vec<_> = paths
        .iter()
        .filter_map(|p| p.strip_prefix("/trace/"))
        .collect();
    traces.sort_unstable();
    assert_eq!(traces, ["api.anthropic.com", "claude.ai", "claude.com"]);
    assert_eq!(paths.iter().filter(|p| **p == "/dnsdetection/").count(), 2);
    assert_eq!(paths.iter().filter(|p| **p == "/browserleaks/").count(), 2);
    assert_eq!(paths.iter().filter(|p| **p == "/surfshark/").count(), 2);
    assert_eq!(paths.iter().filter(|p| **p == "/ippure").count(), 1);
    assert_eq!(
        paths.iter().filter(|p| p.starts_with("/json/")).count(),
        0,
        "网站看到的出口地区一致、DNS 服务器别处给了位置时不再查 IPLeak"
    );
    assert!(world.saw("socks", "check.test:443"), "检查请求要经档案线路");
    let mut registration = check.registration;
    wait(|| {
        registration = manager.state().ip_check.unwrap().registration;
        registration.map.is_some() && registration.asn_country.value.is_some()
    });
    assert_eq!(registration.status.value.as_deref(), Some("ASSIGNED"));
    assert_eq!(
        registration.address.value.as_deref(),
        Some("1-1 Mock, Tokyo, Japan"),
        "跟着跳转查到登记机构"
    );
    assert_eq!(
        registration.map,
        Some(ipcheck::Spot {
            query: "1-1 Mock, Tokyo, Japan".into(),
            exact: true
        })
    );
    assert_eq!(registration.asn_country.value.as_deref(), Some("JP"));

    // 界面拿到的快照里只有检查结果，没有原来的核对项
    let json = serde_json::to_value(manager.state()).unwrap();
    assert_eq!(json["ip_check"]["status"], "passed");
    assert!(json.get("checks").is_none());
    manager.stop().unwrap();
}

/// 三个 Google 页面同时问，按票数定，一样多或都查不到时看 ASN 注册地。和节点地区不同也不影响检查通过
#[test]
fn ip_check_asks_google_where_the_exit_is() {
    let mut world = World::new();
    world.settings.ip_check = Some(check_plan());
    world.control("check_google=US,US,JP");
    let manager = Manager::new(world.settings.clone());
    activate(&manager, &world.profile("A"), &[]);
    let google = || {
        let mut found = None;
        wait(|| {
            found = manager.state().ip_check.map(|check| check.google);
            found.as_ref().is_some_and(|g| {
                g.status != ipcheck::Poll::Checking
                    && g.votes
                        .iter()
                        .all(|v| v.country.is_some() || v.problem.is_some())
            })
        });
        found.unwrap()
    };
    let found = google();
    assert_eq!(found.status, ipcheck::Poll::Decided, "{found:?}");
    assert_eq!(found.country.as_deref(), Some("US"));
    let votes: Vec<_> = found.votes.iter().map(|v| v.country.as_deref()).collect();
    assert_eq!(votes, [Some("US"), Some("US"), Some("JP")]);
    assert_eq!(settled(&manager).status, ipcheck::Status::Passed);

    // 模拟的 ASN 注册在 JP
    world.control("check_google=-,US,JP");
    manager.recheck().unwrap();
    let found = google();
    assert_eq!(found.country.as_deref(), Some("JP"), "{found:?}");
    assert!(!found.guessed);
    assert!(found.votes[0].problem.is_some());

    world.control("check_google=-,US,TW");
    manager.recheck().unwrap();
    let found = google();
    assert_eq!(found.status, ipcheck::Poll::Split, "{found:?}");

    world.control("check_google=-,-,-");
    manager.recheck().unwrap();
    let found = google();
    assert_eq!(found.country.as_deref(), Some("JP"), "{found:?}");
    assert!(found.guessed);
    assert_eq!(settled(&manager).status, ipcheck::Status::Passed);
    manager.stop().unwrap();
}

/// 不在支持地区的判失败；限流不重试，算没查完；重新检查不影响运行
#[test]
fn ip_check_reports_unsupported_dns_and_rate_limits() {
    let mut world = World::new();
    world.settings.ip_check = Some(check_plan());
    world.control("check_geo=198.51.100.53=HK");
    let manager = Manager::new(world.settings.clone());
    let at = activate(&manager, &world.profile("A"), &[]);
    let check = settled(&manager);
    assert_eq!(check.status, ipcheck::Status::Failed, "{check:?}");
    let dns = check_item(&check, "DNS");
    assert_eq!(dns.status, ipcheck::Status::Failed);
    assert_eq!(dns.regions, ["HK"]);
    assert_eq!(check_item(&check, "出口").status, ipcheck::Status::Passed);
    assert_eq!(manager.state().status, Status::Running, "没通过也不停档案");

    // 补充的 DNS 检测打不开时，服务器的地区改在 IPLeak 查，不算缺证据
    world.control("check_geo=&check_trace=limit&check_more=off");
    let before = world.control("")["check"].as_array().unwrap().len();
    manager.recheck().unwrap();
    let check = settled(&manager);
    assert_eq!(check.status, ipcheck::Status::Unexecuted, "{check:?}");
    let problem = check_item(&check, "Claude").problem.as_deref().unwrap();
    assert!(problem.contains("claude.com 限流了"));
    assert_eq!(check_item(&check, "DNS").status, ipcheck::Status::Passed);
    let events = world.control("");
    let traces = events["check"].as_array().unwrap()[before..]
        .iter()
        .filter(|x| x.as_str().unwrap().starts_with("/trace/"))
        .count();
    assert_eq!(traces, 3, "限流不重试");
    assert!(
        events["check"].as_array().unwrap()[before..]
            .iter()
            .any(|x| x.as_str().unwrap() == "/json/198.51.100.53"),
        "{events}"
    );
    assert_eq!(manager.state().endpoint, Some(at), "重新检查不重启内核");
    manager.stop().unwrap();
    assert!(manager.recheck().is_err(), "没有运行时不能检查");
}

/// 久了没查过就在后台重查：查的时候旧结果照用，没查到的沿用上次的，查出问题才换掉
#[test]
fn ip_check_is_repeated_in_the_background() {
    let mut world = World::new();
    world.settings.ip_check = Some(check_plan());
    world.settings.check_age = Duration::from_secs(1);
    world.settings.check_retry = Duration::from_secs(1);
    let manager = Manager::new(world.settings.clone());
    manager.set_ipapi_key(Some("k1".into()));
    let at = activate(&manager, &world.profile("A"), &[]);
    let first = settled(&manager);
    assert_eq!(first.status, ipcheck::Status::Passed, "{first:?}");

    let asked = || {
        let events = world.control("");
        let all = events["check"].as_array().unwrap().iter();
        all.filter(|x| x.as_str().unwrap().starts_with("/trace/"))
            .count()
    };
    // 检测网站限流：又查了两轮，结果仍是上次的，中途也没有变回正在查
    world.control("check_trace=limit");
    let before = asked();
    assert!(
        wait(|| {
            let check = manager.state().ip_check.unwrap();
            assert_eq!(check.status, ipcheck::Status::Passed, "{check:?}");
            asked() >= before + 6
        }),
        "没有在后台重查"
    );

    world.control("check_trace=ok&check_score=88");
    assert!(
        wait(|| {
            let check = manager.state().ip_check.unwrap();
            check.quality.is_some_and(|quality| quality.score == 88)
        }),
        "查到的新结果没有换上"
    );
    assert_eq!(manager.state().endpoint, Some(at), "重查不重启内核");
    manager.stop().unwrap();
}

/// 订阅更新成功就跟着重查一次节点，节点没变也查；更新失败不查，上次的结果留着
#[test]
fn ip_check_follows_successful_updates() {
    let mut world = World::new();
    world.settings.ip_check = Some(check_plan());
    world.airport(&proxies(&[node("出口", "socks5", world.port("socks"))]));
    let core = world.open();
    let id = core
        .import_proxies(&[], &world.airport_url())
        .unwrap()
        .remove(0);
    let work = core.create_profile("工作", &id, "出口").unwrap();
    core.activate(&work).unwrap();
    let first = settled(core.network());
    assert_eq!(first.quality.unwrap().score, 6);

    world.control("check_score=88");
    world.airport("proxies: []");
    assert!(core.update_proxy(&id).is_err());
    thread::sleep(Duration::from_secs(2));
    let check = core.network().state().ip_check.unwrap();
    assert_eq!(check.quality.unwrap().score, 6, "更新失败不重查");

    world.airport(&proxies(&[node("出口", "socks5", world.port("socks"))]));
    core.update_proxy(&id).unwrap();
    assert!(
        wait(|| {
            let check = core.network().state().ip_check.unwrap();
            check.quality.is_some_and(|quality| quality.score == 88)
        }),
        "更新成功后没有重查"
    );
    core.stop().unwrap();
}

/// 有 ipapi.is 密钥才查，经档案线路带上出口和密钥；密钥无效时界面请用户重填，不影响判定。
/// 填好密钥后只补查 ipapi.is，网站和 DNS 不重查
#[test]
fn ip_check_asks_ipapi_only_with_a_key() {
    let mut world = World::new();
    world.settings.ip_check = Some(check_plan());
    let manager = Manager::new(world.settings.clone());
    activate(&manager, &world.profile("A"), &[]);
    let check = settled(&manager);
    assert_eq!(check.security_key, Some("missing"));
    let asked = |events: &serde_json::Value| {
        events["check"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|x| x.as_str().unwrap().starts_with("/ipapi/"))
            .count()
    };
    assert_eq!(asked(&world.control("")), 0, "没有密钥不请求");

    let before = world.control("")["check"].as_array().unwrap().len();
    manager.set_ipapi_key(Some("k1".into()));
    manager.recheck_security();
    let check = security_settled(&manager);
    assert_eq!(check.security_key, None, "{check:?}");
    assert_eq!(check.status, ipcheck::Status::Passed, "别的结果原样留着");
    let security = check.security.expect("有密钥要查到安全检测");
    assert!(!security.vpn);
    assert_eq!(security.company_abuse.as_deref(), Some("0.0098 (Elevated)"));
    let events = world.control("");
    assert!(
        events["check"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| *x == format!("/ipapi/{EXIT}/k1")),
        "{events}"
    );
    let after: Vec<_> = events["check"].as_array().unwrap()[before..]
        .iter()
        .filter(|x| !x.as_str().unwrap().starts_with("/ipapi/"))
        .collect();
    assert!(after.is_empty(), "填好密钥只查 ipapi.is：{after:?}");

    manager.set_ipapi_key(Some("bad".into()));
    manager.recheck_security();
    let check = security_settled(&manager);
    assert_eq!(check.security_key, Some("invalid"));
    assert_eq!(check.status, ipcheck::Status::Passed, "密钥无效不影响判定");
    manager.stop().unwrap();
}

/// 密钥只认字母和数字，存进配置文件，不进快照；重新打开后检查照样用它
#[test]
fn ipapi_key_is_saved_and_used_after_reopening() {
    let mut world = World::new();
    world.settings.ip_check = Some(check_plan());
    let core = world.open();
    assert!(core.set_ipapi_key("  ").is_err());
    assert!(
        core.set_ipapi_key("k1&q=1.1.1.1").is_err(),
        "密钥会拼进地址"
    );
    core.set_ipapi_key(" k1secret2demo ").unwrap();
    let saved: Json =
        serde_json::from_str(&fs::read_to_string(world.dir.join("profiles.json")).unwrap())
            .unwrap();
    assert_eq!(saved["ipapi_key"], "k1secret2demo", "{saved}");
    let snapshot = serde_json::to_string(&core.snapshot()).unwrap();
    assert!(!snapshot.contains("k1secret"), "密钥不进快照");
    assert_eq!(core.snapshot().ipapi_key_tail.as_deref(), Some("demo"));
    drop(core);

    let core = world.open();
    let source = world.dir.join("nodes.yaml");
    fs::write(
        &source,
        proxies(&[node("甲", "socks5", world.port("socks"))]),
    )
    .unwrap();
    let proxy = import_file(&core, &source);
    let id = core.create_profile("工作", &proxy, "甲").unwrap();
    core.activate(&id).unwrap();
    let check = settled(core.network());
    assert_eq!(check.security_key, None, "{check:?}");
    assert!(
        world.control("")["check"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| *x == format!("/ipapi/{EXIT}/k1secret2demo"))
    );

    // 删除后不再查，界面换回填写框
    core.clear_ipapi_key().unwrap();
    assert_eq!(core.snapshot().ipapi_key_tail, None);
    let check = settled(core.network());
    assert_eq!(check.security_key, Some("missing"), "{check:?}");
    core.stop().unwrap();
}

/// 先让旧密钥的补查到达模拟服务，等新状态生效后才放行。只有旧结果带 VPN 标记。
/// `kept` 为 false 时，换完以后旧补查的连接应该已经被断开
fn with_late_ipapi(kept: bool, change: impl FnOnce(&World, &Core, &str)) {
    let mut world = World::new();
    world.settings.ip_check = Some(check_plan());
    world.settings.exit_interval = Duration::from_secs(1);
    world.settings.timeout = Duration::from_secs(20);
    world.airport(&proxies(&[node("出口", "socks5", world.port("socks"))]));
    let core = world.open();
    let proxy = core
        .import_proxies(&[], &world.airport_url())
        .unwrap()
        .remove(0);
    let id = core.create_profile("工作", &proxy, "出口").unwrap();
    core.activate(&id).unwrap();
    assert_eq!(settled(core.network()).security_key, Some("missing"));

    world.control("ipapi=hold");
    core.set_ipapi_key("old").unwrap();
    assert!(
        wait(|| world.control("")["ipapi"] == "waiting"),
        "旧补查未到达"
    );
    assert!(world.saw("check", &format!("/ipapi/{EXIT}/old")));
    change(&world, &core, &proxy);
    let expected = core.network().state().ip_check.unwrap();
    if kept {
        assert_eq!(
            world.control("ipapi=release")["ipapi"],
            "waiting",
            "旧补查提前结束"
        );
        assert!(
            wait(|| world.control("")["ipapi"] == "done"),
            "旧补查没有完整返回"
        );
    } else {
        assert!(
            wait(|| world.control("")["ipapi"] == "aborted"),
            "换了节点，旧补查的连接还挂着"
        );
        world.control("ipapi=release");
    }
    assert_eq!(
        core.network().state().ip_check,
        Some(expected),
        "迟到的补查覆盖了当前结果"
    );
    core.stop().unwrap();
}

#[test]
fn ipapi_late_reply_after_key_change() {
    with_late_ipapi(true, |world, core, _| {
        core.set_ipapi_key("new").unwrap();
        let check = security_settled(core.network());
        assert!(world.saw("check", &format!("/ipapi/{EXIT}/new")));
        assert!(!check.security.expect("新密钥应查到结果").vpn);
    });
}

#[test]
fn ipapi_late_reply_after_key_removal() {
    with_late_ipapi(true, |_, core, _| {
        core.clear_ipapi_key().unwrap();
        let check = core.network().state().ip_check.unwrap();
        assert_eq!(check.security_key, Some("missing"));
        assert!(check.security.is_none() && check.security_problem.is_none());
    });
}

#[test]
fn ipapi_late_reply_after_node_change() {
    let next = World::new();
    let exit = "198.51.100.7";
    next.control(&format!("exit={exit}"));
    with_late_ipapi(false, |world, core, proxy| {
        // 订阅原地换了出口节点的参数，经过线路的旧连接都会断开，旧补查也跟着结束，不会晚到
        let at = core.network().state().endpoint.unwrap();
        world.airport(&proxies(&[node("出口", "socks5", next.port("socks"))]));
        core.update_proxy(proxy).unwrap();
        assert!(
            wait(|| core.network().state().ip_check.is_some_and(|check| {
                check.exit == exit.parse::<Ipv4Addr>().unwrap()
                    && check.status == ipcheck::Status::Passed
            })),
            "新节点没有完成出口检查"
        );
        assert_eq!(core.network().state().endpoint, Some(at));
        assert!(next.saw("check", &format!("/ipapi/{exit}/old")));
        assert!(
            !settled(core.network())
                .security
                .expect("新节点应查到结果")
                .vpn
        );
    });
}

/// 两个节点出口相同，DNS 服务器不同。换节点和切回都要重新取样。
#[test]
fn ip_check_follows_node_changes_even_with_the_same_exit() {
    let (mut first, second) = (World::new(), World::new());
    first.settings.ip_check = Some(check_plan());
    first.control("check_geo=198.51.100.53=HK");
    second.control("check_dns=198.51.100.54");
    let source = first.dir.join("nodes.yaml");
    fs::write(
        &source,
        proxies(&[
            node("甲", "socks5", first.port("socks")),
            node("乙", "socks5", second.port("socks")),
        ]),
    )
    .unwrap();
    let core = first.open();
    let proxy = import_file(&core, &source);
    let id = core.create_profile("工作", &proxy, "甲").unwrap();
    let verify = |ip: &str, region: &str, status| {
        let check = settled(core.network());
        let dns = check_item(&check, "DNS");
        assert_eq!(check_ips(dns), [ip.parse::<std::net::IpAddr>().unwrap()]);
        assert_eq!(dns.regions, [region]);
        assert_eq!(dns.status, status);
    };
    core.activate(&id).unwrap();
    verify("198.51.100.53", "HK", ipcheck::Status::Failed);
    core.set_line(&id, &proxy, "乙").unwrap();
    verify("198.51.100.54", "JP", ipcheck::Status::Passed);
    core.set_line(&id, &proxy, "甲").unwrap();
    verify("198.51.100.53", "HK", ipcheck::Status::Failed);
    assert_eq!(
        first.control("")["check"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|path| **path == "/dnsdetection/")
            .count(),
        4
    );
    core.stop().unwrap();
}

/// 换了会话，旧检查的结果不写回
#[test]
fn ip_check_result_is_dropped_when_the_line_changes() {
    let mut world = World::new();
    world.settings.ip_check = Some(check_plan());
    world.control("check_delay=1500");
    let manager = Manager::new(world.settings.clone());
    activate(&manager, &world.profile("A"), &[]);
    assert_eq!(
        manager.state().ip_check.map(|check| check.status),
        Some(ipcheck::Status::Checking)
    );
    manager.stop().unwrap();
    assert!(manager.state().ip_check.is_none());
    thread::sleep(Duration::from_secs(3));
    assert!(manager.state().ip_check.is_none(), "旧检查的结果不能写回");

    world.control("check_delay=0");
    activate(&manager, &world.profile("A"), &[]);
    assert_eq!(settled(&manager).status, ipcheck::Status::Passed);
    manager.stop().unwrap();
}

/// 转发到 `target` 的节点。每个连接先交给 `accept`，返回 false 就断开
fn gate(target: u16, accept: impl Fn(usize) -> bool + Send + Sync + 'static) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let accept = Arc::new(accept);
    thread::spawn(move || {
        for (count, client) in listener.incoming().map_while(Result::ok).enumerate() {
            let accept = accept.clone();
            thread::spawn(move || {
                if !accept(count) {
                    return;
                }
                let server = TcpStream::connect(("127.0.0.1", target)).unwrap();
                let (mut from, mut to) = (client.try_clone().unwrap(), server.try_clone().unwrap());
                thread::spawn(move || {
                    let _ = std::io::copy(&mut from, &mut to);
                    let _ = to.shutdown(std::net::Shutdown::Both);
                });
                let (mut from, mut to) = (server, client);
                let _ = std::io::copy(&mut from, &mut to);
                let _ = to.shutdown(std::net::Shutdown::Both);
            });
        }
    });
    port
}

/// 延迟不含建立连接的时间，偶尔失败一次的节点会再测一次
#[test]
fn proxies_latency_skips_setup_time_and_retries() {
    const SETUP: Duration = Duration::from_millis(1500);
    let mut world = World::new();
    world.settings.latency_url = "http://delay.test/".into();
    let socks = world.port("socks");
    let slow = gate(socks, |_| {
        thread::sleep(SETUP);
        true
    });
    let flaky = gate(socks, |count| count > 0);
    let file = world.dir.join("nodes.yaml");
    let body = proxies(&[
        node("连接慢", "socks5", slow),
        node("偶尔失败", "socks5", flaky),
    ]);
    fs::write(&file, body).unwrap();
    let core = world.open();
    let id = import_file(&core, &file);
    core.test_proxy(&id).unwrap();
    assert!(wait(|| !proxy(&core, &id).testing), "测试没有结束");
    let delays = proxy(&core, &id).delays;
    let slow = delays["连接慢"].unwrap();
    assert!(
        slow > 0 && u128::from(slow) < SETUP.as_millis(),
        "延迟含有建立连接的时间：{delays:?}"
    );
    assert!(delays["偶尔失败"].unwrap() > 0, "没有再测一次：{delays:?}");
}

/// 测延迟用独立的临时内核，逐个给出结果，结束后不留进程和目录
#[test]
fn proxies_latency_uses_a_separate_core() {
    let mut world = World::new();
    world.settings.latency_url = "http://delay.test/".into();
    world.settings.latency_timeout = Duration::from_secs(2);
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let silent = silent.local_addr().unwrap().port();
    let socks = world.port("socks");
    let file = world.dir.join("nodes.yaml");
    let body = proxies(&[
        node("正常", "socks5", socks),
        node("坏", "ss", 1).replace('}', ", cipher: nope, password: x}"),
        node("带中转", "socks5", socks).replace('}', ", dialer-proxy: 中转}"),
        node("中转", "http", world.port("relay_a")),
        node("不通", "socks5", 1),
        node("没反应", "socks5", silent),
        node("解析不了", "socks5", socks).replace('}', ", dialer-proxy: 没有}"),
    ]);
    fs::write(&file, body).unwrap();
    // 上次留下的临时文件，包括旧版本放在 latency/ 和档案目录里的
    let latency = world.settings.temp_dir.join("latency");
    let profile = world.settings.runtime_dir.join("old");
    let left = [
        latency.join("left"),
        world.settings.temp_dir.join("terminal/ioswitch-left.sh"),
        world.dir.join("latency/left"),
        profile.join("ioswitch-left.sh"),
    ];
    for path in &left {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "").unwrap();
    }
    fs::write(profile.join("config.yaml"), "").unwrap();
    let core = world.open();
    for path in &left {
        assert!(!path.exists(), "没有清理上次留下的 {}", path.display());
    }
    assert!(!world.dir.join("latency").exists());
    assert!(profile.join("config.yaml").exists(), "删掉了档案的内核文件");
    let id = import_file(&core, &file);
    let work = core.create_profile("工作", &id, "正常").unwrap();
    core.activate(&work).unwrap();
    let at = core.snapshot().manager.endpoint.unwrap();
    let mine = cores();

    // 档案运行后只测正在用的节点
    core.test_node(&id, "正常").unwrap();
    assert!(wait(|| !proxy(&core, &id).testing), "测试没有结束");
    let delays = proxy(&core, &id).delays;
    assert!(
        delays.len() == 1 && delays["正常"].unwrap() > 0,
        "应该只测当前节点：{delays:?}"
    );
    // 只测一个的还没完又要测全部，改测全部
    core.test_node(&id, "不通").unwrap();
    core.test_proxy(&id).unwrap();
    let first = proxy(&core, &id);
    assert!(first.testing && first.delays.len() == 7);
    core.test_proxy(&id).unwrap();
    assert!(wait(|| !proxy(&core, &id).testing), "测试没有结束");
    let delays = proxy(&core, &id).delays;
    for name in ["正常", "带中转"] {
        assert!(delays[name].unwrap() > 0, "{name} 应该能通：{delays:?}");
    }
    // 中转只放行模拟的 ISP 端口，直接当出口时不通
    for name in ["坏", "不通", "没反应", "解析不了", "中转"] {
        assert_eq!(delays[name], Some(0), "{name}：{delays:?}");
    }
    assert!(world.saw("relay", &format!("a 127.0.0.1:{socks}")));
    let clean = || fs::read_dir(&latency).map_or(0, Iterator::count) == 0;
    assert!(clean(), "留下了目录");
    assert_eq!(cores(), mine, "留下了进程或影响了运行中的档案");
    assert_eq!(via(at, "http://still.biz.test/").0, "200");

    // 删除代理或退出软件时停掉测试
    let spare = import_file(&core, &file);
    core.test_proxy(&spare).unwrap();
    assert!(wait(|| cores().len() > mine.len()));
    core.delete_proxy(&spare).unwrap();
    assert!(wait(|| clean() && cores() == mine));
    core.test_proxy(&id).unwrap();
    assert!(wait(|| cores().len() > mine.len()));
    core.shutdown();
    assert!(clean());
    assert!(wait(|| cores().is_empty()));
}

/// 机场节点经中转到出口。只换中转的端口，出口节点不变
fn relayed(world: &World, relay: &str) -> String {
    proxies(&[
        node("中转", "http", world.port(relay)),
        node("出口", "socks5", world.port("socks")).replace('}', ", dialer-proxy: 中转}"),
    ])
}

/// 打开软件、导入每分钟更新的订阅、激活并打开终端，定时更新由软件自己触发
fn open_scheduled(world: &World) -> (Arc<Core>, Endpoint, u32) {
    world.airport(&relayed(world, "relay_a"));
    let core = world.open();
    let id = core
        .import_proxies(&[], &world.airport_url())
        .unwrap()
        .remove(0);
    core.save_proxy(&id, "机场", true, 1).unwrap();
    let work = core.create_profile("工作", &id, "出口").unwrap();
    core.activate(&work).unwrap();
    let shell = core.launch("cmd").unwrap();
    core.schedule();
    let at = core.snapshot().manager.endpoint.unwrap();
    (core, at, shell)
}

/// 定时更新 10 秒一轮，两轮更新和一次睡眠不用等满一分钟
const SHORT_MINUTE: Duration = Duration::from_secs(10);
const REAL_MINUTE: Duration = Duration::from_secs(60);

/// 连续使用两轮定时更新的时间，期间出口反复核对。每个请求都要成功，
/// 内核和终端不能断。一直开着的长连接只在中转换了参数时断开
#[test]
fn line_stays_up_across_updates() {
    assert_line_stays_up(SHORT_MINUTE, 20, 8);
}

/// 同上，按正式版的间隔连续用两分钟，看用久了才会出的问题
#[test]
#[ignore = "要两分多钟，发布前跑"]
fn line_stays_up_for_two_minutes() {
    assert_line_stays_up(REAL_MINUTE, 60, 15);
}

/// `requests` 和 `checks` 是期间至少要完成的请求次数和出口核对次数
fn assert_line_stays_up(minute: Duration, requests: usize, checks: usize) {
    let mut world = World::new();
    world.settings.minute = minute;
    world.settings.exit_interval = minute / 12;
    let (core, at, shell) = open_scheduled(&world);
    // 机器慢时，打开终端就可能用掉一轮
    let first = world.downloads();
    let (mut stream, mut output) = long_stream(at);
    // 中转换了参数时旧连接会被断开，重连后继续用
    let mut cut = 0;
    let mut reconnect = |stream: &mut Child, output: &mut ChildStdout| {
        if stream.try_wait().unwrap().is_some() {
            cut += 1;
            (*stream, *output) = long_stream(at);
        }
    };

    let exits = || {
        let seen = world.control("");
        let all = seen["socks"].as_array().unwrap().iter();
        all.filter(|x| *x == "exit.test:443").count()
    };
    let (checked, started) = (exits(), Instant::now());
    let (mut count, mut relay) = (0, "a");
    let length = minute * 2 + Duration::from_secs(5);
    // 请求先后走过的中转
    let mut changes = vec![];
    let mut updates = 0;
    // 机器慢时，第二次更新可能赶在最后才生效，接着发到请求换过去、次数也够为止
    while started.elapsed() < length
        || ((changes.len() < 3 || count < requests)
            && started.elapsed() < length + Duration::from_secs(30))
    {
        // 每次更新前换掉订阅内容，更新后请求应改走新的中转
        let next = if updates == 0 { "b" } else { "a" };
        if next != relay {
            world.airport(&relayed(&world, &format!("relay_{next}")));
            relay = next;
        }
        let host = format!("n{count}.soak.test");
        let (code, body) = via(at, &format!("http://{host}/"));
        assert_eq!(
            (code.as_str(), body.as_str()),
            ("200", "via-upstream"),
            "第 {count} 次请求失败，已运行 {:?}",
            started.elapsed()
        );
        // 每查一次都要另起一个 curl，所以一次查全
        let events = world.control("");
        updates = events["airport"].as_array().unwrap().len() - first;
        let used = ["a", "b"]
            .into_iter()
            .find(|r| through_relay(&events, 0, "socks", r, &host))
            .unwrap_or_else(|| panic!("{host} 没有对应的中转记录"));
        if changes.last() != Some(&used) {
            changes.push(used);
        }
        let state = core.snapshot().manager;
        assert_eq!(state.status, Status::Running, "{:?}", state.error);
        assert_eq!(state.endpoint, Some(at), "内核重启了");
        assert!(state.subscriptions[0].failure.is_none());
        assert!(alive(shell), "终端意外关闭");
        reconnect(&mut stream, &mut output);
        count += 1;
        thread::sleep(minute / 60);
    }
    thread::sleep(Duration::from_secs(1));
    reconnect(&mut stream, &mut output);
    assert!(count >= requests, "{length:?} 内只完成了 {count} 次请求");
    assert!(updates >= 2, "订阅没有按时更新两次");
    assert!(exits() - checked >= checks, "出口没有反复核对");
    assert_eq!(
        changes,
        ["a", "b", "a"],
        "两次定时更新后业务请求应跟随中转变化"
    );
    // 只在中转换掉的两次断开，查出口和定时更新本身不断开
    assert_eq!(cut, 2, "长连接断开的次数不对");
    output.read_exact(&mut [0; 10]).unwrap();
    assert!(stream.try_wait().unwrap().is_none(), "长连接断了");
    stream.kill().unwrap();
    stream.wait().unwrap();
    assert!(!world.saw("direct", "") && !world.saw("dns", "soak.test"));
    core.shutdown();
    assert!(wait(|| !alive(shell) && cores().is_empty()), "退出后有残留");
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtSuspendProcess(process: windows_sys::Win32::Foundation::HANDLE) -> i32;
    fn NtResumeProcess(process: windows_sys::Win32::Foundation::HANDLE) -> i32;
}

fn freeze(pid: u32, frozen: bool) {
    use windows_sys::Win32::{
        Foundation::CloseHandle,
        System::Threading::{OpenProcess, PROCESS_SUSPEND_RESUME},
    };
    // SAFETY: 只操作本测试启动的进程，句柄检查后使用并关闭
    let status = unsafe {
        let process = OpenProcess(PROCESS_SUSPEND_RESUME, 0, pid);
        assert!(!process.is_null(), "无法打开进程 {pid}");
        let status = if frozen {
            NtSuspendProcess(process)
        } else {
            NtResumeProcess(process)
        };
        CloseHandle(process);
        status
    };
    assert!(status >= 0, "无法冻结或恢复进程 {pid}：{status:#x}");
}

/// 模拟电脑睡眠：同时冻结 ioswitch、内核和终端，睡过一轮定时更新，期间断开全部旧连接，
/// 醒来后网络先不可用再恢复。没有让电脑真正睡眠
#[test]
fn line_recovers_after_simulated_sleep() {
    assert_line_recovers("line_recovers_after_simulated_sleep", SHORT_MINUTE);
}

/// 同上，按正式版的间隔睡 65 秒，看睡久了才会出的问题
#[test]
#[ignore = "要一分半钟，发布前跑"]
fn line_recovers_after_a_minute_of_sleep() {
    assert_line_recovers("line_recovers_after_a_minute_of_sleep", REAL_MINUTE);
}

/// `name` 是用例自己的名字，用来启动扮演 ioswitch 的子进程
fn assert_line_recovers(name: &str, minute: Duration) {
    const CHILD: &str = "IOSWITCH_TEST_SLEEP";
    if std::env::var_os(CHILD).is_some() {
        // 由下面的父进程启动，扮演 ioswitch
        let mut world = World::new();
        world.settings.minute = minute;
        world.settings.exit_interval = Duration::from_secs(2);
        let (_core, at, shell) = open_scheduled(&world);
        println!(
            "\nREADY {} {} {shell} {} {} {} {} {}",
            at.core_pid,
            world.mock.id(),
            at.proxy_port,
            at.controller_port,
            world.port("control"),
            world.port("relay_b"),
            world.dir.display()
        );
        thread::sleep(Duration::from_secs(180));
        return;
    }

    struct Host(Child, Option<(u32, PathBuf)>);
    impl Drop for Host {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
            // 模拟服务不归 ioswitch 管，由测试自己收尾
            if let Some((mock, dir)) = &self.1 {
                let _ = Command::new("taskkill")
                    .args(["/F", "/PID", &mock.to_string()])
                    .output();
                remove(dir);
            }
        }
    }
    let host = Command::new(std::env::current_exe().unwrap())
        .args([name, "--exact", "--include-ignored", "--nocapture"])
        .env(CHILD, "1")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut host = Host(host, None);
    let ready = BufReader::new(host.0.stdout.take().unwrap())
        .lines()
        .map_while(Result::ok)
        .find_map(|line| line.strip_prefix("READY ").map(str::to_owned))
        .expect("子进程没有激活档案");
    let mut parts = ready.splitn(8, ' ');
    let mut next = || parts.next().unwrap().parse::<u32>().unwrap();
    let [core, mock, shell, proxy, controller_port, control, relay_b] =
        [next(), next(), next(), next(), next(), next(), next()];
    host.1 = Some((mock, parts.next().unwrap().into()));
    let at = Endpoint {
        core_pid: core,
        proxy_port: proxy as u16,
        controller_port: controller_port as u16,
    };
    let control = |query: &str| -> Json {
        let url = format!("http://127.0.0.1:{control}/?{query}");
        serde_json::from_str(&curl(&["--noproxy", "*", &url]).1).expect("模拟服务没有响应")
    };
    let request = |host: &str| via(at, &format!("http://{host}/"));
    let routed = |host: &str, relay: &str| {
        let before = control("")["routes"].as_array().unwrap().len();
        request(host).0 == "200" && through_relay(&control(""), before, "socks", relay, host)
    };
    assert!(routed("before.sleep.test", "a"));

    let sleeping = [host.0.id(), core, shell];
    sleeping.iter().for_each(|pid| freeze(*pid, true));
    assert_eq!(request("asleep.test").0, "000", "进程没有真正冻结");
    // 睡眠期间旧连接失效，机场也换了中转
    control("socks=off");
    let body = control("");
    let socks = body["relay"].as_array().unwrap()[0].as_str().unwrap();
    let socks: u16 = socks.rsplit_once(':').unwrap().1.parse().unwrap();
    let updated = proxies(&[
        node("中转", "http", relay_b as u16),
        node("出口", "socks5", socks).replace('}', ", dialer-proxy: 中转}"),
    ]);
    let encoded: String = updated.bytes().map(|byte| format!("%{byte:02X}")).collect();
    control(&format!("airport={encoded}"));
    thread::sleep(minute + Duration::from_secs(5));
    sleeping.iter().rev().for_each(|pid| freeze(*pid, false));

    // 刚醒来网络还没恢复：请求报错但不直连，应用不停
    for index in 0..5 {
        let (code, body) = request(&format!("offline{index}.sleep.test"));
        assert!(!code.starts_with('2') && body.is_empty(), "断网时仍有响应");
        thread::sleep(Duration::from_secs(1));
    }
    assert!(alive(core) && alive(shell), "醒来后停掉了内核或终端");

    control("socks=on");
    assert!(
        wait(|| request("after.sleep.test").0 == "200"),
        "网络恢复后没有恢复"
    );
    // 睡眠期间到期的订阅在醒来后补上更新
    assert!(
        wait(|| routed("updated.sleep.test", "b")),
        "醒来后没有更新到期的订阅"
    );
    // 再经过几轮出口和管理接口检查，确认不是刚好还没发现问题
    thread::sleep(Duration::from_secs(6));
    assert!(sleeping.iter().all(|pid| alive(*pid)));
    assert!(routed("stable.sleep.test", "b"));
    let events = control("");
    for kind in ["direct", "dns"] {
        let list = events[kind].as_array().unwrap();
        let leaked = list
            .iter()
            .any(|x| x.as_str().unwrap().contains("sleep.test"));
        assert!(!leaked, "{kind} 收到了业务请求");
    }
}

/// 测延迟时 ioswitch 被强制结束，临时内核也不能留在后台
#[test]
fn proxies_latency_core_dies_with_ioswitch() {
    const CHILD: &str = "IOSWITCH_TEST_LATENCY";
    if std::env::var_os(CHILD).is_some() {
        // 由下面的父进程启动，扮演 ioswitch，测到一半等着被结束
        let mut world = World::new();
        // 内核接口的上限约 32 秒
        world.settings.latency_timeout = Duration::from_secs(30);
        let silent = TcpListener::bind("127.0.0.1:0").unwrap();
        silent.set_nonblocking(true).unwrap();
        let port = silent.local_addr().unwrap().port();
        let file = world.dir.join("nodes.yaml");
        fs::write(&file, proxies(&[node("没反应", "socks5", port)])).unwrap();
        let core = world.open();
        let id = import_file(&core, &file);
        core.test_proxy(&id).unwrap();
        // 等到真正开始测，此时内核已经长期运行
        let mut socket = None;
        assert!(wait(|| {
            socket = silent.accept().ok();
            socket.is_some()
        }));
        let pid = cores()[0];
        println!("\nREADY {pid} {} {}", world.mock.id(), world.dir.display());
        thread::sleep(Duration::from_secs(60));
        return;
    }
    let mut host = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "proxies_latency_core_dies_with_ioswitch",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let ready = BufReader::new(host.stdout.take().unwrap())
        .lines()
        .map_while(Result::ok)
        .find_map(|line| line.strip_prefix("READY ").map(str::to_owned))
        .expect("子进程没有开始测延迟");
    let mut parts = ready.splitn(3, ' ');
    let core: u32 = parts.next().unwrap().parse().unwrap();
    let mock = parts.next().unwrap();
    let dir = PathBuf::from(parts.next().unwrap());
    assert!(alive(core));

    host.kill().unwrap();
    host.wait().unwrap();
    let stopped = wait(|| !alive(core));
    // 模拟服务不归 ioswitch 管，由测试自己收尾
    let _ = Command::new("taskkill").args(["/F", "/PID", mock]).output();
    assert!(stopped, "ioswitch 被结束后临时内核仍在运行：{core}");
    remove(&dir);
}

/// 打开软件时只自动启动激活过的档案，启动不了时给出原因
#[test]
fn only_activated_profile_resumes_on_open() {
    let world = World::new();
    let file = |name: &str, node: &str| {
        let path = world.dir.join(name);
        let text = format!(
            "proxies:\n  - {{name: {node}, type: socks5, server: 127.0.0.1, port: {}}}\n",
            world.port("socks")
        );
        fs::write(&path, text).unwrap();
        path
    };
    let default = file("default.yaml", "甲");
    let chosen = file("chosen.yaml", "乙");
    let open = || {
        let dir = world.dir.clone();
        Core::open(
            dir.clone(),
            Some(default.clone()),
            Some(dir),
            world.settings.clone(),
        )
        .unwrap()
    };

    let core = open();
    assert!(!core.snapshot().resuming);
    let first = core.snapshot().proxies[0].id.clone();
    let second = import_file(&core, &chosen);
    let id = core.create_profile("工作", &second, "乙").unwrap();
    drop(core);

    // 新建后还没激活过，重新打开不启动，但记得导入过的代理
    let core = open();
    assert!(!core.snapshot().resuming);
    core.resume();
    assert_eq!(core.snapshot().manager.status, Status::Stopped);
    let names: Vec<_> = core
        .snapshot()
        .proxies
        .into_iter()
        .map(|it| it.name)
        .collect();
    assert_eq!(names, ["default", "chosen"]);
    core.activate(&id).unwrap();

    // 运行中来源文件变了，节点列表跟着变，不影响当前内核
    let running = core.snapshot().manager.endpoint;
    file("chosen.yaml", "丙");
    assert_eq!(proxy(&core, &second).nodes[0].name, "丙");
    assert_eq!(core.snapshot().manager.endpoint, running);
    core.stop().unwrap();
    drop(core);

    // 来源里已经没有这个节点，档案仍从自己的底稿启动
    let core = open();
    core.resume();
    assert_eq!(core.snapshot().manager.status, Status::Running);
    assert_eq!(core.snapshot().profiles[0].node, "乙");
    core.stop().unwrap();
    drop(core);

    // 底稿也没有了：显示失败原因，换一个节点就能恢复
    fs::remove_dir_all(world.settings.runtime_dir.join(&id)).unwrap();
    let core = open();
    core.resume();
    let failed = core.snapshot();
    assert_eq!(failed.manager.status, Status::Failed);
    assert!(failed.manager.error.unwrap().contains("乙"));
    assert!(!failed.resuming);
    core.set_line(&id, &first, "甲").unwrap();
    assert_eq!(core.snapshot().manager.status, Status::Running);
    core.stop().unwrap();
    assert_eq!(cores(), NONE);
}

/// 重新打开软件沿用原来的端口和密钥，被占用才更换。不同档案、不同节点互不共用
#[test]
fn reopening_keeps_ports_and_secret() {
    let world = World::new();
    let source = world.dir.join("nodes.yaml");
    let node = |name: &str| {
        format!(
            "  - {{name: {name}, type: socks5, server: 127.0.0.1, port: {}}}\n",
            world.port("socks")
        )
    };
    fs::write(&source, format!("proxies:\n{}{}", node("甲"), node("乙"))).unwrap();
    let open = || {
        Core::open(
            world.dir.clone(),
            Some(source.clone()),
            Some(world.dir.clone()),
            world.settings.clone(),
        )
        .unwrap()
    };
    let controller_of = |id: &str| -> Json {
        let file = world
            .settings
            .runtime_dir
            .join(id)
            .join("mihomo-controller.json");
        serde_json::from_slice(&fs::read(file).unwrap()).unwrap()
    };
    let at = |core: &Core| core.snapshot().manager.endpoint.unwrap();
    let ports = |at: Endpoint| (at.controller_port, at.proxy_port);

    let core = open();
    let proxy = core.snapshot().proxies[0].id.clone();
    let first = core.create_profile("一", &proxy, "甲").unwrap();
    core.activate(&first).unwrap();
    let old = at(&core);
    let saved = controller_of(&first);
    assert_eq!(saved["port"], old.controller_port);
    assert_eq!(saved["proxy_port"], old.proxy_port);
    assert_eq!(saved["secret"].as_str().unwrap(), world.secret());
    assert!(
        !serde_json::to_string(&core.snapshot())
            .unwrap()
            .contains(&world.secret()),
        "界面数据包含密钥"
    );
    core.stop().unwrap();
    drop(core);

    let core = open();
    core.resume();
    assert_eq!(ports(at(&core)), ports(old), "重新打开后端口变了");
    assert_ne!(at(&core).core_pid, old.core_pid);
    assert_eq!(controller_of(&first), saved);

    // 另一个档案用自己的端口和密钥，切回来仍是原来的
    let second = core.create_profile("二", &proxy, "甲").unwrap();
    core.activate(&second).unwrap();
    assert_ne!(at(&core).proxy_port, old.proxy_port);
    assert_ne!(controller_of(&second)["secret"], saved["secret"]);
    core.activate(&first).unwrap();
    assert_eq!(ports(at(&core)), ports(old));
    core.stop().unwrap();
    drop(core);

    // 端口被别的程序占用：换新端口和密钥，并记下来
    let taken = TcpListener::bind(("127.0.0.1", old.proxy_port)).unwrap();
    let core = open();
    core.resume();
    assert_eq!(core.snapshot().manager.status, Status::Running);
    assert_ne!(at(&core).proxy_port, old.proxy_port);
    assert_ne!(controller_of(&first)["secret"], saved["secret"]);
    drop(taken);

    // 换节点等于换线路，也重新生成
    let before = controller_of(&first);
    core.set_line(&first, &proxy, "乙").unwrap();
    assert_ne!(controller_of(&first)["secret"], before["secret"]);
    assert_ne!(controller_of(&first)["proxy_port"], before["proxy_port"]);

    core.delete_profile(&first).unwrap();
    assert!(!world.settings.runtime_dir.join(&first).exists());
    assert!(world.settings.runtime_dir.join(&second).exists());
    assert_eq!(cores(), NONE);
}

/// 第一次打开导入 Clash Verge 正在使用的配置，并跟随它的修改。已建档案不受切换影响
#[test]
fn default_source_follows_clash_verge() {
    let world = World::new();
    let clash = world.dir.join("clash");
    fs::create_dir_all(clash.join("profiles")).unwrap();
    let nodes = |name: &str, port: u16| {
        format!(
            "mixed-port: 7897\nproxies:\n  - {{name: {name}, type: socks5, server: 127.0.0.1, port: {port}}}\n"
        )
    };
    let select = |uid: &str| {
        let index = format!(
            "current: {uid}\nitems:\n  - {{uid: m, type: merge, name: null, file: m.yaml}}\n  - {{uid: a, type: local, name: 甲.yaml, file: a.yaml}}\n  - {{uid: b, type: local, name: 乙.yml, file: b.yaml}}\n"
        );
        fs::write(clash.join("profiles.yaml"), index).unwrap();
    };
    let open = |clash: Option<PathBuf>| {
        Core::open(world.dir.clone(), None, clash, world.settings.clone()).unwrap()
    };

    // 没装 Clash Verge，或没有启用订阅
    let empty = open(None).snapshot();
    assert!(empty.proxies.is_empty() && empty.importable.is_empty());
    select("null");
    let idle = open(Some(clash.clone())).snapshot();
    assert!(idle.proxies.is_empty());
    let names: Vec<_> = idle.importable.iter().map(|it| it.name.as_str()).collect();
    assert_eq!(names, ["甲", "乙"], "只列出能导入的，不带后缀");

    // 还没有合并后的配置时读原文件，有了就以合并后的为准
    let write = |file: &str, text: String| fs::write(clash.join(file), text).unwrap();
    write("profiles/a.yaml", nodes("原始", world.port("socks")));
    write("profiles/b.yaml", nodes("甲", 1));
    select("a");
    let core = open(Some(clash.clone()));
    let id = core.snapshot().proxies[0].id.clone();
    let first = proxy(&core, &id);
    assert_eq!((first.name.as_str(), first.kind), ("甲", "file"));
    assert_eq!(first.nodes[0].name, "原始");
    assert_eq!(core.snapshot().importable.len(), 1);
    write("clash-verge.yaml", nodes("甲", world.port("socks")));
    assert_eq!(proxy(&core, &id).nodes[0].name, "甲");
    let work = core.create_profile("工作", &id, "甲").unwrap();
    core.activate(&work).unwrap();
    let running = core.snapshot().manager.endpoint;

    // 在 Clash Verge 里切换配置，正在运行的内核不受影响，已读到的覆写也不会丢。
    // 新配置里有同名节点，也不能让旧档案换过去
    write("clash-verge.yaml", nodes("甲", 1));
    select("b");
    assert_eq!(proxy(&core, &id).nodes[0].name, "甲");
    assert_eq!(core.snapshot().manager.endpoint, running);
    core.stop().unwrap();
    core.activate(&work).unwrap();
    core.stop().unwrap();
    drop(core);

    // 写到一半的文件不会清空节点，Clash Verge 删掉后档案仍能启动
    write("clash-verge.yaml", nodes("甲", world.port("socks")));
    select("a");
    let core = open(Some(clash.clone()));
    write("clash-verge.yaml", "proxies: [".into());
    let half = proxy(&core, &id);
    assert!(half.error.is_none() && !half.nodes.is_empty());
    let broken = proxy(&core, &id);
    assert!(broken.error.is_some() && !broken.nodes.is_empty());
    fs::remove_dir_all(&clash).unwrap();
    core.resume();
    assert_eq!(core.snapshot().manager.status, Status::Running);

    // 路径填错时什么都不导入
    assert!(core.import_proxies(&[], "D:/没有这个文件.yaml").is_err());
    assert_eq!(core.snapshot().proxies.len(), 1);

    // 删掉自动导入的代理后，重新打开不再加回
    core.delete_profile(&work).unwrap();
    core.delete_proxy(&id).unwrap();
    drop(core);
    fs::create_dir_all(clash.join("profiles")).unwrap();
    write("profiles/a.yaml", nodes("原始", world.port("socks")));
    select("a");
    let core = open(Some(clash.clone()));
    assert!(core.snapshot().proxies.is_empty());
    assert_eq!(core.snapshot().importable.len(), 2);
    assert_eq!(cores(), NONE);
}

/// 档案和节点相互独立：换节点会停掉应用并重建内核，档案本身不变
#[test]
fn profile_keeps_identity_when_node_changes() {
    let world = World::new();
    let source = world.dir.join("nodes.yaml");
    fs::write(
        &source,
        format!(
            "proxies:\n  - {{name: 甲, type: socks5, server: 127.0.0.1, port: {}}}\n  - {{name: 乙, type: http, server: 127.0.0.1, port: {}}}\n  - {{name: 坏, type: http, server: 127.0.0.1, port: 1}}\n",
            world.port("socks"),
            world.port("http")
        ),
    )
    .unwrap();
    let open = || {
        Core::open(
            world.dir.clone(),
            Some(source.clone()),
            Some(world.dir.clone()),
            world.settings.clone(),
        )
        .unwrap()
    };
    let core = open();
    let first = core.snapshot();
    assert!(first.profiles.is_empty());
    let proxy = first.proxies[0].id.clone();
    assert!(core.create_profile("工作", "没有", "甲").is_err());
    assert!(core.create_profile("工作", &proxy, "不存在").is_err());
    assert!(core.create_profile("  ", &proxy, "甲").is_err());
    let work = core.create_profile(" 工作 ", &proxy, "甲").unwrap();
    assert!(
        core.create_profile("工作", &proxy, "乙").is_err(),
        "档案名不能重复"
    );
    let spare = core.create_profile("备用", &proxy, "甲").unwrap();
    let find = |id: &str| {
        let profiles = core.snapshot().profiles;
        profiles.into_iter().find(|p| p.id == id).unwrap()
    };
    assert_eq!(find(&work).name, "工作");

    // 没有运行时换节点只保存
    core.set_line(&spare, &proxy, "乙").unwrap();
    core.set_line(&spare, &proxy, "甲").unwrap();
    assert_eq!(core.snapshot().manager.status, Status::Stopped);

    core.activate(&work).unwrap();
    let first = core.snapshot();
    assert_eq!(first.current.as_deref(), Some(work.as_str()));
    assert_eq!(first.manager.profile.as_deref(), Some("工作"));
    let old = first.manager.endpoint.unwrap();

    // 界面上的终端能启动。Claude 桌面应用本期不提供
    let shell = core.launch("cmd").unwrap();
    assert_eq!(core.running_apps(), ["Cmd"]);
    assert!(alive(old.core_pid) && alive(shell));
    assert!(core.launch("claude").unwrap_err().contains("下期"));

    // 新节点解析失败时，正在运行的环境和已选节点都不变
    assert!(core.set_line(&work, &proxy, "不存在").is_err());
    assert_eq!(core.snapshot().manager.endpoint, Some(old));
    assert_eq!(find(&work).node, "甲");

    core.set_line(&work, &proxy, "乙").unwrap();
    let next = core.snapshot();
    assert_eq!(next.current.as_deref(), Some(work.as_str()));
    assert_eq!(next.manager.profile.as_deref(), Some("工作"));
    assert_eq!(find(&work).node, "乙");
    assert_eq!(find(&spare).node, "甲", "换节点影响了其他档案");
    assert!(!alive(old.core_pid) && next.manager.endpoint.unwrap() != old);
    assert!(!alive(shell) && core.running_apps().is_empty());
    let ports = [old.controller_port, old.proxy_port].map(|p| format!("127.0.0.1:{p}"));
    assert!(
        listeners().iter().all(|(addr, _)| !ports.contains(addr)),
        "换节点后旧端口仍在监听"
    );
    assert!(world.saw("http", "exit.test:443"));

    // 换到不可用节点后不退回旧节点，再换回可用节点即可恢复
    assert!(core.set_line(&work, &proxy, "坏").is_err());
    assert_eq!(core.snapshot().manager.status, Status::Failed);
    assert_eq!(find(&work).node, "坏");
    core.set_line(&work, &proxy, "甲").unwrap();
    assert_eq!(core.snapshot().manager.status, Status::Running);

    core.rename_profile(&work, "主力").unwrap();
    assert!(core.rename_profile(&work, "备用").is_err());
    core.delete_profile(&spare).unwrap();
    assert_eq!(core.snapshot().manager.status, Status::Running);

    // 重新打开后档案仍在，停止状态下仍记得上次用的档案
    core.stop().unwrap();
    drop(core);
    let core = open();
    let saved = core.snapshot();
    assert_eq!(saved.profiles.len(), 1);
    assert_eq!(
        (
            saved.profiles[0].name.as_str(),
            saved.profiles[0].node.as_str()
        ),
        ("主力", "甲")
    );
    assert_eq!(saved.current.as_deref(), Some(work.as_str()));
    // 激活过的档案重新打开后自动启动
    assert!(saved.resuming && saved.profiles[0].activated);
    core.resume();
    let resumed = core.snapshot();
    assert!(!resumed.resuming);
    assert_eq!(resumed.manager.status, Status::Running);
    core.delete_profile(&work).unwrap();
    assert_eq!(core.snapshot().manager.status, Status::Stopped);
    assert!(core.snapshot().profiles.is_empty() && core.snapshot().current.is_none());
    assert_eq!(cores(), NONE);
}

/// 订阅故意晚 1.5 秒返回时的启动时限，与正式版一致。CI 繁忙时加载要 5 秒多
const SLOW_TIMEOUT: Duration = Duration::from_secs(10);

#[test]
fn subscription_bootstraps_fixed_relay_without_source_cache() {
    let mut world = World::new();
    world.settings.timeout = SLOW_TIMEOUT;
    let manager = Manager::new(world.settings.clone());
    world.control("subscription=slow");
    let profile = subscription_profile(&world, "HTTP", 86400, false);
    assert!(
        world.control("")["subscription"]
            .as_array()
            .unwrap()
            .is_empty(),
        "导入列表时不应发起下载"
    );
    let at = activate(&manager, &profile, &[]);
    assert!(world.saw("subscription", "slow"));
    let state = manager.state();
    assert!(
        state
            .checks
            .iter()
            .any(|x| x.name == "订阅更新" && x.value == "每 24 小时，仅订阅下载直连")
    );
    assert!(
        !serde_json::to_string(&state)
            .unwrap()
            .contains("private-test-path")
    );
    assert_subscription_route(&world, at, "http", "b", "bootstrap.biz.test");
    assert!(!world.dir.join("original.yaml").exists());
}

#[test]
fn subscription_cannot_start_apps_before_first_valid_node() {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    let profile = subscription_profile(&world, "SOCKS", 86400, false);
    for state in ["missing", "direct", "reset"] {
        world.control(&format!("subscription={state}"));
        assert!(manager.activate(&profile, &[world.app("blocked")]).is_err());
        assert_eq!(manager.state().status, Status::Failed);
        assert!(world.saw("subscription", state));
        assert!(!world.saw("socks", "exit.test"));
        assert!(!world.dir.join("blocked.json").exists());
        assert!(!world.controller_saved());
        assert!(!manager.log_since(0).contains("private-test-path"));
    }
}

/// 来源缓存超过更新周期的档案，缓存里的中转是 relay_a
fn expired_profile(world: &World) -> Profile {
    let mut profile = subscription_profile(world, "SOCKS", 86400, true);
    fs::File::options()
        .write(true)
        .open(world.dir.join("original.yaml"))
        .unwrap()
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(86410))
        .unwrap();
    let config = ClashConfig::load(&world.dir.join("source.yaml"), world.dir.clone()).unwrap();
    profile.chain = config.chain("SOCKS").unwrap();
    profile
}

#[test]
fn subscription_expired_cache_prefers_refresh_then_falls_back() {
    // 来源缓存已过期。下载慢时等新节点，下载失败才沿用旧节点。
    for (state, relay) in [("slow", "b"), ("down", "a"), ("reset", "a")] {
        let mut world = World::new();
        if state == "slow" {
            world.settings.timeout = SLOW_TIMEOUT;
        }
        let manager = Manager::new(world.settings.clone());
        let profile = expired_profile(&world);
        world.control(&format!("subscription={state}"));
        let at = activate(&manager, &profile, &[]);
        assert!(world.saw("subscription", state));
        // 连同激活时的出口核对，没有请求用过另一个中转
        assert_subscription_route(&world, at, "socks", relay, "expired.biz.test");
        let relays = world.control("")["relay"].clone();
        assert!(
            relays
                .as_array()
                .unwrap()
                .iter()
                .all(|hop| hop.as_str().unwrap().starts_with(relay)),
            "{state}：{relays}"
        );
        let stale = manager
            .state()
            .checks
            .iter()
            .any(|x| x.name == "订阅更新" && x.value.contains("旧缓存"));
        assert_eq!(stale, relay == "a", "{state} 的界面提示不符");
    }
}

#[test]
fn subscription_expired_cache_still_rejects_invalid_lines() {
    let mut world = World::new();
    // 时限太短的话，刷新没赶上会沿用旧缓存，档案照样激活
    world.settings.timeout = SLOW_TIMEOUT;
    let manager = Manager::new(world.settings.clone());
    let profile = expired_profile(&world);
    // 刷新成功但固定中转已消失或变成直连，或者下载失败且旧中转也不可用
    for query in [
        "subscription=missing",
        "subscription=direct",
        "subscription=reset&fail_relay=a",
    ] {
        world.control(query);
        assert!(
            manager.activate(&profile, &[world.app("blocked")]).is_err(),
            "{query}"
        );
        assert_eq!(manager.state().status, Status::Failed);
        assert!(!world.saw("socks", "exit.test") && !world.saw("direct", "exit.test"));
        assert!(!world.dir.join("blocked.json").exists());
        assert!(!world.controller_saved());
    }
}

#[test]
fn subscription_can_supply_the_exit_itself_and_refresh_expired_cache() {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    let mut profile = subscription_profile(&world, "中转 04", 86400, true);
    let cache = world.dir.join("original.yaml");
    fs::File::options()
        .write(true)
        .open(&cache)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(86410))
        .unwrap();
    let config = ClashConfig::load(&world.dir.join("source.yaml"), world.dir.clone()).unwrap();
    profile.chain = config.chain("中转 04").unwrap();
    world.control("subscription=edge");
    let at = activate(&manager, &profile, &[]);
    assert!(world.saw("subscription", "edge"));
    assert_eq!(via(at, "http://edge.biz.test/").1, "via-upstream");
    assert!(world.saw("http", "edge.biz.test:80"));
    assert!(!world.saw("dns", "edge.biz.test"));
    // 直接选中订阅成员时，实际日志的线路含带空格的组成员名称。
    let log = manager.log_since(0);
    let local_port = log
        .lines()
        .find_map(|line| {
            let (_, tail) = line.split_once("[TCP] 127.0.0.1:")?;
            tail.split_once(" --> exit.test:443 ")?.0.parse().ok()
        })
        .expect("缺少本次出口请求的日志");
    let rows = [ioswitch_desktop_lib::network::Connection {
        pid: std::process::id(),
        local_port,
        peer: (Ipv4Addr::LOCALHOST, at.proxy_port).into(),
    }];
    assert!(observe::profile_request(&log, "exit.test", &rows).is_some());
    assert!(
        world.running_config()["proxies"]
            .as_sequence()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn subscription_direct_is_scoped_to_the_downloader_and_survives_source_switch() {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    let mut profile = subscription_profile(&world, "SOCKS", 1, true);
    let file = world.dir.join("source.yaml");
    let source = fs::read_to_string(&file).unwrap().replacen(
        "http://127.0.0.1:",
        "http://subscription.test:",
        1,
    );
    let port = world.port("subscription");
    let target = format!("subscription.test:{port}");
    for (direct, blocked) in [(true, "site"), (false, "direct")] {
        let mut data = format!("mixed-port: {}\n{source}", world.port(blocked));
        if !direct {
            data = data.replacen("    proxy: DIRECT\n", "", 1);
        }
        fs::write(&file, data).unwrap();
        let config = ClashConfig::load(&file, world.dir.clone()).unwrap();
        manager.update_known_proxies(config.ports());
        profile.chain = config.chain("SOCKS").unwrap();
        let before = world.control("")["socks"].as_array().unwrap().len();
        // 日志跨多次启动追加，只看这一次的
        let start = manager.log_offset();
        let at = activate(&manager, &profile, &[]);
        let download = if direct {
            "仅订阅下载直连"
        } else {
            "经档案代理下载"
        };
        assert!(
            manager
                .state()
                .checks
                .iter()
                .any(|x| x.name == "订阅更新" && x.value.ends_with(download))
        );
        wait_for_subscription(&world, "a");
        let events = world.control("");
        let isp = &events["socks"].as_array().unwrap()[before..];
        assert_eq!(isp.iter().any(|x| x == &target), !direct, "下载线路不符");
        let log = manager.log_since(start);
        let route = if direct {
            "using DIRECT"
        } else {
            "using profile-proxy"
        };
        assert!(
            log.lines()
                .any(|line| line.contains(&target) && line.contains(route))
        );
        let offset = manager.log_offset();
        assert_eq!(via(at, &format!("http://{target}/business")).1, "business");
        assert!(
            manager
                .log_since(offset)
                .lines()
                .any(|line| line.contains(&target)
                    && line.contains("match Match using profile-proxy"))
        );
        assert!(!world.saw("subscription", "unexpected"));
        assert!(reject_ports(&world.running_config()).contains(&world.port(blocked)));
        let address = format!("127.0.0.1:{}", world.port(blocked));
        world.rejected(at, &format!("http://{address}/"), &address);
    }
}

/// 用 netstat 独立核对 UDP 绑定，返回 (本地地址, PID)
fn udp_bindings() -> Vec<(String, u32)> {
    let output = Command::new("netstat")
        .args(["-ano", "-p", "UDP"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let cells: Vec<_> = line.split_whitespace().collect();
            (cells.len() == 4 && cells[0] == "UDP")
                .then(|| (cells[1].into(), cells[3].parse().unwrap()))
        })
        .collect()
}

fn event_names(events: &Json, kind: &str) -> Vec<String> {
    events[kind]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap().to_owned())
        .collect()
}

/// 模拟服务的事件只追加：返回 after 相比 before 新增的条目
fn added(before: &Json, after: &Json, kind: &str) -> Vec<String> {
    let before = before[kind].as_array().unwrap().len();
    event_names(after, kind).split_off(before)
}

// ---- 配置与启动 ----

#[test]
fn generated_config_is_complete() {
    let world = World::new();
    let settings = Settings::new(core(), world.dir.join("run"), None);
    let text = render(
        &settings,
        &world.profile("A"),
        17991,
        17990,
        &"ab".repeat(32),
    )
    .unwrap();

    let file = world.dir.join("check.yaml");
    fs::write(&file, &text).unwrap();
    let check = Command::new(core())
        .arg("-t")
        .arg("-d")
        .arg(&world.dir)
        .arg("-f")
        .arg(&file)
        .output()
        .unwrap();
    assert!(
        check.status.success(),
        "{}",
        String::from_utf8_lossy(&check.stdout)
    );

    let config: Yaml = serde_yaml_ng::from_str(&text).unwrap();
    let entry = config["listeners"].as_sequence().unwrap();
    assert_eq!(entry.len(), 2);
    for (entry, listen, rule) in [
        (&entry[0], "127.0.0.1", "ioswitch-profile"),
        (&entry[1], "127.0.0.2", "ioswitch-web"),
    ] {
        assert_eq!(entry["type"], "mixed");
        assert_eq!(entry["listen"], listen);
        assert_eq!(entry["port"], 17990);
        assert_eq!(entry["udp"], false);
        assert!(entry["users"].as_sequence().unwrap().is_empty());
        assert_eq!(entry["rule"], rule);
    }
    assert_eq!(config["external-controller"], "127.0.0.1:17991");
    assert_eq!(
        config["log-level"].as_str(),
        Some(settings.log_level.as_str())
    );
    assert_eq!(config["log-level"], "info");
    let rules = sub_rules(&config);
    assert_eq!(rules.last().unwrap(), "MATCH,profile-proxy");
    assert!(!rules.contains(&"MATCH,REJECT".into()));
    // 放行开关在本机放行之后、局域网和档案出口之前
    let gate = rules
        .iter()
        .position(|rule| rule.contains("(RULE-SET,ioswitch-gate)"))
        .unwrap();
    assert!(rules[gate].ends_with(",REJECT"));
    assert_eq!(rules[gate - 1], "IP-CIDR,127.0.0.0/8,DIRECT,no-resolve");
    assert!(
        !rules[..gate]
            .iter()
            .any(|rule| rule.contains("profile-proxy"))
    );
    for rule in &rules {
        if rule.contains("IP-CIDR") || rule.contains("IP-CIDR6") {
            assert!(
                rule.contains("no-resolve"),
                "IP 规则缺少 no-resolve：{rule}"
            );
        }
    }
    assert_eq!(
        config["rules"],
        serde_yaml_ng::from_str::<Yaml>("['MATCH,REJECT']").unwrap()
    );
    for node in config["proxies"].as_sequence().unwrap() {
        assert_eq!(node["ip-version"], "ipv4");
        assert_ne!(node["type"], "reject");
    }
    for key in [
        "default-nameserver",
        "proxy-server-nameserver",
        "direct-nameserver",
    ] {
        assert_eq!(config["dns"][key].as_sequence().unwrap(), &["system"]);
    }
    assert_eq!(
        config["dns"]["nameserver"].as_sequence().unwrap(),
        &[
            "https://1.1.1.1/dns-query#profile-proxy",
            "https://8.8.8.8/dns-query#profile-proxy",
        ]
    );
    assert_eq!(config["dns"]["enable"], true);
    assert_eq!(config["dns"]["ipv6"], false);
    assert_eq!(config["dns"]["listen"], "127.0.0.1:0");
    assert!(config["dns"].get("fallback").is_none());
    assert!(
        config.get("proxy-groups").is_none(),
        "不应生成策略组或 fallback"
    );
    assert!(!text.contains("example.invalid"));
    for key in ["port", "socks-port", "mixed-port"] {
        assert!(config.get(key).is_none(), "不应开启 {key}");
    }

    // 日志级别来自 Settings，非法值必须在启动前拒绝
    let mut custom = settings.clone();
    custom.log_level = "warning".into();
    let text = render(&custom, &world.profile("A"), 17991, 17990, &"ab".repeat(32)).unwrap();
    let custom: Yaml = serde_yaml_ng::from_str(&text).unwrap();
    assert_eq!(custom["log-level"], "warning");
    let mut invalid = settings.clone();
    invalid.log_level = "verbose".into();
    let error = render(
        &invalid,
        &world.profile("A"),
        17991,
        17990,
        &"ab".repeat(32),
    )
    .unwrap_err();
    assert!(matches!(error, Error::Config(_)), "{error}");
}

#[test]
fn missing_secret_aborts_start() {
    let world = World::new();
    let free = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    // 密钥为空、长度不对、非十六进制，以及控制地址或代理端口为空/相同，都必须在启动前中止
    let cases: [SecretCase; 7] = [
        (String::new, None),
        (|| "ab".into(), None),
        (|| "zz".repeat(32), None),
        (|| "ab".repeat(32), Some((0, 0))),
        (|| "ab".repeat(32), Some((0, free))),
        (|| "ab".repeat(32), Some((free, 0))),
        (|| "ab".repeat(32), Some((free, free))),
    ];
    for (make_secret, ports) in cases {
        let mut settings = world.settings.clone();
        settings.make_secret = make_secret;
        settings.preferred_ports = ports;
        let error = Manager::new(settings)
            .activate(&world.profile("A"), &[world.app("app")])
            .unwrap_err();
        assert!(matches!(error, Error::Config(_)), "{error}");
        assert_eq!(cores(), NONE, "{error} 时内核没有停止");
        assert!(!world.dir.join("app.json").exists(), "配置无效时启动了应用");
        assert!(!world.controller_saved(), "配置无效时保存了控制信息");
        assert!(
            world.control("")["socks"].as_array().unwrap().is_empty(),
            "配置无效时访问了上游"
        );
    }
}

#[test]
fn controller_requires_secret() {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    let port = activate(&manager, &world.profile("A"), &[]).controller_port;
    assert_eq!(controller(port, "/version", None).0, "401");
    assert_eq!(controller(port, "/version", Some("wrong")).0, "401");
    let (code, version) = controller(port, "/version", Some(&world.secret()));
    assert_eq!(code, "200");
    // 规则、日志格式和订阅行为都按这个版本核对过，换内核要重新验收
    assert_eq!(version["version"], "v1.19.36");
}

#[test]
fn running_config_matches_profile() {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    let profile = world.profile("A");
    let port = activate(&manager, &profile, &[]).controller_port;
    let config = controller(port, "/configs", Some(&world.secret())).1;
    assert_eq!(config["mode"], "rule");
    assert_eq!(config["ipv6"], false);
    assert_eq!(config["allow-lan"], false);
    assert_eq!(config["tun"]["enable"], false);
    assert_eq!(config["mixed-port"], 0, "不应开启顶层代理入口");
    let node = controller(port, "/proxies/profile-proxy", Some(&world.secret())).1;
    assert_eq!(node["type"], "Socks5");
    assert_eq!(node["name"], "profile-proxy");
    let configured = profile.chain[0].node["type"].as_str().unwrap();
    assert_eq!(configured, "socks5");
    assert!(
        node["type"]
            .as_str()
            .unwrap()
            .eq_ignore_ascii_case(configured),
        "节点类型与档案不一致：{} 对 {configured}",
        node["type"]
    );
}

/// HTTP 节点能通过类型核对，并真的经模拟 HTTP 上游转发
#[test]
fn http_node_type_matches_running_profile() {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    let profile = node_profile("A", "http", world.port("http"));
    let at = activate(&manager, &profile, &[]);
    let node = controller(
        at.controller_port,
        "/proxies/profile-proxy",
        Some(&world.secret()),
    )
    .1;
    assert!(
        node["type"]
            .as_str()
            .is_some_and(|kind| kind.eq_ignore_ascii_case("http")),
        "运行节点类型不符：{}",
        node["type"]
    );
    assert_eq!(node["name"], "profile-proxy");
    assert_eq!(via(at, "http://plain.biz.test/").1, "via-upstream");
    assert!(
        world.saw("http", "plain.biz.test:80"),
        "HTTP 上游没有收到完整域名"
    );
    assert!(!world.saw("dns", "plain.biz.test") && !world.saw("doh", "plain.biz.test"));
}

/// 节点类型核对：direct/reject 能被内核加载，但绝不能作为档案代理；未知或缺失类型在 `-t` 就失败
#[test]
fn unsupported_node_types_block_activation() {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    let socks = world.port("socks");
    let cases = [
        ("direct", node_profile("A", "direct", socks), true),
        ("reject", node_profile("A", "reject", socks), true),
        ("mystery", node_profile("A", "mystery", socks), false),
    ];
    for (kind, profile, reached_core) in cases {
        let error = manager.activate(&profile, &[world.app("app")]).unwrap_err();
        if reached_core {
            assert!(
                matches!(&error, Error::Core(message) if message.contains("类型")),
                "{kind}：{error}"
            );
        } else {
            assert!(matches!(&error, Error::Config(_)), "{kind}：{error}");
        }
        let state = manager.state();
        assert_eq!(state.status, Status::Failed, "{kind}");
        assert!(state.error.is_some() && state.endpoint.is_none(), "{kind}");
        assert_eq!(cores(), NONE, "{kind} 时内核没有清理");
        assert!(!world.dir.join("app.json").exists(), "{kind} 时启动了应用");
        assert!(!world.controller_saved(), "{kind} 时保存了控制信息");
    }
    // 档案只用 IPv4，IPv6 地址的节点要说明原因
    let mut v6 = node_profile("A", "socks5", socks);
    v6.chain[0].node["server"] = "2001:db8::1".into();
    let error = manager.activate(&v6, &[]).unwrap_err().to_string();
    assert!(error.contains("IPv6"), "{error}");

    // 缺少类型的节点同样不能通过
    let mut missing = node_profile("A", "direct", socks);
    missing.chain[0]
        .node
        .as_mapping_mut()
        .unwrap()
        .remove("type");
    let error = manager.activate(&missing, &[world.app("app")]).unwrap_err();
    assert!(matches!(error, Error::Config(_)), "{error}");
    assert_eq!(cores(), NONE);

    // 对照：同一环境里 socks5 档案能正常激活并启动应用
    let at = activate(&manager, &world.profile("A"), &[world.app("app")]);
    let node = controller(
        at.controller_port,
        "/proxies/profile-proxy",
        Some(&world.secret()),
    )
    .1;
    assert_eq!(node["type"], "Socks5");
    world.app_dumps("app");
    manager.stop().unwrap();
}

#[test]
fn listeners_belong_to_core() {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    let at = activate(&manager, &world.profile("A"), &[]);
    let mut owned: Vec<_> = listeners()
        .into_iter()
        .filter(|(_, pid)| *pid == at.core_pid)
        .map(|x| x.0)
        .collect();
    let mut expected = [
        format!("127.0.0.1:{}", at.proxy_port),
        format!("127.0.0.1:{}", at.controller_port),
        // 网页版的入口
        format!("127.0.0.2:{}", at.proxy_port),
    ];
    owned.sort();
    expected.sort();
    assert_eq!(owned, expected);

    // Listener 明确关闭 UDP，内核也不能另开 UDP 绑定绕过它
    let udp: Vec<_> = udp_bindings()
        .into_iter()
        .filter(|(_, pid)| *pid == at.core_pid)
        .collect();
    assert!(udp.is_empty(), "内核绑定了 UDP：{udp:?}");
    // 进程树按父 PID 查找。Windows 上的父进程退出后 PID 会被复用，
    // 它留下的旧子进程仍带着这个父 PID，只看内核自己，避免把无关进程算进来。
    let observed: Vec<_> = ioswitch_desktop_lib::network::udp_endpoints(vec![at.core_pid])
        .unwrap()
        .into_iter()
        .filter(|endpoint| endpoint.pid == at.core_pid)
        .collect();
    assert!(observed.is_empty(), "内核有 UDP 端点：{observed:?}");
}

#[test]
fn port_conflict_uses_new_ports() {
    for taken in ["controller", "proxy"] {
        let mut world = World::new();
        let occupant = TcpListener::bind("127.0.0.1:0").unwrap();
        let busy = occupant.local_addr().unwrap().port();
        let free = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        world.settings.preferred_ports = Some(if taken == "controller" {
            (busy, free)
        } else {
            (free, busy)
        });
        static SECRETS: AtomicUsize = AtomicUsize::new(0);
        SECRETS.store(0, Ordering::SeqCst);
        world.settings.make_secret =
            || format!("{:064x}", SECRETS.fetch_add(1, Ordering::SeqCst) + 1);

        let received = Arc::new(AtomicUsize::new(0));
        let counter = received.clone();
        let server = occupant.try_clone().unwrap();
        thread::spawn(move || {
            for stream in server.incoming().flatten() {
                let counter = counter.clone();
                thread::spawn(move || {
                    let mut stream = stream;
                    let mut buffer = [0; 1024];
                    while let Ok(size @ 1..) = stream.read(&mut buffer) {
                        counter.fetch_add(size, Ordering::SeqCst);
                    }
                });
            }
        });

        let manager = Manager::new(world.settings.clone());
        let at = activate(&manager, &world.profile("A"), &[]);
        assert!(
            at.controller_port != busy && at.proxy_port != busy,
            "{taken} 没有换端口"
        );
        assert!(
            SECRETS.load(Ordering::SeqCst) >= 2,
            "{taken} 冲突后没有更换密钥"
        );
        assert_eq!(
            received.load(Ordering::SeqCst),
            0,
            "{taken} 的占用者收到了数据"
        );

        // 对照：占用者仍在工作，计数有效
        TcpStream::connect(("127.0.0.1", busy))
            .unwrap()
            .write_all(b"x")
            .unwrap();
        assert!(wait(|| received.load(Ordering::SeqCst) == 1));
    }
}

#[test]
fn exit_mismatch_blocks_launch() {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    for (mode, reason) in [
        ("198.51.100.7", "198.51.100.7"),
        ("2001:db8::1", "IPv4"),
        ("none", ""),
    ] {
        world.control(&format!("exit={mode}"));
        let error = manager
            .activate(&world.profile("A"), &[world.app("app")])
            .unwrap_err();
        assert!(
            matches!(&error, Error::Exit(m) if !m.is_empty() && m.contains(reason)),
            "{mode}：{error}"
        );
        assert_eq!(manager.state().status, Status::Failed);
        assert!(manager.state().error.is_some());
        assert_eq!(cores(), NONE, "{mode} 时内核没有停止");
        assert!(!world.dir.join("app.json").exists(), "{mode} 时启动了应用");
        assert!(!world.controller_saved());
    }
    // 对照：出口正确时同一应用可以启动
    world.control(&format!("exit={EXIT}"));
    activate(&manager, &world.profile("A"), &[world.app("app")]);
    world.app_dumps("app");
}

/// 正式使用时访问了什么都不写盘，连不上时只写类别和次数。验收附着到桌面时从管理接口看线路
#[test]
fn logs_never_name_the_sites_visited() {
    let mut world = World::new();
    world.settings.core_output = None;
    let manager = Manager::new(world.settings.clone());
    let at = activate(&manager, &world.profile("A"), &[]);
    let routes = world.dir.join("routes.txt");
    observe::follow(at, &world.secret(), &routes).unwrap();
    assert_eq!(via(at, "http://private-ok.biz.test/").1, "via-upstream");
    world.control("socks=off");
    for _ in 0..5 {
        let _ = via(at, "http://private-down.biz.test/");
    }
    let seen = || fs::read_to_string(&routes).unwrap();
    assert!(
        wait(
            || seen().contains("private-ok.biz.test:80 match Match using profile-proxy")
                && seen().contains("private-down.biz.test:80")
        ),
        "{}",
        seen()
    );
    assert!(wait(|| !world.logged("connection_failed").is_empty()));
    manager.stop().unwrap();
    assert!(world.settings.log.close(Duration::from_secs(20)));
    let failed = world.logged("connection_failed");
    assert!(
        failed
            .iter()
            .all(|line| line["details"]["route"] == "profile"),
        "{failed:?}"
    );
    let times = failed
        .iter()
        .map(|line| line["observed_count"].as_u64().unwrap_or(1));
    assert!(times.sum::<u64>() >= 5, "{failed:?}");
    assert!(failed.len() < 5, "没有合并：{failed:?}");
    let all = world.log_files().concat();
    assert!(!all.contains("private-") && !all.contains("biz.test"));
    assert!(!world.dir.join("core.log").exists());
}

/// 首次出口探测失败但重试成功：激活成功，首次失败与重试结果都保留在诊断日志里
#[test]
fn exit_probe_first_failure_is_logged() {
    let world = World::new();
    world.control("exit_failures=1");
    let manager = Manager::new(world.settings.clone());
    let at = activate(&manager, &world.profile("A"), &[world.app("app")]);
    assert_eq!(manager.state().status, Status::Running);
    assert_eq!(manager.state().exit_ip, Some(EXIT.parse().unwrap()));
    assert_eq!(
        manager.state().endpoint.map(|endpoint| endpoint.core_pid),
        Some(at.core_pid)
    );
    let events = world.control("");
    assert_eq!(
        events["exit_failures"], 1,
        "模拟服务没有记录到首次失败：{events}"
    );
    let exit_hits = event_names(&events, "socks")
        .iter()
        .filter(|target| target.as_str() == "exit.test:443")
        .count();
    assert!(exit_hits >= 2, "首次失败后没有真正重试：{events}");
    let failed = world.logged("exit_check_attempt_failed");
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert_eq!(failed[0]["details"]["stage"], "activation");
    assert_eq!(failed[0]["details"]["attempt"], 1);
    let recovered = world.logged("exit_check_recovered");
    assert_eq!(recovered.len(), 1, "{recovered:?}");
    // 同一次激活的几步能连起来
    let begun = &world.logged("profile_activation_started")[0];
    let done = &world.logged("profile_activated")[0];
    assert!(begun["operation_id"].is_string());
    for step in [done, &failed[0], &recovered[0]] {
        assert_eq!(begun["operation_id"], step["operation_id"], "{step}");
    }
    // 激活完接着打开的应用也算这一次的
    let opened = &world.logged("app_opened")[0];
    assert_eq!(begun["operation_id"], opened["operation_id"]);
    assert_eq!(opened["profile_id"], "A");
    assert!(!world.log_files().concat().contains(&world.secret()));
    world.app_dumps("app");
}

/// 两次出口探测都失败：错误消息和诊断日志都保留首次与重试原因，且不启动应用
#[test]
fn exit_probe_double_failure_reports_both_attempts() {
    let world = World::new();
    world.control("exit_failures=2");
    let manager = Manager::new(world.settings.clone());
    let error = manager
        .activate(&world.profile("A"), &[world.app("app")])
        .unwrap_err();
    let message = error.to_string();
    assert!(matches!(error, Error::Exit(_)), "{error}");
    assert!(
        message.contains("无法通过档案线路访问检测服务")
            && message.contains("首次尝试")
            && message.contains("重试"),
        "{message}"
    );
    assert_eq!(
        world.control("")["exit_failures"],
        2,
        "两次尝试没有都到达模拟服务"
    );
    let attempts: Vec<_> = world
        .logged("exit_check_attempt_failed")
        .iter()
        .map(|line| line["details"]["attempt"].as_u64())
        .collect();
    assert_eq!(attempts, [Some(1), Some(2)]);
    // 停在哪一步、之前走过哪几步都在，用故障编号连起来
    let failed = &world.logged("profile_activation_failed")[0];
    assert_eq!(failed["details"]["stage"], "exit_check");
    assert_eq!(failed["error_code"], "exit_check_failed");
    let stages = world.logged("profile_activation_stage");
    assert!(
        stages
            .iter()
            .any(|line| line["details"]["stage"] == "core_verify"
                && line["incident_id"] == failed["incident_id"]),
        "{stages:?}"
    );
    let state = manager.state();
    assert_eq!(state.status, Status::Failed);
    assert!(
        state
            .error
            .as_deref()
            .is_some_and(|error| error.contains("首次尝试") && error.contains("重试")),
        "{:?}",
        state.error
    );
    assert_eq!(cores(), NONE, "失败后内核没有停止");
    assert!(
        !world.dir.join("app.json").exists(),
        "出口核对失败时启动了应用"
    );
    assert!(!world.controller_saved());

    // 对照：失败次数用尽后，同一模拟服务能正常完成出口探测并启动应用
    activate(&manager, &world.profile("A"), &[world.app("app")]);
    world.app_dumps("app");
}

#[test]
fn app_env_points_to_listener() {
    // 启动应用前放入冲突变量，确认它们不会传下去
    let conflicts = [
        ("ALL_PROXY", "socks5://127.0.0.1:9"),
        ("FTP_PROXY", "http://127.0.0.1:9"),
        ("NO_PROXY", "*"),
        ("npm_config_proxy", "http://127.0.0.1:9"),
        ("npm_config_https_proxy", "http://127.0.0.1:9"),
        ("npm_config_noproxy", "*"),
        ("PIP_PROXY", "http://127.0.0.1:9"),
        ("NODE_USE_ENV_PROXY", "0"),
    ];
    // SAFETY: 验收测试按单线程运行，此时没有其他线程读写环境变量
    conflicts
        .iter()
        .for_each(|(key, value)| unsafe { std::env::set_var(key, value) });
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    // 终端有自己的控制台，启动方式和普通应用不同，两种都要核对
    let script = format!(
        "node '{}' '{}'",
        support("app.mjs").display(),
        world.dir.join("shell").display()
    );
    let shell = App {
        name: "shell".into(),
        program: test_shell().into(),
        args: vec!["-NoProfile".into(), "-Command".into(), script],
        cwd: None,
        console: true,
    };
    let at = activate(&manager, &world.profile("A"), &[world.app("app"), shell]);
    let dumps = [world.app_dumps("app"), world.app_dumps("shell")].concat();
    // SAFETY: 同上
    conflicts
        .iter()
        .for_each(|(key, _)| unsafe { std::env::remove_var(key) });

    let proxy = format!("http://127.0.0.1:{}", at.proxy_port);
    for dump in dumps {
        let get = |name: &str| {
            let env = dump["env"].as_object().unwrap();
            env.iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.as_str().unwrap())
        };
        assert_eq!(get("http_proxy"), Some(&*proxy));
        assert_eq!(get("https_proxy"), Some(&*proxy));
        for name in ["npm_config_proxy", "npm_config_https_proxy", "PIP_PROXY"] {
            assert_eq!(get(name), Some(&*proxy), "{name}");
        }
        assert_eq!(get("npm_config_noproxy"), Some("localhost,127.0.0.1"));
        for name in ["all_proxy", "ftp_proxy"] {
            assert_eq!(get(name), None, "{name}");
        }
        assert_eq!(get("NODE_USE_ENV_PROXY"), Some("1"));
        assert!(
            matches!(get("no_proxy"), None | Some("localhost,127.0.0.1")),
            "{:?}",
            get("no_proxy")
        );
    }
    manager.stop().unwrap();
}

/// 不传代理参数，访问局域网也经过 Listener
#[test]
fn ordinary_node_requests_reach_the_lan_through_the_listener() {
    let ip = lan_ip();
    let world = World::with_lan(Some(ip));
    let manager = Manager::new(world.settings.clone());
    let target = format!("{ip}:{}", world.port("lan_a"));
    let url = format!("http://{target}/");
    assert_eq!(curl(&["--noproxy", "*", &url]).1, "lan");
    trust_lan(&manager);
    activate(&manager, &world.profile("A"), &[]);
    for script in [
        "fetch(process.argv[1]).then(r => r.text()).then(console.log).catch(() => console.log('closed'))",
        "require('node:http').get(process.argv[1], r => r.pipe(process.stdout)).on('error', () => console.log('closed'))",
    ] {
        let offset = manager.log_offset();
        let output = manager
            .run_command(
                "node",
                &["-e".into(), script.into(), url.clone()],
                Duration::from_secs(10),
            )
            .unwrap();
        assert_eq!(output.code, Some(0), "{}", output.stderr);
        assert_eq!(output.stdout.trim(), "lan");
        assert!(
            wait(|| manager
                .route_since(offset, &target)
                .is_some_and(|line| line.contains("DIRECT"))),
            "没看到本次请求经过 Listener"
        );
    }
}

/// 对照：同一 Node 命令在关闭环境代理时绕过 Listener，开启时经过它
#[test]
fn node_env_decides_whether_the_listener_is_used() {
    let ip = lan_ip();
    let world = World::with_lan(Some(ip));
    let manager = Manager::new(world.settings.clone());
    trust_lan(&manager);
    let at = activate(&manager, &world.profile("A"), &[]);
    let target = format!("{ip}:{}", world.port("lan_a"));
    let url = format!("http://{target}/");
    assert_eq!(curl(&["--noproxy", "*", &url]).1, "lan");
    let proxy = format!("http://127.0.0.1:{}", at.proxy_port);
    for script in [
        "fetch(process.argv[1]).then(r => r.text()).then(console.log).catch(() => console.log('closed'))",
        "require('node:http').get(process.argv[1], r => r.pipe(process.stdout)).on('error', () => console.log('closed'))",
    ] {
        // 两次运行使用相同的命令和环境，只切换 NODE_USE_ENV_PROXY
        let run = |flag: &str| {
            let mut command = Command::new("node");
            command.args(["-e", script, url.as_str()]);
            for key in [
                "http_proxy",
                "https_proxy",
                "all_proxy",
                "no_proxy",
                "HTTP_PROXY",
                "HTTPS_PROXY",
                "ALL_PROXY",
                "NO_PROXY",
                "NODE_USE_ENV_PROXY",
            ] {
                command.env_remove(key);
            }
            command
                .env("http_proxy", &proxy)
                .env("https_proxy", &proxy)
                .env("no_proxy", "localhost,127.0.0.1")
                .env("NODE_USE_ENV_PROXY", flag);
            let offset = manager.log_offset();
            let output = ioswitch_desktop_lib::network::run_observed(
                command,
                Duration::from_secs(10),
                || manager.state().status == Status::Running,
            )
            .unwrap();
            (offset, output)
        };

        let (offset, off) = run("0");
        assert_eq!(off.code, Some(0), "{}", off.stderr);
        assert_eq!(
            off.stdout.trim(),
            "lan",
            "NODE_USE_ENV_PROXY=0 时 Node 没有直连内网服务"
        );
        assert!(
            !manager
                .log_since(offset)
                .lines()
                .any(|line| line.contains(&target)),
            "NODE_USE_ENV_PROXY=0 时请求仍进了 Listener"
        );

        let (offset, on) = run("1");
        assert_eq!(on.code, Some(0), "{}", on.stderr);
        assert_eq!(on.stdout.trim(), "lan");
        assert!(
            wait(|| manager
                .route_since(offset, &target)
                .is_some_and(|line| line.contains("DIRECT"))),
            "NODE_USE_ENV_PROXY=1 时 Node 绕过了 Listener"
        );
        assert!(!world.saw("socks", &target), "上游收到了内网目标 {target}");
    }
    manager.stop().unwrap();
}

fn test_shell() -> &'static Path {
    ioswitch_desktop_lib::app::powershell().expect("需要 PowerShell 7")
}

#[test]
fn stopping_profile_stops_shell_child() {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    let shell = App {
        name: "PowerShell 7".into(),
        program: test_shell().to_owned(),
        args: vec![
            "-NoProfile".into(),
            "-Command".into(),
            concat!(
                "node -e \"require('fs').writeFileSync('child.pid', String(process.pid));",
                "setTimeout(()=>process.exit(0),10000)\""
            )
            .into(),
        ],
        cwd: Some(world.dir.clone()),
        console: false,
    };
    activate(&manager, &world.profile("A"), &[shell]);
    let read_pid = || {
        fs::read_to_string(world.dir.join("child.pid"))
            .ok()?
            .parse::<u32>()
            .ok()
    };
    assert!(wait(|| read_pid().is_some()));
    let node = read_pid().unwrap();
    assert!(alive(node));
    manager.stop().unwrap();
    thread::sleep(Duration::from_millis(300));
    assert!(!alive(node), "档案停止后终端的子进程仍存活");
}

/// 三种 Shell 分别在电脑上找到的每种窗口和用户选的其他终端程序（这里用系统自带的
/// conhost，参数留空）里打开。窗口先运行 ioswitch 助手，Shell 由助手创建，
/// 创建时就带着档案代理；停止档案时全部终端和各自的助手都退出。
/// 会弹出窗口，需要显式运行：`pnpm test:rust windows_terminal -- --ignored`。
/// WezTerm 和 Alacritty 由 scripts/terminals.ts 自动下载，不用装
#[test]
#[ignore = "会打开 Windows Terminal 和控制台窗口"]
fn windows_terminal_shell_is_managed() {
    let finder = Finder::new();
    let world = World::new();
    let mut settings = world.settings.clone();
    settings.hide_console = false;
    let manager = Manager::new(settings);
    let at = activate(&manager, &world.profile("A"), &[]);
    let powershell = ioswitch_desktop_lib::app::powershells().remove(0).program;
    let bash = ioswitch_desktop_lib::app::git_bash().expect("需要 Git Bash");
    // 设置里选“其他”、参数留空：命令直接加在终端程序后面
    let other = Host {
        program: PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join(r"System32\conhost.exe"),
        args: vec![],
    };
    let shells = [
        (Shell::PowerShell, powershell),
        (
            Shell::Cmd,
            PathBuf::from(std::env::var_os("ComSpec").unwrap()),
        ),
        (Shell::Bash, bash),
    ];
    let proxy = format!("http://127.0.0.1:{}", at.proxy_port);
    let mut pids = vec![];
    let mut names = vec![];
    for (kind, program) in &shells {
        let id = ShellId::from_kind(*kind);
        let found = finder.windows(id, Some(program));
        assert!(
            found
                .iter()
                .any(|item| item.window == Window::WindowsTerminal),
            "需要 Windows Terminal"
        );
        let hosts = found.into_iter().map(|item| {
            let window = item.window.name();
            (
                window,
                terminals::host(item, id, program, Some("美国01"), ""),
            )
        });
        for (window, host) in hosts.chain([("其他", Some(other.clone()))]) {
            let name = format!("{}（{window}）", id.title());
            let app = App {
                name: name.clone(),
                program: program.clone(),
                args: vec![],
                cwd: Some(world.dir.clone()),
                console: true,
            };
            let begun = Instant::now();
            let pid = manager
                .launch_terminal(&app, *kind, host.as_ref(), Some("US01"))
                .unwrap_or_else(|error| panic!("{name} 没有打开：{error}"));
            println!("{name} 用时 {:.1?}", begun.elapsed());
            assert!(alive(pid), "{name} 已退出");
            let mut system = System::new();
            system.refresh_processes_specifics(
                ProcessesToUpdate::All,
                true,
                ProcessRefreshKind::nothing()
                    .with_environ(UpdateKind::Always)
                    .with_exe(UpdateKind::Always),
            );
            let process = system.process(Pid::from_u32(pid)).expect("终端已退出");
            assert_eq!(
                process.exe().and_then(Path::file_name),
                program.file_name(),
                "{name} 接管的进程不对"
            );
            let helper = process.parent().expect("找不到窗口助手");
            assert_eq!(
                system
                    .process(helper)
                    .and_then(|p| p.exe())
                    .and_then(Path::file_name),
                Some(std::ffi::OsStr::new("ioswitch.exe")),
                "{name} 应由 ioswitch 助手创建"
            );
            // Shell 创建时的环境就带着档案代理，不靠启动后的脚本补
            let env: Vec<String> = process
                .environ()
                .iter()
                .map(|item| item.to_string_lossy().to_lowercase())
                .collect();
            for expected in [
                format!("http_proxy={proxy}"),
                format!("https_proxy={proxy}"),
                "node_use_env_proxy=1".into(),
            ] {
                assert!(env.contains(&expected), "{name} 缺少 {expected}");
            }
            pids.extend([pid, helper.as_u32()]);
            names.push(name);
        }
    }
    assert_eq!(manager.state().apps, names);
    let leftovers: Vec<_> = fs::read_dir(world.settings.temp_dir.join("terminal"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(".sh"))
        .collect();
    assert!(leftovers.is_empty(), "启动文件没有清理：{leftovers:?}");
    manager.stop().unwrap();
    assert!(
        wait(|| !pids.iter().any(|pid| alive(*pid))),
        "停止后终端仍在运行：{pids:?}"
    );
}

fn shell_patch(patch: Json) -> ShellPatch {
    serde_json::from_value(patch).unwrap()
}

/// 选过的终端程序删掉后自动换成默认窗口，并说明少了哪个；放回来又照原来的用
#[test]
fn missing_window_falls_back_and_comes_back() {
    let world = World::new();
    let core = world.open();
    let program = world.dir.join("my-terminal.exe");
    fs::write(&program, "").unwrap();
    let cmd = || {
        let shells = core.snapshot().shells;
        shells.into_iter().find(|it| it.id == ShellId::Cmd).unwrap()
    };
    let default = cmd();
    assert_eq!(default.window, default.windows[0].id);
    assert_eq!(default.windows.last().unwrap().id, Window::Console);
    assert_eq!(default.window_missing, None);

    let custom = json!({ "shell": "cmd", "window": "custom", "terminal": program });
    core.set_shell(shell_patch(custom)).unwrap();
    assert_eq!(cmd().window, Window::Custom);
    assert_eq!(cmd().window_missing, None);
    assert_eq!(cmd().terminal, program.display().to_string());

    // 快照只给上次查到的，不会每次都去看硬盘
    fs::remove_file(&program).unwrap();
    assert_eq!(cmd().window, Window::Custom);
    // 没进设置页就打开终端，也会先核对，能说明换成了哪个
    core.launch("cmd").unwrap_err();
    assert_eq!(cmd().window_missing.as_deref(), Some("my-terminal.exe"));
    core.find_windows();
    let changed = cmd();
    assert_eq!(changed.window, default.window);
    assert_eq!(changed.window_missing.as_deref(), Some("my-terminal.exe"));
    assert_eq!(changed.terminal, "");
    // 只是暂时换用，更新终端程序时文件会消失一会儿
    assert_eq!(world.saved()["cmd"]["window"], "custom");
    fs::write(&program, "").unwrap();
    core.find_windows();
    assert_eq!(cmd().window, Window::Custom);

    // 在菜单里点了换上的窗口就定下来
    fs::remove_file(&program).unwrap();
    let again = json!({ "shell": "cmd", "window": "custom" });
    let error = core.set_shell(shell_patch(again)).unwrap_err();
    assert_eq!(error, "先选择终端程序");
    // 没选成也会重新核对，不用等下次进设置页
    assert_eq!(cmd().window, default.window);
    let keep = json!({ "shell": "cmd", "window": default.window });
    core.set_shell(shell_patch(keep)).unwrap();
    assert_eq!(cmd().window, default.window);
    assert_eq!(cmd().window_missing, None);

    // Git Bash 窗口只给 Bash
    let error = core
        .set_shell(shell_patch(json!({ "shell": "cmd", "window": "mintty" })))
        .unwrap_err();
    assert!(error.contains("没有找到 Git Bash"), "{error}");
}

/// 选过的终端程序不在了，终端照样能打开，用的是默认窗口
#[test]
#[ignore = "会打开默认的终端窗口"]
fn windows_terminal_opens_when_the_chosen_window_is_gone() {
    let world = World::new();
    let mut settings = world.settings.clone();
    settings.hide_console = false;
    let core = Core::open(world.dir.clone(), None, None, settings).unwrap();
    let nodes = world.dir.join("nodes.yaml");
    let us = node("美国01", "http", world.port("http"));
    fs::write(&nodes, proxies(&[us])).unwrap();
    let id = import_file(&core, &nodes);
    let profile = core.create_profile("工作", &id, "美国01").unwrap();
    core.activate(&profile).unwrap();
    let program = world.dir.join("my-terminal.exe");
    fs::write(&program, "").unwrap();
    let custom = json!({ "shell": "cmd", "window": "custom", "terminal": program });
    core.set_shell(shell_patch(custom)).unwrap();
    fs::remove_file(&program).unwrap();
    let shell = core.launch("cmd").unwrap();
    assert!(alive(shell));
    // 没进过设置页，打开后也能说明换成了哪个
    let shells = core.snapshot().shells;
    let cmd = shells.iter().find(|it| it.id == ShellId::Cmd).unwrap();
    assert_eq!(cmd.window_missing.as_deref(), Some("my-terminal.exe"));
    core.stop().unwrap();
    assert!(wait(|| !alive(shell)), "停止后终端仍在运行");
}

/// 同一档案里可以再开一个终端，停止时全部关闭
#[test]
fn second_terminal_opens_in_same_profile() {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    let shell = |name: &str| App {
        name: name.into(),
        program: test_shell().into(),
        args: vec![
            "-NoProfile".into(),
            "-Command".into(),
            format!(
                "node '{}' '{}'",
                support("app.mjs").display(),
                world.dir.join(name).display()
            ),
        ],
        cwd: None,
        console: true,
    };
    activate(&manager, &world.profile("A"), &[world.app("app")]);
    let mut pids = world.app_dumps("app").map(|dump| pid(&dump)).to_vec();
    for name in ["first", "second"] {
        pids.push(manager.launch(&shell(name)).unwrap());
        pids.extend(world.app_dumps(name).map(|dump| pid(&dump)));
    }
    assert_eq!(manager.state().apps.len(), 3);
    assert!(pids.iter().all(|pid| alive(*pid)));
    manager.stop().unwrap();
    assert!(
        wait(|| !pids.iter().any(|pid| alive(*pid))),
        "停止后仍有进程存活：{pids:?}"
    );
}

/// 真实 Store PowerShell 的 console:true 控制台：pwsh → node → node → node 全部随档案停止清理
#[test]
fn stopping_profile_stops_console_chain() {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    let chain = support("chain.mjs");
    let command = format!(
        "$PID | Set-Content -Encoding ascii 'pwsh.pid'; node '{}' '{}' 0",
        chain.display(),
        world.dir.display()
    );
    let shell = App {
        name: "PowerShell 7".into(),
        program: test_shell().to_owned(),
        args: vec!["-NoProfile".into(), "-Command".into(), command],
        cwd: Some(world.dir.clone()),
        console: true,
    };
    let at = activate(&manager, &world.profile("A"), &[shell]);
    let read_pid = |name: &str| {
        fs::read_to_string(world.dir.join(name))
            .ok()?
            .trim()
            .parse::<u32>()
            .ok()
    };
    let files = ["pwsh.pid", "chain-0.pid", "chain-1.pid", "chain-2.pid"];
    assert!(
        wait(|| files.iter().all(|name| read_pid(name).is_some())),
        "多级子进程没有全部启动"
    );
    let pids: Vec<u32> = files.map(|name| read_pid(name).unwrap()).to_vec();
    assert!(
        pids.iter().all(|pid| alive(*pid)),
        "启动后应有四层进程：{pids:?}"
    );
    // 核对父子链与创建顺序：测试进程 → pwsh → node → node → node
    let system = processes();
    let parent_of = |pid: u32| {
        system
            .process(Pid::from_u32(pid))
            .and_then(|process| process.parent())
            .map(|parent| parent.as_u32())
    };
    let started = |pid: u32| {
        system
            .process(Pid::from_u32(pid))
            .expect("进程已退出")
            .start_time()
    };
    assert_eq!(
        parent_of(pids[0]),
        Some(std::process::id()),
        "pwsh 应由测试进程直接启动"
    );
    assert_eq!(
        parent_of(pids[1]),
        Some(pids[0]),
        "node 0 的父进程应是 pwsh"
    );
    assert_eq!(
        parent_of(pids[2]),
        Some(pids[1]),
        "node 1 的父进程应是 node 0"
    );
    assert_eq!(
        parent_of(pids[3]),
        Some(pids[2]),
        "node 2 的父进程应是 node 1"
    );
    for pair in pids.windows(2) {
        assert!(
            started(pair[1]) >= started(pair[0]),
            "子进程创建时间早于父进程：{pids:?}"
        );
    }
    let unit = world.mock.id();
    assert_eq!(manager.state().status, Status::Running);
    manager.stop().unwrap();
    assert!(
        wait(|| !pids.iter().any(|pid| alive(*pid))),
        "档案停止后控制台进程链仍存活：{pids:?}"
    );
    // 对照：不相关的模拟服务进程不应被误杀
    assert!(alive(unit), "停止档案误杀了无关进程 {unit}");
    assert_eq!(cores(), NONE, "停止后内核没有退出");
    let ports = [at.proxy_port, at.controller_port].map(|port| format!("127.0.0.1:{port}"));
    assert!(
        wait(|| listeners().iter().all(|(addr, _)| !ports.contains(addr))),
        "停止后旧端口仍在监听：{ports:?}"
    );
    assert_eq!(manager.state().status, Status::Stopped);
}

#[test]
fn shell_child_connection_is_observed() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let peer = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        let mut stream = None;
        assert!(wait(|| {
            stream = listener.accept().ok();
            stream.is_some()
        }));
        let (mut stream, source) = stream.unwrap();
        // Windows 上连接会沿用监听的非阻塞模式，请求还没到时会读失败
        stream.set_nonblocking(false).unwrap();
        let mut buf = [0u8; 1024];
        assert!(stream.read(&mut buf).unwrap() > 0);
        thread::sleep(Duration::from_millis(400));
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .unwrap();
        source.port()
    });
    let mut shell = Command::new(test_shell());
    shell.args([
        "-NoProfile",
        "-Command",
        &format!("curl.exe -s --noproxy '*' --max-time 5 http://{peer}/"),
    ]);
    let out = ioswitch_desktop_lib::network::run_observed(shell, Duration::from_secs(10), || true)
        .unwrap();
    assert_eq!(out.stdout.trim(), "ok");
    let port = server.join().unwrap();
    assert!(
        out.connections
            .unwrap()
            .iter()
            .any(|row| row.local_port == port && row.peer == peer)
    );
}

#[test]
fn secret_is_not_exposed() {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    let at = activate(&manager, &world.profile("A"), &[world.app("app")]);
    let secret = world.secret();
    assert_eq!(secret.len(), 64);
    let dumps = world.app_dumps("app");
    let system = processes();
    for pid in [at.core_pid, pid(&dumps[0]), pid(&dumps[1])] {
        let command = format!("{:?}", system.process(Pid::from_u32(pid)).unwrap().cmd());
        assert!(command.len() > 4, "没有读到命令行");
        assert!(!command.contains(&secret), "命令行包含密钥");
    }
    assert!(!format!("{dumps:?}").contains(&secret), "应用环境包含密钥");
    assert!(
        !world.core_log().contains(&secret) && !world.log_files().concat().contains(&secret),
        "日志包含密钥"
    );
    assert!(
        !serde_json::to_string(&manager.state())
            .unwrap()
            .contains(&secret),
        "界面数据包含密钥"
    );
    manager.stop().unwrap();
    // 配置停止后保留，但只有当前用户能读
    let file = world.run_dir().join("mihomo-controller.json");
    assert!(fs::read_to_string(&file).unwrap().contains(&secret));
    let acl = Command::new("icacls").arg(&file).output().unwrap();
    let acl = String::from_utf8_lossy(&acl.stdout).to_lowercase();
    let user = std::env::var("USERNAME").unwrap().to_lowercase();
    assert_eq!(acl.matches(":(").count(), 1, "其他用户也能访问：{acl}");
    assert!(acl.contains(&format!("\\{user}:(")), "{acl}");
}

/// 上级目录给别的账户开了权限时，打开 IOSwitch 后只有自己和系统能访问，已有的文件也一样
#[test]
fn opening_closes_the_data_directory_to_other_accounts() {
    let world = World::new();
    let data = world.dir.join("data");
    fs::create_dir_all(data.join("logs")).unwrap();
    fs::write(data.join("logs/mihomo.log"), "旧的").unwrap();
    let users = "*S-1-5-32-545:(OI)(CI)M";
    let out = Command::new("icacls")
        .arg(&data)
        .args(["/grant", users])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let count = |path: &str| {
        let out = Command::new("icacls")
            .arg(data.join(path))
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).matches(":(").count()
    };
    assert!(count("logs/mihomo.log") > 2);

    let core = Core::open(data.clone(), None, None, world.settings.clone()).unwrap();
    core.set_ipapi_key("0123456789abcdef").unwrap();
    for path in ["", "logs", "profiles.json"] {
        assert_eq!(count(path), 2, "{path} 别的账户也能访问");
    }
    // 已有的日志在后台收紧
    assert!(wait(|| count("logs/mihomo.log") == 2));
}

// ---- 路由与 DNS ----

#[test]
fn external_domain_uses_profile() {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    let at = activate(&manager, &world.profile("A"), &[]);
    // 激活时的出口探测会留下一条 socks 事件，先记基线再比较新增事件
    let baseline = world.control("");
    assert!(
        world.saw("socks", "exit.test:443"),
        "出口探测没有经过档案线路"
    );
    let http = format!("http://127.0.0.1:{}", at.proxy_port);
    let socks = format!("socks5h://127.0.0.1:{}", at.proxy_port);
    let expected = [
        "plain.biz.test:80",
        "connect.biz.test:80",
        "socks.biz.test:80",
    ];
    for (host, args) in [
        ("plain.biz.test", vec!["-x", &http]),
        ("connect.biz.test", vec!["-x", &http, "-p"]),
        ("socks.biz.test", vec!["-x", &socks]),
    ] {
        let url = format!("http://{host}/");
        assert_eq!(
            curl(&[&args[..], &["--noproxy", "", &url]].concat()).1,
            "via-upstream",
            "{host}"
        );
        assert!(
            world.saw("socks", &format!("{host}:80")),
            "上游没有收到完整域名 {host}"
        );
    }
    let events = world.control("");
    let upstream = added(&baseline, &events, "socks");
    for target in expected {
        assert!(
            upstream.contains(&target.to_string()),
            "缺少上游连接 {target}：{upstream:?}"
        );
    }
    assert!(
        upstream
            .iter()
            .all(|target| expected.contains(&target.as_str())),
        "出现了预期之外的上游连接：{upstream:?}"
    );
    for kind in ["doh", "dns", "direct"] {
        assert!(
            added(&baseline, &events, kind).is_empty(),
            "请求外部域名时出现了额外的 {kind} 事件：{:?}",
            added(&baseline, &events, kind)
        );
    }
    assert!(!world.saw("dns", "biz.test"));
    assert!(!world.saw("doh", "biz.test"));
    assert!(!world.saw("direct", ""));
}

#[test]
fn node_hostname_uses_system_dns_but_new_business_names_reach_upstream() {
    let world = World::new();
    let mut profile = world.profile("A");
    profile.chain[0].node["server"] = "relay.test".into();
    let manager = Manager::new(world.settings.clone());
    let at = activate(&manager, &profile, &[]);
    assert!(world.saw("dns", "relay.test"));
    assert!(!world.saw("doh", "relay.test"));
    let new_domain = format!("new-{}.biz.test", at.proxy_port);
    for host in ["known.biz.test", "unknown.biz.test", &new_domain] {
        assert_eq!(via(at, &format!("http://{host}/")).1, "via-upstream");
        assert!(world.saw("socks", &format!("{host}:80")));
        assert!(!world.saw("dns", host) && !world.saw("doh", host));
    }
}

#[test]
fn loopback_service_is_reachable() {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    let at = activate(&manager, &world.profile("A"), &[]);
    let port = world.port("direct");
    for host in ["127.0.0.1", "localhost"] {
        assert_eq!(
            via(at, &format!("http://{host}:{port}/")),
            ("200".into(), "direct".into()),
            "{host}"
        );
    }
    assert!(!world.saw("socks", &format!(":{port}")));
}

#[test]
fn known_proxy_ports_are_rejected() {
    let mut world = World::new();
    let known = world.port("direct");
    world.settings.known_proxies = vec![known];
    let manager = Manager::new(world.settings.clone());
    let at = activate(&manager, &world.profile("A"), &[]);
    assert_eq!(
        curl(&["--noproxy", "*", &format!("http://127.0.0.1:{known}/")]).1,
        "direct"
    );
    assert_eq!(controller(at.controller_port, "/version", None).0, "401");
    for port in [known, at.proxy_port, at.controller_port] {
        for host in ["127.0.0.1", "localhost"] {
            world.rejected(
                at,
                &format!("http://{host}:{port}/"),
                &format!("{host}:{port}"),
            );
        }
    }
}

/// 本机的代理程序多时端口也多。内核一条规则装不下，仍要能激活，而且一个都不漏
#[test]
fn many_known_proxy_ports_are_all_rejected() {
    let mut world = World::new();
    let known = world.port("direct");
    world.settings.known_proxies = (1..=80).chain([known]).collect();
    let manager = Manager::new(world.settings.clone());
    let at = activate(&manager, &world.profile("A"), &[]);
    for port in [1, 28, 29, 80, known, at.proxy_port, at.controller_port] {
        for host in ["127.0.0.1", "localhost"] {
            world.rejected(
                at,
                &format!("http://{host}:{port}/"),
                &format!("{host}:{port}"),
            );
        }
    }
    manager.stop().unwrap();
}

/// 配置来源变化后更新已知代理端口：下一次生成运行配置立即生效，旧端口恢复普通本机放行
#[test]
fn known_proxies_update_applies_to_next_activation() {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    let first = world.port("direct");
    let second = world.port("site");
    let first_url = format!("http://127.0.0.1:{first}/");
    let second_url = format!("http://127.0.0.1:{second}/");
    let expected_ports = |at: Endpoint, known: &[u16]| {
        let mut ports = known.to_vec();
        ports.extend([at.proxy_port, at.controller_port]);
        ports.sort_unstable();
        ports
    };
    // 对照：两个回环目标在档案外都能直连
    assert_eq!(curl(&["--noproxy", "*", &first_url]).1, "direct");
    assert_eq!(curl(&["--noproxy", "*", &second_url]).1, "via-upstream");

    // 初始没有已知端口：经 Listener 访问回环目标走普通本机放行
    let at = activate(&manager, &world.profile("A"), &[]);
    assert_eq!(
        reject_ports(&world.running_config()),
        expected_ports(at, &[])
    );
    assert_eq!(via(at, &first_url).1, "direct");
    assert_eq!(via(at, &second_url).1, "via-upstream");

    // 初始无端口 → 更新为 first：重新生成配置后包含新端口，并经 Listener 拒绝
    manager.update_known_proxies(vec![first]);
    let at = activate(&manager, &world.profile("A"), &[]);
    assert_eq!(
        reject_ports(&world.running_config()),
        expected_ports(at, &[first])
    );
    world.rejected(at, &first_url, &format!("127.0.0.1:{first}"));
    world.rejected(
        at,
        &format!("http://localhost:{first}/"),
        &format!("localhost:{first}"),
    );
    // 未被列入的 second 仍是普通本机放行
    assert_eq!(via(at, &second_url).1, "via-upstream");

    // 替换旧端口：first 从拒绝列表移除并恢复放行，second 改为拒绝
    manager.update_known_proxies(vec![second]);
    let at = activate(&manager, &world.profile("A"), &[]);
    assert_eq!(
        reject_ports(&world.running_config()),
        expected_ports(at, &[second])
    );
    world.rejected(at, &second_url, &format!("127.0.0.1:{second}"));
    world.rejected(
        at,
        &format!("http://localhost:{second}/"),
        &format!("localhost:{second}"),
    );
    assert_eq!(via(at, &first_url).1, "direct");
    manager.stop().unwrap();
}

/// 终端和网页版都拦。ab.chatgpt.com 也下发功能开关，要照常能连
#[test]
fn telemetry_is_rejected() {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    let at = activate(&manager, &world.profile("A"), &[]);
    assert_eq!(via(at, "https://datadoghq.com/").1, "via-upstream");
    assert!(
        world.saw("socks", "datadoghq.com:443"),
        "正向对照没有经过档案线路"
    );
    for inbound in ["127.0.0.1", WEB] {
        let reply = via_host(inbound, at, "https://ab.chatgpt.com/");
        assert_eq!(reply.1, "via-upstream", "{inbound}");
    }
    for host in TELEMETRY {
        world.rejected(at, &format!("https://{host}/"), host);
        world.rejected_by(WEB, at, &format!("https://{host}/"), host);
        assert!(!world.saw("socks", host), "上游收到了 {host}");
        assert!(
            !world.saw("dns", host) && !world.saw("doh", host),
            "遥测域名被解析了：{host}"
        );
    }
}

/// 内核正在用的防广告跟踪名单
fn tracker_domains(world: &World) -> Vec<String> {
    let file = world.run_dir().join("providers/ioswitch-trackers.yaml");
    let rules: Yaml = serde_yaml_ng::from_str(&fs::read_to_string(file).unwrap()).unwrap();
    rules["payload"]
        .as_sequence()
        .unwrap()
        .iter()
        .filter_map(|rule| rule.as_str().unwrap().strip_prefix("DOMAIN-SUFFIX,"))
        .map(Into::into)
        .collect()
}

const WEB: &str = "127.0.0.2";

/// 默认就拦，只拦网页版的入口。名单里的域名和子域名都不会送到上游，也不解析
#[test]
fn trackers_are_rejected_only_for_the_web() {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    let at = activate(&manager, &world.profile("A"), &[]);
    let domains = tracker_domains(&world);
    assert_eq!(domains.len(), 58);
    for domain in ["google-analytics.com", "clarity.ms", "doubleclick.net"] {
        assert!(domains.iter().any(|item| item == domain), "{domain}");
    }
    for domain in &domains {
        for host in [domain.clone(), format!("sub.{domain}")] {
            world.rejected_by(WEB, at, &format!("https://{host}/"), &host);
        }
    }
    let events = world.control("");
    for kind in ["socks", "dns", "doh"] {
        for event in event_names(&events, kind) {
            let leaked = domains.iter().any(|domain| event.contains(domain.as_str()));
            assert!(!leaked, "{kind} 收到了 {event}");
        }
    }

    // 名字像的和故意不拦的照常打开
    for host in [
        "connect.facebook.net",
        "www.googletagmanager.com",
        "notclarity.ms",
        "js.hs-scripts.com",
        "forms.hubspot.com",
        "js.hsforms.net",
        "app.usefathom.com",
    ] {
        let url = format!("https://{host}/");
        assert_eq!(via_host(WEB, at, &url).1, "via-upstream", "{host}");
    }
    for host in ["www.google-analytics.com", "clarity.ms", "doubleclick.net"] {
        assert_eq!(via(at, &format!("https://{host}/")).1, "via-upstream");
        assert!(world.saw("socks", &format!("{host}:443")), "{host}");
    }
}

/// 经网页版入口建一条一直在传数据的隧道，读到第一个字节才返回
fn web_stream(at: Endpoint, host: &str) -> Child {
    let mut stream = Command::new("curl.exe")
        .args(["-s", "-N", "-p", "--noproxy", "", "-x"])
        .arg(format!("http://{WEB}:{}", at.proxy_port))
        .arg(format!("http://{host}/slow"))
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let body = stream.stdout.as_mut().unwrap();
    body.read_exact(&mut [0; 1]).unwrap();
    stream
}

/// 运行中切换马上生效，内核不重启；没在运行时切换，下次启动按新的来
#[test]
fn trackers_switch_applies_without_restarting() {
    let world = World::new();
    let source = world.dir.join("nodes.yaml");
    fs::write(
        &source,
        proxies(&[node("出口", "socks5", world.port("socks"))]),
    )
    .unwrap();
    let core = world.open();
    let id = import_file(&core, &source);
    let profile = core.create_profile("工作", &id, "出口").unwrap();
    assert!(core.snapshot().block_trackers, "应该默认打开");
    core.activate(&profile).unwrap();
    let running = |core: &Core| core.snapshot().manager.endpoint.unwrap();
    let at = running(&core);
    let url = "https://www.clarity.ms/";
    let rejected = |at| world.rejected_by(WEB, at, url, "www.clarity.ms");
    let opens = |at| assert_eq!(via_host(WEB, at, url).1, "via-upstream");
    rejected(at);

    core.set_block_trackers(false).unwrap();
    assert!(!core.snapshot().block_trackers);
    opens(at);

    // 已经连着的跟踪域名断开，别的网页和终端不受影响
    let mut tracker = web_stream(at, "live.clarity.ms");
    let mut page = web_stream(at, "live.test");
    let (mut terminal, _body) = long_stream(at);
    core.set_block_trackers(true).unwrap();
    assert!(
        wait(|| tracker.try_wait().unwrap().is_some()),
        "旧连接还在用"
    );
    assert!(page.try_wait().unwrap().is_none(), "别的网页断开了");
    assert!(terminal.try_wait().unwrap().is_none(), "终端断开了");
    for stream in [&mut page, &mut terminal] {
        let _ = stream.kill();
        let _ = stream.wait();
    }
    rejected(at);
    assert_eq!(running(&core), at, "切换时重启了内核");
    assert_eq!(cores(), [at.core_pid]);

    // 规则写不进去：报错，开关和拦截都保持原样
    let file = world.run_dir().join("providers/ioswitch-trackers.yaml");
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    assert!(core.set_block_trackers(false).is_err());
    assert!(core.snapshot().block_trackers);
    rejected(at);
    fs::remove_dir(&file).unwrap();

    core.stop().unwrap();
    core.set_block_trackers(false).unwrap();
    drop(core);
    let core = world.open();
    assert!(!core.snapshot().block_trackers, "重新打开后忘了");
    core.activate(&profile).unwrap();
    opens(running(&core));
    core.stop().unwrap();
    core.set_block_trackers(true).unwrap();
    core.activate(&profile).unwrap();
    rejected(running(&core));

    // 只写名单里的名字
    let blocked = world.logged("request_blocked");
    assert!(
        blocked.iter().any(|line| {
            line["details"]["reason"] == "tracker" && line["details"]["target"] == "clarity.ms"
        }),
        "{blocked:?}"
    );
    assert!(!world.log_files().concat().contains("www.clarity.ms"));
    let switched = world.logged("protection_switched");
    let switched: Vec<_> = switched
        .iter()
        .map(|line| {
            assert_eq!(line["details"]["protection"], "trackers");
            line["details"]["on"].as_bool().unwrap()
        })
        .collect();
    assert_eq!(switched, [false, true, false, true]);
}

#[test]
fn ipv6_target_is_rejected() {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    let at = activate(&manager, &world.profile("A"), &[]);
    let local = format!("http://[::1]:{}/", world.port("direct6"));
    assert_eq!(curl(&["--noproxy", "*", &local]).1, "direct6");
    // curl 8.21 经代理访问 http://[::1] 时自己报错，不发请求。用 https 走 CONNECT 避开
    let tunnel = local.replace("http:", "https:");
    world.rejected(at, &tunnel, "::1");
    world.rejected(
        at,
        "https://[2606:4700:4700::1111]/",
        "2606:4700:4700::1111",
    );
    let blocked = world.logged("request_blocked");
    for target in ["::1", "2606:4700:4700::1111"] {
        assert!(
            blocked.iter().any(|line| {
                let about = &line["details"];
                about["reason"] == "ipv6" && about["target"] == target && about["port"].is_u64()
            }),
            "{target}：{blocked:?}"
        );
    }
}

/// 局域网默认连不上，信任了的只给终端用，不经过节点。DNS 端口除外；网页版的入口一律拒绝。
/// 不再信任时，连着的也断开
#[test]
fn only_trusted_devices_are_reachable() {
    let ip = lan_ip();
    let world = World::with_lan(Some(ip));
    let manager = Manager::new(world.settings.clone());
    let at = activate(&manager, &world.profile("A"), &[]);
    let target = format!("{ip}:{}", world.port("lan_a"));
    let url = format!("http://{target}/");
    world.rejected(at, &url, &target);
    let other = "192.168.255.254";
    trust_lan(&manager);
    assert_eq!(manager.state().endpoint, Some(at), "重启了内核");
    assert_eq!(via(at, &url).1, "lan");
    world.rejected(at, &format!("http://{other}/"), &format!("{other}:80"));
    for port in [53, 853] {
        world.rejected(at, &format!("http://{ip}:{port}/"), &format!("{ip}:{port}"));
    }
    world.rejected_by("127.0.0.2", at, &url, &target);
    assert!(!world.saw("socks", &ip.to_string()));

    let mut open = TcpStream::connect((Ipv4Addr::LOCALHOST, at.proxy_port)).unwrap();
    write!(open, "CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").unwrap();
    open.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    assert!(open.read(&mut [0; 256]).unwrap() > 0);
    manager.set_trusted(vec![]).unwrap();
    assert_eq!(open.read(&mut [0; 256]).unwrap_or(0), 0, "旧连接还在用");
    world.rejected(at, &url, &target);

    // 合计每几分钟才写一条，停止记录时全部写出来
    manager.stop().unwrap();
    assert!(world.settings.log.close(Duration::from_secs(20)));
    let blocked = world.logged("request_blocked");
    // 上面自己发的那个连接，内核先回 200 再看规则，碰巧也会被新规则拒绝，所以只数 curl 的
    let times = |reason: &str, target: &str| -> u64 {
        let same = blocked.iter().filter(|line| {
            let about = &line["details"];
            about["reason"] == reason && about["target"] == target && about["program"] == "curl.exe"
        });
        same.map(|line| line["observed_count"].as_u64().unwrap_or(1))
            .sum()
    };
    let ip = ip.to_string();
    assert_eq!(
        (
            times("lan", &ip),
            times("lan", other),
            times("lan_dns", &ip)
        ),
        (3, 1, 2),
        "{blocked:?}"
    );
    assert!(blocked.iter().all(|line| line["category"] == "security"
        && line["security_status"] == "blocked"
        && line["profile_id"] == "A"));
}

/// 第一次连局域网里的设备时问用户：SSH 等着，别的程序先失败。答应了马上能连，下次打开还记得；
/// 没答应的一段时间内不再问。网页版的、云服务器的信息接口不问
#[test]
fn lan_devices_are_asked_about_once() {
    let ip = lan_ip();
    let world = World::with_lan(Some(ip));
    let source = world.dir.join("nodes.yaml");
    fs::write(
        &source,
        proxies(&[node("出口", "socks5", world.port("socks"))]),
    )
    .unwrap();
    let core = world.open();
    let id = import_file(&core, &source);
    let profile = core.create_profile("工作", &id, "出口").unwrap();
    core.activate(&profile).unwrap();
    let at = core.snapshot().manager.endpoint.unwrap();
    let url = format!("http://{ip}:{}/", world.port("lan_a"));
    let asked = || core.snapshot().lan.map(|ask| ask.device.net.to_string());

    let _ = via_host(WEB, at, &url);
    let _ = via(at, "http://169.254.169.254/latest");
    thread::sleep(Duration::from_millis(500));
    assert_eq!(asked(), None);

    assert_ne!(via(at, &url).1, "lan");
    let log = || world.core_log();
    assert!(
        wait(|| asked() == Some(ip.to_string())),
        "没有问：{}",
        log()
    );
    core.dismiss_lan(core.snapshot().lan.unwrap().seq);
    let _ = via(at, &url);
    thread::sleep(Duration::from_millis(500));
    assert_eq!(asked(), None, "说过不要还问");
    assert!(core.permit_lan(ip).unwrap_err().contains("没有信任"));

    let other: Ipv4Addr = "10.255.255.9".parse().unwrap();
    thread::scope(|scope| {
        let ssh = scope.spawn(|| core.permit_lan(other));
        assert!(wait(|| asked().is_some()));
        assert!(!ssh.is_finished());
        core.allow_lan(core.snapshot().lan.unwrap().seq).unwrap();
        assert_eq!(ssh.join().unwrap(), Ok(()));
        let ssh = scope.spawn(|| core.permit_lan("10.255.255.8".parse().unwrap()));
        assert!(wait(|| asked().is_some()));
        core.dismiss_lan(core.snapshot().lan.unwrap().seq);
        assert!(ssh.join().unwrap().is_err());
    });

    for wrong in ["8.8.8.8", "mac", ""] {
        assert!(core.trust_device(wrong).is_err(), "{wrong}");
    }
    core.trust_device(&ip.to_string()).unwrap();
    assert!(core.trust_device(&ip.to_string()).is_err());
    assert_eq!(via(at, &url).1, "lan");
    core.stop().unwrap();
    drop(core);
    let core = world.open();
    assert_eq!(core.snapshot().trusted.len(), 2, "重新打开后忘了");
    core.activate(&profile).unwrap();
    let at = core.snapshot().manager.endpoint.unwrap();
    assert_eq!(via(at, &url).1, "lan");
    core.untrust_device(Net::one(ip).unwrap()).unwrap();
    assert_ne!(via(at, &url).1, "lan");
    assert_eq!(core.snapshot().trusted.len(), 1);
    core.stop().unwrap();

    let count = |name: &str| world.logged(name).len();
    assert_eq!(
        (
            count("lan_access_asked"),
            count("lan_access_declined"),
            count("lan_access_unanswered")
        ),
        // 重新打开后，之前说过的不要不算数，又问了一次
        (4, 2, 0)
    );
    let changes: Vec<_> = world
        .logged("lan_trust_changed")
        .iter()
        .map(|line| {
            let about = &line["details"];
            assert_eq!(line["result"], "success");
            (
                about["device"].as_str().unwrap().to_string(),
                about["trusted"].as_bool().unwrap(),
            )
        })
        .collect();
    let (ip, other) = (ip.to_string(), other.to_string());
    assert_eq!(changes, [(other, true), (ip.clone(), true), (ip, false)]);
}

/// 没有管理员确认就保持原样
#[test]
fn a_cancelled_confirmation_trusts_nothing() {
    let mut world = World::new();
    world.settings.lan_rule = Arc::new(|_, _, _| Err(Refused::Cancelled));
    let core = world.open();
    let error = core.trust_device("192.168.1.20").unwrap_err();
    assert!(error.contains("没有管理员确认"), "{error}");
    assert!(core.snapshot().trusted.is_empty());
    let changed = &world.logged("lan_trust_changed")[0];
    assert_eq!(changed["result"], "cancelled");
}

#[test]
fn doh_goes_through_profile() {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    let at = activate(&manager, &world.profile("A"), &[]);
    let (code, reply) = controller(
        at.controller_port,
        "/dns/query?name=lookup.biz.test&type=A",
        Some(&world.secret()),
    );
    assert_eq!(code, "200", "{reply}");
    assert!(reply.to_string().contains("198.51.100.10"), "{reply}");
    assert!(world.saw("doh", "lookup.biz.test"));
    assert!(world.saw("socks", "1.1.1.1:443") || world.saw("socks", "8.8.8.8:443"));
    assert!(!world.saw("dns", "lookup.biz.test"));
    system_dns_works(&world);
}

#[test]
fn doh_failure_has_no_fallback() {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    let at = activate(&manager, &world.profile("A"), &[]);
    world.control("doh=off");
    let (code, reply) = controller(
        at.controller_port,
        "/dns/query?name=broken.biz.test&type=A",
        Some(&world.secret()),
    );
    assert_eq!(code, "500", "{reply}");
    assert!(world.saw("socks", "1.1.1.1:443") && world.saw("socks", "8.8.8.8:443"));
    assert!(!world.saw("doh", "broken.biz.test"));
    assert!(!world.saw("dns", "broken.biz.test"));
    system_dns_works(&world);
}

/// 用当前档案的 Controller 查询一个 A 记录
fn dns_query(world: &World, at: Endpoint, name: &str) -> (String, Json) {
    controller(
        at.controller_port,
        &format!("/dns/query?name={name}&type=A"),
        Some(&world.secret()),
    )
}

/// 唯一业务域名只应出现在 DoH 事件里，不能被系统 DNS、上游或直连目标看到
fn assert_only_doh(world: &World, name: &str) {
    let events = world.control("");
    for kind in ["dns", "socks", "direct"] {
        assert!(
            event_names(&events, kind)
                .iter()
                .all(|item| !item.contains(name)),
            "{name} 出现在 {kind} 事件里：{events}"
        );
    }
}

/// DoH 按解析器核对：双可用、只关 CF、只关 Google、双关都不回退系统 DNS。
/// 每个场景使用独立档案，避免复用上一场景留下的 DoH 隧道影响判断。
#[test]
fn doh_fails_over_between_resolvers() {
    // 双 DoH 可用：每轮换唯一域名，至少一台解析器收到
    {
        let world = World::new();
        let manager = Manager::new(world.settings.clone());
        let at = activate(&manager, &world.profile("A"), &[]);
        for round in 0..3 {
            let name = format!("both-{round}-{}.biz.test", at.proxy_port);
            let (code, reply) = dns_query(&world, at, &name);
            assert_eq!(code, "200", "第 {round} 轮：{reply}");
            assert!(
                reply.to_string().contains("198.51.100.10"),
                "第 {round} 轮：{reply}"
            );
            assert_only_doh(&world, &name);
            let events = world.control("");
            assert!(
                event_names(&events, "doh_cf").contains(&name)
                    || event_names(&events, "doh_google").contains(&name),
                "第 {round} 轮两台 DoH 都没收到 {name}：{events}"
            );
        }
        system_dns_works(&world);
    }

    // 只关 CF：仍由 Google 解析成功，CF 不收到
    {
        let world = World::new();
        world.control("doh_off=cf");
        let manager = Manager::new(world.settings.clone());
        let at = activate(&manager, &world.profile("A"), &[]);
        for round in 0..2 {
            let name = format!("cf-down-{round}-{}.biz.test", at.proxy_port);
            let (code, reply) = dns_query(&world, at, &name);
            assert_eq!(
                code, "200",
                "第 {round} 轮 CF 不可用时没有回退到 Google：{reply}"
            );
            assert!(
                reply.to_string().contains("198.51.100.10"),
                "第 {round} 轮：{reply}"
            );
            assert_only_doh(&world, &name);
            let events = world.control("");
            assert!(
                event_names(&events, "doh_google").contains(&name),
                "第 {round} 轮 Google 没有收到 {name}：{events}"
            );
            assert!(
                !event_names(&events, "doh_cf").contains(&name),
                "第 {round} 轮 CF 已停用却仍收到 {name}：{events}"
            );
        }
        system_dns_works(&world);
    }

    // 只关 Google：仍由 Cloudflare 解析成功，Google 不收到
    {
        let world = World::new();
        world.control("doh_off=google");
        let manager = Manager::new(world.settings.clone());
        let at = activate(&manager, &world.profile("A"), &[]);
        for round in 0..2 {
            let name = format!("google-down-{round}-{}.biz.test", at.proxy_port);
            let (code, reply) = dns_query(&world, at, &name);
            assert_eq!(
                code, "200",
                "第 {round} 轮 Google 不可用时没有回退到 Cloudflare：{reply}"
            );
            assert!(
                reply.to_string().contains("198.51.100.10"),
                "第 {round} 轮：{reply}"
            );
            assert_only_doh(&world, &name);
            let events = world.control("");
            assert!(
                event_names(&events, "doh_cf").contains(&name),
                "第 {round} 轮 Cloudflare 没有收到 {name}：{events}"
            );
            assert!(
                !event_names(&events, "doh_google").contains(&name),
                "第 {round} 轮 Google 已停用却仍收到 {name}：{events}"
            );
        }
        system_dns_works(&world);
    }

    // 双关：两台都不可用，查询失败且不回退系统 DNS
    {
        let world = World::new();
        world.control("doh_off=both");
        let manager = Manager::new(world.settings.clone());
        let at = activate(&manager, &world.profile("A"), &[]);
        for round in 0..2 {
            let before = world.control("");
            let name = format!("all-down-{round}-{}.biz.test", at.proxy_port);
            let (code, reply) = dns_query(&world, at, &name);
            assert_eq!(code, "500", "第 {round} 轮：{reply}");
            assert_only_doh(&world, &name);
            assert!(
                !event_names(&world.control(""), "doh").contains(&name),
                "第 {round} 轮 DoH 停用后仍收到 {name}"
            );
            let socks = added(&before, &world.control(""), "socks");
            assert!(
                socks.iter().any(|item| item == "1.1.1.1:443")
                    && socks.iter().any(|item| item == "8.8.8.8:443"),
                "第 {round} 轮两台 DoH 没有都被尝试：{socks:?}"
            );
        }
        system_dns_works(&world);
    }
}

/// 只配置一台 DoH 时重复查询：每轮只走该解析器、每轮一次查询，无回退或系统 DNS 泄漏
#[test]
fn doh_single_resolver_configs_repeat() {
    for (label, server, resolver, peer, other) in [
        (
            "cf",
            "https://1.1.1.1/dns-query#profile-proxy&skip-cert-verify=true",
            "doh_cf",
            "1.1.1.1:443",
            "doh_google",
        ),
        (
            "google",
            "https://8.8.8.8/dns-query#profile-proxy&skip-cert-verify=true",
            "doh_google",
            "8.8.8.8:443",
            "doh_cf",
        ),
    ] {
        let world = World::new();
        let mut settings = world.settings.clone();
        settings.nameservers = vec![server.to_string()];
        let manager = Manager::new(settings);
        let at = activate(&manager, &world.profile("A"), &[]);
        for round in 0..3 {
            let before = world.control("");
            let name = format!("single-{label}-{round}-{}.biz.test", at.proxy_port);
            let (code, reply) = controller(
                at.controller_port,
                &format!("/dns/query?name={name}&type=A"),
                Some(&world.secret()),
            );
            assert_eq!(code, "200", "{label} 第 {round} 轮：{reply}");
            assert!(
                reply.to_string().contains("198.51.100.10"),
                "{label} 第 {round} 轮：{reply}"
            );
            let events = world.control("");
            let received = event_names(&events, resolver);
            assert!(
                received.contains(&name),
                "{label} 第 {round} 轮解析器没有收到 {name}：{events}"
            );
            assert_eq!(
                received
                    .iter()
                    .filter(|item| item.as_str() == name.as_str())
                    .count(),
                1,
                "{label} 第 {round} 轮查询次数不是 1：{events}"
            );
            assert!(
                !event_names(&events, other).contains(&name),
                "{label} 第 {round} 轮未配置的解析器收到了 {name}：{events}"
            );
            assert!(
                added(&before, &events, "socks")
                    .iter()
                    .any(|item| item == peer),
                "{label} 第 {round} 轮没有经代理连接 {peer}"
            );
            for kind in ["dns", "socks", "direct"] {
                assert!(
                    event_names(&events, kind)
                        .iter()
                        .all(|item| !item.contains(name.as_str())),
                    "{label} 第 {round} 轮 {kind} 收到了 {name}：{events}"
                );
            }
        }
        system_dns_works(&world);
    }
}

/// 对照：模拟系统 DNS 可用，收到查询时会留下记录
fn system_dns_works(world: &World) {
    let query = b"\0\x01\x01\0\0\x01\0\0\0\0\0\0\x07control\x04test\0\0\x01\0\x01";
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    socket
        .send_to(query, ("127.0.0.1", world.port("dns")))
        .unwrap();
    assert!(wait(|| world.saw("dns", "control.test")));
}

// ---- 故障与切档 ----

#[test]
fn upstream_down_never_direct() {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    let at = activate(&manager, &world.profile("A"), &[]);
    // 系统 DNS 会把这个域名解析到 127.0.0.1，一旦回退直连，直连目标就会收到请求
    let url = format!("http://fallback.test:{}/", world.port("direct"));
    assert_eq!(via(at, &url).1, "via-upstream");
    world.control("socks=off");
    for _ in 0..3 {
        let (code, body) = via(at, &url);
        assert!(!code.starts_with('2') && body.is_empty(), "{code} {body}");
    }
    assert!(!world.saw("direct", "") && !world.saw("dns", "fallback.test"));
    // 线路恢复后不用重启内核，新请求直接可用
    world.control("socks=on");
    assert_eq!(via(at, &url).1, "via-upstream");
    assert_eq!(manager.state().endpoint, Some(at));
    assert_eq!(
        curl(&[
            "--noproxy",
            "*",
            &format!("http://127.0.0.1:{}/", world.port("direct"))
        ])
        .1,
        "direct"
    );
}

#[test]
fn ordinary_children_fail_when_profile_upstream_closes() {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    activate(&manager, &world.profile("A"), &[]);
    let url = format!("http://fallback.test:{}/", world.port("direct"));
    let clients = [
        ("curl.exe", vec!["-fsS", "--max-time", "5", &url]),
        (
            "python",
            vec![
                "-c",
                "import sys,urllib.request as r; print(r.urlopen(sys.argv[1],timeout=5).read().decode())",
                &url,
            ],
        ),
        (
            "node",
            vec![
                "-e",
                "fetch(process.argv[1]).then(async r=>{if(!r.ok)throw Error();console.log(await r.text())}).catch(()=>process.exitCode=1)",
                &url,
            ],
        ),
        (
            "node",
            vec![
                "-e",
                "require('node:http').get(process.argv[1],r=>{if(r.statusCode!==200)process.exitCode=1;r.pipe(process.stdout)}).on('error',()=>process.exitCode=1)",
                &url,
            ],
        ),
    ];
    for online in [true, false] {
        if !online {
            world.control("socks=off");
        }
        // 整套测试里只有这里用 Python，CI 上第一次启动量到过 16 秒，算在线路通的这一轮里
        let limit = Duration::from_secs(if online { 60 } else { 10 });
        for (program, args) in &clients {
            let offset = manager.log_offset();
            let args = args.iter().map(|v| v.to_string()).collect::<Vec<_>>();
            let out = manager
                .run_command(program, &args, limit)
                // 写明是哪个超时、请求到没到内核
                .unwrap_or_else(|error| {
                    let log = manager.log_since(offset);
                    panic!("{program} {args:?} 上游在线 {online}：{error:?}\n内核日志：{log}")
                });
            if online {
                assert_eq!(out.code, Some(0), "{program} {}", out.stderr);
                assert_eq!(out.stdout.trim(), "via-upstream");
            } else {
                assert_ne!(out.code, Some(0), "{program} 上游关闭后仍成功");
                assert!(!out.stdout.contains("direct"));
            }
            assert!(
                wait(|| manager
                    .log_since(offset)
                    .lines()
                    .any(|l| l.contains("fallback.test:") && l.contains("profile-proxy"))),
                "{program} 未经档案入口"
            );
        }
    }
    assert!(!world.saw("direct", "") && !world.saw("dns", "fallback.test"));
}

#[test]
fn core_exit_stops_apps() {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    let at = activate(&manager, &world.profile("A"), &[world.app("app")]);
    let pids = world.app_dumps("app").map(|dump| pid(&dump));
    assert!(pids.iter().all(|pid| alive(*pid)));

    Command::new("taskkill")
        .args(["/F", "/PID", &at.core_pid.to_string()])
        .output()
        .unwrap();
    assert!(
        wait(|| manager.state().status == Status::Failed),
        "没有发现内核退出"
    );
    assert!(
        wait(|| !pids.iter().any(|pid| alive(*pid))),
        "受管应用仍在运行"
    );
    assert!(manager.state().error.is_some() && manager.state().endpoint.is_none());

    // 恢复时重新核对出口，而不是直接沿用上次的结果
    world.control("exit=198.51.100.7");
    assert!(matches!(
        manager.activate(&world.profile("A"), &[]),
        Err(Error::Exit(_))
    ));
    world.control(&format!("exit={EXIT}"));
    assert_ne!(
        activate(&manager, &world.profile("A"), &[]).core_pid,
        at.core_pid
    );
}

/// ioswitch 被强制结束时来不及清理，内核和应用也不能留在后台
#[test]
fn killing_ioswitch_stops_core_and_apps() {
    const CHILD: &str = "IOSWITCH_TEST_CHILD";
    if std::env::var_os(CHILD).is_some() {
        // 由下面的父进程启动，扮演 ioswitch，激活后等着被结束
        let world = World::new();
        let manager = Manager::new(world.settings.clone());
        let at = activate(&manager, &world.profile("A"), &[world.app("app")]);
        let [app, child] = world.app_dumps("app").map(|dump| pid(&dump));
        println!(
            "\nREADY {} {} {app} {child} {}",
            at.core_pid,
            world.mock.id(),
            world.dir.display()
        );
        thread::sleep(Duration::from_secs(60));
        return;
    }
    let mut host = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "killing_ioswitch_stops_core_and_apps",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let ready = BufReader::new(host.stdout.take().unwrap())
        .lines()
        .map_while(Result::ok)
        .find_map(|line| line.strip_prefix("READY ").map(str::to_owned))
        .expect("子进程没有激活档案");
    let mut parts = ready.splitn(5, ' ');
    let mut next = || parts.next().unwrap().parse::<u32>().unwrap();
    let [core, mock, app, child] = [next(), next(), next(), next()];
    let dir = PathBuf::from(parts.next().unwrap());
    assert!([core, app, child].iter().all(|pid| alive(*pid)));

    host.kill().unwrap();
    host.wait().unwrap();
    let stopped = wait(|| [core, app, child].iter().all(|pid| !alive(*pid)));
    // 模拟服务不归 ioswitch 管，由测试自己收尾
    let _ = Command::new("taskkill")
        .args(["/F", "/PID", &mock.to_string()])
        .output();
    assert!(stopped, "ioswitch 被结束后仍有进程存活：{ready}");
    remove(&dir);
}

/// 退出时勾了“不再提醒”，重开后仍然记得，设置页可以改回来
#[test]
fn quit_confirmation_is_remembered() {
    let world = World::new();
    let core = world.open();
    assert!(core.confirm_quit() && core.snapshot().confirm_quit);
    core.set_confirm_quit(false).unwrap();
    drop(core);
    let core = world.open();
    assert!(!core.confirm_quit() && !core.snapshot().confirm_quit);
    core.set_confirm_quit(true).unwrap();
    drop(core);
    assert!(world.open().confirm_quit());
}

/// 线路迟迟没有回应时从托盘退出，不必等启动流程超时
#[test]
fn quitting_while_starting_does_not_wait() {
    let mut world = World::new();
    world.settings.timeout = Duration::from_secs(8);
    // 接受连接但从不回应的线路
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut profile = world.profile("A");
    profile.chain[0].node["port"] = silent.local_addr().unwrap().port().into();
    let manager = Arc::new(Manager::new(world.settings.clone()));
    let starting = manager.clone();
    let task = thread::spawn(move || starting.activate(&profile, &[]));
    assert!(wait(|| !cores().is_empty()), "内核没有启动");
    assert_eq!(manager.state().status, Status::Starting);

    let begin = Instant::now();
    manager.shutdown();
    assert!(begin.elapsed() < Duration::from_secs(2), "退出等了启动流程");
    assert!(task.join().unwrap().is_err());

    // 正常运行时退出，应用和内核都要停掉
    let manager = Manager::new(world.settings.clone());
    activate(&manager, &world.profile("A"), &[world.app("app")]);
    let pids = world.app_dumps("app").map(|dump| pid(&dump));
    manager.shutdown();
    assert!(wait(|| !pids.iter().any(|pid| alive(*pid))));
    assert_eq!(cores(), NONE);
}

/// 退出时线路刚好连通，或者还排着一次激活：都不能再启动，不然应用会在退出途中又打开
#[test]
fn nothing_starts_while_quitting() {
    let world = World::new();
    let open = Arc::new(AtomicBool::new(false));
    let opened = open.clone();
    let mut profile = world.profile("A");
    profile.chain[0].node["port"] = gate(world.port("socks"), move |_| {
        while !opened.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(20));
        }
        true
    })
    .into();
    let manager = Arc::new(Manager::new(world.settings.clone()));
    let starting = manager.clone();
    let app = world.app("app");
    let task = thread::spawn(move || starting.activate(&profile, &[app]));
    assert!(wait(|| !cores().is_empty()), "内核没有启动");
    manager.shutdown();
    open.store(true, Ordering::SeqCst);
    let refused = Error::Command("IOSwitch 正在退出".into());
    assert_eq!(task.join().unwrap().unwrap_err(), refused);
    assert_eq!(
        manager
            .activate(&world.profile("A"), &[world.app("app")])
            .unwrap_err(),
        refused
    );
    assert_eq!(cores(), NONE);
    assert!(!world.dir.join("app.json").exists(), "退出途中打开了应用");
}

/// 内核最后停：停档案、退出和出问题全部关闭时，关后台服务那一刻应用都已经退出，内核还在
#[test]
fn core_stops_after_apps_and_services() {
    for how in ["停档案", "退出", "出口变了"] {
        let mut world = World::new();
        world.settings.exit_interval = Duration::from_secs(1);
        let manager = Manager::new(world.settings.clone());
        let at = activate(&manager, &world.profile("A"), &[world.app("app")]);
        let pids = world.app_dumps("app").map(|dump| pid(&dump));
        assert!(alive(at.core_pid) && pids.iter().all(|pid| alive(*pid)));
        let seen = Arc::new(Mutex::new(vec![]));
        let record = seen.clone();
        manager.set_after(move || {
            let apps = pids.iter().any(|pid| alive(*pid));
            record.lock().unwrap().push((apps, alive(at.core_pid)));
        });
        match how {
            "停档案" => manager.stop().unwrap(),
            "退出" => manager.shutdown(),
            _ => {
                world.control("exit=198.51.100.7");
                assert!(wait(|| manager.state().status == Status::Failed));
            }
        }
        assert_eq!(*seen.lock().unwrap(), [(false, true)], "{how}");
        assert_eq!(cores(), NONE, "{how}");
    }
}

/// 激活前、运行中和停止后各取一次本机网络设置，三次必须一致。应用自己不采集，也不写 host.json。
#[test]
fn activation_preserves_host_network_settings() {
    let snapshot = || {
        let out = Command::new(test_shell())
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                include_str!("support/host-network.ps1"),
            ])
            .output()
            .unwrap();
        assert!(out.status.success(), "未执行，无法读取本机网络设置");
        let data: Json = serde_json::from_slice(&out.stdout).expect("宿主机网络快照无效");
        for key in ["proxy", "env", "adapters"] {
            assert!(
                data[key].as_str().is_some_and(|v| v.len() == 64),
                "快照缺少 {key}"
            );
        }
        data
    };
    let before = snapshot();
    let world = World::new();
    let core = world.open();
    let file = world.dir.join("host-test.yaml");
    fs::write(&file, proxies(&[node("甲", "socks5", world.port("socks"))])).unwrap();
    let proxy = import_file(&core, &file);
    let id = core.create_profile("工作", &proxy, "甲").unwrap();
    core.activate(&id).unwrap();
    let running = snapshot();
    core.stop().unwrap();
    assert_eq!(before, running, "激活档案改变了本机网络设置");
    assert_eq!(before, snapshot(), "停止档案改变了本机网络设置");
    assert!(!world.dir.join("host.json").exists());
}

/// Controller 运行期失联：先确认正常，再置为失败，应用、内核和旧监听全部清理
#[test]
fn controller_loss_stops_profile() {
    let world = World::new();
    let fail = Arc::new(AtomicBool::new(false));
    let calls = Arc::new(AtomicUsize::new(0));
    let probe: ControllerProbe = {
        let fail = fail.clone();
        let calls = calls.clone();
        Arc::new(move |_at: Endpoint, _secret: &str| {
            calls.fetch_add(1, Ordering::SeqCst);
            if fail.load(Ordering::SeqCst) {
                Err("模拟 Controller 管理接口失联".into())
            } else {
                Ok(())
            }
        })
    };
    let manager = Manager::with_controller_probe(world.settings.clone(), probe);
    let at = activate(&manager, &world.profile("A"), &[world.app("app")]);
    let pids = world.app_dumps("app").map(|dump| pid(&dump));
    // 先确认正常运行：watch 已多次通过注入的检查
    assert!(
        wait(|| calls.load(Ordering::SeqCst) >= 2),
        "运行期没有检查 Controller"
    );
    assert_eq!(manager.state().status, Status::Running);
    assert!(alive(at.core_pid) && pids.iter().all(|pid| alive(*pid)));

    fail.store(true, Ordering::SeqCst);
    assert!(
        wait(|| manager.state().status == Status::Failed),
        "Controller 失联后没有转为失败：{:?}",
        manager.state()
    );
    let state = manager.state();
    let error = state.error.expect("失败状态缺少原因");
    assert!(
        error.contains("管理接口") || error.contains("Controller"),
        "错误原因没有指出 Controller 失联：{error}"
    );
    assert!(state.endpoint.is_none(), "失败后仍显示端点");
    assert!(
        wait(|| !pids.iter().any(|pid| alive(*pid))),
        "Controller 失联后受管应用仍存活：{pids:?}"
    );
    assert_eq!(cores(), NONE, "Controller 失联后内核没有停止");
    let ports = [at.proxy_port, at.controller_port].map(|port| format!("127.0.0.1:{port}"));
    assert!(
        wait(|| listeners()
            .iter()
            .all(|(addr, pid)| !ports.contains(addr) && *pid != at.core_pid)),
        "Controller 失联后旧监听仍在：{ports:?}"
    );
    let before = calls.load(Ordering::SeqCst);
    thread::sleep(Duration::from_millis(1200));
    assert_eq!(
        calls.load(Ordering::SeqCst),
        before,
        "失败后仍在轮询 Controller"
    );
    manager.stop().unwrap();
    assert_eq!(manager.state().status, Status::Stopped);
}

/// 对照：Controller 检查一直成功时，档案保持 Running 且应用、内核存活
#[test]
fn healthy_controller_probe_keeps_profile_running() {
    let world = World::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let probe: ControllerProbe = {
        let calls = calls.clone();
        Arc::new(move |_at: Endpoint, _secret: &str| {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    };
    let manager = Manager::with_controller_probe(world.settings.clone(), probe);
    let at = activate(&manager, &world.profile("A"), &[world.app("app")]);
    let pids = world.app_dumps("app").map(|dump| pid(&dump));
    assert!(
        wait(|| calls.load(Ordering::SeqCst) >= 3),
        "运行期没有持续检查 Controller"
    );
    thread::sleep(Duration::from_millis(1200));
    let state = manager.state();
    assert_eq!(state.status, Status::Running, "{state:?}");
    assert_eq!(
        state.endpoint.map(|endpoint| endpoint.core_pid),
        Some(at.core_pid)
    );
    assert!(alive(at.core_pid), "健康检查误停了内核");
    assert!(pids.iter().all(|pid| alive(*pid)), "健康检查误停了应用");
    assert_eq!(cores(), vec![at.core_pid]);
    manager.stop().unwrap();
    assert!(
        wait(|| !pids.iter().any(|pid| alive(*pid))),
        "停止后应用仍存活"
    );
    assert_eq!(cores(), NONE);
}

/// 管理接口偶尔一两次没有响应时，不能结束用户正在运行的应用
#[test]
fn controller_brief_failures_keep_profile_running() {
    let world = World::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let probe: ControllerProbe = {
        let calls = calls.clone();
        Arc::new(move |_at: Endpoint, _secret: &str| {
            // 每三次里连续失败两次，其间的成功必须让计数清零
            if calls.fetch_add(1, Ordering::SeqCst).is_multiple_of(3) {
                Ok(())
            } else {
                Err("模拟 Controller 短暂无响应".into())
            }
        })
    };
    let manager = Manager::with_controller_probe(world.settings.clone(), probe);
    let at = activate(&manager, &world.profile("A"), &[world.app("app")]);
    let pids = world.app_dumps("app").map(|dump| pid(&dump));
    wait(|| calls.load(Ordering::SeqCst) >= 7 || manager.state().status == Status::Failed);
    let state = manager.state();
    assert_eq!(state.status, Status::Running, "{state:?}");
    assert!(alive(at.core_pid) && pids.iter().all(|pid| alive(*pid)));
}

#[test]
fn runtime_exit_change_stops_profile() {
    let mut world = World::new();
    world.settings.exit_interval = Duration::from_secs(1);
    let manager = Manager::new(world.settings.clone());
    let at = activate(&manager, &world.profile("A"), &[world.app("app")]);
    let pids = world.app_dumps("app").map(|dump| pid(&dump));

    // 检测服务暂时不可用不算出口变化，应用继续运行
    world.control("exit=none");
    let asked = exit_requests(&world);
    assert!(wait(|| exit_requests(&world) >= asked + 4));
    assert!(wait(|| !world
        .logged("exit_check_attempt_failed")
        .is_empty()));
    assert_eq!(manager.state().status, Status::Running);
    assert!(alive(at.core_pid) && pids.iter().all(|pid| alive(*pid)));

    world.control("exit=198.51.100.7");
    assert!(
        wait(|| manager.state().status == Status::Failed),
        "没有发现出口变化"
    );
    let state = manager.state();
    assert!(state.error.unwrap().contains("198.51.100.7"));
    assert!(state.endpoint.is_none() && state.exit_ip.is_none());
    assert!(wait(|| !pids.iter().any(|pid| alive(*pid))));
    assert_eq!(cores(), NONE);
    let changed = &world.logged("exit_changed")[0]["details"];
    assert_eq!(changed["expected_ip"], EXIT);
    assert_eq!(changed["actual_ip"], "198.51.100.7");
    assert!(wait(|| !world
        .logged("profile_stopped_by_failure")
        .is_empty()));
    let stopped = &world.logged("profile_stopped_by_failure")[0];
    assert_eq!(stopped["error_code"], "exit_changed");
    assert!(stopped["details"]["core_exit_code"].is_null());

    // 从发现出口变了到关掉应用是一次操作，说得出影响了哪一个、为什么关、关没关成
    let opened = &world.logged("app_opened")[0];
    let closed = &world.logged("app_closed")[0];
    let app = &opened["application_id"];
    assert!(app.is_string());
    assert_eq!(&closed["application_id"], app);
    assert_eq!(closed["details"]["reason"], "exit_changed");
    assert_eq!(closed["result"], "success");
    assert!(closed["duration_ms"].is_u64());
    assert_eq!(stopped["details"]["affected"][0]["application_id"], *app);
    let found = &world.logged("exit_changed")[0];
    for step in [found, closed] {
        assert_eq!(step["operation_id"], stopped["operation_id"], "{step}");
        assert_eq!(step["profile_id"], "A");
        assert_eq!(step["trigger"], "background");
    }
    // 用的是哪个节点写编号，不写名字
    assert_eq!(found["details"]["node"], stopped["details"]["node"]);
    assert!(found["details"]["node"].is_string());
    assert!(!world.log_files().concat().contains("出口"));

    // 再激活成功就是恢复了，用故障的编号连起来
    world.control(&format!("exit={EXIT}"));
    activate(&manager, &world.profile("A"), &[]);
    let activated = world.logged("profile_activated");
    assert!(activated[0]["details"].get("recovered").is_none());
    assert_eq!(activated[1]["details"]["recovered"], true);
    assert_eq!(activated[1]["incident_id"], stopped["incident_id"]);
}

/// 经节点发出的出口请求有多少次
fn exit_requests(world: &World) -> usize {
    let targets = event_names(&world.control(""), "socks");
    let same = targets.iter().filter(|target| *target == "exit.test:443");
    same.count()
}

/// 平时隔很久才查一次出口，查不到之后很快再查，才能及时提示节点连不上
#[test]
fn runtime_exit_is_checked_again_soon_after_a_failure() {
    let mut world = World::new();
    world.settings.exit_interval = Duration::from_secs(5);
    world.settings.exit_retry = Duration::from_millis(100);
    let manager = Manager::new(world.settings.clone());
    activate(&manager, &world.profile("A"), &[]);
    let started = Instant::now();
    world.control("exit=none");
    // 每次查不到都会重试一次
    let asked = exit_requests(&world);
    let failed = |count: usize| wait(|| exit_requests(&world) >= asked + 2 * count);
    assert!(failed(1), "没有定时查出口");
    assert!(started.elapsed() >= Duration::from_secs(5), "查得太早");
    let first = Instant::now();
    assert!(failed(3), "失败后没有再查");
    assert!(
        first.elapsed() < Duration::from_secs(5),
        "失败后还按平时的间隔查"
    );
}

/// 内核仍在运行，但它的监听端口和本次记录不再一致
#[test]
fn runtime_port_change_stops_profile() {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    let at = activate(&manager, &world.profile("A"), &[world.app("app")]);
    let pids = world.app_dumps("app").map(|dump| pid(&dump));
    // 选好的端口可能被并行的测试抢先占用，此时内核也返回 204 但没有监听，要换一个再试
    let changed = (0..5).any(|_| {
        let extra = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let (code, _) = curl(&[
            "--noproxy",
            "*",
            "-X",
            "PATCH",
            "-H",
            &format!("Authorization: Bearer {}", world.secret()),
            "-d",
            &format!("{{\"mixed-port\":{extra}}}"),
            &format!("http://127.0.0.1:{}/configs", at.controller_port),
        ]);
        assert_eq!(code, "204");
        // 发现变化后内核很快会被停掉，所以监听和停止都算改动已生效。
        // 内核换端口要一点时间，慢的机器上不能只看一眼
        let suffix = format!(":{extra}");
        wait(|| {
            listeners()
                .iter()
                .any(|(address, pid)| *pid == at.core_pid && address.ends_with(&suffix))
                || !alive(at.core_pid)
        })
    });
    assert!(changed, "内核没有监听新端口");
    assert!(
        wait(|| manager.state().status == Status::Failed),
        "没有发现端口变化"
    );
    assert!(manager.state().error.unwrap().contains("端口的归属"));
    assert!(wait(|| !pids.iter().any(|pid| alive(*pid))));
    assert_eq!(cores(), NONE);
}

/// 管理接口卡住时停档：不等它响应，立即结束应用
#[test]
fn stopping_does_not_wait_for_a_hung_controller() {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    let at = activate(&manager, &world.profile("A"), &[world.app("app")]);
    let pids = world.app_dumps("app").map(|dump| pid(&dump));
    // 内核挂起后，管理端口还能建立连接，但不会回复
    freeze(at.core_pid, true);
    let begun = Instant::now();
    let stopping = thread::spawn(move || manager.stop());
    assert!(wait(|| !pids.iter().any(|pid| alive(*pid))), "应用没有停");
    let elapsed = begun.elapsed();
    let _ = stopping.join();
    assert!(
        elapsed < Duration::from_millis(2500),
        "停档等了管理接口 {elapsed:?}"
    );
    assert_eq!(cores(), NONE);
}

#[test]
fn switch_cleans_old_profile() {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    let old = activate(&manager, &world.profile("A"), &[world.app("app")]);
    let old_secret = world.secret();
    let pids = world.app_dumps("app").map(|dump| pid(&dump));
    let mut long = Command::new("curl.exe")
        .args([
            "-s",
            "-N",
            "--noproxy",
            "",
            "-x",
            &format!("http://127.0.0.1:{}", old.proxy_port),
            "http://long.test/slow",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut first = [0; 1];
    long.stdout
        .as_mut()
        .unwrap()
        .read_exact(&mut first)
        .unwrap();

    // 切档期间持续观察：新内核出现时，旧内核、旧应用和旧端口必须已经消失
    let done = Arc::new(AtomicBool::new(false));
    let flag = done.clone();
    let watcher = thread::spawn(move || {
        let mut overlap = vec![];
        while !flag.load(Ordering::SeqCst) {
            let now = cores();
            if now.iter().any(|pid| *pid != old.core_pid) {
                overlap.extend(now.into_iter().filter(|pid| *pid == old.core_pid));
                overlap.extend(pids.into_iter().filter(|pid| alive(*pid)));
                let ports =
                    [old.proxy_port, old.controller_port].map(|port| format!("127.0.0.1:{port}"));
                overlap.extend(
                    listeners()
                        .into_iter()
                        .filter(|x| ports.contains(&x.0))
                        .map(|x| x.1),
                );
            }
        }
        overlap
    });
    let new = activate(&manager, &world.profile("B"), &[]);
    done.store(true, Ordering::SeqCst);
    assert_eq!(watcher.join().unwrap(), NONE, "新旧档案同时存在");

    assert!(
        wait(|| long.try_wait().unwrap().is_some()),
        "旧连接没有断开"
    );
    let ports = [new.proxy_port, new.controller_port];
    assert!(!ports.contains(&old.proxy_port) && !ports.contains(&old.controller_port));
    assert_ne!(world.secret(), old_secret);
    assert_eq!(
        controller(new.controller_port, "/version", Some(&old_secret)).0,
        "401"
    );
    assert_eq!(manager.state().profile.as_deref(), Some("B"));
}

#[test]
fn switch_stops_if_cleanup_fails() {
    let world = World::new();
    let manager = Manager::with_stopper(world.settings.clone(), Box::new(|| vec![4321]));
    activate(&manager, &world.profile("A"), &[world.app("app")]);
    let error = manager
        .activate(&world.profile("B"), &[world.app("second")])
        .unwrap_err();
    assert_eq!(error, Error::Leftover(vec![4321]));
    let state = manager.state();
    assert_eq!(state.status, Status::Failed);
    assert!(state.error.unwrap().contains("4321"));
    assert_ne!(state.profile.as_deref(), Some("B"));
    assert!(!world.dir.join("second.json").exists());
    assert_eq!(cores(), NONE, "旧线路应保持阻断");
}

#[test]
fn node_change_rebuilds_core() {
    let (first, second) = (World::new(), World::new());
    second.control("exit=198.51.100.7");
    let manager = Manager::new(first.settings.clone());
    let mut profile = first.profile("A");
    let old = activate(&manager, &profile, &[first.app("app")]);
    let pids = first.app_dumps("app").map(|dump| pid(&dump));
    // 退出前先查一次，`alive` 才会握住它们，之后进程号被别的程序重用也不会认错
    assert!(alive(old.core_pid) && pids.iter().all(|pid| alive(*pid)));
    assert!(
        manager
            .state()
            .checks
            .iter()
            .any(|check| check.value.contains(EXIT))
    );

    profile.chain = second.profile("A").chain;
    profile.exit_ip = None;
    let new = activate(&manager, &profile, &[]);
    assert_ne!(new.core_pid, old.core_pid);
    assert!(wait(
        || !alive(old.core_pid) && !pids.iter().any(|pid| alive(*pid))
    ));
    let state = manager.state();
    assert_eq!(state.exit_ip, Some("198.51.100.7".parse().unwrap()));
    assert!(
        !serde_json::to_string(&state).unwrap().contains(EXIT),
        "仍显示旧出口"
    );
    assert!(second.saw("socks", "exit.test:443"));
}

#[path = "acceptance/antigravity.rs"]
mod antigravity;

#[path = "acceptance/browser.rs"]
mod browser;

#[path = "acceptance/chatgpt.rs"]
mod chatgpt;

#[path = "acceptance/chooser.rs"]
mod chooser;

#[path = "acceptance/codex.rs"]
mod codex;

#[path = "acceptance/agy.rs"]
mod agy;

#[path = "acceptance/claude_app.rs"]
mod claude_app;

#[path = "acceptance/cli_accounts.rs"]
mod cli_accounts;

#[path = "acceptance/quota.rs"]
mod quota;

#[path = "acceptance/notices.rs"]
mod notices;

#[path = "support/console.rs"]
mod console;

#[path = "support/direct.rs"]
mod direct;

#[path = "support/dns.rs"]
mod dns;

#[path = "support/poll.rs"]
mod poll;

#[path = "acceptance/dual_core.rs"]
mod dual_core;

#[path = "acceptance/terminal_cli.rs"]
mod terminal_cli;

#[path = "acceptance/terminal_ssh.rs"]
mod terminal_ssh;

#[path = "acceptance/vscode.rs"]
mod vscode;

#[path = "acceptance/windows.rs"]
mod windows;

#[path = "acceptance/language.rs"]
mod language;

#[path = "acceptance/zone.rs"]
mod zone;
