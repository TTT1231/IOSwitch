//! 程序崩溃，和上一次运行是怎么结束的。
//!
//! 运行时留着一个标记文件，正常退出才删掉。下次启动时它还在，就说明上次没有正常退出。

use std::{
    backtrace::Backtrace,
    fs::{self, File},
    io::{self, Write},
    panic::{self, PanicHookInfo},
    path::{Path, PathBuf},
    sync::OnceLock,
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use crate::{Category, Event, Id, Level, Log, Options, Value, event::place};

/// 崩溃时最多等日志写这么久
const FLUSH: Duration = Duration::from_secs(2);
const FRAMES: usize = 40;

/// 标记文件的第一行。后面几行是崩溃时补上的 [`Last`]
#[derive(Serialize, Deserialize)]
struct Run {
    session: String,
    /// 1970 年起的毫秒数
    started: u64,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Last {
    Panic,
    /// Windows 的异常代码，和出错的模块、相对它开头的位置
    Exception {
        code: u32,
        module: String,
        offset: u64,
    },
}

/// 拿着它说明正在运行。正常退出时调用 [`Running::leave`]
pub struct Running {
    file: PathBuf,
}

impl Running {
    /// 先记下上次是怎么结束的，再留下这次的标记，然后开始记崩溃。一个程序只调用一次
    pub fn enter(log: &Log, file: &Path) -> io::Result<Self> {
        if let Some(event) = previous(file) {
            log.record(event);
        }
        let started = SystemTime::now().duration_since(UNIX_EPOCH);
        let run = Run {
            session: log.session().as_str().into(),
            started: started.unwrap_or_default().as_millis() as u64,
        };
        let mut marker = File::create(file)?;
        writeln!(marker, "{}", serde_json::to_string(&run)?)?;
        // 崩溃时来不及再打开文件
        let _ = MARKER.set(marker);
        watch_panics(log.clone());
        #[cfg(windows)]
        windows::watch();
        Ok(Self {
            file: file.to_path_buf(),
        })
    }

    pub fn leave(&self) {
        // 崩溃用的句柄还开着，Windows 上照样能删
        let _ = fs::remove_file(&self.file);
    }
}

static MARKER: OnceLock<File> = OnceLock::new();

fn note(last: &Last) {
    if let (Some(mut marker), Ok(line)) = (MARKER.get(), serde_json::to_string(last)) {
        let _ = writeln!(marker, "{line}");
    }
}

/// 上次没有正常退出时，说明知道的原因
fn previous(file: &Path) -> Option<Event> {
    let text = fs::read_to_string(file).ok()?;
    let mut lines = text.lines();
    let run = lines
        .next()
        .and_then(|line| serde_json::from_str::<Run>(line).ok());
    let last = lines
        .filter_map(|line| serde_json::from_str::<Last>(line).ok())
        .next_back();
    let event = |level, message| {
        let event = Event::new(
            Category::Crash,
            level,
            "app",
            "previous_run_interrupted",
            message,
        );
        let run = run.as_ref();
        event
            .detail(
                "previous_session_id",
                run.and_then(|run| Id::parse(&run.session)),
            )
            .detail(
                "previous_started_ms",
                run.map_or(Value::UNKNOWN, |run| run.started.into()),
            )
    };
    Some(match last {
        Some(Last::Exception {
            code,
            module,
            offset,
        }) => event(Level::Critical, "The previous run crashed")
            .code(Value::hex(code.into()))
            .detail("module", Value::program(Path::new(&module)))
            .detail("offset", Value::hex(offset)),
        Some(Last::Panic) => event(Level::Critical, "The previous run ended in a panic")
            // 崩溃本身在上次的日志里
            .code("panic"),
        None if run.as_ref().is_some_and(|run| before_boot(run.started)) => event(
            Level::Warn,
            "Windows was shut down or restarted during the previous run",
        )
        .code("windows_restarted"),
        None => event(Level::Error, "The previous run did not exit normally").code("unknown"),
    })
}

/// 在这次开机之前
fn before_boot(at: u64) -> bool {
    #[cfg(windows)]
    {
        // SAFETY: 没有参数
        let up = unsafe { ::windows_sys::Win32::System::SystemInformation::GetTickCount64() };
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        at < (now.unwrap_or_default().as_millis() as u64).saturating_sub(up)
    }
    #[cfg(not(windows))]
    {
        let _ = at;
        false
    }
}

/// 短命的程序用：平时不开日志，出错时才写一条。`logs` 还没有时不建，也不写
pub fn watch_tool(logs: PathBuf, component: &'static str) {
    if !logs.is_dir() || TOOL.set((logs, component)).is_err() {
        return;
    }
    let usual = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        let thread = thread::current();
        // 写日志的线程自己出错时不再写
        if thread.name() != Some("log") {
            let fatal = thread.name() == Some("main");
            tell(|component| panicked(component, info, thread.name(), fatal));
        }
        usual(info);
    }));
    #[cfg(windows)]
    windows::watch_tool();
}

static TOOL: OnceLock<(PathBuf, &'static str)> = OnceLock::new();

fn tell(event: impl FnOnce(&'static str) -> Event) {
    let Some((logs, component)) = TOOL.get() else {
        return;
    };
    let log = Log::start(Options::new(logs));
    let exe = std::env::current_exe().unwrap_or_default();
    // 同一个程序换了名字放在几处，当成不同的命令用
    log.record(event(component).detail("program", Value::program(&exe)));
    log.close(FLUSH);
}

fn watch_panics(log: Log) {
    let usual = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        let thread = thread::current();
        let fatal = thread.name() == Some("main");
        log.incident(panicked("app", info, thread.name(), fatal));
        if fatal {
            note(&Last::Panic);
        }
        // 写日志的线程自己出错时等不到
        if thread.name() != Some("log") {
            log.flush(FLUSH);
        }
        usual(info);
    }));
}

fn panicked(
    component: &'static str,
    info: &PanicHookInfo<'_>,
    thread: Option<&str>,
    fatal: bool,
) -> Event {
    let at = info
        .location()
        .map_or(Value::UNKNOWN, |at| place(at.file(), at.line()).into());
    // 拼出来的文字里可能有路径和密钥，只留代码里写死的
    let said = info.payload().downcast_ref::<&'static str>().copied();
    let frames = Backtrace::force_capture().to_string();
    let frames = frames.lines().filter_map(|line| {
        let (number, name) = line.trim().split_once(": ")?;
        number.parse::<u32>().ok()?;
        (name != "<unknown>").then(|| Value::symbol(name))
    });
    Event::new(
        Category::Crash,
        if fatal { Level::Critical } else { Level::Error },
        component,
        "panic",
        "The program panicked",
    )
    .code("panic")
    .detail("location", at)
    .detail("text", said)
    .detail("thread", thread.map_or(Value::UNKNOWN, Value::symbol))
    .detail("fatal", fatal)
    // 发布版不带符号，是空的，靠 `location` 定位
    .detail("frames", Value::list(frames.take(FRAMES)))
}

#[cfg(windows)]
mod windows {
    use std::{
        ffi::c_void,
        path::Path,
        ptr,
        sync::atomic::{AtomicPtr, AtomicU32, Ordering},
    };

    use windows_sys::Win32::{
        Foundation::{CloseHandle, HMODULE},
        System::{
            Diagnostics::Debug::{
                EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS, SetUnhandledExceptionFilter,
            },
            LibraryLoader::{
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
                GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW,
                GetModuleHandleExW,
            },
            Threading::{CreateThread, WaitForSingleObject},
        },
    };

    use super::{Last, note, tell};
    use crate::{Category, Event, Level, Value};

    pub fn watch() {
        // SAFETY: 回调在整个进程期间有效
        unsafe { SetUnhandledExceptionFilter(Some(crashed)) };
    }

    /// 访问了无效内存之类，没有人处理，程序马上要结束。只记一行，再交给系统
    unsafe extern "system" fn crashed(info: *const EXCEPTION_POINTERS) -> i32 {
        // SAFETY: 系统保证指针在回调期间有效
        let record = unsafe { &*(*info).ExceptionRecord };
        let (module, offset) = module_of(record.ExceptionAddress);
        note(&Last::Exception {
            code: record.ExceptionCode as u32,
            module,
            offset,
        });
        EXCEPTION_CONTINUE_SEARCH
    }

    pub fn watch_tool() {
        // SAFETY: 回调在整个进程期间有效
        unsafe { SetUnhandledExceptionFilter(Some(tool_crashed)) };
    }

    static CODE: AtomicU32 = AtomicU32::new(0);
    static ADDRESS: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

    /// 出错的线程可能正拿着分配内存的锁，在它里面写日志会卡死，所以交给新线程，写不完也照样结束
    unsafe extern "system" fn tool_crashed(info: *const EXCEPTION_POINTERS) -> i32 {
        const LIMIT: u32 = 3000;
        // SAFETY: 系统保证指针在回调期间有效；线程句柄只关闭一次
        unsafe {
            let record = &*(*info).ExceptionRecord;
            CODE.store(record.ExceptionCode as u32, Ordering::SeqCst);
            ADDRESS.store(record.ExceptionAddress, Ordering::SeqCst);
            let thread = CreateThread(
                ptr::null(),
                0,
                Some(tell_exception),
                ptr::null(),
                0,
                ptr::null_mut(),
            );
            if !thread.is_null() {
                WaitForSingleObject(thread, LIMIT);
                CloseHandle(thread);
            }
        }
        EXCEPTION_CONTINUE_SEARCH
    }

    unsafe extern "system" fn tell_exception(_: *mut c_void) -> u32 {
        let (module, offset) = module_of(ADDRESS.load(Ordering::SeqCst));
        tell(|component| {
            let event = Event::new(
                Category::Crash,
                Level::Critical,
                component,
                "exception",
                "The program crashed",
            );
            event
                .code(Value::hex(CODE.load(Ordering::SeqCst).into()))
                .detail("module", Value::program(Path::new(&module)))
                .detail("offset", Value::hex(offset))
        });
        0
    }

    /// 地址在哪个程序文件里，离它的开头多远
    fn module_of(address: *const core::ffi::c_void) -> (String, u64) {
        let mut module: HMODULE = ptr::null_mut();
        let mut name = [0u16; 260];
        let flags =
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
        // SAFETY: 地址只用来查，不会读它；缓冲区和长度一致
        let length = unsafe {
            if GetModuleHandleExW(flags, address.cast(), &mut module) == 0 {
                return (String::new(), address as u64);
            }
            GetModuleFileNameW(module, name.as_mut_ptr(), name.len() as u32)
        };
        let path = String::from_utf16_lossy(&name[..length as usize]);
        let file = Path::new(&path).file_name().unwrap_or_default();
        let offset = address as u64 - module as u64;
        (file.to_string_lossy().into_owned(), offset)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn told(text: &str) -> Option<String> {
        let id = getrandom::u64().unwrap();
        let file = std::env::temp_dir().join(format!("ioswitch-running-{id:x}"));
        fs::write(&file, text).unwrap();
        let event = previous(&file);
        fs::remove_file(file).unwrap();
        event.map(|event| format!("{event:?}"))
    }

    #[test]
    fn tells_how_the_previous_run_ended() {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let run = |started: u128| format!("{{\"session\":\"abc\",\"started\":{started}}}\n");
        let ended = told(&run(now.as_millis())).unwrap();
        assert!(
            ended.contains("unknown") && ended.contains("abc"),
            "{ended}"
        );
        #[cfg(windows)]
        assert!(told(&run(1000)).unwrap().contains("windows_restarted"));
        let panicked = told(&format!("{}\"panic\"\n", run(1000))).unwrap();
        assert!(panicked.contains("\"panic\""), "{panicked}");
        // 标记写到一半断电
        assert!(told("{\"ses").unwrap().contains("unknown"));
        assert!(previous(Path::new("没有这个文件")).is_none());
    }
}
