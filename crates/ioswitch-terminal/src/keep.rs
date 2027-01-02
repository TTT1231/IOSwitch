//! 改 Windows 的设置之前，先把原来的存进文件，IOSwitch 不管怎么没的都能复原：
//!
//! - 正常退出、停止档案：自己复原。
//! - 崩溃、被强制结束：`watch` 是另一个进程，发现桌面端没了就复原。
//! - 断电、直接关机：RunOnce 在下次登录时复原；再打开 IOSwitch 时也会复原。

use std::{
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

use serde::{Serialize, de::DeserializeOwned};
use windows_sys::Win32::{
    Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
    System::{
        Registry::{HKEY_CURRENT_USER, REG_SZ, RegDeleteKeyValueW, RegSetKeyValueW},
        Threading::CREATE_NO_WINDOW,
    },
    UI::WindowsAndMessaging::{
        HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE,
    },
};

const RUN_ONCE: &str = r"Software\Microsoft\Windows\CurrentVersion\RunOnce";

pub(crate) fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain(Some(0)).collect()
}

/// 哪一种设置
pub(crate) struct Kind {
    /// 桌面端程序的内部入口：`<command> watch|restore <文件>`
    pub command: &'static str,
    /// RunOnce 里的名字
    pub run_once: &'static str,
}

/// 存着原来设置的文件，和守着的进程
pub(crate) struct Store {
    kind: Kind,
    file: PathBuf,
    /// 桌面端程序，用来在自己没了以后复原。测试不设
    program: Option<PathBuf>,
    /// 守着的进程。它等着的管道一断就复原
    watcher: Mutex<Option<Child>>,
}

impl Store {
    pub fn new(kind: Kind, file: PathBuf, program: Option<PathBuf>) -> Self {
        Self {
            kind,
            file,
            program,
            watcher: Mutex::new(None),
        }
    }

    /// 桌面端和守着的进程可能同时动，排队来
    pub fn lock(&self) -> io::Result<File> {
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.file.with_extension("lock"))?;
        file.lock()?;
        Ok(file)
    }

    pub fn load<T: DeserializeOwned>(&self) -> Option<T> {
        serde_json::from_slice(&fs::read(&self.file).ok()?).ok()
    }

    /// 写一半断电也不能丢了原来的设置，先写到旁边再换上
    pub fn save(&self, record: &impl Serialize) -> io::Result<()> {
        let next = self.file.with_extension("tmp");
        let file = File::create(&next)?;
        serde_json::to_writer(&file, record)?;
        file.sync_all()?;
        drop(file);
        fs::rename(next, &self.file)
    }

    pub fn forget(&self) -> io::Result<()> {
        match fs::remove_file(&self.file) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        if self.program.is_some() {
            self.run_once(None)?;
        }
        // 管道断开，守着的进程发现没有要复原的就退出
        self.watcher
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        Ok(())
    }

    /// 准备好自己没了以后怎么复原。没准备成也照常改：下次打开 IOSwitch 时还会复原
    pub fn guard(&self) {
        let Some(program) = &self.program else {
            return;
        };
        let _ = self.run_once(Some(&format!(
            "\"{}\" {} restore \"{}\"",
            program.display(),
            self.kind.command,
            self.file.display()
        )));
        let mut watcher = self.watcher.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(child) = watcher.as_mut()
            && matches!(child.try_wait(), Ok(None))
        {
            return;
        }
        *watcher = Command::new(program)
            .args([self.kind.command, "watch"])
            .arg(&self.file)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .ok();
    }

    /// 下次登录 Windows 时执行一次。给 `None` 就取消
    fn run_once(&self, command: Option<&str>) -> io::Result<()> {
        let (path, name) = (wide(RUN_ONCE), wide(self.kind.run_once));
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
}

/// 等桌面端没了再复原。桌面端拿着管道的另一头，它怎么结束的都会断开
pub(crate) fn watch(
    mut pipe: impl Read,
    restore: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let _ = pipe.read_to_end(&mut vec![]);
    restore()
}

/// 桌面端程序启动时先看是不是内部入口。是的话做完返回真，不打开窗口
pub(crate) fn invoked(
    args: &[OsString],
    command: &str,
    restore: impl FnOnce(&Path) -> io::Result<()>,
) -> bool {
    let [own, action, file] = args else {
        return false;
    };
    if own != command {
        return false;
    }
    let restore = || restore(Path::new(file));
    let _ = match action.to_str() {
        Some("watch") => watch(io::stdin(), restore),
        Some("restore") => restore(),
        _ => Ok(()),
    };
    true
}

/// 通知任务栏时钟和开着的程序。在别的线程里发：有窗口不响应时，不能一直等着它
pub(crate) fn announce() {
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
