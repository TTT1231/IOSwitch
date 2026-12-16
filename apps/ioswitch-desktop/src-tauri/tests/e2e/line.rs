//! 真实线路专项。只改变内存中的定时周期或测试链路，原始配置保持只读。
use super::{Input, alive, cleaned};
use crate::{
    Check,
    clients::{Report, Shell},
    verdict::Verdict::*,
};
use ioswitch_desktop_lib::{
    app::powershell,
    network::{
        self, App, Manager, Profile, Settings,
        clash::{ClashConfig, Hop},
    },
};
use serde_yaml_ng::Value;
use std::{
    env, fs,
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
        if node["type"].as_str() != Some("anytls") || node["sni"].as_str().is_none() {
            return Err((Unexecuted, "该专项需要配置了 SNI 的 AnyTLS 中转"));
        }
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
    let dir = env::var_os("IOSWITCH_E2E_PROVIDER_DIR")
        .map(Into::into)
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
        lan: vec![],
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
            relay.send("pause")?;
            report.check(&session, "中转断开", "offline");
            if relay.send("resume")? == 0 {
                return Err((Unexecuted, "未捕获到中转断开期间的连接尝试"));
            }
            report.check(&session, "恢复后", "curl");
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
