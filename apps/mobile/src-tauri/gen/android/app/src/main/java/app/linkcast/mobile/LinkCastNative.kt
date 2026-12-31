// LinkCast JNI 声明
//
// 这是 Kotlin 侧调用 Rust 的唯一入口。
// Rust 实现在 apps/mobile/src/jni_bridge.rs。
//
// 关键设计：跨语言调用要「少而粗」
//   - 视频每秒 30 次，不是每像素一次
//   - 传编码后数据（KB），不是原始帧（MB）
//   - 统计一次性取回 JSON，不轮询多个字段

package app.linkcast.mobile

import android.util.Log

object LinkCastNative {

    private const val TAG = "LinkCastNative"

    init {
        try {
            // 库名必须与 jniLibs 里的产物一致：liblinkcast_mobile_app_lib.so。
            // 之前写的是 "linkcast_mobile"（构建脚本早期的名字），
            // 启动时必定 dlopen 失败并打一条吓人的 UnsatisfiedLinkError；
            // 后来能用只是因为生成的 Rust 对象碰巧先加载了正确的库。
            System.loadLibrary("linkcast_mobile_app_lib")
            Log.i(TAG, "原生库已加载")
        } catch (e: UnsatisfiedLinkError) {
            Log.e(TAG, "原生库加载失败: ${e.message}", e)
        }
    }

    /**
     * 注册 JNI 反向回调所需的 JavaVM 与 StreamController 类引用。
     *
     * 必须在创建采集前调用一次，否则 Rust 侧无法回调 Kotlin 启动相机。
     */
    external fun registerController()

    /**
     * 连接电脑并完成握手协商。
     *
     * @return 协商出的分辨率打包值 `(width shl 16) or height`；
     *         0 或负数表示失败：
     *           -1 = 参数无效
     *           -2 = TCP 连接失败
     *           -3 = 握手超时/失败
     *           -4 = 配对被拒绝（配对码错误）
     *           -5 = 协商失败
     */
    external fun connect(host: String, code: String): Int

    /** 获取协商出的分辨率，返回 `(width shl 16) or height`。 */
    external fun getVideoSize(): Int

    /** 获取协商出的帧率。 */
    external fun getFps(): Int

    /**
     * 初始化媒体发送端。
     *
     * @return 0 表示成功；非 0 为错误码
     */
    external fun initMedia(peerHost: String, peerPort: Int): Int

    /**
     * 推送一帧编码后的视频（H.264 Annex-B）。
     *
     * @param isKey 是否为关键帧。关键帧必须包含 SPS/PPS，否则接收端无法解码。
     */
    external fun pushVideo(data: ByteArray, isKey: Boolean, timestampMs: Long)

    /** 推送一块原始 PCM 麦克风数据（Rust 侧负责 Opus 编码）。 */
    external fun pushPcm(data: ByteArray, timestampMs: Long)

    /** 推送一个已编码的 Opus 包。 */
    external fun pushAudio(data: ByteArray, timestampMs: Long)

    /** 停止发送并释放资源。 */
    external fun stopMedia()

    /** 是否正在推流。 */
    external fun isRunning(): Boolean

    /**
     * Kotlin → Rust：把扫码结果回传给 Rust。
     *
     * JNI 函数名：Java_app_linkcast_mobile_LinkCastNative_onScanResult
     * 实现在 apps/mobile/src/jni_callback.rs。
     *
     * 由 ScanActivity 识别到二维码后调用。
     */
    external fun onScanResult(value: String)

    /**
     * Kotlin → Rust：告知用户对「PC 请求连接」的决定。
     *
     * JNI 名：Java_app_linkcast_mobile_LinkCastNative_onConnectDecision
     */
    external fun onConnectDecision(accepted: Boolean)

    /**
     * Kotlin → Rust：相机画面方向变化（CameraX TransformationInfo 或 Camera2 计算结果）。
     *
     * @param rotation 顺时针旋转角度（0/90/180/270）
     * @param mirror 旋转后是否沿竖直轴水平镜像
     *
     * JNI 名：Java_app_linkcast_mobile_LinkCastNative_onCameraOrientation
     */
    external fun onCameraOrientation(rotation: Int, mirror: Boolean)

    /**
     * 获取统计信息（JSON）。
     *
     * 一次性返回避免多次跨 JNI 取值：
     * {"video_frames":N,"audio_frames":N,"bytes":N,"running":true}
     */
    external fun getStats(): String

    /** 解析连接返回值中的宽度。 */
    fun unpackWidth(packed: Int): Int = (packed shr 16) and 0xFFFF

    /** 解析连接返回值中的高度。 */
    fun unpackHeight(packed: Int): Int = packed and 0xFFFF

    /** 解析统计（容错：解析失败返回 null 而非崩溃）。 */
    fun parseStats(json: String): Stats? {
        return try {
            val clean = json.trim().removePrefix("{").removeSuffix("}")
            var video = 0L
            var audio = 0L
            var bytes = 0L
            var running = false
            for (pair in clean.split(",")) {
                val kv = pair.split(":")
                if (kv.size != 2) continue
                val key = kv[0].trim().trim('"')
                val value = kv[1].trim()
                when (key) {
                    "video_frames" -> video = value.toLongOrNull() ?: 0
                    "audio_frames" -> audio = value.toLongOrNull() ?: 0
                    "bytes" -> bytes = value.toLongOrNull() ?: 0
                    "running" -> running = value == "true"
                }
            }
            Stats(video, audio, bytes, running)
        } catch (e: Exception) {
            Log.w(TAG, "统计解析失败: $json", e)
            null
        }
    }

    data class Stats(
        val videoFrames: Long,
        val audioFrames: Long,
        val bytes: Long,
        val running: Boolean,
    )
}
