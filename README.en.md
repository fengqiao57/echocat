<p align="center">
  <img src="docs/images/logo.png" alt="EchoCat Logo" width="112" height="112">
</p>

# EchoCat

[简体中文](README.md) | **English**

> Turn your Android phone into a webcam, microphone and speaker for your Windows PC — over local Wi-Fi or a USB cable, low latency, works offline, MIT licensed.

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Platform: Windows + Android](https://img.shields.io/badge/Platform-Windows%2010%2F11%20%2B%20Android%208.0%2B-1a4dff.svg)](#requirements)

- Repository: <https://github.com/fengqiao57/echocat>
- Issues: <https://github.com/fengqiao57/echocat/issues>
- License: [MIT License](LICENSE)

> Note: internal crate names, package names and older documents still use the codename **LinkCast**; the user-facing product name is **传声猫 / EchoCat**.

---

## Screenshots

<p align="center">
  <img src="docs/images/desktop-app.png" alt="EchoCat Windows desktop app: streaming stats, media pipeline and QR pairing" width="760">
</p>
<p align="center"><sub>Windows desktop · live stats, media pipeline and QR pairing</sub></p>

<p align="center">
  <img src="docs/images/mobile-app.png" alt="EchoCat Android app: streaming status, share toggles and camera switch" width="280">
</p>
<p align="center"><sub>Android app · streaming status, share toggles, front/rear camera switch and speaker route</sub></p>

---

## Downloads

Current versions: **Windows v0.1.6** / **Android v0.1.5**.

**[Open GitHub Releases to download all packages](https://github.com/fengqiao57/echocat/releases/tag/v0.1.6)**

### Windows 0.1.6 (Windows 10 / 11 x64)

- [EchoCat-0.1.6-win64-setup.exe](https://github.com/fengqiao57/echocat/releases/download/v0.1.6/EchoCat-0.1.6-win64-setup.exe) — light installer (requires WebView2 Runtime; for PCs that already have OBS / VB-Cable or local playback only)
- [EchoCat-0.1.6-win64-portable.zip](https://github.com/fengqiao57/echocat/releases/download/v0.1.6/EchoCat-0.1.6-win64-portable.zip) — light portable build (no install, uses system WebView2)
- [EchoCat-0.1.6-win64-setup-with-env.exe](https://github.com/fengqiao57/echocat/releases/download/v0.1.6/EchoCat-0.1.6-win64-setup-with-env.exe) — bundled environment installer (includes OBS Studio + VB-Cable, can auto-install on first launch)
- [EchoCat-0.1.6-win64-portable-with-env.zip](https://github.com/fengqiao57/echocat/releases/download/v0.1.6/EchoCat-0.1.6-win64-portable-with-env.zip) — bundled environment portable zip (contains OBS + VB-Cable installers)
- [EchoCat-0.1.6-win64-setup-offline.exe](https://github.com/fengqiao57/echocat/releases/download/v0.1.6/EchoCat-0.1.6-win64-setup-offline.exe) — offline WebView2 installer (for older / trimmed Windows without WebView2)
- [EchoCat-0.1.6-win64-setup-with-env-offline.exe](https://github.com/fengqiao57/echocat/releases/download/v0.1.6/EchoCat-0.1.6-win64-setup-with-env-offline.exe) — fully offline installer (WebView2 + OBS Studio + VB-Cable bundled)

### Android 0.1.5 (Android 8.0+, arm64)

- [EchoCat-0.1.5-android-arm64.apk](https://github.com/fengqiao57/echocat/releases/download/v0.1.6/EchoCat-0.1.5-android-arm64.apk) — Android APK (arm64-v8a)

> Packages that bundle OBS / VB-Cable are large; pick the one you need, or build from source below.

---

## What is EchoCat?

EchoCat is a local peripheral tool that works as a pair of **Windows desktop** and **Android mobile** apps:

- Use your phone camera as a PC webcam (via `OBS Virtual Camera`)
- Use your phone microphone as a PC microphone (via VB-Cable's `CABLE Output`)
- Send your PC audio back to your phone's headphones or speaker

Audio and video travel directly between your phone and PC. Nothing is uploaded to the cloud. No account, no ad SDK.

### Highlights

- **Wi-Fi auto-discovery**: both ends on the same LAN; the phone appears in about 2 seconds. You can also scan a QR code or type a 6-digit pairing code.
- **USB cable connection**: enable *USB tethering* on Android; the desktop shows a **数据线连接的手机 / USB-connected phone** card with a *数据线 (cable)* badge. Click it and approve on the phone — no Wi-Fi required.
- **Camera**: H.264 hardware encoding, 1920×1080 @ 30fps by default; hot-switch between front and rear cameras during streaming (only the camera restarts; audio and connection stay alive).
- **Automatic orientation**: portrait / landscape and front / rear camera transforms are applied automatically (portrait outputs 1080×1920, landscape outputs 1920×1080).
- **Microphone**: 48 kHz Opus, 10 ms audio frames — low latency and low bandwidth.
- **Speaker / PC audio**: PC system audio is sent to the phone; media / voice audio route and strong echo guard are configurable.
- **Privacy-friendly**: no accounts, no ads; the open-source build performs no online update check or telemetry by default.

---

## How it works

```text
┌──────────────────── Android phone ────────────────────┐
│  Kotlin: CameraX / Camera2 → MediaCodec (H.264)       │
│          AudioRecord / AudioTrack (mic / speaker)     │
│  Rust:   signaling, Opus encode, UDP packetization    │
└───────────────────────┬───────────────────────────────┘
                        │  TCP 47120 signaling
                        │  TCP 47130 reverse connect request
                        │  UDP 47121 phone → PC (media)
                        │  UDP 47122 PC → phone (PC audio)
┌───────────────────────┴───────────────────────────────┐
│  Windows PC (Tauri + Rust)                            │
│  H.264 decode → NV12 → rotate / mirror → OBS camera   │
│  Opus decode → VB-Cable / local playback              │
│  signaling, discovery, session state, desktop UI      │
└───────────────────────────────────────────────────────┘
```

- **Wi-Fi**: UDP broadcast discovery; two connection flows are supported — PC clicks the phone card, phone confirms, then the phone connects back to the PC and streams; or the phone scans the PC QR code / enters the IP and pairing code.
- **USB cable**: after enabling USB tethering on Android, Windows creates an RNDIS/NCM virtual adapter and the phone acts as the gateway. The PC connects to port `47130` on that gateway and reuses the same signaling and media protocol.
- **Output layer**: EchoCat does not ship custom drivers. It reuses two mature third-party virtual devices:
  - **OBS Studio** for `OBS Virtual Camera`
  - **VB-Cable** for `CABLE Output`

---

## Requirements

| Side | Requirements |
|---|---|
| Desktop | Windows 10 / 11 x64; WebView2 Runtime (built into Windows 11, usually present on Windows 10) |
| Mobile | Android 8.0+, arm64 (`arm64-v8a`) |
| Optional runtime | OBS Studio (virtual camera) and VB-Cable (virtual microphone); not needed for phone-only playback / speaker use |
| Build host | Windows, Rust stable, MinGW-w64 (GNU target), Node.js 20+, pnpm, JDK 17+, Android SDK, NDK 28.2.13676358, CMake 3.22.1 |

> Prebuilt OBS Studio / VB-Cable installers are not included in this repository. `build-desktop.ps1 -BundleEnvironment` downloads the official installers into `apps/desktop/src-tauri/environment/` (git-ignored) during build if needed.

---

## Quick start

### Wi-Fi

1. Install EchoCat on Windows and on Android; grant camera and microphone permissions on the phone.
2. Put the phone and PC on the same Wi-Fi / LAN.
3. Click the phone card under "附近的手机 / Nearby phones" on the PC; confirm the request and pairing code on the phone.
4. In your meeting app select `OBS Virtual Camera` as the camera and `CABLE Output (VB-Audio Virtual Cable)` as the microphone.
5. On the phone, use "分享内容 / Share" to toggle camera / microphone / speaker and to switch between front and rear cameras.

You can also connect from the phone: tap "扫描二维码 / Scan QR code" and scan the QR code shown on the PC, or enter the PC IP and 6-digit pairing code manually.

### USB cable (no Wi-Fi required)

1. Connect the phone to the PC with a **data-capable** USB cable.
2. On Android enable **USB tethering**:
   - pull down the notification shade → tap the "USB charging" notification → choose file transfer / USB tethering; or
   - open Settings → Connection & sharing / Personal hotspot → enable USB tethering.
3. The desktop shows a **数据线连接的手机** card with a **数据线** badge.
4. Click the card and tap **Allow** on the phone.

> If the USB tethering switch is greyed out: turn off airplane mode and turn on mobile data first; make sure the cable supports data and the USB mode is not "charging only". Some MIUI / HyperOS builds only allow tethering when the phone has an available network.
>
> On first connection, allow Windows Firewall on "Public networks", or open inbound `TCP 47120` (signaling) and `UDP 47121` (media) manually.

---

## Building from source

### 1. Prerequisites

```powershell
# Example: activate your local toolchains in PowerShell (adjust paths)
$env:JAVA_HOME = "C:\Program Files\Java\jdk-17"
$env:ANDROID_HOME = "C:\Android\Sdk"
$env:ANDROID_NDK_HOME = "C:\Android\Sdk\ndk\28.2.13676358"
$env:Path = "$env:ANDROID_HOME\platform-tools;$env:ANDROID_HOME\cmake\3.22.1\bin;$env:JAVA_HOME\bin;" + $env:Path
```

- The desktop app uses Tauri 2. For the Rust GNU target you need MinGW-w64 (`gcc.exe`, `ld.exe`, etc.) on `PATH`, or under `.toolchain\mingw64\bin`.
- Copy `.env.example.ps1` to `.env.ps1` (local, git-ignored) and adjust paths / optional settings.
- Android cross-compilation reads NDK linker paths from `.cargo/config.toml`; copy `.cargo/config.toml.example` to `.cargo/config.toml` and replace the Android NDK path.
- The repository does not ship prebuilt libopus archives under `.prebuilt/`; `build-android.ps1` builds it on first run with the NDK CMake toolchain.

### 2. Desktop (Windows)

```powershell
Copy-Item .env.example.ps1 .env.ps1
cd apps\desktop
pnpm install
cd ..\..
.\build-desktop.ps1
```

`build-desktop.ps1` builds the frontend, compiles Rust in release mode, creates the NSIS installer and assembles portable folders / zip files under `dist\`.

Optional flags:

```powershell
.\build-desktop.ps1 -BundleEnvironment                 # bundle OBS Studio + VB-Cable installers
.\build-desktop.ps1 -OfflineWebView                    # bundle the WebView2 offline installer
.\build-desktop.ps1 -OfflineWebView -BundleEnvironment # fully offline package
```

For development only: `cd apps\desktop && pnpm tauri dev`.

### 3. Android

```powershell
# Build the frontend first so Vite picks up optional VITE_* variables
. .\.env.ps1
cd apps\mobile
pnpm install
pnpm build
cd ..\..

# Build the arm64 Rust library and copy it into the Android project
.\build-android.ps1 -Abi arm64 -Release

# Build the release APK (output under apps\mobile\src-tauri\gen\android\app\build\outputs\apk\arm64\release\)
cd apps\mobile\src-tauri\gen\android
.\gradlew.bat assembleArm64Release
```

Sign the release APK with your own keystore (never commit a keystore):

```powershell
# Example
zipalign -f -p 4 app-arm64-release-unsigned.apk EchoCat-aligned.apk
apksigner sign --ks your-release.keystore --ks-key-alias yourAlias `
  --ks-pass pass:yourStorePassword --key-pass pass:yourKeyPassword `
  --out EchoCat-android-arm64.apk EchoCat-aligned.apk
```

Android versioning is controlled by `apps/mobile/src-tauri/tauri.conf.json` and `apps/mobile/src-tauri/gen/android/app/tauri.properties`; update both for each release.

### Optional configuration (Vite environment variables)

The open-source build does **not** check for updates or send telemetry by default. Update checking and official links are enabled only when you set these variables at build time:

| Variable | Default | Description |
|---|---|---|
| `VITE_UPDATE_API` | empty | Update check endpoint, e.g. `https://your-domain.example/api/update`; leave empty to disable online update checks |
| `VITE_OFFICIAL_SITE` | `https://github.com/fengqiao57/echocat` | "Project homepage" link on the mobile app |
| `VITE_RELEASES_URL` | `https://github.com/fengqiao57/echocat/releases` | Download / releases link |

When `VITE_UPDATE_API` is configured, the client requests:

```http
GET {VITE_UPDATE_API}?device=windows|android&version=<current-version>&client=<random-anonymous-id>
```

and expects JSON:

```json
{
  "updateAvailable": true,
  "latest": "0.2.0",
  "url": "https://example.com/download",
  "notes": "Release notes"
}
```

This repository does **not** include the official update server implementation. Host your own endpoint and allow CORS. See [docs/OPEN_SOURCE.md](docs/OPEN_SOURCE.md) (Chinese).

---

## Project layout

```text
echocat/
├─ apps/
│  ├─ desktop/                 Windows desktop app (Tauri 2 + Svelte 4 + Tailwind)
│  │  ├─ src/                  UI (home / settings / logs)
│  │  └─ src-tauri/            Rust backend: signaling, discovery, media pipeline, output
│  └─ mobile/                  Android app (Tauri 2 + Svelte 4)
│     ├─ src/                  mobile UI and command wrappers
│     ├─ src-tauri/src/        Rust JNI bridge, connect, reverse connect
│     └─ src-tauri/gen/android/ Android project (CameraX / Camera2 Kotlin capture layer)
├─ crates/
│  ├─ linkcast-core/           protocol, signaling, discovery, adaptive latency
│  ├─ linkcast-transport/      UDP fragmentation, FEC, jitter buffer, sender / receiver
│  ├─ linkcast-video/          NV12 conversion / rotation / mirroring, OBS shared-memory output
│  ├─ linkcast-audio/          WASAPI loopback capture, VB-Cable / local playback
│  ├─ linkcast-codec/          H.264 parsing helpers
│  └─ linkcast-opus/           Opus encode / decode wrapper
├─ docs/                       architecture, protocol, latency, dev guide, open-source notes
├─ build-desktop.ps1           Windows build / packaging script
├─ build-android.ps1           Android arm64 build script
├─ .env.example.ps1            optional environment variables
├─ Cargo.toml                  Rust workspace
├─ LICENSE                     MIT License
├─ README.md                   Chinese README
└─ README.en.md                English README (this file)
```

---

## Documentation

- [Open-source repository notes (what was removed, how to customize update service)](docs/OPEN_SOURCE.md)
- [Architecture](docs/architecture.md)
- [Protocol](docs/protocol.md)
- [Latency design](docs/latency.md)
- [Developer guide](docs/dev-guide.md)

*(Most design documents are currently written in Chinese.)*

---

## Contributing

Issues and pull requests are welcome:

1. Fork the repository and create a branch.
2. Run at least:
   ```powershell
   cargo test -p linkcast-core -p linkcast-video --lib
   cargo test -p linkcast-desktop --lib
   cd apps\desktop; pnpm check; pnpm build
   cd ..\mobile; pnpm check; pnpm build
   ```
3. Never commit keys, keystores, real device logs, admin accounts or private deployment configs.
4. Describe your change and verification in the pull request.

---

## Open-source vs. private distribution builds

This repository is a clean source distribution and does **not** contain:

- The official static website, admin dashboard, Cloudflare Pages / Functions / D1 deployment code or config
- The official `/api/update` and `/api/downloads` endpoints or anonymous launch statistics
- Official download / cloud-drive URLs, admin credentials, release certificates / keystores
- Official brand domains, private deployment paths or internal release configuration

Update checks are disabled by default in the open-source build. Maintainers of private builds can enable their own update endpoint with `VITE_UPDATE_API` and related variables described above. See [docs/OPEN_SOURCE.md](docs/OPEN_SOURCE.md) for details.

---

## License and third-party components

- Project code is licensed under the [MIT License](LICENSE).
- **OBS Studio** is an independent third-party project under GPLv2. EchoCat does not modify or embed its source; it only uses the locally installed `OBS Virtual Camera` shared-memory interface. If you redistribute bundled installers, follow GPLv2 and check trademark / redistribution requirements.
- **VB-Cable** is a free third-party virtual audio device by VB-Audio. EchoCat only uses the locally installed CABLE device and does not include its driver source.
- See each Rust / npm dependency for its own license.

## Disclaimer

This software is provided "as is", without warranty of any kind. Use it only for lawful recording, conferencing, live streaming and similar purposes, and comply with your local laws. Do not use it for unauthorized monitoring or privacy violations.
