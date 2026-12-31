//! 账号的邮箱、套餐和额度。写在本机的一直看着，不用联网。联网查全部采用延迟懒惰查询，
//! 只有用户主动点刷新时才发起（同时开两个桌面应用但还不知道邮箱时例外，仅用于防同账号双开）。
//!
//! GPT 看 Codex 写在对话记录里的，联网查让官方 `codex` 经档案线路查。Gemini 的没有写在本机，
//! 联网查让 Antigravity 自带的程序或 `agy` 查。Claude 平时看桌面应用写在本机的百分比，
//! 点刷新时只在内存里只读桌面端或同账号 CLI 的本地凭据，经档案线路直查官方接口拿完整额度、
//! 恢复时间、邮箱和套餐；不落盘、不写日志，也不主动刷 refresh token。

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::{self, Read as _, Seek as _, SeekFrom},
    path::{Path, PathBuf},
    sync::{Arc, MutexGuard},
    thread,
    time::{Duration, SystemTime},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::State;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::{
    accounts::Platform,
    app::{Core, blocking, lock, now_ms},
    claude, codex,
    gemini::{self, Login},
    network::{Answers, DirectError},
};

/// 多久看一次本机的记录
const LOOK: Duration = Duration::from_secs(5);
/// 防同账号双开要知道是谁又查不到时，隔这么久再试
const STALE: u64 = 10 * 60 * 1000;
/// 只读对话记录的结尾，额度每次回复后都会写
const TAIL: u64 = 512 * 1024;
/// 最近的几个对话。刚开始的还没有额度
const RECENT: usize = 5;
/// 上次的结果，和账号的数据放在一起，删账号时一起删掉
const FILE: &str = "quota.json";
pub(crate) const SIGN_IN: &str = "需要重新登录";

const NO_LOGIN: &str = "还没有登录";
const NO_PLAN: &str = "这个账号没有额度可查";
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResetSource {
    Local(u64),
    Online(u64),
}

/// GPT 的周恢复时间同时有本机和联网两份。卡片用联网的，本机的留给用户对照。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WeekCheck {
    pub online_at: u64,
    pub local_reset: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Quota {
    #[serde(skip_deserializing)]
    pub signed_in: bool,
    pub email: Option<String>,
    /// 官方给的套餐代号，例如 `plus`、`g1-pro-tier`
    pub plan: Option<String>,
    pub windows: Vec<Window>,
    /// Claude 本机更新百分比时会沿用联网查到的恢复时间，两个时间可能不同
    pub reset_source: Option<ResetSource>,
    pub week_check: Option<WeekCheck>,
    /// 什么时候的数，毫秒
    pub at: Option<u64>,
    #[serde(skip_deserializing)]
    pub checking: bool,
    /// Claude 账号的编号，换了账号就不能再用原来的数
    #[serde(default)]
    pub who: Option<String>,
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
    /// 防同账号双开查不到邮箱时，上次查是什么时候，避免频繁重试
    asked: HashMap<String, u64>,
    /// Gemini 账号显示的是在哪登录的
    logins: HashMap<String, Login>,
}

/// 对话和额度里的时间既有 Z 也有显式时差，统一存成 Unix 毫秒
pub(crate) fn millis(text: &str) -> Option<u64> {
    let at = OffsetDateTime::parse(text, &Rfc3339).ok()?;
    u64::try_from(at.unix_timestamp_nanos().div_euclid(1_000_000)).ok()
}

/// 联网查时优先取 Codex 自己的额度，旧版只有 rateLimits
fn codex_limits(answer: &Value) -> Option<&Value> {
    let limits = &answer["rateLimitsByLimitId"]["codex"];
    let limits = if limits.is_null() {
        &answer["rateLimits"]
    } else {
        limits
    };
    limits["limitId"]
        .as_str()
        .is_none_or(|id| id == "codex")
        .then_some(limits)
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
    let mut remaining = BTreeMap::new();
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
        // 先按原始剩余量选同一组的百分比和恢复时间，取整后可能分不出哪组更少。
        let current = remaining.entry(minutes).or_insert((left, reset));
        if left < current.0 || (left == current.0 && current.1.is_none()) {
            *current = (left, reset);
        }
    }
    remaining
        .into_iter()
        .map(|(minutes, (left, reset))| Window {
            minutes,
            used: ((1.0 - left) * 100.0).round().clamp(0.0, 100.0) as u32,
            reset,
        })
        .collect()
}

/// Claude Code 查到的。单独给某个模型算的不要
fn claude_windows(limits: &Value) -> Vec<Window> {
    let all = [("five_hour", 300), ("seven_day", WEEK)];
    all.iter()
        .filter_map(|(name, minutes)| {
            let window = &limits[*name];
            Some(Window {
                minutes: *minutes,
                used: window["utilization"].as_f64()?.round().clamp(0.0, 100.0) as u32,
                reset: window["resets_at"].as_str().and_then(millis),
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
    /// 要知道桌面应用里登录的是谁（仅同时打开多个桌面应用防串号时触发）
    Who,
    /// 用户主动点了刷新
    Asked,
}

fn week_reset(windows: &[Window]) -> Option<u64> {
    windows.iter().find(|w| w.minutes == WEEK)?.reset
}

impl Quota {
    fn online(&mut self, windows: Vec<Window>, at: u64) -> Result<(), String> {
        if windows.is_empty() {
            return Err(NO_LIMITS.into());
        }
        let local = match &self.week_check {
            Some(check) => check.local_reset,
            None if matches!(self.reset_source, Some(ResetSource::Local(_))) => {
                week_reset(&self.windows)
            }
            None => None,
        };
        self.week_check = local
            .filter(|reset| *reset > at && week_reset(&windows).is_some_and(|end| end > at))
            .map(|reset| WeekCheck {
                online_at: at,
                local_reset: Some(reset),
            });
        self.windows = windows;
        self.at = Some(at);
        self.reset_source = Some(ResetSource::Online(at));
        Ok(())
    }

    /// 本机记录不能盖过刚查到的结果
    fn take_local(&mut self, mut found: Found) -> bool {
        if self.at.is_some_and(|at| at >= found.at) {
            return false;
        }
        // token_count 的时间是写入时间，里面的额度可能沿用之前的快照。
        // 百分比和 5 小时额度继续更新，当前周的恢复时间优先用联网查到的。
        let same_plan = self
            .plan
            .as_ref()
            .zip(found.plan.as_ref())
            .is_none_or(|(a, b)| a == b);
        let checked = match self.reset_source {
            Some(ResetSource::Online(at)) => Some(at),
            _ => self.week_check.as_ref().map(|check| check.online_at),
        };
        let prior = self.week_check.take();
        if same_plan
            && let Some(online_at) = checked
            && let Some(saved) = self.windows.iter().find(|w| w.minutes == WEEK)
            && saved.reset.is_some_and(|end| end > found.at)
        {
            let local_reset =
                if let Some(week) = found.windows.iter_mut().find(|w| w.minutes == WEEK) {
                    std::mem::replace(&mut week.reset, saved.reset)
                } else {
                    found.windows.push(saved.clone());
                    prior.and_then(|check| check.local_reset)
                };
            self.week_check = Some(WeekCheck {
                online_at,
                local_reset,
            });
        }
        self.plan = found.plan.or(self.plan.take());
        self.windows = found.windows;
        self.at = Some(found.at);
        self.reset_source = Some(ResetSource::Local(found.at));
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

impl Quotas {
    pub(crate) fn retain_accounts(&mut self, ids: &HashSet<&String>) {
        self.shown.retain(|id, _| ids.contains(id));
        self.seen.retain(|id, _| ids.contains(id));
        self.asked.retain(|id, _| ids.contains(id));
        self.logins.retain(|id, _| ids.contains(id));
    }
}

impl Core {
    // 扫描文件期间账号可能已被删除，写回前和快照一样先锁账号名单再锁额度。
    fn quotas_for(&self, id: &str) -> Option<MutexGuard<'_, Quotas>> {
        let inner = lock(&self.inner);
        inner
            .saved
            .profiles
            .iter()
            .flat_map(|p| &p.accounts)
            .find(|a| a.id == id)?;
        Some(lock(&self.quotas))
    }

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
        self.every_account()
    }

    /// 退出登录以后，可能换另一个账号登录
    fn forget_quota(&self, id: &str, dir: &Path) {
        let Some(mut quotas) = self.quotas_for(id) else {
            return;
        };
        quotas.shown.insert(id.into(), Quota::default());
        quotas.asked.remove(id);
        quotas.seen.remove(id);
        let _ = fs::remove_file(dir.join(FILE));
    }

    fn look_gemini(&self, id: String, dir: &Path) {
        let Some(login) = gemini::login(dir) else {
            return self.forget_quota(&id, dir);
        };
        let Some(mut quotas) = self.quotas_for(&id) else {
            return;
        };
        let old = quotas.logins.insert(id.clone(), login);
        // 两边可能不是同一个 Google 账号
        if old.is_some_and(|old| old != login) {
            quotas.shown.remove(&id);
            quotas.asked.remove(&id);
            quotas.seen.remove(&id);
            let _ = fs::remove_file(dir.join(FILE));
        }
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
        let Some(mut quotas) = self.quotas_for(&id) else {
            return;
        };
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
        if let Some(email) = cli.filter(|cli| cli.id == who).map(|cli| cli.email) {
            quota.email = Some(email);
        }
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
            let Some(mut quotas) = self.quotas_for(&id) else {
                continue;
            };
            let quota = quotas.shown.entry(id.clone()).or_default();
            if !quota.signed_in {
                *quota = saved;
                quota.signed_in = true;
            }
            if found.is_some_and(|found| quota.take_local(found)) {
                quota.save(&dir);
            }
            if let Some(newest) = newest {
                quotas.seen.insert(id, newest);
            }
        }
    }

    /// 联网查一个账号。`force` 是用户主动点的，不然只是同时开两个桌面应用时要知道登录的是谁
    pub fn check_quota(&self, id: &str, force: bool) -> Result<(), String> {
        self.ask_quota(id, if force { Why::Asked } else { Why::Who })
    }

    fn ask_claude_quota(
        &self,
        id: &str,
        root: &Path,
        app: Option<&claude::App>,
        cli: Option<&claude::Who>,
    ) -> Result<Answers, (Option<String>, Option<String>, String)> {
        let own = root.join(id);
        let expected_id = app
            .map(|app| app.id.as_str())
            .or_else(|| cli.map(|cli| cli.id.as_str()));
        let cli_matches = cli.is_some_and(|cli| app.is_none_or(|app| app.id == cli.id));
        let creds = claude::credentials(&own, app, cli);
        let direct = self.manager.ask_claude_direct(&creds, expected_id);
        match direct {
            Ok(answer) => Ok(Answers::ClaudeDirect(answer)),
            Err(DirectError::Gate(error)) => Err((None, None, error.to_string())),
            Err(DirectError::NoLimits { email, plan }) => Err((email, plan, NO_PLAN.into())),
            Err(error) => {
                // 同账号的 Claude Code 已安装时，在本地 Token 过期/缺失或被拒时回退给官方 CLI，
                // 由官方进程自己刷新令牌，IOSwitch 绝不主动动 refresh token
                let can_fallback = cli_matches
                    && self.manager.has_claude_code()
                    && matches!(
                        error,
                        DirectError::NoCredentials { .. }
                            | DirectError::Unauthorized { .. }
                            | DirectError::Forbidden
                            | DirectError::RateLimited
                            | DirectError::Failed(_)
                    );
                if can_fallback {
                    return self
                        .manager
                        .ask_claude(&claude::home(root, id))
                        .map(Answers::Claude)
                        .map_err(|cli_err| (None, None, cli_err.to_string()));
                }
                let desktop_open = self.manager.has_desktop(id);
                let message = match error {
                    DirectError::RateLimited => "查询太频繁，请稍后再试".into(),
                    DirectError::Forbidden => "Claude 拒绝读取额度，请稍后再试".into(),
                    DirectError::Unauthorized {
                        session_rejected: true,
                        ..
                    } => SIGN_IN.into(),
                    DirectError::Unauthorized { oauth_expired, .. } => {
                        if app.is_some() && !desktop_open {
                            "登录凭据已过期，请打开 Claude 桌面应用后再试".into()
                        } else if app.is_some() && oauth_expired {
                            "登录凭据已过期，请在 Claude 桌面应用里刷新或重新登录".into()
                        } else {
                            SIGN_IN.into()
                        }
                    }
                    DirectError::NoCredentials {
                        cookies_locked: true,
                    } => "Claude 桌面应用正占着登录文件，关闭它后再试".into(),
                    DirectError::NoCredentials {
                        cookies_locked: false,
                    } => {
                        if app.is_some() {
                            "没有读到登录凭据，请打开 Claude 桌面应用后再试".into()
                        } else {
                            SIGN_IN.into()
                        }
                    }
                    DirectError::Failed(message) => message,
                    DirectError::Gate(error) => error.to_string(),
                    DirectError::NoLimits { .. } => NO_PLAN.into(),
                };
                Err((None, None, message))
            }
        }
    }

    fn ask_quota(&self, id: &str, why: Why) -> Result<(), String> {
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
        let (mut app, mut cli) = (None, None);
        if kind == Platform::Claude {
            self.look_claude(id.into(), &own);
            app = claude::app_login(&own);
            cli = claude::cli_login(&own);
            if app.is_none() && cli.is_none() {
                return Err(NO_LOGIN.into());
            }
        }
        let expected_who = app
            .as_ref()
            .map(|app| app.id.clone())
            .or_else(|| cli.as_ref().map(|cli| cli.id.clone()));
        {
            let now = now_ms();
            let mut quotas = lock(&self.quotas);
            let asked = quotas.asked.get(id).copied();
            let Some(quota) = quotas.shown.get_mut(id).filter(|quota| quota.signed_in) else {
                return Err(NO_LOGIN.into());
            };
            let fresh = |at: Option<u64>| at.is_some_and(|at| now.saturating_sub(at) < STALE);
            let due = match why {
                Why::Who => !fresh(asked) && quota.email.is_none(),
                Why::Asked => true,
            };
            if quota.checking || !due {
                return Ok(());
            }
            quota.checking = true;
            quotas.asked.insert(id.into(), now);
        }
        // 查的时候不能换存放位置
        let _data = self.use_web_data();
        let root = self.browsers_root(&lock(&self.inner).saved);
        let mut partial_meta: (Option<String>, Option<String>) = (None, None);
        let answer: Result<Answers, String> = match login {
            Some(login) => self
                .manager
                .ask_gemini(&root.join(id), login)
                .map(Answers::Gemini)
                .map_err(|error| error.to_string()),
            None if kind == Platform::Claude => {
                match self.ask_claude_quota(id, &root, app.as_ref(), cli.as_ref()) {
                    Ok(answer) => Ok(answer),
                    Err((email, plan, message)) => {
                        partial_meta = (email, plan);
                        Err(message)
                    }
                }
            }
            None => self
                .manager
                .ask_codex(&codex::home(&root, id))
                .map(Answers::Codex)
                .map_err(|error| error.to_string()),
        };
        let mut quotas = lock(&self.quotas);
        let Some(quota) = quotas.shown.get_mut(id) else {
            return Ok(());
        };
        quota.checking = false;
        // 查询途中 Claude 切换了真实账号，丢弃在途旧结果
        if kind == Platform::Claude && expected_who.is_some() && quota.who != expected_who {
            return Ok(());
        }
        if let Some(email) = partial_meta.0 {
            quota.email = Some(email);
        }
        if let Some(plan) = partial_meta.1 {
            quota.plan = Some(plan);
        }
        let done = answer.and_then(|answer| {
            let answer = match answer {
                Answers::Codex(answer) => answer,
                Answers::Gemini(answer) => {
                    quota.email = Some(answer.email);
                    quota.plan = answer.plan;
                    return quota
                        .online(gemini_windows(&answer.limits.unwrap_or_default()), now_ms());
                }
                Answers::ClaudeDirect(answer) => {
                    if let Some(email) = answer.email {
                        quota.email = Some(email);
                    }
                    quota.plan = answer.plan.or(quota.plan.take());
                    return quota.online(claude_windows(&answer.limits), now_ms());
                }
                Answers::Claude(answer) => {
                    let email = text(&answer.account["email"]);
                    // 查的时候换了账号，下次再查
                    if email.is_some() && quota.email.is_some() && email != quota.email {
                        return Ok(());
                    }
                    if let Some(email) = email.clone() {
                        quota.email = Some(email);
                    }
                    let usage = answer.usage.map_err(|_| NO_LIMITS)?;
                    if usage["rate_limits_available"] == false {
                        let signed_in = email.is_some();
                        return Err(if signed_in { NO_PLAN } else { SIGN_IN }.into());
                    }
                    quota.plan = text(&usage["subscription_type"]).or(quota.plan.take());
                    return quota.online(claude_windows(&usage["rate_limits"]), now_ms());
                }
            };
            let account = &answer.account["account"];
            if account.is_null() {
                return Err(SIGN_IN.to_string());
            }
            let email = text(&account["email"]);
            if quota.email.is_some() && email.is_some() && quota.email != email {
                quota.windows.clear();
                quota.week_check = None;
                quota.reset_source = None;
                quota.at = None;
                quota.plan = None;
            }
            quota.email = email;
            let old_plan = quota.plan.clone();
            quota.plan = text(&account["planType"]).or(quota.plan.take());
            let limits = answer.limits.map_err(|_| NO_LIMITS)?;
            let limits = codex_limits(&limits).ok_or(NO_LIMITS)?;
            quota.online(windows(limits), now_ms())?;
            quota.plan = text(&limits["planType"]).or(quota.plan.take());
            if old_plan.is_some() && old_plan != quota.plan {
                quota.week_check = None;
            }
            Ok(())
        });
        quota.problem = done.as_ref().err().cloned();
        quota.save(&root.join(id));
        done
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
pub async fn refresh_quota(core: State<'_, Arc<Core>>, id: String) -> Result<(), String> {
    blocking(core, move |core| core.check_quota(&id, true)).await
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
            "2026-12-26T18:56:31",
            "2026-13-26T18:56:31Z",
        ] {
            assert_eq!(millis(bad), None, "{bad}");
        }
    }

    #[test]
    fn codex_week_survives_later_local_events_and_restart() {
        let at = millis("2026-12-31T06:00:00Z").unwrap();
        let online = millis("2027-01-06T05:24:00Z").unwrap();
        let local = millis("2027-01-06T05:41:00Z").unwrap();
        let event = |time: &str, used: u32| {
            let line = serde_json::json!({
                "timestamp": time, "type": "event_msg", "payload": {
                    "type": "token_count", "rate_limits": {
                        "limit_id": "codex",
                        "primary": {"window_minutes": 300, "used_percent": 12, "resets_at": 1798711200},
                        "secondary": {"window_minutes": WEEK, "used_percent": used, "resets_at": local / 1000}
                    }
                }
            });
            recorded(&line.to_string()).unwrap()
        };
        let mut quota = Quota::default();
        assert!(quota.take_local(event("2026-12-31T05:58:00Z", 28)));
        assert_eq!(quota.windows[1].reset, Some(local));
        let answer = |reset| {
            vec![Window {
                minutes: WEEK,
                used: 31,
                reset: Some(reset),
            }]
        };
        quota.online(answer(online), at).unwrap();
        let comparison = Some(WeekCheck {
            online_at: at,
            local_reset: Some(local),
        });
        assert_eq!(quota.week_check, comparison);
        assert!(!quota.take_local(event("2026-12-31T05:59:00Z", 29)));
        assert!(quota.take_local(event("2026-12-31T06:01:00Z", 32)));
        assert_eq!(quota.windows[1].used, 32);
        assert_eq!(quota.windows[1].reset, Some(online));
        assert_eq!(quota.week_check, comparison);
        assert_eq!(quota.windows[0].reset, Some(1_798_711_200_000));
        // 只有 5 小时额度的本机快照不能清掉仍有效的联网周额度。
        let mut partial = event("2026-12-31T06:01:30Z", 0);
        partial.windows.truncate(1);
        partial.windows[0].used = 15;
        assert!(quota.take_local(partial.clone()));
        assert_eq!(quota.windows[0].used, 15);
        assert_eq!(week_reset(&quota.windows), Some(online));
        assert_eq!(quota.windows[1].used, 32);
        assert_eq!(quota.week_check, comparison);
        let mut expired = quota.clone();
        partial.at = online;
        assert!(expired.take_local(partial));
        assert_eq!(week_reset(&expired.windows), None);
        assert_eq!(expired.week_check, None);
        let saved = serde_json::to_vec(&quota).unwrap();
        let mut quota: Quota = serde_json::from_slice(&saved).unwrap();
        assert!(quota.take_local(event("2026-12-31T06:02:00Z", 33)));
        assert_eq!(quota.windows[1].reset, Some(online));
        assert_eq!(quota.week_check, comparison);
        assert!(quota.online(vec![], at + 150_000).is_err());
        assert_eq!(quota.week_check, comparison);
        let mut refreshed = quota.clone();
        refreshed.online(answer(local), at + 180_000).unwrap();
        assert_eq!(refreshed.windows[0].reset, Some(local));
        let mut switched = quota.clone();
        switched.plan = Some("plus".into());
        let mut new_plan = event("2026-12-31T06:03:00Z", 1);
        new_plan.plan = Some("pro".into());
        assert!(switched.take_local(new_plan));
        assert_eq!(switched.windows[1].reset, Some(local));
        assert_eq!(switched.week_check, None);
        assert!(quota.take_local(event("2027-01-06T05:25:00Z", 1)));
        assert_eq!(quota.windows[1].reset, Some(local));
        assert_eq!(quota.week_check, None);
    }

    #[test]
    fn weekly_reset_is_the_same_in_all_three_formats() {
        let expected = Some(1_799_213_040_000);
        let answer = serde_json::json!({
            "rateLimits": { "limitId": "codex_other", "secondary": {
                "windowDurationMins": WEEK, "usedPercent": 12, "resetsAt": 1799156460
            }},
            "rateLimitsByLimitId": { "codex": { "secondary": {
                "windowDurationMins": WEEK, "usedPercent": 37, "resetsAt": 1799213040
            }}}
        });
        let gpt = windows(codex_limits(&answer).unwrap());
        let claude = claude_windows(&serde_json::json!({
            "seven_day": { "utilization": 37, "resets_at": "2027-01-05T21:24:00-08:00" }
        }));
        let gemini = gemini_windows(&serde_json::json!({
            "response": { "groups": [{ "displayName": "Gemini", "buckets": [
                { "window": "weekly", "remainingFraction": 0.63, "resetTime": "2027-01-06T13:24:00+08:00" }
            ]}] }
        }));
        for result in [gpt, claude, gemini] {
            assert_eq!(
                result,
                [Window {
                    minutes: WEEK,
                    used: 37,
                    reset: expected
                }]
            );
        }
        assert!(codex_limits(&serde_json::json!({"rateLimits": answer["rateLimits"]})).is_none());
    }

    #[test]
    fn weekly_times_belong_to_the_selected_limit() {
        let other = "2027-01-06T05:41:00Z";
        let expected = "2027-01-06T05:24:00Z";
        let claude = claude_windows(&serde_json::json!({
            "seven_day": { "utilization": 37, "resets_at": expected },
            "seven_day_opus": { "utilization": 80, "resets_at": other }
        }));
        assert_eq!(week_reset(&claude), millis(expected));
        let group = |name: &str, left: f64, reset: &str| {
            serde_json::json!({
                "displayName": name, "buckets": [
                    { "window": "weekly", "remainingFraction": left, "resetTime": reset }
                ]
            })
        };
        let flash = group("Gemini Flash", 0.634, other);
        let pro = group("Gemini Pro", 0.626, expected);
        for groups in [[&flash, &pro], [&pro, &flash]] {
            let summary = serde_json::json!({ "response": { "groups": groups } });
            assert_eq!(week_reset(&gemini_windows(&summary)), millis(expected));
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
        assert!(quota.take_local(found.clone()));
        assert!(!quota.take_local(Found {
            at: found.at - 1,
            ..found
        }));
        fs::remove_dir_all(dir).unwrap();
    }
}
