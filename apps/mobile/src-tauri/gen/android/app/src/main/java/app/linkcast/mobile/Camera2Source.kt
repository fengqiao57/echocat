package app.linkcast.mobile

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.graphics.SurfaceTexture
import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraDevice
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CameraMetadata
import android.hardware.camera2.CaptureRequest
import android.hardware.display.DisplayManager
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.util.Log
import android.util.Size
import android.view.Display
import android.view.Surface
import androidx.core.content.ContextCompat

/**
 * Camera2 直连相机，输出到编码器的输入 Surface。
 *
 * # 为什么需要它（有了 CameraX 还要自己写）
 *
 * CameraX 的 `ProcessCameraProvider.getInstance()` 在部分虚拟设备上
 * **永远不完成**：不回调、不报错、不打日志。雷电模拟器就是这样。
 * 表现是「编码器起来了，但一帧画面都没送出去」。
 *
 * Camera2 是系统 API，不依赖任何库的初始化流程，直接
 * `openCamera → createCaptureSession → setRepeatingRequest`，
 * 在任何 Android 7+ 设备上都能跑。
 *
 * # 与 CameraX 的分工
 *
 * 优先用 CameraX（它处理了机型兼容、旋转、对焦等大量细节）；
 * CameraX 超时未就绪时，回退到这里。
 */
class Camera2Source(
    private val context: Context,
    private val outputSurface: Surface,
    private val width: Int,
    private val height: Int,
    private val fps: Int,
    private val preferFront: Boolean,
    /** 画面方向回调：(顺时针旋转角度, 旋转后是否水平镜像) */
    private val onOrientation: (rotationDegrees: Int, mirroring: Boolean) -> Unit = { _, _ -> },
    /** 实际选中的摄像头方向（首选不存在时会回退） */
    private val onActualFacing: (front: Boolean) -> Unit = {},
) {
    companion object {
        private const val TAG = "LinkCastCam2"
        /** CameraX 就绪等待上限。超过就切到 Camera2。 */
        const val FALLBACK_TIMEOUT_MS = 2_000L
    }

    private var manager: CameraManager? = null
    private var device: CameraDevice? = null
    private var session: CameraCaptureSession? = null
    private var thread: HandlerThread? = null
    private var handler: Handler? = null
    /** 某些设备要求先给一个预览 surface 才能开会话；这里持有一个假 SurfaceTexture。 */
    private var dummyTexture: SurfaceTexture? = null
    private var dummySurface: Surface? = null

    @Volatile private var opened = false

    /** 实际选中的摄像头特征（用于 Camera2 方向计算） */
    private var selectedFront: Boolean = preferFront
    private var sensorOrientation: Int = if (preferFront) 270 else 90
    private var displayManager: DisplayManager? = null
    private var displayListener: DisplayManager.DisplayListener? = null
    private var lastReportedRotation = -1
    private var lastReportedMirror: Boolean? = null

    /** 是否已成功开出相机并建立会话。 */
    val isRunning: Boolean
        get() = opened && session != null

    /**
     * 打开相机。**必须在主线程调用**（Camera2 允许在任意有 Looper 的线程，
     * 但打开回调线程由我们指定，这里统一走主线程最省事）。
     *
     * 返回 true 表示相机请求已提交（真正开始出帧要看 `isRunning`）。
     */
    fun start(): Boolean {
        Log.i(TAG, "Camera2Source.start() 开始")

        if (ContextCompat.checkSelfPermission(context, Manifest.permission.CAMERA)
            != PackageManager.PERMISSION_GRANTED
        ) {
            Log.e(TAG, "缺少相机权限")
            return false
        }

        // 相机枚举与 openCamera 都可能阻塞（雷电模拟器上
        // getCameraCharacteristics 会卡住几十毫秒到几秒），
        // 绝不能放在主线程，否则整个 UI + CameraX 回调都会停住。
        registerDisplayListener()

        val ht = HandlerThread("linkcast-cam2").apply { start() }
        thread = ht
        val h = Handler(ht.looper)
        handler = h

        h.post {
            try {
                doStart()
            } catch (e: Throwable) {
                Log.e(TAG, "doStart 异常: ${e.javaClass.simpleName}: ${e.message}", e)
            }
        }
        return true
    }

    /** 监听显示旋转：横竖屏切换时只重新计算并上报方向（缓冲区方向不变）。 */
    private fun registerDisplayListener() {
        val dm = context.getSystemService(Context.DISPLAY_SERVICE) as? DisplayManager ?: return
        displayManager = dm
        val listener = object : DisplayManager.DisplayListener {
            override fun onDisplayAdded(displayId: Int) {}
            override fun onDisplayRemoved(displayId: Int) {}
            override fun onDisplayChanged(displayId: Int) {
                if (displayId != Display.DEFAULT_DISPLAY) return
                if (opened) reportOrientation()
                Handler(Looper.getMainLooper()).postDelayed({
                    if (opened) reportOrientation()
                }, 200)
            }
        }
        displayListener = listener
        runCatching {
            dm.registerDisplayListener(listener, Handler(Looper.getMainLooper()))
        }.onFailure { Log.w(TAG, "注册显示监听失败: ${it.message}") }
    }

    private fun reportOrientation() {
        if (!opened && session == null) return
        val displayDeg = CameraOrientation.displayDegrees(
            CameraOrientation.displayRotation(context),
        )
        val (rot, mirror) = CameraOrientation.compute(
            displayDeg,
            sensorOrientation,
            selectedFront,
        )
        if (rot == lastReportedRotation && mirror == lastReportedMirror) return
        lastReportedRotation = rot
        lastReportedMirror = mirror
        Log.i(
            TAG,
            "Camera2 画面方向: 顺时针 ${rot}°, 镜像=$mirror（显示 $displayDeg°, 传感器 $sensorOrientation°, ${if (selectedFront) "前摄" else "后摄"}）",
        )
        runCatching { onOrientation(rot, mirror) }
            .onFailure { Log.w(TAG, "方向回调失败: ${it.message}") }
    }

    private fun doStart() {
        Log.i(TAG, "doStart 开始（线程 ${Thread.currentThread().name}）")

        manager = context.getSystemService(Context.CAMERA_SERVICE) as? CameraManager
        if (manager == null) {
            Log.e(TAG, "CameraManager 不可用")
            return
        }

        val cameraId = pickCameraId()
        if (cameraId == null) {
            Log.e(TAG, "找不到可用的相机")
            return
        }
        Log.i(TAG, "选用相机 id=$cameraId")

        // 记录实际选中相机的方向特征（用于计算旋转 / 镜像）
        runCatching {
            val ch = manager?.getCameraCharacteristics(cameraId)
            val facing = ch?.get(CameraCharacteristics.LENS_FACING)
            selectedFront = facing == CameraCharacteristics.LENS_FACING_FRONT
            val sensor = ch?.get(CameraCharacteristics.SENSOR_ORIENTATION)
            sensorOrientation = sensor ?: if (selectedFront) 270 else 90
            Log.i(
                TAG,
                "相机 $cameraId 特征: facing=${if (selectedFront) "front" else "back"} sensorOrientation=$sensorOrientation",
            )
            runCatching { onActualFacing(selectedFront) }
        }.onFailure { Log.w(TAG, "读取相机特征失败: ${it.message}") }

        try {
            manager?.openCamera(cameraId, stateCallback, handler)
            Log.i(TAG, "已请求打开相机 $cameraId")
        } catch (e: Exception) {
            Log.e(TAG, "openCamera 失败: ${e.javaClass.simpleName}: ${e.message}", e)
        }
    }

    private fun pickCameraId(): String? {
        val mgr = manager ?: return null
        Log.i(TAG, "开始枚举相机")
        val ids = try {
            mgr.cameraIdList
        } catch (e: Throwable) {
            Log.e(TAG, "cameraIdList 失败: ${e.message}", e)
            return null
        }
        if (ids.isEmpty()) return null
        Log.i(TAG, "相机列表: ${ids.joinToString(",")}")

        val wantedFacing = if (preferFront) {
            CameraCharacteristics.LENS_FACING_FRONT
        } else {
            CameraCharacteristics.LENS_FACING_BACK
        }
        val fallbackFacing = if (preferFront) {
            CameraCharacteristics.LENS_FACING_BACK
        } else {
            CameraCharacteristics.LENS_FACING_FRONT
        }

        // 先找首选方向，找不到就退到另一个。
        // 注意：getCameraCharacteristics 在部分虚拟设备上极慢（秒级），
        // 因此只查询 facing 这一项，尽量少碰 HAL。
        var fallbackId: String? = null
        for (id in ids) {
            val facing = try {
                mgr.getCameraCharacteristics(id).get(CameraCharacteristics.LENS_FACING)
            } catch (e: Throwable) {
                Log.w(TAG, "查询相机 $id 特征失败: ${e.message}")
                continue
            }
            Log.i(TAG, "相机 $id facing=$facing")
            if (facing == wantedFacing) return id
            if (facing == fallbackFacing) fallbackId = id
        }
        return fallbackId ?: ids.firstOrNull()
    }

    private val stateCallback = object : CameraDevice.StateCallback() {
        override fun onOpened(camera: CameraDevice) {
            Log.i(TAG, "相机已打开")
            device = camera
            createSession(camera)
        }

        override fun onDisconnected(camera: CameraDevice) {
            Log.w(TAG, "相机断开")
            camera.close()
            device = null
            opened = false
        }

        override fun onError(camera: CameraDevice, error: Int) {
            Log.e(TAG, "相机错误: $error")
            camera.close()
            device = null
            opened = false
        }
    }

    private fun createSession(camera: CameraDevice) {
        val target = chooseSize(camera)

        try {
            val builder = camera.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW)

            // 1. 编码器 surface（真正要给的数据）
            builder.addTarget(outputSurface)

            // 2. 有些设备必须至少有一个「预览」目标才会出帧，
            //    这里挂一个不消费的 dummy surface 兜底。
            val dummy = createDummySurface()
            if (dummy != null) builder.addTarget(dummy)

            builder.set(
                CaptureRequest.CONTROL_MODE,
                CameraMetadata.CONTROL_MODE_AUTO,
            )
            builder.set(CaptureRequest.CONTROL_AF_MODE, CameraMetadata.CONTROL_AF_MODE_CONTINUOUS_PICTURE)

            val targets = mutableListOf(outputSurface)
            if (dummy != null) targets.add(dummy)

            val request = builder.build()

            @Suppress("DEPRECATION")
            camera.createCaptureSession(
                targets,
                object : CameraCaptureSession.StateCallback() {
                    override fun onConfigured(s: CameraCaptureSession) {
                        session = s
                        try {
                            s.setRepeatingRequest(request, null, handler)
                            opened = true
                            Log.i(TAG, "上帧请求已提交 ${target.width}x${target.height}")
                            reportOrientation()
                        } catch (e: Exception) {
                            Log.e(TAG, "setRepeatingRequest 失败: ${e.message}", e)
                        }
                    }

                    override fun onConfigureFailed(s: CameraCaptureSession) {
                        Log.e(TAG, "会话配置失败")
                    }
                },
                handler,
            )
        } catch (e: Exception) {
            Log.e(TAG, "createCaptureSession 失败: ${e.javaClass.simpleName}: ${e.message}", e)
        }
    }

    /** 选一个接近目标分辨率的输出尺寸。 */
    private fun chooseSize(camera: CameraDevice): Size {
        val mgr = manager ?: return Size(width, height)
        return try {
            val ch = mgr.getCameraCharacteristics(camera.id)
            val map = ch.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP)
            val sizes = map?.getOutputSizes(android.graphics.ImageFormat.PRIVATE)
                ?: map?.getOutputSizes(SurfaceTexture::class.java)
            if (sizes.isNullOrEmpty()) {
                Size(width, height)
            } else {
                // 取不大于目标的最大尺寸，避免模拟器不支持 1080p 时黑屏
                sizes.filter { it.width <= width && it.height <= height }
                    .maxByOrNull { it.width.toLong() * it.height }
                    ?: sizes.minByOrNull { it.width.toLong() * it.height }
                    ?: Size(width, height)
            }
        } catch (e: Exception) {
            Log.w(TAG, "查询尺寸失败，使用默认: ${e.message}")
            Size(width, height)
        }
    }

    private fun createDummySurface(): Surface? {
        return try {
            val tex = SurfaceTexture(0)
            tex.setDefaultBufferSize(16, 16)
            val s = Surface(tex)
            dummyTexture = tex
            dummySurface = s
            s
        } catch (e: Exception) {
            Log.w(TAG, "创建 dummy surface 失败: ${e.message}")
            null
        }
    }

    fun stop() {
        opened = false
        runCatching { displayManager?.unregisterDisplayListener(displayListener) }
        displayManager = null
        displayListener = null
        lastReportedRotation = -1
        lastReportedMirror = null
        runCatching { session?.close() }
        session = null
        runCatching { device?.close() }
        device = null
        runCatching { dummySurface?.release() }
        dummySurface = null
        runCatching { dummyTexture?.release() }
        dummyTexture = null
        thread?.quitSafely()
        thread = null
        handler = null
        Log.i(TAG, "Camera2 已停止")
    }
}
