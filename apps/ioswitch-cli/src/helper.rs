//! `ioswitch __helper <管道> <请求编号>`：受管终端的窗口助手。
//!
//! 窗口（控制台、Windows Terminal 或用户选的终端程序）先运行它，它不执行任何用户配置。
//! 桌面端核实它并把它放进本实例的作业后，它才以档案环境创建挂起的 Shell；
//! 桌面端再核实 Shell 也在作业里，它才恢复 Shell 的主线程。
//! 放行前被中断、桌面端消失或拒绝，它结束挂起或还没放行的 Shell，不留下可输入的提示符。

use std::{
    ffi::OsString,
    path::Path,
    process::ExitCode,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use ioswitch_terminal::{
    check::EXPIRED,
    commands, env, links,
    pipe::{self, Wait},
    process,
    protocol::{Launch, LaunchReply, StartPlan},
    shell,
};

use crate::{
    client::verify_peer,
    ctrl, detect,
    ssh::{attach, shims},
};

/// 和窗口最长打开时间一致
const HELLO: Duration = Duration::from_secs(20);

fn fail(message: &str) -> ExitCode {
    eprintln!("{message}");
    ExitCode::from(1)
}

/// 测试构建允许测试专用的管道名，正式版只接受当前用户的 ioswitch 管道
fn allowed(name: &str) -> bool {
    pipe::is_own_name(name) || (cfg!(debug_assertions) && name.starts_with(r"\\.\pipe\ioswitch-"))
}

pub fn run(args: &[OsString]) -> ExitCode {
    let (Some(name), Some(ticket)) = (
        args.first().and_then(|arg| arg.to_str()),
        args.get(1).and_then(|arg| arg.to_str()),
    ) else {
        return fail(EXPIRED);
    };
    if !allowed(name) {
        return fail(EXPIRED);
    }
    let guard = ctrl::guard();
    let pipe = match pipe::connect(name, Wait::up_to(HELLO)) {
        Ok(pipe) => pipe,
        // 以管理员身份运行的 IOSwitch 建的管道，普通权限连不上
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            return fail(&crate::client::Unavailable::Elevation.message());
        }
        Err(_) => return fail(EXPIRED),
    };
    let server = match pipe.server_pid() {
        Ok(pid) => pid,
        Err(error) => return fail(&error.to_string()),
    };
    if let Err(error) = verify_peer(server, None) {
        // Windows Terminal 里这个 Shell 的配置设成了以管理员身份运行
        return fail(&match error {
            crate::client::Unavailable::Elevation if process::current_elevated() => {
                "这个终端以管理员身份运行，和 IOSwitch 的权限不同。请在 Windows Terminal 中关闭该 Shell 的「以管理员身份运行」，或在 IOSwitch 设置里换一种窗口".into()
            }
            error => error.message(),
        });
    }
    let reply = pipe
        .send(&Launch::Hello {
            ticket: ticket.into(),
        })
        .ok()
        .and_then(|()| pipe.receive::<LaunchReply>(Wait::up_to(HELLO)).ok());
    let plan = match reply {
        Some(LaunchReply::Start(plan)) => plan,
        Some(LaunchReply::Deny { message }) => return fail(&message),
        // 用过的请求重放（复制标签页、重新启动、恢复旧会话）在这里被断开
        _ => return fail(EXPIRED),
    };
    let ssh = match shims() {
        Ok(dir) => dir,
        Err(message) => return fail(&message),
    };
    let mut child = match spawn(&plan, &ssh) {
        Ok(child) => child,
        Err(error) => return fail(&format!("打不开 {}：{error}", plan.program.display())),
    };
    guard.watch_process(child.process.raw());
    let resumed = pipe
        .send(&Launch::Spawned {
            ticket: ticket.into(),
            pid: child.process.id(),
        })
        .ok()
        .and_then(|()| pipe.receive::<LaunchReply>(Wait::up_to(HELLO)).ok());
    match resumed {
        Some(LaunchReply::Resume) => {}
        Some(LaunchReply::Deny { message }) => return fail(&message),
        _ => return fail(EXPIRED),
    }
    // 先复制句柄：恢复之后再失败，丢弃 child 不会结束 Shell
    let shell = match child.process.try_clone() {
        Ok(shell) => shell,
        Err(error) => return fail(&error.to_string()),
    };
    if guard.cancelled() || child.resume().is_err() {
        return ExitCode::from(1);
    }
    // 启动脚本复核通过、桌面端确认后才放开 Ctrl+C；放行前桌面端消失就结束 Shell
    let released = Arc::new(AtomicBool::new(false));
    {
        let released = released.clone();
        thread::spawn(move || match pipe.receive::<LaunchReply>(Wait::FOREVER) {
            Ok(LaunchReply::Released) => released.store(true, Ordering::SeqCst),
            _ => shell.kill(1),
        });
    }
    let code = loop {
        match child.process.wait(Some(Duration::from_millis(100))) {
            Ok(Some(code)) => break code,
            Ok(None) => {}
            Err(_) => break 1,
        }
        if released.load(Ordering::SeqCst) {
            guard.release();
        }
    };
    ExitCode::from(code.min(255) as u8)
}

fn spawn(plan: &StartPlan, ssh: &Path) -> std::io::Result<process::Suspended> {
    let shell = detect::kind(&plan.program);
    let mut environment = env::build(std::env::vars_os(), plan.proxy_port);
    commands::refresh(&mut environment);
    attach(&mut environment, ssh, plan.later.as_deref());
    match shell {
        Some(shell) => shell::finish_env(shell, &mut environment, &plan.extra),
        None => env::overlay(&mut environment, &plan.extra),
    }
    links::set_browser(&mut environment, &std::env::current_exe()?);
    // SAFETY: 桌面端复制给本进程的句柄，计划只收一次
    let job = unsafe { process::Job::from_shared(plan.job) };
    process::spawn_suspended(
        &plan.program,
        &plan.args,
        plan.raw.as_deref(),
        &environment,
        plan.cwd.as_deref(),
        Some(&job),
    )
}
