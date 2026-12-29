//! 每个 Gemini 账号有自己的一份数据，放在账号目录的 `.gemini` 里，和平时用户目录下的一样。
//! 终端里的 `agy` 和 Antigravity 都用它，但各登各的。用户目录下的 `.gemini` 不读也不改。

use std::{
    ffi::OsString,
    fs, io,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    ptr, slice,
};

use ioswitch_terminal::{agy, junction};
use windows_sys::{
    Win32::{
        System::Com::CoTaskMemFree,
        UI::Shell::{
            FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, KF_FLAG_DEFAULT,
            SHGetKnownFolderPath,
        },
    },
    core::GUID,
};

pub(crate) const FOLDER: &str = agy::FOLDER;
/// `agy` 的数据，在 `.gemini` 里
pub(crate) const AGY: &str = "antigravity-cli";
/// 登录文件。统一登录和以前的登录各用一个名字，最后一个是空的，标明用的是统一登录
const AGY_LOGIN: [&str; 3] = [
    "antigravity-oauth-token-unified",
    "antigravity-oauth-token",
    "antigravity-oauth-token-unified-session",
];
/// 开发工具默认把东西放在用户目录里。Antigravity 只认用户目录，换掉以后要把它们指回原来的，
/// 不然 `cargo` 会重新下载工具链，npm 读不到用户的配置。Git 和 SSH 不看这个变量，不用管
const TOOLS: [(&str, &str); 7] = [
    ("CARGO_HOME", ".cargo"),
    ("RUSTUP_HOME", ".rustup"),
    ("GOPATH", "go"),
    ("GRADLE_USER_HOME", ".gradle"),
    ("NUGET_PACKAGES", r".nuget\packages"),
    ("DOCKER_CONFIG", ".docker"),
    ("npm_config_userconfig", ".npmrc"),
];

/// `account` 是账号自己的目录
pub(crate) fn prepare(account: &Path) -> io::Result<()> {
    fs::create_dir_all(account.join(FOLDER))
}

/// 账号在哪里登录的，额度就问谁
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Login {
    Antigravity,
    Agy,
}

/// 两边都登录了算 Antigravity 的。只看登录文件在不在，不读内容
pub(crate) fn login(account: &Path) -> Option<Login> {
    const ANTIGRAVITY: [&str; 2] = [
        "jetski-standalone-oauth-token-unified",
        "jetski-standalone-oauth-token",
    ];
    let home = account.join(FOLDER);
    let any = |dir: &Path, names: &[&str]| names.iter().any(|name| dir.join(name).is_file());
    if any(&home, &ANTIGRAVITY) {
        Some(Login::Antigravity)
    } else {
        any(&home.join(AGY), &AGY_LOGIN[..2]).then_some(Login::Agy)
    }
}

/// 只看 `agy` 自己登录过没有
pub(crate) fn agy_signed_in(account: &Path) -> bool {
    let own = account.join(FOLDER).join(AGY);
    AGY_LOGIN[..2].iter().any(|name| own.join(name).is_file())
}

/// 在后台问 `agy` 时用的数据目录，只有登录是账号的。直接用账号的那份，会启动用户配的 MCP 程序，
/// 用户这时打开的 `agy` 还会接到后台的这个上，查完就断了
pub(crate) struct Lent(PathBuf);

impl Lent {
    /// 登录文件是硬链接过去的，不读内容
    pub fn new(account: &Path) -> io::Result<Self> {
        let home = account.join(FOLDER);
        let lent = Self(home.join(r"ioswitch\agy"));
        fs::create_dir_all(lent.0.join(AGY))?;
        lent.clear();
        for name in AGY_LOGIN {
            let login = home.join(AGY).join(name);
            if login.is_file() {
                fs::hard_link(login, lent.0.join(AGY).join(name))?;
            }
        }
        Ok(lent)
    }

    pub fn dir(&self) -> &Path {
        &self.0
    }

    /// 它启动好以后把端口和口令写在这里
    pub fn service(&self) -> PathBuf {
        self.0.join(AGY).join(r"daemon\cli-server.json")
    }

    fn clear(&self) {
        for name in AGY_LOGIN {
            let _ = fs::remove_file(self.0.join(AGY).join(name));
        }
        let _ = fs::remove_file(self.service());
    }
}

impl Drop for Lent {
    fn drop(&mut self) {
        self.clear();
    }
}

/// Antigravity 要多设的变量。它没有单独指定数据目录的办法，只能把用户目录换成账号的
pub(crate) fn desktop_vars(account: &Path) -> Vec<(String, String)> {
    let real = std::env::var_os("USERPROFILE").map(PathBuf::from);
    tools(real.as_deref(), |name| std::env::var_os(name).is_some())
        .into_iter()
        .chain([
            ("USERPROFILE".into(), account.to_string_lossy().into_owned()),
            (agy::FILES.into(), "true".into()),
        ])
        .collect()
}

/// Windows 按用户目录找桌面、文档和下载，换掉以后就找不到了：选项目文件夹时默认打开桌面，会报
/// 「位置不可用」。在账号目录里各留一个指向原来位置的链接。建不了也能用，只是还会报错
pub(crate) fn link_folders(account: &Path) {
    if let Some(user) = std::env::var_os("USERPROFILE") {
        link(account, Path::new(&user), &folders());
    }
}

/// 不在用户目录里的，例如搬到了别的盘，Windows 照样找得到
fn link(account: &Path, user: &Path, folders: &[PathBuf]) {
    for folder in folders {
        let own = folder.strip_prefix(user).ok();
        if let Some(own) = own.filter(|own| own.components().next().is_some()) {
            let _ = junction::point(&account.join(own), folder);
        }
    }
}

/// 用户的桌面、文档和下载，没有的不算
fn folders() -> Vec<PathBuf> {
    let known = [&FOLDERID_Desktop, &FOLDERID_Documents, &FOLDERID_Downloads];
    let find = |id: &GUID| {
        let mut text = ptr::null_mut();
        // SAFETY: 成功时得到以 0 结尾的字符串，成不成功都要释放
        unsafe {
            let code = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT as u32, ptr::null_mut(), &mut text);
            let path = (code == 0).then(|| {
                let size = (0..).take_while(|&at| *text.add(at) != 0).count();
                PathBuf::from(OsString::from_wide(slice::from_raw_parts(text, size)))
            });
            CoTaskMemFree(text.cast());
            path
        }
    };
    known.into_iter().filter_map(find).collect()
}

/// 用户自己设过的不动，没有的不用指
fn tools(user: Option<&Path>, set: impl Fn(&str) -> bool) -> Vec<(String, String)> {
    let found = TOOLS.iter().filter(|(name, _)| !set(name));
    found
        .filter_map(|(name, folder)| {
            let path = user?.join(folder);
            let text = path.to_string_lossy().into_owned();
            path.exists().then(|| ((*name).into(), text))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agy_login_is_lent_and_taken_back() {
        let account = std::env::temp_dir().join(format!("ioswitch-lent-{}", std::process::id()));
        let home = account.join(FOLDER);
        let own = home.join(AGY);
        fs::create_dir_all(&own).unwrap();
        // 退出登录后，标记可能还在
        fs::write(own.join(AGY_LOGIN[2]), "").unwrap();
        assert_eq!(login(&account), None);
        fs::write(own.join(AGY_LOGIN[0]), "登录").unwrap();
        assert_eq!(login(&account), Some(Login::Agy));

        let names = |dir: &Path| {
            let files = fs::read_dir(dir).unwrap().flatten();
            let mut names: Vec<_> = files.map(|file| file.file_name()).collect();
            names.sort();
            names
        };
        // 上次没来得及收回的
        let left = home.join(r"ioswitch\agy").join(AGY);
        fs::create_dir_all(&left).unwrap();
        fs::write(left.join(AGY_LOGIN[1]), "旧的").unwrap();
        let lent = Lent::new(&account).unwrap();
        assert!(lent.dir().starts_with(&home));
        assert_eq!(names(&left), names(&own));
        drop(lent);
        assert!(names(&left).is_empty());
        assert_eq!(names(&own).len(), 2, "把账号的登录删了");

        fs::write(home.join("jetski-standalone-oauth-token-unified"), "").unwrap();
        assert_eq!(login(&account), Some(Login::Antigravity));
        fs::remove_dir_all(account).unwrap();
    }

    #[test]
    fn tools_keep_using_the_real_user_folder() {
        let user = std::env::temp_dir().join(format!("ioswitch-tools-home-{}", std::process::id()));
        fs::create_dir_all(user.join(".cargo")).unwrap();
        fs::create_dir_all(user.join("go")).unwrap();
        fs::write(user.join(".npmrc"), "").unwrap();
        let text = |name: &str| user.join(name).to_string_lossy().into_owned();
        assert_eq!(
            tools(Some(&user), |name| name == "GOPATH"),
            [
                ("CARGO_HOME".into(), text(".cargo")),
                ("npm_config_userconfig".into(), text(".npmrc")),
            ]
        );
        assert!(tools(None, |_| false).is_empty());
        fs::remove_dir_all(user).unwrap();
    }

    /// 链接指向用户真的桌面，删账号时只能去掉链接
    #[test]
    fn folders_lead_to_the_real_ones_and_survive_removal() {
        let temp = std::env::temp_dir().join(format!("ioswitch-folders-{}", std::process::id()));
        let (user, account) = (temp.join("user"), temp.join("account"));
        let elsewhere = temp.join("elsewhere");
        let folders = [
            user.join("Desktop"),
            user.join("Documents"),
            user.join(r"OneDrive\下载"),
            elsewhere.clone(),
            user.clone(),
        ];
        for folder in &folders {
            fs::create_dir_all(folder).unwrap();
            fs::write(folder.join("mine.txt"), "").unwrap();
        }
        // 以前自己存进账号目录里的不动
        fs::create_dir_all(account.join("Documents")).unwrap();
        fs::write(account.join(r"Documents\old.txt"), "").unwrap();
        // 空的换成链接
        fs::create_dir_all(account.join("Desktop")).unwrap();
        for _ in 0..2 {
            link(&account, &user, &folders);
            assert!(account.join(r"Desktop\mine.txt").is_file());
            assert!(account.join(r"OneDrive\下载\mine.txt").is_file());
            assert!(!account.join(r"Documents\mine.txt").exists());
            assert!(account.join(r"Documents\old.txt").is_file());
            assert!(!account.join("elsewhere").exists());
        }
        ioswitch_terminal::erase::delete(&account).unwrap();
        assert!(!account.exists());
        for folder in &folders {
            assert!(folder.join("mine.txt").is_file(), "删到用户的文件了");
        }
        fs::remove_dir_all(temp).unwrap();
    }

    /// 选文件夹的窗口默认打开桌面，也是这样找的
    #[test]
    fn windows_finds_the_desktop_of_an_account() {
        let temp = std::env::temp_dir().join(format!("ioswitch-desktop-{}", std::process::id()));
        let (user, account) = (temp.join("user"), temp.join("account"));
        let real = user.join("Desktop");
        fs::create_dir_all(&real).unwrap();
        fs::create_dir_all(&account).unwrap();
        let desktop = || {
            let out = std::process::Command::new("powershell.exe")
                .args(["-NoProfile", "-NonInteractive", "-Command"])
                .arg("[Environment]::GetFolderPath('Desktop').Replace($env:USERPROFILE, '')")
                .env("USERPROFILE", &account)
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };
        assert_eq!(desktop(), "");
        link(&account, &user, &[real]);
        assert_eq!(desktop(), r"\Desktop");
        fs::remove_dir_all(temp).unwrap();
    }
}
