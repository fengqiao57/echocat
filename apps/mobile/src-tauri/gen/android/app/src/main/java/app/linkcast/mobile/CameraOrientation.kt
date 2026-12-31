package app.linkcast.mobile

import android.content.Context
import android.content.pm.PackageManager
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraManager
import android.hardware.display.DisplayManager
import android.util.Log
import android.view.Display
import android.view.Surface

/**
 * 摄像头方向计算。
 *
 * CameraX 通过 SurfaceRequest.TransformationInfo 直接给出权威结果；
 * Camera2 回退路径没有这层信息，需要自己按
 * 传感器方向 + 当前显示方向 + 前/后摄计算同一套结果。
 *
 * 约定（与 CameraX TransformationInfo 一致）：
 *   - rotation：对传感器原始缓冲区顺时针旋转的角度（0/90/180/270）
 *   - mirror：旋转之后是否沿竖直轴水平镜像（前置摄像头为 true）
 */
object CameraOrientation {
    private const val TAG = "LinkCast"

    /** 当前默认显示屏的 Surface 旋转常量（ROTATION_0/90/180/270）。 */
    fun displayRotation(context: Context): Int {
        return runCatching {
            val dm = context.getSystemService(Context.DISPLAY_SERVICE) as DisplayManager
            dm.getDisplay(Display.DEFAULT_DISPLAY)?.rotation ?: Surface.ROTATION_0
        }.getOrDefault(Surface.ROTATION_0)
    }

    /** Surface 旋转常量 → 角度（0/90/180/270）。 */
    fun displayDegrees(rotation: Int): Int = when (rotation) {
        Surface.ROTATION_90 -> 90
        Surface.ROTATION_180 -> 180
        Surface.ROTATION_270 -> 270
        else -> 0
    }

    /**
     * 传感器缓冲区 → 当前显示方向的顺时针旋转角度。
     *
     * 与 CameraX CameraOrientationUtil.getRelativeImageRotation 一致：
     *   - 后摄（背向屏幕）：(sensor - display + 360) % 360
     *   - 前摄（朝向屏幕）：(sensor + display) % 360，并在旋转后水平镜像
     */
    fun relativeRotationDegrees(
        displayDegrees: Int,
        sensorOrientation: Int,
        frontFacing: Boolean,
    ): Int {
        val r = if (frontFacing) {
            sensorOrientation + displayDegrees
        } else {
            sensorOrientation - displayDegrees
        }
        return ((r % 360) + 360) % 360
    }

    /** 返回 (顺时针旋转角度, 是否水平镜像)。 */
    fun compute(
        displayDegrees: Int,
        sensorOrientation: Int,
        frontFacing: Boolean,
    ): Pair<Int, Boolean> =
        relativeRotationDegrees(displayDegrees, sensorOrientation, frontFacing) to frontFacing
}

/** 查询本机是否有前置 / 后置摄像头（结果由调用方缓存，避免频繁查询 CameraManager）。 */
object CameraAvailability {
    private const val TAG = "LinkCast"

    fun probe(context: Context): Pair<Boolean, Boolean> {
        var hasFront = false
        var hasBack = false
        val mgr = context.getSystemService(Context.CAMERA_SERVICE) as? CameraManager
        if (mgr != null) {
            runCatching {
                for (id in mgr.cameraIdList) {
                    val facing = mgr.getCameraCharacteristics(id)
                        .get(CameraCharacteristics.LENS_FACING)
                    if (facing == CameraCharacteristics.LENS_FACING_FRONT) hasFront = true
                    if (facing == CameraCharacteristics.LENS_FACING_BACK) hasBack = true
                }
            }.onFailure { Log.w(TAG, "枚举摄像头失败: ${it.message}") }
        }
        if (!hasFront && !hasBack) {
            val pm = context.packageManager
            hasFront = pm.hasSystemFeature(PackageManager.FEATURE_CAMERA_FRONT)
            hasBack = pm.hasSystemFeature(PackageManager.FEATURE_CAMERA) ||
                pm.hasSystemFeature(PackageManager.FEATURE_CAMERA_ANY)
        }
        // 两者都探测不到时仍假定有前置，交给实际绑定时再回退
        if (!hasFront && !hasBack) hasFront = true
        return hasFront to hasBack
    }
}
