//! 受管终端在哪种窗口里打开：电脑上装了哪些、默认用哪个、启动参数。

use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

use ioswitch_terminal::webrtc::{Root, read_text};
use serde::{Deserialize, Serialize};

use crate::{app::ShellId, badge, network::Host};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Window {
    WindowsTerminal,
    Wezterm,
    Alacritty,
    /// Git for Windows 自带的 mintty，用户平时叫它 Git Bash，只给 Bash 用
    Mintty,
    /// 系统的控制台窗口，每台 Windows 都有
    Console,
    /// 用户自己选的终端程序
    Custom,
}

impl Window {
    pub fn name(self) -> &'static str {
        match self {
            Self::WindowsTerminal => "Windows Terminal",
            Self::Wezterm => "WezTerm",
            Self::Alacritty => "Alacritty",
            Self::Mintty => "Git Bash",
            Self::Console => "控制台窗口",
            Self::Custom => "其他",
        }
    }
}

/// 电脑上找到的一种窗口
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub window: Window,
    /// 控制台窗口由系统提供，没有程序
    pub program: Option<PathBuf>,
}

/// 要单独安装的窗口可能在哪。安装目录是固定的几个，PATH 里的在新建时找好：
/// 里面可能有连不上的网络盘，新建要放在后台
pub struct Finder {
    /// 顺序就是默认顺序
    places: Vec<(Window, Vec<PathBuf>)>,
}

impl Finder {
    pub fn new() -> Self {
        Self::with(
            |name| std::env::var_os(name).map(PathBuf::from),
            &current_path(),
        )
    }

    fn with(dir: impl Fn(&str) -> Option<PathBuf>, path: &[PathBuf]) -> Self {
        let scoop = dir("SCOOP").or_else(|| Some(dir("USERPROFILE")?.join("scoop")));
        let places = [
            // 商店版和系统自带的是应用执行别名
            (
                Window::WindowsTerminal,
                "wt.exe",
                "LOCALAPPDATA",
                r"Microsoft\WindowsApps",
                "windows-terminal",
            ),
            (
                Window::Wezterm,
                "wezterm-gui.exe",
                "ProgramFiles",
                "WezTerm",
                "wezterm",
            ),
            (
                Window::Alacritty,
                "alacritty.exe",
                "ProgramFiles",
                "Alacritty",
                "alacritty",
            ),
        ]
        .map(|(window, file, root, folder, package)| {
            let installed = dir(root).map(|root| root.join(folder));
            let portable = scoop
                .as_ref()
                .map(|scoop| scoop.join("apps").join(package).join("current"));
            let on_path = path
                .iter()
                // 相对路径会跟着当前目录变，不能认
                .filter(|dir| dir.is_absolute())
                .find(|dir| exists(&dir.join(file)));
            let programs = installed
                .into_iter()
                .chain(portable)
                .chain(on_path.cloned())
                .map(|dir| dir.join(file))
                .collect();
            (window, programs)
        });
        Self {
            places: places.into(),
        }
    }

    /// 这种 Shell 能用的窗口，按默认顺序。控制台窗口一直都在，所以不会为空
    pub fn windows(&self, shell: ShellId, program: Option<&Path>) -> Vec<Found> {
        let mut found: Vec<Found> = self
            .places
            .iter()
            .filter_map(|(window, programs)| {
                Some(Found {
                    window: *window,
                    program: Some(programs.iter().find(|program| exists(program))?.clone()),
                })
            })
            .collect();
        if shell == ShellId::GitBash
            && let Some(program) = program.and_then(mintty)
        {
            found.push(Found {
                window: Window::Mintty,
                program: Some(program),
            });
        }
        found.push(Found {
            window: Window::Console,
            program: None,
        });
        found
    }
}

impl Default for Finder {
    fn default() -> Self {
        Self::new()
    }
}

/// 现在的 PATH。自己的环境变量停在启动那一刻，之后加进去的目录要从注册表读
fn current_path() -> Vec<PathBuf> {
    let own = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs: Vec<PathBuf> = std::env::split_paths(&own).collect();
    for (root, key) in [
        (
            Root::Machine,
            r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
        ),
        (Root::User, "Environment"),
    ] {
        // 读不到就只用自己的
        let saved = read_text(root, key, "Path").ok().flatten();
        dirs.extend(std::env::split_paths(&saved.unwrap_or_default()));
    }
    // 大部分目录两边都有，连不上的网络盘不要等两次
    let mut seen = HashSet::new();
    dirs.retain(|dir| seen.insert(dir.as_os_str().to_ascii_lowercase()));
    dirs
}

/// 应用执行别名不能当普通文件读，只核对它存在
pub fn exists(program: &Path) -> bool {
    fs::symlink_metadata(program).is_ok()
}

/// Git Bash 可能是安装目录下的 `bin\bash.exe`、`usr\bin\bash.exe` 或 `git-bash.exe`
fn mintty(bash: &Path) -> Option<PathBuf> {
    bash.ancestors()
        .skip(1)
        .take(3)
        .map(|root| root.join(r"usr\bin\mintty.exe"))
        .find(|program| program.is_file())
}

/// 选过的窗口还在就用它，没选过或不在了就用排在最前面的
pub fn choose(mut found: Vec<Found>, chosen: Option<Window>) -> Found {
    let at = found
        .iter()
        .position(|item| Some(item.window) == chosen)
        .unwrap_or(0);
    found.swap_remove(at)
}

/// Alacritty 默认用 `cmd /c start` 打开点击的链接，网址在第一个 `&` 处就断了，登录链接打不开。
/// 换成系统的打开方式，其余和默认一样。用户自己配过的排在它前面，照用户的来
const ALACRITTY_LINKS: &str = r#"hints.enabled=[{command={program="rundll32",args=["url.dll,FileProtocolHandler"]},hyperlinks=true,post_processing=true,persist=false,mouse={enabled=true},binding={key="O",mods="Control|Shift"},regex='(mailto:|file:|https?://|ftp://)[^\x00-\x1F\x7F-\x9F<>"\s{-}\^⟨⟩`\\]+'}]"#;

/// 打开这种窗口的程序和参数，控制台窗口不需要。`custom` 是选“其他”时用户填的参数
pub fn host(
    found: Found,
    shell: ShellId,
    program: &Path,
    node: Option<&str>,
    custom: &str,
) -> Option<Host> {
    let title = title(shell, node);
    let args = match found.window {
        Window::WindowsTerminal => windows_terminal_args(shell, program, &title),
        // 不加这个参数会交给已经开着的 WezTerm，进到它的窗口里
        Window::Wezterm => strings(&["start", "--always-new-process", "--", Host::COMMAND]),
        // 固定标题要两个参数一起用，只给标题的话 shell 照样能改
        Window::Alacritty => strings(&[
            "-o",
            "window.dynamic_title=false",
            "-o",
            ALACRITTY_LINKS,
            "--title",
            &title,
            "-e",
            Host::COMMAND,
        ]),
        Window::Mintty => strings(&["-T", &title, Host::COMMAND]),
        Window::Console => vec![],
        Window::Custom => split_args(custom),
    };
    Some(Host {
        program: found.program?,
        args,
    })
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).into()).collect()
}

/// 标题带上节点名，和自己新开的终端区分开
fn title(shell: ShellId, node: Option<&str>) -> String {
    match node.map(badge::title).filter(|node| !node.is_empty()) {
        Some(node) => format!("{} {node}", shell.title()),
        None => shell.title().into(),
    }
}

/// 带上 Windows Terminal 自带的配置，标签页才有对应的图标和配色；
/// 用户删掉了这个配置时 Windows Terminal 会改用默认配置，照样能打开
fn windows_terminal_args(shell: ShellId, program: &Path, title: &str) -> Vec<String> {
    let name = program
        .file_name()
        .map(|name| name.to_string_lossy().to_lowercase());
    let profile = match (shell, name.as_deref()) {
        (ShellId::Powershell, Some("pwsh.exe")) => Some("{574e775e-4f2a-5b96-ac1e-a2962a402336}"),
        (ShellId::Powershell, Some("powershell.exe")) => {
            Some("{61c54bbd-c2c6-5271-96e7-009a87ff44bf}")
        }
        (ShellId::Cmd, Some("cmd.exe")) => Some("{0caa0dad-35be-5f56-a8ff-afceeeaa6101}"),
        // Git for Windows 安装时加的配置
        (ShellId::GitBash, Some("bash.exe")) => Some("{2ece5bfe-50ed-5f3a-ab87-5cd4baafed2b}"),
        _ => None,
    };
    let mut args = vec!["-w", "new"];
    if let Some(profile) = profile {
        args.extend(["-p", profile]);
    }
    // shell 的提示符会改写标题，例如 Git Bash 改成当前目录，固定用终端名
    args.extend([
        "--title",
        title,
        "--suppressApplicationTitle",
        "--",
        Host::COMMAND,
    ]);
    strings(&args)
}

/// 按空格分开参数，双引号里的空格不分
fn split_args(text: &str) -> Vec<String> {
    let mut args = vec![];
    let mut current = String::new();
    let mut quoted = false;
    let mut started = false;
    for char in text.chars() {
        match char {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            char if char.is_whitespace() && !quoted => {
                if started {
                    args.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            char => {
                current.push(char);
                started = true;
            }
        }
    }
    if started {
        args.push(current);
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 假装装了这些程序的电脑，用完删掉
    struct Computer(PathBuf);

    impl Computer {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("ioswitch-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            Self(root)
        }

        fn install(&self, file: &str) -> PathBuf {
            let path = self.0.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, "").unwrap();
            path
        }

        fn finder(&self, path: &[PathBuf]) -> Finder {
            let dir = |name: &str| (name != "SCOOP").then(|| self.0.join(name));
            Finder::with(dir, path)
        }
    }

    impl Drop for Computer {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const WT: &str = r"LOCALAPPDATA\Microsoft\WindowsApps\wt.exe";
    const WEZTERM: &str = r"ProgramFiles\WezTerm\wezterm-gui.exe";

    fn names(found: &[Found]) -> Vec<Window> {
        found.iter().map(|item| item.window).collect()
    }

    #[test]
    fn windows_follow_what_is_installed() {
        let computer = Computer::new("windows");
        let finder = computer.finder(&[]);
        let windows = || names(&finder.windows(ShellId::Cmd, None));
        // 什么都没装也有控制台窗口
        assert_eq!(windows(), [Window::Console]);
        // 装在固定目录里的马上能看到，先装的不影响顺序
        let wezterm = computer.install(WEZTERM);
        assert_eq!(windows(), [Window::Wezterm, Window::Console]);
        computer.install(r"ProgramFiles\Alacritty\alacritty.exe");
        computer.install(WT);
        assert_eq!(
            windows(),
            [
                Window::WindowsTerminal,
                Window::Wezterm,
                Window::Alacritty,
                Window::Console
            ]
        );
        fs::remove_file(wezterm).unwrap();
        assert_eq!(
            windows(),
            [Window::WindowsTerminal, Window::Alacritty, Window::Console]
        );
    }

    #[test]
    fn portable_windows_are_found() {
        let computer = Computer::new("portable");
        let scoop = computer.install(r"USERPROFILE\scoop\apps\windows-terminal\current\wt.exe");
        let on_path = computer.install(r"tools\alacritty.exe");
        let finder = computer.finder(&[PathBuf::from("."), computer.0.join("tools")]);
        let found = finder.windows(ShellId::Powershell, None);
        assert_eq!(
            found
                .iter()
                .filter_map(|item| item.program.clone())
                .collect::<Vec<_>>(),
            [scoop, on_path.clone()]
        );
        // PATH 里找到过的卸载后也不再列出
        fs::remove_file(on_path).unwrap();
        assert_eq!(
            names(&finder.windows(ShellId::Powershell, None)),
            [Window::WindowsTerminal, Window::Console]
        );
    }

    /// 运行期间加进 PATH 的目录只在注册表里，自己的环境变量里没有
    #[test]
    fn path_is_read_from_the_registry() {
        let saved = read_text(Root::User, "Environment", "Path")
            .unwrap()
            .unwrap_or_default();
        let dirs = current_path();
        for dir in std::env::split_paths(&saved) {
            assert!(
                dirs.iter()
                    .any(|item| item.as_os_str().eq_ignore_ascii_case(&dir)),
                "{}",
                dir.display()
            );
        }
        let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        let count = dirs
            .iter()
            .filter(|dir| dir.as_os_str().eq_ignore_ascii_case(&system))
            .count();
        assert_eq!(count, 1, "同一个目录只查一次");
    }

    #[test]
    fn git_window_is_only_for_git_bash() {
        let computer = Computer::new("mintty");
        let mintty = computer.install(r"Git\usr\bin\mintty.exe");
        let finder = computer.finder(&[]);
        for bash in [
            r"Git\bin\bash.exe",
            r"Git\usr\bin\bash.exe",
            r"Git\git-bash.exe",
        ] {
            let found = finder.windows(ShellId::GitBash, Some(&computer.0.join(bash)));
            assert_eq!(names(&found), [Window::Mintty, Window::Console], "{bash}");
            assert_eq!(found[0].program.as_ref(), Some(&mintty), "{bash}");
        }
        let found = finder.windows(ShellId::Cmd, Some(&computer.0.join(r"Git\bin\bash.exe")));
        assert_eq!(names(&found), [Window::Console]);
    }

    #[test]
    fn missing_choice_falls_back_to_the_first() {
        let computer = Computer::new("choose");
        computer.install(WT);
        let wezterm = computer.install(WEZTERM);
        let finder = computer.finder(&[]);
        let chosen = |window| choose(finder.windows(ShellId::Cmd, None), window).window;
        assert_eq!(chosen(None), Window::WindowsTerminal);
        assert_eq!(chosen(Some(Window::Wezterm)), Window::Wezterm);
        assert_eq!(chosen(Some(Window::Console)), Window::Console);
        fs::remove_file(wezterm).unwrap();
        assert_eq!(chosen(Some(Window::Wezterm)), Window::WindowsTerminal);
        assert_eq!(chosen(Some(Window::Custom)), Window::WindowsTerminal);
    }

    fn args(window: Window, shell: ShellId, program: &str, node: Option<&str>) -> Vec<String> {
        let found = Found {
            window,
            program: Some("terminal.exe".into()),
        };
        host(found, shell, Path::new(program), node, "")
            .unwrap()
            .args
    }

    #[test]
    fn windows_terminal_uses_its_own_profiles() {
        let args = |shell, program| args(Window::WindowsTerminal, shell, program, None);
        let pwsh = args(ShellId::Powershell, r"C:\Apps\PWSH.EXE");
        assert_eq!(pwsh[2..4], ["-p", "{574e775e-4f2a-5b96-ac1e-a2962a402336}"]);
        assert_eq!(pwsh.last().map(String::as_str), Some("{command}"));
        let cmd = args(ShellId::Cmd, r"C:\Windows\System32\cmd.exe");
        assert_eq!(cmd[2..4], ["-p", "{0caa0dad-35be-5f56-a8ff-afceeeaa6101}"]);
        assert!(cmd.contains(&"Cmd".into()));
        assert!(!args(ShellId::Powershell, "nu.exe").contains(&"-p".into()));
    }

    #[test]
    fn window_title_shows_node() {
        for window in [Window::WindowsTerminal, Window::Alacritty, Window::Mintty] {
            let args = args(window, ShellId::Powershell, "pwsh.exe", Some("🇺🇸 美国01"));
            assert!(args.contains(&"PowerShell 美国01".into()), "{window:?}");
        }
    }

    #[test]
    fn custom_args_keep_quoted_spaces() {
        assert_eq!(
            split_args("start -- {command}"),
            ["start", "--", "{command}"]
        );
        assert_eq!(
            split_args(r#"  --title "My Shell"  -e {command} "" "#),
            ["--title", "My Shell", "-e", "{command}", ""]
        );
        assert!(split_args("   ").is_empty());
    }
}
