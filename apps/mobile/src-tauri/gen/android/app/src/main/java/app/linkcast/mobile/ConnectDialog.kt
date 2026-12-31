package app.linkcast.mobile

import android.app.Activity
import android.app.Dialog
import android.graphics.Color
import android.graphics.drawable.ColorDrawable
import android.graphics.drawable.GradientDrawable
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.util.TypedValue
import android.view.Gravity
import android.view.ViewGroup
import android.view.WindowManager
import android.widget.Button
import android.widget.LinearLayout
import android.widget.TextView
import android.widget.Toast

/**
 * 「PC 请求连接」确认对话框。
 *
 * # 交互
 *
 * PC 在「附近设备」里点了这台手机后，手机弹出这个框：
 *
 * ```text
 * ┌──────────────────────────────┐
 * │  电脑请求连接                 │
 * │                              │
 * │  DESKTOP-ABC (192.168.1.105) │
 * │  想要使用本机的摄像头和麦克风  │
 * │                              │
 * │         [拒绝]   [允许]      │
 * └──────────────────────────────┘
 * ```
 *
 * # 为什么必须由用户确认
 *
 * 连上来就意味着对方能用你的摄像头和麦克风 ——
 * 这是隐私敏感操作，必须显式同意，不能自动接受。
 *
 * # 线程
 *
 * 由 Rust 的监听线程通过 JNI 调用，因此要切到主线程才能弹窗。
 */
object ConnectDialog {

    private const val TAG = "LinkCastDialog"

    /** 当前是否有对话框在显示（防止重复弹） */
    @Volatile
    private var showing = false

    /** 当前显示中的对话框引用（用于超时撤回） */
    @Volatile
    private var dialog: Dialog? = null

    private val mainHandler by lazy { Handler(Looper.getMainLooper()) }

    /**
     * 撤回正在显示的确认框（超时后由 Rust 调用）。
     *
     * # 为什么不能直接关掉就完
     *
     * 用户可能正在看这个框。直接消失会让人困惑，
     * 所以先改成一条说明性提示，再关 —— 让「为什么没连上」有答案。
     */
    @JvmStatic
    fun dismiss(reason: String) {
        mainHandler.post {
            clearNotification()
            val d = dialog
            dialog = null
            showing = false
            if (d == null) return@post

            runCatching { d.dismiss() }
            runCatching {
                val ctx = appCtx ?: return@runCatching
                Toast.makeText(
                    ctx,
                    "连接请求已超时：$reason\n如需连接，请在电脑上重新点击本机。",
                    Toast.LENGTH_LONG,
                ).show()
            }
        }
    }

    /**
     * 显示连接请求对话框。由 Rust 的 `notify_connect_request` 通过 JNI 调用。
     *
     * @param pcName 请求方设备名
     * @param ip     请求方 IP
     * @param code   本次连接的配对码（用户在电脑上能看到同一个码）
     */
    @JvmStatic
    fun show(pcName: String, ip: String, code: String) {
        if (showing) {
            Log.w(TAG, "已有对话框在显示，忽略重复请求")
            return
        }
        showing = true

        mainHandler.post {
            try {
                val activity = currentActivity()

                // ============================================================
                // 无论能否弹窗，都先发一条通知
                // ============================================================
                //
                // # 为什么
                //
                // 手机可能锁屏、App 可能被系统冻结、后台启动 Activity
                // 可能被 ROM 拦截 —— 这些情况下用户什么都看不到，
                // PC 端却只会得到一句「对方拒绝」，双方都觉得是 bug。
                //
                // 通知是这些场景里唯一可靠的通知通道：
                // 锁屏亮屏可见、下拉通知栏可见、点通知能拉起 App。
                postNotification(pcName, ip, code)

                // ============================================================
                // App 在后台：先把界面拉起来再弹
                // ============================================================
                //
                // # 为什么不能直接「自动拒绝」
                //
                // 初版的做法是「拿不到 Activity 就拒绝」。这会导致：
                // 用户把手机放在一边、屏幕亮着但 App 在后台，
                // PC 端点了连接 → 手机什么提示都没有 → PC 端报「对方拒绝」。
                // 用户完全不知道发生过这件事。
                //
                // 正确做法是把 App 带到前台，让用户看到并做选择。
                // 拉起失败（例如系统限制后台启动 Activity）才拒绝。
                if (activity == null) {
                    Log.i(TAG, "App 在后台，尝试拉到前台")
                    if (!bringToFront()) {
                        Log.e(TAG, "无法拉起 App，自动拒绝")
                        LinkCastNative.onConnectDecision(false)
                        showing = false
                        return@post
                    }
                    // 拉起后 Activity 还没 attach，等它回来再弹
                    pendingShow = Triple(pcName, ip, code)
                    retryCount = 0
                    scheduleRetry()
                    return@post
                }

                showDialog(activity, pcName, ip, code)
            } catch (e: Exception) {
                Log.e(TAG, "显示对话框失败: ${e.message}", e)
                LinkCastNative.onConnectDecision(false)
                showing = false
            }
        }
    }

    /** 已拉起 App、等 Activity attach 后再显示的请求。 */
    private var pendingShow: Triple<String, String, String>? = null
    private var retryCount = 0

    /// 等待 Activity 回到前台的最多轮次（每轮 100ms，共 5 秒）。
    private const val MAX_RETRY = 50

    private fun scheduleRetry() {
        mainHandler.postDelayed({
            val pending = pendingShow ?: return@postDelayed
            val activity = currentActivity()
            if (activity != null) {
                pendingShow = null
                showDialog(activity, pending.first, pending.second, pending.third)
                return@postDelayed
            }
            retryCount += 1
            if (retryCount >= MAX_RETRY) {
                Log.e(TAG, "等待 Activity 超时，自动拒绝")
                pendingShow = null
                showing = false
                LinkCastNative.onConnectDecision(false)
                return@postDelayed
            }
            scheduleRetry()
        }, 100)
    }

    private fun showDialog(activity: Activity, pcName: String, ip: String, code: String) {
        val density = activity.resources.displayMetrics.density
        fun dp(v: Int) = (v * density).toInt()
        val dlg = Dialog(activity, android.R.style.Theme_Translucent_NoTitleBar)

        val brand = Color.parseColor("#1A4DFF")
        val ink900 = Color.parseColor("#0F172A")
        val ink500 = Color.parseColor("#64748B")
        val ink300 = Color.parseColor("#94A3B8")
        val fieldBg = Color.parseColor("#F5F7FB")
        val border = Color.parseColor("#E2E8F0")

        val root = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(26), dp(26), dp(26), dp(24))
            background = GradientDrawable().apply {
                cornerRadius = dp(28).toFloat()
                setColor(Color.WHITE)
            }
            elevation = dp(12).toFloat()
        }

        // 标题：不再放左上角图标，直接用清晰的标题层级。
        root.addView(TextView(activity).apply {
            text = "电脑请求连接"
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 20f)
            setTypeface(typeface, android.graphics.Typeface.BOLD)
            setTextColor(ink900)
        })
        root.addView(TextView(activity).apply {
            text = "传声猫 · 设备配对确认"
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 11f)
            setTextColor(ink300)
            setPadding(0, dp(6), 0, 0)
        })

        // 电脑名称 + IP 信息卡
        root.addView(LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            background = GradientDrawable().apply {
                cornerRadius = dp(16).toFloat()
                setColor(fieldBg)
            }
            setPadding(dp(14), dp(12), dp(14), dp(12))
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { topMargin = dp(18) }

            addView(TextView(activity).apply {
                text = pcName
                setTextSize(TypedValue.COMPLEX_UNIT_SP, 15f)
                setTypeface(typeface, android.graphics.Typeface.BOLD)
                setTextColor(ink900)
            })
            addView(TextView(activity).apply {
                text = ip
                setTextSize(TypedValue.COMPLEX_UNIT_SP, 12f)
                setTextColor(ink500)
                setPadding(0, dp(3), 0, 0)
            })
        })

        // 配对码
        root.addView(TextView(activity).apply {
            text = "配对码"
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 11f)
            setTextColor(ink500)
            setPadding(0, dp(18), 0, 0)
        })
        root.addView(TextView(activity).apply {
            text = code.toCharArray().joinToString(" ")
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 28f)
            letterSpacing = 0.10f
            setTextColor(brand)
            typeface = android.graphics.Typeface.MONOSPACE
            gravity = Gravity.CENTER
            background = GradientDrawable().apply {
                cornerRadius = dp(16).toFloat()
                setColor(fieldBg)
                setStroke(dp(1), border)
            }
            setPadding(dp(12), dp(12), dp(12), dp(12))
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { topMargin = dp(8) }
        })

        root.addView(TextView(activity).apply {
            text = "请核对与电脑上显示的一致。\n允许后对方可使用本机的摄像头和麦克风，并把电脑的声音播放到本机。"
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 12f)
            setTextColor(ink500)
            setLineSpacing(dp(2).toFloat(), 1.4f)
            setPadding(0, dp(16), 0, 0)
        })

        val buttons = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(0, dp(22), 0, 0)
        }

        fun button(label: String, bg: Int, fg: Int, onClick: () -> Unit): Button =
            Button(activity).apply {
                text = label
                isAllCaps = false
                setTextSize(TypedValue.COMPLEX_UNIT_SP, 14.5f)
                setTypeface(typeface, android.graphics.Typeface.BOLD)
                setTextColor(fg)
                background = GradientDrawable().apply {
                    cornerRadius = dp(14).toFloat()
                    setColor(bg)
                }
                setPadding(0, dp(12), 0, dp(12))
                stateListAnimator = null
                layoutParams = LinearLayout.LayoutParams(
                    0,
                    ViewGroup.LayoutParams.WRAP_CONTENT,
                    1f,
                )
                setOnClickListener { onClick() }
            }

        val reject = button("拒绝", Color.parseColor("#F1F5F9"), Color.parseColor("#475569")) {
            Log.i(TAG, "用户拒绝连接")
            dlg.dismiss()
            dialog = null
            clearNotification()
            LinkCastNative.onConnectDecision(false)
            showing = false
        }
        val allow = button("允许", brand, Color.WHITE) {
            Log.i(TAG, "用户允许连接")
            dlg.dismiss()
            dialog = null
            clearNotification()
            LinkCastNative.onConnectDecision(true)
            showing = false
        }
        (reject.layoutParams as LinearLayout.LayoutParams).marginEnd = dp(10)
        buttons.addView(reject)
        buttons.addView(allow)
        root.addView(buttons)

        dlg.setContentView(root)
        dlg.setCancelable(false)
        dlg.setCanceledOnTouchOutside(false)
        dlg.window?.apply {
            setBackgroundDrawable(ColorDrawable(Color.TRANSPARENT))
            addFlags(WindowManager.LayoutParams.FLAG_DIM_BEHIND)
            setDimAmount(0.5f)
        }
        dialog = dlg
        dlg.show()
        dlg.window?.setLayout(
            (activity.resources.displayMetrics.widthPixels * 0.88).toInt(),
            ViewGroup.LayoutParams.WRAP_CONTENT,
        )
    }

    /**
     * 把 App 拉到前台。
     *
     * # 实现
     *
     * 用 `packageManager.getLaunchIntentForPackage` 取启动 Intent，
     * 加上 `NEW_TASK` + `REORDER_TO_FRONT`：
     * - `NEW_TASK`：从非 Activity 上下文启动必需
     * - `REORDER_TO_FRONT`：如果已经有一个实例，把它提到最前而不是新建
     *
     * 需要 `SYSTEM_ALERT_WINDOW` 或后台启动 Activity 的豁免；
     * 拿不到就返回 false，由调用方退化为拒绝。
     */
    private fun bringToFront(): Boolean {
        val ctx = appCtx ?: return false
        return runCatching {
            val intent = ctx.packageManager
                .getLaunchIntentForPackage(ctx.packageName)
                ?: return false
            intent.addFlags(
                android.content.Intent.FLAG_ACTIVITY_NEW_TASK or
                    android.content.Intent.FLAG_ACTIVITY_REORDER_TO_FRONT
            )
            ctx.startActivity(intent)
            Log.i(TAG, "已请求把 App 拉到前台")
            true
        }.getOrElse {
            Log.w(TAG, "拉起 App 失败: ${it.message}")
            false
        }
    }

    /** 当前前台的 Activity（由 MainActivity 维护）。 */
    @Volatile
    private var current: java.lang.ref.WeakReference<Activity>? = null

    /** 应用 Context（拉起 App 用），在 attach 时一并保存。 */
    @Volatile
    private var appCtx: android.content.Context? = null

    fun attach(activity: Activity) {
        current = java.lang.ref.WeakReference(activity)
        appCtx = activity.applicationContext
    }

    fun detach() {
        current = null
    }

    private fun currentActivity(): Activity? = current?.get()

    /// 通知渠道 ID（与推流状态通知分开，避免被静音）。
    private const val CHANNEL_CONNECT = "linkcast_connect_request"

    /// 通知 ID。
    private const val NOTIFY_CONNECT = 0x4C43

    /**
     * 发一条「电脑请求连接」通知。
     *
     * # 为什么不能只靠弹窗
     *
     * 锁屏 / App 被冻结 / ROM 拦截后台启动 Activity 时，
     * 弹窗根本不会出现。通知在这些场景下仍然可用，
     * 并且点击能直接拉起 App —— 用户最终一定能看到。
     */
    private fun postNotification(pcName: String, ip: String, code: String) {
        val ctx = appCtx ?: return
        runCatching {
            val nm = ctx.getSystemService(android.content.Context.NOTIFICATION_SERVICE)
                as android.app.NotificationManager

            if (android.os.Build.VERSION.SDK_INT >= android.os.Build.VERSION_CODES.O) {
                if (nm.getNotificationChannel(CHANNEL_CONNECT) == null) {
                    nm.createNotificationChannel(
                        android.app.NotificationChannel(
                            CHANNEL_CONNECT,
                            "连接请求",
                            android.app.NotificationManager.IMPORTANCE_HIGH,
                        ).apply {
                            description = "电脑请求连接本机时提醒"
                        }
                    )
                }
            }

            // 点通知 → 打开 App
            val launch = ctx.packageManager.getLaunchIntentForPackage(ctx.packageName)
                ?.apply { addFlags(android.content.Intent.FLAG_ACTIVITY_NEW_TASK) }
            val pi = launch?.let {
                android.app.PendingIntent.getActivity(
                    ctx,
                    0,
                    it,
                    android.app.PendingIntent.FLAG_UPDATE_CURRENT or
                        android.app.PendingIntent.FLAG_IMMUTABLE,
                )
            }

            val n = android.app.Notification.Builder(ctx, CHANNEL_CONNECT)
                .setSmallIcon(android.R.drawable.stat_sys_data_bluetooth)
                .setContentTitle("电脑请求连接")
                .setContentText("$pcName · 配对码 $code")
                .setStyle(
                    android.app.Notification.BigTextStyle().bigText(
                        "$pcName ($ip)\n配对码 $code\n\n点击打开 App 确认是否允许连接。"
                    )
                )
                .setPriority(android.app.Notification.PRIORITY_HIGH)
                .setAutoCancel(true)
                .apply { pi?.let { setContentIntent(it) } }
                .build()

            nm.notify(NOTIFY_CONNECT, n)
        }
    }

    /// 撤掉连接请求通知（用户已作出选择或已超时）。
    private fun clearNotification() {
        val ctx = appCtx ?: return
        runCatching {
            val nm = ctx.getSystemService(android.content.Context.NOTIFICATION_SERVICE)
                as android.app.NotificationManager
            nm.cancel(NOTIFY_CONNECT)
        }
    }
}
