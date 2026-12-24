//! 从普通命令行运行桌面后端。所有档案、内核、终端和下载均属于本次验收。
#[cfg(feature = "desktop-e2e")]
#[path = "desktop.rs"]
pub mod desktop;
#[path = "../support/direct.rs"]
mod direct;
#[path = "line.rs"]
mod line;
#[path = "simulate.rs"]
mod simulate;
#[path = "ssh.rs"]
pub mod ssh;
use crate::{
    Check, Current,
    clients::{EXTRA, Report, SMOKE, Shell},
    saved_profile,
    verdict::Verdict::{self, *},
};
use direct::Direct;
use ioswitch_desktop_lib::{
    accounts::Platform,
    app::{Core, Snapshot, powershell},
    browser::{Browser, check::Match},
    network::{Endpoint, Settings, Status, latency, listeners},
};
use simulate::Simulation;
use std::{
    env,
    ffi::OsString,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    thread,
    time::Duration,
};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

struct Input {
    file: PathBuf,
    node: String,
    second: Option<String>,
    providers: Option<PathBuf>,
    expected: Option<std::net::Ipv4Addr>,
}

type Var<'a> = &'a dyn Fn(&str) -> Option<OsString>;

/// 优先用指定的配置，其次用已激活档案，两者都没有才返回 None。
/// 选定以后跑失败就报失败，不再换成别的线路。
fn input(data: &Path, var: Var) -> Check<Option<Input>> {
    let text = |name| var(name).map(|v| v.to_string_lossy().into_owned());
    let second = text("IOSWITCH_E2E_NODE_2");
    let providers = var("IOSWITCH_E2E_PROVIDER_DIR").map(PathBuf::from);
    match (var("IOSWITCH_E2E_CONFIG"), text("IOSWITCH_E2E_NODE")) {
        (Some(file), Some(node)) if !node.trim().is_empty() && Path::new(&file).is_file() => {
            Ok(Some(Input {
                file: file.into(),
                node,
                second,
                providers,
                expected: None,
            }))
        }
        (None, None) => match saved_profile(data)? {
            Some(Current { file, node, exit }) => Ok(Some(Input {
                file,
                node,
                second,
                providers,
                expected: Some(exit),
            })),
            None if second.is_none() && providers.is_none() => Ok(None),
            None => Err((
                Unexecuted,
                "无已激活档案，请补上 IOSWITCH_E2E_CONFIG 和 IOSWITCH_E2E_NODE",
            )),
        },
        _ => Err((
            Unexecuted,
            "请同时指定有效的 IOSWITCH_E2E_CONFIG 和 IOSWITCH_E2E_NODE",
        )),
    }
}

fn open(dir: &Path, settings: &Settings) -> Check<Arc<Core>> {
    Core::open(dir.into(), None, None, settings.clone())
        .map_err(|_| (Failed, "无法打开独立验收环境"))
}

fn shell(core: &Core) -> Check<Shell<'_>> {
    let state = core.network().state();
    if state.status != Status::Running {
        return Err((Failed, "档案未运行"));
    }
    Ok(Shell {
        at: state.endpoint.ok_or((Failed, "缺少代理入口"))?,
        exit: state.exit_ip.ok_or((Failed, "缺少已核对出口"))?,
        log: &core.network().settings().log_file,
        pwsh: powershell().ok_or((Unexecuted, "需要 PowerShell 7"))?,
        manager: Some(core.network()),
    })
}

pub fn alive(pid: u32) -> bool {
    let pid = Pid::from_u32(pid);
    let mut sys = System::new();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing(),
    );
    sys.process(pid).is_some()
}

fn cleaned(at: Endpoint, apps: &[u32]) -> Check {
    let ports = listeners().map_err(|_| (Unexecuted, "无法读取旧端口状态"))?;
    if alive(at.core_pid)
        || apps.iter().copied().any(alive)
        || ports
            .iter()
            .any(|r| r.ip.is_loopback() && [at.proxy_port, at.controller_port].contains(&r.port))
    {
        return Err((Failed, "旧内核、终端或监听端口仍在运行"));
    }
    Ok(())
}

// 每次真正切换线路后执行一次，避免在同一状态重复请求。
fn verify_switch(
    session: &Shell<'_>,
    report: &mut Report,
    phase: &str,
    mut simulation: Option<&mut Simulation>,
    target: &str,
) -> Check {
    let at = session.at;
    let ports = listeners().map_err(|_| (Unexecuted, "无法读取新内核监听"))?;
    let owned: Vec<_> = ports.iter().filter(|r| r.pid == at.core_pid).collect();
    // 终端和网页版的入口端口相同，本机地址不同
    if owned.len() != 3
        || ![at.proxy_port, at.controller_port]
            .iter()
            .all(|p| owned.iter().any(|r| r.port == *p && r.ip.is_loopback()))
    {
        return Err((Failed, "新内核监听与档案不符"));
    }
    let code = Command::new("curl.exe")
        .args([
            "--noproxy",
            "*",
            "--max-time",
            "5",
            "-s",
            "-o",
            "NUL",
            "-w",
            "%{http_code}",
            &format!("http://127.0.0.1:{}/version", at.controller_port),
        ])
        .output()
        .map_err(|_| (Unexecuted, "找不到 curl.exe"))?;
    if !code.status.success() || code.stdout != b"401" {
        return Err((Failed, "新内核未拒绝无密钥的请求"));
    }
    report.step(
        phase,
        Passed,
        "旧进程和端口已清理，新内核监听和控制端口正常",
    );
    for case in ["explicit", "curl"] {
        let before = simulation.as_mut().map(|s| s.counts()).transpose()?;
        let result = report.check(session, phase, case);
        if let Some((simulation, before)) = simulation.as_mut().zip(before) {
            let after = simulation.counts()?;
            let reached = [0, 1].map(|i| after[i] > before[i]);
            let expected = simulate::NODES.map(|name| name == target);
            if reached != expected && (result == Passed || reached.contains(&true)) {
                return Err((Failed, "模拟请求未按所选节点转发"));
            }
            if result == Passed {
                report.step(
                    &format!("{phase}/{case}/节点"),
                    Passed,
                    &format!("请求只到达{target}"),
                );
            }
        }
    }
    Ok(())
}

/// 全新的 Edge 目录经真实线路打开网页版：出口检测、WebRTC 防护都在浏览器里实测，
/// 从核对到打开后 30 秒没有不走代理的连接。不登录任何账号
fn web(core: &Arc<Core>, profile: &str) -> (Verdict, String) {
    if Browser::Edge.find().is_none() {
        return (Unexecuted, "没有安装 Edge".into());
    }
    let direct = Direct::watch();
    let opened = core
        .add_account(profile, Platform::Gpt, "验收", Browser::Edge)
        .and_then(|id| core.open_web(&id).map(|_| id));
    let id = match opened {
        Ok(id) => id,
        Err(error) => return (Failed, error),
    };
    let found = core
        .network()
        .state()
        .web
        .into_iter()
        .find_map(|web| web.check);
    thread::sleep(Duration::from_secs(30));
    let seen = direct.finish();
    core.network().close_browser(&id);
    if !seen.proxied {
        return (Failed, "没有看到浏览器的连接".into());
    }
    if !seen.peers.is_empty() {
        let peers = seen.peers.into_iter().collect::<Vec<_>>().join("、");
        return (Failed, format!("浏览器没走代理，直接连了 {peers}"));
    }
    let shown = |item: &ioswitch_desktop_lib::browser::check::Item| {
        let word = |text: &Option<String>| text.clone().unwrap_or("无".into());
        format!("预期 {}，实际 {}", word(&item.expected), word(&item.actual))
    };
    match found {
        Some(check) if check.exit.result == Match::Same => (
            Passed,
            format!(
                "出口一致，没有直连；语言{}；时区{}",
                shown(&check.language),
                shown(&check.timezone)
            ),
        ),
        _ => (Failed, "没有拿到核对结果".into()),
    }
}

/// 只有走到完整验收末尾才返回重开后端要核对的快照。
fn workflow(
    core: &Arc<Core>,
    input: &Input,
    proxy: &str,
    mode: &str,
    mut simulation: Option<&mut Simulation>,
    report: &mut Report,
) -> Check<Option<Snapshot>> {
    let id = core
        .create_profile("工作", proxy, &input.node)
        .map_err(|_| (Unexecuted, "未找到指定节点"))?;
    core.activate(&id)
        .map_err(|_| (Failed, "临时档案激活失败，请检查内核、节点、中转和出口"))?;
    let session = shell(core)?;
    if input.expected.is_some_and(|ip| ip != session.exit) {
        return Err((Failed, "出口与已保存的档案不符"));
    }
    report.step("激活", Passed, "内核已启动，出口核对完成");
    if mode == "--ip" {
        report.ip_checks(&session, "主节点");
        return Ok(None);
    }
    let full = mode == "--full";
    for case in SMOKE {
        if report.check(&session, "冒烟", case) != Passed && *case == "env" {
            return Ok(None);
        }
    }
    if !full {
        report.ip_checks(&session, "主节点");
    } else {
        for case in EXTRA {
            report.check(&session, "开发工具", case);
        }
        report.local_dns(&session, "主节点");
    }
    report.check(&session, "下载后", "curl");
    if !full {
        return Ok(None);
    }

    // 多终端用 Cmd 验，各机器都一样
    let launch = || core.launch("cmd").map_err(|_| (Failed, "受管终端启动失败"));
    let terminals = [launch()?, launch()?];
    if terminals[0] == terminals[1] || !terminals.into_iter().all(alive) {
        return Err((Failed, "两个受管终端未同时存活"));
    }
    report.step("多终端", Passed, "同一档案的两个受管终端同时运行");
    // 三项同时跑，互不影响：IP 检测只看自己启动的命令，SSH 只看 github.com:22，网页版只看浏览器进程
    let work = report.work.clone();
    let (ssh, (verdict, reason)) = thread::scope(|scope| {
        let ssh = scope.spawn(|| ssh::check(core, &work, "主节点"));
        let web = scope.spawn(|| web(core, &id));
        report.ip_checks(&session, "主节点");
        (ssh.join().unwrap(), web.join().unwrap())
    });
    ssh::record(report, ssh);
    report.step("网页版", verdict, &reason);
    // 仅测主节点，不遍历用户配置中的其他线路。用激活后已下载的中转缓存。
    let network = core.network();
    let chain = network.line(&id, &input.node, None);
    let delay = AtomicU32::new(0);
    latency::run(
        network.settings(),
        "selected",
        &[(input.node.clone(), chain)],
        &latency::Run::default(),
        |_, ms| delay.store(ms, Ordering::Relaxed),
    );
    if network.state().endpoint != Some(session.at) || !terminals.into_iter().all(alive) {
        return Err((Failed, "测速影响了正在使用的档案或终端"));
    }
    match delay.into_inner() {
        0 => report.step("主节点测速", Failed, "测速超时或不可用"),
        ms => report.step(
            "主节点测速",
            Passed,
            &format!("{ms} ms，原档案和终端保持运行"),
        ),
    }
    let second = core
        .create_profile("切换", proxy, &input.node)
        .map_err(|_| (Failed, "无法建立第二个档案"))?;
    core.activate(&second)
        .map_err(|_| (Failed, "切换档案失败"))?;
    if core.snapshot().current.as_deref() != Some(&second) {
        return Err((Failed, "当前档案没有切换"));
    }
    cleaned(session.at, &terminals)?;
    let switched = shell(core)?;
    if switched.exit != session.exit {
        return Err((Failed, "切换档案后同一节点的出口变化"));
    }
    verify_switch(
        &switched,
        report,
        "切换档案",
        simulation.as_deref_mut(),
        &input.node,
    )?;

    if let Some(node) = &input.second {
        if node.trim().is_empty() || *node == input.node {
            return Err((Unexecuted, "换节点需要不同的第二个节点"));
        }
        for (phase, target) in [("换节点", node), ("切回原节点", &input.node)] {
            let at = shell(core)?.at;
            let child = launch()?;
            // 记下桌面端的报错原文，报错里不含订阅地址和节点凭据
            if let Err(error) = core.set_line(&second, proxy, target) {
                report.step(phase, Failed, &error);
                // 已按阶段计入失败，只做清理。不要再报一次「验收失败」或重开未激活的档案。
                return Ok(None);
            }
            let snapshot = core.snapshot();
            if snapshot.current.as_deref() != Some(&second)
                || !snapshot
                    .profiles
                    .iter()
                    .any(|p| p.id == second && &p.node == target)
            {
                return Err((Failed, "切换节点后档案身份或节点不符"));
            }
            cleaned(at, &[child])?;
            let current = shell(core)?;
            if target == &input.node && current.exit != session.exit {
                return Err((Failed, "切回原节点后出口与主节点不符"));
            }
            verify_switch(&current, report, phase, simulation.as_deref_mut(), target)?;
            let ssh = thread::scope(|scope| {
                let ssh = (target == node).then(|| scope.spawn(|| ssh::check(core, &work, phase)));
                report.ip_checks(&current, phase);
                ssh.map(|ssh| ssh.join().unwrap())
            });
            ssh::record(report, ssh.unwrap_or_default());
        }
    } else {
        report.step("换节点", Unexecuted, "未指定 IOSWITCH_E2E_NODE_2");
    }
    Ok(Some(core.snapshot()))
}

fn stop(core: &Core) -> Check {
    let at = core.network().state().endpoint;
    core.stop().map_err(|_| (Failed, "停止临时档案失败"))?;
    if let Some(at) = at {
        cleaned(at, &[])?;
    }
    Ok(())
}

pub fn run(data: &Path, mode: &str, var: Var, report: &mut Report) -> Check {
    #[cfg(not(feature = "desktop-e2e"))]
    if mode == "--desktop" {
        return Err((Unexecuted, "请使用 pnpm test:e2e:desktop"));
    }
    let chosen = input(data, var)?;
    let exe = env::var_os("IOSWITCH_MIHOMO")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("binaries/mihomo-x86_64-pc-windows-msvc.exe")
        });
    if !exe.is_file() || powershell().is_none() {
        return Err((Unexecuted, "需要 Mihomo 和 PowerShell 7"));
    }
    let mut simulation = None;
    let input = match chosen {
        Some(input) => input,
        None if matches!(mode, "--smoke" | "--full" | "--subscription") => {
            println!(
                "模拟线路  没有指定配置，也没有已激活档案。节点、中转和订阅由本机模拟，业务请求访问真实网站"
            );
            report.simulated = true;
            let started = simulation.insert(Simulation::start(&report.work)?);
            let [node, second] = simulate::NODES.map(String::from);
            Input {
                file: started.config(if mode == "--subscription" {
                    "subscription.yaml"
                } else {
                    "nodes.yaml"
                }),
                node,
                second: Some(second),
                providers: None,
                expected: None,
            }
        }
        None => {
            return Err((
                Unexecuted,
                "无已激活档案，请设置 IOSWITCH_E2E_CONFIG 和 IOSWITCH_E2E_NODE",
            ));
        }
    };
    let dir = report.work.join("desktop");
    std::fs::create_dir(&dir).map_err(|_| (Unexecuted, "无法创建临时档案目录"))?;
    let mut settings = Settings::new(exe, dir.join("mihomo"), dir.join("mihomo.log"));
    settings.hide_console = true;
    settings.browser.args = vec!["--window-position=-32000,-32000".into()];
    // 受管终端的窗口助手：验收命令先把 ioswitch.exe 构建到 target/debug/cli
    settings.cli = env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.parent()?.join("cli").join("ioswitch.exe")))
        .filter(|cli| cli.is_file());
    settings.timeout = Duration::from_secs(15);
    // 桌面端激活后的检查只在真实线路的冒烟、完整验收和 --ip 里跑，结果和上面的检测一起记下。
    // 模拟节点没有自己的出口，订阅和故障专项也用不上它的请求。
    if report.simulated || !matches!(mode, "--smoke" | "--full" | "--ip") {
        settings.ip_check = None;
    }
    if matches!(mode, "--subscription" | "--failure") {
        return line::run(&input, settings, mode == "--failure", report);
    }
    #[cfg(feature = "desktop-e2e")]
    if mode == "--desktop" {
        return desktop::run(&dir, &input, report);
    }
    let core = open(&dir, &settings)?;
    let file = input
        .file
        .canonicalize()
        .map_err(|_| (Unexecuted, "无法读取 YAML"))?;
    let proxy = core
        .import_proxies(&[], &file.to_string_lossy())
        .map_err(|_| (Unexecuted, "无法导入 YAML，请检查节点和订阅缓存"))?
        .into_iter()
        .next()
        .ok_or((Unexecuted, "配置里没有可用代理"))?;
    let result = workflow(&core, &input, &proxy, mode, simulation.as_mut(), report);
    stop(&core)?;
    drop(core);
    if let Some(before) = result? {
        let previous = before
            .manager
            .endpoint
            .ok_or((Failed, "重新打开前内核已停止"))?;
        let reopened = open(&dir, &settings)?;
        reopened.resume();
        let after = reopened.snapshot();
        let restored = after.current == before.current
            && after.manager.exit_ip == before.manager.exit_ip
            && after.profiles.iter().any(|p| {
                Some(&p.id) == after.current.as_ref() && p.node == input.node && p.proxy == proxy
            })
            && after.manager.endpoint.is_some_and(|at| {
                at.proxy_port == previous.proxy_port
                    && at.controller_port == previous.controller_port
            });
        let check = if restored {
            shell(&reopened).map(|session| {
                report.check(&session, "重新打开后端", "curl");
            })
        } else {
            Err((Failed, "重新打开后未恢复档案、节点、出口或端口"))
        };
        stop(&reopened)?;
        check?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn temp() -> Temp {
        let dir = env::temp_dir().join(format!("ioswitch-source-{:x}", getrandom::u64().unwrap()));
        fs::create_dir(&dir).unwrap();
        Temp(dir)
    }

    fn vars(set: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        |name| {
            set.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, v)| v.into())
        }
    }

    const SAVED: &str = r#"{"current":"work","profiles":[{"id":"work","node":"已激活","proxy":"p","activated":true}],"exits":{"p/已激活":{"ip":"203.0.113.24"}}}"#;

    fn save(data: &Path, profiles: &str) {
        fs::write(data.join("profiles.json"), profiles).unwrap();
    }

    #[test]
    fn simulation_is_only_used_without_config_and_profile() {
        let data = temp();
        let data = data.0.as_path();
        let yaml = data.join("given.yaml");
        fs::write(&yaml, "proxies: []").unwrap();
        let given = [
            ("IOSWITCH_E2E_CONFIG", yaml.to_str().unwrap()),
            ("IOSWITCH_E2E_NODE", "指定"),
        ];
        assert!(input(data, &vars(&[])).unwrap().is_none());
        assert_eq!(
            input(data, &vars(&given)).unwrap().unwrap().node,
            "指定",
            "没有档案时也用指定的配置"
        );
        save(data, SAVED);
        assert_eq!(
            input(data, &vars(&given)).unwrap().unwrap().node,
            "指定",
            "指定的配置优先于已激活档案"
        );
        let active = input(data, &vars(&[])).unwrap().unwrap();
        assert_eq!(active.node, "已激活");
        assert!(active.expected.is_some());
        for none in [
            r#"{"current":null,"profiles":[]}"#.into(),
            SAVED.replace("true", "false"),
        ] {
            save(data, &none);
            assert!(input(data, &vars(&[])).unwrap().is_none(), "{none}");
        }
    }

    #[test]
    fn incomplete_input_is_reported_instead_of_simulated() {
        let data = temp();
        let data = data.0.as_path();
        let yaml = data.join("given.yaml");
        fs::write(&yaml, "proxies: []").unwrap();
        for only in [
            ("IOSWITCH_E2E_CONFIG", yaml.to_str().unwrap()),
            ("IOSWITCH_E2E_NODE", "指定"),
            ("IOSWITCH_E2E_NODE_2", "第二个"),
            ("IOSWITCH_E2E_PROVIDER_DIR", "."),
        ] {
            let result = input(data, &vars(&[only]));
            assert!(matches!(result, Err((Unexecuted, _))), "{only:?}");
        }
        for broken in [
            "{".into(),
            "{}".into(),
            SAVED.replace(r#""current":"work""#, r#""current":"gone""#),
            SAVED.replace("exits", "other"),
            SAVED.replace("true", r#""yes""#),
        ] {
            save(data, &broken);
            let result = input(data, &vars(&[]));
            assert!(matches!(result, Err((Unexecuted, _))), "{broken}");
        }
    }

    fn report(work: &Path) -> Report {
        let file = fs::File::create(work.join("report.jsonl")).unwrap();
        Report::new(work.into(), file)
    }

    #[test]
    fn only_three_commands_are_simulated() {
        for mode in ["--failure", "--desktop", "--ip"] {
            let dir = temp();
            let mut report = report(&dir.0);
            let result = run(&dir.0, mode, &vars(&[]), &mut report);
            assert!(matches!(result, Err((Unexecuted, _))), "{mode}");
            assert!(!report.simulated, "{mode}");
        }
    }

    #[test]
    fn dead_node_fails_without_falling_back_to_simulation() {
        let closed = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let yaml = |name| {
            format!(
                "proxies:\n  - {{name: {name}, type: http, server: 127.0.0.1, port: {closed}}}\n"
            )
        };
        // 先测指定的配置，再测已激活档案。
        for saved in [false, true] {
            let dir = temp();
            let file = if saved {
                save(&dir.0, SAVED);
                fs::create_dir_all(dir.0.join("mihomo/work")).unwrap();
                dir.0.join("mihomo/work/config.yaml")
            } else {
                dir.0.join("given.yaml")
            };
            fs::write(&file, yaml(if saved { "已激活" } else { "指定" })).unwrap();
            let given = [
                ("IOSWITCH_E2E_CONFIG", file.to_str().unwrap()),
                ("IOSWITCH_E2E_NODE", "指定"),
            ];
            let mut report = report(&dir.0);
            let set = if saved { &[][..] } else { &given[..] };
            let result = run(&dir.0, "--smoke", &vars(set), &mut report);
            assert!(matches!(result, Err((Failed, _))), "{result:?}");
            assert!(!report.simulated);
        }
    }
}
