//! 改 Windows 的时区。改之前先把原来的存进文件，IOSwitch 不管怎么没的都能复原：
//!
//! - 正常退出、停止档案：自己复原。
//! - 崩溃、被强制结束：[`COMMAND`] `watch` 是另一个进程，发现桌面端没了就复原。
//! - 断电、直接关机：RunOnce 在下次登录时复原；再打开 IOSwitch 时也会复原。
//!
//! 中途用户自己改过时区的，不再动它。

use std::{
    cell::Cell,
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, Read},
    os::windows::{ffi::OsStrExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Mutex, PoisonError, mpsc},
    thread,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, FILETIME, GetLastError, HANDLE,
        SYSTEMTIME,
    },
    Globalization::ucal_getWindowsTimeZoneID,
    Security::{
        AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED,
        TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
    },
    System::{
        Registry::{HKEY_CURRENT_USER, REG_SZ, RegDeleteKeyValueW, RegSetKeyValueW},
        Threading::{CREATE_NO_WINDOW, GetCurrentProcess, OpenProcessToken},
        Time::{
            DYNAMIC_TIME_ZONE_INFORMATION, EnumDynamicTimeZoneInformation, FileTimeToSystemTime,
            GetDynamicTimeZoneInformation, SetDynamicTimeZoneInformation, SystemTimeToFileTime,
            SystemTimeToTzSpecificLocalTimeEx, TIME_ZONE_ID_INVALID,
        },
    },
    UI::WindowsAndMessaging::{
        HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE,
    },
};

/// 桌面端程序的内部入口：`__zone watch|restore <文件>`
pub const COMMAND: &str = "__zone";
const RUN_ONCE: &str = r"Software\Microsoft\Windows\CurrentVersion\RunOnce";
const RUN_ONCE_NAME: &str = "IOSwitch 时区";

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain(Some(0)).collect()
}

/// Windows 的时区设置
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Setting {
    /// Windows 自己的名字，例如 `Tokyo Standard Time`
    pub key: String,
    /// 用户关掉了「自动调整夏令时」
    pub no_dst: bool,
}

/// 读写时区。测试换成假的，不动电脑的设置
pub trait Clock: Send + Sync {
    fn get(&self) -> io::Result<Setting>;
    fn set(&self, setting: &Setting) -> io::Result<()>;
}

pub struct System;

impl Clock for System {
    fn get(&self) -> io::Result<Setting> {
        let mut info = DYNAMIC_TIME_ZONE_INFORMATION::default();
        // SAFETY: 结构在调用期间有效
        if unsafe { GetDynamicTimeZoneInformation(&mut info) } == TIME_ZONE_ID_INVALID {
            return Err(io::Error::last_os_error());
        }
        Ok(Setting {
            key: key(&info),
            no_dst: info.DynamicDaylightTimeDisabled,
        })
    }

    fn set(&self, setting: &Setting) -> io::Result<()> {
        let info = find(setting).ok_or(io::ErrorKind::NotFound)?;
        allow()?;
        // SAFETY: 结构在调用期间有效
        if unsafe { SetDynamicTimeZoneInformation(&info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        announce();
        Ok(())
    }
}

/// 时区的全部规则，Windows 里没有这个名字时为空
fn find(setting: &Setting) -> Option<DYNAMIC_TIME_ZONE_INFORMATION> {
    let mut info = (0..)
        .map_while(|index| {
            let mut info = DYNAMIC_TIME_ZONE_INFORMATION::default();
            // SAFETY: 结构在调用期间有效
            let code = unsafe { EnumDynamicTimeZoneInformation(index, &mut info) };
            (code == ERROR_SUCCESS).then_some(info)
        })
        .find(|info| key(info) == setting.key)?;
    if setting.no_dst {
        info.DynamicDaylightTimeDisabled = true;
        info.StandardDate = SYSTEMTIME::default();
        info.DaylightDate = SYSTEMTIME::default();
        info.DaylightBias = 0;
    }
    Some(info)
}

/// 换算成当地的日期和钟点
pub struct Local {
    info: Option<DYNAMIC_TIME_ZONE_INFORMATION>,
    /// 上次算的是哪一刻钟、差多少。记录都是按时间排的，不用每条都问 Windows
    last: Cell<(u64, i64)>,
}

const QUARTER: u64 = 15 * 60 * 1000;

impl Local {
    /// `original` 为空时用 Windows 现在的时区
    pub fn new(original: Option<&Setting>) -> Self {
        let now = || {
            let mut info = DYNAMIC_TIME_ZONE_INFORMATION::default();
            // SAFETY: 结构在调用期间有效
            let code = unsafe { GetDynamicTimeZoneInformation(&mut info) };
            (code != TIME_ZONE_ID_INVALID).then_some(info)
        };
        Self {
            info: original.and_then(find).or_else(now),
            last: Cell::new((u64::MAX, 0)),
        }
    }

    pub fn utc() -> Self {
        Self {
            info: None,
            last: Cell::new((u64::MAX, 0)),
        }
    }

    /// 比 UTC 早多少毫秒
    fn offset(&self, at: u64) -> i64 {
        /// 从 1601 年到 1970 年的毫秒数
        const TO_UNIX: u64 = 11_644_473_600_000;
        let Some(info) = &self.info else {
            return 0;
        };
        let ticks = (at + TO_UNIX) * 10_000;
        let from = FILETIME {
            dwLowDateTime: ticks as u32,
            dwHighDateTime: (ticks >> 32) as u32,
        };
        let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
        let mut to = FILETIME::default();
        // SAFETY: 结构在调用期间都有效
        let done = unsafe {
            FileTimeToSystemTime(&from, &mut utc) != 0
                && SystemTimeToTzSpecificLocalTimeEx(info, &utc, &mut local) != 0
                && SystemTimeToFileTime(&local, &mut to) != 0
        };
        if !done {
            return 0;
        }
        let to = (u64::from(to.dwHighDateTime) << 32) | u64::from(to.dwLowDateTime);
        to as i64 / 10_000 - ticks as i64 / 10_000
    }

    /// 从 1970 年 1 月 1 日起的第几天，和几点。`at` 是 UTC 的毫秒数
    pub fn day_and_hour(&self, at: u64) -> (i64, u32) {
        let quarter = at / QUARTER;
        if self.last.get().0 != quarter {
            self.last.set((quarter, self.offset(quarter * QUARTER)));
        }
        let hours = (at as i64 + self.last.get().1).div_euclid(60 * 60 * 1000);
        (hours.div_euclid(24), hours.rem_euclid(24) as u32)
    }
}

fn key(info: &DYNAMIC_TIME_ZONE_INFORMATION) -> String {
    let name = &info.TimeZoneKeyName;
    let len = name.iter().position(|c| *c == 0).unwrap_or(name.len());
    String::from_utf16_lossy(&name[..len])
}

/// 普通账号本来就有改时区的权限，只是默认没启用
fn allow() -> io::Result<()> {
    let name = wide("SeTimeZonePrivilege");
    let mut token: HANDLE = std::ptr::null_mut();
    let mut wanted = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [LUID_AND_ATTRIBUTES {
            Attributes: SE_PRIVILEGE_ENABLED,
            ..Default::default()
        }],
    };
    // SAFETY: 名称以 0 结尾，结构在调用期间有效，句柄用完关闭
    unsafe {
        let access = TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY;
        if OpenProcessToken(GetCurrentProcess(), access, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut code = ERROR_SUCCESS;
        if LookupPrivilegeValueW(
            std::ptr::null(),
            name.as_ptr(),
            &mut wanted.Privileges[0].Luid,
        ) == 0
        {
            code = GetLastError();
        } else {
            // 没有这个权限时也返回成功，要看错误码
            AdjustTokenPrivileges(
                token,
                0,
                &wanted,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            code = code.max(GetLastError());
        }
        CloseHandle(token);
        match code {
            ERROR_SUCCESS => Ok(()),
            code => Err(io::Error::from_raw_os_error(code as i32)),
        }
    }
}

/// 通知任务栏时钟和开着的程序。在别的线程里发：有窗口不响应时，不能一直等着它
fn announce() {
    let (sent, done) = mpsc::channel();
    thread::spawn(move || {
        let area = wide("intl");
        let mut result = 0;
        // SAFETY: 字符串以 0 结尾，在调用期间有效
        unsafe {
            SendMessageTimeoutW(
                HWND_BROADCAST,
                WM_SETTINGCHANGE,
                0,
                area.as_ptr() as isize,
                SMTO_ABORTIFHUNG,
                100,
                &mut result,
            )
        };
        let _ = sent.send(());
    });
    let _ = done.recv_timeout(Duration::from_secs(1));
}

/// `Asia/Tokyo` 换成 Windows 的名字，认不出时为空
pub fn windows_key(name: &str) -> Option<String> {
    let id: Vec<u16> = name.encode_utf16().collect();
    let mut found = [0u16; 128];
    let mut status = 0;
    // SAFETY: 长度和缓冲区一致
    let len = unsafe {
        ucal_getWindowsTimeZoneID(
            id.as_ptr(),
            id.len() as i32,
            found.as_mut_ptr(),
            found.len() as i32,
            &mut status,
        )
    };
    let len = usize::try_from(len).ok().filter(|len| *len > 0)?;
    (status <= 0).then(|| String::from_utf16_lossy(&found[..len.min(found.len())]))
}

#[derive(Serialize, Deserialize)]
struct Record {
    original: Setting,
    /// IOSwitch 改成的。正在换的时候新旧两个都在，中途断了也认得出是自己改的
    applied: Vec<String>,
}

/// 一台电脑的时区，和存着原来设置的文件
pub struct Keeper {
    file: PathBuf,
    clock: Box<dyn Clock>,
    /// 桌面端程序，用来在自己没了以后复原。测试不设
    program: Option<PathBuf>,
    /// 守着的进程。它等着的管道一断就复原
    watcher: Mutex<Option<Child>>,
}

impl Keeper {
    pub fn new(file: PathBuf, clock: Box<dyn Clock>, program: Option<PathBuf>) -> Self {
        Self {
            file,
            clock,
            program,
            watcher: Mutex::new(None),
        }
    }

    /// 换成 `name` 这个时区，例如 `Asia/Tokyo`
    pub fn apply(&self, name: &str) -> io::Result<()> {
        let key = windows_key(name).ok_or(io::ErrorKind::NotFound)?;
        let _lock = self.lock()?;
        let now = self.clock.get()?;
        if now.key.is_empty() {
            // 不是 Windows 自带的时区，改了就换不回来
            return Err(io::ErrorKind::Unsupported.into());
        }
        let ours = self
            .load()
            .filter(|record| record.applied.contains(&now.key));
        if now.key == key {
            return match ours {
                Some(_) => Ok(()),
                None => self.forget(),
            };
        }
        let first = ours.is_none();
        let mut record = ours.unwrap_or(Record {
            original: now,
            applied: vec![],
        });
        record.applied.push(key.clone());
        self.save(&record)?;
        self.guard();
        let wanted = Setting { key, no_dst: false };
        if let Err(error) = self.clock.set(&wanted) {
            if first {
                let _ = self.forget();
            }
            return Err(error);
        }
        record.applied = vec![wanted.key];
        self.save(&record)
    }

    /// Windows 现在就是 `name` 这个时区
    pub fn is(&self, name: &str) -> bool {
        (self.clock.get()).is_ok_and(|now| windows_key(name).is_some_and(|key| key == now.key))
    }

    /// 用户自己的时区。没有改过时为空
    pub fn original(&self) -> Option<Setting> {
        let now = self.clock.get().ok()?;
        self.load()
            .filter(|record| record.applied.contains(&now.key))
            .map(|record| record.original)
    }

    /// 换回原来的。没改过时什么也不做；失败时留着文件，下次再试
    pub fn restore(&self) -> io::Result<()> {
        let _lock = self.lock()?;
        if let Some(record) = self.load() {
            let now = self.clock.get()?;
            if record.applied.contains(&now.key) && now != record.original {
                self.clock.set(&record.original)?;
            }
        }
        self.forget()
    }

    /// 桌面端和守着的进程可能同时动，排队来
    fn lock(&self) -> io::Result<File> {
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.file.with_extension("lock"))?;
        file.lock()?;
        Ok(file)
    }

    fn load(&self) -> Option<Record> {
        serde_json::from_slice(&fs::read(&self.file).ok()?).ok()
    }

    /// 写一半断电也不能丢了原来的设置，先写到旁边再换上
    fn save(&self, record: &Record) -> io::Result<()> {
        let next = self.file.with_extension("tmp");
        let file = File::create(&next)?;
        serde_json::to_writer(&file, record)?;
        file.sync_all()?;
        drop(file);
        fs::rename(next, &self.file)
    }

    fn forget(&self) -> io::Result<()> {
        match fs::remove_file(&self.file) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        if self.program.is_some() {
            run_once(None)?;
        }
        // 管道断开，守着的进程发现没有要复原的就退出
        self.watcher
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        Ok(())
    }

    /// 准备好自己没了以后怎么复原。没准备成也照常改：下次打开 IOSwitch 时还会复原
    fn guard(&self) {
        let Some(program) = &self.program else {
            return;
        };
        let _ = run_once(Some(&format!(
            "\"{}\" {COMMAND} restore \"{}\"",
            program.display(),
            self.file.display()
        )));
        let mut watcher = self.watcher.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(child) = watcher.as_mut()
            && matches!(child.try_wait(), Ok(None))
        {
            return;
        }
        *watcher = Command::new(program)
            .args([OsStr::new(COMMAND), OsStr::new("watch")])
            .arg(&self.file)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .ok();
    }
}

/// 下次登录 Windows 时执行一次。给 `None` 就取消
fn run_once(command: Option<&str>) -> io::Result<()> {
    let (path, name) = (wide(RUN_ONCE), wide(RUN_ONCE_NAME));
    // SAFETY: 字符串都以 0 结尾，长度按字节算
    let code = unsafe {
        match command.map(wide) {
            Some(value) => RegSetKeyValueW(
                HKEY_CURRENT_USER,
                path.as_ptr(),
                name.as_ptr(),
                REG_SZ,
                value.as_ptr().cast(),
                size_of_val(value.as_slice()) as u32,
            ),
            None => RegDeleteKeyValueW(HKEY_CURRENT_USER, path.as_ptr(), name.as_ptr()),
        }
    };
    match code {
        ERROR_SUCCESS | ERROR_FILE_NOT_FOUND => Ok(()),
        code => Err(io::Error::from_raw_os_error(code as i32)),
    }
}

/// 等桌面端没了再复原。桌面端拿着管道的另一头，它怎么结束的都会断开
fn watch(mut pipe: impl Read, keeper: &Keeper) -> io::Result<()> {
    let _ = pipe.read_to_end(&mut vec![]);
    keeper.restore()
}

/// 桌面端程序启动时先看是不是内部入口。是的话做完返回真，不打开窗口
pub fn invoked(args: &[OsString]) -> bool {
    let [command, action, file] = args else {
        return false;
    };
    if command != COMMAND {
        return false;
    }
    let program = std::env::current_exe().ok();
    let keeper = Keeper::new(Path::new(file).into(), Box::new(System), program);
    let _ = match action.to_str() {
        Some("watch") => watch(io::stdin(), &keeper),
        Some("restore") => keeper.restore(),
        _ => Ok(()),
    };
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_follow_the_given_zone() {
        let local = |key: &str| {
            let key = key.into();
            Local::new(Some(&Setting { key, no_dst: false }))
        };
        // 2026-12-26T18:56:31.573Z
        let winter = 1_798_311_391_573;
        let day = (winter / 86_400_000) as i64;
        assert_eq!(Local::utc().day_and_hour(winter), (day, 18));
        assert_eq!(
            local("China Standard Time").day_and_hour(winter),
            (day + 1, 2)
        );
        assert_eq!(
            local("India Standard Time").day_and_hour(winter),
            (day + 1, 0)
        );
        let new_york = local("Eastern Standard Time");
        assert_eq!(new_york.day_and_hour(winter), (day, 13));
        // 夏令时差一个小时。2026-07-01T18:00:00Z
        let summer = 1_782_928_800_000;
        assert_eq!(new_york.day_and_hour(summer).1, 14);
    }
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    const HOME: &str = "Taipei Standard Time";

    #[derive(Clone)]
    struct Fake(Arc<Mutex<Setting>>, Arc<AtomicBool>);

    impl Fake {
        fn new() -> Self {
            // 夏令时开关也要一起复原
            let home = Setting {
                key: HOME.into(),
                no_dst: true,
            };
            Self(Arc::new(Mutex::new(home)), Arc::default())
        }

        fn key(&self) -> String {
            self.0.lock().unwrap().key.clone()
        }

        fn choose(&self, key: &str) {
            self.0.lock().unwrap().key = key.into();
        }

        fn keeper(&self, file: &Path) -> Keeper {
            Keeper::new(file.into(), Box::new(self.clone()), None)
        }
    }

    impl Clock for Fake {
        fn get(&self) -> io::Result<Setting> {
            Ok(self.0.lock().unwrap().clone())
        }

        fn set(&self, setting: &Setting) -> io::Result<()> {
            if self.1.load(Ordering::Relaxed) {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            *self.0.lock().unwrap() = setting.clone();
            Ok(())
        }
    }

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("ioswitch-zone-{name}-{}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn file(&self) -> PathBuf {
            self.0.join("timezone.json")
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn names_are_converted_to_windows_ones() {
        assert_eq!(
            windows_key("Asia/Tokyo").as_deref(),
            Some("Tokyo Standard Time")
        );
        assert_eq!(
            windows_key("America/Los_Angeles").as_deref(),
            Some("Pacific Standard Time")
        );
        assert_eq!(windows_key("Nowhere/Land"), None);
    }

    #[test]
    fn switching_twice_still_restores_the_first_one() {
        let dir = Dir::new("twice");
        let clock = Fake::new();
        let home = clock.get().unwrap();
        let keeper = clock.keeper(&dir.file());
        keeper.apply("Asia/Tokyo").unwrap();
        assert_eq!(clock.key(), "Tokyo Standard Time");
        assert!(keeper.is("Asia/Tokyo") && !keeper.is("Europe/Berlin"));
        keeper.apply("Europe/Berlin").unwrap();
        assert_eq!(clock.key(), "W. Europe Standard Time");
        keeper.restore().unwrap();
        assert_eq!(clock.get().unwrap(), home);
        assert!(!dir.file().exists());
        keeper.restore().unwrap();
        assert_eq!(clock.get().unwrap(), home);
    }

    #[test]
    fn a_zone_chosen_by_the_user_is_kept() {
        let dir = Dir::new("chosen");
        let clock = Fake::new();
        let keeper = clock.keeper(&dir.file());
        keeper.apply("Asia/Tokyo").unwrap();
        clock.choose("GMT Standard Time");
        keeper.restore().unwrap();
        assert_eq!(clock.key(), "GMT Standard Time");
        // 改过之后又换节点，复原到用户改的
        keeper.apply("Asia/Tokyo").unwrap();
        clock.choose("Korea Standard Time");
        keeper.apply("Europe/Berlin").unwrap();
        keeper.restore().unwrap();
        assert_eq!(clock.key(), "Korea Standard Time");
    }

    #[test]
    fn the_same_zone_is_left_alone() {
        let dir = Dir::new("same");
        let clock = Fake::new();
        let home = clock.get().unwrap();
        clock.keeper(&dir.file()).apply("Asia/Taipei").unwrap();
        assert_eq!(clock.get().unwrap(), home);
        assert!(!dir.file().exists());
    }

    /// 桌面端没来得及复原就没了，由守着的进程或下次打开时复原
    #[test]
    fn another_process_restores_after_a_crash() {
        let dir = Dir::new("crash");
        let clock = Fake::new();
        clock.keeper(&dir.file()).apply("Asia/Tokyo").unwrap();
        let (reader, writer) = io::pipe().unwrap();
        let other = clock.keeper(&dir.file());
        let watcher = thread::spawn(move || watch(reader, &other));
        thread::sleep(Duration::from_millis(100));
        assert_eq!(clock.key(), "Tokyo Standard Time");
        drop(writer);
        watcher.join().unwrap().unwrap();
        assert_eq!(clock.key(), HOME);
        // 换到一半断了：文件里新旧两个都有，还是旧的那个
        let half = Record {
            original: clock.get().unwrap(),
            applied: vec!["Tokyo Standard Time".into(), "Korea Standard Time".into()],
        };
        clock.keeper(&dir.file()).save(&half).unwrap();
        clock.choose("Tokyo Standard Time");
        clock.keeper(&dir.file()).restore().unwrap();
        assert_eq!(clock.key(), HOME);
    }

    #[test]
    fn a_failed_change_leaves_nothing_behind() {
        let dir = Dir::new("failed");
        let clock = Fake::new();
        let keeper = clock.keeper(&dir.file());
        clock.1.store(true, Ordering::Relaxed);
        assert!(keeper.apply("Asia/Tokyo").is_err());
        assert!(!dir.file().exists());
        // 没能复原时留着文件，下次再试
        clock.1.store(false, Ordering::Relaxed);
        keeper.apply("Asia/Tokyo").unwrap();
        clock.1.store(true, Ordering::Relaxed);
        assert!(keeper.restore().is_err());
        assert!(dir.file().exists());
        clock.1.store(false, Ordering::Relaxed);
        keeper.restore().unwrap();
        assert_eq!(clock.key(), HOME);
    }

    #[test]
    fn reading_the_real_zone_needs_nothing() {
        assert!(!System.get().unwrap().key.is_empty());
    }

    fn output(command: &mut Command) -> String {
        let done = command.env_remove("TZ").output().unwrap();
        assert!(done.status.success(), "{command:?}：{done:?}");
        String::from_utf8_lossy(&done.stdout).trim().into()
    }

    /// 各个程序认为现在比 UTC 早多少，例如 `+0900`
    fn offsets() -> [(&'static str, String); 4] {
        let ident = output(
            Command::new("git")
                .args(["var", "GIT_COMMITTER_IDENT"])
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@example.com"),
        );
        // PATH 里的 bash 可能是 WSL 的，用 Git 自带的
        let git = PathBuf::from(output(Command::new("git").arg("--exec-path")));
        let bash = git.ancestors().nth(3).unwrap().join(r"bin\bash.exe");
        let python = "import datetime as d; print(d.datetime.now().astimezone().strftime('%z'))";
        let node = "const m = -new Date().getTimezoneOffset(), h = Math.abs(m) / 60; \
                    console.log((m < 0 ? '-' : '+') + String(h).padStart(2, '0') + '00')";
        [
            ("git", ident.rsplit(' ').next().unwrap().into()),
            ("bash", output(Command::new(bash).args(["-c", "date +%z"]))),
            (
                "python",
                output(Command::new("python").args(["-c", python])),
            ),
            ("node", output(Command::new("node").args(["-e", node]))),
        ]
    }

    #[test]
    #[ignore = "会改整台电脑的时区，只在 CI 上跑"]
    fn system_zone_is_changed_and_restored() {
        let dir = Dir::new("system");
        let home = System.get().unwrap();
        let keeper = Keeper::new(dir.file(), Box::new(System), None);
        for (name, key, expected) in [
            ("Asia/Tokyo", "Tokyo Standard Time", &["+0900"][..]),
            (
                "America/New_York",
                "Eastern Standard Time",
                &["-0500", "-0400"],
            ),
        ] {
            keeper.apply(name).unwrap();
            assert_eq!(output(Command::new("tzutil").arg("/g")), key);
            assert!(keeper.is(name));
            // 受管终端里没有 TZ，这些程序要从 Windows 读到出口的时区
            for (program, shown) in offsets() {
                assert!(
                    expected.contains(&&*shown),
                    "{program} 在 {name} 读到 {shown}"
                );
            }
        }
        keeper.restore().unwrap();
        assert_eq!(System.get().unwrap(), home);
    }
}
