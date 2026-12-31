//! 前端自检
//!
//! 无法截图时用来确认 UI 是否真正渲染。启用条件：
//!   $env:LINKCAST_PROBE="1"
//!
//! 结果写入 %TEMP%\linkcast-probe.json

use std::path::PathBuf;

/// 探测结果落盘位置。
pub fn probe_output_path() -> PathBuf {
    std::env::temp_dir().join("linkcast-probe.json")
}

/// 是否启用探测。
pub fn probe_enabled() -> bool {
    std::env::var("LINKCAST_PROBE").is_ok()
}

/// 写入探测结果。
pub fn write_probe(value: &serde_json::Value) -> anyhow::Result<()> {
    std::fs::write(probe_output_path(), serde_json::to_vec_pretty(value)?)?;
    Ok(())
}
