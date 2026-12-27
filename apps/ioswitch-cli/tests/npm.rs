//! `cli/codex` 和 `cli/gemini`：真实的 ioswitch.exe 副本启动假的 codex 和 gemini，看它们收到什么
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

/// `cli/gemini`：账号的目录在才启动用户原来的 gemini，参数和退出码原样。不在时说清楚，不启动
#[test]
fn gemini_runs_only_with_an_account() {
    let root = std::env::temp_dir().join(format!("ioswitch gemini 测试 {}", protocol::ticket()));
    let main = root.join(r"npm\node_modules\@google\gemini-cli\bundle\gemini.js");
    std::fs::create_dir_all(main.parent().unwrap()).unwrap();
    std::fs::write(root.join(r"npm\gemini.cmd"), "@exit /b 9\r\n").unwrap();
    std::fs::write(
        &main,
        "console.log(JSON.stringify(process.argv.slice(2))); process.exitCode = 3;",
    )
    .unwrap();
    let made = Command::new(env!("CARGO_BIN_EXE_ioswitch"))
        .arg("__shims")
        .arg(root.join(r"cli\ssh"))
        .status()
        .unwrap();
    assert!(made.success());
    let own = root.join(r"cli\gemini");
    let args = ["-p", "两行\n和 \"引号\""];
    let run = |home: Option<&str>| {
        let rest = std::env::var_os("PATH").unwrap_or_default();
        let dirs = [own.clone(), root.join("npm")];
        let path = std::env::join_paths(dirs.into_iter().chain(std::env::split_paths(&rest)));
        let mut command = Command::new(own.join("gemini.exe"));
        command
            .args(args)
            .env("PATH", path.unwrap())
            .env_remove("GEMINI_CLI_HOME")
            .creation_flags(NO_WINDOW);
        if let Some(home) = home {
            command.env("GEMINI_CLI_HOME", root.join(home));
        }
        command.output().unwrap()
    };
    // 没指定目录的是用户自己的终端，不管
    for home in [Some("npm"), None] {
        let output = run(home);
        assert_eq!(output.status.code(), Some(3), "{output:?}");
        let got: Vec<String> = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(got, args);
    }
    // 目录没了，和放在一个文件下面、谁也建不出来的
    for home in ["gone", r"npm\gemini.cmd\none"] {
        let output = run(Some(home));
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let shown = String::from_utf8_lossy(&output.stderr);
        assert!(shown.contains("没有默认的 Gemini 账号"), "{shown}");
        assert!(output.stdout.is_empty() && !root.join("gone").exists());
    }
    let _ = std::fs::remove_dir_all(root);
}
