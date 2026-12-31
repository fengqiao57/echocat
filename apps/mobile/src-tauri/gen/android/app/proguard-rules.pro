# ============================================================
# LinkCast ProGuard / R8 规则
# ============================================================
#
# 核心原则：**凡是被 JNI（Rust 侧）通过反射查找的类和方法，一个都不能改。**
#
# 踩过的坑（release 版真机实测）：
#   java.lang.NoSuchMethodException: StreamController.start
#   → Rust 调 CallStaticObjectMethod 时用了方法名字符串，
#     而 R8 把它改名成 a.a.b.c()，于是找不到。
#   现象：debug 完全正常，release 一连接就报
#         「启动摄像头和麦克风失败」，权限明明都给了。
#
# 所以下面这些 keep 规则不是可选项，是必需的。

# ------------------------------------------------------------
# 1. 所有原生方法（@JvmStatic + native 的桥接入口）
# ------------------------------------------------------------
-keepclasseswithmembernames class * {
    native <methods>;
}

# ------------------------------------------------------------
# 2. LinkCastNative —— Rust 导出的 JNI 函数入口
#    JNI 函数名规则：Java_app_linkcast_mobile_LinkCastNative_<方法名>
#    类名或方法名被改，Rust 的符号就对不上。
# ------------------------------------------------------------
-keep class app.linkcast.mobile.LinkCastNative {
    *;
}

# ------------------------------------------------------------
# 3. StreamController —— Rust 通过静态方法调用它来启动/停止采集
#    涉及：start(Context, String, String) / stopStatic()
# ------------------------------------------------------------
-keep class app.linkcast.mobile.StreamController {
    *;
}

# ------------------------------------------------------------
# 4. 其他被 Rust 反射调用或需要保持类名的
# ------------------------------------------------------------
-keep class app.linkcast.mobile.LifecycleHolder { *; }
-keep class app.linkcast.mobile.StreamingLifecycle { *; }
-keep class app.linkcast.mobile.StreamService { *; }
-keep class app.linkcast.mobile.MainActivity { *; }

# ------------------------------------------------------------
# 5. 采集/编码相关的类
#    它们本身不直接被 JNI 调用，但内部的 MediaCodec/CameraX
#    回调不能被内联或删除，否则会出现「采集启动但无输出」。
# ------------------------------------------------------------
-keep class app.linkcast.mobile.MediaCapture { *; }
-keep class app.linkcast.mobile.*$AudioCapture { *; }
-keep class app.linkcast.mobile.*$VideoEncoder { *; }
-keep class app.linkcast.mobile.*$AudioPlayer { *; }
-keep class app.linkcast.mobile.Camera2Source { *; }
-keep class app.linkcast.mobile.ThermalMonitor { *; }
-keep class app.linkcast.mobile.MulticastHelper { *; }

# 整个 app 包兜底：体积增量很小（不到 100KB），
# 换来「不会再因为混淆挂掉」的确定性。
-keep class app.linkcast.mobile.** { *; }

# ------------------------------------------------------------
# 6. Tauri / WebView 桥接
#    WryActivity 与 @JavascriptInterface 注解的方法都不能改。
# ------------------------------------------------------------
-keepclassmembers class * {
    @android.webkit.JavascriptInterface <methods>;
}
-keep class app.linkcast.mobile.WryActivity { *; }
-keep class app.linkcast.mobile.RustWebView { *; }
-keep class app.linkcast.mobile.RustWebChromeClient { *; }
-keep class app.linkcast.mobile.RustWebViewClient { *; }

# ------------------------------------------------------------
# 7. Kotlin 与反射
# ------------------------------------------------------------
-keepattributes Signature
-keepattributes *Annotation*
-keepattributes InnerClasses
-keepattributes EnclosingMethod

# ------------------------------------------------------------
# 9. ML Kit（扫码识别）
# ------------------------------------------------------------
#
# # 为什么必须保留
#
# ML Kit 用**反射**加载内部注册器：
#   `Class.getDeclaredConstructor().newInstance()`
# 具体类名来自 `ComponentDiscovery` 扫描的元数据，
# 静态分析看不到这个调用，R8 会把构造函数当作死代码删掉。
#
# 真机实测报：
#   `NoSuchMethodException:
#    com.google.mlkit.vision.common.internal.VisionCommonRegistrar.<init>`
# 表现为「扫码界面能打开、也有画面，但一帧都识别不出来」。
#
# 下面几条是 ML Kit 官方文档要求的保留规则。
-keep class com.google.mlkit.** { *; }
-keep class com.google.android.gms.internal.mlkit_vision_** { *; }
-keep class com.google.android.gms.internal.mlkit_vision_common** { *; }

# 保留 ML Kit 注册器的无参构造函数
-keepclassmembers class * implements com.google.firebase.components.ComponentRegistrar {
    <init>();
}
-keep class com.google.mlkit.vision.common.internal.VisionCommonRegistrar { *; }
-keep class com.google.mlkit.vision.barcode.internal.BarcodeRegistrar { *; }
-keep class com.google.mlkit.common.internal.CommonComponentRegistrar { *; }

# 保留所有带 @Keep 注解的类（ML Kit 用它标记入口）
-keep @androidx.annotation.Keep class * { *; }
-keepclasseswithmembers class * {
    @androidx.annotation.Keep <init>(...);
}

# ------------------------------------------------------------
# 8. 保留行号（线上崩溃需要读栈）
# ------------------------------------------------------------
-keepattributes SourceFile,LineNumberTable
-renamesourcefileattribute SourceFile
