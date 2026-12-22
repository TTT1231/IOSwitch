//! 下载订阅。始终直连，不使用系统代理和代理环境变量。
//! 地址含有凭据，错误只给出固定类别，不带原文。

use std::time::Duration;

use serde_yaml_ng::Value;

use super::clash::ClashConfig;

const BODY_LIMIT: u64 = 32 * 1024 * 1024;
/// 机场按它决定返回哪种格式
const USER_AGENT: &str = "clash.meta";

pub struct Download {
    pub text: String,
    /// 机场给出的名称
    pub name: Option<String>,
    /// 已用、总量、到期时间（秒）
    pub usage: Option<(u64, u64, Option<u64>)>,
}

/// 失败时返回错误类别，用 `subscription::reason` 转成说明
pub fn fetch(url: &str, timeout: Duration) -> Result<Download, &'static str> {
    // ureq 原样发送中文，有些服务器会拒绝。先编码，已经编码的部分不变
    let url = tauri::Url::parse(url).map_err(|_| "unknown")?;
    let agent = ureq::Agent::config_builder()
        .proxy(None)
        .timeout_global(Some(timeout))
        .user_agent(USER_AGENT)
        .accept_encoding("")
        .build()
        .new_agent();
    let mut reply = agent
        .get(url.as_str())
        .call()
        .map_err(|error| class(&error))?;
    let header = |name: &str| {
        let value = reply.headers().get(name)?;
        Some(String::from_utf8_lossy(value.as_bytes()).into_owned())
    };
    let name = header("content-disposition").and_then(|value| file_name(&value));
    let usage = header("subscription-userinfo").and_then(|value| usage(&value));
    let body = reply
        .body_mut()
        .with_config()
        .limit(BODY_LIMIT)
        .read_to_vec()
        .map_err(|error| class(&error))?;
    let text = String::from_utf8(body).map_err(|_| "format")?;
    check(&text)?;
    Ok(Download { text, name, usage })
}

/// 只接受含有可用节点的 Clash 配置。Base64 节点列表解析出来是一段文字
pub fn check(text: &str) -> Result<Value, &'static str> {
    let root: Value = serde_yaml_ng::from_str(text).map_err(|_| "format")?;
    if !root.is_mapping() {
        return Err("format");
    }
    let config = ClashConfig::new(root.clone(), Default::default());
    if config.nodes().is_empty() {
        return Err("empty");
    }
    Ok(root)
}

fn class(error: &ureq::Error) -> &'static str {
    use std::io::ErrorKind;
    match error {
        ureq::Error::StatusCode(code) => match code {
            404 => "http_404",
            429 => "http_429",
            400..500 => "http_403",
            _ => "http_5xx",
        },
        ureq::Error::Timeout(_) => "timeout",
        ureq::Error::HostNotFound => "dns",
        ureq::Error::ConnectionFailed => "refused",
        ureq::Error::BodyExceedsLimit(_) => "format",
        ureq::Error::Tls(_) | ureq::Error::Rustls(_) => "certificate",
        ureq::Error::Io(error) => match error.kind() {
            ErrorKind::TimedOut | ErrorKind::WouldBlock => "timeout",
            ErrorKind::ConnectionRefused => "refused",
            ErrorKind::InvalidData if error.to_string().contains("certificate") => "certificate",
            _ => "reset",
        },
        ureq::Error::Protocol(_) => "incomplete",
        _ => "unknown",
    }
}

/// `upload=1; download=2; total=3; expire=4`
fn usage(header: &str) -> Option<(u64, u64, Option<u64>)> {
    let read = |key: &str| {
        header.split(';').find_map(|part| {
            let (name, value) = part.split_once('=')?;
            let value = value.trim().parse::<f64>().ok()?;
            (name.trim() == key && value >= 0.0).then_some(value as u64)
        })
    };
    let total = read("total").filter(|total| *total > 0)?;
    let used = read("upload")
        .unwrap_or(0)
        .saturating_add(read("download").unwrap_or(0));
    Some((used, total, read("expire").filter(|at| *at > 0)))
}

/// `filename*=UTF-8''%E6%9C%BA%E5%9C%BA` 优先于 `filename="name"`
fn file_name(header: &str) -> Option<String> {
    let read = |key: &str| {
        header.split(';').find_map(|part| {
            let (name, value) = part.split_once('=')?;
            name.trim()
                .eq_ignore_ascii_case(key)
                .then(|| value.trim().trim_matches('"'))
        })
    };
    let name = match read("filename*") {
        Some(value) => percent_decode(value.rsplit("''").next()?)?,
        None => read("filename")?.into(),
    };
    let name = name.trim();
    (!name.is_empty()).then(|| name.into())
}

fn percent_decode(text: &str) -> Option<String> {
    let mut bytes = vec![];
    let mut rest = text.as_bytes();
    while let [first, tail @ ..] = rest {
        rest = tail;
        if *first != b'%' {
            bytes.push(*first);
            continue;
        }
        let hex = std::str::from_utf8(rest.get(..2)?).ok()?;
        bytes.push(u8::from_str_radix(hex, 16).ok()?);
        rest = &rest[2..];
    }
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_usage_and_name_from_headers() {
        assert_eq!(
            usage("upload=1; download=2; total=10; expire=1824287356"),
            Some((3, 10, Some(1824287356)))
        );
        assert_eq!(
            usage("upload=0;download=1.5e3;total=1e4;expire="),
            Some((1500, 10000, None))
        );
        assert_eq!(usage("upload=1; download=2"), None);
        let name = |header: &str| file_name(header);
        assert_eq!(
            name("attachment; filename=\"x.yaml\"; filename*=UTF-8''%E6%9C%BA%E5%9C%BA").as_deref(),
            Some("机场")
        );
        assert_eq!(
            name("attachment; filename=\"a b.yaml\"").as_deref(),
            Some("a b.yaml")
        );
        assert_eq!(name("inline"), None);
        assert_eq!(name("attachment; filename*=UTF-8''%E6%9"), None);
    }

    #[test]
    fn only_clash_configs_with_nodes_are_accepted() {
        assert_eq!(
            check("dHJvamFuOi8vc2VjcmV0QGEudGVzdDo0NDM=").err(),
            Some("format")
        );
        assert_eq!(check("<html>login</html>").err(), Some("format"));
        assert_eq!(check("proxies: [").err(), Some("format"));
        assert_eq!(check("proxies: []").err(), Some("empty"));
        assert_eq!(
            check("proxies: [{name: a, type: direct}]").err(),
            Some("empty")
        );
        assert!(check("proxies: [{name: a, type: ss, server: a.test, port: 1}]").is_ok());
    }
}
