package app.linkcast.mobile

import android.content.Context
import android.util.Log

/**
 * 推流控制器。
 *
 * # 职责
 *
 * 把「连接 → 采集 → 编码 → 发送」串成一个整体，供 Rust 命令层调用。
 *
 * # 为什么需要这一层
 *
 * 连接与采集分散在三个地方：
 *   - Rust: 协议握手（`LinkCastNative.connect`）
 *   - Kotlin: 相机（CameraX）、麦克风（AudioRecord）
 *   - 桥接: JNI（`pushVideo` / `pushPcm`）
 *
 * 这一层负责按正确顺序启动它们，并在失败时回滚，
 * 避免出现「握手成功但相机没开」的半吊子状态。
 *
 * # 生命周期
 *
 * ```
 * start(host, code)   →  连接 → 读协商参数 → 起相机 → 起麦克风
 * stop()              →  停麦克风 → 停相机 → 断连接
 * ```
 *
 * 必须成对调用。Activity 销毁时要确保 stop() 被调用。
 */
object StreamController {

    private const val TAG = "LinkCastStream"

    private var videoEncoder: VideoEncoder? = null
    private var audioCapture: AudioCapture? = null
    /**
     * 下行播放器（电脑声音 → 手机）。
     *
     * `@Volatile`：它由连接线程创建，但被 JNI 回调线程每 20ms 读取一次。
     * 没有 volatile 时，JNI 线程可能一直读到 null（可见性问题），
     * 表现为「下行音频启动成功但永远没声音」。
     */
    @Volatile
    private var audioPlayer: AudioPlayer? = null
    private var multicast: MulticastHelper? = null

    @Volatile
    private var cameraEnabled = true
    @Volatile
    private var microphoneEnabled = true
    @Volatile
    private var speakerEnabled = true

    /**
     * 扬声器音路：
     *   true  = 通话音路（占用通话音路，可能有系统级 AEC；会压住其他音频）
     *   false = 媒体音路（默认：可与其他 APP 同时播放，回声交给软件强回声抑制处理）
     */
    @Volatile
    private var speakerVoiceMode = false

    /** Activity 的 Context，JNI 回调（从 Rust 侧）需要它来启动采集。 */
    @Volatile
    private var appContext: Context? = null

    /** 当前 / 下次使用的摄像头方向（true=前置，false=后置）。 */
    @Volatile
    private var useFrontCamera = true

    /** 是否已从持久化偏好或可用性探测确定初始方向。 */
    @Volatile
    private var facingInitialized = false

    /** 缓存的摄像头可用性（有前置 / 有后置），避免每次查询都枚举 CameraManager。 */
    @Volatile
    private var cameraAvailability: Pair<Boolean, Boolean>? = null

    @Volatile
    var isStreaming: Boolean = false
        private set

    /** 由 MainActivity.onCreate 调用，注册 Context 供 JNI 回调使用。 */
    fun attachContext(context: Context) {
        appContext = context.applicationContext
        val prefs = context.applicationContext
            .getSharedPreferences("linkcast", Context.MODE_PRIVATE)
        speakerVoiceMode = prefs
            // v2 默认改为媒体音路：连接后手机仍可正常播放其他 APP 的声音。
            // 旧键 speaker_voice_mode 不再读取，避免老用户被迁移成通话音路。
            .getBoolean("speaker_voice_mode_v2", false)
        if (prefs.contains("camera_front_v1")) {
            useFrontCamera = prefs.getBoolean("camera_front_v1", true)
            facingInitialized = true
        }
    }

    /** 读取 / 探测摄像头可用性；首次探测时决定默认方向（没有前摄时默认后摄）。 */
    @Synchronized
    private fun ensureCameraAvailability(): Pair<Boolean, Boolean> {
        cameraAvailability?.let { return it }
        val ctx = appContext ?: return true to true
        val probed = runCatching { CameraAvailability.probe(ctx) }.getOrDefault(true to true)
        cameraAvailability = probed
        if (!facingInitialized) {
            useFrontCamera = if (probed.first) true else probed.second
            facingInitialized = true
        }
        return probed
    }

    private fun saveCameraFacing(context: Context, front: Boolean) {
        runCatching {
            context.getSharedPreferences("linkcast", Context.MODE_PRIVATE)
                .edit().putBoolean("camera_front_v1", front).apply()
        }
    }

    /** 当前摄像头状态：`"front|hasFront|hasBack"`，供界面展示与切换判断。 */
    @JvmStatic
    fun getCameraState(): String {
        val (hasFront, hasBack) = ensureCameraAvailability()
        val front = if (!hasBack && hasFront) {
            true
        } else if (!hasFront && hasBack) {
            false
        } else {
            useFrontCamera
        }
        return "${if (front) "front" else "back"}|${if (hasFront) 1 else 0}|${if (hasBack) 1 else 0}"
    }

    /**
     * 供 JNI 回调使用：用已注册的 Context 启动。
     *
     * 签名必须与 Rust 侧 `jni_callback::call_start` 一致：
     *   (Context?, String, String) -> String?
     * 返回 null 表示成功。
     */
    @JvmStatic
    fun start(context: Context?, host: String, code: String): String? {
        return try {
            val ctx = context ?: appContext
            if (ctx == null) {
                Log.e(TAG, "Context 未注册，无法启动采集")
                return "内部错误：Context 未初始化"
            }
            startInternal(ctx, host, code)
        } catch (t: Throwable) {
            // 最外层兜底：任何未预期异常都必须变成可读错误串返回给 Rust，
            // 绝不能把异常抛回 JNI（否则 Rust 只能看到一个空返回值）。
            Log.e(TAG, "start 未捕获异常: ${t.javaClass.name}: ${t.message}", t)
            runCatching { cleanup() }.onFailure { Log.w(TAG, "异常后清理失败: ${it.message}") }
            isStreaming = false
            "启动失败: ${t.javaClass.simpleName}${t.message?.let { ": $it" } ?: ""}"
        }
    }

    /** 供 JNI 回调使用的静态停止入口。 */
    @JvmStatic
    fun stopStatic() {
        stop()
    }

    /**
     * 连接电脑并开始推流（Kotlin 侧直接调用）。
     *
     * @param host 电脑局域网 IP
     * @param code 6 位配对码
     * @return null 表示成功；非 null 为可读的错误信息
     */
    fun begin(context: Context, host: String, code: String): String? {
        attachContext(context)
        return startInternal(context, host, code)
    }

    @Synchronized
    private fun startInternal(context: Context, host: String, code: String): String? {
        ensureCameraAvailability()
        val nativeRunning = runCatching { LinkCastNative.isRunning() }.getOrDefault(false)
        Log.i(
            TAG,
            "开始启动采集：host=$host isStreaming=$isStreaming nativeRunning=$nativeRunning " +
                "camera=$cameraEnabled microphone=$microphoneEnabled speaker=$speakerEnabled"
        )

        if (isStreaming) {
            // 只有底层媒体发送确实还在运行才算「已在推流」。
            // 否则说明上一次会话异常退出留下了残留标记：静默返回 null 会让
            // 这次连接什么都不做（电脑端只能等到超时），必须先清掉再继续。
            if (nativeRunning) {
                Log.w(TAG, "已在推流中，忽略重复启动")
                return null
            }
            Log.w(TAG, "isStreaming=true 但底层媒体发送未运行，按残留状态清理后重新连接")
            runCatching { cleanup() }.onFailure { Log.w(TAG, "清理残留状态失败: ${it.message}") }
            isStreaming = false
        }

        // 任何残留资源先释放，保证从干净状态开始
        if (videoEncoder != null || audioCapture != null || audioPlayer != null || multicast != null) {
            Log.w(TAG, "启动前发现残留资源，先清理")
            runCatching { cleanup() }.onFailure { Log.w(TAG, "启动前清理失败: ${it.message}") }
        }

        try {
            // ---- 1. 组播锁（局域网发现必需）----
            multicast = MulticastHelper(context).also { it.acquire() }
            Log.i(TAG, "组播锁已获取")

            // ---- 1.5 前台服务（息屏后继续推流）----
            //
            // 必须在「连接成功之后」才启动：失败时不留常驻通知。
            // 但要在「采集之前」启动：CameraX 在后台无前台服务时会被拒。
            StreamService.start(context, host)

            // ---- 2. 连接 + 握手 ----
            Log.i(TAG, "连接电脑 $host，配对码 $code")
            val stageStart = android.os.SystemClock.elapsedRealtime()
            val packed = LinkCastNative.connect(host, code)
            Log.i(
                TAG,
                "握手返回 $packed（耗时 ${android.os.SystemClock.elapsedRealtime() - stageStart}ms）"
            )
            if (packed <= 0) {
                val msg = when (packed) {
                    -1 -> "参数无效，请检查配对码"
                    -2 -> "无法连接电脑，请确认在同一 Wi-Fi，或用数据线连接并开启 USB 网络共享"
                    -3 -> "握手超时，请重试"
                    -4 -> "配对码错误，请重新输入"
                    -5 -> "参数协商失败"
                    else -> "连接失败（错误码 $packed）"
                }
                Log.e(TAG, "连接失败: $msg")
                cleanup()
                return msg
            }

            val width = LinkCastNative.unpackWidth(packed)
            val height = LinkCastNative.unpackHeight(packed)
            val fps = LinkCastNative.getFps().coerceAtLeast(1)
            // 记下协商结果：扫码暂停采集后要按同样的参数恢复
            lastPacked = packed
            Log.i(TAG, "握手成功，协商参数 ${width}x${height}@${fps}")

            // ---- 3. 视频：CameraX + MediaCodec ----
            if (cameraEnabled) {
                val config = VideoConfig(
                    width = width,
                    height = height,
                    fps = fps,
                    useFrontCamera = useFrontCamera,
                )

                videoEncoder = VideoEncoder(
                    context = context,
                    config = config,
                    onOrientation = { rotation, mirror ->
                        LinkCastNative.onCameraOrientation(rotation, mirror)
                    },
                    onActualFacing = { front ->
                        useFrontCamera = front
                        facingInitialized = true
                        saveCameraFacing(context, front)
                    },
                ) { data, isKey, tsUs ->
                    LinkCastNative.pushVideo(data, isKey, tsUs / 1000)
                }.also {
                    try {
                        it.start()
                        Log.i(TAG, "视频采集已启动")
                    } catch (e: Throwable) {
                        Log.e(TAG, "视频采集启动失败", e)
                        cleanup()
                        // 错误信息可能只有 message 为空——比如 IllegalArgumentException
                        // 来自 native 层。这时退回到「类型名」，别让界面显示空白。
                        val detail = e.message?.takeIf { m -> m.isNotBlank() }
                            ?: e.javaClass.simpleName
                        return "摄像头启动失败: $detail"
                    }
                }
            } else {
                Log.i(TAG, "摄像头开关为关，跳过视频采集")
            }

            // ---- 4. 音频：麦克风 → Rust 侧 Opus 编码 ----
            if (microphoneEnabled) {
                audioCapture = AudioCapture { pcm, tsUs ->
                    LinkCastNative.pushPcm(pcm, tsUs / 1000)
                }.also {
                    try {
                        // 传入 context：内部要申请通话音频焦点，
                        // 否则息屏后麦克风会被系统降为静默采集。
                        it.start(context)
                        Log.i(TAG, "麦克风采集已启动")
                    } catch (e: Throwable) {
                        Log.e(TAG, "音频采集启动失败", e)
                        // 音频失败不致命，视频还能用
                    }
                }
            } else {
                Log.i(TAG, "麦克风开关为关，跳过音频采集")
            }

            // ---- 5. 扬声器：播放电脑传来的声音 ----
            if (speakerEnabled) {
                audioPlayer = AudioPlayer(appContext, speakerVoiceMode).also {
                    try {
                        it.start()
                        Log.i(TAG, "下行音频播放已启动")
                    } catch (e: Throwable) {
                        Log.w(TAG, "音频播放启动失败: ${e.message}", e)
                    }
                }
            } else {
                Log.i(TAG, "扬声器开关为关，跳过下行播放")
            }

            isStreaming = true
            Log.i(TAG, "推流已启动")
            return null
        } catch (t: Throwable) {
            // 任何阶段抛出的异常都记录完整堆栈，并把可读原因返回给 Rust。
            Log.e(TAG, "启动采集异常: ${t.javaClass.name}: ${t.message}", t)
            runCatching { cleanup() }.onFailure { Log.w(TAG, "异常后清理失败: ${it.message}") }
            isStreaming = false
            return "启动失败: ${t.javaClass.simpleName}${t.message?.let { ": $it" } ?: ""}"
        }
    }

    /** 停止推流并释放全部资源。 */
    @Synchronized
    fun stop() {
        if (!isStreaming && videoEncoder == null && audioCapture == null &&
            audioPlayer == null && multicast == null
        ) {
            return
        }
        Log.i(TAG, "停止推流")
        try {
            cleanup()
        } catch (t: Throwable) {
            Log.e(TAG, "停止推流清理异常: ${t.javaClass.name}: ${t.message}", t)
        } finally {
            // 无论清理是否出错都必须复位，否则下一次连接会被 isStreaming 卡住
            isStreaming = false
        }
    }

    private fun cleanup() {
        // 每一步单独隔离：任何一步失败都不能阻止后面的资源释放，
        // 更不能把异常抛给调用方（JNI 回调线程/前台服务线程）。
        runCatching { audioCapture?.stop() }
            .onFailure { Log.w(TAG, "停止音频采集失败: ${it.message}", it) }
        audioCapture = null

        runCatching { videoEncoder?.stop() }
            .onFailure { Log.w(TAG, "停止视频采集失败: ${it.message}", it) }
        videoEncoder = null

        runCatching { audioPlayer?.stop() }
            .onFailure { Log.w(TAG, "停止音频播放失败: ${it.message}", it) }
        audioPlayer = null

        runCatching { LinkCastNative.stopMedia() }
            .onFailure { Log.w(TAG, "停止媒体发送失败: ${it.message}", it) }

        runCatching { multicast?.release() }
            .onFailure { Log.w(TAG, "释放组播锁失败: ${it.message}", it) }
        multicast = null

        // 收起常驻通知，释放 WakeLock / WifiLock。
        // 必须在资源释放之后调用：先停采集，再撤前台身份，
        // 避免系统在「已无前台服务」的瞬间冻结采集线程。
        runCatching { appContext?.let { StreamService.stop(it) } }
            .onFailure { Log.w(TAG, "停止前台服务失败: ${it.message}", it) }
    }

    /**
     * 切换前后摄像头。
     *
     * - 未推流 / 摄像头关闭：只切换下次使用的首选方向并持久化；
     * - 推流中：热切换——只重启摄像头编码器，音频与信令连接保持不断，
     *   新摄像头绑定后会自动上报新的画面方向。
     *
     * @return 切换后的状态串 `"front|hasFront|hasBack"`
     */
    @JvmStatic
    @Synchronized
    fun switchCamera(): String {
        val ctx = appContext ?: return getCameraState()
        val (hasFront, hasBack) = ensureCameraAvailability()
        val previous = useFrontCamera
        if (!hasFront && !hasBack) {
            toast("未检测到可用摄像头")
            return getCameraState()
        }
        val target = if (previous) {
            if (hasBack) {
                false
            } else {
                toast("本机没有可用的后置摄像头")
                return getCameraState()
            }
        } else {
            if (hasFront) {
                true
            } else {
                toast("本机没有可用的前置摄像头")
                return getCameraState()
            }
        }

        Log.i(
            TAG,
            "切换摄像头: ${if (previous) "前置" else "后置"} -> ${if (target) "前置" else "后置"}" +
                "（streaming=$isStreaming cameraEnabled=$cameraEnabled）",
        )
        useFrontCamera = target
        facingInitialized = true
        saveCameraFacing(ctx, target)

        if (!isStreaming || !cameraEnabled) {
            return getCameraState()
        }

        // 热切换：停旧编码器（释放相机）→ 按相反方向重建，音频与信令不动
        val old = videoEncoder
        videoEncoder = null
        runCatching { old?.stop() }.onFailure { Log.w(TAG, "停止旧摄像头失败: ${it.message}") }

        if (startVideoEncoder()) {
            toast("已切换到${if (target) "前置" else "后置"}摄像头")
        } else {
            Log.w(TAG, "切换到${if (target) "前置" else "后置"}摄像头失败，恢复原方向")
            useFrontCamera = previous
            saveCameraFacing(ctx, previous)
            val restored = startVideoEncoder()
            toast(
                if (restored) {
                    "切换摄像头失败，已恢复${if (previous) "前置" else "后置"}摄像头"
                } else {
                    "切换摄像头失败"
                },
            )
        }
        return getCameraState()
    }

    /** 请求关键帧，用于网络丢包后快速恢复。 */
    fun requestKeyframe() {
        videoEncoder?.requestKeyframe()
    }

    /** 当前统计。 */
    fun stats(): LinkCastNative.Stats? {
        return if (isStreaming) {
            LinkCastNative.parseStats(LinkCastNative.getStats())
        } else {
            null
        }
    }

    /**
     * 供 JNI 调用的播放入口：把电脑传来的 PCM 写入 AudioTrack。
     *
     * 签名必须与 Rust 侧 `jni_callback::call_play_audio` 一致：
     *   `([B)V` —— 接收一个 byte[]，无返回值。
     *
     * # 为什么放在 StreamController 上
     *
     * Rust 侧只持有一个 `StreamController` 的 GlobalRef（见 `registerController`），
     * 不再为播放器单独注册一个类，减少一处需要维护的 JNI 绑定。
     *
     * # 线程与异常
     *
     * 这个函数每 20ms 被调用一次，任何异常都不能抛回 Rust——
     * 一次异常会让后续 JNI 调用连锁失败。所以这里全部 `runCatching` 吞掉，
     * 只在 debug 时打一次日志。
     */
    @JvmStatic
    fun playPcmStatic(pcm: ByteArray) {
        val player = audioPlayer ?: return
        runCatching {
            player.write(pcm)
        }.onFailure {
            if (!audioWriteErrorLogged) {
                audioWriteErrorLogged = true
                Log.e(TAG, "写入 AudioTrack 失败（后续同类错误不再打印）: ${it.message}")
            }
        }
    }

    /**
     * 启动扫码界面。由 Rust 的 `scan_qr_code` 命令通过 JNI 调用。
     *
     * @return true 表示已成功拉起扫码界面
     */
    @JvmStatic
    fun startScan(): Boolean {
        val ctx = appContext ?: return false
        return try {
            // ============================================================
            // 关键：扫码前必须暂停摄像头采集
            // ============================================================
            //
            // # 为什么
            //
            // 推流时 `VideoEncoder` 已经通过 CameraX 独占了相机。
            // 扫码界面再 `bindToLifecycle` 同一个相机时，CameraX
            // 会在内部状态机上拿到 null（混淆后表现为
            // `NullPointerException ... t41.a(SourceFile:13)`），
            // 于是界面刚打开就崩/闪退。
            //
            // 真机实测：`ScanActivity` 只存活 45ms 就被 finish()。
            //
            // 解决：先停掉视频采集，让出相机；扫码结束（onDestroy）
            // 时再由 StreamController 恢复。
            if (isStreaming) {
                Log.i(TAG, "扫码前暂停视频采集，让出相机")
                videoEncoder?.stop()
                videoEncoder = null
                wasStreamingBeforeScan = true
            }

            val intent = android.content.Intent(ctx, ScanActivity::class.java)
            intent.addFlags(android.content.Intent.FLAG_ACTIVITY_NEW_TASK)
            ctx.startActivity(intent)
            Log.i(TAG, "扫码界面已启动")
            true
        } catch (e: Exception) {
            Log.e(TAG, "启动扫码界面失败: ${e.message}", e)
            false
        }
    }

    /** 扫码结束后恢复视频采集。由 MainActivity.onResume 调用。 */
    @JvmStatic
    fun resumeAfterScan() {
        if (!wasStreamingBeforeScan) return
        wasStreamingBeforeScan = false

        if (!isStreaming) return
        // 用户在扫码期间（或之前）关掉了摄像头：不要偷偷把相机重新打开
        if (!cameraEnabled) return
        if (videoEncoder != null) return

        Log.i(TAG, "扫码结束，恢复视频采集")
        startVideoEncoder()
    }

    /** 按上次协商出的参数启动视频采集（扫码恢复 / 摄像头开关 / 切换摄像头共用）。 */
    private fun startVideoEncoder(): Boolean {
        val ctx = appContext ?: return false
        if (videoEncoder != null) return true

        val width = LinkCastNative.unpackWidth(lastPacked)
        val height = LinkCastNative.unpackHeight(lastPacked)
        val fps = LinkCastNative.getFps().coerceAtLeast(1)

        val config = VideoConfig(
            width = width,
            height = height,
            fps = fps,
            useFrontCamera = useFrontCamera,
        )
        val enc = VideoEncoder(
            context = ctx,
            config = config,
            onOrientation = { rotation, mirror ->
                LinkCastNative.onCameraOrientation(rotation, mirror)
            },
            onActualFacing = { front ->
                useFrontCamera = front
                facingInitialized = true
                saveCameraFacing(ctx, front)
            },
        ) { data, isKey, tsUs ->
            LinkCastNative.pushVideo(data, isKey, tsUs / 1000)
        }
        val ok = runCatching { enc.start() }
            .onFailure { e ->
                Log.e(TAG, "视频采集启动失败: ${e.message}", e)
            }
            .isSuccess
        if (ok) {
            videoEncoder = enc
        } else {
            runCatching { enc.stop() }
            videoEncoder = null
        }
        return ok
    }

    /**
     * 功能开关（摄像头 / 麦克风 / 扬声器）。
     *
     * 由 Rust 的 `set_features` 命令通过 JNI 调用。开关不只是界面状态，
     * 要真的停掉或重启对应的采集与播放：
     *   - camera     → VideoEncoder.stop() / 重新 start
     *   - microphone → AudioCapture.stop() / 重新 start
     *   - speaker    → AudioPlayer.stop() / 重新 start
     * 未连接时只记下开关，下一次连接按它决定启动哪些采集。
     */
    @JvmStatic
    fun setFeature(name: String, enabled: Boolean) {        when (name) {
            "camera" -> {
                if (cameraEnabled == enabled) return
                cameraEnabled = enabled
                Log.i(TAG, "摄像头开关: $enabled")
                if (!isStreaming) return
                if (enabled) {
                    startVideoEncoder()
                } else {
                    videoEncoder?.stop()
                    videoEncoder = null
                }
            }

            "microphone" -> {
                if (microphoneEnabled == enabled) return
                microphoneEnabled = enabled
                Log.i(TAG, "麦克风开关: $enabled")
                if (!isStreaming) return
                if (enabled) {
                    if (audioCapture == null) {
                        val ctx = appContext ?: return
                        audioCapture = AudioCapture { pcm, tsUs ->
                            LinkCastNative.pushPcm(pcm, tsUs / 1000)
                        }.also {
                            runCatching { it.start(ctx) }
                                .onFailure { e -> Log.e(TAG, "音频采集启动失败", e) }
                        }
                    }
                } else {
                    audioCapture?.stop()
                    audioCapture = null
                }
            }

            "speaker" -> {
                if (speakerEnabled == enabled) return
                speakerEnabled = enabled
                Log.i(TAG, "扬声器开关: $enabled")
                if (!isStreaming) return
                if (enabled) {
                    if (audioPlayer == null) {
                        audioPlayer = AudioPlayer(appContext, speakerVoiceMode).also {
                            runCatching { it.start() }
                                .onFailure { e -> Log.w(TAG, "音频播放启动失败: ${e.message}") }
                        }
                    }
                } else {
                    audioPlayer?.stop()
                    audioPlayer = null
                }
            }
        }
    }

    /**
     * 切换扬声器音路：
     *   true  = 通话音路（占用通话音路，可能暂停其他音频）
     *   false = 媒体音路（默认；可与其他 APP 同时播放）
     *
     * 推流中切换会重建 AudioPlayer；未连接时只记下，下次连接生效。
     */
    @JvmStatic
    fun setSpeakerMode(voiceMode: Boolean) {
        if (speakerVoiceMode == voiceMode) return
        speakerVoiceMode = voiceMode
        appContext?.getSharedPreferences("linkcast", Context.MODE_PRIVATE)
            ?.edit()?.putBoolean("speaker_voice_mode_v2", voiceMode)?.apply()
        Log.i(TAG, "扬声器音路: ${if (voiceMode) "通话音（可能占用通话音路）" else "媒体音（可与其他 APP 同时播放）"}")
        if (!isStreaming || !speakerEnabled) return
        audioPlayer?.stop()
        audioPlayer = AudioPlayer(appContext, voiceMode).also {
            runCatching { it.start() }
                .onFailure { e -> Log.w(TAG, "切换音路后播放启动失败: ${e.message}") }
        }
    }

    @JvmStatic
    fun getSpeakerMode(): Boolean = speakerVoiceMode

    /** 打开系统电池优化白名单申请页；已加入时打开应用信息页。 */
    @JvmStatic
    fun openAppSettings() {
        val ctx = appContext ?: return
        runCatching {
            if (android.os.Build.VERSION.SDK_INT >= android.os.Build.VERSION_CODES.M) {
                val pm = ctx.getSystemService(Context.POWER_SERVICE) as android.os.PowerManager
                if (!pm.isIgnoringBatteryOptimizations(ctx.packageName)) {
                    val intent = android.content.Intent(
                        android.provider.Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS,
                        android.net.Uri.parse("package:${ctx.packageName}"),
                    ).addFlags(android.content.Intent.FLAG_ACTIVITY_NEW_TASK)
                    ctx.startActivity(intent)
                    return
                }
            }
            val intent = android.content.Intent(
                android.provider.Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
                android.net.Uri.parse("package:${ctx.packageName}"),
            ).addFlags(android.content.Intent.FLAG_ACTIVITY_NEW_TASK)
            ctx.startActivity(intent)
        }.onFailure { Log.w(TAG, "打开应用设置失败: ${it.message}") }
    }

    /** 是否已加入电池优化白名单（保活相关）。 */
    @JvmStatic
    fun isIgnoringBatteryOptimizations(): Boolean {
        val ctx = appContext ?: return false
        return runCatching {
            val pm = ctx.getSystemService(Context.POWER_SERVICE) as android.os.PowerManager
            pm.isIgnoringBatteryOptimizations(ctx.packageName)
        }.getOrDefault(false)
    }

    /** 扫码期间是否暂停过采集 */
    @Volatile
    private var wasStreamingBeforeScan = false

    /** 最近一次握手的协商结果（用于恢复采集） */
    @Volatile
    private var lastPacked = 0

    /** 当前是否有扫码界面在前台。 */
    @JvmStatic
    fun isScanning(): Boolean = scanOpen

    /** 扫码界面开/关时由 ScanActivity 调用。 */
    @JvmStatic
    fun setScanOpen(open: Boolean) {
        scanOpen = open
    }

    @Volatile
    private var scanOpen = false

    /** 避免每帧打日志刷屏 */
    @Volatile
    private var audioWriteErrorLogged = false

    /**
     * 读取设备信息，供 Rust 展示在界面上。
     *
     * 返回格式：`型号|Android版本|设备ID`
     * 例如：`23013RK75C|15|phone-a1b2c3d4`
     *
     * # 为什么设备 ID 也要 Kotlin 提供
     *
     * Rust 想持久化设备 ID 需要可写路径，但 `/data/local/tmp` 对普通 App
     * 不可写（真机实测写失败，导致每次启动都生成新 ID，PC 列表里出现
     * 多台「同名不同 ID」的同一台手机）。
     *
     * App 私有目录 `filesDir` 是唯一可靠的位置，只有 Kotlin 能拿到。
     */
    @JvmStatic
    fun getDeviceInfo(): String {
        val model = runCatching { android.os.Build.MODEL }.getOrDefault("").ifEmpty {
            runCatching { android.os.Build.DEVICE }.getOrDefault("Android")
        }
        val version = runCatching { android.os.Build.VERSION.RELEASE }.getOrDefault("")

        // 设备 ID：首次生成后写入私有目录，之后一直复用
        val id = runCatching {
            val ctx = appContext
            if (ctx != null) {
                val f = java.io.File(ctx.filesDir, "device_id")
                if (f.exists()) {
                    f.readText().trim().takeIf { it.isNotEmpty() }
                } else {
                    val newId = "phone-" + java.util.UUID.randomUUID().toString().replace("-", "").take(16)
                    f.writeText(newId)
                    newId
                }
            } else {
                null
            }
        }.getOrNull() ?: "phone-unknown"

        return "$model|$version|$id"
    }

    /** 当前温度等级（0-3）。 */
    fun thermalLevel(context: Context): Int = ThermalMonitor.currentLevel(context)

    /** 根据温度建议的分辨率。 */
    fun suggestedResolution(context: Context): Pair<Int, Int> =
        ThermalMonitor.suggestedResolution(ThermalMonitor.currentLevel(context))

    /**
     * Rust 通知：有 PC 请求连接，请弹窗让用户确认。
     *
     * 由 reverse.rs 的 notify_connect_request 通过 JNI 调用。
     */
    @JvmStatic
    fun onConnectRequest(pcName: String, ip: String, code: String) {
        Log.i(TAG, "收到连接请求: " + pcName + " (" + ip + ") 配对码 " + code)
        ConnectDialog.show(pcName, ip, code)
    }

    /**
     * Rust 请求撤回「连接确认框」。
     *
     * 超时后才会调用：Rust 侧已放弃等待，此时用户再点「允许」没有意义，
     * 必须把弹窗收掉并说明原因，否则用户会以为「点了没反应」。
     */
    @JvmStatic
    fun dismissConnectRequest(reason: String) {
        Log.i(TAG, "撤回连接请求: " + reason)
        ConnectDialog.dismiss(reason)
    }

    /** Rust 请求弹一条 Toast（不打断操作）。 */
    @JvmStatic
    fun toast(message: String) {
        Log.i(TAG, "Toast: " + message)
        val ctx = appContext ?: return
        android.os.Handler(android.os.Looper.getMainLooper()).post {
            runCatching {
                android.widget.Toast.makeText(ctx, message, android.widget.Toast.LENGTH_LONG)
                    .show()
            }
        }
    }

    @JvmStatic
    fun isStreamingNow(): Boolean = isStreaming
}
