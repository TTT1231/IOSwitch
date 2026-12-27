//! 账号的邮箱、套餐和额度。GPT 的先看 Codex 自己写在对话记录里的，不用联网；
//! 旧了或者用户点了刷新，才让官方的 `codex` 经档案线路查一次。Gemini 的没有写在本机，
//! 每次都让 Antigravity 自带的程序或者 `agy` 查。
//!
//! 不读登录凭据，只看登录文件在不在。

use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{self, Read as _, Seek as _, SeekFrom},
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::{Duration, SystemTime},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::State;

use crate::{
    accounts::Platform,
    app::{Core, blocking, lock, now_ms},
    codex,
    gemini::{self, Login},
    network::Answers,
};

/// 多久看一次本机的记录
const LOOK: Duration = Duration::from_secs(5);
/// 本机的记录超过这么久没更新才联网查，查不到也隔这么久再查
const STALE: u64 = 10 * 60 * 1000;
/// 只读对话记录的结尾，额度每次回复后都会写
const TAIL: u64 = 512 * 1024;
/// 最近的几个对话。刚开始的还没有额度
const RECENT: usize = 5;
/// 上次的结果，和账号的数据放在一起，删账号时一起删掉
const FILE: &str = "quota.json";
pub(crate) const SIGN_IN: &str = "需要重新登录";

const NO_LOGIN: &str = "还没有登录";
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
    /// 上次联网查是什么时候
    asked: HashMap<String, u64>,
    /// 开着 Antigravity 的，关了要重新查
    used: HashSet<String>,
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
    let name = name.to_lowercase();
    let digits = |letter: char| letter.is_ascii_digit();
    let (count, rest) = match name.find(digits) {
        Some(start) => {
            let rest = name[start..].trim_start_matches(digits);
            let count = &name[start..name.len() - rest.len()];
            (count.parse().ok()?, rest)
        }
        None => (if name.contains("five") { 5 } else { 1 }, name.as_str()),
    };
    let mut words = rest.split(|letter: char| !letter.is_ascii_alphabetic());
    let minutes = words.find_map(|word| match word {
        "h" | "hour" | "hours" | "hourly" => Some(60),
        "d" | "day" | "days" | "daily" => Some(24 * 60),
        "w" | "week" | "weeks" | "weekly" => Some(WEEK),
        _ => None,
    })?;
    (count > 0).then(|| count * minutes)
}

/// Antigravity 查到的，只要 Gemini 自己的模型那一组。认不出是多长时间的不要
fn gemini_windows(summary: &Value) -> Vec<Window> {
    let groups = summary["response"]["groups"].as_array();
    let own = groups.into_iter().flatten().find(|group| {
        let name = group["displayName"].as_str().unwrap_or_default();
        name.to_lowercase().contains("gemini")
    });
    let buckets = own.and_then(|group| group["buckets"].as_array());
    let mut windows: Vec<Window> = vec![];
    for bucket in buckets.into_iter().flatten() {
        let names = ["window", "displayName"].iter();
        let minutes = names
            .filter_map(|name| bucket[*name].as_str())
            .find_map(length);
        let (Some(minutes), Some(left)) = (minutes, bucket["remainingFraction"].as_f64()) else {
            continue;
        };
        if bucket["disabled"] == true {
            continue;
        }
        let window = Window {
            minutes,
            used: ((1.0 - left) * 100.0).round().clamp(0.0, 100.0) as u32,
            reset: bucket["resetTime"].as_str().and_then(millis),
        };
        // 一样长的几份，剩得最少的先用完
        match windows.iter_mut().find(|item| item.minutes == minutes) {
            Some(item) if item.used < window.used => *item = window,
            Some(_) => {}
            None => windows.push(window),
        }
    }
    windows.sort_by_key(|window| window.minutes);
    windows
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

    /// 能看到用量和额度的账号
    pub(crate) fn counted_accounts(&self) -> (PathBuf, Vec<(String, Platform)>) {
        let inner = lock(&self.inner);
        let accounts = inner.saved.profiles.iter().flat_map(|item| &item.accounts);
        let all = accounts.filter(|account| account.kind != Platform::Claude);
        let all = all
            .map(|account| (account.id.clone(), account.kind))
            .collect();
        (self.browsers_root(&inner.saved), all)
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
        let open = login == Login::Antigravity && self.manager.has_desktop(&id);
        let mut quotas = lock(&self.quotas);
        if open {
            quotas.used.insert(id.clone());
        }
        let quota = quotas.shown.entry(id).or_default();
        if !quota.signed_in {
            *quota = Quota::load(dir);
            quota.signed_in = true;
        }
    }

    /// 看一遍本机的记录
    pub fn look_quotas(&self) {
        let (root, all) = self.counted_accounts();
        lock(&self.quotas)
            .shown
            .retain(|id, _| all.iter().any(|(own, _)| own == id));
        for (id, kind) in all {
            let dir = root.join(&id);
            if kind == Platform::Gemini {
                self.look_gemini(id, &dir);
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

    /// 界面显示账号时一直调用，旧了才查
    pub fn check_quotas(&self) {
        let current = {
            let inner = lock(&self.inner);
            let current = inner.saved.current.as_deref().unwrap_or_default();
            let accounts = inner.saved.find(current).map(|item| item.accounts.clone());
            accounts.unwrap_or_default()
        };
        for account in current {
            let _ = self.check_quota(&account.id, false);
        }
    }

    /// 联网查一个账号。`force` 是用户点的，不管新旧都查
    pub fn check_quota(&self, id: &str, force: bool) -> Result<(), String> {
        let Some(run) = self.manager.run() else {
            return Err("请先激活档案".into());
        };
        let login = {
            let inner = lock(&self.inner);
            let mut accounts = inner.saved.find(&run.profile)?.accounts.iter();
            let account = accounts.find(|account| account.id == id);
            let gemini = account.ok_or("这个账号已经不存在")?.kind == Platform::Gemini;
            gemini
                .then(|| gemini::login(&self.browsers_root(&inner.saved).join(id)).ok_or(NO_LOGIN))
                .transpose()?
        };
        if login == Some(Login::Antigravity) && self.manager.has_desktop(id) {
            return if force {
                Err("请先停止 Antigravity，再刷新额度".into())
            } else {
                Ok(())
            };
        }
        {
            let now = now_ms();
            let mut quotas = lock(&self.quotas);
            let asked = quotas.asked.get(id).copied();
            let force = force || quotas.used.contains(id);
            let Some(quota) = quotas.shown.get_mut(id).filter(|quota| quota.signed_in) else {
                return Err(NO_LOGIN.into());
            };
            let fresh = |at: Option<u64>| at.is_some_and(|at| now.saturating_sub(at) < STALE);
            if quota.checking
                || !force && (fresh(asked) || fresh(quota.at) && quota.email.is_some())
            {
                return Ok(());
            }
            quota.checking = true;
            quotas.asked.insert(id.into(), now);
            quotas.used.remove(id);
        }
        // 查的时候不能换存放位置
        let _data = self.use_web_data();
        let root = self.browsers_root(&lock(&self.inner).saved);
        let answer = match login {
            Some(login) => self
                .manager
                .ask_gemini(&root.join(id), login)
                .map(Answers::Gemini),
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
            ("weekly", Some(WEEK)),
            ("7d", Some(WEEK)),
            ("daily", Some(1440)),
            ("Monthly", None),
            ("gemini-3", None),
            ("", None),
        ] {
            assert_eq!(length(name), minutes, "{name}");
        }
        let summary = serde_json::json!({ "response": { "groups": [
            { "displayName": "Claude and GPT", "buckets": [{ "window": "5h", "remainingFraction": 0.1 }] },
            { "displayName": "Gemini models", "buckets": [
                { "window": "weekly", "remainingFraction": 0.4, "resetTime": "2027-01-01T00:00:00Z" },
                { "window": "5h", "remainingFraction": 1 },
                { "window": "5h", "remainingFraction": 0 },
                { "window": "daily", "remainingFraction": 0.5, "disabled": true },
                { "window": "someday", "remainingFraction": 0.5 },
                { "window": "2d" },
            ] },
        ] } });
        let windows: Vec<_> = gemini_windows(&summary)
            .iter()
            .map(|item| (item.minutes, item.used, item.reset))
            .collect();
        assert_eq!(
            windows,
            [(300, 100, None), (WEEK, 60, millis("2027-01-01T00:00:00Z"))]
        );
        assert!(gemini_windows(&Value::Null).is_empty());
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
