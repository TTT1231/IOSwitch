//! 正在启动的受管实例：受管终端和网页版浏览器。确认成功前不算在运行，
//! 停档、切档会丢掉会话和它的作业，启动随即取消。

use std::{
    fs, io,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use ioswitch_terminal::process::Process;

use super::{ManagedChild, RunningApp, Shared, lock, process::Job};

/// 本次启动登记的实例
pub(super) struct Ticket<'a> {
    pub shared: &'a Shared,
    pub run: String,
    pub id: u64,
    job: Mutex<Arc<Job>>,
    /// Git Bash 的临时启动文件
    pub rc: Mutex<Option<PathBuf>>,
    done: AtomicBool,
}

impl<'a> Ticket<'a> {
    pub fn new(shared: &'a Shared, run: String, id: u64, job: Arc<Job>) -> Self {
        Self {
            shared,
            run,
            id,
            job: Mutex::new(job),
            rc: Mutex::new(None),
            done: AtomicBool::new(false),
        }
    }

    /// 在锁里改自己登记的实例。会话换了或实例被撤销时返回空
    pub fn with<T>(&self, change: impl FnOnce(&mut RunningApp) -> T) -> Option<T> {
        let mut inner = lock(&self.shared.inner);
        inner
            .session
            .as_mut()
            .filter(|session| session.run_id == self.run)
            .and_then(|session| session.children.iter_mut().find(|app| app.id == self.id))
            .map(change)
    }

    pub fn job(&self) -> Arc<Job> {
        lock(&self.job).clone()
    }

    /// 换一个新作业。强制结束过进程的作业有时不能再放新进程，会报拒绝访问
    pub fn renew_job(&self) -> io::Result<bool> {
        let mut inner = lock(&self.shared.inner);
        let Some(session) = inner
            .session
            .as_mut()
            .filter(|session| session.run_id == self.run)
        else {
            return Ok(false);
        };
        let Some(app) = session.children.iter_mut().find(|app| app.id == self.id) else {
            return Ok(false);
        };
        let job = session.apps.reserve()?;
        session.apps.forget(&app.job);
        app.job = job.clone();
        *lock(&self.job) = job;
        Ok(true)
    }

    /// 会话没换、实例还在
    pub fn current(&self) -> bool {
        self.with(|_| ()).is_some()
    }

    pub fn set_root(&self, root: Process) {
        self.with(|app| app.child = Some(ManagedChild::Handle(root)));
    }

    /// 最终确认：在同一把锁里核对运行编号和实例，确认后实例转为运行中
    pub fn commit(&self) -> bool {
        let log = &self.shared.settings.log;
        let committed = self.with(|app| app.open(log)).is_some();
        if committed {
            self.finish();
            lock(&self.shared.inner).refresh_apps();
        }
        committed
    }

    /// 已经确认成功，丢弃时不再结束作业
    pub fn finish(&self) {
        self.done.store(true, Ordering::SeqCst);
    }
}

impl Drop for Ticket<'_> {
    /// 没有确认成功的启动：只结束本实例的作业，撤销登记，删掉临时文件
    fn drop(&mut self) {
        if let Some(rc) = lock(&self.rc).take() {
            let _ = fs::remove_file(rc);
        }
        if self.done.load(Ordering::SeqCst) {
            return;
        }
        let mut inner = lock(&self.shared.inner);
        match inner
            .session
            .as_mut()
            .filter(|session| session.run_id == self.run)
        {
            Some(session) => {
                session.apps.forget(&self.job());
                session.children.retain(|app| app.id != self.id);
            }
            None => {
                self.job().stop();
            }
        }
    }
}
