//! Windows 进程和作业对象。核对管道对端、创建挂起的 Shell、判断进程是否在指定作业里。

use std::{
    ffi::{OsStr, OsString},
    io,
    mem::{size_of, zeroed},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        io::{AsHandle, AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    ptr,
    time::Duration,
};

use windows_sys::Win32::{
    Foundation::{
        CloseHandle, DuplicateHandle, ERROR_CANCELLED, ERROR_INSUFFICIENT_BUFFER, FILETIME,
        GetLastError, HANDLE, HANDLE_FLAG_INHERIT, LocalFree, SetHandleInformation, WAIT_OBJECT_0,
        WAIT_TIMEOUT,
    },
    Security::{
        Authorization::ConvertSidToStringSidW, GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY,
        TOKEN_USER, TokenElevation, TokenUser,
    },
    System::{
        Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
        Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE},
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob,
            JOB_OBJECT_LIMIT_BREAKAWAY_OK, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject, TerminateJobObject,
        },
        ProcessStatus::K32EnumProcesses,
        RemoteDesktop::ProcessIdToSessionId,
        SystemServices::JOB_OBJECT_ASSIGN_PROCESS,
        Threading::{
            CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessAsUserW,
            DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess,
            GetCurrentProcessId, GetExitCodeProcess, GetProcessTimes,
            InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST, OpenProcess,
            OpenProcessToken, PROC_THREAD_ATTRIBUTE_DESKTOP_APP_POLICY, PROCESS_DUP_HANDLE,
            PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA,
            PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, QueryFullProcessImageNameW, ResumeThread,
            STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW, TerminateProcess,
            UpdateProcThreadAttribute, WaitForSingleObject,
        },
        WindowsProgramming::PROCESS_CREATION_DESKTOP_APP_BREAKAWAY_DISABLE_PROCESS_TREE,
    },
    UI::{
        Shell::{SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW},
        WindowsAndMessaging::SW_HIDE,
    },
};

use crate::fence;

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtResumeProcess(process: HANDLE) -> i32;
    fn NtQueryInformationProcess(
        process: HANDLE,
        class: i32,
        buffer: *mut core::ffi::c_void,
        length: u32,
        needed: *mut u32,
    ) -> i32;
}

/// 提权运行的程序都是几下就做完的
const ELEVATED_LIMIT: Duration = Duration::from_secs(15);

/// 没能以管理员身份运行
#[derive(Debug)]
pub enum Refused {
    /// 用户取消了管理员确认
    Cancelled,
    Failed(io::Error),
}

impl From<io::Error> for Refused {
    fn from(error: io::Error) -> Self {
        Self::Failed(error)
    }
}

/// 已打开句柄的进程。持有句柄期间进程号不会被复用
pub struct Process {
    handle: OwnedHandle,
    pid: u32,
}

impl Process {
    /// 查询、等待和结束所需的权限
    pub(crate) const CONTROL: u32 =
        PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE | PROCESS_TERMINATE;

    pub fn open(pid: u32) -> io::Result<Self> {
        Self::open_with(pid, Self::CONTROL)
    }

    /// 只能查询和等待，打开别的程序启动的进程时用
    pub fn open_query(pid: u32) -> io::Result<Self> {
        Self::open_with(pid, PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE)
    }

    /// 还要能加入作业，并接收 [`Job::share`] 的句柄
    pub fn open_for_job(pid: u32) -> io::Result<Self> {
        Self::open_with(
            pid,
            PROCESS_QUERY_LIMITED_INFORMATION
                | PROCESS_SYNCHRONIZE
                | PROCESS_TERMINATE
                | PROCESS_SET_QUOTA
                | PROCESS_DUP_HANDLE,
        )
    }

    pub(crate) fn open_with(pid: u32, access: u32) -> io::Result<Self> {
        // SAFETY: 非空返回值是当前进程拥有的句柄，只交给 OwnedHandle 一次
        unsafe {
            let handle = OpenProcess(access, 0, pid);
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Self {
                handle: OwnedHandle::from_raw_handle(handle),
                pid,
            })
        }
    }

    pub fn current() -> Self {
        Self::open(std::process::id()).expect("打不开当前进程")
    }

    pub fn id(&self) -> u32 {
        self.pid
    }

    pub fn raw(&self) -> HANDLE {
        self.handle.as_raw_handle()
    }

    /// 复制一份句柄，交给另一个线程用
    pub fn try_clone(&self) -> io::Result<Self> {
        Ok(Self {
            handle: self.handle.try_clone()?,
            pid: self.pid,
        })
    }

    /// 实际运行的程序文件
    pub fn image(&self) -> io::Result<PathBuf> {
        let mut buffer = vec![0u16; 32768];
        let mut size = buffer.len() as u32;
        // SAFETY: 缓冲区长度如实传入，句柄具有查询权限
        if unsafe { QueryFullProcessImageNameW(self.raw(), 0, buffer.as_mut_ptr(), &mut size) } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(PathBuf::from(OsString::from_wide(&buffer[..size as usize])))
    }

    /// 创建时间，FILETIME 格式
    pub fn created(&self) -> io::Result<u64> {
        let mut times = [FILETIME::default(); 4];
        let [start, end, kernel, user] = &mut times;
        // SAFETY: 句柄具有查询权限，输出参数都是有效的 FILETIME
        if unsafe { GetProcessTimes(self.raw(), start, end, kernel, user) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((u64::from(times[0].dwHighDateTime) << 32) | u64::from(times[0].dwLowDateTime))
    }

    /// 启动它的进程，已经退出的没有。比 [`parent_of`] 快得多
    pub fn parent(&self) -> Option<Self> {
        const BASIC: i32 = 0;
        let mut basic = [0usize; 6];
        // SAFETY: 缓冲区和 PROCESS_BASIC_INFORMATION 一样大
        let status = unsafe {
            NtQueryInformationProcess(
                self.raw(),
                BASIC,
                basic.as_mut_ptr().cast(),
                size_of_val(&basic) as u32,
                &mut 0,
            )
        };
        let parent = Self::open_query((status >= 0).then_some(basic[5] as u32)?).ok()?;
        // 进程号会重复用，比它晚的不是启动它的
        (parent.created().ok()? <= self.created().ok()?).then_some(parent)
    }

    pub fn session(&self) -> io::Result<u32> {
        session_of(self.pid)
    }

    /// 以管理员身份运行。权限更高的进程连令牌都打不开，也按提权处理
    pub fn elevated(&self) -> io::Result<bool> {
        elevated(self.raw())
    }

    /// 是否在这个作业里
    pub fn in_job(&self, job: BorrowedHandle<'_>) -> io::Result<bool> {
        let mut result = 0;
        // SAFETY: 两个句柄在调用期间有效
        if unsafe { IsProcessInJob(self.raw(), job.as_raw_handle(), &mut result) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(result != 0)
    }

    pub fn alive(&self) -> bool {
        // SAFETY: 句柄是进程句柄
        unsafe { WaitForSingleObject(self.raw(), 0) == WAIT_TIMEOUT }
    }

    /// 等进程退出，返回退出码。超时返回 None
    pub fn wait(&self, timeout: Option<Duration>) -> io::Result<Option<u32>> {
        let ms = timeout.map_or(u32::MAX, |timeout| {
            timeout.as_millis().min(u32::MAX as u128 - 1) as u32
        });
        // SAFETY: 句柄是进程句柄
        match unsafe { WaitForSingleObject(self.raw(), ms) } {
            WAIT_OBJECT_0 => {
                let mut code = 0;
                // SAFETY: 退出码指针有效
                if unsafe { GetExitCodeProcess(self.raw(), &mut code) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(Some(code))
            }
            WAIT_TIMEOUT => Ok(None),
            _ => Err(io::Error::last_os_error()),
        }
    }

    pub fn kill(&self, code: u32) {
        // SAFETY: 句柄具有结束权限；失败时进程多半已经退出
        unsafe { TerminateProcess(self.raw(), code) };
    }
}

/// 让停住的进程接着运行，停过几次就要调用几次
pub(crate) fn resume(process: &Process) {
    // SAFETY: 句柄具有挂起和恢复的权限
    unsafe { NtResumeProcess(process.raw()) };
}

pub fn session_of(pid: u32) -> io::Result<u32> {
    let mut session = 0;
    // SAFETY: 输出指针有效
    if unsafe { ProcessIdToSessionId(pid, &mut session) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(session)
}

pub fn current_session() -> u32 {
    // SAFETY: 无参数
    session_of(unsafe { GetCurrentProcessId() }).unwrap_or(u32::MAX)
}

fn token(process: HANDLE) -> io::Result<OwnedHandle> {
    let mut token = ptr::null_mut();
    // SAFETY: 输出指针有效，成功后句柄交给 OwnedHandle
    unsafe {
        if OpenProcessToken(process, TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedHandle::from_raw_handle(token))
    }
}

fn elevated(process: HANDLE) -> io::Result<bool> {
    let token = token(process)?;
    let mut elevation = TOKEN_ELEVATION::default();
    let mut size = 0;
    // SAFETY: 缓冲区是 TOKEN_ELEVATION，长度如实传入
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenElevation,
            (&raw mut elevation).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut size,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(elevation.TokenIsElevated != 0)
}

pub fn current_elevated() -> bool {
    // SAFETY: 伪句柄不用关闭
    elevated(unsafe { GetCurrentProcess() }).unwrap_or(false)
}

/// 当前用户的 SID，例如 S-1-5-21-...
pub fn user_sid() -> io::Result<String> {
    // SAFETY: 伪句柄不用关闭
    let token = token(unsafe { GetCurrentProcess() })?;
    let mut size = 0;
    // SAFETY: 第一次只查询长度
    unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            ptr::null_mut(),
            0,
            &mut size,
        );
        if GetLastError() != ERROR_INSUFFICIENT_BUFFER {
            return Err(io::Error::last_os_error());
        }
    }
    let mut buffer = vec![0usize; (size as usize).div_ceil(size_of::<usize>())];
    // SAFETY: 缓冲区按 usize 对齐，长度不小于 size
    unsafe {
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buffer.as_mut_ptr().cast(),
            size,
            &mut size,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let user = &*(buffer.as_ptr().cast::<TOKEN_USER>());
        let mut text = ptr::null_mut();
        if ConvertSidToStringSidW(user.User.Sid, &mut text) == 0 {
            return Err(io::Error::last_os_error());
        }
        let len = (0..).take_while(|i| *text.add(*i) != 0).count();
        let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        LocalFree(text.cast());
        Ok(sid)
    }
}

/// 父进程号。只用来识别发起命令的 Shell，不能作为受管判定的依据
pub fn parent_of(pid: u32) -> io::Result<Option<u32>> {
    Ok(snapshot()?
        .into_iter()
        .find(|entry| entry.pid == pid)
        .map(|entry| entry.parent))
}

/// 进程快照里的一项
pub struct Entry {
    pub pid: u32,
    pub parent: u32,
    pub name: String,
}

/// 当前所有进程的编号。只用来发现新进程，比 [`snapshot`] 快得多，可以一直查
pub fn pids() -> io::Result<Vec<u32>> {
    let mut found = vec![0u32; 4096];
    loop {
        let size = size_of_val(&found[..]) as u32;
        let mut filled = 0;
        // SAFETY: 缓冲区长度按字节如实传入
        if unsafe { K32EnumProcesses(found.as_mut_ptr(), size, &mut filled) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if filled < size {
            found.truncate(filled as usize / size_of::<u32>());
            return Ok(found);
        }
        found.resize(found.len() * 2, 0);
    }
}

/// 当前所有进程的快照。不打开进程，很快，适合观察一闪而过的进程
pub fn snapshot() -> io::Result<Vec<Entry>> {
    let mut all = vec![];
    // SAFETY: 快照句柄交给 OwnedHandle 关闭；结构体大小如实填写
    unsafe {
        let handle = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if handle.is_null() || handle as isize == -1 {
            return Err(io::Error::last_os_error());
        }
        let handle = OwnedHandle::from_raw_handle(handle);
        let mut entry: PROCESSENTRY32W = zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(handle.as_raw_handle(), &mut entry);
        while ok != 0 {
            let len = entry.szExeFile.iter().position(|c| *c == 0).unwrap_or(0);
            all.push(Entry {
                pid: entry.th32ProcessID,
                parent: entry.th32ParentProcessID,
                name: String::from_utf16_lossy(&entry.szExeFile[..len]),
            });
            ok = Process32NextW(handle.as_raw_handle(), &mut entry);
        }
    }
    Ok(all)
}

/// 规范化后的绝对路径相同。不能规范化时按原文不分大小写比较
pub fn same_file(a: &Path, b: &Path) -> bool {
    let normal = |path: &Path| {
        std::fs::canonicalize(path)
            .unwrap_or_else(|_| path.to_owned())
            .to_string_lossy()
            .to_lowercase()
    };
    normal(a) == normal(b)
}

/// 文件名相同。商店应用的快捷方式和实际运行的路径不同，只能比文件名
pub fn same_name(a: &Path, b: &Path) -> bool {
    let name = |path: &Path| {
        path.file_name()
            .map(|name| name.to_string_lossy().to_lowercase())
    };
    name(a).is_some() && name(a) == name(b)
}

/// 商店应用：执行别名或包目录里的程序
pub fn packaged(path: &Path) -> bool {
    let text = path.to_string_lossy().to_lowercase();
    text.contains(r"\microsoft\windowsapps\") || text.contains(r"\program files\windowsapps\")
}

/// 作业对象。默认关闭句柄时结束作业里的全部进程
pub struct Job(OwnedHandle);

// SAFETY: 作业句柄可以在任意线程使用
unsafe impl Send for Job {}
unsafe impl Sync for Job {}

impl AsHandle for Job {
    fn as_handle(&self) -> BorrowedHandle<'_> {
        self.0.as_handle()
    }
}

impl Job {
    pub fn new() -> io::Result<Self> {
        // SAFETY: 参数为空，返回值检查后交给 OwnedHandle
        let job = unsafe {
            let handle = CreateJobObjectW(ptr::null(), ptr::null());
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            Self(OwnedHandle::from_raw_handle(handle))
        };
        job.limit(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE)?;
        Ok(job)
    }

    fn limit(&self, flags: u32) -> io::Result<()> {
        // SAFETY: 结构体按要求填写，长度如实传入
        unsafe {
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
            limits.BasicLimitInformation.LimitFlags = flags;
            if SetInformationJobObject(
                self.raw(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }

    pub fn raw(&self) -> HANDLE {
        self.0.as_raw_handle()
    }

    pub fn assign(&self, process: &Process) -> io::Result<()> {
        // SAFETY: 两个句柄在调用期间有效
        if unsafe { AssignProcessToJobObject(self.raw(), process.raw()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// 给 `process` 一份句柄，只能用来往作业里加进程。返回值是对方进程里的句柄，
    /// 对方用 [`Job::from_shared`] 接过去
    pub fn share(&self, process: &Process) -> io::Result<u64> {
        let mut handle = ptr::null_mut();
        // SAFETY: 两个句柄在调用期间有效，复制出来的句柄归对方进程
        if unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                self.raw(),
                process.raw(),
                &mut handle,
                JOB_OBJECT_ASSIGN_PROCESS,
                0,
                0,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(handle as usize as u64)
    }

    /// # Safety
    ///
    /// `handle` 必须是别的进程用 [`Job::share`] 给本进程的，只能接一次
    pub unsafe fn from_shared(handle: u64) -> Self {
        // SAFETY: 由调用者保证
        Self(unsafe { OwnedHandle::from_raw_handle(handle as usize as HANDLE) })
    }

    pub fn terminate(&self, code: u32) {
        // SAFETY: 句柄有效
        unsafe { TerminateJobObject(self.raw(), code) };
    }

    /// 关闭句柄不再结束进程，用来放行普通子 Shell。之后新建的进程仍在作业里，
    /// 主动要求脱离作业的可以离开
    pub fn release(&self) -> io::Result<()> {
        self.limit(JOB_OBJECT_LIMIT_BREAKAWAY_OK)
    }
}

/// 挂起创建的进程，持有主线程句柄，核对后才恢复
pub struct Suspended {
    pub process: Process,
    thread: Option<OwnedHandle>,
}

impl Suspended {
    pub fn resume(&mut self) -> io::Result<()> {
        let Some(thread) = self.thread.take() else {
            return Ok(());
        };
        // SAFETY: 线程句柄由 create 创建
        if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl Drop for Suspended {
    /// 没有恢复就丢弃时结束进程，不留下挂起的 Shell
    fn drop(&mut self) {
        if self.thread.is_some() {
            self.process.kill(1);
        }
    }
}

/// 请求管理员确认后运行，返回退出码
pub fn run_elevated(program: &Path, args: &str) -> Result<u32, Refused> {
    run_elevated_within(program, args, ELEVATED_LIMIT, || {})
}

/// 和 [`run_elevated`] 一样，自己定最多等多久。用户点了「是」、程序开始运行时调用 `started`
pub fn run_elevated_within(
    program: &Path,
    args: &str,
    limit: Duration,
    started: impl FnOnce(),
) -> Result<u32, Refused> {
    let (verb, file, args) = (
        wide(OsStr::new("runas")),
        wide(program.as_os_str()),
        wide(OsStr::new(args)),
    );
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: verb.as_ptr(),
        lpFile: file.as_ptr(),
        lpParameters: args.as_ptr(),
        nShow: SW_HIDE,
        ..Default::default()
    };
    // SAFETY: 字符串都以 0 结尾并活到调用结束；进程句柄只关闭一次
    unsafe {
        let com = CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32);
        let accepted = ShellExecuteExW(&mut info);
        let error = io::Error::last_os_error();
        if com >= 0 {
            CoUninitialize();
        }
        if accepted == 0 {
            return Err(if error.raw_os_error() == Some(ERROR_CANCELLED as i32) {
                Refused::Cancelled
            } else {
                error.into()
            });
        }
        if info.hProcess.is_null() {
            return Err(io::Error::other("没有启动").into());
        }
        started();
        let mut code = 1;
        let limit = limit.as_millis().min(u32::MAX as u128 - 1) as u32;
        let done = WaitForSingleObject(info.hProcess, limit) == WAIT_OBJECT_0;
        if done {
            GetExitCodeProcess(info.hProcess, &mut code);
        }
        CloseHandle(info.hProcess);
        if !done {
            return Err(io::Error::from(io::ErrorKind::TimedOut).into());
        }
        Ok(code)
    }
}

/// 按 Windows 的规则给参数加引号
pub fn push_arg(line: &mut Vec<u16>, arg: &OsStr) {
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
            line.extend(std::iter::repeat_n(b'\\' as u16, slashes * 2 + 1));
            line.push(b'"' as u16);
            slashes = 0;
        } else {
            line.extend(std::iter::repeat_n(b'\\' as u16, slashes));
            slashes = 0;
            line.push(char);
        }
    }
    line.extend(std::iter::repeat_n(b'\\' as u16, slashes * 2));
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

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain(Some(0)).collect()
}

/// 创建带断网标记的挂起进程，见 [`fence`]。它的子进程也都带着
///
/// # Safety
///
/// `startup` 里的句柄和属性表要有效，`flags` 要和它的实际类型一致
unsafe fn create(
    program: &[u16],
    line: &mut [u16],
    env: &[u16],
    cwd: Option<&[u16]>,
    startup: &STARTUPINFOW,
    flags: u32,
    inherit: bool,
) -> io::Result<Suspended> {
    let token = fence::token()?;
    let mut info = PROCESS_INFORMATION::default();
    // SAFETY: 文字和环境都以 0 结尾，其余由调用者保证；两个句柄只交给 OwnedHandle 一次
    unsafe {
        if CreateProcessAsUserW(
            token.as_raw_handle(),
            program.as_ptr(),
            line.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            i32::from(inherit),
            CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT | flags,
            env.as_ptr().cast(),
            cwd.map_or(ptr::null(), <[u16]>::as_ptr),
            startup,
            &mut info,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Suspended {
            process: Process {
                handle: OwnedHandle::from_raw_handle(info.hProcess),
                pid: info.dwProcessId,
            },
            thread: Some(OwnedHandle::from_raw_handle(info.hThread)),
        })
    }
}

/// 创建挂起的程序，不给它任何句柄，也不弹控制台窗口。用于浏览器和断网保护的试连
pub fn spawn_detached(
    program: &Path,
    args: &[OsString],
    env: &[(OsString, OsString)],
) -> io::Result<Suspended> {
    let mut line = vec![];
    push_arg(&mut line, program.as_os_str());
    for arg in args {
        line.push(b' ' as u16);
        push_arg(&mut line, arg);
    }
    line.push(0);
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    // SAFETY: 启动信息里没有句柄和属性表
    unsafe {
        create(
            &wide(program.as_os_str()),
            &mut line,
            &environment_block(env),
            None,
            &startup,
            CREATE_NO_WINDOW,
            false,
        )
    }
}

/// 同上，接管它的标准输入输出，不要报错。用于和 `codex` 对话。
/// 返回时本进程已经不拿着对面那两头，它退出后读的一方就会结束
pub fn spawn_piped(
    program: &Path,
    args: &[OsString],
    env: &[(OsString, OsString)],
) -> io::Result<(Suspended, io::PipeWriter, io::PipeReader)> {
    let mut line = vec![];
    push_arg(&mut line, program.as_os_str());
    for arg in args {
        line.push(b' ' as u16);
        push_arg(&mut line, arg);
    }
    line.push(0);
    let (input, writer) = io::pipe()?;
    let (reader, output) = io::pipe()?;
    for end in [input.as_raw_handle(), output.as_raw_handle()] {
        // SAFETY: 句柄在调用期间有效
        if unsafe { SetHandleInformation(end, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) } == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        dwFlags: STARTF_USESTDHANDLES,
        hStdInput: input.as_raw_handle(),
        hStdOutput: output.as_raw_handle(),
        ..Default::default()
    };
    // SAFETY: 两个句柄可继承，活到创建完；启动信息里没有属性表
    let child = unsafe {
        create(
            &wide(program.as_os_str()),
            &mut line,
            &environment_block(env),
            None,
            &startup,
            CREATE_NO_WINDOW,
            true,
        )
    }?;
    Ok((child, writer, reader))
}

/// 同 [`spawn_detached`]，用于微软商店里的窗口程序。它启动的程序默认会脱离作业，要一起留住，
/// 不然它打开的日常浏览器拦不到
pub fn spawn_app(
    program: &Path,
    args: &[OsString],
    env: &[(OsString, OsString)],
) -> io::Result<Suspended> {
    let mut line = vec![];
    push_arg(&mut line, program.as_os_str());
    for arg in args {
        line.push(b' ' as u16);
        push_arg(&mut line, arg);
    }
    line.push(0);
    let (application, block) = (wide(program.as_os_str()), environment_block(env));
    // SAFETY: 启动信息里只有后代留在作业里的策略
    unsafe {
        keep_tree(STARTUPINFOW::default(), |startup, flags| {
            create(
                &application,
                &mut line,
                &block,
                None,
                startup,
                flags | CREATE_NO_WINDOW,
                false,
            )
        })
    }
}

/// 创建时带上策略，让商店应用启动的程序也留在作业里
///
/// # Safety
/// `startup` 里不能有属性表，`start` 只在调用期间用它
unsafe fn keep_tree(
    startup: STARTUPINFOW,
    start: impl FnOnce(&STARTUPINFOW, u32) -> io::Result<Suspended>,
) -> io::Result<Suspended> {
    let policy = PROCESS_CREATION_DESKTOP_APP_BREAKAWAY_DISABLE_PROCESS_TREE;
    // SAFETY: 属性表按查询到的大小分配，用完删除；`policy` 活到创建完
    unsafe {
        let mut size = 0;
        InitializeProcThreadAttributeList(ptr::null_mut(), 1, 0, &mut size);
        let mut buffer = vec![0usize; size.div_ceil(size_of::<usize>())];
        let list: LPPROC_THREAD_ATTRIBUTE_LIST = buffer.as_mut_ptr().cast();
        if InitializeProcThreadAttributeList(list, 1, 0, &mut size) == 0 {
            return Err(io::Error::last_os_error());
        }
        let done = UpdateProcThreadAttribute(
            list,
            0,
            PROC_THREAD_ATTRIBUTE_DESKTOP_APP_POLICY as usize,
            (&raw const policy).cast(),
            size_of_val(&policy),
            ptr::null_mut(),
            ptr::null(),
        );
        let child = if done == 0 {
            Err(io::Error::last_os_error())
        } else {
            let mut extended = STARTUPINFOEXW {
                StartupInfo: startup,
                lpAttributeList: list,
            };
            extended.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            start(&extended.StartupInfo, EXTENDED_STARTUPINFO_PRESENT)
        };
        DeleteProcThreadAttributeList(list);
        child
    }
}

/// 用给定的环境创建挂起的 Shell，沿用当前控制台和标准输入输出。`raw` 原样接在命令行后面，
/// 用于 Cmd 的 `/k`，它不认反斜杠转义的引号。给了 `job` 就在恢复前放进去，后代进程也留在里面：
/// 微软商店版 PowerShell 创建时自带作业，只能再进空作业，所以 `job` 里不能有别的进程；
/// Windows 默认让它启动的程序脱离作业，要用进程策略关掉。
/// 只有标准句柄会被继承：本程序的管道和作业句柄创建时都不可继承
pub fn spawn_suspended(
    program: &Path,
    args: &[String],
    raw: Option<&str>,
    env: &[(OsString, OsString)],
    cwd: Option<&Path>,
    job: Option<&Job>,
) -> io::Result<Suspended> {
    let mut line = vec![];
    push_arg(&mut line, program.as_os_str());
    for arg in args {
        line.push(b' ' as u16);
        push_arg(&mut line, OsStr::new(arg));
    }
    if let Some(raw) = raw {
        line.push(b' ' as u16);
        line.extend(raw.encode_utf16());
    }
    line.push(0);
    let application = wide(program.as_os_str());
    let directory = cwd.map(|path| wide(path.as_os_str()));
    let block = environment_block(env);
    // SAFETY: 只读取本进程的标准句柄；启动信息里没有别的句柄和属性表
    unsafe {
        let startup = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            dwFlags: STARTF_USESTDHANDLES,
            hStdInput: GetStdHandle(STD_INPUT_HANDLE),
            hStdOutput: GetStdHandle(STD_OUTPUT_HANDLE),
            hStdError: GetStdHandle(STD_ERROR_HANDLE),
            ..Default::default()
        };
        let mut start = |startup: &STARTUPINFOW, flags| {
            create(
                &application,
                &mut line,
                &block,
                directory.as_deref(),
                startup,
                flags,
                true,
            )
        };
        let child = match job {
            Some(_) => keep_tree(startup, start),
            None => start(&startup, 0),
        };
        let child = child?;
        // 放不进去时丢弃 child，挂起的进程随之结束
        if let Some(job) = job {
            job.assign(&child.process)?;
        }
        Ok(child)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_process_facts() {
        let me = Process::current();
        assert!(same_file(
            &me.image().unwrap(),
            &std::env::current_exe().unwrap()
        ));
        assert!(me.created().unwrap() > 0);
        assert_eq!(me.session().unwrap(), current_session());
        assert!(user_sid().unwrap().starts_with("S-1-"));
        assert!(parent_of(std::process::id()).unwrap().is_some());
    }

    #[test]
    fn store_apps_are_recognised() {
        assert!(packaged(Path::new(
            r"C:\Users\a\AppData\Local\Microsoft\WindowsApps\pwsh.exe"
        )));
        assert!(packaged(Path::new(
            r"C:\Program Files\WindowsApps\Microsoft.PowerShell_7.7.1.0_x64__8wekyb3d8bbwe\pwsh.exe"
        )));
        assert!(!packaged(Path::new(
            r"C:\Program Files\PowerShell\7\pwsh.exe"
        )));
        assert!(!packaged(Path::new(r"D:\tools\pwsh\pwsh.exe")));
    }

    #[test]
    fn suspended_child_joins_job_before_running() {
        let job = Job::new().unwrap();
        let cmd = PathBuf::from(std::env::var_os("ComSpec").unwrap());
        let env: Vec<(OsString, OsString)> = std::env::vars_os().collect();
        let mut child = spawn_suspended(
            &cmd,
            &["/d".into(), "/c".into(), "exit 7".into()],
            None,
            &env,
            None,
            None,
        )
        .unwrap();
        assert!(!child.process.in_job(job.as_handle()).unwrap());
        job.assign(&child.process).unwrap();
        assert!(child.process.in_job(job.as_handle()).unwrap());
        child.resume().unwrap();
        assert_eq!(
            child.process.wait(Some(Duration::from_secs(10))).unwrap(),
            Some(7)
        );
    }

    #[test]
    fn dropping_unresumed_child_kills_it() {
        let cmd = PathBuf::from(std::env::var_os("ComSpec").unwrap());
        let env: Vec<(OsString, OsString)> = std::env::vars_os().collect();
        let child =
            spawn_suspended(&cmd, &["/d".into(), "/k".into()], None, &env, None, None).unwrap();
        let pid = child.process.id();
        drop(child);
        let process = Process::open_query(pid);
        assert!(
            process.is_err()
                || process
                    .unwrap()
                    .wait(Some(Duration::from_secs(5)))
                    .unwrap()
                    .is_some()
        );
    }

    #[test]
    fn raw_tail_reaches_cmd_unquoted() {
        let cmd = PathBuf::from(std::env::var_os("ComSpec").unwrap());
        let mut env: Vec<(OsString, OsString)> = std::env::vars_os().collect();
        env.push(("IOSWITCH_X".into(), "7".into()));
        let mut child = spawn_suspended(
            &cmd,
            &["/d".into()],
            Some(r#"/c "exit %IOSWITCH_X%""#),
            &env,
            None,
            None,
        )
        .unwrap();
        child.resume().unwrap();
        assert_eq!(
            child.process.wait(Some(Duration::from_secs(10))).unwrap(),
            Some(7)
        );
    }

    /// 恢复前放进作业的 Shell，它启动的程序也在作业里，结束作业时一起退出
    #[test]
    fn descendants_of_a_shell_created_in_the_job_stay_in_it() {
        let comspec = PathBuf::from(std::env::var_os("ComSpec").unwrap());
        let dir = std::env::temp_dir().join(format!("ioswitch-job-{}", crate::protocol::ticket()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("child.pid");
        let job = Job::new().unwrap();
        let env: Vec<(OsString, OsString)> = std::env::vars_os().collect();
        let inner = format!(
            "$p = Start-Process -FilePath $env:ComSpec -ArgumentList '/d','/c','ping -n 8 127.0.0.1 >nul' -PassThru -NoNewWindow; Set-Content -LiteralPath '{}' -Value $p.Id; $p.WaitForExit()",
            file.display()
        );
        let powershell = PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        let raw = format!(
            "/d /c \"\"{}\" -NoProfile -Command \"{inner}\"\"",
            powershell.display()
        );
        let mut child = spawn_suspended(&comspec, &[], Some(&raw), &env, None, Some(&job)).unwrap();
        assert!(child.process.in_job(job.as_handle()).unwrap());
        child.resume().unwrap();
        let end = std::time::Instant::now() + Duration::from_secs(30);
        let pid = loop {
            if let Some(pid) = std::fs::read_to_string(&file)
                .ok()
                .and_then(|t| t.trim().parse::<u32>().ok())
            {
                break pid;
            }
            assert!(std::time::Instant::now() < end, "子进程没有启动");
            std::thread::sleep(Duration::from_millis(100));
        };
        let grandchild = Process::open_query(pid).unwrap();
        assert!(
            grandchild.in_job(job.as_handle()).unwrap(),
            "孙进程不在作业里"
        );
        job.terminate(1);
        assert!(
            grandchild
                .wait(Some(Duration::from_secs(5)))
                .unwrap()
                .is_some(),
            "结束作业后孙进程仍在运行"
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
