//! `ioswitch`：IOSwitch 的命令行。和桌面端同版安装，不另存档案，也不启动内核。
//! 帮助、版本和状态写标准输出，错误和提醒写标准错误，不混进业务命令的输出。

mod account;
mod agy;
mod args;
mod check;
mod claude;
mod client;
mod close;
mod codex;
mod connect;
mod ctrl;
mod curl;
mod detect;
mod helper;
mod log;
mod open;
mod path;
mod ssh;
mod status;
mod vscode;

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::ExitCode,
    time::Duration,
};

use args::Command;
#[cfg(test)]
use clean_env as _;
use ioswitch_terminal::{
    collector, cowork, direct, env,
    erase::{self, Left},
    fence,
    pipe::Wait,
    process::{self, Refused},
    protocol::{Reply, Request},
    webrtc::Policy,
};

/// 桌面端的日志，自己崩溃时也写进去。测试构建只用指定的位置，不碰用户的
fn logs() -> Option<PathBuf> {
    if cfg!(debug_assertions) {
        return std::env::var_os("IOSWITCH_LOGS").map(PathBuf::from);
    }
    let local = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
    Some(local.join(r"com.ioswitch.desktop\logs"))
}

fn main() -> ExitCode {
    if let Some(logs) = logs() {
        ioswitch_log::watch_tool(logs, "cli");
    }
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if let Some(name) = ssh::invoked() {
        return ssh::run(name, &args);
    }
    if claude::invoked() {
        return claude::run(args);
    }
    if codex::invoked() {
        return codex::run(args);
    }
    if agy::invoked() {
        return agy::run(args);
    }
    if vscode::invoked() {
        return vscode::run(args);
    }
    if curl::invoked() {
        return curl::run(args);
    }
    // 内部入口：窗口助手、脚本后的检查、断网保护、安装维护（PATH、关掉开着的程序）。不出现在帮助里
    match args.first().and_then(|arg| arg.to_str()) {
        Some("__helper") => return helper::run(&args[1..]),
        Some("__check") => return check::run(&args[1..]),
        Some(fence::COMMAND) => return fence_run(&args[1..]),
        // 计划任务以系统身份运行装在 Program Files 里的那份，见 `collector`
        Some(collector::COMMAND) if args.len() == 2 => {
            let done = collector::run(&args[1].to_string_lossy());
            return ExitCode::from(u8::from(done.is_err()));
        }
        Some("__path") => return path::run(&args[1..]),
        // 给测试用：真的崩溃一次
        #[cfg(debug_assertions)]
        Some("__crash") => match args.get(1).and_then(|how| how.to_str()) {
            Some("panic") => panic!("crashed on purpose"),
            // SAFETY: 就是要崩溃
            _ => unsafe {
                std::ptr::read_volatile(std::hint::black_box(8 as *const u8));
                unreachable!()
            },
        },
        Some(direct::COMMAND) if args.len() == 3 => {
            let pid = args[1].to_str().and_then(|pid| pid.parse().ok());
            let done = pid.map(|pid| direct::say(pid, &args[2].to_string_lossy()));
            return ExitCode::from(u8::from(!matches!(done, Some(Ok(())))));
        }
        Some("__close") => return close::run(&args[1..]),
        Some(erase::COMMAND) if args.len() == 3 => {
            // 虚拟机关掉后一分钟内还占着文件
            const WAIT: Duration = Duration::from_secs(90);
            let places: Vec<_> = [cowork::store(), cowork::own()]
                .into_iter()
                .flatten()
                .collect();
            let (home, profiles) = (Path::new(&args[1]), Path::new(&args[2]));
            return ExitCode::from(match erase::everything(home, profiles, &places, WAIT) {
                Ok(()) => 0,
                Err(Left::Accounts) => 1,
                Err(Left::Machines) => 2,
            });
        }
        // 构建时生成 cli/ssh 和旁边的 cli/claude、cli/codex、cli/agy、cli/code、cli/powershell
        Some("__shims") if args.len() == 2 => {
            return match ssh::install(std::path::Path::new(&args[1])) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("{error}");
                    ExitCode::from(1)
                }
            };
        }
        Some("__cleanup") => {
            let own: Vec<_> = args[1..].iter().filter_map(|arg| arg.to_str()).collect();
            return match cleanup(&own) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => ExitCode::from(1),
            };
        }
        // 终端里的程序按 BROWSER 变量调用：ioswitch.exe <网址>
        Some(url) if args.len() == 1 && open::accepts(url) => return open::run(url),
        _ => {}
    }
    match args::parse(&args) {
        Ok(Command::Help) => {
            println!("{}", args::HELP);
            ExitCode::SUCCESS
        }
        Ok(Command::Version) => {
            println!("ioswitch {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Ok(Command::Status) => status(),
        Ok(Command::Log) => log::run(&args[1..], logs().as_deref()),
        Ok(Command::Brief) => {
            println!("{}\n", args::BRIEF);
            status()
        }
        Ok(Command::Connect { managed: false }) => connect::plain(),
        Ok(Command::Connect { managed: true }) => connect::managed(),
        Err(message) => {
            eprintln!("ioswitch：{message}\n用法见 ioswitch -h");
            ExitCode::from(2)
        }
    }
}

/// 卸载时删掉断网保护、Claude防护的浏览器策略、采集组件和给 Chrome 写的 WebRTC 策略。合起来只请求一次管理员确认：
/// 提权的那个带着策略所属的用户，没写过策略时是 `-`，后面是采集组件所属的用户。
/// 还有程序要靠断网保护时留着规则：规则一删，它们就能直连外网
fn cleanup(own: &[&str]) -> Result<(), Refused> {
    let policy = Policy::default();
    if let [sid, user] = own {
        let collector = collector::remove(user);
        let rules = match close::needed() {
            Ok(false) => fence::remove(),
            Ok(true) => Err(std::io::Error::other("还有程序在用断网保护")),
            Err(error) => Err(error),
        };
        if *sid != "-" {
            policy.erase(sid)?;
        }
        return Ok(rules.and(collector)?);
    }
    let owned = policy.owned()?;
    let user = process::user_sid()?;
    let mut removed = true;
    if owned || fence::present() || collector::present_for(&user) {
        let args = format!("__cleanup {} {user}", if owned { &user } else { "-" });
        removed = process::run_elevated(&std::env::current_exe()?, &args)? == 0;
    }
    policy.disable()?;
    match removed {
        true => Ok(()),
        false => Err(std::io::Error::other("断网保护没有删掉").into()),
    }
}

/// 断网保护：`install` 自己请求管理员确认，已经装好的不再确认，加上 `claude` 连「Claude防护」也一起装，
/// 再加上 `collector <用户的 SID>` 连采集组件也一起装，不写是谁就是当前用户；后面可以跟信任的设备。
/// `claude on|off` 单独开关「Claude防护」；`trust`、`distrust` 改一台设备；`probe` 由带标记的本程序执行，结果看退出码
fn fence_run(args: &[OsString]) -> ExitCode {
    let exe = std::env::current_exe().unwrap_or_default();
    let args: Vec<_> = args.iter().filter_map(|arg| arg.to_str()).collect();
    let done = match &args[..] {
        ["install", "claude", rest @ ..] => install(&exe, true, rest),
        ["install", rest @ ..] => install(&exe, false, rest),
        ["trust", net] => net
            .parse()
            .is_ok_and(|net| fence::set_trusted(net, true).is_ok()),
        ["distrust", net] => net
            .parse()
            .is_ok_and(|net| fence::set_trusted(net, false).is_ok()),
        ["claude", "on"] => fence::request_block_claude(&exe, true).is_ok(),
        ["claude", "off"] => fence::request_block_claude(&exe, false).is_ok(),
        ["probe"] => std::process::exit(fence::attempt() as i32),
        _ => false,
    };
    ExitCode::from(u8::from(!done))
}

fn install(exe: &Path, claude: bool, rest: &[&str]) -> bool {
    let (collect, nets) = match rest {
        [collector::WORD, sid, nets @ ..] if sid.starts_with("S-") => (Some((*sid).into()), nets),
        [collector::WORD, nets @ ..] => (process::user_sid().ok(), nets),
        nets => (None, nets),
    };
    let nets: Result<Vec<_>, _> = nets.iter().map(|net| net.parse()).collect();
    nets.is_ok_and(|nets| fence::request_install(exe, claude, collect.as_deref(), &nets).is_ok())
}

fn status() -> ExitCode {
    let rendered = match client::open().and_then(|desktop| {
        desktop.ask(
            &Request::Status {
                connection: std::env::var(env::CONNECTION).ok(),
            },
            Wait::up_to(Duration::from_secs(10)),
        )
    }) {
        Ok(Reply::Status(status)) => {
            let local = status
                .profile
                .as_ref()
                .and_then(|profile| profile.proxy_port)
                .map(|port| env::assess(&env::proxy_entries(std::env::vars_os()), port));
            status::render(&status, local.as_ref())
        }
        Ok(Reply::Failed(failure)) => status::unavailable(&failure.message),
        Ok(_) => status::unavailable(client::INVALID_REPLY),
        Err(error) => status::unavailable(&error.message()),
    };
    print!("{}", rendered.stdout);
    for hint in &rendered.hints {
        eprintln!("{hint}");
    }
    if rendered.ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
