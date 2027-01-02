//! 终端里打开的网页。日常浏览器不认代理变量，会用真实 IP 直连，所以拦下来，
//! 把网址交给 IOSwitch 用账号网页版打开。
//!
//! `localhost` 和本机上的网页文件也一样，不能落到日常浏览器：它没开着时，从终端里启动的会带上断网标记，
//! 之后用户自己用它也上不了外网，还会跟着终端一起关掉。
//!
//! 认 `BROWSER` 的程序直接把网址交给 `ioswitch.exe`。不认的会启动系统默认浏览器：
//! 作业里一出现新进程，Windows 就通知这里，在浏览器联网前结束它。

use std::{
    ffi::OsString,
    io,
    os::windows::{
        ffi::OsStringExt,
        io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    ptr,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, LocalFree},
    System::{
        Diagnostics::Debug::ReadProcessMemory,
        IO::{CreateIoCompletionPort, GetQueuedCompletionStatus, PostQueuedCompletionStatus},
        JobObjects::{
            JOBOBJECT_ASSOCIATE_COMPLETION_PORT, JobObjectAssociateCompletionPortInformation,
            SetInformationJobObject,
        },
        SystemServices::JOB_OBJECT_MSG_NEW_PROCESS,
        Threading::{
            INFINITE, PROCESS_QUERY_INFORMATION, PROCESS_SUSPEND_RESUME, PROCESS_VM_READ,
            THREAD_QUERY_LIMITED_INFORMATION,
        },
    },
    UI::Shell::{ASSOCF_IS_PROTOCOL, ASSOCSTR_EXECUTABLE, AssocQueryStringW, CommandLineToArgvW},
};

use crate::{account::Tool, direct, process::Process};

/// 让认它的程序直接调用 `ioswitch.exe <网址>`
const BROWSER: &str = "BROWSER";
/// gh 先认它。gh 按 Unix 的规则拆命令，路径要加引号、用正斜杠
const GH_BROWSER: &str = "GH_BROWSER";

/// 不管是不是默认浏览器都拦。别的浏览器只有设成默认时才拦，登录链接会用它打开。explorer 会把网址转交给桌面，再打开默认浏览器
const BROWSERS: [&str; 3] = ["chrome.exe", "msedge.exe", "explorer.exe"];
/// 带这些参数的不管：自己指定了数据目录，用不到日常浏览器的登录；没有窗口；
/// 或者是浏览器自己的子进程和后台启动
const OWN_SETUP: [&str; 6] = [
    "type",
    "user-data-dir",
    "profile",
    "headless",
    "contentproc",
    "no-startup-window",
];
/// 停住浏览器后等启动它的程序走完创建步骤，再结束它，免得对方报错
const SETTLE: Duration = Duration::from_millis(200);
const QUIT: usize = 1;
/// [`pause`] 停几次，恢复时也要这么多次
pub(crate) const PAUSES: u32 = 3;

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtSuspendProcess(process: HANDLE) -> i32;
    fn NtGetNextThread(
        process: HANDLE,
        thread: HANDLE,
        access: u32,
        attributes: u32,
        flags: u32,
        next: *mut HANDLE,
    ) -> i32;
    fn NtQueryInformationProcess(
        process: HANDLE,
        class: i32,
        buffer: *mut core::ffi::c_void,
        length: u32,
        needed: *mut u32,
    ) -> i32;
}

/// 新环境里的程序要打开网页时调用 `cli`，盖过原来设的浏览器
pub fn set_browser(env: &mut Vec<(OsString, OsString)>, cli: &Path) {
    env.retain(|(key, _)| {
        let key = key.to_string_lossy();
        !key.eq_ignore_ascii_case(BROWSER) && !key.eq_ignore_ascii_case(GH_BROWSER)
    });
    let path = cli.to_string_lossy().replace('\\', "/");
    env.push((BROWSER.into(), cli.into()));
    env.push((GH_BROWSER.into(), format!("\"{path}\"").into()));
}

/// http 或 https 网址里的主机名，去掉账号和端口
pub fn host(url: &str) -> Option<&str> {
    let (scheme, rest) = url.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let authority = rest.split(['/', '?', '#', '\\']).next()?;
    let address = authority.rsplit('@').next()?;
    let host = match address.strip_prefix('[') {
        Some(rest) => rest.split(']').next()?,
        None => address.split(':').next()?,
    };
    (!host.is_empty()).then_some(host)
}

/// 写成 `file://` 的网页文件
pub fn is_file(target: &str) -> bool {
    target
        .get(..7)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("file://"))
}

/// 浏览器的启动参数里要打开的网址或网页文件，只是打开浏览器时是空的文字，例如 `start chrome`。
/// 自动化用的浏览器返回 `None`
fn page<'a>(args: &'a [String], browser: &str) -> Option<&'a str> {
    let own = args.iter().any(|arg| {
        let name = arg.trim_start_matches('-');
        name.len() < arg.len()
            && OWN_SETUP.iter().any(|own| {
                name.split('=')
                    .next()
                    .is_some_and(|n| n.eq_ignore_ascii_case(own))
            })
    });
    if own {
        return None;
    }
    // 单独一个窗口的网页应用写成 `--app=网址`，有的程序指定用 Edge，写成 `microsoft-edge:网址`
    let bare = |arg: &'a String| {
        let mut forms = ["--app=", "microsoft-edge:"].iter();
        let found = forms.find_map(|form| arg.strip_prefix(form));
        found.unwrap_or(arg)
    };
    let values = || args.iter().map(bare);
    let url = values().find(|arg| host(arg).is_some());
    // explorer 也用来打开文件夹和别的文件，只管它打开的网址
    if url.is_some() || browser == "explorer.exe" {
        return url;
    }
    let file = values().find(|arg| is_file(arg) || Path::new(arg).is_absolute());
    Some(file.unwrap_or_default())
}

/// 系统打开 http 网址用的程序的文件名，小写
pub fn default_browser() -> Option<String> {
    handler("http").map(|path| file_name(&path))
}

/// 系统打开这种链接用的程序。`scheme` 例如 `http`
pub fn handler(scheme: &str) -> Option<PathBuf> {
    let scheme: Vec<u16> = scheme.encode_utf16().chain([0]).collect();
    let mut buffer = [0u16; 1024];
    let mut size = buffer.len() as u32;
    // SAFETY: 字符串以 0 结尾，缓冲区长度如实传入
    let status = unsafe {
        AssocQueryStringW(
            ASSOCF_IS_PROTOCOL,
            ASSOCSTR_EXECUTABLE,
            scheme.as_ptr(),
            ptr::null(),
            buffer.as_mut_ptr(),
            &mut size,
        )
    };
    let text = &buffer[..(size as usize).saturating_sub(1).min(buffer.len())];
    (status == 0 && !text.is_empty()).then(|| OsString::from_wide(text).into())
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase()
}

/// 进程的启动参数，不含程序自己。刚创建时可能还没写好，返回空
pub fn arguments(process: &Process) -> Option<Vec<String>> {
    const COMMAND_LINE: i32 = 60;
    let mut buffer = vec![0usize; 8192];
    // SAFETY: 缓冲区按指针对齐，长度如实传入。开头是 UNICODE_STRING，指向同一个缓冲区里的正文
    unsafe {
        let status = NtQueryInformationProcess(
            process.raw(),
            COMMAND_LINE,
            buffer.as_mut_ptr().cast(),
            size_of_val(&buffer[..]) as u32,
            &mut 0,
        );
        if status < 0 {
            return None;
        }
        let length = (buffer[0] & 0xffff) / 2;
        let text = buffer[1] as *const u16;
        if length == 0 || text.is_null() {
            return None;
        }
        let mut line = std::slice::from_raw_parts(text, length).to_vec();
        line.push(0);
        let mut count = 0;
        let list = CommandLineToArgvW(line.as_ptr(), &mut count);
        if list.is_null() {
            return None;
        }
        let args = (1..count as usize)
            .map(|index| {
                let arg = *list.add(index);
                let length = (0..).take_while(|at| *arg.add(*at) != 0).count();
                String::from_utf16_lossy(std::slice::from_raw_parts(arg, length))
            })
            .collect();
        LocalFree(list.cast());
        Some(args)
    }
}

/// 别的进程启动时的参数块。Windows 没有直接的查法，要从它自己的内存里读，只管 64 位的
struct Block {
    process: Process,
    at: usize,
}

impl Block {
    fn open(pid: u32) -> Option<Self> {
        const BASIC: i32 = 0;
        let process = Process::open_with(pid, PROCESS_QUERY_INFORMATION | PROCESS_VM_READ).ok()?;
        let mut basic = [0usize; 6];
        // SAFETY: 缓冲区和 PROCESS_BASIC_INFORMATION 一样大
        let status = unsafe {
            NtQueryInformationProcess(
                process.raw(),
                BASIC,
                basic.as_mut_ptr().cast(),
                size_of_val(&basic) as u32,
                &mut 0,
            )
        };
        let mut block = Self { process, at: 0 };
        // PEB 里的 ProcessParameters
        block.at = (status >= 0)
            .then(|| block.pointer(basic[1] + 0x20))
            .flatten()?;
        Some(block)
    }

    fn read(&self, from: usize, length: usize) -> Option<Vec<u8>> {
        let mut to = vec![0u8; length];
        let mut done = 0;
        // SAFETY: 目标缓冲区按长度如实传入，对方的地址读不了时返回 0
        let ok = unsafe {
            ReadProcessMemory(
                self.process.raw(),
                from as *const _,
                to.as_mut_ptr().cast(),
                length,
                &mut done,
            )
        };
        (ok != 0 && done == length).then_some(to)
    }

    fn pointer(&self, from: usize) -> Option<usize> {
        let bytes = self.read(from, 8)?;
        Some(u64::from_le_bytes(bytes.try_into().ok()?) as usize)
    }

    fn text(&self, from: usize, length: usize) -> Option<Vec<u16>> {
        let bytes = self.read(from, length)?;
        let pairs = bytes.as_chunks::<2>().0.iter();
        Some(pairs.map(|pair| u16::from_le_bytes(*pair)).collect())
    }
}

/// 进程的当前文件夹
pub fn folder(pid: u32) -> Option<PathBuf> {
    let block = Block::open(pid)?;
    // CurrentDirectory.DosPath
    let length = block.pointer(block.at + 0x38)? & 0xffff;
    let text = block.text(block.pointer(block.at + 0x40)?, length)?;
    (!text.is_empty()).then(|| String::from_utf16_lossy(&text).into())
}

/// 进程的几个环境变量，不分大小写，一次读完环境块
pub fn variables<const N: usize>(pid: u32, names: [&str; N]) -> Option<[Option<String>; N]> {
    let block = Block::open(pid)?;
    // Environment 和 EnvironmentSize
    let (from, size) = (
        block.pointer(block.at + 0x80)?,
        block.pointer(block.at + 0x3f0)?,
    );
    if from == 0 || size == 0 {
        return None;
    }
    let text = block.text(from, size.min(1 << 20))?;
    let mut found = std::array::from_fn(|_| None);
    for item in text.split(|unit| *unit == 0) {
        if item.is_empty() {
            continue;
        }
        let item = String::from_utf16_lossy(item);
        let Some((key, value)) = item.split_once('=') else {
            continue;
        };
        for (slot, name) in found.iter_mut().zip(names) {
            if slot.is_none() && key.eq_ignore_ascii_case(name) {
                *slot = Some(value.to_owned());
            }
        }
    }
    Some(found)
}

/// 进程的一个环境变量，不分大小写
pub fn variable(pid: u32, name: &str) -> Option<String> {
    variables(pid, [name])?.into_iter().next().flatten()
}

/// 刚创建的进程的几个环境变量，环境块还没准备好时等一会儿
pub fn first_variables<const N: usize>(
    process: &Process,
    names: [&str; N],
) -> Option<[Option<String>; N]> {
    let end = Instant::now() + Duration::from_millis(500);
    loop {
        if let Some(found) = variables(process.id(), names) {
            return Some(found);
        }
        if Instant::now() >= end || !process.alive() {
            return None;
        }
        thread::sleep(Duration::from_millis(2));
    }
}

/// 新进程是日常浏览器时，结束它并返回要打开的网址或文件，没有时是空的文字
pub fn intercept(pid: u32, default: Option<&str>) -> Option<String> {
    take(pid, default, false)
}

/// 同 [`intercept`]，用于用户在 Windows 的选择框里选的程序。选的不一定是默认浏览器，打开网址的都拦
pub fn intercept_chosen(pid: u32, default: Option<&str>) -> Option<String> {
    take(pid, default, true)
}

fn take(pid: u32, default: Option<&str>, chosen: bool) -> Option<String> {
    let process = open_new(pid).ok()?;
    let name = file_name(&process.image().ok()?);
    let known = BROWSERS.contains(&name.as_str()) || default == Some(name.as_str());
    if !known && !chosen {
        return None;
    }
    let args = first_arguments(&process)?;
    let url = page(&args, &name)?;
    // 也可能是选了记事本打开文件，不认识的程序只管它打开的网址
    if !known && host(url).is_none() {
        return None;
    }
    let url = url.to_string();
    stop_new(process);
    Some(url)
}

/// 新进程是 `program` 认的应用，又带着 `prefix` 开头的链接时，结束它并返回链接。
/// 网页里点「打开应用」时，浏览器这样启动它
pub fn intercept_app(pid: u32, program: impl Fn(&Path) -> bool, prefix: &str) -> Option<String> {
    let process = open_new(pid).ok()?;
    if !program(&process.image().ok()?) {
        return None;
    }
    let link = first_arguments(&process)?.into_iter().find(|arg| {
        arg.get(..prefix.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
    })?;
    stop_new(process);
    Some(link)
}

/// 进程的父进程号。直接查内核信息，比全系统进程快照快且不易漏掉刚创建的进程
pub(crate) fn parent_id(process: &Process) -> Option<u32> {
    const BASIC: i32 = 0;
    let mut basic = [0usize; 6];
    // SAFETY: 缓冲区和 PROCESS_BASIC_INFORMATION 一样大
    let status = unsafe {
        NtQueryInformationProcess(
            process.raw(),
            BASIC,
            basic.as_mut_ptr().cast(),
            size_of_val(&basic) as u32,
            &mut 0,
        )
    };
    (status >= 0).then_some(basic[5] as u32)
}

/// 刚创建的进程的启动参数，可能还没写好，等一会儿
pub fn first_arguments(process: &Process) -> Option<Vec<String>> {
    let end = Instant::now() + Duration::from_millis(500);
    loop {
        if let Some(args) = arguments(process) {
            return Some(args);
        }
        if Instant::now() >= end || !process.alive() {
            return None;
        }
        thread::sleep(Duration::from_millis(2));
    }
}

/// 打开刚启动的程序，之后交给 [`stop_new`]
pub fn open_new(pid: u32) -> io::Result<Process> {
    Process::open_with(
        pid,
        Process::CONTROL | PROCESS_QUERY_INFORMATION | PROCESS_SUSPEND_RESUME,
    )
}

/// 等主线程建好再停住 [`open_new`] 打开的程序。
/// `JOB_OBJECT_MSG_NEW_PROCESS` 发出时主线程可能还没建好，早于主线程调用 `NtSuspendProcess`
/// 什么也停不住，机器忙时隔几毫秒也未必赶得上
pub(crate) fn pause(process: &Process) {
    const STATUS_NO_MORE_ENTRIES: i32 = 0x8000_001A_u32 as i32;
    let end = Instant::now() + Duration::from_millis(200);
    while Instant::now() < end && process.alive() {
        let mut thread = ptr::null_mut();
        // SAFETY: 句柄具有 PROCESS_QUERY_INFORMATION；取到的线程句柄只用来确认已创建，用完关闭
        let status = unsafe {
            NtGetNextThread(
                process.raw(),
                ptr::null_mut(),
                THREAD_QUERY_LIMITED_INFORMATION,
                0,
                0,
                &mut thread,
            )
        };
        if status == 0 {
            // SAFETY: 上面成功时返回的新句柄
            unsafe { CloseHandle(thread) };
            break;
        }
        if status != STATUS_NO_MORE_ENTRIES {
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    // 建好主线程后仍多停几次，避开 `CreateProcess` 刚恢复主线程的间隙
    for _ in 0..PAUSES {
        // SAFETY: 句柄具有挂起权限
        unsafe { NtSuspendProcess(process.raw()) };
        thread::sleep(Duration::from_millis(1));
    }
}

/// 结束刚启动的程序。先停住它，启动它的程序走完创建步骤后才结束，不然对方会报错
pub fn stop_new(process: Process) {
    pause(&process);
    thread::spawn(move || {
        thread::sleep(SETTLE);
        process.kill(0);
    });
}

struct Port(OwnedHandle);

// SAFETY: 完成端口可以在任意线程使用
unsafe impl Sync for Port {}

/// 看着一个作业。丢弃后不再拦截，不影响作业里的进程
pub struct Watch(Arc<Port>);

impl Drop for Watch {
    fn drop(&mut self) {
        // SAFETY: 端口在 self 存活期间有效
        unsafe { PostQueuedCompletionStatus(self.0.0.as_raw_handle(), 0, QUIT, ptr::null()) };
    }
}

/// 终端的 Shell 所在的作业：除了 [`watch`] 做的，绕过包装程序启动的 `claude` 等也结束，
/// `refuse` 负责说明
pub fn watch_shell(
    job: impl AsHandle,
    open: impl Fn(String) + Send + 'static,
    refuse: impl Fn(u32, Tool) + Clone + Send + 'static,
) -> io::Result<Watch> {
    let default = default_browser();
    watch_new(job, move |pid| {
        if let Some(url) = intercept(pid, default.as_deref()) {
            open(url);
        } else if let Some(found) = direct::find(pid) {
            found.refuse(refuse.clone());
        }
    })
}

/// 拦下作业里打开的日常浏览器，网址交给 `open`。要在作业里有进程之前调用
pub fn watch(job: impl AsHandle, open: impl Fn(String) + Send + 'static) -> io::Result<Watch> {
    let default = default_browser();
    watch_new(job, move |pid| {
        if let Some(url) = intercept(pid, default.as_deref()) {
            open(url);
        }
    })
}

/// 作业里每出现一个新进程就告诉 `found`。要在作业里有进程之前调用，一个作业只能有一个
pub fn watch_new(job: impl AsHandle, found: impl Fn(u32) + Send + 'static) -> io::Result<Watch> {
    // SAFETY: 返回值检查后交给 OwnedHandle；结构体按要求填写，长度如实传入
    let port = unsafe {
        let handle = CreateIoCompletionPort(INVALID_HANDLE_VALUE, ptr::null_mut(), 0, 1);
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let port = Arc::new(Port(OwnedHandle::from_raw_handle(handle)));
        let link = JOBOBJECT_ASSOCIATE_COMPLETION_PORT {
            CompletionKey: ptr::null_mut(),
            CompletionPort: handle,
        };
        if SetInformationJobObject(
            job.as_handle().as_raw_handle(),
            JobObjectAssociateCompletionPortInformation,
            (&raw const link).cast(),
            size_of_val(&link) as u32,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        port
    };
    let queue = port.clone();
    thread::Builder::new()
        .name("ioswitch-links".into())
        .spawn(move || {
            loop {
                let (mut message, mut key, mut pid) = (0, 0, ptr::null_mut());
                // SAFETY: 输出参数都是有效的局部变量
                let ok = unsafe {
                    GetQueuedCompletionStatus(
                        queue.0.as_raw_handle(),
                        &mut message,
                        &mut key,
                        &mut pid,
                        INFINITE,
                    )
                };
                if ok == 0 || key == QUIT {
                    return;
                }
                if message == JOB_OBJECT_MSG_NEW_PROCESS {
                    found(pid as usize as u32);
                }
            }
        })?;
    Ok(Watch(port))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_and_environment_of_another_process_are_read() {
        let dir = std::env::temp_dir().join(format!("ioswitch-中文-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut child = std::process::Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .current_dir(&dir)
            .env("IOSWITCH_TEST_BLOCK", "a=中文")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let found = folder(child.id()).unwrap();
        let value = variable(child.id(), "ioswitch_test_block");
        assert_eq!(variable(child.id(), "IOSWITCH_TEST_NONE"), None);
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(found.canonicalize().unwrap(), dir.canonicalize().unwrap());
        assert_eq!(value.as_deref(), Some("a=中文"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|arg| arg.to_string()).collect()
    }

    #[test]
    fn pages_in_everyday_browsers_are_taken() {
        let login = "https://claude.ai/oauth/authorize?redirect_uri=http%3A%2F%2Flocalhost%3A1455";
        for list in [
            &["--single-argument", login][..],
            &[login],
            &["-osint", "-url", login],
        ] {
            assert_eq!(page(&args(list), "chrome.exe"), Some(login));
        }
        for url in [
            "http://localhost:5173/",
            "http://127.0.0.1:1455/auth/callback",
            "http://[::1]:3000",
        ] {
            for browser in ["chrome.exe", "explorer.exe"] {
                assert_eq!(page(&args(&[url]), browser), Some(url));
            }
        }
        for file in ["file:///C:/report.html", r"C:\做好的 网页\report.html"] {
            let list = args(&["--single-argument", file]);
            assert_eq!(page(&list, "chrome.exe"), Some(file));
            assert_eq!(page(&list, "explorer.exe"), None);
        }
        for list in [&[][..], &["--new-window"], &["--profile-directory=Default"]] {
            assert_eq!(page(&args(list), "chrome.exe"), Some(""), "{list:?}");
            assert_eq!(page(&args(list), "explorer.exe"), None, "{list:?}");
        }
        for form in ["--app=", "microsoft-edge:"] {
            let list = args(&["--single-argument", &format!("{form}{login}")]);
            assert_eq!(page(&list, "msedge.exe"), Some(login));
        }
        // 只指定端口和代理，用的还是日常浏览器自己的数据
        let debug = args(&["--remote-debugging-port=9222", "--proxy-server=x:1", login]);
        assert_eq!(page(&debug, "chrome.exe"), Some(login));
        for list in [
            &["--no-startup-window", "/prefetch:5"][..],
            &["-contentproc", "--channel=1", "tab"],
            &["--type=renderer", login],
            &["--user-data-dir=C:\\Temp\\x", login],
            &["--headless=new", login],
            &["-profile", "C:\\x", login],
        ] {
            assert_eq!(page(&args(list), "chrome.exe"), None, "{list:?}");
        }
    }

    #[test]
    fn host_ignores_account_port_and_path() {
        assert_eq!(
            host("https://auth.openai.com/a?b=c"),
            Some("auth.openai.com")
        );
        assert_eq!(
            host("HTTPS://claude.ai@evil.test:8443#x"),
            Some("evil.test")
        );
        assert_eq!(host("http://[::1]:80/"), Some("::1"));
        assert_eq!(host("https://"), None);
        assert_eq!(host("ftp://a.test/"), None);
    }

    #[test]
    fn gh_can_split_a_path_with_spaces() {
        let mut env = vec![
            ("browser".into(), "chrome".into()),
            ("X".into(), "1".into()),
        ];
        set_browser(&mut env, Path::new(r"C:\Users\a b\cli\ioswitch.exe"));
        let expected = [
            ("X", "1"),
            (BROWSER, r"C:\Users\a b\cli\ioswitch.exe"),
            (GH_BROWSER, r#""C:/Users/a b/cli/ioswitch.exe""#),
        ];
        assert_eq!(env, expected.map(|(key, value)| (key.into(), value.into())));
    }
}
