//! 终端里的 `gemini` 用默认 CLI 账号的数据，由 `GEMINI_CLI_HOME` 指过去。没有默认账号时它照样能打开，
//! 只报一堆看不懂的错，所以把 `cli/gemini` 放到 PATH 前面，先看账号还在不在，再启动用户原来的。

use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
};

use crate::{env::value, npm};

pub const NAME: &str = "gemini";
/// 它在这个目录里建 `.gemini`
pub const HOME: &str = "GEMINI_CLI_HOME";
/// 登录默认存在 Windows 凭据管理器里，不分目录，几个账号会共用。设了就存在账号自己的目录里
pub const FILES: &str = "GEMINI_FORCE_FILE_STORAGE";

/// `cli/gemini`，和 ioswitch.exe 放在一起
pub fn dir(cli: &Path) -> PathBuf {
    cli.with_file_name(NAME)
}

/// 用 `home` 里的数据要设的变量
pub fn vars(home: &Path) -> [(String, String); 2] {
    [
        (HOME.into(), home.to_string_lossy().into_owned()),
        (FILES.into(), "true".into()),
    ]
}

/// 用户自己的 gemini 和要加在前面的参数
pub fn find(path: &OsStr, skip: &Path) -> Option<(PathBuf, Vec<OsString>)> {
    const MAIN: &str = r"node_modules\@google\gemini-cli\bundle\gemini.js";
    npm::find(NAME, MAIN, path, skip)
}

/// 指定了账号的目录，它却不在：没有默认账号，或者账号已经删了
pub fn homeless(home: Option<&OsStr>) -> bool {
    home.is_some_and(|home| !home.is_empty() && !Path::new(home).is_dir())
}

/// 装了 Gemini CLI 才放
pub fn attach(env: &mut Vec<(OsString, OsString)>, dir: &Path) {
    if dir.join("gemini.exe").is_file() && find(value(env, "PATH"), dir).is_some() {
        npm::front(env, dir);
    }
}
