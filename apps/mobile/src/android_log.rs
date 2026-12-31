//! 把 Rust `log` 输出接到 Android logcat。
//!
//! # 为什么不用 env_logger
//!
//! Android 应用的 stdout / stderr 默认被丢进 `/dev/null`，
//! `env_logger` 写出的日志在真机上完全看不到。排查「手机允许了连接，
//! 但电脑端超时」这类问题必须能看到手机端 `connect.rs` / `reverse.rs` /
//! `jni_callback.rs` 的日志，所以这里直接调用 liblog 的
//! `__android_log_write`，日志会以 tag `LinkCast` 出现在 `adb logcat` 里。
//!
//! 不引第三方 crate（`android_logger`），避免为几行代码增加依赖和构建风险。

#![cfg(target_os = "android")]

use std::ffi::CString;
use std::os::raw::{c_char, c_int};

use log::{Level, LevelFilter, Log, Metadata, Record};

const ANDROID_LOG_VERBOSE: c_int = 2;
const ANDROID_LOG_DEBUG: c_int = 3;
const ANDROID_LOG_INFO: c_int = 4;
const ANDROID_LOG_WARN: c_int = 5;
const ANDROID_LOG_ERROR: c_int = 6;

#[link(name = "log")]
extern "C" {
    fn __android_log_write(prio: c_int, tag: *const c_char, text: *const c_char) -> c_int;
}

struct AndroidLogger {
    tag: CString,
    filter: LevelFilter,
}

impl AndroidLogger {
    fn priority(level: Level) -> c_int {
        match level {
            Level::Error => ANDROID_LOG_ERROR,
            Level::Warn => ANDROID_LOG_WARN,
            Level::Info => ANDROID_LOG_INFO,
            Level::Debug => ANDROID_LOG_DEBUG,
            Level::Trace => ANDROID_LOG_VERBOSE,
        }
    }
}

impl Log for AndroidLogger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        metadata.level() <= self.filter
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        // 逐条构造 CString；含 NUL 的消息用 lossy 方式截断，避免日志本身出错
        let text = format!(
            "[{}] {}: {}",
            record.level(),
            record.target(),
            record.args()
        );
        let text_c = match CString::new(text) {
            Ok(c) => c,
            Err(_) => return,
        };
        unsafe {
            __android_log_write(
                Self::priority(record.level()),
                self.tag.as_ptr(),
                text_c.as_ptr(),
            );
        }
    }

    fn flush(&self) {}
}

/// 初始化 Android logcat 日志（重复调用无副作用）。
pub fn init() {
    static LOGGER: std::sync::OnceLock<AndroidLogger> = std::sync::OnceLock::new();
    let logger = LOGGER.get_or_init(|| AndroidLogger {
        tag: CString::new("LinkCast").unwrap_or_default(),
        filter: LevelFilter::Info,
    });
    if log::set_logger(logger).is_ok() {
        log::set_max_level(LevelFilter::Info);
    }
}
