//! 读取 Clash Verge 的配置，提取选中的节点和它依赖的中转节点。
//! 不使用其中的规则、DNS 和端口设置。

use std::{
    fs,
    path::{Path, PathBuf},
};

use regex::Regex;
use serde::Serialize;
use serde_yaml_ng::Value;

use super::Error;

const MAX_DEPTH: usize = 5;

pub struct ClashConfig {
    root: Value,
    dir: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Node {
    pub name: String,
    pub kind: String,
    /// 中转组或中转节点的名称
    pub relay: Option<String>,
}

/// Clash Verge 的数据目录，订阅缓存保存在这里
pub fn data_dir() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("APPDATA")?)
        .join("io.github.clash-verge-rev.clash-verge-rev");
    dir.is_dir().then_some(dir)
}

impl ClashConfig {
    /// `dir` 是订阅缓存相对路径的起点
    pub fn load(file: &Path, dir: PathBuf) -> Result<Self, Error> {
        Ok(Self {
            root: read(file)?,
            dir,
        })
    }

    /// 配置中显式列出的节点
    pub fn nodes(&self) -> Vec<Node> {
        list(&self.root, "proxies")
            .iter()
            .filter_map(|node| {
                Some(Node {
                    name: text(node, "name")?.into(),
                    kind: text(node, "type")?.into(),
                    relay: text(node, "dialer-proxy").map(Into::into),
                })
            })
            .collect()
    }

    /// 可选的候选节点：显式节点在前，其次是订阅缓存里的节点
    pub fn candidates(&self) -> Result<Vec<Node>, Error> {
        let mut result = self.nodes();
        let mut seen: std::collections::HashSet<String> =
            result.iter().map(|node| node.name.clone()).collect();
        for cache in self.provider_caches()? {
            for node in list(&cache, "proxies").iter() {
                let Some(name) = text(node, "name") else {
                    continue;
                };
                if !seen.insert(name.to_string()) {
                    continue;
                }
                let Some(kind) = text(node, "type") else {
                    continue;
                };
                result.push(Node {
                    name: name.into(),
                    kind: kind.into(),
                    relay: text(node, "dialer-proxy").map(Into::into),
                });
            }
        }
        Ok(result)
    }

    /// 本机已有代理的端口，档案内禁止回连
    pub fn ports(&self) -> Vec<u16> {
        let controller = text(&self.root, "external-controller")
            .and_then(|x| x.rsplit_once(':')?.1.parse().ok());
        ["mixed-port", "port", "socks-port"]
            .iter()
            .filter_map(|key| self.root.get(key)?.as_u64()?.try_into().ok())
            .chain(controller)
            .filter(|port| *port != 0)
            .collect()
    }

    /// 返回节点和它的中转，顺序为出口在前
    pub fn chain(&self, name: &str) -> Result<Vec<Value>, Error> {
        let mut chain = vec![];
        let mut next = Some(name.to_string());
        while let Some(name) = next {
            if chain.len() == MAX_DEPTH {
                return Err(Error::Config("中转层数过多，或节点互相引用".into()));
            }
            let node = self.resolve(&name, 0)?;
            next = text(&node, "dialer-proxy").map(Into::into);
            chain.push(node);
        }
        Ok(chain)
    }

    fn resolve(&self, name: &str, depth: usize) -> Result<Value, Error> {
        if depth == MAX_DEPTH {
            return Err(Error::Config("策略组层数过多，或互相引用".into()));
        }
        let named = |node: &&Value| text(node, "name") == Some(name);
        if let Some(node) = list(&self.root, "proxies").iter().find(named) {
            return Ok(node.clone());
        }
        let Some(group) = list(&self.root, "proxy-groups").iter().find(named) else {
            return self
                .provider_node(name)?
                .ok_or_else(|| Error::Config(format!("找不到节点“{name}”")));
        };
        // 档案绑定固定线路，不跟随策略组切换，所以只接受唯一的成员
        let mut members = self.members(group, depth)?;
        match members.len() {
            1 => Ok(members.remove(0)),
            0 => Err(Error::Config(format!(
                "“{name}”里没有可用节点，请先在 Clash Verge 中更新订阅"
            ))),
            count => Err(Error::Config(format!(
                "“{name}”里有 {count} 个节点，无法确定用哪一个"
            ))),
        }
    }

    fn members(&self, group: &Value, depth: usize) -> Result<Vec<Value>, Error> {
        let mut members = vec![];
        for name in list(group, "proxies").iter().filter_map(Value::as_str) {
            members.push(self.resolve(name, depth + 1)?);
        }
        let filters = match text(group, "filter") {
            Some(filter) => filter
                .split('`')
                .map(Regex::new)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| Error::Config("不支持中转组的筛选条件".into()))?,
            None => vec![],
        };
        for provider in list(group, "use").iter().filter_map(Value::as_str) {
            let path = self
                .root
                .get("proxy-providers")
                .and_then(|all| all.get(provider))
                .and_then(|x| text(x, "path"));
            let path =
                path.ok_or_else(|| Error::Config(format!("找不到订阅“{provider}”的缓存")))?;
            let cache = read(&self.dir.join(path))?;
            members.extend(
                list(&cache, "proxies")
                    .iter()
                    .filter(|node| {
                        let name = text(node, "name").unwrap_or_default();
                        filters.is_empty() || filters.iter().any(|filter| filter.is_match(name))
                    })
                    .cloned(),
            );
        }
        Ok(members)
    }

    fn provider_node(&self, name: &str) -> Result<Option<Value>, Error> {
        for cache in self.provider_caches()? {
            if let Some(node) = list(&cache, "proxies")
                .iter()
                .find(|node| text(node, "name") == Some(name))
            {
                return Ok(Some(node.clone()));
            }
        }
        Ok(None)
    }

    fn provider_caches(&self) -> Result<Vec<Value>, Error> {
        let mut caches = vec![];
        let Some(providers) = self.root.get("proxy-providers").and_then(Value::as_mapping) else {
            return Ok(caches);
        };
        for provider in providers.values() {
            let Some(path) = text(provider, "path") else {
                continue;
            };
            caches.push(read(&self.dir.join(path))?);
        }
        Ok(caches)
    }
}

fn read(file: &Path) -> Result<Value, Error> {
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    let text =
        fs::read_to_string(file).map_err(|e| Error::Config(format!("无法读取 {name}：{e}")))?;
    // 解析错误可能引用原文，这里只报告位置，避免带出凭据
    serde_yaml_ng::from_str(&text).map_err(|e| {
        let line = e
            .location()
            .map(|at| format!("第 {} 行", at.line()))
            .unwrap_or_default();
        Error::Config(format!("{name} 不是有效的 YAML {line}"))
    })
}

fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_sequence)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = r#"
mixed-port: 7890
external-controller: 127.0.0.1:9090
proxies:
  - { name: 出口, type: socks5, server: 192.0.2.1, port: 1, dialer-proxy: 中转 }
  - { name: 多选, type: http, server: 192.0.2.1, port: 1, dialer-proxy: 全部 }
  - { name: 循环, type: http, server: 192.0.2.1, port: 1, dialer-proxy: 循环 }
proxy-providers:
  sub: { type: http, url: "https://example.invalid", path: ./providers/sub.yaml }
proxy-groups:
  - { name: 中转, type: select, use: [sub], filter: "^🇹🇼 台湾 04$" }
  - { name: 全部, type: select, use: [sub] }
"#;
    const CACHE: &str = "
proxies:
  - { name: 🇹🇼 台湾 04, type: anytls, server: a.test, port: 2 }
  - { name: 🇹🇼 台湾 041, type: anytls, server: b.test, port: 2 }
";

    fn load(name: &str) -> (PathBuf, ClashConfig) {
        let dir =
            std::env::temp_dir().join(format!("ioswitch-clash-{}-{name}", std::process::id()));
        fs::create_dir_all(dir.join("providers")).unwrap();
        fs::write(dir.join("setting.yaml"), CONFIG).unwrap();
        fs::write(dir.join("providers/sub.yaml"), CACHE).unwrap();
        let config = ClashConfig::load(&dir.join("setting.yaml"), dir.clone()).unwrap();
        (dir, config)
    }

    #[test]
    fn resolves_relay_from_provider_cache() {
        let (dir, config) = load("relay");
        let chain = config.chain("出口").unwrap();
        assert_eq!(
            chain
                .iter()
                .map(|x| text(x, "server").unwrap())
                .collect::<Vec<_>>(),
            ["192.0.2.1", "a.test"]
        );
        assert_eq!(config.nodes()[0].relay.as_deref(), Some("中转"));
        assert_eq!(config.ports(), [7890, 9090]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rejects_ambiguous_or_broken_relay() {
        let (dir, config) = load("broken");
        for (name, reason) in [
            ("多选", "2 个节点"),
            ("循环", "互相引用"),
            ("不存在", "找不到"),
        ] {
            let error = config.chain(name).unwrap_err().to_string();
            assert!(error.contains(reason), "{error}");
        }
        fs::remove_file(dir.join("providers/sub.yaml")).unwrap();
        assert!(
            config
                .chain("出口")
                .unwrap_err()
                .to_string()
                .contains("sub.yaml")
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
