# EchoCat Android 端

传声猫 EchoCat 的 Android 采集端：负责手机摄像头 / 麦克风采集、H.264 硬件编码、Opus 编码、UDP 推流与电脑声音回放。

## 结构

| 路径 | 说明 |
|---|---|
| `src/App.svelte` | 手机端界面（连接、分享开关、摄像头切换、状态统计） |
| `src/commands.rs` / `src/session.rs` | Tauri 命令封装与会话状态 |
| `src/connect.rs` | 阻塞式 TCP 信令握手、保活、方向更新上报 |
| `src/reverse.rs` | 反向连接监听（接收电脑端的连接请求） |
| `src/jni_bridge.rs` / `src/jni_callback.rs` | Rust ↔ Kotlin JNI 桥接 |
| `src-tauri/gen/android/app/src/main/java/app/linkcast/mobile/` | Kotlin 原生采集层：CameraX / Camera2、VideoEncoder、StreamController 等 |

> Kotlin 包名 / JNI 命名空间是 `app.linkcast.mobile`，不要随意改动；发布包 `applicationId` 位于 `src-tauri/gen/android/app/build.gradle.kts`，开源版使用中性包名。

## 构建

前置环境见仓库根目录 [README.md](../../README.md)。在 Windows PowerShell 中：

```powershell
# 1. 加载环境并构建前端（Vite 会读取可选的 VITE_UPDATE_API 等变量）
. .\.env.ps1
cd apps\mobile
pnpm install
pnpm build
cd ..\..

# 2. 编译 arm64 Rust 动态库并复制到 Android 工程
.\build-android.ps1 -Abi arm64 -Release

# 3. 打 release APK
cd apps\mobile\src-tauri\gen\android
.\gradlew.bat assembleArm64Release
```

产物：`apps/mobile/src-tauri/gen/android/app/build/outputs/apk/arm64/release/app-arm64-release-unsigned.apk`

发布签名请使用自己的 keystore（不要提交到仓库）：

```powershell
zipalign -f -p 4 app-arm64-release-unsigned.apk EchoCat-aligned.apk
apksigner sign --ks your-release.keystore --ks-key-alias yourAlias `
  --ks-pass pass:yourStorePassword --key-pass pass:yourKeyPassword `
  --out EchoCat-android-arm64.apk EchoCat-aligned.apk
```

版本号请同时更新 `src-tauri/tauri.conf.json` 与 `src-tauri/gen/android/app/tauri.properties`（`versionName` 与递增的 `versionCode`）。
