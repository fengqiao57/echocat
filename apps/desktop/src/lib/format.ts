// 小工具函数

/** 把毫秒格式化成人类可读 */
export function formatLatency(ms: number): string {
  if (!isFinite(ms) || ms <= 0) return "—";
  return `${ms.toFixed(0)}ms`;
}

/** 把 bps 格式化成 Mbps / kbps */
export function formatBitrate(bps: number): string {
  if (!bps) return "—";
  if (bps >= 1_000_000) return `${(bps / 1_000_000).toFixed(1)} Mbps`;
  return `${Math.round(bps / 1000)} kbps`;
}

/** 分辨率描述 */
export function formatResolution(w: number, h: number): string {
  const names: Record<string, string> = {
    "1920x1080": "1080p",
    "1280x720": "720p",
    "640x360": "360p",
    "3840x2160": "4K",
  };
  return names[`${w}x${h}`] ?? `${w}×${h}`;
}

/** 延迟评级：给 UI 上色用 */
export type LatencyGrade = "great" | "good" | "fair" | "poor";

export function gradeLatency(ms: number): LatencyGrade {
  if (ms <= 40) return "great";
  if (ms <= 70) return "good";
  if (ms <= 120) return "fair";
  return "poor";
}

export const gradeLabel: Record<LatencyGrade, string> = {
  great: "极佳",
  good: "良好",
  fair: "一般",
  poor: "较差",
};

/** 相对时间描述 */
export function relativeTime(ts: number): string {
  const diff = Date.now() - ts;
  if (diff < 3000) return "刚刚";
  if (diff < 60_000) return `${Math.floor(diff / 1000)} 秒前`;
  if (diff < 3_600_000) return `${Math.floor(diff / 60_000)} 分钟前`;
  return `${Math.floor(diff / 3_600_000)} 小时前`;
}

/** 设备名首字母/首字，用于头像占位 */
export function avatarText(name: string): string {
  const trimmed = name.trim();
  if (!trimmed) return "?";
  // 中文取第一个字，英文取首字母大写
  const first = trimmed[0];
  return /[\u4e00-\u9fa5]/.test(first) ? first : first.toUpperCase();
}

/** 依据名称生成稳定的渐变色（同一设备颜色不变） */
export function avatarGradient(seed: string): string {
  const palettes = [
    "from-brand-400 to-brand-600",
    "from-violet-400 to-violet-600",
    "from-emerald-400 to-emerald-600",
    "from-amber-400 to-orange-500",
    "from-rose-400 to-rose-600",
    "from-cyan-400 to-sky-600",
  ];
  let hash = 0;
  for (let i = 0; i < seed.length; i++) {
    hash = (hash * 31 + seed.charCodeAt(i)) >>> 0;
  }
  return palettes[hash % palettes.length];
}
