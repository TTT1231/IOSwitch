//! 局域网里信任的设备。终端和桌面应用第一次连一台时，在主窗口里问用户，信任了才放行。
//! 内核和断网保护各拦一层，断网保护那层要管理员确认，终端里的程序不能替用户答应。

use std::{
    net::Ipv4Addr,
    sync::Arc,
    time::{Duration, Instant},
};

use ioswitch_log::{Event, Level, Outcome, Value};
use ioswitch_terminal::{lan::Net, process::Refused};
use serde::{Deserialize, Serialize};
use tauri::State;

use crate::{
    app::{Core, blocking, lock},
    network::{adapters, journal},
};

/// SSH 最多等用户多久
const DECIDE: Duration = Duration::from_secs(120);
/// 用户没答应的，这么久内不再问。AI 会反复重试
const QUIET: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub net: Net,
    /// 本机虚拟机的整个网段有名字，例如「VMware 虚拟机」
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// 等用户决定的
#[derive(Clone, Serialize)]
pub struct Ask {
    /// 递增的编号，界面凭它判断问过没有
    pub seq: u64,
    #[serde(flatten)]
    pub device: Device,
}

#[derive(Default)]
pub(crate) struct Lan {
    /// 一次问一台，前面的先问
    pub asks: Vec<Ask>,
    refused: Vec<(Net, Instant)>,
}

impl Lan {
    fn quiet(&mut self, net: Net) -> bool {
        self.refused.retain(|(_, at)| at.elapsed() < QUIET);
        self.refused.iter().any(|(refused, _)| *refused == net)
    }
}

impl Device {
    fn of(ip: Ipv4Addr) -> Option<Self> {
        match adapters::machine(ip, &adapters::all()) {
            Some((net, name)) => Some(Self {
                net,
                name: Some(name),
            }),
            None => Net::one(ip).map(|net| Self { net, name: None }),
        }
    }
}

#[track_caller]
fn event(name: &'static str, message: &'static str, net: Net) -> Event {
    journal::security(Level::Info, "lan", name, message)
        .detail("device", Value::ip(net.ip.into()))
        .detail("prefix", net.prefix)
}

impl Core {
    fn note_lan(&self, event: Event) {
        self.manager.settings().log.record(event);
    }

    /// 内核拒绝了去这台设备的请求时问用户
    pub(crate) fn watch_lan(self: &Arc<Self>) {
        let core = Arc::downgrade(self);
        self.manager.set_lan_asker(Arc::new(move |ip| {
            // 在内核写日志的线程里，不能等
            if let Some(core) = core.upgrade() {
                std::thread::spawn(move || core.ask_lan(ip));
            }
        }));
    }

    /// 要不要用户决定。已经信任的、是这台电脑自己的不用
    fn ask_lan(&self, ip: Ipv4Addr) -> Option<Device> {
        if self.manager.own_ips().contains(&ip) {
            // 换了网络，内核里的还是旧地址
            let nets = self.trusted_nets();
            let _ = self.manager.set_trusted(nets);
            return None;
        }
        let device = Device::of(ip)?;
        {
            let mut inner = lock(&self.inner);
            if inner.saved.trusts(ip) || inner.lan.quiet(device.net) {
                return Some(device);
            }
            let asked = |ask: &Ask| ask.device.net == device.net;
            if !inner.lan.asks.iter().any(asked) {
                inner.web_seq += 1;
                let seq = inner.web_seq;
                let device = device.clone();
                let net = device.net;
                inner.lan.asks.push(Ask { seq, device });
                self.note_lan(event(
                    "lan_access_asked",
                    "The user was asked about a device on the local network",
                    net,
                ));
            }
        }
        self.show();
        Some(device)
    }

    /// SSH 要连局域网里的这台设备，等用户决定
    pub fn permit_lan(&self, ip: Ipv4Addr) -> Result<(), String> {
        let Some(device) = self.ask_lan(ip) else {
            return Ok(());
        };
        let end = Instant::now() + DECIDE;
        let asking = |ask: &Ask| ask.device.net == device.net;
        let mut inner = lock(&self.inner);
        loop {
            if inner.saved.trusts(ip) {
                return Ok(());
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() && inner.lan.asks.iter().any(asking) {
                inner.lan.asks.retain(|ask| !asking(ask));
                self.note_lan(event(
                    "lan_access_unanswered",
                    "The user did not answer in time",
                    device.net,
                ));
            }
            if !inner.lan.asks.iter().any(asking) {
                return Err(format!(
                    "没有信任 {ip}，没有连接。可以在 IOSwitch 的设置里添加"
                ));
            }
            inner = self
                .decided
                .wait_timeout(inner, left)
                .unwrap_or_else(|error| error.into_inner())
                .0;
        }
    }

    fn trusted_nets(&self) -> Vec<Net> {
        let inner = lock(&self.inner);
        inner.saved.trusted.iter().map(|own| own.net).collect()
    }

    /// 先请管理员确认改断网保护，再换内核里的。没做成就都保持原样
    fn change_trusted(&self, device: Device, on: bool) -> Result<(), String> {
        let changed = || {
            event(
                "lan_trust_changed",
                "Access to a device on the local network was changed",
                device.net,
            )
            .detail("trusted", on)
        };
        let rule = (self.manager.settings().lan_rule)(self.cli()?, device.net, on);
        if rule.is_err() {
            self.note_lan(journal::confirmed(changed(), &rule).detail("stage", "fence"));
        }
        rule.map_err(|refused| match refused {
            Refused::Cancelled => "没有管理员确认，没有更改".to_string(),
            Refused::Failed(_) => "没有改成，请重试".into(),
        })?;
        let mut trusted = lock(&self.inner).saved.trusted.clone();
        trusted.retain(|own| own.net != device.net);
        if on {
            trusted.push(device.clone());
        }
        let nets = trusted.iter().map(|own| own.net).collect();
        let before = self.trusted_nets();
        let done = self
            .manager
            .set_trusted(nets)
            .map_err(|_| ("core", "没有改成，请重试".to_string()))
            .and_then(|()| {
                self.update(|saved| {
                    saved.trusted = trusted;
                    Ok(())
                })
                .map_err(|error| ("save", error))
            });
        self.note_lan(match &done {
            Ok(()) => changed().outcome(Outcome::Success),
            Err((stage, _)) => changed().outcome(Outcome::Failed).detail("stage", *stage),
        });
        if done.is_err() {
            let _ = self.manager.set_trusted(before);
        }
        done.map_err(|(_, error)| error)
    }

    /// 用户答应了正在问的这台
    pub fn allow_lan(&self, seq: u64) -> Result<(), String> {
        let ask = lock(&self.inner)
            .lan
            .asks
            .iter()
            .find(|ask| ask.seq == seq)
            .cloned();
        let Some(ask) = ask else {
            return Err("已经过了时间，请重新连接".into());
        };
        self.change_trusted(ask.device, true)?;
        self.settle_lan(|other| other.seq == seq, false);
        Ok(())
    }

    pub fn dismiss_lan(&self, seq: u64) {
        self.settle_lan(|ask| ask.seq == seq, true);
    }

    fn settle_lan(&self, done: impl Fn(&Ask) -> bool, refused: bool) {
        let mut inner = lock(&self.inner);
        let lan = &mut inner.lan;
        for ask in lan.asks.extract_if(.., |ask| done(ask)) {
            if refused {
                lan.refused.push((ask.device.net, Instant::now()));
                self.note_lan(event(
                    "lan_access_declined",
                    "The user did not trust a device on the local network",
                    ask.device.net,
                ));
            }
        }
        drop(inner);
        self.decided.notify_all();
    }

    /// 在设置里手动添加
    pub fn trust_device(&self, address: &str) -> Result<(), String> {
        let ip = address.trim().parse::<Ipv4Addr>().ok();
        let device = ip
            .and_then(Device::of)
            .ok_or("请填局域网里的 IP，例如 192.168.1.20")?;
        if lock(&self.inner).saved.trusted.contains(&device) {
            return Err("已经信任过了".into());
        }
        let net = device.net;
        self.change_trusted(device, true)?;
        self.settle_lan(|ask| ask.device.net == net, false);
        Ok(())
    }

    pub fn untrust_device(&self, net: Net) -> Result<(), String> {
        self.change_trusted(Device { net, name: None }, false)
    }
}

#[tauri::command]
pub async fn allow_lan(core: State<'_, Arc<Core>>, seq: u64) -> Result<(), String> {
    blocking(core, move |core| core.allow_lan(seq)).await
}

#[tauri::command]
pub fn dismiss_lan(core: State<'_, Arc<Core>>, seq: u64) {
    core.dismiss_lan(seq);
}

#[tauri::command]
pub async fn trust_device(core: State<'_, Arc<Core>>, address: String) -> Result<(), String> {
    blocking(core, move |core| core.trust_device(&address)).await
}

#[tauri::command]
pub async fn untrust_device(core: State<'_, Arc<Core>>, net: Net) -> Result<(), String> {
    blocking(core, move |core| core.untrust_device(net)).await
}
