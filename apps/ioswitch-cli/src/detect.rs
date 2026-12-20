//! 找出发起命令的 Shell：看实际的父进程是 PowerShell、Cmd 还是 Git Bash

use std::path::{Path, PathBuf};

use ioswitch_terminal::{process, protocol::Shell};

pub struct Detected {
    pub shell: Shell,
    pub program: PathBuf,
    /// 没认出来，改用 Cmd
    pub guessed: bool,
}

pub fn kind(image: &Path) -> Option<Shell> {
    let name = image.file_name()?.to_string_lossy().to_lowercase();
    match name.as_str() {
        "pwsh.exe" | "powershell.exe" => Some(Shell::PowerShell),
        "cmd.exe" => Some(Shell::Cmd),
        "bash.exe" | "sh.exe" => Some(Shell::Bash),
        _ => None,
    }
}

/// 商店版 PowerShell 的实际文件在 WindowsApps 包目录里，只能经执行别名启动
fn launchable(image: PathBuf) -> PathBuf {
    let packaged = image
        .to_string_lossy()
        .to_lowercase()
        .contains(r"\program files\windowsapps\");
    if packaged
        && let Some(name) = image.file_name()
        && let Some(local) = std::env::var_os("LOCALAPPDATA")
    {
        let alias = PathBuf::from(local)
            .join(r"Microsoft\WindowsApps")
            .join(name);
        if std::fs::symlink_metadata(&alias).is_ok() {
            return alias;
        }
    }
    image
}

pub fn parent_shell() -> Detected {
    let found = process::parent_of(std::process::id())
        .ok()
        .flatten()
        .and_then(|pid| process::Process::open_query(pid).ok())
        .and_then(|parent| parent.image().ok())
        .and_then(|image| kind(&image).map(|shell| (shell, launchable(image))));
    match found {
        Some((shell, program)) => Detected {
            shell,
            program,
            guessed: false,
        },
        None => Detected {
            shell: Shell::Cmd,
            program: std::env::var_os("ComSpec")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(r"C:\Windows\System32\cmd.exe")),
            guessed: true,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_shells() {
        assert_eq!(kind(Path::new(r"C:\x\PWSH.EXE")), Some(Shell::PowerShell));
        assert_eq!(
            kind(Path::new(
                r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"
            )),
            Some(Shell::PowerShell)
        );
        assert_eq!(
            kind(Path::new(r"C:\Windows\System32\cmd.exe")),
            Some(Shell::Cmd)
        );
        assert_eq!(
            kind(Path::new(r"C:\Program Files\Git\usr\bin\bash.exe")),
            Some(Shell::Bash)
        );
        assert_eq!(kind(Path::new(r"C:\node.exe")), None);
    }
}
