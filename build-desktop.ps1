<#
  build-desktop.ps1 —— 一键构建 Windows 桌面端

  产出（全部 6 种）：
    dist\EchoCat-0.1.6-win64-setup.exe              轻量安装版（依赖系统 WebView2）
    dist\EchoCat-0.1.6-win64-setup-with-env.exe     内置环境版（OBS + VB-Cable）
    dist\EchoCat-0.1.6-win64-setup-offline.exe      内置 WebView2 版
    dist\EchoCat-0.1.6-win64-setup-with-env-offline.exe  全离线版
    dist\EchoCat-0.1.6-win64-portable.zip           轻量便携版（免安装）
    dist\EchoCat-0.1.6-win64-portable-with-env.zip  内置环境便携版（免安装）

  用法：
    .\build-desktop.ps1                    # 轻量安装版 + 轻量便携版
    .\build-desktop.ps1 -OfflineWebView    # 内置 WebView2 离线安装程序（体积约 +130MB）
    .\build-desktop.ps1 -BundleEnvironment # 内置 OBS Studio + VB-Cable（体积约 +150MB）+ 内置环境便携版
    两个开关可以同时用。

  说明：
    1. 桌面端是 GNU target 构建，依赖 MinGW 运行时（libstdc++-6.dll 等），
       这里会把它们和 exe 放在一起，避免换一台机器就提示缺少 DLL。
    2. 用 NSIS 安装包安装时会装到 %LOCALAPPDATA%\LinkCast（当前用户，无需管理员）。
    3. -BundleEnvironment 会把安装包放进 exe 同级的 environment\，
       应用「设置 → 运行环境」里可直接一键安装（会弹 UAC）。
#>
param(
    [switch]$OfflineWebView,
    [switch]$BundleEnvironment
)

$ErrorActionPreference = "Stop"
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$OutputEncoding = [System.Text.Encoding]::UTF8

$root = Split-Path -Parent $MyInvocation.MyCommand.Path
Set-Location $root

Write-Host "== 激活构建环境 ==" -ForegroundColor Cyan
if (Test-Path ".\.env.ps1") { . .\.env.ps1 | Out-Null }

# openh264 / opus 的构建脚本需要 cmake；Android SDK 自带一份，优先用它
$cmakeBin = if ($env:ANDROID_HOME) { Join-Path $env:ANDROID_HOME "cmake\3.22.1\bin" } else { "" }
if ($cmakeBin -and (Test-Path (Join-Path $cmakeBin "cmake.exe"))) {
    $env:Path = "$cmakeBin;$env:Path"
}

Write-Host "== 停掉正在运行的传声猫 / 旧版 LinkCast ==" -ForegroundColor Cyan
Get-Process -Name "EchoCat","echocat-desktop","linkcast-desktop","LinkCast" -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 800

Write-Host "== 准备 MinGW 运行时 DLL ==" -ForegroundColor Cyan
$runtimeDir = Join-Path $root "apps\desktop\src-tauri\runtime"
New-Item -ItemType Directory -Force $runtimeDir | Out-Null
$mingwBin = Join-Path $root ".toolchain\mingw64\bin"
foreach ($dll in @("libstdc++-6.dll", "libgcc_s_seh-1.dll", "libwinpthread-1.dll")) {
    $src = Join-Path $mingwBin $dll
    if (-not (Test-Path $src)) { throw "找不到 $src，请确认 .toolchain\mingw64 存在" }
    Copy-Item $src (Join-Path $runtimeDir $dll) -Force
}

Write-Host "== 准备内置运行环境 ==" -ForegroundColor Cyan
$envDir = Join-Path $root "apps\desktop\src-tauri\environment"
if ($BundleEnvironment) {
    New-Item -ItemType Directory -Force $envDir | Out-Null

    $obs = Get-ChildItem $envDir -Filter "OBS-Studio-*.exe" -ErrorAction SilentlyContinue |
        Sort-Object Name -Descending | Select-Object -First 1
    if (-not $obs) {
        Write-Host "   下载 OBS Studio 安装包（约 185 MB）…" -ForegroundColor DarkGray
        $obsUrl = "https://github.com/obsproject/obs-studio/releases/download/33.0.3/OBS-Studio-33.0.3-Windows-x64-Installer.exe"
        $obsPath = Join-Path $envDir "OBS-Studio-33.0.3-Windows-x64-Installer.exe"
        Invoke-WebRequest -Uri $obsUrl -OutFile $obsPath -TimeoutSec 1800
    }

    $vb = Get-ChildItem $envDir -Filter "VBCABLE*.zip" -ErrorAction SilentlyContinue |
        Sort-Object Name -Descending | Select-Object -First 1
    if (-not $vb) {
        Write-Host "   下载 VB-Cable 驱动包……" -ForegroundColor DarkGray
        $vbUrl = "https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack45.zip"
        $vbPath = Join-Path $envDir "VBCABLE_Driver_Pack45.zip"
        Invoke-WebRequest -Uri $vbUrl -OutFile $vbPath -TimeoutSec 600
    }
}

Write-Host "== 构建前端 + 编译 Rust + 生成 NSIS 安装包 ==" -ForegroundColor Cyan
Push-Location "apps\desktop"
try {
    $env:CI = "true"
    $configArgs = @()
    if ($OfflineWebView) {
        Write-Host "   （离线版：内置 WebView2 安装程序，体积会明显变大）" -ForegroundColor DarkGray
        $configArgs += @("--config", "src-tauri/tauri.offline.conf.json")
    }
    if ($BundleEnvironment) {
        Write-Host "   （内置运行环境：OBS Studio + VB-Cable）" -ForegroundColor DarkGray
        $configArgs += @("--config", "src-tauri/tauri.env.conf.json")
    }
    if ($configArgs.Count -gt 0) {
        & pnpm tauri build @configArgs
    } else {
        & pnpm tauri build
    }
    if ($LASTEXITCODE -ne 0) { throw "pnpm tauri build 失败（退出码 $LASTEXITCODE）" }
} finally {
    Pop-Location
}

# Tauri 2 会把产物按 productName 重命名（EchoCat.exe），旧脚本用的是 Cargo 包名产物
$exe = @(
    (Join-Path $root "target\release\EchoCat.exe"),
    (Join-Path $root "target\release\linkcast-desktop.exe")
) | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $exe) { throw "没有找到 target\release\EchoCat.exe 或 linkcast-desktop.exe" }

Write-Host "== 组装便携版 ==" -ForegroundColor Cyan
$portableName = if ($BundleEnvironment) { "EchoCat-win64-with-env" } else { "EchoCat-win64" }
$portable = Join-Path $root "dist\$portableName"
Remove-Item $portable -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $portable | Out-Null

Copy-Item $exe (Join-Path $portable "EchoCat.exe") -Force
Copy-Item (Join-Path $root "target\release\WebView2Loader.dll") $portable -Force
foreach ($dll in @("libstdc++-6.dll", "libgcc_s_seh-1.dll", "libwinpthread-1.dll")) {
    Copy-Item (Join-Path $runtimeDir $dll) $portable -Force
}
if ($BundleEnvironment) {
    Copy-Item $envDir (Join-Path $portable "environment") -Recurse -Force
}

$readme = @"
传声猫 EchoCat 桌面端（便携版）
================================

启动：双击 EchoCat.exe

第一次使用前请确认已安装：
  1. OBS Studio（提供 OBS Virtual Camera）
  2. VB-CABLE（提供 CABLE Output）
  3. Microsoft Edge WebView2 Runtime（Win10/11 一般已自带）

使用步骤：
  1. 打开「设置 → 运行环境」；缺 OBS / VB-Cable 时点「安装」
     （内置版会直接调用随包附带的安装程序，需要管理员权限）
  2. 手机和电脑连同一个 Wi-Fi
  3. 打开手机上的传声猫，会自动出现在电脑「附近的手机」列表
  4. 在电脑上点手机卡片，手机弹出「电脑请求连接」，核对后点「允许」
  5. 电脑端显示「正在传输」即成功；会议软件里摄像头选 OBS Virtual Camera，
     麦克风选 CABLE Output

卸载：直接删除整个文件夹即可（不会写注册表）。
"@
Set-Content -Path (Join-Path $portable "使用说明.txt") -Value $readme -Encoding UTF8

$zipName = if ($BundleEnvironment) { "EchoCat-0.1.6-win64-portable-with-env.zip" } else { "EchoCat-0.1.6-win64-portable.zip" }
$zip = Join-Path $root "dist\$zipName"
Remove-Item $zip -Force -ErrorAction SilentlyContinue
Compress-Archive -Path (Join-Path $portable "*") -DestinationPath $zip -CompressionLevel Optimal

Write-Host ""
Write-Host "== 完成 ==" -ForegroundColor Green
$nsisDir = Join-Path $root "target\release\bundle\nsis"
$setup = Get-ChildItem $nsisDir -Filter "*setup.exe" -ErrorAction SilentlyContinue |
    Sort-Object LastWriteTime -Descending | Select-Object -First 1
if ($setup) {
    $suffix = @()
    if ($BundleEnvironment) { $suffix += "with-env" }
    if ($OfflineWebView) { $suffix += "offline" }
    if ($suffix.Count -gt 0) {
        $renamed = Join-Path $nsisDir ("EchoCat_0.1.6_x64-setup-{0}.exe" -f ($suffix -join "-"))
        Copy-Item $setup.FullName $renamed -Force
        $setup = Get-Item $renamed
    }
    $distName = if ($suffix.Count -gt 0) {
        "EchoCat-0.1.6-win64-setup-{0}.exe" -f ($suffix -join "-")
    } else {
        "EchoCat-0.1.6-win64-setup.exe"
    }
    $distSetup = Join-Path $root "dist\$distName"
    Copy-Item $setup.FullName $distSetup -Force
    Write-Host ("安装包     : {0}  ({1:N2} MB)" -f $setup.FullName, ($setup.Length / 1MB))
    Write-Host ("安装包副本 : {0}  ({1:N2} MB)" -f $distSetup, ((Get-Item $distSetup).Length / 1MB))
}
Write-Host ("便携版目录 : {0}" -f $portable)
Write-Host ("便携版压缩 : {0}  ({1:N2} MB)" -f $zip, ((Get-Item $zip).Length / 1MB))
Write-Host ("桌面端 exe : {0:N2} MB" -f ((Get-Item $exe).Length / 1MB))
