//! 终端里打开的网页。日常浏览器用改了名字的 Cmd 代替，它真的运行起来就留下一个文件；
//! 账号网页版是本机真实的浏览器，账号网站由模拟线路回答。

use std::ffi::OsString;

use ioswitch_desktop_lib::{accounts::Platform, browser::Browser, network::DesktopOptions};
use ioswitch_terminal::webrtc::Policy;

use super::*;

struct Links {
    desktop: Desktop,
    profile: String,
    other: String,
    world: World,
}

impl Links {
    fn new() -> Self {
        Self::with(|_| {})
    }

    fn with(change: impl FnOnce(&mut World)) -> Self {
        let mut world = World::new();
        let browser = &mut world.settings.browser;
        browser.args = [
            "--ignore-certificate-errors",
            "--window-position=-32000,-32000",
        ]
        .map(OsString::from)
        .into();
        browser.policy =
            Policy::testing(&format!(r"Software\IOSwitch-test-{}", std::process::id()));
        change(&mut world);
        let (desktop, profile, other) = desktop(&mut world);
        desktop.core.set_webrtc_guard(false).unwrap();
        fs::copy(cmd(), world.dir.join("chrome.exe")).unwrap();
        fs::write(
            world.dir.join("page.cmd"),
            "@ping -n 2 127.0.0.1 > nul\r\n@echo %1 > \"%~dp0%~2.txt\"\r\n",
        )
        .unwrap();
        Self {
            desktop,
            profile,
            other,
            world,
        }
    }

    fn core(&self) -> &Arc<Core> {
        &self.desktop.core
    }

    fn add(&self, name: &str) -> String {
        self.core()
            .add_account(&self.profile, Platform::Claude, name, Browser::Edge)
            .unwrap()
    }

    /// 像不认 BROWSER 的程序那样启动日常浏览器。真的运行起来会留下 `<mark>.txt`
    fn everyday(&self, url: &str, mark: &str) -> String {
        let dir = self.world.dir.display();
        format!("start \"\" /b \"{dir}\\chrome.exe\" /d /c \"{dir}\\page.cmd\" {url} {mark}")
    }

    fn ran(&self, mark: &str) -> bool {
        self.world.dir.join(format!("{mark}.txt")).exists()
    }

    /// 等 IOSwitch 问用哪个账号打开这个网站，选 `account`，看它有没有经档案打开
    fn choose(&self, host: &str, account: &str) -> bool {
        let asked = || self.core().snapshot().link.filter(|link| link.host == host);
        assert!(wait(|| asked().is_some()), "没有问用哪个账号打开 {host}");
        assert!(!self.world.saw("socks", host), "没选就打开了 {host}");
        self.core()
            .choose_link(asked().unwrap().seq, account)
            .unwrap();
        self.opened(host)
    }

    /// 账号网页版经档案打开了这个网站
    fn opened(&self, host: &str) -> bool {
        let end = Instant::now() + Duration::from_secs(40);
        while Instant::now() < end {
            if self.world.saw("socks", host) {
                return true;
            }
            thread::sleep(Duration::from_millis(200));
        }
        false
    }

    fn managed_cmd(&self) -> u32 {
        self.core()
            .network()
            .launch_terminal(
                &shell_app("Cmd", cmd(), &self.world.dir),
                Shell::Cmd,
                None,
                None,
            )
            .unwrap()
    }

    fn plain_cmd(&self) -> Child {
        let dir = &self.world.dir;
        without_proxies(Command::new(&self.desktop.cli).arg("-c").current_dir(dir))
            .env("ComSpec", cmd())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(fs::File::create(dir.join("plain.log")).unwrap())
            .spawn()
            .unwrap()
    }
}

impl Drop for Links {
    fn drop(&mut self) {
        let _ = self.core().stop();
    }
}

/// 只有一个账号也要问。认 BROWSER 的程序和直接启动日常浏览器的程序都一样，日常浏览器不会运行
#[test]
fn links_in_a_managed_terminal_open_in_the_account_page() {
    let links = Links::new();
    let account = links.add("主号");
    let shell = links.managed_cmd();
    type_into(shell, "\"%BROWSER%\" https://claude.ai/oauth/authorize?a=1");
    assert!(links.choose("claude.ai", &account), "认 BROWSER 的程序");
    type_into(
        shell,
        &links.everyday("https://console.anthropic.com/oauth", "outside"),
    );
    assert!(
        links.choose("console.anthropic.com", &account),
        "直接启动浏览器的程序"
    );
    assert!(!links.ran("outside"), "日常浏览器运行了");
    assert!(links.core().snapshot().web_failures.is_empty());
}

/// 本机网页和网页文件也用账号的浏览器打开。落到日常浏览器的话，它会带着断网标记启动，
/// 之后用户自己用它也上不了外网
#[test]
fn local_pages_open_in_the_account_page_too() {
    let links = Links::new();
    let core = links.core();
    let account = links.add("主号");
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    let asked = Arc::new(std::sync::Mutex::new(String::new()));
    let seen = asked.clone();
    thread::spawn(move || {
        for stream in server.incoming() {
            let Ok(mut stream) = stream else { return };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
            let mut buffer = [0; 4096];
            let size = stream.read(&mut buffer).unwrap_or(0);
            let head = String::from_utf8_lossy(&buffer[..size]).into_owned();
            seen.lock().unwrap().push_str(&head);
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        }
    });
    let opened = |name: &str, page: &str| {
        let link = || core.snapshot().link.filter(|link| link.host == name);
        assert!(wait(|| link().is_some()), "没有问用哪个账号打开 {name}");
        core.choose_link(link().unwrap().seq, &account).unwrap();
        let wanted = format!("GET /{page} ");
        assert!(
            wait_long(|| asked.lock().unwrap().contains(&wanted)),
            "{name} 没有打开"
        );
    };
    let shell = links.managed_cmd();
    let url = format!("http://localhost:{port}/direct");
    type_into(shell, &links.everyday(&url, "local"));
    opened("localhost", "direct");
    type_into(
        shell,
        &format!("\"%BROWSER%\" http://127.0.0.1:{port}/variable"),
    );
    opened("127.0.0.1", "variable");

    let file = links.world.dir.join("做好的 report.html");
    let text = format!("<script>location = 'http://localhost:{port}/file'</script>");
    fs::write(&file, text).unwrap();
    core.open_link(&file.to_string_lossy()).unwrap();
    opened("做好的 report.html", "file");
    assert!(!links.ran("local"), "日常浏览器运行了");

    // 像 `start chrome` 那样不带网址，也用账号的浏览器
    core.network().close_browser(&account);
    assert!(wait(|| core.snapshot().manager.web.is_empty()));
    let chrome = links.world.dir.join("chrome.exe");
    let running = || {
        let all = processes();
        let mut all = all.processes().values();
        all.any(|process| process.exe() == Some(&chrome) && alive(process.pid().as_u32()))
    };
    type_into(shell, &format!("start \"\" \"{}\"", chrome.display()));
    let link = || core.snapshot().link.filter(|link| link.host.is_empty());
    assert!(wait(|| link().is_some()), "没有问用哪个账号打开");
    assert!(wait(|| !running()), "日常浏览器还开着");
    core.choose_link(link().unwrap().seq, &account).unwrap();
    let web = core.snapshot().manager.web;
    assert!(web.len() == 1 && web[0].account == account && web[0].open);
}

/// 普通连接也一样。档案停了以后不打开网页，也不放日常浏览器去直连
#[test]
fn links_in_a_plain_connection_open_until_the_profile_stops() {
    let links = Links::new();
    let account = links.add("主号");
    let mut child = links.plain_cmd();
    let mut input = child.stdin.take().unwrap();
    let mut run = |line: &str| write!(input, "{line}\r\n").unwrap();
    run("\"%BROWSER%\" https://claude.ai/oauth/authorize?a=1");
    assert!(links.choose("claude.ai", &account), "认 BROWSER 的程序");
    run(&links.everyday("https://console.anthropic.com/oauth", "outside"));
    assert!(
        links.choose("console.anthropic.com", &account),
        "直接启动浏览器的程序"
    );

    links.core().stop().unwrap();
    run(&links.everyday("https://claude.com/after-stop", "stopped"));
    run("\"%BROWSER%\" https://claude.com/after-stop || echo %errorlevel% > refused.txt");
    assert!(wait(|| links.ran("refused")), "档案停了却没有报错");
    let shown = read_when_ready(&links.world.dir.join("plain.log"), |text| {
        text.matches("原连接已失效，网页没有打开").count() == 2
    });
    assert!(
        shown.contains("登录账号请用 ioswitch -c --managed"),
        "{shown}"
    );
    // 切到别的档案，也不能用那个档案的账号打开
    links.core().activate(&links.other).unwrap();
    run(&links.everyday("https://claude.com/after-switch", "switched"));
    thread::sleep(Duration::from_secs(2));
    assert!(!links.world.saw("socks", "claude.com"));
    for mark in ["outside", "stopped", "switched"] {
        assert!(!links.ran(mark), "日常浏览器运行了：{mark}");
    }
    run("exit 0");
    drop(input);
    assert!(child.wait().unwrap().success());
}

/// 每次都由用户选，哪个平台的账号都行。网页不丢，选好就打开
#[test]
fn links_always_ask_and_any_account_can_open_them() {
    let links = Links::new();
    let core = links.core();
    let shown = Arc::new(AtomicUsize::new(0));
    let count = shown.clone();
    core.set_show(move || {
        count.fetch_add(1, Ordering::SeqCst);
    });
    core.open_link("https://claude.ai/oauth/none").unwrap();
    let first = core.snapshot().link.expect("没有账号时没有提示");
    assert_eq!(
        (first.host.as_str(), first.path.as_str()),
        ("claude.ai", "/oauth/none")
    );
    assert!(first.kind == Some(Platform::Claude));

    let gpt = core
        .add_account(&links.profile, Platform::Gpt, "主号", Browser::Edge)
        .unwrap();
    links.add("主号");
    core.open_link("https://claude.ai/oauth/one").unwrap();
    let second = core.snapshot().link.unwrap();
    assert!(second.seq > first.seq);
    assert_eq!(shown.load(Ordering::SeqCst), 2, "没有显示主窗口");
    assert!(
        core.choose_link(first.seq, &gpt).is_err(),
        "旧的网页还能打开"
    );
    assert!(links.choose("claude.ai", &gpt), "不能用别的平台的账号打开");
    assert!(core.snapshot().link.is_none());

    // 认不出平台的网站也一样；关掉提示就不再问
    core.open_link("https://github.com/login/device").unwrap();
    let other = core.snapshot().link.unwrap();
    assert!(other.kind.is_none());
    // 弹窗还开着时又打开同一个，不重新问，只把它带到前面
    core.open_link("https://github.com/login/device").unwrap();
    assert_eq!(core.snapshot().link.unwrap().seq, other.seq);
    assert_eq!(shown.load(Ordering::SeqCst), 4);
    core.dismiss_link(other.seq);
    assert!(core.snapshot().link.is_none());
    // 程序连着打开两次的不再问，用户关掉后再点的要问
    core.open_link("https://github.com/login/device").unwrap();
    assert!(core.snapshot().link.is_none());
    thread::sleep(Duration::from_millis(1100));
    core.open_link("https://github.com/login/device").unwrap();
    let again = core.snapshot().link.expect("再点一次没有反应");
    assert!(again.seq > other.seq);
    core.dismiss_link(again.seq);
    for bad in ["javascript:alert(1)", "https://", "report.html"] {
        assert!(core.open_link(bad).is_err(), "{bad}");
    }
}

/// ChatGPT 里点开的网页，和它的终端里打开的，都不问，直接用这个账号自己的浏览器。
/// 用 Cmd 代替 ChatGPT：先开一个窗口，再执行放进来的命令
#[test]
fn links_in_chatgpt_open_in_its_own_account() {
    let links = Links::with(|world| {
        let app = world.dir.join("app.cmd");
        let edge = Browser::Edge.find().unwrap();
        let (dir, edge) = (world.dir.display(), edge.display());
        let text = format!(
            "@start \"\" \"{edge}\" \"--user-data-dir=%CODEX_ELECTRON_USER_DATA_PATH%\" --no-first-run \
             --proxy-server=http://127.0.0.1:9 --window-position=-32000,-32000 about:blank\r\n\
             :next\r\n\
             @ping -n 2 127.0.0.1 > nul\r\n\
             @if exist \"{dir}\\click.cmd\" call \"{dir}\\click.cmd\" & del \"{dir}\\click.cmd\"\r\n\
             @goto next\r\n"
        );
        fs::write(&app, text).unwrap();
        world.settings.desktop = DesktopOptions {
            program: Some(cmd()),
            args: ["/d", "/c"]
                .map(OsString::from)
                .into_iter()
                .chain([app.into()])
                .collect(),
            ..DesktopOptions::default()
        };
    });
    let core = links.core();
    let add = |name| {
        core.add_account(&links.profile, Platform::Gpt, name, Browser::Edge)
            .unwrap()
    };
    let (_other, account) = (add("别的"), add("主号"));
    core.open_desktop(&account).unwrap();
    let run = |text: String| {
        let file = links.world.dir.join("click.tmp");
        fs::write(&file, format!("@{text}\r\n")).unwrap();
        fs::rename(file, links.world.dir.join("click.cmd")).unwrap();
    };
    // 第一个要先打开浏览器，第二个在开着的窗口里新开标签页
    run(links.everyday("https://auth.openai.com/authorize", "app"));
    assert!(links.opened("auth.openai.com"), "应用里点的网页");
    assert!(wait(|| !links.world.dir.join("click.cmd").exists()));
    let line = links.everyday("https://github.com/login/device", "terminal");
    fs::write(links.world.dir.join("terminal.cmd"), format!("@{line}\r\n")).unwrap();
    let inner = links.world.dir.join("terminal.cmd");
    run(format!("cmd /d /c \"{}\"", inner.display()));
    assert!(links.opened("github.com"), "终端里打开的网页");
    let shot = core.snapshot();
    assert!(shot.link.is_none(), "不该问用哪个账号");
    assert!(shot.web_failures.is_empty());
    let web = shot.manager.web;
    assert!(web.len() == 1 && web[0].account == account && web[0].open);
    assert!(
        !links.ran("app") && !links.ran("terminal"),
        "日常浏览器运行了"
    );
}
