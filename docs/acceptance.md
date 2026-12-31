# 明天验收指南

> 2026-12-18 收尾。所有产物都已构建完成。

## 一、装什么

### 电脑（Windows）

直接运行：

```
<repo>\target\release\linkcast-desktop.exe
```

大小 4.7 MB，无需安装。

### 手机（Redmi K60）

两个包，按需选：

| 用途 | 文件 | 大小 | 说明 |
|---|---|---|---|
| **日常使用** | `apps\mobile\src-tauri\gen\android\app\build\outputs\apk\arm64\release\app-arm64-release.apk` | **7.97 MB** | 已签名，可直接安装，无日志 |
| 排查问题 | `apps\mobile\src-tauri\gen\android\app\build\outputs\apk\arm64\debug\app-arm64-debug.apk` | ~148 MB | 带日志，出问题用这个 |

建议**先装 release 版**试正常流程；有问题再换 debug 版看日志。

安装命令：

```powershell
adb install -r -t "<repo>\apps\mobile\src-tauri\gen\android\app\build\outputs\apk\arm64\release\app-arm64-release.apk"
```

---

## 二、测什么

### ① 本地播放（重点：不装任何东西也能出声）

这轮新加的功能，**不需要 OBS / VB-Cable**。

1. 打开桌面端
2. 右栏找到「**输出设置**」，确认「**本地播放**」开关是**开**的（默认就是开的）
3. 手机连上后，对着手机说话
4. **耳机/扬声器里应该能听到自己的声音**

> 听不到的话：点「输出设置」右上角的「**测试扬声器**」按钮，
> 会放一段 800Hz 提示音。
> - 能听到提示音 → 播放通路正常，问题在手机端音频采集
> - 听不到提示音 → 检查 Windows 音量 / 默认播放设备

### ② 息屏运行

1. 手机连上，确认「正在推流」
2. **按电源键熄屏**
3. 等 1～5 分钟
4. 检查：
   - 手机通知栏应该有常驻通知「**LinkCast 正在推流**」（带「断开」按钮）
   - 电脑端画面/声音应该**继续**，不断流

### ③ 会议软件

1. 摄像头选 `OBS Virtual Camera`
2. 麦克风选 `CABLE Output`

### ④ 界面

- IP 框只能输入数字和点（粘贴 `http://192.168.1.105` 会自动清理）
- 配对码填满 6 位会**自动连接**
- 键盘「下一项」会把焦点送到配对码输入框

---

## 三、如果出问题，给我这些信息

### 电脑端

用这个方式启动，日志会写到 `desktop.log`：

```powershell
cd <repo>
$env:RUST_LOG = "info"
.\target\release\linkcast-desktop.exe 2> desktop.log
```

配对码也会打印在日志里（第一行）。

### 手机端

换成 debug 版 APK，然后：

```powershell
adb logcat -d | Select-String "LinkCast" > phone.log
```

把 `phone.log` 和 `desktop.log` 发给我。

---

## 四、已知限制

| 问题 | 说明 |
|---|---|
| 雷电模拟器无画面 | 模拟器的相机服务本身卡死（`dumpsys media.camera` 都超时）。音频在模拟器里验证 100% 通过（450 帧/0 失败），画面必须真机测 |
| release 包不能装模拟器 | 只含 arm64 库，模拟器是 x86_64，需用 debug 包 |
| 息屏功能待真机复验 | 代码已加前台服务 + WakeLock + WifiLock + 音频焦点，模拟器上已验证前台服务启动成功 |

---

## 五、这轮改了什么（简要）

| 改动 | 解决的问题 |
|---|---|
| 新增「本地播放」 | 不装 OBS/VB-Cable 也能听到手机声音 |
| 修复音频格式转换 | **有画面没声音的真凶**：单声道 i16 被当成 2ch f32 直接 memcpy |
| 新增前台服务 | 息屏 / 切后台继续推流 |
| 进程级 Lifecycle | CameraX 在 Activity 息屏时自动解绑相机 |
| 修复静音抑制 | 之前静音 1 秒后就完全停发，导致音频链路静默 |
| 编码参数降级 | 模拟器软件编码器不接受 CBR，现在会逐级降级重试 |
| Camera2 兜底 | CameraX 初始化卡死时改用系统 API |
| 界面修复 | 设备名 undefined、焦点不跳转、配对码自动连接 |

详细记录见 内部开发记录（未随开源仓库发布） 的 M7～M9 章节。
