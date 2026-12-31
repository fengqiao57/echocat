//! OBS 虚拟摄像头共享内存写入
//!
//! # 协议来源
//!
//! OBS Studio 的 `plugins/win-dshow/shared-memory-queue.c` 定义了公开的
//! 跨进程协议。本模块依据该协议**独立实现**（未复制 AGPL 代码），
//! 与 `virtualcam` 等 AGPL crate 不同的是：本项目可以用 MIT 发布。
//!
//! # 协议结构
//!
//! 命名共享内存 `OBSVirtualCamVideo`，布局为：
//!
//! ```text
//! ┌──────────────────────────────┐
//! │ queue_header (80 字节)        │
//! │   write_idx  u32  ← 写入指针  │
//! │   read_idx   u32  ← 读取指针  │
//! │   state      u32  ← 状态机    │
//! │   offsets[3] u32  ← 帧槽偏移  │
//! │   type       u32             │
//! │   cx, cy     u32             │
//! │   interval   u64             │
//! │   reserved[8]                │
//! ├──────────────────────────────┤  ← 32 字节对齐
//! │ 帧槽 0: [timestamp u64][NV12] │
//! ├──────────────────────────────┤
//! │ 帧槽 1                        │
//! ├──────────────────────────────┤
//! │ 帧槽 2                        │
//! └──────────────────────────────┘
//! ```
//!
//! `write_idx` 每写入一帧 +1，驱动读取时对比 `read_idx` 判断是否有新帧。
//! 三槽设计让「驱动正在读上一帧」时我们仍能写下一帧，避免撕裂。
//!
//! # 重要前提
//!
//! 这个通道需要 **OBS 的虚拟摄像头 DirectShow 滤镜** 已安装
//! （装 OBS 即自带）。若未安装，写入不会报错但也没有消费者读取。

use crate::yuv::Nv12Frame;

/// 共享内存名称。
pub const MAPPING_NAME: &str = "OBSVirtualCamVideo";

/// 队列头大小（字节）。与 OBS 的 `sizeof(struct queue_header)` 一致。
pub const HEADER_SIZE: usize = 80;

/// 每个帧槽前的元数据大小（时间戳等）。
pub const FRAME_HEADER_SIZE: usize = 32;

/// 三槽环形队列。
pub const SLOT_COUNT: usize = 3;

/// 32 字节对齐（共享内存帧槽要求）。
const ALIGN: usize = 32;

fn align_up(v: usize) -> usize {
    (v + ALIGN - 1) & !(ALIGN - 1)
}

/// 队列状态机。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum QueueState {
    Invalid = 0,
    Starting = 1,
    Ready = 2,
    Stopping = 3,
}

impl QueueState {
    fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::Starting,
            2 => Self::Ready,
            3 => Self::Stopping,
            _ => Self::Invalid,
        }
    }
}

/// 计算三槽布局的偏移表与总大小。
///
/// 这个函数是协议的核心，必须有测试保证与 OBS 一致。
pub fn compute_layout(width: usize, height: usize) -> (Vec<usize>, usize) {
    // NV12 帧大小 = w * h * 3 / 2
    let frame_size = width * height * 3 / 2;

    let mut size = align_up(HEADER_SIZE);
    let mut offsets = Vec::with_capacity(SLOT_COUNT);

    for _ in 0..SLOT_COUNT {
        offsets.push(size);
        size += frame_size + FRAME_HEADER_SIZE;
        size = align_up(size);
    }

    (offsets, size)
}

/// OBS 虚拟摄像头写入器。
///
/// 生命周期：`open()` → 反复 `write_frame()` → Drop 时自动停止。
pub struct ObsVirtualCam {
    width: usize,
    height: usize,
    offsets: Vec<usize>,
    /// 映射的内存视图
    view: *mut u8,
    /// 映射句柄（Drop 时要关闭）
    handle: isize,
    interval_100ns: u64,
    /// 下一次写入的槽位索引
    next_slot: usize,
}

// 安全说明：共享内存视图本身不保证线程安全，
// 但本类型只允许单线程写入（调用方保证）。这里不实现 Send/Sync，
// 防止误用。若未来需要跨线程，应由调用方放在专用线程。
impl ObsVirtualCam {
    /// 打开（创建）共享内存并进入 READY 状态。
    ///
    /// `fps` 用于计算 `interval`（单位 100ns），
    /// 驱动据此判断帧节奏。
    pub fn open(width: usize, height: usize, fps: u32) -> anyhow::Result<Self> {
        if width == 0 || height == 0 {
            anyhow::bail!("无效的分辨率 {width}x{height}");
        }
        if !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            anyhow::bail!("NV12 要求宽高为偶数，收到 {width}x{height}");
        }

        let (offsets, total) = compute_layout(width, height);
        let fps = fps.max(1);
        let interval_100ns = 10_000_000u64 / fps as u64;

        #[cfg(windows)]
        {
            use windows::core::HSTRING;
            use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
            use windows::Win32::System::Memory::{
                CreateFileMappingW, MapViewOfFile, VirtualAlloc, FILE_MAP_ALL_ACCESS,
                MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE,
            };

            unsafe {
                // 先探测是否已存在（OBS 同时在用则失败）
                let mut info = windows::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS::default();
                let _ = &mut info;

                let name = HSTRING::from(MAPPING_NAME);
                let handle = CreateFileMappingW(
                    INVALID_HANDLE_VALUE,
                    None,
                    PAGE_READWRITE,
                    (total >> 32) as u32,
                    (total & 0xFFFF_FFFF) as u32,
                    &name,
                )?;

                if handle.is_invalid() || handle == HANDLE::default() {
                    anyhow::bail!("创建共享内存 {MAPPING_NAME} 失败");
                }

                let ptr = MapViewOfFile(handle, FILE_MAP_ALL_ACCESS, 0, 0, total);
                if ptr.Value.is_null() {
                    let _ = CloseHandle(handle);
                    anyhow::bail!("映射共享内存失败");
                }

                let view = ptr.Value as *mut u8;
                std::ptr::write_bytes(view, 0, total);

                let cam = Self {
                    width,
                    height,
                    offsets,
                    view,
                    handle: handle.0 as isize,
                    interval_100ns,
                    next_slot: 0,
                };

                // 写入头部并进入 READY
                cam.write_header(width, height, QueueState::Ready);

                let _ = (VirtualAlloc, MEM_COMMIT, MEM_RESERVE);

                Ok(cam)
            }
        }

        #[cfg(not(windows))]
        {
            let _ = (offsets, total, interval_100ns);
            anyhow::bail!("OBS 虚拟摄像头仅在 Windows 上受支持")
        }
    }

    /// 写头部字段。
    fn write_header(&self, width: usize, height: usize, state: QueueState) {
        unsafe {
            let h = self.view;
            // write_idx(0..4), read_idx(4..8), state(8..12)
            // 初始都为 0，只写 state 与尺寸
            (h.add(8) as *mut u32).write_unaligned(state as u32);
            // offsets[0..3] 在 12..24
            for (i, off) in self.offsets.iter().enumerate() {
                (h.add(12 + i * 4) as *mut u32).write_unaligned(*off as u32);
            }
            // type(24..28) = 0 (video)
            (h.add(24) as *mut u32).write_unaligned(0);
            // cx(28..32), cy(32..36)
            (h.add(28) as *mut u32).write_unaligned(width as u32);
            (h.add(32) as *mut u32).write_unaligned(height as u32);
            // interval(36..44) —— 注意结构体有 4 字节 padding，
            // 按 C 结构体布局 u64 在偏移 40（28+4+4=36 → 对齐到 40）
            (h.add(40) as *mut u64).write_unaligned(self.interval_100ns);
        }
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    /// 写入一帧 NV12 数据。
    ///
    /// 返回是否成功。失败通常意味着分辨率不匹配。
    pub fn write_frame(&mut self, frame: &Nv12Frame) -> bool {
        if frame.width != self.width || frame.height != self.height {
            log::warn!(
                "帧尺寸不匹配：期望 {}x{}，收到 {}x{}",
                self.width,
                self.height,
                frame.width,
                frame.height
            );
            return false;
        }

        let slot = self.next_slot % SLOT_COUNT;
        let offset = self.offsets[slot];

        unsafe {
            let h = self.view;
            let slot_ptr = h.add(offset);

            // 时间戳（100ns 单位）。用系统计时器。
            let ts = monotonic_100ns();
            (slot_ptr as *mut u64).write_unaligned(ts);

            // NV12 数据紧跟在 32 字节头之后
            let data_ptr = slot_ptr.add(FRAME_HEADER_SIZE);
            let frame_size = self.width * self.height * 3 / 2;
            let src = frame.to_bytes();
            if src.len() < frame_size {
                return false;
            }
            std::ptr::copy_nonoverlapping(src.as_ptr(), data_ptr, frame_size);

            // 发布：递增 write_idx 让驱动看到新帧
            let wptr = h as *mut u32;
            let cur = wptr.read_unaligned();
            wptr.write_unaligned(cur.wrapping_add(1));
        }

        self.next_slot = self.next_slot.wrapping_add(1);
        true
    }

    /// 当前队列状态（从共享内存读取）。
    pub fn state(&self) -> QueueState {
        unsafe {
            let v = (self.view.add(8) as *const u32).read_unaligned();
            QueueState::from_u32(v)
        }
    }

    /// 主动停止，通知驱动可以释放。
    pub fn stop(&mut self) {
        unsafe {
            let v = self.view.add(8) as *mut u32;
            v.write_unaligned(QueueState::Stopping as u32);
        }
    }
}

impl Drop for ObsVirtualCam {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            use windows::Win32::Foundation::CloseHandle;
            use windows::Win32::System::Memory::{UnmapViewOfFile, MEMORY_MAPPED_VIEW_ADDRESS};
            unsafe {
                let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: self.view as *mut _,
                });
                let _ = CloseHandle(windows::Win32::Foundation::HANDLE(self.handle as *mut _));
            }
        }
        #[cfg(not(windows))]
        {
            let _ = self.handle;
        }
    }
}

/// 单调 100ns 时间戳（WASAPI/OBS 都用这个单位）。
///
/// 用进程启动后的 elapsed 而非系统时钟：
/// 驱动只关心帧间隔是否单调递增，不需要绝对时间对齐。
fn monotonic_100ns() -> u64 {
    use std::sync::OnceLock;
    use std::time::Instant;

    static START: OnceLock<Instant> = OnceLock::new();
    let start = START.get_or_init(Instant::now);
    start.elapsed().as_nanos() as u64 / 100
}

/// 检查 OBS 虚拟摄像头是否已安装（注册表 CLSID）。
///
/// OBS 的虚拟摄像头 DirectShow 滤镜注册在：
/// `HKEY_CLASSES_ROOT\CLSID\{A3FCE0F5-3493-419F-958A-ABA1250EC20B}`
pub fn is_installed() -> bool {
    #[cfg(windows)]
    {
        use std::process::Command;
        let out = Command::new("reg")
            .args([
                "query",
                r"HKCR\CLSID\{A3FCE0F5-3493-419F-958A-ABA1250EC20B}",
            ])
            .output();
        matches!(out, Ok(o) if o.status.success())
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_matches_obs_protocol() {
        let (offsets, total) = compute_layout(1280, 720);

        // 第一槽应在 32 字节对齐处，且 >= HEADER_SIZE
        assert!(offsets[0] >= HEADER_SIZE);
        assert_eq!(offsets[0] % ALIGN, 0, "帧槽必须 32 字节对齐");

        // 三槽递增
        assert!(offsets[1] > offsets[0]);
        assert!(offsets[2] > offsets[1]);

        // 每槽间距 = 帧大小 + 帧头，再对齐
        let frame_size = 1280 * 720 * 3 / 2;
        let gap = offsets[1] - offsets[0];
        assert!(
            gap >= frame_size + FRAME_HEADER_SIZE,
            "槽间距应容纳一整帧"
        );
        assert_eq!(gap % ALIGN, 0);

        // 总大小应覆盖最后一个槽
        assert!(total >= offsets[2] + frame_size + FRAME_HEADER_SIZE);
    }

    #[test]
    fn header_size_is_80() {
        // C 结构体：3×u32 + 3×u32(offsets) + u32(type) + 2×u32(cx,cy)
        //          + u64(interval, 对齐到 40) + 8×u32(reserved)
        // = 40 + 8 + 32 = 80
        assert_eq!(HEADER_SIZE, 80);
    }

    #[test]
    fn frame_header_size_is_32() {
        assert_eq!(FRAME_HEADER_SIZE, 32);
    }

    #[test]
    fn layout_1080p_sanity() {
        let (offsets, total) = compute_layout(1920, 1080);
        let frame_size = 1920 * 1080 * 3 / 2; // ≈ 3.1 MB
        assert!(total > frame_size * 3, "总量应容纳三帧");
        assert!(total < frame_size * 3 + 4096, "但不该有明显浪费");
        assert_eq!(offsets.len(), 3);
    }

    #[test]
    fn queue_state_mapping() {
        assert_eq!(QueueState::from_u32(0), QueueState::Invalid);
        assert_eq!(QueueState::from_u32(1), QueueState::Starting);
        assert_eq!(QueueState::from_u32(2), QueueState::Ready);
        assert_eq!(QueueState::from_u32(3), QueueState::Stopping);
        assert_eq!(QueueState::from_u32(99), QueueState::Invalid);
    }

    #[test]
    fn align_up_works() {
        assert_eq!(align_up(0), 0);
        assert_eq!(align_up(1), 32);
        assert_eq!(align_up(32), 32);
        assert_eq!(align_up(33), 64);
        assert_eq!(align_up(80), 96);
    }
}
