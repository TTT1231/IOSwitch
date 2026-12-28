//! Claude 账号的桌面应用。和 ChatGPT、Antigravity 共用一套打开、停止的流程，这里只测不一样的：
//! 数据目录、网页版里点的链接、外面打开的，和直接打开用户目录。CI 没有装，用一段 Cmd 代替。
//! 装了 Claude 的机器上另跑 `claude_real_`，用没登录的窗口，不碰已登录的。

use std::ffi::OsString;

use ioswitch_desktop_lib::{
    accounts::{Failed, Platform},
    browser::Browser,
    network::{DesktopOptions, Guard},
};
use ioswitch_terminal::{fence, process::Process};

use super::{
    antigravity::{Apps, ping, spawn_under},
    terminal_cli::cmd,
    *,
};

const LINK: &str = "claude://login/done";

/// 第一次启动后一直开着；再启动只记下链接就退出，和真的一样。放了 `home` 就像 Code 页那样，
/// 在用户目录里启动 Claude Code，放了 `project` 就在别的文件夹里
fn stand_in(world: &World) -> DesktopOptions {
    let app = world.dir.join("app.cmd");
    let code = world.dir.join(r"code\claude.exe");
    fs::create_dir_all(code.parent().unwrap()).unwrap();
    fs::copy(cmd(), &code).unwrap();
    let text = format!(
        "@set own=%CLAUDE_CONFIG_DIR%\\..\r\n\
         @if not \"%~2\"==\"\" echo %~1 %~2> \"%own%\\link.txt\"\r\n\
         @if exist \"%own%\\running\" exit\r\n\
         @type nul > \"%own%\\running\"\r\n\
         @echo [%CLAUDE_CONFIG_DIR%][%HTTPS_PROXY%][%ANTHROPIC_API_KEY%]> \"%own%\\env.txt\"\r\n\
         @start \"\" \"{edge}\" \"--user-data-dir=%own%\\window\" --no-first-run \
         --proxy-server=http://127.0.0.1:9 --window-position=-32000,-32000 about:blank\r\n\
         :next\r\n\
         @for %%f in (home project) do @if exist \"%own%\\%%f\" call :code %%f\r\n\
         @ping -n 2 127.0.0.1 > nul\r\n\
         @goto next\r\n\
         :code\r\n\
         @del \"%own%\\%1\"\r\n\
         @set at=%~dp0\r\n\
         @if %1==home set at=%USERPROFILE%\r\n\
         @pushd \"%at%\"\r\n\
         @start \"\" /b \"{code}\" /d /c \"ping -n 4 127.0.0.1 >nul & echo x> %own%\\%1-ran.txt & rem\" --setting-sources=user,project,local\r\n\
         @popd\r\n\
         @exit /b\r\n",
        edge = Browser::Edge.find().unwrap().display(),
        code = code.display(),
    );
    fs::write(&app, text).unwrap();
    DesktopOptions {
        program: Some(cmd()),
        args: ["/d", "/c"]
            .map(OsString::from)
            .into_iter()
            .chain([app.into()])
            .collect(),
        ..DesktopOptions::default()
    }
}

/// 几个账号同时开，各用各的数据，电脑上原来设的登录不带进去
#[test]
fn claude_keeps_accounts_apart() {
    // SAFETY: nextest 每个用例一个进程，设置时还没有别的线程读环境
    unsafe { std::env::set_var("ANTHROPIC_API_KEY", "own-key") };
    let apps = Apps::with(|world| world.settings.claude = stand_in(world));
    let core = &apps.core;
    let ids = ["一号", "二号"].map(|name| apps.add(Platform::Claude, name));
    thread::scope(|scope| {
        for id in &ids {
            scope.spawn(|| core.open_desktop(id).unwrap());
        }
    });
    let port = core.snapshot().manager.endpoint.unwrap().proxy_port;
    for id in &ids {
        let shown = fs::read_to_string(apps.dir(id).join("env.txt")).unwrap();
        let data = apps.dir(id).join(".claude");
        let expected = format!("[{}][http://127.0.0.1:{port}][]", data.display());
        assert_eq!(shown.trim(), expected);
        let roots = apps.using(&apps.dir(id).join("Claude"));
        assert_eq!(roots.len(), 1, "窗口数据没有分开");
        assert!(fence::marked(&Process::open_query(roots[0]).unwrap()).unwrap());
    }
    let mut names = core.running_apps();
    names.sort();
    assert_eq!(names, ["Claude · 一号 Claude", "Claude · 二号 Claude"]);
    core.close_desktop(&ids[0]);
    assert_eq!(apps.open_ones(), [ids[1].clone()]);
}

/// 网页版里点了「打开 Claude」：商店应用由 Windows 启动，不在浏览器的作业里。是 Claude 账号就把链接
/// 交给它自己的窗口，没开着就先打开，关了「拦下外面打开的」也一样；别的账号没有，拦下并说一声
#[test]
fn claude_links_in_the_web_go_to_the_account() {
    let apps = Apps::with(|world| {
        let fake = world.dir.join("Claude.exe");
        fs::copy(cmd(), &fake).unwrap();
        world.settings.claude = DesktopOptions {
            guard: Guard::Program(fake),
            ..stand_in(world)
        };
    });
    let core = &apps.core;
    let fake = apps.world.dir.join("Claude.exe");
    let args = format!("/d /k rem {LINK}");
    let (claude, gpt) = (
        apps.add(Platform::Claude, "一号"),
        apps.add(Platform::Gpt, "一号"),
    );
    let click = |id: &str| {
        core.open_web(id).unwrap();
        let web = apps.dir(id).join(Browser::Edge.folder());
        assert!(wait(|| !apps.using(&web).is_empty()));
        // 先让它看过一遍已经开着的
        thread::sleep(Duration::from_millis(300));
        let started = spawn_under(apps.using(&web)[0], &fake, &args);
        assert!(wait(|| !started.alive()), "真的运行起来了");
    };
    let link = apps.dir(&claude).join("link.txt");
    let handed = || fs::read_to_string(&link).is_ok_and(|text| text.trim() == format!("-- {LINK}"));
    for guard in [true, false] {
        core.set_guard_app(Platform::Claude, guard).unwrap();
        click(&claude);
        assert!(wait_long(handed), "链接没有交给账号的窗口");
        assert!(wait(|| apps.open_ones() == [claude.clone()]));
        fs::remove_file(&link).unwrap();
    }
    assert!(core.snapshot().outside.is_none());
    assert!(core.snapshot().web_failures.is_empty());

    core.set_guard_app(Platform::Claude, true).unwrap();
    click(&gpt);
    let told = || core.snapshot().outside.map(|outside| outside.kind);
    assert!(wait(|| told() == Some(Platform::Claude)), "没有说一声");
    assert!(!link.exists());
}

/// 从外面打开的拦下并说一声，和另外两个平台的开关、账号各管各的
#[test]
fn claude_opened_outside_is_stopped() {
    let apps = Apps::with(|world| {
        let fake = world.dir.join("Claude.exe");
        fs::copy(ping(), &fake).unwrap();
        world.settings.claude.guard = Guard::Program(fake);
    });
    let core = &apps.core;
    let start = || {
        Command::new(apps.world.dir.join("Claude.exe"))
            .args(["-n", "60", "127.0.0.1"])
            .stdout(Stdio::null())
            .spawn()
            .unwrap()
    };
    let survives = |why: &str| {
        let mut child = start();
        thread::sleep(Duration::from_millis(600));
        assert!(child.try_wait().unwrap().is_none(), "{why}");
        child.kill().unwrap();
        child.wait().unwrap();
    };
    apps.add(Platform::Gemini, "主账号");
    thread::sleep(Duration::from_millis(600));
    survives("没有 Claude 账号也拦了");
    apps.add(Platform::Claude, "主账号");
    core.set_guard_app(Platform::Gemini, false).unwrap();
    thread::sleep(Duration::from_millis(600));
    let mut stopped = start();
    assert!(wait(|| stopped.try_wait().unwrap().is_some()), "没有拦下");
    assert!(wait(|| {
        let outside = core.snapshot().outside;
        outside.is_some_and(|outside| outside.kind == Platform::Claude)
    }));
    core.set_guard_app(Platform::Claude, false).unwrap();
    thread::sleep(Duration::from_millis(200));
    survives("关掉开关还在拦");
}

/// Code 页直接打开用户目录时，会把原来的 `.claude` 当成项目的配置：结束那次会话，说一声。别的文件夹照常
#[test]
fn claude_app_cannot_work_in_the_user_folder() {
    let mut home = PathBuf::new();
    let apps = Apps::with(|world| {
        home = world.dir.join("home");
        fs::create_dir_all(&home).unwrap();
        // SAFETY: nextest 每个用例一个进程，设置时还没有别的线程读环境
        unsafe { std::env::set_var("USERPROFILE", &home) };
        world.settings.claude = stand_in(world);
    });
    let core = &apps.core;
    let id = apps.add(Platform::Claude, "一号");
    core.open_desktop(&id).unwrap();
    let dir = apps.dir(&id);
    fs::write(dir.join("home"), "").unwrap();
    let told = || {
        let failures = core.snapshot().web_failures;
        failures
            .iter()
            .any(|item| item.what == Failed::Home && item.account == id)
    };
    assert!(wait_long(told), "没有说一声");
    fs::write(dir.join("project"), "").unwrap();
    assert!(
        wait_long(|| dir.join("project-ran.txt").exists()),
        "别的文件夹也不行了"
    );
    assert!(!dir.join("home-ran.txt").exists(), "还在用户目录里运行");
    assert_eq!(core.snapshot().web_failures.len(), 1);
    assert_eq!(apps.open_ones(), [id]);
}
