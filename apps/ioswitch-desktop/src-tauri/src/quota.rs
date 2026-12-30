//! 账号的邮箱、套餐和额度。写在本机的一直看着，不用联网。联网查只在用户打开 IOSwitch 时查一次，
//! 或者点了刷新才查：额度看得不多，不用一直更新。
//!
//! GPT 看 Codex 写在对话记录里的，让官方的 `codex` 经档案线路查。Gemini 的没有写在本机，都让
//! Antigravity 自带的程序或者 `agy` 查。Claude 看桌面应用写在本机的百分比，不用装 Claude Code；
//! 装了又授权过的，让它补上邮箱、套餐和恢复时间。
//!
//! 不读登录凭据，只看登录文件在不在。

use std::{
    collections::HashMap,
    fs,
    io::{self, Read as _, Seek as _, SeekFrom},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, SystemTime},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::State;

use crate::{
    accounts::Platform,
    app::{Core, blocking, lock, now_ms},
    claude, codex,
    gemini::{self, Login},
    network::Answers,
};

/// 多久看一次本机的记录
const LOOK: Duration = Duration::from_secs(5);
/// 本机的记录这么久以内的算新，打开时不用再查。要知道是谁又查不到时，也隔这么久再查
const STALE: u64 = 10 * 60 * 1000;
/// 只读对话记录的结尾，额度每次回复后都会写
const TAIL: u64 = 512 * 1024;
/// 最近的几个对话。刚开始的还没有额度
const RECENT: usize = 5;
/// 上次的结果，和账号的数据放在一起，删账号时一起删掉
const FILE: &str = "quota.json";
pub(crate) const SIGN_IN: &str = "需要重新登录";

const NO_LOGIN: &str = "还没有登录";
const CLOSED: &str = "打开 Claude 桌面应用后才会更新额度";
const NO_PLAN: &str = "这个账号没有额度可查";
const OTHER: &str = "浏览器里登录的和 Claude 桌面应用不是同一个账号";
const NO_LIMITS: &str = "没有查到额度，请稍后再试";
const WEEK: u64 = 7 * 24 * 60;

/// 一段时间里的额度
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Window {
    pub minutes: u64,
    /// 已用的百分比
    pub used: u32,
    /// 什么时候恢复，毫秒
    pub reset: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Quota {
    #[serde(skip_deserializing)]
    pub signed_in: bool,
    pub email: Option<String>,
    /// 官方给的套餐代号，例如 `plus`、`g1-pro-tier`
    pub plan: Option<String>,
    pub windows: Vec<Window>,
    /// 什么时候的数，毫秒
    pub at: Option<u64>,
    #[serde(skip_deserializing)]
    pub checking: bool,
    /// Claude 账号的编号，换了账号就不能再用原来的数
    #[serde(default)]
    pub who: Option<String>,
    /// 授权 Claude Code 后能知道恢复时间：装了，还没登录
    #[serde(skip_deserializing)]
    pub linkable: bool,
    /// 正在等用户在网页上点同意
    #[serde(skip_deserializing)]
    pub linking: bool,
    /// 上次联网没查到的原因
    #[serde(skip_deserializing)]
    pub problem: Option<String>,
}

/// 查到的一份额度
#[derive(Clone, Debug, PartialEq, Eq)]
struct Found {
    plan: Option<String>,
    windows: Vec<Window>,
    at: u64,
}

#[derive(Default)]
pub(crate) struct Quotas {
    pub shown: HashMap<String, Quota>,
    /// 上次读的是哪个文件的哪个版本，没变就不重读
    seen: HashMap<String, (PathBuf, SystemTime)>,
    /// 上次联网查是什么时候。用户打开 IOSwitch 时清空，每个账号就再查一次
    asked: HashMap<String, u64>,
    /// 正在授权的，变成真就不等了
    linking: HashMap<String, Arc<AtomicBool>>,
    /// Gemini 账号显示的是在哪登录的
    logins: HashMap<String, Login>,
}

/// Codex 记的时间，固定是 `2026-12-26T18:56:31.573Z`
pub(crate) fn millis(text: &str) -> Option<u64> {
    let part = |from: usize, to: usize| text.get(from..to)?.parse::<u64>().ok();
    if text.len() < 20 || !text.ends_with('Z') {
        return None;
    }
    let (year, month, day) = (part(0, 4)?, part(5, 7)?, part(8, 10)?);
    let (hour, minute, second) = (part(11, 13)?, part(14, 16)?, part(17, 19)?);
    if !(1970..=9999).contains(&year) || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let fraction = text.get(20..text.len() - 1).unwrap_or("");
    let fraction: u64 = format!("{fraction:0<3}").get(..3)?.parse().ok()?;
    // 从 3 月算一年的开头，闰日就在最后
    let (y, m) = if month > 2 {
        (year, month - 3)
    } else {
        (year - 1, month + 9)
    };
    let days = y * 365 + y / 4 - y / 100 + y / 400 + (m * 153 + 2) / 5 + day - 1 - 719_468;
    Some((((days * 24 + hour) * 60 + minute) * 60 + second) * 1000 + fraction)
}

/// 本机记录和联网查到的字段名写法不同，意思一样
fn windows(limits: &Value) -> Vec<Window> {
    let number =
        |value: &Value, names: [&str; 2]| names.iter().find_map(|name| value[*name].as_f64());
    ["primary", "secondary"]
        .iter()
        .filter_map(|name| {
            let window = &limits[*name];
            Some(Window {
                minutes: number(window, ["window_minutes", "windowDurationMins"])? as u64,
                used: number(window, ["used_percent", "usedPercent"])?
                    .round()
                    .clamp(0.0, 100.0) as u32,
                reset: number(window, ["resets_at", "resetsAt"]).map(|at| at as u64 * 1000),
            })
        })
        .collect()
}

/// 额度是多长时间的，单位分钟，例如 `5h`、`5-hour`、`weekly`
fn length(name: &str) -> Option<u64> {
    let lower = name.to_lowercase();
    // 拆成纯数字和纯字母的段，免得把模型版本号里的数字当成时长（例如 `Gemini 3.1 Pro Weekly`）
    let mut tokens: Vec<&str> = vec![];
    let bytes = lower.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        let start = at;
        if bytes[at].is_ascii_digit() {
            while at < bytes.len() && bytes[at].is_ascii_digit() {
                at += 1;
            }
            tokens.push(&lower[start..at]);
        } else if bytes[at].is_ascii_alphabetic() {
            while at < bytes.len() && bytes[at].is_ascii_alphabetic() {
                at += 1;
            }
            tokens.push(&lower[start..at]);
        } else {
            at += 1;
        }
    }
    for (i, token) in tokens.iter().enumerate() {
        let (unit, need_count) = match *token {
            "h" | "hr" | "hrs" => (60, true),
            "hour" | "hours" | "hourly" => (60, false),
            "d" => (24 * 60, true),
            "day" | "days" | "daily" => (24 * 60, false),
            "w" | "wk" | "wks" => (WEEK, true),
            "week" | "weeks" | "weekly" => (WEEK, false),
            _ => continue,
        };
        let prev = i.checked_sub(1).and_then(|j| tokens.get(j).copied());
        let count: Option<u64> = match prev {
            Some("five") => Some(5),
            Some(num) if num.bytes().all(|b| b.is_ascii_digit()) => num.parse().ok(),
            _ => (!need_count).then_some(1),
        };
        if let Some(count) = count.filter(|&count| count > 0) {
            return Some(count * unit);
        }
    }
    None
}

/// Antigravity 查到的，只要 Gemini 自己的模型那几组。认不出是多长时间的不要
fn gemini_windows(summary: &Value) -> Vec<Window> {
    let groups = summary["response"]["groups"].as_array();
    let buckets = groups
        .into_iter()
        .flatten()
        .filter(|group| {
            let name = group["displayName"].as_str().unwrap_or_default();
            name.to_lowercase().contains("gemini")
        })
        .filter_map(|group| group["buckets"].as_array())
        .flatten();
    let mut windows: Vec<Window> = vec![];
    for bucket in buckets {
        let names = ["window", "displayName"].iter();
        let minutes = names
            .filter_map(|name| bucket[*name].as_str())
            .find_map(length);
        // 额度用完（0）时，proto3 JSON 可能省略 `remainingFraction`，只留 `resetTime`
        let reset = bucket["resetTime"].as_str().and_then(millis);
        let left = bucket["remainingFraction"]
            .as_f64()
            .or_else(|| (reset.is_some() && bucket["remainingAmount"].is_null()).then_some(0.0));
        let (Some(minutes), Some(left)) = (minutes, left) else {
            continue;
        };
        if bucket["disabled"] == true {
            continue;
        }
        let window = Window {
            minutes,
            used: ((1.0 - left) * 100.0).round().clamp(0.0, 100.0) as u32,
            reset,
        };
        // 一样长的几份，剩得最少的先用完
        match windows.iter_mut().find(|item| item.minutes == minutes) {
            Some(item) if item.used < window.used => *item = window,
            Some(item) if item.used == window.used && item.reset.is_none() => {
                item.reset = window.reset;
            }
            Some(_) => {}
            None => windows.push(window),
        }
    }
    windows.sort_by_key(|window| window.minutes);
    windows
}

/// Claude Code 查到的。单独给某个模型算的不要
fn claude_windows(limits: &Value) -> Vec<Window> {
    let all = [("five_hour", 300), ("seven_day", WEEK)];
    all.iter()
        .filter_map(|(name, minutes)| {
            let window = &limits[*name];
            // 写的是 `+00:00`，不是 `Z`
            let reset = window["resets_at"].as_str();
            let reset = reset.map(|at| at.replace("+00:00", "Z"));
            Some(Window {
                minutes: *minutes,
                used: window["utilization"].as_f64()?.round().clamp(0.0, 100.0) as u32,
                reset: reset.as_deref().and_then(millis),
            })
        })
        .collect()
}

/// Claude 桌面应用记下的，没有恢复时间。原来知道的还没到就接着用，用量变少了说明已经提前恢复
fn app_windows(usage: &claude::Usage, old: &[Window]) -> Vec<Window> {
    let all = [(usage.five_hour, 300), (usage.week, WEEK)];
    all.into_iter()
        .filter_map(|(used, minutes)| {
            let used = used?.round().clamp(0.0, 100.0) as u32;
            let known = old.iter().find(|item| item.minutes == minutes);
            let known = known.filter(|item| item.used <= used);
            let reset = known.and_then(|item| item.reset);
            Some(Window {
                minutes,
                used,
                reset: reset.filter(|reset| *reset > usage.at),
            })
        })
        .collect()
}

fn text(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|text| !text.is_empty())
        .map(Into::into)
}

/// 对话记录里的一行。别的模型单独的额度不算
fn recorded(line: &str) -> Option<Found> {
    if !line.contains("\"rate_limits\"") {
        return None;
    }
    let line: Value = serde_json::from_str(line).ok()?;
    let limits = &line["payload"]["rate_limits"];
    if line["payload"]["type"] != "token_count"
        || limits["limit_id"].as_str().is_some_and(|id| id != "codex")
    {
        return None;
    }
    let windows = windows(limits);
    (!windows.is_empty()).then_some(Found {
        plan: text(&limits["plan_type"]),
        windows,
        at: millis(line["timestamp"].as_str()?)?,
    })
}

fn last_recorded(file: &Path) -> io::Result<Option<Found>> {
    let mut file = fs::File::open(file)?;
    let size = file.metadata()?.len();
    file.seek(SeekFrom::Start(size.saturating_sub(TAIL)))?;
    let mut tail = vec![];
    file.take(TAIL).read_to_end(&mut tail)?;
    Ok(String::from_utf8_lossy(&tail)
        .lines()
        .rev()
        .find_map(recorded))
}

/// 对话记录，按年月日分了三层
pub(crate) fn sessions(home: &Path) -> Vec<(PathBuf, fs::Metadata)> {
    let mut found = vec![];
    let mut rest = vec![home.join("sessions"), home.join("archived_sessions")];
    while let Some(dir) = rest.pop() {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let Ok(info) = entry.metadata() else {
                continue;
            };
            if info.is_dir() {
                rest.push(entry.path());
            } else if entry.file_name().to_string_lossy().starts_with("rollout-") {
                found.push((entry.path(), info));
            }
        }
    }
    found
}

/// 为什么联网查
#[derive(Clone, Copy, PartialEq)]
enum Why {
    /// 用户打开了 IOSwitch，每个账号查一次
    Opened,
    /// 要知道桌面应用里登录的是谁
    Who,
    /// 用户点了刷新
    Asked,
}

impl Quota {
    /// 同一个账号的，只用更新的那份
    fn take(&mut self, found: Found) -> bool {
        if self.at.is_some_and(|at| at >= found.at) {
            return false;
        }
        self.plan = found.plan.or(self.plan.take());
        self.windows = found.windows;
        self.at = Some(found.at);
        self.problem = None;
        true
    }

    fn load(dir: &Path) -> Self {
        fs::read_to_string(dir.join(FILE))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    /// 存不下来只是下次打开时要重新查
    fn save(&self, dir: &Path) {
        if let Ok(text) = serde_json::to_string(self) {
            let _ = fs::write(dir.join(FILE), text);
        }
    }
}

impl Core {
    pub(crate) fn gpt_accounts(&self) -> (PathBuf, Vec<String>) {
        let inner = lock(&self.inner);
        let accounts = inner.saved.profiles.iter().flat_map(|item| &item.accounts);
        let ids = accounts.filter(|account| account.kind == Platform::Gpt);
        let ids = ids.map(|account| account.id.clone()).collect();
        (self.browsers_root(&inner.saved), ids)
    }

    fn every_account(&self) -> (PathBuf, Vec<(String, Platform)>) {
        let inner = lock(&self.inner);
        let accounts = inner.saved.profiles.iter().flat_map(|item| &item.accounts);
        let all = accounts.map(|account| (account.id.clone(), account.kind));
        (self.browsers_root(&inner.saved), all.collect())
    }

    /// 能看到用量的账号
    pub(crate) fn counted_accounts(&self) -> (PathBuf, Vec<(String, Platform)>) {
        let (root, mut all) = self.every_account();
        all.retain(|(_, kind)| *kind != Platform::Claude);
        (root, all)
    }

    /// 退出登录以后，可能换另一个账号登录
    fn forget_quota(&self, id: &str, dir: &Path) {
        let mut quotas = lock(&self.quotas);
        quotas.shown.insert(id.into(), Quota::default());
        quotas.asked.remove(id);
        quotas.seen.remove(id);
        let _ = fs::remove_file(dir.join(FILE));
    }

    fn look_gemini(&self, id: String, dir: &Path) {
        let Some(login) = gemini::login(dir) else {
            return self.forget_quota(&id, dir);
        };
        let old = lock(&self.quotas).logins.insert(id.clone(), login);
        // 两边可能不是同一个 Google 账号
        if old.is_some_and(|old| old != login) {
            self.forget_quota(&id, dir);
        }
        let mut quotas = lock(&self.quotas);
        let quota = quotas.shown.entry(id).or_default();
        if !quota.signed_in {
            *quota = Quota::load(dir);
            quota.signed_in = true;
        }
    }

    fn look_claude(&self, id: String, dir: &Path) {
        let (cli, app) = (claude::cli_login(dir), claude::app_login(dir));
        // 两边都登录了算桌面应用的，终端里是另一个账号时不看
        let who = app.as_ref().map(|app| &app.id);
        let Some(who) = who.or(cli.as_ref().map(|cli| &cli.id)).cloned() else {
            return self.forget_quota(&id, dir);
        };
        let changed =
            |file: &Path| Some((file.to_path_buf(), file.metadata().ok()?.modified().ok()?));
        let file = claude::usage_file(dir);
        let installed = self.manager.has_claude_code();
        let mut quotas = lock(&self.quotas);
        let linking = quotas.linking.contains_key(&id);
        let quota = quotas.shown.entry(id.clone()).or_default();
        if !quota.signed_in {
            *quota = Quota::load(dir);
            quota.signed_in = true;
        }
        if quota.who.as_ref() != Some(&who) {
            *quota = Quota {
                signed_in: true,
                who: Some(who.clone()),
                ..Quota::default()
            };
            quotas.asked.remove(&id);
            quotas.seen.remove(&id);
            let _ = fs::remove_file(dir.join(FILE));
        }
        let seen = quotas.seen.get(&id).cloned();
        let Some(quota) = quotas.shown.get_mut(&id) else {
            return;
        };
        quota.linkable = app.is_some() && cli.is_none() && installed;
        quota.linking = linking;
        quota.email = cli.filter(|cli| cli.id == who).map(|cli| cli.email);
        let newest = changed(&file).filter(|now| Some(now) != seen.as_ref());
        let (Some(app), Some(newest)) = (app, newest) else {
            return;
        };
        let usage = claude::app_usage(dir, &app);
        if let Some(usage) = usage.filter(|usage| quota.at.is_none_or(|at| at < usage.at)) {
            quota.windows = app_windows(&usage, &quota.windows);
            quota.at = Some(usage.at);
            quota.problem = None;
            quota.save(dir);
        }
        quotas.seen.insert(id, newest);
    }

    /// 看一遍本机的记录
    pub fn look_quotas(&self) {
        let (root, all) = self.every_account();
        lock(&self.quotas)
            .shown
            .retain(|id, _| all.iter().any(|(own, _)| own == id));
        for (id, kind) in all {
            let dir = root.join(&id);
            if kind == Platform::Gemini {
                self.look_gemini(id, &dir);
                continue;
            }
            if kind == Platform::Claude {
                self.look_claude(id, &dir);
                continue;
            }
            let home = codex::home(&root, &id);
            if !home.join("auth.json").is_file() {
                self.forget_quota(&id, &dir);
                continue;
            }
            let mut files = sessions(&home);
            files.retain(|(path, _)| path.extension().is_some_and(|ext| ext == "jsonl"));
            files.sort_by_key(|(_, info)| std::cmp::Reverse(info.modified().ok()));
            let newest = files
                .first()
                .and_then(|(path, info)| Some((path.clone(), info.modified().ok()?)));
            let known = {
                let quotas = lock(&self.quotas);
                let known = quotas.shown.get(&id).filter(|quota| quota.signed_in);
                known.is_some() && quotas.seen.get(&id) == newest.as_ref()
            };
            if known {
                continue;
            }
            let found = files
                .iter()
                .take(RECENT)
                .filter_map(|(path, _)| last_recorded(path).ok().flatten())
                .max_by_key(|found| found.at);
            let saved = Quota::load(&dir);
            let mut quotas = lock(&self.quotas);
            let quota = quotas.shown.entry(id.clone()).or_default();
            if !quota.signed_in {
                *quota = saved;
                quota.signed_in = true;
            }
            if found.is_some_and(|found| quota.take(found)) {
                quota.save(&dir);
            }
            if let Some(newest) = newest {
                quotas.seen.insert(id, newest);
            }
        }
    }

    /// 用户打开了 IOSwitch
    pub fn opened(&self) {
        lock(&self.quotas).asked.clear();
    }

    /// 界面显示账号时一直调用。用户打开 IOSwitch 后，每个账号只查一次
    pub fn check_quotas(&self) {
        let current = {
            let inner = lock(&self.inner);
            let current = inner.saved.current.as_deref().unwrap_or_default();
            let accounts = inner.saved.find(current).map(|item| item.accounts.clone());
            accounts.unwrap_or_default()
        };
        for account in current {
            let _ = self.ask_quota(&account.id, Why::Opened);
        }
    }

    /// 联网查一个账号。`force` 是用户点的，不然只是要知道登录的是谁
    pub fn check_quota(&self, id: &str, force: bool) -> Result<(), String> {
        self.ask_quota(id, if force { Why::Asked } else { Why::Who })
    }

    fn ask_quota(&self, id: &str, why: Why) -> Result<(), String> {
        let force = why == Why::Asked;
        let Some(run) = self.manager.run() else {
            return Err("请先激活档案".into());
        };
        let (kind, own) = {
            let inner = lock(&self.inner);
            let mut accounts = inner.saved.find(&run.profile)?.accounts.iter();
            let account = accounts.find(|account| account.id == id);
            let kind = account.ok_or("这个账号已经不存在")?.kind;
            (kind, self.browsers_root(&inner.saved).join(id))
        };
        let login = (kind == Platform::Gemini)
            .then(|| gemini::login(&own).ok_or(NO_LOGIN))
            .transpose()?;
        let mut app = None;
        if kind == Platform::Claude {
            self.look_claude(id.into(), &own);
            app = claude::app_login(&own);
            let same = |cli: claude::Who| app.as_ref().is_none_or(|app| app.id == cli.id);
            let linked = claude::cli_login(&own).is_some_and(same);
            if app.is_some() && !(linked && self.manager.has_claude_code()) {
                // 百分比由桌面应用自己更新
                return if force && !self.manager.has_desktop(id) {
                    Err(CLOSED.into())
                } else {
                    Ok(())
                };
            }
        }
        {
            let now = now_ms();
            let mut quotas = lock(&self.quotas);
            let asked = quotas.asked.get(id).copied();
            let Some(quota) = quotas.shown.get_mut(id).filter(|quota| quota.signed_in) else {
                return Err(NO_LOGIN.into());
            };
            let fresh = |at: Option<u64>| at.is_some_and(|at| now.saturating_sub(at) < STALE);
            // 桌面应用记的没有恢复时间
            let full =
                kind != Platform::Claude || quota.windows.iter().all(|item| item.reset.is_some());
            let known = fresh(quota.at) && quota.email.is_some() && full;
            let due = match why {
                Why::Opened => asked.is_none(),
                Why::Who => !fresh(asked) && quota.email.is_none(),
                Why::Asked => true,
            };
            if quota.checking || !due {
                return Ok(());
            }
            let skip = why == Why::Opened && known;
            quota.checking = !skip;
            quotas.asked.insert(id.into(), now);
            if skip {
                return Ok(());
            }
        }
        // 查的时候不能换存放位置
        let _data = self.use_web_data();
        let root = self.browsers_root(&lock(&self.inner).saved);
        let answer = match login {
            Some(login) => self
                .manager
                .ask_gemini(&root.join(id), login)
                .map(Answers::Gemini),
            None if kind == Platform::Claude => self
                .manager
                .ask_claude(&claude::home(&root, id))
                .map(Answers::Claude),
            None => self
                .manager
                .ask_codex(&codex::home(&root, id))
                .map(Answers::Codex),
        };
        let mut quotas = lock(&self.quotas);
        let Some(quota) = quotas.shown.get_mut(id) else {
            return Ok(());
        };
        quota.checking = false;
        let done = answer
            .map_err(|error| error.to_string())
            .and_then(|answer| {
                let answer = match answer {
                    Answers::Codex(answer) => answer,
                    Answers::Gemini(answer) => {
                        quota.email = Some(answer.email);
                        quota.plan = answer.plan;
                        let windows = gemini_windows(&answer.limits.unwrap_or_default());
                        if windows.is_empty() {
                            return Err(NO_LIMITS.into());
                        }
                        quota.windows = windows;
                        quota.at = Some(now_ms());
                        return Ok(());
                    }
                    Answers::Claude(answer) => {
                        let email = text(&answer.account["email"]);
                        // 查的时候换了账号，下次再查
                        if email.is_some() && email != quota.email {
                            return Ok(());
                        }
                        let usage = answer.usage.map_err(|_| NO_LIMITS)?;
                        if usage["rate_limits_available"] == false {
                            let signed_in = email.is_some();
                            return Err(if signed_in { NO_PLAN } else { SIGN_IN }.into());
                        }
                        quota.plan = text(&usage["subscription_type"]).or(quota.plan.take());
                        let windows = claude_windows(&usage["rate_limits"]);
                        if windows.is_empty() {
                            return Err(NO_LIMITS.into());
                        }
                        quota.windows = windows;
                        quota.at = Some(now_ms());
                        return Ok(());
                    }
                };
                let account = &answer.account["account"];
                if account.is_null() {
                    return Err(SIGN_IN.to_string());
                }
                quota.email = text(&account["email"]);
                quota.plan = text(&account["planType"]).or(quota.plan.take());
                let limits = answer.limits.map_err(|_| NO_LIMITS)?;
                quota.take(Found {
                    plan: text(&limits["rateLimits"]["planType"]),
                    windows: windows(&limits["rateLimits"]),
                    at: now_ms(),
                });
                Ok(())
            });
        // Claude Code 的登录失效了，桌面应用的数还是好的
        quota.problem = done.as_ref().err().filter(|_| app.is_none()).cloned();
        quota.save(&root.join(id));
        done
    }

    /// 让用户授权账号自己的 Claude Code，之后才查得到邮箱、套餐和恢复时间。正在等的时候再调用就不等了。
    /// 返回是不是授权好了
    pub fn link_claude(self: &Arc<Self>, id: &str) -> Result<bool, String> {
        let stop = Arc::new(AtomicBool::new(false));
        {
            let mut quotas = lock(&self.quotas);
            if let Some(waiting) = quotas.linking.remove(id) {
                waiting.store(true, Ordering::Relaxed);
                return Ok(false);
            }
            quotas.linking.insert(id.into(), stop.clone());
        }
        let own = self.browsers_root(&lock(&self.inner).saved).join(id);
        self.look_claude(id.into(), &own);
        // 网页打不开就不用等了
        let unopened = Arc::new(Mutex::new(None));
        let link = {
            let (core, id) = (Arc::downgrade(self), id.to_owned());
            let (unopened, stop) = (unopened.clone(), stop.clone());
            move |url: &str| {
                let Some(core) = core.upgrade() else {
                    return;
                };
                let (id, url) = (id.clone(), url.to_owned());
                let (unopened, stop) = (unopened.clone(), stop.clone());
                // 打开浏览器要核对几秒，不能挡着后面的
                thread::spawn(move || {
                    if let Err(message) = core.open_account(&id, Some(&url)) {
                        *lock(&unopened) = Some(message);
                        stop.store(true, Ordering::Relaxed);
                    }
                });
            }
        };
        let done = {
            let ready = {
                let _data = self.use_web_data();
                let home = own.join(claude::FOLDER);
                claude::prepare(&home).map(|()| home)
            };
            let ready = ready.map_err(|_| "账号的数据目录不能用，请重试".to_string());
            ready.and_then(|home| {
                let done = self.manager.sign_in_claude(&home, Arc::new(link), &stop);
                done.map_err(|error| error.to_string())
            })
        };
        let unopened = lock(&unopened).take();
        // 取消的已经去掉了，这时可能又点了一次，那个不能动
        if stop.load(Ordering::Relaxed) && unopened.is_none() {
            return Ok(false);
        }
        lock(&self.quotas).linking.remove(id);
        self.look_claude(id.into(), &own);
        if let Some(message) = unopened {
            return Err(message);
        }
        done?;
        let cli = claude::cli_login(&own).ok_or("没有授权成功，请重试")?;
        if claude::app_login(&own).is_some_and(|app| app.id != cli.id) {
            return Err(OTHER.into());
        }
        self.check_quota(id, true).map(|()| true)
    }

    /// 不等授权了。`id` 为空时全部不等，换数据的位置前用
    pub(crate) fn stop_linking(&self, id: Option<&str>) {
        lock(&self.quotas).linking.retain(|own, stop| {
            let keep = id.is_some_and(|id| id != own);
            if !keep {
                stop.store(true, Ordering::Relaxed);
            }
            keep
        });
    }

    pub fn watch_quotas(self: &Arc<Self>) {
        let core = Arc::downgrade(self);
        thread::spawn(move || {
            while let Some(core) = core.upgrade() {
                core.look_quotas();
                drop(core);
                thread::sleep(LOOK);
            }
        });
    }
}

#[tauri::command]
pub async fn check_quotas(core: State<'_, Arc<Core>>) -> Result<(), String> {
    blocking(core, |core| {
        core.check_quotas();
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn refresh_quota(core: State<'_, Arc<Core>>, id: String) -> Result<(), String> {
    blocking(core, move |core| core.check_quota(&id, true)).await
}

#[tauri::command]
pub async fn link_claude(core: State<'_, Arc<Core>>, id: String) -> Result<bool, String> {
    blocking(core, move |core| core.link_claude(&id)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_read_as_utc() {
        assert_eq!(millis("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(millis("2026-12-26T18:56:31.573Z"), Some(1_798_311_391_573));
        assert_eq!(millis("2028-02-29T00:00:00.5Z"), Some(1_835_395_200_500));
        for bad in [
            "",
            "2026-12-26",
            "2026-12-26T18:56:31+08:00",
            "2026-13-26T18:56:31Z",
        ] {
            assert_eq!(millis(bad), None, "{bad}");
        }
    }

    #[test]
    fn only_the_gemini_group_is_shown() {
        for (name, minutes) in [
            ("5h", Some(300)),
            ("5-hour limit", Some(300)),
            ("FIVE_HOUR", Some(300)),
            ("Gemini 3.1 Pro Weekly", Some(WEEK)),
            ("Gemini 3.1 Pro 5-hour", Some(300)),
            ("weekly", Some(WEEK)),
            ("7d", Some(WEEK)),
            ("daily", Some(1440)),
            ("Monthly", None),
            ("gemini-3", None),
            ("Gemini 3.1 Pro D", None),
            ("", None),
        ] {
            assert_eq!(length(name), minutes, "{name}");
        }
        let summary = serde_json::json!({ "response": { "groups": [
            { "displayName": "Claude and GPT", "buckets": [{ "window": "5h", "remainingFraction": 0.1 }] },
            { "displayName": "Gemini Flash", "buckets": [
                { "window": "weekly", "remainingFraction": 0.8, "resetTime": "2027-01-01T00:00:00Z" },
                { "window": "5h", "remainingFraction": 1 },
                { "window": "daily", "remainingFraction": 0.5, "disabled": true },
                { "window": "someday", "remainingFraction": 0.5 },
                { "window": "2d" },
                { "window": "3d", "remainingAmount": 500, "resetTime": "2027-01-01T00:00:00Z" },
            ] },
            { "displayName": "Gemini Pro", "buckets": [
                { "window": "weekly", "remainingFraction": 0.4, "resetTime": "2027-01-01T00:00:00Z" },
                { "window": "5h", "resetTime": "2027-01-01T00:00:00Z" },
            ] },
        ] } });
        let reset = millis("2027-01-01T00:00:00Z");
        let windows: Vec<_> = gemini_windows(&summary)
            .iter()
            .map(|item| (item.minutes, item.used, item.reset))
            .collect();
        assert_eq!(windows, [(300, 100, reset), (WEEK, 60, reset)]);
        assert!(gemini_windows(&Value::Null).is_empty());
    }

    #[test]
    fn known_resets_are_kept_until_they_pass() {
        let window = |minutes, used, reset| Window {
            minutes,
            used,
            reset,
        };
        let usage = |five_hour, week| claude::Usage {
            at: 1000,
            five_hour: Some(five_hour),
            week: Some(week),
        };
        let old = [window(300, 30, Some(900)), window(WEEK, 80, Some(5000))];
        assert_eq!(
            app_windows(&usage(30.4, 81.0), &old),
            [window(300, 30, None), window(WEEK, 81, Some(5000))]
        );
        assert_eq!(
            app_windows(&usage(0.0, 2.0), &old),
            [window(300, 0, None), window(WEEK, 2, None)]
        );
    }

    #[test]
    fn claude_limits_are_read() {
        let limits = serde_json::json!({
            "five_hour": { "utilization": 12.6, "resets_at": "2027-01-01T00:00:00.123456+00:00" },
            "seven_day": { "utilization": 101, "resets_at": null },
            "seven_day_opus": { "utilization": 50, "resets_at": null },
        });
        let windows: Vec<_> = claude_windows(&limits)
            .iter()
            .map(|item| (item.minutes, item.used, item.reset))
            .collect();
        let reset = millis("2027-01-01T00:00:00.123Z");
        assert_eq!(windows, [(300, 13, reset), (WEEK, 100, None)]);
        let missing = serde_json::json!({ "five_hour": null });
        assert!(claude_windows(&missing).is_empty());
    }

    #[test]
    fn the_latest_quota_in_a_chat_counts() {
        let line = |at: &str, id: &str, used: f64| {
            format!(
                r#"{{"timestamp":"{at}","type":"event_msg","payload":{{"type":"token_count","info":null,"rate_limits":{{"limit_id":{id},"primary":{{"used_percent":{used},"window_minutes":300,"resets_at":1798318148}},"secondary":null,"plan_type":"plus"}}}}}}"#
            )
        };
        let dir = std::env::temp_dir().join(format!("ioswitch-quota-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("rollout-a.jsonl");
        let lines = [
            line("2026-12-26T18:56:31.573Z", "\"codex\"", 1.0),
            line("2026-12-26T18:57:31.573Z", "\"codex\"", 12.6),
            line("2026-12-26T18:58:31.573Z", "\"codex_other\"", 99.0),
            r#"{"timestamp":"2026-12-26T18:59:31.573Z","type":"response_item","payload":{"type":"message","text":"\"rate_limits\""}}"#.into(),
        ];
        // 开头很长的一行只读到后半截
        fs::write(
            &file,
            format!("{}\n{}\n", "x".repeat(TAIL as usize), lines.join("\n")),
        )
        .unwrap();
        let found = last_recorded(&file).unwrap().unwrap();
        assert_eq!(found.plan.as_deref(), Some("plus"));
        assert_eq!(
            found.windows,
            [Window {
                minutes: 300,
                used: 13,
                reset: Some(1_798_318_148_000)
            }]
        );
        let mut quota = Quota::default();
        assert!(quota.take(found.clone()));
        assert!(!quota.take(Found {
            at: found.at - 1,
            ..found
        }));
        fs::remove_dir_all(dir).unwrap();
    }
}
