//! 宿主机上已经存在的代理设置和代理程序，用来生成回连拒绝规则。

use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, UdpSocket},
};

use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, KEY_READ, REG_SZ, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
};

use super::process;

/// Windows 系统代理里记录过的地址，即使代理当前没有启用也拒绝回连
pub fn system_proxy_ports() -> Vec<u16> {
    let subkey = "Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings";
    let name = "ProxyServer";
    // SAFETY: 传入的宽字符串以 0 结尾，缓冲区大小与注册表读取的字节数一致
    unsafe {
        let mut key = std::ptr::null_mut();
        let subkey = wide(subkey);
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut key) != 0 {
            return vec![];
        }
        let name = wide(name);
        let mut kind = 0;
        let mut size = 0u32;
        let mut status = RegQueryValueExW(
            key,
            name.as_ptr(),
            std::ptr::null(),
            &mut kind,
            std::ptr::null_mut(),
            &mut size,
        );
        let mut text = String::new();
        if status == 0 && kind == REG_SZ && size > 0 {
            let mut buffer = vec![0u16; (size as usize).div_ceil(2) + 1];
            let mut bytes = (buffer.len() * 2) as u32;
            status = RegQueryValueExW(
                key,
                name.as_ptr(),
                std::ptr::null(),
                &mut kind,
                buffer.as_mut_ptr().cast(),
                &mut bytes,
            );
            if status == 0 {
                let len = (bytes as usize / 2).min(buffer.len());
                text = String::from_utf16_lossy(&buffer[..len])
                    .trim_end_matches('\0')
                    .to_string();
            }
        }
        RegCloseKey(key);
        parse_proxy_ports(&text)
    }
}

/// 当前正在监听的常见代理程序（含 FAswitch 和 Clash Verge）使用的端口
pub fn proxy_process_ports() -> Vec<u16> {
    let Ok(listeners) = process::listeners() else {
        return vec![];
    };
    let mut names: HashMap<u32, String> = HashMap::new();
    let mut ports = vec![];
    for listener in listeners {
        let name = names.entry(listener.pid).or_insert_with(|| {
            process::process_name(listener.pid)
                .unwrap_or_default()
                .to_ascii_lowercase()
        });
        if ["mihomo", "clash", "verge", "faswitch"]
            .iter()
            .any(|key| name.contains(key))
        {
            ports.push(listener.port);
        }
    }
    ports.sort_unstable();
    ports.dedup();
    ports
}

/// 本机的内网 IPv4 地址，用于模拟局域网设备
pub fn lan_ipv4() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.168.0.1:9").ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if ip.is_private() => Some(ip),
        _ => None,
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

fn parse_proxy_ports(text: &str) -> Vec<u16> {
    let mut ports = vec![];
    for part in text.split(';') {
        let value = part
            .rsplit_once('=')
            .map(|(_, value)| value)
            .unwrap_or(part);
        let value = value.trim().trim_end_matches('/');
        let Some((_, port)) = value.rsplit_once(':') else {
            continue;
        };
        if let Ok(port) = port.parse::<u16>()
            && port != 0
        {
            ports.push(port);
        }
    }
    ports.sort_unstable();
    ports.dedup();
    ports
}

#[cfg(test)]
mod tests {
    use super::parse_proxy_ports;

    #[test]
    fn parses_system_proxy_formats() {
        assert_eq!(parse_proxy_ports("127.0.0.1:7897"), [7897]);
        assert_eq!(
            parse_proxy_ports("http=127.0.0.1:7897;https=127.0.0.1:7898;socks=127.0.0.1:7890"),
            [7890, 7897, 7898]
        );
        assert_eq!(parse_proxy_ports("http://127.0.0.1:7897/"), [7897]);
        assert!(parse_proxy_ports("").is_empty());
    }
}
