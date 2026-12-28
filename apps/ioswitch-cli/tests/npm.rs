//! `cli/codex` 和 `cli/agy`：真实的 ioswitch.exe 副本启动假的 codex 和 agy，看它们收到什么
#![cfg(windows)]

use std::{os::windows::process::CommandExt, process::Command};

use clean_env as _;
use desktop::Desktop;
use ioswitch_terminal::{
    account::{Account, Tool},
    protocol::{self, Code, Failure, Reply, Request},
};

#[path = "support/desktop.rs"]
mod desktop;

const NO_WINDOW: u32 = 0x0800_0000;

/// 扮演桌面端：每次都用这个目录里的账号，没给目录的就是没有默认账号
fn answering(dir: Option<std::path::PathBuf>) -> Desktop {
    Desktop::new(move |request| {
        let account = |id: &str| Account {
            id: id.into(),
            name: "一号".into(),
            dir: dir.clone().unwrap_or_default(),
        };
        Some(match request {
            Request::Account { pinned, .. } if dir.is_some() => Reply::Account {
                account: account(pinned.as_deref().unwrap_or("a")),
                changed: pinned.is_none(),
            },
            Request::Accounts { .. } => Reply::Accounts {
                accounts: vec![(Tool::Codex, account("a"))],
            },
            _ => Reply::Failed(Failure::new(Code::NoAccount, "没有默认的 Gemini 账号")),
        })
    })
}

/// 包装程序找得到扮演的桌面端
fn ask<'a>(command: &'a mut Command, desktop: &Desktop) -> &'a mut Command {
    command
        .env("IOSWITCH_PIPE", &desktop.name)
        .env("IOSWITCH_DESKTOP", std::env::current_exe().unwrap())
        .env_remove("IOSWITCH_CONNECTION")
        .env_remove("IOSWITCH_CODEX_ACCOUNT")
        .env_remove("IOSWITCH_AGY_ACCOUNT")
}

#[test]
fn codex_gets_a_powershell_its_sandbox_can_start() {
    let root = std::env::temp_dir().join(format!("ioswitch codex 测试 {}", protocol::ticket()));
    let write = |file: &str, text: &str| {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write("npm/codex.cmd", "@exit /b 9\r\n");
    write(
        "npm/node_modules/@openai/codex/bin/codex.js",
        "console.log(JSON.stringify([process.env.PATH.split(';')[0], process.env.CODEX_HOME, ...process.argv.slice(2)])); process.exitCode = 3;",
    );
    write("WindowsApps/pwsh.exe", "");
    write("good/pwsh.exe", "");
    let made = Command::new(env!("CARGO_BIN_EXE_ioswitch"))
        .arg("__shims")
        .arg(root.join(r"cli\ssh"))
        .status()
        .unwrap();
    assert!(made.success());
    let own = root.join(r"cli\codex");
    let home = root.join(".codex");
    let desktop = answering(Some(home.clone()));
    let run = |dirs: &[&str]| -> Vec<String> {
        let rest = std::env::var_os("PATH").unwrap_or_default();
        let dirs = dirs.iter().map(|dir| root.join(dir));
        let path = std::env::join_paths(dirs.chain(std::env::split_paths(&rest)));
        let args = ["exec", "两行\n和 \"引号\""];
        let output = ask(&mut Command::new(own.join("codex.exe")), &desktop)
            .args(args)
            .env("PATH", path.unwrap())
            .env("CODEX_HOME", root.join("opened"))
            // 不去找电脑上 ChatGPT 自带的
            .env("USERPROFILE", root.join("home"))
            .creation_flags(NO_WINDOW)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(3), "{output:?}");
        let mut got: Vec<String> = serde_json::from_slice(&output.stdout).unwrap();
        let first = got.remove(0);
        assert_eq!(got.remove(0), home.to_string_lossy());
        assert_eq!(got, args);
        assert!(String::from_utf8_lossy(&output.stderr).contains("现在用的是 一号"));
        vec![first]
    };
    let show = |dir: &str| vec![root.join(dir).to_string_lossy().into_owned()];
    assert_eq!(
        run(&[r"cli\codex", "WindowsApps", "npm", "good"]),
        show("good")
    );
    // 本来就能用的不改
    let same = run(&[r"cli\codex", "good", "WindowsApps", "npm"]);
    assert_eq!(same, show(r"cli\codex"));
    let _ = std::fs::remove_dir_all(root);
}

/// `cli/agy`：替用户加上默认账号的数据目录，登录存成文件，参数和退出码原样。账号不在时说清楚，不启动
#[test]
fn agy_uses_the_default_account() {
    let root = std::env::temp_dir().join(format!("ioswitch agy 测试 {}", protocol::ticket()));
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    // 前面多出来的参数 Cmd 不管，命令行能原样显示
    let cmd = std::env::var_os("ComSpec").unwrap();
    std::fs::copy(cmd, bin.join("agy.exe")).unwrap();
    let made = Command::new(env!("CARGO_BIN_EXE_ioswitch"))
        .arg("__shims")
        .arg(root.join(r"cli\ssh"))
        .status()
        .unwrap();
    assert!(made.success());
    let own = root.join(r"cli\agy");
    let run = |home: Option<&str>, dirs: &[&std::path::Path]| {
        let desktop = answering(home.map(|home| root.join(home)));
        ask(&mut Command::new(own.join("agy.exe")), &desktop)
            .args([
                "/d",
                "/c",
                "echo %CMDCMDLINE%[%AGY_CLI_FORCE_FILE_TOKEN_STORAGE%]& exit 3",
            ])
            .env("PATH", std::env::join_paths(dirs).unwrap())
            .env("LOCALAPPDATA", root.join("local"))
            .env("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "false")
            .creation_flags(NO_WINDOW)
            .output()
            .unwrap()
    };
    let both = [&*own, &*bin];
    let output = run(Some(r"a\.gemini"), &both);
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let shown = String::from_utf8_lossy(&output.stdout).into_owned();
    let (data, user) = (shown.find("--gemini_dir="), shown.find("/d /c"));
    assert!(data.is_some() && data < user, "没有放在前面：{shown}");
    assert!(shown.contains(r"\a\.gemini"), "{shown}");
    assert!(shown.contains("[true]"), "{shown}");
    let output = run(None, &both);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let shown = String::from_utf8_lossy(&output.stderr);
    assert!(shown.contains("没有默认的 Gemini 账号"), "{shown}");
    assert!(output.stdout.is_empty());
    let output = run(Some("a"), &both[..1]);
    assert!(String::from_utf8_lossy(&output.stderr).contains("没有找到 agy"));
    let _ = std::fs::remove_dir_all(root);
}

/// `cli/code`：用单独的数据目录和档案代理启动用户的 VS Code，设置第一次复制过来。
/// 换过线路、上一个还开着时说清楚，不把新窗口交给它
#[test]
fn code_opens_a_separate_vscode() {
    let root = std::env::temp_dir().join(format!("ioswitch code 测试 {}", protocol::ticket()));
    let bin = root.join(r"Microsoft VS Code\bin");
    let usual = root.join(r"roaming\Code\User");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&usual).unwrap();
    std::fs::write(usual.join("settings.json"), "{\"a\": 1 // 注释\n}").unwrap();
    std::fs::write(bin.join("code.cmd"), "@echo %*\r\n@exit /b 3\r\n").unwrap();
    // 当作开着的 VS Code，按文件名认
    let program = root.join(r"Microsoft VS Code\Code.exe");
    std::fs::copy(std::env::var_os("ComSpec").unwrap(), &program).unwrap();
    let made = Command::new(env!("CARGO_BIN_EXE_ioswitch"))
        .arg("__shims")
        .arg(root.join(r"cli\ssh"))
        .status()
        .unwrap();
    assert!(made.success());
    let own = root.join(r"cli\code");
    let desktop = answering(Some(root.join("a")));
    let run = |port: u16, args: &[&str]| {
        let output = ask(&mut Command::new(own.join("code.exe")), &desktop)
            .args(args)
            .env("PATH", std::env::join_paths([&own, &bin]).unwrap())
            .env("USERPROFILE", &root)
            .env("APPDATA", root.join("roaming"))
            .env("LOCALAPPDATA", root.join("local"))
            .env("http_proxy", format!("http://127.0.0.1:{port}"))
            .env("IOSWITCH_NODE", "US01")
            .creation_flags(NO_WINDOW)
            .output()
            .unwrap();
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        (
            output.status.code(),
            text(&output.stdout),
            text(&output.stderr),
        )
    };
    let data = root.join(r".ioswitch\vscode");
    let (code, shown, error) = run(7890, &[".", "--wait"]);
    assert_eq!(code, Some(3), "{error}");
    let at = |part: &str| {
        shown
            .find(part)
            .unwrap_or_else(|| panic!("没有 {part}：{shown}"))
    };
    assert!(at("--user-data-dir=") < at("--proxy-server=http://127.0.0.1:7890"));
    assert!(at("--proxy-server") < at("--wait"));
    let settings = std::fs::read_to_string(data.join(r"User\settings.json")).unwrap();
    assert!(settings.contains("\"a\": 1 // 注释"), "{settings}");
    assert!(settings.contains("\"US01 ${dirty}"), "{settings}");

    // 指定了数据目录的原样启动
    let (_, shown, _) = run(7890, &["--user-data-dir", "x"]);
    assert_eq!(shown.trim(), "--user-data-dir x");

    let mut opened = Command::new(&program)
        .args(["/d", "/k"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .creation_flags(NO_WINDOW)
        .spawn()
        .unwrap();
    std::fs::write(data.join("code.lock"), opened.id().to_string()).unwrap();
    assert_eq!(run(7890, &["."]).0, Some(3), "同一条线路的交给已经开着的");
    let (code, shown, error) = run(7891, &["."]);
    assert_eq!(code, Some(1), "{shown}");
    assert!(error.contains("请先关掉它再试"), "{error}");
    opened.kill().unwrap();
    opened.wait().unwrap();
    // 关掉以后留下的文件不算
    assert_eq!(run(7891, &["."]).0, Some(3));
    let _ = std::fs::remove_dir_all(root);
}
