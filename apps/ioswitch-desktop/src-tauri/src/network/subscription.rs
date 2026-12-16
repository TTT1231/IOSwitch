//! 当前档案的订阅更新状态。定时下载由内核执行，这里只记录结果，供界面提示和事后排查。
//! 下载器的原始错误可能含订阅地址，对外只给出固定的原因。

use std::{
    collections::HashMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use super::{Endpoint, Profile, config, controller, lock};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    pub at: u64,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SubscriptionStatus {
    /// 更新周期，秒
    pub interval: u32,
    /// 上次成功更新的毫秒时间戳，包括来源缓存的更新时间
    pub updated: Option<u64>,
    /// 上次成功之后的最近一次失败。更新成功后为空
    pub failure: Option<Failure>,
    /// 更新成功，但指定的节点已经不在订阅里，内核会拒绝请求
    pub missing: bool,
    /// 由 ioswitch 下载。周期、成功和失败时间记在代理上，由调用方填写
    pub managed: bool,
}

#[derive(Clone)]
pub(super) struct Recorder {
    failures: Arc<Mutex<HashMap<usize, Failure>>>,
    log: PathBuf,
}

impl Recorder {
    pub fn new(core_log: &Path) -> Self {
        Self {
            failures: Arc::default(),
            log: core_log.with_file_name("subscription.log"),
        }
    }

    pub fn fail(&self, index: usize, class: &str) {
        let at = now();
        lock(&self.failures).insert(
            index,
            Failure {
                at,
                reason: reason(class).into(),
            },
        );
        self.write(at, index, &format!("更新失败 class={class}"));
    }

    fn success(&self, index: usize, at: u64) {
        self.write(at, index, "更新成功");
    }

    /// 内核日志在每次激活时覆盖，这份记录追加保存
    fn write(&self, at: u64, index: usize, message: &str) {
        if let Ok(mut file) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log)
        {
            let _ = writeln!(file, "{at} {} {message}", config::provider_id(index));
        }
    }
}

pub(super) struct Tracked {
    pub index: usize,
    name: String,
    interval: u32,
    source: Option<SystemTime>,
    seen: Option<SystemTime>,
    /// 文件更新后还需核对几次。内核先写文件，再替换节点
    recheck: u8,
    pub missing: bool,
    pub managed: bool,
}

pub(super) fn track(profile: &Profile) -> Vec<Tracked> {
    profile
        .chain
        .iter()
        .enumerate()
        .filter_map(|(index, hop)| {
            hop.subscription.as_ref()?;
            let modified = hop.download().and_then(|sub| sub.modified);
            Some(Tracked {
                index,
                name: hop.name().into(),
                interval: hop.download().map_or(0, |sub| sub.interval),
                source: modified,
                seen: modified,
                recheck: 0,
                missing: false,
                managed: hop.managed(),
            })
        })
        .collect()
}

impl Tracked {
    fn modified(&self, dir: &Path) -> Option<SystemTime> {
        fs::metadata(dir.join(config::provider_path(self.index)))
            .and_then(|meta| meta.modified())
            .ok()
    }

    /// 发现新下载的订阅时记录成功，返回是否需要核对固定节点
    pub fn poll(&mut self, dir: &Path, recorder: &Recorder) -> bool {
        if self.managed {
            return false;
        }
        let modified = self.modified(dir);
        if modified > self.seen {
            self.seen = modified;
            self.recheck = 3;
            recorder.success(self.index, modified.map_or(0, millis));
        }
        let due = self.recheck > 0;
        self.recheck = self.recheck.saturating_sub(1);
        due
    }

    pub fn check(&mut self, at: Endpoint, secret: &str) {
        let path = format!("/proxies/{}", config::hop_name(self.index));
        if let Ok(group) = controller::request(at, Some(secret), "GET", &path) {
            self.missing = group.body["now"] != self.name.as_str();
        }
    }

    pub fn status(&self, dir: &Path, recorder: &Recorder) -> SubscriptionStatus {
        let updated = self.modified(dir).or(self.source).map(millis);
        SubscriptionStatus {
            interval: self.interval,
            updated,
            failure: lock(&recorder.failures)
                .get(&self.index)
                .filter(|failure| Some(failure.at) > updated)
                .cloned(),
            missing: self.missing,
            managed: self.managed,
        }
    }
}

pub fn reason(class: &str) -> &'static str {
    match class {
        "tls_timeout" | "connect_timeout" | "request_timeout" | "body_timeout" | "timeout" => {
            "下载超时"
        }
        "certificate" => "证书无效",
        "dns" => "找不到订阅网站",
        "reset" | "refused" | "incomplete" => "连接中断",
        "http_401" | "http_403" => "订阅网站拒绝访问",
        "http_404" => "订阅地址不存在",
        "http_429" => "请求过于频繁",
        "http_503" | "http_5xx" => "订阅网站故障",
        "parse" => "订阅内容无效",
        "format" => "不是 Clash 配置",
        "empty" => "没有可用节点",
        "save" => "无法保存新内容",
        "rejected" => "内核不接受新节点",
        _ => "原因未知",
    }
}

fn millis(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn now() -> u64 {
    millis(SystemTime::now())
}
