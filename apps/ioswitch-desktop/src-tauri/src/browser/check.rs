//! 打开账号网站前的核对页。临时在本机开一个随机端口，只认带一次性编号的地址，
//! 由浏览器自己查出口、语言、时区和 WebRTC，结果交回后就关掉。
//! 不用浏览器的调试接口：网页会读到 `navigator.webdriver = true`，本机其他程序也可能控制已登录的浏览器。

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream, UdpSocket},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use ioswitch_log::Event;
use serde::{Deserialize, Serialize};
use serde_json::json;

const PAGE: &str = include_str!("check.html");
/// 结果只有几项文字，正常不到 1 KB
const REPORT_LIMIT: usize = 16 * 1024;
const POLL: Duration = Duration::from_millis(5);

/// 交给核对页的内容
pub struct Plan<'a> {
    /// 档案使用的出口检测服务
    pub exit_url: &'a str,
    pub request: Duration,
    /// 等语言更新成它再读，不确定时为空
    pub language: Option<&'a str>,
    pub timezone: Option<&'a str>,
    /// 检查 WebRTC 有没有直连，最多重测这么久。为空时不检查
    pub webrtc: Option<Duration>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Report {
    exit: ExitReport,
    language: Option<LanguageReport>,
    timezone: Option<ZoneReport>,
    /// WebRTC 没有直连，没检查时为空
    pub guarded: Option<bool>,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct ExitReport {
    ip: Option<String>,
    /// 没查到的原因：timeout 是超时，error 是连不上或返回的内容不对
    problem: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct LanguageReport {
    languages: Vec<String>,
    request: String,
    /// 浏览器菜单的语言，网页能从日期格式等读出来
    menu: String,
}

#[derive(Clone, Debug, Deserialize)]
struct ZoneReport {
    actual: Option<String>,
    /// 换成浏览器的写法之后的预期时区
    expected: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Match {
    Same,
    Different,
    /// 缺少可比的数据
    Unknown,
    /// 关了跟随，沿用浏览器设置
    Own,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Item {
    pub result: Match,
    pub expected: Option<String>,
    pub actual: Option<String>,
}

impl Item {
    fn new(expected: Option<&str>, actual: Option<&str>) -> Self {
        Self {
            result: match (expected, actual) {
                (Some(expected), Some(actual)) if expected == actual => Match::Same,
                (Some(_), Some(_)) => Match::Different,
                _ => Match::Unknown,
            },
            expected: expected.map(str::to_owned),
            actual: actual.map(str::to_owned),
        }
    }
}

/// 一次启动核对的结果，只属于这次打开
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Checked {
    pub exit: Item,
    pub language: Item,
    pub timezone: Item,
}

/// `Accept-Language` 里排在最前面的语言
fn first_language(header: &str) -> Option<&str> {
    let first = header.split(',').next()?.split(';').next()?.trim();
    (!first.is_empty()).then_some(first)
}

/// 菜单语言比网站语言粗，例如 ja-JP 对应 ja、en-SG 对应 en-GB。中文要分简体和繁体
fn same_menu(language: &str, menu: &str) -> bool {
    let parts = |name: &str| {
        let mut parts = name.split('-');
        let base = parts.next().unwrap_or_default().to_lowercase();
        let traditional =
            base == "zh" && parts.any(|part| ["TW", "HK", "MO", "Hant"].contains(&part));
        (base, traditional)
    };
    parts(language) == parts(menu)
}

impl Report {
    /// 只认有效的 IPv4
    pub fn exit(&self) -> Option<Ipv4Addr> {
        self.exit.ip.as_deref()?.trim().parse().ok()
    }

    /// 没查到出口的原因，写在日志里
    pub fn exit_problem(&self) -> &'static str {
        match self.exit.problem.as_deref() {
            Some("timeout") => "exit_timeout",
            Some(_) => "exit_unreachable",
            None => "exit_not_ipv4",
        }
    }

    /// `language` 是按出口选的首选语言；`follow` 为假时语言不比较
    pub fn compare(&self, exit: Ipv4Addr, language: Option<&str>, follow: bool) -> Checked {
        let actual = self.language.as_ref();
        let page = actual.and_then(|found| found.languages.first().map(String::as_str));
        let request = actual.and_then(|found| first_language(&found.request));
        // 页面读到的、请求里带的和菜单的语言都对才算一致，不对的那个列出来
        let menu = actual.map(|found| found.menu.as_str());
        let shown = if page != language || request.is_none() {
            page
        } else if request != language {
            request
        } else if language
            .zip(menu)
            .is_some_and(|(language, menu)| same_menu(language, menu))
        {
            language
        } else {
            menu
        };
        let mut words = Item::new(language, shown.filter(|_| request.is_some()));
        if !follow {
            words = Item {
                result: Match::Own,
                expected: None,
                actual: page.map(str::to_owned),
            };
        }
        let zone = self.timezone.as_ref();
        Checked {
            exit: Item::new(
                Some(&exit.to_string()),
                self.exit().map(|ip| ip.to_string()).as_deref(),
            ),
            language: words,
            timezone: Item::new(
                zone.and_then(|zone| zone.expected.as_deref()),
                zone.and_then(|zone| zone.actual.as_deref()),
            ),
        }
    }
}

/// 开着的核对页。丢弃时关掉端口
pub struct Page {
    url: String,
    reports: Receiver<Report>,
    stop: Arc<AtomicBool>,
    site: Arc<Site>,
}

impl Drop for Page {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

const STEP_SCRIPT: u32 = 1 << 0;
const STEP_EXIT_RETRY: u32 = 1 << 1;
const STEP_EXIT: u32 = 1 << 2;
const STEP_LANGUAGE: u32 = 1 << 3;
const STEP_WEBRTC: u32 = 1 << 4;
const STEP_REPORT: u32 = 1 << 5;
const STEP_REPORT_ERROR: u32 = 1 << 6;

fn step_bit(name: &str) -> Option<u32> {
    match name {
        "script" => Some(STEP_SCRIPT),
        "exit_retry" => Some(STEP_EXIT_RETRY),
        "exit" => Some(STEP_EXIT),
        "language" => Some(STEP_LANGUAGE),
        "webrtc" => Some(STEP_WEBRTC),
        "report" => Some(STEP_REPORT),
        "report_error" => Some(STEP_REPORT_ERROR),
        _ => None,
    }
}

/// 几个线程共用的内容
/// 核对进行到哪一步，写在日志里。不含账号信息和一次性编号
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Progress {
    connections: u64,
    empty_connections: u64,
    page_opened: bool,
    script_ran: bool,
    exit: &'static str,
    language: &'static str,
    /// 没开 WebRTC 防护时为空
    webrtc: Option<&'static str>,
    report: &'static str,
    rejected: u64,
    io_errors: u64,
}

impl Progress {
    pub fn describe(&self, event: Event) -> Event {
        event
            .detail("connections", self.connections)
            .detail("empty_connections", self.empty_connections)
            .detail("page_opened", self.page_opened)
            .detail("script_ran", self.script_ran)
            .detail("exit_step", self.exit)
            .detail("language_step", self.language)
            .detail("webrtc_step", self.webrtc)
            .detail("report_step", self.report)
            .detail("rejected_requests", self.rejected)
            .detail("io_errors", self.io_errors)
    }
}

struct Site {
    /// `/<一次性编号>/`
    base: String,
    /// 只认这个来源，防止别的网页借用户的浏览器访问
    host: String,
    page: String,
    webrtc_enabled: bool,
    packets: AtomicU64,
    accepted: AtomicU64,
    empty_conns: AtomicU64,
    page_gets: AtomicU64,
    language_gets: AtomicU64,
    packets_gets: AtomicU64,
    report_bad: AtomicU64,
    not_found: AtomicU64,
    io_errors: AtomicU64,
    steps: AtomicU32,
}

fn token() -> std::io::Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| std::io::Error::other("无法生成随机数"))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

impl Page {
    pub fn open(plan: &Plan<'_>) -> std::io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let host = listener.local_addr()?.to_string();
        let stun = match plan.webrtc {
            Some(_) => {
                let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
                socket.set_read_timeout(Some(Duration::from_millis(200)))?;
                Some(socket)
            }
            None => None,
        };
        let port = match &stun {
            Some(socket) => socket.local_addr()?.port(),
            None => 0,
        };
        let config = json!({
            "exit": plan.exit_url,
            "request": plan.request.as_millis() as u64,
            "language": plan.language,
            "timezone": plan.timezone,
            "stun": port,
            // 截止时刻，不是时长：浏览器启动得慢时，也要赶在整体上限前交回结果
            "webrtc": (SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default()
                + plan.webrtc.unwrap_or_default())
            .as_millis() as u64,
        });
        // 放在 script 里，不能出现结束标签
        let config = config.to_string().replace('<', "\\u003c");
        let base = format!("/{}/", token()?);
        let url = format!("http://{host}{base}");
        let site = Arc::new(Site {
            base,
            host,
            page: PAGE.replace("__CONFIG__", &config),
            webrtc_enabled: plan.webrtc.is_some(),
            packets: AtomicU64::new(0),
            accepted: AtomicU64::new(0),
            empty_conns: AtomicU64::new(0),
            page_gets: AtomicU64::new(0),
            language_gets: AtomicU64::new(0),
            packets_gets: AtomicU64::new(0),
            report_bad: AtomicU64::new(0),
            not_found: AtomicU64::new(0),
            io_errors: AtomicU64::new(0),
            steps: AtomicU32::new(0),
        });
        let stop = Arc::new(AtomicBool::new(false));
        if let Some(socket) = stun {
            let (site, stop) = (site.clone(), stop.clone());
            thread::spawn(move || {
                let mut buffer = [0u8; 2048];
                while !stop.load(Ordering::SeqCst) {
                    if socket.recv_from(&mut buffer).is_ok() {
                        site.packets.fetch_add(1, Ordering::SeqCst);
                    }
                }
            });
        }
        let (send, reports) = mpsc::channel();
        {
            let (site, stop) = (site.clone(), stop.clone());
            thread::spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    match listener.accept() {
                        // 浏览器会先开几条空连接，各用一个线程才不会堵住
                        Ok((stream, _)) => {
                            site.accepted.fetch_add(1, Ordering::SeqCst);
                            let (site, send) = (site.clone(), send.clone());
                            thread::spawn(move || {
                                if answer(&site, stream, &send).is_err() {
                                    site.io_errors.fetch_add(1, Ordering::SeqCst);
                                }
                            });
                        }
                        Err(_) => thread::sleep(POLL),
                    }
                }
            });
        }
        Ok(Self {
            url,
            reports,
            stop,
            site,
        })
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    /// 核对进行到哪一步
    pub fn progress(&self) -> Progress {
        let count = |number: &AtomicU64| number.load(Ordering::SeqCst);
        let site = &self.site;
        let steps = site.steps.load(Ordering::SeqCst);
        let has = |bit| steps & bit != 0;
        let step = |done: bool, begun: bool| match (done, begun) {
            (true, _) => "done",
            (false, true) => "begun",
            (false, false) => "waiting",
        };
        Progress {
            connections: count(&site.accepted),
            empty_connections: count(&site.empty_conns),
            page_opened: count(&site.page_gets) > 0,
            script_ran: has(STEP_SCRIPT),
            exit: match has(STEP_EXIT_RETRY) && !has(STEP_EXIT) {
                true => "retrying",
                false => step(has(STEP_EXIT), false),
            },
            language: step(has(STEP_LANGUAGE), count(&site.language_gets) > 0),
            webrtc: site
                .webrtc_enabled
                .then(|| step(has(STEP_WEBRTC), count(&site.packets_gets) > 0)),
            report: if count(&site.report_bad) > 0 {
                "invalid"
            } else if has(STEP_REPORT_ERROR) {
                "failed"
            } else {
                step(false, has(STEP_REPORT))
            },
            rejected: count(&site.not_found),
            io_errors: count(&site.io_errors),
        }
    }

    /// 等到结果返回 `Some`。没等到时返回空，可以接着等
    pub fn wait(&self, limit: Duration) -> Option<Report> {
        self.reports.recv_timeout(limit).ok()
    }
}

fn answer(site: &Site, stream: TcpStream, send: &Sender<Report>) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut reader = BufReader::new(stream.try_clone()?.take(64 * 1024));
    let mut line = String::new();
    if reader.read_line(&mut line)? == 0 {
        site.empty_conns.fetch_add(1, Ordering::SeqCst);
        return Ok(());
    }
    let mut parts = line.split_whitespace();
    let (method, path) = (
        parts.next().unwrap_or_default().to_owned(),
        parts.next().unwrap_or_default().to_owned(),
    );
    let (mut host, mut language, mut length) = (String::new(), String::new(), 0usize);
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 || line.trim().is_empty() {
            break;
        }
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        match name.to_ascii_lowercase().as_str() {
            "host" => host = value.trim().into(),
            "accept-language" => language = value.trim().into(),
            "content-length" => length = value.trim().parse().unwrap_or(0),
            _ => {}
        }
    }
    let rest = path.strip_prefix(&site.base).filter(|_| host == site.host);
    let (code, kind, body) = match (method.as_str(), rest) {
        ("GET", Some("")) => {
            site.page_gets.fetch_add(1, Ordering::SeqCst);
            (200, "text/html; charset=utf-8", site.page.clone())
        }
        ("GET", Some("language")) => {
            site.language_gets.fetch_add(1, Ordering::SeqCst);
            (200, "text/plain", language)
        }
        ("GET", Some("packets")) => {
            site.packets_gets.fetch_add(1, Ordering::SeqCst);
            (
                200,
                "text/plain",
                site.packets.load(Ordering::SeqCst).to_string(),
            )
        }
        ("POST", Some(step)) if step.starts_with("step/") => {
            match step.strip_prefix("step/").and_then(step_bit) {
                Some(bit) => {
                    site.steps.fetch_or(bit, Ordering::SeqCst);
                    (204, "text/plain", String::new())
                }
                None => {
                    site.not_found.fetch_add(1, Ordering::SeqCst);
                    (404, "text/plain", String::new())
                }
            }
        }
        ("POST", Some("report")) if length <= REPORT_LIMIT => {
            let mut body = vec![0; length];
            reader.read_exact(&mut body)?;
            match serde_json::from_slice(&body) {
                Ok(report) => {
                    let _ = send.send(report);
                    (200, "text/plain", String::new())
                }
                Err(_) => {
                    site.report_bad.fetch_add(1, Ordering::SeqCst);
                    (400, "text/plain", String::new())
                }
            }
        }
        ("POST", Some("report")) => {
            site.report_bad.fetch_add(1, Ordering::SeqCst);
            (400, "text/plain", String::new())
        }
        _ => {
            site.not_found.fetch_add(1, Ordering::SeqCst);
            (404, "text/plain", String::new())
        }
    };
    let mut stream = stream;
    write!(
        stream,
        "HTTP/1.1 {code} -\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXIT: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 7);

    /// 收完一个响应。别的用例正好在启动程序时，新程序会继承刚接受的连接，它退出时连接被重置。
    /// 浏览器按长度收，不受影响；这里也只要求内容是完整的
    fn whole(mut stream: TcpStream) -> String {
        let mut bytes = vec![];
        let end = stream.read_to_end(&mut bytes);
        let text = String::from_utf8(bytes).unwrap();
        let (head, body) = text.split_once("\r\n\r\n").unwrap_or_default();
        let length = head.split_once("Content-Length: ").unwrap_or_default().1;
        let length = length.lines().next().unwrap_or_default();
        assert_eq!(length.parse(), Ok(body.len()), "{end:?}：{text}");
        text
    }

    fn report(text: &str) -> Report {
        serde_json::from_str(text).unwrap()
    }

    fn full(ip: &str, page: &str, request: &str, zone: &str) -> Report {
        report(&format!(
            r#"{{"exit":{{"ip":"{ip}"}},"language":{{"languages":["{page}"],"request":"{request}","menu":"{page}"}},
            "timezone":{{"actual":"{zone}","expected":"Asia/Taipei"}},"guarded":true}}"#
        ))
    }

    #[test]
    fn differences_point_to_the_item() {
        let same = full("203.0.113.7", "zh-TW", "zh-TW,zh;q=0.9", "Asia/Taipei");
        let found = same.compare(EXIT, Some("zh-TW"), true);
        assert_eq!(
            [
                found.exit.result,
                found.language.result,
                found.timezone.result
            ],
            [Match::Same; 3]
        );
        let other = full("203.0.113.8", "zh-TW", "ja,en", "Asia/Tokyo");
        let found = other.compare(EXIT, Some("zh-TW"), true);
        assert_eq!(found.exit.result, Match::Different);
        assert_eq!(found.language.result, Match::Different);
        assert_eq!(found.language.actual.as_deref(), Some("ja"));
        assert_eq!(found.timezone.actual.as_deref(), Some("Asia/Tokyo"));
        assert_eq!(found.timezone.result, Match::Different);
        assert_eq!(other.compare(EXIT, None, false).language.result, Match::Own);
    }

    #[test]
    fn menu_language_must_match_too() {
        for (language, menu, same) in [
            ("ja-JP", "ja", true),
            ("ja-JP", "zh-CN", false),
            ("zh-TW", "zh-CN", false),
            ("zh-HK", "zh-TW", true),
            ("en-SG", "en-GB", true),
        ] {
            let mut found = full("203.0.113.7", language, language, "Asia/Taipei");
            found.language.as_mut().unwrap().menu = menu.into();
            let item = found.compare(EXIT, Some(language), true).language;
            assert_eq!(item.result == Match::Same, same, "{language} {menu}");
            assert_eq!(
                item.actual.as_deref(),
                Some(if same { language } else { menu })
            );
        }
    }

    #[test]
    fn missing_data_is_never_a_pass() {
        let empty = report(
            r#"{"exit":{"problem":"timeout"},"language":null,"timezone":null,"guarded":null}"#,
        );
        assert_eq!(empty.exit(), None);
        let found = empty.compare(EXIT, Some("zh-TW"), true);
        assert_eq!(
            [
                found.exit.result,
                found.language.result,
                found.timezone.result
            ],
            [Match::Unknown; 3]
        );
        // 出口地区还没查到
        let known = full("203.0.113.7", "zh-CN", "zh-CN", "Asia/Shanghai");
        assert_eq!(
            known.compare(EXIT, None, true).language.result,
            Match::Unknown
        );
        for ip in ["", "example", "2001:db8::1", "<html>"] {
            assert_eq!(full(ip, "a", "a", "a").exit(), None, "{ip}");
        }
    }

    #[test]
    fn page_only_answers_its_own_address() {
        let page = Page::open(&Plan {
            exit_url: "https://exit.test/</script>",
            request: Duration::from_secs(1),
            language: None,
            timezone: None,
            webrtc: None,
        })
        .unwrap();
        let host = page.url().split('/').nth(2).unwrap().to_owned();
        let get = |host: &str, path: &str| {
            let mut stream = TcpStream::connect(page.url().split('/').nth(2).unwrap()).unwrap();
            write!(stream, "GET {path} HTTP/1.1\r\nHost: {host}\r\n\r\n").unwrap();
            whole(stream)
        };
        let path = page.url().split_once(&host).unwrap().1.to_owned();
        let own = get(&host, &path);
        assert!(own.starts_with("HTTP/1.1 200") && own.contains("exit.test/\\u003c/script>"));
        assert!(get(&host, "/").starts_with("HTTP/1.1 404"));
        // 别的网站把域名解析到本机时，来源对不上
        assert!(get("evil.test", &path).starts_with("HTTP/1.1 404"));
        assert!(page.wait(Duration::ZERO).is_none());
    }

    #[test]
    fn progress_tracks_steps_without_leaking_token() {
        let page = Page::open(&Plan {
            exit_url: "https://exit.test/ip",
            request: Duration::from_secs(1),
            language: None,
            timezone: None,
            webrtc: Some(Duration::from_secs(5)),
        })
        .unwrap();
        let host = page.url().split('/').nth(2).unwrap().to_owned();
        let base = page.url().split_once(&host).unwrap().1.to_owned();
        let send = |req_host: &str, method: &str, path: &str| {
            let mut stream = TcpStream::connect(&host).unwrap();
            write!(
                stream,
                "{method} {path} HTTP/1.1\r\nHost: {req_host}\r\n\r\n"
            )
            .unwrap();
            whole(stream)
        };

        let begin = page.progress();
        assert_eq!((begin.connections, begin.page_opened), (0, false));
        // 空连接不算打开了核对页
        drop(TcpStream::connect(&host).unwrap());
        thread::sleep(Duration::from_millis(30));
        assert!(!page.progress().page_opened);

        assert!(send(&host, "GET", &base).starts_with("HTTP/1.1 200"));
        let opened = page.progress();
        assert_eq!((opened.page_opened, opened.script_ran), (true, false));

        // 非法阶段名和错误来源都被拒绝
        assert!(send(&host, "POST", &format!("{base}step/unknown")).starts_with("HTTP/1.1 404"));
        assert!(
            send("evil.test", "POST", &format!("{base}step/script")).starts_with("HTTP/1.1 404")
        );

        assert!(send(&host, "POST", &format!("{base}step/script")).starts_with("HTTP/1.1 204"));
        assert!(send(&host, "POST", &format!("{base}step/exit_retry")).starts_with("HTTP/1.1 204"));
        assert!(send(&host, "POST", &format!("{base}step/language")).starts_with("HTTP/1.1 204"));
        assert!(send(&host, "GET", &format!("{base}packets")).starts_with("HTTP/1.1 200"));
        let mid = page.progress();
        assert_eq!(
            (mid.exit, mid.language, mid.webrtc, mid.report),
            ("retrying", "done", Some("begun"), "waiting")
        );
        assert_eq!(mid.rejected, 2);

        assert!(send(&host, "POST", &format!("{base}step/exit")).starts_with("HTTP/1.1 204"));
        assert!(send(&host, "POST", &format!("{base}step/webrtc")).starts_with("HTTP/1.1 204"));
        assert!(send(&host, "POST", &format!("{base}step/report")).starts_with("HTTP/1.1 204"));
        let sent = page.progress();
        assert_eq!(
            (sent.exit, sent.webrtc, sent.report),
            ("done", Some("done"), "begun")
        );
        assert!(
            send(&host, "POST", &format!("{base}step/report_error")).starts_with("HTTP/1.1 204")
        );
        let end = page.progress();
        assert_eq!(end.report, "failed");
        let token = base.trim_matches('/');
        assert!(!format!("{end:?}").contains(token), "泄露了一次性编号");
    }
}
