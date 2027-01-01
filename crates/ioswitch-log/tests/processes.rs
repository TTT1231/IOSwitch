//! 桌面端和命令行会同时写，其中一个还可能写到一半被结束。

use std::{
    collections::HashMap,
    env, fs,
    path::{Path, PathBuf},
    process::{Child, Command},
    thread,
    time::{Duration, Instant},
};

use clean_env as _;
use ioswitch_log::{Category, Event, Level, Log, Options};
use serde_json::Value as Json;

const DIR: &str = "IOSWITCH_LOG_TEST_DIR";
const COUNT: &str = "IOSWITCH_LOG_TEST_COUNT";
const LIMIT: Duration = Duration::from_secs(60);

/// 不是用例：下面的用例把自己再启动几份来跑它
#[test]
fn writer() {
    let Some(dir) = env::var_os(DIR) else {
        return;
    };
    let count: u64 = env::var(COUNT).unwrap().parse().unwrap();
    let log = Log::start(Options::new(dir));
    for at in 0..count {
        let event = Event::new(Category::Runtime, Level::Info, "test", "step", "Step");
        log.record(event.detail("at", at));
        // 不让队列满
        if at % 50 == 49 {
            assert!(log.flush(LIMIT));
        }
    }
    assert!(log.close(LIMIT));
}

fn start(dir: &Path, count: u64) -> Child {
    Command::new(env::current_exe().unwrap())
        .args(["--exact", "writer"])
        .env(DIR, dir)
        .env(COUNT, count.to_string())
        .spawn()
        .unwrap()
}

fn files(dir: &Path) -> Vec<PathBuf> {
    let Ok(files) = fs::read_dir(dir.join("runtime")) else {
        return vec![];
    };
    files.map(|file| file.unwrap().path()).collect()
}

#[test]
fn several_processes_share_the_files() {
    let dir = env::temp_dir().join(format!("ioswitch-log-many-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    // 一共约 5 MB，要换好几次文件
    const EACH: u64 = 3000;
    let mut doomed = start(&dir, u64::MAX);
    let end = Instant::now() + LIMIT;
    while files(&dir).is_empty() {
        assert!(Instant::now() < end, "没有开始写");
        thread::sleep(Duration::from_millis(10));
    }
    let all: Vec<_> = (0..4).map(|_| start(&dir, EACH)).collect();
    thread::sleep(Duration::from_millis(300));
    doomed.kill().unwrap();
    doomed.wait().unwrap();
    for mut child in all {
        assert!(child.wait().unwrap().success());
    }

    let files = files(&dir);
    assert!(files.len() > 3, "{}", files.len());
    let mut seen: HashMap<String, Vec<u64>> = HashMap::new();
    let mut broken = 0;
    for file in &files {
        let bytes = fs::read(file).unwrap();
        assert!(bytes.len() <= 1024 * 1024, "{}", bytes.len());
        for line in bytes.split_inclusive(|byte| *byte == b'\n') {
            let Ok(line) = serde_json::from_slice::<Json>(line) else {
                broken += 1;
                continue;
            };
            if line["event"] == "step" {
                let producer = line["producer_id"].as_str().unwrap().to_string();
                let at = line["details"]["at"].as_u64().unwrap();
                seen.entry(producer).or_default().push(at);
            }
        }
    }
    // 只有被结束的那个可能留下半行
    assert!(broken <= 1, "{broken}");
    assert_eq!(seen.len(), 5);
    let whole = seen.values_mut().filter_map(|all| {
        all.sort_unstable();
        (all.len() as u64 == EACH).then_some(&*all)
    });
    let expected: Vec<_> = (0..EACH).collect();
    assert!(whole.filter(|all| **all == expected).count() >= 4);
    fs::remove_dir_all(&dir).unwrap();
}
