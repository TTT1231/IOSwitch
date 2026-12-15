//! Windows 进程和端口：作业对象保证派生进程能一起结束，TCP 表用来核对端口归属。

use std::{
    ffi::OsString,
    ffi::c_void,
    io,
    net::Ipv4Addr,
    os::windows::ffi::OsStrExt,
    os::windows::{io::AsRawHandle, process::CommandExt},
    path::Path,
    process::{Child, Command},
    ptr, thread,
    time::{Duration, Instant},
};

use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_INSUFFICIENT_BUFFER, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
    NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER,
    },
    Networking::WinSock::AF_INET,
    System::{
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicProcessIdList,
            JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
            TerminateJobObject,
        },
        Threading::{
            CREATE_NEW_CONSOLE, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
            GetExitCodeProcess, OpenProcess, PROCESS_INFORMATION,
            PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW, STARTUPINFOW,
            TerminateProcess, WaitForSingleObject,
        },
    },
};

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtResumeProcess(process: HANDLE) -> i32;
}

/// 关闭句柄（包括 ioswitch 异常退出）时，系统会结束作业内的全部进程
pub struct Job(HANDLE);

// SAFETY: 作业句柄可以在任意线程使用
unsafe impl Send for Job {}
unsafe impl Sync for Job {}

impl Job {
    pub fn new() -> io::Result<Self> {
        // SAFETY: 参数均为空或指向有效的局部变量，长度与类型一致
        unsafe {
            let handle = CreateJobObjectW(ptr::null(), ptr::null());
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            let job = Self(handle);
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let size = size_of_val(&limits) as u32;
            if SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(job)
        }
    }

    /// 先挂起再加入作业，避免进程在加入前就派生出不受管的子进程
    pub fn spawn(&self, command: &mut Command, flags: u32) -> io::Result<Child> {
        let mut child = command.creation_flags(flags | CREATE_SUSPENDED).spawn()?;
        let process = child.as_raw_handle() as HANDLE;
        // SAFETY: 两个句柄在调用期间都有效
        let error = unsafe {
            if AssignProcessToJobObject(self.0, process) == 0 {
                Some(io::Error::last_os_error())
            } else {
                let status = NtResumeProcess(process);
                (status < 0).then(|| io::Error::other(format!("NtResumeProcess {status:#x}")))
            }
        };
        match error {
            None => Ok(child),
            Some(error) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(error)
            }
        }
    }

    pub fn pids(&self) -> Vec<u32> {
        // 头部是两个 u32（总数和返回数），后面是 PID 数组
        let mut buffer = vec![0usize; 4096];
        let size = size_of_val(&buffer[..]) as u32;
        // SAFETY: 缓冲区按 usize 对齐，长度如实传入
        let ok = unsafe {
            QueryInformationJobObject(
                self.0,
                JobObjectBasicProcessIdList,
                buffer.as_mut_ptr().cast::<c_void>(),
                size,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            return vec![];
        }
        let count = (buffer[0] >> 32).min(buffer.len() - 1);
        buffer[1..=count].iter().map(|pid| *pid as u32).collect()
    }

    /// 用新的控制台启动控制台程序。标准句柄由系统绑定到新控制台，
    /// 不能先交给 Command，否则没有控制台的界面进程会把空句柄传下去。
    pub fn spawn_console(
        &self,
        program: &Path,
        args: &[String],
        env: &[(OsString, OsString)],
        cwd: Option<&Path>,
    ) -> io::Result<RawChild> {
        let mut line = vec![];
        push_arg(&mut line, program.as_os_str());
        for arg in args {
            line.push(b' ' as u16);
            push_arg(&mut line, arg.as_ref());
        }
        line.push(0);
        let application = wide(program.as_os_str());
        let directory = cwd.map(|path| wide(path.as_os_str()));
        let block = environment_block(env);
        let mut startup = STARTUPINFOW::default();
        startup.cb = size_of::<STARTUPINFOW>() as u32;
        let mut info = PROCESS_INFORMATION::default();
        // SAFETY: 所有指针都指向本函数内有效且以 0 结尾的缓冲区
        let ok = unsafe {
            CreateProcessW(
                application.as_ptr(),
                line.as_mut_ptr(),
                ptr::null(),
                ptr::null(),
                0,
                CREATE_SUSPENDED | CREATE_NEW_CONSOLE | CREATE_UNICODE_ENVIRONMENT,
                block.as_ptr().cast(),
                directory.as_ref().map_or(ptr::null(), |path| path.as_ptr()),
                &startup,
                &mut info,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: 两个句柄由 CreateProcessW 创建，在返回或失败路径中关闭
        let error = unsafe {
            if AssignProcessToJobObject(self.0, info.hProcess) == 0 {
                Some(io::Error::last_os_error())
            } else {
                let status = NtResumeProcess(info.hProcess);
                if status < 0 {
                    Some(io::Error::other(format!("NtResumeProcess {status:#x}")))
                } else {
                    None
                }
            }
        };
        if let Some(error) = error {
            // SAFETY: 句柄仍然有效
            unsafe {
                TerminateProcess(info.hProcess, 1);
                CloseHandle(info.hThread);
                CloseHandle(info.hProcess);
            }
            return Err(error);
        }
        // SAFETY: 线程句柄不再需要
        unsafe { CloseHandle(info.hThread) };
        Ok(RawChild {
            handle: info.hProcess,
            pid: info.dwProcessId,
        })
    }

    /// 结束作业内的全部进程，返回超时后仍未退出的 PID
    pub fn stop(&self) -> Vec<u32> {
        // SAFETY: 句柄在 self 存活期间有效
        unsafe { TerminateJobObject(self.0, 1) };
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            let left = self.pids();
            if left.is_empty() || Instant::now() > end {
                return left;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: 句柄由 new 创建，只关闭一次
        unsafe { CloseHandle(self.0) };
    }
}

pub struct RawChild {
    handle: HANDLE,
    pid: u32,
}

// SAFETY: 进程句柄可以在任意线程使用
unsafe impl Send for RawChild {}
unsafe impl Sync for RawChild {}

impl RawChild {
    pub fn id(&self) -> u32 {
        self.pid
    }

    pub fn try_wait(&mut self) -> io::Result<Option<u32>> {
        // SAFETY: 句柄由 CreateProcessW 创建，在 self 存活期间有效
        let wait = unsafe { WaitForSingleObject(self.handle, 0) };
        if wait == WAIT_OBJECT_0 {
            let mut code = 0;
            // SAFETY: 退出码指针有效
            if unsafe { GetExitCodeProcess(self.handle, &mut code) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Some(code))
        } else if wait == WAIT_TIMEOUT {
            Ok(None)
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

impl Drop for RawChild {
    fn drop(&mut self) {
        // SAFETY: 句柄由 CreateProcessW 创建，只关闭一次
        unsafe { CloseHandle(self.handle) };
    }
}

fn wide(value: &std::ffi::OsStr) -> Vec<u16> {
    value.encode_wide().chain(Some(0)).collect()
}

fn push_arg(line: &mut Vec<u16>, arg: &std::ffi::OsStr) {
    let text = arg.encode_wide().collect::<Vec<_>>();
    let quote = text.is_empty() || text.iter().any(|char| matches!(*char, 0x20 | 0x09 | 0x22));
    if !quote {
        line.extend(text);
        return;
    }
    line.push(b'"' as u16);
    let mut slashes = 0usize;
    for char in text {
        if char == b'\\' as u16 {
            slashes += 1;
        } else if char == b'"' as u16 {
            for _ in 0..slashes * 2 + 1 {
                line.push(b'\\' as u16);
            }
            line.push(b'"' as u16);
            slashes = 0;
        } else {
            for _ in 0..slashes {
                line.push(b'\\' as u16);
            }
            slashes = 0;
            line.push(char);
        }
    }
    for _ in 0..slashes * 2 {
        line.push(b'\\' as u16);
    }
    line.push(b'"' as u16);
}

fn environment_block(env: &[(OsString, OsString)]) -> Vec<u16> {
    let mut entries = env.to_vec();
    entries.sort_by_key(|(key, _)| key.to_string_lossy().to_uppercase());
    entries.dedup_by_key(|(key, _)| key.to_string_lossy().to_uppercase());
    let mut block = vec![];
    for (key, value) in entries {
        block.extend(key.encode_wide());
        block.push(b'=' as u16);
        block.extend(value.encode_wide());
        block.push(0);
    }
    block.push(0);
    block
}

pub struct Listener {
    pub ip: Ipv4Addr,
    pub port: u16,
    pub pid: u32,
}

/// 当前所有 IPv4 TCP 监听及其进程
pub fn listeners() -> io::Result<Vec<Listener>> {
    let mut size = 0u32;
    let mut buffer: Vec<u32> = vec![];
    loop {
        // SAFETY: size 与缓冲区字节数一致，首次传空指针只查询所需大小
        let code = unsafe {
            GetExtendedTcpTable(
                if buffer.is_empty() {
                    ptr::null_mut()
                } else {
                    buffer.as_mut_ptr().cast()
                },
                &mut size,
                0,
                AF_INET as u32,
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            )
        };
        match code {
            0 if !buffer.is_empty() => break,
            0 | ERROR_INSUFFICIENT_BUFFER => {
                // 表可能在两次调用之间变大，多留一些空间
                size = size.div_ceil(4) * 4 + 1024;
                buffer = vec![0; size as usize / 4];
            }
            code => return Err(io::Error::from_raw_os_error(code as i32)),
        }
    }
    // SAFETY: 系统写入 u32 数量，随后是同为 4 字节对齐的行数组
    let rows = unsafe {
        std::slice::from_raw_parts(
            buffer.as_ptr().add(1).cast::<MIB_TCPROW_OWNER_PID>(),
            buffer[0] as usize,
        )
    };
    Ok(rows
        .iter()
        .map(|row| Listener {
            ip: Ipv4Addr::from(row.dwLocalAddr.to_ne_bytes()),
            port: (row.dwLocalPort as u16).swap_bytes(),
            pid: row.dwOwningPid,
        })
        .collect())
}

/// 进程可执行文件的文件名，例如 `mihomo.exe`。无权查询时返回 None
pub fn process_name(pid: u32) -> Option<String> {
    // SAFETY: PID 仅用于查询，句柄在调用结束后立即关闭
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let mut buffer = [0u16; 1024];
        let mut size = buffer.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, 0, buffer.as_mut_ptr(), &mut size);
        CloseHandle(handle);
        if ok == 0 {
            return None;
        }
        let path = String::from_utf16_lossy(&buffer[..size as usize]);
        Path::new(&path)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
    }
}
