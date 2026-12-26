//! 账号网页版。用本机真实的 Edge 和 Chrome、真实内核和模拟线路，窗口放在屏幕外。
//! 数据目录都是临时的，账号网站由模拟线路回答，不访问外网，也不碰日常浏览器和真正的策略。

use std::ffi::OsString;

use ioswitch_desktop_lib::{
    accounts::Platform,
    browser::{Browser, check::Match},
    network::WebState,
};
use ioswitch_terminal::{
    fence::{self, Fence, Problem},
    process::Process,
    webrtc::{Policy, Root, read_text},
};

use super::{direct::Direct, poll::Poll, *};

/// Edge 的新标签页从这里加载，域名后缀随地区变
const NEW_TAB: &str = "ntp.msn.";
const LINES: [(&str, &str, &str); 2] = [("出口", "socks5", "socks"), ("备用", "http", "http")];

struct Web {
    // 先停内核和浏览器，再删临时目录
    core: Arc<Core>,
    profile: String,
    proxy: String,
    world: World,
}

impl Web {
    fn new() -> Self {
        Self::with(|_| {})
    }

    fn with(change: impl FnOnce(&mut Settings)) -> Self {
        let mut world = World::new();
        let browser = &mut world.settings.browser;
        browser.args = [
            // 模拟的网站和出口检测用自签证书
            "--ignore-certificate-errors",
            "--window-position=-32000,-32000",
        ]
        .map(OsString::from)
        .into();
        browser.policy =
            Policy::testing(&format!(r"Software\IOSwitch-test-{}", std::process::id()));
        change(&mut world.settings);
        let core = world.open();
        let file = world.dir.join("airport.yaml");
        fs::write(
            &file,
            proxies(&LINES.map(|(name, kind, port)| node(name, kind, world.port(port)))),
        )
        .unwrap();
        let proxy = import_file(&core, &file);
        let profile = core.create_profile("工作", &proxy, "出口").unwrap();
        core.activate(&profile).unwrap();
        Self {
            core,
            profile,
            proxy,
            world,
        }
    }

    fn add(&self, kind: Platform, name: &str, browser: Browser) -> String {
        self.core
            .add_account(&self.profile, kind, name, browser)
            .unwrap()
    }

    fn states(&self) -> Vec<WebState> {
        self.core.snapshot().manager.web
    }

    fn is_open(&self, account: &str) -> bool {
        self.states()
            .iter()
            .any(|web| web.account == account && web.open)
    }

    fn dir(&self, account: &str) -> PathBuf {
        self.world.dir.join("browsers").join(account)
    }

    /// 浏览器里的用户文件夹
    fn user(&self, account: &str, browser: Browser) -> PathBuf {
        self.dir(account).join(browser.folder()).join(&account[..8])
    }

    /// 用这个账号目录的浏览器主进程
    fn roots(&self, account: &str) -> Vec<u32> {
        let mark = format!("--user-data-dir={}", self.dir(account).display());
        processes()
            .processes()
            .values()
            .filter(|process| {
                let args: Vec<_> = process
                    .cmd()
                    .iter()
                    .map(|arg| arg.to_string_lossy())
                    .collect();
                args.iter().any(|arg| arg.starts_with(&mark))
                    && !args.iter().any(|arg| arg.starts_with("--type="))
            })
            .filter(|process| alive(process.pid().as_u32()))
            .map(|process| process.pid().as_u32())
            .collect()
    }

    fn visited(&self, site: &str) -> bool {
        self.world.saw("socks", site) || self.world.saw("http", site)
    }

    fn core_pid(&self) -> u32 {
        self.core.snapshot().manager.endpoint.unwrap().core_pid
    }

    /// 新建账号并打开，等到窗口出来。Chrome 的 WebRTC 策略要管理员才能写，先关掉防护
    fn open(&self, browser: Browser) -> String {
        self.core.set_webrtc_guard(false).unwrap();
        let id = self.add(Platform::Gpt, browser.name(), browser);
        self.core.open_web(&id).unwrap();
        // 机器忙时，刚打开的进程不一定马上查得到
        assert!(
            wait_long(|| self
                .roots(&id)
                .first()
                .is_some_and(|root| !titles(*root).is_empty())),
            "{browser:?} 没有窗口"
        );
        id
    }

    /// 在已经开着的浏览器里新开一个标签页：同一个目录再启动一次，浏览器会转交给它
    fn visit(&self, account: &str, browser: Browser, url: &str) {
        let entries = self.core.snapshot().browsers;
        let entry = entries.iter().find(|entry| entry.id == browser).unwrap();
        let mut dir = OsString::from("--user-data-dir=");
        dir.push(self.dir(account).join(browser.folder()));
        let opened = Command::new(&entry.program)
            .arg(dir)
            .arg(format!("--profile-directory={}", &account[..8]))
            // 万一没有转交，自己打开了，也连不出去
            .arg("--proxy-server=http://127.0.0.1:9")
            .arg(url)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(opened.success());
    }

    fn assert_blocked(&self, account: &str, message: &str) {
        let error = self.core.open_web(account).unwrap_err();
        assert!(error.contains(message), "{error}");
        assert!(self.states().is_empty());
        assert!(!self.visited(NEW_TAB), "没通过却打开了窗口");
        assert_eq!(self.roots(account), NONE);
    }
}

impl Drop for Web {
    fn drop(&mut self) {
        let _ = self.core.stop();
    }
}

/// 页面请求成功和失败的次数
fn counts(poll: &Poll) -> (usize, usize) {
    let results = poll.results();
    let ok = results.iter().flatten().count();
    (ok, results.len() - ok)
}

/// 一个进程和它的全部子进程
fn tree(root: u32) -> Vec<u32> {
    let system = processes();
    let started = |pid: u32| system.process(Pid::from_u32(pid)).map(|it| it.start_time());
    let mut found = vec![root];
    let mut next = 0;
    while let Some(&parent) = found.get(next) {
        next += 1;
        for process in system.processes().values() {
            let pid = process.pid().as_u32();
            // 进程号会重用：比父进程还早启动的，父进程其实是另一个已经退出的
            if process.parent() == Some(Pid::from_u32(parent))
                && Some(process.start_time()) >= started(parent)
                && !found.contains(&pid)
            {
                found.push(pid);
            }
        }
    }
    found.retain(|pid| alive(*pid));
    found
}

/// 还没退出的进程的名字和参数，写进失败信息
fn still_running(pids: &[u32]) -> Vec<String> {
    let system = processes();
    pids.iter()
        .filter(|pid| alive(**pid))
        .map(|pid| match system.process(Pid::from_u32(*pid)) {
            Some(process) => format!("{pid} {:?}", process.cmd()),
            None => pid.to_string(),
        })
        .collect()
}

fn kill(pid: u32) {
    let out = Command::new("taskkill")
        .args(["/F", "/PID", &pid.to_string()])
        .output()
        .unwrap();
    assert!(out.status.success(), "没能结束进程 {pid}");
}

fn preferences(user: &Path) -> Json {
    serde_json::from_slice(&fs::read(user.join("Preferences")).unwrap()).unwrap()
}

#[test]
fn web_stays_closed_without_the_fence() {
    let web = Web::with(|settings| {
        settings.fence = Some(Fence::testing(|| Ok(()), || Err(Problem::Open)));
    });
    let id = web.add(Platform::Gpt, "主账号", Browser::Edge);
    web.assert_blocked(&id, "断网保护没有生效");
}

/// 同一档案里 Edge 和 Chrome 一起开：核对通过才访问网站，重复点不多开，停档时自己退出
#[test]
fn web_opens_each_account_in_its_own_browser() {
    let web = Web::new();
    // 真正的 Chrome 策略要管理员才能写，这里只测 Edge 的防护
    web.core.set_webrtc_guard(false).unwrap();
    let gpt = web.add(Platform::Gpt, "主账号", Browser::Edge);
    let claude = web.add(Platform::Claude, "工作", Browser::Chrome);
    thread::scope(|scope| {
        for id in [&gpt, &claude] {
            scope.spawn(|| web.core.open_web(id).unwrap());
        }
    });
    assert!(web.is_open(&gpt) && web.is_open(&claude));
    assert!(wait_long(|| web.visited(NEW_TAB)), "没有打开新标签页");
    let mut apps = web.core.running_apps();
    apps.sort();
    assert_eq!(apps, ["Claude · 工作 网页版", "GPT · 主账号 网页版"]);
    for web in web.states() {
        let check = web.check.unwrap();
        assert_eq!(check.exit.result, Match::Same);
        assert_eq!(check.exit.actual.as_deref(), Some(EXIT));
    }
    // 直连外网由断网保护按标记拦下
    for account in [&gpt, &claude] {
        let root = Process::open_query(web.roots(account)[0]).unwrap();
        assert!(fence::marked(&root).unwrap(), "浏览器没有带标记");
    }
    let root = web.roots(&gpt);
    assert_eq!(root.len(), 1);
    web.core.open_web(&gpt).unwrap();
    assert_eq!(web.roots(&gpt), root, "重复点又开了一个");

    // 等窗口出来再关，和用户的操作一样
    thread::sleep(Duration::from_secs(2));
    for site in ["chatgpt.com", "claude.ai"] {
        assert!(!web.visited(site), "自己打开了 {site}");
    }
    web.core.stop().unwrap();
    assert_eq!(web.roots(&gpt), NONE);
    assert_eq!(web.roots(&claude), NONE);
    for (id, browser) in [(&gpt, Browser::Edge), (&claude, Browser::Chrome)] {
        let dir = web.user(id, browser);
        let browser = browser.name();
        assert_eq!(
            preferences(&dir)["profile"]["exit_type"],
            "Normal",
            "{browser}"
        );
        // 新账号的默认收藏，浏览器认得并重新保存过，补上了校验值
        assert_eq!(
            preferences(&dir)["bookmark_bar"]["show_on_all_tabs"],
            true,
            "{browser}"
        );
        let saved: Json =
            serde_json::from_slice(&fs::read(dir.join("Bookmarks")).unwrap()).unwrap();
        let sites = saved["roots"]["bookmark_bar"]["children"]
            .as_array()
            .unwrap();
        assert_eq!(sites.len(), 4, "{browser}");
        assert!(saved["checksum"].is_string(), "{browser} 没有读收藏");
    }
    assert_eq!(
        preferences(&web.user(&gpt, Browser::Edge))["profile"]["name"],
        "GPT · 主账号"
    );
    // Edge 认得关掉推广的设置，运行过也没有改回去
    let page = preferences(&web.user(&gpt, Browser::Edge))["ntp"].clone();
    assert_eq!(page["hide_default_top_sites"], true);
    assert_eq!(page["news_feed_display"], "off");
    let choices = page["record_user_choices"].as_array().unwrap();
    for setting in [
        "ntp.show_copilot_suggestions_toggle",
        "ntp.topsites_open_in_new_tab",
    ] {
        let choice = choices.iter().find(|choice| choice["setting"] == setting);
        assert_eq!(choice.unwrap()["value"], false, "{setting}");
    }
}

/// 出口对不上、一直查不到时不打开，不访问账号网站，也不留进程。第一次超时会重试
#[test]
fn web_stays_closed_unless_the_exit_matches() {
    let web = Web::with(|settings| {
        let log = settings.log_file.with_file_name("net.json");
        let mut arg = OsString::from("--log-net-log=");
        arg.push(log);
        settings.browser.args.push(arg);
    });
    let id = web.add(Platform::Gpt, "主账号", Browser::Edge);
    web.world.control("web_exit=198.51.100.9");
    web.assert_blocked(&id, "出口 IP 与档案不一致");
    web.world.control("web_exit=&web_hang=2");
    let before = web.world.control("")["web_exit"].as_u64().unwrap();
    web.assert_blocked(&id, "查不到出口 IP");
    assert_eq!(
        web.world.control("")["web_exit"].as_u64().unwrap(),
        before + 2
    );
    web.world.control("web_hang=1");
    web.core.open_web(&id).unwrap();
    assert!(web.is_open(&id));
    // Edge 会提示关闭自带的扩展，IOSwitch 替用户关掉，窗口还在
    let root = web.roots(&id)[0];
    thread::sleep(Duration::from_secs(8));
    let titles = titles(root);
    let notice = ["开发人员模式", "developer mode"];
    assert!(
        !titles
            .iter()
            .any(|title| notice.iter().any(|text| title.contains(text))),
        "{titles:?}"
    );
    assert!(
        titles.iter().any(|title| title.contains("GPT · 主账号")),
        "{titles:?}"
    );
    // 浏览器自己的网络日志里没有直接发往 DNS 服务器的 UDP，也没有 QUIC
    web.core.network().close_browser(&id);
    let log = fs::read_to_string(web.world.dir.join("net.json")).unwrap();
    assert!(log.contains(NEW_TAB), "没有记下网络日志");
    // 日志里还会列出系统的 DNS 设置，只看真正发出去的
    let sent = log
        .lines()
        .filter(|line| line.contains("\"address\":") && line.contains(":53\""));
    assert_eq!(sent.count(), 0, "浏览器直接查了本机 DNS");
    let events = log.split("\"events\":").nth(1).unwrap();
    assert!(!events.contains("connection_id"), "浏览器用了 QUIC");
}

/// 从后台核对到打开后 30 秒，两个浏览器的全部进程都只连本机的代理。
/// Windows 登录了微软账号的电脑上，Edge 会自己直连微软取账号资料，没登录的测不出这一项
#[test]
fn web_never_connects_around_the_proxy() {
    let web = Web::new();
    web.core.set_webrtc_guard(false).unwrap();
    let gpt = web.add(Platform::Gpt, "主账号", Browser::Edge);
    let claude = web.add(Platform::Claude, "工作", Browser::Chrome);
    let direct = Direct::watch();
    thread::scope(|scope| {
        for id in [&gpt, &claude] {
            scope.spawn(|| web.core.open_web(id).unwrap());
        }
    });
    thread::sleep(Duration::from_secs(30));
    assert!(web.is_open(&gpt) && web.is_open(&claude));
    let seen = direct.finish();
    assert!(seen.proxied, "没有看到浏览器的连接");
    assert!(seen.peers.is_empty(), "浏览器直接连了 {:?}", seen.peers);
}

/// 网页用 IPv6 也绕不过档案：域名交给节点解析，IPv6 地址被内核拒绝，
/// 代理被扩展改掉时直连也会被断网保护拦下。地址是文档专用的，不通向任何机器
#[test]
fn web_never_leaks_over_ipv6() {
    const REFUSED: &str = "[2001:db8::2]";
    const BYPASS: &str = "[2001:db8::1]";
    // 浏览器自己解析这个域名就会连到这里
    let direct = TcpListener::bind("[::1]:0").unwrap();
    direct.set_nonblocking(true).unwrap();
    let port = direct.local_addr().unwrap().port();
    let web = Web::with(|settings| {
        let log = settings.log_file.with_file_name("net.json");
        let args = [
            format!("--log-net-log={}", log.display()),
            format!("--host-resolver-rules=MAP v6.test [::1]:{port}"),
            // 和扩展改掉代理一样，这个地址不走代理
            format!("--proxy-bypass-list={BYPASS}"),
        ];
        settings.browser.args.extend(args.map(OsString::from));
    });
    for browser in [Browser::Edge, Browser::Chrome] {
        let offset = web.core.network().log_offset();
        let id = web.open(browser);
        let [named, refused, bypass] = ["v6.test", REFUSED, BYPASS].map(|host| {
            let poll = Poll::start(&format!("https://{host}/"), "no-cors");
            web.visit(&id, browser, &poll.url);
            poll
        });
        assert!(
            wait_long(|| counts(&named).0 > 0 && counts(&refused).1 > 0 && counts(&bypass).1 > 0),
            "{browser:?} 没有结果：{:?}",
            [&named, &refused, &bypass].map(counts)
        );
        assert_eq!(counts(&refused).0 + counts(&bypass).0, 0, "{browser:?}");
        let log = web.core.network().log_since(offset);
        let hit = |host: &str, result: &str| {
            log.lines()
                .any(|line| line.contains(host) && line.contains(result))
        };
        assert!(hit("v6.test:443", "profile-proxy"), "{browser:?}：{log}");
        assert!(hit("2001:db8::2", "REJECT"), "{browser:?}：{log}");
        assert!(!log.contains("2001:db8::1"), "{browser:?} 没有直连：{log}");

        web.core.network().close_browser(&id);
        let codes = connect_errors(&web.world.dir.join("net.json"), BYPASS);
        println!("{browser:?} 直连 IPv6 的结果：{codes:?}");
        // 10013 是 Windows 说不允许连接。电脑没有 IPv6 时报的是没有路由
        assert!(
            !codes.is_empty() && codes.iter().all(|code| [10013, 10051].contains(code)),
            "{browser:?} 直连 IPv6 没有被拦下：{codes:?}"
        );
    }
    assert!(direct.accept().is_err(), "浏览器绕过了代理");
}

/// 浏览器的网络日志里，直接连这个地址时 Windows 报的错误
fn connect_errors(log: &Path, host: &str) -> Vec<i64> {
    let text = fs::read_to_string(log).unwrap();
    // 一行一个事件
    let events: Vec<Json> = text
        .lines()
        .filter_map(|line| serde_json::from_str(line.trim_end_matches(',')).ok())
        .collect();
    let address = format!("{host}:443");
    let tried: Vec<_> = events
        .iter()
        .filter(|event| event["params"]["address"] == address.as_str())
        .map(|event| (&event["source"]["id"], &event["type"]))
        .collect();
    events
        .iter()
        .filter(|event| tried.contains(&(&event["source"]["id"], &event["type"])))
        .filter_map(|event| event["params"]["os_error"].as_i64())
        .collect()
}

/// Edge 的扩展没加载、Chrome 的系统策略不在时，启动参数仍然挡住 WebRTC 直连，核对照样通过。
/// 这里的策略写在测试用的键里，Chrome 读不到
#[test]
fn web_is_guarded_without_the_extension_or_policy() {
    let web = Web::with(|settings| {
        settings.browser.args.push("--disable-extensions".into());
    });
    let gpt = web.add(Platform::Gpt, "主账号", Browser::Edge);
    let claude = web.add(Platform::Claude, "工作", Browser::Chrome);
    thread::scope(|scope| {
        for id in [&gpt, &claude] {
            scope.spawn(|| web.core.open_web(id).unwrap());
        }
    });
    assert!(web.is_open(&gpt) && web.is_open(&claude));
}

/// 防护都没生效时，核对页要测出 WebRTC 直连，不打开窗口。同一个参数写两次只认最后一个，用它盖掉兜底的
#[test]
fn web_stays_closed_when_webrtc_is_unguarded() {
    let web = Web::with(|settings| {
        // 没防住时会一直重测到快到上限，测试平时用的上限太久
        settings.browser.check = Duration::from_secs(30);
        settings.browser.args.extend(
            [
                "--disable-extensions",
                "--webrtc-ip-handling-policy=default",
            ]
            .map(OsString::from),
        );
    });
    let gpt = web.add(Platform::Gpt, "主账号", Browser::Edge);
    let claude = web.add(Platform::Claude, "工作", Browser::Chrome);
    thread::scope(|scope| {
        for id in [&gpt, &claude] {
            scope.spawn(|| {
                let error = web.core.open_web(id).unwrap_err();
                assert!(error.contains("WebRTC 防护未开启"), "{error}");
            });
        }
    });
    // 写扩展或策略失败也是同样的提示，确认两个浏览器都真的核对过
    assert!(web.world.control("")["web_exit"].as_u64().unwrap() >= 2);
    assert!(web.states().is_empty());
    assert!(!web.visited(NEW_TAB), "没通过却打开了窗口");
    assert_eq!(web.roots(&gpt), NONE);
    assert_eq!(web.roots(&claude), NONE);
}

/// 新目录自动登录了微软账号时不打开，并清掉这个目录。以前就有的目录里是用户自己登录的，不能清
#[test]
fn web_clears_only_a_new_directory_signed_in_by_itself() {
    const SIGNED_IN: &str = r#"{"account_info":[{"account_id":"1"}]}"#;
    let web = Web::with(|settings| {
        // CI 没有登录微软账号。让 Edge 用别的用户文件夹，账号文件夹里的登录由测试来写，不会被 Edge 盖掉。
        let arg = "--profile-directory=Elsewhere";
        settings.browser.args.push(arg.into());
    });
    web.core.set_webrtc_guard(false).unwrap();
    let new = web.add(Platform::Gpt, "新账号", Browser::Edge);
    let old = web.add(Platform::Gpt, "旧账号", Browser::Edge);
    let prefs = |id: &str| web.user(id, Browser::Edge).join("Preferences");
    let keep = web.user(&old, Browser::Edge).join("keep.txt");
    fs::create_dir_all(keep.parent().unwrap()).unwrap();
    fs::write(&keep, "登录").unwrap();
    fs::write(prefs(&old), SIGNED_IN).unwrap();

    // 第一次查出口不回应，留出时间写登录
    web.world.control("web_hang=1");
    thread::scope(|scope| {
        scope.spawn(|| {
            assert!(wait_long(|| web.world.control("")["web_exit"] != 0));
            fs::write(prefs(&new), SIGNED_IN).unwrap();
        });
        web.assert_blocked(&new, "自动登录了微软账号");
    });
    assert!(!web.dir(&new).join("edge").exists(), "没有清掉新目录");
    assert!(!web.dir(&new).join("edge.json").exists());

    web.core.open_web(&old).unwrap();
    assert!(web.is_open(&old));
    let used = web.dir(&old).join("edge/Elsewhere");
    assert!(used.is_dir(), "Edge 没有用别的用户文件夹");
    assert!(keep.exists(), "清掉了用户的数据");
    let signed_in = &preferences(&web.user(&old, Browser::Edge))["account_info"];
    assert_eq!(signed_in[0]["account_id"], "1");
}

/// 浏览器一直不交回结果时，到了整体上限就结束它，不等它自己退出
#[test]
fn web_stays_closed_when_the_check_times_out() {
    let web = Web::with(|settings| {
        settings.browser.check = Duration::from_secs(5);
        // 一次请求就比整体上限久
        settings.browser.request = Duration::from_secs(30);
    });
    web.core.set_webrtc_guard(false).unwrap();
    let id = web.add(Platform::Gpt, "主账号", Browser::Edge);
    web.world.control("web_hang=99");
    web.assert_blocked(&id, "核对超时");
    let log = fs::read_to_string(web.world.dir.join("exit-probe.log")).unwrap();
    assert!(log.contains("失败：浏览器没有按时交回结果"), "{log}");
}

/// 核对到一半浏览器自己退出时马上报错，不等到超时。再点一次能打开
#[test]
fn web_can_be_retried_after_the_browser_exits_during_the_check() {
    let web = Web::with(|settings| settings.browser.request = Duration::from_secs(8));
    web.core.set_webrtc_guard(false).unwrap();
    let id = web.add(Platform::Gpt, "主账号", Browser::Edge);
    web.world.control("web_hang=99");
    thread::scope(|scope| {
        scope.spawn(|| {
            assert!(wait_long(|| web.world.control("")["web_exit"] != 0));
            kill(web.roots(&id)[0]);
        });
        web.assert_blocked(&id, "Edge 没能打开，请重试");
    });
    let log = fs::read_to_string(web.world.dir.join("exit-probe.log")).unwrap();
    assert!(log.contains("失败：浏览器没交回结果就退出了"), "{log}");
    web.world.control("web_hang=");
    web.core.open_web(&id).unwrap();
    assert!(web.is_open(&id));
}

/// IOSwitch 带着 Windows 的兼容性标记启动时，两个浏览器照样打得开
#[test]
fn web_opens_when_started_with_a_compat_layer() {
    // SAFETY: 每个用例单独一个进程，这时还没有别的线程
    unsafe { std::env::set_var("__COMPAT_LAYER", "Installer") };
    let web = Web::new();
    web.core.set_webrtc_guard(false).unwrap();
    for browser in Browser::ALL {
        let id = web.add(Platform::Gpt, browser.name(), browser);
        web.core.open_web(&id).unwrap();
        assert!(web.is_open(&id), "{browser:?}");
    }
}

/// 自带的扩展被停用后，下次打开自动重新装上，不用用户再点一次
#[test]
fn web_brings_back_a_disabled_extension() {
    let web = Web::new();
    let id = web.add(Platform::Gpt, "主账号", Browser::Edge);
    let file = web.user(&id, Browser::Edge).join("Secure Preferences");
    // Edge 现在记着的扩展：文件夹名，和有没有被停用
    let extensions = || -> Vec<(String, bool)> {
        let prefs: Json = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        let all = prefs["extensions"]["settings"].as_object().unwrap();
        all.values()
            .filter_map(|one| {
                let path = Path::new(one["path"].as_str()?);
                let name = path.file_name()?.to_str()?.to_owned();
                let off = one["disable_reasons"]
                    .as_array()
                    .is_some_and(|it| !it.is_empty());
                name.starts_with("webrtc-extension").then_some((name, off))
            })
            .collect()
    };
    web.core.open_web(&id).unwrap();
    web.core.network().close_browser(&id);
    assert_eq!(extensions(), [("webrtc-extension-0".to_owned(), false)]);

    let mut prefs: Json = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    for one in prefs["extensions"]["settings"]
        .as_object_mut()
        .unwrap()
        .values_mut()
    {
        if one["path"]
            .as_str()
            .is_some_and(|path| path.contains("webrtc-extension"))
        {
            // 1 是用户自己关的
            one["disable_reasons"] = serde_json::json!([1]);
        }
    }
    fs::write(&file, prefs.to_string()).unwrap();
    web.core.open_web(&id).unwrap();
    assert!(web.is_open(&id));
    web.core.network().close_browser(&id);
    assert!(extensions().contains(&("webrtc-extension-1".to_owned(), false)));
}

/// Edge 每次打开都提示关闭自带的扩展，点了防护就失效。提示要真的弹出过，再由 IOSwitch 关掉，
/// 窗口和扩展都还在。标题跟着菜单语言变，从右往左写的也认得
#[test]
fn web_closes_the_notice_about_its_extension() {
    let web = Web::with(|settings| settings.ip_check = Some(check_plan()));
    let id = web.add(Platform::Gpt, "主账号", Browser::Edge);
    for (country, notice) in [
        ("US", "Turn off extensions in developer mode"),
        ("TW", "在開發人員模式中關閉擴充功能"),
        ("AE", "إيقاف تشغيل الملحقات في وضع المطور"),
    ] {
        web.world.control(&format!("check_loc={country}"));
        web.core.recheck().unwrap();
        // 提示弹出后最多几十毫秒就被关掉，偶尔正好在两次查看之间，没看到就重新打开再看
        let seen = (0..3).any(|_| {
            web.core.network().close_browser(&id);
            web.core.open_web(&id).unwrap();
            let root = web.roots(&id)[0];
            let shown = || titles(root).iter().any(|title| title.contains(notice));
            let end = Instant::now() + Duration::from_secs(15);
            while !shown() {
                if Instant::now() >= end {
                    return false;
                }
                thread::sleep(Duration::from_millis(1));
            }
            assert!(wait(|| !shown()), "{country} 的提示没有关掉");
            true
        });
        assert!(seen, "{country} 没有弹出提示");
        assert!(web.is_open(&id), "{country} 的窗口也关了");
        web.core.network().close_browser(&id);
        let file = web.user(&id, Browser::Edge).join("Secure Preferences");
        let prefs: Json = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
        let all = prefs["extensions"]["settings"].as_object().unwrap();
        let own = all.values().find(|one| {
            let path = one["path"].as_str();
            path.is_some_and(|path| path.contains("webrtc-extension"))
        });
        let off = &own.expect("没有自带的扩展")["disable_reasons"];
        assert!(off.as_array().is_none_or(Vec::is_empty), "{country} {off}");
    }
}

/// 出口请求断开一次会重试，一直断开时把原因写进日志；浏览器设置坏了也能打开
#[test]
fn web_recovers_from_a_dropped_request_and_broken_settings() {
    let web = Web::new();
    let id = web.add(Platform::Gpt, "主账号", Browser::Edge);
    let asked = || web.world.control("")["web_exit"].as_u64().unwrap();
    let probes = || fs::read_to_string(web.world.dir.join("exit-probe.log")).unwrap_or_default();
    // 浏览器自己可能先重连一次，断开的次数给多一点
    web.world.control("web_drop=99");
    web.assert_blocked(&id, "查不到出口 IP");
    assert!(asked() >= 2, "断开后没有重试");
    assert!(probes().contains("stage=网页版核对 attempt=Edge 失败：重试后仍连不上"));
    assert!(!probes().contains("主账号"));
    web.world.control("web_drop=1");
    web.core.open_web(&id).unwrap();
    assert!(web.is_open(&id));
    web.core.network().close_browser(&id);

    let user = web.user(&id, Browser::Edge);
    let state = web.dir(&id).join("edge/Local State");
    for file in [&user.join("Preferences"), &state] {
        fs::write(file, "").unwrap();
    }
    web.core.open_web(&id).unwrap();
    assert!(web.is_open(&id));
    for file in [&user.join("Preferences.bad"), &state.with_extension("bad")] {
        assert!(file.exists(), "{}", file.display());
    }
}

/// 用户让浏览器「继续浏览上次打开的网页」时，核对通过前不能打开上次的网站；没通过也不弄丢标签页
#[test]
fn web_restores_tabs_only_after_the_check() {
    let web = Web::with(|settings| {
        // 和在浏览器设置里选「继续浏览上次打开的网页」一样。直接写设置有校验，浏览器不认
        settings.browser.args.push("--restore-last-session".into());
    });
    for browser in [Browser::Edge, Browser::Chrome] {
        let host = format!("tabs-{}.test", browser.folder());
        let visits = || {
            let seen = web.world.control("")["socks"].clone();
            let seen = seen.as_array().unwrap().iter();
            seen.filter(|site| site.as_str().unwrap().contains(&host))
                .count()
        };
        let id = web.open(browser);
        web.visit(&id, browser, &format!("https://{host}/"));
        // 收到连接时页面还没打开完，这时关掉，浏览器不会记下这个标签页。等窗口标题换成它
        let root = web.roots(&id)[0];
        let shown = || titles(root).iter().any(|title| title.contains(&host));
        assert!(
            wait_long(shown),
            "{browser:?} 没有打开网站：{:?}",
            titles(root)
        );
        web.core.network().close_browser(&id);
        let before = visits();

        // 第一次查出口不回应，核对至少要几秒，提前恢复的标签页来得及访问网站
        web.world.control("web_exit=198.51.100.9&web_hang=1");
        let error = web.core.open_web(&id).unwrap_err();
        assert!(error.contains("出口 IP 与档案不一致"), "{error}");
        assert_eq!(visits(), before, "{browser:?} 核对没通过就访问了网站");

        web.world.control("web_exit=");
        web.core.open_web(&id).unwrap();
        assert!(
            wait_long(|| visits() > before),
            "{browser:?} 上次的标签页没有恢复"
        );
        web.core.network().close_browser(&id);
    }
}

/// 核对过程中停档，这次启动取消，不留进程
#[test]
fn web_opening_is_cancelled_when_the_profile_stops() {
    let web = Web::with(|settings| settings.browser.request = Duration::from_secs(8));
    let id = web.add(Platform::Gpt, "主账号", Browser::Edge);
    web.world.control("web_hang=5");
    thread::scope(|scope| {
        let opening = scope.spawn(|| web.core.open_web(&id));
        assert!(wait_long(|| web.world.control("")["web_exit"] != 0));
        assert!(web.states().iter().all(|state| !state.open));
        // 正在打开时再点不会多开，也不报错
        web.core.open_web(&id).unwrap();
        assert_eq!(web.states().len(), 1);
        web.core.stop().unwrap();
        let error = opening.join().unwrap().unwrap_err();
        assert!(error.contains("档案已停止或切换"), "{error}");
    });
    assert_eq!(web.roots(&id), NONE);
    assert!(!web.visited(NEW_TAB));
}

/// 核对过程中内核退出，这次启动取消，不访问账号网站
#[test]
fn web_opening_is_cancelled_when_the_core_exits() {
    let web = Web::with(|settings| settings.browser.request = Duration::from_secs(8));
    let id = web.add(Platform::Gpt, "主账号", Browser::Edge);
    web.world.control("web_hang=5");
    thread::scope(|scope| {
        let opening = scope.spawn(|| web.core.open_web(&id));
        assert!(wait_long(|| web.world.control("")["web_exit"] != 0));
        kill(web.core_pid());
        assert!(opening.join().unwrap().is_err());
    });
    assert_eq!(web.roots(&id), NONE);
    assert!(!web.visited(NEW_TAB));
}

/// 线路断开时窗口留着，网页的请求只会失败，不直连；恢复后不用重开。断线时新开的打不开
#[test]
fn web_never_goes_direct_while_the_line_is_down() {
    // 浏览器自己解析这个域名就会连到这里。走代理时域名交给内核，这里收不到连接
    let direct = TcpListener::bind("127.0.0.1:0").unwrap();
    direct.set_nonblocking(true).unwrap();
    let port = direct.local_addr().unwrap().port();
    let web = Web::with(|settings| {
        settings.exit_interval = Duration::from_secs(2);
        let rule = format!("--host-resolver-rules=MAP poll.test 127.0.0.1:{port}");
        settings.browser.args.push(rule.into());
    });
    let core = web.core_pid();
    let polls = [Browser::Edge, Browser::Chrome].map(|browser| {
        let id = web.open(browser);
        let poll = Poll::start("https://poll.test/", "no-cors");
        web.visit(&id, browser, &poll.url);
        assert!(
            wait_long(|| counts(&poll).0 > 2),
            "{browser:?} 对照请求没有成功"
        );
        (browser, id, poll)
    });

    web.world.control("socks=off");
    let offset = web.core.network().log_offset();
    for (browser, id, poll) in &polls {
        let (ok, failed) = counts(poll);
        assert!(
            wait_long(|| counts(poll).1 > failed + 1),
            "{browser:?} 没有报错"
        );
        // 页面一次只发一个请求，断开的瞬间可能有一个已经成功的结果没交回来
        assert!(counts(poll).0 <= ok + 1, "{browser:?} 断线后仍能访问");
        assert!(web.is_open(id), "{browser:?} 不该关掉");
    }
    let log = web.core.network().log_since(offset);
    let mut lines = log
        .lines()
        .filter(|line| line.contains("poll.test:443"))
        .peekable();
    assert!(lines.peek().is_some(), "请求没有经过内核");
    assert!(lines.all(|line| line.contains("profile-proxy")), "{log}");
    let stalled = || web.core.snapshot().manager.stalled.is_some();
    assert!(wait_long(stalled), "没有提示连不上");
    let late = web.add(Platform::Claude, "断线时", Browser::Edge);
    let error = web.core.open_web(&late).unwrap_err();
    assert!(error.contains("查不到出口 IP"), "{error}");
    assert_eq!(web.roots(&late), NONE);

    web.world.control("socks=on");
    for (browser, _, poll) in &polls {
        let (ok, _) = counts(poll);
        assert!(
            wait_long(|| counts(poll).0 > ok + 2),
            "{browser:?} 没有恢复"
        );
    }
    assert!(wait_long(|| !stalled()), "恢复后提示还在");
    assert_eq!(web.core_pid(), core);
    assert!(direct.accept().is_err(), "浏览器绕过了代理");
}

/// 内核退出或卡死时关掉全部浏览器进程，停掉后打不开；重试恢复后不自动打开，可以自己再开
fn assert_closed_without_core(stop: impl FnOnce(u32)) {
    let web = Web::new();
    let ids = [Browser::Edge, Browser::Chrome].map(|browser| web.open(browser));
    let pids: Vec<_> = ids.iter().flat_map(|id| tree(web.roots(id)[0])).collect();
    let core = web.core_pid();
    stop(core);
    assert!(
        wait_long(|| !pids.iter().any(|pid| alive(*pid))),
        "浏览器还在运行：{:?}",
        still_running(&pids)
    );
    assert!(wait(|| web.core.snapshot().manager.status == Status::Failed));
    assert!(web.states().is_empty() && !alive(core));
    assert!(web.core.open_web(&ids[0]).is_err());
    assert_eq!(web.roots(&ids[0]), NONE);

    web.core.activate(&web.profile).unwrap();
    thread::sleep(Duration::from_secs(2));
    assert!(web.states().is_empty(), "被强制关掉的不该自动打开");
    web.core.open_web(&ids[0]).unwrap();
    assert!(web.is_open(&ids[0]));
}

#[test]
fn web_closes_when_the_core_exits() {
    assert_closed_without_core(kill);
}

#[test]
fn web_closes_when_the_core_hangs() {
    assert_closed_without_core(|pid| freeze(pid, true));
}

/// IOSwitch 被强制结束时来不及清理，浏览器和内核也不能留在后台
#[test]
fn web_closes_when_ioswitch_is_killed() {
    const CHILD: &str = "IOSWITCH_TEST_WEB_CHILD";
    if std::env::var_os(CHILD).is_some() {
        // 由下面的父进程启动，扮演 IOSwitch，打开网页版后等着被结束
        let web = Web::new();
        let ids = [Browser::Edge, Browser::Chrome].map(|browser| web.open(browser));
        let mut pids = vec![web.world.mock.id(), web.core_pid()];
        pids.extend(ids.iter().flat_map(|id| tree(web.roots(id)[0])));
        let ready = serde_json::json!({ "pids": pids, "dir": web.world.dir });
        println!("\nREADY {ready}");
        thread::sleep(Duration::from_secs(60));
        return;
    }
    let mut host = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "browser::web_closes_when_ioswitch_is_killed",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let ready = BufReader::new(host.stdout.take().unwrap())
        .lines()
        .map_while(Result::ok)
        .find_map(|line| serde_json::from_str::<Json>(line.strip_prefix("READY ")?).ok())
        .expect("子进程没有打开网页版");
    let pids: Vec<u32> = serde_json::from_value(ready["pids"].clone()).unwrap();
    let (mock, pids) = pids.split_first().unwrap();
    assert!(pids.iter().all(|pid| alive(*pid)));

    host.kill().unwrap();
    host.wait().unwrap();
    let stopped = wait(|| !pids.iter().any(|pid| alive(*pid)));
    let left = still_running(pids);
    // 模拟服务不归 IOSwitch 管，由测试自己收尾
    kill(*mock);
    assert!(stopped, "IOSwitch 被结束后仍有进程：{left:?}");
    remove(Path::new(ready["dir"].as_str().unwrap()));
}

/// 订阅刚换了出口、档案还没确认时，打开网页版会让它立即重查。
/// 节点参数没变而出口变了，照旧关掉全部应用
#[test]
fn web_asks_the_profile_to_recheck_a_new_exit() {
    let web = Web::new();
    let exit = |kind: &str, port: &str| proxies(&[node("出口", kind, web.world.port(port))]);
    web.world.airport(&exit("socks5", "socks"));
    let proxy = web
        .core
        .import_proxies(&[], &web.world.airport_url())
        .unwrap()
        .remove(0);
    web.core.set_line(&web.profile, &proxy, "出口").unwrap();
    let first = web.add(Platform::Gpt, "主账号", Browser::Edge);
    let second = web.add(Platform::Gpt, "备用", Browser::Edge);
    web.core.open_web(&first).unwrap();

    web.world.airport(&exit("http", "http"));
    web.core.update_proxy(&proxy).unwrap();
    web.world.control("exit=198.51.100.7");
    web.core.open_web(&second).unwrap();
    let state = web.core.snapshot().manager;
    assert_eq!(state.exit_ip, Some("198.51.100.7".parse().unwrap()));
    assert!(web.is_open(&first), "订阅更新不关已经打开的网页版");

    web.world.control("exit=198.51.100.8");
    let third = web.add(Platform::Claude, "工作", Browser::Edge);
    assert!(web.core.open_web(&third).is_err());
    assert!(wait(|| web.core.snapshot().manager.status == Status::Failed));
    assert!(wait(
        || web.roots(&first).is_empty() && web.roots(&second).is_empty()
    ));
    // 被强制关掉的不自动打开
    web.world.control("exit=198.51.100.7");
    web.core.activate(&web.profile).unwrap();
    thread::sleep(Duration::from_secs(2));
    assert!(web.states().is_empty());
}

/// 换节点后只重新打开原来开着的。新线路没起来时先留着，重试成功再打开；切档后不打开
#[test]
fn web_reopens_after_changing_the_line() {
    let web = Web::new();
    let open = web.add(Platform::Gpt, "主账号", Browser::Edge);
    let closed = web.add(Platform::Gpt, "备用", Browser::Edge);
    web.core.open_web(&open).unwrap();
    let old = web.roots(&open);
    web.world.control("exit=none");
    assert!(web.core.set_line(&web.profile, &web.proxy, "备用").is_err());
    assert_eq!(web.roots(&open), NONE);
    web.world.control(&format!("exit={EXIT}"));
    web.core.activate(&web.profile).unwrap();
    assert!(wait_long(|| web.is_open(&open)), "没有重新打开");
    assert_ne!(web.roots(&open), old);
    assert!(wait_long(|| web.world.saw("http", NEW_TAB)), "没有走新线路");
    assert!(!web.is_open(&closed));

    // 没通过的写明是哪个账号
    web.world.control("web_exit=198.51.100.9");
    web.core.set_line(&web.profile, &web.proxy, "出口").unwrap();
    assert!(wait_long(|| !web.core.snapshot().web_failures.is_empty()));
    let failure = web.core.snapshot().web_failures.remove(0);
    assert_eq!(failure.account, open);
    web.world.control("web_exit=");

    web.core.open_web(&open).unwrap();
    let other = web
        .core
        .create_profile("另一个", &web.proxy, "出口")
        .unwrap();
    web.core.activate(&other).unwrap();
    web.core.activate(&web.profile).unwrap();
    thread::sleep(Duration::from_secs(2));
    assert!(web.states().is_empty(), "切档后不该自动打开");
}

/// 网站语言、浏览器菜单和 Edge 的地区都跟随出口地区。时区只核对，不改
#[test]
fn web_language_follows_the_exit_region() {
    let web = Web::with(|settings| settings.ip_check = Some(check_plan()));
    web.core.set_webrtc_guard(false).unwrap();
    // 没有密钥查不到风险标记，Gemini 不能打开
    web.core.set_ipapi_key("k1").unwrap();
    web.world.control("check_loc=TW");
    web.core.recheck().unwrap();
    let ids = [Browser::Edge, Browser::Chrome]
        .map(|browser| (browser, web.add(Platform::Gemini, browser.name(), browser)));
    let language = |id: &str| {
        let states = web.states();
        let state = states.iter().find(|web| web.account == id).unwrap();
        state.check.clone().unwrap()
    };
    for (browser, id) in &ids {
        web.core.open_web(id).unwrap();
        let check = language(id);
        assert_eq!(check.language.result, Match::Same, "{browser:?} {check:?}");
        assert_eq!(check.language.actual.as_deref(), Some("zh-TW"));
        assert_eq!(check.timezone.expected.as_deref(), Some("Asia/Taipei"));
        assert_ne!(check.timezone.result, Match::Unknown);
    }
    // Edge 认得写好的地区，没有按 Windows 的改回去
    let country =
        || preferences(&web.user(&ids[0].1, Browser::Edge))["countryid_at_install"].clone();
    assert_eq!(country(), 0x5457);
    // 关掉跟随，下次打开换回浏览器自己的
    web.core.set_follow_language(false).unwrap();
    let (_, id) = &ids[0];
    web.core
        .set_account_browser(&web.profile, id, Browser::Chrome)
        .unwrap();
    assert!(!web.is_open(id), "换浏览器要先关掉原来的");
    web.core
        .set_account_browser(&web.profile, id, Browser::Edge)
        .unwrap();
    web.core.open_web(id).unwrap();
    let check = language(id);
    assert_eq!(check.language.result, Match::Own);
    assert_ne!(check.language.actual.as_deref(), Some("zh-TW"));
    assert_ne!(country(), 0x5457);
}

/// 时区和节点不一致时照样打开，只在检查结果里标出来；一致时标为一致
#[test]
fn web_opens_and_tells_whether_the_timezone_matches() {
    let web = Web::with(|settings| settings.ip_check = Some(check_plan()));
    web.core.set_webrtc_guard(false).unwrap();
    let id = web.add(Platform::Gpt, "主账号", Browser::Edge);
    let open = |zone: &str| {
        web.world.control(&format!("check_zone={zone}"));
        web.core.recheck().unwrap();
        // 时区由 IPPure 给，等它查到再打开，不然用的是按国家推的
        let found = || web.core.snapshot().manager.ip_check;
        assert!(wait(|| found().is_some_and(|check| check.quality.is_some())));
        web.core.open_web(&id).unwrap();
        assert!(web.is_open(&id), "{zone}");
        let check = web.states().remove(0).check.unwrap();
        web.core.network().close_browser(&id);
        check.timezone
    };
    // 每台电脑的时区不一样，先看浏览器读到的是什么
    let first = open("Asia/Tokyo");
    let own = first.actual.clone().unwrap();
    let other = if own == "Asia/Tokyo" {
        open("Europe/London")
    } else {
        first
    };
    assert_eq!(other.result, Match::Different, "{other:?}");
    // 浏览器把 Etc/UTC 写成 UTC
    let same = open(if own == "UTC" { "Etc/UTC" } else { &own });
    assert_eq!(same.result, Match::Same, "{same:?}");
}

/// 当前用户注册表里测试用的键，用完连里面的一起删
struct TestKey(String);

impl TestKey {
    fn set(&self, key: &str, name: &str, value: &str) {
        let key = format!(r"HKCU\{}\{key}", self.0);
        self.reg(&["add", &key, "/v", name, "/t", "REG_SZ", "/d", value, "/f"]);
    }

    fn reg(&self, args: &[&str]) {
        let out = Command::new("reg.exe").args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}");
    }
}

impl Drop for TestKey {
    fn drop(&mut self) {
        let _ = Command::new("reg.exe")
            .args(["delete", &format!(r"HKCU\{}", self.0), "/f"])
            .output();
    }
}

/// 公司等别处已经给 Chrome 设了别的 WebRTC 策略：不打开，也不改那条策略。Edge 不用策略，照常打开
#[test]
fn web_stays_closed_when_another_policy_controls_webrtc() {
    let web = Web::new();
    // 和 `Web::with` 里测试用的策略是同一个键
    let key = TestKey(format!(r"Software\IOSwitch-test-{}", std::process::id()));
    key.set("Chrome", "WebRtcIPHandling", "default");
    let chrome = web.add(Platform::Gpt, "主账号", Browser::Chrome);
    web.assert_blocked(&chrome, "Chrome 的 WebRTC 设置被其他策略占用");
    let left = read_text(
        Root::User,
        &format!(r"{}\Chrome", key.0),
        "WebRtcIPHandling",
    );
    assert_eq!(left.unwrap().as_deref(), Some("default"));
    let edge = web.add(Platform::Gpt, "备用", Browser::Edge);
    web.core.open_web(&edge).unwrap();
    assert!(web.is_open(&edge));
}

/// 管理策略指定了浏览器的数据目录时，几个账号会用到同一份数据，所以不打开
#[test]
fn web_stays_closed_when_a_policy_forces_the_data_directory() {
    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, RegCloseKey, RegOpenKeyW, RegOverridePredefKey,
    };
    let web = Web::new();
    let ids = Browser::ALL.map(|browser| web.add(Platform::Gpt, browser.name(), browser));
    let key = TestKey(format!(
        r"Software\IOSwitch-test-{}-policies",
        std::process::id()
    ));
    for policy in [r"Microsoft\Edge", r"Google\Chrome"] {
        key.set(
            &format!(r"SOFTWARE\Policies\{policy}"),
            "UserDataDir",
            r"C:\shared",
        );
    }
    // 只让本进程把测试用的键当成当前用户的注册表，真正的策略不动
    let name: Vec<u16> = key.0.encode_utf16().chain(Some(0)).collect();
    // SAFETY: 名字以 0 结尾，打开的句柄用完关闭
    unsafe {
        let mut fake = std::ptr::null_mut();
        assert_eq!(RegOpenKeyW(HKEY_CURRENT_USER, name.as_ptr(), &mut fake), 0);
        assert_eq!(RegOverridePredefKey(HKEY_CURRENT_USER, fake), 0);
        RegCloseKey(fake);
    }
    let errors = ids.each_ref().map(|id| web.core.open_web(id));
    // SAFETY: 恢复成真正的当前用户
    assert_eq!(
        unsafe { RegOverridePredefKey(HKEY_CURRENT_USER, std::ptr::null_mut()) },
        0
    );
    for (id, error) in ids.iter().zip(errors) {
        let error = error.unwrap_err();
        assert!(error.contains("的管理策略指定了数据目录"), "{error}");
        assert_eq!(web.roots(id), NONE);
    }
    assert!(web.states().is_empty());
}

/// 节点不符合账号所属平台的条件就不打开，查不到的也算。GPT 只看出口地区，没有密钥也能打开
#[test]
fn web_opens_only_when_the_node_suits_the_platform() {
    let web = Web::with(|settings| settings.ip_check = Some(check_plan()));
    web.core.set_webrtc_guard(false).unwrap();
    let [gpt, claude, gemini] = [Platform::Gpt, Platform::Claude, Platform::Gemini]
        .map(|kind| web.add(kind, "主账号", Browser::Edge));
    for id in [&claude, &gemini] {
        web.assert_blocked(id, "请先在设置里填 ipapi 密钥");
    }
    web.core.set_ipapi_key("bad").unwrap();
    web.assert_blocked(&claude, "ipapi 密钥无效");
    web.core.set_ipapi_key("k1").unwrap();

    let check = |mode: &str| {
        web.world.control(mode);
        web.core.recheck().unwrap();
    };
    check("check_risk=tor");
    web.assert_blocked(&claude, "节点有很大风险");
    web.assert_blocked(&gemini, "节点有很大风险");
    check("check_risk=&check_asn=CN");
    web.assert_blocked(&gemini, "节点有很大风险");
    check("check_asn=JP&check_dns=198.51.100.99&check_geo=198.51.100.99=HK");
    web.assert_blocked(&claude, "节点有很大风险");
    check("check_dns=198.51.100.53&check_geo=&check_loc=CN");
    web.assert_blocked(&gpt, "GPT 地区不支持");

    // 只有 Claude 看系数。查得慢时等它查完再打开
    check("check_loc=JP&check_score=70");
    web.assert_blocked(&claude, "节点有很大风险");
    check("check_score=69&check_delay=1500");
    web.core.open_web(&claude).unwrap();
    assert!(web.is_open(&claude));

    web.core.clear_ipapi_key().unwrap();
    web.core.open_web(&gpt).unwrap();
    assert!(web.is_open(&gpt) && web.is_open(&claude), "已经开着的不关");
}

/// 关掉最后一个窗口后清理；账号、浏览器选择重开后还在；删除连数据一起删
#[test]
fn accounts_are_kept_and_removed_with_their_data() {
    let web = Web::new();
    let (core, profile) = (&web.core, &web.profile);
    let first = web.add(Platform::Gpt, "主账号", Browser::Edge);
    let second = web.add(Platform::Claude, "主账号", Browser::Chrome);
    let error = core
        .add_account(profile, Platform::Gpt, " 主账号 ", Browser::Edge)
        .unwrap_err();
    assert!(error.contains("已经有叫"), "{error}");
    core.open_web(&first).unwrap();
    let root = web.roots(&first)[0];
    // 像点 × 一样关闭。窗口刚出现时 Edge 还没准备好，会忽略第一次
    assert!(wait_long(|| {
        close_window(root);
        web.states().is_empty() && web.roots(&first).is_empty()
    }));
    assert!(web.user(&first, Browser::Edge).is_dir());

    core.set_account_browser(profile, &second, Browser::Edge)
        .unwrap();
    let saved = web.world.saved()["profiles"][0]["accounts"].clone();
    assert_eq!(saved[0]["id"], *first);
    assert_eq!(saved[1]["browser"], "edge");

    // 数据被占用时什么都不删
    let file = web.dir(&first).join("edge/Local State");
    let held = fs::File::open(&file).unwrap();
    assert!(core.remove_account(profile, &first).is_err());
    assert!(file.exists());
    drop(held);
    core.open_web(&first).unwrap();
    core.remove_account(profile, &first).unwrap();
    assert!(!web.dir(&first).exists() && web.states().is_empty());
    assert_eq!(web.roots(&first), NONE);

    fs::create_dir_all(web.dir(&second).join("edge")).unwrap();
    let other = core.create_profile("另一个", &web.proxy, "出口").unwrap();
    let kept = core
        .add_account(&other, Platform::Gpt, "主账号", Browser::Edge)
        .unwrap();
    fs::create_dir_all(web.dir(&kept).join("edge")).unwrap();
    core.delete_profile(profile).unwrap();
    assert!(!web.dir(&second).exists() && web.dir(&kept).exists());
}

/// 换存放位置：开着的先关掉，登录跟着搬过去。位置不见了不新建空的，能换回默认位置
#[test]
fn web_data_moves_to_the_chosen_place_and_back() {
    let web = Web::new();
    let core = &web.core;
    let id = web.add(Platform::Gpt, "主账号", Browser::Edge);
    core.open_web(&id).unwrap();
    let keep = |root: &Path| root.join("edge").join(&id[..8]).join("keep.txt");
    fs::write(keep(&web.dir(&id)), "登录").unwrap();
    let running = web.roots(&id);
    let disk = web.world.dir.join("disk");
    fs::create_dir_all(&disk).unwrap();

    core.set_browsers_dir(Some(&disk)).unwrap();
    assert!(running.iter().all(|pid| !alive(*pid)) && web.states().is_empty());
    let place = disk.join("IOSwitch Browsers");
    let moved = place.join(&id);
    assert!(keep(&moved).exists() && !web.dir(&id).exists());
    let snapshot = core.snapshot();
    assert!(snapshot.browsers_moved);
    assert_eq!(snapshot.browsers_dir, place.display().to_string());
    // 再选同一个文件夹不会一层套一层，也不能搬进自己里面
    core.set_browsers_dir(Some(&place)).unwrap();
    assert!(core.set_browsers_dir(Some(&moved)).is_err());
    assert!(
        core.set_browsers_dir(Some(Path::new(r"\\server\share")))
            .is_err()
    );
    // 受管浏览器在新位置照样打得开，用的是搬过去的数据
    core.open_web(&id).unwrap();
    assert!(web.is_open(&id) && keep(&moved).exists() && !web.dir(&id).exists());
    core.network().close_browser(&id);

    let gone = web.world.dir.join("unplugged");
    assert!(wait_long(|| fs::rename(&disk, &gone).is_ok()));
    for error in [
        core.open_web(&id).unwrap_err(),
        core.remove_account(&web.profile, &id).unwrap_err(),
    ] {
        assert!(error.contains("找不到浏览器数据的存放位置"), "{error}");
    }
    assert!(!disk.exists(), "悄悄新建了一份空的");
    fs::rename(&gone, &disk).unwrap();
    core.set_browsers_dir(None).unwrap();
    assert!(keep(&web.dir(&id)).exists() && !place.exists() && disk.exists());
    assert!(!core.snapshot().browsers_moved);
}

/// 可以自己选浏览器程序，只认正确的文件名；选的程序没了就用自动找到的
#[test]
fn browser_program_can_be_chosen() {
    let world = World::new();
    let core = world.open();
    let used = || {
        let entries = core.snapshot().browsers;
        let edge = entries.iter().find(|entry| entry.id == Browser::Edge);
        edge.unwrap().program.clone()
    };
    let found = used();
    let other = world.dir.join("msedge.exe");
    fs::write(&other, "").unwrap();
    let wrong = world.dir.join("notepad.exe");
    fs::write(&wrong, "").unwrap();
    for bad in [&wrong, &world.dir.join("没有").join("msedge.exe")] {
        let error = core.set_browser_program(Browser::Edge, bad).unwrap_err();
        assert!(error.contains("msedge.exe"), "{error}");
    }
    assert_eq!(used(), found);
    core.set_browser_program(Browser::Edge, &other).unwrap();
    assert_eq!(used(), other.display().to_string());
    fs::remove_file(&other).unwrap();
    assert_eq!(used(), found);
}

/// 旧版本的档案没有账号，照常打开，默认跟随语言、开启防护
#[test]
fn accounts_are_empty_in_old_profiles() {
    let world = World::new();
    let text = r#"{"profiles":[{"id":"1-1","name":"旧档案","proxy":"p","node":"n"}]}"#;
    fs::write(world.dir.join("profiles.json"), text).unwrap();
    let snapshot = world.open().snapshot();
    assert!(snapshot.profiles[0].accounts.is_empty());
    assert!(snapshot.follow_language && snapshot.webrtc_guard);
}

/// 一个进程的全部可见窗口的标题，包括弹窗
fn titles(pid: u32) -> Vec<String> {
    use windows_sys::Win32::{
        Foundation::{HWND, LPARAM},
        UI::WindowsAndMessaging::{
            EnumWindows, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
        },
    };
    unsafe extern "system" fn each(hwnd: HWND, data: LPARAM) -> i32 {
        // SAFETY: data 指向调用方的局部变量，只在枚举期间使用
        let (wanted, found) = unsafe { &mut *(data as *mut (u32, Vec<String>)) };
        let (mut pid, mut buffer) = (0, [0u16; 256]);
        // SAFETY: 只查询窗口，缓冲区长度如实传入
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == *wanted && IsWindowVisible(hwnd) != 0 {
                let len = GetWindowTextW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32);
                found.push(String::from_utf16_lossy(&buffer[..len as usize]));
            }
        }
        1
    }
    let mut data = (pid, vec![]);
    // SAFETY: 回调只在本次调用期间使用 data
    unsafe { EnumWindows(Some(each), &raw mut data as LPARAM) };
    data.1
}

fn close_window(pid: u32) -> bool {
    use windows_sys::Win32::{
        Foundation::{HWND, LPARAM},
        UI::WindowsAndMessaging::{
            EnumWindows, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_CLOSE,
        },
    };
    unsafe extern "system" fn each(hwnd: HWND, data: LPARAM) -> i32 {
        // SAFETY: data 指向调用方的局部变量，只在枚举期间使用
        let (wanted, sent) = unsafe { &mut *(data as *mut (u32, bool)) };
        let mut pid = 0;
        // SAFETY: 只查询窗口，再投递关闭消息
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == *wanted && IsWindowVisible(hwnd) != 0 {
                PostMessageW(hwnd, WM_CLOSE, 0, 0);
                *sent = true;
            }
        }
        1
    }
    let mut data = (pid, false);
    // SAFETY: 回调只在本次调用期间使用 data
    unsafe { EnumWindows(Some(each), &raw mut data as LPARAM) };
    data.1
}
