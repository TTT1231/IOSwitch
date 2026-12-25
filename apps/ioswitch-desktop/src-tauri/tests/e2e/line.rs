//! 真实线路专项。只改变内存中的定时周期或测试链路，原始配置保持只读。
#[path = "../support/poll.rs"]
mod poll;

use super::{Input, alive, cleaned, direct::Direct};
use crate::{
    Check,
    clients::{Report, Shell},
    verdict::Verdict::*,
};
use ioswitch_desktop_lib::{
    accounts::Platform,
    app::powershell,
    browser::Browser,
    network::{
        self, App, BrowserLaunch, Manager, Profile, Settings,
        clash::{ClashConfig, Hop},
    },
};
use poll::Poll;
use serde_yaml_ng::Value;
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdout, Command, Stdio},
    time::{Duration, Instant},
};

struct Relay {
    child: Child,
    replies: BufReader<ChildStdout>,
}

impl Drop for Relay {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Relay {
    // 不把节点地址放入命令行。此进程仅转发 TCP 字节，不接收节点用户名、密码或订阅信息。
    fn start(chain: &mut [Hop]) -> Check<Self> {
        if chain.len() < 2 {
            return Err((Unexecuted, "需要包含 TCP 中转的线路"));
        }
        let relay = chain.last_mut().unwrap();
        let mut node = relay.node.clone();
        let Some((host, port)) = node["server"].as_str().zip(node["port"].as_u64()) else {
            return Err((
                Unexecuted,
                "请提供已缓存的中转配置，或设置 IOSWITCH_E2E_PROVIDER_DIR",
            ));
        };
        relayable(&node).map_err(|reason| (Unexecuted, reason))?;
        let mut child = Command::new("node")
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/e2e/relay.mjs"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| (Unexecuted, "需要 Node.js"))?;
        let replies = BufReader::new(child.stdout.take().unwrap());
        let mut bridge = Self { child, replies };
        let local = bridge.send(&serde_json::json!({"host":host,"port":port}).to_string())?;
        node["server"] = "127.0.0.1".into();
        node["port"] = local.into();
        // 只修改最后一跳的连接地址，避免中转订阅在断线时把地址更新回去。
        *relay = Hop::from(node);
        Ok(bridge)
    }

    fn send(&mut self, message: &str) -> Check<u32> {
        let err = (Failed, "测试中转未响应");
        writeln!(self.child.stdin.as_mut().unwrap(), "{message}").map_err(|_| err)?;
        let mut line = String::new();
        self.replies.read_line(&mut line).map_err(|_| err)?;
        line.trim().parse().map_err(|_| err)
    }
}

/// 测试在本机插一个 TCP 转发，把中转的地址改成 127.0.0.1。走 TCP 的协议都能这样断开；
/// 用了 TLS 的还要写明 SNI，否则改地址后握手用的域名变了，证书核对不过
fn relayable(node: &Value) -> Result<(), &'static str> {
    let kind = node["type"].as_str().unwrap_or_default();
    if matches!(kind, "hysteria" | "hysteria2" | "tuic" | "wireguard") {
        return Err("中转走 UDP，本机的 TCP 转发断不开它");
    }
    let tls = matches!(kind, "anytls" | "trojan")
        || node["tls"].as_bool() == Some(true)
        || node.get("reality-opts").is_some();
    let named = ["sni", "servername"]
        .iter()
        .any(|key| node[*key].as_str().is_some_and(|name| !name.is_empty()));
    if tls && !named {
        return Err("中转用了 TLS 但没写 SNI（sni 或 servername），改成本机地址后证书核对不过");
    }
    if node.get("plugin").is_some() {
        return Err("中转用了 Shadowsocks 插件，暂时不支持");
    }
    Ok(())
}

/// 网页版里开着的一个页面，不停地查出口 IP
struct Web {
    name: &'static str,
    poll: Poll,
}

impl Web {
    /// 用全新的目录打开，只访问本机页面和查出口的网站，不碰账号网站
    fn open(manager: &Manager, work: &Path, browser: Browser, report: &mut Report) -> Option<Self> {
        let name = browser.name();
        let case = format!("断开前/网页版 {name}");
        let Some(program) = browser.find() else {
            report.step(&case, Unexecuted, &format!("没有安装 {name}"));
            return None;
        };
        let poll = Poll::start("https://api.ipify.org/", "cors");
        let opened = manager.open_browser(&BrowserLaunch {
            account: name.into(),
            platform: Platform::Claude,
            label: "验收".into(),
            browser,
            program,
            dir: work.join("browsers").join(browser.folder()),
            url: poll.url.clone(),
            link: false,
            follow_language: false,
            // Chrome 的防护要改系统策略，验收不碰
            webrtc: browser == Browser::Edge,
        });
        match opened {
            Ok(_) => Some(Self { name, poll }),
            Err(error) => {
                report.step(&case, Failed, &error.to_string());
                None
            }
        }
    }

    /// 从第 `from` 个结果起，等到连续 3 次成功或连续 3 次失败。读到的 IP 只要有一个不是档案出口就算失败
    fn expect(&self, phase: &str, from: usize, online: bool, exit: &str, report: &mut Report) {
        let case = format!("{phase}/网页版 {}", self.name);
        let until = Instant::now() + Duration::from_secs(60);
        loop {
            let results = self.poll.results();
            if results.iter().flatten().any(|ip| ip != exit) {
                return report.step(&case, Failed, "网页看到的不是档案出口");
            }
            let recent = &results[from.min(results.len())..];
            if recent.len() >= 3
                && recent[recent.len() - 3..]
                    .iter()
                    .all(|it| it.is_some() == online)
            {
                let reason = if online {
                    "网页请求成功，看到的是档案出口"
                } else {
                    "网页请求失败，没有改走别的出口"
                };
                return report.step(&case, Passed, reason);
            }
            if Instant::now() >= until {
                let reason = if online {
                    "网页请求一直失败"
                } else {
                    "网页仍能访问"
                };
                return report.step(&case, Failed, reason);
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

/// 打开终端和命令行连接前的出口核对：线路通才放行
fn opening(manager: &Manager, phase: &str, online: bool, report: &mut Report) {
    let result = manager.confirm_exit();
    let (verdict, reason) = match (&result, online) {
        (Ok(()), true) => (Passed, "出口没变，可以打开终端"),
        (Err(_), false) => (Passed, "查不到出口，不打开终端"),
        (Ok(()), false) => (Failed, "查不到出口却放行了"),
        (Err(_), true) => (Failed, "线路正常却不让打开终端"),
    };
    report.step(&format!("{phase}/打开前核对"), verdict, reason);
}

const INTERVAL: u32 = 20;

fn refresh(manager: &Manager, session: &Shell<'_>, report: &mut Report) -> Check {
    let stamp = || {
        let subs = manager.state().subscriptions;
        let sub = subs
            .iter()
            .find(|s| !s.managed && s.interval == INTERVAL)
            .ok_or((Unexecuted, "当前线路没有自动更新的 HTTP provider"))?;
        if sub.missing || sub.failure.is_some() {
            return Err((Failed, "订阅刷新失败或节点消失"));
        }
        sub.updated.ok_or((Unexecuted, "没有订阅缓存时间"))
    };
    // 过期缓存可能在激活时立即刷新。先完成首个业务请求，再以此时的时间为基线，
    // 等待下一次定时更新，避免将启动阶段的下载当作运行期的证据。
    if report.check(session, "更新前", "curl") != Passed {
        return Ok(());
    }
    let initial = stamp()?;
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        if Instant::now() >= until {
            return Err((Failed, "未观察到预期的订阅定时刷新"));
        }
        if report.check(session, "等待自动更新", "curl") != Passed {
            return Ok(());
        }
        if stamp()? > initial {
            break;
        }
    }
    report.step("订阅", Passed, "内核自动刷新了在用订阅，缓存时间已更新");
    report.check(session, "更新后", "curl");
    Ok(())
}

pub(super) fn run(
    input: &Input,
    mut settings: Settings,
    failure: bool,
    report: &mut Report,
) -> Check {
    let dir = input
        .providers
        .clone()
        .unwrap_or_else(|| input.file.parent().unwrap_or(Path::new(".")).to_owned());
    let mut root: Value = fs::read_to_string(&input.file)
        .ok()
        .and_then(|s| serde_yaml_ng::from_str(&s).ok())
        .ok_or((Unexecuted, "配置无法读取或解析"))?;
    if !failure
        && let Some(providers) = root
            .get_mut("proxy-providers")
            .and_then(Value::as_mapping_mut)
    {
        for p in providers.values_mut() {
            if p["type"] == "http" && p["interval"].as_u64().is_some_and(|n| n > 0) {
                p["interval"] = INTERVAL.into();
            }
        }
    }
    let config = ClashConfig::new(root, dir);
    settings.known_proxies = network::known_proxy_ports(&config.ports());
    let mut chain = config
        .chain(&input.node)
        .map_err(|_| (Unexecuted, "指定的节点或中转不可用"))?;
    let mut relay = if failure {
        Some(Relay::start(&mut chain)?)
    } else {
        None
    };
    let manager = Manager::new(settings);
    let profile = Profile {
        id: "line".into(),
        name: "专项".into(),
        chain,
        exit_ip: input.expected,
    };
    let at = manager
        .activate(&profile, &[])
        .map_err(|_| (Failed, "无法激活专项档案"))?;
    let pwsh = powershell().ok_or((Unexecuted, "需要 PowerShell 7"))?;
    let pid = manager
        .launch(&App {
            name: "PowerShell 7".into(),
            program: pwsh.into(),
            args: vec!["-NoProfile".into(), "-NoExit".into()],
            cwd: None,
            console: true,
        })
        .map_err(|_| (Failed, "无法打开受管终端"))?;
    let session = Shell {
        manager: Some(&manager),
        pwsh,
        at,
        exit: manager.state().exit_ip.ok_or((Failed, "出口核对失败"))?,
        log: &manager.settings().log_file,
    };
    let outcome = (|| {
        if let Some(relay) = relay.as_mut() {
            if report.check(&session, "断开前", "curl") != Passed {
                return Ok(());
            }
            let direct = Direct::watch();
            let webs: Vec<_> = Browser::ALL
                .into_iter()
                .filter_map(|browser| Web::open(&manager, &report.work.clone(), browser, report))
                .collect();
            let exit = session.exit.to_string();
            let expect = |phase: &str, online: bool, report: &mut Report| {
                let from: Vec<_> = webs.iter().map(|web| web.poll.results().len()).collect();
                for (web, from) in webs.iter().zip(from) {
                    web.expect(phase, from, online, &exit, report);
                }
            };
            expect("断开前", true, report);
            opening(&manager, "断开前", true, report);
            relay.send("pause")?;
            report.check(&session, "中转断开", "offline");
            opening(&manager, "中转断开", false, report);
            expect("中转断开", false, report);
            if relay.send("resume")? == 0 {
                return Err((Unexecuted, "未捕获到中转断开期间的连接尝试"));
            }
            report.check(&session, "恢复后", "curl");
            opening(&manager, "恢复后", true, report);
            expect("恢复后", true, report);
            let open = manager.state().web.iter().filter(|web| web.open).count();
            if open != webs.len() {
                return Err((Failed, "断线期间网页版被关掉了"));
            }
            let seen = direct.finish();
            if !webs.is_empty() {
                match seen {
                    seen if !seen.proxied => {
                        report.step("网页版直连", Failed, "没有看到浏览器的连接")
                    }
                    seen if !seen.peers.is_empty() => {
                        let peers = seen.peers.into_iter().collect::<Vec<_>>().join("、");
                        let reason = format!("浏览器没走代理，直接连了 {peers}");
                        report.step("网页版直连", Failed, &reason);
                    }
                    _ => report.step("网页版直连", Passed, "断开前后浏览器都只连本机代理"),
                }
            }
        } else {
            refresh(&manager, &session, report)?;
        }
        if manager.state().endpoint != Some(at) || !alive(pid) {
            return Err((Failed, "内核、端口变化或受管终端意外退出"));
        }
        report.step("连续性", Passed, "内核、端口不变，受管终端仍在运行");
        Ok(())
    })();
    manager.stop().map_err(|_| (Failed, "未能停止专项档案"))?;
    cleaned(at, &[pid])?;
    outcome
}

#[cfg(test)]
mod tests {
    use super::relayable;

    fn node(text: &str) -> serde_yaml_ng::Value {
        serde_yaml_ng::from_str(text).unwrap()
    }

    #[test]
    fn relay_accepts_any_tcp_protocol_with_the_names_it_needs() {
        for ok in [
            "{type: anytls, sni: a.example}",
            "{type: trojan, sni: a.example}",
            "{type: vless, tls: true, servername: a.example}",
            "{type: vless, servername: a.example, reality-opts: {public-key: x}}",
            "{type: vmess}",
            "{type: ss, cipher: aes-128-gcm}",
            "{type: socks5}",
            "{type: http}",
        ] {
            assert!(relayable(&node(ok)).is_ok(), "{ok}");
        }
        for bad in [
            "{type: anytls}",
            "{type: trojan, sni: ''}",
            "{type: vmess, tls: true}",
            "{type: hysteria2, sni: a.example}",
            "{type: tuic}",
            "{type: ss, plugin: obfs}",
        ] {
            assert!(relayable(&node(bad)).is_err(), "{bad}");
        }
    }
}
