//! 日志里的编号是谁。只从电脑上现在的设置里取名字，同一个文件里的地址和密钥不碰。

use std::{collections::BTreeMap, fs, path::Path};

use ioswitch_log::Id;
use serde::Deserialize;
use serde_json::{Value as Json, json};

#[derive(Default, Deserialize)]
#[serde(default)]
struct Saved {
    profiles: Vec<Profile>,
    proxies: Vec<Proxy>,
    /// 用过的节点，键是 `<代理编号>/<节点名>`
    exits: BTreeMap<String, serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
struct Profile {
    id: String,
    name: String,
    #[serde(default)]
    proxy: String,
    #[serde(default)]
    node: String,
    #[serde(default)]
    accounts: Vec<Account>,
}

#[derive(Deserialize)]
struct Account {
    id: String,
    kind: String,
    name: String,
}

#[derive(Deserialize)]
struct Proxy {
    id: String,
    name: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Profile,
    Account,
    Node,
    Proxy,
}

impl Kind {
    fn title(self) -> &'static str {
        match self {
            Self::Profile => "档案",
            Self::Account => "账号",
            Self::Node => "节点",
            Self::Proxy => "代理",
        }
    }
}

struct Named {
    kind: Kind,
    /// 用来找的名字
    name: String,
    /// 显示出来的。是空的就只显示编号
    shown: String,
}

/// 编号对应的名字。删掉了的没有
#[derive(Default)]
pub struct Names(BTreeMap<String, Named>);

impl Names {
    /// 读不了就都只显示编号
    pub fn load(file: &Path) -> Self {
        let text = fs::read(file).unwrap_or_default();
        Self::of(serde_json::from_slice(&text).unwrap_or_default())
    }

    fn of(saved: Saved) -> Self {
        let mut all = BTreeMap::new();
        let mut add = |id: &str, kind, name: &str, shown: String| {
            let name = name.to_owned();
            all.insert(id.to_owned(), Named { kind, name, shown });
        };
        let mut node = |proxy: &str, name: &str| {
            let id = Id::of(&[proxy, name]);
            add(id.as_str(), Kind::Node, name, name.into());
        };
        for (proxy, name) in saved.exits.keys().filter_map(|key| key.split_once('/')) {
            node(proxy, name);
        }
        for profile in &saved.profiles {
            node(&profile.proxy, &profile.node);
        }
        for proxy in &saved.proxies {
            add(&proxy.id, Kind::Proxy, &proxy.name, proxy.name.clone());
        }
        for profile in &saved.profiles {
            add(
                &profile.id,
                Kind::Profile,
                &profile.name,
                profile.name.clone(),
            );
            for account in &profile.accounts {
                // 有人用邮箱当名字，输出会交给 Agent，不带出去
                let shown = match account.name.contains('@') {
                    true => account.kind.clone(),
                    false => format!("{}·{}", account.kind, account.name),
                };
                add(&account.id, Kind::Account, &account.name, shown);
            }
        }
        Self(all)
    }

    /// 例如 `US01(9af3…)`
    pub fn show(&self, id: &str) -> String {
        match self.0.get(id) {
            Some(named) => format!("{}({id})", named.shown),
            None => id.into(),
        }
    }

    /// 名字或编号说的是哪些。同名的都算
    pub fn find(&self, kind: Kind, text: &str) -> Result<Vec<String>, String> {
        let same = |(id, named): (&String, &Named)| {
            let own = named.kind == kind && named.name.to_lowercase() == text.to_lowercase();
            (own || id == text).then(|| id.clone())
        };
        let found: Vec<_> = self.0.iter().filter_map(same).collect();
        if !found.is_empty() {
            return Ok(found);
        }
        // 已经删掉的只剩编号
        let number = text.contains(|c: char| c.is_ascii_digit()) && Id::parse(text).is_some();
        if number {
            return Ok(vec![text.into()]);
        }
        let known = self.0.values().filter(|named| named.kind == kind);
        let known: Vec<_> = known.map(|named| named.shown.as_str()).collect();
        Err(match known.is_empty() {
            true => format!("没有叫「{text}」的{}", kind.title()),
            false => format!(
                "没有叫「{text}」的{}，现在有：{}",
                kind.title(),
                known.join("、")
            ),
        })
    }

    pub fn json(&self) -> Json {
        let names = self.0.iter();
        names
            .map(|(id, named)| (id.clone(), json!(named.shown)))
            .collect::<serde_json::Map<_, _>>()
            .into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_become_names_but_never_emails() {
        let names = Names::of(
            serde_json::from_value(json!({
                "profiles": [{
                    "id": "17-1", "name": "美国", "proxy": "17-2", "node": "US01",
                    "accounts": [
                        {"id": "1a2b3c4d", "kind": "Claude", "name": "主账号", "browser": "edge"},
                        {"id": "5e6f7a8b", "kind": "GPT", "name": "me@example.test"},
                    ],
                }],
                "proxies": [{"id": "17-2", "name": "机场", "source": {"url": "https://secret.test"}}],
                "exits": {"17-2/JP02": {"ip": "203.0.113.7", "print": "x"}},
                "ipapi_key": "secret",
            }))
            .unwrap(),
        );
        assert_eq!(names.show("17-1"), "美国(17-1)");
        assert_eq!(names.show("1a2b3c4d"), "Claude·主账号(1a2b3c4d)");
        assert_eq!(names.show("5e6f7a8b"), "GPT(5e6f7a8b)");
        // 换掉以前的节点也认得
        for node in ["US01", "JP02"] {
            let id = Id::of(&["17-2", node]);
            assert_eq!(names.show(id.as_str()), format!("{node}({})", id.as_str()));
            assert_eq!(names.find(Kind::Node, node), Ok(vec![id.as_str().into()]));
        }
        assert_eq!(names.show("gone-1"), "gone-1");
        let text = names.json().to_string();
        assert!(!text.contains('@') && !text.contains("secret"), "{text}");

        let find = |text| names.find(Kind::Account, text);
        assert_eq!(find("主账号"), Ok(vec!["1a2b3c4d".into()]));
        assert_eq!(find("ME@example.test"), Ok(vec!["5e6f7a8b".into()]));
        // 已经删掉的账号还能用编号找
        assert_eq!(find("9c9c9c9c"), Ok(vec!["9c9c9c9c".into()]));
        let message = find("别的").unwrap_err();
        assert!(message.contains("Claude·主账号") && !message.contains("example"));
    }

    /// 没有这个文件，或者是认不出的内容，照样能查
    #[test]
    fn nothing_readable_leaves_only_numbers() {
        let names = Names::load(Path::new("没有这个文件"));
        assert_eq!(names.show("17-1"), "17-1");
    }
}
