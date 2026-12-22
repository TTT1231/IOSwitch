//! 账号网页版用的浏览器：找程序、准备数据目录、启动参数和核对页。
//! 启动、登记和关闭在 `network/browser.rs`，这里不碰会话和内核。

pub mod check;
pub mod files;
pub mod locale;
pub mod window;

use std::{ffi::OsString, fs, io, path::Path, path::PathBuf, time::Duration};

use ioswitch_terminal::webrtc::{Policy, Root, read_text};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Browser {
    Edge,
    Chrome,
}

impl Browser {
    pub const ALL: [Self; 2] = [Self::Edge, Self::Chrome];

    pub fn name(self) -> &'static str {
        match self {
            Self::Edge => "Edge",
            Self::Chrome => "Chrome",
        }
    }

    /// 数据目录里的文件夹名
    pub fn folder(self) -> &'static str {
        match self {
            Self::Edge => "edge",
            Self::Chrome => "chrome",
        }
    }

    /// 装在默认位置的程序
    pub fn find(self) -> Option<PathBuf> {
        let tail = match self {
            Self::Edge => r"Microsoft\Edge\Application\msedge.exe",
            Self::Chrome => r"Google\Chrome\Application\chrome.exe",
        };
        ["ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"]
            .into_iter()
            .filter_map(std::env::var_os)
            .map(|dir| PathBuf::from(dir).join(tail))
            .find(|path| path.is_file())
    }

    /// 管理策略会盖过 `--user-data-dir`，浏览器就会打开别的目录
    pub fn directory_forced(self) -> bool {
        let key = match self {
            Self::Edge => r"SOFTWARE\Policies\Microsoft\Edge",
            Self::Chrome => r"SOFTWARE\Policies\Google\Chrome",
        };
        [Root::Machine, Root::User]
            .into_iter()
            .any(|root| matches!(read_text(root, key, "UserDataDir"), Ok(Some(_)) | Err(_)))
    }
}

/// 浏览器的时间上限。测试会改短，并加上信任模拟证书的参数
#[derive(Clone)]
pub struct Options {
    /// 额外的启动参数，只用于测试
    pub args: Vec<OsString>,
    /// 一次出口请求最多等多久，超时重试一次
    pub request: Duration,
    /// 从启动核对到交回结果最多等多久
    pub check: Duration,
    /// 正常关闭最多等多久，之后直接结束
    pub close: Duration,
    /// 等档案查到出口地区，用来选语言
    pub region: Duration,
    pub policy: Policy,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            args: vec![],
            request: Duration::from_secs(5),
            check: Duration::from_secs(20),
            close: Duration::from_secs(5),
            region: Duration::from_secs(5),
            policy: Policy::default(),
        }
    }
}

/// 核对和正式打开共用的参数，两次除了页面和窗口模式都一样
pub fn args(
    browser: Browser,
    dir: &Path,
    proxy_port: u16,
    extension: Option<&Path>,
) -> Vec<OsString> {
    let with = |name: &str, path: &Path| {
        let mut arg = OsString::from(name);
        arg.push(path);
        arg
    };
    let mut args = vec![
        with("--user-data-dir=", dir),
        format!("--proxy-server=http://127.0.0.1:{proxy_port}").into(),
        "--no-first-run".into(),
        "--no-default-browser-check".into(),
        // 关掉最后一个窗口后不留在后台
        "--disable-background-mode".into(),
        // 有代理时本来就不用 QUIC，禁用是防止扩展改掉代理后直接发 UDP
        "--disable-quic".into(),
    ];
    if browser == Browser::Edge {
        // Windows 登录了微软账号时，新目录一打开就会自动登录它
        args.push("--disable-features=msImplicitSignin".into());
    }
    if let Some(extension) = extension {
        args.push(with("--load-extension=", extension));
    }
    args
}

const EXTENSION: [(&str, &str); 2] = [
    ("manifest.json", include_str!("extension/manifest.json")),
    ("background.js", include_str!("extension/background.js")),
];

/// 把自带的扩展写到固定位置，内容没变就不动
pub fn write_extension(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    for (name, text) in EXTENSION {
        let file = dir.join(name);
        if fs::read_to_string(&file).ok().as_deref() != Some(text) {
            fs::write(file, text)?;
        }
    }
    Ok(())
}
