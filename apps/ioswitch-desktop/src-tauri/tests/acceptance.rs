//! 网络验收 A03 到 A25。使用真实的 Mihomo，其余服务由 support/mock.mjs 模拟。
//! 运行前设置 IOSWITCH_MIHOMO，缺少内核时测试失败，不跳过。用例会检查进程和端口，必须单线程运行：
//! `cargo test --test acceptance -- --test-threads=1`
#![cfg(windows)]

use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream, UdpSocket},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use ioswitch_desktop_lib::network::{
    App, Endpoint, Error, LanRule, Manager, Profile, Settings, Status, render,
};
use serde_json::Value as Json;
use serde_yaml_ng::Value as Yaml;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

const EXIT: &str = "203.0.113.24";
const NONE: [u32; 0] = [];
const TELEMETRY: [&str; 4] = [
    "http-intake.logs.datadoghq.com",
    "browser-intake-datadoghq.com",
    "o1.ingest.sentry.io",
    "static.cloudflareinsights.com",
];

fn core() -> PathBuf {
    let path = PathBuf::from(std::env::var("IOSWITCH_MIHOMO").expect("未设置 IOSWITCH_MIHOMO"));
    assert!(path.is_file(), "找不到内核 {}", path.display());
    path
}

/// 所有模拟服务共用一张自签证书，返回 (目录, DER)
fn cert() -> &'static (PathBuf, Vec<u8>) {
    static CERT: OnceLock<(PathBuf, Vec<u8>)> = OnceLock::new();
    CERT.get_or_init(|| {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("cert");
        fs::create_dir_all(&dir).unwrap();
        let key = rcgen::generate_simple_self_signed(vec![
            "exit.test".into(),
            "1.1.1.1".into(),
            "8.8.8.8".into(),
        ])
        .unwrap();
        fs::write(dir.join("cert.pem"), key.cert.pem()).unwrap();
        fs::write(dir.join("key.pem"), key.signing_key.serialize_pem()).unwrap();
        (dir, key.cert.der().to_vec())
    })
}

/// 本机的内网地址，用来模拟局域网设备
fn lan_ip() -> Ipv4Addr {
    let socket = UdpSocket::bind("0.0.0.0:0").unwrap();
    socket.connect("192.168.0.1:9").unwrap();
    match socket.local_addr().unwrap().ip() {
        std::net::IpAddr::V4(ip) if ip.is_private() => ip,
        ip => panic!("需要一个内网 IPv4 地址，当前是 {ip}"),
    }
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
        let dir = std::env::temp_dir().join(format!(
            "ioswitch-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        let mut mock = Command::new("node")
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
        settings.exit_url = "https://exit.test/ip".into();
        settings.exit_ca = Some(cert().1.clone());
        settings.nameservers = ["1.1.1.1", "8.8.8.8"]
            .map(|ip| format!("https://{ip}/dns-query#profile-proxy&skip-cert-verify=true"))
            .to_vec();
        settings.system_dns = vec![format!("udp://127.0.0.1:{}", ports["dns"])];
        settings.timeout = Duration::from_secs(3);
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
            name: name.into(),
            chain: vec![serde_yaml_ng::from_str(&node).unwrap()],
            exit_ip: Some(EXIT.parse().unwrap()),
            lan: vec![],
        }
    }

    /// 修改模拟服务的行为，返回到目前为止收到的请求
    fn control(&self, query: &str) -> Json {
        let (_, body) = curl(&[
            "--noproxy",
            "*",
            &format!("http://127.0.0.1:{}/?{query}", self.port("control")),
        ]);
        serde_json::from_str(&body).expect("模拟服务没有响应")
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

    fn running_config(&self) -> Yaml {
        serde_yaml_ng::from_str(
            &fs::read_to_string(self.settings.runtime_dir.join("config.yaml")).unwrap(),
        )
        .unwrap()
    }

    fn secret(&self) -> String {
        self.running_config()["secret"].as_str().unwrap().into()
    }

    /// 经 Listener 请求，返回响应和本次新增的内核日志
    fn rejected(&self, at: Endpoint, url: &str, target: &str) {
        let read = || fs::read_to_string(&self.settings.log_file).unwrap();
        let before = read().len();
        let (code, body) = via(at, url);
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
        assert!(hit, "{url} 失败了，但不是规则拒绝的：{}", &read()[before..]);
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = self.mock.kill();
        let _ = self.mock.wait();
        let _ = fs::remove_dir_all(&self.dir);
    }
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
        .args(["-s", "-k", "-m", "8", "-w", "\n%{http_code}"])
        .args(args)
        .env_remove("http_proxy")
        .env_remove("https_proxy")
        .env_remove("all_proxy")
        .env_remove("no_proxy")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let (body, code) = text.rsplit_once('\n').unwrap();
    (code.into(), body.into())
}

fn via(at: Endpoint, url: &str) -> (String, String) {
    curl(&[
        "--noproxy",
        "",
        "-x",
        &format!("http://127.0.0.1:{}", at.proxy_port),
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
        ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always),
    );
    system
}

fn alive(pid: u32) -> bool {
    processes().process(Pid::from_u32(pid)).is_some()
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
    owned.map(|p| p.pid().as_u32()).collect()
}

fn pid(dump: &Json) -> u32 {
    dump["pid"].as_u64().unwrap() as u32
}

fn activate(manager: &Manager, profile: &Profile, apps: &[App]) -> Endpoint {
    manager
        .activate(profile, apps)
        .unwrap_or_else(|e| panic!("激活失败：{e}"))
}

fn sub_rules(config: &Yaml) -> Vec<String> {
    let rules = config["sub-rules"]["ioswitch-profile"]
        .as_sequence()
        .unwrap();
    rules.iter().map(|x| x.as_str().unwrap().into()).collect()
}

// ---- 配置与启动 ----

#[test]
fn generated_config_is_complete() {
    let world = World::new();
    let settings = Settings::new(core(), world.dir.join("run"), world.dir.join("core.log"));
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
    assert_eq!(entry.len(), 1);
    assert_eq!(entry[0]["type"], "mixed");
    assert_eq!(entry[0]["listen"], "127.0.0.1");
    assert_eq!(entry[0]["port"], 17990);
    assert_eq!(entry[0]["rule"], "ioswitch-profile");
    assert_eq!(config["external-controller"], "127.0.0.1:17991");
    let rules = sub_rules(&config);
    assert_eq!(rules.last().unwrap(), "MATCH,profile-proxy");
    assert!(!rules.contains(&"MATCH,REJECT".into()));
    assert_eq!(
        config["rules"],
        serde_yaml_ng::from_str::<Yaml>("['MATCH,REJECT']").unwrap()
    );
    for node in config["proxies"].as_sequence().unwrap() {
        assert_eq!(node["ip-version"], "ipv4");
        assert_ne!(node["type"], "reject");
    }
    for server in config["dns"]["nameserver"].as_sequence().unwrap() {
        assert!(server.as_str().unwrap().ends_with("#profile-proxy"));
    }
    assert!(!text.contains("example.invalid"));
    for key in ["port", "socks-port", "mixed-port"] {
        assert!(config.get(key).is_none(), "不应开启 {key}");
    }
}

#[test]
fn missing_secret_aborts_start() {
    let mut world = World::new();
    world.settings.make_secret = String::new;
    let error = Manager::new(world.settings.clone())
        .activate(&world.profile("A"), &[])
        .unwrap_err();
    assert!(matches!(error, Error::Config(_)), "{error}");

    let mut settings = world.settings.clone();
    settings.make_secret = || "ab".repeat(32);
    settings.preferred_ports = Some((0, 0));
    let error = Manager::new(settings)
        .activate(&world.profile("A"), &[])
        .unwrap_err();
    assert!(matches!(error, Error::Config(_)), "{error}");
    assert_eq!(cores(), NONE);
}

#[test]
fn controller_requires_secret() {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    let port = activate(&manager, &world.profile("A"), &[]).controller_port;
    assert_eq!(controller(port, "/version", None).0, "401");
    assert_eq!(controller(port, "/version", Some("wrong")).0, "401");
    assert_eq!(controller(port, "/version", Some(&world.secret())).0, "200");
}

#[test]
fn running_config_matches_profile() {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    let port = activate(&manager, &world.profile("A"), &[]).controller_port;
    let config = controller(port, "/configs", Some(&world.secret())).1;
    assert_eq!(config["mode"], "rule");
    assert_eq!(config["ipv6"], false);
    assert_eq!(config["allow-lan"], false);
    assert_eq!(config["tun"]["enable"], false);
    let node = controller(port, "/proxies/profile-proxy", Some(&world.secret())).1;
    assert_eq!(node["type"], "Socks5");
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
    let mut expected = [at.proxy_port, at.controller_port].map(|port| format!("127.0.0.1:{port}"));
    owned.sort();
    expected.sort();
    assert_eq!(owned, expected);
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
        assert!(!world.settings.runtime_dir.join("config.yaml").exists());
    }
    // 对照：出口正确时同一应用可以启动
    world.control(&format!("exit={EXIT}"));
    activate(&manager, &world.profile("A"), &[world.app("app")]);
    world.app_dumps("app");
}

#[test]
fn app_env_points_to_listener() {
    // 启动应用前放入冲突变量，确认它们不会传下去
    let conflicts = [
        ("ALL_PROXY", "socks5://127.0.0.1:9"),
        ("NO_PROXY", "*"),
        ("npm_config_https_proxy", "http://127.0.0.1:9"),
    ];
    // SAFETY: 验收测试按单线程运行，此时没有其他线程读写环境变量
    conflicts
        .iter()
        .for_each(|(key, value)| unsafe { std::env::set_var(key, value) });
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    let at = activate(&manager, &world.profile("A"), &[world.app("app")]);
    let dumps = world.app_dumps("app");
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
        assert_eq!(get("all_proxy"), None);
        assert_eq!(get("npm_config_https_proxy"), None);
        assert!(
            matches!(get("no_proxy"), None | Some("localhost,127.0.0.1")),
            "{:?}",
            get("no_proxy")
        );
    }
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
        !fs::read_to_string(&world.settings.log_file)
            .unwrap()
            .contains(&secret),
        "日志包含密钥"
    );
    assert!(
        !serde_json::to_string(&manager.state())
            .unwrap()
            .contains(&secret),
        "界面数据包含密钥"
    );
    manager.stop().unwrap();
    assert!(
        !world.settings.runtime_dir.join("config.yaml").exists(),
        "停止后没有清理运行配置"
    );
}

// ---- 路由与 DNS ----

#[test]
fn external_domain_uses_profile() {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    let at = activate(&manager, &world.profile("A"), &[]);
    let http = format!("http://127.0.0.1:{}", at.proxy_port);
    let socks = format!("socks5h://127.0.0.1:{}", at.proxy_port);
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
    assert!(!world.saw("dns", "biz.test"));
    assert!(!world.saw("direct", ""));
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

#[test]
fn telemetry_is_rejected() {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    let at = activate(&manager, &world.profile("A"), &[]);
    assert_eq!(via(at, "https://datadoghq.com/").1, "via-upstream");
    for host in TELEMETRY {
        world.rejected(at, &format!("https://{host}/"), host);
        assert!(!world.saw("socks", host), "上游收到了 {host}");
    }
}

#[test]
fn ipv6_target_is_rejected() {
    let world = World::new();
    let manager = Manager::new(world.settings.clone());
    let at = activate(&manager, &world.profile("A"), &[]);
    let local = format!("http://[::1]:{}/", world.port("direct6"));
    assert_eq!(curl(&["--noproxy", "*", &local]).1, "direct6");
    world.rejected(at, &local, "::1");
    world.rejected(
        at,
        "https://[2606:4700:4700::1111]/",
        "2606:4700:4700::1111",
    );
}

#[test]
fn lan_is_denied_by_default() {
    let ip = lan_ip();
    let world = World::with_lan(Some(ip));
    let manager = Manager::new(world.settings.clone());
    let at = activate(&manager, &world.profile("A"), &[]);
    let target = format!("{ip}:{}", world.port("lan_a"));
    let url = format!("http://{target}/");
    assert_eq!(curl(&["--noproxy", "*", &url]).1, "lan");
    world.rejected(at, &url, &target);
    assert!(!world.saw("socks", &target));
}

#[test]
fn lan_allowlist_is_exact() {
    let ip = lan_ip();
    let world = World::with_lan(Some(ip));
    let manager = Manager::new(world.settings.clone());
    let [open, closed] = ["lan_a", "lan_b"].map(|name| format!("{ip}:{}", world.port(name)));
    let mut profile = world.profile("A");
    profile.lan = vec![LanRule {
        ip,
        port: world.port("lan_a"),
    }];

    let at = activate(&manager, &profile, &[]);
    assert_eq!(via(at, &format!("http://{open}/")).1, "lan");
    assert_eq!(
        curl(&["--noproxy", "*", &format!("http://{closed}/")]).1,
        "lan"
    );
    world.rejected(at, &format!("http://{closed}/"), &closed);
    // 同一端口、同一网段的另一个地址
    let [a, b, c, d] = ip.octets();
    let neighbor = format!("{}:{}", Ipv4Addr::new(a, b, c, d ^ 1), world.port("lan_a"));
    world.rejected(at, &format!("http://{neighbor}/"), &neighbor);
    assert!(
        sub_rules(&world.running_config())
            .iter()
            .any(|r| r.contains("NETWORK,TCP") && r.contains(&ip.to_string()))
    );

    let at = activate(&manager, &world.profile("B"), &[]);
    world.rejected(at, &format!("http://{open}/"), &open);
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
    assert!(!alive(old.core_pid) && !pids.iter().any(|pid| alive(*pid)));
    let state = manager.state();
    assert_eq!(state.exit_ip, Some("198.51.100.7".parse().unwrap()));
    assert!(
        !serde_json::to_string(&state).unwrap().contains(EXIT),
        "仍显示旧出口"
    );
    assert!(second.saw("socks", "exit.test:443"));
}
