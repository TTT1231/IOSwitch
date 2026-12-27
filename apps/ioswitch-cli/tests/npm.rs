//! `cli/codex` 和 `cli/agy`：真实的 ioswitch.exe 副本启动假的 codex 和 agy，看它们收到什么
#![cfg(windows)]

use std::{os::windows::process::CommandExt, process::Command};

use clean_env as _;
use ioswitch_terminal::protocol;

const NO_WINDOW: u32 = 0x0800_0000;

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
        "console.log(JSON.stringify([process.env.PATH.split(';')[0], ...process.argv.slice(2)])); process.exitCode = 3;",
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
    let run = |dirs: &[&str]| -> Vec<String> {
        let rest = std::env::var_os("PATH").unwrap_or_default();
        let dirs = dirs.iter().map(|dir| root.join(dir));
        let path = std::env::join_paths(dirs.chain(std::env::split_paths(&rest)));
        let args = ["exec", "两行\n和 \"引号\""];
        let output = Command::new(own.join("codex.exe"))
            .args(args)
            .env("PATH", path.unwrap())
            // 不去找电脑上 ChatGPT 自带的
            .env("USERPROFILE", root.join("home"))
            .creation_flags(NO_WINDOW)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(3), "{output:?}");
        let mut got: Vec<String> = serde_json::from_slice(&output.stdout).unwrap();
        let first = got.remove(0);
        assert_eq!(got, args);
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
        let mut command = Command::new(own.join("agy.exe"));
        command
            .args([
                "/d",
                "/c",
                "echo %CMDCMDLINE%[%AGY_CLI_FORCE_FILE_TOKEN_STORAGE%]& exit 3",
            ])
            .env("PATH", std::env::join_paths(dirs).unwrap())
            .env("LOCALAPPDATA", root.join("local"))
            .env("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "false")
            .env_remove("IOSWITCH_AGY")
            .creation_flags(NO_WINDOW);
        if let Some(home) = home {
            command.env("IOSWITCH_AGY", root.join(home));
        }
        command.output().unwrap()
    };
    let both = [&*own, &*bin];
    let output = run(Some("bin"), &both);
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let shown = String::from_utf8_lossy(&output.stdout).into_owned();
    let (data, user) = (shown.find("--gemini_dir="), shown.find("/d /c"));
    assert!(data.is_some() && data < user, "没有放在前面：{shown}");
    assert!(shown.contains(r"\bin\.gemini"), "{shown}");
    assert!(shown.contains("[true]"), "{shown}");
    // 没指定账号的，例如 Antigravity 的终端，什么都不加
    let output = run(None, &both);
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let shown = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        !shown.contains("gemini_dir") && shown.contains("[false]"),
        "{shown}"
    );
    // 目录没了，和放在一个文件下面、谁也建不出来的
    for home in ["gone", r"bin\agy.exe\none"] {
        let output = run(Some(home), &both);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let shown = String::from_utf8_lossy(&output.stderr);
        assert!(shown.contains("没有默认的 Gemini 账号"), "{shown}");
        assert!(output.stdout.is_empty() && !root.join("gone").exists());
    }
    let output = run(Some("bin"), &both[..1]);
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
    let run = |port: u16, args: &[&str]| {
        let output = Command::new(own.join("code.exe"))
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
