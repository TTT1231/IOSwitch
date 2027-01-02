//! 账号的 ChatGPT 桌面应用。CI 没有装，用同样内核的 Edge 代替，测打开、同时开、停止和换线路。
//! 装了 ChatGPT 的电脑上另跑 `chatgpt_real_`，用没登录的窗口，不碰已登录的。

use std::{
    ffi::OsString,
    sync::atomic::{AtomicUsize, Ordering},
};

use ioswitch_desktop_lib::{
    accounts::Platform,
    browser::Browser,
    network::{DesktopOptions, Guard},
};
use ioswitch_terminal::{fence, process::Process};

use super::*;

/// 代替用的窗口一打开就访问它
const PAGE: &str = "chatgpt-page.test";

/// 局域网里的网页，也是一打开就访问
fn lan_page(world: &World) -> String {
    format!("{}:{}", lan_ip(), world.port("lan_a"))
}

struct Apps {
    // 先停内核和应用，再删临时目录
    core: Arc<Core>,
    profile: String,
    proxy: String,
    world: World,
}

impl Drop for Apps {
    fn drop(&mut self) {
        let _ = self.core.stop();
    }
}

impl Apps {
    fn new(real: bool) -> Self {
        let lan = (!real).then(lan_ip);
        let mut world = World::with_lan(lan);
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
        if real {
            let args = ["--force-renderer-accessibility"].map(OsString::from);
            world.settings.desktop.args = args.into();
            // 看着真的，确认不会误关自己打开的
            world.settings.desktop.guard = Guard::Store;
        } else {
            let inner = format!("http://{}/", lan_page(&world));
            world.settings.desktop = DesktopOptions {
                program: Some(Browser::Edge.find().unwrap()),
                args: [
                    "--no-first-run",
                    "--window-position=-32000,-32000",
                    &format!("https://{PAGE}/"),
                    &inner,
                ]
                .map(OsString::from)
                .into(),
                ..DesktopOptions::default()
            };
        }
        let core = world.open();
        let file = world.dir.join("airport.yaml");
        let nodes = ["出口", "备用"].map(|name| node(name, "socks5", world.port("socks")));
        fs::write(&file, proxies(&nodes)).unwrap();
        let proxy = import_file(&core, &file);
        let profile = core.create_profile("工作", &proxy, "出口").unwrap();
        core.activate(&profile).unwrap();
        core.watch_outside();
        if !real {
            core.trust_device(&lan_ip().to_string()).unwrap();
        }
        Self {
            core,
            profile,
            proxy,
            world,
        }
    }

    fn add(&self, name: &str) -> String {
        self.core
            .add_account(&self.profile, Platform::Gpt, name, Browser::Edge)
            .unwrap()
    }

    fn dir(&self, id: &str) -> PathBuf {
        self.world.dir.join("browsers").join(id)
    }

    /// 用这个账号窗口数据的主进程
    fn roots(&self, id: &str) -> Vec<u32> {
        let mark = format!("--user-data-dir={}", self.dir(id).join("Codex").display());
        let all = processes();
        let mine = all.processes().values().filter(|process| {
            let args: Vec<_> = process
                .cmd()
                .iter()
                .map(|arg| arg.to_string_lossy())
                .collect();
            args.iter().any(|arg| *arg == mark)
                && !args.iter().any(|arg| arg.starts_with("--type="))
        });
        mine.map(|process| process.pid().as_u32())
            .filter(|pid| alive(*pid))
            .collect()
    }

    fn open_ones(&self) -> Vec<String> {
        let desktop = self.core.snapshot().manager.desktop;
        let open = desktop.into_iter().filter(|item| item.open);
        open.map(|item| item.account).collect()
    }
}

/// 几个账号同时开，各用各的数据，都带断网标记，窗口里的网页经档案打开，信任的局域网设备直接连；再点回到原来的；停一个不影响另一个
#[test]
fn chatgpt_runs_once_per_account_side_by_side() {
    let apps = Apps::new(false);
    let core = &apps.core;
    let (a, b) = (apps.add("一号"), apps.add("二号"));
    thread::scope(|scope| {
        for id in [&a, &b] {
            scope.spawn(|| core.open_desktop(id).unwrap());
        }
    });
    let roots = [&a, &b].map(|id| apps.roots(id));
    assert!(roots.iter().all(|found| found.len() == 1), "{roots:?}");
    for root in roots.iter().flatten() {
        assert!(fence::marked(&Process::open_query(*root).unwrap()).unwrap());
    }
    assert!(
        wait_long(|| apps.world.saw("socks", PAGE)),
        "窗口里的网页没有经过档案"
    );
    let inner = lan_page(&apps.world);
    let reached = || {
        let log = core.network().log_since(0);
        log.lines()
            .any(|line| line.contains(&inner) && line.contains("DIRECT"))
    };
    assert!(wait_long(reached), "窗口访问不了局域网");
    for id in [&a, &b] {
        // 新建的项目和对话也放在账号自己的目录里，不放用户的「文档」
        let config = fs::read_to_string(apps.dir(id).join(".codex/config.toml")).unwrap();
        for name in ["ChatGPT", "Codex"] {
            let folder = apps.dir(id).join("Documents").join(name);
            assert!(folder.is_dir());
            assert!(config.contains(&*folder.to_string_lossy()), "{config}");
        }
    }
    let mut names = core.running_apps();
    names.sort();
    assert_eq!(names, ["GPT · 一号 ChatGPT", "GPT · 二号 ChatGPT"]);

    core.open_desktop(&a).unwrap();
    assert_eq!(apps.roots(&a), roots[0], "又开了一个");
    core.close_desktop(&a);
    assert_eq!(apps.roots(&a), [0u32; 0]);
    assert_eq!(apps.roots(&b), roots[1]);
    assert_eq!(apps.open_ones(), std::slice::from_ref(&b));

    // 自己退出的，卡片跟着变，留下的程序也收拾掉
    Process::open(roots[1][0]).unwrap().kill(0);
    assert!(wait(|| core.snapshot().manager.desktop.is_empty()));
    core.open_desktop(&b).unwrap();
    core.remove_account(&apps.profile, &b, None).unwrap();
    assert!(!apps.dir(&b).exists());
    assert_eq!(apps.roots(&b), [0u32; 0]);
}

/// 换节点后自动在新线路上重开，换档案和停止后不重开
#[test]
fn chatgpt_reopens_only_after_changing_the_line() {
    let apps = Apps::new(false);
    let core = &apps.core;
    let id = apps.add("主账号");
    core.open_desktop(&id).unwrap();
    let old = apps.roots(&id);
    core.set_line(&apps.profile, &apps.proxy, "备用").unwrap();
    assert!(old.iter().all(|pid| !alive(*pid)), "旧的没有关");
    assert!(wait_long(|| apps.open_ones() == [id.clone()]), "没有重开");
    assert_ne!(apps.roots(&id), old);
    assert!(core.snapshot().web_failures.is_empty());

    let other = core.create_profile("另一个", &apps.proxy, "出口").unwrap();
    core.activate(&other).unwrap();
    assert_eq!(apps.roots(&id), [0u32; 0]);
    core.activate(&apps.profile).unwrap();
    thread::sleep(Duration::from_secs(2));
    assert!(core.snapshot().manager.desktop.is_empty(), "自己重开了");
    core.open_desktop(&id).unwrap();
    core.stop().unwrap();
    assert_eq!(apps.roots(&id), [0u32; 0]);
    let error = core.open_desktop(&id).unwrap_err();
    assert!(error.contains("没有激活的档案"), "{error}");
}

/// 从外面打开的拦下并说一声。没有 GPT 账号、关掉开关、开始看着之前就开着的都不拦
#[test]
fn chatgpt_opened_outside_is_stopped() {
    let mut world = World::new();
    // 换个名字的系统程序当成外面的 ChatGPT
    let fake = world.dir.join("ChatGPT.exe");
    fs::copy(
        PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\PING.EXE"),
        &fake,
    )
    .unwrap();
    world.settings.desktop.guard = Guard::Program(fake.clone());
    let shown = Arc::new(AtomicUsize::new(0));
    let core = world.open();
    let count = shown.clone();
    core.set_show(move || {
        count.fetch_add(1, Ordering::Relaxed);
    });
    core.watch_outside();
    let start = || {
        Command::new(&fake)
            .args(["-n", "60", "127.0.0.1"])
            .stdout(Stdio::null())
            .spawn()
    };
    let told = || core.snapshot().outside;
    let file = world.dir.join("airport.yaml");
    fs::write(
        &file,
        proxies(&[node("出口", "socks5", world.port("socks"))]),
    )
    .unwrap();
    let proxy = import_file(&core, &file);
    let profile = core.create_profile("工作", &proxy, "出口").unwrap();
    core.add_account(&profile, Platform::Claude, "别家", Browser::Edge)
        .unwrap();
    let mut first = start().unwrap();
    thread::sleep(Duration::from_millis(600));
    assert!(
        told().is_none() && first.try_wait().unwrap().is_none(),
        "没有 GPT 账号也拦了"
    );

    // 有了 GPT 账号才开始看着，已经开着的不动，再点一次也只是回到它
    core.add_account(&profile, Platform::Gpt, "主账号", Browser::Edge)
        .unwrap();
    thread::sleep(Duration::from_millis(600));
    let mut second = start().unwrap();
    thread::sleep(Duration::from_millis(600));
    assert!(told().is_none() && first.try_wait().unwrap().is_none());
    assert!(second.try_wait().unwrap().is_none(), "先开的还在时也拦了");
    for child in [&mut first, &mut second] {
        child.kill().unwrap();
        child.wait().unwrap();
    }

    for time in 1..=2 {
        assert!(blocked(start()), "没有拦下");
        assert!(wait(|| shown.load(Ordering::Relaxed) == time), "没有说一声");
    }
    assert!(told().is_some());
    // 关掉后才写，写明关了什么、关没关成、谁打开的
    let logged = || world.logged("outside_app_closed");
    assert!(wait(|| logged().len() == 2), "{:?}", logged());
    for line in logged() {
        assert_eq!(line["error_code"], "opened_outside", "{line}");
        assert_eq!(line["result"], "success", "{line}");
        assert_eq!(line["details"]["app"], "ChatGPT", "{line}");
        assert_eq!(line["details"]["program"], "ChatGPT.exe", "{line}");
        assert!(line["details"]["opened_by"].is_string(), "{line}");
    }

    core.set_guard_app(Platform::Gpt, false).unwrap();
    let mut free = start().unwrap();
    thread::sleep(Duration::from_millis(600));
    assert!(free.try_wait().unwrap().is_none(), "关掉开关还在拦");
    core.set_guard_app(Platform::Gpt, true).unwrap();
    thread::sleep(Duration::from_millis(600));
    assert!(free.try_wait().unwrap().is_none(), "打开开关时关了正在用的");
    free.kill().unwrap();
    free.wait().unwrap();
    assert_eq!(shown.load(Ordering::Relaxed), 2);
}

/// 点没登录的窗口里的登录按钮
pub const SIGN_IN: &str = r#"
param([int]$Id)
[Console]::OutputEncoding=[Text.Encoding]::UTF8
Add-Type -AssemblyName UIAutomationClient,UIAutomationTypes
$A=[Windows.Automation.AutomationElement]; $T=[Windows.Automation.TreeScope]
$mine=New-Object Windows.Automation.PropertyCondition($A::ProcessIdProperty,$Id)
$button=New-Object Windows.Automation.PropertyCondition($A::ControlTypeProperty,[Windows.Automation.ControlType]::Button)
$end=(Get-Date).AddSeconds(40)
while((Get-Date) -lt $end){
  foreach($window in $A::RootElement.FindAll($T::Children,$mine)){
    foreach($found in $window.FindAll($T::Descendants,$button)){
      if($found.Current.Name -match 'sign in|log in|登录'){
        $found.Current.Name
        $found.GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke(); exit 0 } } }
  Start-Sleep -Milliseconds 500 }
foreach($window in $A::RootElement.FindAll($T::Children,$mine)){
  foreach($found in $window.FindAll($T::Descendants,[Windows.Automation.Condition]::TrueCondition)){ $found.Current.Name } }
exit 1
"#;

/// 点登录前后各看一次，登录页没打开时说明停在哪：点了哪个按钮，新启动了哪些程序，窗口在问什么。
/// 网址只写主机名，后面带着一次性的登录参数
pub struct Clues(Vec<u32>);

impl Clues {
    pub fn new() -> Self {
        Self(
            processes()
                .processes()
                .keys()
                .map(|pid| pid.as_u32())
                .collect(),
        )
    }

    pub fn show(&self, core: &Core, world: &World, clicked: &str) {
        eprintln!("点了「{}」", clicked.trim());
        eprintln!(
            "默认浏览器 {:?}",
            ioswitch_terminal::links::default_browser()
        );
        let shot = core.snapshot();
        let asked = shot.link.map(|link| link.host);
        let web: Vec<_> = shot.manager.web.iter().map(|web| web.open).collect();
        let failures: Vec<_> = shot.web_failures.iter().map(|item| &item.message).collect();
        eprintln!("等用户选账号 {asked:?}，账号的浏览器 {web:?}，没打开 {failures:?}");
        eprintln!("经档案访问过 {}", world.control("")["socks"]);
        let all = processes();
        for (pid, process) in all.processes() {
            if self.0.contains(&pid.as_u32()) {
                continue;
            }
            let args = process.cmd().iter().map(|arg| arg.to_string_lossy());
            let hosts: Vec<_> = args
                .filter_map(|arg| ioswitch_terminal::links::host(&arg).map(str::to_owned))
                .collect();
            let parent = process.parent().and_then(|pid| all.process(pid));
            let marked = Process::open_query(pid.as_u32()).and_then(|own| fence::marked(&own));
            eprintln!(
                "新程序 {:?}，由 {:?} 启动，标记 {:?}，网址 {hosts:?}，窗口 {:?}",
                process.name(),
                parent.map(|parent| parent.name()),
                marked.ok(),
                super::browser::titles(pid.as_u32())
            );
        }
    }
}

/// 真的 ChatGPT，没登录：同时开两个，登录页用账号自己的浏览器经档案打开，都不在本机查域名，再点回到原窗口，停止时正常退出
#[test]
#[ignore = "要装 ChatGPT，会弹出两个窗口"]
fn chatgpt_real_signs_in_through_the_account_browser() {
    let apps = Apps::new(true);
    let core = &apps.core;
    core.set_webrtc_guard(false).unwrap();
    let (a, b) = (apps.add("一号"), apps.add("二号"));
    let lookups = super::dns::Watch::new(&["openai.com", "chatgpt.com", "oaistatic.com"]);
    core.open_desktop(&a).unwrap();
    core.open_desktop(&b).unwrap();
    let roots = [&a, &b].map(|id| apps.roots(id));
    assert!(roots.iter().all(|found| found.len() == 1), "{roots:?}");
    // 后开的把它完全盖住时，它不画界面，按钮一直不出来。先回到前面，和用户点登录时一样
    core.open_desktop(&a).unwrap();
    let script = apps.world.dir.join("sign-in.ps1");
    fs::write(&script, format!("\u{feff}{SIGN_IN}")).unwrap();
    let clues = Clues::new();
    let clicked = Command::new("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script)
        .args(["-Id", &roots[0][0].to_string()])
        .output()
        .unwrap();
    let names = String::from_utf8_lossy(&clicked.stdout);
    assert!(
        clicked.status.success(),
        "没有找到登录按钮，窗口上是：{names}"
    );
    let opened = wait_long(|| apps.world.saw("socks", "auth.openai.com"));
    if !opened {
        clues.show(core, &apps.world, &names);
    }
    lookups.assert_none();
    assert!(opened, "登录页没有经档案打开");
    let web = core.snapshot().manager.web;
    assert!(web.len() == 1 && web[0].account == a && web[0].open);

    // 连着点几次回到窗口，不能当成从外面打开的
    for _ in 0..5 {
        core.open_desktop(&a).unwrap();
    }
    thread::sleep(Duration::from_millis(500));
    assert!(core.snapshot().outside.is_none(), "误拦了自己打开的");

    // 像从开始菜单打开一样，没有登录过的新目录，也不联网
    let dir = apps.world.dir.join("outside");
    let program = DesktopOptions::default().find(Platform::Gpt).unwrap();
    let begin = Instant::now();
    let mut outside = Command::new(program)
        .arg(format!("--user-data-dir={}", dir.display()))
        .arg("--proxy-server=http://127.0.0.1:9")
        .env("CODEX_HOME", apps.dir(&a).join(".codex"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    assert!(
        wait(|| outside.try_wait().unwrap().is_some()),
        "外面打开的没有关掉"
    );
    println!("外面打开的 {:?} 后关掉", begin.elapsed());
    assert!(core.snapshot().outside.is_some());
    assert!(
        roots.iter().flatten().all(|pid| alive(*pid)),
        "误关了自己打开的"
    );

    core.open_desktop(&a).unwrap();
    assert_eq!(apps.roots(&a), roots[0]);
    let begin = Instant::now();
    core.close_desktop(&a);
    assert!(begin.elapsed() < Duration::from_secs(4), "没有正常退出");
    assert_eq!(apps.roots(&b), roots[1]);
}
