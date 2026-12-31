# Build LinkCast for Android
#
# Usage:
#   .\build-android.ps1                # arm64-v8a (most devices)
#   .\build-android.ps1 -Abi armv7     # older 32-bit devices
#   .\build-android.ps1 -Abi x86_64    # emulator
#
# How libopus is handled:
#   audiopus_sys builds libopus via CMake, which fails on Windows + NDK
#   because CMake cannot execute the NDK's `.cmd` compiler wrappers.
#   Instead we pre-build libopus.a with CMake once (see .prebuilt/),
#   then point audiopus_sys at it via LIBOPUS_LIB_DIR + LIBOPUS_STATIC.
#   This also enables NEON optimizations and avoids rebuilding opus each time.

param(
    [ValidateSet("arm64", "armv7", "x86_64")]
    [string]$Abi = "arm64",
    [switch]$Release,
    [switch]$RebuildOpus
)

$ErrorActionPreference = "Stop"

$ProjectRoot = Split-Path -Parent $MyInvocation.MyCommand.Path
if (Test-Path (Join-Path $ProjectRoot ".env.ps1")) { . (Join-Path $ProjectRoot ".env.ps1") }
if (-not $env:ANDROID_HOME) { throw "ANDROID_HOME is not set. Copy .env.example.ps1 to .env.ps1 and configure it." }
if (-not $env:ANDROID_NDK_HOME) { $env:ANDROID_NDK_HOME = Join-Path $env:ANDROID_HOME "ndk\28.2.13676358" }
$env:ANDROID_NDK_ROOT = $env:ANDROID_NDK_HOME
$Ndk = $env:ANDROID_NDK_HOME
$NdkBin = "$Ndk\toolchains\llvm\prebuilt\windows-x86_64\bin"
$CmakeBin = Join-Path $env:ANDROID_HOME "cmake\3.22.1\bin"
$ToolchainFile = "$Ndk\build\cmake\android.toolchain.cmake"
$Prebuilt = "$ProjectRoot\.prebuilt"

if (-not (Test-Path $NdkBin)) { throw "NDK not found: $NdkBin" }
if (-not (Test-Path $CmakeBin)) { throw "CMake not found: $CmakeBin" }

$env:Path = "$CmakeBin;$NdkBin;$ProjectRoot\.toolchain\mingw64\bin;$env:USERPROFILE\.cargo\bin;" + $env:Path
$env:ANDROID_NDK_HOME = $Ndk
$env:ANDROID_NDK_ROOT = $Ndk

switch ($Abi) {
    "arm64" {
        $Target = "aarch64-linux-android"
        $AbiName = "arm64-v8a"
        $EnvKey = "aarch64_linux_android"
        $OpusDir = "opus-arm64"
    }
    "armv7" {
        $Target = "armv7-linux-androideabi"
        $AbiName = "armeabi-v7a"
        $EnvKey = "armv7_linux_androideabi"
        $OpusDir = "opus-armv7"
    }
    "x86_64" {
        $Target = "x86_64-linux-android"
        $AbiName = "x86_64"
        $EnvKey = "x86_64_linux_android"
        $OpusDir = "opus-x86_64"
    }
}

# ---- Step 1: ensure prebuilt libopus.a exists ----
$OpusInstall = "$Prebuilt\$OpusDir-install"
$OpusLib = "$OpusInstall\lib\libopus.a"

if ($RebuildOpus -or -not (Test-Path $OpusLib)) {
    Write-Host "=== Prebuilding libopus ($AbiName) ===" -ForegroundColor Yellow

    # Locate opus sources inside the cargo registry
    $OpusSrcDir = Get-ChildItem "$env:USERPROFILE\.cargo\registry\src\*\audiopus_sys-*\opus" -Directory -ErrorAction SilentlyContinue |
        Select-Object -First 1
    if (-not $OpusSrcDir) { throw "opus sources not found; run 'cargo fetch' first" }

    $buildDir = "$Prebuilt\$OpusDir-build"
    if (Test-Path $buildDir) { Remove-Item $buildDir -Recurse -Force }

    $cfgArgs = @(
        "-S", $OpusSrcDir.FullName,
        "-B", $buildDir,
        "-G", "Ninja",
        "-DCMAKE_TOOLCHAIN_FILE=$ToolchainFile",
        "-DANDROID_ABI=$AbiName",
        "-DANDROID_PLATFORM=android-21",
        "-DCMAKE_BUILD_TYPE=Release",
        "-DOPUS_BUILD_SHARED_LIBRARY=OFF",
        "-DOPUS_BUILD_TESTING=OFF",
        "-DOPUS_BUILD_PROGRAMS=OFF",
        "-DCMAKE_INSTALL_PREFIX=$OpusInstall"
    )
    & cmake @cfgArgs | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "cmake configure failed for opus" }

    & cmake --build $buildDir | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "cmake build failed for opus" }

    & cmake --install $buildDir | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "cmake install failed for opus" }

    if (-not (Test-Path $OpusLib)) { throw "libopus.a not produced at $OpusLib" }
    Write-Host "    libopus.a ready: $OpusLib" -ForegroundColor DarkGray
}

# ---- Step 2: point audiopus_sys at the prebuilt static lib ----
# Two quirks discovered here:
#   1. audiopus_sys emits `-L native={LIBOPUS_LIB_DIR}/lib`, so pass the
#      install *prefix*, not the lib/ directory.
#   2. The GNU-host rustc does not resolve `-l static=opus` for the Android
#      target on its own, so we add an explicit RUSTFLAGS -L native search path.
$env:LIBOPUS_LIB_DIR = "$OpusInstall"
$env:LIBOPUS_STATIC = "1"
$env:RUSTFLAGS = "-L native=$OpusInstall\lib"

# cc-rs compiler env (for openh264 C++ code — it still uses cc, not CMake)
$Clang = "$NdkBin\clang.exe"
$ClangXX = "$NdkBin\clang++.exe"
Set-Item -Path "env:CC_$EnvKey" -Value $Clang
Set-Item -Path "env:CXX_$EnvKey" -Value $ClangXX
Set-Item -Path "env:AR_$EnvKey" -Value "$NdkBin\llvm-ar.exe"

Write-Host "=== Building for Android: $AbiName ($Target) ===" -ForegroundColor Cyan

$cargoArgs = @("build", "-p", "linkcast-mobile-app", "--target", $Target, "--lib")
if ($Release) { $cargoArgs += "--release" }

Push-Location $ProjectRoot
try {
    & cargo @cargoArgs
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }
} finally {
    Pop-Location
}

$outDir = if ($Release) { "release" } else { "debug" }
$so = "$ProjectRoot\target\$Target\$outDir\liblinkcast_mobile_app_lib.so"
if (-not (Test-Path $so)) { throw "Artifact not found: $so" }

$size = [math]::Round((Get-Item $so).Length / 1MB, 2)
Write-Host ""
Write-Host "OK: $so" -ForegroundColor Green
Write-Host "    $size MB  $AbiName" -ForegroundColor DarkGray

# ---- Step 3: copy the .so into the Gradle jniLibs directory ----
#
# Why we do this ourselves:
#   `tauri android build` normally copies target/<triple>/<profile>/lib*.so
#   into app/src/main/jniLibs/<abi>/. We bypass that pipeline (see BuildTask.kt),
#   so for anything other than arm64-v8a the directory never gets created and
#   the APK silently ships without the Rust library -> UnsatisfiedLinkError
#   on startup ("liblinkcast_mobile_app_lib.so not found").
$JniDir = "$ProjectRoot\apps\mobile\src-tauri\gen\android\app\src\main\jniLibs\$AbiName"
$JniSo = "$JniDir\liblinkcast_mobile_app_lib.so"

New-Item -ItemType Directory -Path $JniDir -Force | Out-Null

# 先删除再复制：如果目标文件正被 Gradle/Android Studio 占用，
# Copy-Item -Force 会**静默失败**或写成 0 字节（踩过：APK 里塞了个空 so，
# 启动报 UnsatisfiedLinkError，但构建全程没有报错）。
Remove-Item -LiteralPath $JniSo -Force -ErrorAction SilentlyContinue
Copy-Item -LiteralPath $so -Destination $JniSo -Force

# 校验：大小必须与源文件一致，否则直接失败而不是产出坏包。
$srcSize = (Get-Item -LiteralPath $so).Length
$dstSize = if (Test-Path -LiteralPath $JniSo) { (Get-Item -LiteralPath $JniSo).Length } else { 0 }
if ($dstSize -ne $srcSize) {
    throw "复制失败：$JniSo 大小 $dstSize != 源 $srcSize（目标可能被占用，请先关闭 Gradle/Android Studio）"
}
$dstMb = [math]::Round($dstSize / 1MB, 2)
Write-Host "    copied to $JniDir ($dstMb MB)" -ForegroundColor DarkGray
