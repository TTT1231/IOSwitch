//! Windows 进程和端口：作业对象保证派生进程能一起结束，TCP 表用来核对端口归属。

use std::{
    collections::HashMap,
    ffi::OsString,
    ffi::c_void,
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    os::windows::ffi::OsStrExt,
    os::windows::{
        io::{AsHandle, AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::Path,
    process::{Child, Command},
    ptr,
    sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError},
    thread,
    time::{Duration, Instant},
};

use super::Linker;
use ioswitch_terminal::{
    direct, links,
    process::{Job as ShellJob, Process as Peer, Suspended, packaged},
};
use windows_sys::Wdk::System::SystemInformation::{
    NtQuerySystemInformation, SystemProcessInformation,
};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, ERROR_INSUFFICIENT_BUFFER, FILETIME, HANDLE, STATUS_INFO_LENGTH_MISMATCH,
        WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    NetworkManagement::IpHelper::{
        GetExtendedTcpTable, GetExtendedUdpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID,
        MIB_UDP6ROW_OWNER_PID, MIB_UDPROW_OWNER_PID, TCP_TABLE_CLASS,
        TCP_TABLE_OWNER_PID_CONNECTIONS, TCP_TABLE_OWNER_PID_LISTENER, UDP_TABLE_OWNER_PID,
    },
    Networking::WinSock::{AF_INET, AF_INET6},
    System::{
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JobObjectBasicProcessIdList, JobObjectExtendedLimitInformation,
            QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
        },
        Threading::{
            CREATE_NEW_CONSOLE, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
            GetExitCodeProcess, GetProcessTimes, INFINITE, OpenProcess, PROCESS_INFORMATION,
            PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA,
            PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, QueryFullProcessImageNameW,
            STARTF_USESHOWWINDOW, STARTUPINFOW, THREAD_QUERY_INFORMATION, TerminateProcess,
            WaitForSingleObject,
        },
        WindowsProgramming::SYSTEM_PROCESS_INFORMATION,
    },
    UI::WindowsAndMessaging::SW_HIDE,
};

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtResumeProcess(process: HANDLE) -> i32;
    fn NtGetNextThread(
        process: HANDLE,
        thread: HANDLE,
        access: u32,
        attributes: u32,
        flags: u32,
        next: *mut HANDLE,
    ) -> i32;
    fn NtQueryInformationThread(
        thread: HANDLE,
        class: i32,
        info: *mut c_void,
        size: u32,
        returned: *mut u32,
    ) -> i32;
}

/// 关闭句柄（包括 ioswitch 异常退出）时，系统会结束作业内的全部进程。
/// 受管终端的 Shell 另有一个作业，见 [`Job::share_shell`]；
/// 进不了这两个作业的后代进程各有一个，见 [`Tracked`]
pub struct Job(
    HANDLE,
    Mutex<Vec<Tracked>>,
    OnceLock<(ShellJob, Option<links::Watch>)>,
);

/// 已核实属于本实例的进程。留着句柄，它退出后进程号不会被复用，还能找到它启动的程序：
/// 商店版 PowerShell 启动的程序会脱离作业，启动后它自己可能马上退出
struct Tracked {
    pid: u32,
    handle: OwnedHandle,
    /// 单独给它建的作业。用执行别名打开的商店版 PowerShell 创建时自带作业，只能再进空作业
    job: Option<ShellJob>,
    /// 看到它时还没创建完，先不放进作业，见 [`half_created`]
    pending: bool,
}

impl Tracked {
    fn alive(&self) -> bool {
        handle_alive(self.handle.as_raw_handle())
    }

    /// 它自己或它留在单独作业里的后代还在运行
    fn active(&self) -> bool {
        self.alive()
            || self
                .job
                .as_ref()
                .is_some_and(|job| !members(job.raw()).is_empty())
    }
}

// SAFETY: 作业句柄可以在任意线程使用
unsafe impl Send for Job {}
unsafe impl Sync for Job {}

impl AsHandle for Job {
    fn as_handle(&self) -> BorrowedHandle<'_> {
        // SAFETY: 句柄非空，在 Job 存活期间有效
        unsafe { BorrowedHandle::borrow_raw(self.0) }
    }
}

/// 进程从创建到加入作业之间，ioswitch 退出会留下一个永远挂起的进程，所以这两步拿着锁做
static STARTING: Mutex<()> = Mutex::new(());

fn starting() -> MutexGuard<'static, ()> {
    STARTING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 退出前调用：等正在创建的进程加入作业，之后不再创建。锁不放开，只能在进程马上结束时用
pub fn stop_starting() {
    std::mem::forget(starting());
}

impl Job {
    pub fn new() -> io::Result<Self> {
        // SAFETY: 参数均为空或指向有效的局部变量，长度与类型一致
        unsafe {
            let handle = CreateJobObjectW(ptr::null(), ptr::null());
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            let job = Self(handle, Mutex::new(vec![]), OnceLock::new());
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
        let _starting = starting();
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

    /// 放进作业再让它运行。用于带断网标记的程序
    pub fn start(&self, program: impl FnOnce() -> io::Result<Suspended>) -> io::Result<Peer> {
        let _starting = starting();
        let mut child = program()?;
        // SAFETY: 两个句柄在调用期间都有效。放不进去时丢弃 child，挂起的进程随之结束
        if unsafe { AssignProcessToJobObject(self.0, child.process.raw()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        child.resume()?;
        child.process.try_clone()
    }

    /// 把别的程序替我们打开的窗口助手放进作业。必须真的进了作业才算成功，
    /// 不能退回只保留句柄：IOSwitch 被强制结束时只有作业能保证关掉它
    pub fn enroll(&self, process: &Peer) -> io::Result<()> {
        if !process.in_job(self.as_handle())? {
            // SAFETY: 两个句柄在调用期间都有效
            if unsafe { AssignProcessToJobObject(self.0, process.raw()) } == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        if !process.in_job(self.as_handle())? {
            return Err(io::Error::other("进程没有进入作业"));
        }
        Ok(())
    }

    /// 另建一个空作业放受管终端的 Shell。微软商店版 PowerShell 创建时自带作业，
    /// Windows 不许它再进已经有窗口助手的作业，空的可以。返回给助手用的句柄，
    /// 助手创建 Shell 后立即放进去，之后任何一方消失都不会留下 Shell。
    /// 里面打开外部网页的日常浏览器交给 `linker`，绕过包装程序启动的 `claude` 等也拦下，由 `cli` 说明
    pub fn share_shell(
        &self,
        helper: &Peer,
        linker: Option<Linker>,
        cli: &Path,
    ) -> io::Result<u64> {
        let job = ShellJob::new()?;
        let cli = cli.to_path_buf();
        let refuse = move |pid, tool| direct::tell(&cli, pid, tool);
        let watch = linker
            .map(|linker| links::watch_shell(job.as_handle(), move |url| linker(&url), refuse))
            .transpose()?;
        let handle = job.share(helper)?;
        self.2
            .set((job, watch))
            .map_err(|_| io::Error::other("这个实例已经有 Shell"))?;
        Ok(handle)
    }

    /// 进程在不在本实例里
    pub fn contains(&self, process: &Peer) -> io::Result<bool> {
        self.holds(process.raw())
    }

    fn holds(&self, process: HANDLE) -> io::Result<bool> {
        let tracked = self.tracked();
        for job in self.handles(&tracked) {
            let mut inside = 0;
            // SAFETY: 两个句柄在调用期间有效
            if unsafe { IsProcessInJob(process, job, &mut inside) } == 0 {
                return Err(io::Error::last_os_error());
            }
            if inside != 0 {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// 本实例的全部作业：先是窗口助手的，再是 Shell 的，最后是单独给后代进程建的。
    /// 调用者拿着 `tracked` 的锁，用完之前这些作业不会关闭
    fn handles<'a>(&'a self, tracked: &'a [Tracked]) -> impl Iterator<Item = HANDLE> + 'a {
        [self.0]
            .into_iter()
            .chain(self.2.get().map(|(job, _)| job.raw()))
            .chain(
                tracked
                    .iter()
                    .filter_map(|process| process.job.as_ref())
                    .map(ShellJob::raw),
            )
    }

    pub fn pids(&self) -> Vec<u32> {
        let tracked = self.tracked();
        let mut all: Vec<u32> = self.handles(&tracked).flat_map(members).collect();
        // 一般的 Shell 同时在两个作业里
        all.sort_unstable();
        all.dedup();
        all
    }

    fn is_empty(&self) -> bool {
        self.pids().is_empty() && !self.tracked().iter().any(Tracked::alive)
    }

    /// 用新的控制台启动控制台程序。标准句柄由系统绑定到新控制台，
    /// 不能先交给 Command，否则没有控制台的界面进程会把空句柄传下去。
    pub fn spawn_console(
        &self,
        program: &Path,
        args: &[String],
        env: &[(OsString, OsString)],
        cwd: Option<&Path>,
        hidden: bool,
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
        let mut startup = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        if hidden {
            startup.dwFlags = STARTF_USESHOWWINDOW;
            startup.wShowWindow = SW_HIDE as u16;
        }
        let mut info = PROCESS_INFORMATION::default();
        let _starting = starting();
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

    /// 有些子进程不在作业里，例如终端里再用执行别名打开的商店版 PowerShell 和它启动的程序。
    /// 顺着进程树找出来放进作业
    pub fn track_children(&self) -> io::Result<Vec<u32>> {
        let mut missing = Vec::new();
        for pid in self.pids() {
            self.remember_member(pid);
        }
        self.adopt_pending();
        // 含上次之后退出的：它启动的程序可能还没收进来，查完这一次再去掉
        let mut members: Vec<u32> = self.tracked().iter().map(|process| process.pid).collect();
        if members.is_empty() {
            return Ok(missing);
        }
        let tree = self.tree()?;
        let mut cursor = 0;
        while cursor < members.len() {
            let parent = members[cursor];
            cursor += 1;
            for &(ppid, child) in &tree {
                if ppid != parent || members.contains(&child) {
                    continue;
                }
                match self.track_child(parent, child) {
                    Ok(true) => members.push(child),
                    Ok(false) => {}
                    Err(_) if self.tree()?.contains(&(parent, child)) => missing.push(child),
                    Err(_) => {} // 核对过程中子进程已经退出
                }
            }
        }
        self.tracked().retain(Tracked::active);
        Ok(missing)
    }

    /// 退出了还拿着句柄的进程不在系统的列表里，它们的启动时间从句柄查
    fn tree(&self) -> io::Result<Vec<(u32, u32)>> {
        let known = self
            .tracked()
            .iter()
            .filter_map(|process| Some((process.pid, created(&process.handle).ok()? as i64)))
            .collect();
        Ok(tree(&processes()?, known))
    }

    fn track_child(&self, parent: u32, child: u32) -> io::Result<bool> {
        let p = open_process(parent, PROCESS_QUERY_LIMITED_INFORMATION)?;
        let c = open_process(
            child,
            PROCESS_QUERY_LIMITED_INFORMATION
                | PROCESS_SET_QUOTA
                | PROCESS_TERMINATE
                | PROCESS_SYNCHRONIZE,
        )?;
        // 持有两个句柄后重查父子关系和创建时间，防止退出后 PID 复用。
        if !self.tree()?.contains(&(parent, child)) || created(&c)? < created(&p)? {
            return Ok(false);
        }
        let inside = self.holds(c.as_raw_handle())?;
        // 句柄先留着，这时停档也能结束它
        let pending = !inside && half_created(child, &c);
        let own = match inside || pending {
            true => None,
            false => self.adopt(c.as_raw_handle()),
        };
        self.remember(child, c, own, pending);
        Ok(true)
    }

    /// 上次还没创建完的，创建完了就收进作业
    fn adopt_pending(&self) {
        let pending: Vec<(u32, OwnedHandle)> = self
            .tracked()
            .iter()
            .filter(|process| process.pending)
            .filter_map(|process| Some((process.pid, process.handle.try_clone().ok()?)))
            .collect();
        for (pid, handle) in pending {
            if half_created(pid, &handle) {
                continue;
            }
            let own = match self.holds(handle.as_raw_handle()) {
                Ok(true) => None,
                _ => self.adopt(handle.as_raw_handle()),
            };
            if let Some(process) = self.tracked().iter_mut().find(|x| x.pid == pid) {
                process.job = own;
                process.pending = false;
            }
        }
    }

    /// 把脱离了作业的后代收进来。终端的放进 Shell 的作业，进不去就单独给它建一个。
    /// 连空作业也进不了时，停止时还能按句柄结束，IOSwitch 被强制结束时会留下
    fn adopt(&self, process: HANDLE) -> Option<ShellJob> {
        // SAFETY: 两个句柄在调用期间由调用者和 self 持有
        let assign = |job: HANDLE| unsafe { AssignProcessToJobObject(job, process) } != 0;
        let shell = self.2.get().map(|(job, _)| job);
        if assign(shell.map_or(self.0, ShellJob::raw)) {
            return None;
        }
        let job = ShellJob::new().ok()?;
        assign(job.raw()).then_some(job)
    }

    fn tracked(&self) -> MutexGuard<'_, Vec<Tracked>> {
        self.1
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// 留下作业里一个进程的句柄。打不开的刚好退出了；它的进程号也可能已经分给别的程序，
    /// 打开后要再核对一次，否则停止时会结束不相干的程序
    fn remember_member(&self, pid: u32) {
        let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | PROCESS_SYNCHRONIZE;
        if let Ok(process) = open_process(pid, access)
            && self.holds(process.as_raw_handle()).unwrap_or(false)
        {
            self.remember(pid, process, None, false);
        }
    }

    /// 已经有它的句柄时不重复留：句柄在，进程号就还是它的
    fn remember(&self, pid: u32, handle: OwnedHandle, job: Option<ShellJob>, pending: bool) {
        let mut tracked = self.tracked();
        if tracked.iter().all(|process| process.pid != pid) {
            tracked.push(Tracked {
                pid,
                handle,
                job,
                pending,
            });
        }
    }

    /// 结束作业内和已跟踪的作业外进程，返回超时后仍未退出的 PID
    pub fn stop(&self) -> Vec<u32> {
        self.stop_with(1)
    }

    /// `code` 是被结束进程的退出码
    fn stop_with(&self, code: u32) -> Vec<u32> {
        // 进程离开作业的列表时还没有完全退出，文件也还占着。拿着句柄等到真正退出
        let ending: Vec<(u32, OwnedHandle)> = self
            .pids()
            .into_iter()
            .filter_map(|pid| Some((pid, open_process(pid, PROCESS_SYNCHRONIZE).ok()?)))
            .collect();
        {
            let tracked = self.tracked();
            // 先结束窗口助手，它就不会再往 Shell 的作业里放进程
            for job in self.handles(&tracked) {
                // SAFETY: 句柄在 self 存活期间有效
                unsafe { TerminateJobObject(job, code) };
            }
            for process in tracked.iter() {
                // SAFETY: 句柄由 remember 留着
                unsafe { TerminateProcess(process.handle.as_raw_handle(), code) };
            }
        }
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            let mut left = self.pids();
            for (pid, handle) in &ending {
                if handle_alive(handle.as_raw_handle() as HANDLE) && !left.contains(pid) {
                    left.push(*pid);
                }
            }
            for process in self.tracked().iter() {
                if process.alive() && !left.contains(&process.pid) {
                    left.push(process.pid);
                }
            }
            left.sort_unstable();
            if left.is_empty() || Instant::now() > end {
                return left;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // 没有作业的子进程不会随作业句柄关闭而退出，Drop 也必须终止。
        for process in self.tracked().iter() {
            // SAFETY: handle 在 self 存活期间有效
            unsafe { TerminateProcess(process.handle.as_raw_handle(), 1) };
        }
        // SAFETY: 句柄由 new 创建，只关闭一次
        unsafe { CloseHandle(self.0) };
    }
}

/// IOSwitch 自己临时运行的程序，例如查额度的。丢弃时连它启动的程序一起结束
pub struct Aside {
    pub process: Peer,
    job: Arc<Job>,
}

impl Drop for Aside {
    fn drop(&mut self) {
        self.job.stop();
    }
}

/// 当前档案启动的全部应用，一个实例一个作业。商店版 PowerShell 自带作业，
/// 不能加入已经有其他程序的作业，共用一个会让第二个终端打不开。
#[derive(Default)]
pub struct Apps(Vec<Arc<Job>>);

impl Apps {
    /// 在新作业里启动。应用退出后作业仍保留，直到它留下的子进程也都结束
    pub fn launch<T>(
        &mut self,
        start: impl FnOnce(&Job) -> io::Result<T>,
    ) -> io::Result<(T, Arc<Job>)> {
        let job = Arc::new(Job::new()?);
        let child = start(&job)?;
        self.prune();
        self.0.push(job.clone());
        Ok((child, job))
    }

    /// 临时运行一个程序。停档时和应用一起先结束，不会比内核活得久
    pub fn aside(&mut self, program: impl FnOnce() -> io::Result<Suspended>) -> io::Result<Aside> {
        let (process, job) = self.launch(|job| job.start(program))?;
        Ok(Aside { process, job })
    }

    /// 先建好作业再打开窗口：窗口还没报到时停档，也能按作业结束本次启动
    pub fn reserve(&mut self) -> io::Result<Arc<Job>> {
        let job = Arc::new(Job::new()?);
        self.prune();
        self.0.push(job.clone());
        Ok(job)
    }

    /// 只结束这一个实例
    pub fn forget(&mut self, job: &Arc<Job>) {
        job.stop_with(0);
        self.0.retain(|kept| !Arc::ptr_eq(kept, job));
    }

    /// 去掉已经空了、也没有实例在用的作业
    fn prune(&mut self) {
        self.0.retain(|job| {
            Arc::strong_count(job) > 1 || job.track_children().is_err() || !job.is_empty()
        });
    }

    /// 还有程序在运行，包括窗口关掉后留下的
    pub fn active(&self) -> bool {
        self.0.iter().any(|job| !job.is_empty())
    }

    /// 不在 `used` 里的作业还留着的进程
    pub fn stray(&self, used: &[&Arc<Job>]) -> Vec<u32> {
        let own = |job: &&Arc<Job>| !used.iter().any(|kept| Arc::ptr_eq(kept, job));
        self.0
            .iter()
            .filter(own)
            .flat_map(|job| job.pids())
            .collect()
    }

    pub fn track_children(&self) -> io::Result<Vec<u32>> {
        let mut missing = vec![];
        for job in &self.0 {
            missing.extend(job.track_children()?);
        }
        Ok(missing)
    }

    /// 按正常退出结束。Windows Terminal 这类程序看到非 0 退出码会留着标签页
    pub fn stop(&self) -> Vec<u32> {
        self.0.iter().flat_map(|job| job.stop_with(0)).collect()
    }
}

/// 商店版程序创建到一半：进程已经有了，Windows 还在给它准备程序包的环境。
/// 这时抢先放进别的作业，Windows 会报拒绝访问，程序就打不开。
/// 不能看它在不在作业里：放进程序包自带的作业以后，还有几步没做完。
/// 全部做完才放行主线程，受管终端的 Shell 由助手放进作业后才放行。一直不放行的不等
fn half_created(pid: u32, handle: &OwnedHandle) -> bool {
    const LIMIT: u64 = 10 * 10_000_000;
    created(handle).is_ok_and(|at| super::terminal::now().saturating_sub(at) < LIMIT)
        && Peer::open_query(pid)
            .and_then(|process| process.image())
            .is_ok_and(|image| packaged(&image))
        && open_process(pid, PROCESS_QUERY_INFORMATION).is_ok_and(|process| not_started(&process))
}

/// 主线程还没有，或者还挂起着
fn not_started(process: &OwnedHandle) -> bool {
    const STATUS_NO_MORE_ENTRIES: i32 = 0x8000_001A_u32 as i32;
    const THREAD_SUSPEND_COUNT: i32 = 35;
    let mut thread = ptr::null_mut();
    // SAFETY: 进程句柄有效；从空线程开始取到的是第一个，也就是主线程
    let status = unsafe {
        NtGetNextThread(
            process.as_raw_handle(),
            ptr::null_mut(),
            THREAD_QUERY_INFORMATION,
            0,
            0,
            &mut thread,
        )
    };
    if status != 0 {
        return status == STATUS_NO_MORE_ENTRIES;
    }
    // SAFETY: 上面成功时返回的新句柄，只交给 OwnedHandle 一次
    let thread = unsafe { OwnedHandle::from_raw_handle(thread) };
    let mut count = 0u32;
    // SAFETY: 句柄有效，缓冲区是一个 u32，长度如实传入
    let status = unsafe {
        NtQueryInformationThread(
            thread.as_raw_handle(),
            THREAD_SUSPEND_COUNT,
            (&raw mut count).cast(),
            size_of::<u32>() as u32,
            ptr::null_mut(),
        )
    };
    status == 0 && count > 0
}

/// 作业里的进程号
fn members(job: HANDLE) -> Vec<u32> {
    // 头部是两个 u32（总数和返回数），后面是 PID 数组
    let mut buffer = vec![0usize; 4096];
    let size = size_of_val(&buffer[..]) as u32;
    // SAFETY: 缓冲区按 usize 对齐，长度如实传入
    let ok = unsafe {
        QueryInformationJobObject(
            job,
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

fn handle_alive(handle: HANDLE) -> bool {
    // SAFETY: handle 是进程句柄
    unsafe { WaitForSingleObject(handle, 0) == WAIT_TIMEOUT }
}

/// 启动窗口程序，先放进只收通知的作业再运行。放不进去时照样打开
pub fn spawn_watched(command: &mut Command, flags: u32, job: &ShellJob) -> io::Result<Child> {
    let _starting = starting();
    let mut child = command.creation_flags(flags | CREATE_SUSPENDED).spawn()?;
    let process = child.as_raw_handle() as HANDLE;
    // SAFETY: 两个句柄在调用期间都有效
    let status = unsafe {
        AssignProcessToJobObject(job.raw(), process);
        NtResumeProcess(process)
    };
    if status < 0 {
        let _ = child.kill();
        let _ = child.wait();
        return Err(io::Error::other(format!("NtResumeProcess {status:#x}")));
    }
    Ok(child)
}

/// 一直等到进程退出
pub fn wait_exit(process: &OwnedHandle) {
    // SAFETY: 句柄在调用期间有效，标准库创建的子进程句柄有等待权限
    unsafe { WaitForSingleObject(process.as_raw_handle(), INFINITE) };
}

fn open_process(pid: u32, access: u32) -> io::Result<OwnedHandle> {
    // SAFETY: 非空返回值是当前进程拥有的句柄，只交给 OwnedHandle 一次。
    unsafe {
        let h = OpenProcess(access, 0, pid);
        if h.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedHandle::from_raw_handle(h))
    }
}

/// 进程的创建时间，FILETIME 格式
pub fn created(process: &impl AsRawHandle) -> io::Result<u64> {
    let mut start = FILETIME::default();
    let mut end = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: process 具有查询权限，输出参数均为有效的 FILETIME 缓冲区。
    if unsafe {
        GetProcessTimes(
            process.as_raw_handle(),
            &mut start,
            &mut end,
            &mut kernel,
            &mut user,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok((u64::from(start.dwHighDateTime) << 32) | u64::from(start.dwLowDateTime))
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

/// 读系统的网络表。`query` 按给定的缓冲区和长度调用一次系统接口
fn ip_table(query: impl Fn(*mut c_void, &mut u32) -> u32) -> io::Result<Vec<u32>> {
    let mut size = 0u32;
    let mut buffer: Vec<u32> = vec![];
    loop {
        let data = if buffer.is_empty() {
            ptr::null_mut()
        } else {
            buffer.as_mut_ptr().cast()
        };
        match query(data, &mut size) {
            0 if !buffer.is_empty() => return Ok(buffer),
            0 | ERROR_INSUFFICIENT_BUFFER => {
                // 表可能在两次调用之间变大，多留一些空间
                size = size.div_ceil(4) * 4 + 1024;
                buffer = vec![0; size as usize / 4];
            }
            code => return Err(io::Error::from_raw_os_error(code as i32)),
        }
    }
}

fn tcp_table(family: u16, class: TCP_TABLE_CLASS) -> io::Result<Vec<u32>> {
    // SAFETY: data 为空时只查询所需大小，否则 size 与缓冲区字节数一致
    ip_table(|data, size| unsafe { GetExtendedTcpTable(data, size, 0, family.into(), class, 0) })
}

/// 当前所有 IPv4 TCP 监听及其进程
pub fn listeners() -> io::Result<Vec<Listener>> {
    let buffer = tcp_table(AF_INET, TCP_TABLE_OWNER_PID_LISTENER)?;
    // SAFETY: IPv4 OWNER_PID 行只含 u32 字段，表头后的地址按 4 字节对齐。
    let (_, rows, _) = unsafe { buffer[1..].align_to::<MIB_TCPROW_OWNER_PID>() };
    Ok(rows
        .iter()
        .take(buffer[0] as usize)
        .map(|row| Listener {
            ip: Ipv4Addr::from(row.dwLocalAddr.to_ne_bytes()),
            port: (row.dwLocalPort as u16).swap_bytes(),
            pid: row.dwOwningPid,
        })
        .collect())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Connection {
    pub pid: u32,
    pub local_port: u16,
    pub peer: SocketAddr,
}

/// UDP 本地端点。系统的表里没有远端地址
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct UdpEndpoint {
    pub pid: u32,
    pub local: SocketAddr,
}

struct Process {
    pid: u32,
    parent: u32,
    created: i64,
}

/// 系统里的全部进程。不逐个打开进程，没有权限的系统进程也能读到启动时间
fn processes() -> io::Result<Vec<Process>> {
    let mut size = 0u32;
    // 条目含指针，按 8 字节对齐
    let mut buffer: Vec<u64> = vec![];
    loop {
        // SAFETY: size 与缓冲区字节数一致，首次长度为 0，只查询所需大小
        let status = unsafe {
            NtQuerySystemInformation(
                SystemProcessInformation,
                buffer.as_mut_ptr().cast(),
                size_of_val(&buffer[..]) as u32,
                &mut size,
            )
        };
        match status {
            0 => break,
            // 两次查询之间可能有新进程，多留一些空间
            STATUS_INFO_LENGTH_MISMATCH => buffer = vec![0; size as usize / 8 + 8192],
            _ => {
                return Err(io::Error::other(format!(
                    "NtQuerySystemInformation {status:#x}"
                )));
            }
        }
    }
    let mut found = vec![];
    let mut offset = 0;
    loop {
        // SAFETY: 系统写入的条目首尾相接，offset 始终指向其中一个条目的开头
        let row = unsafe {
            &*buffer
                .as_ptr()
                .byte_add(offset)
                .cast::<SYSTEM_PROCESS_INFORMATION>()
        };
        let mut created = [0; 8];
        // 启动时间和父进程号在官方绑定里没有命名，分别是 Reserved1 的第 24 字节起和 Reserved2
        created.copy_from_slice(&row.Reserved1[24..32]);
        found.push(Process {
            pid: row.UniqueProcessId as usize as u32,
            parent: row.Reserved2 as usize as u32,
            created: i64::from_le_bytes(created),
        });
        if row.NextEntryOffset == 0 {
            return Ok(found);
        }
        offset += row.NextEntryOffset as usize;
    }
}

/// `parent` 在 `since` 之后启动的进程。时间是 FILETIME
pub fn children_since(parent: u32, since: u64) -> io::Result<Vec<u32>> {
    Ok(processes()?
        .iter()
        .filter(|x| x.parent == parent && x.created as u64 >= since)
        .map(|x| x.pid)
        .collect())
}

/// 当前全部的（父进程号，子进程号）
fn process_tree() -> io::Result<Vec<(u32, u32)>> {
    Ok(tree(&processes()?, HashMap::new()))
}

/// 父进程退出后，它的进程号可能分给新进程，原来的子进程看起来就成了新进程的子进程。
/// 真正的子进程不会比父进程启动得早。`created` 是已经退出、不在 `all` 里的父进程的启动时间，
/// 缺了它，分到旧进程号的程序一退出，早就在运行的系统进程就会被当成它的子进程
fn tree(all: &[Process], mut created: HashMap<u32, i64>) -> Vec<(u32, u32)> {
    created.extend(all.iter().map(|x| (x.pid, x.created)));
    all.iter()
        .filter(|x| {
            created
                .get(&x.parent)
                .is_none_or(|parent| *parent <= x.created)
        })
        .map(|x| (x.parent, x.pid))
        .collect()
}

fn include_descendants(pids: &mut Vec<u32>) -> io::Result<()> {
    let tree = process_tree()?;
    let mut cursor = 0;
    while cursor < pids.len() {
        for &(parent, pid) in &tree {
            if parent == pids[cursor] && !pids.contains(&pid) {
                pids.push(pid);
            }
        }
        cursor += 1;
    }
    Ok(())
}

/// 进程树的 TCP 连接，含正在建立的。比采样间隔短的连接可能漏掉
pub fn connections(mut pids: Vec<u32>) -> io::Result<Vec<Connection>> {
    include_descendants(&mut pids)?;
    let mut found = vec![];
    let mut record = |pid, local: u32, ip: IpAddr, remote: u32| {
        if pid != 0 && pids.contains(&pid) {
            found.push(Connection {
                pid,
                local_port: u16::from_be(local as u16),
                peer: SocketAddr::new(ip.to_canonical(), u16::from_be(remote as u16)),
            });
        }
    };
    let v4 = tcp_table(AF_INET, TCP_TABLE_OWNER_PID_CONNECTIONS)?;
    // SAFETY: IPv4 和 IPv6 的 OWNER_PID 行只含 u32 和字节数组，表头占一个 u32。
    let (_, rows, _) = unsafe { v4[1..].align_to::<MIB_TCPROW_OWNER_PID>() };
    for row in rows.iter().take(v4[0] as usize) {
        record(
            row.dwOwningPid,
            row.dwLocalPort,
            Ipv4Addr::from(row.dwRemoteAddr.to_ne_bytes()).into(),
            row.dwRemotePort,
        );
    }
    let v6 = tcp_table(AF_INET6, TCP_TABLE_OWNER_PID_CONNECTIONS)?;
    let (_, rows, _) = unsafe { v6[1..].align_to::<MIB_TCP6ROW_OWNER_PID>() };
    for row in rows.iter().take(v6[0] as usize) {
        record(
            row.dwOwningPid,
            row.dwLocalPort,
            Ipv6Addr::from(row.ucRemoteAddr).into(),
            row.dwRemotePort,
        );
    }
    Ok(found)
}

/// 从本机 `port` 连到本机 `server` 端口的是哪个进程
pub fn client_of(port: u16, server: u16) -> Option<u32> {
    let table = tcp_table(AF_INET, TCP_TABLE_OWNER_PID_CONNECTIONS).ok()?;
    // SAFETY: IPv4 的 OWNER_PID 行只含 u32，表头占一个 u32。
    let (_, rows, _) = unsafe { table[1..].align_to::<MIB_TCPROW_OWNER_PID>() };
    let ends = (u32::from(port.to_be()), u32::from(server.to_be()));
    let mut rows = rows.iter().take(table[0] as usize);
    rows.find(|row| (row.dwLocalPort, row.dwRemotePort) == ends && row.dwOwningPid != 0)
        .map(|row| row.dwOwningPid)
}

fn udp_table(family: u16) -> io::Result<Vec<u32>> {
    // SAFETY: data 为空时只查询所需大小，否则 size 与缓冲区字节数一致
    ip_table(|data, size| unsafe {
        GetExtendedUdpTable(data, size, 0, family.into(), UDP_TABLE_OWNER_PID, 0)
    })
}

/// 进程树打开的 UDP 本地端口，看不到发往哪里
pub fn udp_endpoints(mut pids: Vec<u32>) -> io::Result<Vec<UdpEndpoint>> {
    include_descendants(&mut pids)?;
    let mut found = vec![];
    let mut record = |pid: u32, local: SocketAddr| {
        if pid != 0 && pids.contains(&pid) {
            found.push(UdpEndpoint { pid, local });
        }
    };
    let v4 = udp_table(AF_INET)?;
    // SAFETY: IPv4 OWNER_PID 行只含 u32 字段，表头占一个 u32。
    let (_, rows, _) = unsafe { v4[1..].align_to::<MIB_UDPROW_OWNER_PID>() };
    for row in rows.iter().take(v4[0] as usize) {
        record(
            row.dwOwningPid,
            SocketAddr::new(
                Ipv4Addr::from(row.dwLocalAddr.to_ne_bytes()).into(),
                u16::from_be(row.dwLocalPort as u16),
            ),
        );
    }
    let v6 = udp_table(AF_INET6)?;
    // SAFETY: IPv6 OWNER_PID 行只含 u32 和字节数组，表头占一个 u32。
    let (_, rows, _) = unsafe { v6[1..].align_to::<MIB_UDP6ROW_OWNER_PID>() };
    for row in rows.iter().take(v6[0] as usize) {
        record(
            row.dwOwningPid,
            SocketAddr::new(
                Ipv6Addr::from(row.ucLocalAddr).into(),
                u16::from_be(row.dwLocalPort as u16),
            ),
        );
    }
    found.sort_by_key(|row| (row.pid, row.local));
    found.dedup();
    Ok(found)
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

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::JobObjects::JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;

    #[test]
    fn reused_pid_does_not_adopt_older_processes() {
        let process = |pid, parent, created| Process {
            pid,
            parent,
            created,
        };
        // 612 的父进程 1392 早已退出，进程号后来分给了应用
        let all = [
            process(612, 1392, 10),
            process(1392, 500, 90),
            process(700, 1392, 95),
            process(800, 900, 20),
        ];
        assert_eq!(
            tree(&all, HashMap::new()),
            [(500, 1392), (1392, 700), (900, 800)]
        );
        // 900 也分给了应用，应用已经退出，只剩句柄
        let known = HashMap::from([(900, 50)]);
        assert_eq!(tree(&all, known), [(500, 1392), (1392, 700)]);
    }

    #[test]
    fn process_outside_the_job_is_not_remembered() {
        let (job, other) = (Job::new().unwrap(), Job::new().unwrap());
        let mut mine = paused_cmd(&job, "exit");
        let mut stranger = paused_cmd(&other, "exit");
        job.remember_member(mine.id());
        // 和进程号被别的程序用上时一样
        job.remember_member(stranger.id());
        let known: Vec<_> = job.tracked().iter().map(|process| process.pid).collect();
        assert_eq!(known, [mine.id()]);
        assert!(job.stop().is_empty());
        assert!(stranger.try_wait().unwrap().is_none(), "结束了不相干的程序");
        assert!(other.stop().is_empty());
        mine.wait().unwrap();
        stranger.wait().unwrap();
    }

    /// 和商店版 PowerShell 一样，作业里的进程启动的程序会脱离作业
    fn leaky_job() -> Job {
        let job = Job::new().unwrap();
        // SAFETY: 结构体按要求填写，长度如实传入
        unsafe {
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags =
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
            assert_ne!(
                SetInformationJobObject(
                    job.0,
                    JobObjectExtendedLimitInformation,
                    (&raw const limits).cast(),
                    size_of_val(&limits) as u32,
                ),
                0
            );
        }
        job
    }

    /// 在作业里启动 Cmd，按一次回车后它才执行 `line`
    fn paused_cmd(job: &Job, line: &str) -> Child {
        let mut command = Command::new("cmd");
        command
            .args(["/d", "/s", "/c"])
            .raw_arg(format!("\"pause >nul & {line}\""))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null());
        job.spawn(&mut command, 0x0800_0000).unwrap()
    }

    fn press_enter(cmd: &mut Child) {
        use std::io::Write;
        cmd.stdin.take().unwrap().write_all(b"\r\n").unwrap();
    }

    /// `parent` 启动的 ping
    fn ping_of(parent: u32) -> Peer {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let found = ioswitch_terminal::process::snapshot()
                .unwrap()
                .into_iter()
                .find(|x| x.parent == parent && x.name.eq_ignore_ascii_case("ping.exe"));
            if let Some(entry) = found {
                return Peer::open_for_job(entry.pid).unwrap();
            }
            assert!(Instant::now() < end, "ping 没有启动");
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn child_that_cannot_join_gets_its_own_job() {
        let job = leaky_job();
        let mut cmd = paused_cmd(&job, "ping -n 60 127.0.0.1");
        press_enter(&mut cmd);
        let ping = ping_of(cmd.id());
        // 已经在别的作业里，只能再进空作业
        let other = ShellJob::new().unwrap();
        other.assign(&ping).unwrap();
        assert!(!job.contains(&ping).unwrap());
        assert!(job.enroll(&ping).is_err(), "主作业本来就进得去，测不出来");

        assert!(job.track_children().unwrap().is_empty());
        assert!(job.contains(&ping).unwrap());
        assert!(job.pids().contains(&ping.id()));
        // 只关掉作业的句柄，和 IOSwitch 被强制结束时一样
        let own = job
            .tracked()
            .iter_mut()
            .find(|process| process.pid == ping.id())
            .and_then(|process| process.job.take());
        assert!(own.is_some(), "没有单独建作业");
        drop(own);
        assert!(
            ping.wait(Some(Duration::from_secs(5))).unwrap().is_some(),
            "作业关闭后仍在运行"
        );
        assert!(job.stop().is_empty());
        cmd.wait().unwrap();
    }

    #[test]
    fn children_of_an_exited_member_are_still_found() {
        let job = leaky_job();
        let mut cmd = paused_cmd(&job, "start /b ping -n 60 127.0.0.1");
        job.track_children().unwrap();
        press_enter(&mut cmd);
        let ping = ping_of(cmd.id());
        cmd.wait().unwrap();
        assert!(!job.contains(&ping).unwrap());

        assert!(job.track_children().unwrap().is_empty());
        assert!(job.contains(&ping).unwrap());
        let known = |pid| job.tracked().iter().any(|process| process.pid == pid);
        assert!(!known(cmd.id()), "退出的进程查过一次后还留着句柄");
        assert!(known(ping.id()));
        assert!(job.stop().is_empty());
        assert!(!ping.alive());
    }

    #[test]
    fn suspended_main_thread_means_not_started() {
        let mut child = Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .creation_flags(CREATE_SUSPENDED)
            .spawn()
            .unwrap();
        let handle = open_process(child.id(), PROCESS_QUERY_INFORMATION).unwrap();
        let before = not_started(&handle);
        // SAFETY: 句柄在调用期间有效
        let status = unsafe { NtResumeProcess(child.as_raw_handle()) };
        let after = not_started(&handle);
        let _ = child.kill();
        let _ = child.wait();
        assert!(before && status == 0 && !after);
    }

    #[test]
    fn process_list_has_start_times_without_opening_processes() {
        let mut child = Command::new("cmd")
            .args(["/c", "pause"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .creation_flags(0x0800_0000)
            .spawn()
            .unwrap();
        let (all, tree) = (processes().unwrap(), process_tree().unwrap());
        let handle = open_process(child.id(), PROCESS_QUERY_LIMITED_INFORMATION).unwrap();
        let expected = created(&handle).unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        let row = all.iter().find(|x| x.pid == child.id()).unwrap();
        assert_eq!(row.created as u64, expected);
        assert!(tree.contains(&(std::process::id(), child.id())));
        // 进程号 4 是 System，普通权限打不开
        assert!(all.iter().any(|x| x.pid == 4 && x.created > 0));
    }
}
