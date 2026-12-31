//! 网络工具

use std::net::{IpAddr, Ipv4Addr, UdpSocket};

/// USB 数据线网络共享（RNDIS / NCM）在电脑端生成的网卡信息。
///
/// 手机开启「USB 网络共享」后，电脑会出现一块虚拟网卡并自动获取 IP；
/// 手机的 IP 就是这块网卡的默认网关。电脑只要向网关的 47130 端口发起
/// 连接请求，就能走与局域网完全相同的反向连接 / 推流流程，无需改动协议。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsbTether {
    /// Windows 中的网卡名称（如「以太网 3」）
    pub adapter: String,
    /// 网卡驱动描述（如 Remote NDIS based Internet Sharing Device）
    pub description: String,
    /// 电脑在这块网卡上的 IPv4
    pub local_ip: Ipv4Addr,
    /// 手机的 IPv4（默认网关）
    pub gateway_ip: Ipv4Addr,
}

/// 获取本机局域网 IPv4 地址。
///
/// 优先返回 USB 数据线网络共享网卡的地址（此时手机通常只能通过数据线
/// 访问电脑，二维码和手动输入的 IP 必须是这块网卡的地址）；否则用
/// 「连一个外部地址但不真的发包」的技巧，让系统选出默认出口网卡。
pub fn local_ipv4() -> Option<Ipv4Addr> {
    #[cfg(windows)]
    if let Some(t) = find_usb_tether() {
        if !t.local_ip.is_loopback() {
            return Some(t.local_ip);
        }
    }

    // 8.8.8.8 这里只用于让内核选路，不会产生实际流量（UDP connect 不发包）。
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("8.8.8.8:80").ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(v4) if !v4.is_loopback() => Some(v4),
        _ => fallback_ipv4(),
    }
}

/// 兜底：扫一遍本机地址，取第一个非回环私有地址。
fn fallback_ipv4() -> Option<Ipv4Addr> {
    use std::net::ToSocketAddrs;
    let hostname = hostname()?;
    (hostname.as_str(), 0)
        .to_socket_addrs()
        .ok()?
        .find_map(|addr| match addr.ip() {
            IpAddr::V4(v4) if v4.is_private() || (!v4.is_loopback() && !v4.is_unspecified()) => {
                Some(v4)
            }
            _ => None,
        })
}

fn hostname() -> Option<String> {
    std::env::var("COMPUTERNAME")
        .ok()
        .or_else(|| std::env::var("HOSTNAME").ok())
}

/// 生成 PC 的显示名称。
pub fn device_display_name() -> String {
    let name = hostname().unwrap_or_else(|| "电脑".into());
    format!("{name} 的电脑")
}

/// 判断网卡描述 / 名称是否属于手机 USB 网络共享设备。
///
/// 常见描述：
/// - `Remote NDIS based Internet Sharing Device`
/// - `USB Ethernet/RNDIS Gadget`
/// - `SAMSUNG Mobile USB Remote NDIS Network Device`
/// - `HUAWEI Mobile Connect - Network Card`
/// - `Apple Mobile Device Ethernet`
pub fn is_usb_adapter_name(description: &str, friendly: &str) -> bool {
    let s = format!("{description} {friendly}").to_ascii_lowercase();
    const KEYS: &[&str] = &[
        "rndis",
        "remote ndis",
        "usb ethernet",
        "usb tether",
        "android usb",
        "cdc ecm",
        "cdc-ecm",
        "usb network",
        "mobile connect",
        "apple mobile device ethernet",
        "ncm",
    ];
    KEYS.iter().any(|k| s.contains(k))
}

/// 兜底子网判断：部分手机共享网卡名称不含上述关键字，但地址落在这几个
/// 常见 USB 共享网段内（192.168.42.0/24 是 Android 默认的 USB 共享网段）。
fn is_likely_tether_subnet(local: Ipv4Addr, gateway: Ipv4Addr) -> bool {
    let o = local.octets();
    o[0] == 192
        && o[1] == 168
        && (o[2] == 42 || o[2] == 137)
        && (gateway.is_private() || gateway.is_link_local())
        && gateway != local
}

/// 查找当前正在工作的 USB 数据线网络共享网卡（Windows）。
#[cfg(windows)]
pub fn find_usb_tether() -> Option<UsbTether> {
    use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST,
        GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows_sys::Win32::Networking::WinSock::{AF_INET, SOCKADDR, SOCKADDR_IN};

    const IF_TYPE_ETHERNET_CSMACD: u32 = 6;

    unsafe fn pwstr_to_string(p: *const u16) -> String {
        if p.is_null() {
            return String::new();
        }
        let mut len = 0usize;
        while *p.add(len) != 0 {
            len += 1;
            if len > 4096 {
                break;
            }
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(p, len))
    }

    unsafe fn sockaddr_ipv4(sa: *const SOCKADDR) -> Option<Ipv4Addr> {
        if sa.is_null() || (*sa).sa_family != AF_INET {
            return None;
        }
        let sin = &*(sa as *const SOCKADDR_IN);
        let b = sin.sin_addr.S_un.S_un_b;
        Some(Ipv4Addr::new(b.s_b1, b.s_b2, b.s_b3, b.s_b4))
    }

    let flags = GAA_FLAG_INCLUDE_GATEWAYS
        | GAA_FLAG_SKIP_ANYCAST
        | GAA_FLAG_SKIP_MULTICAST
        | GAA_FLAG_SKIP_DNS_SERVER;
    let mut size: u32 = 16 * 1024;

    for _ in 0..4 {
        let mut buf: Vec<u8> = vec![0u8; size as usize];
        let ret = unsafe {
            GetAdaptersAddresses(
                AF_INET as u32,
                flags,
                std::ptr::null(),
                buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH,
                &mut size,
            )
        };
        if ret == ERROR_BUFFER_OVERFLOW {
            continue;
        }
        if ret != ERROR_SUCCESS {
            log::debug!("GetAdaptersAddresses 失败: {ret}");
            return None;
        }

        let mut adapter = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
        while !adapter.is_null() {
            let a = unsafe { &*adapter };
            if a.OperStatus == IfOperStatusUp {
                let description = unsafe { pwstr_to_string(a.Description) };
                let friendly = unsafe { pwstr_to_string(a.FriendlyName) };

                let mut local_ip = None;
                let mut u = a.FirstUnicastAddress;
                while !u.is_null() {
                    let ua = unsafe { &*u };
                    if let Some(ip) = unsafe { sockaddr_ipv4(ua.Address.lpSockaddr) } {
                        if !ip.is_loopback() && !ip.is_link_local() && !ip.is_unspecified() {
                            local_ip = Some(ip);
                            break;
                        }
                    }
                    u = ua.Next;
                }

                let mut gateway_ip = None;
                let mut g = a.FirstGatewayAddress;
                while !g.is_null() {
                    let ga = unsafe { &*g };
                    if let Some(ip) = unsafe { sockaddr_ipv4(ga.Address.lpSockaddr) } {
                        if !ip.is_unspecified() {
                            gateway_ip = Some(ip);
                            break;
                        }
                    }
                    g = ga.Next;
                }

                if let (Some(local), Some(gw)) = (local_ip, gateway_ip) {
                    let named = is_usb_adapter_name(&description, &friendly);
                    let subnet = a.IfType == IF_TYPE_ETHERNET_CSMACD
                        && is_likely_tether_subnet(local, gw);
                    if named || subnet {
                        return Some(UsbTether {
                            adapter: friendly,
                            description,
                            local_ip: local,
                            gateway_ip: gw,
                        });
                    }
                }
            }
            adapter = a.Next;
        }
        return None;
    }
    None
}

#[cfg(not(windows))]
pub fn find_usb_tether() -> Option<UsbTether> {
    None
}

/// 给定 IP 是否属于当前 USB 共享网段（手机网关地址或电脑端地址）。
pub fn is_usb_tether_ip(ip: &str) -> bool {
    let Ok(parsed) = ip.parse::<Ipv4Addr>() else {
        return false;
    };
    #[cfg(windows)]
    if let Some(t) = find_usb_tether() {
        return t.gateway_ip == parsed || t.local_ip == parsed;
    }
    let _ = parsed;
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_name_is_non_empty() {
        let n = device_display_name();
        assert!(!n.is_empty());
    }

    #[test]
    fn loopback_is_never_returned_as_lan_ip() {
        if let Some(ip) = local_ipv4() {
            assert!(!ip.is_loopback());
        }
    }

    #[test]
    fn usb_adapter_names_are_recognized() {
        assert!(is_usb_adapter_name(
            "Remote NDIS based Internet Sharing Device",
            "以太网 3"
        ));
        assert!(is_usb_adapter_name("USB Ethernet/RNDIS Gadget", ""));
        assert!(is_usb_adapter_name(
            "HUAWEI Mobile Connect - Network Card",
            "以太网 4"
        ));
        assert!(is_usb_adapter_name(
            "SAMSUNG Mobile USB Remote NDIS Network Device",
            ""
        ));
        assert!(!is_usb_adapter_name(
            "Realtek PCIe GbE Family Controller",
            "以太网"
        ));
        assert!(!is_usb_adapter_name(
            "Intel(R) Wi-Fi 6 AX201 160MHz",
            "WLAN"
        ));
    }

    #[test]
    fn android_tether_subnet_fallback() {
        assert!(is_likely_tether_subnet(
            "192.168.42.100".parse().unwrap(),
            "192.168.42.129".parse().unwrap()
        ));
        assert!(!is_likely_tether_subnet(
            "192.168.1.105".parse().unwrap(),
            "192.168.1.1".parse().unwrap()
        ));
    }
}
