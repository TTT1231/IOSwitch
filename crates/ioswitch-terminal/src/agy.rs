//! 终端里的 `agy` 用默认 CLI 账号的数据。它只能用参数指定数据目录，由 `cli/agy` 加上参数，
//! 再启动用户原来的。

use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
};

use crate::ssh;

pub const NAME: &str = "agy";
/// 登录默认存在 Windows 凭据管理器里，不分目录，几个账号会互相覆盖。设了就存在账号自己的目录里
pub const FILES: &str = "AGY_CLI_FORCE_FILE_TOKEN_STORAGE";
/// 账号目录里放数据的
pub const FOLDER: &str = ".gemini";

/// 指定数据目录的参数。官方文档没有写，要是以后没了，`agy` 会报错，不会用错账号
pub const DATA: &str = "--gemini_dir=";

/// `cli/agy`，和 ioswitch.exe 放在一起
pub fn dir(cli: &Path) -> PathBuf {
    cli.with_file_name(NAME)
}

/// 用 `dir` 里的数据，要放在子命令前面
pub fn data(dir: &Path) -> OsString {
    let mut arg = OsString::from(DATA);
    arg.push(dir);
    arg
}

/// 用户自己的 agy。IOSwitch 开着时才装的不在 PATH 里，再看默认的安装位置
pub fn find(path: &OsStr, local: &OsStr, skip: &Path) -> Option<PathBuf> {
    ssh::find(NAME, path, skip).or_else(|| {
        let usual = Path::new(local).join(r"agy\bin\agy.exe");
        (usual.is_absolute() && usual.is_file()).then_some(usual)
    })
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn agy_is_found_even_before_it_is_in_the_path() {
        let root = std::env::temp_dir().join(format!("ioswitch-agy-path-{}", std::process::id()));
        let [own, other, local] = ["own", "other", "local"].map(|name| root.join(name));
        let file = |path: &Path| {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "").unwrap();
        };
        file(&own.join("agy.exe"));
        fs::create_dir_all(&other).unwrap();
        let path = std::env::join_paths([&own, &other]).unwrap();
        let found = || find(&path, local.as_os_str(), &own);
        assert_eq!(found(), None, "把自己当成了用户装的");
        let usual = local.join(r"agy\bin\agy.exe");
        file(&usual);
        assert_eq!(found(), Some(usual));
        file(&other.join("agy.exe"));
        assert_eq!(found(), Some(other.join("agy.exe")), "PATH 里的优先");
        fs::remove_dir_all(root).unwrap();
    }
}
