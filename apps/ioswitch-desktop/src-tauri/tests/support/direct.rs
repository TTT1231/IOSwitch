//! 看从 IOSwitch 打开的浏览器有没有绕过代理直接联网。自动化测试和真实验收共用。

use std::{
    collections::BTreeSet,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use ioswitch_desktop_lib::network::connections;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

/// 从创建起一直看，直到 `finish`
pub struct Direct {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<Seen>,
}

#[derive(Default)]
pub struct Seen {
    /// 浏览器进程直接连过的外部地址
    pub peers: BTreeSet<String>,
    /// 连过本机，也就是代理入口。为假说明没有看到浏览器联网，结果不能用
    pub proxied: bool,
}

/// 本进程启动的浏览器，不含用户自己开着的
fn browsers(system: &mut System) -> Vec<u32> {
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
    let own = Pid::from_u32(std::process::id());
    let all = system.processes().values();
    all.filter(|process| process.parent() == Some(own))
        .filter(|process| {
            ["msedge.exe", "chrome.exe"]
                .iter()
                .any(|name| process.name() == *name)
        })
        .map(|process| process.pid().as_u32())
        .collect()
}

impl Direct {
    pub fn watch() -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let done = stop.clone();
        let thread = thread::spawn(move || {
            let (mut system, mut seen) = (System::new(), Seen::default());
            while !done.load(Ordering::SeqCst) {
                let roots = browsers(&mut system);
                if !roots.is_empty() {
                    for row in connections(roots).expect("读不到系统的连接表") {
                        if row.peer.ip().is_loopback() {
                            seen.proxied = true;
                        } else {
                            seen.peers.insert(row.peer.to_string());
                        }
                    }
                }
                thread::sleep(Duration::from_millis(20));
            }
            seen
        });
        Self { stop, thread }
    }

    pub fn finish(self) -> Seen {
        self.stop.store(true, Ordering::SeqCst);
        self.thread.join().expect("观察连接的线程出错")
    }
}
