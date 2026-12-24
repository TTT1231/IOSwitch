//! 相同订阅来源下的双内核独立运行测试
//! 外部内核加载模拟的 clash-verge.yaml，IOSwitch 从订阅提取节点并生成自己的 active.yaml。
//! 模拟外部应用开启系统代理，两个内核都不开 TUN。
//! 两边的节点、代理入口、DNS 服务和直连目标都在本机，不读用户的 Clash Verge。
//!
//! 两条用例分别从规则模式和全局模式启动外部内核，中途切换模式再切回。要求：
//! - 档案的运行编号、内核、端口、规则模式和出口始终不变，不复用也不回连外部内核的端口；
//! - 外部内核只收到对照请求，档案的 HTTP、HTTPS 和 DoH 都经过档案节点；
//! - 两台 DoH 都失败时不改用机场或系统 DNS；档案节点断开时请求失败，恢复后原档案接着用。

use ioswitch_desktop_lib::network::system;
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use super::*;

#[path = "../support/system_proxy.rs"]
mod system_proxy;

#[test]
fn system_proxy_in_rule_mode() {
    coexist(["rule", "global", "rule"]);
}

#[test]
fn system_proxy_in_global_mode() {
    coexist(["global", "rule", "global"]);
}

// 独立进程直接加载合并后的配置，不经过 IOSwitch 的 Manager 或配置模板。
struct OtherCore {
    child: Child,
    port: u16,
    controller: u16,
    secret: String,
    source_ports: [u16; 3],
    log: PathBuf,
}

impl OtherCore {
    fn owns_ports(&self) -> bool {
        let rows = listeners();
        [self.port, self.controller]
            .into_iter()
            .all(|port| rows.contains(&(format!("127.0.0.1:{port}"), self.child.id())))
    }

    // 只操作本次启动的外部内核。切换后回读运行状态，再由对照请求核对实际出口。
    fn switch_mode(&self, mode: &str) {
        assert!(self.owns_ports(), "外部内核端口归属变化");
        let agent = ureq::Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(3)))
            .build()
            .new_agent();
        let url = format!("http://127.0.0.1:{}/configs", self.controller);
        let auth = format!("Bearer {}", self.secret);
        let reply = agent
            .patch(url.as_str())
            .header("Authorization", auth.as_str())
            .header("Content-Type", "application/json")
            .send(serde_json::json!({"mode": mode}).to_string())
            .unwrap();
        assert_eq!(reply.status(), 204);
        let mut response = agent
            .get(url.as_str())
            .header("Authorization", auth.as_str())
            .call()
            .unwrap();
        let live: Json =
            serde_json::from_str(&response.body_mut().read_to_string().unwrap()).unwrap();
        assert_eq!(live["mode"], mode);
        assert_eq!(live["mixed-port"], self.port);
        assert_eq!(live["tun"]["enable"], false);
    }
}

impl Drop for OtherCore {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start_other(world: &World, dir: &Path, mode: &str) -> OtherCore {
    fs::create_dir_all(dir.join("profiles")).unwrap();
    let index = format!(
        "current: a\nitems:\n  - {{uid: a, type: remote, name: 机场, file: a.yaml, url: '{}', option: {{allow_auto_update: false}}}}\n",
        world.airport_url()
    );
    fs::write(dir.join("profiles.yaml"), index).unwrap();

    let dns = world.port("airport_dns");
    let config = |port: u16| {
        format!(
            r#"
mode: {mode}
mixed-port: {port}
allow-lan: false
ipv6: false
tun: {{enable: false}}
dns:
  enable: true
  enhanced-mode: fake-ip
  fake-ip-range: 198.18.0.1/16
  use-hosts: false
  respect-rules: true
  default-nameserver: ['udp://127.0.0.1:{dns}']
  proxy-server-nameserver: ['udp://127.0.0.1:{dns}']
  direct-nameserver: ['udp://127.0.0.1:{dns}']
  nameserver: ['udp://127.0.0.1:{dns}']
  fallback: ['udp://127.0.0.1:{dns}']
  fallback-filter: {{geoip: false}}
  nameserver-policy: {{'+.biz.test': 'udp://127.0.0.1:{dns}'}}
proxies:
  - {}
  - {}
proxy-groups:
  - {{name: GLOBAL, type: select, proxies: [其他出口]}}
rules: ['MATCH,DIRECT']
"#,
            node("档案出口", "socks5", world.port("socks")),
            node("其他出口", "http", world.port("http"))
        )
    };

    // 动态端口代替 Verge 常用的 7897，避免占用用户的端口。
    // 规则模式模拟客户端改了订阅的端口，全局模式直接沿用订阅的端口。
    let file = dir.join("clash-verge.yaml");
    for _ in 0..3 {
        let held = [(); 2].map(|_| TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap());
        let [port, controller] = held
            .each_ref()
            .map(|socket| socket.local_addr().unwrap().port());
        let secret = (world.settings.make_secret)();
        let mixed = if mode == "rule" { 7890 } else { port };
        // 这两个端口只出现在原订阅，不会被系统代理或 Mihomo 进程检测重复发现。
        let http = world.port("site");
        let socks = world.port("tls");
        let raw = format!("port: {http}\nsocks-port: {socks}\n{}", config(mixed));
        fs::write(dir.join("profiles/a.yaml"), raw).unwrap();
        let merged = format!(
            "external-controller: 127.0.0.1:{controller}\nsecret: '{secret}'\n{}",
            config(port)
        );
        fs::write(&file, merged).unwrap();
        let mut cmd = Command::new(core());
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("CLASH_") {
                cmd.env_remove(key);
            }
        }
        let log = dir.join("other.log");
        let output = fs::File::create(&log).unwrap();
        drop(held);
        let child = cmd
            .arg("-d")
            .arg(dir)
            .arg("-f")
            .arg(&file)
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stderr(output.try_clone().unwrap())
            .stdout(output)
            .spawn()
            .unwrap();
        let mut other = OtherCore {
            child,
            port,
            controller,
            secret,
            source_ports: [mixed, http, socks],
            log,
        };
        if wait(|| {
            assert!(
                other.child.try_wait().unwrap().is_none(),
                "外部内核提前退出"
            );
            other.owns_ports()
        }) {
            return other;
        }
    }
    panic!("外部内核端口持续被占用");
}

// 对照请求必须真的可用。规则模式经模拟 DNS 直连，GLOBAL 则走另一个 HTTP 节点。
fn outside_request(world: &World, other: &OtherCore, mode: &str, phase: &str) {
    assert!(other.owns_ports());
    assert_eq!(system::system_proxy_ports(), [other.port]);
    assert!(system::proxy_process_ports().contains(&other.port));
    let host = format!("{phase}.outside.test");
    let url = format!("http://{host}:{}/", world.port("direct"));
    let (expected, route) = match mode {
        "rule" => ("direct", "direct"),
        "global" => ("via-upstream", "http"),
        _ => unreachable!(),
    };
    assert!(
        wait(|| {
            let out = Command::new("curl.exe")
                .args(["-q", "-fsS", "-m", "2", &url])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
                .unwrap();
            out.status.success() && out.stdout == expected.as_bytes()
        }),
        "外部内核 {mode} 模式的对照请求失败"
    );
    assert!(world.saw(route, &host));
    if mode == "rule" {
        assert!(world.saw("airport_dns", &host), "外部内核没有使用机场 DNS");
    }
    assert!(
        wait(|| fs::read_to_string(&other.log).unwrap().contains(&host)),
        "外部内核没收到 {host}"
    );
}

fn check_profile_config(world: &World, other: &OtherCore, at: Endpoint) {
    assert_ne!(at.core_pid, other.child.id());
    let cfg = world.running_config();
    assert_eq!(cfg["mode"], "rule");
    assert_eq!(cfg["tun"]["enable"], false);
    assert_eq!(
        cfg["external-controller"],
        format!("127.0.0.1:{}", at.controller_port)
    );
    assert!(cfg["secret"].as_str().unwrap() != other.secret);
    for key in ["port", "socks-port", "mixed-port"] {
        assert!(cfg.get(key).is_none(), "继承了订阅的 {key}");
    }
    assert_eq!(cfg["listeners"].as_sequence().unwrap().len(), 2);
    assert_eq!(
        cfg["listeners"][0]["port"].as_u64(),
        Some(at.proxy_port.into())
    );
    assert_eq!(cfg["listeners"][0]["rule"], "ioswitch-profile");
    assert_eq!(cfg["rules"][0], "MATCH,REJECT");
    assert_eq!(sub_rules(&cfg).last().unwrap(), "MATCH,profile-proxy");
    assert_eq!(
        cfg["dns"]["nameserver"],
        serde_yaml_ng::to_value(&world.settings.nameservers).unwrap()
    );
    for key in [
        "default-nameserver",
        "proxy-server-nameserver",
        "direct-nameserver",
    ] {
        assert_eq!(
            cfg["dns"][key],
            serde_yaml_ng::to_value(&world.settings.system_dns).unwrap(),
            "{key}"
        );
    }
    assert_eq!(cfg["dns"]["use-hosts"], true);
    for key in [
        "enhanced-mode",
        "fake-ip-range",
        "respect-rules",
        "fallback",
        "fallback-filter",
        "nameserver-policy",
    ] {
        assert!(cfg["dns"].get(key).is_none(), "继承了订阅 DNS 的 {key}");
    }
    let blocked = reject_ports(&cfg);
    for reserved in other
        .source_ports
        .into_iter()
        .chain([other.port, other.controller])
    {
        assert!(blocked.contains(&reserved), "漏掉回连拒绝端口 {reserved}");
        assert!(
            ![at.controller_port, at.proxy_port].contains(&reserved),
            "复用了端口 {reserved}"
        );
    }
    let target = format!("127.0.0.1:{}", other.port);
    world.rejected(at, &format!("http://{target}/"), &target);
}

// 各阶段用新域名，不能复用前一轮的 DNS 缓存或转发记录。
fn check_doh(world: &World, manager: &Manager, phase: &str) {
    let query = format!("lookup-{phase}.biz.test");
    let before = world.control("");
    let reply = manager.dns_query(&query, "A").unwrap();
    assert_eq!(reply.code, 200);
    assert!(reply.body.to_string().contains("198.51.100.10"));
    let end = world.control("");
    assert!(
        added(&before, &end, "doh").contains(&query),
        "DoH 未收到 {query}"
    );
    let socks = added(&before, &end, "socks");
    assert!(
        socks
            .iter()
            .any(|s| matches!(s.as_str(), "1.1.1.1:443" | "8.8.8.8:443")),
        "{phase} 的 DoH 没有走档案节点：{socks:?}"
    );
}

// 机场的解析器仍可用。两台 DoH 都试过且都失败时，不能借用机场或系统 DNS。
fn check_doh_outage(world: &World, manager: &Manager) {
    let before = world.control("doh_off=both");
    let reply = manager.dns_query("failed.biz.test", "A").unwrap();
    let after = world.control("doh_off=");
    assert_eq!(reply.code, 500);
    let attempts = added(&before, &after, "socks");
    for target in ["1.1.1.1:443", "8.8.8.8:443"] {
        assert!(
            attempts.iter().any(|s| s == target),
            "未尝试 {target}：{attempts:?}"
        );
    }
    assert!(added(&before, &after, "doh").is_empty());
}

fn coexist(modes: [&str; 3]) {
    let mut world = World::new();
    world.settings.ip_check = Some(check_plan());
    let dir = world.dir.join("verge");
    let other = start_other(&world, &dir, modes[0]);
    let system_proxy = system_proxy::SystemProxy::enable(other.port);
    system_proxy.assert_enabled();
    outside_request(&world, &other, modes[0], "before");

    let core = Core::open(world.dir.clone(), None, Some(dir), world.settings.clone()).unwrap();
    let proxy = &core.snapshot().proxies[0].id;
    let id = core.create_profile("工作", proxy, "档案出口").unwrap();
    let mut previous = world.control("");
    core.activate(&id).unwrap();
    let manager = core.network();
    let at = manager.state().endpoint.unwrap();
    let run = manager.run().unwrap();
    check_profile_config(&world, &other, at);
    assert!(world.saw("socks", "exit.test:443"));

    // 不给 curl 指定代理，只用档案环境。两条代理都能返回相同正文，必须核对上游。
    let direct = world.port("direct");
    let request = |scheme: &str, phase: &str, online: bool| {
        let host = format!("{phase}.biz.test");
        let port = if scheme == "https" { 443 } else { direct };
        let target = format!("{host}:{port}");
        let url = format!("{scheme}://{target}/");
        let offset = manager.log_offset();
        let out = manager
            .run_command(
                "curl.exe",
                &["-q", "-kfsS", "-m", "5", &url].map(String::from),
                Duration::from_secs(10),
            )
            .unwrap();
        if online {
            assert_eq!(out.code, Some(0), "{}", out.stderr);
            assert_eq!(out.stdout, "via-upstream");
            assert!(world.saw("socks", &target));
        } else {
            assert_ne!(out.code, Some(0), "档案断线后仍然成功");
            assert!(out.stdout.is_empty());
        }
        assert!(
            wait(|| {
                manager
                    .log_since(offset)
                    .lines()
                    .any(|line| line.contains(&target) && line.contains("profile-proxy"))
            }),
            "{target} 缺少档案代理的线路记录"
        );
    };
    let phases = ["initial", "switched", "back"];
    for (phase, mode) in phases.into_iter().zip(modes) {
        if phase != "initial" {
            other.switch_mode(mode);
            outside_request(&world, &other, mode, phase);
            manager.recheck().unwrap();
        }
        system_proxy.assert_enabled();
        let check = settled(manager);
        assert_eq!(check.status, ipcheck::Status::Passed, "{phase}：{check:?}");
        assert_eq!(check.exit.to_string(), EXIT);
        let events = world.control("");
        let checks = added(&previous, &events, "check");
        assert!(
            checks.iter().any(|p| p.starts_with("/trace/")),
            "{phase} 缺少出口检查"
        );
        assert!(
            checks.iter().any(|p| p == "/dnsdetection/"),
            "{phase} 缺少 DNS 检查"
        );
        previous = events;
        let live = controller(at.controller_port, "/configs", Some(&world.secret())).1;
        assert_eq!(live["mode"], "rule", "{phase} 档案内核模式改变");
        assert_eq!(live["mixed-port"], 0);
        request("http", &format!("plain-{phase}"), true);
        request("https", &format!("secure-{phase}"), true);
        check_doh(&world, manager, phase);
        assert_eq!(manager.run().as_ref(), Some(&run), "{phase} 档案已重启");
        assert_eq!(manager.state().endpoint, Some(at), "{phase} 内核或端口变化");
        if phase == "switched" {
            check_doh_outage(&world, manager);
        }
    }
    assert!(world.saw("socks", "check.test:443"));
    world.control("socks=off");
    request("http", "offline", false);
    world.control("socks=on");
    request("http", "restored", true);
    assert_eq!(manager.state().endpoint, Some(at));
    core.stop().unwrap();

    system_proxy.assert_enabled();
    outside_request(&world, &other, modes[2], "after");
    let end = world.control("");
    assert!(
        event_names(&end, "dns").is_empty(),
        "系统 DNS 收到了查询：{}",
        end["dns"]
    );
    let queries = phases.map(|phase| format!("lookup-{phase}.biz.test"));
    for name in event_names(&end, "doh") {
        assert!(queries.contains(&name), "额外的 DoH 查询：{name}");
    }
    for kind in ["http", "airport_dns", "direct"] {
        for target in event_names(&end, kind) {
            assert!(
                target.split(':').next().unwrap().ends_with(".outside.test"),
                "档案请求到了 {kind}：{target}"
            );
        }
    }
    // 连到了外部内核但没到达模拟上游（例如连接失败）也算串线。
    for line in fs::read_to_string(&other.log)
        .unwrap()
        .lines()
        .filter(|l| l.contains("[TCP]") || l.contains("[UDP]"))
    {
        assert!(
            line.contains(".outside.test:"),
            "外部内核收到了非对照请求：{line}"
        );
    }
}
