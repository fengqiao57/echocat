package app.linkcast.mobile

import android.os.Handler
import android.os.Looper
import android.util.Log
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.LifecycleRegistry

/**
 * 进程级 LifecycleOwner。
 *
 * # 为什么不能直接用 Activity
 *
 * CameraX 的 `ProcessCameraProvider.bindToLifecycle()` 会在
 * 传入的 Lifecycle 进入 `ON_STOP` 时**自动解绑相机**。
 * Activity 一息屏就 `onStop()`，于是相机被关掉 ——
 * 表现为「亮屏有画面，息屏后电脑端卡住」。
 *
 * 用一个进程级、只受我们自己控制的 LifecycleOwner 就没这个问题：
 * 它一创建就是 `RESUMED`，只在用户主动断开时才 `DESTROYED`。
 *
 * # 代价
 *
 * 系统不会帮我们在切后台时释放相机，所以必须自己可靠地释放
 * （`StreamController.stop()` 里会调 `videoEncoder.stop()`）。
 * 如果进程被杀，Android 会回收相机的文件句柄，不会永久占用。
 *
 * # 线程约束（踩过的坑）
 *
 * `LifecycleRegistry.setCurrentState` 内部会
 * `enforceMainThreadIfNeeded()`，**只允许在主线程调用**。
 * 而 `VideoEncoder.start()` 是从 JNI 回调线程（不是主线程）发起的，
 * 在这里 `object` 的静态初始化块中直接设状态会抛
 * `IllegalStateException: Method setCurrentState must be called on the main thread`，
 * 而且 ExceptionInInitializerError 会连带让整个类永远不可用。
 *
 * 因此：**惰性初始化 + 投递到主线程**。
 */
object StreamingLifecycle : LifecycleOwner {

    private const val TAG = "LinkCastLifecycle"

    private val mainHandler by lazy { Handler(Looper.getMainLooper()) }

    private val registry: LifecycleRegistry by lazy {
        LifecycleRegistry(this).also { reg ->
            // 构造完成后立刻置为 RESUMED，CameraX 才会绑定相机。
            // 必须保证这段在主线程：要么本就在主线程，要么投递过去。
            if (Looper.myLooper() == Looper.getMainLooper()) {
                reg.currentState = Lifecycle.State.RESUMED
            } else {
                mainHandler.post { reg.currentState = Lifecycle.State.RESUMED }
            }
        }
    }

    override val lifecycle: Lifecycle
        get() = registry

    /** 确保处于 RESUMED（重新开始采集时调用）。 */
    fun resume() {
        val reg = registry
        if (Looper.myLooper() == Looper.getMainLooper()) {
            if (reg.currentState != Lifecycle.State.RESUMED) {
                reg.currentState = Lifecycle.State.RESUMED
            }
        } else {
            mainHandler.post {
                if (reg.currentState != Lifecycle.State.RESUMED) {
                    reg.currentState = Lifecycle.State.RESUMED
                }
            }
        }
    }

    /**
     * 标记为销毁，让 CameraX 解绑相机。
     *
     * **只在真正停止推流时调用。** 之后如需再次推流，
     * LifecycleRegistry 不能从 DESTROYED 恢复，需要新建进程。
     * 因此我们的实际策略是：**停止推流时不销毁**，
     * 只停止采集（VideoEncoder.stop 会自己 unbindAll），
     * 让 Lifecycle 一直停在 RESUMED。
     *
     * 保留此方法只为「确实需要彻底释放相机」的场景（如退出 App）。
     */
    fun destroy() {
        val reg = registry
        val run = { reg.currentState = Lifecycle.State.DESTROYED }
        if (Looper.myLooper() == Looper.getMainLooper()) run() else mainHandler.post(run)
    }

    /** 把一段代码甩到主线程执行（供 CameraX 绑定等操作使用）。 */
    fun runOnMain(block: () -> Unit) {
        if (Looper.myLooper() == Looper.getMainLooper()) block() else mainHandler.post(block)
    }

    val isDestroyed: Boolean
        get() = registry.currentState == Lifecycle.State.DESTROYED
}

/**
 * Activity 生命周期持有者。
 *
 * 保留给「确实需要 Activity 生命周期」的组件，
 * CameraX 应改用 [StreamingLifecycle]。
 */
object LifecycleHolder {
    @Volatile
    var owner: LifecycleOwner? = null
        private set

    fun attach(owner: LifecycleOwner) {
        this.owner = owner
    }

    fun detach() {
        this.owner = null
    }

    /** 取 owner；未注册时返回 null（调用方需处理）。 */
    fun get(): LifecycleOwner? = owner
}
