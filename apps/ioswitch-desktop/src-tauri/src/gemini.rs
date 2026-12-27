//! 每个 Gemini 账号有自己的一份数据，放在账号目录的 `.gemini` 里，和平时用户目录下的一样。
//! 终端里的 `agy` 和 Antigravity 都用它，但各登各的。用户目录下的 `.gemini` 不读也不改。

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use ioswitch_terminal::agy;

use crate::{
    accounts::Platform,
    app::{Core, lock},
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

impl Core {
    /// 这个档案的终端里 `agy` 用哪个账号的目录。没有默认账号时放在一个文件下面，谁也建不出来，
    /// 不会冒出一份不属于任何账号的数据
    pub fn agy_home(&self, profile: &str) -> PathBuf {
        let _data = self.use_web_data();
        let _codex = self.use_codex();
        let (id, root) = {
            let inner = lock(&self.inner);
            let account = inner
                .saved
                .find(profile)
                .ok()
                .and_then(|profile| profile.cli_account(Platform::Gemini));
            let Some(account) = account else {
                return self.profiles_file.join("no-default-gemini-account");
            };
            (account.id.clone(), self.browsers_root(&inner.saved))
        };
        let home = root.join(id);
        // 硬盘没插或建不了时目录不存在，敲 `agy` 时会说没有账号，别的命令照常用
        if self.ready_browsers_dir().is_ok() {
            let _ = prepare(&home);
        }
        home
    }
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
}
