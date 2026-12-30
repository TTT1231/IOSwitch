//! `cli/claude/claude.exe`：也是 ioswitch.exe 的副本。换成默认账号的数据，不读用户原来的 `.claude`；
//! Claude Code 的设置里写了别的代理时，加上参数让它走档案，再启动用户原来的 claude。
//! VS Code 的 Claude 插件也从这里启动。参数怎么算见 `ioswitch_terminal::claude`。

use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
    process::ExitCode,
};

use ioswitch_terminal::{
    account::Tool,
    claude::{self, Home, NAME},
    direct,
    env::{self, profile_port, targets},
    vscode,
};

use crate::{
    account,
    ssh::{start, variable},
};

pub fn invoked() -> bool {
    std::env::current_exe().is_ok_and(|exe| {
        exe.file_stem()
            .is_some_and(|name| name.eq_ignore_ascii_case(NAME))
    })
}

pub fn run(args: Vec<OsString>) -> ExitCode {
    match launch(args) {
        Ok(0) => ExitCode::SUCCESS,
        Ok(code) => std::process::exit(code),
        Err(message) => {
            eprintln!("IOSwitch：{message}");
            ExitCode::from(1)
        }
    }
}

fn launch(mut args: Vec<OsString>) -> Result<i32, String> {
    let own = std::env::current_exe().map_err(|error| error.to_string())?;
    let home = std::env::var_os("USERPROFILE").unwrap_or_default();
    let program = match plugin(&args) {
        Some(program) => {
            args.remove(0);
            program
        }
        None => Tool::Claude
            .installed()
            .or_else(|| {
                claude::find(
                    &std::env::var_os("PATH").unwrap_or_default(),
                    &home,
                    own.parent().unwrap_or(Path::new(".")),
                )
            })
            .ok_or("没有找到 claude")?,
    };
    let first = args.first().map(|arg| arg.to_string_lossy());
    if !first.is_some_and(|arg| direct::HARMLESS.contains(&&*arg)) {
        supervised(&home)?;
    }
    let account = account::ask(Tool::Claude)?;
    account::begin(Tool::Claude, &account);
    // 项目的配置从哪里读
    let mut project = std::env::current_dir().unwrap_or_default();
    let mut root = None;
    if claude::at_home(&project, Path::new(&home)) {
        match claude::home_plan(&args) {
            Home::Here => {
                project = claude::root(&account.dir);
                std::fs::create_dir_all(&project).map_err(|error| error.to_string())?;
                root = Some(project.clone());
                // 会话中途转到后台时也会启动后台服务
                // SAFETY: 这时还没有别的线程
                unsafe { std::env::set_var(claude::NO_BACKGROUND, "1") };
            }
            Home::Elsewhere => {
                std::env::set_current_dir(&account.dir).map_err(|error| error.to_string())?;
                project = account.dir.clone();
            }
            Home::Refused => {
                return Err("用户目录里不能开后台会话和远程控制，先进到项目文件夹".into());
            }
        }
    }
    // 用户在这个终端里去掉了代理时，和别的程序一样不管
    let mut args = match port() {
        Some(port) if other_proxy(&args, &account.dir, &project) => with_profile(args, port),
        _ => args,
    };
    if let Some(root) = root {
        args.splice(0..0, [claude::ROOT.into(), root.into()]);
    }
    start(&program, &args)
}

/// `ioswitch -c` 打开前不看节点适不适合 Claude，停止档案、IP 变了也不关，所以不让用。
/// VS Code 看第一次从哪里打开的，之后的窗口都在那一个里
fn supervised(home: &OsStr) -> Result<(), String> {
    let vscode = !variable(vscode::INSIDE).is_empty();
    match vscode::opened(&vscode::data(home)).filter(|_| vscode) {
        Some(opened) if opened.plain => Err(
            "这个 VS Code 是从 ioswitch -c 打开的，用不了 Claude Code。全部关掉，再从受管终端敲 code".into(),
        ),
        None if !variable(env::CONNECTION).is_empty() => {
            Err("这里用不了 claude。执行 ioswitch -c --managed 打开受管终端，再敲 claude".into())
        }
        _ => Ok(()),
    }
}

/// VS Code 的插件把它自带的 Claude Code 放在第一个参数
fn plugin(args: &[OsString]) -> Option<PathBuf> {
    let program = PathBuf::from(args.first()?);
    let inside = !variable(vscode::INSIDE).is_empty();
    (inside && program.is_absolute() && program.is_file()).then_some(program)
}

/// VS Code 的设置能改插件的代理变量，在里面以打开它时的为准
fn port() -> Option<u16> {
    let own = profile_port(&variable("http_proxy"));
    if variable(vscode::INSIDE).is_empty() {
        return own;
    }
    let home = std::env::var_os("USERPROFILE").unwrap_or_default();
    let port = vscode::opened(&vscode::data(&home)).map(|opened| opened.port);
    if let Some(port) = port.filter(|port| Some(*port) != own) {
        for (name, value) in targets(port) {
            // SAFETY: 这时还没有别的线程
            unsafe { std::env::set_var(name, value) };
        }
    }
    port.or(own)
}

/// 设置文件或命令里给的设置提到了代理
fn other_proxy(args: &[OsString], config: &Path, project: &Path) -> bool {
    let read = |path: &Path| std::fs::read_to_string(path).unwrap_or_default();
    claude::settings(config, project)
        .iter()
        .any(|file| claude::mentions_proxy(&read(file)))
        || args.iter().any(|arg| {
            let text = arg.to_string_lossy();
            let file = text.strip_prefix("--settings=").unwrap_or(&text);
            claude::mentions_proxy(&text)
                || (file.ends_with(".json") && claude::mentions_proxy(&read(Path::new(file))))
        })
}

fn with_profile(args: Vec<OsString>, port: u16) -> Vec<OsString> {
    if claude::unsupported(&args) {
        eprintln!(
            "IOSwitch：Claude Code 的 settings.json 里写了代理，这条命令会用它，不走档案。要走档案请删掉 env 里的代理"
        );
        return args;
    }
    claude::plan(&args, port, |file| std::fs::read_to_string(file).ok()).unwrap_or(args)
}
