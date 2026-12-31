# 开源仓库说明

本文说明 **传声猫 EchoCat 开源仓库** 相对维护者私有发布版移除了哪些内容、开源版默认行为是什么，以及后续更新 / 自定义更新服务时如何操作。

- 项目地址：<https://github.com/fengqiao57/echocat>
- 许可证：[MIT](../LICENSE)

---

## 一、开源仓库移除了什么

为了不泄露个人域名、后台账号、发布密钥与私有部署配置，公开仓库**不包含**以下内容：

| 类别 | 已移除 / 不在公开仓库中的内容 |
|---|---|
| 官网与后台 | `web/` 目录：官网静态页面、Markdown 文案、后台管理页面 `/admin`、Cloudflare Pages Functions、D1 数据库配置与 SQL、下载页维护脚本 |
| 官网设计工具 | `design/` 目录（OG 图生成、预览服务器等引用官方域名的脚本） |
| 更新接口 | 官方在线更新接口 `/api/update`、下载列表接口 `/api/downloads`、匿名启动统计写入逻辑 |
| 官方下载地址 | 官网下载区 URL、网盘分享链接、后台下载链接配置 |
| 发布产物与安装包 | `dist/` 下的 exe / zip / APK、`apps/desktop/src-tauri/environment/` 内的 OBS / VB-Cable 安装包、MinGW 运行时 DLL、WebView2 离线安装程序 |
| 签名与密钥 | 任何 keystore / `.jks` 文件（例如 Android 发布签名）、证书密码、签名脚本中的私钥路径 |
| 私有账号与凭据 | 后台管理员账号密码、Cloudflare / D1 凭据、部署 token、邮箱与其他个人配置 |
| 本地环境 | `.env.ps1`、`.toolchain/`、`.prebuilt/`、Cloudflare 本地部署缓存、`target/`、`node_modules/`、Android 构建缓存与日志 |
| 私有发布记录 | 内部路线图 `docs/roadmap.md`、开发经验 `docs/lessons.md` 等包含私有部署与版本发布细节的文档 |
| 私有测试材料 | 真机截图、自动化脚本、设备日志、临时 APK 检查目录、私有设备辅助脚本 |
| 官方品牌标识 | 官方站点域名与 Pages 预览域名、官方客服邮箱、官方网盘入口 |

> 公开仓库中的桌面端 / 移动端包名使用中性标识（`io.github.fengqiao57.echocat*`）；Android 的 Kotlin 命名空间仍保持 `app.linkcast.mobile`，因为 JNI 原生方法符号依赖该包路径。

---

## 二、开源版默认行为

- **不联网检查更新**：前端读取 `VITE_UPDATE_API`，默认为空。为空时：
  - 启动时不发任何更新请求，也不生成 / 上传匿名客户端标识；
  - 用户手动点击「检查更新」只会提示「开源版未配置更新服务」；
  - 不会产生任何匿名启动统计。
- **不包含官网链接**：`VITE_OFFICIAL_SITE` / `VITE_RELEASES_URL` 默认指向本 GitHub 仓库与 Releases 页面。
- **不包含任何后台 / D1 / Cloudflare 配置**。
- 核心音视频、信令、发现、USB 数据线连接、摄像头切换与方向校正等功能完整保留，和私有版一致。

---

## 三、如何配置自己的更新服务（可选）

开源版保留了更新检查功能，但**不提供官方服务端**。如果你自行部署了发布页或更新接口，可以在构建前通过环境变量启用：

```powershell
$env:VITE_UPDATE_API = "https://your-domain.example/api/update"
$env:VITE_OFFICIAL_SITE = "https://your-domain.example/"
$env:VITE_RELEASES_URL = "https://your-domain.example/#download"
```

桌面端构建脚本会自动读取 `.env.ps1`；Android 端请先执行 `. .\.env.ps1` 再运行 `pnpm build`。

### 更新接口约定

客户端发起：

```http
GET {VITE_UPDATE_API}?device=windows|android&version=<当前版本号>&client=<随机匿名标识>
```

服务端应返回 JSON（需要允许跨域，`Access-Control-Allow-Origin: *`）：

```json
{
  "updateAvailable": true,
  "latest": "0.2.0",
  "url": "https://your-domain.example/#download",
  "notes": "更新说明（可包含换行）",
  "notesText": "纯文本更新说明（可选，优先用于展示）"
}
```

说明：

- `updateAvailable` 由服务端按 semver 比较 `version` 与最新版本后返回；
- `url` 可以是绝对地址，也可以是相对 `VITE_OFFICIAL_SITE` 的路径；
- `device` 取值为 `windows` 或 `android`；
- `client` 是客户端本地随机生成并按浏览器 / WebView 存储的匿名标识，仅在配置了 `VITE_UPDATE_API` 时才会发送；
- 客户端更新弹窗会按换行显示 `notesText` 或 `notes`。

### CSP 说明

开源仓库中的 `tauri.conf.json` 将 `connect-src` 设为 `'self' ipc: http://ipc.localhost https:`，以便配置任意 `https` 更新接口。如果你不需要在线更新，或希望收紧安全策略，可以把 `connect-src` 改回仅 `'self' ipc: http://ipc.localhost`，或只加入你自己的更新域名。

---

## 四、维护者后续发布检查清单

每次发布新版本时，请按下面顺序同步（私有仓库和开源仓库）：

1. **版本号**
   - `apps/desktop/package.json`、`apps/desktop/src-tauri/Cargo.toml`、`apps/desktop/src-tauri/tauri.conf.json`、`apps/desktop/src/App.svelte` 的 `APP_VERSION`
   - `apps/mobile/package.json`、`apps/mobile/Cargo.toml`、`apps/mobile/src-tauri/Cargo.toml`、`apps/mobile/src-tauri/tauri.conf.json`、`apps/mobile/src-tauri/gen/android/app/tauri.properties`（`versionName` 与递增的 `versionCode`）、`apps/mobile/src/App.svelte` 的 `APP_VERSION`
   - `README.md` / `README.en.md` 如提到版本号或功能变化则同步更新
2. **功能与修复**
   - 只修改源码与必要文档，不把 `web/`、签名文件、`dist/`、日志、截图、`.env.ps1` 等私有内容复制到开源仓库
   - 如修改了更新检查逻辑，保持 `VITE_UPDATE_API` 为空时完全静默
3. **验证**
   - `cargo test -p linkcast-core -p linkcast-video --lib`
   - `cargo test -p linkcast-desktop --lib`
   - `apps/desktop` 与 `apps/mobile` 下 `pnpm check`、`pnpm build`
   - Android：`build-android.ps1 -Abi arm64 -Release` + Gradle `assembleArm64Release`
   - Windows：按需运行 `build-desktop.ps1` 及 `-BundleEnvironment` / `-OfflineWebView`
4. **开源发布前自查**
   - 确认未提交任何 `*.jks`、`*.keystore`、`.env.ps1`、`web/`、`dist/`、`target/`、`node_modules/`
   - 搜索仓库中不包含官方域名、后台账号、网盘链接、D1 / Cloudflare ID、邮箱等私有信息
   - 如某个凭据曾经误提交，立刻轮换 / 作废
5. **私有发布（不进入开源仓库）**
   - 更新官网与 D1 中的版本号 / 更新说明
   - 将新 APK 与 Windows 安装包上传到自己的分发渠道
   - 在私有构建环境中设置 `VITE_UPDATE_API` 等变量后再构建对外发布的安装包

---

## 五、GitHub Releases 安装包分发

开源仓库的安装包通过 **GitHub Releases** 分发（不把二进制文件提交到 git 仓库）。当前最新 Release：

- 页面：<https://github.com/fengqiao57/echocat/releases/tag/v0.1.6>
- 资产（7 个）：
  - Windows 六件套：`EchoCat-0.1.6-win64-setup.exe`、`EchoCat-0.1.6-win64-portable.zip`、`EchoCat-0.1.6-win64-setup-with-env.exe`、`EchoCat-0.1.6-win64-portable-with-env.zip`、`EchoCat-0.1.6-win64-setup-offline.exe`、`EchoCat-0.1.6-win64-setup-with-env-offline.exe`
  - Android：`EchoCat-0.1.5-android-arm64.apk`

发布新版本时：

1. 构建 APK 与 Windows 六件套；
2. 在 GitHub 创建对应 tag 的 Release，上传 7 个文件并填写更新说明（可从 `CHANGELOG.md` 复制）；
3. 同步更新 `README.md` / `README.en.md` 中的下载链接、版本号与校验信息；
4. 不要把 APK / exe / zip 直接提交进 git 仓库。

---

## 六、开源仓库的初始发布建议

```powershell
cd echocat
git init -b main
git add .
git status                 # 确认没有 web/、dist/、keystore、日志等
git commit -m "chore: initial open-source release"
git remote add origin https://github.com/fengqiao57/echocat.git
git push -u origin main
```

推送前请再次确认 `git status` 与 `git ls-files` 中没有包含任何私有文件。
