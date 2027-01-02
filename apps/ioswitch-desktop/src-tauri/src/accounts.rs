//! 档案下的账号：保存、删除、选浏览器、打开网页版，以及换线路后重新打开。

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, PoisonError, RwLockReadGuard, RwLockWriteGuard, TryLockError},
    thread,
    time::{Duration, Instant},
};

use ioswitch_log::{Id, Level, Operation};
use ioswitch_terminal::{cowork, erase};
use serde::{Deserialize, Serialize};
use tauri::State;

use crate::{
    app::{Core, Saved, SavedProfile, blocking, lock, noted},
    browser::{Browser, Version, files},
    claude, codex,
    network::{self, BrowserLaunch, journal, reason::Reason},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Platform {
    #[serde(rename = "GPT")]
    Gpt,
    Claude,
    Gemini,
}

impl Platform {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Gpt => "GPT",
            Self::Claude => "Claude",
            Self::Gemini => "Gemini",
        }
    }

    /// 账号能打开的桌面应用
    pub(crate) fn app(self) -> &'static str {
        match self {
            Self::Gpt => "ChatGPT",
            Self::Claude => "Claude",
            Self::Gemini => "Antigravity",
        }
    }
}

/// 只存这几项。网站的登录状态都在浏览器自己的目录里，IOSwitch 不读
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    /// 固定编号，也是数据目录的名字
    pub id: String,
    pub kind: Platform,
    pub name: String,
    pub browser: Browser,
}

/// 浏览器设置里的一个选项
#[derive(Clone, Serialize)]
pub struct BrowserEntry {
    pub id: Browser,
    pub name: &'static str,
    pub available: bool,
    /// 正在用的程序，没装时为空
    pub program: String,
    /// 电脑上装了的几个版本
    pub versions: Vec<Version>,
}

/// 没能打开的是什么
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Failed {
    Web,
    Desktop,
    /// 桌面应用里点开的网页
    Link,
    /// Claude 桌面应用直接打开了用户目录
    Home,
    /// 用着的时候「Claude防护」没了，关掉了 Claude 桌面应用
    Unguarded,
    /// 用着的时候登录成了另一个开着的账号，关掉了后登录的
    Same,
}

impl Failed {
    /// 写在日志里的
    fn code(self) -> &'static str {
        match self {
            Self::Web => "web",
            Self::Desktop => "desktop",
            Self::Link => "link",
            Self::Home => "claude_opened_user_folder",
            Self::Unguarded => "claude_guard_lost",
            Self::Same => "same_account_signed_in",
        }
    }
}

/// 自动打开时没通过的账号。没有点按钮的操作可以接住报错，放在快照里
#[derive(Clone, Serialize)]
pub struct WebFailure {
    /// 递增的编号，界面凭它判断提示过没有
    pub seq: u64,
    pub what: Failed,
    pub account: String,
    pub message: String,
}

/// 换线路时关掉的网页版和桌面应用，新线路通过后重新打开。只记在内存里
#[derive(Default)]
pub(crate) struct Reopen {
    profile: String,
    accounts: Vec<String>,
    desktop: Vec<String>,
}

/// 也是数据目录的名字，要短：里面的项目目录可能很深，路径不能超过 Windows 的 260 个字符；
/// Codex 后台服务的套接字更短，整条路径只能有 107 个
fn new_id() -> Result<String, String> {
    let mut bytes = [0u8; 4];
    getrandom::fill(&mut bytes).map_err(|_| "没能生成账号编号，请重试".to_string())?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn find<'a>(profile: &'a SavedProfile, id: &str) -> Result<&'a Account, String> {
    profile
        .accounts
        .iter()
        .find(|account| account.id == id)
        .ok_or_else(|| "这个账号已经不存在".into())
}

/// 在用户选的文件夹里单独建一个，不和里面别的东西混在一起
fn own_folder(chosen: &Path) -> Result<PathBuf, String> {
    // 浏览器的数据放在网络位置会损坏
    if !chosen.is_absolute() || chosen.to_string_lossy().starts_with(r"\\") {
        return Err("只能放在本机硬盘上，换一个".into());
    }
    if chosen.file_name().is_some_and(|name| name == erase::FOLDER) {
        return Ok(chosen.into());
    }
    Ok(chosen.join(erase::FOLDER))
}

/// 选好就查，不等到关掉正在用的程序以后才报错
pub(crate) fn check_folder(chosen: &Path) -> Result<(), String> {
    let folder = own_folder(chosen)?;
    if !folder.to_string_lossy().is_ascii() {
        return Err("文件夹的路径里不能有中文，换一个".into());
    }
    if !codex::fits(&folder) {
        return Err("文件夹的路径太长，换一个短一点的".into());
    }
    Ok(())
}

const BUSY: &str = "账号的数据正在使用，关掉用着它的终端和程序后重试";

impl Core {
    fn browsers_dir(&self) -> PathBuf {
        self.browsers_root(&lock(&self.inner).saved)
    }

    pub(crate) fn browsers_root(&self, saved: &Saved) -> PathBuf {
        let own = || self.default_root();
        saved.browsers_dir.clone().unwrap_or_else(own)
    }

    fn default_root(&self) -> PathBuf {
        let own = || self.data_dir.join("browsers");
        let chosen = self.manager.settings().accounts_dir.clone();
        chosen.unwrap_or_else(own)
    }

    /// 自己选的位置不见了多半是硬盘没插。这时不能新建一份空的，也不能当成已经删掉
    pub(crate) fn ready_browsers_dir(&self) -> Result<PathBuf, String> {
        let dir = self.browsers_dir();
        let moved = lock(&self.inner).saved.browsers_dir.is_some();
        if moved && !dir.is_dir() {
            return Err("找不到浏览器数据的存放位置，插好硬盘，或在设置里换一个".into());
        }
        Ok(dir)
    }

    pub(crate) fn use_web_data(&self) -> RwLockReadGuard<'_, ()> {
        self.web_data.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// 关掉全部网页版和桌面应用，等正在打开的停下来，之后不会再有程序用这些数据
    fn claim_web_data(&self) -> Result<RwLockWriteGuard<'_, ()>, String> {
        let close = || {
            let state = self.manager.state();
            for web in state.web {
                self.manager.close_browser(&web.account);
            }
            for desktop in state.desktop {
                self.manager.close_desktop(&desktop.account);
            }
        };
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            close();
            match self.web_data.try_write() {
                Err(TryLockError::WouldBlock) if Instant::now() >= end => {
                    return Err("网页版和桌面应用还没关完，请稍后再试".into());
                }
                Err(TryLockError::WouldBlock) => thread::sleep(Duration::from_millis(50)),
                Ok(guard) => {
                    // 拿到之前可能刚好又打开了一个
                    close();
                    return Ok(guard);
                }
                Err(TryLockError::Poisoned(guard)) => return Ok(guard.into_inner()),
            }
        }
    }

    /// 换浏览器数据的存放位置，已有的数据一起搬过去。空着是换回默认位置。
    /// 失败时数据和设置都保持原样
    pub fn set_browsers_dir(&self, chosen: Option<&Path>) -> Result<(), String> {
        const UNUSABLE: &str = "这个位置不能用，换一个";
        let custom = chosen.map(own_folder).transpose()?;
        let new = custom.clone().unwrap_or_else(|| self.default_root());
        let _data = self.claim_web_data()?;
        let old = self.browsers_dir();
        if new == old {
            return Ok(());
        }
        if new.starts_with(&old) || old.starts_with(&new) {
            return Err(UNUSABLE.into());
        }
        let ids: Vec<_> = {
            let inner = lock(&self.inner);
            let accounts = inner.saved.profiles.iter().flat_map(|item| &item.accounts);
            accounts.map(|account| account.id.clone()).collect()
        };
        if ids.iter().any(|id| self.running_tools(id)) {
            return Err(BUSY.into());
        }
        self.stop_claude_services();
        self.drop_codex_services();
        // 自己选的位置别的 Windows 用户可能读得到，只留给当前用户
        let made = match custom {
            Some(_) => network::protect(&new).map_err(|_| ()),
            None => fs::create_dir_all(&new).map_err(|_| ()),
        };
        let clean = |dir: &Path| {
            // 只删得掉空文件夹
            let _ = fs::remove_dir(dir);
        };
        made.map_err(|()| {
            clean(&new);
            UNUSABLE.to_string()
        })?;
        let moved = files::relocate(&old, &new).map_err(|error| {
            clean(&new);
            match error.kind() {
                io::ErrorKind::StorageFull => "那里空间不够，数据还在原来的位置",
                io::ErrorKind::PermissionDenied | io::ErrorKind::ResourceBusy => BUSY,
                _ => "没能移动，数据还在原来的位置",
            }
        })?;
        let done = codex::repath(&old, &new)
            .map_err(|_| "没能移动，数据还在原来的位置".into())
            .and_then(|()| {
                self.update(|saved| {
                    saved.browsers_dir = custom;
                    Ok(())
                })
            });
        if let Err(error) = done {
            moved.undo();
            let _ = codex::repath(&new, &old);
            clean(&new);
            return Err(error);
        }
        moved.finish();
        clean(&old);
        let places = self.manager.settings().claude.coworks();
        for id in ids {
            cowork::follow(
                &places,
                &new.join(&id).join(format!("{}{id}", cowork::NAME)),
            );
        }
        Ok(())
    }

    /// 上次没删完的账号数据，和 IOSwitch 被强制结束时留下的后台服务
    pub(crate) fn sweep_accounts(&self) {
        self.stop_claude_services();
        self.stop_codex_services();
        files::sweep(&self.browsers_dir());
        self.sweep_cowork();
    }

    /// 已经删掉的 Claude 账号，它的 Cowork 虚拟机的文件
    pub(crate) fn sweep_cowork(&self) {
        cowork::sweep(&self.manager.settings().claude.coworks());
    }

    pub(crate) fn browser_entries(saved: &Saved) -> Vec<BrowserEntry> {
        Browser::ALL
            .map(|browser| {
                let versions = browser.versions();
                let program = saved.browser_program(browser).or_else(|| {
                    let first = versions.first();
                    first.map(|version| version.program.clone())
                });
                BrowserEntry {
                    id: browser,
                    name: browser.name(),
                    available: program.is_some(),
                    program: program.map_or(String::new(), |path| path.display().to_string()),
                    versions,
                }
            })
            .to_vec()
    }

    pub(crate) fn update<T>(
        &self,
        change: impl FnOnce(&mut Saved) -> Result<T, String>,
    ) -> Result<T, String> {
        lock(&self.inner).edit(&self.profiles_file, change)
    }

    /// 每一类分开显示，各自不重名就行。大小写不同也算重名。
    /// 档案里每一类的第一个账号自动成为默认 CLI 账号，加完就能用 `claude`、`codex`、`agy`
    pub fn add_account(
        &self,
        profile: &str,
        kind: Platform,
        name: &str,
        browser: Browser,
    ) -> Result<String, String> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 30 || name.chars().any(char::is_control) {
            return Err("账号名称需要 1 到 30 个字符".into());
        }
        let root = self.browsers_dir();
        let used = |saved: &Saved, id: &str| {
            let mut all = saved.profiles.iter().flat_map(|item| &item.accounts);
            all.any(|account| account.id == id) || root.join(id).exists()
        };
        let id = loop {
            let id = new_id()?;
            if !used(&lock(&self.inner).saved, &id) {
                break id;
            }
        };
        self.update(|saved| {
            let profile = saved.find_mut(profile)?;
            let accounts = &mut profile.accounts;
            if accounts.iter().any(|account| {
                account.kind == kind && account.name.to_lowercase() == name.to_lowercase()
            }) {
                return Err(format!(
                    "已经有叫“{name}”的 {} 账号了，换个名字",
                    kind.name()
                ));
            }
            let first = !accounts.iter().any(|item| item.kind == kind);
            accounts.push(Account {
                id: id.clone(),
                kind,
                name: name.into(),
                browser,
            });
            if first {
                *profile.cli_slot(kind) = Some(id.clone());
            }
            Ok(id.clone())
        })
    }

    /// 先关掉它的浏览器和桌面应用，再删掉账号和它的全部数据。数据还被占用时什么都不删。
    /// 删的是默认 CLI 账号时由 `heir` 接替，没给就不再有默认的
    pub fn remove_account(
        &self,
        profile: &str,
        id: &str,
        heir: Option<&str>,
    ) -> Result<(), String> {
        let (kind, heir) = {
            let inner = lock(&self.inner);
            let saved = inner.saved.find(profile)?;
            let kind = find(saved, id)?.kind;
            let default = saved.cli_id(kind) == Some(id);
            let heir = heir.filter(|heir| default && *heir != id);
            if let Some(heir) = heir {
                saved.of_kind(heir, kind)?;
            }
            (kind, heir)
        };
        let _data = self.use_web_data();
        let _codex = self.use_codex();
        let root = self.ready_browsers_dir()?;
        self.manager.close_browser(id);
        self.manager.close_desktop(id);
        if self.running_tools(id) {
            return Err(BUSY.into());
        }
        if kind == Platform::Claude {
            claude::stop_services(&[claude::home(&root, id)]);
        }
        codex::stop_service(&root, id);
        let gone = files::retire(&root, id).map_err(|_| BUSY.to_string())?;
        let result = self.update(|saved| {
            let profile = saved.find_mut(profile)?;
            profile.accounts.retain(|account| account.id != id);
            let cli = profile.cli_slot(kind);
            if cli.as_deref() == Some(id) {
                *cli = heir.map(Into::into);
            }
            Ok(())
        });
        if result.is_ok() {
            self.prune_account_stats();
        }
        if let Some(gone) = gone {
            match result {
                // 没删完的下次打开软件时接着删
                Ok(()) => {
                    let _ = files::delete(&gone);
                    self.sweep_cowork();
                }
                Err(_) => files::unretire(&gone),
            }
        }
        result
    }

    /// 准备删除一个档案下全部账号的数据，返回删除和放回要用的目录
    pub(crate) fn retire_accounts(&self, profile: &str) -> Result<Vec<PathBuf>, String> {
        let accounts = lock(&self.inner).saved.find(profile)?.accounts.clone();
        if accounts.is_empty() {
            return Ok(vec![]);
        }
        if accounts.iter().any(|own| self.running_tools(&own.id)) {
            return Err(BUSY.into());
        }
        let root = self.ready_browsers_dir()?;
        let mut gone = vec![];
        for account in accounts {
            if account.kind == Platform::Claude {
                claude::stop_services(&[claude::home(&root, &account.id)]);
            }
            codex::stop_service(&root, &account.id);
            match files::retire(&root, &account.id) {
                Ok(dir) => gone.extend(dir),
                Err(_) => {
                    gone.iter().for_each(|dir| files::unretire(dir));
                    return Err(BUSY.into());
                }
            }
        }
        Ok(gone)
    }

    /// 这个账号用过哪些浏览器。换到没用过的要重新登录
    pub fn used_browsers(&self, id: &str) -> Vec<Browser> {
        let dir = self.browsers_dir().join(id);
        Browser::ALL
            .into_iter()
            .filter(|browser| files::valid_id(id) && dir.join(browser.folder()).is_dir())
            .collect()
    }

    /// 换浏览器。原来的开着就先正常关闭，两边的数据都保留
    pub fn set_account_browser(
        &self,
        profile: &str,
        id: &str,
        browser: Browser,
    ) -> Result<(), String> {
        if find(lock(&self.inner).saved.find(profile)?, id)?.browser == browser {
            return Ok(());
        }
        self.manager.close_browser(id);
        self.update(|saved| {
            let accounts = &mut saved.find_mut(profile)?.accounts;
            let account = accounts
                .iter_mut()
                .find(|account| account.id == id)
                .ok_or("这个账号已经不存在")?;
            account.browser = browser;
            Ok(())
        })
    }

    /// 换 Edge 或 Chrome 用的程序。下次打开网页版时生效
    pub fn set_browser_program(&self, browser: Browser, program: &Path) -> Result<(), String> {
        let file = browser.file();
        let named = program
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case(file));
        // 关闭和监视都按文件名认进程，别的名字管不住
        if !named || !program.is_file() {
            return Err(format!("请选择 {} 的 {file}", browser.name()));
        }
        self.update(|saved| {
            *saved.browser_slot(browser) = Some(program.into());
            Ok(())
        })
    }

    /// 网页版和终端的语言跟不跟随出口地区。下次打开时生效
    pub fn set_follow_language(&self, on: bool) -> Result<(), String> {
        self.update(|saved| {
            saved.language_off = !on;
            Ok(())
        })?;
        self.manager.follow_language(on);
        Ok(())
    }

    /// 网页版拒不拒绝广告和跟踪的域名。马上生效，没换成或没存成都保持原样
    pub fn set_block_trackers(&self, on: bool) -> Result<(), String> {
        let before = !lock(&self.inner).saved.trackers_off;
        self.manager
            .set_block_trackers(on)
            .map_err(|_| "没能切换防广告跟踪，请重试")?;
        let saved = self.update(|saved| {
            saved.trackers_off = !on;
            Ok(())
        });
        if saved.is_err() {
            let _ = self.manager.set_block_trackers(before);
        }
        saved
    }

    /// 关掉时只删 IOSwitch 自己给 Chrome 写的策略，用户取消管理员确认就保持开启
    pub fn set_webrtc_guard(&self, on: bool) -> Result<(), String> {
        use ioswitch_terminal::webrtc::Problem;
        if !on {
            let policy = &self.manager.settings().browser.policy;
            policy.disable().map_err(|problem| match problem {
                Problem::Cancelled => "没有管理员确认，WebRTC 防护保持开启".to_string(),
                Problem::Failed(_) => "没能删掉 Chrome 的 WebRTC 设置，请重试".into(),
            })?;
        }
        self.update(|saved| {
            saved.webrtc_off = !on;
            Ok(())
        })
    }

    /// 打开当前档案里一个账号的网页版。已经打开时唤起原窗口。
    /// 返回真是第一次给 Chrome 写了 WebRTC 策略，要告诉用户
    pub fn open_web(&self, id: &str) -> Result<bool, String> {
        self.open_account(id, None)
    }

    /// 给了 `link` 就打开这个网页，不打开新标签页。已经开着时在原窗口里新开标签页。
    /// `link` 是空的文字时只是打开浏览器
    pub(crate) fn open_account(&self, id: &str, link: Option<&str>) -> Result<bool, String> {
        let (account, program, follow_language, webrtc) = {
            let inner = lock(&self.inner);
            let current = inner.saved.current.as_deref().unwrap_or_default();
            let profile = inner.saved.find(current)?;
            let account = find(profile, id)?.clone();
            let program = inner.saved.browser_program(account.browser);
            (
                account,
                program,
                !inner.saved.language_off,
                !inner.saved.webrtc_off,
            )
        };
        let browser = account.browser;
        let name = browser.name();
        let program = program
            .or_else(|| browser.find())
            .ok_or_else(|| format!("没有找到 {name}，请先安装"))?;
        if browser.directory_forced() {
            return Err(format!("{name} 的管理策略指定了数据目录，不能分开保存账号"));
        }
        if !files::valid_id(&account.id) {
            return Err("账号记录不对，请删除后重新添加".into());
        }
        // 打开过程中不能换存放位置
        let _data = self.use_web_data();
        let root = self.ready_browsers_dir()?;
        self.manager
            .open_browser(&BrowserLaunch {
                label: format!("{} · {}", account.kind.name(), account.name),
                link: link.filter(|link| !link.is_empty()).map(Into::into),
                dir: root.join(&account.id),
                account: account.id,
                platform: account.kind,
                browser,
                program,
                follow_language,
                webrtc,
            })
            .map_err(|error| error.to_string())
    }

    /// 停掉旧线路之前调用。`change` 为真是用户换节点或换代理，记下开着的网页版和桌面应用；
    /// 重试沿用上次没来得及打开的名单；换到别的档案就清空
    pub(crate) fn note_open_web(&self, profile: &str, change: bool, same: bool) {
        let state = self.manager.state();
        let mut inner = lock(&self.inner);
        inner.web_failures.clear();
        inner.links.pending = None;
        if !same || inner.reopen.profile != profile {
            inner.reopen = Reopen {
                profile: profile.into(),
                ..Reopen::default()
            };
        }
        if change && same {
            for web in state.web.into_iter().filter(|web| web.open) {
                if !inner.reopen.accounts.contains(&web.account) {
                    inner.reopen.accounts.push(web.account);
                }
            }
            for desktop in state.desktop.into_iter().filter(|desktop| desktop.open) {
                if !inner.reopen.desktop.contains(&desktop.account) {
                    inner.reopen.desktop.push(desktop.account);
                }
            }
        }
    }

    pub(crate) fn forget_open_web(&self) {
        let mut inner = lock(&self.inner);
        inner.reopen = Reopen::default();
        inner.links.pending = None;
    }

    /// 新线路启动成功后，每个账号各走一遍核对。没通过的只提示这一个
    pub(crate) fn reopen_web(self: &Arc<Self>) {
        let (accounts, desktop) = {
            let reopen = &mut lock(&self.inner).reopen;
            let taken = std::mem::take(&mut reopen.accounts);
            (taken, std::mem::take(&mut reopen.desktop))
        };
        for account in accounts {
            let core = self.clone();
            thread::spawn(Operation::carry(move || {
                if let Err(message) = core.open_web(&account) {
                    core.report_failure(Failed::Web, account, message);
                }
            }));
        }
        for account in desktop {
            let core = self.clone();
            thread::spawn(Operation::carry(move || {
                if let Err(message) = core.open_desktop(&account) {
                    core.report_failure(Failed::Desktop, account, message);
                }
            }));
        }
    }

    /// 不是用户点按钮打开的，出了问题由界面提示一次
    pub(crate) fn report_failure(&self, what: Failed, account: String, message: String) {
        let shown = journal::runtime(
            Level::Warn,
            "app",
            "problem_shown",
            "The user was told about a problem that did not follow a click",
        )
        .detail("what", what.code())
        .detail("account", Id::parse(&account));
        let log = &self.manager.settings().log;
        // 这几种本身就是原因，报错里说的是怎么办
        log.record(match what {
            Failed::Web | Failed::Desktop | Failed::Link => Reason::of(&message).describe(shown),
            Failed::Home | Failed::Unguarded | Failed::Same => shown.code(what.code()),
        });
        let mut inner = lock(&self.inner);
        inner.web_seq += 1;
        let seq = inner.web_seq;
        inner.web_failures.push(WebFailure {
            seq,
            what,
            account,
            message,
        });
    }
}

#[tauri::command]
pub async fn add_account(
    core: State<'_, Arc<Core>>,
    profile: String,
    kind: Platform,
    name: String,
    browser: Browser,
) -> Result<String, String> {
    blocking(core, move |core| {
        core.add_account(&profile, kind, &name, browser)
    })
    .await
}

#[tauri::command]
pub async fn remove_account(
    core: State<'_, Arc<Core>>,
    profile: String,
    id: String,
    heir: Option<String>,
) -> Result<(), String> {
    blocking(core, move |core| {
        core.remove_account(&profile, &id, heir.as_deref())
    })
    .await
}

#[tauri::command]
pub async fn set_account_browser(
    core: State<'_, Arc<Core>>,
    profile: String,
    id: String,
    browser: Browser,
) -> Result<(), String> {
    blocking(core, move |core| {
        core.set_account_browser(&profile, &id, browser)
    })
    .await
}

#[tauri::command]
pub async fn open_web(core: State<'_, Arc<Core>>, id: String) -> Result<bool, String> {
    blocking(core, move |core| core.open_web(&id)).await
}

#[tauri::command]
pub fn set_follow_language(core: State<'_, Arc<Core>>, on: bool) -> Result<(), String> {
    noted(&core, "set_follow_language", || {
        core.set_follow_language(on)
    })
}

#[tauri::command]
pub async fn set_block_trackers(core: State<'_, Arc<Core>>, on: bool) -> Result<(), String> {
    blocking(core, move |core| core.set_block_trackers(on)).await
}

#[tauri::command]
pub fn set_browser_program(
    core: State<'_, Arc<Core>>,
    browser: Browser,
    program: PathBuf,
) -> Result<(), String> {
    noted(&core, "set_browser_program", || {
        core.set_browser_program(browser, &program)
    })
}

#[tauri::command]
pub async fn set_browsers_dir(
    core: State<'_, Arc<Core>>,
    dir: Option<PathBuf>,
) -> Result<(), String> {
    blocking(core, move |core| core.set_browsers_dir(dir.as_deref())).await
}

/// 关闭时可能要等管理员确认，不能占着界面线程
#[tauri::command]
pub async fn set_webrtc_guard(core: State<'_, Arc<Core>>, on: bool) -> Result<(), String> {
    blocking(core, move |core| core.set_webrtc_guard(on)).await
}

#[tauri::command]
pub fn used_browsers(core: State<'_, Arc<Core>>, id: String) -> Vec<Browser> {
    core.used_browsers(&id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_codex_cannot_use_are_refused() {
        let check = |text: &str| check_folder(Path::new(text));
        // 整条路径刚好放得下的，和多一个字的
        let longest = format!(r"D:\{}", "x".repeat(35));
        for good in [
            r"D:\",
            r"E:\My Data",
            &longest,
            &format!(r"{longest}\.ioswitch"),
        ] {
            assert_eq!(check(good), Ok(()), "{good}");
        }
        assert!(check(&format!("{longest}x")).unwrap_err().contains("太长"));
        for bad in [r"D:\我的数据", r"D:\我的数据\.ioswitch"] {
            assert!(check(bad).unwrap_err().contains("中文"), "{bad}");
        }
        assert!(check(r"\\server\share").unwrap_err().contains("本机"));
    }
}
