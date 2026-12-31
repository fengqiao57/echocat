package app.linkcast.mobile

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioRecord
import android.media.AudioTrack
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.media.MediaRecorder
import android.hardware.display.DisplayManager
import android.net.wifi.WifiManager
import android.os.Handler
import android.os.Looper
import android.os.PowerManager
import android.util.Log
import android.view.Display
import android.view.Surface
import androidx.camera.core.CameraSelector
import androidx.camera.core.Preview
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.core.content.ContextCompat
import java.util.concurrent.Executors

private const val TAG = "LinkCast"

// ============================================================
// 视频编码配置
// ============================================================

/**
 * 视频编码参数。
 *
 * 关键取舍：不追 4K。4K 编码延迟与发热都会显著恶化，
 * 会议/直播场景 1080p 已完全够用。
 */
data class VideoConfig(
    val width: Int = 1920,
    val height: Int = 1080,
    val fps: Int = 30,
    /** 码率上限（bps）。CBR + 4Mbps 是低延迟与清晰度的平衡点。 */
    val bitrate: Int = 4_000_000,
    /** 前置还是后置。会议场景默认前置。 */
    val useFrontCamera: Boolean = true,
)

// ============================================================
// 摄像头 + 硬件编码器
// ============================================================

/**
 * 摄像头采集与硬件编码。
 *
 * 输出：H.264 Annex-B 数据块，可直接交给 Rust 的 MediaSender。
 *
 * 工作方式：
 *   CameraX Preview → Surface → MediaCodec(输入 Surface) → 编码输出
 *
 * 为什么不走 ImageAnalysis：
 * Preview 到 Surface 是 GPU 路径，零拷贝且延迟最低。
 * ImageAnalysis 要把每一帧读到 CPU 内存，1080p 下约 3MB/帧，
 * 一秒 30 帧就是 90MB 拷贝，完全不可接受。
 */
class VideoEncoder(
    private val context: Context,
    private val config: VideoConfig,
    /** 画面方向回调：(顺时针旋转角度, 旋转后是否水平镜像) */
    private val onOrientation: (rotationDegrees: Int, mirroring: Boolean) -> Unit = { _, _ -> },
    /** 实际绑定成功的摄像头方向（首选方向不存在时会回退到另一方向） */
    private val onActualFacing: (front: Boolean) -> Unit = {},
    private val onEncodedFrame: (data: ByteArray, isKeyframe: Boolean, timestampUs: Long) -> Unit,
) {
    private var codec: MediaCodec? = null
    private var inputSurface: Surface? = null
    private var cameraProvider: ProcessCameraProvider? = null
    @Volatile private var running = false
    private var drainThread: Thread? = null

    /** CameraX 是否已完成绑定。看门狗据此判断要不要回退到 Camera2。 */
    @Volatile private var cameraBound = false

    /** Camera2 兜底采集器（CameraX 超时未就绪时才创建）。 */
    private var camera2: Camera2Source? = null

    /** CameraX Preview 用例：显示方向变化时更新 targetRotation。 */
    @Volatile private var preview: Preview? = null
    private var displayManager: DisplayManager? = null
    private var displayListener: DisplayManager.DisplayListener? = null
    /** 同一方向只上报一次，避免重复信令 */
    private var lastReportedRotation = -1
    private var lastReportedMirror: Boolean? = null

    /**
     * 构建低延迟 MediaFormat。
     *
     * 三条硬性要求：
     * 1. I 帧间隔 ≤ 1 秒 —— 丢包后能快速恢复
     * 2. 恒定码率（CBR）—— VBR 在画面突变时会突刺，导致排队延迟飙升
     * 3. 不设 B 帧 —— B 帧需要后向参考，必然引入缓冲
     */
    /**
     * 构建编码器格式。
     *
     * `level` 越高，附加的参数越多。配置失败时会降级重试，见 [start]。
     *
     * | level | 包含的参数 | 适用 |
     * |---|---|---|
     * | 2 | 全部（CBR、annexb、prepend-header） | 主流手机的硬编码器 |
     * | 1 | 去掉 CBR 与 prepend-header | 部分编码器不认这两个键 |
     * | 0 | 只保留最必需的四个键 | 模拟器的软件编码器 |
     */
    private fun buildFormat(level: Int): MediaFormat {
        return MediaFormat.createVideoFormat(
            MediaFormat.MIMETYPE_VIDEO_AVC,
            config.width,
            config.height,
        ).apply {
            setInteger(
                MediaFormat.KEY_COLOR_FORMAT,
                MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface,
            )
            setInteger(MediaFormat.KEY_BIT_RATE, config.bitrate)
            setInteger(MediaFormat.KEY_FRAME_RATE, config.fps)
            setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 1)

            if (level >= 1) {
                // 降低编码器内部缓冲（部分设备支持）
                runCatching { setInteger(MediaFormat.KEY_LATENCY, 1) }
                runCatching { setInteger("max-bframes", 0) }
                // 低延迟提示：实时优先级 + 最高运行速率，编码器会优先出帧而不是攒批次
                runCatching { setInteger(MediaFormat.KEY_PRIORITY, 0) }
                runCatching { setInteger(MediaFormat.KEY_OPERATING_RATE, Int.MAX_VALUE) }

                // 关键：强制输出 Annex-B 格式（起始码 00 00 00 01）。
                //
                // 默认 MediaCodec 输出 AVCC 格式（4 字节长度前缀），
                // 而接收端的 OpenH264 解码器只认 Annex-B。
                // 不设置这个标志会表现为「收到包但解码全部失败」。
                runCatching { setInteger("annexb", 1) }
            }

            if (level >= 2) {
                runCatching {
                    setInteger(
                        MediaFormat.KEY_BITRATE_MODE,
                        MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_CBR,
                    )
                }
                runCatching { setInteger(MediaFormat.KEY_PREPEND_HEADER_TO_SYNC_FRAMES, 1) }
            }
        }
    }

    /** 启动采集与编码。必须先获得相机权限。 */
    fun start() {
        if (running) return

        if (ContextCompat.checkSelfPermission(context, Manifest.permission.CAMERA)
            != PackageManager.PERMISSION_GRANTED
        ) {
            Log.e(TAG, "缺少相机权限，无法启动")
            return
        }

        // 依次尝试从「参数最全」到「最保守」的配置。
        //
        // 为什么需要降级：不同编码器对可选键的容忍度不一样。
        // 手机硬编码器通常认 CBR 与 annexb；而模拟器用的是软件编码器
        // (c2.android.avc.encoder)，给它设 CBR 会直接抛
        // IllegalArgumentException，连 configure 都过不去。
        data class Attempt(val codec: MediaCodec, val surface: Surface, val level: Int)

        var attempt: Attempt? = null
        var lastError: Throwable? = null

        for (level in intArrayOf(2, 1, 0)) {
            var candidate: MediaCodec? = null
            var surf: Surface? = null
            try {
                candidate = MediaCodec.createEncoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
                candidate.configure(
                    buildFormat(level),
                    null,
                    null,
                    MediaCodec.CONFIGURE_FLAG_ENCODE,
                )
                surf = candidate.createInputSurface()
                candidate.start()
                attempt = Attempt(candidate, surf, level)
                if (level < 2) {
                    Log.w(TAG, "编码器参数已降级到 level=$level（当前编码器不接受完整配置）")
                }
                break
            } catch (e: Throwable) {
                lastError = e
                runCatching { surf?.release() }
                runCatching { candidate?.release() }
                Log.w(TAG, "编码器配置 level=$level 失败: ${e.javaClass.simpleName}: ${e.message}")
            }
        }

        val ok = attempt
        if (ok == null) {
            throw IllegalStateException(
                "没有可用的 H.264 编码器" +
                    (lastError?.let { "（最后错误: ${it.javaClass.simpleName}: ${it.message}）" } ?: ""),
                lastError,
            )
        }

        codec = ok.codec
        inputSurface = ok.surface
        running = true

        startDrainThread(ok.codec)
        bindCamera(ok.surface)

        Log.i(TAG, "视频编码已启动 ${config.width}x${config.height}@${config.fps}（level=${ok.level}）")
    }

    /** 把编码器输入 Surface 接到 CameraX Preview，超时就回退到 Camera2。 */
    private fun bindCamera(surface: Surface) {
        // CameraX 的 ProcessCameraProvider 必须在**主线程**初始化。
        //
        // 踩过的坑：`VideoEncoder.start()` 是从 JNI 回调线程发起的，
        // 在非主线程调用 ProcessCameraProvider.getInstance() 时，
        // 返回的 ListenableFuture 永远不完成——既不报错也不回调，
        // 表现为「编码器起来了但一帧都没送出去」。
        StreamingLifecycle.runOnMain {
            bindCameraOnMain(surface)
            scheduleCamera2Fallback(surface)
        }
    }

    /**
     * 看门狗：CameraX 迟迟不就绪时改用 Camera2 直连。
     *
     * 雷电模拟器上 `ProcessCameraProvider.getInstance()` 会永远挂住，
     * 既没有回调也没有异常。纯 CameraX 方案在这种环境里等于没有画面。
     * Camera2 是系统 API，不依赖库的初始化流程，可以直接出帧。
     *
     * 如果连 Camera2 也拿不到相机，说明这台设备的相机服务本身有问题
     * （实测雷电 9 模拟器的 `media.camera` 服务连 `dumpsys` 都会超时）。
     * 这种情况下画面是无解的，但音频链路仍然可用——
     * 用户依然可以把它当麦克风用。
     */
    private fun scheduleCamera2Fallback(surface: Surface) {
        val handler = Handler(Looper.getMainLooper())
        handler.postDelayed({
            // 已在 stop() 后（例如快速切换摄像头）：不再启动回退相机
            if (!running) return@postDelayed
            if (cameraBound) return@postDelayed
            if (camera2 != null) return@postDelayed

            Log.w(TAG, "CameraX ${Camera2Source.FALLBACK_TIMEOUT_MS}ms 内未就绪，改用 Camera2 直连")
            try {
                val src = Camera2Source(
                    context = context,
                    outputSurface = surface,
                    width = config.width,
                    height = config.height,
                    fps = config.fps,
                    preferFront = config.useFrontCamera,
                    onOrientation = { rotation, mirror -> reportOrientation(rotation, mirror) },
                    onActualFacing = { front -> notifyActualFacing(front) },
                )
                Log.w(TAG, "Camera2Source 已构造，准备 start()")
                if (src.start()) {
                    camera2 = src
                    Log.w(TAG, "Camera2Source.start() 返回 true")
                } else {
                    Log.e(TAG, "Camera2 启动失败，本次没有画面")
                }
            } catch (e: Throwable) {
                Log.e(TAG, "Camera2 崩溃: ${e.javaClass.simpleName}: ${e.message}", e)
            }
        }, Camera2Source.FALLBACK_TIMEOUT_MS)
    }

    private fun bindCameraOnMain(surface: Surface) {
        // 可能在排队等待主线程期间已被 stop()（例如快速切换摄像头）
        if (!running) return
        // 用进程级 Lifecycle 而非 Activity 的：
        //
        // CameraX 在 Lifecycle 进入 ON_STOP 时会自动解绑相机。
        // Activity 一息屏就 onStop，导致息屏后画面卡住。
        // StreamingLifecycle 只在用户主动断开时才销毁。
        val owner: androidx.lifecycle.LifecycleOwner = StreamingLifecycle
        if (owner.lifecycle.currentState == androidx.lifecycle.Lifecycle.State.DESTROYED) {
            Log.e(TAG, "StreamingLifecycle 已销毁，无法绑定 CameraX")
            return
        }

        registerDisplayListener()
        val initialRotation = CameraOrientation.displayRotation(context)

        val future = ProcessCameraProvider.getInstance(context)
        future.addListener({
            // 可能在等待 CameraX 初始化期间已被 stop()（例如快速切换摄像头）
            if (!running) return@addListener
            try {
                val provider = future.get()
                cameraProvider = provider

                // 必须显式设置 targetRotation（默认可能是 ROTATION_0）：
                // TransformationInfo 的 rotationDegrees 取决于传感器方向与 targetRotation，
                // 否则竖屏手机拿到的永远是横屏方向。
                val previewUseCase = Preview.Builder()
                    .setTargetRotation(initialRotation)
                    .build()
                    .also { p ->
                        p.setSurfaceProvider { request ->
                            // CameraX 把传感器原始缓冲区写进编码器 Surface，不会替应用旋转；
                            // 通过 TransformationInfo 拿到权威的「顺时针旋转角度 + 是否镜像」，
                            // 由电脑端在解码后执行旋转/镜像。
                            request.setTransformationInfoListener(
                                ContextCompat.getMainExecutor(context),
                            ) { info ->
                                Log.i(
                                    TAG,
                                    "CameraX TransformationInfo: rotation=${info.rotationDegrees}° " +
                                        "mirror=${info.isMirroring()}",
                                )
                                reportOrientation(info.rotationDegrees, info.isMirroring())
                            }
                            request.provideSurface(
                                surface,
                                ContextCompat.getMainExecutor(context),
                            ) { }
                        }
                    }
                this.preview = previewUseCase

                val selector = if (config.useFrontCamera) {
                    CameraSelector.DEFAULT_FRONT_CAMERA
                } else {
                    CameraSelector.DEFAULT_BACK_CAMERA
                }

                provider.unbindAll()

                // 先按首选方向绑定；如果设备没有这个方向的相机
                // （模拟器常见：只有后置），退回到另一个。
                var actualFront = config.useFrontCamera
                try {
                    provider.bindToLifecycle(owner, selector, previewUseCase)
                } catch (e: IllegalArgumentException) {
                    Log.w(TAG, "首选相机不可用，尝试另一个方向: ${e.message}")
                    val fallback = if (config.useFrontCamera) {
                        CameraSelector.DEFAULT_BACK_CAMERA
                    } else {
                        CameraSelector.DEFAULT_FRONT_CAMERA
                    }
                    provider.bindToLifecycle(owner, fallback, previewUseCase)
                    actualFront = !config.useFrontCamera
                }

                Log.i(TAG, "CameraX 已绑定（${if (actualFront) "前置" else "后置"}摄像头）")
                cameraBound = true
                notifyActualFacing(actualFront)
                refreshTargetRotation()
            } catch (e: Exception) {
                Log.e(TAG, "CameraX 绑定失败", e)
            }
        }, ContextCompat.getMainExecutor(context))
    }

    /** 注册显示旋转监听：横竖屏切换时更新 Preview.targetRotation 并重新上报方向。 */
    private fun registerDisplayListener() {
        val dm = context.getSystemService(Context.DISPLAY_SERVICE) as? DisplayManager ?: return
        displayManager = dm
        val listener = object : DisplayManager.DisplayListener {
            override fun onDisplayAdded(displayId: Int) {}
            override fun onDisplayRemoved(displayId: Int) {}
            override fun onDisplayChanged(displayId: Int) {
                if (displayId != Display.DEFAULT_DISPLAY) return
                refreshTargetRotation()
                // 部分机型在回调瞬间 display.rotation 尚未更新，稍后再读一次
                Handler(Looper.getMainLooper()).postDelayed({
                    if (running) refreshTargetRotation()
                }, 200)
            }
        }
        displayListener = listener
        runCatching {
            dm.registerDisplayListener(listener, Handler(Looper.getMainLooper()))
        }.onFailure { Log.w(TAG, "注册显示监听失败: ${it.message}") }
    }

    private fun refreshTargetRotation() {
        val p = preview ?: return
        val rot = CameraOrientation.displayRotation(context)
        if (p.targetRotation != rot) {
            Log.i(TAG, "显示方向变化，更新 Preview.targetRotation=$rot")
            runCatching { p.setTargetRotation(rot) }
                .onFailure { Log.w(TAG, "更新 targetRotation 失败: ${it.message}") }
        }
    }

    private fun reportOrientation(rotationDegrees: Int, mirroring: Boolean) {
        val r = ((rotationDegrees % 360) + 360) % 360
        if (r == lastReportedRotation && mirroring == lastReportedMirror) return
        lastReportedRotation = r
        lastReportedMirror = mirroring
        Log.i(TAG, "画面方向上报: 顺时针 ${r}°, 镜像=$mirroring")
        runCatching { onOrientation(r, mirroring) }
            .onFailure { Log.w(TAG, "方向回调失败: ${it.message}") }
    }

    private fun notifyActualFacing(front: Boolean) {
        runCatching { onActualFacing(front) }
            .onFailure { Log.w(TAG, "摄像头方向回调失败: ${it.message}") }
    }

    /** 编码输出线程：持续取 H.264 数据。 */
    private fun startDrainThread(enc: MediaCodec) {
        drainThread = Thread {
            val info = MediaCodec.BufferInfo()
            // 缓存的 SPS/PPS（CODEC_CONFIG 帧）。关键帧前需要带上，
            // 否则接收端解码器拿不到参数集会直接黑屏。
            var codecConfig: ByteArray? = null

            while (running && codec === enc) {
                try {
                    val index = enc.dequeueOutputBuffer(info, 10_000)
                    when {
                        index >= 0 -> {
                            val buffer = enc.getOutputBuffer(index)
                            if (buffer != null && info.size > 0) {
                                val data = ByteArray(info.size)
                                buffer.position(info.offset)
                                buffer.get(data)

                                val isConfig =
                                    (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG) != 0
                                val isKey =
                                    (info.flags and MediaCodec.BUFFER_FLAG_KEY_FRAME) != 0

                                if (isConfig) {
                                    // 保存参数集，不单独发送
                                    codecConfig = data
                                    Log.i(TAG, "已缓存 SPS/PPS ${data.size} 字节")
                                } else {
                                    // 关键帧前置参数集（若编码器没自动带）
                                    val payload = if (isKey && codecConfig != null &&
                                        !startsWithAnnexBParams(data)
                                    ) {
                                        codecConfig!! + data
                                    } else {
                                        data
                                    }
                                    onEncodedFrame(payload, isKey, info.presentationTimeUs)
                                }
                            }
                            enc.releaseOutputBuffer(index, false)
                        }
                        index == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED -> {
                            Log.i(TAG, "编码输出格式: ${enc.outputFormat}")
                        }
                    }
                } catch (e: Exception) {
                    if (running) Log.e(TAG, "编码输出异常", e)
                }
            }
        }.apply {
            name = "linkcast-video-encode"
            priority = Thread.MAX_PRIORITY
            start()
        }
    }

    /** 检查数据开头是否已经是 SPS（0x67）或 PPS（0x68）。 */
    private fun startsWithAnnexBParams(data: ByteArray): Boolean {
        if (data.size < 5) return false
        // 找第一个 NAL 的类型（跳过起始码）
        var i = 0
        while (i + 3 < data.size) {
            if (data[i] == 0.toByte() && data[i + 1] == 0.toByte() &&
                data[i + 2] == 1.toByte()
            ) {
                val nalType = data[i + 3].toInt() and 0x1F
                return nalType == 7 || nalType == 8
            }
            i++
        }
        return false
    }

    fun stop() {
        running = false
        cameraBound = false
        preview = null
        runCatching { displayManager?.unregisterDisplayListener(displayListener) }
        displayManager = null
        displayListener = null
        lastReportedRotation = -1
        lastReportedMirror = null

        // Camera2 兜底采集器要先关，否则它会继续往已释放的 surface 送帧
        runCatching { camera2?.stop() }
        camera2 = null

        runCatching { cameraProvider?.unbindAll() }
        cameraProvider = null
        drainThread?.join(500)
        drainThread = null
        codec?.let {
            runCatching { it.stop() }
            runCatching { it.release() }
        }
        codec = null
        inputSurface?.let { runCatching { it.release() } }
        inputSurface = null
        Log.i(TAG, "视频编码已停止")
    }

    /** 请求关键帧（网络丢包后恢复用）。 */
    fun requestKeyframe() {
        val c = codec ?: return
        runCatching {
            val params = android.os.Bundle()
            params.putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0)
            c.setParameters(params)
        }
    }
}

// ============================================================
// 麦克风采集
// ============================================================

/**
 * 麦克风采集。
 *
 * 用 VOICE_COMMUNICATION 音源：系统会启用回声消除（AEC），
 * 这对「手机同时开麦克风和外放」的场景至关重要。
 */
class AudioCapture(
    private val onPcm: (ByteArray, Long) -> Unit,
) {
    private var record: AudioRecord? = null
    private var thread: Thread? = null
    @Volatile private var running = false

    /** 显式持有的 AEC / 降噪效果器（系统可能已经默认挂上，这里再兜一层）。 */
    private var aec: android.media.audiofx.AcousticEchoCanceler? = null
    private var ns: android.media.audiofx.NoiseSuppressor? = null

    companion object {
        const val SAMPLE_RATE = 48_000
        const val CHANNELS = 1
        /** 10ms 一帧：把采集、编码、网络、播放四段各压缩一半，端到端更跟手。 */
        const val FRAME_MS = 10
        const val BYTES_PER_FRAME = SAMPLE_RATE / 1000 * FRAME_MS * 2
    }

    /**
     * # 为什么不申请音频焦点
     *
     * 旧实现申请了 `AUDIOFOCUS_GAIN_TRANSIENT_EXCLUSIVE`，结果连接期间
     * 其他 APP 的音乐 / 视频 / 通知全部被系统压掉——用户反馈「连接后手机
     * 就不能播放其他声音了」。
     *
     * AudioRecord 本身并不要求音频焦点；息屏采集靠的是前台服务
     * （FOREGROUND_SERVICE_TYPE_MICROPHONE）+ PARTIAL_WAKE_LOCK。
     * 因此这里不碰音频焦点，让手机在连接期间仍然能正常播放其他声音。
     */
    fun start(context: Context? = null) {
        if (running) return

        val minBuf = AudioRecord.getMinBufferSize(
            SAMPLE_RATE,
            AudioFormat.CHANNEL_IN_MONO,
            AudioFormat.ENCODING_PCM_16BIT,
        )
        // 只留 2~3 帧余量：原来 minBuf×4 在部分机型上等于 80~160ms 的采集积压，
        // 读线程稍慢就会稳定多出一段延迟。取 minBuf 与 3 帧的较大值，
        // 既保证系统能正常启动，又不主动攒延迟。
        val bufSize = maxOf(minBuf, BYTES_PER_FRAME * 3)

        val rec = AudioRecord(
            MediaRecorder.AudioSource.VOICE_COMMUNICATION,
            SAMPLE_RATE,
            AudioFormat.CHANNEL_IN_MONO,
            AudioFormat.ENCODING_PCM_16BIT,
            bufSize,
        )

        if (rec.state != AudioRecord.STATE_INITIALIZED) {
            Log.e(TAG, "AudioRecord 初始化失败")
            rec.release()
            return
        }

        record = rec
        running = true
        rec.startRecording()

        // 显式启用系统回声消除 / 降噪：
        // 手机当扬声器时，外放的声音会被自己的麦克风拾取；AEC 用播放信号
        // 作为参考把它减掉，避免「自己听自己」的回声。
        val sessionId = rec.audioSessionId
        runCatching {
            if (android.media.audiofx.AcousticEchoCanceler.isAvailable()) {
                aec = android.media.audiofx.AcousticEchoCanceler.create(sessionId)
                aec?.enabled = true
                Log.i(TAG, "AEC 回声消除: ${if (aec?.enabled == true) "已启用" else "启用失败"}")
            } else {
                Log.w(TAG, "AEC 回声消除: 本机不支持")
            }
        }
        runCatching {
            if (android.media.audiofx.NoiseSuppressor.isAvailable()) {
                ns = android.media.audiofx.NoiseSuppressor.create(sessionId)
                ns?.enabled = true
            }
        }

        thread = Thread {
            val buf = ByteArray(BYTES_PER_FRAME)
            while (running) {
                val n = rec.read(buf, 0, buf.size)
                if (n > 0) {
                    // onPcm 同步进入 JNI，原生侧会立即把字节拷走；
                    // 满是整帧时直接复用 buf，避免每 10ms 分配一个数组。
                    val chunk = if (n == buf.size) buf else buf.copyOf(n)
                    onPcm(chunk, System.nanoTime() / 1000)
                }
            }
        }.apply {
            name = "linkcast-audio-capture"
            priority = Thread.MAX_PRIORITY
            start()
        }

        Log.i(TAG, "麦克风采集已启动 ${SAMPLE_RATE}Hz")
    }

    fun stop() {
        running = false
        thread?.join(500)
        thread = null
        runCatching { aec?.enabled = false }
        runCatching { aec?.release() }
        aec = null
        runCatching { ns?.enabled = false }
        runCatching { ns?.release() }
        ns = null
        record?.let {
            runCatching { it.stop() }
            runCatching { it.release() }
        }
        record = null
        Log.i(TAG, "麦克风采集已停止")
    }
}

// ============================================================
// 音频播放（电脑声音 → 手机耳机/外放）
// ============================================================

class AudioPlayer(
    private val context: Context? = null,
    private val voiceMode: Boolean = true,
) {
    private var track: AudioTrack? = null
    private var am: android.media.AudioManager? = null
    private var prevMode = android.media.AudioManager.MODE_NORMAL
    private var prevSpeaker = false

    /**
     * 下行播放缓冲（毫秒）。
     *
     * 10ms 帧下缓冲 20ms（约 2 帧）：既给局域网抖动留一点余量，
     * 又不会像大缓冲那样把声音稳定拖慢几十毫秒。
     * 实际值取 max(系统最小缓冲, 20ms)——低于系统最小值 AudioTrack 创建会失败。
     */
    private val bufferMs = 20

    /** 判断是否属于「外接个人音频输出」：有线耳机 / 蓝牙耳机 / USB 耳机 / 音频线等。 */
    private fun externalOutputType(type: Int): Boolean = when (type) {
        android.media.AudioDeviceInfo.TYPE_WIRED_HEADSET,
        android.media.AudioDeviceInfo.TYPE_WIRED_HEADPHONES,
        android.media.AudioDeviceInfo.TYPE_BLUETOOTH_SCO,
        android.media.AudioDeviceInfo.TYPE_BLUETOOTH_A2DP,
        android.media.AudioDeviceInfo.TYPE_USB_HEADSET,
        android.media.AudioDeviceInfo.TYPE_USB_DEVICE,
        android.media.AudioDeviceInfo.TYPE_LINE_ANALOG,
        android.media.AudioDeviceInfo.TYPE_LINE_DIGITAL,
        android.media.AudioDeviceInfo.TYPE_AUX_LINE,
        android.media.AudioDeviceInfo.TYPE_HDMI,
        android.media.AudioDeviceInfo.TYPE_HDMI_ARC,
        android.media.AudioDeviceInfo.TYPE_BLE_HEADSET,
        android.media.AudioDeviceInfo.TYPE_BLE_SPEAKER -> true
        else -> false
    }

    private fun hasExternalOutput(m: android.media.AudioManager): Boolean {
        val devices = runCatching { m.getDevices(android.media.AudioManager.GET_DEVICES_OUTPUTS) }
            .getOrNull() ?: return false
        return devices.any { externalOutputType(it.type) }
    }

    /**
     * 切到通话音路并选对外放/耳机路由。
     *
     * # 为什么不能在插着耳机时无脑 isSpeakerphoneOn = true
     *
     * 旧实现每次都强制外放：插着有线耳机或连着蓝牙，声音仍从手机扬声器出来，
     * 既破坏用户预期，外放又反过来被麦克风采回去形成回声。
     * 现在先看当前输出设备：有外接耳机就保持耳机路由，只有真的没有外设时才开外放。
     */
    private fun applyVoiceRoute(m: android.media.AudioManager): String {
        val hasExternal = hasExternalOutput(m)
        if (android.os.Build.VERSION.SDK_INT >= android.os.Build.VERSION_CODES.S) {
            val candidates = runCatching { m.availableCommunicationDevices }.getOrNull().orEmpty()
            val target = if (hasExternal) {
                candidates.firstOrNull { externalOutputType(it.type) }
            } else {
                candidates.firstOrNull {
                    it.type == android.media.AudioDeviceInfo.TYPE_BUILTIN_SPEAKER ||
                        it.type == android.media.AudioDeviceInfo.TYPE_BUILTIN_EARPIECE
                }
            }
            if (target != null && runCatching { m.setCommunicationDevice(target) }.getOrDefault(false)) {
                return if (hasExternal) "外接耳机（${target.type}）" else "扬声器"
            }
            // 某些机型 setCommunicationDevice 返回 false，退回旧 API
        }
        // 旧 API：有外设时不要强制外放（false 交给系统走耳机/蓝牙路由），无外设才开外放
        m.isSpeakerphoneOn = !hasExternal
        return if (hasExternal) "外接耳机" else "扬声器"
    }

    fun start() {
        if (track != null) return

        // 通话音路：系统的 AEC 用「通话下行」作为回声参考，
        // 这样手机外放电脑声音时，麦克风里的外放回声才会被真正消掉。
        // 媒体音路：音质更好，但 AEC 没有参考信号，可能听到回声。
        if (voiceMode) {
            context?.let { ctx ->
                val m = ctx.getSystemService(Context.AUDIO_SERVICE) as? android.media.AudioManager
                if (m != null) {
                    am = m
                    prevMode = m.mode
                    prevSpeaker = m.isSpeakerphoneOn
                    runCatching {
                        m.mode = android.media.AudioManager.MODE_IN_COMMUNICATION
                        val route = applyVoiceRoute(m)
                        Log.i(TAG, "音频播放已切到通话音路（回声参考已就绪，输出路由: $route）")
                    }
                }
            }
        }

        val minBuf = AudioTrack.getMinBufferSize(
            AudioCapture.SAMPLE_RATE,
            AudioFormat.CHANNEL_OUT_MONO,
            AudioFormat.ENCODING_PCM_16BIT,
        )

        // 目标缓冲：20ms 的字节数；不能小于系统最小值，否则创建失败
        val targetBuf = AudioCapture.SAMPLE_RATE / 1000 * bufferMs * 2
        val bufferBytes = maxOf(minBuf, targetBuf)

        track = AudioTrack.Builder()
            .setAudioAttributes(
                if (voiceMode) {
                    AudioAttributes.Builder()
                        // 通话音路：让 AEC 把这段播放当作「通话下行」的参考，
                        // 从而把外放回声从麦克风里消掉。
                        .setUsage(AudioAttributes.USAGE_VOICE_COMMUNICATION)
                        .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                        .build()
                } else {
                    AudioAttributes.Builder()
                        // 媒体音路：音质优先，可能带回声
                        .setUsage(AudioAttributes.USAGE_MEDIA)
                        .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                        .build()
                },
            )
            .setAudioFormat(
                AudioFormat.Builder()
                    .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                    .setSampleRate(AudioCapture.SAMPLE_RATE)
                    .setChannelMask(AudioFormat.CHANNEL_OUT_MONO)
                    .build(),
            )
            .setBufferSizeInBytes(bufferBytes)
            // PERFORMANCE_MODE_LOW_LATENCY 会启用 AudioFlinger 的快速路径，
            // 但要配合较小的缓冲，否则系统会退回普通路径。
            .setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
            .setTransferMode(AudioTrack.MODE_STREAM)
            .build()

        track?.play()
        Log.i(
            TAG,
            "音频播放已启动（缓冲 ${bufferBytes} 字节 ≈ ${bufferBytes / 2 / 48}ms，系统最小 $minBuf）"
        )
    }

    /**
     * 写入一帧 PCM。
     *
     * 用 `WRITE_NON_BLOCKING`：主路径不该被音频设备阻塞。
     * 缓冲满时返回 0，直接丢弃这一帧——音频宁可丢一帧，也不能累积延迟。
     */
    fun write(pcm: ByteArray) {
        val t = track ?: return
        val written = t.write(pcm, 0, pcm.size, AudioTrack.WRITE_NON_BLOCKING)
        if (written < 0) {
            Log.w(TAG, "AudioTrack 写入失败: $written")
        }
    }

    fun stop() {
        track?.let {
            runCatching { it.stop() }
            runCatching { it.release() }
        }
        track = null
        // 恢复音频模式，避免通话模式影响其它 App / 蓝牙路由
        if (voiceMode) {
            am?.let { m ->
                runCatching {
                    if (android.os.Build.VERSION.SDK_INT >= android.os.Build.VERSION_CODES.S) {
                        m.clearCommunicationDevice()
                    }
                    m.mode = prevMode
                    m.isSpeakerphoneOn = prevSpeaker
                }
            }
        }
        am = null
        Log.i(TAG, "音频播放已停止（${if (voiceMode) "通话音路" else "媒体音路"}）")
    }
}

// ============================================================
// 温度监控
// ============================================================

/**
 * 温度监控。
 *
 * Android 不会告诉应用「手机有多热」，但会给出分级散热状态。
 * 用它驱动降档是保持长时间可用的关键。
 */
object ThermalMonitor {
    fun currentLevel(context: Context): Int {
        val pm = context.getSystemService(Context.POWER_SERVICE) as PowerManager
        return when (pm.currentThermalStatus) {
            PowerManager.THERMAL_STATUS_NONE,
            PowerManager.THERMAL_STATUS_LIGHT -> 0
            PowerManager.THERMAL_STATUS_MODERATE -> 1
            PowerManager.THERMAL_STATUS_SEVERE -> 2
            PowerManager.THERMAL_STATUS_CRITICAL,
            PowerManager.THERMAL_STATUS_EMERGENCY,
            PowerManager.THERMAL_STATUS_SHUTDOWN -> 3
            else -> 0
        }
    }

    /** 过热时的建议分辨率。 */
    fun suggestedResolution(level: Int): Pair<Int, Int> {
        return when {
            level >= 2 -> 640 to 360
            level == 1 -> 1280 to 720
            else -> 1920 to 1080
        }
    }
}

// ============================================================
// 组播锁
// ============================================================

/**
 * 组播锁。
 *
 * 一个非常容易踩的坑：Android 默认收不到组播/广播报文，
 * 必须持有 MulticastLock 才能发现局域网内的电脑。
 * 不处理这一点，用户会看到「一直发现不到设备」。
 */
class MulticastHelper(context: Context) {
    private val wifi =
        context.applicationContext.getSystemService(Context.WIFI_SERVICE) as WifiManager
    private var lock: WifiManager.MulticastLock? = null

    fun acquire() {
        if (lock?.isHeld == true) return
        runCatching {
            lock = wifi.createMulticastLock("LinkCast-Discovery").apply {
                setReferenceCounted(false)
                acquire()
            }
        }.onFailure { Log.w(TAG, "组播锁获取失败: ${it.message}") }
    }

    fun release() {
        runCatching { lock?.takeIf { it.isHeld }?.release() }
        lock = null
    }
}

// ============================================================
// 网络建议
// ============================================================

/** 网络质量提示。2.4GHz 是体验杀手，但用户往往不知道。 */
data class NetworkAdvice(val isWifi: Boolean, val frequencyMhz: Int, val message: String?) {
    companion object {
        fun from(frequencyMhz: Int): NetworkAdvice {
            val message = when {
                frequencyMhz <= 0 -> "未连接 Wi-Fi。如用数据线连接电脑，请在手机开启「USB 网络共享」；如用 Wi-Fi，请连接与电脑相同的 Wi-Fi"
                frequencyMhz < 3000 -> "当前为 2.4GHz Wi-Fi，延迟可能偏高。建议切换到 5GHz"
                else -> null
            }
            return NetworkAdvice(frequencyMhz > 0, frequencyMhz, message)
        }
    }
}
