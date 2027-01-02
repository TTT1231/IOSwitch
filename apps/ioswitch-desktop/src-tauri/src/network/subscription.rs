//! 当前档案的订阅更新状态。定时下载由内核执行，这里只记录结果，供界面提示和事后排查。
//! 下载器的原始错误可能含订阅地址，对外只给出固定的原因。

use std::{
    collections::HashMap,
    fs,
    path::Path,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use ioswitch_log::{Level, Log, Outcome};
use serde::{Deserialize, Serialize};

use super::{Endpoint, Profile, config, controller, journal, lock};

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
    streaks: journal::Streaks,
    log: Log,
    profile: String,
}

impl Recorder {
    pub fn new(log: Log, profile: &str) -> Self {
        Self {
            failures: Arc::default(),
            streaks: journal::Streaks::default(),
            log,
            profile: profile.into(),
        }
    }

    pub fn fail(&self, index: usize, class: &'static str) {
        let at = now();
        lock(&self.failures).insert(
            index,
            Failure {
                at,
                reason: reason(class).into(),
            },
        );
        let failed = journal::event(
            Level::Warn,
            "subscription",
            "subscription_refresh_failed",
            "Mihomo could not refresh a subscription",
        )
        .outcome(Outcome::Failed)
        .code(class)
        .detail("hop", journal::hop(index));
        let failed = journal::of(failed, &self.profile);
        if !self.streaks.failed(&self.log, &index.to_string(), &failed) {
            self.log.repeat(failed);
        }
    }

    fn success(&self, index: usize, at: Option<SystemTime>) {
        self.streaks.success(&index.to_string());
        let mut done = journal::event(
            Level::Info,
            "subscription",
            "subscription_refreshed",
            "Mihomo refreshed a subscription",
        )
        .outcome(Outcome::Success)
        .detail("hop", journal::hop(index));
        if let Some(at) = at {
            done = done.at(at);
        }
        self.log.record(journal::of(done, &self.profile));
    }
}

pub(super) struct Tracked {
    pub index: usize,
    pub name: String,
    interval: u32,
    source: Option<SystemTime>,
    seen: Option<SystemTime>,
    /// 文件更新后还需核对几次。内核先写文件，再替换节点
    recheck: u8,
    pub missing: bool,
    pub managed: bool,
    /// 由 ioswitch 下载时，最后一次写入的节点文件指纹和写入后看到的修改时间、大小
    pub written: Option<String>,
    stamp: Option<(Option<SystemTime>, u64)>,
    /// 由内核下载时，订阅文件里这个节点的参数指纹
    print: Option<String>,
    /// 内核下载的新节点换了参数，等它换上后断开旧连接
    moved: bool,
    /// 内核刚下载成功，还没告诉外面
    fresh: bool,
}

pub(super) fn track(profile: &Profile) -> Result<Vec<Tracked>, super::Error> {
    let mut all = vec![];
    for (index, hop) in profile.chain.iter().enumerate() {
        if hop.subscription.is_none() {
            continue;
        }
        let modified = hop.download().and_then(|sub| sub.modified);
        // 激活时由 ioswitch 写入的就是这个节点
        let written = hop
            .managed()
            .then(|| config::provider_text(&hop.node))
            .transpose()?
            .map(|text| config::file_print(text.as_bytes()));
        all.push(Tracked {
            index,
            name: hop.name().into(),
            interval: hop.download().map_or(0, |sub| sub.interval),
            source: modified,
            seen: modified,
            recheck: 0,
            missing: false,
            managed: hop.managed(),
            written,
            stamp: None,
            print: None,
            moved: false,
            fresh: false,
        });
    }
    Ok(all)
}

impl Tracked {
    fn modified(&self, dir: &Path) -> Option<SystemTime> {
        fs::metadata(dir.join(config::provider_path(self.index)))
            .and_then(|meta| meta.modified())
            .ok()
    }

    /// 内核开始转发后记下它正在用的节点参数，之后的更新和它比
    pub fn settle(&mut self, dir: &Path) {
        if !self.managed {
            self.print = config::provider_node_print(dir, self.index, &self.name);
        }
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
            self.fresh = true;
            recorder.success(self.index, modified);
            // 节点不在了由核对固定节点处理，这里只看参数
            let print = config::provider_node_print(dir, self.index, &self.name);
            if print.is_some() && print != self.print {
                self.moved |= self.print.is_some();
                self.print = print;
            }
        }
        let due = self.recheck > 0;
        self.recheck = self.recheck.saturating_sub(1);
        due
    }

    /// 内核已经换上参数变了的节点，返回是否该断开旧连接。只返回一次
    pub fn take_moved(&mut self) -> bool {
        let moved = self.moved && self.recheck == 0;
        if moved {
            self.moved = false;
        }
        moved
    }

    /// 内核下载成功，并且已经换上。只返回一次
    pub fn take_fresh(&mut self) -> bool {
        let fresh = self.fresh && self.recheck == 0;
        if fresh {
            self.fresh = false;
        }
        fresh
    }

    /// 核对固定节点还在不在，返回是不是刚刚没了
    pub fn check(&mut self, at: Endpoint, secret: &str) -> bool {
        let path = format!("/proxies/{}", config::hop_name(self.index));
        let Ok(group) = controller::request(at, Some(secret), "GET", &path) else {
            return false;
        };
        let was = self.missing;
        self.missing = group.body["now"] != self.name.as_str();
        self.missing && !was
    }

    /// 由 ioswitch 写入的节点文件被别人改过或删掉。先比修改时间和大小，变了才读内容
    pub fn tampered(&mut self, dir: &Path) -> bool {
        let Some(written) = &self.written else {
            return false;
        };
        let path = dir.join(config::provider_path(self.index));
        let stamp = fs::metadata(&path)
            .ok()
            .map(|meta| (meta.modified().ok(), meta.len()));
        if stamp.is_some() && stamp == self.stamp {
            return false;
        }
        match fs::read(&path) {
            Ok(data) if config::file_print(&data) == *written => {
                self.stamp = stamp;
                false
            }
            _ => true,
        }
    }

    /// ioswitch 刚写过节点文件，之后以这次的内容为准
    pub fn wrote(&mut self, print: String) {
        self.written = Some(print);
        self.stamp = None;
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
