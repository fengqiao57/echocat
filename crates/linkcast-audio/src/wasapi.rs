//! WASAPI 实现
//!
//! # 两个核心场景
//!
//! 1. **采集系统声音**（需求 A：戴耳机听电脑播放的音频）
//!    - 用 `Render` 端点（扬声器）的 **loopback 模式** 采集
//!    - 注意：是 render 端点而非 capture 端点，这是最反直觉的一点
//!
//! 2. **写入虚拟声卡**（手机麦克风 → PC 麦克风）
//!    - 找 `CABLE Input` 的 render 端点，用 **shared 模式** `IAudioRenderClient` 写入
//!
//! # 线程模型
//!
//! WASAPI 是 COM 接口，非线程安全。每个采集/播放实例必须在**同一个线程**创建与使用。
//! 因此本模块暴露的是「创建后由调用方独占」的对象，
//! 不提供 Send 包装——调用方负责放到专用线程里。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use windows::core::{PCWSTR, PROPVARIANT};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;

use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, DEVICE_STATE_ACTIVE,
    eCapture, eConsole, eRender, EDataFlow, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
    IAudioClient, IAudioCaptureClient, IAudioRenderClient,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED, STGM_READ,
};

use crate::device::{AudioDevice, DeviceInventory, DeviceKind};
use crate::{AudioError, AudioFormat};

/// COM 初始化守卫。确保配对调用 Initialize/Uninitialize。
pub(crate) struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    pub(crate) fn new() -> Self {
        unsafe {
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            // RPC_E_CHANGED_MODE 表示该线程已以其它模式初始化过 COM。
            // 这不是错误，只是我们不该在退出时 Uninitialize。
            let should_uninit = hr.is_ok();
            Self { should_uninit }
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe { CoUninitialize() };
        }
    }
}

fn win_err(context: &str, e: windows::core::Error) -> AudioError {
    AudioError::Wasapi(format!("{context}: {e}"))
}

/// 创建设备枚举器。
fn create_enumerator() -> Result<IMMDeviceEnumerator, AudioError> {
    unsafe {
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .map_err(|e| win_err("创建 MMDeviceEnumerator 失败", e))
    }
}

/// 读取设备的友好名称。
fn device_friendly_name(dev: &IMMDevice) -> Option<String> {
    unsafe {
        let store = dev.OpenPropertyStore(STGM_READ).ok()?;
        let value: PROPVARIANT = store.GetValue(&PKEY_Device_FriendlyName).ok()?;
        let s = value.to_string();
        let trimmed = s.trim().to_string();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        }
    }
}

/// 读取设备 ID。
fn device_id(dev: &IMMDevice) -> Option<String> {
    unsafe {
        let pw = dev.GetId().ok()?;
        if pw.is_null() {
            return None;
        }
        let s = pw.to_string().ok();
        CoTaskMemFree(Some(pw.0 as _));
        s
    }
}

/// 枚举设备（单个方向）。
fn enumerate(flow: EDataFlow, is_capture: bool) -> Vec<AudioDevice> {
    let mut out = Vec::new();
    let Ok(enumr) = create_enumerator() else {
        return out;
    };

    let default_id = unsafe {
        enumr
            .GetDefaultAudioEndpoint(flow, eConsole)
            .ok()
            .and_then(|d| device_id(&d))
    };

    let Ok(collection) = (unsafe { enumr.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) }) else {
        // 0x1 = DEVICE_STATE_ACTIVE
        return out;
    };

    let count = unsafe { collection.GetCount() }.unwrap_or(0);
    for i in 0..count {
        let Ok(dev) = (unsafe { collection.Item(i) }) else {
            continue;
        };
        let Some(name) = device_friendly_name(&dev) else {
            continue;
        };
        let Some(id) = device_id(&dev) else {
            continue;
        };

        out.push(AudioDevice {
            is_default: default_id.as_deref() == Some(id.as_str()),
            kind: crate::device::classify_device(&name, is_capture),
            name,
            id,
            is_active: true,
        });
    }
    out
}

/// 枚举本机全部音频设备，并整理成 LinkCast 需要的清单。
pub fn enumerate_devices() -> Result<DeviceInventory, AudioError> {
    let _com = ComGuard::new();

    let mics = enumerate(eCapture, true);
    let speakers = enumerate(eRender, false);

    let virtual_output = speakers
        .iter()
        .find(|d| d.kind == DeviceKind::VirtualOutput)
        .cloned();
    let virtual_input = mics
        .iter()
        .find(|d| d.kind == DeviceKind::VirtualInput)
        .cloned();

    Ok(DeviceInventory {
        microphones: mics,
        speakers,
        virtual_output,
        virtual_input,
    })
}

/// 按 ID 打开设备并激活 IAudioClient。
fn open_audio_client(
    device_id: &str,
    flow_hint: EDataFlow,
) -> Result<(IAudioClient, AudioFormat), AudioError> {
    let enumr = create_enumerator()?;

    let wide: Vec<u16> = device_id.encode_utf16().chain(std::iter::once(0)).collect();
    let dev = unsafe { enumr.GetDevice(PCWSTR(wide.as_ptr())) }
        .map_err(|e| win_err("打开设备失败", e))?;

    let client: IAudioClient = unsafe { dev.Activate(CLSCTX_ALL, None) }
        .map_err(|e| win_err("激活 IAudioClient 失败", e))?;

    let mix = unsafe { client.GetMixFormat() }
        .map_err(|e| win_err("获取混音格式失败", e))?;

    let format = unsafe {
        let wfx = &*mix;
        let rate = wfx.nSamplesPerSec;
        let ch = wfx.nChannels as u16;
        let bits = wfx.wBitsPerSample;
        AudioFormat {
            sample_rate: rate,
            channels: ch,
            bits_per_sample: bits,
        }
    };

    let _ = flow_hint;
    Ok((client, format))
}

/// 系统声音回环采集器。
///
/// 采集「当前默认扬声器」正在播放的内容。
/// 这是需求 A（戴耳机听电脑声音）的数据源。
pub struct LoopbackCapture {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    format: AudioFormat,
}

// 说明：IAudioClient 是 COM 接口，内部是引用计数的。
// 只要调用方确保同一线程创建与使用即可。这里不实现 Send，
// 强制调用方把它放在专用线程中——这是 WASAPI 的硬性要求。
impl LoopbackCapture {
    /// 直接采集指定的**录音端点**（例如 CABLE Output），不是系统回环。
    pub fn open_by_id(device_id: &str) -> Result<Self, AudioError> {
        Self::open_device(device_id, false, 200_000)
    }

    /// 按设备 ID 打开**指定播放设备的回环采集**。
    ///
    /// 调用方必须传入真实播放设备（`speakers` 里的 render 端点），不能是虚拟声卡；
    /// 与 `open_default` 的区别是不再盲选系统默认设备。
    pub fn open_loopback_by_id(device_id: &str) -> Result<Self, AudioError> {
        // 30ms 缓冲足够吸收 1ms 轮询的调度抖动；回环模式必须带
        // AUDCLNT_STREAMFLAGS_LOOPBACK，否则在 render 端点上会初始化失败。
        Self::open_device(device_id, true, 300_000)
    }

    fn open_device(
        device_id: &str,
        loopback: bool,
        buffer_100ns: i64,
    ) -> Result<Self, AudioError> {
        let _com = ComGuard::new();

        let enumr = create_enumerator()?;
        let wide: Vec<u16> = device_id.encode_utf16().chain(std::iter::once(0)).collect();
        let dev = unsafe { enumr.GetDevice(PCWSTR(wide.as_ptr())) }
            .map_err(|e| win_err("打开设备失败", e))?;

        let client: IAudioClient = unsafe { dev.Activate(CLSCTX_ALL, None) }
            .map_err(|e| win_err("激活 IAudioClient 失败", e))?;

        let mix = unsafe { client.GetMixFormat() }
            .map_err(|e| win_err("获取混音格式失败", e))?;

        let format = unsafe {
            let wfx = &*mix;
            AudioFormat {
                sample_rate: wfx.nSamplesPerSec,
                channels: wfx.nChannels as u16,
                bits_per_sample: wfx.wBitsPerSample,
            }
        };

        let flags = if loopback {
            0x00020000 // AUDCLNT_STREAMFLAGS_LOOPBACK
        } else {
            0
        };
        let init_err = if loopback {
            "初始化设备回环采集失败"
        } else {
            "初始化录音失败"
        };
        unsafe {
            client
                .Initialize(AUDCLNT_SHAREMODE_SHARED, flags, buffer_100ns, 0, mix, None)
                .map_err(|e| win_err(init_err, e))?;
        }

        let capture: IAudioCaptureClient = unsafe { client.GetService() }
            .map_err(|e| win_err("获取 IAudioCaptureClient 失败", e))?;

        unsafe {
            client
                .Start()
                .map_err(|e| win_err("启动采集失败", e))?;
        }

        Ok(Self {
            client,
            capture,
            format,
        })
    }

    /// 打开默认的真实播放设备做回环采集。
    ///
    /// 与旧实现的区别：不会盲选系统默认设备——如果默认设备是 VB-Cable 等虚拟声卡，
    /// 会改选真实播放设备；只有虚拟设备时返回错误，绝不回采虚拟声卡。
    pub fn open_default() -> Result<Self, AudioError> {
        let inv = enumerate_devices()?;
        let real = || {
            inv.speakers
                .iter()
                .filter(|d| !is_virtual_playback_device_name(&d.name))
        };
        let dev = real()
            .find(|d| d.is_default)
            .or_else(|| real().next())
            .ok_or_else(|| AudioError::DeviceNotFound("没有可用的真实播放设备".into()))?;
        Self::open_loopback_by_id(&dev.id)
    }

    pub fn format(&self) -> AudioFormat {
        self.format
    }

    /// 读取一块可用数据。返回 None 表示当前没有新数据。
    ///
    /// 调用方应在循环里反复调用，直到返回 None。
    pub fn read(&mut self) -> Result<Option<Vec<u8>>, AudioError> {
        unsafe {
            let mut packet_size = self
                .capture
                .GetNextPacketSize()
                .map_err(|e| win_err("GetNextPacketSize 失败", e))?;

            if packet_size == 0 {
                return Ok(None);
            }

            // 一次把当前可用的块全部取走：只取一块的话，采集线程偶尔处理慢一点
            // 就会让数据在 50ms 的 WASAPI 缓冲里堆积、丢失采样，时间轴出现空洞
            // （回环回声抵消靠连续帧对齐，丢帧会导致对齐失败）。
            let mut out = Vec::new();
            let mut had_silent = false;
            while packet_size > 0 {
                let mut data: *mut u8 = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;

                self.capture
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, None)
                    .map_err(|e| win_err("GetBuffer 失败", e))?;

                let bytes = frames as usize * self.format.bytes_per_frame();
                if !data.is_null() && bytes > 0 {
                    if flags & 0x2 != 0 {
                        // AUDCLNT_BUFFERFLAGS_SILENT：内容无效，按静音补齐
                        out.resize(out.len() + bytes, 0);
                        had_silent = true;
                    } else {
                        out.extend_from_slice(std::slice::from_raw_parts(data, bytes));
                    }
                }

                self.capture
                    .ReleaseBuffer(frames)
                    .map_err(|e| win_err("ReleaseBuffer 失败", e))?;

                packet_size = self
                    .capture
                    .GetNextPacketSize()
                    .map_err(|e| win_err("GetNextPacketSize 失败", e))?;
            }
            let _ = had_silent;

            Ok(if out.is_empty() { None } else { Some(out) })
        }
    }

    pub fn stop(&self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

impl Drop for LoopbackCapture {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

/// 读取当前系统默认播放设备（不要求真实声卡；可能就是 VB-Cable）。
pub fn default_speaker_device() -> Option<AudioDevice> {
    let _com = ComGuard::new();
    let enumr = create_enumerator().ok()?;
    let dev = unsafe { enumr.GetDefaultAudioEndpoint(eRender, eConsole) }.ok()?;
    let name = device_friendly_name(&dev)?;
    let id = device_id(&dev)?;
    let kind = if AudioDevice::detect_cable_role(&name) == Some(DeviceKind::VirtualOutput)
        || is_virtual_playback_device_name(&name)
    {
        DeviceKind::VirtualOutput
    } else {
        DeviceKind::Speaker
    };
    Some(AudioDevice {
        id,
        name,
        kind,
        is_default: true,
        is_active: true,
    })
}

/// 写入虚拟声卡的播放器。
///
/// 把手机传来的麦克风声音写进 `CABLE Input`，
/// 会议软件从 `CABLE Output` 读到的就是手机麦克风。
pub struct VirtualMicWriter {
    client: IAudioClient,
    render: IAudioRenderClient,
    format: AudioFormat,
    /// 已申请但尚未填充的缓冲区大小（字节）
    buffer_bytes: usize,
    started: Arc<AtomicBool>,
    device_id: String,
    /// 是否把写入的麦克风 PCM 记录为「回声参考」（只有手机上行音频写入端需要）
    record_reference: bool,
}

impl VirtualMicWriter {
    /// 按设备 ID 打开写入端（普通写入，不记录回声参考）。
    pub fn open(device_id: &str) -> Result<Self, AudioError> {
        Self::open_inner(device_id, false)
    }

    /// 打开手机麦克风写入端：额外记录实际写入的 PCM，供虚拟声卡回环时做回声抵消。
    pub fn open_for_mic(device_id: &str) -> Result<Self, AudioError> {
        let writer = Self::open_inner(device_id, true)?;
        crate::echo_ref::reset_mic_reference(device_id);
        Ok(writer)
    }

    fn open_inner(device_id: &str, record_reference: bool) -> Result<Self, AudioError> {
        let _com = ComGuard::new();

        let (client, format) = open_audio_client(device_id, eRender)?;

        let mix = unsafe { client.GetMixFormat() }
            .map_err(|e| win_err("获取混音格式失败", e))?;

        // 共享模式，40ms 缓冲：足够吸收局域网音频抖动，又不给会议软件带来
        // 100ms 的固定缓冲延迟。
        unsafe {
            client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    0,
                    400_000, // 40ms
                    0,
                    mix,
                    None,
                )
                .map_err(|e| win_err("初始化虚拟声卡写入失败", e))?;
        }

        let buffer_bytes = unsafe { client.GetBufferSize() }
            .map_err(|e| win_err("获取缓冲区大小失败", e))? as usize;

        let render: IAudioRenderClient = unsafe { client.GetService() }
            .map_err(|e| win_err("获取 IAudioRenderClient 失败", e))?;

        Ok(Self {
            client,
            render,
            format,
            buffer_bytes,
            started: Arc::new(AtomicBool::new(false)),
            device_id: device_id.to_string(),
            record_reference,
        })
    }

    pub fn format(&self) -> AudioFormat {
        self.format
    }

    /// 当前已在 WASAPI 缓冲中排队、尚未播放的帧数。
    pub fn buffered_frames(&self) -> usize {
        unsafe {
            self.client
                .GetCurrentPadding()
                .map(|p| p as usize)
                .unwrap_or(0)
        }
    }

    /// 设备共享缓冲的总帧数。
    pub fn capacity_frames(&self) -> usize {
        self.buffer_bytes / self.format.bytes_per_frame().max(1)
    }

    /// 写入一块 PCM 数据。
    ///
    /// 返回实际写入的字节数。缓冲区满时只写一部分，调用方应稍后重试剩余部分。
    /// 写入一块 PCM 数据。
    ///
    /// # 输入格式约定
    ///
    /// 输入始终是 **16bit 单声道 48kHz**（与 Opus 解码输出一致）。
    /// 设备实际格式（如 2ch 32bit float）由本函数负责转换。
    ///
    /// # 为什么必须转换而不能直接 memcpy
    ///
    /// VB-Cable 的混音格式通常是 `48000Hz 2ch 32bit float`，
    /// 即每帧 8 字节。而我们送进来的是单声道 i16（每采样 2 字节）。
    /// 直接 memcpy 会把数据错位解释成「2ch f32」，
    /// 结果就是听起来全是噪声或完全静音。
    ///
    /// 返回实际消费的**输入字节数**。
    pub fn write(&mut self, data: &[u8]) -> Result<usize, AudioError> {
        let dev = self.format;
        let dev_channels = dev.channels.max(1) as usize;
        let dev_bpf = dev.bytes_per_frame();
        let is_float = dev.bits_per_sample == 32;

        // 输入是单声道 i16，每个采样 2 字节
        let in_samples = data.len() / 2;
        if in_samples == 0 {
            return Ok(0);
        }

        unsafe {
            let padding = self
                .client
                .GetCurrentPadding()
                .map_err(|e| win_err("GetCurrentPadding 失败", e))? as usize;

            let available_bytes = self.buffer_bytes.saturating_sub(padding);
            if available_bytes == 0 {
                return Ok(0);
            }

            // 设备能容纳多少帧
            let frames_can_write = available_bytes / dev_bpf;
            let frames_to_write = frames_can_write.min(in_samples);

            if frames_to_write == 0 {
                return Ok(0);
            }

            let buf = self
                .render
                .GetBuffer(frames_to_write as u32)
                .map_err(|e| win_err("GetBuffer 失败", e))?;

            // ---- 格式转换：单声道 i16 → 设备格式（多声道 + f32/i32）----
            let out_bytes = frames_to_write * dev_bpf;
            let out_slice = std::slice::from_raw_parts_mut(buf, out_bytes);

            for f in 0..frames_to_write {
                let lo = f * 2;
                let raw = i16::from_le_bytes([data[lo], data[lo + 1]]);
                // i16 → f32，范围 [-1, 1)
                let sample = raw as f32 / 32768.0;

                for ch in 0..dev_channels {
                    let off = f * dev_bpf + ch * (dev_bpf / dev_channels);
                    if is_float {
                        let bytes = sample.to_le_bytes();
                        out_slice[off..off + 4].copy_from_slice(&bytes);
                    } else {
                        let v = (sample * 32767.0) as i16;
                        let bytes = v.to_le_bytes();
                        out_slice[off..off + 2].copy_from_slice(&bytes);
                    }
                }
            }

            self.render
                .ReleaseBuffer(frames_to_write as u32, 0)
                .map_err(|e| win_err("ReleaseBuffer 失败", e))?;

            if self.record_reference && frames_to_write > 0 {
                let mut samples = Vec::with_capacity(frames_to_write);
                for f in 0..frames_to_write {
                    let lo = f * 2;
                    samples.push(i16::from_le_bytes([data[lo], data[lo + 1]]));
                }
                crate::echo_ref::record_mic_samples(&self.device_id, &samples);
            }

            if !self.started.load(Ordering::Relaxed) {
                let _ = self.client.Start();
                self.started.store(true, Ordering::Relaxed);
            }

            // 返回消费的输入字节数
            Ok(frames_to_write * 2)
        }
    }

    pub fn stop(&self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

impl Drop for VirtualMicWriter {
    fn drop(&mut self) {
        if self.record_reference {
            crate::echo_ref::clear_mic_reference(&self.device_id);
        }
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

/// 直接播放到扬声器（「本地播放」模式）。
///
/// 与 [`VirtualMicWriter`] 的区别只在**目标设备**：
///
/// | 用途 | 目标 | 谁来听 |
/// |---|---|---|
/// | 虚拟麦克风 | `CABLE Input` | 会议软件 |
/// | 本地播放 | 默认扬声器/耳机 | 用户自己 |
///
/// 因此直接复用 [`VirtualMicWriter`]：它本质上就是
/// 「往一个 render 端点写 16bit 单声道 PCM」，与设备叫什么无关。
/// 另外这里把缓冲调大（200ms）并自带静音填充，
/// 因为本地播放更怕卡顿爆音，而不那么在乎 10ms 的额外延迟。
pub struct SpeakerPlayer {
    inner: VirtualMicWriter,
}

/// 判断播放设备名是否属于虚拟声卡 / 回环端（VB-Cable、Voicemeeter、ToDesk、Dummy 等）。
///
/// 这些设备是我们写入手机麦克风声音的地方，不能作为系统声音回环采集源，
/// 也尽量不作为本地播放的首选输出。
pub fn is_virtual_playback_device_name(name: &str) -> bool {
    let n = name.to_lowercase();
    n.contains("cable")
        || n.contains("vb-audio")
        || n.contains("vb_audio")
        || n.contains("virtual")
        || n.contains("voicemeeter")
        || n.contains("todesk")
        || n.contains("dummy")
}

impl SpeakerPlayer {
    /// 打开一个用于本地监听的真实播放设备（扬声器/耳机）。
    ///
    /// 优先默认设备（前提是它不是虚拟声卡），其次任意真实播放设备；
    /// 只有实在没有真实设备时才退回默认/虚拟设备，避免本地播放写进
    /// CABLE Input 后用户什么都听不到。
    pub fn open_default() -> Result<Self, AudioError> {
        let inv = enumerate_devices()?;
        let real = || {
            inv.speakers
                .iter()
                .filter(|d| !is_virtual_playback_device_name(&d.name))
        };
        let dev = real()
            .find(|d| d.is_default)
            .or_else(|| real().next())
            .or_else(|| inv.speakers.iter().find(|d| d.is_default))
            .or_else(|| inv.speakers.first())
            .ok_or_else(|| AudioError::DeviceNotFound("没有可用的播放设备".into()))?;

        Ok(Self {
            inner: VirtualMicWriter::open(&dev.id)?,
        })
    }

    /// 按设备 ID 打开。
    pub fn open(device_id: &str) -> Result<Self, AudioError> {
        Ok(Self {
            inner: VirtualMicWriter::open(device_id)?,
        })
    }

    pub fn format(&self) -> AudioFormat {
        self.inner.format()
    }

    pub fn write(&mut self, data: &[u8]) -> Result<usize, AudioError> {
        self.inner.write(data)
    }

    /// 灌入静音，让设备缓冲保持有数据（避免声道反复 Stop/Start 造成咔哒声）。
    pub fn write_silence(&mut self, frames: usize) -> Result<usize, AudioError> {
        let silence = vec![0u8; frames * 2];
        self.inner.write(&silence)
    }

    pub fn stop(&self) {
        self.inner.stop();
    }
}

/// 检查 COM 是否可用（用于启动时的自检）。
pub fn com_available() -> bool {
    let _com = ComGuard::new();
    create_enumerator().is_ok()
}
