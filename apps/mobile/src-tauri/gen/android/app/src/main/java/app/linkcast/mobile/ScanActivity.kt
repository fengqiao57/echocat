package app.linkcast.mobile

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.PorterDuff
import android.graphics.PorterDuffXfermode
import android.graphics.RectF
import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraDevice
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CaptureRequest
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.util.Log
import android.util.Size
import android.view.Gravity
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.ViewGroup
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView
import androidx.activity.ComponentActivity
import androidx.core.content.ContextCompat
import com.google.mlkit.vision.barcode.BarcodeScannerOptions
import com.google.mlkit.vision.barcode.BarcodeScanning
import com.google.mlkit.vision.barcode.common.Barcode
import com.google.mlkit.vision.common.InputImage

/**
 * 扫码界面（Camera2 + SurfaceView）。
 *
 * # 为什么回到 SurfaceView
 *
 * TextureView 尝试了很久都不出画面（相机正常出帧、ImageReader 正常收到数据，
 * 但屏幕上就是黑的），怀疑是 TextureView 的 SurfaceTexture 在相机绑定后
 * 被重新创建，导致两者指向不同缓冲区。
 *
 * SurfaceView 是更底层的方案：系统直接把相机数据贴到一个硬件图层，
 * 不经过 View 的绘制流程，**最稳定**。真机实测第一次用 SurfaceView 时
 * 画面是能显示的（只是当时没处理宽高比，被拉伸了）。
 *
 * # 如何避免拉伸
 *
 * SurfaceView 不支持 Matrix 变换，但可以控制**它自身的大小**：
 *
 * ```text
 * 容器（全屏 1080×2400）
 *   └── SurfaceView（按相机画面比例算出来的尺寸，居中放置）
 * ```
 *
 * 相机画面是 4:3（横），旋转 90° 后有效比例是 3:4（竖）。
 * 所以把 SurfaceView 设成「宽 = 屏宽，高 = 屏宽 × 4/3」，
 * 上下多出来的部分被容器裁掉（或留黑边）。
 *
 * 这样画面**完全不变形**，也不需要任何矩阵运算。
 */
class ScanActivity : ComponentActivity() {

    companion object {
        private const val TAG = "LinkCastScan"
        const val EXTRA_RESULT = "scan_result"
        private const val FRAME_RATIO = 0.68f
    }

    private var previewView: SurfaceView? = null
    private var cameraManager: CameraManager? = null
    private var device: CameraDevice? = null
    private var session: CameraCaptureSession? = null
    private var imageReader: android.media.ImageReader? = null
    private var thread: HandlerThread? = null
    private var handler: Handler? = null

    private val scanner by lazy {
        BarcodeScanning.getClient(
            BarcodeScannerOptions.Builder()
                .setBarcodeFormats(Barcode.FORMAT_QR_CODE)
                .build()
        )
    }

    @Volatile
    private var done = false

    private var sensorOrientation = 90
    private var frameCount = 0

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        Log.i(TAG, "onCreate")

        if (ContextCompat.checkSelfPermission(this, Manifest.permission.CAMERA)
            != PackageManager.PERMISSION_GRANTED
        ) {
            Log.e(TAG, "缺少相机权限")
            finish()
            return
        }

        buildUi()
        StreamController.setScanOpen(true)

        val ht = HandlerThread("linkcast-scan").apply { start() }
        thread = ht
        handler = Handler(ht.looper)

        previewView?.holder?.addCallback(object : SurfaceHolder.Callback {
            override fun surfaceCreated(holder: SurfaceHolder) {
                Log.i(TAG, "Surface 已创建，开始开相机")
                openCamera()
            }

            override fun surfaceChanged(h: SurfaceHolder, f: Int, w: Int, hh: Int) {
                Log.i(TAG, "Surface 尺寸变化 ${w}x$hh")
            }

            override fun surfaceDestroyed(holder: SurfaceHolder) = Unit
        })
    }

    private fun buildUi() {
        val root = FrameLayout(this).apply { setBackgroundColor(Color.BLACK) }

        val sv = SurfaceView(this)
        previewView = sv
        // 居中放置，具体尺寸在 openCamera 里按相机比例设置
        root.addView(
            sv,
            FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT,
                Gravity.CENTER,
            ),
        )

        root.addView(
            ScanFrameOverlay(this, FRAME_RATIO),
            FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT,
            ),
        )

        root.addView(
            TextView(this).apply {
                text = "对准框内二维码"
                setTextColor(Color.WHITE)
                textSize = 17f
                gravity = Gravity.CENTER
                setPadding(0, 56, 0, 24)
            },
            FrameLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT,
                Gravity.TOP,
            ),
        )

        root.addView(
            TextView(this).apply {
                text = "扫到会自动识别并连接"
                setTextColor(0xFFAAAAAA.toInt())
                textSize = 13f
                gravity = Gravity.CENTER
                setPadding(0, 16, 0, 48)
            },
            FrameLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT,
                Gravity.BOTTOM,
            ),
        )

        setContentView(root)
    }

    private fun openCamera() {
        val mgr = getSystemService(Context.CAMERA_SERVICE) as? CameraManager
        if (mgr == null) {
            Log.e(TAG, "CameraManager 不可用")
            finish()
            return
        }
        cameraManager = mgr

        val ids = runCatching { mgr.cameraIdList }.getOrNull()
        if (ids.isNullOrEmpty()) {
            Log.e(TAG, "没有可用相机")
            finish()
            return
        }

        val backId = ids.firstOrNull { id ->
            runCatching {
                mgr.getCameraCharacteristics(id)
                    .get(CameraCharacteristics.LENS_FACING) == CameraCharacteristics.LENS_FACING_BACK
            }.getOrDefault(false)
        }
        val cameraId = backId ?: ids.first()

        val chars = runCatching { mgr.getCameraCharacteristics(cameraId) }.getOrNull()
        sensorOrientation = chars?.get(CameraCharacteristics.SENSOR_ORIENTATION) ?: 90

        // 选一个 4:3、且 YUV 与 SurfaceView 都支持的尺寸
        val chosen = runCatching {
            val map = chars?.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP)
            val yuv = map?.getOutputSizes(android.graphics.ImageFormat.YUV_420_888)
            val surf = map?.getOutputSizes(SurfaceHolder::class.java)
            yuv?.filter { s -> surf?.any { it.width == s.width && it.height == s.height } == true }
                ?.filter { it.width <= 1280 && it.height <= 1280 }
                ?.sortedByDescending { it.width.toLong() * it.height }
                ?.firstOrNull()
        }.getOrNull() ?: Size(1280, 960)

        Log.i(TAG, "相机 id=$cameraId，尺寸 ${chosen.width}x${chosen.height}，sensorOrientation=$sensorOrientation")

        // 按相机比例调整 SurfaceView 大小 —— 这就是「不变形」的关键
        fitSurfaceView(chosen)

        val reader = android.media.ImageReader.newInstance(
            chosen.width, chosen.height, android.graphics.ImageFormat.YUV_420_888, 2,
        )
        imageReader = reader
        reader.setOnImageAvailableListener({ r -> onFrame(r) }, handler)

        try {
            mgr.openCamera(cameraId, stateCallback, handler)
        } catch (e: Exception) {
            Log.e(TAG, "openCamera 失败: ${e.message}", e)
            finish()
        }
    }

    /**
     * 按相机画面比例调整 SurfaceView 的大小。
     *
     * # 原理
     *
     * SurfaceView 不能做矩阵变换，但可以改自身的 LayoutParams。
     *
     * 相机缓冲 1280×960（4:3），传感器旋转 90° 后显示为 960×1280（3:4 竖）。
     *
     * 让 SurfaceView：
     * - 宽度 = 屏幕宽（1080）
     * - 高度 = 1080 × 1280/960 = 1440
     *
     * 这样画面按比例铺满宽度，高度方向多出 360px。
     * 容器是全屏 2400，所以能完整容纳，**上下留黑边，画面完全不变形**。
     */
    private fun fitSurfaceView(size: Size) {
        val sv = previewView ?: return
        sv.post {
            val containerW = (sv.parent as? android.view.View)?.width ?: sv.width
            val containerH = (sv.parent as? android.view.View)?.height ?: sv.height
            if (containerW <= 0 || containerH <= 0) return@post

            val rotated = sensorOrientation == 90 || sensorOrientation == 270
            val imgW = if (rotated) size.height else size.width
            val imgH = if (rotated) size.width else size.height
            val imgRatio = imgW.toFloat() / imgH.toFloat()

            val containerRatio = containerW.toFloat() / containerH.toFloat()

            val w: Int
            val h: Int
            if (imgRatio > containerRatio) {
                // 画面更宽：以宽度为准
                w = containerW
                h = (containerW / imgRatio).toInt()
            } else {
                // 画面更高：以高度为准
                h = containerH
                w = (containerH * imgRatio).toInt()
            }

            val lp = sv.layoutParams as FrameLayout.LayoutParams
            lp.width = w
            lp.height = h
            lp.gravity = Gravity.CENTER
            sv.layoutParams = lp
            sv.requestLayout()

            Log.i(
                TAG,
                "SurfaceView 调整为 ${w}x$h（容器 ${containerW}x$containerH，图像比例 $imgRatio）"
            )
        }
    }

    private fun onFrame(reader: android.media.ImageReader) {
        if (done) {
            reader.acquireLatestImage()?.close()
            return
        }
        val image = reader.acquireLatestImage() ?: return
        try {
            frameCount++
            if (frameCount % 30 == 1) {
                Log.i(TAG, "处理第 $frameCount 帧 ${image.width}x${image.height}")
            }

            val nv21 = yuv420ToNv21(image)
            val yuv = android.graphics.YuvImage(
                nv21, android.graphics.ImageFormat.NV21,
                image.width, image.height, null,
            )
            val out = java.io.ByteArrayOutputStream()
            yuv.compressToJpeg(android.graphics.Rect(0, 0, image.width, image.height), 75, out)
            val bytes = out.toByteArray()
            val bmp = android.graphics.BitmapFactory.decodeByteArray(bytes, 0, bytes.size)
            image.close()

            if (bmp != null) processBitmap(bmp)
        } catch (e: Throwable) {
            Log.w(TAG, "处理帧失败: ${e.javaClass.simpleName}: ${e.message}")
            runCatching { image.close() }
        }
    }

    private fun processBitmap(bmp: android.graphics.Bitmap) {
        runOnUiThread {
            try {
                val image = InputImage.fromBitmap(bmp, sensorOrientation)
                scanner.process(image)
                    .addOnSuccessListener { barcodes ->
                        if (done) return@addOnSuccessListener
                        val value = barcodes.firstOrNull()?.rawValue
                        if (!value.isNullOrBlank()) {
                            done = true
                            Log.i(TAG, "识别到: $value")
                            deliver(value)
                        }
                    }
                    .addOnFailureListener { e ->
                        Log.w(TAG, "识别失败: ${e.javaClass.simpleName}: ${e.message}")
                    }
            } catch (e: Throwable) {
                Log.w(TAG, "processBitmap 失败: ${e.javaClass.simpleName}: ${e.message}")
            }
        }
    }

    private fun yuv420ToNv21(image: android.media.Image): ByteArray {
        val w = image.width
        val h = image.height
        val out = ByteArray(w * h * 3 / 2)
        val y = image.planes[0]
        val u = image.planes[1]
        val v = image.planes[2]

        var pos = 0
        val yBuf = y.buffer
        for (row in 0 until h) {
            yBuf.position(row * y.rowStride)
            yBuf.get(out, pos, w)
            pos += w
        }

        val uBuf = u.buffer
        val vBuf = v.buffer
        for (row in 0 until h / 2) {
            for (col in 0 until w / 2) {
                out[pos++] = vBuf.get(row * v.rowStride + col * v.pixelStride)
                out[pos++] = uBuf.get(row * u.rowStride + col * u.pixelStride)
            }
        }
        return out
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
        }

        override fun onError(camera: CameraDevice, error: Int) {
            Log.e(TAG, "相机错误: $error")
            camera.close()
            device = null
            runOnUiThread { finish() }
        }
    }

    private fun createSession(camera: CameraDevice) {
        val holder = previewView?.holder
        val previewSurface = holder?.surface
        if (previewSurface == null || !holder.surface.isValid) {
            Log.e(TAG, "预览 Surface 不可用")
            finish()
            return
        }

        val targets = mutableListOf(previewSurface)
        imageReader?.surface?.let { targets.add(it) }

        Log.i(TAG, "创建会话，目标数=${targets.size}")

        try {
            @Suppress("DEPRECATION")
            camera.createCaptureSession(
                targets,
                object : CameraCaptureSession.StateCallback() {
                    override fun onConfigured(s: CameraCaptureSession) {
                        session = s
                        try {
                            val req = camera.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW)
                            targets.forEach { req.addTarget(it) }
                            // ============================================================
                            // 曝光：完全交给系统自动
                            // ============================================================
                            //
                            // # 之前为什么忽暗忽亮
                            //
                            // 我写死了 `CONTROL_AE_EXPOSURE_COMPENSATION = +1EV`。
                            // 对着桌面拍时确实提亮了，但**对着发光的电脑屏幕**
                            // 就在自动曝光之上又加了一档，直接过曝成一片白。
                            //
                            // 补偿值应该是 0：让系统相机自己决定。
                            // 亮的地方它会压暗，暗的地方它会提亮 ——
                            // 这正是用户说的「系统相机那样自动调整」。
                            req.set(
                                CaptureRequest.CONTROL_AE_MODE,
                                CaptureRequest.CONTROL_AE_MODE_ON,
                            )
                            req.set(CaptureRequest.CONTROL_AE_EXPOSURE_COMPENSATION, 0)

                            // 对焦：连续自动对焦，保证二维码清晰
                            req.set(
                                CaptureRequest.CONTROL_AF_MODE,
                                CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE,
                            )
                            // 白平衡自动
                            req.set(
                                CaptureRequest.CONTROL_AWB_MODE,
                                CaptureRequest.CONTROL_AWB_MODE_AUTO,
                            )
                            s.setRepeatingRequest(req.build(), null, handler)
                            Log.i(TAG, "预览已启动")
                        } catch (e: Exception) {
                            Log.e(TAG, "启动预览失败: ${e.message}", e)
                        }
                    }

                    override fun onConfigureFailed(s: CameraCaptureSession) {
                        Log.e(TAG, "会话配置失败")
                        runOnUiThread { finish() }
                    }
                },
                handler,
            )
        } catch (e: Exception) {
            Log.e(TAG, "createCaptureSession 失败: ${e.message}", e)
            finish()
        }
    }

    private fun deliver(value: String) {
        runCatching { LinkCastNative.onScanResult(value) }
            .onFailure { Log.w(TAG, "JNI 回传失败: ${it.message}") }
        TakeResult.set(value)
        finish()
    }

    override fun onDestroy() {
        Log.i(TAG, "onDestroy")
        StreamController.setScanOpen(false)
        done = true
        runCatching { session?.close() }
        runCatching { device?.close() }
        runCatching { imageReader?.close() }
        thread?.quitSafely()
        super.onDestroy()
    }
}

/**
 * 取景框遮罩：中间挖空 + 四角标记 + 四周压暗。
 */
class ScanFrameOverlay(context: Context, private val ratio: Float) : android.view.View(context) {

    private val dimPaint = Paint().apply {
        color = 0x99000000.toInt()
        isAntiAlias = true
    }

    private val cornerPaint = Paint().apply {
        color = 0xFF4C8DFF.toInt()
        style = Paint.Style.STROKE
        strokeWidth = 6f
        isAntiAlias = true
        strokeCap = Paint.Cap.ROUND
    }

    private val holePaint = Paint().apply {
        xfermode = PorterDuffXfermode(PorterDuff.Mode.CLEAR)
        isAntiAlias = true
    }

    override fun onDraw(canvas: Canvas) {
        super.onDraw(canvas)

        val size = minOf(width, height) * ratio
        val left = (width - size) / 2f
        val top = (height - size) / 2f + (height * 0.02f)
        val rect = RectF(left, top, left + size, top + size)

        canvas.drawRect(0f, 0f, width.toFloat(), height.toFloat(), dimPaint)

        val save = canvas.saveLayer(0f, 0f, width.toFloat(), height.toFloat(), null)
        canvas.drawRect(rect, holePaint)
        canvas.restoreToCount(save)

        val len = size * 0.16f
        val r = 16f

        canvas.drawLine(rect.left, rect.top + len, rect.left, rect.top + r, cornerPaint)
        canvas.drawLine(rect.left + r, rect.top, rect.left + len, rect.top, cornerPaint)
        canvas.drawLine(rect.right - len, rect.top, rect.right - r, rect.top, cornerPaint)
        canvas.drawLine(rect.right, rect.top + r, rect.right, rect.top + len, cornerPaint)
        canvas.drawLine(rect.left, rect.bottom - len, rect.left, rect.bottom - r, cornerPaint)
        canvas.drawLine(rect.left + r, rect.bottom, rect.left + len, rect.bottom, cornerPaint)
        canvas.drawLine(rect.right - len, rect.bottom, rect.right - r, rect.bottom, cornerPaint)
        canvas.drawLine(rect.right, rect.bottom - r, rect.right, rect.bottom - len, cornerPaint)
    }
}

object TakeResult {
    @Volatile
    private var value: String? = null

    fun set(v: String) {
        value = v
    }

    fun take(): String? {
        val v = value
        value = null
        return v
    }

    fun clear() {
        value = null
    }
}
