//! `ioswitch log`：出了问题以后查发生过什么。主要给 Agent 用，用户问一句，它查了来回答。
//!
//! - 只读日志文件，IOSwitch 没开、崩溃了也能查。
//! - 日志里只有编号，这里按电脑上现在的档案、节点和账号换成名字，不写回去。

mod names;
mod query;
mod show;
mod story;

use std::{
    ffi::OsString,
    io::{self, Write as _},
    path::Path,
    process::ExitCode,
};

use ioswitch_log::read::{self, Found};
use serde_json::json;

use crate::client;
use names::Names;
use query::{Query, Range, What};
use show::Text;

pub const HELP: &str = "ioswitch log：查 IOSwitch 发生过什么

用法
  ioswitch log               出过哪些问题：原因、影响了谁、恢复没有。默认看最近 24 小时
  ioswitch log list          按时间列出发生过的事。默认看最近 24 小时
  ioswitch log show <编号>   一次操作、一次故障、一个应用或一次运行从头到尾的经过

范围，可以一起写
  --since <时间>      从什么时候起：30m、2h、3d、14:30、\"2027-01-02 14:30\"
  --until <时间>      到什么时候为止，写法一样
  --run <哪次>        IOSwitch 打开着的某一次：current、previous 或编号
  --profile <档案>    名字或编号，下面三项也是
  --account <账号>
  --node <节点>
  --proxy <代理>
  --app <应用>        claude、chatgpt、antigravity、edge、chrome、powershell、cmd，
                      或 desktop、browser、terminal，也可以是应用编号
  --category <分类>   network、runtime、security、crash、diagnostic
  --level <级别>      info、warn、error、critical，这一级和更重的
  --event <事件>      例如 app_closed，名字照日志里的写

输出
  --limit <条数>      最多列多少，默认 200，出过的问题默认 20
  --all               连故障前后的细节一起列
  --json              给程序读的格式

先看 ioswitch log，再用里面的编号执行 ioswitch log show。
只显示编号、没有名字的，是已经删掉的档案或账号，或者现在没用到的节点。";

pub fn run(args: &[OsString], logs: Option<&Path>) -> ExitCode {
    let query = match Query::parse(args) {
        Ok(query) => query,
        Err(message) => {
            eprintln!("ioswitch：{message}\n用法见 ioswitch log -h");
            return ExitCode::from(2);
        }
    };
    if query.what == What::Help {
        println!("{HELP}");
        return ExitCode::SUCCESS;
    }
    let answer = match logs {
        Some(logs) => answer(&query, logs, &|| client::open().is_ok()),
        None => Err("没有找到 IOSwitch 的日志".into()),
    };
    match answer {
        Ok(text) => {
            // 接在 `| head` 前面时，对方可能已经不读了
            let _ = io::stdout().write_all(text.as_bytes());
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("ioswitch：{message}");
            ExitCode::from(1)
        }
    }
}

fn unreadable(error: &io::Error) -> String {
    match error.kind() {
        io::ErrorKind::NotFound => "还没有日志：IOSwitch 没有打开过，或者日志已经删掉".into(),
        io::ErrorKind::PermissionDenied => {
            "当前的 Windows 账户不能读日志。在沙箱里运行的话，到沙箱外面再执行".into()
        }
        _ => format!("读不了日志：{error}"),
    }
}

/// `running` 说 IOSwitch 现在开没开着
fn answer(query: &Query, logs: &Path, running: &dyn Fn() -> bool) -> Result<String, String> {
    let names = Names::load(&logs.with_file_name("profiles.json"));
    let load = |since: Option<&str>, wanted: &dyn Fn(&str) -> bool| {
        read::read(logs, since, wanted).map_err(|error| unreadable(&error))
    };
    let text = Text::new(&names, read::offset());
    if let What::Show(id) = &query.what {
        return story(query, id, &text, &load);
    }
    let range = query.range(|| load(None, &|line| line.contains("\"app_started\"")))?;
    let tests = query.tests(&names)?;
    let details = query.details();
    let mut found = load(Some(&range.since), &|line| {
        details || !line.contains("\"category\":\"diagnostic\"")
    })?;
    found.records.retain(|record| range.contains(record));
    Ok(match query.what {
        What::List => list(query, &range, &tests, &found, &text),
        _ => overview(query, &range, &tests, &found, &text, running()),
    })
}

fn overview(
    query: &Query,
    range: &Range,
    tests: &[query::Test<'_>],
    found: &Found,
    text: &Text<'_>,
    running: bool,
) -> String {
    let all = &found.records;
    let mut problems = story::problems(all);
    // 一件事的几步里，各个条件都有一步符合就算
    problems.retain(|problem| {
        let steps = || problem.steps.iter().copied();
        tests.iter().all(|test| steps().any(test))
    });
    let limit = query.limit.unwrap_or(20);
    let omitted = problems.len().saturating_sub(limit);
    problems.truncate(limit);
    let runs = story::runs(all);
    let open = story::open(all);
    let gaps = story::gaps(all);
    let safety = story::safety(all);
    if query.json {
        let problems: Vec<_> = problems.iter().map(|it| it.json(all)).collect();
        return pretty(&json!({
            "since": range.since,
            "until": range.until,
            "ioswitch_running": running,
            "runs": runs.iter().map(story::Run::json).collect::<Vec<_>>(),
            "problems": problems,
            "problems_omitted": omitted,
            "security": safety.json(),
            // 已经退出的那次里的，都跟着退出了
            "apps_still_open": if running { open } else { vec![] },
            "log_gaps": gaps,
            "unreadable_lines": found.broken,
            "names": text.names.json(),
        }));
    }
    let mut out = text.header(range, all);
    out += &text.runs(&runs, running);
    out += &text.problems(&problems, omitted, all);
    out += &text.safety(&safety);
    if running {
        out += &text.open(&open);
    }
    out + &text.gaps(&gaps, found.broken)
}

fn list(
    query: &Query,
    range: &Range,
    tests: &[query::Test<'_>],
    found: &Found,
    text: &Text<'_>,
) -> String {
    let fits = found.records.iter();
    let fits: Vec<_> = fits
        .filter(|record| tests.iter().all(|test| test(record)))
        .collect();
    // 条数太多时留最近的
    let omitted = fits.len().saturating_sub(query.limit.unwrap_or(200));
    let shown = &fits[omitted..];
    if query.json {
        return pretty(&json!({
            "since": range.since,
            "until": range.until,
            "records": shown,
            "earlier_omitted": omitted,
            "unreadable_lines": found.broken,
            "names": text.names.json(),
        }));
    }
    let mut out = text.header(range, &found.records);
    if omitted > 0 {
        out += &format!("更早的 {omitted} 条没有列出，可以缩小范围或加大 --limit\n");
    }
    if shown.is_empty() {
        out += "没有符合的记录\n";
    }
    for record in shown {
        out += &text.line(record, true);
    }
    out + &text.gaps(&[], found.broken)
}

/// 读出这个时间以后、原文符合的
type Load<'a> = dyn Fn(Option<&str>, &dyn Fn(&str) -> bool) -> Result<Found, String> + 'a;

/// 和这个编号有关的全部记录
fn story(query: &Query, id: &str, text: &Text<'_>, load: &Load<'_>) -> Result<String, String> {
    let quoted = format!("\"{id}\"");
    let direct = load(None, &|line| line.contains(&quoted))?;
    let Some(link) = story::Link::of(id, &direct.records) else {
        return Err(format!(
            "日志里没有编号 {id}。编号从 ioswitch log 或 ioswitch log list 里照抄"
        ));
    };
    let mut found = load(None, &|line| link.ids().any(|id| line.contains(id)))?;
    found.records.retain(|record| link.has(record));
    // 故障前后的细节很多，平时只说有多少条
    let whole = found.records.len();
    if !query.details() {
        let detail = |record: &read::Record| record.text("category") == "diagnostic";
        found.records.retain(|record| !detail(record));
    }
    let hidden = whole - found.records.len();
    let limit = query.limit.unwrap_or(200);
    let omitted = found.records.len().saturating_sub(limit);
    found.records.truncate(limit);
    if query.json {
        return Ok(pretty(&json!({
            "id": id,
            "kind": link.kind,
            "records": found.records,
            "later_omitted": omitted,
            "details_hidden": hidden,
            "names": text.names.json(),
        })));
    }
    Ok(text.story(id, &link, &found.records, omitted, hidden))
}

fn pretty(value: &serde_json::Value) -> String {
    format!("{value:#}\n")
}

#[cfg(test)]
mod tests;
