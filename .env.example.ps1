# 复制本文件为 .env.ps1 后按本机环境修改（.env.ps1 已被 .gitignore 忽略）
# 用法：在项目根目录执行  .\.env.ps1

$ProjectRoot = Split-Path -Parent $MyInvocation.MyCommand.Path

# ---- 工具链（按你的实际安装路径修改）----
# $env:JAVA_HOME = "C:\Program Files\Java\jdk-17"
# $env:ANDROID_HOME = "C:\Android\Sdk"
# $env:ANDROID_NDK_HOME = "C:\Android\Sdk\ndk\28.2.13676358"
# $env:ANDROID_NDK_ROOT = $env:ANDROID_NDK_HOME

# MinGW-w64（Rust GNU target 需要 gcc/ld）；如果已加入系统 PATH 可注释掉
if (Test-Path "$ProjectRoot\.toolchain\mingw64\bin") {
    $env:Path = "$ProjectRoot\.toolchain\mingw64\bin;" + $env:Path
}
$env:Path = "$env:USERPROFILE\.cargo\bin;" + $env:Path

if ($env:ANDROID_HOME) {
    $env:ANDROID_SDK_ROOT = $env:ANDROID_HOME
    $env:Path = "$env:ANDROID_HOME\platform-tools;$env:ANDROID_HOME\cmake\3.22.1\bin;" + $env:Path
}

# ---- 可选：在线更新服务 / 链接（开源版默认全部关闭或指向本仓库）----
# 不设置 VITE_UPDATE_API 时，客户端不会发起任何更新检查或统计请求。
# $env:VITE_UPDATE_API = "https://your-domain.example/api/update"
# $env:VITE_OFFICIAL_SITE = "https://github.com/fengqiao57/echocat"
# $env:VITE_RELEASES_URL = "https://github.com/fengqiao57/echocat/releases"
