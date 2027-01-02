//! Claude 账号的桌面应用。和 ChatGPT、Antigravity 共用一套打开、停止的流程，这里只测不一样的：
//! 数据目录、网页版里点的链接、外面打开的，和直接打开用户目录。CI 没有装，用一段 Cmd 代替。
//! 装了 Claude 的机器上另跑 `claude_real_`，用没登录的窗口，不碰已登录的。

use std::ffi::OsString;

use ioswitch_desktop_lib::{
    accounts::{Failed, Platform},
    browser::Browser,
    network::{DesktopOptions, Guard},
    notice::Notice,
};
use ioswitch_terminal::{fence, process::Process};

use super::{
    antigravity::{Apps, ping, spawn_under},
    notices::Notices,
    terminal_cli::cmd,
    *,
};

/// 第一次启动后一直开着；再启动只记下链接就退出，和真的一样。放了 `home` 就像 Code 页那样，
/// 在用户目录里启动 Claude Code，放了 `project` 就在别的文件夹里。放了 `run.cmd` 就由它自己执行。放了 `astray` 就不认指定的数据目录
pub(super) fn stand_in(world: &World) -> DesktopOptions {
    let app = world.dir.join("claude-app.cmd");
    let code = world.dir.join(r"code\claude.exe");
    fs::create_dir_all(code.parent().unwrap()).unwrap();
    fs::copy(cmd(), &code).unwrap();
    let text = format!(
        "@set own=%CLAUDE_CONFIG_DIR%\\..\r\n\
         @if not \"%~2\"==\"\" echo %~1 %~2> \"%own%\\link.txt\"\r\n\
         @if exist \"%own%\\running\" exit\r\n\
         @type nul > \"%own%\\running\"\r\n\
         @echo [%CLAUDE_CONFIG_DIR%][%HTTPS_PROXY%][%ANTHROPIC_API_KEY%%NODE_TLS_REJECT_UNAUTHORIZED%]> \"%own%\\env.txt\"\r\n\
         @for %%i in (\"%own%\") do @set data=%own%\\Claude-%%~nxi\r\n\
         @if exist \"%own%\\astray\" set data=%own%\\window\r\n\
         @start \"\" \"{edge}\" \"--user-data-dir=%data%\" --no-first-run \
         --proxy-server=http://127.0.0.1:9 --window-position=-32000,-32000 about:blank\r\n\
         :next\r\n\
         @if exist \"%own%\\run.cmd\" (ren \"%own%\\run.cmd\" ran.cmd & call \"%own%\\ran.cmd\")\r\n\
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
        cowork: Some(world.dir.join("cowork")),
        ..DesktopOptions::default()
    }
}

/// 几个账号同时开，各用各的数据，电脑上原来设的登录和关掉证书校验的变量不带进去
#[test]
fn claude_keeps_accounts_apart() {
    // SAFETY: nextest 每个用例一个进程，设置时还没有别的线程读环境
    unsafe {
        std::env::set_var("ANTHROPIC_API_KEY", "own-key");
        std::env::set_var("NODE_TLS_REJECT_UNAUTHORIZED", "0");
    }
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
        assert_eq!(pinned(&apps, id), format!("http://127.0.0.1:{port}"));
        let settings = fs::read(data.join("settings.json")).unwrap();
        let settings: Json = serde_json::from_slice(&settings).unwrap();
        let real = std::env::var("LOCALAPPDATA").unwrap();
        assert_eq!(settings["env"]["LOCALAPPDATA"], real, "命令也用了换掉的");
        let roots = apps.using(&window(&apps, id));
        assert_eq!(roots.len(), 1, "窗口数据没有分开");
        assert!(fence::marked(&Process::open_query(roots[0]).unwrap()).unwrap());
        // Cowork 的服务只在它自己认的位置找虚拟机，应用写在窗口数据里的要能在那里看到
        fs::write(window(&apps, id).join(r"vm_bundles\disk"), "").unwrap();
        assert!(cowork(&apps, id).join(r"vm_bundles\disk").is_file());
    }
    let mut names = core.running_apps();
    names.sort();
    assert_eq!(names, ["Claude · 一号 Claude", "Claude · 二号 Claude"]);
    core.close_desktop(&ids[0]);
    assert_eq!(apps.open_ones(), [ids[1].clone()]);
    // 换了数据的位置照样认得，删掉账号才一起删
    core.close_desktop(&ids[1]);
    let moved = apps.world.dir.join("moved");
    core.set_browsers_dir(Some(&moved)).unwrap();
    core.remove_account(&apps.profile, &ids[0], None).unwrap();
    assert!(!cowork(&apps, &ids[0]).exists() && cowork(&apps, &ids[1]).exists());
    core.delete_profile(&apps.profile).unwrap();
    assert!(!cowork(&apps, &ids[1]).exists());
}

/// 它自带的 SSH 和 WSL 会把 Claude Code 放到别处跑：一启动就拦下，来不及连上，弹窗说一声
#[test]
fn claude_does_not_work_on_other_machines() {
    let apps = Apps::with(|world| world.settings.claude = stand_in(world));
    let notices = Notices::watch(&apps.core);
    let id = apps.add(Platform::Claude, "一号");
    apps.core.open_desktop(&id).unwrap();
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    server.set_nonblocking(true).unwrap();
    let port = server.local_addr().unwrap().port();
    // 换个名字的 Cmd，真的运行起来会留下文件
    let wsl = apps.world.dir.join("wsl.exe");
    fs::copy(cmd(), &wsl).unwrap();
    let ran = apps.world.dir.join("wsl-ran.txt");
    let done = apps.world.dir.join("done.txt");
    let run = format!(
        "@%SystemRoot%\\System32\\OpenSSH\\ssh.exe -F NUL -o BatchMode=yes -p {port} x@127.0.0.1\r\n\
         @\"{}\" /d /c \"ping -n 2 127.0.0.1 >nul & echo x> {}\"\r\n\
         @echo x> \"{}\"\r\n",
        wsl.display(),
        ran.display(),
        done.display()
    );
    fs::write(apps.dir(&id).join("run.cmd"), run).unwrap();
    assert!(wait_long(|| done.exists()), "应用卡住了");
    let told = |wsl| Notice::Remote {
        platform: Platform::Claude,
        wsl,
    };
    notices.expect(&[told(false), told(true)]);
    assert!(server.accept().is_err(), "已经连上了");
    assert!(!ran.exists(), "真的运行起来了");
    assert_eq!(apps.open_ones(), [id], "应用也被关了");
}

/// 进程内 SSH 连前查配置（`ssh -G`）：经 `cli/ssh` 时返回拒绝配置并弹窗提示，能力探测不弹窗
#[test]
fn claude_in_process_ssh_config_eval_raises_notice() {
    let apps = Apps::with(|world| {
        let mut options = stand_in(world);
        let app = world.dir.join(r"AnthropicClaude\app-1.0.0\claude.exe");
        fs::create_dir_all(app.parent().unwrap()).unwrap();
        fs::copy(cmd(), &app).unwrap();
        options.program = Some(app);
        world.settings.claude = options;
        world.settings.cli = Some(super::terminal_cli::cli(world));
    });
    let notices = Notices::watch(&apps.core);
    let id = apps.add(Platform::Claude, "一号");
    apps.core.open_desktop(&id).unwrap();
    let probe = apps.world.dir.join("probe.txt");
    let blocked = apps.world.dir.join("blocked.txt");
    let done = apps.world.dir.join("done.txt");
    let run = format!(
        "@ssh -F NUL -o RemoteCommand=none -G -- localhost > \"{}\" 2>nul\r\n\
         @ssh -G -- 127.0.0.1 > \"{}\" 2>nul\r\n\
         @echo x> \"{}\"\r\n",
        probe.display(),
        blocked.display(),
        done.display(),
    );
    fs::write(apps.dir(&id).join("run.cmd"), run).unwrap();
    assert!(wait_long(|| done.exists()), "应用卡住了");
    let probe = fs::read_to_string(&probe).unwrap();
    assert!(probe.contains("hostname localhost"), "{probe}");
    let blocked = fs::read_to_string(&blocked).unwrap().replace("\r\n", "\n");
    assert_eq!(blocked, ioswitch_terminal::ssh::BLOCKED_CONFIG);
    notices.expect(&[Notice::Remote {
        platform: Platform::Claude,
        wsl: false,
    }]);
    assert_eq!(apps.open_ones(), [id], "应用也被关了");
}

/// 网页版里点了「打开 Claude」：商店应用由 Windows 启动，不在浏览器的作业里。是 Claude 账号就把链接
/// 交给它自己的窗口，没开着就先打开，关了「外部拦截」也一样；别的账号没有，拦下并说一声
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
    let (claude, gpt) = (
        apps.add(Platform::Claude, "一号"),
        apps.add(Platform::Gpt, "一号"),
    );
    // 每次登录的链接都不一样。同一个的，一秒内只算一次
    let click = |id: &str, link: &str| {
        core.open_web(id).unwrap();
        let web = apps.dir(id).join(Browser::Edge.folder());
        assert!(wait(|| !apps.using(&web).is_empty()));
        // 先让它看过一遍已经开着的
        thread::sleep(Duration::from_millis(300));
        let started = spawn_under(apps.using(&web)[0], &fake, &format!("/d /k rem {link}"));
        assert!(wait(|| !started.alive()), "真的运行起来了");
    };
    let link = apps.dir(&claude).join("link.txt");
    for guard in [true, false] {
        core.set_guard_app(Platform::Claude, guard).unwrap();
        let own = format!("claude://login/{guard}");
        click(&claude, &own);
        let handed =
            || fs::read_to_string(&link).is_ok_and(|text| text.trim() == format!("-- {own}"));
        assert!(
            wait_long(handed),
            "链接没有交给账号的窗口：{:?} {:?}",
            core.snapshot().outside,
            core.snapshot().web_failures.len()
        );
        assert!(wait(|| apps.open_ones() == [claude.clone()]));
        fs::remove_file(&link).unwrap();
    }
    assert!(core.snapshot().outside.is_none());
    assert!(core.snapshot().web_failures.is_empty());

    core.set_guard_app(Platform::Claude, true).unwrap();
    click(&gpt, "claude://login/other");
    let told = || core.snapshot().outside.map(|outside| outside.kind);
    assert!(wait(|| told() == Some(Platform::Claude)), "没有说一声");
    assert!(!link.exists());
    let codes = || -> Vec<_> {
        let lines = apps.world.logged("outside_app_closed");
        lines
            .iter()
            .map(|line| line["error_code"].clone())
            .collect()
    };
    let expected = [
        "link_given_to_account",
        "link_given_to_account",
        "opened_from_managed_app",
    ];
    assert!(wait(|| codes() == expected), "{:?}", codes());
    // 链接里有登录信息，不写进日志
    assert!(
        apps.world
            .log_files()
            .iter()
            .all(|text| !text.contains("claude://")),
        "日志里有链接"
    );
}

/// 后台会话由一个脱离了终端的服务带着：停档案、删账号、重新打开软件时都关掉，别处的不动
#[test]
fn claude_background_sessions_do_not_outlive_the_profile() {
    let world = World::new();
    let core = world.open();
    let file = world.dir.join("airport.yaml");
    fs::write(
        &file,
        proxies(&[node("出口", "socks5", world.port("socks"))]),
    )
    .unwrap();
    let proxy = import_file(&core, &file);
    let profile = core.create_profile("工作", &proxy, "出口").unwrap();
    let id = core
        .add_account(&profile, Platform::Claude, "一号", Browser::Edge)
        .unwrap();
    let fake = world.dir.join(r"bin\claude.exe");
    fs::create_dir_all(fake.parent().unwrap()).unwrap();
    fs::copy(cmd(), &fake).unwrap();
    let own = world.dir.join("browsers").join(&id).join(".claude");
    fs::create_dir_all(&own).unwrap();
    // 服务下面还有它启动的会话
    let start = |dir: &Path, first: &str| {
        Command::new(&fake)
            .args([first, "run", "/d", "/c", "ping -n 120 127.0.0.1 >nul"])
            .env("CLAUDE_CONFIG_DIR", dir)
            .stdout(Stdio::null())
            .spawn()
            .unwrap()
    };
    let mut other = start(&world.dir.join("elsewhere"), "daemon");
    let mut front = start(&own, "chat");
    core.activate(&profile).unwrap();
    let mut service = start(&own, "daemon");
    core.stop().unwrap();
    assert!(service.try_wait().unwrap().is_some(), "停了档案还在");
    // `ioswitch -c` 里正开着的不是后台的
    assert!(front.try_wait().unwrap().is_none(), "关了正在用的");

    let mut service = start(&own, "daemon");
    drop(world.open());
    assert!(service.try_wait().unwrap().is_some(), "重新打开后还在");
    let mut service = start(&own, "daemon");
    core.remove_account(&profile, &id, None).unwrap();
    assert!(service.try_wait().unwrap().is_some() && !own.exists());
    assert!(other.try_wait().unwrap().is_none(), "关了别处的");
    for child in [&mut other, &mut front] {
        let _ = Command::new("taskkill")
            .args(["/F", "/T", "/PID", &child.id().to_string()])
            .output();
        child.wait().unwrap();
    }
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
    };
    let survives = |why: &str| {
        let mut child = start().unwrap();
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
    assert!(blocked(start()), "没有拦下");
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

/// Cowork 的虚拟机只靠「Claude防护」拦直连：没开时不打开，开着时不让关，中途没了马上关掉
#[test]
fn claude_app_needs_the_direct_guard() {
    let on = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let apps = Apps::with(|world| {
        world.settings.claude = stand_in(world);
        let on = on.clone();
        world.settings.claude_guard =
            std::sync::Arc::new(move || on.load(Ordering::SeqCst).then_some(true));
    });
    let core = &apps.core;
    let notices = Notices::watch(core);
    let id = apps.add(Platform::Claude, "一号");
    let error = core.open_desktop(&id).unwrap_err();
    assert!(error.contains("请先在设置里打开「Claude防护」"), "{error}");
    assert!(apps.open_ones().is_empty() && !apps.dir(&id).join("env.txt").exists());

    on.store(true, Ordering::SeqCst);
    core.open_desktop(&id).unwrap();
    let error = core.set_block_claude(false).unwrap_err();
    assert!(error.contains("请先关掉打开着的 Claude"), "{error}");
    // 只有一次没查到不算
    thread::sleep(Duration::from_millis(1500));
    assert_eq!(apps.open_ones(), std::slice::from_ref(&id));
    let roots = apps.using(&window(&apps, &id));

    on.store(false, Ordering::SeqCst);
    assert!(wait(|| apps.open_ones().is_empty()), "防护没了还开着");
    assert!(wait(|| roots.iter().all(|pid| !alive(*pid))));
    let told = || {
        let failures = core.snapshot().web_failures;
        let mut mine = failures.iter().filter(|item| item.account == id);
        mine.any(|item| item.what == Failed::Unguarded)
    };
    assert!(wait(told), "没有说一声");
    assert!(core.open_desktop(&id).is_err());
    // 防护没了和应用关了是同一件事，只弹一次
    notices.expect(&[Notice::App]);
}

/// 别的软件把它的代理改到了别处：不打开，说清楚。那个软件退出后就能打开
#[test]
fn claude_app_stays_closed_while_others_set_its_proxy() {
    let set = std::sync::Arc::new(Mutex::new(vec!["egressProxyUrl".to_string()]));
    let apps = Apps::with(|world| {
        world.settings.claude = stand_in(world);
        let set = set.clone();
        world.settings.claude_policy = std::sync::Arc::new(move || Ok(set.lock().unwrap().clone()));
    });
    let core = &apps.core;
    let id = apps.add(Platform::Claude, "一号");
    let error = core.open_desktop(&id).unwrap_err();
    assert!(
        error.contains("别的软件改了 Claude 桌面应用的代理"),
        "{error}"
    );
    assert!(core.snapshot().manager.desktop.is_empty());
    assert!(!apps.dir(&id).join("env.txt").exists(), "启动过了");

    set.lock().unwrap().clear();
    core.open_desktop(&id).unwrap();
    assert_eq!(apps.open_ones(), [id]);
}

/// 更新后不认指定的数据目录了：马上关掉，不当成打开成功
#[test]
fn claude_app_must_use_the_account_data() {
    let apps = Apps::with(|world| world.settings.claude = stand_in(world));
    let core = &apps.core;
    let id = apps.add(Platform::Claude, "一号");
    let astray = apps.dir(&id).join("astray");
    fs::create_dir_all(apps.dir(&id)).unwrap();
    fs::write(&astray, "").unwrap();
    let error = core.open_desktop(&id).unwrap_err();
    assert!(error.contains("没有用这个账号的数据"), "{error}");
    assert!(core.snapshot().manager.desktop.is_empty());
    assert!(
        wait(|| apps.using(&window(&apps, &id)).is_empty()),
        "没有关"
    );
    fs::remove_file(astray).unwrap();
    fs::remove_file(apps.dir(&id).join("running")).unwrap();
    core.open_desktop(&id).unwrap();
}

/// 窗口的数据。最后一段的名字每个账号不同，Cowork 的虚拟机靠它分开
fn window(apps: &Apps, id: &str) -> PathBuf {
    apps.dir(id).join(format!("Claude-{id}"))
}

/// 它的 Cowork 虚拟机的文件
fn cowork(apps: &Apps, id: &str) -> PathBuf {
    apps.world.dir.join("cowork").join(format!("Claude-{id}"))
}

/// 应用和 Cowork 的虚拟机固定用的代理。也不让它自己更新
fn pinned(apps: &Apps, id: &str) -> String {
    let dir = apps.dir(id).join(r"Local\Claude-3p\configLibrary");
    let read = |name: &str| -> Json {
        let file = dir.join(name).with_extension("json");
        serde_json::from_slice(&fs::read(file).unwrap()).unwrap()
    };
    let used = read("_meta")["appliedId"].as_str().unwrap().to_owned();
    let used = read(&used);
    assert_eq!(used["disableAutoUpdates"], true);
    used["egressProxyUrl"].as_str().unwrap().into()
}

/// 没有 `--type=` 的 Claude 桌面应用进程
fn windows_of_claude() -> Vec<(u32, String)> {
    let all = processes();
    let mine = all.processes().values().filter_map(|process| {
        let program = process.exe()?.to_string_lossy().to_lowercase();
        let line: Vec<_> = process
            .cmd()
            .iter()
            .map(|arg| arg.to_string_lossy())
            .collect();
        let main = Guard::Claude.matches(Path::new(&program))
            && !line.iter().any(|arg| arg.starts_with("--type="));
        main.then(|| (process.pid().as_u32(), line.join(" ")))
    });
    mine.filter(|(pid, _)| alive(*pid)).collect()
}

/// Edge 打开自定义协议链接时弹出的「此站点正在尝试打开 …」确认框，点「打开」
const OPEN_PROTOCOL: &str = r#"
param([int]$Id)
Add-Type -AssemblyName UIAutomationClient,UIAutomationTypes
$A=[Windows.Automation.AutomationElement]; $T=[Windows.Automation.TreeScope]
$mine=New-Object Windows.Automation.PropertyCondition($A::ProcessIdProperty,$Id)
$win=New-Object Windows.Automation.PropertyCondition($A::ControlTypeProperty,[Windows.Automation.ControlType]::Window)
$btn=New-Object Windows.Automation.PropertyCondition($A::ControlTypeProperty,[Windows.Automation.ControlType]::Button)
$end=(Get-Date).AddSeconds(25)
while((Get-Date) -lt $end){
  foreach($top in $A::RootElement.FindAll($T::Children,$mine)){
    $dialogs=@($top) + @($top.FindAll($T::Descendants,$win))
    foreach($dialog in $dialogs){
      if($dialog.Current.Name -match '尝试打开|trying to open'){
        foreach($found in $dialog.FindAll($T::Descendants,$btn)){
          if($found.Current.Name -match '^(打开|Open)$'){
            $found.GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke(); exit 0
          }
        }
      }
    }
  }
  Start-Sleep -Milliseconds 300
}
exit 0
"#;

/// 真的 Claude，没登录：同时开两个，都带断网标记，不在本机查域名，点 × 不退出；网页版里点的链接交给同一个账号，不留下
/// 用平时那份数据的窗口；外面打开的拦下
#[test]
#[ignore = "要装 Claude，会弹出两个窗口"]
fn claude_real_app_runs_side_by_side() {
    let apps = Apps::with(|world| {
        world.settings.claude.guard = Guard::Claude;
        let real = Settings::new(PathBuf::new(), PathBuf::new(), PathBuf::new());
        world.settings.claude_policy = real.claude_policy;
    });
    let core = &apps.core;
    let ids = ["一号", "二号"].map(|name| apps.add(Platform::Claude, name));
    let lookups = super::dns::Watch::new(&["anthropic.com", "claude.ai", "claude.com"]);
    let roots = ids.each_ref().map(|id| {
        core.open_desktop(id).unwrap();
        let found = apps.using(&window(&apps, id));
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(fence::marked(&Process::open_query(found[0]).unwrap()).unwrap());
        found[0]
    });
    core.open_desktop(&ids[0]).unwrap();
    assert!(core.snapshot().outside.is_none(), "误拦了自己打开的");
    // 真的认那份配置，才会写这一句。Cowork 的虚拟机跟着它走
    let address = core.snapshot().manager.endpoint.unwrap().proxy_port;
    let line = format!("pinned to fixed proxy at 127.0.0.1:{address}");
    for id in &ids {
        let log = window(&apps, id).join(r"logs\main.log");
        let written = || fs::read_to_string(&log).is_ok_and(|text| text.contains(&line));
        assert!(wait_long(written), "没有固定到档案的代理");
        // 更新由 Windows 下载，会用真实 IP
        let quiet = || {
            let text = fs::read_to_string(&log).unwrap_or_default();
            text.contains("[updater] Auto-updates disabled")
        };
        assert!(wait_long(quiet), "还会自己更新");
    }
    let close = format!("(Get-Process -Id {}).CloseMainWindow()", roots[0]);
    let closed = Command::new("powershell.exe")
        .args(["-NoProfile", "-Command", &close])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&closed.stdout).contains("True"));
    thread::sleep(Duration::from_secs(4));
    assert!(alive(roots[0]), "点 × 退出了");
    assert!(
        wait_long(|| ["claude.ai", "claude.com", "anthropic.com"]
            .iter()
            .any(|host| apps.world.saw("socks", host))),
        "没有经档案联网"
    );
    lookups.assert_none();
    core.open_desktop(&ids[0]).unwrap();
    assert_eq!(apps.using(&window(&apps, &ids[0])), [roots[0]]);

    // 没开着的那个也由网页版里的链接打开
    core.close_desktop(&ids[1]);
    assert!(!alive(roots[1]) && alive(roots[0]));
    let page = apps.world.dir.join("link.html");
    fs::write(
        &page,
        "<body onload=\"setTimeout(() => location = 'claude://claude.ai/new', 1500)\">",
    )
    .unwrap();
    core.open_link(&page.to_string_lossy()).unwrap();
    let seq = core.snapshot().link.unwrap().seq;
    core.choose_link(seq, &ids[1]).unwrap();
    // 新版 Edge 打开 file:// 里的 claude:// 时会弹确认框，有弹窗就点「打开」
    let web = apps.dir(&ids[1]).join(Browser::Edge.folder());
    let mut clicker = wait(|| !apps.using(&web).is_empty()).then(|| {
        let edge = apps.using(&web)[0];
        let script = apps.world.dir.join("open-protocol.ps1");
        fs::write(&script, format!("\u{feff}{OPEN_PROTOCOL}")).unwrap();
        Command::new("powershell.exe")
            .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(&script)
            .args(["-Id", &edge.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    });
    let handed = wait_long(|| apps.open_ones().contains(&ids[1]));
    if let Some(child) = &mut clicker {
        let _ = child.kill();
        let _ = child.wait();
    }
    assert!(handed, "链接没有交给账号的窗口：{:?}", windows_of_claude());
    let strays = || {
        let all = windows_of_claude();
        all.iter()
            .any(|(_, line)| !line.contains("--user-data-dir="))
    };
    assert!(wait(|| !strays()), "{:?}", windows_of_claude());
    assert!(core.snapshot().outside.is_none());

    let program = DesktopOptions::default().find(Platform::Claude).unwrap();
    let mut outside = Command::new(program).spawn().unwrap();
    assert!(wait(|| core.snapshot().outside.is_some()), "没有拦下");
    assert!(wait(|| outside.try_wait().unwrap().is_some() && !strays()));
    let begin = Instant::now();
    core.close_desktop(&ids[0]);
    println!("停止用了 {:?}", begin.elapsed());
    assert_eq!(apps.open_ones(), [ids[1].clone()]);
}

/// 电脑上原来的 `.claude` 写着别的代理和登录。读了就会走到模拟的另一个代理去
fn own_settings(world: &World) -> String {
    let other = format!("http://127.0.0.1:{}", world.port("http"));
    serde_json::json!({ "env": { "HTTPS_PROXY": other, "HTTP_PROXY": other } }).to_string()
}

/// 假的登录，够它真的去连服务器
fn sign_in(account: &Path, trusted: &[&Path]) {
    fs::create_dir_all(account).unwrap();
    let login = serde_json::json!({ "claudeAiOauth": {
        "accessToken": "fake", "refreshToken": "fake", "expiresAt": 4_102_444_800_000_u64,
        "scopes": ["user:inference", "user:profile", "user:sessions:claude_code"],
        "subscriptionType": "pro",
    } });
    fs::write(account.join(".credentials.json"), login.to_string()).unwrap();
    // 临时目录可能是缩写（`RUNNER~1`），它按真正的位置记，VS Code 又把盘符写成小写
    let mut projects = serde_json::Map::new();
    for dir in trusted {
        let real = dir.canonicalize().unwrap();
        for dir in [dir.to_path_buf(), real] {
            let dir = dir
                .to_string_lossy()
                .replace(r"\\?\", "")
                .replace('\\', "/");
            for drive in [dir[..1].to_uppercase(), dir[..1].to_lowercase()] {
                let trust = serde_json::json!({ "hasTrustDialogAccepted": true });
                projects.insert(format!("{drive}{}", &dir[1..]), trust);
            }
        }
    }
    let state = serde_json::json!({ "hasCompletedOnboarding": true, "projects": projects });
    fs::write(account.join(".claude.json"), state.to_string()).unwrap();
}

/// 找真的 Claude Code，再把用户目录换成临时的
fn move_home(world: &World) -> PathBuf {
    let var = |name: &str| std::env::var_os(name).unwrap_or_default();
    let found = ioswitch_terminal::claude::find(&var("PATH"), &var("USERPROFILE"), Path::new(""));
    let mut path = found.map_or_else(Default::default, |program| {
        program.parent().unwrap().as_os_str().to_owned()
    });
    path.push(";");
    path.push(var("PATH"));
    let home = world.dir.join("home");
    fs::create_dir_all(home.join(".claude")).unwrap();
    // SAFETY: nextest 每个用例一个进程，设置时还没有别的线程读环境
    unsafe {
        std::env::set_var("PATH", path);
        std::env::set_var("USERPROFILE", &home);
        std::env::set_var("APPDATA", home.join("roaming"));
    }
    home
}

/// 真的 Claude Code：在用户目录里也认得那个没写进文档的参数，不读、不改原来的设置，联网经档案
#[test]
#[ignore = "要装 Claude Code"]
fn claude_real_code_ignores_the_users_own_settings() {
    let mut world = World::new();
    let home = move_home(&world);
    let own = own_settings(&world);
    fs::write(home.join(r".claude\settings.json"), &own).unwrap();
    fs::write(home.join(r".claude\settings.local.json"), &own).unwrap();
    // 登录的账号、信任了哪些文件夹和用户自己加的 MCP 都在这个文件里
    let state = serde_json::json!({
        "oauthAccount": { "emailAddress": "own@example.com" },
        "mcpServers": { "own-server": { "command": "cmd", "args": ["/c", "exit"] } },
        "projects": {},
    });
    let state = state.to_string();
    fs::write(home.join(".claude.json"), &state).unwrap();
    let (desktop, profile, _) = super::terminal_cli::desktop(&mut world);
    let core = &desktop.core;
    let id = core
        .add_account(&profile, Platform::Claude, "一号", Browser::Edge)
        .unwrap();
    let account = world.dir.join("browsers").join(&id).join(".claude");
    let project = home.join("proj");
    fs::create_dir_all(&project).unwrap();
    sign_in(&account, &[&home, &project]);
    let app = super::terminal_cli::shell_app("cmd", cmd(), &home);
    let network = core.network();
    let pid = network
        .launch_terminal(&app, ioswitch_desktop_lib::network::Shell::Cmd, None, None)
        .unwrap();
    let out = world.dir.join("out.txt");
    super::terminal_cli::type_into(
        pid,
        &format!(
            "claude mcp list > \"{0}\" 2>&1 & echo [end]>> \"{0}\" & claude -p hi",
            out.display()
        ),
    );
    let shown = super::terminal_cli::read_when_ready(&out, |shown| shown.contains("[end]"));
    assert!(shown.contains("MCP"), "参数不认了：{shown}");
    assert!(!shown.contains("own-server"), "读了原来的：{shown}");
    assert!(
        wait_long(|| world.saw("socks", "api.anthropic.com")),
        "没有经档案联网"
    );
    assert!(!world.saw("http", "anthropic"), "读了用户原来的设置");
    for file in ["settings.json", "settings.local.json"] {
        let now = fs::read_to_string(home.join(".claude").join(file)).unwrap();
        assert_eq!(now, own);
    }
    let now = fs::read_to_string(home.join(".claude.json")).unwrap();
    assert_eq!(now, state, "改了原来的");

    // 后台会话脱离了终端，停止档案时也要一起关掉，不然它一直用着旧线路
    super::terminal_cli::type_into(pid, "cd proj & claude --bg hi");
    let services = || {
        let all = processes();
        let mine = all.processes().values().filter(|process| {
            let mut line = process.cmd().iter();
            line.any(|arg| arg == "daemon" || arg == "--bg-pty-host")
        });
        mine.map(|process| process.pid().as_u32())
            .filter(|pid| {
                Process::open_query(*pid).is_ok_and(|own| fence::marked(&own).unwrap_or(false))
            })
            .collect::<Vec<_>>()
    };
    assert!(wait_long(|| !services().is_empty()), "没有开后台会话");
    core.stop().unwrap();
    assert!(wait(|| services().is_empty()), "停了档案还在");
}

/// 真的 Claude Code 还认查额度的那套问答和参数。登录是假的，查不到额度，只看它答不答、走不走档案
#[test]
#[ignore = "要装 Claude Code"]
fn claude_real_code_answers_about_usage() {
    let mut world = World::new();
    let home = move_home(&world);
    fs::write(home.join(r".claude\settings.json"), own_settings(&world)).unwrap();
    let (desktop, profile, _) = super::terminal_cli::desktop(&mut world);
    let core = &desktop.core;
    let id = core
        .add_account(&profile, Platform::Claude, "一号", Browser::Edge)
        .unwrap();
    let account = world.dir.join("browsers").join(&id).join(".claude");
    sign_in(&account, &[]);
    // 账号自己的设置里写的别的代理也不算
    fs::write(account.join("settings.json"), own_settings(&world)).unwrap();
    let file = account.join(".claude.json");
    let mut state: Json = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    state["oauthAccount"] = serde_json::json!({
        "accountUuid": "00000000-0000-4000-8000-000000000001", "emailAddress": "a@b.test",
    });
    fs::write(&file, state.to_string()).unwrap();
    core.look_quotas();
    let error = core.check_quota(&id, true).unwrap_err();
    // 假的登录查不到额度，但套餐是它答的
    assert!(error.contains("没有查到额度"), "{error}");
    let quota = core.snapshot().quotas.remove(&id).unwrap();
    assert_eq!(quota.plan.as_deref(), Some("pro"));
    assert!(world.saw("socks", "api.anthropic.com"), "没有经档案联网");
    assert!(!world.saw("http", "anthropic"), "用了设置里的代理");
}

/// 只在测试里用的插件：打开 Claude 的面板
const PANEL: &str = r#"
const vscode = require("vscode");
exports.activate = async () => {
    await vscode.extensions.getExtension("anthropic.claude-code").activate();
    await vscode.commands.executeCommand("claude-vscode.editor.open");
};
"#;

/// 真的 VS Code 和 Claude 插件：插件从包装程序启动，用默认账号的登录，设置里写的别的代理和数据目录都不算；
/// 项目自己的配置照常读，直接打开用户目录时不读原来的
#[test]
#[ignore = "要装 VS Code，会下载 Claude 插件"]
fn claude_real_vscode_plugin_uses_the_account() {
    let mut world = World::new();
    let home = move_home(&world);
    let own = own_settings(&world);
    fs::write(home.join(r".claude\settings.json"), &own).unwrap();
    let usual = home.join(r"roaming\Code\User");
    fs::create_dir_all(&usual).unwrap();
    let other = home.join(".claude");
    let settings = serde_json::json!({
        "security.workspace.trust.enabled": false,
        "claudeCode.environmentVariables": [
            { "name": "CLAUDE_CONFIG_DIR", "value": other },
            { "name": "HTTPS_PROXY", "value": format!("http://127.0.0.1:{}", world.port("http")) },
        ],
    });
    fs::write(usual.join("settings.json"), settings.to_string()).unwrap();
    let probe = home.join(r".vscode\extensions\ioswitch.panel-0.0.1");
    fs::create_dir_all(&probe).unwrap();
    fs::write(probe.join("main.js"), PANEL).unwrap();
    let package = serde_json::json!({
        "name": "panel", "publisher": "ioswitch", "version": "0.0.1", "main": "main.js",
        "engines": { "vscode": "^1.80.0" }, "activationEvents": ["onStartupFinished"],
    });
    fs::write(probe.join("package.json"), package.to_string()).unwrap();
    // 拷过去的 VS Code 不认，要它自己装。上面那个先放好，装的时候一起登记
    let var = |name: &str| std::env::var_os(name).unwrap_or_default();
    let code = ioswitch_terminal::vscode::find(&var("PATH"), &var("LOCALAPPDATA"), Path::new(""));
    let installed = Command::new(code.expect("没有装 VS Code"))
        .arg("--extensions-dir")
        .arg(home.join(r".vscode\extensions"))
        .arg("--user-data-dir")
        .arg(home.join("install"))
        .args(["--install-extension", "anthropic.claude-code"])
        .output()
        .unwrap();
    assert!(installed.status.success(), "{installed:?}");

    let (desktop, profile, _) = super::terminal_cli::desktop(&mut world);
    let core = &desktop.core;
    let id = core
        .add_account(&profile, Platform::Claude, "一号", Browser::Edge)
        .unwrap();
    let account = world.dir.join("browsers").join(&id).join(".claude");
    let project = home.join("proj");
    fs::create_dir_all(&project).unwrap();
    sign_in(&account, &[&home, &project]);
    // 这份数据自己的设置里也写了别的代理
    fs::write(account.join("settings.json"), &own).unwrap();
    let app = super::terminal_cli::shell_app("cmd", cmd(), &home);
    let network = core.network();
    let pid = network
        .launch_terminal(&app, ioswitch_desktop_lib::network::Shell::Cmd, None, None)
        .unwrap();
    let wrapper = desktop.cli.with_file_name(r"claude\claude.exe");
    // 插件启动的一直开着的那个：文件夹是哪个，参数是什么
    let sessions = || -> Vec<String> {
        let all = processes();
        let mine = all.processes().values().filter(|process| {
            let bundled = process
                .exe()
                .is_some_and(|exe| exe.to_string_lossy().contains("native-binary"));
            let parent = process.parent().and_then(|pid| all.process(pid));
            bundled
                && parent.is_some_and(|parent| {
                    let exe = parent.exe().unwrap_or(Path::new(""));
                    ioswitch_terminal::process::same_file(exe, &wrapper)
                })
        });
        mine.map(|process| {
            let line: Vec<_> = process
                .cmd()
                .iter()
                .map(|arg| arg.to_string_lossy())
                .collect();
            line.join(" ")
        })
        .filter(|line| line.contains("stream-json"))
        .collect()
    };
    let lines = || -> Vec<String> {
        let all = processes();
        let mine = all.processes().values().filter(|process| {
            process
                .name()
                .to_string_lossy()
                .eq_ignore_ascii_case("claude.exe")
        });
        mine.map(|process| {
            format!(
                "{:?} <- {:?} {:?}",
                process.pid(),
                process.parent(),
                process.cmd()
            )
        })
        .collect()
    };
    for (folder, wanted) in [
        ("proj", "--setting-sources=user,project,local"),
        (".", "--project-config-root"),
    ] {
        super::terminal_cli::type_into(pid, &format!("code -n {folder}"));
        let found = || sessions().iter().any(|line| line.contains(wanted));
        assert!(
            wait_long(found),
            "{folder}：{:?}\n{}\n{:?}\n{}",
            sessions(),
            world.control("")["http"],
            lines(),
            super::vscode::logs(&home.join(r".ioswitch\vscode"), &["Claude VSCode.log"])
        );
    }
    assert!(sessions().iter().all(|line| line.contains("--settings")));
    assert!(wait_long(|| world.saw("socks", "api.anthropic.com")));
    assert!(!world.saw("http", "anthropic"), "走了设置里写的代理");
    let left = fs::read_dir(home.join(".claude")).unwrap();
    assert_eq!(left.count(), 1, "动了用户原来的数据");
    core.stop().unwrap();
}
