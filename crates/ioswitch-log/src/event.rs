//! 一条日志里能写什么。

use std::{
    collections::BTreeMap,
    io,
    net::IpAddr,
    panic::Location,
    path::Path,
    time::{Duration, SystemTime},
};

use serde::Serialize;
use time::{OffsetDateTime, UtcOffset};

use crate::Operation;

/// 附加信息最多几项，一项里的列表最多几个
const DETAILS: usize = 32;
const ITEMS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Network,
    Runtime,
    Security,
    Diagnostic,
    Crash,
}

impl Category {
    pub fn name(self) -> &'static str {
        match self {
            Self::Network => "network",
            Self::Runtime => "runtime",
            Self::Security => "security",
            Self::Diagnostic => "diagnostic",
            Self::Crash => "crash",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    /// 这两级平时只留在内存里，出了故障才写盘
    Trace,
    Debug,
    Info,
    Warn,
    Error,
    Critical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Started,
    Success,
    Failed,
    Partial,
    Cancelled,
    Unknown,
}

/// 安全状态。没有证据就写 `Unknown`，不猜
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Safety {
    Blocked,
    ProtectionError,
    SuspectedLeak,
    ConfirmedLeak,
    Unknown,
}

/// 把几条日志连起来的编号
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
pub struct Id(String);

impl Id {
    pub fn random() -> Self {
        // 系统随机数取不到时编号会重复，日志照常能写
        let bytes = getrandom::u64().unwrap_or_default();
        Self(format!("{bytes:016x}"))
    }

    /// 已有的编号，例如档案和账号的，或者从别的进程传来的。不像编号的不收
    pub fn parse(text: &str) -> Option<Self> {
        let fine = |byte: u8| byte.is_ascii_alphanumeric() || b"-_".contains(&byte);
        ((1..=40).contains(&text.len()) && text.bytes().all(fine)).then(|| Self(text.into()))
    }

    /// 没有编号、只有名字的，按名字算出一个，例如节点。同样的名字总是同一个编号。
    /// 旧日志里的要一直对得上，算法不能改
    pub fn of(parts: &[&str]) -> Self {
        // FNV-1a。标准库的哈希不保证以后不变
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        for byte in parts.iter().flat_map(|part| part.bytes().chain([0])) {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        }
        Self(format!("{hash:016x}"))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// 能写进日志的值。故意没有 `From<String>`：报错、网址、命令和路径里可能有密钥和用户名，
/// 要先变成代码里写死的文字、数字，或者下面几种核对过的内容
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(transparent)]
pub struct Value(Inner);

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
enum Inner {
    Unknown,
    Bool(bool),
    Number(i64),
    Code(&'static str),
    Text(String),
    List(Vec<Value>),
    Object(BTreeMap<&'static str, Value>),
}

impl Value {
    /// 查不到或者不能确定
    pub const UNKNOWN: Self = Self(Inner::Unknown);

    /// 程序的文件名，不带目录。目录里常有用户名
    pub fn program(path: &Path) -> Self {
        let name = path.file_name().and_then(|name| name.to_str());
        Self::checked(name.unwrap_or_default(), 128, |c| !c.is_control())
    }

    pub fn ip(ip: IpAddr) -> Self {
        Self(Inner::Text(ip.to_string()))
    }

    /// 只有域名，带着协议、端口或路径的都不收
    pub fn domain(name: &str) -> Self {
        Self::checked(&name.to_ascii_lowercase(), 253, |c| {
            c.is_ascii_alphanumeric() || "-_.".contains(c)
        })
    }

    /// 版本号，例如 `v1.19.36`、`10.0.19045`
    pub fn version(text: &str) -> Self {
        Self::checked(text, 32, |c| c.is_ascii_alphanumeric() || "-+.".contains(c))
    }

    /// 代码里的名字，例如函数和线程。太长的只留前面
    pub fn symbol(text: &str) -> Self {
        let text: String = text.chars().take(160).collect();
        Self::checked(&text, 160, |c| {
            c.is_ascii_alphanumeric() || "_-:<>{}#$&*,;=()[]. '+".contains(c)
        })
    }

    /// Windows 的时区，例如 `China Standard Time`
    pub fn zone(key: &str) -> Self {
        Self::checked(key, 64, |c| {
            c.is_ascii_alphanumeric() || " -+.()".contains(c)
        })
    }

    /// 国家或地区代码，例如 `JP`
    pub fn region(code: &str) -> Self {
        Self::checked(code, 2, |c| c.is_ascii_uppercase())
    }

    pub fn hex(number: u64) -> Self {
        Self(Inner::Text(format!("0x{number:08X}")))
    }

    pub fn list(items: impl IntoIterator<Item = Self>) -> Self {
        Self(Inner::List(items.into_iter().take(ITEMS).collect()))
    }

    /// 一样东西的几项内容，例如受影响的一个应用
    pub fn object(items: impl IntoIterator<Item = (&'static str, Self)>) -> Self {
        Self(Inner::Object(items.into_iter().take(ITEMS).collect()))
    }

    fn checked(text: &str, limit: usize, fine: impl Fn(char) -> bool) -> Self {
        if text.is_empty() || text.len() > limit || !text.chars().all(fine) {
            return Self::UNKNOWN;
        }
        Self(Inner::Text(text.into()))
    }

    fn weight(&self) -> usize {
        size_of::<Self>()
            + match &self.0 {
                Inner::Text(text) => text.len(),
                Inner::List(items) => items.iter().map(Self::weight).sum(),
                Inner::Object(items) => items.values().map(|item| item.weight() + 32).sum(),
                _ => 0,
            }
    }
}

impl From<&'static str> for Value {
    fn from(code: &'static str) -> Self {
        Self(Inner::Code(code))
    }
}

impl From<bool> for Value {
    fn from(value: bool) -> Self {
        Self(Inner::Bool(value))
    }
}

impl From<Id> for Value {
    fn from(id: Id) -> Self {
        Self(Inner::Text(id.0))
    }
}

impl<T: Into<Self>> From<Option<T>> for Value {
    fn from(value: Option<T>) -> Self {
        value.map_or(Self::UNKNOWN, Into::into)
    }
}

macro_rules! numbers {
    ($($kind:ty)*) => {$(
        impl From<$kind> for Value {
            fn from(value: $kind) -> Self {
                Self(i64::try_from(value).map_or(Inner::Unknown, Inner::Number))
            }
        }
    )*};
}
numbers!(u8 u16 u32 u64 u128 usize i32 i64);

/// 写之前的一条日志。名字和说明用英文
#[derive(Clone, Debug)]
pub struct Event {
    pub(crate) at: SystemTime,
    /// 合并了多次时，最后一次的时间
    last: Option<SystemTime>,
    /// 事件不是现在发生的，要另外写明什么时候采集到的
    past: bool,
    offset: Option<UtcOffset>,
    source: &'static Location<'static>,
    pub(crate) category: Category,
    pub(crate) level: Level,
    pub(crate) name: &'static str,
    pub(crate) component: &'static str,
    message: &'static str,
    pub(crate) incident: Option<Id>,
    /// 这个线程正在做的那一次
    operation: Option<Operation>,
    profile: Option<Id>,
    application: Option<Id>,
    outcome: Option<Outcome>,
    error: Option<Value>,
    duration: Option<Duration>,
    safety: Option<Safety>,
    /// 外面一层空着是没写，里面空着是不能确定
    self_test: Option<Option<bool>>,
    count: Option<u64>,
    details: BTreeMap<&'static str, Value>,
}

impl Event {
    /// 代码位置自动记下来，是调用这里的那一行
    #[track_caller]
    pub fn new(
        category: Category,
        level: Level,
        component: &'static str,
        name: &'static str,
        message: &'static str,
    ) -> Self {
        Self {
            at: SystemTime::now(),
            last: None,
            past: false,
            // IOSwitch 会改 Windows 的时区，每条都现查
            offset: UtcOffset::current_local_offset().ok(),
            source: Location::caller(),
            category,
            level,
            name,
            component,
            message,
            incident: None,
            operation: Operation::current(),
            profile: None,
            application: None,
            outcome: None,
            error: None,
            duration: None,
            safety: None,
            self_test: None,
            count: None,
            details: BTreeMap::new(),
        }
    }

    /// 事件实际发生的时间，用于事后才采集到的
    pub fn at(mut self, at: SystemTime) -> Self {
        self.at = at;
        self.past = true;
        self
    }

    /// 说的是以前那次故障，例如它恢复了
    pub fn incident(mut self, id: &Id) -> Self {
        self.incident = Some(id.clone());
        self
    }

    pub fn level(mut self, level: Level) -> Self {
        self.level = level;
        self
    }

    pub fn profile(mut self, id: &Id) -> Self {
        self.profile = Some(id.clone());
        self
    }

    pub fn application(mut self, id: &Id) -> Self {
        self.application = Some(id.clone());
        self
    }

    pub fn outcome(mut self, outcome: Outcome) -> Self {
        self.outcome = Some(outcome);
        self
    }

    /// 错误代码。报错的原文不能写进来
    pub fn code(mut self, code: impl Into<Value>) -> Self {
        self.error = Some(code.into());
        self
    }

    /// 只留系统的错误编号，没有就留错误的种类
    pub fn error(self, error: &io::Error) -> Self {
        let code = match error.raw_os_error() {
            Some(code) => format!("os_{code}"),
            None => format!("{:?}", error.kind()),
        };
        self.code(Value(Inner::Text(code)))
    }

    pub fn duration(mut self, took: Duration) -> Self {
        self.duration = Some(took);
        self
    }

    pub fn safety(mut self, safety: Safety) -> Self {
        self.safety = Some(safety);
        self
    }

    /// 是不是防护自检。不能确定时传 `None`
    pub fn self_test(mut self, own: Option<bool>) -> Self {
        self.self_test = Some(own);
        self
    }

    /// 合并了多次时，实际发生了多少次
    pub fn count(mut self, count: u64) -> Self {
        self.count = Some(count);
        self
    }

    pub fn detail(mut self, name: &'static str, value: impl Into<Value>) -> Self {
        if self.details.len() < DETAILS || self.details.contains_key(name) {
            self.details.insert(name, value.into());
        }
        self
    }

    /// 除了时间、次数和在哪次操作里，都一样的算同一件事
    pub(crate) fn kind(&self) -> String {
        format!(
            "{:?}",
            (
                (self.category, self.level, self.component, self.name),
                (&self.profile, &self.application),
                (self.outcome, &self.error, self.safety, self.self_test),
                &self.details,
            )
        )
    }

    /// 和另一次合在一起写。不是同一次操作的，就不说是哪一次
    pub(crate) fn merge(&mut self, other: &Self) {
        if self.operation != other.operation {
            self.operation = None;
        }
    }

    /// 从这一次起一共发生了多少次，最后一次在什么时候
    pub(crate) fn total(mut self, count: u64, last: SystemTime) -> Self {
        self.last = Some(last);
        self.count(count)
    }

    pub(crate) fn times(&self) -> u64 {
        self.count.unwrap_or(1)
    }

    /// 大约占多少内存
    pub(crate) fn weight(&self) -> usize {
        let details = self.details.values().map(|value| value.weight() + 32);
        size_of::<Self>() + details.sum::<usize>()
    }

    /// 一行 JSON，连换行符在内不超过 `limit`。太长时去掉附加信息并写明
    pub(crate) fn line(&self, origin: Origin, limit: usize) -> Vec<u8> {
        let full = self.encode(origin, &self.details, None);
        if full.len() <= limit {
            return full;
        }
        self.encode(origin, &BTreeMap::new(), Some(full.len()))
    }

    fn encode(
        &self,
        origin: Origin,
        details: &BTreeMap<&'static str, Value>,
        cut: Option<usize>,
    ) -> Vec<u8> {
        let line = Line {
            schema_version: 1,
            timestamp: stamp(self.at),
            last_seen: self.last.map(stamp),
            collected_at: self.past.then(|| stamp(SystemTime::now())),
            utc_offset: self.offset.map(|offset| {
                let (hours, minutes, _) = offset.as_hms();
                let sign = if offset.is_negative() { '-' } else { '+' };
                format!("{sign}{:02}:{:02}", hours.abs(), minutes.abs())
            }),
            category: self.category,
            level: self.level,
            component: self.component,
            event: self.name,
            message: self.message,
            result: self.outcome,
            error_code: self.error.as_ref(),
            duration_ms: self.duration.map(|took| took.as_millis()),
            security_status: self.safety,
            self_test: self.self_test,
            observed_count: self.count,
            details,
            truncated: cut.map(|_| true),
            original_size_bytes: cut,
            source: place(self.source.file(), self.source.line()).0,
            operation_id: self.operation.as_ref().map(|it| &it.id),
            trigger: self.operation.as_ref().map(|it| it.trigger),
            incident_id: self.incident.as_ref(),
            profile_id: self.profile.as_ref(),
            application_id: self.application.as_ref(),
            session_id: origin.session,
            producer_id: origin.producer,
            sequence: origin.sequence,
            event_id: format!("{}-{}", origin.producer.0, origin.sequence),
        };
        // 都是上面列出的类型，不会失败
        let mut bytes = serde_json::to_vec(&line).unwrap_or_default();
        bytes.push(b'\n');
        bytes
    }
}

/// 哪个进程写的第几条
#[derive(Clone, Copy)]
pub(crate) struct Origin<'a> {
    pub session: &'a Id,
    pub producer: &'a Id,
    pub sequence: u64,
}

/// 写进文件的样子。字段名是日志格式的一部分，改了要加大 `schema_version`
#[derive(Serialize)]
struct Line<'a> {
    schema_version: u8,
    timestamp: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_seen: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    collected_at: Option<String>,
    utc_offset: Option<String>,
    category: Category,
    level: Level,
    component: &'a str,
    event: &'a str,
    message: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Outcome>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error_code: Option<&'a Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    duration_ms: Option<u128>,
    #[serde(skip_serializing_if = "Option::is_none")]
    security_status: Option<Safety>,
    #[serde(skip_serializing_if = "Option::is_none")]
    self_test: Option<Option<bool>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    observed_count: Option<u64>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    details: &'a BTreeMap<&'static str, Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    truncated: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    original_size_bytes: Option<usize>,
    source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    operation_id: Option<&'a Id>,
    #[serde(skip_serializing_if = "Option::is_none")]
    trigger: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    incident_id: Option<&'a Id>,
    #[serde(skip_serializing_if = "Option::is_none")]
    profile_id: Option<&'a Id>,
    #[serde(skip_serializing_if = "Option::is_none")]
    application_id: Option<&'a Id>,
    session_id: &'a Id,
    producer_id: &'a Id,
    sequence: u64,
    event_id: String,
}

/// 只留最后两级。编译时的完整路径里有打包的人的用户名
pub(crate) fn place(file: &str, line: u32) -> Place {
    let mut parts: Vec<_> = file.rsplit(['/', '\\']).take(2).collect();
    parts.reverse();
    Place(format!("{}:{line}", parts.join("/")))
}

/// 代码位置
pub(crate) struct Place(String);

impl From<Place> for Value {
    fn from(place: Place) -> Self {
        Self(Inner::Text(place.0))
    }
}

/// 定长，按文字比就是按时间比
pub(crate) fn stamp(at: SystemTime) -> String {
    let at = OffsetDateTime::from(at);
    let (hour, minute, second, milli) = at.to_hms_milli();
    format!("{}T{hour:02}:{minute:02}:{second:02}.{milli:03}Z", day(at))
}

fn day(at: OffsetDateTime) -> String {
    let (year, month, day) = at.to_calendar_date();
    format!("{year:04}-{:02}-{day:02}", u8::from(month))
}

/// 今天的 UTC 日期，用在文件名里
pub(crate) fn today() -> String {
    day(OffsetDateTime::now_utc())
}

#[cfg(test)]
mod tests {
    use std::time::UNIX_EPOCH;

    use super::*;

    fn json(event: &Event, limit: usize) -> serde_json::Value {
        let (session, producer) = (Id::random(), Id::random());
        let origin = Origin {
            session: &session,
            producer: &producer,
            sequence: 7,
        };
        let line = event.line(origin, limit);
        assert!(line.len() <= limit && line.ends_with(b"\n"));
        serde_json::from_slice(&line).unwrap()
    }

    fn event() -> Event {
        Event::new(Category::Runtime, Level::Info, "test", "something", "Hi")
    }

    #[test]
    fn unchecked_text_does_not_get_in() {
        let text = |text: &str| Value(Inner::Text(text.into()));
        #[cfg(windows)]
        assert_eq!(
            Value::program(Path::new(r"C:\Users\someone\tool.exe")),
            text("tool.exe")
        );
        for url in [
            "https://a.test/x?token=1",
            "a.test/x",
            "user@a.test",
            "a.test:443",
            "",
        ] {
            assert_eq!(Value::domain(url), Value::UNKNOWN, "{url}");
        }
        assert_eq!(Value::domain("A.Test"), text("a.test"));
        assert_eq!(Value::region("JP"), text("JP"));
        for other in ["Japan", "jp", ""] {
            assert_eq!(Value::region(other), Value::UNKNOWN, "{other}");
        }
        assert!(Id::parse("3f2a-b_1").is_some());
        for text in ["", "a b", "a@b.test", r"C:\x", &"x".repeat(41)] {
            assert!(Id::parse(text).is_none(), "{text}");
        }
        let code = |error| json(&event().error(&error), 4096)["error_code"].clone();
        assert_eq!(
            code(io::Error::other("https://a.test/sub?token=1")),
            "Other"
        );
        assert_eq!(code(io::Error::from_raw_os_error(10013)), "os_10013");
    }

    #[test]
    fn unused_fields_are_left_out_but_unknown_ones_are_null() {
        let shown = json(&event(), 4096);
        for name in ["operation_id", "self_test", "details", "collected_at"] {
            assert!(shown.get(name).is_none(), "{name}");
        }
        let source = shown["source"].as_str().unwrap();
        assert!(source.starts_with("src/event.rs:"), "{source}");
        let event = event().self_test(None).detail("pid", Value::UNKNOWN);
        let shown = json(&event, 4096);
        assert!(shown.get("self_test").unwrap().is_null());
        assert!(shown["details"].get("pid").unwrap().is_null());
    }

    /// 旧日志里的编号要一直对得上
    #[test]
    fn a_name_always_gets_the_same_number() {
        assert_eq!(Id::of(&["p1", "US01"]).as_str(), "2bd70e1ed1c3547b");
        assert_ne!(Id::of(&["p1", "US01"]), Id::of(&["p1U", "S01"]));
    }

    #[test]
    fn past_events_keep_both_times() {
        let at = UNIX_EPOCH + Duration::from_millis(1_500);
        let shown = json(&event().at(at), 4096);
        assert_eq!(shown["timestamp"], "1970-01-01T00:00:01.500Z");
        assert!(shown["collected_at"].as_str().unwrap() > "2026");
    }

    #[test]
    fn a_line_that_is_too_long_drops_its_details_and_says_so() {
        let many = Value::list((0..1000).map(|_| "0123456789".into()));
        let event = event().detail("items", many);
        let shown = json(&event, 4096);
        assert_eq!(shown["details"]["items"].as_array().unwrap().len(), ITEMS);
        let shown = json(&event, 700);
        assert_eq!(shown["truncated"], true);
        assert!(shown["original_size_bytes"].as_u64().unwrap() > 700);
        assert!(shown.get("details").is_none());
    }
}
