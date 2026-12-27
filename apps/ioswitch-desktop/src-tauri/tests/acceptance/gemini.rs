//! 终端里的 `gemini` 用哪个账号的数据。终端是真的，`gemini` 不用装。

use std::process::{Command, Stdio};

use ioswitch_desktop_lib::{accounts::Platform, app::Core, browser::Browser, network::Shell};

use super::terminal_cli::{
    bash, bash_home, cmd, desktop, read_when_ready, shell_app, type_into, windows_powershell,
    without_proxies,
};
use super::*;

/// 三种受管终端和 `ioswitch -c` 都用默认账号的目录，登录存成文件。电脑原来设的、启动脚本又改的都不算；
/// 没有默认账号时指向一个建不出来的位置。GPT 和 Gemini 的默认账号各管各的
#[test]
fn gemini_in_every_terminal_uses_the_default_account() {
    let mut world = World::new();
    // SAFETY: nextest 每个用例一个进程，设置时还没有别的线程读环境
    unsafe { std::env::set_var("GEMINI_CLI_HOME", world.dir.join("own")) };
    let (desktop, profile, _) = desktop(&mut world);
    let core: &Core = &desktop.core;
    bash_home(
        &world,
        "export GEMINI_CLI_HOME=/c/other\nexport GEMINI_FORCE_FILE_STORAGE=false\n",
    );
    let home = |id: &str| world.dir.join("browsers").join(id);
    let file = |name: &str| world.dir.join(format!("{name}.txt"));
    let ready = |name: &str| {
        let shown = read_when_ready(&file(name), |shown| shown.contains("]"));
        shown.trim().trim_start_matches('\u{feff}').to_owned()
    };
    let same = |shown: &str, dir: &Path, name: &str| {
        // 命令行里没有的变量，Cmd 原样显示
        let shown = shown.replace("%IOSWITCH_GEMINI%", "");
        assert_eq!(shown, format!("{}[true]", dir.display()), "{name}");
    };
    let to_cmd = |name: &str| {
        format!(
            "echo %GEMINI_CLI_HOME%[%GEMINI_FORCE_FILE_STORAGE%%IOSWITCH_GEMINI%]> \"{}\"",
            file(name).display()
        )
    };
    let plain = |name: &str| {
        let mut child =
            without_proxies(Command::new(&desktop.cli).arg("-c").current_dir(&world.dir))
                .env("ComSpec", cmd())
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
        let mut input = child.stdin.take().unwrap();
        write!(input, "{}\r\nexit\r\n", to_cmd(name)).unwrap();
        let shown = ready(name);
        drop(input);
        child.wait().unwrap();
        shown
    };
    let add = |kind, name| {
        core.add_account(&profile, kind, name, Browser::Edge)
            .unwrap()
    };

    let gpt = add(Platform::Gpt, "一号");
    let nowhere = world.dir.join("profiles.json/no-default-gemini-account");
    let nowhere = PathBuf::from(nowhere.to_string_lossy().replace('/', r"\"));
    same(&plain("none"), &nowhere, "没有默认账号");
    let first = add(Platform::Gemini, "一号");
    let second = add(Platform::Gemini, "二号");
    let clis = || {
        let mut profiles = core.snapshot().profiles.into_iter();
        let found = profiles.find(|item| item.id == profile).unwrap();
        (found.cli, found.gemini_cli)
    };
    assert_eq!(clis(), (Some(gpt.clone()), Some(first.clone())));

    let unix = file("bash").display().to_string().replace('\\', "/");
    for (shell, program, name, line) in [
        (Shell::Cmd, cmd(), "cmd", to_cmd("cmd")),
        (
            Shell::Bash,
            bash(),
            "bash",
            format!(
                "echo \"$GEMINI_CLI_HOME[$GEMINI_FORCE_FILE_STORAGE$IOSWITCH_GEMINI]\" > '{unix}'"
            ),
        ),
        (
            Shell::PowerShell,
            windows_powershell(),
            "powershell",
            format!(
                "\"$($env:GEMINI_CLI_HOME)[$env:GEMINI_FORCE_FILE_STORAGE$env:IOSWITCH_GEMINI]\" | Set-Content -Encoding UTF8 -LiteralPath '{}'",
                file("powershell").display()
            ),
        ),
    ] {
        let app = shell_app(name, program, &world.dir);
        let network = core.network();
        let pid = network.launch_terminal(&app, shell, None, None).unwrap();
        type_into(pid, &line);
        same(&ready(name), &home(&first), name);
    }
    assert!(home(&first).join(".gemini").is_dir());
    assert!(!home(&second).exists(), "没用到的账号不用建");

    // 只能由同类的接替，不影响另一个平台的
    assert!(core.remove_account(&profile, &first, Some(&gpt)).is_err());
    core.remove_account(&profile, &first, Some(&second))
        .unwrap();
    assert!(!home(&first).exists());
    assert_eq!(clis(), (Some(gpt.clone()), Some(second.clone())));
    same(&plain("second"), &home(&second), "换了默认账号");
    core.remove_account(&profile, &second, None).unwrap();
    assert_eq!(clis(), (Some(gpt), None));
    same(&plain("removed"), &nowhere, "默认账号删掉以后");
    assert!(!home(&second).exists());
}
