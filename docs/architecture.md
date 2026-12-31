# 架构设计

## 1. 目标与约束

| 项 | 要求 |
|---|---|
| 功能 | 手机同时充当电脑的摄像头、麦克风、扬声器 |
| 网络 | 纯局域网，完全离线，不依赖任何服务器 |
| 延迟 | 目标 40ms（1080p30，5GHz Wi-Fi） |
| 体积 | Windows ≤ 10MB，APK ≤ 8MB |
| 成本 | 不产生任何开发以外的支出（含驱动签名） |
| 形态 | 完全开源，作为引流产品 |

## 2. 关键决策

### 决策一：复用已签名的虚拟设备，不自研驱动

自研 Windows 虚拟摄像头 / 虚拟声卡驱动需要 **EV 证书 + 微软签名**，
每年数万元，且每次升级都要重签。与「零支出」约束直接冲突。

**方案**：复用社区已签名、已广泛安装的组件：

| 用途 | 复用组件 | 说明 |
|---|---|---|
| 虚拟摄像头 | **OBS Virtual Camera** | OBS 安装时自动注册 DirectShow 虚拟相机 |
| 虚拟麦克风 | **VB-Cable `CABLE Output`** | 会议软件把 CABLE Output 当麦克风 |
| 虚拟扬声器 | **VB-Cable `CABLE Input`** | PC 声音写入 CABLE Input，回传手机 |

LinkCast 只负责：**手机采集 → 局域网传输 → 写入上述设备**。

**这是产品化的正确长期选择，不是权宜之计**：维护驱动是持续性重资产，
而本项目的价值在于「连接」与「体验」，不在于驱动本身。

### 决策二：Tauri 2 + Rust，不用 Flutter

| 指标 | Tauri 2 | Flutter | Electron |
|---|---|---|---|
| Windows exe | **4.15 MB（实测）** | 20 MB+ | 80 MB+ |
| 前端产物 | **18 KB JS + 24 KB CSS（实测）** | — | — |
| Android APK | 预计 6-8 MB | 15-25 MB | 不支持 |
| 单代码库覆盖 | ✅ | ✅ | ❌ |

Rust 无 GC，采集/编码路径上的时序更稳定；且能直接对接 MediaCodec / WASAPI 的 C API。

### 决策三：信令走 TCP/JSON，媒体走 WebRTC/UDP

- **信令**（配对、协商、SDP/ICE 交换）走 TCP + JSON 行协议
  - 优点：可靠、易调试、便于抓包分析
  - 频率低（仅握手期），TCP 开销可忽略
- **媒体**走 WebRTC
  - 自带拥塞控制、NACK、FEC、自适应抖动缓冲
  - 自己写 RTP 栈的坑极多，且很难达到同等弱网表现

### 决策五：提供「本地播放」，让不装插件的用户也能立刻用起来

复用虚拟设备（决策一）解决了「微信/会议软件能选到手机」，
但代价是**必须安装 OBS + VB-Cable**。这对「只想把手机当麦克风听听」
或者「第一次试用」的用户门槛过高。

因此除了虚拟设备通路，另加一条**本地播放**通路：

| 通路 | 目标设备 | 需要装什么 | 谁来听 |
|---|---|---|---|
| 虚拟麦克风 | `CABLE Input` | VB-Cable | 会议软件 |
| **本地播放** | 默认扬声器/耳机 | **什么都不用** | 用户自己 |
| 虚拟摄像头 | OBS 共享内存 | OBS | 会议软件 |

两条音频通路**可以同时开启**：管线把同一份 PCM 复制给两边。

界面上的「输出设置」有四个开关，默认开启本地播放 +
两个虚拟设备，用户第一次连上就能听到声音，不需要先装任何东西。

### 决策六：息屏/后台继续推流靠前台服务，而不是「常亮屏幕」

Android 对后台进程有三重限制：

1. **Doze**：息屏约 1 分钟后限制 CPU 与网络
2. **Wi-Fi 省电**：息屏后 Wi-Fi 进入低功耗模式，延迟剧增甚至断流
3. **麦克风静默**：没有音频焦点时，锁屏后 `AudioRecord` 读出来全是 0

对应措施：

| 问题 | 措施 |
|---|---|
| 进程被冻结 | `StreamService` 前台服务 + 常驻通知 |
| CPU 被限制 | `PARTIAL_WAKE_LOCK` |
| Wi-Fi 降频 | `WIFI_MODE_FULL_HIGH_PERF` WifiLock |
| 麦克风静默 | `requestAudioFocus(USAGE_VOICE_COMMUNICATION)` |
| 相机被解绑 | 用进程级 `StreamingLifecycle` 替代 Activity 生命周期 |
| Activity 回收导致停流 | `MainActivity.onDestroy()` 不再调用 `stop()` |

CameraX 的坑值得单独说：`bindToLifecycle()` 会在传入的 Lifecycle
进入 `ON_STOP` 时**自动解绑相机**。Activity 一息屏就 `onStop`，
所以必须传一个不随 Activity 状态变化的 LifecycleOwner。

### 决策七：自定义 UDP 发现，不用 mDNS 库

- 减少依赖、减小体积
- Windows / Android 行为一致
- 组播为主 + 广播兜底，路由器禁组播时仍能发现

## 3. 模块划分

```
┌─────────────────────────────────────────────────────────┐
│                     前端（Svelte + Tailwind）             │
│  连接卡片 · 二维码配对 · 实时状态 · 环境检测 · 日志        │
└────────────────────────┬────────────────────────────────┘
                         │ Tauri IPC（命令 + 事件）
┌────────────────────────┴────────────────────────────────┐
│                    Rust 应用层（desktop）                 │
│  commands   Tauri 命令薄封装                             │
│  state      设备列表 / 会话状态 / 自适应控制器            │
│  server     信令监听 + 发现循环                          │
│  session    连接→握手→协商→传输 状态机                   │
│  environment OBS / VB-Cable 检测                         │
│  qr         配对 URI + 二维码 SVG                        │
│  net        本机 IP、设备名                              │
└────────────────────────┬────────────────────────────────┘
                         │ 直接调用（同一进程）
┌────────────────────────┴────────────────────────────────┐
│                  linkcast-core（两端共享）                │
│  protocol   协议定义、能力位、媒体档位                    │
│  discovery  UDP 组播/广播发现                            │
│  signaling  TCP JSON 行协议信令                          │
│  latency    延迟预算、滑动统计、自适应降档                │
└─────────────────────────────────────────────────────────┘
```

## 4. 线程模型

| 任务 | 线程 | 说明 |
|---|---|---|
| UI | 主线程 | Tauri webview |
| 信令监听 | tokio 任务 | `accept` 循环，每个连接一个任务 |
| 发现广播 | tokio 任务 | 每 2 秒一次 |
| 发现接收 | tokio 任务 | 阻塞在 `recv` |
| 过期清理 | tokio 任务 | 每 2 秒 tick |
| 媒体管线（M2） | 独立线程 | 编解码必须离开 tokio 任务，避免阻塞 |

**原则**：任何可能阻塞超过 1ms 的操作（编解码、驱动写入）都不放在 tokio 的 async 任务里。

## 5. 状态机

```
        ┌──────┐
        │ Idle │◄──────────────────────────────┐
        └───┬──┘                               │
            │ connect / accept                 │
            ▼                                  │
     ┌────────────┐                            │
     │ Connecting │                            │
     └─────┬──────┘                            │
           │ Welcome(paired=true)              │
           ▼                                   │
    ┌─────────────┐                            │
    │ Negotiating │                            │
    └──────┬──────┘                            │
           │ Negotiated                       │
           ▼                                  │
     ┌───────────┐   断开 / 错误               │
     │ Streaming │────────────────────────────┤
     └───────────┘                            │
                                              ▼
                                    ┌──────────────┐
                                    │ Disconnected │
                                    └──────────────┘
```

## 6. 数据流

### 摄像头（手机 → PC）
```
CameraX 采集
  → MediaCodec 硬编 H.264（关 B 帧，GOP ≤ 1s）
  → WebRTC 视频轨（UDP）
  → PC 端 FFmpeg/硬解
  → OBS Virtual Camera 帧缓冲
  → 微信/腾讯会议读到
```

### 麦克风（手机 → PC）
```
AudioRecord（48kHz，VOICE_COMMUNICATION）
  → Opus 编码（20ms 帧）
  → WebRTC 音频轨（UDP）
  → PC 端 Opus 解码
  ├─→ 写入 CABLE Input（会议软件读 CABLE Output）
  └─→ 写入默认扬声器（本地播放，不需要 VB-Cable）
```

同一份 PCM 分发给两条通路，互不影响。

### 扬声器（PC → 手机）
```
WASAPI Loopback 采集系统声音
  → Opus 编码
  → WebRTC 音频轨（UDP）
  → 手机 AudioTrack 播放（耳机 / 外放）
```

## 7. 待实现（M2+）

- [ ] WebRTC peer connection 挂载点（`session.rs` 中已标注 TODO）
- [ ] Android 端 Tauri 工程与 CameraX 插件
- [ ] OBS Virtual Camera 帧写入（DirectShow / 共享内存）
- [ ] VB-Cable 音频写入（WASAPI）
- [ ] 温度自适应（Android `PowerManager.getCurrentThermalStatus`）

## 8. 已完成（M1 真机验证）

截至本轮真机联调（Redmi K60 / Android 15），以下通路已实测打通：

| 通路 | 实测结果 |
|---|---|
| 摄像头 → 硬编 H.264 → UDP | 30fps 稳定输出 |
| PC 端 OpenH264 解码 | 1823 帧 / 70s，成功率 98.1% |
| OBS Virtual Camera 写入 | 画面在会议软件中可见 |
| 麦克风 → Opus → UDP | 679 包 / 70s，成功率 100% |
| 本地播放 | 环回自测峰值满幅，音阶可闻 |
| 息屏运行 | 前台服务 + WakeLock + WifiLock |

真机联调共暴露 9 个单元测试无法发现的缺陷，详见 内部开发记录（未随开源仓库发布）。
