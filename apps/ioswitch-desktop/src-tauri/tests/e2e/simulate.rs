//! 没有指定配置、也没有已激活档案时，用本机模拟的线路跑验收。业务请求仍访问真实网站。
use crate::{Check, verdict::Verdict::*};
use std::{
    io::{BufRead, BufReader, Write},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub const NODES: [&str; 2] = ["模拟节点 1", "模拟节点 2"];

pub struct Simulation {
    child: Child,
    replies: BufReader<ChildStdout>,
    dir: PathBuf,
}

impl Simulation {
    pub fn start(work: &Path) -> Check<Self> {
        let mut child = Command::new("node")
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/e2e/simulate.mjs"))
            .arg(work)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            // 不共用控制台，按 Ctrl+C 时才能留下来清理
            .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
            .spawn()
            .map_err(|_| (Unexecuted, "模拟线路需要 Node.js"))?;
        let replies = BufReader::new(child.stdout.take().unwrap());
        let mut simulation = Self {
            child,
            replies,
            dir: work.join("simulated"),
        };
        if simulation.reply()? != "ready" {
            return Err((
                Unexecuted,
                "模拟线路启动失败，代理环境变量只支持 http:// 地址",
            ));
        }
        Ok(simulation)
    }

    pub fn config(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    /// 两个节点各自转发过的连接数，用来确认请求到了所选的节点。
    pub fn counts(&mut self) -> Check<[u32; 2]> {
        let err = (Failed, "模拟线路已退出");
        writeln!(self.child.stdin.as_mut().unwrap(), "counts").map_err(|_| err)?;
        serde_json::from_str(&self.reply()?).map_err(|_| err)
    }

    fn reply(&mut self) -> Check<String> {
        let mut line = String::new();
        self.replies
            .read_line(&mut line)
            .map_err(|_| (Failed, "模拟线路未响应"))?;
        Ok(line.trim().into())
    }
}

impl Drop for Simulation {
    fn drop(&mut self) {
        if let Some(mut stdin) = self.child.stdin.take() {
            let _ = writeln!(stdin, "stop");
        }
        let until = Instant::now() + Duration::from_secs(3);
        while matches!(self.child.try_wait(), Ok(None)) && Instant::now() < until {
            thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
