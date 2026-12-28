//! 用 npm 装的命令行工具：`cli/codex` 排在 PATH 前面，再从这里找到用户原来的。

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
        // 微软商店装的是一种特殊的链接，不能用 `is_file` 查
        if program.is_file() || (store(&dir) && program.symlink_metadata().is_ok()) {
            return Some((program, vec![]));
        }
        let script = dir.join(format!("{name}.cmd"));
        if !script.is_file() {
            return None;
        }
        let usual = Some(dir.join(main)).filter(|main| main.is_file());
        let Some(main) = usual.or_else(|| target(&script, main)) else {
            return Some((script, vec![]));
        };
        match node(&dir) {
            Some(node) => Some((node, vec![main.into()])),
            None => Some((script, vec![])),
        }
    })
}

/// pnpm 和 yarn 装在别的文件夹里，位置写在脚本中：`"%~dp0\global\5\node_modules\…"`
fn target(script: &Path, main: &str) -> Option<PathBuf> {
    let text = std::fs::read_to_string(script).ok()?;
    let main = main.rsplit('\\').next()?;
    let dir = script.parent()?;
    text.split('"').find_map(|part| {
        let rest = ["%~dp0", "%dp0%"]
            .iter()
            .find_map(|start| part.strip_prefix(start))?;
        let path = dir.join(rest.trim_start_matches('\\'));
        (path.ends_with(main) && path.is_file()).then_some(path)
    })
}

/// 微软商店装的程序放在这里
pub(crate) fn store(dir: &Path) -> bool {
    dir.components()
        .any(|part| part.as_os_str().eq_ignore_ascii_case("WindowsApps"))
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
