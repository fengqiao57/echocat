package app.linkcast.mobile

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import android.util.Log

/**
 * 推流前台服务。
 *
 * # 为什么必须有它
 *
 * Android 在以下情况会**杀掉后台进程**：
 * - 息屏之后（Doze 模式，约 1 分钟后限制 CPU 与网络）
 * - 切到其他 App 之后（进程优先级降为 background）
 *
 * 前台服务是唯一能合法长期运行的方式：它有常驻通知，
 * 系统把它视为「用户知情且同意」的进程，不会回收。
 *
 * # 三个关键点
 *
 * 1. `FOREGROUND_SERVICE_CAMERA` + `FOREGROUND_SERVICE_MICROPHONE`（Android 14+ 强制分类）
 * 2. `PARTIAL_WAKE_LOCK`：息屏后保持 CPU 唤醒，否则编码线程会被挂起
 * 3. `WifiLock`：息屏后 Wi-Fi 会进入省电模式，导致延迟剧增甚至断流
 */
class StreamService : Service() {

    companion object {
        private const val TAG = "LinkCastService"
        private const val CHANNEL_ID = "linkcast_streaming"
        private const val NOTIFICATION_ID = 4711

        const val ACTION_START = "app.linkcast.mobile.START_STREAM"
        const val ACTION_STOP = "app.linkcast.mobile.STOP_STREAM"

        /** 由 StreamController 在连接成功时调用。 */
        fun start(context: Context, target: String) {
            val intent = Intent(context, StreamService::class.java).apply {
                action = ACTION_START
                putExtra("target", target)
            }
            try {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                    context.startForegroundService(intent)
                } else {
                    context.startService(intent)
                }
            } catch (t: Throwable) {
                // Android 12+ 在后台启动前台服务会抛 ForegroundServiceStartNotAllowedException。
                // 此时 App 通常在前台（用户刚点了连接），所以很少触发。
                Log.e(TAG, "启动前台服务失败: ${t.javaClass.name}: ${t.message}", t)
            }
        }

        fun stop(context: Context) {
            try {
                context.stopService(Intent(context, StreamService::class.java))
            } catch (t: Throwable) {
                Log.w(TAG, "停止前台服务失败: ${t.javaClass.name}: ${t.message}", t)
            }
        }
    }

    private var wakeLock: PowerManager.WakeLock? = null
    private var wifiLock: android.net.wifi.WifiManager.WifiLock? = null

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        createChannel()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_STOP -> {
                stopForegroundCompat()
                stopSelf()
                return START_NOT_STICKY
            }
        }

        val target = intent?.getStringExtra("target") ?: "电脑"

        // Android 14+ 要求在 startForeground 时声明服务类型。
        // 个别 ROM 在后台拉起时可能拒绝带类型的前台服务，失败则降级再试一次。
        try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                val type = ServiceInfo.FOREGROUND_SERVICE_TYPE_CAMERA or
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
                startForeground(NOTIFICATION_ID, buildNotification(target), type)
            } else {
                startForeground(NOTIFICATION_ID, buildNotification(target))
            }
        } catch (t: Throwable) {
            Log.e(TAG, "startForeground(带类型) 失败: ${t.javaClass.name}: ${t.message}", t)
            try {
                startForeground(NOTIFICATION_ID, buildNotification(target))
            } catch (t2: Throwable) {
                Log.e(TAG, "startForeground(降级) 也失败: ${t2.javaClass.name}: ${t2.message}", t2)
            }
        }

        acquireLocks()
        Log.i(TAG, "前台服务已启动，目标: $target")

        // 被系统杀掉后自动重建（不接收 null intent 重启）
        return START_NOT_STICKY
    }

    private fun acquireLocks() {
        // 锁只影响息屏保活，获取失败不能让前台服务（乃至整个进程）崩溃：
        // onStartCommand 抛异常会直接杀掉 App，表现为用户点「允许」后立刻闪退。
        runCatching {
            val pm = getSystemService(Context.POWER_SERVICE) as? PowerManager
            if (pm == null) {
                Log.w(TAG, "获取 PowerManager 失败，跳过 WakeLock")
            } else if (wakeLock == null) {
                wakeLock = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "LinkCast::stream").apply {
                    setReferenceCounted(false)
                    acquire()
                }
            }
        }.onFailure { Log.w(TAG, "获取 WakeLock 失败: ${it.javaClass.name}: ${it.message}", it) }

        // 息屏后 Wi-Fi 默认会降频（省电），必须锁住
        runCatching {
            if (wifiLock == null) {
                val wm = applicationContext.getSystemService(Context.WIFI_SERVICE) as? android.net.wifi.WifiManager
                val lockMode = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                    // API 29+ 低延迟 Wi-Fi 锁：息屏/省电模式下也保持 Wi-Fi 活跃且不引入省电延迟
                    android.net.wifi.WifiManager.WIFI_MODE_FULL_LOW_LATENCY
                } else {
                    android.net.wifi.WifiManager.WIFI_MODE_FULL_HIGH_PERF
                }
                wifiLock = wm?.createWifiLock(lockMode, "LinkCast::wifi")?.apply {
                    setReferenceCounted(false)
                    acquire()
                }
            }
        }.onFailure { Log.w(TAG, "获取 WifiLock 失败: ${it.javaClass.name}: ${it.message}", it) }
    }

    private fun releaseLocks() {
        runCatching {
            wakeLock?.takeIf { it.isHeld }?.release()
        }
        wakeLock = null
        runCatching {
            wifiLock?.takeIf { it.isHeld }?.release()
        }
        wifiLock = null
    }

    private fun createChannel() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return
        val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        if (nm.getNotificationChannel(CHANNEL_ID) != null) return

        val channel = NotificationChannel(
            CHANNEL_ID,
            "推流状态",
            NotificationManager.IMPORTANCE_LOW // LOW：不响铃不弹窗，但有常驻图标
        ).apply {
            description = "手机作为摄像头/麦克风工作时显示"
            setShowBadge(false)
        }
        nm.createNotificationChannel(channel)
    }

    private fun buildNotification(target: String): Notification {
        val openApp = PendingIntent.getActivity(
            this,
            0,
            Intent(this, MainActivity::class.java).apply {
                flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
            },
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        )

        val stopIntent = PendingIntent.getService(
            this,
            1,
            Intent(this, StreamService::class.java).apply { action = ACTION_STOP },
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        )

        val builder = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            Notification.Builder(this, CHANNEL_ID)
        } else {
            @Suppress("DEPRECATION")
            Notification.Builder(this)
        }

        return builder
            .setContentTitle("传声猫正在推流")
            .setContentText("已连接到 $target，息屏后继续工作")
            .setSmallIcon(android.R.drawable.presence_video_online)
            .setContentIntent(openApp)
            .addAction(
                Notification.Action.Builder(
                    null,
                    "断开",
                    stopIntent
                ).build()
            )
            .setOngoing(true)
            .build()
    }

    private fun stopForegroundCompat() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
            stopForeground(STOP_FOREGROUND_REMOVE)
        } else {
            @Suppress("DEPRECATION")
            stopForeground(true)
        }
    }

    override fun onDestroy() {
        releaseLocks()
        Log.i(TAG, "前台服务已停止")
        super.onDestroy()
    }
}
