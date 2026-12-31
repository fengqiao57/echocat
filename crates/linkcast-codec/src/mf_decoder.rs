//! Media Foundation H.264 解码器
//!
//! # 为什么用 Media Foundation
//!
//! 1. **系统自带**，无需打包 FFmpeg（省 30-50MB）
//! 2. **硬件加速**：走 GPU 解码，CPU 占用极低
//! 3. **零额外依赖**：Windows 8 以后都有
//!
//! # 使用方式（Media Foundation 的固定套路）
//!
//! ```text
//! MFStartup
//!   → 找到 H.264 Decoder MFT
//!   → 设置输入类型（H.264 字节流）
//!   → 设置输出类型（NV12）
//!   → 循环：ProcessInput(压缩数据) / ProcessOutput(解码帧)
//! MFShutdown
//! ```
//!
//! # 关键约束
//!
//! - 必须在**单线程**上创建与使用（COM 要求）
//! - 所有方法必须 `Send`？不——MFT 不是线程安全的，
//!   因此本类型不实现 `Send`，由调用方保证在专用线程中使用

#[cfg(windows)]
pub mod decoder {
    use std::ptr;

    use anyhow::{anyhow, Context, Result};
    
    use windows::Win32::Media::MediaFoundation::{
        eAVEncH264VProfile_Base, IMFMediaBuffer, IMFTransform, MFStartup,
        MFShutdown, MF_E_NO_MORE_TYPES, MF_E_TRANSFORM_NEED_MORE_INPUT,
        MF_E_TRANSFORM_STREAM_CHANGE, MF_MT_FRAME_SIZE, MF_MT_SUBTYPE,        MFVideoFormat_H264, MFVideoFormat_NV12, MF_VERSION, MFT_MESSAGE_COMMAND_DRAIN,
        MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_END_OF_STREAM,
        MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER,
        MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
        MF_TRANSFORM_ASYNC_UNLOCK,
    };
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};



    /// 解出的一帧 NV12 数据。
    pub struct DecodedFrame {
        pub data: Vec<u8>,
        pub width: u32,
        pub height: u32,
    }

    /// Media Foundation 全局初始化守卫。
    ///
    /// MFStartup/MFShutdown 必须配对。用 RAII 保证异常路径也能清理。
    struct MfGuard {
        started: bool,
    }

    impl MfGuard {
        fn new() -> Result<Self> {
            unsafe {
                // 忽略重复初始化错误（多个实例共享进程级 COM）
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED).ok();
                MFStartup(MF_VERSION, 0).context("MFStartup 失败")?;
            }
            Ok(Self { started: true })
        }
    }

    impl Drop for MfGuard {
        fn drop(&mut self) {
            if self.started {
                unsafe {
                    let _ = MFShutdown();
                }
            }
        }
    }

    /// H.264 解码器。
    pub struct H264Decoder {
        transform: IMFTransform,
        output_buffer: Option<IMFMediaBuffer>,
        width: u32,
        height: u32,
        _guard: MfGuard,
        /// 是否已通知 BEGIN_STREAMING
        streaming: bool,
        /// 样本时间戳（100ns 单位），按帧率递增
        next_timestamp_100ns: u64,
    }

    // 解码器必须在同一线程使用，不实现 Send。

    impl H264Decoder {
        /// 创建解码器。
        pub fn new(expected_width: u32, expected_height: u32) -> Result<Self> {
            let guard = MfGuard::new()?;

            // 用 MFTEnumEx 按媒体类型枚举解码器，而非硬编码 CLSID。
            //
            // 硬编码 CLSID 在部分系统上会 REGDB_E_CLASSNOTREG（类未注册）：
            // Windows 的 H.264 解码器 CLSID 并非固定注册在 HKCR，
            // 官方推荐的做法就是按输入类型枚举。
            let transform = Self::find_h264_decoder()?;

            // 部分解码器默认是异步模式，需要解锁才能同步使用
            unsafe {
                if let Ok(attrs) = transform.GetAttributes() {
                    let _ = attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1);
                }
            }

            let mut decoder = Self {
                transform,
                output_buffer: None,
                width: expected_width.max(16),
                height: expected_height.max(16),
                _guard: guard,
                streaming: false,
                next_timestamp_100ns: 0,
            };

            decoder.configure()?;
            Ok(decoder)
        }

        /// 枚举系统中的 H.264 视频解码器并激活第一个可用的。
        fn find_h264_decoder() -> Result<IMFTransform> {
            use windows::Win32::Media::MediaFoundation::{
                MFTEnumEx, MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_ALL,
                MFT_REGISTER_TYPE_INFO, MFMediaType_Video, MFVideoFormat_H264,
            };
            use windows::Win32::System::Com::CoTaskMemFree;

            let input_type = MFT_REGISTER_TYPE_INFO {
                guidMajorType: MFMediaType_Video,
                guidSubtype: MFVideoFormat_H264,
            };

            let mut activates: *mut Option<windows::Win32::Media::MediaFoundation::IMFActivate> =
                std::ptr::null_mut();
            let mut count = 0u32;

            unsafe {
                MFTEnumEx(
                    MFT_CATEGORY_VIDEO_DECODER,
                    MFT_ENUM_FLAG_ALL,
                    Some(&input_type),
                    None,
                    &mut activates,
                    &mut count,
                )
                .context("MFTEnumEx 枚举 H.264 解码器失败")?;
            }

            if activates.is_null() || count == 0 {
                anyhow::bail!(
                    "系统中没有可用的 H.264 解码器。\
                     请确认已安装 Media Feature Pack，或改用带硬件解码的显卡驱动。"
                );
            }

            // 依次尝试激活，用第一个成功的
            let list = unsafe { std::slice::from_raw_parts(activates, count as usize) };
            let mut result = None;
            let mut last_err = None;

            for (i, maybe_act) in list.iter().enumerate() {
                let Some(act) = maybe_act else { continue };
                match unsafe { act.ActivateObject::<IMFTransform>() } {
                    Ok(t) => {
                        log::info!("使用第 {i} 个 H.264 解码器");
                        result = Some(t);
                        break;
                    }
                    Err(e) => {
                        log::debug!("第 {i} 个解码器激活失败: {e}");
                        last_err = Some(e);
                    }
                }
            }

            // 释放枚举结果
            unsafe {
                CoTaskMemFree(Some(activates as *const _));
            }

            result.ok_or_else(|| {
                anyhow!(
                    "所有 H.264 解码器都无法激活: {}",
                    last_err
                        .map(|e| e.to_string())
                        .unwrap_or_else(|| "未知原因".into())
                )
            })
        }

        fn configure(&mut self) -> Result<()> {
            // 设置输入类型：H.264 字节流
            //
            // 解码器需要知道码流的大致帧率与码率才能合理分配缓冲。
            // 不设 FRAME_SIZE（那是输出的事），但要给出码率上限。
            let in_type = unsafe {
                windows::Win32::Media::MediaFoundation::MFCreateMediaType()
                    .context("创建输入类型失败")?
            };
            unsafe {
                in_type.SetGUID(
                    &windows::Win32::Media::MediaFoundation::MF_MT_MAJOR_TYPE,
                    &windows::Win32::Media::MediaFoundation::MFMediaType_Video,
                )?;
                in_type.SetGUID(
                    &windows::Win32::Media::MediaFoundation::MF_MT_SUBTYPE,
                    &MFVideoFormat_H264,
                )?;
                in_type.SetUINT32(
                    &windows::Win32::Media::MediaFoundation::MF_MT_AVG_BITRATE,
                    4_000_000,
                )?;
                // 帧率（30fps），高 32 位分子、低 32 位分母
                in_type.SetUINT64(
                    &windows::Win32::Media::MediaFoundation::MF_MT_FRAME_RATE,
                    (30u64 << 32) | 1u64,
                )?;
                in_type.SetUINT32(
                    &windows::Win32::Media::MediaFoundation::MF_MT_INTERLACE_MODE,
                    2, // Progressive
                )?;

                match self.transform.SetInputType(0, &in_type, 0) {
                    Ok(()) => {}
                    Err(e) => {
                        anyhow::bail!(
                            "设置 H.264 输入类型失败: {e}。\
                             该解码器可能不支持此码流配置。"
                        );
                    }
                }
            }

            // 设置输出类型：NV12
            //
            // 关键：必须先设置 MF_MT_FRAME_SIZE，否则解码器不知道输出多大，
            // 会返回 MF_E_INVALIDMEDIATYPE。宽高打包成 u64（高 32 位 + 低 32 位）。
            let out_type = unsafe {
                windows::Win32::Media::MediaFoundation::MFCreateMediaType()
                    .context("创建输出类型失败")?
            };
            let frame_size = ((self.height as u64) << 32) | (self.width as u64);
            unsafe {
                out_type.SetGUID(
                    &windows::Win32::Media::MediaFoundation::MF_MT_MAJOR_TYPE,
                    &windows::Win32::Media::MediaFoundation::MFMediaType_Video,
                )?;
                out_type.SetGUID(
                    &windows::Win32::Media::MediaFoundation::MF_MT_SUBTYPE,
                    &MFVideoFormat_NV12,
                )?;
                out_type.SetUINT64(
                    &windows::Win32::Media::MediaFoundation::MF_MT_FRAME_SIZE,
                    frame_size,
                )?;
                out_type.SetUINT32(
                    &windows::Win32::Media::MediaFoundation::MF_MT_INTERLACE_MODE,
                    2,
                )?;
                out_type.SetUINT32(
                    &windows::Win32::Media::MediaFoundation::MF_MT_PIXEL_ASPECT_RATIO,
                    1,
                )?;

                match self.transform.SetOutputType(0, &out_type, 0) {
                    Ok(()) => {}
                    Err(e) => {
                        // 有些解码器对输出类型很挑剔，尝试枚举它支持的类型
                        log::warn!("直接设置 NV12 失败（{e}），尝试枚举支持的输出类型");
                        self.try_enumerate_output_types()?;
                    }
                }
            }

            let _ = MF_E_NO_MORE_TYPES;

            // 分配输出缓冲区（解码器不提供样本时必须自己给）
            let stream_info = unsafe { self.transform.GetOutputStreamInfo(0)? };
            let need_allocate = (stream_info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32)) == 0;

            if need_allocate {
                let size = self.width * self.height * 3 / 2;
                let buf = unsafe {
                    windows::Win32::Media::MediaFoundation::MFCreateMemoryBuffer(size)
                        .context("创建输出缓冲区失败")?
                };
                self.output_buffer = Some(buf);
            }

            let _ = MFT_MESSAGE_NOTIFY_START_OF_STREAM;

            Ok(())
        }

        pub fn dimensions(&self) -> (u32, u32) {
            (self.width, self.height)
        }

        /// 枚举解码器支持的输出类型，挑选第一个可用的视频类型。
        ///
        /// 这是 Media Foundation 的标准做法：解码器可能只接受
        /// 特定子类型（如 NV12 / IYUV / YV12）或特定尺寸。
        fn try_enumerate_output_types(&mut self) -> Result<()> {
            use windows::Win32::Media::MediaFoundation::{MF_MT_SUBTYPE, MFVideoFormat_NV12};

            for index in 0..32u32 {
                unsafe {
                    let Ok(t) = self.transform.GetOutputAvailableType(0, index) else {
                        break;
                    };

                    // 只有 NV12 能直接喂给 OBS 虚拟摄像头
                    if let Ok(subtype) = t.GetGUID(&MF_MT_SUBTYPE) {
                        if subtype != MFVideoFormat_NV12 {
                            continue;
                        }
                    } else {
                        continue;
                    }

                    // 补上帧尺寸（部分解码器不填）
                    if t.GetUINT64(&windows::Win32::Media::MediaFoundation::MF_MT_FRAME_SIZE)
                        .is_err()
                    {
                        let frame_size = ((self.height as u64) << 32) | (self.width as u64);
                        let _ = t.SetUINT64(
                            &windows::Win32::Media::MediaFoundation::MF_MT_FRAME_SIZE,
                            frame_size,
                        );
                    }

                    if self.transform.SetOutputType(0, &t, 0).is_ok() {
                        log::info!("使用枚举到的输出类型 index={index}");
                        return Ok(());
                    }
                }
            }

            anyhow::bail!(
                "解码器不支持 NV12 输出。\
                 这通常意味着显卡驱动缺少硬件解码支持，或系统缺少 Media Feature Pack。"
            )
        }

        /// 喂入一块 H.264 数据。
        ///
        /// 数据应为 Annex-B 格式，且**关键帧应附带 SPS/PPS**。
        pub fn feed(&mut self, data: &[u8]) -> Result<()> {
            if data.is_empty() {
                return Ok(());
            }

            if !self.streaming {
                unsafe {
                    self.transform
                        .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
                    self.transform
                        .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
                }
                self.streaming = true;
            }

            let sample = unsafe {
                let sample = windows::Win32::Media::MediaFoundation::MFCreateSample()
                    .context("创建样本失败")?;
                let buffer =
                    windows::Win32::Media::MediaFoundation::MFCreateMemoryBuffer(data.len() as u32)
                        .context("创建输入缓冲区失败")?;

                let mut ptr: *mut u8 = ptr::null_mut();
                let mut max_len = 0u32;
                buffer.Lock(&mut ptr, None, Some(&mut max_len))?;
                std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
                buffer.Unlock()?;
                buffer.SetCurrentLength(data.len() as u32)?;

                sample.AddBuffer(&buffer)?;
                // 时间戳按 33ms 递增（30fps）。
                // 不设时间戳时部分 MFT 会拒绝处理或永不输出。
                sample.SetSampleTime(self.next_timestamp_100ns as i64)?;
                sample.SetSampleDuration(333_333)?;
                self.next_timestamp_100ns += 333_333;
                sample
            };

            unsafe {
                match self.transform.ProcessInput(0, &sample, 0) {
                    Ok(()) => {}
                    Err(e) => {
                        // MFT 内部缓冲满时会拒绝输入，不是致命错误；
                        // 调用方应先 receive() 取空再重试。
                        log::trace!("ProcessInput 返回（可能缓冲满）: {e}");
                    }
                }
            }

            Ok(())
        }

        /// 取出一帧已解码的数据。
        ///
        /// 返回 None 表示需要更多输入数据。
        pub fn receive(&mut self) -> Result<Option<DecodedFrame>> {
            // MF_E_TRANSFORM_STREAM_CHANGE 是正常流程：
            // 解码器解析到 SPS 后会发现真实分辨率与预设不同，
            // 要求重新协商输出类型。此时应重新设置类型后继续取帧。
            for _attempt in 0..3 {
                let mut out_buf = MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: std::mem::ManuallyDrop::new(None),
                    dwStatus: 0,
                    pEvents: std::mem::ManuallyDrop::new(None),
                };

                unsafe {
                    let mut status = 0u32;
                    let outs = std::slice::from_mut(&mut out_buf);
                    let result = self.transform.ProcessOutput(0, outs, &mut status);

                    match result {
                        Ok(()) => {}
                        Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                            log::trace!(">>> NEED_MORE_INPUT");
                            return Ok(None);
                        }
                        Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                            log::warn!(">>> 收到 STREAM_CHANGE，开始重新协商");
                            self.renegotiate_output()?;
                            continue;
                        }
                        Err(e) => {
                            return Err(anyhow!("ProcessOutput 失败: {e}"));
                        }
                    }

                    let Some(sample) = out_buf.pSample.take() else {
                        return Ok(None);
                    };

                    let buffer: IMFMediaBuffer = sample
                        .ConvertToContiguousBuffer()
                        .context("转换为连续缓冲区失败")?;

                    let mut ptr: *mut u8 = ptr::null_mut();
                    let mut current_len = 0u32;
                    buffer.Lock(&mut ptr, None, Some(&mut current_len))?;

                    let expected = self.width as usize * self.height as usize * 3 / 2;
                    let len = (current_len as usize).min(expected);

                    let mut data = Vec::with_capacity(len);
                    if !ptr.is_null() && len > 0 {
                        data.extend_from_slice(std::slice::from_raw_parts(ptr, len));
                    }
                    buffer.Unlock()?;

                    return Ok(Some(DecodedFrame {
                        data,
                        width: self.width,
                        height: self.height,
                    }));
                }
            }

            Ok(None)
        }

        /// 流变更后重新设置输出类型，并更新真实分辨率。
        ///
        /// 注意：MF 要求流变更后**重新设置输入类型**，
        /// 否则后续 ProcessOutput 会返回 MF_E_TRANSFORM_TYPE_NOT_SET (0xC00D6D72)。
        fn renegotiate_output(&mut self) -> Result<()> {
            unsafe {
                // 先重新设置输入类型（用当前已保存的配置）
                let in_type = windows::Win32::Media::MediaFoundation::MFCreateMediaType()
                    .context("创建输入类型失败")?;
                in_type.SetGUID(
                    &windows::Win32::Media::MediaFoundation::MF_MT_MAJOR_TYPE,
                    &windows::Win32::Media::MediaFoundation::MFMediaType_Video,
                )?;
                in_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
                in_type.SetUINT32(
                    &windows::Win32::Media::MediaFoundation::MF_MT_AVG_BITRATE,
                    4_000_000,
                )?;
                in_type.SetUINT64(
                    &windows::Win32::Media::MediaFoundation::MF_MT_FRAME_RATE,
                    (30u64 << 32) | 1u64,
                )?;
                let _ = self.transform.SetInputType(0, &in_type, 0);

                // 再枚举并设置新的输出类型
                for index in 0..32u32 {
                    let Ok(t) = self.transform.GetOutputAvailableType(0, index) else {
                        break;
                    };

                    let Ok(subtype) = t.GetGUID(&MF_MT_SUBTYPE) else {
                        continue;
                    };
                    if subtype != MFVideoFormat_NV12 {
                        continue;
                    }

                    if let Ok(fs) = t.GetUINT64(&MF_MT_FRAME_SIZE) {
                        let w = (fs >> 32) as u32;
                        let h = (fs & 0xFFFF_FFFF) as u32;
                        if w > 0 && h > 0 && (w != self.width || h != self.height) {
                            log::info!(
                                "解码分辨率更新: {}x{} → {}x{}",
                                self.width,
                                self.height,
                                w,
                                h
                            );
                            self.width = w;
                            self.height = h;
                        }
                    }

                    if self.transform.SetOutputType(0, &t, 0).is_ok() {
                        return Ok(());
                    }
                }
            }
            anyhow::bail!("流变更后无法重新设置 NV12 输出类型")
        }

        /// 排空内部缓冲（会话结束时调用）。
        pub fn drain(&mut self) -> Result<()> {
            if !self.streaming {
                return Ok(());
            }
            unsafe {
                let _ = self
                    .transform
                    .ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
                let _ = self
                    .transform
                    .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            }
            self.streaming = false;
            Ok(())
        }
    }

    // 供 configure 使用的私有 constant（MF_TRANSFORM_ASYNC_UNLOCK 是 GUID）
    
    

    const _: () = {
        // 确保 eAVEncH264VProfile_Base 被引用（避免未使用告警）
        let _ = eAVEncH264VProfile_Base;
    };
}
