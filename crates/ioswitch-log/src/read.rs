//! 读回写过的日志。正在写的时候也能读，读不出来的行只记数。

use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use serde::Serialize;
use serde_json::{Map, Value as Json};
use time::{
    Date, Month, OffsetDateTime, PrimitiveDateTime, Time, UtcOffset, macros::format_description,
};

use crate::{Category, event::stamp, file};

const ALL: [Category; 5] = [
    Category::Network,
    Category::Runtime,
    Category::Security,
    Category::Crash,
    Category::Diagnostic,
];

/// 读回来的一条。字段原样留着，以后加了新的也看得到
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(transparent)]
pub struct Record(Map<String, Json>);

impl Record {
    pub fn parse(line: &str) -> Option<Self> {
        let record = Self(serde_json::from_str(line).ok()?);
        // 至少要说得出什么时候发生了什么
        let whole = ["timestamp", "event"]
            .iter()
            .all(|name| !record.text(name).is_empty());
        whole.then_some(record)
    }

    pub fn get(&self, name: &str) -> &Json {
        self.0.get(name).unwrap_or(&Json::Null)
    }

    /// 没有这一项时是空的
    pub fn text(&self, name: &str) -> &str {
        self.get(name).as_str().unwrap_or_default()
    }

    pub fn detail(&self, name: &str) -> &Json {
        &self.get("details")[name]
    }

    pub fn details(&self) -> impl Iterator<Item = (&String, &Json)> {
        self.get("details").as_object().into_iter().flatten()
    }

    /// UTC 时间，按文字比就是按时间比
    pub fn at(&self) -> &str {
        self.text("timestamp")
    }

    /// 合并了几次时，最后一次的时间
    pub fn last(&self) -> &str {
        match self.text("last_seen") {
            "" => self.at(),
            last => last,
        }
    }

    pub fn times(&self) -> u64 {
        self.get("observed_count").as_u64().unwrap_or(1)
    }

    /// 从轻到重。认不出的当作一般
    pub fn weight(&self) -> u8 {
        weight(self.text("level")).unwrap_or(2)
    }

    /// 同一毫秒里的按写的先后
    fn order(&self) -> (&str, &str, u64) {
        let sequence = self.get("sequence").as_u64().unwrap_or_default();
        (self.at(), self.text("producer_id"), sequence)
    }
}

/// 级别从轻到重排第几
pub fn weight(level: &str) -> Option<u8> {
    let all = ["trace", "debug", "info", "warn", "error", "critical"];
    let found = all.iter().position(|known| *known == level)?;
    Some(found as u8)
}

#[derive(Default)]
pub struct Found {
    /// 按时间排好
    pub records: Vec<Record>,
    /// 读不出来的行，例如写到一半断电留下的
    pub broken: usize,
}

/// 读出 `since` 以后的，没给就是全部。`wanted` 先看一眼原文，不要的不用解析
pub fn read(logs: &Path, since: Option<&str>, wanted: impl Fn(&str) -> bool) -> io::Result<Found> {
    // 没有这个目录、没权限读，都在这里说清楚
    fs::read_dir(logs)?;
    let mut found = Found::default();
    for category in ALL {
        for path in files(logs, category, since)? {
            let bytes = match fs::read(&path) {
                Ok(bytes) => bytes,
                // 用户刚好删掉了
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            let text = String::from_utf8_lossy(&bytes);
            for line in text.split_inclusive('\n') {
                // 最后半行可能正在写
                if !line.ends_with('\n') || line.trim().is_empty() {
                    continue;
                }
                match Record::parse(line) {
                    None => found.broken += 1,
                    Some(record) if since.is_some_and(|since| record.last() < since) => {}
                    Some(record) if wanted(line) => found.records.push(record),
                    Some(_) => {}
                }
            }
        }
    }
    found.records.sort_by(|a, b| a.order().cmp(&b.order()));
    Ok(found)
}

/// 这一类的文件，从旧到新。文件名里是它建好的日期，后一个建好时前一个已经写完，
/// 所以后一个也在 `since` 之前的不用读
fn files(logs: &Path, category: Category, since: Option<&str>) -> io::Result<Vec<PathBuf>> {
    let dir = logs.join(category.name());
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        Err(error) => return Err(error),
    };
    let mut all = vec![];
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        if let Some(key) = name.to_str().and_then(|name| file::parse(category, name)) {
            all.push((key, entry.path()));
        }
    }
    all.sort();
    let day = since.and_then(|since| since.get(..10)).unwrap_or_default();
    let first = all.iter().rposition(|((date, _), _)| date.as_str() < day);
    Ok(all
        .into_iter()
        .skip(first.unwrap_or_default())
        .map(|(_, path)| path)
        .collect())
}

pub type Offset = UtcOffset;

/// 这台电脑现在的时区
pub fn offset() -> Offset {
    UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC)
}

/// 例如 `+09:00`，和日志里的写法一样
pub fn offset_text(offset: Offset) -> String {
    let (hours, minutes, _) = offset.as_hms();
    let sign = if offset.is_negative() { '-' } else { '+' };
    format!("{sign}{:02}:{:02}", hours.abs(), minutes.abs())
}

/// 日志里的时间换成这个时区的，例如 `01-02 14:30:05`
pub fn local(at: &str, offset: Offset) -> Option<String> {
    let at = parsed(at)?.to_offset(offset);
    let form = format_description!("[month]-[day] [hour]:[minute]:[second]");
    at.format(form).ok()
}

/// 两个时间隔了多久。先后反了算零
pub fn between(from: &str, to: &str) -> Option<Duration> {
    let took = parsed(to)? - parsed(from)?;
    Some(took.try_into().unwrap_or_default())
}

fn parsed(at: &str) -> Option<OffsetDateTime> {
    let form =
        format_description!("[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:3]Z");
    Some(PrimitiveDateTime::parse(at, form).ok()?.assume_utc())
}

/// 这么久以前，写成日志里的时间
pub fn ago(back: Duration) -> String {
    stamp(
        SystemTime::now()
            .checked_sub(back)
            .unwrap_or(SystemTime::UNIX_EPOCH),
    )
}

/// 用户写的时刻，写成日志里的时间：`14:30`、`14:30:05`、`2027-01-02`、`2027-01-02 14:30`，
/// 也可以照抄日志里的。只写了几点几分时，是最近过去的那一次
pub fn moment(text: &str, offset: Offset) -> Option<String> {
    moment_at(text, OffsetDateTime::now_utc().to_offset(offset))
}

fn moment_at(text: &str, now: OffsetDateTime) -> Option<String> {
    let text = text.trim();
    if parsed(text).is_some() {
        return Some(text.into());
    }
    let (day, clock) = match text.split_once([' ', 'T']) {
        Some((day, clock)) => (Some(day), clock),
        None if text.contains(':') => (None, text),
        None => (Some(text), "0:0"),
    };
    let numbers = |text: &str, by: char| -> Option<Vec<u16>> {
        text.split(by).map(|part| part.parse().ok()).collect()
    };
    let clock = match numbers(clock, ':')?[..] {
        [hour, minute] => (hour, minute, 0),
        [hour, minute, second] => (hour, minute, second),
        _ => return None,
    };
    let small = |number: u16| u8::try_from(number).ok();
    let clock = Time::from_hms(small(clock.0)?, small(clock.1)?, small(clock.2)?).ok()?;
    let date = match day {
        None => now.date(),
        Some(day) => {
            let (year, month, day) = match numbers(day, '-')?[..] {
                [year, month, day] => (i32::from(year), month, day),
                [month, day] => (now.year(), month, day),
                _ => return None,
            };
            let month = Month::try_from(small(month)?).ok()?;
            Date::from_calendar_date(year, month, small(day)?).ok()?
        }
    };
    let mut at = PrimitiveDateTime::new(date, clock).assume_offset(now.offset());
    if day.is_none() && at > now {
        at -= time::Duration::DAY;
    }
    Some(stamp(at.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Event, Level, Log, Options};

    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            let id = getrandom::u64().unwrap();
            let dir = std::env::temp_dir().join(format!("ioswitch-read-{id:x}"));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn put(&self, name: &str, lines: &[(&str, &str)]) {
            let text: String = lines
                .iter()
                .map(|(at, event)| {
                    format!("{{\"timestamp\":\"{at}\",\"event\":\"{event}\",\"sequence\":1}}\n")
                })
                .collect();
            let path = self.0.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn names(found: &Found) -> Vec<&str> {
        found.records.iter().map(|it| it.text("event")).collect()
    }

    #[test]
    fn what_was_written_can_be_read_back() {
        let dir = Dir::new();
        let log = Log::start(Options::new(&dir.0));
        let id = crate::Id::random();
        let event = Event::new(Category::Security, Level::Warn, "test", "one", "One");
        log.record(event.incident(&id).detail("port", 53u16));
        log.record(Event::new(
            Category::Runtime,
            Level::Info,
            "test",
            "two",
            "Two",
        ));
        assert!(log.close(Duration::from_secs(20)));
        let found = read(&dir.0, None, |_| true).unwrap();
        assert_eq!(names(&found), ["one", "two"]);
        let one = &found.records[0];
        assert_eq!(one.text("incident_id"), id.as_str());
        assert_eq!(one.detail("port"), 53);
        assert!(one.weight() > found.records[1].weight());
        assert!(local(one.at(), UtcOffset::UTC).is_some());
        let only = read(&dir.0, None, |line| line.contains(id.as_str())).unwrap();
        assert_eq!(names(&only), ["one"]);
        assert!(read(&dir.0.join("none"), None, |_| true).is_err());
    }

    /// 几类合起来按时间排；旧文件可能接着写了好几天，不能只看文件名里的日期
    #[test]
    fn a_range_spans_categories_and_long_lived_files() {
        let dir = Dir::new();
        dir.put(
            "runtime/runtime-2027-01-01-001.jsonl",
            &[("2027-01-01T01:00:00.000Z", "old")],
        );
        dir.put(
            "runtime/runtime-2027-01-02-001.jsonl",
            &[
                ("2027-01-02T01:00:00.000Z", "early"),
                ("2027-01-05T03:00:00.000Z", "late"),
            ],
        );
        dir.put(
            "network/network-2027-01-05-001.jsonl",
            &[("2027-01-05T02:00:00.000Z", "middle")],
        );
        fs::write(dir.0.join("network/notes.txt"), "?").unwrap();
        let since = Some("2027-01-05T00:00:00.000Z");
        let found = read(&dir.0, since, |_| true).unwrap();
        assert_eq!(names(&found), ["middle", "late"]);
        let found = read(&dir.0, None, |_| true).unwrap();
        assert_eq!(names(&found), ["old", "early", "middle", "late"]);
    }

    /// 写坏的行说得出有几行，正在写的最后半行不算
    #[test]
    fn broken_lines_are_counted() {
        let dir = Dir::new();
        fs::create_dir_all(dir.0.join("crash")).unwrap();
        let text = "{\"timestamp\":\"2027-01-01T01:00:00.000Z\",\"event\":\"fine\"}\n\
                    {\"half\n{\"event\":\"no_time\"}\n{\"timestamp\":\"2027";
        fs::write(dir.0.join("crash/crash-2027-01-01-001.jsonl"), text).unwrap();
        let found = read(&dir.0, None, |_| true).unwrap();
        assert_eq!((names(&found), found.broken), (vec!["fine"], 2));
    }

    #[test]
    fn moments_are_read_in_the_local_time() {
        let offset = UtcOffset::from_hms(9, 0, 0).unwrap();
        let now = parsed("2027-01-02T06:00:00.000Z")
            .unwrap()
            .to_offset(offset);
        let at = |text: &str| moment_at(text, now);
        for (text, expected) in [
            ("14:30", "2027-01-02T05:30:00.000Z"),
            // 今天还没到这个时候，说的是昨天
            ("23:00", "2027-01-01T14:00:00.000Z"),
            ("2027-01-01", "2026-12-31T15:00:00.000Z"),
            ("01-02 08:00:05", "2027-01-01T23:00:05.000Z"),
            ("2027-01-01 14:30", "2027-01-01T05:30:00.000Z"),
            ("2027-01-02T05:30:00.123Z", "2027-01-02T05:30:00.123Z"),
        ] {
            assert_eq!(at(text).as_deref(), Some(expected), "{text}");
        }
        for bad in ["", "soon", "25:00", "2027-13-01", "14:30:00:1"] {
            assert_eq!(at(bad), None, "{bad}");
        }
        assert_eq!(
            local("2027-01-02T05:30:00.000Z", offset).as_deref(),
            Some("01-02 14:30:00")
        );
        assert_eq!(offset_text(offset), "+09:00");
        let (a, b) = ("2027-01-02T05:30:00.000Z", "2027-01-02T05:31:30.500Z");
        assert_eq!(between(a, b), Some(Duration::from_millis(90_500)));
        assert_eq!(between(b, a), Some(Duration::ZERO));
    }
}
