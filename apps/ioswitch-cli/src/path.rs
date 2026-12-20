//! `ioswitch __path add <目录>` 和 `ioswitch __path remove`：安装程序维护当前用户的 PATH。
//!
//! 只在实际新增时记下加的是哪一项，卸载时只删这一项。用户原有的条目、顺序、
//! 注册表值类型和 `%VAR%` 写法都原样保留；用户改过这一项或记录丢了就不删。
//! 由安装程序按绝对路径调用，不接受桌面端的管道请求。

use std::{ffi::OsString, io, process::ExitCode};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathValue {
    pub text: String,
    /// 注册表里是 REG_EXPAND_SZ
    pub expandable: bool,
}

/// PATH 和归属记录存在哪里。正式版是注册表，测试用内存
pub trait Store {
    fn read_path(&self) -> io::Result<Option<PathValue>>;
    fn write_path(&mut self, value: &PathValue) -> io::Result<()>;
    fn read_owner(&self) -> io::Result<Option<String>>;
    fn write_owner(&mut self, entry: Option<&str>) -> io::Result<()>;
    /// 展开 `%VAR%`，用来判断两个条目是不是同一个目录
    fn expand(&self, text: &str) -> String;
    /// 通知已打开的程序环境变量变了
    fn notify(&mut self);
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Added,
    /// 已有等价的条目，不重复添加，也不记为安装程序所有
    Present,
    Removed,
    /// 没有确定由安装程序添加的条目，保留
    Kept,
}

fn normal(store: &dyn Store, entry: &str) -> String {
    let entry = entry.trim().trim_matches('"');
    store
        .expand(entry)
        .trim()
        .trim_end_matches(['\\', '/'])
        .replace('/', "\\")
        .to_lowercase()
}

fn segments(text: &str) -> Vec<&str> {
    if text.is_empty() {
        vec![]
    } else {
        text.split(';').collect()
    }
}

pub fn add(store: &mut dyn Store, dir: &str) -> io::Result<Outcome> {
    let current = store.read_path()?.unwrap_or(PathValue {
        text: String::new(),
        expandable: true,
    });
    let owner = store.read_owner()?;
    let target = normal(store, dir);
    let mut parts: Vec<String> = segments(&current.text)
        .into_iter()
        .map(String::from)
        .collect();
    // 安装目录变了：只删能确认是上次由安装程序加的那一项
    if let Some(old) = owner.as_deref().filter(|old| normal(store, old) != target)
        && let Some(index) = parts.iter().position(|part| part == old)
    {
        parts.remove(index);
    }
    if parts.iter().any(|part| normal(store, part) == target) {
        let changed = parts.join(";") != current.text;
        if changed {
            store.write_path(&PathValue {
                text: parts.join(";"),
                expandable: current.expandable,
            })?;
        }
        // 等价的条目是我们上次加的才继续记着，用户预置的不算
        let ours = owner
            .as_deref()
            .is_some_and(|old| parts.iter().any(|part| part == old));
        if !ours {
            store.write_owner(None)?;
        }
        if changed {
            store.notify();
        }
        return Ok(Outcome::Present);
    }
    // 末尾的分号保留原样，不多出空条目
    if parts.last().is_some_and(|last| last.is_empty()) {
        parts.pop();
        parts.push(dir.into());
        parts.push(String::new());
    } else {
        parts.push(dir.into());
    }
    store.write_path(&PathValue {
        text: parts.join(";"),
        expandable: current.expandable,
    })?;
    store.write_owner(Some(dir))?;
    store.notify();
    Ok(Outcome::Added)
}

pub fn remove(store: &mut dyn Store) -> io::Result<Outcome> {
    let Some(owner) = store.read_owner()? else {
        return Ok(Outcome::Kept);
    };
    let Some(current) = store.read_path()? else {
        store.write_owner(None)?;
        return Ok(Outcome::Kept);
    };
    let mut parts = segments(&current.text);
    let Some(index) = parts.iter().position(|part| *part == owner) else {
        // 用户改过或已经删了，不动 PATH
        store.write_owner(None)?;
        return Ok(Outcome::Kept);
    };
    parts.remove(index);
    store.write_path(&PathValue {
        text: parts.join(";"),
        expandable: current.expandable,
    })?;
    store.write_owner(None)?;
    store.notify();
    Ok(Outcome::Removed)
}

pub fn run(args: &[OsString]) -> ExitCode {
    let mut store = registry::Registry;
    let result = match (
        args.first().and_then(|a| a.to_str()),
        args.get(1).and_then(|a| a.to_str()),
    ) {
        (Some("add"), Some(dir)) if !dir.trim().is_empty() => add(&mut store, dir.trim()),
        (Some("remove"), None) => remove(&mut store),
        _ => return ExitCode::from(2),
    };
    match result {
        Ok(_) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("无法更新 PATH：{error}");
            ExitCode::from(1)
        }
    }
}

mod registry {
    //! 当前用户的 `HKCU\Environment\Path`，归属记录在 `HKCU\Software\IOSwitch`
    use std::{io, ptr};

    use windows_sys::Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
        System::{
            Environment::ExpandEnvironmentStringsW,
            Registry::{
                HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_EXPAND_SZ,
                REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteValueW,
                RegQueryValueExW, RegSetValueExW,
            },
        },
        UI::WindowsAndMessaging::{
            HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE,
        },
    };

    use super::{PathValue, Store};

    const ENVIRONMENT: &str = "Environment";
    const OWNER_KEY: &str = r"Software\IOSwitch";
    const OWNER_VALUE: &str = "CliPathEntry";

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    struct Key(HKEY);

    impl Drop for Key {
        fn drop(&mut self) {
            // SAFETY: 由 RegCreateKeyExW 打开
            unsafe { RegCloseKey(self.0) };
        }
    }

    fn open(path: &str) -> io::Result<Key> {
        let mut key = ptr::null_mut();
        // SAFETY: 名字以 0 结尾，输出指针有效
        let code = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                wide(path).as_ptr(),
                0,
                ptr::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_READ | KEY_WRITE,
                ptr::null(),
                &mut key,
                ptr::null_mut(),
            )
        };
        if code != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(code as i32));
        }
        Ok(Key(key))
    }

    fn read(path: &str, name: &str) -> io::Result<Option<(String, u32)>> {
        let key = open(path)?;
        let name = wide(name);
        let mut kind = 0;
        let mut size = 0;
        // SAFETY: 第一次只查询长度
        let code = unsafe {
            RegQueryValueExW(
                key.0,
                name.as_ptr(),
                ptr::null(),
                &mut kind,
                ptr::null_mut(),
                &mut size,
            )
        };
        if code == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        if code != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(code as i32));
        }
        let mut buffer = vec![0u16; (size as usize).div_ceil(2) + 1];
        let mut size = (buffer.len() * 2) as u32;
        // SAFETY: 缓冲区长度如实传入
        let code = unsafe {
            RegQueryValueExW(
                key.0,
                name.as_ptr(),
                ptr::null(),
                &mut kind,
                buffer.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if code != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(code as i32));
        }
        let len = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
        Ok(Some((String::from_utf16_lossy(&buffer[..len]), kind)))
    }

    fn write(path: &str, name: &str, text: &str, kind: u32) -> io::Result<()> {
        let key = open(path)?;
        let data = wide(text);
        // SAFETY: 数据以 0 结尾，长度按字节传入
        let code = unsafe {
            RegSetValueExW(
                key.0,
                wide(name).as_ptr(),
                0,
                kind,
                data.as_ptr().cast(),
                (data.len() * 2) as u32,
            )
        };
        if code != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(code as i32));
        }
        Ok(())
    }

    pub struct Registry;

    impl Store for Registry {
        fn read_path(&self) -> io::Result<Option<PathValue>> {
            Ok(read(ENVIRONMENT, "Path")?.map(|(text, kind)| PathValue {
                text,
                expandable: kind == REG_EXPAND_SZ,
            }))
        }

        fn write_path(&mut self, value: &PathValue) -> io::Result<()> {
            let kind = if value.expandable {
                REG_EXPAND_SZ
            } else {
                REG_SZ
            };
            write(ENVIRONMENT, "Path", &value.text, kind)
        }

        fn read_owner(&self) -> io::Result<Option<String>> {
            Ok(read(OWNER_KEY, OWNER_VALUE)?.map(|(text, _)| text))
        }

        fn write_owner(&mut self, entry: Option<&str>) -> io::Result<()> {
            match entry {
                Some(entry) => write(OWNER_KEY, OWNER_VALUE, entry, REG_SZ),
                None => {
                    let key = open(OWNER_KEY)?;
                    // SAFETY: 名字以 0 结尾
                    let code = unsafe { RegDeleteValueW(key.0, wide(OWNER_VALUE).as_ptr()) };
                    if code != ERROR_SUCCESS && code != ERROR_FILE_NOT_FOUND {
                        return Err(io::Error::from_raw_os_error(code as i32));
                    }
                    Ok(())
                }
            }
        }

        fn expand(&self, text: &str) -> String {
            let source = wide(text);
            let mut buffer = vec![0u16; 32768];
            // SAFETY: 缓冲区长度如实传入
            let len = unsafe {
                ExpandEnvironmentStringsW(source.as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32)
            } as usize;
            if len == 0 || len > buffer.len() {
                return text.into();
            }
            String::from_utf16_lossy(&buffer[..len - 1])
        }

        fn notify(&mut self) {
            let name = wide("Environment");
            let mut result = 0;
            // SAFETY: 参数是以 0 结尾的字符串，超时后放弃
            unsafe {
                SendMessageTimeoutW(
                    HWND_BROADCAST,
                    WM_SETTINGCHANGE,
                    0,
                    name.as_ptr() as isize,
                    SMTO_ABORTIFHUNG,
                    5000,
                    &mut result,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Memory {
        path: Option<PathValue>,
        owner: Option<String>,
        notified: usize,
        fail_write: bool,
    }

    impl Store for Memory {
        fn read_path(&self) -> io::Result<Option<PathValue>> {
            Ok(self.path.clone())
        }
        fn write_path(&mut self, value: &PathValue) -> io::Result<()> {
            if self.fail_write {
                return Err(io::Error::other("拒绝访问"));
            }
            self.path = Some(value.clone());
            Ok(())
        }
        fn read_owner(&self) -> io::Result<Option<String>> {
            Ok(self.owner.clone())
        }
        fn write_owner(&mut self, entry: Option<&str>) -> io::Result<()> {
            self.owner = entry.map(String::from);
            Ok(())
        }
        fn expand(&self, text: &str) -> String {
            text.replace("%LOCALAPPDATA%", r"C:\Users\张三\AppData\Local")
        }
        fn notify(&mut self) {
            self.notified += 1;
        }
    }

    fn with_path(text: &str, expandable: bool) -> Memory {
        Memory {
            path: Some(PathValue {
                text: text.into(),
                expandable,
            }),
            ..Memory::default()
        }
    }

    const CLI: &str = r"C:\Users\张三\AppData\Local\IOSwitch\cli";

    fn text(store: &Memory) -> &str {
        &store.path.as_ref().unwrap().text
    }

    #[test]
    fn empty_path_gets_one_entry() {
        let mut store = Memory::default();
        assert_eq!(add(&mut store, CLI).unwrap(), Outcome::Added);
        assert_eq!(text(&store), CLI);
        assert!(store.path.as_ref().unwrap().expandable);
        assert_eq!(store.owner.as_deref(), Some(CLI));
        assert_eq!(add(&mut store, CLI).unwrap(), Outcome::Present);
        assert_eq!(text(&store), CLI, "更新不重复添加");
        assert_eq!(
            store.owner.as_deref(),
            Some(CLI),
            "上次加的仍记为安装程序所有"
        );
    }

    #[test]
    fn existing_entries_keep_order_type_and_variables() {
        let original = r"%USERPROFILE%\bin;C:\Tools;";
        let mut store = with_path(original, false);
        add(&mut store, CLI).unwrap();
        assert_eq!(text(&store), format!(r"%USERPROFILE%\bin;C:\Tools;{CLI};"));
        assert!(!store.path.as_ref().unwrap().expandable, "值类型不变");
        assert_eq!(remove(&mut store).unwrap(), Outcome::Removed);
        assert_eq!(text(&store), original);
        assert_eq!(store.owner, None);
    }

    #[test]
    fn equivalent_entry_is_not_claimed() {
        for preset in [
            r#""%LOCALAPPDATA%\IOSwitch\cli\""#,
            r"c:\users\张三\appdata\local\ioswitch\CLI",
            r"C:/Users/张三/AppData/Local/IOSwitch/cli/",
        ] {
            let mut store = with_path(&format!(r"C:\A;{preset}"), true);
            assert_eq!(add(&mut store, CLI).unwrap(), Outcome::Present, "{preset}");
            assert_eq!(store.owner, None, "用户预置的条目不能记为安装程序所有");
            assert_eq!(remove(&mut store).unwrap(), Outcome::Kept);
            assert_eq!(text(&store), format!(r"C:\A;{preset}"));
        }
    }

    #[test]
    fn user_changes_between_updates_are_kept() {
        let mut store = with_path(r"C:\A", true);
        add(&mut store, CLI).unwrap();
        let changed = format!(r"C:\A;{CLI};D:\新增 目录");
        store.path.as_mut().unwrap().text = changed.clone();
        assert_eq!(add(&mut store, CLI).unwrap(), Outcome::Present);
        assert_eq!(text(&store), changed);
        assert_eq!(remove(&mut store).unwrap(), Outcome::Removed);
        assert_eq!(text(&store), r"C:\A;D:\新增 目录");
    }

    #[test]
    fn moving_the_install_removes_only_the_old_owned_entry() {
        let old = r"C:\Program Files\IOSwitch\cli";
        let mut store = with_path(&format!(r"C:\A;{old};C:\B"), true);
        store.owner = Some(old.into());
        assert_eq!(add(&mut store, CLI).unwrap(), Outcome::Added);
        assert_eq!(text(&store), format!(r"C:\A;C:\B;{CLI}"));
        assert_eq!(store.owner.as_deref(), Some(CLI));
    }

    #[test]
    fn edited_or_unknown_entries_are_not_removed() {
        let mut store = with_path(&format!(r"{CLI}\sub;C:\A"), true);
        store.owner = Some(CLI.into());
        assert_eq!(remove(&mut store).unwrap(), Outcome::Kept);
        assert_eq!(text(&store), format!(r"{CLI}\sub;C:\A"));
        let mut store = with_path(&format!(r"C:\A;{CLI}"), true);
        assert_eq!(
            remove(&mut store).unwrap(),
            Outcome::Kept,
            "丢了归属记录就不删"
        );
        assert_eq!(text(&store), format!(r"C:\A;{CLI}"));
    }

    #[test]
    fn failed_write_keeps_the_original_value() {
        let mut store = with_path(r"C:\A;C:\B", true);
        store.fail_write = true;
        assert!(add(&mut store, CLI).is_err());
        assert_eq!(text(&store), r"C:\A;C:\B");
        assert_eq!(store.owner, None);
        assert_eq!(store.notified, 0);
    }
}
