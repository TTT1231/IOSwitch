//! 档案、账号、代理和设置改了什么，写进日志。只写编号、开关和从几个里选的，
//! 名字、路径、地址和密钥只说改过。

use ioswitch_log::{Event, Id, Level, Value};

use crate::{
    accounts::{Account, Platform},
    app::{Saved, SavedProfile, ShellChoice},
    network::journal::{self, node_id},
};

fn changed(object: &'static str, change: &'static str) -> Event {
    journal::runtime(
        Level::Info,
        "settings",
        "config_changed",
        "Something the user can configure was changed",
    )
    .detail("object", object)
    .detail("change", change)
}

/// 改了其中一项
fn field(
    object: &'static str,
    field: &'static str,
    before: impl Into<Value>,
    after: impl Into<Value>,
) -> Event {
    changed(object, "changed")
        .detail("field", field)
        .detail("before", before)
        .detail("after", after)
}

/// 改了，但改成什么不能写
fn hidden(object: &'static str, name: &'static str) -> Event {
    changed(object, "changed").detail("field", name)
}

fn id(text: Option<&String>) -> Value {
    text.and_then(|text| Id::parse(text)).into()
}

pub(super) fn between(old: &Saved, new: &Saved) -> Vec<Event> {
    let mut all = vec![];
    if old.current != new.current {
        let (before, after) = (id(old.current.as_ref()), id(new.current.as_ref()));
        all.push(field("settings", "current_profile", before, after));
    }
    settings(old, new, &mut all);
    proxies(old, new, &mut all);
    for profile in &old.profiles {
        if !new.profiles.iter().any(|it| it.id == profile.id) {
            all.push(journal::of(changed("profile", "removed"), &profile.id));
        }
    }
    for after in &new.profiles {
        match old.profiles.iter().find(|it| it.id == after.id) {
            Some(before) => profiles(before, after, &mut all),
            None => {
                let added = changed("profile", "added").detail("after", line(after));
                all.push(journal::of(added, &after.id));
            }
        }
    }
    all
}

fn settings(old: &Saved, new: &Saved, all: &mut Vec<Event>) {
    let switches = |saved: &Saved| {
        [
            ("follow_timezone", !saved.timezone_off),
            ("follow_system_language", saved.system_language),
            ("follow_language", !saved.language_off),
            ("confirm_quit", !saved.quiet_quit),
        ]
    };
    for (before, after) in switches(old).into_iter().zip(switches(new)) {
        if before != after {
            all.push(field("settings", after.0, before.1, after.1));
        }
    }
    let chosen = |on: bool| if on { "custom" } else { "default" };
    let places = |saved: &Saved| {
        [
            ("accounts_dir", saved.browsers_dir.clone()),
            ("edge_program", saved.edge.clone()),
            ("chrome_program", saved.chrome.clone()),
        ]
    };
    for (before, after) in places(old).into_iter().zip(places(new)) {
        if before != after {
            let (from, to) = (before.1.is_some(), after.1.is_some());
            all.push(field("settings", after.0, chosen(from), chosen(to)));
        }
    }
    if old.ipapi_key != new.ipapi_key {
        let filled = |saved: &Saved| saved.ipapi_key.is_some();
        all.push(field(
            "settings",
            "ipapi_key_filled",
            filled(old),
            filled(new),
        ));
    }
    let shells = |saved: &Saved| {
        [
            ("powershell", saved.powershell.clone()),
            ("cmd", saved.cmd.clone()),
            ("git_bash", saved.git_bash.clone()),
        ]
    };
    for (before, after) in shells(old).into_iter().zip(shells(new)) {
        if before != after {
            let window = |choice: &ShellChoice| choice.window.map_or("auto", |it| it.name());
            let same = before.1.program == after.1.program;
            let event = field("settings", after.0, window(&before.1), window(&after.1));
            all.push(event.detail("program_changed", !same));
        }
    }
}

fn proxies(old: &Saved, new: &Saved, all: &mut Vec<Event>) {
    let about = |event: Event, proxy: &str| event.detail("proxy", Id::parse(proxy));
    for proxy in &old.proxies {
        if !new.proxies.iter().any(|it| it.id == proxy.id) {
            all.push(about(changed("proxy", "removed"), &proxy.id));
        }
    }
    for after in &new.proxies {
        let Some(before) = old.proxies.iter().find(|it| it.id == after.id) else {
            all.push(about(changed("proxy", "added"), &after.id));
            continue;
        };
        let mut push = |event| all.push(about(event, &after.id));
        if before.name != after.name {
            push(hidden("proxy", "name"));
        }
        // 地址和文件的位置都不写
        if serde_json::to_string(&before.source).ok() != serde_json::to_string(&after.source).ok() {
            push(hidden("proxy", "source"));
        }
        if before.auto_update != after.auto_update {
            let (from, to) = (before.auto_update, after.auto_update);
            push(field("proxy", "auto_update", from, to));
        }
        if before.interval_minutes != after.interval_minutes {
            let (from, to) = (before.interval_minutes, after.interval_minutes);
            push(field("proxy", "interval_minutes", from, to));
        }
    }
}

/// 档案用的代理和节点
fn line(profile: &SavedProfile) -> Value {
    Value::object([
        ("proxy", Id::parse(&profile.proxy).into()),
        ("node", node_id(&profile.proxy, &profile.node).into()),
    ])
}

fn profiles(old: &SavedProfile, new: &SavedProfile, all: &mut Vec<Event>) {
    let mut push = |event| all.push(journal::of(event, &new.id));
    if old.name != new.name {
        push(hidden("profile", "name"));
    }
    if (&old.proxy, &old.node) != (&new.proxy, &new.node) {
        push(field("profile", "line", line(old), line(new)));
    }
    let defaults = |profile: &SavedProfile| {
        [
            (Platform::Claude, profile.claude_cli.clone()),
            (Platform::Gpt, profile.cli.clone()),
            (Platform::Gemini, profile.gemini_cli.clone()),
        ]
    };
    for (before, after) in defaults(old).into_iter().zip(defaults(new)) {
        if before != after {
            let (from, to) = (id(before.1.as_ref()), id(after.1.as_ref()));
            let event = field("profile", "default_cli_account", from, to);
            push(event.detail("platform", after.0.name()));
        }
    }
    let about = |event: Event, account: &Account| {
        event
            .detail("account", Id::parse(&account.id))
            .detail("platform", account.kind.name())
    };
    for account in &old.accounts {
        if !new.accounts.iter().any(|it| it.id == account.id) {
            push(about(changed("account", "removed"), account));
        }
    }
    for after in &new.accounts {
        let Some(before) = old.accounts.iter().find(|it| it.id == after.id) else {
            push(about(changed("account", "added"), after));
            continue;
        };
        if before.name != after.name {
            push(about(hidden("account", "name"), after));
        }
        if before.browser != after.browser {
            let (from, to) = (before.browser.name(), after.browser.name());
            push(about(field("account", "browser", from, to), after));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser::Browser;

    fn profile() -> SavedProfile {
        SavedProfile {
            id: "1767-1".into(),
            name: "私密档案".into(),
            proxy: "1767-2".into(),
            node: "私密节点".into(),
            activated: false,
            accounts: vec![Account {
                id: "1a2b3c4d".into(),
                kind: Platform::Claude,
                name: "someone@example.test".into(),
                browser: Browser::Edge,
            }],
            cli: None,
            gemini_cli: None,
            claude_cli: Some("1a2b3c4d".into()),
        }
    }

    /// 从什么改成什么说得清，起的名字、密钥和路径一个都不写
    #[test]
    fn changes_say_before_and_after_without_private_text() {
        let old = Saved {
            profiles: vec![profile()],
            ..Saved::default()
        };
        assert!(between(&old, &old.clone()).is_empty());
        let mut new = old.clone();
        new.current = Some("1767-1".into());
        new.timezone_off = true;
        new.system_language = true;
        new.ipapi_key = Some("private-key".into());
        new.browsers_dir = Some(r"D:\private".into());
        let first = &mut new.profiles[0];
        first.name = "私密新名字".into();
        first.node = "私密新节点".into();
        first.claude_cli = None;
        first.accounts[0].browser = Browser::Chrome;
        first.accounts[0].name = "other@example.test".into();
        let all: Vec<_> = between(&old, &new)
            .iter()
            .map(|event| format!("{event:?}"))
            .collect();
        for expected in [
            "current_profile",
            "follow_timezone",
            "follow_system_language",
            "ipapi_key_filled",
            "accounts_dir",
            "\"line\"",
            "default_cli_account",
            "\"browser\"",
        ] {
            let found = all.iter().filter(|shown| shown.contains(expected)).count();
            assert_eq!(found, 1, "{expected}：{all:#?}");
        }
        let text = all.concat();
        for secret in ["私密", "private", "example.test"] {
            assert!(!text.contains(secret), "{secret}");
        }
        let (before, after) = ("私密节点", "私密新节点");
        for node in [before, after] {
            assert!(text.contains(node_id("1767-2", node).as_str()));
        }

        let gone = Saved::default();
        let removed = format!("{:?}", between(&old, &gone));
        assert!(removed.contains("removed") && removed.contains("1767-1"));
    }
}
