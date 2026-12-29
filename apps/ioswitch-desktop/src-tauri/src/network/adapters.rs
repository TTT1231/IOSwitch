//! 本机的网卡：哪些地址是这台电脑自己的，哪个网段是本机虚拟机的。

use std::net::Ipv4Addr;

use ioswitch_terminal::lan::Net;
use windows_sys::Win32::{
    Foundation::ERROR_BUFFER_OVERFLOW,
    NetworkManagement::IpHelper::{
        GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
        GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH,
    },
    Networking::WinSock::{AF_INET, SOCKADDR_IN},
};

/// 名字里带这些的是虚拟机软件装的网卡
const VIRTUAL: [&str; 3] = ["VMware", "VirtualBox", "Hyper-V"];

pub struct Adapter {
    pub ip: Ipv4Addr,
    prefix: u8,
    description: String,
    /// 有网关的是真的网络。Hyper-V 可以把真的网卡接过来，名字看着也是虚拟的
    gateway: bool,
}

impl Adapter {
    /// 本机虚拟机的网段，和是哪个软件的
    fn machines(&self) -> Option<(Net, &'static str)> {
        let name = VIRTUAL
            .into_iter()
            .find(|name| self.description.contains(name))?;
        let net = Net::around(self.ip, self.prefix)?;
        (!self.gateway).then_some((net, name))
    }
}

/// `ip` 是本机的虚拟机时，它所在的网段和名字。虚拟机的地址会变，要按整个网段
pub fn machine(ip: Ipv4Addr, all: &[Adapter]) -> Option<(Net, String)> {
    let mut found = all.iter().filter_map(Adapter::machines);
    let (net, name) = found.find(|(net, _)| net.contains(ip))?;
    Some((net, format!("{name} 虚拟机")))
}

/// 查不到时是空的
pub fn all() -> Vec<Adapter> {
    let flags = GAA_FLAG_SKIP_ANYCAST
        | GAA_FLAG_SKIP_MULTICAST
        | GAA_FLAG_SKIP_DNS_SERVER
        | GAA_FLAG_INCLUDE_GATEWAYS;
    let mut size = 32 * 1024u32;
    let buffer = loop {
        // 按 8 字节对齐
        let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
        let at = buffer.as_mut_ptr().cast();
        // SAFETY: 缓冲区长度如实传入，不够时返回要多大
        match unsafe {
            GetAdaptersAddresses(AF_INET.into(), flags, std::ptr::null(), at, &mut size)
        } {
            0 => break buffer,
            ERROR_BUFFER_OVERFLOW => {}
            _ => return vec![],
        }
    };
    let mut found = vec![];
    let mut next = buffer.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    // SAFETY: 系统填好的链表，指针都指向同一个缓冲区；只查了 IPv4，地址都是 SOCKADDR_IN
    unsafe {
        while let Some(adapter) = next.as_ref() {
            let mut length = 0;
            while !adapter.Description.is_null() && *adapter.Description.add(length) != 0 {
                length += 1;
            }
            let description = match length {
                0 => String::new(),
                _ => String::from_utf16_lossy(std::slice::from_raw_parts(
                    adapter.Description,
                    length,
                )),
            };
            let mut unicast = adapter.FirstUnicastAddress;
            while let Some(address) = unicast.as_ref() {
                if let Some(at) = address.Address.lpSockaddr.cast::<SOCKADDR_IN>().as_ref() {
                    found.push(Adapter {
                        ip: u32::from_be(at.sin_addr.S_un.S_addr).into(),
                        prefix: address.OnLinkPrefixLength,
                        description: description.clone(),
                        gateway: !adapter.FirstGatewayAddress.is_null(),
                    });
                }
                unicast = address.Next;
            }
            next = adapter.Next;
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn machines_are_told_from_real_networks() {
        let adapter = |ip: [u8; 4], description: &str, gateway| Adapter {
            ip: ip.into(),
            prefix: 24,
            description: description.into(),
            gateway,
        };
        let all = [
            adapter([192, 168, 1, 10], "Intel(R) Wi-Fi 6", true),
            adapter(
                [192, 168, 80, 1],
                "VMware Virtual Ethernet Adapter for VMnet8",
                false,
            ),
            // 接管了真的网卡
            adapter([192, 168, 2, 10], "Hyper-V Virtual Ethernet Adapter", true),
        ];
        let of = |ip: [u8; 4]| machine(ip.into(), &all).map(|(net, name)| format!("{name} {net}"));
        assert_eq!(
            of([192, 168, 80, 128]).as_deref(),
            Some("VMware 虚拟机 192.168.80.0/24")
        );
        assert_eq!(of([192, 168, 1, 20]), None);
        assert_eq!(of([192, 168, 2, 20]), None);
    }

    #[test]
    fn this_computer_has_a_loopback_address() {
        assert!(super::all().iter().any(|own| own.ip.is_loopback()));
    }
}
