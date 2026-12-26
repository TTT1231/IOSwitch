//! `cli/codex`：真实的 ioswitch.exe 副本启动一个假的 codex，看它收到什么参数、先找到哪个 `pwsh`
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
    write("files/PowerShell/7/pwsh.exe", "");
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
            .env("ProgramFiles", root.join("files"))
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
    let good = show(r"files\PowerShell\7");
    assert_eq!(run(&[r"cli\codex", "WindowsApps", "npm"]), good);
    // 本来就能用的不改
    let same = run(&[r"cli\codex", r"files\PowerShell\7", "WindowsApps", "npm"]);
    assert_eq!(same, show(r"cli\codex"));
    let _ = std::fs::remove_dir_all(root);
}
