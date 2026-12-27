//! 用 npm 装的命令行工具：`cli/codex` 和 `cli/gemini` 排在 PATH 前面，再从这里找到用户原来的。

use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
};

use crate::{env::value, ssh::other_dirs};

/// 用户自己的：PATH 里除了 `skip` 之外的第一个，和要加在前面的参数。`main` 是它在 npm 目录里的脚本，
/// 直接用 node 启动，经过 cmd 会改坏带换行和引号的参数
pub fn find(name: &str, main: &str, path: &OsStr, skip: &Path) -> Option<(PathBuf, Vec<OsString>)> {
    let node = |dir: &Path| {
        let own = Some(dir.join("node.exe")).filter(|file| file.is_file());
        own.or_else(|| crate::ssh::find("node", path, skip))
    };
    other_dirs(path, skip).find_map(|dir| {
        let program = dir.join(format!("{name}.exe"));
        if program.is_file() {
            return Some((program, vec![]));
        }
        let script = dir.join(format!("{name}.cmd"));
        if !script.is_file() {
            return None;
        }
        let main = dir.join(main);
        match node(&dir).filter(|_| main.is_file()) {
            Some(node) => Some((node, vec![main.into()])),
            None => Some((script, vec![])),
        }
    })
}

/// 把 `dir` 放到 PATH 最前，已经有了就不再放
pub(crate) fn front(env: &mut Vec<(OsString, OsString)>, dir: &Path) {
    let old = value(env, "PATH").to_owned();
    if std::env::split_paths(&old).any(|item| item == dir) {
        return;
    }
    let mut front = dir.as_os_str().to_owned();
    front.push(";");
    front.push(old);
    env.retain(|(key, _)| !key.eq_ignore_ascii_case("PATH"));
    env.push(("PATH".into(), front));
}
