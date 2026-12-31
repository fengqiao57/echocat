import java.util.Properties
import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("rust")
}

val tauriProperties = Properties().apply {
    val propFile = file("tauri.properties")
    if (propFile.exists()) {
        propFile.inputStream().use { load(it) }
    }
}

android {
    // compileSdk 37 需要安装 Android 37 platform。
    // 本机 SDK 最高到 android-36，因此降到 36（Android 16）。
    compileSdk = 36
    namespace = "app.linkcast.mobile"
    defaultConfig {
        manifestPlaceholders["usesCleartextTraffic"] = "false"
        // 安装包 ID。namespace 与 Kotlin 包名继续沿用 app.linkcast.mobile：
        // Rust 侧 JNI 符号（Java_app_linkcast_mobile_*）和按类名查找都写死了
        // 这个路径，单独改 namespace 会连带破坏 JNI。
        applicationId = "io.github.fengqiao57.echocat"
        // minSdk 24：覆盖 Android 7.0+，占存量设备 98% 以上。
        // 选 24 而非 21 是因为 AAudio 需要 26+，CameraX 需要 21+，
        // 而 24 是 Tauri 2 的硬性下限。
        minSdk = 24
        // targetSdk 36：与 compileSdk 一致，避免 Play 审核警告。
        targetSdk = 36
        versionCode = tauriProperties.getProperty("tauri.android.versionCode", "1").toInt()
        versionName = tauriProperties.getProperty("tauri.android.versionName", "1.0")

        // 打包 arm64（真机）。模拟器用的 x86_64 在需要时由脚本临时放入
        // jniLibs/x86_64/（见 build-android.ps1）。
        //
        // 为什么不用 splits：AGP 9 下 splits.abi 与 Tauri 插件注入的
        // ndk.abiFilters（armeabi-v7a/x86_64/arm64-v8a/x86）冲突，
        // 直接报 'Conflicting configuration'。
        //
        // 为什么显式写死 arm64-v8a：Tauri 默认会带上 4 个 ABI，
        // 而 jniLibs 里只有 arm64 的 so，其他 ABI 的包会缺库起不来。
        ndk {
            abiFilters += listOf("arm64-v8a", "x86_64")
        }
    }
    buildTypes {
        getByName("debug") {
            manifestPlaceholders["usesCleartextTraffic"] = "true"
            isDebuggable = true
            isJniDebuggable = true
            isMinifyEnabled = false
            packaging {
                jniLibs.keepDebugSymbols.add("*/arm64-v8a/*.so")
                jniLibs.keepDebugSymbols.add("*/armeabi-v7a/*.so")
                jniLibs.keepDebugSymbols.add("*/x86/*.so")
                jniLibs.keepDebugSymbols.add("*/x86_64/*.so")

                // 只保留 arm64-v8a 的原生库。
                //
                // 为什么必须显式排除：
                // ML Kit 的 libbarhopper_v3.so 会同时提供 arm64 与 x86_64 两个版本。
                // 真机只用 arm64，打进去的 x86_64 版白占 5.6MB（APK 从 14MB 涨到 20MB）。
                // splits.abi 在 AGP 9 下与 Tauri 注入的 abiFilters 冲突，
                // 所以用 packaging 的 excludes 直接过滤更稳妥。
                jniLibs.excludes.add("lib/x86_64/**")
                jniLibs.excludes.add("lib/x86/**")
                jniLibs.excludes.add("lib/armeabi-v7a/**")
            }
        }
        getByName("release") {
            optimization {
               enable = true
            }
            proguardFiles(
                *fileTree(".") {
                  include("**/*.pro")
                  exclude("build/**")
                }.files.toTypedArray()
            )
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_1_8
        targetCompatibility = JavaVersion.VERSION_1_8
    }
    buildFeatures {
        buildConfig = true
    }
}

kotlin {
    compilerOptions {
        jvmTarget = JvmTarget.JVM_1_8
    }
}

rust {
    rootDirRel = "../../../"
}

dependencies {
    implementation("androidx.webkit:webkit:1.14.0")
    implementation("androidx.appcompat:appcompat:1.7.1")
    implementation("androidx.activity:activity-ktx:1.10.1")
    implementation("com.google.android.material:material:1.12.0")
    implementation("androidx.lifecycle:lifecycle-process:2.10.0")

    // ============ 传声猫 新增依赖 ============

    // CameraX：负责摄像头采集。
    // 选 1.4.x 是因为它支持 Android 15 的相机权限细粒度控制，
    // 且 SurfaceProvider 能直接喂给 MediaCodec 做硬编（零拷贝）。
    implementation("androidx.camera:camera-core:1.4.2")
    implementation("androidx.camera:camera-camera2:1.4.2")
    implementation("androidx.camera:camera-lifecycle:1.4.2")
    // PreviewView 与 ImageAnalysis 的辅助 API 在 camera-view 里，
    // 扫码界面需要它来显示实时预览
    implementation("androidx.camera:camera-view:1.4.2")

    // Lifecycle：CameraX 的 bindToLifecycle 需要 LifecycleOwner
    implementation("androidx.lifecycle:lifecycle-runtime-ktx:2.8.7")

    // 协程：权限请求、异步启动
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.9.0")

    // 二维码/条码扫描（扫码配对用）
    //
    // 选 ML Kit 而不是 ZXing：
    // - ML Kit 的 bundled 版本把模型打进 APK，完全离线，识别率明显更高
    // - ZXing 依赖 CameraX 自己处理预览回调，代码量大且弱光下效果差
    // - 体积代价约 2.5MB（模型 1.8MB + 代码 0.7MB），可接受
    implementation("com.google.mlkit:barcode-scanning:17.3.0")

    testImplementation("junit:junit:4.13.2")
    androidTestImplementation("androidx.test.ext:junit:1.1.4")
    androidTestImplementation("androidx.test.espresso:espresso-core:3.5.0")
}

apply(from = file("tauri.build.gradle.kts"))
