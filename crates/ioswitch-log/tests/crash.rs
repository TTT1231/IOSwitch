//! 真的让程序崩溃几次，看下次启动说不说得清。
#![cfg(windows)]

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use clean_env as _;
use ioswitch_log::{Category, Event, Level, Log, Options, Running};
use serde_json::Value as Json;
use windows_sys::Win32::System::Diagnostics::Debug::{SEM_NOGPFAULTERRORBOX, SetErrorMode};

const DIR: &str = "IOSWITCH_LOG_CRASH_DIR";
const HOW: &str = "IOSWITCH_LOG_CRASH_HOW";
const LIMIT: Duration = Duration::from_secs(60);

/// 不是用例：下面的用例把自己再启动一份来跑它
#[test]
fn run() {
    let (Some(dir), Ok(how)) = (env::var_os(DIR), env::var(HOW)) else {
        return;
    };
    let dir = PathBuf::from(dir);
    let log = Log::start(Options::new(dir.join("logs")));
    let running = Running::enter(&log, &dir.join("running")).unwrap();
    log.record(Event::new(
        Category::Runtime,
        Level::Trace,
        "test",
        "just_before",
        "Just before",
    ));
    match how.as_str() {
        "panic" => {
            let secret = "private-text";
            // 别的线程出错，程序接着运行
            let _ = thread::spawn(move || panic!("{secret}")).join();
            let _ = thread::spawn(|| panic!("fixed text")).join();
        }
        "exception" => {
            // 不弹「已停止工作」
            // SAFETY: 只改本进程的设置
            unsafe { SetErrorMode(SEM_NOGPFAULTERRORBOX) };
            let nowhere = std::hint::black_box(8 as *const u8);
            // SAFETY: 就是要崩溃
            unsafe { nowhere.read_volatile() };
        }
        "killed" => {
            // 日志在别的线程里写，没写完就被结束的话，上次崩溃的那条会丢
            assert!(log.flush(LIMIT));
            fs::write(dir.join("ready"), "").unwrap();
            thread::sleep(LIMIT);
        }
        _ => {}
    }
    running.leave();
    assert!(log.close(LIMIT));
}

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let dir = env::temp_dir().join(format!("ioswitch-crash-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn start(&self, how: &str) -> std::process::Child {
        Command::new(env::current_exe().unwrap())
            .args(["--exact", "run", "--nocapture"])
            .env(DIR, &self.0)
            .env(HOW, how)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }

    fn read(&self, category: &str) -> Vec<Json> {
        let files = fs::read_dir(self.0.join("logs").join(category));
        files
            .into_iter()
            .flatten()
            .flat_map(|file| {
                let text = fs::read_to_string(file.unwrap().path()).unwrap();
                let lines = text.lines().map(|line| serde_json::from_str(line).unwrap());
                lines.collect::<Vec<Json>>()
            })
            .collect()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn exists(path: &Path) -> bool {
    let end = Instant::now() + LIMIT;
    while Instant::now() < end {
        if path.exists() {
            return true;
        }
        thread::sleep(Duration::from_millis(20));
    }
    false
}

#[test]
fn a_panic_is_recorded_with_what_happened_before() {
    let dir = Dir::new("panic");
    assert!(dir.start("panic").wait().unwrap().success());
    let crashes = dir.read("crash");
    assert_eq!(crashes.len(), 2, "{crashes:?}");
    let details = &crashes[0]["details"];
    let at = details["location"].as_str().unwrap();
    assert!(at.starts_with("tests/crash.rs:"), "{at}");
    // 拼出来的文字不留，写死的留下
    assert!(details["text"].is_null());
    assert_eq!(crashes[1]["details"]["text"], "fixed text");
    let saved = dir.read("diagnostic");
    let before = saved.iter().find(|line| line["event"] == "just_before");
    assert_eq!(before.unwrap()["incident_id"], crashes[0]["incident_id"]);
    assert!(!format!("{crashes:?}{saved:?}").contains("private-text"));
    // 接着正常退出了，下次不说上次有问题
    assert!(dir.start("nothing").wait().unwrap().success());
    assert_eq!(dir.read("crash").len(), 2);
}

#[test]
fn the_next_run_tells_how_the_last_one_ended() {
    let dir = Dir::new("next");
    assert!(!dir.start("exception").wait().unwrap().success());
    let mut child = dir.start("killed");
    assert!(exists(&dir.0.join("ready")));
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(dir.start("nothing").wait().unwrap().success());
    let told = dir.read("crash");
    let codes: Vec<_> = told.iter().map(|line| &line["error_code"]).collect();
    assert_eq!(codes, ["0xC0000005", "unknown"]);
    let module = told[0]["details"]["module"].as_str().unwrap();
    assert!(module.starts_with("crash-"), "{module}");
    assert!(told[0]["details"]["previous_session_id"].is_string());
}
