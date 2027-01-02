//! `ioswitch -c` 和 `ioswitch -c --managed`。
//!
//! 普通连接：在当前窗口创建子 Shell，只给它和它的子进程配代理。启动期间用临时作业兜底，
//! 子 Shell 的启动脚本复核通过、桌面端确认档案没变后才放行，放行后作业不再结束任何进程，
//! 桌面端也不持有它，切档时子 Shell 照常保留。
//! 受管连接：请桌面端按设置另开受管终端，只转告桌面端最终确认的结果。

use std::{
    io,
    os::windows::io::AsHandle,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::mpsc::{self, RecvTimeoutError},
    time::{Duration, Instant},
};

use ioswitch_terminal::{
    check, direct,
    env::{self, Fit},
    fence::{Fence, Problem, Watch},
    links,
    pipe::{self, Listener, Wait},
    process::{self, Job, Process, Suspended},
    protocol::{self, Connected, Launch, LaunchReply, Mode, Prepared, Reply, Request, Stage},
    shell::{self, Context, PLAIN_BADGE},
};

use crate::{
    client::{self, Desktop},
    ctrl, detect, open,
    ssh::{attach, shims},
};

/// 用户启动脚本的最长执行时间。只回收卡住的启动，不靠它挡住提前出现的提示符
const SCRIPT_TIMEOUT: Duration = Duration::from_secs(120);
/// 桌面端核对出口的等待上限。节点不通时要等请求超时，再重试一次
const PREPARE_TIMEOUT: Duration = Duration::from_secs(60);
/// 核对出口这么久还没完，就说明在等什么
const PREPARE_HINT: Duration = Duration::from_secs(2);
/// 断网保护不管用时，告诉桌面端最多等多久
const REPORT: Duration = Duration::from_secs(2);
/// 受管终端从打开窗口到最终确认的等待上限
const MANAGED_TIMEOUT: Duration = Duration::from_secs(240);

fn fail(message: &str) -> ExitCode {
    eprintln!("{message}");
    ExitCode::from(1)
}

fn already(status: &protocol::Status) -> ExitCode {
    if status.caller_managed {
        eprintln!("当前终端已受管，不再启动子 Shell");
    } else if let Some(profile) = &status.profile {
        eprintln!(
            "当前终端已连接 IOSwitch · {} · 节点 {}",
            profile.name, profile.node
        );
    }
    ExitCode::SUCCESS
}

pub fn managed() -> ExitCode {
    let detected = detect::parent_shell();
    let desktop = match client::open() {
        Ok(desktop) => desktop,
        Err(error) => return fail(&error.message()),
    };
    let Ok(cwd) = std::env::current_dir() else {
        return fail("当前目录已不存在，换个目录再试");
    };
    let request = Request::Connect {
        mode: Mode::Managed,
        shell: detected.shell,
        cwd,
        connection: std::env::var(env::CONNECTION).ok(),
    };
    match desktop.ask(&request, Wait::up_to(MANAGED_TIMEOUT)) {
        Ok(Reply::Connected(Connected { profile, node })) => {
            eprintln!("已打开受管终端 · {profile} · 节点 {node}");
            ExitCode::SUCCESS
        }
        Ok(Reply::Failed(failure)) => fail(&failure.message),
        Ok(_) => fail(client::INVALID_REPLY),
        Err(error) => fail(&error.message()),
    }
}

pub fn plain() -> ExitCode {
    let detected = detect::parent_shell();
    let desktop = match client::open() {
        Ok(desktop) => desktop,
        Err(error) => return fail(&error.message()),
    };
    let Ok(cwd) = std::env::current_dir() else {
        return fail("当前目录已不存在，换个目录再试");
    };
    let request = Request::Connect {
        mode: Mode::Plain,
        shell: detected.shell,
        cwd: cwd.clone(),
        connection: std::env::var(env::CONNECTION).ok(),
    };
    let (answered, waiting) = mpsc::channel::<()>();
    std::thread::spawn(move || {
        if waiting.recv_timeout(PREPARE_HINT) == Err(RecvTimeoutError::Timeout) {
            eprintln!("正在确认节点的 IP，请稍候");
        }
    });
    let reply = desktop.ask(&request, Wait::up_to(PREPARE_TIMEOUT));
    drop(answered);
    let prepared = match reply {
        Ok(Reply::Prepared(prepared)) => prepared,
        Ok(Reply::Already(status)) => return already(&status),
        Ok(Reply::Failed(failure)) => return fail(&failure.message),
        Ok(_) => return fail(client::INVALID_REPLY),
        Err(error) => return fail(&error.message()),
    };
    if detected.guessed {
        eprintln!("没有认出当前的 Shell，改用 Cmd");
    }
    let own = env::assess(
        &env::proxy_entries(std::env::vars_os()),
        prepared.proxy_port,
    );
    match own.fit {
        Fit::Matched => eprintln!("代理配置已匹配"),
        Fit::Partial | Fit::Conflict => {
            eprintln!("当前终端的代理设置和档案不一致，只在新环境中调整：");
            for issue in &own.issues {
                eprintln!("  {}", issue.describe());
            }
        }
        Fit::Unset => {}
    }
    match start(&desktop, &detected, &prepared, &cwd) {
        Ok(code) => {
            eprintln!("已退出代理环境");
            std::process::exit(code as i32)
        }
        Err(message) => {
            desktop.tell(&Request::Cancel);
            fail(&message)
        }
    }
}

/// 断网保护不管用的事告诉桌面端，由它写进日志。桌面端不在就算了
fn tell_unfenced(problem: &Problem, opened: bool) {
    if let Ok(desktop) = client::open() {
        let why = problem.into();
        // 等它收到再走：它要先看这个进程是谁
        let _ = desktop.ask(&Request::Unfenced { why, opened }, Wait::up_to(REPORT));
    }
}

/// 启动子 Shell 并等它退出，返回它的退出码。放行前的任何失败都先结束本次子树
fn start(
    desktop: &Desktop,
    detected: &detect::Detected,
    prepared: &Prepared,
    cwd: &Path,
) -> Result<u32, String> {
    let check = std::env::current_exe().map_err(|error| error.to_string())?;
    let mut fence = Fence::new(&check);
    // 测试构建可以缩短试连的间隔，单位毫秒
    if cfg!(debug_assertions)
        && let Ok(text) = std::env::var("IOSWITCH_PROBE_EVERY")
        && let Ok(pace) = text.parse().map(Duration::from_millis)
    {
        fence = fence.paced(pace, pace);
    }
    fence.verify().map_err(|problem| {
        tell_unfenced(&problem, false);
        format!("没有连接：{}", problem.message())
    })?;
    let ticket = protocol::ticket();
    if ticket.is_empty() {
        return Err("无法生成随机数".into());
    }
    let report = pipe::launch_name(&ticket).map_err(|error| error.to_string())?;
    let listener = Listener::bind(&report).map_err(|error| error.to_string())?;
    let temp = std::env::temp_dir();
    let launch = shell::launch(
        detected.shell,
        &Context {
            port: prepared.proxy_port,
            check: &check,
            report: &report,
            ticket: &ticket,
            badge: PLAIN_BADGE,
            cwd: Some(cwd),
            zone: prepared.timezone.as_deref(),
            language: prepared.language.as_deref(),
            codex: Some(&prepared.codex),
            claude: Some(&prepared.claude),
            later: prepared.later.as_deref(),
            temp: &temp,
        },
    );
    let rc = launch.rc.as_ref().map(|(path, _)| path.clone());
    let _cleanup = Cleanup(rc.clone());
    if let Some((path, text)) = &launch.rc {
        std::fs::write(path, text).map_err(|error| error.to_string())?;
    }
    let mut environment = env::build(std::env::vars_os(), prepared.proxy_port);
    attach(&mut environment, &shims()?, prepared.later.as_deref());
    environment.push((env::CONNECTION.into(), prepared.marker.clone().into()));
    shell::finish_env(detected.shell, &mut environment, &launch.extra);
    links::set_browser(&mut environment, &check);

    let job = Job::new().map_err(|error| error.to_string())?;
    let marker = prepared.marker.clone();
    // 拦不了也照常连接，进入时已经提醒登录账号用受管终端
    let open = move |url| {
        let marker = marker.clone();
        std::thread::spawn(move || {
            if let Err(message) = open::hand_over(url, Some(marker)) {
                eprintln!("{message}");
            }
        });
    };
    let _links = links::watch_shell(job.as_handle(), open, |_, tool| {
        eprintln!("{}", direct::message(tool.name()));
    });
    let guard = ctrl::guard();
    guard.watch_job(job.raw());
    let mut child = process::spawn_suspended(
        &detected.program,
        &launch.args,
        launch.raw.as_deref(),
        &environment,
        Some(cwd),
        // 后代也留在作业里，才能拦下它们打开的浏览器
        Some(&job),
    )
    .map_err(|error| format!("打不开 {}：{error}", detected.program.display()))?;
    if !child.process.in_job(job.as_handle()).unwrap_or(false) {
        return Err("无法管理子 Shell".into());
    }
    if guard.cancelled() {
        return Err("已取消".into());
    }
    child.resume().map_err(|error| error.to_string())?;
    if let Err(message) = serve(
        &listener, &child, &job, &ticket, prepared, desktop, &guard, &check,
    ) {
        job.terminate(1);
        return Err(message);
    }
    drop(listener);
    let mut watch = Watch::new(fence);
    let code = loop {
        let exit = child.process.wait(Some(Duration::from_secs(1)));
        if let Some(code) = exit.map_err(|error| error.to_string())? {
            break code;
        }
        if let Some(problem) = watch.poll() {
            job.terminate(1);
            tell_unfenced(&problem, true);
            return Err(format!(
                "断网保护失效，已关闭代理环境：{}",
                problem.message()
            ));
        }
    };
    drop(guard);
    Ok(code)
}

struct Cleanup(Option<PathBuf>);

impl Drop for Cleanup {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// 等子 Shell 里的检查程序报告。只接受本次作业里的 ioswitch.exe
#[allow(clippy::too_many_arguments)]
fn serve(
    listener: &Listener,
    child: &Suspended,
    job: &Job,
    ticket: &str,
    prepared: &Prepared,
    desktop: &Desktop,
    guard: &ctrl::Guard,
    check: &Path,
) -> Result<(), String> {
    let deadline = Instant::now() + SCRIPT_TIMEOUT;
    let stop = || guard.cancelled() || !child.process.alive();
    loop {
        let pipe = listener
            .accept(Wait::until(deadline).or_cancel(&stop))
            .map_err(|error| match error.kind() {
                _ if guard.cancelled() => "已取消，没有连接".to_string(),
                io::ErrorKind::Interrupted => "子 Shell 在完成检查前退出，没有连接".into(),
                io::ErrorKind::TimedOut => "启动脚本执行太久，没有连接".into(),
                _ => error.to_string(),
            })?;
        // 普通连接不要求受管，只核对程序和请求编号
        let trusted = pipe
            .client_pid()
            .and_then(Process::open_query)
            .is_ok_and(|peer| {
                peer.image()
                    .is_ok_and(|image| process::same_file(&image, check))
            });
        if !trusted {
            continue;
        }
        let Ok(Launch::Check {
            ticket: reported,
            stage,
            env,
            ..
        }) = pipe.receive::<Launch>(Wait::up_to(Duration::from_secs(10)).or_cancel(&stop))
        else {
            continue;
        };
        if reported != ticket {
            let _ = pipe.send(&LaunchReply::Deny {
                message: check::EXPIRED.into(),
            });
            continue;
        }
        let reply = check::review(stage, &env, prepared.proxy_port);
        if stage == Stage::Profile {
            let _ = pipe.send(&reply);
            continue;
        }
        // 原因由本进程打印，检查程序只需知道不放行
        let deny = || {
            let _ = pipe.send(&LaunchReply::Deny {
                message: String::new(),
            });
        };
        if let LaunchReply::Deny { message } = reply {
            deny();
            return Err(message);
        }
        let connected = match desktop.ask(&Request::Commit, Wait::up_to(Duration::from_secs(15))) {
            Ok(Reply::Connected(connected)) => connected,
            Ok(Reply::Failed(failure)) => {
                deny();
                return Err(failure.message);
            }
            Ok(_) => return Err(client::INVALID_REPLY.into()),
            Err(error) => return Err(error.message()),
        };
        job.release()
            .map_err(|error| format!("无法放行子 Shell：{error}"))?;
        guard.release();
        eprintln!(
            "已连接 IOSwitch · {} · 节点 {}\n\n\
             警告  请勿手动或通过启动脚本更改代理设置，否则请求可能改走其他代理。\n\
             当前终端未受管。代理失效时，请求会失败；不走代理的程序连不上网。\n\
             在这个窗口里按 Ctrl 点链接会用日常浏览器打开，泄露真实 IP，登录账号请用 ioswitch -c --managed\n\
             切换档案后仍保留原代理地址。原 Shell 临时定义的函数和别名不会带进来。输入 exit 返回原终端。\n",
            connected.profile, connected.node
        );
        let _ = pipe.send(&LaunchReply::Continue { notes: vec![] });
        return Ok(());
    }
}
