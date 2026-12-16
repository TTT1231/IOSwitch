//! 从普通命令行运行桌面后端。所有档案、内核、终端和下载均属于本次验收。
#[cfg(feature = "desktop-e2e")]
#[path = "desktop.rs"]
pub mod desktop;
#[path = "line.rs"]
mod line;
use crate::{
    Check, Current,
    clients::{EXTRA, Report, SMOKE, Shell},
    current,
    verdict::Verdict::*,
};
use ioswitch_desktop_lib::{
    app::{Core, powershell},
    network::{Endpoint, Settings, Status, latency, listeners},
};
use std::{
    env,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

struct Input {
    file: PathBuf,
    node: String,
    expected: Option<std::net::Ipv4Addr>,
}

fn input(data: &Path) -> Check<Input> {
    match (
        env::var_os("IOSWITCH_E2E_CONFIG"),
        env::var("IOSWITCH_E2E_NODE").ok(),
    ) {
        (Some(file), Some(node)) if !node.trim().is_empty() && Path::new(&file).is_file() => {
            Ok(Input {
                file: file.into(),
                node,
                expected: None,
            })
        }
        (None, None) => {
            let Current { file, node, exit } = current(data).ok_or((
                Unexecuted,
                "无已激活档案，请设置 IOSWITCH_E2E_CONFIG 和 IOSWITCH_E2E_NODE",
            ))?;
            Ok(Input {
                file,
                node,
                expected: Some(exit),
            })
        }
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

fn alive(pid: u32) -> bool {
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
fn verify_switch(core: &Core, report: &mut Report, phase: &str) -> Check {
    let session = shell(core)?;
    let at = session.at;
    let ports = listeners().map_err(|_| (Unexecuted, "无法读取新内核监听"))?;
    let owned: Vec<_> = ports.iter().filter(|r| r.pid == at.core_pid).collect();
    if owned.len() != 2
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
        report.check(&session, phase, case);
    }
    Ok(())
}

fn workflow(core: &Core, input: &Input, proxy: &str, full: bool, report: &mut Report) -> Check {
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
    for case in SMOKE {
        if report.check(&session, "冒烟", case) != Passed && *case == "env" {
            return Ok(());
        }
    }
    if full {
        for case in EXTRA {
            report.check(&session, "开发工具", case);
        }
    }
    report.check(&session, "下载后", "curl");
    if !full {
        return Ok(());
    }

    let launch = || {
        core.launch("powershell")
            .map_err(|_| (Failed, "受管终端启动失败"))
    };
    let terminals = [launch()?, launch()?];
    if terminals[0] == terminals[1] || !terminals.into_iter().all(alive) {
        return Err((Failed, "两个受管终端未同时存活"));
    }
    report.step("多终端", Passed, "同一档案的两个 PowerShell 同时运行");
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
    verify_switch(core, report, "切换档案")?;

    if let Ok(node) = env::var("IOSWITCH_E2E_NODE_2") {
        if node.trim().is_empty() || node == input.node {
            return Err((Unexecuted, "换节点需要不同的第二个节点"));
        }
        for (phase, target) in [("换节点", &node), ("切回原节点", &input.node)] {
            let at = shell(core)?.at;
            let child = launch()?;
            core.set_line(&second, proxy, target)
                .map_err(|_| (Failed, "换节点失败"))?;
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
            verify_switch(core, report, phase)?;
        }
    } else {
        report.step("换节点", Unexecuted, "未指定 IOSWITCH_E2E_NODE_2");
    }
    Ok(())
}

fn stop(core: &Core) -> Check {
    let at = core.network().state().endpoint;
    core.stop().map_err(|_| (Failed, "停止临时档案失败"))?;
    if let Some(at) = at {
        cleaned(at, &[])?;
    }
    Ok(())
}

pub fn run(data: &Path, mode: &str, report: &mut Report) -> Check {
    #[cfg(not(feature = "desktop-e2e"))]
    if matches!(mode, "--desktop" | "--installer") {
        return Err((
            Unexecuted,
            "请使用 pnpm test:e2e:desktop 或 test:e2e:installer",
        ));
    }
    let input = input(data)?;
    let exe = env::var_os("IOSWITCH_MIHOMO")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("binaries/mihomo-x86_64-pc-windows-msvc.exe")
        });
    if !exe.is_file() || powershell().is_none() {
        return Err((Unexecuted, "需要 Mihomo 和 PowerShell 7"));
    }
    let dir = report.work.join("desktop");
    std::fs::create_dir(&dir).map_err(|_| (Unexecuted, "无法创建临时档案目录"))?;
    let mut settings = Settings::new(exe, dir.join("mihomo"), dir.join("mihomo.log"));
    settings.hide_console = true;
    settings.timeout = Duration::from_secs(15);
    if matches!(mode, "--subscription" | "--failure") {
        return line::run(&input, settings, mode == "--failure", report);
    }
    #[cfg(feature = "desktop-e2e")]
    if mode == "--desktop" {
        return desktop::run(&dir, &input, report);
    }
    #[cfg(feature = "desktop-e2e")]
    if mode == "--installer" {
        return desktop::installer::run(&input, &settings, report);
    }
    let full = mode == "--full";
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
    let result = workflow(&core, &input, &proxy, full, report);
    let before = core.snapshot();
    stop(&core)?;
    drop(core);
    result?;
    if full && let Some(previous) = before.manager.endpoint {
        let reopened = open(&dir, &settings)?;
        reopened.resume();
        let after = reopened.snapshot();
        let restored = after.current == before.current
            && after.manager.endpoint.is_some_and(|at| {
                at.proxy_port == previous.proxy_port
                    && at.controller_port == previous.controller_port
            });
        let check = if restored {
            shell(&reopened).map(|session| {
                report.check(&session, "重新打开后端", "curl");
            })
        } else {
            Err((Failed, "重新打开后未恢复档案或端口"))
        };
        stop(&reopened)?;
        check?;
    }
    Ok(())
}
