//! 终端里的 `agy` 用哪个账号的数据。终端是真的，`agy` 用改了名字的 Cmd 代替。
//! 装了 `agy` 的电脑上另跑 `agy_real_`，用没登录的账号，不碰已登录的。

use std::process::{Command, Stdio};

use ioswitch_desktop_lib::{accounts::Platform, app::Core, browser::Browser, network::Shell};

use super::terminal_cli::{
    bash, bash_home, cmd, desktop, read_when_ready, shell_app, type_into, windows_powershell,
    without_proxies,
};
use super::*;

/// 三种受管终端和 `ioswitch -c` 里敲 `agy`，先到的都是 IOSwitch 的那个，它从终端里知道用哪个账号的目录。
/// 启动脚本把用户自己的又排到前面也一样。没有默认账号时指向一个建不出来的位置。GPT 和 Gemini 的默认账号各管各的
#[test]
fn agy_in_every_terminal_uses_the_default_account() {
    let mut world = World::new();
    let bin = world.dir.join("bin");
    fs::create_dir_all(&bin).unwrap();
    fs::copy(cmd(), bin.join("agy.exe")).unwrap();
    let path = std::env::var_os("PATH").unwrap();
    let path = std::env::join_paths(
        [bin.clone()]
            .into_iter()
            .chain(std::env::split_paths(&path)),
    );
    // SAFETY: nextest 每个用例一个进程，设置时还没有别的线程读环境
    unsafe {
        std::env::set_var("PATH", path.unwrap());
        std::env::set_var("IOSWITCH_AGY", world.dir.join("own"));
    }
    let (desktop, profile, _) = desktop(&mut world);
    let core: &Core = &desktop.core;
    bash_home(
        &world,
        &format!("export PATH=\"$(cygpath '{}'):$PATH\"\n", bin.display()),
    );
    let home = |id: &str| world.dir.join("browsers").join(id);
    let file = |name: &str| world.dir.join(format!("{name}.txt"));
    let ready = |name: &str| {
        let shown = read_when_ready(&file(name), |shown| shown.contains("]"));
        shown.trim().trim_start_matches('\u{feff}').to_owned()
    };
    let same = |shown: &str, dir: &Path, name: &str| {
        let first = shown.lines().next().unwrap().replace('\\', "/");
        let own = first.trim().trim_end_matches(".exe");
        assert!(own.ends_with("/cli/agy/agy"), "{name}：{shown}");
        let last = shown.lines().last().unwrap();
        assert_eq!(last, format!("[{}]", dir.display()), "{name}");
    };
    let to_cmd = |name: &str| {
        format!(
            "(where agy & echo [%IOSWITCH_AGY%])> \"{}\"",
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
            format!("{{ type -P agy; echo \"[$IOSWITCH_AGY]\"; }} > '{unix}'"),
        ),
        (
            Shell::PowerShell,
            windows_powershell(),
            "powershell",
            format!(
                "(Get-Command agy).Source, \"[$env:IOSWITCH_AGY]\" | Set-Content -Encoding UTF8 -LiteralPath '{}'",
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

/// 真的 `agy`，登录文件是坏的：额度问得到它，答要重新登录。不启动用户配的 MCP 程序，也不动账号自己的数据
#[test]
#[ignore = "要装 agy"]
fn agy_real_answers_with_a_lent_login() {
    let mut world = World::new();
    let (desktop, profile, _) = desktop(&mut world);
    let core: &Core = &desktop.core;
    let id = core
        .add_account(&profile, Platform::Gemini, "一号", Browser::Edge)
        .unwrap();
    let home = world.dir.join("browsers").join(&id).join(".gemini");
    let started = world.dir.join("mcp.txt");
    let server = serde_json::json!({ "command": "cmd.exe", "args": ["/c", format!("echo x> {}", started.display())] });
    fs::create_dir_all(home.join("config")).unwrap();
    fs::write(
        home.join(r"config\mcp_config.json"),
        serde_json::json!({ "mcpServers": { "probe": server } }).to_string(),
    )
    .unwrap();
    let own = home.join("antigravity-cli");
    fs::create_dir_all(&own).unwrap();
    fs::write(own.join("antigravity-oauth-token"), "坏的").unwrap();
    core.look_quotas();
    let error = core.check_quota(&id, true).unwrap_err();
    assert_eq!(error, "需要重新登录");
    let private = home.join(r"ioswitch\agy\antigravity-cli");
    assert!(private.join("log").is_dir(), "没有启动，或者参数不认了");
    assert!(!private.join("antigravity-oauth-token").exists());
    assert_eq!(fs::read_dir(&own).unwrap().count(), 1, "动了账号的数据");
    assert!(!started.exists(), "启动了用户配的 MCP 程序");
}

/// 真的 `agy`，没登录：在受管终端里敲，数据放进默认账号的目录，登录网页问用哪个账号打开
#[test]
#[ignore = "要装 agy"]
fn agy_real_signs_in_through_the_account_page() {
    let mut world = World::new();
    world.settings.browser.args = [
        "--ignore-certificate-errors",
        "--window-position=-32000,-32000",
    ]
    .map(Into::into)
    .into();
    world.settings.browser.policy = ioswitch_terminal::webrtc::Policy::testing(&format!(
        r"Software\IOSwitch-test-{}",
        std::process::id()
    ));
    let (desktop, profile, _) = desktop(&mut world);
    let core: &Core = &desktop.core;
    core.set_webrtc_guard(false).unwrap();
    let id = core
        .add_account(&profile, Platform::Gemini, "一号", Browser::Edge)
        .unwrap();
    let app = shell_app("cmd", cmd(), &world.dir);
    let network = core.network();
    let pid = network
        .launch_terminal(&app, Shell::Cmd, None, None)
        .unwrap();
    // `login` 登录完才写数据，先用别的看它放在哪
    type_into(pid, "agy usage & agy login");
    let asked = || core.snapshot().link;
    assert!(wait_long(|| asked().is_some()), "没有问用哪个账号打开");
    let link = asked().unwrap();
    assert_eq!(
        (link.host.as_str(), link.kind),
        ("accounts.google.com", Some(Platform::Gemini))
    );
    core.choose_link(link.seq, &id).unwrap();
    assert!(
        wait_long(|| world.saw("socks", "accounts.google.com")),
        "登录页没有经档案打开"
    );
    let data = world.dir.join("browsers").join(&id);
    assert!(data.join(r".gemini\antigravity-cli").is_dir());
    core.stop().unwrap();
}
