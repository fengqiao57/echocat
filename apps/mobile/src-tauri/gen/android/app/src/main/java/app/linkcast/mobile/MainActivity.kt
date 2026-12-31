package app.linkcast.mobile

import android.Manifest
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.util.Log
import android.widget.Toast
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.content.ContextCompat

/**
 * LinkCast 主 Activity（Tauri 外壳）。
 *
 * 职责：
 * 1. 启动时申请相机、麦克风、通知权限（Android 6.0+ 必须运行时申请）
 * 2. 把 Activity 的 Lifecycle 交给 CameraX 使用
 *
 * 为什么权限在 Activity 里申请：
 * 权限对话框是系统 UI，只能由 Activity 通过 ActivityResultLauncher 触发，
 * Rust 侧无法代劳。
 */
class MainActivity : TauriActivity() {

    companion object {
        private const val TAG = "LinkCastMain"

        /** 基础权限：相机 + 麦克风 */
        private val BASE_PERMISSIONS = arrayOf(
            Manifest.permission.CAMERA,
            Manifest.permission.RECORD_AUDIO,
        )
    }

    /**
     * 权限申请回调。
     *
     * 无论用户是否全部允许都继续启动：部分功能（如只用麦克风）
     * 不需要相机权限，具体可用性由运行时判断。
     */
    private val permissionLauncher =
        registerForActivityResult(ActivityResultContracts.RequestMultiplePermissions()) { results ->
            val granted = results.filterValues { it }.keys
            val denied = results.filterValues { !it }.keys
            Log.i(TAG, "权限结果 — 已授予: $granted, 拒绝: $denied")

            if (denied.isNotEmpty()) {
                val names = denied.joinToString("、") { perm ->
                    when (perm) {
                        Manifest.permission.CAMERA -> "相机"
                        Manifest.permission.RECORD_AUDIO -> "麦克风"
                        Manifest.permission.POST_NOTIFICATIONS -> "通知"
                        else -> perm.substringAfterLast('.')
                    }
                }
                Toast.makeText(
                    this,
                    "未授予：$names。相关功能将不可用",
                    Toast.LENGTH_LONG,
                ).show()
            }
        }

    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)

        // 把 Lifecycle 交给 CameraX（MediaCapture.kt 通过 LifecycleHolder 取）
        LifecycleHolder.attach(this)
        // 让「PC 请求连接」对话框能拿到 Activity
        ConnectDialog.attach(this)

        // 把 Context 交给 StreamController（JNI 回调需要它启动采集）
        StreamController.attachContext(this)

        // 注册 JNI 回调所需的 JavaVM 与类引用（Rust ← Kotlin 反向调用）
        runCatching { LinkCastNative.registerController() }
            .onFailure { Log.w(TAG, "注册 JNI 回调失败: ${it.message}") }

        requestMissingPermissions()
    }

    override fun onResume() {
        super.onResume()
        // 从扫码界面返回时，恢复被暂停的视频采集
        StreamController.resumeAfterScan()
    }

    override fun onDestroy() {
        // 注意：这里**不**停止推流。
        //
        // 之前在这里调 StreamController.stop()，导致：
        //   - 息屏后 Activity 被系统回收 → 推流中断
        //   - 从最近任务划掉 App → 推流中断
        //
        // 真正需要停止的时机只有：
        //   1. 用户在界面点「断开」
        //   2. 前台服务通知上的「断开」按钮
        // 两者都会走到 StreamController.stop()。
        ConnectDialog.detach()
        LifecycleHolder.detach()
        super.onDestroy()
    }

    /**
     * 申请尚未授予的权限。
     *
     * Android 6.0（API 23）之后，危险权限必须在运行时申请，
     * 只声明 manifest 不会真正授予。
     */
    private fun requestMissingPermissions() {
        val missing = mutableListOf<String>()

        for (perm in BASE_PERMISSIONS) {
            if (ContextCompat.checkSelfPermission(this, perm) != PackageManager.PERMISSION_GRANTED) {
                missing.add(perm)
            }
        }

        // Android 13+ 需单独申请通知权限，否则前台服务通知不显示
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            if (ContextCompat.checkSelfPermission(this, Manifest.permission.POST_NOTIFICATIONS)
                != PackageManager.PERMISSION_GRANTED
            ) {
                missing.add(Manifest.permission.POST_NOTIFICATIONS)
            }
        }

        if (missing.isEmpty()) {
            Log.i(TAG, "所有权限已就绪")
            return
        }

        Log.i(TAG, "申请权限: $missing")
        permissionLauncher.launch(missing.toTypedArray())
    }
}
