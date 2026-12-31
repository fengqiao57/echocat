// ============================================================
// 进程级回环采集（彻底消除回声）
// ============================================================
//
// # 为什么需要它
//
// 普通回环采集（`AUDCLNT_STREAMFLAGS_LOOPBACK`）采的是**整个播放设备的混音输出**。
//
// 而我们的上行链路会把手机麦克风的声音写进 `CABLE Input`，
// 如果默认播放设备恰好是 CABLE（或其它虚拟声卡），普通回环就会把
// 「用户自己刚说的话」采回来再发到手机 —— 用户听到自己的回声。
//
// # 解决方案
//
// Windows 10 2004（build 19041）起提供进程级回环：
// 通过 `ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, ...)`
// 激活一个虚拟音频设备，只采集**除指定进程树以外**所有进程输出到默认播放设备的声音。
//
// 于是：
// - 系统声音（浏览器、播放器、会议软件）无论默认设备是真实声卡还是虚拟声卡，
//   都能采到 -> 用户不插耳机也有声音；
// - LinkCast 自己写进 CABLE 的手机麦克风声音被排除 -> 不会形成回声闭环。
//
// # 踩过的坑（旧实现为什么没声音）
//
// 旧实现是 `GetDefaultAudioEndpoint` + 把 `AUDIOCLIENT_ACTIVATION_PARAMS`
// 当成 `Initialize` 的 AudioSessionGuid 传进去。这是错的：
// 1. 进程回环必须通过 `ActivateAudioInterfaceAsync` 激活，且设备路径是
//    `VAD\Process_Loopback`；
// 2. `Initialize` 的第 7 个参数只接受会话 GUID，不接收激活参数；
// 3. `AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS` 的字段顺序是 `TargetProcessId` 在前，
//    `ProcessLoopbackMode` 在后。
// 结果就是进程回环要么打开失败、要么静默采不到；旧代码再退回
// `open_default()`，遇到虚拟声卡就回采出回声。
//
// # 参考
//
// Microsoft 文档：ApplicationLoopback sample（ActivateAudioInterfaceAsync）

#![cfg(windows)]

use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use windows::core::{implement, Interface, IUnknown};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::StructuredStorage::InitPropVariantFromBuffer;
use windows::Win32::Media::Audio::IActivateAudioInterfaceCompletionHandler_Impl;

use crate::wasapi::ComGuard;
use crate::{AudioError, AudioFormat};

/// 激活结果：`ActivateAudioInterfaceAsync` 是异步的，完成回调在其它线程触发。
struct ActivationState {
    result: Mutex<Option<Result<IUnknown, String>>>,
    done: Condvar,
}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct ActivationHandler {
    state: Arc<ActivationState>,
}

impl IActivateAudioInterfaceCompletionHandler_Impl for ActivationHandler_Impl {
    fn ActivateCompleted(
        &self,
        activateoperation: Option<&IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        let mut hr = windows::core::HRESULT(0);
        let mut iface: Option<IUnknown> = None;

        let outcome = match activateoperation {
            Some(op) => unsafe {
                match op.GetActivateResult(&mut hr, &mut iface) {
                    Ok(()) if hr.is_ok() => iface.ok_or_else(|| "激活结果为空".to_string()),
                    Ok(()) => Err(format!("激活失败: HRESULT 0x{:08X}", hr.0 as u32)),
                    Err(e) => Err(format!("GetActivateResult 失败: {e}")),
                }
            },
            None => Err("激活回调未返回操作对象".to_string()),
        };

        if let Ok(mut slot) = self.state.result.lock() {
            *slot = Some(outcome);
        }
        self.state.done.notify_all();
        Ok(())
    }
}

/// 进程级回环采集器。
///
/// 与 [`super::wasapi::LoopbackCapture`] 用法一致，但只采指定进程树的声音。
pub struct ProcessLoopbackCapture {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    format: AudioFormat,
    /// 保持 COM 初始化直到采集器析构（与接口同线程使用）
    _com: ComGuard,
}

impl ProcessLoopbackCapture {
    /// 采集指定进程（含其子进程）的音频输出。
    pub fn open_for_pid(pid: u32) -> Result<Self, AudioError> {
        Self::open_inner(pid, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE)
    }

    /// 采集**除了**指定进程树之外的所有声音。
    ///
    /// 典型用途：排除 LinkCast 自己（避免把自己的提示音/手机麦克风写入声采进去）。
    pub fn open_excluding(pid: u32) -> Result<Self, AudioError> {
        Self::open_inner(pid, PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE)
    }

    fn open_inner(pid: u32, mode: PROCESS_LOOPBACK_MODE) -> Result<Self, AudioError> {
        // 调用线程可能还没初始化 COM（例如测试线程 / 采集线程）。
        let com = ComGuard::new();
        unsafe {
            // 1. 构造激活参数（正确字段顺序：TargetProcessId 在前）
            let params = AUDIOCLIENT_ACTIVATION_PARAMS {
                ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
                Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                    ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                        TargetProcessId: pid,
                        ProcessLoopbackMode: mode,
                    },
                },
            };

            // 2. 转成 VT_BLOB PROPVARIANT（函数内部会复制一份）
            let pv = InitPropVariantFromBuffer(
                &params as *const _ as *const core::ffi::c_void,
                std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
            )
            .map_err(|e| AudioError::Wasapi(format!("构造进程回环激活参数失败: {e}")))?;

            // 3. 异步激活虚拟设备 VAD\Process_Loopback
            let state = Arc::new(ActivationState {
                result: Mutex::new(None),
                done: Condvar::new(),
            });
            let handler: IActivateAudioInterfaceCompletionHandler = ActivationHandler {
                state: state.clone(),
            }
            .into();

            let _async_op = ActivateAudioInterfaceAsync(
                VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
                &IAudioClient::IID,
                Some(&pv as *const _),
                &handler,
            )
            .map_err(|e| AudioError::Wasapi(format!("ActivateAudioInterfaceAsync 失败: {e}")))?;

            // 4. 等待激活完成（最多 3 秒，避免异常环境卡死采集线程）
            let guard = state
                .result
                .lock()
                .map_err(|_| AudioError::Wasapi("激活状态锁中毒".into()))?;
            let (mut guard, wait) = state
                .done
                .wait_timeout_while(guard, Duration::from_secs(3), |r| r.is_none())
                .map_err(|_| AudioError::Wasapi("等待激活结果失败".into()))?;
            if guard.is_none() || wait.timed_out() {
                return Err(AudioError::Wasapi(
                    "进程回环激活超时（系统不支持或音频服务未响应）".into(),
                ));
            }
            let outcome = guard.take().unwrap();
            drop(guard);

            let unknown = outcome.map_err(AudioError::Wasapi)?;
            let client: IAudioClient = unknown
                .cast()
                .map_err(|e| AudioError::Wasapi(format!("激活结果不是 IAudioClient: {e}")))?;

            let mix = client
                .GetMixFormat()
                .map_err(|e| AudioError::Wasapi(format!("获取混音格式失败: {e}")))?;

            let format = {
                let wfx = &*mix;
                AudioFormat {
                    sample_rate: wfx.nSamplesPerSec,
                    channels: wfx.nChannels as u16,
                    bits_per_sample: wfx.wBitsPerSample,
                }
            };

            // 5. 初始化：回环标志；20ms 缓冲，保持低延迟（系统按 10ms 引擎周期交付数据）
            client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_LOOPBACK,
                    200_000, // 20ms
                    0,
                    mix,
                    None,
                )
                .map_err(|e| {
                    AudioError::Wasapi(format!("初始化进程回环失败（需要 Win10 2004+）: {e}"))
                })?;

            let capture: IAudioCaptureClient = client
                .GetService()
                .map_err(|e| AudioError::Wasapi(format!("获取 IAudioCaptureClient 失败: {e}")))?;

            client
                .Start()
                .map_err(|e| AudioError::Wasapi(format!("启动进程回环采集失败: {e}")))?;

            Ok(Self {
                client,
                capture,
                format,
                _com: com,
            })
        }
    }

    pub fn format(&self) -> AudioFormat {
        self.format
    }

    /// 读取一块数据（与 `LoopbackCapture::read` 一致）。
    pub fn read(&mut self) -> Result<Option<Vec<u8>>, AudioError> {
        unsafe {
            let mut packet_size = self
                .capture
                .GetNextPacketSize()
                .map_err(|e| AudioError::Wasapi(format!("GetNextPacketSize 失败: {e}")))?;

            if packet_size == 0 {
                return Ok(None);
            }

            let mut out: Vec<u8> = Vec::new();

            while packet_size > 0 {
                let mut data: *mut u8 = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;

                self.capture
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, None)
                    .map_err(|e| AudioError::Wasapi(format!("GetBuffer 失败: {e}")))?;

                let bytes_per_frame =
                    (self.format.channels as usize) * (self.format.bits_per_sample as usize / 8);
                let len = frames as usize * bytes_per_frame;

                if !data.is_null() && len > 0 {
                    if flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 {
                        out.resize(out.len() + len, 0);
                    } else {
                        let slice = std::slice::from_raw_parts(data, len);
                        out.extend_from_slice(slice);
                    }
                }

                self.capture
                    .ReleaseBuffer(frames)
                    .map_err(|e| AudioError::Wasapi(format!("ReleaseBuffer 失败: {e}")))?;

                packet_size = self
                    .capture
                    .GetNextPacketSize()
                    .map_err(|e| AudioError::Wasapi(format!("GetNextPacketSize 失败: {e}")))?;
            }

            if out.is_empty() {
                Ok(None)
            } else {
                Ok(Some(out))
            }
        }
    }

    pub fn stop(&self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

impl Drop for ProcessLoopbackCapture {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}
