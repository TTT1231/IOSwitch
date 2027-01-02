//! 终端里敲的 `claude`、`codex`、`agy`、`code` 先到 IOSwitch 的包装程序，再启动用户自己装的。
//!
//! 装了的用 `cli` 里的那份。没装的不能放进 PATH，不然看起来像已经装了；但终端开着的时候用户可能才装，
//! 直接敲到的就是他自己的，不看默认账号。所以没装的先在 PATH 里放一个空文件夹，发现装上了，
//! 再把包装程序复制进去，已经开着的终端也马上能用。

use std::{
    ffi::{OsStr, OsString},
    fs, io,
    path::{Path, PathBuf},
};

use crate::{agy, claude, codex, env::value, npm, powershell, ssh, vscode};

/// 按 PATH 里的先后排
pub const NAMES: [&str; 4] = [claude::NAME, codex::NAME, agy::NAME, vscode::NAME];
/// 那些空文件夹放在哪，启动脚本读完用户的配置后还要用一次
pub const LATER: &str = "IOSWITCH_LATER";
/// 和它们放在一起，写着 `cli` 在哪
const CLI: &str = "cli.txt";

/// 到哪里找用户自己装的
pub struct Places<'a> {
    pub path: &'a OsStr,
    /// 用户目录
    pub home: &'a OsStr,
    /// `%LOCALAPPDATA%`
    pub local: &'a OsStr,
}

/// 用户自己装的。只用来看装没装，启动时各个包装程序自己找
pub fn find(name: &str, places: &Places, skip: &Path) -> Option<PathBuf> {
    match name {
        claude::NAME => claude::find(places.path, places.home, skip),
        codex::NAME => {
            let (program, args) = codex::find(places.path, skip)?;
            Some(args.into_iter().next().map_or(program, PathBuf::from))
        }
        agy::NAME => agy::find(places.path, places.local, skip),
        vscode::NAME => vscode::find(places.path, places.local, skip),
        _ => None,
    }
}

/// 是包装程序所在的文件夹，不管是 `cli` 里的还是后来放的
pub(crate) fn is_own(dir: &Path) -> bool {
    let named = NAMES
        .iter()
        .any(|name| dir.file_name().is_some_and(|own| own == *name));
    let up = dir.parent().unwrap_or(dir);
    named
        && [CLI, "ioswitch.exe"]
            .iter()
            .any(|file| up.join(file).is_file())
}

/// 本程序是包装程序时，`cli` 在哪
pub fn cli_dir(exe: &Path) -> Option<PathBuf> {
    let up = exe.parent()?.parent()?;
    match fs::read_to_string(up.join(CLI)) {
        Ok(text) => Some(text.into()),
        Err(_) => Some(up.into()),
    }
}

/// 把 `names` 里的几个放到 PATH 前面。`ssh` 是 `cli/ssh`，`later` 是放空文件夹的地方
pub fn attach(
    env: &mut Vec<(OsString, OsString)>,
    ssh: &Path,
    later: Option<&Path>,
    names: &[&str],
) {
    for name in names.iter().rev() {
        let own = ssh.with_file_name(name);
        if !own.join(name).with_extension("exe").is_file() {
            continue;
        }
        let places = Places {
            path: value(env, "PATH"),
            home: value(env, "USERPROFILE"),
            local: value(env, "LOCALAPPDATA"),
        };
        match find(name, &places, &own) {
            Some(_) => npm::front(env, &own),
            None => {
                if let Some(later) = later {
                    npm::front(env, &later.join(name));
                }
            }
        }
    }
    ssh::attach(env, ssh);
    powershell::attach(env, &powershell::dir(ssh));
}

fn same(a: &Path, b: &Path) -> bool {
    let look = |path: &Path| {
        let data = path.metadata().ok()?;
        Some((data.len(), data.modified().ok()?))
    };
    look(a).is_some_and(|a| Some(a) == look(b))
}

/// 终端的配置才加进 PATH 的，桌面端自己看不到，记下它在哪
fn note(later: &Path, name: &str) -> PathBuf {
    later.join(name).with_extension("txt")
}

fn put(later: &Path, cli: &Path, name: &str) -> io::Result<()> {
    let file = Path::new(name).join(name).with_extension("exe");
    let (from, to) = (cli.join(&file), later.join(&file));
    if same(&from, &to) {
        return Ok(());
    }
    fs::create_dir_all(later.join(name))?;
    // 先写好再改名，正好敲到时不会启动写了一半的
    let next = later.join(format!("{name}-{}.new", std::process::id()));
    let done = fs::copy(from, &next).and_then(|_| fs::rename(&next, to));
    if done.is_err() {
        let _ = fs::remove_file(next);
    }
    done
}

/// 装了的放上，卸载了的拿走。`cli` 是 ioswitch.exe 所在的文件夹。正在用的拿不走，下次再拿
pub fn sync(later: &Path, cli: &Path, found: impl Fn(&str) -> bool) -> io::Result<()> {
    let text = cli.to_string_lossy();
    if fs::read_to_string(later.join(CLI)).ok().as_deref() != Some(&*text) {
        fs::create_dir_all(later)?;
        fs::write(later.join(CLI), &*text)?;
    }
    for name in NAMES {
        let noted = fs::read_to_string(note(later, name))
            .is_ok_and(|path| Path::new(&path).symlink_metadata().is_ok());
        if noted || found(name) {
            put(later, cli, name)?;
        } else {
            let _ = fs::remove_file(note(later, name));
            let _ = fs::remove_file(later.join(name).join(name).with_extension("exe"));
        }
    }
    Ok(())
}

/// 用户的启动配置可能才把它们加进 PATH，例如 fnm。读完配置后再看一次，找到了就放上
pub fn recheck(later: &Path, places: &Places) {
    let dirs: Vec<_> = std::env::split_paths(places.path).collect();
    let Ok(cli) = fs::read_to_string(later.join(CLI)) else {
        return;
    };
    for name in NAMES {
        let own = later.join(name);
        if !dirs.contains(&own) {
            continue;
        }
        if let Some(path) = find(name, places, &own) {
            // fnm 每个终端用一个临时的链接，记真正的位置
            let path = path.canonicalize().unwrap_or(path);
            let _ = fs::write(note(later, name), &*path.to_string_lossy());
            let _ = put(later, Path::new(&cli), name);
        }
    }
}

/// 现在的 PATH。自己的环境变量停在启动那一刻，之后加进去的目录要从注册表读
#[cfg(windows)]
pub fn saved_path() -> Vec<PathBuf> {
    use crate::webrtc::Root;
    // 测试不能受电脑上装了什么影响
    if cfg!(debug_assertions)
        && let Some(path) = std::env::var_os("IOSWITCH_SAVED_PATH")
    {
        return std::env::split_paths(&path).collect();
    }
    [Root::Machine, Root::User]
        .into_iter()
        .flat_map(|root| {
            // 读不到就只用自己的
            let saved = saved_variable(root, "Path").unwrap_or_default();
            std::env::split_paths(&saved).collect::<Vec<_>>()
        })
        .collect()
}

/// Windows 里存着的环境变量，新开的程序会带上
#[cfg(windows)]
pub fn saved_variable(root: crate::webrtc::Root, name: &str) -> Option<String> {
    use crate::webrtc::{Root, read_text};
    let key = match root {
        Root::Machine => r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
        Root::User => "Environment",
    };
    read_text(root, key, name).ok().flatten()
}

/// `path` 后面补上 `more` 里没有的
pub fn join(path: &OsStr, more: Vec<PathBuf>) -> OsString {
    let key = |dir: &Path| {
        let text = dir.as_os_str().to_ascii_lowercase();
        text.to_string_lossy().trim_end_matches('\\').to_owned()
    };
    let mut seen: Vec<_> = std::env::split_paths(path).map(|dir| key(&dir)).collect();
    let mut all = path.to_owned();
    for dir in more {
        let own = key(&dir);
        if own.is_empty() || seen.contains(&own) {
            continue;
        }
        seen.push(own);
        if !all.is_empty() {
            all.push(";");
        }
        all.push(dir);
    }
    all
}

/// IOSwitch 开着时才装的程序，新开的受管终端也要找得到
#[cfg(windows)]
pub fn refresh(env: &mut Vec<(OsString, OsString)>) {
    let path = join(value(env, "PATH"), saved_path());
    env.retain(|(key, _)| !key.eq_ignore_ascii_case("PATH"));
    env.push(("PATH".into(), path));
}

#[cfg(test)]
mod tests {
    use super::*;

    struct World(PathBuf);

    impl Drop for World {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    impl World {
        fn new(name: &str) -> Self {
            let id = std::process::id();
            let root = std::env::temp_dir().join(format!("ioswitch-commands-{name}-{id}"));
            let _ = fs::remove_dir_all(&root);
            let world = Self(root);
            for name in NAMES {
                world.file(&format!(r"cli\{name}\{name}.exe"));
            }
            world
        }

        fn at(&self, path: &str) -> PathBuf {
            self.0.join(path)
        }

        fn file(&self, path: &str) -> PathBuf {
            let path = self.at(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, "x").unwrap();
            path
        }

        fn env(&self, dirs: &[&str]) -> Vec<(OsString, OsString)> {
            let path = std::env::join_paths(dirs.iter().map(|dir| self.at(dir))).unwrap();
            vec![
                ("Path".into(), path),
                ("USERPROFILE".into(), self.at("home").into()),
                ("LocalAppData".into(), self.at("local").into()),
            ]
        }

        /// 接上以后的 PATH，不算最前面的 ssh
        fn attached(&self, dirs: &[&str]) -> Vec<PathBuf> {
            let mut env = self.env(dirs);
            let later = self.at("later");
            attach(&mut env, &self.at(r"cli\ssh"), Some(&later), &NAMES);
            let once = value(&env, "PATH").to_owned();
            attach(&mut env, &self.at(r"cli\ssh"), Some(&later), &NAMES);
            assert_eq!(value(&env, "PATH"), once, "越加越多");
            std::env::split_paths(&once).skip(1).collect()
        }
    }

    /// 装了的放包装程序，没装的只放空文件夹；不在 PATH 里、但装在默认位置的也算装了
    #[test]
    fn only_installed_commands_are_wrapped() {
        let world = World::new("attach");
        world.file(r"npm\codex.cmd");
        world.file(r"home\.local\bin\claude.exe");
        let shown = world.attached(&["npm"]);
        let wanted = [
            r"cli\claude",
            r"cli\codex",
            r"later\agy",
            r"later\code",
            "npm",
        ];
        assert_eq!(shown, wanted.map(|dir| world.at(dir)));
        assert!(!world.at("later").exists());
        world.file(r"local\agy\bin\agy.exe");
        world.file(r"local\Programs\Microsoft VS Code\bin\code.cmd");
        let wanted = [r"cli\claude", r"cli\codex", r"cli\agy", r"cli\code", "npm"];
        assert_eq!(world.attached(&["npm"]), wanted.map(|dir| world.at(dir)));
    }

    #[test]
    fn commands_installed_later_show_up_and_go_away() {
        let world = World::new("later");
        let later = world.at("later");
        let shown = |name: &str| later.join(name).join(name).with_extension("exe").is_file();
        let look = |installed: &[&str]| {
            sync(&later, &world.at("cli"), |name| installed.contains(&name)).unwrap();
            NAMES.map(shown)
        };
        assert_eq!(look(&[]), [false; 4]);
        assert_eq!(look(&["codex"]), [false, true, false, false]);
        assert_eq!(look(&[]), [false; 4], "卸载了还在");
        let exe = later.join(r"codex\codex.exe");
        assert_eq!(cli_dir(&exe), Some(world.at("cli")));
        let exe = world.at(r"cli\codex\codex.exe");
        assert_eq!(cli_dir(&exe), Some(world.at("cli")));

        // 终端的配置才加进 PATH 的，桌面端看不到
        let real = world.file(r"fnm\codex.cmd");
        let env = world.env(&[r"later\codex", r"later\agy", "fnm"]);
        let places = Places {
            path: value(&env, "PATH"),
            home: value(&env, "USERPROFILE"),
            local: value(&env, "LOCALAPPDATA"),
        };
        recheck(&later, &places);
        assert_eq!(look(&[]), [false, true, false, false]);
        // 自己放的不能当成用户装的
        let found = find("codex", &places, &world.at(r"cli\codex"));
        assert_eq!(found, Some(real.clone()));
        fs::remove_file(real).unwrap();
        assert_eq!(look(&[]), [false; 4]);
    }

    #[test]
    fn missing_dirs_are_added_once() {
        let more = [r"C:\A\", r"D:\new", r"d:\NEW", ""].map(PathBuf::from);
        let path = join(OsStr::new(r"C:\a;C:\b"), more.into());
        assert_eq!(path, r"C:\a;C:\b;D:\new");
    }
}
