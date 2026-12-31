# 开发指南

## 1. 环境要求

| 工具 | 版本 | 用途 |
|---|---|---|
| Node.js | ≥ 20 | 前端构建 |
| pnpm | ≥ 8 | 包管理 |
| Rust | ≥ 1.75 | 核心与桌面端 |
| MinGW-w64 | 14.x | Windows 链接器（GNU target） |
| Android SDK | API 34+ | Android 构建 |
| Android NDK | 26+ | Rust 交叉编译 |
| FFmpeg | ≥ 6 | 媒体处理（M2 起） |

## 2. 本机环境现状

本项目已预置便携工具链，避免依赖系统安装：

```
.toolchain/mingw64/bin/      MinGW-w64 14.2（GNU 链接器）
.env.ps1                     一键激活环境
```

Rust 使用 **GNU target**（`x86_64-pc-windows-gnu`），无需安装 Visual Studio。

## 3. 激活环境

每次新开 PowerShell：

```powershell
cd <repo>
. .\.env.ps1
```

输出应显示 Rust / Node / NDK 版本。

## 4. 常用命令

### 4.1 检查与测试

```powershell
# 全工作区测试
cargo test --workspace

# 单个 crate
cargo test -p linkcast-core

# 端到端握手测试
cargo test -p linkcast-core --test handshake
```

### 4.2 前端

```powershell
cd apps/desktop

pnpm install          # 首次
pnpm dev              # 开发服务器（浏览器预览 UI）
pnpm check            # TypeScript + Svelte 类型检查
pnpm build            # 生产构建
```

**UI 可以在纯浏览器里开发**：`pnpm dev` 后打开 `http://localhost:1420`。
此时 Tauri API 调用会失败，界面会显示错误态，但布局与样式可正常调整。

### 4.3 桌面端

```powershell
cd apps/desktop

pnpm tauri dev        # 开发模式（热重载）
pnpm tauri build      # 打包 NSIS 安装包
```

或直接编译：

```powershell
cargo build -p linkcast-desktop --release
# 产物：target/release/linkcast-desktop.exe
```

### 4.4 一键打包（安装包 + 便携版）

```powershell
cd <repo>
.\build-desktop.ps1
```

也可以额外构建内置运行环境 / WebView2 的安装包：

```powershell
.\build-desktop.ps1 -BundleEnvironment            # OBS Studio + VB-Cable
.\build-desktop.ps1 -OfflineWebView               # WebView2 离线安装程序
.\build-desktop.ps1 -OfflineWebView -BundleEnvironment   # 全离线
```

会产出：

| 产物 | 位置 |
|---|---|
| NSIS 安装包（轻量） | `target\release\bundle\nsis\LinkCast_0.1.0_x64-setup.exe` |
| 安装包（内置 OBS + VB-Cable） | `...\LinkCast_0.1.0_x64-setup-with-env.exe` |
| 安装包（内置 WebView2） | `...\LinkCast_0.1.0_x64-setup-offline.exe` |
| 安装包（全离线） | `...\LinkCast_0.1.0_x64-setup-with-env-offline.exe` |
| 便携版目录 | `dist\LinkCast-win64\`（双击 `LinkCast.exe`） |
| 便携版 zip | `dist\LinkCast-0.1.0-win64-portable[-with-env].zip` |

> `-BundleEnvironment` 会把安装包放进 `apps\desktop\src-tauri\environment\`，
> 打包时通过 `tauri.env.conf.json` 复制到 exe 同级的 `environment\`；
> 应用「设置 → 运行环境」里的「安装」按钮直接调用它们（需 UAC）。

> 桌面端是 GNU target 构建，依赖 `libstdc++-6.dll` 等 MinGW 运行时。
> 脚本会把它们从 `.toolchain\mingw64\bin` 复制到 `apps\desktop\src-tauri\runtime\`，
> 再由 `tauri.conf.json` 的 `bundle.resources` 打进安装包 / 便携版，
> 这样换电脑也不需要装开发环境。

### 4.5 实测体积

| 产物 | 大小 |
|---|---|
| `linkcast-desktop.exe`（release） | **5.0 MB** |
| NSIS 安装包（轻量） | **2.4 MB** |
| 安装包（内置 OBS + VB-Cable） | **191 MB** |
| 安装包（内置 WebView2） | **288 MB** |
| 安装包（全离线） | **476 MB** |
| 便携版 zip | **3.1 MB**（含环境 189 MB） |
| 前端 JS | 18 KB |
| 前端 CSS | 24 KB |

## 5. 目录结构

```
AndroidToPC/
├── .env.ps1                         环境激活脚本
├── .toolchain/                      便携 MinGW
├── Cargo.toml                        工作区配置
├── crates/
│   └── linkcast-core/                共享核心
│       ├── src/
│       │   ├── lib.rs                入口
│       │   ├── protocol.rs           协议定义
│       │   ├── discovery.rs          UDP 发现
│       │   ├── signaling.rs          TCP 信令
│       │   └── latency.rs            延迟与自适应
│       └── tests/
│           └── handshake.rs          端到端握手测试
├── apps/
│   └── desktop/
│       ├── src/                      前端
│       │   ├── App.svelte
│       │   ├── app.css               设计令牌与组件类
│       │   └── lib/
│       │       ├── api.ts            Tauri 命令封装
│       │       ├── store.ts          全局状态
│       │       ├── format.ts         格式化工具
│       │       └── components/
│       └── src-tauri/                桌面端 Rust
│           └── src/
│               ├── main.rs           入口
│               ├── lib.rs
│               ├── commands.rs       Tauri 命令
│               ├── state.rs          运行时状态
│               ├── server.rs         发现 + 信令服务
│               ├── session.rs        会话状态机
│               ├── environment.rs    OBS/VB-Cable 检测
│               ├── qr.rs             二维码
│               └── net.rs            网络工具
└── docs/                             文档
```

## 6. 开发流程建议

### 6.1 改 UI

```powershell
cd apps/desktop
pnpm dev
```

浏览器里改 `src/lib/components/*.svelte` 与 `src/app.css`，热重载即时生效。

**设计令牌集中在 `tailwind.config.js` 与 `src/app.css`**：
- 颜色：`ink-*`（中性灰）、`brand-*`（品牌蓝）、`ok/warn/danger`
- 组件类：`.card`、`.btn-primary`、`.chip`、`.skeleton`

### 6.2 改协议

1. 改 `crates/linkcast-core/src/protocol.rs`
2. 更新 `docs/protocol.md`
3. 跑 `cargo test -p linkcast-core`
4. **注意**：改了 `Signal` 的变体要考虑向后兼容

### 6.3 改桌面逻辑

改 `apps/desktop/src-tauri/src/*.rs`，然后：

```powershell
pnpm tauri dev
```

### 6.4 加前端命令

1. `src-tauri/src/commands.rs` 加函数
2. 注册到 `handlers()` 的 `generate_handler!`
3. `src/lib/api.ts` 加封装
4. `src/lib/store.ts` 加 action

## 7. 常见问题

### Q: `linker link.exe not found`

用 GNU target：

```powershell
rustup default stable-x86_64-pc-windows-gnu
```

并确保 `.toolchain/mingw64/bin` 在 PATH 里（`.env.ps1` 会处理）。

### Q: `export ordinal too large`

`Cargo.toml` 里的 `crate-type` 不要包含 `cdylib`。
桌面端只需要 `rlib`（默认）。

### Q: 窗口打开但界面空白

前端没构建。先 `pnpm build`，或在开发时用 `pnpm tauri dev`。

### Q: 收不到手机的广播

1. 确认同一 Wi-Fi（不同频段也可能隔离）
2. 防火墙放行 UDP 47119 与 TCP 47120
3. 路由器可能开启了「AP 隔离」，需关闭
4. 用 `ping <手机IP>` 确认三层可达

### Q: 端口被占用

```powershell
netstat -ano | findstr 47120
```

### Q: 日志编码乱码

Windows 控制台默认 GBK。可在 PowerShell 里：

```powershell
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
```

## 8. 测试策略

| 层级 | 数量 | 内容 |
|---|---|---|
| 单元测试 | 21 | 协议编解码、配对码、自适应、统计 |
| 集成测试 | 4 | 完整握手、错误配对码、版本校验、URI 往返 |
| 桌面端测试 | 10 | IP 获取、设备信息、二维码、环境检测 |
| 手动测试 | — | UI 交互、真实设备连接（M2 起） |

**所有测试必须通过才能提交**：

```powershell
cargo test --workspace
cd apps/desktop; pnpm check
```

## 9. 代码风格

### Rust

- 每个模块顶部写 `//!` 说明**为什么这样设计**，而不只是「它是什么」
- 常量带注释解释**取值理由**（如「2 秒是发现速度与省电的平衡点」）
- 避免 `unwrap()`，除测试外
- 错误信息面向用户，写成可读中文

### TypeScript / Svelte

- 注释写「为什么」，不写「是什么」
- 组件保持单一职责
- 使用设计令牌，不写魔法数值

### 文档

- 每个决策记录**取舍理由**（为什么不用别的方案）
- 有实测数据的地方写实测值，不写估算
