//! 每个档案在磁盘上的内核文件，按档案分目录保存，停止和退出后都保留：
//! - `config.yaml` 底稿，只含从来源挑出的节点，没有控制密钥
//! - `active.yaml` 正式版，内核实际加载的配置
//! - `mihomo-controller.json` 控制地址和密钥，重启同一条线路时沿用
//! - `providers/` 订阅缓存，由内核更新
//!
//! 目录只允许当前用户访问。

use std::{
    fs,
    io::{self, Write},
    net::Ipv4Addr,
    path::{Path, PathBuf},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use super::{
    Error,
    clash::{self, ClashConfig, Hop},
    config, core_error, protect,
};

pub(super) const ACTIVE: &str = "active.yaml";
const BASE: &str = "config.yaml";
const CONTROLLER: &str = "mihomo-controller.json";

#[derive(Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Controller {
    pub host: Ipv4Addr,
    pub port: u16,
    pub secret: String,
    pub proxy_port: u16,
    /// 端口和密钥只给这个节点用。换节点后重新生成，旧程序不会误走新线路
    pub node: String,
    #[serde(default)]
    pub updated_at: u64,
}

impl Controller {
    /// 文件不存在、损坏或属于别的节点时返回 None，由调用方重新生成
    pub fn load(dir: &Path, node: &str) -> Option<Self> {
        let saved: Self = serde_json::from_slice(&fs::read(dir.join(CONTROLLER)).ok()?).ok()?;
        (saved.node == node
            && saved.host == Ipv4Addr::LOCALHOST
            && saved.port != 0
            && saved.proxy_port != 0
            && saved.port != saved.proxy_port
            && saved.secret.len() == 64
            && saved.secret.bytes().all(|b| b.is_ascii_hexdigit()))
        .then_some(saved)
    }

    pub fn save(mut self, dir: &Path) -> Result<(), Error> {
        if let Some(old) = Self::load(dir, &self.node) {
            self.updated_at = old.updated_at;
            if self == old {
                return Ok(());
            }
        }
        self.updated_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let text = serde_json::to_string_pretty(&self)
            .map_err(|_| Error::Config("无法保存控制信息".into()))?;
        replace(&dir.join(CONTROLLER), &text)
    }
}

/// 写入底稿和订阅缓存
pub(super) fn save_base(dir: &Path, chain: &[Hop]) -> Result<(), Error> {
    protect(dir)?;
    write_base(dir, chain)?;
    config::seed_providers(dir, chain)
}

/// 只更新底稿。运行中的订阅缓存由内核使用，不能一起重写
pub(super) fn write_base(dir: &Path, chain: &[Hop]) -> Result<(), Error> {
    replace(&dir.join(BASE), &clash::base(chain)?)
}

/// 换了线路，原来的底稿、端口和密钥都不再适用
pub(super) fn reset(dir: &Path) {
    for name in [BASE, CONTROLLER] {
        let _ = fs::remove_file(dir.join(name));
    }
}

/// 从底稿解析线路。底稿属于别的节点或无法读取时返回 None
pub(super) fn load_base(dir: &Path, node: &str) -> Option<Vec<Hop>> {
    ClashConfig::load_base(&dir.join(BASE), dir.to_path_buf())
        .ok()?
        .chain(node)
        .ok()
}

/// 先写临时文件再替换，中途断电也不会留下半份
pub(crate) fn replace(file: &Path, text: &str) -> Result<(), Error> {
    let temp = file.with_extension("tmp");
    fs::write(&temp, text).map_err(core_error)?;
    let mut result = fs::rename(&temp, file);
    // 内核监视着订阅文件，正在读取时不能替换，稍等再试
    for _ in 0..10 {
        match &result {
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                thread::sleep(Duration::from_millis(50));
                result = fs::rename(&temp, file);
            }
            _ => break,
        }
    }
    result.map_err(core_error)
}

/// 内核长期运行，日志写满后换新文件，只保留最近两份
pub(super) struct Log {
    path: PathBuf,
    file: fs::File,
    size: u64,
    limit: u64,
}

impl Log {
    pub fn open(path: &Path, limit: u64) -> io::Result<Self> {
        let file = fs::File::options().create(true).append(true).open(path)?;
        Ok(Self {
            path: path.into(),
            size: file.metadata()?.len(),
            file,
            limit,
        })
    }

    fn rotate(&mut self) -> io::Result<()> {
        fs::rename(&self.path, self.path.with_extension("log.old"))?;
        *self = Self::open(&self.path, self.limit)?;
        Ok(())
    }
}

impl Write for Log {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let count = self.file.write(data)?;
        self.size += count as u64;
        // 只在行尾切换，不把一行拆到两个文件。换不了就继续写原文件
        if self.size >= self.limit && data[..count].ends_with(b"\n") {
            let _ = self.rotate();
        }
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::Log;
    use std::{fs, io::Write};

    #[test]
    fn log_appends_across_restarts_and_rotates_when_full() {
        let dir = std::env::temp_dir().join(format!("ioswitch-log-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("mihomo.log");
        writeln!(Log::open(&path, 20).unwrap(), "first").unwrap();
        let mut log = Log::open(&path, 20).unwrap();
        writeln!(log, "second").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "first\nsecond\n");
        writeln!(log, "third line").unwrap();
        writeln!(log, "new").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "new\n");
        assert!(
            fs::read_to_string(dir.join("mihomo.log.old"))
                .unwrap()
                .ends_with("third line\n")
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
