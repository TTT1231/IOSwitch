//! 两个账号可能登录了同一个真实账号。它们的桌面应用不能同时开，不然同一个账号在两边一起用。
//!
//! 比的是额度里查到的邮箱，Claude 比桌面应用自己记的账号编号，不读登录凭据。没登录、查不到的不拦，
//! 登录以后再看。

use std::{sync::Arc, thread, time::Duration};

use crate::{
    accounts::{Account, Failed, Platform},
    app::{Core, lock},
    claude,
    gemini::{self, Login},
};

const LOOK: Duration = Duration::from_secs(2);

impl Core {
    /// 正在打开和已经打开的桌面应用，按打开的顺序
    fn desktops(&self, kind: Platform, ready: bool) -> Vec<Account> {
        let state = self.manager.state().desktop;
        let inner = lock(&self.inner);
        let find = |id: &str| {
            let mut all = inner.saved.profiles.iter().flat_map(|item| &item.accounts);
            all.find(|account| account.id == id).cloned()
        };
        let shown = state.iter().filter(|item| item.open || !ready);
        shown
            .filter_map(|item| find(&item.account))
            .filter(|account| account.kind == kind)
            .collect()
    }

    /// 桌面应用里登录的是谁。GPT 和 Gemini 还不知道邮箱的会联网查一次
    fn signed_in_as(&self, account: &Account) -> Option<String> {
        let own = self
            .browsers_root(&lock(&self.inner).saved)
            .join(&account.id);
        // 终端里的 `claude` 登录的可能是另一个，不看它的
        if account.kind == Platform::Claude {
            return claude::app_login(&own).map(|app| app.id);
        }
        // 终端里的 `agy` 登录的可能是另一个
        if account.kind == Platform::Gemini && gemini::login(&own) != Some(Login::Antigravity) {
            return None;
        }
        let open = self.manager.has_desktop(&account.id);
        let known = || {
            let quotas = lock(&self.quotas);
            // 关掉前里面可能换了账号
            if quotas.used.contains(&account.id) && !open {
                return None;
            }
            let quota = quotas.shown.get(&account.id)?;
            let email = quota.email.as_ref().filter(|_| quota.signed_in)?;
            Some(email.to_lowercase())
        };
        known().or_else(|| {
            let _ = self.check_quota(&account.id, false);
            known()
        })
    }

    /// 打开之前看。已经开着的只是回到原来的窗口，不用看
    pub(crate) fn check_same(&self, account: &Account) -> Result<(), String> {
        let others = self.desktops(account.kind, false);
        if others.is_empty() || others.iter().any(|other| other.id == account.id) {
            return Ok(());
        }
        self.look_quotas();
        let Some(who) = self.signed_in_as(account) else {
            return Ok(());
        };
        let same = |other: &&Account| self.signed_in_as(other).as_ref() == Some(&who);
        match others.iter().find(same) {
            Some(other) => Err(format!("{}，先停止它再打开", with(other))),
            None => Ok(()),
        }
    }

    /// 开着的时候才登录成同一个的，关掉后登录的那个。`seen` 按知道的先后记着每个账号是谁
    fn part_same(&self, kind: Platform, seen: &mut Vec<(Account, String)>) {
        let open = self.desktops(kind, true);
        let now: Vec<_> = match open.len() {
            0 | 1 => vec![],
            _ => open
                .into_iter()
                .filter_map(|account| Some((self.signed_in_as(&account)?, account)))
                .collect(),
        };
        let is = |a: &(Account, String), b: &(String, Account)| a.0.id == b.1.id && a.1 == b.0;
        seen.retain(|old| now.iter().any(|new| is(old, new)));
        for new in now {
            if seen.iter().any(|old| is(old, &new)) {
                continue;
            }
            let (who, account) = new;
            if let Some((other, _)) = seen.iter().find(|(_, known)| *known == who) {
                self.close_desktop(&account.id);
                self.report_failure(Failed::Same, account.id, with(other));
                self.show();
            } else {
                seen.push((account, who));
            }
        }
    }

    pub fn watch_same(self: &Arc<Self>) {
        let core = Arc::downgrade(self);
        thread::spawn(move || {
            let mut all =
                [Platform::Gpt, Platform::Claude, Platform::Gemini].map(|kind| (kind, vec![]));
            while let Some(core) = core.upgrade() {
                for (kind, seen) in &mut all {
                    core.part_same(*kind, seen);
                }
                drop(core);
                thread::sleep(LOOK);
            }
        });
    }
}

/// 界面隐藏名字时按这句话认，改了要同步改 `accounts.ts`
fn with(other: &Account) -> String {
    format!("和「{}」登录的是同一个账号", other.name)
}
