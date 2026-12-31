//! 信令
//!
//! 信令只负责「谈」，不负责「传」。
//! 一条 TCP 连接上跑 JSON 行协议，用于：
//! - 配对握手
//! - 媒体参数协商
//! - WebRTC SDP / ICE 交换
//! - 运行时状态上报
//!
//! 媒体（音视频）走 WebRTC 的 UDP，不经过这里。

use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream, ToSocketAddrs};

use crate::protocol::{generate_pairing_code, is_valid_pairing_code, DeviceInfo, Signal};

/// 单条信令消息最大长度，防止畸形数据撑爆内存。
const MAX_LINE: usize = 64 * 1024;

/// 一次信令读取的结果。
///
/// 必须把「超时」和「对端关闭」分开：超时只说明这一段时间没消息，
/// 可能只是手机在后台被系统短暂冻结；对端关闭才是确定断开。
#[derive(Debug)]
pub enum RecvOutcome {
    Signal(Signal),
    Timeout,
    Closed,
}

/// 信令连接（两端通用）。
pub struct Signaling {
    reader: BufReader<OwnedReadHalf>,
    writer: OwnedWriteHalf,
    /// 跨多次 recv 保留的半行缓冲。
    ///
    /// 电脑端把 recv 放在 `tokio::select!` 里（同时等统计 tick / 断开信号），
    /// 未收到换行时 future 会被取消。若把半行数据放在 future 局部变量里，
    /// 取消时已读的字节就丢了，后面的 JSON 全部错位 → 表现为「连接一会儿就自动断开」。
    read_buf: Vec<u8>,
    /// 对端地址。桌面端用它把「已连接的手机」登记进设备列表。
    peer_addr: Option<std::net::SocketAddr>,
}

impl Signaling {
    /// 把已建立的 TCP 连接包装成信令通道。
    pub fn from_stream(stream: TcpStream) -> anyhow::Result<Self> {
        stream.set_nodelay(true)?; // 信令要快，禁用 Nagle
        let peer_addr = stream.peer_addr().ok();
        let (r, w) = stream.into_split();
        Ok(Self {
            reader: BufReader::new(r),
            writer: w,
            read_buf: Vec::with_capacity(1024),
            peer_addr,
        })
    }

    /// 对端地址（TCP 层看到的来源）。
    ///
    /// 用于桌面端把已连接的手机登记进「附近设备」列表，
    /// 不依赖手机端是否实现了 UDP 广播。
    pub fn peer_addr(&self) -> Option<std::net::SocketAddr> {
        self.peer_addr
    }

    /// 发送一条信令。
    pub async fn send(&mut self, signal: &Signal) -> anyhow::Result<()> {
        let mut line = serde_json::to_vec(signal)?;
        line.push(b'\n');
        self.writer.write_all(&line).await?;
        self.writer.flush().await?;
        Ok(())
    }

    /// 接收一条信令，区分「超时」「对端关闭」「正常消息」。
    ///
    /// 该函数可安全地被 `tokio::select!` 取消：读到的半行数据保存在
    /// `self.read_buf` 里，下次调用接着拼，不会丢字节。
    pub async fn recv_outcome(&mut self, timeout: Duration) -> anyhow::Result<RecvOutcome> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            // 1. 缓冲里已经有完整一行就直接解析（不等待）
            if let Some(pos) = self.read_buf.iter().position(|&b| b == b'\n') {
                let mut line: Vec<u8> = self.read_buf.drain(..=pos).collect();
                line.pop(); // 去掉 '\n'
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                if line.len() > MAX_LINE {
                    anyhow::bail!("信令消息过长 ({})，可能不是 LinkCast 客户端", line.len());
                }
                if line.iter().all(|b| b.is_ascii_whitespace()) {
                    continue;
                }
                let text = std::str::from_utf8(&line)
                    .map_err(|e| anyhow::anyhow!("信令不是合法 UTF-8: {e}"))?;
                let signal: Signal = serde_json::from_str(text.trim())
                    .map_err(|e| anyhow::anyhow!("解析信令失败: {e}"))?;
                return Ok(RecvOutcome::Signal(signal));
            }

            // 2. 没有完整行：带超时读更多数据到持久缓冲
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Ok(RecvOutcome::Timeout);
            }
            let read = tokio::time::timeout(
                remaining,
                self.reader.read_until(b'\n', &mut self.read_buf),
            )
            .await;
            match read {
                Err(_) => return Ok(RecvOutcome::Timeout),
                Ok(Err(e)) => return Err(e.into()),
                Ok(Ok(0)) => return Ok(RecvOutcome::Closed),
                Ok(Ok(_)) => {
                    if self.read_buf.len() > MAX_LINE && !self.read_buf.contains(&b'\n') {
                        anyhow::bail!(
                            "信令消息过长 ({})，可能不是 LinkCast 客户端",
                            self.read_buf.len()
                        );
                    }
                    // 回到循环顶部检查是否已经拿到换行
                }
            }
        }
    }

    /// 接收一条信令。超时/对端关闭都返回 None（兼容旧调用方）。
    pub async fn recv(&mut self, timeout: Duration) -> anyhow::Result<Option<Signal>> {
        match self.recv_outcome(timeout).await? {
            RecvOutcome::Signal(s) => Ok(Some(s)),
            RecvOutcome::Timeout | RecvOutcome::Closed => Ok(None),
        }
    }

    pub async fn close(mut self) -> anyhow::Result<()> {
        let _ = self.writer.shutdown().await;
        Ok(())
    }
}

/// 电脑端：开始监听，返回监听器与本次会话的配对码。
pub async fn listen<A: ToSocketAddrs>(addr: A) -> anyhow::Result<(TcpListener, String)> {
    let listener = TcpListener::bind(addr).await?;
    let code = generate_pairing_code();
    Ok((listener, code))
}

/// 手机端：直接连接。
pub async fn connect<A: ToSocketAddrs>(addr: A) -> anyhow::Result<Signaling> {
    let stream = TcpStream::connect(addr).await?;
    Signaling::from_stream(stream)
}

/// 配对结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairingResult {
    /// 配对码正确
    Paired,
    /// 配对码错误
    WrongCode,
    /// 未提供配对码
    MissingCode,
}

/// 校验客户端发来的配对码。
pub fn verify_pairing(code: &str, expected: &str) -> PairingResult {
    if code.is_empty() {
        return PairingResult::MissingCode;
    }
    if !is_valid_pairing_code(code) {
        return PairingResult::WrongCode;
    }
    if code == expected {
        PairingResult::Paired
    } else {
        PairingResult::WrongCode
    }
}

/// 校验对端协议版本，不一致时给出可读错误。
pub fn check_version(remote: &DeviceInfo) -> anyhow::Result<()> {
    if remote.protocol_version != crate::protocol::PROTOCOL_VERSION {
        anyhow::bail!(
            "协议版本不兼容：本机 {}，对方 {}。请更新应用。",
            crate::protocol::PROTOCOL_VERSION,
            remote.protocol_version
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_pairing_correct() {
        assert_eq!(verify_pairing("123456", "123456"), PairingResult::Paired);
    }

    #[test]
    fn verify_pairing_wrong() {
        assert_eq!(verify_pairing("123456", "654321"), PairingResult::WrongCode);
    }

    #[test]
    fn verify_pairing_missing() {
        assert_eq!(verify_pairing("", "123456"), PairingResult::MissingCode);
    }

    #[test]
    fn verify_pairing_malformed() {
        assert_eq!(verify_pairing("abc", "123456"), PairingResult::WrongCode);
    }

    #[test]
    fn version_check() {
        let mut dev = DeviceInfo::new("x", crate::protocol::Role::Phone, Default::default());
        assert!(check_version(&dev).is_ok());
        dev.protocol_version = 999;
        assert!(check_version(&dev).is_err());
    }

    #[tokio::test]
    async fn loopback_send_recv() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut sig = Signaling::from_stream(stream).unwrap();
            let msg = sig.recv(Duration::from_secs(2)).await.unwrap();
            match msg {
                Some(Signal::Ping { ts }) => assert_eq!(ts, 42),
                other => panic!("unexpected: {other:?}"),
            }
            sig.send(&Signal::Pong { ts: 42 }).await.unwrap();
        });

        let mut client = connect(addr).await.unwrap();
        client.send(&Signal::Ping { ts: 42 }).await.unwrap();
        let reply = client.recv(Duration::from_secs(2)).await.unwrap();
        match reply {
            Some(Signal::Pong { ts }) => assert_eq!(ts, 42),
            other => panic!("unexpected: {other:?}"),
        }
        client.close().await.unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn recv_outcome_keeps_half_line_across_timeout() {
        use tokio::io::AsyncWriteExt;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut sig = Signaling::from_stream(stream).unwrap();
            // 第一次只收到半行 → 超时，但半行必须保留在 read_buf 里
            let first = sig.recv_outcome(Duration::from_millis(20)).await.unwrap();
            assert!(matches!(first, RecvOutcome::Timeout), "第一段应当超时");
            // 第二次收到后半行 → 拼成完整 Ping
            let second = sig.recv_outcome(Duration::from_secs(2)).await.unwrap();
            match second {
                RecvOutcome::Signal(Signal::Ping { ts }) => assert_eq!(ts, 2026),
                other => panic!("期望完整 Ping，收到 {other:?}"),
            }
        });

        let mut client = TcpStream::connect(addr).await.unwrap();
        let line = serde_json::to_vec(&Signal::Ping { ts: 2026 }).unwrap();
        let mid = line.len() / 2;
        client.write_all(&line[..mid]).await.unwrap();
        client.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(60)).await;
        client.write_all(&line[mid..]).await.unwrap();
        client.write_all(b"\n").await.unwrap();
        client.flush().await.unwrap();
        server.await.unwrap();
    }
}
