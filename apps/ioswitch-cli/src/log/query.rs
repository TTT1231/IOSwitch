//! 要查什么、哪段时间、关于谁。

use std::{ffi::OsString, time::Duration};

use ioswitch_log::read::{self, Found, Record};
use serde_json::Value as Json;

use super::names::{Kind, Names};

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum What {
    #[default]
    Overview,
    List,
    Show(String),
    Help,
}

/// 命令行里写的
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Query {
    pub what: What,
    since: Option<String>,
    until: Option<String>,
    run: Option<String>,
    profile: Option<String>,
    account: Option<String>,
    node: Option<String>,
    proxy: Option<String>,
    app: Option<String>,
    category: Option<String>,
    level: Option<String>,
    event: Option<String>,
    pub limit: Option<usize>,
    pub all: bool,
    pub json: bool,
}

/// 从什么时候到什么时候，写法和日志里的一样
pub struct Range {
    pub since: String,
    pub until: Option<String>,
    /// 只看这一次运行的
    session: Option<String>,
}

impl Range {
    pub fn contains(&self, record: &Record) -> bool {
        let early = self
            .until
            .as_ref()
            .is_none_or(|until| record.at() <= until.as_str());
        let same = self
            .session
            .as_ref()
            .is_none_or(|session| record.text("session_id") == session);
        early && same
    }
}

/// 一个条件
pub type Test<'a> = Box<dyn Fn(&Record) -> bool + 'a>;

const CATEGORIES: [&str; 5] = ["network", "runtime", "security", "crash", "diagnostic"];

impl Query {
    pub fn parse(args: &[OsString]) -> Result<Self, String> {
        let mut query = Self::default();
        let mut words = vec![];
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let text = arg.to_str().ok_or("参数里有无法识别的字符")?;
            // 也认 `--since=2h`
            let (name, mut given) = match text.split_once('=') {
                Some((name, value)) if name.starts_with("--") => (name, Some(value.to_owned())),
                _ => (text, None),
            };
            let mut value = || {
                let next = given
                    .take()
                    .or_else(|| args.next()?.to_str().map(Into::into));
                let fine = next.filter(|value| !value.is_empty() && !value.starts_with("--"));
                fine.ok_or_else(|| format!("{name} 后面要写内容"))
            };
            match name {
                "-h" | "--help" | "/?" => query.what = What::Help,
                "--since" => query.since = Some(value()?),
                "--until" => query.until = Some(value()?),
                "--run" => query.run = Some(value()?),
                "--profile" => query.profile = Some(value()?),
                "--account" => query.account = Some(value()?),
                "--node" => query.node = Some(value()?),
                "--proxy" => query.proxy = Some(value()?),
                "--app" => query.app = Some(value()?),
                "--category" => query.category = Some(value()?),
                "--level" => query.level = Some(value()?),
                "--event" => query.event = Some(value()?),
                "--limit" => {
                    let limit = value()?.parse().ok().filter(|limit| *limit > 0);
                    query.limit = Some(limit.ok_or("--limit 后面要写大于 0 的数")?);
                }
                "--all" => query.all = true,
                "--json" => query.json = true,
                _ if name.starts_with('-') => return Err(format!("不认识的参数 {name}")),
                _ => words.push(text),
            }
        }
        if query.what == What::Help {
            return Ok(query);
        }
        query.what = match words[..] {
            [] => What::Overview,
            ["list"] => What::List,
            ["show", id] => What::Show(id.into()),
            ["show"] => return Err("show 后面要写编号".into()),
            [word, ..] => return Err(format!("不认识的参数 {word}")),
        };
        let known = |given: &Option<String>, known: &[&str], name: &str| match given {
            Some(given) if !known.contains(&given.as_str()) => {
                Err(format!("{name} 只能是 {}", known.join("、")))
            }
            _ => Ok(()),
        };
        known(&query.category, &CATEGORIES, "--category")?;
        let levels = ["trace", "debug", "info", "warn", "error", "critical"];
        known(&query.level, &levels, "--level")?;
        Ok(query)
    }

    /// 要不要故障前后的细节
    pub fn details(&self) -> bool {
        self.all || self.category.as_deref() == Some("diagnostic")
    }

    /// `started` 读出 IOSwitch 每次打开的记录
    pub fn range(&self, started: impl FnOnce() -> Result<Found, String>) -> Result<Range, String> {
        let moment = |text: &str| {
            let at = ago(text).or_else(|| read::moment(text, read::offset()));
            at.ok_or_else(|| {
                format!("看不懂时间 {text}，可以写 30m、2h、3d、14:30 或 \"2027-01-02 14:30\"")
            })
        };
        let since = self.since.as_deref().map(moment).transpose()?;
        let until = self.until.as_deref().map(moment).transpose()?;
        let mut range = Range {
            since: since.clone().unwrap_or_else(|| read::ago(DAY)),
            until,
            session: None,
        };
        if let Some(run) = &self.run {
            let started = started()?.records;
            let chosen = match run.as_str() {
                "current" => started.last(),
                "previous" => started.iter().rev().nth(1),
                id => started.iter().find(|it| it.text("session_id") == id),
            };
            let chosen = chosen.ok_or_else(|| format!("日志里没有 {run} 这次运行"))?;
            range.session = Some(chosen.text("session_id").into());
            // 打开之前准备的时候也会记
            if since.is_none() {
                range.since = before(chosen.at());
            }
        }
        if (range.until.as_ref()).is_some_and(|until| *until < range.since) {
            return Err("--until 在 --since 之前".into());
        }
        Ok(range)
    }

    /// 关于谁、什么事。一条要全部符合
    pub fn tests<'a>(&'a self, names: &Names) -> Result<Vec<Test<'a>>, String> {
        let mut all: Vec<Test<'a>> = vec![];
        for (kind, text) in [
            (Kind::Profile, &self.profile),
            (Kind::Account, &self.account),
            (Kind::Node, &self.node),
            (Kind::Proxy, &self.proxy),
        ] {
            if let Some(text) = text {
                let ids = names.find(kind, text)?;
                all.push(Box::new(move |record| {
                    ids.iter().any(|id| mentions(record, id))
                }));
            }
        }
        if let Some(app) = &self.app {
            all.push(Box::new(move |record| about_app(record, app)));
        }
        if let Some(category) = &self.category {
            all.push(Box::new(move |record| record.text("category") == category));
        }
        if let Some(level) = self.level.as_deref().and_then(read::weight) {
            all.push(Box::new(move |record| record.weight() >= level));
        }
        if let Some(event) = &self.event {
            all.push(Box::new(move |record| record.text("event") == event));
        }
        Ok(all)
    }
}

/// `30m`、`2h`、`3d` 以前
fn ago(text: &str) -> Option<String> {
    let (number, unit) = text.split_at_checked(text.len().checked_sub(1)?)?;
    let unit = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 60 * 60,
        "d" => 24 * 60 * 60,
        _ => return None,
    };
    let seconds = number.parse::<u64>().ok()?.checked_mul(unit)?;
    Some(read::ago(Duration::from_secs(seconds)))
}

/// 同一分钟的开头
fn before(at: &str) -> String {
    match at.get(..16) {
        Some(minute) => format!("{minute}:00.000Z"),
        None => at.into(),
    }
}

/// 哪一项里提到这个编号，包括受影响的名单，和从什么改成什么
fn mentions(record: &Record, id: &str) -> bool {
    fn within(value: &Json, id: &str) -> bool {
        match value {
            Json::String(text) => text == id,
            Json::Array(items) => items.iter().any(|item| within(item, id)),
            Json::Object(items) => items.values().any(|item| within(item, id)),
            _ => false,
        }
    }
    record.text("profile_id") == id || within(record.get("details"), id)
}

/// 说的是这种应用，或者影响了它
fn about_app(record: &Record, app: &str) -> bool {
    let same = |value: &Json| {
        value
            .as_str()
            .is_some_and(|text| text.eq_ignore_ascii_case(app))
    };
    let one = |item: &Json| {
        ["app", "platform", "kind", "application_id"]
            .iter()
            .any(|name| same(&item[*name]))
    };
    let affected = record.detail("affected").as_array();
    same(record.get("application_id"))
        || one(record.get("details"))
        || affected.is_some_and(|all| all.iter().any(one))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Query, String> {
        Query::parse(&args.iter().map(OsString::from).collect::<Vec<_>>())
    }

    #[test]
    fn words_and_ranges_can_come_in_any_order() {
        assert_eq!(parse(&[]).unwrap().what, What::Overview);
        let query = parse(&["--since", "2h", "list", "--app=claude", "--limit", "5"]).unwrap();
        assert_eq!(query.what, What::List);
        assert_eq!(query.since.as_deref(), Some("2h"));
        assert_eq!(query.app.as_deref(), Some("claude"));
        assert_eq!(query.limit, Some(5));
        let show = parse(&["show", "9af3", "--json"]).unwrap();
        assert!(show.json && show.what == What::Show("9af3".into()));
        assert_eq!(parse(&["show", "-h"]).unwrap().what, What::Help);
    }

    #[test]
    fn wrong_usage_is_explained() {
        for (args, expected) in [
            (&["show"][..], "编号"),
            (&["tail"], "不认识的参数 tail"),
            (&["--since"], "--since 后面要写内容"),
            (&["--since", "--json"], "--since 后面要写内容"),
            (&["--level", "bad"], "--level 只能是"),
            (&["--category", "bad"], "--category 只能是"),
            (&["--limit", "0"], "大于 0"),
            (&["--follow"], "不认识的参数 --follow"),
        ] {
            let message = parse(args).unwrap_err();
            assert!(message.contains(expected), "{args:?}：{message}");
        }
        let nothing = || Ok(Found::default());
        let range = |args: &[&str]| parse(args).unwrap().range(nothing).map(|_| ());
        assert!(range(&["--since", "soon"]).unwrap_err().contains("看不懂"));
        let reversed = range(&["--since", "1h", "--until", "2h"]);
        assert!(reversed.unwrap_err().contains("之前"));
        assert!(range(&["--run", "previous"]).is_err());
        assert!(range(&["--since", "3d", "--until", "1h"]).is_ok());
    }
}
