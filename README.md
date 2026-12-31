<p align="center">
  <img src="docs/images/logo.png" alt="传声猫 EchoCat Logo" width="112" height="112">
</p>

# 传声猫 EchoCat

**简体中文** | [English](README.en.md)

> 把 Android 手机变成 Windows 电脑的摄像头、麦克风和扬声器 —— 局域网 / USB 数据线直连、低延迟、可离线使用、MIT 开源。

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Platform: Windows + Android](https://img.shields.io/badge/Platform-Windows%2010%2F11%20%2B%20Android%208.0%2B-1a4dff.svg)](#系统要求)

- 项目地址：<https://github.com/fengqiao57/echocat>
- 问题反馈：<https://github.com/fengqiao57/echocat/issues>
- 开源协议：[MIT License](LICENSE)

> 说明：项目内部代码、包名和历史文档沿用 **LinkCast** 名称；对用户呈现的产品名为 **传声猫 / EchoCat**。

---

## 界面截图

<p align="center">
  <img src="docs/images/desktop-app.png" alt="Windows 桌面端：正在传输、媒体管线与扫码连接" width="760">
</p>
<p align="center"><sub>Windows 桌面端 · 实时统计、媒体管线与扫码连接</sub></p>

<p align="center">
  <img src="docs/images/mobile-app.png" alt="Android 手机端：推流状态、分享开关与切换摄像头" width="280">
</p>
<p align="center"><sub>Android 手机端 · 推流状态、分享开关、前后摄像头切换与扬声器音路</sub></p>

---

## 下载安装包

当前版本：**Windows v0.1.6** / **Android v0.1.5**。

**[前往 GitHub Releases 查看并下载全部安装包](https://github.com/fengqiao57/echocat/releases/tag/v0.1.6)**

### Windows 0.1.6（Windows 10 / 11 x64）

- [EchoCat-0.1.6-win64-setup.exe](https://github.com/fengqiao57/echocat/releases/download/v0.1.6/EchoCat-0.1.6-win64-setup.exe) — 轻量安装版（系统需已有 WebView2；适合已安装 OBS / VB-Cable 或只用本地播放）
- [EchoCat-0.1.6-win64-portable.zip](https://github.com/fengqiao57/echocat/releases/download/v0.1.6/EchoCat-0.1.6-win64-portable.zip) — 轻量便携版（免安装，解压即用，复用系统 WebView2）
- [EchoCat-0.1.6-win64-setup-with-env.exe](https://github.com/fengqiao57/echocat/releases/download/v0.1.6/EchoCat-0.1.6-win64-setup-with-env.exe) — 内置环境版（附带 OBS Studio + VB-Cable，首次启动可自动安装）
- [EchoCat-0.1.6-win64-portable-with-env.zip](https://github.com/fengqiao57/echocat/releases/download/v0.1.6/EchoCat-0.1.6-win64-portable-with-env.zip) — 内置环境便携版（免安装，内含 OBS + VB-Cable 安装程序）
- [EchoCat-0.1.6-win64-setup-offline.exe](https://github.com/fengqiao57/echocat/releases/download/v0.1.6/EchoCat-0.1.6-win64-setup-offline.exe) — 内置 WebView2 版（适合缺少 WebView2 的老系统 / 精简系统）
- [EchoCat-0.1.6-win64-setup-with-env-offline.exe](https://github.com/fengqiao57/echocat/releases/download/v0.1.6/EchoCat-0.1.6-win64-setup-with-env-offline.exe) — 全离线版（WebView2 + OBS Studio + VB-Cable 全内置）

### Android 0.1.5（Android 8.0+，arm64）

- [EchoCat-0.1.5-android-arm64.apk](https://github.com/fengqiao57/echocat/releases/download/v0.1.6/EchoCat-0.1.5-android-arm64.apk) — Android 手机端 APK（arm64-v8a）

> 内置运行环境的安装包体积较大，请按需选择；也可从源码自行构建（见下文）。

---

## 传声猫是什么？

传声猫（EchoCat）是一个 **Windows 电脑端 + Android 手机端** 配合使用的本地外设工具：

- 把手机摄像头变成电脑摄像头（输出到 OBS Virtual Camera）
- 把手机麦克风变成电脑麦克风（输出到 VB-Cable 的 `CABLE Output`）
- 把电脑播放的声音实时回传到手机耳机或外放

音视频只在你的手机和电脑之间点对点传输，不经过任何云端服务器；应用不需要账号，也没有广告 SDK。

### 核心功能

- **Wi-Fi 自动发现**：两端连接同一局域网，通常 2 秒内自动出现手机卡片，也可扫码或输入 6 位配对码。
- **USB 数据线连接**：手机开启「USB 网络共享」后，电脑端会自动出现带「数据线」标记的「数据线连接的手机」；点击卡片、手机确认即可连接，不依赖 Wi-Fi，也不消耗手机流量（本地网段）。
- **摄像头**：H.264 硬件编码，默认 1920×1080 / 30fps；支持 **前后摄像头热切换**（推流中只短暂重启摄像头，音频和连接不断）。
- **自动画面方向**：根据手机横竖屏与前置 / 后置摄像头，自动旋转 / 镜像画面；竖屏输出 1080×1920，横屏输出 1920×1080。
- **麦克风**：48kHz Opus 编码、10ms 音频帧，低延迟低带宽。
- **扬声器 / 外放**：电脑系统声音回传到手机，支持媒体音 / 通话音路切换与强回声抑制。
- **隐私友好**：无需账号、无广告；开源版默认不发起任何在线更新检查或统计请求。

---

## 工作原理

```text
┌──────────────────── Android 手机 ────────────────────┐
│  Kotlin: CameraX / Camera2 → MediaCodec (H.264)      │
│          AudioRecord / AudioTrack（麦克风 / 扬声器）   │
│  Rust:   信令、Opus 编码、UDP 分片 / FEC / 发送       │
└───────────────────────┬──────────────────────────────┘
                        │  TCP 47120 信令
                        │  TCP 47130 反向连接请求
                        │  UDP 47121 手机 → 电脑（音视频）
                        │  UDP 47122 电脑 → 手机（电脑声音）
┌───────────────────────┴──────────────────────────────┐
│  Windows PC（Tauri + Rust）                          │
│  解码 H.264 → NV12 → 旋转 / 镜像 → OBS Virtual Camera │
│  Opus 解码 → VB-Cable / 本地播放                      │
│  信令、设备发现、会话状态机、桌面 UI                    │
└──────────────────────────────────────────────────────┘
```

- **Wi-Fi**：UDP 广播自动发现；支持「电脑点击手机卡片 → 手机弹窗确认 → 手机回连电脑推流」和「手机扫码 / 手动输入配对码」两种方向。
- **USB 数据线**：手机开启「USB 网络共享」后，Windows 会出现 RNDIS/NCM 虚拟网卡，手机作为网关；电脑端向网关的 `47130` 端口发起连接请求，后续复用同一套信令与媒体协议。
- **输出层**：不内置驱动，而是复用两个成熟的第三方虚拟设备：
  - **OBS Studio** 提供 `OBS Virtual Camera`
  - **VB-Cable** 提供 `CABLE Output` 虚拟麦克风

---

## 系统要求

| 端 | 要求 |
|---|---|
| 电脑端 | Windows 10 / 11 x64；WebView2 Runtime（Win11 自带，Win10 通常已有） |
| 手机端 | Android 8.0 及以上，arm64（`arm64-v8a`） |
| 可选运行环境 | OBS Studio（提供虚拟摄像头）、VB-Cable（提供虚拟麦克风）；只做本地播放或只做扬声器时可以不装 |
| 构建环境 | Windows 构建主机、Rust stable、MinGW-w64（GNU target）、Node.js 20+、pnpm、JDK 17+、Android SDK / NDK 28.2.13676358 / CMake 3.22.1 |

> 仓库不包含预编译的 OBS Studio / VB-Cable 安装包；`build-desktop.ps1 -BundleEnvironment` 会在构建时按需把官方安装包下载到 `apps/desktop/src-tauri/environment/`（该目录已被 git 忽略）。

---

## 快速开始

### 方式 A：Wi-Fi

1. 在电脑安装并打开传声猫 Windows 客户端；手机安装传声猫 Android APP 并授予相机、麦克风权限。
2. 手机和电脑连接同一个 Wi-Fi / 同一局域网。
3. 电脑端「附近的手机」出现手机卡片后点击它；手机弹出「电脑请求连接」，核对配对码后点 **允许**。
4. 会议软件中选择：摄像头 `OBS Virtual Camera`，麦克风 `CABLE Output (VB-Audio Virtual Cable)`。
5. 手机端「分享内容」里可以开关摄像头 / 麦克风 / 扬声器；点击「切换摄像头」可热切换前后镜头。

也可以反向连接：手机端点击「扫描二维码」扫描电脑上的二维码，或手动输入电脑 IP 与 6 位配对码。

### 方式 B：USB 数据线（无需 Wi-Fi）

1. 用**支持数据传输**的 USB 线连接手机与电脑。
2. 在手机开启 **USB 网络共享**：
   - 下拉通知栏 → 点击「USB 正在充电」→ 选择传输文件 / USB 网络共享；
   - 或进入设置 → 连接与共享 / 个人热点 → 打开 USB 网络共享。
3. 电脑端「附近的手机」会出现带 **数据线** 标记的「数据线连接的手机」。
4. 点击该卡片，在手机上点 **允许** 即可。

> 如果「USB 网络共享」是灰色的：先打开手机移动数据并关闭飞行模式，确认 USB 线支持数据传输，且通知栏 USB 连接方式不是「仅充电」。部分 MIUI / HyperOS 版本要求在手机有可用网络时才允许开启共享。
>
> 首次连接如被 Windows 防火墙拦截，请允许「公用网络」，或手动放行 `TCP 47120`（信令）与 `UDP 47121`（媒体）入站。

---

## 从源码构建

### 1. 准备环境

```powershell
# 示例：在 PowerShell 中激活本机工具链路径（按你的实际安装位置修改）
$env:JAVA_HOME = "C:\Program Files\Java\jdk-17"
$env:ANDROID_HOME = "C:\Android\Sdk"
$env:ANDROID_NDK_HOME = "C:\Android\Sdk\ndk\28.2.13676358"
$env:Path = "$env:ANDROID_HOME\platform-tools;$env:ANDROID_HOME\cmake\3.22.1\bin;$env:JAVA_HOME\bin;" + $env:Path
```

- 桌面端使用 Tauri 2；Rust GNU target 需要 MinGW-w64（把 `gcc.exe`、`ld.exe` 等加入 `PATH`，或设置到 `.toolchain\mingw64\bin`）。
- 复制 `.env.example.ps1` 为 `.env.ps1`（本地文件，已被忽略），按需修改路径和可选配置。
- Android 交叉编译需要 `.cargo/config.toml` 指向本机 NDK 的 linker；把 `.cargo/config.toml.example` 复制为 `.cargo/config.toml` 并替换其中的 NDK 路径。
- 仓库不包含 `.prebuilt/` 下的 libopus 静态库；`build-android.ps1` 首次运行会用 NDK 的 CMake 工具链自动编译它。

### 2. 桌面端（Windows）

```powershell
Copy-Item .env.example.ps1 .env.ps1
cd apps\desktop
pnpm install
cd ..\..
.\build-desktop.ps1
```

`build-desktop.ps1` 会依次构建前端、编译 Rust release、生成 NSIS 安装包并组装便携版目录 / zip，产物输出到 `dist\`。

可选参数：

```powershell
.\build-desktop.ps1 -BundleEnvironment                 # 随包附带 OBS Studio + VB-Cable 安装包
.\build-desktop.ps1 -OfflineWebView                    # 内置 WebView2 离线安装程序
.\build-desktop.ps1 -OfflineWebView -BundleEnvironment # 全离线版
```

> 仅开发调试时：`cd apps\desktop && pnpm tauri dev`

### 3. Android 端

```powershell
# 先让 Vite 读取可选的 VITE_* 配置并构建前端
. .\.env.ps1
cd apps\mobile
pnpm install
pnpm build
cd ..\..

# 编译 arm64 Rust 动态库 + 复制到 Android 工程
.\build-android.ps1 -Abi arm64 -Release

# 打 release APK（输出在 apps\mobile\src-tauri\gen\android\app\build\outputs\apk\arm64\release\）
cd apps\mobile\src-tauri\gen\android
.\gradlew.bat assembleArm64Release
```

发布签名请使用你自己的 keystore（不要把 keystore 提交到仓库）：

```powershell
# 示例
zipalign -f -p 4 app-arm64-release-unsigned.apk EchoCat-aligned.apk
apksigner sign --ks your-release.keystore --ks-key-alias yourAlias `
  --ks-pass pass:yourStorePassword --key-pass pass:yourKeyPassword `
  --out EchoCat-android-arm64.apk EchoCat-aligned.apk
```

Android 版本号由 `apps/mobile/src-tauri/tauri.conf.json` 与 `apps/mobile/src-tauri/gen/android/app/tauri.properties` 共同控制；每次发布请同时更新。

### 可选配置（Vite 环境变量）

开源版默认 **不联网检查更新**，也不会上报任何统计。只有你在构建时显式设置环境变量，客户端才会启用对应链接 / 更新功能：

| 变量 | 默认值 | 说明 |
|---|---|---|
| `VITE_UPDATE_API` | 空 | 更新检查接口，例如 `https://your-domain.example/api/update`；留空则关闭在线更新检查 |
| `VITE_OFFICIAL_SITE` | `https://github.com/fengqiao57/echocat` | 手机端「项目主页 / 官网」入口地址 |
| `VITE_RELEASES_URL` | `https://github.com/fengqiao57/echocat/releases` | 下载 / 发布页地址 |

如果配置了 `VITE_UPDATE_API`，客户端会请求：

```http
GET {VITE_UPDATE_API}?device=windows|android&version=<当前版本>&client=<随机匿名标识>
```

并期望 JSON 返回：

```json
{
  "updateAvailable": true,
  "latest": "0.2.0",
  "url": "https://example.com/download",
  "notes": "更新说明"
}
```

开源仓库 **不包含** 官方更新服务端实现；接口需要自行部署，并允许跨域（WebView 使用 `fetch`）。详见 [docs/OPEN_SOURCE.md](docs/OPEN_SOURCE.md)。

---

## 项目结构

```text
echocat/
├─ apps/
│  ├─ desktop/                 Windows 桌面端（Tauri 2 + Svelte 4 + Tailwind）
│  │  ├─ src/                  前端界面（首页 / 设置 / 日志）
│  │  └─ src-tauri/            Rust 后端：信令、发现、媒体管线、输出层
│  └─ mobile/                  Android 手机端（Tauri 2 + Svelte 4）
│     ├─ src/                  手机界面与命令封装
│     ├─ src-tauri/src/        Rust JNI 桥、连接、反向连接
│     └─ src-tauri/gen/android/ Android 工程（含 CameraX / Camera2 Kotlin 采集层）
├─ crates/
│  ├─ linkcast-core/           协议、信令、设备发现、延迟自适应
│  ├─ linkcast-transport/      UDP 分片、FEC、抖动缓冲、发送 / 接收
│  ├─ linkcast-video/          NV12 转换 / 旋转镜像、OBS 共享内存输出
│  ├─ linkcast-audio/          WASAPI 回环采集、VB-Cable / 本地播放
│  ├─ linkcast-codec/          H.264 解析辅助
│  └─ linkcast-opus/           Opus 编解码封装
├─ docs/                       架构、协议、延迟设计、开发指南、开源说明
├─ build-desktop.ps1           Windows 构建 / 打包脚本
├─ build-android.ps1           Android arm64 构建脚本
├─ .env.example.ps1            可选环境变量示例
├─ Cargo.toml                  Rust workspace
├─ LICENSE                     MIT License
├─ README.md                   中文 README（本文件）
└─ README.en.md                English README
```

---

## 文档

- [开源仓库说明（移除了什么、如何自定义更新服务）](docs/OPEN_SOURCE.md)
- [架构设计](docs/architecture.md)
- [通信协议](docs/protocol.md)
- [延迟优化](docs/latency.md)
- [开发指南](docs/dev-guide.md)

---

## 贡献

欢迎提交 Issue 和 Pull Request：

1. Fork 本仓库并创建分支。
2. 修改后至少运行：
   ```powershell
   cargo test -p linkcast-core -p linkcast-video --lib
   cargo test -p linkcast-desktop --lib
   cd apps\desktop; pnpm check; pnpm build
   cd ..\mobile; pnpm check; pnpm build
   ```
3. 不要提交任何密钥、keystore、真实设备日志、后台账号或私密构建配置。
4. 提交 Pull Request 说明变更内容与验证方式。

---

## 开源版与私有发布版的区别

本仓库是**面向社区的干净源码**，不包含：

- 官方静态网站、后台管理页面、Cloudflare Pages / Functions / D1 部署代码与配置
- 官方更新接口 `/api/update`、下载接口 `/api/downloads`、匿名启动统计
- 官方下载地址、网盘链接、管理员账号、发布证书 / keystore、签名脚本中的私钥
- 官方品牌域名、私有部署路径及内网发布配置

客户端中的更新入口在开源版默认关闭；维护者如需在私有构建中启用，可在构建时设置 `VITE_UPDATE_API` 等环境变量（见上表与 [docs/OPEN_SOURCE.md](docs/OPEN_SOURCE.md)）。更多说明请阅读 [docs/OPEN_SOURCE.md](docs/OPEN_SOURCE.md)。

---

## 许可证与第三方组件

- 本项目代码采用 [MIT License](LICENSE) 开源。
- **OBS Studio**：GPLv2，独立第三方项目；本项目不修改、不内嵌其源码，仅调用用户本机安装的 `OBS Virtual Camera` 共享内存接口。若分发内置安装包，请遵守 GPLv2 并自行核对商标 / 再分发要求。
- **VB-Cable**：VB-Audio 提供的免费第三方虚拟声卡；本项目只复用本机已安装的 CABLE 设备，不包含其驱动源码。
- 其他 Rust / npm 依赖的许可证见各自仓库。

## 免责声明

本软件按「现状」提供，不对使用造成的损失负责。请仅用于录音、录像、会议、直播等合法用途，遵守所在地法律法规，不要用于未经授权的监听或隐私侵犯。
