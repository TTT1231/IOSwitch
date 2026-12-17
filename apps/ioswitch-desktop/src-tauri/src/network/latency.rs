//! 用独立的临时内核测延迟。没有代理入口，不碰正在运行的档案，测完连同目录一起删除。

use std::{
    fs,
    net::{Ipv4Addr, TcpListener},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use regex::Regex;
use serde_json::json;
use serde_yaml_ng::Value;

use super::{
    CREATE_NO_WINDOW, CommandExt, Endpoint, Error, Job, Settings, clash::Hop, config, controller,
    core_command, core_error, lock, percent_encode, protect, store,
};

/// 同时测几个节点
const PARALLEL: usize = 8;
/// 最多剔除几个让内核拒绝整份配置的节点
const BAD_NODES: usize = 20;
const START_ATTEMPTS: usize = 3;

/// 正在进行的一次测试，可以从别的线程停掉
#[derive(Default)]
pub struct Run {
    stopped: AtomicBool,
    job: Mutex<Option<Job>>,
}

impl Run {
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        // 内核随 Job 一起结束，等待中的请求立即失败
        lock(&self.job).take();
    }

    fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }
}

/// 临时目录都放在这里，和档案的内核文件分开
pub fn root(settings: &Settings) -> PathBuf {
    settings.runtime_dir.with_file_name("latency")
}

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        // 内核刚退出时文件可能还没释放
        for _ in 0..20 {
            if fs::remove_dir_all(&self.0).is_ok() || !self.0.exists() {
                return;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
}

/// 逐个测完才返回，每有一个结果就调用 `report`，毫秒数为 0 表示不通或超时。
/// `lines` 是节点名和它的线路，解析不了的线路为 None
pub fn run(
    settings: &Settings,
    id: &str,
    lines: &[(String, Option<Vec<Hop>>)],
    run: &Run,
    report: impl Fn(&str, u32) + Sync,
) {
    let mut left: Vec<usize> = vec![];
    for (index, (name, chain)) in lines.iter().enumerate() {
        let usable = chain.as_ref().is_some_and(|chain| {
            !chain.is_empty()
                && chain
                    .iter()
                    .all(|hop| config::check_server(&hop.node).is_ok())
        });
        if usable {
            left.push(index);
        } else {
            report(name, 0);
        }
    }
    let dir = TempDir(root(settings).join(id));
    let started = protect(&dir.0).and_then(|()| {
        start(settings, &dir.0, lines, &mut left, run, |index| {
            report(&lines[index].0, 0);
        })
    });
    let Ok((at, secret, mut core)) = started else {
        if !run.is_stopped() {
            left.iter().for_each(|index| report(&lines[*index].0, 0));
        }
        return;
    };
    // 偶尔失败一次不算超时，其余节点测完后再测一次
    for last in [false, true] {
        let next = AtomicUsize::new(0);
        let failed = Mutex::new(vec![]);
        thread::scope(|scope| {
            for _ in 0..PARALLEL.min(left.len()) {
                scope.spawn(|| {
                    while let Some(index) = left.get(next.fetch_add(1, Ordering::Relaxed)) {
                        let delay = measure(settings, at, &secret, *index);
                        if run.is_stopped() {
                            return;
                        }
                        if delay == 0 && !last {
                            lock(&failed).push(*index);
                        } else {
                            report(&lines[*index].0, delay);
                        }
                    }
                });
            }
        });
        left = std::mem::take(&mut *lock(&failed));
    }
    lock(&run.job).take();
    let _ = core.wait();
}

fn node_name(index: usize, hop: usize) -> String {
    format!("n{index}-{hop}")
}

fn measure(settings: &Settings, at: Endpoint, secret: &str, index: usize) -> u32 {
    let limit = settings.latency_timeout;
    let path = format!(
        "/proxies/{}/delay?timeout={}&url={}",
        node_name(index, 0),
        limit.as_millis(),
        percent_encode(&settings.latency_url),
    );
    let wait = limit + Duration::from_secs(2);
    controller::request_within(at, Some(secret), "GET", &path, wait)
        .ok()
        .filter(|reply| reply.code == 200)
        .and_then(|reply| reply.body["delay"].as_u64())
        .map_or(0, |delay| delay.max(1) as u32)
}

/// 写入配置并启动内核。个别节点让内核拒绝整份配置时剔除它，其余照测
fn start(
    settings: &Settings,
    dir: &Path,
    lines: &[(String, Option<Vec<Hop>>)],
    left: &mut Vec<usize>,
    run: &Run,
    reject: impl Fn(usize),
) -> Result<(Endpoint, String, std::process::Child), Error> {
    let file = dir.join("config.yaml");
    let secret = (settings.make_secret)();
    let mut removed = 0;
    let mut failures = 0;
    loop {
        if run.is_stopped() || left.is_empty() || secret.is_empty() {
            return Err(Error::Core("没有可以测试的节点".into()));
        }
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .and_then(|listener| listener.local_addr())
            .map_err(core_error)?
            .port();
        let (text, owners) = render(settings, lines, left, port, &secret)?;
        store::replace(&file, &text)?;
        let command = || {
            let mut command = core_command(&settings.core);
            command.arg("-d").arg(dir).arg("-f").arg(&file);
            command.creation_flags(CREATE_NO_WINDOW);
            command
        };
        let check = command().arg("-t").output().map_err(core_error)?;
        if !check.status.success() {
            let output = [check.stdout, check.stderr].concat();
            let bad = bad_proxy(&String::from_utf8_lossy(&output))
                .and_then(|at| owners.get(at).copied())
                .filter(|_| removed < BAD_NODES)
                .ok_or_else(|| Error::Config("内核不接受这些节点".into()))?;
            left.retain(|index| *index != bad);
            reject(bad);
            removed += 1;
            continue;
        }
        let mut command = command();
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let job = Job::new().map_err(core_error)?;
        let mut core = job
            .spawn(&mut command, CREATE_NO_WINDOW)
            .map_err(core_error)?;
        {
            let mut slot = lock(&run.job);
            if run.is_stopped() {
                return Err(Error::Core("测试已停止".into()));
            }
            *slot = Some(job);
        }
        let at = Endpoint {
            proxy_port: 0,
            controller_port: port,
            core_pid: core.id(),
        };
        if ready(at, &secret, &node_name(left[0], 0), &mut core) {
            return Ok((at, secret, core));
        }
        // 端口可能刚被占用，换一个再试
        lock(&run.job).take();
        let _ = core.wait();
        failures += 1;
        if failures == START_ATTEMPTS {
            return Err(Error::Core("内核没有按时启动".into()));
        }
    }
}

/// 管理接口先于节点可用，能查到节点才算就绪
fn ready(at: Endpoint, secret: &str, node: &str, core: &mut std::process::Child) -> bool {
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end && matches!(core.try_wait(), Ok(None)) {
        if controller::request(at, Some(secret), "GET", &format!("/proxies/{node}"))
            .is_ok_and(|reply| reply.code == 200)
        {
            return true;
        }
        thread::sleep(Duration::from_millis(50));
    }
    false
}

/// 内核报错形如 `proxy 3: ...`，序号从 0 开始
fn bad_proxy(output: &str) -> Option<usize> {
    let pattern = Regex::new(r"proxy (\d+): ").ok()?;
    pattern.captures(output)?[1].parse().ok()
}

/// 返回配置，以及每个内核节点属于哪条线路
fn render(
    settings: &Settings,
    lines: &[(String, Option<Vec<Hop>>)],
    left: &[usize],
    port: u16,
    secret: &str,
) -> Result<(String, Vec<usize>), Error> {
    let mut nodes = vec![];
    let mut owners = vec![];
    for index in left {
        let chain = lines[*index].1.as_deref().unwrap_or_default();
        for (hop, item) in chain.iter().enumerate() {
            let mut node = item.node.as_mapping().cloned().unwrap_or_default();
            node.insert("name".into(), node_name(*index, hop).into());
            node.insert("ip-version".into(), "ipv4".into());
            node.insert("udp".into(), false.into());
            node.remove("dialer-proxy");
            if hop + 1 < chain.len() {
                node.insert("dialer-proxy".into(), node_name(*index, hop + 1).into());
            }
            nodes.push(Value::Mapping(node));
            owners.push(*index);
        }
    }
    let dns = &settings.system_dns;
    let config = json!({
        "mode": "rule",
        "log-level": "silent",
        "ipv6": false,
        // 连测两次只取第二次，不把建立连接和握手的时间算进延迟
        "unified-delay": true,
        "allow-lan": false,
        "tun": { "enable": false },
        "external-controller": format!("127.0.0.1:{port}"),
        "secret": secret,
        "dns": {
            "enable": true,
            "ipv6": false,
            "nameserver": dns,
            "default-nameserver": dns,
            "proxy-server-nameserver": dns,
        },
        "proxies": nodes,
        "rules": ["MATCH,REJECT"],
    });
    let text =
        serde_yaml_ng::to_string(&config).map_err(|_| Error::Config("无法生成测试配置".into()))?;
    Ok((text, owners))
}

#[cfg(test)]
mod tests {
    #[test]
    fn finds_the_rejected_proxy_in_core_output() {
        let line = r#"level=error msg="proxy 12: ss a.test:1 cipher: x initialize error""#;
        assert_eq!(super::bad_proxy(line), Some(12));
        assert_eq!(super::bad_proxy("configuration file test failed"), None);
    }
}
