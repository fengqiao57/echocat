//! 设备发现
//!
//! 局域网里双方要能自动找到彼此，不必手填 IP。
//!
//! 实现策略：
//! 1. **mDNS 广播**（首选）——标准做法，但要额外依赖；
//! 2. **UDP 组播 + 广播兜底**——不需要额外依赖，跨平台简单，
//!    在路由器禁止组播时用定向广播也能找到。
//!
//! 本项目采用「UDP 组播为主、广播兜底」，因为：
//! - 无需引入 mDNS 依赖，包体更小；
//! - 对 Windows 和 Android 的行为一致；
//! - 调试友好（能直接看到原始报文）。

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};

use serde::{Deserialize, Serialize};
use tokio::net::UdpSocket;

use crate::protocol::{DeviceInfo, Role, MDNS_SERVICE};

/// 发现端口。
pub const DISCOVERY_PORT: u16 = 47119;

/// 组播地址。239.255.71.19 属于本地管理范围，不冲突于常见服务。
pub const MULTICAST_GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 71, 19);

/// 发现报文。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DiscoveryPacket {
    /// 「我在这里，谁能连我」
    Announce {
        device: DeviceInfo,
        /// 本机信令端口
        signaling_port: u16,
        /// 是否需要配对码
        requires_pairing: bool,
        /// 是否已在传输中（用于显示「使用中」）
        busy: bool,
    },
    /// 「我在找手机」
    Query { role: Role },
}

/// 发现服务。
pub struct Discovery {
    socket: UdpSocket,
    device: DeviceInfo,
    signaling_port: u16,
}

impl Discovery {
    /// 绑定发现端口并加入组播组。
    pub async fn bind(device: DeviceInfo, signaling_port: u16) -> anyhow::Result<Self> {
        let socket = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, DISCOVERY_PORT)).await?;
        socket.set_broadcast(true)?;

        // 加入组播。不同平台行为略有差异，失败不致命——
        // 广播兜底仍然可用。
        let group_addr = SocketAddrV4::new(MULTICAST_GROUP, DISCOVERY_PORT);
        if let Err(e) = socket.join_multicast_v4(MULTICAST_GROUP, Ipv4Addr::UNSPECIFIED) {
            log::warn!("加入组播失败，将使用广播兜底: {e}");
        } else {
            log::info!("已加入组播 {group_addr}");
        }

        Ok(Self {
            socket,
            device,
            signaling_port,
        })
    }

    /// 广播自己的存在。
    ///
    /// 建议每 2~3 秒调用一次。频率过高会浪费电量。
    pub async fn announce(&self, requires_pairing: bool, busy: bool) -> anyhow::Result<()> {
        let packet = DiscoveryPacket::Announce {
            device: self.device.clone(),
            signaling_port: self.signaling_port,
            requires_pairing,
            busy,
        };
        let payload = serde_json::to_vec(&packet)?;

        // 组播 + 广播双发，提高到达率
        let _ = self
            .socket
            .send_to(&payload, SocketAddr::from((MULTICAST_GROUP, DISCOVERY_PORT)))
            .await;
        let _ = self
            .socket
            .send_to(&payload, SocketAddr::from((Ipv4Addr::BROADCAST, DISCOVERY_PORT)))
            .await;

        Ok(())
    }

    /// 主动查询（电脑端发现手机时用）。
    pub async fn query(&self, role: Role) -> anyhow::Result<()> {
        let payload = serde_json::to_vec(&DiscoveryPacket::Query { role })?;
        let _ = self
            .socket
            .send_to(&payload, SocketAddr::from((MULTICAST_GROUP, DISCOVERY_PORT)))
            .await;
        let _ = self
            .socket
            .send_to(&payload, SocketAddr::from((Ipv4Addr::BROADCAST, DISCOVERY_PORT)))
            .await;
        Ok(())
    }

    /// 接收一条发现报文，返回来源地址与报文内容。
    ///
    /// 调用方应该循环调用，跳过自己发出的报文。
    pub async fn recv(&self) -> anyhow::Result<(SocketAddr, DiscoveryPacket)> {
        let mut buf = vec![0u8; 4096];
        loop {
            let (n, addr) = self.socket.recv_from(&mut buf).await?;
            match serde_json::from_slice::<DiscoveryPacket>(&buf[..n]) {
                Ok(packet) => return Ok((addr, packet)),
                Err(e) => {
                    // 别的程序可能也占用这个端口，静默跳过
                    log::trace!("忽略无法解析的发现报文 from {addr}: {e}");
                    continue;
                }
            }
        }
    }

    pub fn device(&self) -> &DeviceInfo {
        &self.device
    }

    pub fn signaling_port(&self) -> u16 {
        self.signaling_port
    }

    /// mDNS 服务名（文档用，实际不使用 mDNS 库）
    pub fn mdns_service_name(&self) -> String {
        format!("{}{}", self.device.name, MDNS_SERVICE)
    }
}

/// 判断两个 IP 是否在同一局域网（同 /24 网段）。
///
/// 用于「一键连接最近的设备」这类体验优化。
pub fn same_subnet(a: Ipv4Addr, b: Ipv4Addr) -> bool {
    let am = u32::from(a) & 0xFFFFFF00;
    let bm = u32::from(b) & 0xFFFFFF00;
    am == bm
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subnet_check() {
        let a = Ipv4Addr::new(192, 168, 1, 10);
        let b = Ipv4Addr::new(192, 168, 1, 200);
        let c = Ipv4Addr::new(192, 168, 2, 10);
        assert!(same_subnet(a, b));
        assert!(!same_subnet(a, c));
    }

    #[test]
    fn announce_packet_roundtrip() {
        use crate::protocol::Capabilities;
        let p = DiscoveryPacket::Announce {
            device: DeviceInfo::new("手机 A", Role::Phone, Capabilities::phone()),
            signaling_port: 47120,
            requires_pairing: true,
            busy: false,
        };
        let json = serde_json::to_vec(&p).unwrap();
        let back: DiscoveryPacket = serde_json::from_slice(&json).unwrap();
        match back {
            DiscoveryPacket::Announce { signaling_port, .. } => assert_eq!(signaling_port, 47120),
            _ => panic!("wrong variant"),
        }
    }
}
