//! 终端里再启动的 Windows PowerShell 5.1，例如 `powershell -c "irm … | iex"`。
//!
//! 它不读代理变量，只有 IOSwitch 自己打开的那个窗口能在启动脚本里设好。其余的靠 `cli/powershell`
//! 里的模块：放到 `PSModulePath` 最前面，第一次用到 `irm`、`New-Object` 这些命令时自动加载，
//! 在进程里设好代理。用完整路径启动的、`-File` 和 `-NoProfile` 都有效，执行策略也不拦。
//!
//! 不要改成在 PATH 里放一个 `powershell.exe`：安全软件会当成伪装系统程序，用完整路径启动的也管不到。

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

use crate::env::value;

/// 文件夹和里面的文件都要叫这个名字，PowerShell 才认
pub const MODULE: &str = "IOSwitch";
const VARIABLE: &str = "PSModulePath";

/// `cli/powershell`，和 `cli/ssh` 放在一起
pub fn dir(ssh: &Path) -> PathBuf {
    ssh.with_file_name("powershell")
}

/// 两个文件都在才接上。只剩一个时 PowerShell 认得出模块却加载不了，`New-Object` 会整个用不了
fn complete(dir: &Path) -> bool {
    ["psd1", "dll"].iter().all(|kind| {
        let file = dir.join(MODULE).join(MODULE).with_extension(kind);
        file.metadata().is_ok_and(|data| data.len() > 0)
    })
}

/// 在构造好的环境上接上 `dir`，排在系统自己的模块前面
pub fn attach(env: &mut Vec<(OsString, OsString)>, dir: &Path) {
    // 没有这个变量时不能只写自己的，PowerShell 就找不到系统的模块了。正常的 Windows 都有
    let old = value(env, VARIABLE).to_owned();
    if old.is_empty() || !complete(dir) {
        return;
    }
    let rest = std::env::split_paths(&old).filter(|item| item != dir);
    let Ok(all) = std::env::join_paths(std::iter::once(dir.to_owned()).chain(rest)) else {
        return;
    };
    env.retain(|(key, _)| !key.eq_ignore_ascii_case(VARIABLE));
    env.push((VARIABLE.into(), all));
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn the_module_goes_first_only_when_complete() {
        let root = std::env::temp_dir().join(format!("ioswitch-ps5-{}", std::process::id()));
        let own = dir(&root.join("ssh"));
        let module = own.join(MODULE);
        fs::create_dir_all(&module).unwrap();
        let attached = |path: &str| {
            let mut env = vec![("psmodulepath".into(), OsString::from(path))];
            attach(&mut env, &own);
            assert_eq!(env.len(), 1);
            env.remove(0).1.into_string().unwrap()
        };
        let both = format!(r"{};C:\a;C:\b", own.display());

        fs::write(module.join("IOSwitch.psd1"), "x").unwrap();
        assert_eq!(attached(r"C:\a;C:\b"), r"C:\a;C:\b");
        fs::write(module.join("IOSwitch.dll"), "").unwrap();
        assert_eq!(attached(r"C:\a;C:\b"), r"C:\a;C:\b");
        fs::write(module.join("IOSwitch.dll"), "x").unwrap();
        assert_eq!(attached(r"C:\a;C:\b"), both);
        // 终端里再开一层不重复，别的排到前面了就换回来
        assert_eq!(attached(&both), both);
        assert_eq!(attached(&format!(r"C:\a;{};C:\b", own.display())), both);

        let mut env = vec![];
        attach(&mut env, &own);
        assert!(env.is_empty());
        let _ = fs::remove_dir_all(root);
    }
}
