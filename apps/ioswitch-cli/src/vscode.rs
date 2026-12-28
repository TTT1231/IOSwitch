//! `cli/code/code.exe`：也是 ioswitch.exe 的副本。单独开一个走档案的 VS Code，
//! 为什么见 `ioswitch_terminal::vscode`。

use std::{ffi::OsString, path::Path, process::ExitCode};

use ioswitch_terminal::{
    account::{Account, STARTED, TERMINAL, Tool},
    commands,
    env::{self, profile_port},
    vscode::{self, NAME, Record},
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

fn launch(args: Vec<OsString>) -> Result<i32, String> {
    let own = std::env::current_exe().map_err(|error| error.to_string())?;
    let var = |name: &str| std::env::var_os(name).unwrap_or_default();
    let skip = own.parent().unwrap_or(Path::new("."));
    let program =
        vscode::find(&var("PATH"), &var("LOCALAPPDATA"), skip).ok_or("没有找到 VS Code")?;
    let home = var("USERPROFILE");
    let data = vscode::data(&home);
    let opened = vscode::opened(&data);
    let inside = opened.is_some() && !variable(vscode::INSIDE).is_empty();
    // 里面的终端跟着打开它时的账号
    let now = match &opened {
        Some(opened) if inside => opened.accounts.clone(),
        _ => account::defaults()?,
    };
    if vscode::untouched(&args) {
        use_accounts(&now, inside);
        return start(&program, &args);
    }
    let port = profile_port(&variable("http_proxy"))
        .ok_or("这个终端的代理被改过，没有打开 VS Code。请重新打开终端")?;
    if !data.is_absolute() {
        return Err("找不到用户目录，没有打开 VS Code".into());
    }
    if let Some(opened) = &opened {
        if opened.port != port {
            return Err("换线路前打开的 VS Code 还开着，请先关掉它再试".into());
        }
        let used = |tool: Tool| {
            let places = commands::Places {
                path: &var("PATH"),
                home: &home,
                local: &var("LOCALAPPDATA"),
            };
            // 从 `ioswitch -c` 打开的里面用不了 Claude Code
            if tool == Tool::Claude && opened.plain {
                return false;
            }
            vscode::plugged(tool, &home) || commands::find(tool.name(), &places, skip).is_some()
        };
        if !vscode::quiet(&args)
            && let Some(message) = differs(opened, &now, used)
        {
            return Err(message);
        }
        // 新窗口用的是这里的变量，不是它自己的
        use_accounts(&opened.accounts, true);
    } else {
        let next = Record {
            port,
            node: std::env::var(vscode::NODE).unwrap_or_else(|_| vscode::PLAIN.into()),
            accounts: now,
            plain: !variable(env::CONNECTION).is_empty(),
        };
        let usual = Path::new(&var("APPDATA")).join(r"Code\User");
        let integration = vscode::integration(&program);
        let claude = commands::cli_dir(&own)
            .unwrap_or_default()
            .join(r"claude\claude.exe");
        vscode::prepare(&data, &usual, &next, integration.as_deref(), &claude)
            .map_err(|error| format!("写不了 VS Code 的设置，没有打开：{error}"))?;
        let prompts = vscode::prompts(&next.node, &variable("PROMPT"), &variable("PROMPT_COMMAND"));
        for (name, value) in prompts {
            // SAFETY: 这时还没有别的线程
            unsafe { std::env::set_var(name, value) };
        }
        use_accounts(&next.accounts, true);
    }
    let mut all = vscode::args(&data, port).to_vec();
    all.extend(args);
    start(&program, &all)
}

/// 里面的插件和终端用这几个账号，不跟着现在的终端，也不跟着默认账号变
fn use_accounts(accounts: &[(Tool, Account)], inside: bool) {
    for (tool, account) in accounts {
        account::apply(*tool, account);
    }
    // SAFETY: 这时还没有别的线程
    unsafe {
        if inside {
            std::env::set_var(vscode::INSIDE, "1");
        }
        std::env::remove_var(TERMINAL);
        // 里面的终端也要直接敲
        std::env::remove_var(STARTED);
    }
}

/// 开着的 VS Code 用的不是现在的默认账号。两样都没装的不管
fn differs(
    opened: &Record,
    now: &[(Tool, Account)],
    used: impl Fn(Tool) -> bool,
) -> Option<String> {
    let (tool, next) = now.iter().find(|(tool, next)| {
        let old = opened.account(*tool).map_or("", |old| &old.id);
        old != next.id && used(*tool)
    })?;
    Some(match opened.account(*tool) {
        Some(old) if !old.id.is_empty() => {
            format!("VS Code 还在用 {}，全部关掉后再敲 code", old.name)
        }
        _ => format!("VS Code 还没用上 {}，全部关掉后再敲 code", next.name),
    })
}
