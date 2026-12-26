//! 终端里打开的网页。日常浏览器不认代理变量，会用真实 IP 直连，所以拦下来，
//! 把网址交给 IOSwitch 用账号网页版打开。
//!
//! 本机网页也拦，由 IOSwitch 用日常浏览器打开。日常浏览器没开着时，从终端里启动的会带上断网标记，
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
    time::Duration,
};

use windows_sys::Win32::{
    Foundation::{HANDLE, INVALID_HANDLE_VALUE, LocalFree},
    System::{
        IO::{CreateIoCompletionPort, GetQueuedCompletionStatus, PostQueuedCompletionStatus},
        JobObjects::{
            JOBOBJECT_ASSOCIATE_COMPLETION_PORT, JobObjectAssociateCompletionPortInformation,
            SetInformationJobObject,
        },
        SystemServices::JOB_OBJECT_MSG_NEW_PROCESS,
        Threading::{INFINITE, PROCESS_SUSPEND_RESUME},
    },
    UI::Shell::{ASSOCF_IS_PROTOCOL, ASSOCSTR_EXECUTABLE, AssocQueryStringW, CommandLineToArgvW},
};

use crate::process::Process;

/// 让认它的程序直接调用 `ioswitch.exe <网址>`
const BROWSER: &str = "BROWSER";
/// gh 先认它。gh 按 Unix 的规则拆命令，路径要加引号、用正斜杠
const GH_BROWSER: &str = "GH_BROWSER";

/// 不管是不是默认浏览器都拦。explorer 会把网址转交给桌面，再打开默认浏览器
const BROWSERS: [&str; 4] = ["chrome.exe", "msedge.exe", "firefox.exe", "explorer.exe"];
/// 带这些参数的是自动化或自己配好的浏览器，不是打开登录页
const OWN_SETUP: [&str; 7] = [
    "type",
    "user-data-dir",
    "profile",
    "headless",
    "proxy-server",
    "remote-debugging-port",
    "remote-debugging-pipe",
];
/// 停住浏览器后等启动它的程序走完创建步骤，再结束它，免得对方报错
const SETTLE: Duration = Duration::from_millis(200);
const QUIT: usize = 1;

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtSuspendProcess(process: HANDLE) -> i32;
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

/// 本机上的网页不出这台电脑，照常用日常浏览器打开
pub fn is_local(url: &str) -> bool {
    host(url).is_some_and(|host| {
        let host = host.trim_end_matches('.');
        host.eq_ignore_ascii_case("localhost")
            || host.to_ascii_lowercase().ends_with(".localhost")
            || host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    })
}

/// 本机硬盘上的路径。网络上的不算，打开它要联网
fn on_disk(path: &str) -> bool {
    matches!(path.as_bytes(), [drive, b':', b'\\' | b'/', ..] if drive.is_ascii_alphabetic())
}

/// 本机硬盘上的网页文件，写成 `file:///C:/…`
pub fn is_file(target: &str) -> bool {
    target
        .split_at_checked(8)
        .is_some_and(|(scheme, path)| scheme.eq_ignore_ascii_case("file:///") && on_disk(path))
}

/// 不出这台电脑的，用日常浏览器打开
pub fn stays_here(target: &str) -> bool {
    is_local(target) || is_file(target) || on_disk(target)
}

/// 浏览器的启动参数里要打开的网页，外部的优先。自动化用的浏览器返回空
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
    let find = |wanted: fn(&str) -> bool| args.iter().map(String::as_str).find(|arg| wanted(arg));
    let external = find(|arg| host(arg).is_some() && !is_local(arg));
    // explorer 也用来打开文件夹，它打开的网页由桌面启动，本来就不带断网标记
    if external.is_some() || browser == "explorer.exe" {
        return external;
    }
    find(is_local).or_else(|| find(stays_here))
}

/// 系统打开 http 网址用的程序的文件名，小写
pub fn default_browser() -> Option<String> {
    default_program().map(|path| file_name(&path))
}

/// 系统打开 http 网址用的程序
pub fn default_program() -> Option<PathBuf> {
    let scheme: Vec<u16> = "http\0".encode_utf16().collect();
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

/// 新进程是要打开网页的浏览器时，结束它并返回网址或文件
pub fn intercept(pid: u32, default: Option<&str>) -> Option<String> {
    let process = open_new(pid).ok()?;
    let name = file_name(&process.image().ok()?);
    if !BROWSERS.contains(&name.as_str()) && default != Some(name.as_str()) {
        return None;
    }
    let args = (0..20).find_map(|_| {
        arguments(&process).or_else(|| {
            thread::sleep(Duration::from_millis(1));
            None
        })
    })?;
    let url = page(&args, &name)?.to_string();
    stop_new(process);
    Some(url)
}

/// 打开刚启动的程序，之后交给 [`stop_new`]
pub fn open_new(pid: u32) -> io::Result<Process> {
    Process::open_with(pid, Process::CONTROL | PROCESS_SUSPEND_RESUME)
}

/// 结束刚启动的程序。先停住它，启动它的程序走完创建步骤后才结束，不然对方会报错
pub fn stop_new(process: Process) {
    // 第一次可能早于主线程创建，隔一会儿再停一次
    for _ in 0..3 {
        // SAFETY: 句柄具有挂起权限
        unsafe { NtSuspendProcess(process.raw()) };
        thread::sleep(Duration::from_millis(2));
    }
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

/// 拦下作业里打开网页的日常浏览器，网址交给 `open`。要在作业里有进程之前调用
pub fn watch(job: impl AsHandle, open: impl Fn(String) + Send + 'static) -> io::Result<Watch> {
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
            let default = default_browser();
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
                if message == JOB_OBJECT_MSG_NEW_PROCESS
                    && let Some(url) = intercept(pid as usize as u32, default.as_deref())
                {
                    open(url);
                }
            }
        })?;
    Ok(Watch(port))
}

#[cfg(test)]
mod tests {
    use super::*;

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
        for here in [
            "http://localhost:5173/",
            "http://127.0.0.1:1455/auth/callback",
            "http://[::1]:3000",
            "file:///C:/report.html",
            r"C:\做好的 网页\report.html",
        ] {
            let list = args(&["--single-argument", here]);
            assert_eq!(page(&list, "chrome.exe"), Some(here));
            assert_eq!(page(&list, "explorer.exe"), None, "{here}");
            assert!(stays_here(here));
            assert_eq!(page(&args(&[here, login]), "chrome.exe"), Some(login));
        }
        for list in [
            &[][..],
            &["file://server/share/report.html"],
            &["file://///server/share/report.html"],
            &[r"\\server\share\report.html"],
            &["report.html"],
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
        assert!(!is_local("https://localhost.evil.test/"));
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
