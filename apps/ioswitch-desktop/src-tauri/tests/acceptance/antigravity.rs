//! Gemini 账号的 Antigravity。CI 没有装，用一段 Cmd 代替：记下拿到的变量和链接，再开一个 Edge 窗口。
//! 打开、同时开、停止和换线路跟 ChatGPT 共用一套，在 `chatgpt.rs` 里测，这里只测不一样的。
//! 装了 Antigravity 的电脑上另跑 `antigravity_real_`，用没登录的窗口，不碰已登录的。

use std::ffi::OsString;

use ioswitch_desktop_lib::{
    accounts::Platform,
    browser::Browser,
    network::{DesktopOptions, Guard},
};
use ioswitch_terminal::{fence, process::Process};

use super::*;

const LINK: &str = "antigravity://oauth-success";

pub(super) struct Apps {
    // 先停内核和应用，再删临时目录
    pub core: Arc<Core>,
    pub profile: String,
    pub world: World,
}

impl Drop for Apps {
    fn drop(&mut self) {
        let _ = self.core.stop();
    }
}

impl Apps {
    fn new(options: impl FnOnce(&World) -> DesktopOptions) -> Self {
        Self::with(|world| world.settings.antigravity = options(world))
    }

    pub fn with(change: impl FnOnce(&mut World)) -> Self {
        let mut world = World::new();
        world.settings.browser.args = [
            "--ignore-certificate-errors",
            "--window-position=-32000,-32000",
        ]
        .map(OsString::from)
        .into();
        world.settings.browser.policy = ioswitch_terminal::webrtc::Policy::testing(&format!(
            r"Software\IOSwitch-test-{}",
            std::process::id()
        ));
        change(&mut world);
        let core = world.open();
        let file = world.dir.join("airport.yaml");
        let nodes = [node("出口", "socks5", world.port("socks"))];
        fs::write(&file, proxies(&nodes)).unwrap();
        let proxy = import_file(&core, &file);
        let profile = core.create_profile("工作", &proxy, "出口").unwrap();
        core.activate(&profile).unwrap();
        core.set_webrtc_guard(false).unwrap();
        core.watch_outside();
        Self {
            core,
            profile,
            world,
        }
    }

    pub fn add(&self, kind: Platform, name: &str) -> String {
        self.core
            .add_account(&self.profile, kind, name, Browser::Edge)
            .unwrap()
    }

    pub fn dir(&self, id: &str) -> PathBuf {
        self.world.dir.join("browsers").join(id)
    }

    pub fn open_ones(&self) -> Vec<String> {
        let desktop = self.core.snapshot().manager.desktop;
        let open = desktop.into_iter().filter(|item| item.open);
        open.map(|item| item.account).collect()
    }

    /// 命令行里有这段文字的主进程
    fn roots(&self, mark: &str) -> Vec<u32> {
        roots(|arg| arg.contains(mark))
    }

    /// 用这个数据目录的主进程。要整个一样，账号目录里还有别的数据目录
    pub fn using(&self, dir: &Path) -> Vec<u32> {
        let mark = format!("--user-data-dir={}", dir.display());
        roots(|arg| arg == mark)
    }
}

fn roots(mine: impl Fn(&str) -> bool) -> Vec<u32> {
    let all = processes();
    let found = all.processes().values().filter(|process| {
        let has = |test: &dyn Fn(&str) -> bool| {
            let mut args = process.cmd().iter();
            args.any(|arg| test(&arg.to_string_lossy()))
        };
        has(&mine) && !has(&|arg| arg.starts_with("--type="))
    });
    found
        .map(|process| process.pid().as_u32())
        .filter(|pid| alive(*pid))
        .collect()
}

/// 第一次启动后一直开着；再启动只记下链接就退出，和真的一样。放了 `update` 就先启动安装程序再退出
pub(super) fn stand_in(world: &World) -> DesktopOptions {
    let app = world.dir.join("app.cmd");
    let updater = world.dir.join("antigravity-updater");
    fs::create_dir_all(&updater).unwrap();
    fs::copy(ping(), updater.join("setup.exe")).unwrap();
    let edge = Browser::Edge.find().unwrap();
    let text = format!(
        "@if not \"%~1\"==\"\" echo %~1> \"%USERPROFILE%\\link.txt\"\r\n\
         @if exist \"%USERPROFILE%\\running\" exit\r\n\
         @type nul > \"%USERPROFILE%\\running\"\r\n\
         @echo [%AGY_CLI_FORCE_FILE_TOKEN_STORAGE%][%HTTPS_PROXY%]> \"%USERPROFILE%\\env.txt\"\r\n\
         @start \"\" \"{}\" \"--user-data-dir=%USERPROFILE%\\.\\Antigravity\" --no-first-run \
         --proxy-server=http://127.0.0.1:9 --window-position=-32000,-32000 about:blank\r\n\
         :next\r\n\
         @if exist \"%USERPROFILE%\\update\" (start \"\" /b \"{}\" -n 5 127.0.0.1 & exit)\r\n\
         @ping -n 2 127.0.0.1 > nul\r\n\
         @goto next\r\n",
        edge.display(),
        updater.join("setup.exe").display()
    );
    fs::write(&app, text).unwrap();
    DesktopOptions {
        program: Some(super::terminal_cli::cmd()),
        args: ["/d", "/c"]
            .map(OsString::from)
            .into_iter()
            .chain([app.into()])
            .collect(),
        ..DesktopOptions::default()
    }
}

pub(super) fn ping() -> PathBuf {
    PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\PING.EXE")
}

/// 像 `parent` 自己启动的那样启动程序，会进它的作业
pub(super) fn spawn_under(parent: u32, program: &Path, args: &str) -> Process {
    use std::{os::windows::ffi::OsStrExt, ptr};
    use windows_sys::Win32::{
        Foundation::CloseHandle,
        System::Threading::{
            CREATE_NO_WINDOW, CreateProcessW, EXTENDED_STARTUPINFO_PRESENT,
            InitializeProcThreadAttributeList, OpenProcess, PROC_THREAD_ATTRIBUTE_PARENT_PROCESS,
            PROCESS_CREATE_PROCESS, PROCESS_INFORMATION, STARTUPINFOEXW, UpdateProcThreadAttribute,
        },
    };
    let line = format!("\"{}\" {args}", program.display());
    let mut line: Vec<u16> = std::ffi::OsStr::new(&line)
        .encode_wide()
        .chain([0])
        .collect();
    // SAFETY: 属性表按查询到的大小分配，句柄在创建期间有效，用完各关闭一次
    unsafe {
        let parent = OpenProcess(PROCESS_CREATE_PROCESS, 0, parent);
        assert!(!parent.is_null());
        let mut size = 0;
        InitializeProcThreadAttributeList(ptr::null_mut(), 1, 0, &mut size);
        let mut buffer = vec![0usize; size.div_ceil(size_of::<usize>())];
        let list = buffer.as_mut_ptr().cast();
        assert_ne!(InitializeProcThreadAttributeList(list, 1, 0, &mut size), 0);
        let done = UpdateProcThreadAttribute(
            list,
            0,
            PROC_THREAD_ATTRIBUTE_PARENT_PROCESS as usize,
            (&raw const parent).cast(),
            size_of_val(&parent),
            ptr::null_mut(),
            ptr::null(),
        );
        assert_ne!(done, 0);
        let mut startup = STARTUPINFOEXW {
            lpAttributeList: list,
            ..Default::default()
        };
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        let mut info = PROCESS_INFORMATION::default();
        let started = CreateProcessW(
            ptr::null(),
            line.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            0,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW,
            ptr::null(),
            ptr::null(),
            &startup.StartupInfo,
            &mut info,
        );
        assert_ne!(started, 0, "{}", std::io::Error::last_os_error());
        let process = Process::open(info.dwProcessId).unwrap();
        CloseHandle(info.hThread);
        CloseHandle(info.hProcess);
        CloseHandle(parent);
        process
    }
}

/// 每个账号用自己的目录当用户目录，登录存成文件；点了更新时等安装程序装完，不中途结束它
#[test]
fn antigravity_keeps_accounts_apart_and_lets_updates_finish() {
    let apps = Apps::new(stand_in);
    let core = &apps.core;
    let (a, b) = (
        apps.add(Platform::Gemini, "一号"),
        apps.add(Platform::Gemini, "二号"),
    );
    thread::scope(|scope| {
        for id in [&a, &b] {
            scope.spawn(|| core.open_desktop(id).unwrap());
        }
    });
    let port = core.snapshot().manager.endpoint.unwrap().proxy_port;
    for id in [&a, &b] {
        let shown = fs::read_to_string(apps.dir(id).join("env.txt")).unwrap();
        let expected = format!("[true][http://127.0.0.1:{port}]");
        assert_eq!(shown.trim(), expected);
        assert!(apps.dir(id).join(".gemini").is_dir());
        assert!(!apps.dir(id).join(".codex").exists());
        // 选项目文件夹时默认打开桌面，要是用户真的那个
        let user = PathBuf::from(std::env::var_os("USERPROFILE").unwrap());
        if user.join("Desktop").is_dir() {
            let desktop = fs::read_link(apps.dir(id).join("Desktop")).unwrap();
            assert_eq!(desktop, user.join("Desktop"));
        }
    }
    let mut names = core.running_apps();
    names.sort();
    assert_eq!(
        names,
        ["Gemini · 一号 Antigravity", "Gemini · 二号 Antigravity"]
    );

    let setup = || apps.roots("setup.exe");
    fs::write(apps.dir(&a).join("update"), "").unwrap();
    assert!(wait(|| !setup().is_empty()), "没有开始安装");
    let begin = Instant::now();
    assert!(wait(|| setup().is_empty()));
    assert!(begin.elapsed() > Duration::from_secs(3), "没装完就结束了");
    assert!(wait(|| apps.open_ones() == [b.clone()]), "装完还显示在运行");
}

/// 网页版里点了「打开 Antigravity」：是 Gemini 账号就把链接交给它自己的窗口，没开着就先打开；
/// 别的账号没有，结束它并说一声。都不会真的运行起来
#[test]
fn antigravity_links_in_the_web_go_to_the_account() {
    let apps = Apps::new(stand_in);
    let core = &apps.core;
    let fake = apps.world.dir.join("Antigravity.exe");
    // 自己不会退出，拦下了才会结束
    fs::copy(super::terminal_cli::cmd(), &fake).unwrap();
    let args = format!("/d /k rem {LINK}");
    let (gemini, gpt) = (
        apps.add(Platform::Gemini, "一号"),
        apps.add(Platform::Gpt, "一号"),
    );
    let click = |id: &str| {
        core.open_web(id).unwrap();
        let root = || {
            apps.using(&apps.dir(id).join(Browser::Edge.folder()))
                .first()
                .copied()
        };
        assert!(wait(|| root().is_some()));
        let started = spawn_under(root().unwrap(), &fake, &args);
        assert!(wait(|| !started.alive()), "真的运行起来了");
    };
    let link = apps.dir(&gemini).join("link.txt");
    let handed = || fs::read_to_string(&link).is_ok_and(|text| text.trim() == LINK);
    for _ in 0..2 {
        click(&gemini);
        assert!(wait_long(handed), "链接没有交给账号的窗口");
        assert!(wait(|| apps.open_ones() == [gemini.clone()]));
        fs::remove_file(&link).unwrap();
    }
    assert!(core.snapshot().outside.is_none());
    assert!(core.snapshot().web_failures.is_empty());

    click(&gpt);
    let told = || core.snapshot().outside.map(|outside| outside.kind);
    assert!(wait(|| told() == Some(Platform::Gemini)), "没有说一声");
    assert!(!link.exists());
    assert_eq!(apps.open_ones(), [gemini]);
}

/// 从外面打开的拦下并说一声，和 ChatGPT 的开关、账号各管各的
#[test]
fn antigravity_opened_outside_is_stopped() {
    let apps = Apps::new(|world| {
        let fake = world.dir.join("Antigravity.exe");
        fs::copy(ping(), &fake).unwrap();
        DesktopOptions {
            guard: Guard::Program(fake),
            ..DesktopOptions::default()
        }
    });
    let core = &apps.core;
    let start = || {
        Command::new(apps.world.dir.join("Antigravity.exe"))
            .args(["-n", "60", "127.0.0.1"])
            .stdout(Stdio::null())
            .spawn()
    };
    let survives = |why: &str| {
        let mut child = start().unwrap();
        thread::sleep(Duration::from_millis(600));
        assert!(child.try_wait().unwrap().is_none(), "{why}");
        child.kill().unwrap();
        child.wait().unwrap();
    };
    apps.add(Platform::Gpt, "主账号");
    thread::sleep(Duration::from_millis(600));
    survives("没有 Gemini 账号也拦了");
    apps.add(Platform::Gemini, "主账号");
    core.set_guard_app(Platform::Gpt, false).unwrap();
    thread::sleep(Duration::from_millis(600));
    assert!(blocked(start()), "没有拦下");
    assert!(wait(|| {
        let outside = core.snapshot().outside;
        outside.is_some_and(|outside| outside.kind == Platform::Gemini)
    }));
    core.set_guard_app(Platform::Gemini, false).unwrap();
    thread::sleep(Duration::from_millis(200));
    survives("关掉开关还在拦");
}

/// 真的后台程序，登录文件是坏的：能单独启动、问得到话，答没有登录，然后自己退出。
/// 只用自己那份数据，不启动用户配的 MCP 程序
#[test]
#[ignore = "要装 Antigravity"]
fn antigravity_real_service_answers_alone() {
    let apps = Apps::new(|_| DesktopOptions::default());
    let core = &apps.core;
    let id = apps.add(Platform::Gemini, "一号");
    let home = apps.dir(&id).join(".gemini");
    let started = apps.dir(&id).join("mcp.txt");
    fs::create_dir_all(home.join("config")).unwrap();
    fs::write(home.join("jetski-standalone-oauth-token-unified"), "坏的").unwrap();
    let server = serde_json::json!({ "command": "cmd.exe", "args": ["/c", format!("echo x> {}", started.display())] });
    let config = serde_json::json!({ "mcpServers": { "probe": server } });
    fs::write(home.join(r"config\mcp_config.json"), config.to_string()).unwrap();
    core.look_quotas();
    let error = core.check_quota(&id, true).unwrap_err();
    assert_eq!(error, "需要重新登录");
    assert!(home.join(r"ioswitch\installation_id").is_file());
    let left = fs::read_dir(home.join(r"ioswitch\daemon")).unwrap().count();
    assert_eq!(left, 0, "没有自己退出");
    assert!(
        !home.join("antigravity").exists(),
        "动了 Antigravity 的数据"
    );
    assert!(!started.exists(), "启动了用户配的 MCP 程序");
}

/// 真的 Antigravity，没登录：同时开两个，都带断网标记，不在本机查它的域名，登录页用账号自己的浏览器经档案打开，后台服务的数据各在各的账号目录；
/// 再点回到原窗口，外面打开的拦下，停止时正常退出
#[test]
#[ignore = "要装 Antigravity，会弹出两个窗口"]
fn antigravity_real_runs_side_by_side() {
    let apps = Apps::new(|_| DesktopOptions {
        guard: Guard::Antigravity,
        args: vec!["--force-renderer-accessibility".into()],
        ..DesktopOptions::default()
    });
    let core = &apps.core;
    let (a, b) = (
        apps.add(Platform::Gemini, "一号"),
        apps.add(Platform::Gemini, "二号"),
    );
    // 谷歌的其他域名日常程序也在用，分不出是谁查的
    let lookups = super::dns::Watch::new(&["antigravity.google", "cloudcode-pa.googleapis.com"]);
    core.open_desktop(&a).unwrap();
    core.open_desktop(&b).unwrap();
    let roots = [&a, &b].map(|id| {
        let found = apps.using(&apps.dir(id).join("Antigravity"));
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(fence::marked(&Process::open_query(found[0]).unwrap()).unwrap());
        found[0]
    });
    let services = || {
        let mut found = apps.roots("--override_ide_name");
        found.retain(|pid| fence::marked(&Process::open_query(*pid).unwrap()).unwrap_or(false));
        found.len()
    };
    assert!(wait_long(|| services() == 2), "后台服务没有起来");
    for id in [&a, &b] {
        let data = apps.dir(id).join(".gemini/antigravity");
        assert!(wait_long(|| data.join("installation_id").is_file()));
        let log = apps.dir(id).join("Antigravity/logs");
        let files = || fs::read_dir(&log).into_iter().flatten().flatten();
        let text = || -> String {
            let read = files().filter_map(|entry| fs::read(entry.path()).ok());
            read.map(|text| String::from_utf8_lossy(&text).into_owned())
                .collect()
        };
        assert!(
            wait_long(|| text().contains("Using file-based token storage")),
            "登录没有存成文件，几个账号会互相覆盖"
        );
    }
    for _ in 0..3 {
        core.open_desktop(&a).unwrap();
    }
    assert!(alive(roots[0]) && core.snapshot().outside.is_none());

    let script = apps.world.dir.join("sign-in.ps1");
    let click = super::chatgpt::SIGN_IN.replace("sign in|log in", "continue with google");
    fs::write(&script, format!("\u{feff}{click}")).unwrap();
    let clues = super::chatgpt::Clues::new();
    let clicked = Command::new("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script)
        .args(["-Id", &roots[0].to_string()])
        .output()
        .unwrap();
    let names = String::from_utf8_lossy(&clicked.stdout);
    assert!(
        clicked.status.success(),
        "没有找到登录按钮，窗口上是：{names}"
    );
    let opened = wait_long(|| apps.world.saw("socks", "accounts.google.com"));
    if !opened {
        clues.show(core, &apps.world, &names);
    }
    lookups.assert_none();
    assert!(opened, "登录页没有经档案打开");
    let web = core.snapshot().manager.web;
    assert!(web.len() == 1 && web[0].account == a && web[0].open);

    // 像从开始菜单打开一样，用全新的目录，也不联网
    let dir = apps.world.dir.join("outside");
    fs::create_dir_all(&dir).unwrap();
    let program = DesktopOptions::default().find(Platform::Gemini).unwrap();
    let mut outside = Command::new(program)
        .arg(format!("--user-data-dir={}", dir.join("window").display()))
        .arg("--proxy-server=http://127.0.0.1:9")
        .env("USERPROFILE", &dir)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    assert!(
        wait(|| outside.try_wait().unwrap().is_some()),
        "外面打开的没有关掉"
    );
    assert!(core.snapshot().outside.is_some());
    assert!(roots.iter().all(|pid| alive(*pid)), "误关了自己打开的");

    let begin = Instant::now();
    core.close_desktop(&a);
    println!("停止用了 {:?}", begin.elapsed());
    assert!(!alive(roots[0]) && alive(roots[1]));
    assert_eq!(apps.open_ones(), std::slice::from_ref(&b));
    assert!(wait(|| services() == 1), "后台服务没有一起关掉");
    // 点过登录的，用户目录里多了 Windows 建的链接，也要删得干净
    for id in [&a, &b] {
        core.remove_account(&apps.profile, id, None).unwrap();
    }
    let left = fs::read_dir(apps.world.dir.join("browsers")).unwrap();
    assert_eq!(left.count(), 0, "账号的数据没有删干净");
}
