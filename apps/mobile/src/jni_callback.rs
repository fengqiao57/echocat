//! JNI 回调：Rust → Kotlin
//!
//! # 为什么需要反向调用
//!
//! Tauri 命令在 Rust 侧执行，但摄像头、麦克风只能由 Kotlin 控制。
//! 因此 `connect_desktop` 命令需要回调 Kotlin 来启动采集。
//!
//! # 实现方式
//!
//! Kotlin 侧在 MainActivity.onCreate 里注册 JavaVM 与类引用，
//! Rust 通过 `JavaVM::attach_current_thread` 调用静态方法。
//!
//! 为规避 jni 0.21 中字符串/签名类型 API 的变动，
//! 这里统一用 `CallStaticObjectMethodA` 风格的原始调用。

#![cfg(target_os = "android")]

use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::{Mutex, OnceLock};

use jni::objects::{GlobalRef, JClass, JObject, JString};
use jni::{JNIEnv, JavaVM};

static CONTROLLER: OnceLock<GlobalRef> = OnceLock::new();
static VM: OnceLock<JavaVM> = OnceLock::new();

/// 由 Kotlin 在 MainActivity.onCreate 中调用。
#[no_mangle]
pub extern "system" fn Java_app_linkcast_mobile_LinkCastNative_registerController(
    mut env: JNIEnv,
    _class: JClass,
) {
    if VM.get().is_none() {
        if let Ok(vm) = env.get_java_vm() {
            let _ = VM.set(vm);
            log::info!("已注册 JavaVM");
        }
    }

    if CONTROLLER.get().is_none() {
        match env.find_class("app/linkcast/mobile/StreamController") {
            Ok(class) => match env.new_global_ref(&class) {
                Ok(global) => {
                    let _ = CONTROLLER.set(global);
                    log::info!("已注册 StreamController");

                    // 启动反向监听：接受 PC 主动连接
                    crate::reverse::start_reverse_listener();

                    // 注册完成后立即启动局域网广播。
                    //
                    // # 为什么在启动时广播，而不是连接后才广播
                    //
                    // PC 的「附近的手机」列表需要手机主动广播才能填充。
                    // 如果只在连接后广播，「发现」这个功能就失去意义了 ——
                    // 用户本来就是想先找到设备。
                    //
                    // 所以打开 App 就开始广播，PC 立刻能看到这台手机。
                    let name = device_name();
                    crate::jni_bridge::start_announce(name, 47120);
                }
                Err(e) => log::warn!("创建全局引用失败: {e}"),
            },
            Err(e) => log::warn!("找不到 StreamController 类: {e}"),
        }
    }
}

/// 取出并清除当前线程上挂起的 Java 异常，返回可读描述（如 `java.lang.SecurityException: ...`）。
///
/// # 为什么必须检查
///
/// Kotlin 方法抛异常时，`CallStaticObjectMethodA` 返回 null **并且**在 JNI 线程上留下
/// 一个挂起异常。调用方若不检查异常，只看到「返回 null」，会把抛异常误判成「成功」，
/// 于是手机端静默不动、没有任何提示，电脑端只能等到 15 秒超时。
fn take_pending_exception(env: &mut JNIEnv) -> Option<String> {
    if !env.exception_check().unwrap_or(false) {
        return None;
    }
    let throwable = env.exception_occurred().ok();
    let _ = env.exception_clear();
    let Some(throwable) = throwable else {
        return Some("(挂起异常无法读取)".into());
    };
    let mut desc = match env.call_method(
        &throwable,
        "toString",
        "()Ljava/lang/String;",
        &[],
    ) {
        Ok(v) => match v.l() {
            Ok(obj) => {
                let js = unsafe { JString::from_raw(obj.as_raw()) };
                env.get_string(&js).map(Into::into).unwrap_or_default()
            }
            Err(_) => String::new(),
        },
        Err(e) => format!("(读取异常信息失败: {e})"),
    };
    // toString() 自身也抛异常时清掉，避免污染后续 JNI 调用
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
    if desc.is_empty() {
        desc = "(异常无描述)".into();
    }
    Some(desc)
}

/// 回调 Kotlin 启动采集，成功返回 `Ok(())`，失败返回具体原因（供日志与 Toast 展示）。
pub fn call_start_result(_context_ptr: i64, host: &str, code: &str) -> Result<(), String> {
    let Some(vm) = VM.get() else {
        return Err("JavaVM 未注册（registerController 未被调用？）".into());
    };
    let Some(controller) = CONTROLLER.get() else {
        return Err("StreamController 未注册".into());
    };

    let Ok(mut env) = vm.attach_current_thread() else {
        return Err("附着 JNI 线程失败".into());
    };

    // jni 0.21 的 call_static_method 对签名类型很敏感，
    // 改用底层 JNI 函数，签名用 CStr 传递最稳妥。
    let result = (|| -> Result<(), String> {
        let host_js = env
            .new_string(host)
            .map_err(|e| format!("创建 host 字符串失败: {e}"))?;
        let code_js = env
            .new_string(code)
            .map_err(|e| format!("创建配对码字符串失败: {e}"))?;

        let class = JClass::from(unsafe { JObject::from_raw(controller.as_obj().as_raw()) });

        let sig = std::ffi::CString::new(
            "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
        )
        .map_err(|e| format!("签名无效: {e}"))?;
        let name = std::ffi::CString::new("start").map_err(|e| format!("方法名无效: {e}"))?;

        let jni_env = env.get_native_interface();
        let class_raw = class.as_raw();

        let method_id = unsafe {
            ((**jni_env).GetStaticMethodID).expect("GetStaticMethodID")(
                jni_env,
                class_raw,
                name.as_ptr(),
                sig.as_ptr(),
            )
        };
        if method_id.is_null() {
            // 方法不存在时清掉挂起的 NoSuchMethodError，避免后续调用连锁失败
            let detail = take_pending_exception(&mut env);
            let _ = env.exception_clear();
            return Err(match detail {
                Some(d) => format!("找不到 StreamController.start 方法（{d}）"),
                None => "找不到 StreamController.start 方法（检查 ProGuard keep 规则）".into(),
            });
        }

        let args = [
            jni::sys::jvalue { l: std::ptr::null_mut() }, // context = null
            jni::sys::jvalue { l: host_js.as_raw() },
            jni::sys::jvalue { l: code_js.as_raw() },
        ];

        let ret = unsafe {
            ((**jni_env).CallStaticObjectMethodA).expect("CallStaticObjectMethodA")(
                jni_env,
                class_raw,
                method_id,
                args.as_ptr(),
            )
        };

        // 关键：先检查挂起异常。Kotlin 抛异常时返回值同样是 null，
        // 不检查就会把「抛异常」误当成「成功」。
        if let Some(ex) = take_pending_exception(&mut env) {
            return Err(format!("Kotlin 抛出异常: {ex}"));
        }

        if ret.is_null() {
            return Ok(());
        }

        // 非 null：Kotlin 返回了可读的错误信息
        let err_obj = unsafe { JString::from_raw(ret) };
        let err: String = env
            .get_string(&err_obj)
            .map(Into::into)
            .unwrap_or_else(|_| "(无法读取错误信息)".into());
        Err(err)
    })();

    if let Err(e) = &result {
        log::error!("Kotlin 启动采集失败: {e}");
    }
    result
}

/// 回调 Kotlin 启动采集。返回 true 表示成功启动。
pub fn call_start(context_ptr: i64, host: &str, code: &str) -> bool {
    call_start_result(context_ptr, host, code).is_ok()
}

/// 回调 Kotlin 停止采集。
pub fn call_stop() -> bool {
    let Some(vm) = VM.get() else {
        return false;
    };
    let Some(controller) = CONTROLLER.get() else {
        return false;
    };

    let Ok(mut env) = vm.attach_current_thread() else {
        return false;
    };

    let class = JClass::from(unsafe { JObject::from_raw(controller.as_obj().as_raw()) });
    let sig = match std::ffi::CString::new("()V") {
        Ok(s) => s,
        Err(_) => return false,
    };
    let name = match std::ffi::CString::new("stopStatic") {
        Ok(s) => s,
        Err(_) => return false,
    };

    let jni_env = env.get_native_interface();
    let class_raw = class.as_raw();

    let method_id = unsafe {
        ((**jni_env).GetStaticMethodID).expect("GetStaticMethodID")(jni_env, class_raw, name.as_ptr(), sig.as_ptr())
    };
    if method_id.is_null() {
        let _ = env.exception_clear();
        return false;
    }

    unsafe {
        ((**jni_env).CallStaticVoidMethodA).expect("CallStaticVoidMethodA")(
            jni_env,
            class_raw,
            method_id,
            std::ptr::null(),
        );
    }
    if let Some(ex) = take_pending_exception(&mut env) {
        log::error!("Kotlin StreamController.stopStatic 抛出异常: {ex}");
        return false;
    }
    true
}

// ============================================================
// 下行音频播放回调：Rust → Kotlin AudioPlayer.write
// ============================================================

/// 最近一次播放回调的错误信息（避免每帧都打日志刷屏）。
static PLAY_ERROR_LOGGED: AtomicBool = AtomicBool::new(false);

/// 缓存 `StreamController.playPcmStatic([B)V` 的 method id（每次下行帧不再查表）。
static PLAY_METHOD: AtomicPtr<core::ffi::c_void> = AtomicPtr::new(std::ptr::null_mut());

/// 把一段 PCM 交给 Kotlin 播放。
///
/// # 这条路径与 `call_start` 的区别
///
/// `call_start` 是「一次性」的控制调用；这里是**每 20ms 一次**的热路径，
/// 所以：
/// - 不构造 anyhow::Error（避免频繁分配）
/// - 错误只记录一次（`PLAY_ERROR_LOGGED`），不刷屏
/// - 方法 ID 每次都查（JNI 有缓存，开销很小；比维护跨线程缓存更安全）
///
/// # 参数
///
/// `pcm` 是 16bit 单声道 48kHz，与 `AudioPlayer` 的 AudioTrack 配置一致。
pub fn call_play_audio(pcm: &[u8]) {
    let (Some(vm), Some(controller)) = (VM.get(), CONTROLLER.get()) else {
        return;
    };

    let Ok(mut env) = vm.attach_current_thread() else {
        return;
    };

    let result = (|| -> Result<(), String> {
        let array = env
            .byte_array_from_slice(pcm)
            .map_err(|e| format!("创建字节数组失败: {e}"))?;

        let class = JClass::from(unsafe { JObject::from_raw(controller.as_obj().as_raw()) });

        let jni_env = env.get_native_interface();
        let class_raw = class.as_raw();

        let cached = PLAY_METHOD.load(Ordering::Relaxed);
        let method_id = if cached.is_null() {
            let sig = b"([B)V\0";
            let name = b"playPcmStatic\0";
            let found = unsafe {
                ((**jni_env).GetStaticMethodID).expect("GetStaticMethodID")(
                    jni_env,
                    class_raw,
                    name.as_ptr() as *const _,
                    sig.as_ptr() as *const _,
                )
            };
            if found.is_null() {
                let _ = env.exception_clear();
                return Err(
                    "找不到 StreamController.playPcmStatic([B)V —— 检查 ProGuard 是否保留了该类"
                        .into(),
                );
            }
            PLAY_METHOD.store(found as *mut core::ffi::c_void, Ordering::Relaxed);
            found
        } else {
            cached as jni::sys::jmethodID
        };

        let args = [jni::sys::jvalue { l: array.as_raw() }];
        unsafe {
            ((**jni_env).CallStaticVoidMethodA)
                .expect("CallStaticVoidMethodA")(jni_env, class_raw, method_id, args.as_ptr());
        }

        // 如果 Kotlin 侧抛了异常，这里要清掉，否则下一次 JNI 调用会连锁失败
        if let Some(ex) = take_pending_exception(&mut env) {
            return Err(format!("Kotlin playPcmStatic 抛出异常: {ex}"));
        }

        Ok(())
    })();

    if let Err(e) = result {
        if !PLAY_ERROR_LOGGED.swap(true, Ordering::Relaxed) {
            log::error!("下行播放失败（后续同类错误不再重复打印）: {e}");
        }
    }
}

/// 连接断开时清掉错误标志，下次连接重新开始记录。
pub fn reset_play_audio_error() {
    PLAY_ERROR_LOGGED.store(false, Ordering::Relaxed);
}

/// 读取设备型号、Android 版本、设备 ID。
///
/// 返回 `(型号, 版本, 设备ID)`，读取失败时回退到占位值。
///
/// # 设备 ID 为什么由 Kotlin 提供
///
/// Rust 侧想持久化 ID 需要可写目录，但 `/data/local/tmp` 对普通 App
/// 不可写（真机实测写失败）。结果每次启动都生成新 ID，
/// PC 的「附近设备」里就会出现多台同名设备。
///
/// Kotlin 拿得到 `filesDir`，由它生成并缓存最可靠。
pub fn call_device_info() -> (String, String, String) {
    let fallback = (
        "Android 设备".to_string(),
        "未知".to_string(),
        String::new(),
    );

    let (Some(vm), Some(controller)) = (VM.get(), CONTROLLER.get()) else {
        return fallback;
    };
    let Ok(mut env) = vm.attach_current_thread() else {
        return fallback;
    };

    let raw = (|| -> Result<String, String> {
        let class = JClass::from(unsafe { JObject::from_raw(controller.as_obj().as_raw()) });
        let sig = std::ffi::CString::new("()Ljava/lang/String;").map_err(|e| e.to_string())?;
        let name = std::ffi::CString::new("getDeviceInfo").map_err(|e| e.to_string())?;

        let jni_env = env.get_native_interface();
        let class_raw = class.as_raw();

        let method_id = unsafe {
            ((**jni_env).GetStaticMethodID)
                .expect("GetStaticMethodID")(jni_env, class_raw, name.as_ptr(), sig.as_ptr())
        };
        if method_id.is_null() {
            let _ = env.exception_clear();
            return Err("找不到 StreamController.getDeviceInfo".into());
        }

        let ret = unsafe {
            ((**jni_env).CallStaticObjectMethodA)
                .expect("CallStaticObjectMethodA")(jni_env, class_raw, method_id, std::ptr::null())
        };
        if let Some(ex) = take_pending_exception(&mut env) {
            return Err(format!("Kotlin getDeviceInfo 抛出异常: {ex}"));
        }
        if ret.is_null() {
            return Err("getDeviceInfo 返回 null".into());
        }

        let js = unsafe { JString::from_raw(ret) };
        let s: String = env
            .get_string(&js)
            .map(Into::into)
            .unwrap_or_else(|_| String::new());
        Ok(s)
    })();

    match raw {
        Ok(s) if !s.is_empty() => {
            let mut parts = s.split('|');
            let model = parts.next().unwrap_or("").trim().to_string();
            let version = parts.next().unwrap_or("").trim().to_string();
            let id = parts.next().unwrap_or("").trim().to_string();
            (
                if model.is_empty() { fallback.0 } else { model },
                if version.is_empty() { fallback.1 } else { version },
                id,
            )
        }
        _ => fallback,
    }
}
// ============================================================
// 扫码：Rust ↔ Kotlin
// ============================================================

/// 扫码结果。由 Kotlin 的 ScanActivity 写入。
static SCAN_RESULT: Mutex<Option<String>> = Mutex::new(None);

/// 启动扫码界面。返回 true 表示已拉起。
pub fn scan_start() -> bool {
    let (Some(vm), Some(controller)) = (VM.get(), CONTROLLER.get()) else {
        return false;
    };
    let Ok(mut env) = vm.attach_current_thread() else {
        return false;
    };

    (|| -> Result<bool, String> {
        let class = JClass::from(unsafe { JObject::from_raw(controller.as_obj().as_raw()) });
        let sig = std::ffi::CString::new("()Z").map_err(|e| e.to_string())?;
        let name = std::ffi::CString::new("startScan").map_err(|e| e.to_string())?;

        let jni_env = env.get_native_interface();
        let class_raw = class.as_raw();

        let method_id = unsafe {
            ((**jni_env).GetStaticMethodID)
                .expect("GetStaticMethodID")(jni_env, class_raw, name.as_ptr(), sig.as_ptr())
        };
        if method_id.is_null() {
            let _ = env.exception_clear();
            return Err("找不到 StreamController.startScan".into());
        }

        let ret = unsafe {
            ((**jni_env).CallStaticBooleanMethodA)
                .expect("CallStaticBooleanMethodA")(jni_env, class_raw, method_id, std::ptr::null())
        };
        if let Some(ex) = take_pending_exception(&mut env) {
            return Err(format!("Kotlin startScan 抛出异常: {ex}"));
        }
        Ok(ret != 0)
    })()
    .unwrap_or_else(|e| {
        log::error!("启动扫码失败: {e}");
        false
    })
}

/// 扫码界面是否还在前台。
pub fn scan_is_open() -> bool {
    let (Some(vm), Some(controller)) = (VM.get(), CONTROLLER.get()) else {
        return false;
    };
    let Ok(mut env) = vm.attach_current_thread() else {
        return false;
    };

    (|| -> Result<bool, String> {
        let class = JClass::from(unsafe { JObject::from_raw(controller.as_obj().as_raw()) });
        let sig = std::ffi::CString::new("()Z").map_err(|e| e.to_string())?;
        let name = std::ffi::CString::new("isScanning").map_err(|e| e.to_string())?;

        let jni_env = env.get_native_interface();
        let class_raw = class.as_raw();

        let method_id = unsafe {
            ((**jni_env).GetStaticMethodID)
                .expect("GetStaticMethodID")(jni_env, class_raw, name.as_ptr(), sig.as_ptr())
        };
        if method_id.is_null() {
            let _ = env.exception_clear();
            return Err("找不到 StreamController.isScanning".into());
        }

        let ret = unsafe {
            ((**jni_env).CallStaticBooleanMethodA)
                .expect("CallStaticBooleanMethodA")(jni_env, class_raw, method_id, std::ptr::null())
        };
        if let Some(ex) = take_pending_exception(&mut env) {
            return Err(format!("Kotlin isScanning 抛出异常: {ex}"));
        }
        Ok(ret != 0)
    })()
    .unwrap_or(false)
}

/// 取出扫码结果（一次性）。
///
/// # 数据来源
///
/// Kotlin 的 `ScanActivity` 扫到码后调用
/// `LinkCastNative.onScanResult(String)`，对应的 JNI 函数把内容写进 SCAN_RESULT。
pub fn scan_take() -> Option<String> {
    SCAN_RESULT.lock().ok().and_then(|mut g| g.take())
}

/// 清空残留结果。
pub fn scan_clear() {
    if let Ok(mut g) = SCAN_RESULT.lock() {
        *g = None;
    }
}

/// Kotlin → Rust：扫码完成，回传内容。
///
/// JNI 命名规则：Java_app_linkcast_mobile_LinkCastNative_onScanResult
#[no_mangle]
pub extern "system" fn Java_app_linkcast_mobile_LinkCastNative_onScanResult(
    mut env: JNIEnv,
    _class: JClass,
    value: JString,
) {
    let s: String = match env.get_string(&value) {
        Ok(v) => v.into(),
        Err(_) => return,
    };
    log::info!("收到扫码结果: {s}");
    if let Ok(mut g) = SCAN_RESULT.lock() {
        *g = Some(s);
    }
}

/// 取本机设备名（用于广播和握手上报）。
///
/// 调 Kotlin 的 `StreamController.getDeviceInfo()`，返回 `"型号|版本"`，
/// 这里只取型号部分。失败时回退到 "Android 手机"。
pub fn device_name() -> String {
    let (model, _ver, _id) = call_device_info();
    if model.is_empty() {
        "Android 手机".to_string()
    } else {
        model
    }
}

// ============================================================
// 反向连接：JNI 桥接
// ============================================================

/// 用户的连接决定：None=未决定，Some(true)=允许，Some(false)=拒绝
static CONNECT_DECISION: Mutex<Option<bool>> = Mutex::new(None);

/// 最近一次配对码（回连时需要）
static LAST_PAIRING_CODE: Mutex<Option<String>> = Mutex::new(None);

/// 记录最近一次使用的配对码，供「PC 主动连接」时回连使用。
pub fn set_last_pairing_code(code: &str) {
    if let Ok(mut g) = LAST_PAIRING_CODE.lock() {
        *g = Some(code.to_string());
    }
}

/// 读取最近一次配对码。
pub fn last_pairing_code() -> String {
    LAST_PAIRING_CODE
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .unwrap_or_default()
}

/// 通知 Kotlin：有 PC 请求连接，请弹窗。
///
/// 调 `StreamController.onConnectRequest(String pcName, String ip, String code)`。
///
/// 带上 `code` 是为了让弹窗能显示配对码 —— 用户核对电脑上显示的码
/// 与手机上一致，才点「允许」。这是防「被陌生人连上摄像头」的关键一步。
pub fn notify_connect_request(pc_name: &str, ip: &str, code: &str) {
    let (Some(vm), Some(controller)) = (VM.get(), CONTROLLER.get()) else {
        return;
    };
    let Ok(mut env) = vm.attach_current_thread() else {
        return;
    };

    if let Err(e) = (|| -> Result<(), String> {
        let name_js = env.new_string(pc_name).map_err(|e| e.to_string())?;
        let ip_js = env.new_string(ip).map_err(|e| e.to_string())?;
        let code_js = env.new_string(code).map_err(|e| e.to_string())?;

        let class = JClass::from(unsafe { JObject::from_raw(controller.as_obj().as_raw()) });
        let sig =
            std::ffi::CString::new("(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)V")
                .map_err(|e| e.to_string())?;
        let mname = std::ffi::CString::new("onConnectRequest").map_err(|e| e.to_string())?;

        let jni_env = env.get_native_interface();
        let class_raw = class.as_raw();

        let mid = unsafe {
            ((**jni_env).GetStaticMethodID)
                .expect("GetStaticMethodID")(jni_env, class_raw, mname.as_ptr(), sig.as_ptr())
        };
        if mid.is_null() {
            let _ = env.exception_clear();
            return Err("找不到 StreamController.onConnectRequest".into());
        }

        let args = [
            jni::sys::jvalue {
                l: name_js.as_raw(),
            },
            jni::sys::jvalue { l: ip_js.as_raw() },
            jni::sys::jvalue {
                l: code_js.as_raw(),
            },
        ];
        unsafe {
            ((**jni_env).CallStaticVoidMethodA)
                .expect("CallStaticVoidMethodA")(jni_env, class_raw, mid, args.as_ptr());
        }

        if let Some(ex) = take_pending_exception(&mut env) {
            return Err(format!("Kotlin onConnectRequest 抛出异常: {ex}"));
        }
        Ok(())
    })() {
        log::error!("通知手机弹窗失败: {e}");
    }
}

/// Kotlin → Rust：用户点了「允许」或「拒绝」。
///
/// JNI 名：Java_app_linkcast_mobile_LinkCastNative_onConnectDecision
#[no_mangle]
pub extern "system" fn Java_app_linkcast_mobile_LinkCastNative_onConnectDecision(
    _env: JNIEnv,
    _class: JClass,
    accepted: jni::sys::jboolean,
) {
    let ok = accepted != 0;
    log::info!("用户{}连接请求", if ok { "同意" } else { "拒绝" });
    if let Ok(mut g) = CONNECT_DECISION.lock() {
        *g = Some(ok);
    }
}

/// 取出用户决定（一次性）。
pub fn take_connect_decision() -> Option<bool> {
    CONNECT_DECISION.lock().ok().and_then(|mut g| g.take())
}

/// 在手机上弹一条 Toast。
///
/// 用于「电脑已断开」「连接请求已超时」这类需要立刻告知用户、
/// 但不需要打断操作的情况（不弹对话框，不阻塞线程）。
pub fn toast(message: &str) {
    call_static_void1("toast", message);
}

/// 撤回手机上正在显示的连接确认框。
///
/// # 为什么需要
///
/// 手机端的确认框有 55 秒时限，超时后 Rust 侧已经放弃等待。
/// 如果不撤掉弹窗，用户之后点「允许」什么都不会发生，
/// 界面上看起来像「点了没反应」。
pub fn dismiss_connect_request(reason: &str) {
    call_static_void1("dismissConnectRequest", reason);
}

/// 调 StreamController 上一个 (String)V 的静态方法。
fn call_static_void1(method: &str, arg: &str) {
    let (Some(vm), Some(controller)) = (VM.get(), CONTROLLER.get()) else {
        return;
    };
    let Ok(mut env) = vm.attach_current_thread() else {
        return;
    };

    if let Err(e) = (|| -> Result<(), String> {
        let arg_js = env.new_string(arg).map_err(|e| e.to_string())?;

        let class = JClass::from(unsafe { JObject::from_raw(controller.as_obj().as_raw()) });
        let sig = std::ffi::CString::new("(Ljava/lang/String;)V").map_err(|e| e.to_string())?;
        let mname = std::ffi::CString::new(method).map_err(|e| e.to_string())?;

        let jni_env = env.get_native_interface();
        let class_raw = class.as_raw();

        let mid = unsafe {
            ((**jni_env).GetStaticMethodID)
                .expect("GetStaticMethodID")(jni_env, class_raw, mname.as_ptr(), sig.as_ptr())
        };
        if mid.is_null() {
            let _ = env.exception_clear();
            return Err(format!("找不到 StreamController.{method}"));
        }

        let args = [jni::sys::jvalue {
            l: arg_js.as_raw(),
        }];
        unsafe {
            ((**jni_env).CallStaticVoidMethodA)
                .expect("CallStaticVoidMethodA")(jni_env, class_raw, mid, args.as_ptr());
        }

        if let Some(ex) = take_pending_exception(&mut env) {
            return Err(format!("Kotlin {method} 抛出异常: {ex}"));
        }
        Ok(())
    })() {
        log::error!("调用 StreamController.{method} 失败: {e}");
    }
}

/// 把功能开关（`camera` / `microphone` / `speaker`）同步给 Kotlin。
///
/// 调 `StreamController.setFeature(String name, boolean enabled)`。
/// 开关不能只存在 Rust 的状态里——Kotlin 必须真的停掉或重启
/// 对应的采集器/播放器，否则界面显示已关闭、相机和麦克风却还在跑。
pub fn call_set_feature(name: &str, enabled: bool) {
    let (Some(vm), Some(controller)) = (VM.get(), CONTROLLER.get()) else {
        return;
    };
    let Ok(mut env) = vm.attach_current_thread() else {
        return;
    };

    if let Err(e) = (|| -> Result<(), String> {
        let name_js = env.new_string(name).map_err(|e| e.to_string())?;

        let class = JClass::from(unsafe { JObject::from_raw(controller.as_obj().as_raw()) });
        let sig = std::ffi::CString::new("(Ljava/lang/String;Z)V").map_err(|e| e.to_string())?;
        let mname = std::ffi::CString::new("setFeature").map_err(|e| e.to_string())?;

        let jni_env = env.get_native_interface();
        let class_raw = class.as_raw();

        let mid = unsafe {
            ((**jni_env).GetStaticMethodID)
                .expect("GetStaticMethodID")(jni_env, class_raw, mname.as_ptr(), sig.as_ptr())
        };
        if mid.is_null() {
            let _ = env.exception_clear();
            return Err("找不到 StreamController.setFeature".into());
        }

        let args = [
            jni::sys::jvalue {
                l: name_js.as_raw(),
            },
            jni::sys::jvalue {
                z: if enabled { 1 } else { 0 },
            },
        ];
        unsafe {
            ((**jni_env).CallStaticVoidMethodA)
                .expect("CallStaticVoidMethodA")(jni_env, class_raw, mid, args.as_ptr());
        }

        if let Some(ex) = take_pending_exception(&mut env) {
            return Err(format!("Kotlin setFeature 抛出异常: {ex}"));
        }
        Ok(())
    })() {
        log::error!("同步功能开关 {name}={enabled} 失败: {e}");
    }
}

/// 切换扬声器音路：true=通话音（防回音），false=媒体音（高音质）。
///
/// 调 `StreamController.setSpeakerMode(boolean)`；推流中会重建 AudioPlayer。
pub fn call_set_speaker_mode(voice: bool) {
    let (Some(vm), Some(controller)) = (VM.get(), CONTROLLER.get()) else {
        return;
    };
    let Ok(mut env) = vm.attach_current_thread() else {
        return;
    };

    if let Err(e) = (|| -> Result<(), String> {
        let class = JClass::from(unsafe { JObject::from_raw(controller.as_obj().as_raw()) });
        let sig = std::ffi::CString::new("(Z)V").map_err(|e| e.to_string())?;
        let mname = std::ffi::CString::new("setSpeakerMode").map_err(|e| e.to_string())?;

        let jni_env = env.get_native_interface();
        let class_raw = class.as_raw();

        let mid = unsafe {
            ((**jni_env).GetStaticMethodID)
                .expect("GetStaticMethodID")(jni_env, class_raw, mname.as_ptr(), sig.as_ptr())
        };
        if mid.is_null() {
            let _ = env.exception_clear();
            return Err("找不到 StreamController.setSpeakerMode".into());
        }

        let args = [jni::sys::jvalue {
            z: if voice { 1 } else { 0 },
        }];
        unsafe {
            ((**jni_env).CallStaticVoidMethodA)
                .expect("CallStaticVoidMethodA")(jni_env, class_raw, mid, args.as_ptr());
        }
        if let Some(ex) = take_pending_exception(&mut env) {
            return Err(format!("Kotlin setSpeakerMode 抛出异常: {ex}"));
        }
        Ok(())
    })() {
        log::error!("切换扬声器音路失败: {e}");
    }
}

/// 读取当前扬声器音路（默认通话音路）。
pub fn call_get_speaker_mode() -> bool {    let (Some(vm), Some(controller)) = (VM.get(), CONTROLLER.get()) else {
        return true;
    };
    let Ok(mut env) = vm.attach_current_thread() else {
        return true;
    };

    let result = (|| -> Result<bool, String> {
        let class = JClass::from(unsafe { JObject::from_raw(controller.as_obj().as_raw()) });
        let sig = std::ffi::CString::new("()Z").map_err(|e| e.to_string())?;
        let mname = std::ffi::CString::new("getSpeakerMode").map_err(|e| e.to_string())?;

        let jni_env = env.get_native_interface();
        let class_raw = class.as_raw();

        let mid = unsafe {
            ((**jni_env).GetStaticMethodID)
                .expect("GetStaticMethodID")(jni_env, class_raw, mname.as_ptr(), sig.as_ptr())
        };
        if mid.is_null() {
            let _ = env.exception_clear();
            return Err("找不到 StreamController.getSpeakerMode".into());
        }

        let value = unsafe {
            ((**jni_env).CallStaticBooleanMethodA)
                .expect("CallStaticBooleanMethodA")(jni_env, class_raw, mid, std::ptr::null())
        };
        if let Some(ex) = take_pending_exception(&mut env) {
            return Err(format!("Kotlin getSpeakerMode 抛出异常: {ex}"));
        }
        Ok(value != 0)
    })();

    result.unwrap_or_else(|e| {
        log::warn!("读取扬声器音路失败: {e}");
        true
    })
}

/// 打开系统「应用信息」页（自启动 / 电池优化设置入口）。
pub fn call_open_app_settings() {
    let (Some(vm), Some(controller)) = (VM.get(), CONTROLLER.get()) else {
        return;
    };
    let Ok(mut env) = vm.attach_current_thread() else {
        return;
    };
    let class = JClass::from(unsafe { JObject::from_raw(controller.as_obj().as_raw()) });
    let Ok(sig) = std::ffi::CString::new("()V") else {
        return;
    };
    let Ok(mname) = std::ffi::CString::new("openAppSettings") else {
        return;
    };
    let jni_env = env.get_native_interface();
    let class_raw = class.as_raw();
    let mid = unsafe {
        ((**jni_env).GetStaticMethodID)
            .expect("GetStaticMethodID")(jni_env, class_raw, mname.as_ptr(), sig.as_ptr())
    };
    if mid.is_null() {
        let _ = env.exception_clear();
        return;
    }
    unsafe {
        ((**jni_env).CallStaticVoidMethodA)
            .expect("CallStaticVoidMethodA")(jni_env, class_raw, mid, std::ptr::null());
    }
    if let Some(ex) = take_pending_exception(&mut env) {
        log::warn!("Kotlin openAppSettings 抛出异常: {ex}");
    }
}

/// 是否已加入电池优化白名单。
pub fn call_is_ignoring_battery_optimizations() -> bool {
    let (Some(vm), Some(controller)) = (VM.get(), CONTROLLER.get()) else {
        return false;
    };
    let Ok(mut env) = vm.attach_current_thread() else {
        return false;
    };
    let class = JClass::from(unsafe { JObject::from_raw(controller.as_obj().as_raw()) });
    let Ok(sig) = std::ffi::CString::new("()Z") else {
        return false;
    };
    let Ok(mname) = std::ffi::CString::new("isIgnoringBatteryOptimizations") else {
        return false;
    };
    let jni_env = env.get_native_interface();
    let class_raw = class.as_raw();
    let mid = unsafe {
        ((**jni_env).GetStaticMethodID)
            .expect("GetStaticMethodID")(jni_env, class_raw, mname.as_ptr(), sig.as_ptr())
    };
    if mid.is_null() {
        let _ = env.exception_clear();
        return false;
    }
    let value = unsafe {
        ((**jni_env).CallStaticBooleanMethodA)
            .expect("CallStaticBooleanMethodA")(jni_env, class_raw, mid, std::ptr::null())
    };
    if let Some(ex) = take_pending_exception(&mut env) {
        log::warn!("Kotlin isIgnoringBatteryOptimizations 抛出异常: {ex}");
    }
    value != 0
}

/// 调用 StreamController 上一个无参、返回 String 的静态方法；失败返回 None。
fn call_static_string0(method: &str) -> Option<String> {
    let (Some(vm), Some(controller)) = (VM.get(), CONTROLLER.get()) else {
        return None;
    };
    let Ok(mut env) = vm.attach_current_thread() else {
        return None;
    };

    let result = (|| -> Result<String, String> {
        let class = JClass::from(unsafe { JObject::from_raw(controller.as_obj().as_raw()) });
        let sig = std::ffi::CString::new("()Ljava/lang/String;").map_err(|e| e.to_string())?;
        let name = std::ffi::CString::new(method).map_err(|e| e.to_string())?;

        let jni_env = env.get_native_interface();
        let class_raw = class.as_raw();

        let method_id = unsafe {
            ((**jni_env).GetStaticMethodID)
                .expect("GetStaticMethodID")(jni_env, class_raw, name.as_ptr(), sig.as_ptr())
        };
        if method_id.is_null() {
            let _ = env.exception_clear();
            return Err(format!("找不到 StreamController.{method}"));
        }

        let ret = unsafe {
            ((**jni_env).CallStaticObjectMethodA)
                .expect("CallStaticObjectMethodA")(jni_env, class_raw, method_id, std::ptr::null())
        };
        if let Some(ex) = take_pending_exception(&mut env) {
            return Err(format!("Kotlin {method} 抛出异常: {ex}"));
        }
        if ret.is_null() {
            return Err(format!("{method} 返回 null"));
        }

        let js = unsafe { JString::from_raw(ret) };
        let s: String = env
            .get_string(&js)
            .map(Into::into)
            .unwrap_or_else(|_| String::new());
        Ok(s)
    })();

    match result {
        Ok(s) => Some(s),
        Err(e) => {
            log::warn!("{e}");
            None
        }
    }
}

/// 读取当前摄像头状态：`"front|hasFront|hasBack"`。
pub fn call_camera_state() -> String {
    call_static_string0("getCameraState").unwrap_or_else(|| "front|1|1".into())
}

/// 切换前后摄像头（推流中热切换，推流前则只改下次使用的首选方向）。
/// 返回切换后的状态串 `"front|hasFront|hasBack"`。
pub fn call_switch_camera() -> String {
    call_static_string0("switchCamera").unwrap_or_else(|| call_camera_state())
}

/// Kotlin → Rust：相机方向变化（CameraX TransformationInfo 或 Camera2 计算）。
///
/// JNI 名称：Java_app_linkcast_mobile_LinkCastNative_onCameraOrientation
#[no_mangle]
pub extern "system" fn Java_app_linkcast_mobile_LinkCastNative_onCameraOrientation(
    _env: JNIEnv,
    _class: JClass,
    rotation: jni::sys::jint,
    mirror: jni::sys::jboolean,
) {
    let r = ((rotation % 360) + 360) % 360;
    if r % 90 != 0 {
        log::warn!("忽略非法画面方向角度: {rotation}");
        return;
    }
    let m = mirror != 0;
    log::info!("相机画面方向变化: 顺时针 {r}°, 镜像={m}");
    crate::connect::send_orientation(r as u32, m);
}