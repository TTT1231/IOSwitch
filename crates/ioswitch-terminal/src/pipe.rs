//! 命名管道。只允许本机当前用户访问，拒绝远程连接，不开 TCP 端口。
//! 读写都能设期限和取消条件：对方卡住时等待方能脱身，停档时立刻放弃等待。

use std::{
    io,
    mem::zeroed,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr,
    sync::Mutex,
    time::{Duration, Instant},
};

use serde::{Serialize, de::DeserializeOwned};
use windows_sys::Win32::{
    Foundation::{
        ERROR_ACCESS_DENIED, ERROR_BROKEN_PIPE, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING,
        ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE,
        INVALID_HANDLE_VALUE, LocalFree, WAIT_OBJECT_0,
    },
    Security::{
        Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1},
        PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
    },
    Storage::FileSystem::{
        CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, OPEN_EXISTING,
        PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, WriteFile,
    },
    System::{
        IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
        Pipes::{
            ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId,
            GetNamedPipeServerProcessId, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT, WaitNamedPipeW,
        },
        Threading::{CreateEventW, ResetEvent, SetEvent, WaitForSingleObject},
    },
};

use crate::{
    process,
    protocol::{self, DecodeError, MAX_FRAME},
};

const BUFFER: u32 = 64 * 1024;
const POLL: Duration = Duration::from_millis(50);

/// 桌面端常驻管道的名字，按当前用户和登录会话区分
pub fn default_name() -> io::Result<String> {
    Ok(format!(
        r"\\.\pipe\ioswitch-{}-{}",
        process::user_sid()?,
        process::current_session()
    ))
}

/// 一次启动独有的管道，`ticket` 是随机编号
pub fn launch_name(ticket: &str) -> io::Result<String> {
    Ok(format!("{}-launch-{ticket}", default_name()?))
}

/// 本程序能接受的管道名：只能是当前用户、当前会话的 ioswitch 管道
pub fn is_own_name(name: &str) -> bool {
    default_name().is_ok_and(|prefix| name == prefix || name.starts_with(&format!("{prefix}-")))
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

/// 等待到什么时候、什么情况下放弃
#[derive(Clone, Copy)]
pub struct Wait<'a> {
    pub deadline: Option<Instant>,
    pub cancel: Option<&'a (dyn Fn() -> bool + Sync)>,
}

impl<'a> Wait<'a> {
    pub const FOREVER: Wait<'static> = Wait {
        deadline: None,
        cancel: None,
    };

    pub fn up_to(timeout: Duration) -> Self {
        Self {
            deadline: Some(Instant::now() + timeout),
            cancel: None,
        }
    }

    pub fn until(deadline: Instant) -> Self {
        Self {
            deadline: Some(deadline),
            cancel: None,
        }
    }

    pub fn or_cancel(self, cancel: &'a (dyn Fn() -> bool + Sync)) -> Self {
        Self {
            cancel: Some(cancel),
            ..self
        }
    }

    fn expired(&self) -> Option<io::Error> {
        if self.cancel.is_some_and(|cancel| cancel()) {
            return Some(io::Error::new(io::ErrorKind::Interrupted, "已取消"));
        }
        if self
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            return Some(io::Error::new(io::ErrorKind::TimedOut, "等待超时"));
        }
        None
    }
}

struct Event(OwnedHandle);

impl Event {
    fn new() -> io::Result<Self> {
        // SAFETY: 手动复位的事件，返回值检查后交给 OwnedHandle
        unsafe {
            let handle = CreateEventW(ptr::null(), 1, 0, ptr::null());
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(OwnedHandle::from_raw_handle(handle)))
        }
    }
}

/// 一条已连接的管道。读和写各用一个事件，可以在两个线程里同时进行
pub struct Pipe {
    handle: OwnedHandle,
    read: Mutex<Event>,
    write: Mutex<Event>,
}

// SAFETY: 句柄可以跨线程使用，读写各自加锁
unsafe impl Send for Pipe {}
unsafe impl Sync for Pipe {}

#[derive(Debug)]
pub enum ReceiveError {
    Io(io::Error),
    Decode(DecodeError),
}

impl std::fmt::Display for ReceiveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(f, "{error}"),
            Self::Decode(DecodeError::Version(v)) => write!(f, "协议版本 {v} 不兼容"),
            Self::Decode(DecodeError::Invalid(e)) => write!(f, "消息无效：{e}"),
        }
    }
}

impl From<io::Error> for ReceiveError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl Pipe {
    fn new(handle: OwnedHandle) -> io::Result<Self> {
        Ok(Self {
            handle,
            read: Mutex::new(Event::new()?),
            write: Mutex::new(Event::new()?),
        })
    }

    /// 发起一次重叠 I/O 并等它完成。期限到或取消时撤销这次 I/O，等撤销完成再返回，
    /// 保证 OVERLAPPED 不会在系统还在用时被释放
    fn overlapped(
        &self,
        event: &Event,
        wait: Wait,
        start: impl FnOnce(*mut OVERLAPPED) -> i32,
    ) -> io::Result<u32> {
        let handle = self.handle.as_raw_handle();
        // SAFETY: OVERLAPPED 在本函数返回前一直有效；事件句柄有效
        unsafe {
            let mut overlapped: OVERLAPPED = zeroed();
            overlapped.hEvent = event.0.as_raw_handle();
            ResetEvent(overlapped.hEvent);
            if start(&mut overlapped) == 0 {
                let error = GetLastError();
                if error != ERROR_IO_PENDING {
                    return Err(io::Error::from_raw_os_error(error as i32));
                }
            }
            loop {
                if WaitForSingleObject(overlapped.hEvent, POLL.as_millis() as u32) == WAIT_OBJECT_0
                {
                    break;
                }
                if let Some(error) = wait.expired() {
                    CancelIoEx(handle, &overlapped);
                    let mut done = 0;
                    GetOverlappedResult(handle, &overlapped, &mut done, 1);
                    return Err(error);
                }
            }
            let mut done = 0;
            if GetOverlappedResult(handle, &overlapped, &mut done, 0) == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(done)
        }
    }

    fn read_exact(&self, buffer: &mut [u8], wait: Wait) -> io::Result<()> {
        let event = self.read.lock().unwrap_or_else(|e| e.into_inner());
        let mut filled = 0;
        while filled < buffer.len() {
            let rest = &mut buffer[filled..];
            let read = self.overlapped(&event, wait, |overlapped| {
                // SAFETY: 缓冲区在 I/O 完成前一直有效
                unsafe {
                    ReadFile(
                        self.handle.as_raw_handle(),
                        rest.as_mut_ptr(),
                        rest.len() as u32,
                        ptr::null_mut(),
                        overlapped,
                    )
                }
            })?;
            if read == 0 {
                return Err(io::Error::from_raw_os_error(ERROR_BROKEN_PIPE as i32));
            }
            filled += read as usize;
        }
        Ok(())
    }

    fn write_all(&self, bytes: &[u8], wait: Wait) -> io::Result<()> {
        let event = self.write.lock().unwrap_or_else(|e| e.into_inner());
        let mut sent = 0;
        while sent < bytes.len() {
            let rest = &bytes[sent..];
            let written = self.overlapped(&event, wait, |overlapped| {
                // SAFETY: 缓冲区在 I/O 完成前一直有效
                unsafe {
                    WriteFile(
                        self.handle.as_raw_handle(),
                        rest.as_ptr(),
                        rest.len() as u32,
                        ptr::null_mut(),
                        overlapped,
                    )
                }
            })?;
            sent += written as usize;
        }
        Ok(())
    }

    pub fn read_frame(&self, wait: Wait) -> io::Result<Vec<u8>> {
        let mut size = [0u8; 4];
        self.read_exact(&mut size, wait)?;
        let size = u32::from_le_bytes(size) as usize;
        if size > MAX_FRAME {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "消息过大"));
        }
        let mut body = vec![0u8; size];
        self.read_exact(&mut body, wait)?;
        Ok(body)
    }

    pub fn write_frame(&self, body: &[u8], wait: Wait) -> io::Result<()> {
        if body.len() > MAX_FRAME {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "消息过大"));
        }
        let mut frame = (body.len() as u32).to_le_bytes().to_vec();
        frame.extend_from_slice(body);
        self.write_all(&frame, wait)
    }

    pub fn send<T: Serialize>(&self, message: &T) -> io::Result<()> {
        self.write_frame(
            &protocol::encode(message),
            Wait::up_to(Duration::from_secs(10)),
        )
    }

    pub fn receive<T: DeserializeOwned>(&self, wait: Wait) -> Result<T, ReceiveError> {
        let body = self.read_frame(wait)?;
        protocol::decode(&body).map_err(ReceiveError::Decode)
    }

    /// 读一条原始消息，交给调用方按版本解码
    pub fn receive_raw(&self, wait: Wait) -> io::Result<Vec<u8>> {
        self.read_frame(wait)
    }

    /// 服务端：连到这条管道的进程
    pub fn client_pid(&self) -> io::Result<u32> {
        let mut pid = 0;
        // SAFETY: 输出指针有效
        if unsafe { GetNamedPipeClientProcessId(self.handle.as_raw_handle(), &mut pid) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(pid)
    }

    pub(crate) fn raw(&self) -> HANDLE {
        self.handle.as_raw_handle()
    }

    /// 客户端：创建这条管道的进程
    pub fn server_pid(&self) -> io::Result<u32> {
        let mut pid = 0;
        // SAFETY: 输出指针有效
        if unsafe { GetNamedPipeServerProcessId(self.handle.as_raw_handle(), &mut pid) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(pid)
    }
}

/// 谁能访问管道
struct Security(PSECURITY_DESCRIPTOR);

// SAFETY: 描述符只读，在 Listener 存活期间有效
unsafe impl Send for Security {}
unsafe impl Sync for Security {}

impl Security {
    fn current_user() -> io::Result<Self> {
        Self::new(&format!("D:P(A;;GA;;;{})", process::user_sid()?))
    }

    fn new(sddl: &str) -> io::Result<Self> {
        let sddl = wide(sddl);
        let mut descriptor = ptr::null_mut();
        // SAFETY: 输入以 0 结尾，输出由 LocalFree 释放
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                ptr::null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(descriptor))
    }
}

impl Drop for Security {
    fn drop(&mut self) {
        // SAFETY: 由 ConvertStringSecurityDescriptorToSecurityDescriptorW 分配
        unsafe { LocalFree(self.0.cast()) };
    }
}

/// 服务端。始终留一个等待连接的实例，保证管道名一直属于本进程
pub struct Listener {
    name: Vec<u16>,
    security: Security,
    pending: Mutex<Option<OwnedHandle>>,
}

impl Listener {
    /// 创建第一个实例，只允许当前用户访问。同名管道已存在时失败，不和别的程序共用名字
    pub fn bind(name: &str) -> io::Result<Self> {
        Self::bind_as(name, Security::current_user()?)
    }

    /// 和 [`Self::bind`] 一样，由 `sddl` 决定谁能访问
    pub(crate) fn bind_for(name: &str, sddl: &str) -> io::Result<Self> {
        Self::bind_as(name, Security::new(sddl)?)
    }

    fn bind_as(name: &str, security: Security) -> io::Result<Self> {
        let listener = Self {
            name: wide(name),
            security,
            pending: Mutex::new(None),
        };
        let first = listener.instance(true).map_err(|error| {
            if error.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) {
                io::Error::new(io::ErrorKind::AddrInUse, "管道名已被占用")
            } else {
                error
            }
        })?;
        *listener.pending.lock().unwrap_or_else(|e| e.into_inner()) = Some(first);
        Ok(listener)
    }

    fn instance(&self, first: bool) -> io::Result<OwnedHandle> {
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.security.0,
            bInheritHandle: 0,
        };
        let mut open = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
        if first {
            open |= FILE_FLAG_FIRST_PIPE_INSTANCE;
        }
        // SAFETY: 名字以 0 结尾，安全属性在调用期间有效
        let handle = unsafe {
            CreateNamedPipeW(
                self.name.as_ptr(),
                open,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                BUFFER,
                BUFFER,
                0,
                &attributes,
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: 句柄有效，只交给 OwnedHandle 一次
        Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
    }

    /// 等下一个连接。连上后立刻补一个新实例
    pub fn accept(&self, wait: Wait) -> io::Result<Pipe> {
        let handle = match self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            Some(handle) => handle,
            None => self.instance(false)?,
        };
        let pipe = Pipe::new(handle)?;
        let event = Event::new()?;
        let connected = pipe.overlapped(&event, wait, |overlapped| {
            // SAFETY: 句柄和 OVERLAPPED 都有效
            unsafe {
                let ok = ConnectNamedPipe(pipe.handle.as_raw_handle(), overlapped);
                if ok == 0 && GetLastError() == ERROR_PIPE_CONNECTED {
                    // 对方抢先连上了。这时系统既不改状态也不通知，不自己补上就会一直等
                    (*overlapped).Internal = 0;
                    SetEvent((*overlapped).hEvent);
                    return 1;
                }
                ok
            }
        });
        match connected {
            Ok(_) => {
                if let Ok(next) = self.instance(false) {
                    *self.pending.lock().unwrap_or_else(|e| e.into_inner()) = Some(next);
                }
                Ok(pipe)
            }
            Err(error) => {
                // 没连上的实例留给下一次 accept，管道名仍然属于本进程。
                // 对方连上又马上退出的，这个实例再也连不上了，要换一个
                let waiting = [io::ErrorKind::Interrupted, io::ErrorKind::TimedOut];
                let next = match waiting.contains(&error.kind()) {
                    true => pipe.handle,
                    false => self.instance(false).unwrap_or(pipe.handle),
                };
                *self.pending.lock().unwrap_or_else(|e| e.into_inner()) = Some(next);
                Err(error)
            }
        }
    }
}

/// 连接管道。桌面端没开时返回 `NotFound`
pub fn connect(name: &str, wait: Wait) -> io::Result<Pipe> {
    connect_with(name, GENERIC_READ | GENERIC_WRITE, wait)
}

/// 和 [`connect`] 一样，只要 `access` 这些权限
pub(crate) fn connect_with(name: &str, access: u32, wait: Wait) -> io::Result<Pipe> {
    let wide_name = wide(name);
    loop {
        // SAFETY: 名字以 0 结尾；只允许对方以识别级别查看本进程身份，不能冒用
        let handle = unsafe {
            CreateFileW(
                wide_name.as_ptr(),
                access,
                0,
                ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                ptr::null_mut(),
            )
        };
        if handle != INVALID_HANDLE_VALUE {
            // SAFETY: 句柄有效，只交给 OwnedHandle 一次
            return Pipe::new(unsafe { OwnedHandle::from_raw_handle(handle) });
        }
        // SAFETY: 读取刚才调用的错误码
        let error = unsafe { GetLastError() };
        if error == ERROR_FILE_NOT_FOUND {
            return Err(io::Error::new(io::ErrorKind::NotFound, "管道不存在"));
        }
        if error != ERROR_PIPE_BUSY {
            return Err(io::Error::from_raw_os_error(error as i32));
        }
        if let Some(error) = wait.expired() {
            return Err(error);
        }
        // SAFETY: 名字以 0 结尾
        unsafe { WaitNamedPipeW(wide_name.as_ptr(), POLL.as_millis() as u32) };
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::atomic::{AtomicBool, Ordering},
        thread,
    };

    use super::*;
    use crate::protocol::{Request, Shell};

    fn test_name(tag: &str) -> String {
        format!(
            "{}-test-{tag}-{}",
            default_name().unwrap(),
            crate::protocol::ticket()
        )
    }

    /// 刚敲就按了 Ctrl+C 的，连上马上又断开，不能让后面的都连不上
    #[test]
    fn client_that_left_early_does_not_block_the_next() {
        let name = test_name("gone");
        let listener = Listener::bind(&name).unwrap();
        drop(connect(&name, Wait::up_to(Duration::from_secs(5))).unwrap());
        let first = listener.accept(Wait::up_to(Duration::from_secs(5)));
        // 有的系统把它当成连上了，读的时候才知道断开
        assert!(
            first.is_err()
                || first.is_ok_and(|pipe| {
                    pipe.receive_raw(Wait::up_to(Duration::from_secs(5)))
                        .is_err()
                })
        );
        let client = thread::spawn(move || {
            connect(&name, Wait::up_to(Duration::from_secs(5))).map(|pipe| pipe.server_pid())
        });
        listener
            .accept(Wait::up_to(Duration::from_secs(5)))
            .unwrap();
        client.join().unwrap().unwrap().unwrap();
    }

    /// 对方可能抢在 `accept` 之前就连上了，这时系统不会再通知一次
    #[test]
    fn client_may_connect_before_accept() {
        let name = test_name("early");
        let listener = Listener::bind(&name).unwrap();
        for _ in 0..3 {
            let _client = connect(&name, Wait::up_to(Duration::from_secs(5))).unwrap();
            let begun = Instant::now();
            listener
                .accept(Wait::up_to(Duration::from_secs(5)))
                .unwrap();
            assert!(begun.elapsed() < Duration::from_secs(1));
        }
    }

    #[test]
    fn frames_round_trip_and_peers_are_known() {
        let name = test_name("frame");
        let listener = Listener::bind(&name).unwrap();
        let client_name = name.clone();
        let client = thread::spawn(move || {
            let pipe = connect(&client_name, Wait::up_to(Duration::from_secs(5))).unwrap();
            assert_eq!(pipe.server_pid().unwrap(), std::process::id());
            pipe.send(&Request::Status { connection: None }).unwrap();
            pipe.receive::<Request>(Wait::up_to(Duration::from_secs(5)))
                .unwrap()
        });
        let pipe = listener
            .accept(Wait::up_to(Duration::from_secs(5)))
            .unwrap();
        assert_eq!(pipe.client_pid().unwrap(), std::process::id());
        let request: Request = pipe.receive(Wait::up_to(Duration::from_secs(5))).unwrap();
        assert_eq!(request, Request::Status { connection: None });
        let reply = Request::Connect {
            mode: crate::protocol::Mode::Plain,
            shell: Shell::Cmd,
            cwd: "D:\\中文 目录".into(),
            connection: None,
        };
        pipe.send(&reply).unwrap();
        assert_eq!(client.join().unwrap(), reply);
    }

    #[test]
    fn second_owner_of_the_same_name_is_refused() {
        let name = test_name("owner");
        let _first = Listener::bind(&name).unwrap();
        let error = Listener::bind(&name).err().expect("同名管道应当被拒绝");
        assert_eq!(error.kind(), io::ErrorKind::AddrInUse);
    }

    #[test]
    fn missing_pipe_is_not_found() {
        let error = connect(&test_name("none"), Wait::up_to(Duration::from_secs(1)))
            .err()
            .unwrap();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn waits_can_time_out_or_be_cancelled() {
        let name = test_name("wait");
        let listener = Listener::bind(&name).unwrap();
        let started = Instant::now();
        let error = listener
            .accept(Wait::up_to(Duration::from_millis(200)))
            .err()
            .unwrap();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(2));

        // 超时后管道名仍然可用
        let client_name = name.clone();
        let client = thread::spawn(move || {
            connect(&client_name, Wait::up_to(Duration::from_secs(5))).unwrap()
        });
        let pipe = listener
            .accept(Wait::up_to(Duration::from_secs(5)))
            .unwrap();
        let _client = client.join().unwrap();
        static STOP: AtomicBool = AtomicBool::new(false);
        let stopper = thread::spawn(|| {
            thread::sleep(Duration::from_millis(200));
            STOP.store(true, Ordering::SeqCst);
        });
        let cancel = || STOP.load(Ordering::SeqCst);
        let error = pipe
            .read_frame(Wait::FOREVER.or_cancel(&cancel))
            .err()
            .unwrap();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        stopper.join().unwrap();
    }

    #[test]
    fn oversized_frames_are_rejected() {
        let name = test_name("size");
        let listener = Listener::bind(&name).unwrap();
        let client_name = name.clone();
        let client = thread::spawn(move || {
            let pipe = connect(&client_name, Wait::up_to(Duration::from_secs(5))).unwrap();
            let size = (MAX_FRAME as u32 + 1).to_le_bytes();
            pipe.write_all(&size, Wait::up_to(Duration::from_secs(5)))
                .unwrap();
            pipe
        });
        let pipe = listener
            .accept(Wait::up_to(Duration::from_secs(5)))
            .unwrap();
        let _client = client.join().unwrap();
        let error = pipe
            .read_frame(Wait::up_to(Duration::from_secs(5)))
            .err()
            .unwrap();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn only_own_names_are_accepted() {
        assert!(is_own_name(&default_name().unwrap()));
        assert!(is_own_name(&launch_name("abc").unwrap()));
        assert!(!is_own_name(r"\\.\pipe\other"));
        assert!(!is_own_name(&format!("{}x", default_name().unwrap())));
    }

    /// 管道的访问控制表里只有当前用户一项，不继承别的权限
    #[test]
    fn only_the_current_user_may_open_the_pipe() {
        use windows_sys::Win32::Security::{
            Authorization::{
                ConvertSecurityDescriptorToStringSecurityDescriptorW, GetSecurityInfo,
                SE_KERNEL_OBJECT,
            },
            DACL_SECURITY_INFORMATION,
        };
        let listener = Listener::bind(&test_name("acl")).unwrap();
        let pending = listener.pending.lock().unwrap();
        let handle = pending.as_ref().unwrap().as_raw_handle();
        let mut descriptor = ptr::null_mut();
        let mut text = ptr::null_mut();
        // SAFETY: 输出由系统分配，用完 LocalFree
        let sddl = unsafe {
            let code = GetSecurityInfo(
                handle,
                SE_KERNEL_OBJECT,
                DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut descriptor,
            );
            assert_eq!(code, 0, "读不到管道的访问控制");
            assert!(
                ConvertSecurityDescriptorToStringSecurityDescriptorW(
                    descriptor,
                    SDDL_REVISION_1,
                    DACL_SECURITY_INFORMATION,
                    &mut text,
                    ptr::null_mut(),
                ) != 0
            );
            let len = (0..).take_while(|i| *text.add(*i) != 0).count();
            let sddl = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
            LocalFree(text.cast());
            LocalFree(descriptor);
            sddl
        };
        // Windows 输出时会把常见账户简写，例如本地 Administrator 写成 LA，
        // 所以把当前用户的授权也交给 Windows 规范一遍再比
        let expected = {
            let security = Security::current_user().unwrap();
            let mut text = ptr::null_mut();
            // SAFETY: 输出由系统分配，用完 LocalFree
            unsafe {
                assert!(
                    ConvertSecurityDescriptorToStringSecurityDescriptorW(
                        security.0,
                        SDDL_REVISION_1,
                        DACL_SECURITY_INFORMATION,
                        &mut text,
                        ptr::null_mut(),
                    ) != 0
                );
                let len = (0..).take_while(|i| *text.add(*i) != 0).count();
                let value = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
                LocalFree(text.cast());
                value
            }
        };
        let trustee = |sddl: &str| sddl.rsplit(";;;").next().unwrap_or_default().to_string();
        assert!(sddl.starts_with("D:P"), "访问控制会继承上层：{sddl}");
        assert_eq!(sddl.matches("(A;").count(), 1, "不止当前用户能访问：{sddl}");
        assert_eq!(
            trustee(&sddl),
            trustee(&expected),
            "授权的不是当前用户：{sddl}"
        );
    }

    /// 经网络路径连进来的客户端被拒绝。对照组是同样权限、不拒绝远程的管道：
    /// 经网络路径连进来的客户端被拒绝。先连一条权限相同、不拒绝远程的对照管道，
    /// 确认本机的网络路径可用（要开着 Server 服务）。改了管道创建后手动跑：
    /// `cargo test --manifest-path crates/ioswitch-terminal/Cargo.toml remote -- --ignored`
    #[test]
    #[ignore = "需要本机 Server 服务，改了管道创建后手动跑"]
    fn remote_clients_are_rejected() {
        let ours = test_name("remote");
        let _listener = Listener::bind(&ours).unwrap();
        let control = test_name("control");
        let security = Security::current_user().unwrap();
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: security.0,
            bInheritHandle: 0,
        };
        let wide_control = wide(&control);
        // SAFETY: 名字以 0 结尾，安全属性在调用期间有效
        let handle = unsafe {
            CreateNamedPipeW(
                wide_control.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                PIPE_UNLIMITED_INSTANCES,
                BUFFER,
                BUFFER,
                0,
                &attributes,
            )
        };
        assert_ne!(handle, INVALID_HANDLE_VALUE);
        // SAFETY: 句柄有效
        let _control = unsafe { OwnedHandle::from_raw_handle(handle) };
        let remote = |name: &str| name.replace(r"\\.\pipe\", r"\\127.0.0.1\pipe\");
        let reached = connect(&remote(&control), Wait::up_to(Duration::from_secs(10)));
        assert!(
            reached.is_ok(),
            "本机网络路径不可用，无法验证（需要 Server 服务）：{:?}",
            reached.err()
        );
        let refused = connect(&remote(&ours), Wait::up_to(Duration::from_secs(10)));
        assert!(refused.is_err(), "远程客户端连上了");
        // 本机路径照常能连
        assert!(connect(&ours, Wait::up_to(Duration::from_secs(5))).is_ok());
    }
}
