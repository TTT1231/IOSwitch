//! 启动期间的 Ctrl+C、Ctrl+Break 和关闭窗口。
//!
//! 放行前收到就立刻结束本次还没放行的进程，不让 Shell 跳到可输入的提示符；
//! 放行后只是不让本程序被一起结束，事件照常交给 Shell 和前台程序。
//! 不调用 `SetConsoleCtrlHandler(NULL, TRUE)`，那会把忽略 Ctrl+C 传给子进程。

use std::{
    ffi::c_void,
    ptr,
    sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, Ordering},
};

use windows_sys::Win32::{
    Foundation::HANDLE,
    System::{
        Console::SetConsoleCtrlHandler, JobObjects::TerminateJobObject, Threading::TerminateProcess,
    },
};

const IDLE: u8 = 0;
const STARTING: u8 = 1;
const RELEASED: u8 = 2;

static PHASE: AtomicU8 = AtomicU8::new(IDLE);
static JOB: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
static PROCESS: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
static CANCELLED: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn handler(_kind: u32) -> i32 {
    match PHASE.load(Ordering::SeqCst) {
        STARTING => {
            CANCELLED.store(true, Ordering::SeqCst);
            let job = JOB.load(Ordering::SeqCst);
            let process = PROCESS.load(Ordering::SeqCst);
            // SAFETY: 句柄由调用方在注销前保持有效
            unsafe {
                if !job.is_null() {
                    TerminateJobObject(job, 1);
                }
                if !process.is_null() {
                    TerminateProcess(process, 1);
                }
            }
            1
        }
        RELEASED => 1,
        _ => 0,
    }
}

/// 进入启动保护。返回的守卫在本程序结束前一直持有，丢弃时注销回调
pub struct Guard(());

pub fn guard() -> Guard {
    PHASE.store(STARTING, Ordering::SeqCst);
    // SAFETY: 回调是静态函数。先撤销可能从父进程继承的“忽略 Ctrl+C”，
    // 否则回调收不到 Ctrl+C，之后创建的 Shell 也会一直忽略它
    unsafe {
        SetConsoleCtrlHandler(None, 0);
        SetConsoleCtrlHandler(Some(handler), 1);
    }
    Guard(())
}

impl Guard {
    /// 放行前被中断时要结束的作业
    pub fn watch_job(&self, job: HANDLE) {
        JOB.store(job, Ordering::SeqCst);
    }

    /// 放行前被中断时要结束的进程
    pub fn watch_process(&self, process: HANDLE) {
        PROCESS.store(process, Ordering::SeqCst);
    }

    pub fn release(&self) {
        PHASE.store(RELEASED, Ordering::SeqCst);
        JOB.store(ptr::null_mut(), Ordering::SeqCst);
        PROCESS.store(ptr::null_mut(), Ordering::SeqCst);
    }

    pub fn cancelled(&self) -> bool {
        CANCELLED.load(Ordering::SeqCst)
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        JOB.store(ptr::null_mut(), Ordering::SeqCst);
        PROCESS.store(ptr::null_mut(), Ordering::SeqCst);
        // SAFETY: 注销同一个回调
        unsafe { SetConsoleCtrlHandler(Some(handler), 0) };
        PHASE.store(IDLE, Ordering::SeqCst);
    }
}
