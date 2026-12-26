//! 账号网页版用的浏览器：找程序、准备数据目录、启动参数和核对页。
//! 启动、登记和关闭在 `network/browser.rs`，这里不碰会话和内核。

pub mod check;
pub mod files;
mod icons;
pub mod locale;
pub mod window;

use std::{
    ffi::{OsStr, OsString},
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

use ioswitch_terminal::webrtc::{Policy, Root, VALUE, read_text};
use serde::{Deserialize, Serialize};

use crate::network::WEB_HOST;
use files::UserData;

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

    /// 程序的文件名。受管的浏览器进程也按它认
    pub fn file(self) -> &'static str {
        match self {
            Self::Edge => "msedge.exe",
            Self::Chrome => "chrome.exe",
        }
    }

    /// 没选过时用的程序：找到的第一个，正式版优先
    pub fn find(self) -> Option<PathBuf> {
        let found = self.versions().into_iter().next();
        found.map(|version| version.program)
    }

    /// 电脑上装了的几个版本，正式版在前
    pub fn versions(self) -> Vec<Version> {
        let roots = ["ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"]
            .into_iter()
            .filter_map(std::env::var_os)
            .map(PathBuf::from)
            .collect::<Vec<_>>();
        self.versions_in(&roots)
    }

    fn versions_in(self, roots: &[PathBuf]) -> Vec<Version> {
        let vendor = match self {
            Self::Edge => r"Microsoft\Edge",
            Self::Chrome => r"Google\Chrome",
        };
        let mut found: Vec<Version> = vec![];
        for (suffix, channel) in [
            ("", ""),
            (" Beta", " Beta"),
            (" Dev", " Dev"),
            (" SxS", " Canary"),
        ] {
            for root in roots {
                let program = root
                    .join(format!("{vendor}{suffix}"))
                    .join("Application")
                    .join(self.file());
                // 32 位和 64 位的程序目录在有的系统上是同一个
                if program.is_file() && found.iter().all(|version| version.program != program) {
                    found.push(Version {
                        name: format!("{}{channel}", self.name()),
                        program,
                    });
                }
            }
        }
        found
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

/// 电脑上装了的一个浏览器版本
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Version {
    /// 例如 Edge、Edge Beta
    pub name: String,
    pub program: PathBuf,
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

/// Edge 要关掉的功能。同一个参数写两次只认最后一个，所以放在一起
const EDGE_OFF: [&str; 4] = [
    // Windows 登录了微软账号时，新目录一打开就会自动登录它
    "msImplicitSignin",
    // Windows 登录了微软账号时，Edge 每次启动都用微软的登录库 OneAuth 取它的资料。
    // OneAuth 自己联网，不认代理参数，会把本机的真实 IP 告诉微软。两个都关才不加载它
    "msOneAuthWAM",
    "msForceOneAuthWAM",
    // 微软在线逐步打开它，各个目录先后不一。打开后没开开发者模式就停用自带的 WebRTC 扩展，换位置也没用
    "msTieUnpackedExtensionsToDevMode",
];

/// 核对和正式打开共用的参数，两次除了页面和窗口模式都一样
pub fn args(
    data: &UserData,
    proxy_port: u16,
    extension: Option<&Path>,
    webrtc: bool,
) -> Vec<OsString> {
    let with = |name: &str, value: &OsStr| {
        let mut arg = OsString::from(name);
        arg.push(value);
        arg
    };
    let mut args = vec![
        with("--user-data-dir=", data.dir().as_os_str()),
        format!("--profile-directory={}", data.user()).into(),
        format!("--proxy-server=http://{WEB_HOST}:{proxy_port}").into(),
        "--no-first-run".into(),
        "--no-default-browser-check".into(),
        // 关掉最后一个窗口后不留在后台
        "--disable-background-mode".into(),
        // 有代理时本来就不用 QUIC，禁用是防止扩展改掉代理后直接发 UDP
        "--disable-quic".into(),
    ];
    if data.browser() == Browser::Edge {
        args.push(format!("--disable-features={}", EDGE_OFF.join(",")).into());
    }
    if webrtc {
        // Edge 的扩展会被用户或 Edge 停用，Chrome 的系统策略会被删掉，这个参数在它们失效时兜底
        args.push(format!("--webrtc-ip-handling-policy={VALUE}").into());
    }
    if let Some(extension) = extension {
        args.push(with("--load-extension=", extension.as_os_str()));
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

#[cfg(test)]
mod tests {
    use super::*;

    /// 同一个参数写两次时浏览器只认最后一个，所以只能有一个
    #[test]
    fn edge_turns_off_features_in_one_switch() {
        let off = |browser| {
            let args = args(&UserData::new(Path::new("data"), browser), 7890, None, true);
            let args = args.iter().map(|arg| arg.to_string_lossy().into_owned());
            args.filter(|arg| arg.starts_with("--disable-features"))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            off(Browser::Edge),
            [
                "--disable-features=msImplicitSignin,msOneAuthWAM,msForceOneAuthWAM,\
                 msTieUnpackedExtensionsToDevMode"
            ]
        );
        assert!(off(Browser::Chrome).is_empty());
    }

    #[test]
    fn webrtc_switch_backs_up_both_browsers() {
        let guarded = |browser, webrtc| {
            args(
                &UserData::new(Path::new("data"), browser),
                7890,
                None,
                webrtc,
            )
            .contains(&"--webrtc-ip-handling-policy=disable_non_proxied_udp".into())
        };
        for browser in Browser::ALL {
            assert!(guarded(browser, true) && !guarded(browser, false));
        }
    }

    #[test]
    fn every_installed_version_is_listed_once() {
        let dir = std::env::temp_dir().join(format!("ioswitch-versions-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (all, user) = (dir.join("all"), dir.join("user"));
        let install = |root: &Path, folder: &str, file: &str| {
            let app = root.join(folder).join("Application");
            fs::create_dir_all(&app).unwrap();
            fs::write(app.join(file), "").unwrap();
        };
        install(&user, r"Google\Chrome SxS", "chrome.exe");
        install(&user, r"Google\Chrome", "chrome.exe");
        install(&all, r"Google\Chrome Beta", "chrome.exe");
        install(&all, r"Google\Chrome", "chrome.exe");
        let roots = [all.clone(), all.clone(), user.clone()];
        let names: Vec<_> = Browser::Chrome
            .versions_in(&roots)
            .into_iter()
            .map(|version| (version.name, version.program.starts_with(&user)))
            .collect();
        // 正式版在前。装了两份的都列，同一个目录只列一次
        let expected = [
            ("Chrome", false),
            ("Chrome", true),
            ("Chrome Beta", false),
            ("Chrome Canary", true),
        ];
        assert_eq!(names, expected.map(|(name, own)| (name.to_owned(), own)));
        assert!(Browser::Edge.versions_in(&roots).is_empty());
        fs::remove_dir_all(dir).unwrap();
    }
}
