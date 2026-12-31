# 通信协议

## 1. 总览

LinkCast 使用**两套通道**，职责严格分离：

| 通道 | 协议 | 端口 | 用途 |
|---|---|---|---|
| 发现 | UDP 组播 + 广播 | 47119 | 自动找到对方 |
| 信令 | TCP + JSON 行 | 47120 | 配对、协商、SDP/ICE |
| 媒体 | WebRTC（UDP） | 动态 | 音视频实际数据 |

**设计要点**：信令只在握手期高频使用，之后仅用于心跳与统计；
真正的大流量（视频帧）完全不经过 TCP，避免队头阻塞。

---

## 2. 发现协议

### 2.1 组播地址

```
239.255.71.19:47119
```

在 IANA 的本地管理范围（239.255.0.0/16）内，不与常见服务冲突。

### 2.2 报文格式

JSON，UTF-8，单包不超过 4KB。

**Announce（每 2 秒广播一次）**

```json
{
  "kind": "announce",
  "device": {
    "id": "183fd0ea-aca9-4c53-a876-3e4605ddc712",
    "name": "小明的小米 14",
    "role": "phone",
    "capabilities": {
      "camera": true,
      "microphone": true,
      "speaker": true,
      "system_audio": false
    },
    "platform": "android",
    "app_version": "0.1.0",
    "protocol_version": 1
  },
  "signaling_port": 47120,
  "requires_pairing": true,
  "busy": false
}
```

**Query（电脑端主动查询，可选）**

```json
{ "kind": "query", "role": "phone" }
```

### 2.3 设备存活判定

- 收到 Announce → 更新 `last_seen_ms`
- 超过 **8 秒** 未收到 → 从列表移除
- 每 **2 秒** 清理一次

### 2.4 忽略规则

- 忽略 `role` 不是目标的报文
- 忽略 `protocol_version` 不匹配的设备（避免显示连不上的设备）
- 忽略自己发出的报文（按 `device.id` 判断）
- JSON 解析失败 → 静默跳过（端口可能被其他程序占用）

---

## 3. 信令协议

### 3.1 传输格式

- TCP，禁用 Nagle（`TCP_NODELAY`）
- 每条消息 = 一行 JSON + `\n`
- 单行上限 64KB（防畸形数据）

### 3.2 消息类型

所有消息带 `type` 字段。

#### Hello（手机 → 电脑）

```json
{
  "type": "hello",
  "device": { ... },
  "pairing_code": "123456"
}
```

#### Welcome（电脑 → 手机）

```json
{
  "type": "welcome",
  "device": { ... },
  "paired": true,
  "reason": null
}
```

配对失败时 `paired: false`，`reason` 给出可读原因（如「配对码错误，请重新扫描二维码」）。

#### Negotiate（手机 → 电脑）

手机更了解自己的硬件能力，所以由手机提出参数：

```json
{
  "type": "negotiate",
  "video": { "width": 1920, "height": 1080, "fps": 30, "bitrate": 4000000 },
  "audio": { "sample_rate": 48000, "channels": 1, "frame_ms": 20, "bitrate": 64000 },
  "features": { "camera": true, "microphone": true, "speaker": true }
}
```

#### Negotiated（电脑 → 手机）

```json
{
  "type": "negotiated",
  "video": { ... },
  "audio": { ... },
  "features": { ... }
}
```

#### Sdp / Ice（双向，WebRTC 交换）

```json
{ "type": "sdp", "sdp_type": "offer", "sdp": "v=0\r\no=- ..." }
{ "type": "ice", "candidate": "candidate:1 1 udp ...", "sdp_mid": "0", "sdp_mline_index": 0 }
```

#### Start / Pause / Resume

```json
{ "type": "start" }
{ "type": "pause" }
{ "type": "resume" }
```

#### Stats（手机 → 电脑，每 1 秒）

```json
{
  "type": "stats",
  "latency_ms": 38,
  "bitrate": 4000000,
  "fps": 30,
  "dropped_frames": 2,
  "thermal_level": 0
}
```

`thermal_level`：0 正常 / 1 偏热 / 2 过热 / 3 极限。

#### Ping / Pong（心跳）

```json
{ "type": "ping", "ts": 1702800000000 }
{ "type": "pong", "ts": 1702800000000 }
```

30 秒无消息 → 发 Ping 探活。
90 秒无 Stats → 判定连接已死。

#### Error / Bye

```json
{ "type": "error", "code": "PAIRING_FAILED", "message": "配对码错误" }
{ "type": "bye", "reason": "用户主动断开" }
```

---

## 4. 配对码与二维码

### 4.1 配对码

- 6 位纯数字（`100000`~`999999`）
- 在电脑端 `Listening` 期间有效
- 用户点「换一个」可刷新

**为什么用 6 位数字**：方便口头念、键盘敲；穷举 90 万种需要 90 万次尝试，
在 TCP 握手超时约束下实际上不可行。

### 4.2 配对 URI

```
linkcast://connect?host=192.168.1.10&port=47120&code=123456&name=DESKTOP-ABC 的电脑
```

- `host`、`port`、`code` 必填
- `name` 可选，用于显示
- 中文与空格做百分号编码

二维码由 Rust 端生成 **SVG**（不生成位图）：
- 前端渲染更清晰（任意缩放不模糊）
- 体积更小（约 1-2KB vs PNG 8KB+）

---

## 5. 版本兼容策略

- `protocol_version` 主版本不匹配 → 拒绝连接，提示更新
- 未来加字段：JSON 天然向后兼容，老客户端忽略未知字段
- 未来加消息类型：老客户端在 `Some(other)` 分支静默忽略

---

## 6. 安全说明

**当前假设**：局域网是可信环境。配对码提供基础防护。

**不做的事**（避免拖慢握手与增加依赖）：
- 不做 TLS（局域网内自签证书反而增加用户困扰）
- 不做账号体系（离线产品不需要）

**已做的**：
- 配对码校验（错误即拒绝）
- 单条消息长度限制（防内存攻击）
- JSON 解析失败静默跳过（防畸形包崩溃）
- 协议版本校验（防旧版误连）

**未来可增强**：配对成功后交换一次性的会话密钥，对信令做对称加密。
