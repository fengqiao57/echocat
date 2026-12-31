//! 把「我们写进虚拟声卡的手机麦克风」从系统回环里精确减掉。
//!
//! # 为什么需要
//!
//! Windows 10（build 19044 及更早）不支持进程级回环，而很多用户的默认播放设备
//! 就是 VB-Cable 的 `CABLE Input`（尤其是电脑没有接耳机/音箱时）。此时系统声音
//! 和我们写进去的手机麦克风会混在同一个端点里：
//!
//! - 不回采虚拟声卡 -> 用户听不到电脑声音；
//! - 直接回采 -> 手机麦克风被采回来发回手机，听到自己的回声。
//!
//! 但这两路信号里，手机麦克风这一路是我们自己写进去的，内容完全已知。
//! 只要按帧对齐后从回环采样里减掉它，剩下的就是纯系统声音。
//!
//! # 做法
//!
//! - `VirtualMicWriter::open_for_mic` 写入的每一帧单声道 PCM 都记录到全局环形缓冲；
//! - `MicEchoCanceller` 在回环线程里用归一化互相关找到「写入 -> 回环」的整数帧延迟，
//!   然后按 `y[n] - ref[n - lag]` 逐通道相减；
//! - 延迟用互相关持续跟踪；手机麦克风静音时参考为 0，不做减法；
//! - 只有回环设备和录制参考的设备是同一个（如都是 `CABLE Input`）时才启用；
//! - **安全兜底**：如果参考流正在发声但还没锁定延迟，或相减后残余仍与参考明显相关，
//!   就把这一块回环数据静音（宁可短暂没声音也不把回声送回去）。
//!
//! 实测（48kHz / 2ch / f32 的 VB-Cable）：线性增益为 1.000，延迟稳定；
//! 只有手机麦克风时回环采样可被完全抵消，同时系统声音完整保留。

#![cfg(windows)]

use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};

use crate::AudioFormat;

/// 手机麦克风参考流的采样率（与 `VirtualMicWriter` 输入一致）。
pub const REF_RATE: usize = 48_000;
/// 参考环形缓冲时长（秒）：覆盖最坏网络延迟 + 回环延迟。
const RING_CAP: usize = REF_RATE * 4;
/// 用于延迟估计的回环历史长度。
const HIST_CAP: usize = 8192;
/// 一次互相关搜索使用的窗口长度（约 16ms，足够跨过语音基音周期）。
const CORR_WIN: usize = 768;
/// 判断参考流「正在发声」的 RMS 阈值（约 -53 dBFS）。
const ACTIVE_RMS: f32 = 0.0015;
/// 判断参考流最近是否活跃的观察窗口（约 100ms）。
const ACTIVE_WINDOW: usize = REF_RATE / 10;

struct RefState {
    device_id: String,
    ring: Vec<i16>,
    written: u64,
}

static REF: OnceLock<Mutex<Option<RefState>>> = OnceLock::new();

fn ref_lock() -> &'static Mutex<Option<RefState>> {
    REF.get_or_init(|| Mutex::new(None))
}

/// 开始一次会话时重置参考流（由 `VirtualMicWriter::open_for_mic` 调用）。
pub fn reset_mic_reference(device_id: &str) {
    if let Ok(mut g) = ref_lock().lock() {
        *g = Some(RefState {
            device_id: device_id.to_string(),
            ring: vec![0i16; RING_CAP],
            written: 0,
        });
    }
}

/// 会话结束/写入器关闭时清空参考流。
pub fn clear_mic_reference(device_id: &str) {
    if let Ok(mut g) = ref_lock().lock() {
        let matches = g
            .as_ref()
            .map(|s| s.device_id == device_id)
            .unwrap_or(false);
        if matches {
            *g = None;
        }
    }
}

/// 记录写入虚拟声卡的手机麦克风 PCM（16bit 单声道 48kHz，已实际被设备消费的部分）。
pub fn record_mic_samples(device_id: &str, samples: &[i16]) {
    let Ok(mut g) = ref_lock().lock() else {
        return;
    };
    let Some(st) = g.as_mut() else {
        return;
    };
    if st.device_id != device_id {
        return;
    }
    let cap = st.ring.len();
    for &s in samples {
        let idx = (st.written as usize) % cap;
        st.ring[idx] = s;
        st.written += 1;
    }
}

/// 当前参考流是否属于指定回环设备。
pub fn reference_device_matches(device_id: &str) -> bool {
    ref_lock()
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|s| s.device_id == device_id))
        .unwrap_or(false)
}

/// 最近 `max_samples` 个参考采样的 RMS（范围 [-1, 1)）。
fn reference_rms_recent(device_id: &str, max_samples: usize) -> f32 {
    let Ok(g) = ref_lock().lock() else {
        return 0.0;
    };
    let Some(st) = g.as_ref() else {
        return 0.0;
    };
    if st.device_id != device_id || st.written == 0 {
        return 0.0;
    }
    let cap = st.ring.len();
    let len = (st.written as usize).min(max_samples).min(cap);
    if len == 0 {
        return 0.0;
    }
    let start = st.written - len as u64;
    let mut sum = 0.0f64;
    for i in 0..len {
        let idx = ((start as usize) + i) % cap;
        let v = st.ring[idx] as f64 / 32768.0;
        sum += v * v;
    }
    (sum / len as f64).sqrt() as f32
}

/// 取最近 `max_len` 个参考采样（转换为 f32，范围 [-1, 1)），返回 (结束绝对序号, 采样)。
fn reference_snapshot(device_id: &str, max_len: usize) -> Option<(u64, Vec<f32>)> {
    let g = ref_lock().lock().ok()?;
    let st = g.as_ref()?;
    if st.device_id != device_id || st.written == 0 {
        return None;
    }
    let cap = st.ring.len();
    let len = (st.written as usize).min(max_len).min(cap);
    if len == 0 {
        return None;
    }
    let start = st.written - len as u64;
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        let idx = ((start as usize) + i) % cap;
        out.push(st.ring[idx] as f32 / 32768.0);
    }
    Some((st.written, out))
}

/// 取绝对序号 `[start, start+len)` 的参考采样；不在参考流范围内的填 0。
/// 设备不匹配或没有参考流时返回 None。
fn read_reference(device_id: &str, start: i64, len: usize) -> Option<Vec<i16>> {
    let g = ref_lock().lock().ok()?;
    let st = g.as_ref()?;
    if st.device_id != device_id {
        return None;
    }
    let mut out = vec![0i16; len];
    for (i, slot) in out.iter_mut().enumerate() {
        let idx = start + i as i64;
        if idx < 0 {
            continue;
        }
        let idx = idx as u64;
        if idx >= st.written {
            continue;
        }
        if st.written - idx > RING_CAP as u64 {
            continue;
        }
        *slot = st.ring[(idx as usize) % RING_CAP];
    }
    Some(out)
}

/// 从回环原始数据里减掉我们写入虚拟声卡的手机麦克风。
pub struct MicEchoCanceller {
    capture_device_id: String,
    format: AudioFormat,
    supported: bool,
    /// 已经处理过的回环帧数（绝对序号，从 0 开始）。
    frames: u64,
    /// 当前估计的延迟：`lag = 回环帧序号 - 参考采样序号`（可为负）。
    lag: Option<i64>,
    /// 上次成功锁定的延迟；本地跟踪失败后重新全局搜索时优先回到它附近，
    /// 避免语音基音周期导致的错误对齐。
    last_good_lag: Option<i64>,
    /// 估计的线性增益（正常为 1.0）。
    gain: f32,
    last_track_frame: u64,
    /// 减法之前的回环单声道历史，用于互相关。
    hist: VecDeque<f32>,
}

impl MicEchoCanceller {
    pub fn new(capture_device_id: &str, format: AudioFormat) -> Self {
        let supported = format.sample_rate as usize == REF_RATE
            && format.channels >= 1
            && matches!(format.bits_per_sample, 16 | 32);
        Self {
            capture_device_id: capture_device_id.to_string(),
            format,
            supported,
            frames: 0,
            lag: None,
            last_good_lag: None,
            gain: 1.0,
            last_track_frame: 0,
            hist: VecDeque::with_capacity(HIST_CAP + 1024),
        }
    }

    /// 当前是否已经锁定延迟（供测试/诊断）。
    pub fn locked_lag(&self) -> Option<i64> {
        self.lag
    }

    /// 当前估计增益（供测试/诊断）。
    pub fn gain(&self) -> f32 {
        self.gain
    }

    fn reset_alignment(&mut self) {
        self.frames = 0;
        self.last_track_frame = 0;
        self.lag = None;
        self.last_good_lag = None;
        self.gain = 1.0;
        self.hist.clear();
    }

    /// 原地处理一块回环数据（格式与 `LoopbackCapture::format()` 一致）。
    ///
    /// 返回 `true` 表示 `raw` 已经可以安全发送；
    /// 返回 `false` 表示当前无法可靠消除回声，`raw` 已被清零（调用方照常发送静音即可）。
    pub fn process(&mut self, raw: &mut [u8]) -> bool {
        let fmt = self.format;
        let ch = fmt.channels.max(1) as usize;
        let sample_bytes = (fmt.bits_per_sample / 8) as usize;
        if sample_bytes == 0 {
            return true;
        }
        let bpf = ch * sample_bytes;
        let frames = raw.len() / bpf;
        if frames == 0 {
            return true;
        }

        // 参考设备不匹配：麦克风没有写进这个回环设备，不会产生自回声。
        if !reference_device_matches(&self.capture_device_id) {
            self.reset_alignment();
            return true;
        }

        // 不支持的混音格式（VB-Cable 固定 48k f32，一般不会发生）：
        // 无法相减时，只要参考正在发声就把回环静音，防止回声。
        if !self.supported {
            if reference_rms_recent(&self.capture_device_id, ACTIVE_WINDOW) > ACTIVE_RMS {
                raw.fill(0);
                return false;
            }
            return true;
        }

        // 1. 记录减法之前的回环单声道值（取第一声道），用于互相关
        for f in 0..frames {
            let off = f * bpf;
            let y = if fmt.bits_per_sample == 32 {
                f32::from_le_bytes([raw[off], raw[off + 1], raw[off + 2], raw[off + 3]])
            } else {
                i16::from_le_bytes([raw[off], raw[off + 1]]) as f32 / 32768.0
            };
            self.hist.push_back(y);
        }
        while self.hist.len() > HIST_CAP {
            self.hist.pop_front();
        }

        let frame_start = self.frames;
        self.frames += frames as u64;

        // 2. 需要时更新延迟估计
        let tracking = self.lag.is_some();
        let interval = if tracking { 2400 } else { 480 };
        if self.frames.saturating_sub(self.last_track_frame) >= interval {
            self.last_track_frame = self.frames;
            self.track();
        }

        // 4. 用当前块本身把延迟做 ±8 帧微调（写入缓冲占用的小幅漂移会在这里被吸收）
        let Some(mut lag) = self.lag else {
            if reference_rms_recent(&self.capture_device_id, ACTIVE_WINDOW) > ACTIVE_RMS {
                raw.fill(0);
                return false;
            }
            return true;
        };
        if let Some((delta, _corr)) = self.align_chunk(raw, frames, frame_start, lag, fmt) {
            lag += delta;
            self.lag = Some(lag);
            self.last_good_lag = Some(lag);
        }

        // 5. 按当前延迟减掉自己的参考信号，并校验残余是否仍与参考相关
        //    多取前后 4 个采样，用于检查残余是否与参考在任一邻近延迟上相关。
        const VALID_SHIFT: usize = 4;
        let ref_start = frame_start as i64 - lag - VALID_SHIFT as i64;
        let Some(refs_ext) =
            read_reference(&self.capture_device_id, ref_start, frames + 2 * VALID_SHIFT)
        else {
            self.lag = None;
            raw.fill(0);
            return false;
        };

        let ref_energy: f64 = (0..frames)
            .map(|f| {
                let r = refs_ext[VALID_SHIFT + f] as f64 / 32768.0;
                r * r
            })
            .sum();
        let mut out_ch = vec![0.0f32; frames];

        for f in 0..frames {
            let ref_f = refs_ext[VALID_SHIFT + f] as f32 / 32768.0;
            let mut first_out = 0.0f32;
            for c in 0..ch {
                let off = f * bpf + c * sample_bytes;
                if fmt.bits_per_sample == 32 {
                    let y = f32::from_le_bytes([raw[off], raw[off + 1], raw[off + 2], raw[off + 3]]);
                    let out = (y - ref_f).clamp(-1.0, 1.0);
                    if c == 0 {
                        first_out = out;
                    }
                    raw[off..off + 4].copy_from_slice(&out.to_le_bytes());
                } else {
                    let y = i16::from_le_bytes([raw[off], raw[off + 1]]) as i32;
                    let out = ((y as f32) - ref_f * 32767.0)
                        .round()
                        .clamp(-32768.0, 32767.0) as i16;
                    if c == 0 {
                        first_out = out as f32 / 32768.0;
                    }
                    raw[off..off + 2].copy_from_slice(&out.to_le_bytes());
                }
            }
            out_ch[f] = first_out;
        }

        // 参考正在发声时，正确的减法会让残余（系统声音）与参考不相关；
        // 如果残余在任一邻近延迟上仍明显与参考相关，说明相减不干净，
        // 宁可静音也不能把残余回声发出去。
        let out_energy: f64 = out_ch.iter().map(|x| (*x as f64) * (*x as f64)).sum();
        let ref_active = ref_energy > frames as f64 * (ACTIVE_RMS as f64) * (ACTIVE_RMS as f64);
        if ref_active && out_energy > 1e-12 {
            let mut max_corr = 0.0f32;
            for shift in 0..=(2 * VALID_SHIFT) {
                let mut dot = 0.0f64;
                let mut re = 0.0f64;
                for (i, &o) in out_ch.iter().enumerate() {
                    let r = refs_ext[shift + i] as f64;
                    dot += (o as f64) * r;
                    re += r * r;
                }
                if re > 1e-9 {
                    let corr = (dot.abs() / (out_energy * re).sqrt()) as f32;
                    if corr > max_corr {
                        max_corr = corr;
                    }
                }
            }
            if max_corr > 0.20 {
                self.lag = None;
                raw.fill(0);
                return false;
            }
        }

        true
    }

    /// 在当前块上做 ±8 帧的局部对齐，返回 (最佳延迟偏移, 相关系数)。
    /// 参考静音或相关度太低时返回 None。
    fn align_chunk(
        &self,
        raw: &[u8],
        frames: usize,
        frame_start: u64,
        lag: i64,
        fmt: AudioFormat,
    ) -> Option<(i64, f32)> {
        const ALIGN_DELTA: i64 = 8;
        let ch = fmt.channels.max(1) as usize;
        let sample_bytes = (fmt.bits_per_sample / 8) as usize;
        let bpf = ch * sample_bytes;
        let mut cap = Vec::with_capacity(frames);
        for f in 0..frames {
            let off = f * bpf;
            let y = if fmt.bits_per_sample == 32 {
                f32::from_le_bytes([raw[off], raw[off + 1], raw[off + 2], raw[off + 3]])
            } else {
                i16::from_le_bytes([raw[off], raw[off + 1]]) as f32 / 32768.0
            };
            cap.push(y);
        }
        let cap_energy: f32 = cap.iter().map(|x| x * x).sum();
        if cap_energy < 1e-5 {
            return None;
        }
        let ref_start = frame_start as i64 - lag - ALIGN_DELTA;
        let total = frames + (2 * ALIGN_DELTA) as usize;
        let refs = read_reference(&self.capture_device_id, ref_start, total)?;
        let mut best_delta = 0i64;
        let mut best_corr = 0.0f32;
        for d in -ALIGN_DELTA..=ALIGN_DELTA {
            let off = (ALIGN_DELTA - d) as usize;
            let mut dot = 0.0f32;
            let mut re = 0.0f32;
            for i in 0..frames {
                let r = refs[off + i] as f32 / 32768.0;
                dot += cap[i] * r;
                re += r * r;
            }
            if re < 1e-7 {
                continue;
            }
            let corr = dot / (cap_energy * re).sqrt();
            if corr > best_corr {
                best_corr = corr;
                best_delta = d;
            }
        }
        if best_corr >= 0.25 {
            Some((best_delta, best_corr))
        } else {
            None
        }
    }

    /// 用归一化互相关估计/跟踪延迟与增益。
    fn track(&mut self) {
        if self.hist.len() < CORR_WIN {
            return;
        }
        // 只取最近 1 秒参考，限制单次开销
        let Some((snap_end, snap)) = reference_snapshot(&self.capture_device_id, REF_RATE) else {
            return;
        };
        if snap.len() < CORR_WIN {
            return;
        }
        let snap_energy: f32 = snap.iter().map(|x| x * x).sum();
        // 参考流几乎静音（没人说话）时无需校准
        if snap_energy < 0.02 {
            return;
        }

        let cap_win: Vec<f32> = self
            .hist
            .iter()
            .skip(self.hist.len() - CORR_WIN)
            .copied()
            .collect();
        let cap_energy: f32 = cap_win.iter().map(|x| x * x).sum();
        if cap_energy < 1e-4 {
            return;
        }

        let snap_start = snap_end as i64 - snap.len() as i64;
        let cap_end = self.frames as i64;
        let tracking = self.lag.is_some();

        // 粗搜：把回环窗口和参考都按 4 个采样取平均（低通），
        // 这样即使真实延迟不是 4 的倍数，峰值也不会在步长 4 的粗搜中被跳过。
        const BLK: usize = 4;
        const NB: usize = CORR_WIN / BLK;
        let cap_ds: Vec<f32> = (0..NB)
            .map(|j| {
                let s: f32 = cap_win[j * BLK..j * BLK + BLK].iter().sum();
                s / BLK as f32
            })
            .collect();
        let cap_ds_energy: f32 = cap_ds.iter().map(|x| x * x).sum();
        if cap_ds_energy < 1e-5 {
            return;
        }
        let mut snap_pref: Vec<f64> = Vec::with_capacity(snap.len() + 1);
        snap_pref.push(0.0);
        let mut acc = 0.0f64;
        for x in &snap {
            acc += *x as f64;
            snap_pref.push(acc);
        }

        // 全采样率精确评估（用于粗搜后的局部精修）
        let eval_full = |lag: i64| -> Option<(f32, f32)> {
            let ref_start = cap_end - CORR_WIN as i64 - lag;
            let rel = ref_start - snap_start;
            if rel < 0 || (rel as usize) + CORR_WIN > snap.len() {
                return None;
            }
            let s = &snap[rel as usize..rel as usize + CORR_WIN];
            let mut dot = 0.0f32;
            let mut re = 0.0f32;
            for i in 0..CORR_WIN {
                let r = s[i];
                dot += cap_win[i] * r;
                re += r * r;
            }
            if re < 1e-6 {
                return None;
            }
            let corr = dot / (cap_energy * re).sqrt();
            Some((corr, dot / re))
        };

        // 块平均评估（用于步长 4 粗搜）
        let eval_coarse = |lag: i64| -> Option<f32> {
            let ref_start = cap_end - CORR_WIN as i64 - lag;
            let rel = ref_start - snap_start;
            if rel < 0 || (rel as usize) + CORR_WIN > snap.len() {
                return None;
            }
            let rel = rel as usize;
            let mut dot = 0.0f64;
            let mut re = 0.0f64;
            for j in 0..NB {
                let start = rel + j * BLK;
                let s = (snap_pref[start + BLK] - snap_pref[start]) / BLK as f64;
                dot += cap_ds[j] as f64 * s;
                re += s * s;
            }
            if re < 1e-9 {
                return None;
            }
            let corr = (dot / ((cap_ds_energy as f64) * re).sqrt()) as f32;
            Some(corr)
        };

        // 步长 4 粗搜 → 在最佳粗位置 ±8 帧内全采样率精修
        let scan = |lo: i64, hi: i64| -> (f32, i64, f32) {
            let mut best_corr = 0.0f32;
            let mut coarse_lag = lo;
            let mut lag = lo;
            while lag <= hi {
                if let Some(corr) = eval_coarse(lag) {
                    if corr > best_corr {
                        best_corr = corr;
                        coarse_lag = lag;
                    }
                }
                lag += BLK as i64;
            }
            if best_corr <= 0.0 {
                return (0.0, coarse_lag, 1.0);
            }
            let mut fine_corr = 0.0f32;
            let mut fine_lag = coarse_lag;
            let mut fine_gain = 1.0f32;
            for l in (coarse_lag - 8)..=(coarse_lag + 8) {
                if let Some((corr, gain)) = eval_full(l) {
                    if corr > fine_corr {
                        fine_corr = corr;
                        fine_lag = l;
                        fine_gain = gain;
                    }
                }
            }
            (fine_corr, fine_lag, fine_gain)
        };

        // 本地跟踪限制在 ±25ms，避免被语音基音周期带偏；
        // 首次锁定 / 重新锁定时围绕时间中心搜索约 300ms。
        let (best_corr, best_lag, _) = if let Some(old) = self.lag {
            scan(old - 1200, old + 1200)
        } else if let Some(hint) = self.last_good_lag {
            let (c, l, g) = scan(hint - 3000, hint + 3000);
            if c >= 0.55 {
                (c, l, g)
            } else {
                let center = cap_end - snap_end as i64;
                scan(center - 1200, center + 14400)
            }
        } else {
            let center = cap_end - snap_end as i64;
            scan(center - 1200, center + 14400)
        };

        // 相关系数阈值区分真实对齐与随机峰值（没有麦克风/还没传播到回环时，
        // 随机相关通常只有 0.1~0.2）。
        let accept = best_corr >= 0.35;
        // 线性增益恒为 1.000：写入时是 i16/32768 → f32，VB-Cable 混音原样相加，
        // 实测也是精确的 1.000。不要用漂移窗口里的相关值去估增益，
        // 否则会把增益估小（如 0.9）导致每块都少减 10%，留下残余回声。
        self.gain = 1.0;
        if accept {
            self.lag = Some(best_lag);
            self.last_good_lag = Some(best_lag);
        } else if tracking {
            // 原来锁定了但现在对不上（延迟漂移出范围或参考变了）：放弃，下次重新锁定
            self.lag = None;
        }
    }
}

