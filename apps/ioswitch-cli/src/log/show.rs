//! 写成文字。事件、原因和字段照日志里的写，编号后面能接着查的都带上。

use std::{collections::BTreeSet, time::Duration};

use ioswitch_log::read::{self, Record};
use serde_json::Value as Json;

use super::{
    names::Names,
    query::Range,
    story::{End, Link, Problem, Run, Safety, same},
};

/// 一个问题里最多列几步经过
const STEPS: usize = 8;

pub struct Text<'a> {
    pub names: &'a Names,
    offset: Offset,
}

type Offset = ioswitch_log::read::Offset;

/// 例如 `2 分 5 秒`
fn took(time: Duration) -> String {
    let (ms, s) = (time.as_millis(), time.as_secs());
    match s {
        0 => format!("{ms} 毫秒"),
        1..60 => format!("{s} 秒"),
        60..3600 => format!("{} 分 {} 秒", s / 60, s % 60),
        _ => format!("{} 小时 {} 分", s / 3600, s / 60 % 60),
    }
}

fn plain(text: &str) -> String {
    // 程序的文件名是别人起的，不能混进换行，也要看得出到哪里为止
    let text: String = text
        .chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect();
    match text.is_empty() || text.contains(char::is_whitespace) {
        true => format!("\"{text}\""),
        false => text,
    }
}

impl<'a> Text<'a> {
    pub fn new(names: &'a Names, offset: Offset) -> Self {
        Self { names, offset }
    }

    fn at(&self, at: &str) -> String {
        read::local(at, self.offset).unwrap_or_else(|| at.into())
    }

    pub fn header(&self, range: &Range, records: &[Record]) -> String {
        let until = range.until.as_ref().map(|until| self.at(until));
        let now = read::offset_text(self.offset);
        let mut out = format!(
            "{} 到 {}，时间都按 UTC{now}，共 {} 条记录\n",
            self.at(&range.since),
            until.as_deref().unwrap_or("现在"),
            records.len(),
        );
        // IOSwitch 会改 Windows 的时区，用户记得的是当时钟上的时间
        let offsets = records.iter().map(|record| record.text("utc_offset"));
        let other: BTreeSet<_> = offsets
            .filter(|offset| !offset.is_empty() && *offset != now)
            .collect();
        if !other.is_empty() {
            let other: Vec<_> = other.into_iter().map(|it| format!("UTC{it}")).collect();
            out += &format!(
                "这段时间 Windows 的时区变过，还用过 {}，当时钟上的时间和这里不同\n",
                other.join("、")
            );
        }
        out
    }

    pub fn runs(&self, runs: &[Run<'_>], running: bool) -> String {
        let mut out = String::from("\nIOSwitch\n");
        if runs.is_empty() {
            out += "  这段时间没有打开或退出过\n";
        }
        for (index, run) in runs.iter().enumerate() {
            let version = run.started.and_then(|it| it.detail("version").as_str());
            let started = match run.started {
                Some(record) => format!("{} 打开", self.at(record.at())),
                None => "更早打开".into(),
            };
            let ended = match run.ended {
                Some(record) if record.text("event") == "app_stopped" => {
                    format!("{} 退出", self.at(record.at()))
                }
                Some(record) => format!("没有正常退出：{}", self.code(record)),
                None if running && index + 1 == runs.len() => "现在还开着".into(),
                None => "没有退出的记录".into(),
            };
            let version = version.map(|it| format!("，版本 {it}")).unwrap_or_default();
            out += &format!("  {started}，{ended}{version}，编号 {}\n", run.id);
        }
        if !running {
            out += "  现在没有开着，或者连不上\n";
        }
        out
    }

    fn code(&self, record: &Record) -> String {
        match record.get("error_code") {
            Json::Null => "unknown".into(),
            code => self.value(code),
        }
    }

    pub fn problems(&self, all: &[Problem<'_>], omitted: usize, records: &[Record]) -> String {
        if all.is_empty() {
            return "\n问题\n  没有\n".into();
        }
        let mut out = format!("\n问题 {} 个，最近的在前\n", all.len() + omitted);
        for (index, problem) in all.iter().enumerate() {
            out += &format!("\n{}. {}", index + 1, self.problem(problem, records));
        }
        if omitted > 0 {
            out += &format!("\n还有更早的 {omitted} 个没有列出，可以缩小范围或加大 --limit\n");
        }
        out
    }

    fn problem(&self, problem: &Problem<'_>, records: &[Record]) -> String {
        let head = problem.head;
        let code = match head.get("error_code") {
            Json::Null => String::new(),
            code => format!("（{}）", self.value(code)),
        };
        let mut out = format!(
            "{} {} {}{code}\n   {}\n",
            self.at(head.last()),
            head.text("level"),
            head.text("event"),
            head.text("message"),
        );
        let mut add = |name: &str, text: String| out += &format!("   {name}  {text}\n");
        if problem.count > 1 {
            let first = self.at(problem.first);
            add("次数", format!("{}，第一次在 {first}", problem.count));
        }
        // 受影响的名单在下面单独列
        let about = self.about(head, &["affected"]);
        if !about.is_empty() {
            add("内容", about);
        }
        let affected = problem.affected(records);
        if !affected.is_empty() {
            let one = |it: &super::story::Affected| {
                let state = match it.state {
                    "closed" => "已关闭",
                    "still_running" => "没关掉",
                    "not_opened" => "没打开",
                    "ended_with_ioswitch" => "随 IOSwitch 一起结束",
                    _ => "受影响，没有关",
                };
                format!("{} {state}", self.app(&it.app))
            };
            let all: Vec<_> = affected.iter().map(one).collect();
            add("影响", all.join("；"));
        }
        let told = |step: &&&Record| {
            let event = step.text("event");
            !same(step, head) && event != "app_closed" && event != "command"
        };
        let steps: Vec<_> = problem.steps.iter().filter(told).collect();
        for step in steps.iter().take(STEPS) {
            add("经过", self.line(step, false).trim_end().into());
        }
        if steps.len() > STEPS {
            add("经过", format!("还有 {} 步", steps.len() - STEPS));
        }
        match problem.end {
            End::Recovered(record) => {
                let down = read::between(head.at(), record.at()).map(took);
                let down = down.map(|it| format!("，隔了 {it}")).unwrap_or_default();
                let (at, event) = (self.at(record.at()), record.text("event"));
                add("恢复", format!("{at} {event}{down}"));
            }
            End::Unseen => add("恢复", "还没有恢复的记录".into()),
            End::None => {}
        }
        let id = ["operation_id", "incident_id", "event_id"]
            .iter()
            .map(|name| head.text(name))
            .find(|id| !id.is_empty());
        if let Some(id) = id {
            add("细看", format!("ioswitch log show {id}"));
        }
        out
    }

    pub fn safety(&self, safety: &Safety<'_>) -> String {
        let mut out = String::from("\n安全\n");
        for (title, all) in [
            ("确认泄露", &safety.confirmed),
            ("疑似泄露", &safety.suspected),
        ] {
            for record in all.iter().take(STEPS) {
                out += &format!("  {title}  {}", self.line(record, true));
            }
            if all.len() > STEPS {
                out += &format!("  {title}还有 {} 条\n", all.len() - STEPS);
            }
        }
        if safety.confirmed.is_empty() && safety.suspected.is_empty() {
            out += "  没有泄露的记录。一闪而过的连接和 UDP 看不到，不等于一定没有\n";
        }
        let total: u64 = safety.blocked.values().sum();
        if total > 0 {
            let each = safety.blocked.iter();
            let each: Vec<_> = each.map(|(why, count)| format!("{why} {count}")).collect();
            out += &format!("  防护拦下 {total} 次：{}\n", each.join("、"));
        }
        if let Some(record) = safety.protection {
            let at = self.at(record.at());
            out += &format!("  防护的状态，{at} 起：{}\n", self.about(record, &[]));
        }
        out
    }

    pub fn open(&self, apps: &[Json]) -> String {
        if apps.is_empty() {
            return String::new();
        }
        let all: Vec<_> = apps.iter().map(|app| self.app(app)).collect();
        format!("\n这段时间打开、现在还开着\n  {}\n", all.join("；"))
    }

    pub fn gaps(&self, gaps: &[&Record], broken: usize) -> String {
        let mut out = String::new();
        for record in gaps.iter().rev().take(STEPS) {
            out += &format!("  {}", self.line(record, false));
        }
        if broken > 0 {
            out += &format!("  {broken} 行读不出来\n");
        }
        match out.is_empty() {
            true => out,
            false => format!("\n日志不全的地方，这些时候没有记录不等于没有发生\n{out}"),
        }
    }

    pub fn story(
        &self,
        id: &str,
        link: &Link,
        records: &[Record],
        omitted: usize,
        hidden: usize,
    ) -> String {
        let kind = match link.kind {
            "run" => "IOSwitch 的一次运行",
            "operation" => "一次操作",
            "incident" => "一次故障",
            "application" => "一个应用从打开到关掉",
            "record" => "一条记录",
            _ => "提到它的记录",
        };
        let now = read::offset_text(self.offset);
        let mut out = format!("{id}：{kind}，时间按 UTC{now}\n");
        let triggers: BTreeSet<_> = records
            .iter()
            .filter(|record| record.text("operation_id") == id)
            .map(|record| record.text("trigger"))
            .collect();
        for trigger in triggers {
            let who = match trigger {
                "window" => "用户在界面上点的",
                "command_line" => "在终端里执行 ioswitch 或受管的命令引起的",
                "managed_app" => "从 IOSwitch 打开的应用引起的",
                "startup" => "IOSwitch 打开时自动做的",
                "schedule" => "到时间自动更新订阅",
                "quit" => "退出 IOSwitch",
                "background" => "IOSwitch 在后台发现后自己做的",
                _ => continue,
            };
            out += &format!("由谁引起：{who}\n");
        }
        for record in records {
            out += &self.line(record, link.kind != "operation");
        }
        if omitted > 0 {
            out += &format!("后面还有 {omitted} 条，可以加大 --limit\n");
        }
        if hidden > 0 {
            out += &format!("另有 {hidden} 条故障前后的细节，加 --all 列出\n");
        }
        out
    }

    /// 一行一条。`link` 带上能接着查的编号
    pub fn line(&self, record: &Record, link: bool) -> String {
        let mut out = format!(
            "{} {} {}",
            self.at(record.at()),
            record.text("level"),
            record.text("event")
        );
        if !record.get("error_code").is_null() {
            out += &format!("（{}）", self.value(record.get("error_code")));
        }
        let about = self.about(record, &[]);
        if !about.is_empty() {
            out += &format!(" {about}");
        }
        if link {
            for (name, title) in [("operation_id", "操作"), ("incident_id", "故障")] {
                if !record.text(name).is_empty() {
                    out += &format!(" {title}={}", record.text(name));
                }
            }
        }
        out + "\n"
    }

    /// 关于谁、结果怎样和附加信息，`without` 里的不列
    fn about(&self, record: &Record, without: &[&str]) -> String {
        let mut all = vec![];
        let mut add = |name: &str, value: String| all.push(format!("{name}={value}"));
        for name in ["profile_id", "application_id", "result", "security_status"] {
            if !record.text(name).is_empty() {
                add(name.trim_end_matches("_id"), self.value(record.get(name)));
            }
        }
        for (name, value) in record.details() {
            if !without.contains(&name.as_str()) {
                add(name, self.value(value));
            }
        }
        if let Some(ms) = record.get("duration_ms").as_u64() {
            // 关掉的应用说的是一共开了多久
            let name = match record.text("event") {
                "app_closed" => "open_for",
                _ => "duration",
            };
            add(name, took(Duration::from_millis(ms)).replace(' ', ""));
        }
        if record.times() > 1 {
            add("times", record.times().to_string());
        }
        if record.last() != record.at() {
            add("last", self.at(record.last()).replace(' ', "_"));
        }
        all.join(" ")
    }

    fn value(&self, value: &Json) -> String {
        match value {
            Json::Null => "unknown".into(),
            Json::String(text) => plain(&self.names.show(text)),
            Json::Array(items) => {
                let items: Vec<_> = items.iter().map(|item| self.value(item)).collect();
                format!("[{}]", items.join(","))
            }
            Json::Object(items) if items.contains_key("application_id") => {
                format!("({})", self.app(value))
            }
            Json::Object(items) => {
                let items = items.iter();
                let items: Vec<_> = items
                    .map(|(name, item)| format!("{name}:{}", self.value(item)))
                    .collect();
                format!("{{{}}}", items.join(","))
            }
            other => other.to_string(),
        }
    }

    /// 例如 `Claude 桌面应用 Claude·主账号(1a2b3c4d)`
    fn app(&self, app: &Json) -> String {
        let text = |name: &str| app[name].as_str().map(plain);
        let name = text("app").unwrap_or_default();
        let platform = text("platform").unwrap_or_default();
        let shown = match app["kind"].as_str() {
            Some("browser") => format!("{platform} 网页版（{name}）"),
            Some("desktop") => format!("{name} 桌面应用"),
            Some("terminal") => format!("{name} 终端"),
            _ => "应用".into(),
        };
        match app["account"].as_str() {
            Some(account) => format!("{shown} {}", self.names.show(account)),
            None => shown,
        }
    }
}
