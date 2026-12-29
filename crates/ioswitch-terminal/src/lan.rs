//! 局域网里信任的设备。默认都不信任，用户确认过的才能从终端和桌面应用里连。
//! 断网保护的规则和内核各拦一层，用的是同一份。

use std::{fmt, net::Ipv4Addr, str::FromStr};

use serde::{Deserialize, Serialize};

/// 算局域网的地址：三段内网、没分到地址时自动用的、Tailscale 用的
pub const RANGES: [Net; 5] = [
    Net::new([10, 0, 0, 0], 8),
    Net::new([100, 64, 0, 0], 10),
    Net::new([169, 254, 0, 0], 16),
    Net::new([172, 16, 0, 0], 12),
    Net::new([192, 168, 0, 0], 16),
];

/// 一台设备，或者虚拟机的一整个网段
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Net {
    pub ip: Ipv4Addr,
    pub prefix: u8,
}

impl Net {
    const fn new(ip: [u8; 4], prefix: u8) -> Self {
        let [a, b, c, d] = ip;
        Self {
            ip: Ipv4Addr::new(a, b, c, d),
            prefix,
        }
    }

    /// `ip` 所在的网段。不在局域网里的、比 /16 还大的没有
    pub fn around(ip: Ipv4Addr, prefix: u8) -> Option<Self> {
        if !is_lan(ip) || !(16..=32).contains(&prefix) {
            return None;
        }
        let ip = Ipv4Addr::from(u32::from(ip) & u32::MAX << (32 - prefix));
        Some(Self { ip, prefix })
    }

    pub fn one(ip: Ipv4Addr) -> Option<Self> {
        Self::around(ip, 32)
    }

    pub fn contains(&self, ip: Ipv4Addr) -> bool {
        let mask = u32::MAX << (32 - u32::from(self.prefix));
        u32::from(self.ip) == u32::from(ip) & mask
    }
}

pub fn is_lan(ip: Ipv4Addr) -> bool {
    RANGES.iter().any(|net| net.contains(ip))
}

impl fmt::Display for Net {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.prefix {
            32 => write!(f, "{}", self.ip),
            prefix => write!(f, "{}/{prefix}", self.ip),
        }
    }
}

impl FromStr for Net {
    type Err = &'static str;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (ip, prefix) = text.split_once('/').unwrap_or((text, "32"));
        let (ip, prefix) = (ip.parse().ok(), prefix.parse().ok());
        ip.zip(prefix)
            .and_then(|(ip, prefix)| Self::around(ip, prefix))
            .ok_or("不是局域网里的地址")
    }
}

impl TryFrom<String> for Net {
    type Error = &'static str;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl From<Net> for String {
    fn from(net: Net) -> Self {
        net.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_lan_addresses_are_accepted() {
        for (text, shown) in [
            ("192.168.1.20", Some("192.168.1.20")),
            ("192.168.80.128/24", Some("192.168.80.0/24")),
            ("172.31.0.1", Some("172.31.0.1")),
            ("100.100.1.1", Some("100.100.1.1")),
            ("172.32.0.1", None),
            ("8.8.8.8", None),
            ("127.0.0.1", None),
            // 太大了，等于没拦
            ("10.0.0.0/8", None),
            ("0.0.0.0/0", None),
            ("192.168.1.1/33", None),
            ("mac", None),
        ] {
            let net = text.parse::<Net>().ok().map(|net| net.to_string());
            assert_eq!(net.as_deref(), shown, "{text}");
        }
        let net: Net = "192.168.80.0/24".parse().unwrap();
        assert!(net.contains([192, 168, 80, 9].into()));
        assert!(!net.contains([192, 168, 81, 9].into()));
    }
}
