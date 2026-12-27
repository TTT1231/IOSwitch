//! 每个 Gemini 账号有自己的一份数据，放在账号目录的 `.gemini` 里，和平时用户目录下的一样。
//! 终端里的 `gemini` 和 Antigravity 都用它，但各登各的。用户目录下的 `.gemini` 不读也不改。

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use ioswitch_terminal::gemini;
use serde_json::Value;

use crate::{
    accounts::Platform,
    app::{Core, lock},
};

pub(crate) const FOLDER: &str = ".gemini";
/// Antigravity 的登录默认存在 Windows 凭据管理器里，不分目录，几个账号会互相覆盖
const TOKEN_FILES: &str = "AGY_CLI_FORCE_FILE_TOKEN_STORAGE";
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

/// Antigravity 登录了没有。只看登录文件在不在，不读内容。统一登录和以前的登录各用一个名字
pub(crate) fn antigravity_signed_in(account: &Path) -> bool {
    const LOGIN: [&str; 2] = [
        "jetski-standalone-oauth-token-unified",
        "jetski-standalone-oauth-token",
    ];
    let home = account.join(FOLDER);
    LOGIN.iter().any(|name| home.join(name).is_file())
}

/// 终端里的 `gemini` 登录了没有，登录了就给出邮箱。登录文件只看在不在，邮箱它另外记了一份。
/// 用密钥登录的没有邮箱
pub(crate) fn cli_signed_in(account: &Path) -> Option<Option<String>> {
    let home = account.join(FOLDER);
    let read = |name: &str| -> Value {
        let text = fs::read(home.join(name)).unwrap_or_default();
        serde_json::from_slice(&text).unwrap_or_default()
    };
    if home.join("oauth_creds.json").is_file() {
        let email = read("google_accounts.json")["active"]
            .as_str()
            .map(Into::into);
        return Some(email);
    }
    // 这个文件里也放 MCP 的登录，要看选的是不是密钥
    let key = home.join("gemini-credentials.json").is_file()
        && read("settings.json")["security"]["auth"]["selectedType"] == "gemini-api-key";
    key.then_some(None)
}

/// Antigravity 要多设的变量。它没有单独指定数据目录的办法，只能把用户目录换成账号的
pub(crate) fn desktop_vars(account: &Path) -> Vec<(String, String)> {
    let real = std::env::var_os("USERPROFILE").map(PathBuf::from);
    tools(real.as_deref(), |name| std::env::var_os(name).is_some())
        .into_iter()
        .chain(gemini::vars(account))
        .chain([
            ("USERPROFILE".into(), account.to_string_lossy().into_owned()),
            (TOKEN_FILES.into(), "true".into()),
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
    /// 这个档案的终端用的 `GEMINI_CLI_HOME`。没有默认账号时放在一个文件下面，谁也建不出来，
    /// 不会冒出一份不属于任何账号的数据
    pub fn gemini_home(&self, profile: &str) -> PathBuf {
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
        // 硬盘没插或建不了时目录不存在，敲 `gemini` 时会说没有账号，别的命令照常用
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
