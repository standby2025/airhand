package app.airhand.android.host

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.content.res.Configuration
import android.content.res.Resources
import android.media.projection.MediaProjection
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.LocaleList
import android.os.Looper
import android.os.PowerManager
import android.util.Log
import app.airhand.android.AirhandApp
import app.airhand.android.BuildConfig
import app.airhand.android.R
import app.airhand.android.controller.ControllerClient
import app.airhand.android.core.ClipFiles
import app.airhand.android.core.Native
import app.airhand.android.core.ServerState
import app.airhand.android.data.HostCode
import app.airhand.android.data.Pairing
import app.airhand.android.data.Settings
import app.airhand.android.data.updateHost
import app.airhand.android.data.withHostIdentity
import app.airhand.android.ui.MainActivity
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import org.json.JSONArray
import org.json.JSONObject
import java.util.UUID
import kotlin.concurrent.thread

/**
 * 每次共享只用一份 MediaProjection、采集和编码器。一个 Rust 句柄管理所有启用的注册，
 * 各自有独立的凭证、控制码和会话。有人连上来时才采集屏幕和声音。
 *
 * 屏幕录制授权只能由用户在界面上同意（[MainActivity] 里点"开始共享"），所以服务被系统杀掉后不自动重启。
 */
class HostService : Service() {
    private val app get() = application as AirhandApp
    private val main = Handler(Looper.getMainLooper())
    private var scope: CoroutineScope? = null

    private var projection: MediaProjection? = null
    private var capture: ScreenCapture? = null
    private var audio: AudioCapture? = null
    private var wakeLock: PowerManager.WakeLock? = null

    @Volatile
    private var handle = 0L

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_START -> start(intent)
            ACTION_STOP -> stopSharing(null)
            // 旧通知不能断开后来开始的共享。
            ACTION_KICK_ALL -> if (projection == null) stopSelf() else {
                val token = intent.getStringExtra(EXTRA_TOKEN)
                if (HostState.value.relays.values.any { it.token == token }) kickAll()
            }
            else -> if (projection == null) stopSelf()
        }
        return START_NOT_STICKY
    }

    private fun start(intent: Intent) {
        if (projection != null) return
        startForegroundCompat(notification(HostStatus()))
        val approved = intent.getStringArrayListExtra(EXTRA_TARGETS)
        if (approved.isNullOrEmpty() || approved != captureTargets(app.settings.value)) {
            stopSharing(getString(R.string.share_cancelled))
            return
        }
        val resultCode = intent.getIntExtra(EXTRA_RESULT_CODE, 0)
        @Suppress("DEPRECATION")
        val data: Intent? = intent.getParcelableExtra(EXTRA_DATA)
        val mpm = getSystemService(Context.MEDIA_PROJECTION_SERVICE) as MediaProjectionManager
        val p = runCatching { data?.let { mpm.getMediaProjection(resultCode, it) } }.getOrNull()
        if (p == null) {
            Log.w(TAG, "no media projection")
            stopSharing(getString(R.string.share_stopped_no_permission))
            return
        }
        projection = p
        // Android 14 起必须先登记回调再建虚拟显示器；用户在系统里停止录屏时这里收到通知
        p.registerCallback(object : MediaProjection.Callback() {
            override fun onStop() {
                main.post { if (projection === p) stopSharing(getString(R.string.share_stopped_by_system)) }
            }
        }, main)
        val settings = app.settings.hostSettings()
        val relays = HostRelays(settings)
        val h = try {
            Native.hostStart(config(settings, relays).toString())
        } catch (_: IllegalArgumentException) {
            Log.w(TAG, "can't start the host")
            stopSharing(getString(R.string.problem_not_connected))
            return
        }
        handle = h
        instance = this
        capture = ScreenCapture(this, p) { if (handle == h) h else 0L }
        HostState.update { HostStatus(running = true, relays = relays.statuses) }
        thread(name = "airhand-host-events", isDaemon = true) { pump(h) }
        // 无障碍服务开关变化：告诉控制端能不能操作
        scope = CoroutineScope(SupervisorJob() + Dispatchers.Main)
        scope?.launch {
            InputService.connected.collect { on ->
                if (handle == h) Native.hostCall(h, JSONObject().put("op", "permissions").put("input", on).toString())
            }
        }
        Log.i(TAG, "screen sharing started")
    }

    private fun config(s: Settings, relays: HostRelays) = JSONObject()
        .put("relays", relays.configs)
        .put("name", app.settings.deviceName())
        .put("os", ControllerClient.osName())
        .put("version", BuildConfig.VERSION_NAME)
        .put("platform", "android")
        .put("displays", JSONArray().put(ScreenCapture.displayInfo(ScreenCapture.screen(this)).toJson()))
        .put("codecs", JSONArray(ScreenCapture.encodable.map { it.wire }))
        .put("input", InputService.isEnabled(this))
        .put("viewOnly", s.hostViewOnly)
        .put("touch", Injector.touchSupported)
        .put("actions", JSONArray(Injector.supportedActions()))

    /** 在主线程一次性替换注册集合，不重启事件线程、录屏或未改变的注册。 */
    private fun updateRelays(previous: Settings, reverify: String? = null) {
        val h = handle
        if (h == 0L) return
        val settings = app.settings.hostSettings()
        val active = HostState.value.relays
        val relays = HostRelays(settings, previous, if (reverify == null) active else active - reverify)
        if (relays.statuses.isEmpty()) {
            stopSharing(null)
            return
        }
        val renamed = settings.deviceName != previous.deviceName
        if (!renamed && relays.statuses == active) return
        val command = JSONObject().put("op", "setRelays").put("relays", relays.configs)
        if (renamed) command.put("name", app.settings.deviceName())
        try {
            Native.hostCall(h, command.toString())
        } catch (_: IllegalArgumentException) {
            // 不能让用户已经关闭的服务器继续收到画面。
            Log.w(TAG, "can't apply host relay settings")
            stopSharing(getString(R.string.problem_not_connected))
            return
        }
        HostState.update { it.copy(relays = relays.statuses) }
        viewersChanged()
    }

    private fun stopNative() {
        val h = handle
        handle = 0L
        if (h != 0L) Native.hostStop(h)
        audio?.release()
        audio = null
        releaseWakeLock()
    }

    private fun pump(h: Long) {
        while (handle == h) {
            val text = Native.hostPollEvent(h, 500) ?: continue
            val e = runCatching { JSONObject(text) }.getOrNull() ?: continue
            // 到实际处理时再检查句柄和 token。排队期间可能已停止、重启，或只更改了其中一项。
            main.post { if (handle == h) onEvent(e) }
        }
    }

    private fun onEvent(e: JSONObject) {
        when (e.optString("type")) {
            "video" -> {
                val active = e.optBoolean("active")
                capture?.setActive(active)
                HostState.update { it.copy(streaming = active) }
            }
            "audio" -> setAudioActive(e.optBoolean("active"))
            else -> onRelayEvent(e)
        }
    }

    private fun setAudioActive(active: Boolean) {
        val p = projection ?: return
        val h = handle
        if (active && audio == null) {
            lateinit var source: AudioCapture
            source = AudioCapture(this, p, { if (handle == h) h else 0L }) { failure ->
                main.post {
                    if (handle != h || audio !== source) return@post
                    Native.hostCall(h, JSONObject().put("op", "audio").put("failure", failure ?: JSONObject.NULL).toString())
                    HostState.update { it.copy(audioProblem = failure) }
                }
            }
            audio = source
        } else if (!active) {
            audio?.release()
            audio = null
        }
    }

    private fun onRelayEvent(e: JSONObject) {
        val current = HostState.value
        val server = current.eventServer(e) ?: return
        val relay = current.relays.getValue(server)
        fun publish(next: RelayStatus) {
            HostState.update { it.copy(relays = it.relays + (server to next)) }
        }
        when (e.optString("type")) {
            "server" -> {
                val state = ServerState.parse(e.optJSONObject("state") ?: return)
                publish(relay.copy(server = state, lanAddresses = if (state == ServerState.Connected) relay.lanAddresses else emptyList()))
                updateNotification()
            }
            "lanAddresses" -> {
                publish(relay.withLanAddresses(e.optJSONArray("addresses") ?: return, app.settings.value.lanPort))
                updateNotification()
            }
            "registered" -> {
                if (relay.resettingCode) return
                val code = HostCode.parse(e) ?: return
                app.settings.update { it.updateHost(server) { host -> host.copy(reclaim = code) } }
                publish(relay.copy(code = code.code.toString()))
                updateNotification()
            }
            "released" -> {
                // Rust 在 released 之前重置配对；中途停止则下次自动生成全新配对码。
                app.settings.update { it.updateHost(server) { host ->
                    host.copy(reclaim = null, pairing = if (relay.resettingCode) relay.pairing else host.pairing)
                } }
                publish(relay.copy(code = null, resettingCode = false))
                updateNotification()
            }
            "controllers" -> {
                val next = relay.withViewers(e.optJSONArray("list") ?: return)
                val before = relay.viewers.associate { it.id to it.viewOnly }
                publish(next)
                viewersChanged()
                for (v in next.viewers) if (before[v.id] != v.viewOnly) notifyConnected(relay.token, v)
            }
            "pairing" -> {
                val pairing = Pairing.parse(e.optJSONObject("state") ?: return)
                val next = relay.withPairing(pairing) ?: return
                if (!relay.resettingCode) app.settings.update { it.updateHost(server) { host -> host.copy(pairing = pairing) } }
                publish(next)
            }
            "identity" -> app.settings.update { it.withHostIdentity(server, e.optString("key")) }
            "serverTrust" -> if (!app.settings.learnTrust(server, e.optString("fp"))) {
                updateRelays(app.settings.value, reverify = server)
            }
            "input" -> if (!app.settings.value.hostViewOnly) {
                val session = e.opt("session") as? String ?: return
                e.optJSONArray("events")?.let { InputService.inject(server, relay.token, session, it) }
            }
            "clipboard" -> if (!app.settings.value.hostViewOnly) app.clipboard.write(e.optString("text"))
            // 控制端复制了文件：放进手机的剪贴板（别的应用读的时候才取），通知里可以保存到下载
            "clipboardFiles" -> if (!app.settings.value.hostViewOnly) {
                e.optJSONArray("items")?.let { ClipFiles.apply(this, e.optLong("key"), it) }
            }
        }
    }

    private fun viewersChanged() {
        InputService.releaseInactive()
        if (HostState.value.viewers.isEmpty()) releaseWakeLock() else acquireWakeLock()
        updateNotification()
    }

    /** 同一注册下同一台设备重连只更新通知。地址和各类码只在应用里显示。 */
    private fun notifyConnected(token: String, v: Viewer) {
        val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O && nm.getNotificationChannel(CONNECTION_CHANNEL) == null) {
            nm.createNotificationChannel(
                NotificationChannel(CONNECTION_CHANNEL, getString(R.string.connections_channel), NotificationManager.IMPORTANCE_HIGH),
            )
        }
        val open = PendingIntent.getActivity(
            this, 2,
            Intent(this, MainActivity::class.java).putExtra(MainActivity.EXTRA_TAB, MainActivity.TAB_SHARE)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val kick = PendingIntent.getService(
            this, token.hashCode(), Intent(this, HostService::class.java).setAction(ACTION_KICK_ALL).putExtra(EXTRA_TOKEN, token),
            PendingIntent.FLAG_IMMUTABLE,
        )
        val name = v.name.ifBlank { getString(R.string.unknown_device) }
        val control = !app.settings.value.hostViewOnly && !v.viewOnly && InputService.isEnabled(this)
        val text = getString(if (control) R.string.connected_can_control else R.string.connected_can_view)
        val b = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            Notification.Builder(this, CONNECTION_CHANNEL)
        } else {
            @Suppress("DEPRECATION")
            Notification.Builder(this).setPriority(Notification.PRIORITY_HIGH).setDefaults(Notification.DEFAULT_ALL)
        }
        val n = b.setSmallIcon(R.drawable.ic_stat_airhand)
            .setContentTitle(getString(if (v.justPaired) R.string.connected_paired_title else R.string.connected_title, name))
            .setContentText(text)
            .setStyle(Notification.BigTextStyle().bigText(text))
            .setContentIntent(open)
            .setCategory(Notification.CATEGORY_STATUS)
            .setShowWhen(true)
            .setAutoCancel(true)
            .setOnlyAlertOnce(true)
            .addAction(Notification.Action.Builder(null, getString(R.string.share_kick_all), kick).build())
            .build()
        val tag = UUID.nameUUIDFromBytes("$token:${v.key}".toByteArray()).toString()
        nm.notify(tag, CONNECTION_NOTIFICATION, n)
    }

    /** 有人在看时保持屏幕亮着（息屏后录不到画面） */
    @Suppress("DEPRECATION")
    private fun acquireWakeLock() {
        if (wakeLock?.isHeld == true) return
        val pm = getSystemService(Context.POWER_SERVICE) as PowerManager
        wakeLock = pm.newWakeLock(
            PowerManager.SCREEN_DIM_WAKE_LOCK or PowerManager.ACQUIRE_CAUSES_WAKEUP,
            "airhand:viewers",
        ).apply { acquire(4 * 60 * 60 * 1000L) }
    }

    private fun releaseWakeLock() {
        wakeLock?.takeIf { it.isHeld }?.release()
        wakeLock = null
    }

    private fun stopSharing(reason: String?) {
        if (instance === this) instance = null
        scope?.cancel()
        scope = null
        stopNative()
        capture?.release()
        capture = null
        projection?.stop()
        projection = null
        HostState.update { HostStatus(running = false, stoppedReason = reason) }
        InputService.releaseInactive()
        @Suppress("DEPRECATION")
        stopForeground(true)
        stopSelf()
        Log.i(TAG, "screen sharing stopped${reason?.let { ": $it" } ?: ""}")
    }

    override fun onDestroy() {
        if (projection != null) stopSharing(null)
        super.onDestroy()
    }

    // ───────────────────────────── 通知 ─────────────────────────────

    // 旧版 Android 上语言由 AirhandApp 覆盖。共享过程中切换语言只重发通知，不重启录屏。
    override fun getResources(): Resources = application?.resources ?: super.getResources()

    private var notificationLocales: LocaleList? = null

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        if (notificationLocales != resources.configuration.locales) updateNotification()
    }

    private fun startForegroundCompat(n: Notification) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            startForeground(NOTIFICATION_ID, n, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION)
        } else {
            startForeground(NOTIFICATION_ID, n)
        }
    }

    private fun updateNotification() {
        val st = HostState.value
        if (!st.running) return
        val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        nm.notify(NOTIFICATION_ID, notification(st))
    }

    private fun notification(status: HostStatus): Notification {
        notificationLocales = resources.configuration.locales
        val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O && nm.getNotificationChannel(CHANNEL) == null) {
            nm.createNotificationChannel(
                NotificationChannel(CHANNEL, getString(R.string.notification_channel), NotificationManager.IMPORTANCE_LOW).apply {
                    setShowBadge(false)
                },
            )
        }
        val open = PendingIntent.getActivity(
            this, 0,
            Intent(this, MainActivity::class.java).putExtra(MainActivity.EXTRA_TAB, MainActivity.TAB_SHARE)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val stop = PendingIntent.getService(
            this, 1, Intent(this, HostService::class.java).setAction(ACTION_STOP),
            PendingIntent.FLAG_IMMUTABLE,
        )
        val viewers = status.viewers.size
        val title = when {
            viewers > 0 -> resources.getQuantityString(R.plurals.notification_viewers, viewers, viewers)
            else -> getString(R.string.notification_sharing)
        }
        val text = when {
            viewers > 0 -> getString(R.string.notification_sharing)
            status.relays.values.any { it.server == ServerState.Connected && (it.code != null || it.lanAddresses.isNotEmpty()) } -> getString(R.string.share_ready)
            else -> getString(R.string.notification_connecting)
        }
        val b = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) Notification.Builder(this, CHANNEL) else
            @Suppress("DEPRECATION") Notification.Builder(this)
        return b.setSmallIcon(R.drawable.ic_stat_airhand)
            .setContentTitle(title)
            .setContentText(text)
            .setContentIntent(open)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .addAction(Notification.Action.Builder(null, getString(R.string.share_stop), stop).build())
            .build()
    }

    companion object {
        private const val TAG = "airhand"
        private const val ACTION_START = "app.airhand.android.START"
        private const val ACTION_STOP = "app.airhand.android.STOP"
        private const val ACTION_KICK_ALL = "app.airhand.android.KICK_ALL"
        private const val CONNECTION_CHANNEL = "connections"
        private const val CONNECTION_NOTIFICATION = 1000
        private const val EXTRA_TOKEN = "token"
        private const val EXTRA_RESULT_CODE = "resultCode"
        private const val EXTRA_TARGETS = "targets"
        private const val EXTRA_DATA = "data"
        private const val CHANNEL = "sharing"
        private const val NOTIFICATION_ID = 1

        @Volatile
        private var instance: HostService? = null

        /** 用户同意了屏幕录制：开始共享 */
        fun start(context: Context, resultCode: Int, data: Intent, approved: ArrayList<String>) {
            val i = Intent(context, HostService::class.java)
                .setAction(ACTION_START)
                .putStringArrayListExtra(EXTRA_TARGETS, approved)
                .putExtra(EXTRA_RESULT_CODE, resultCode)
                .putExtra(EXTRA_DATA, data)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) context.startForegroundService(i) else context.startService(i)
        }

        fun stop(context: Context) {
            instance?.stopSharing(null) ?: context.stopService(Intent(context, HostService::class.java))
        }

        private fun send(op: String, server: String?) {
            val service = instance ?: return
            val h = service.handle
            if (h == 0L) return
            val status = HostState.value
            val cmd = status.command(op, server) ?: return
            Native.hostCall(h, cmd.toString())
            if (server == null) return
            val current = status.relays.getValue(server)
            val next = current.afterCommand(op)
            if (next != current) {
                HostState.update { it.copy(relays = it.relays + (server to next)) }
                service.updateNotification()
            }
        }

        fun kickAll(server: String? = null) = send("kickAll", server)
        fun newPairingCode(server: String) = send("newPairingCode", server)
        internal fun newCode(server: String) = send("newCode", server)
        internal fun forgetPaired(server: String) = send("forgetPaired", server)

        fun setViewOnly(on: Boolean) {
            val h = instance?.handle ?: return
            if (h != 0L) Native.hostCall(h, JSONObject().put("op", "viewOnly").put("on", on).toString())
            if (on) InputService.releaseInactive()
        }

        internal fun reconcile(previous: Settings) {
            instance?.updateRelays(previous)
        }

        fun refreshNotification() {
            instance?.updateNotification()
        }

        /** 打开文件前固定接收方。即使文件提供者很慢，也不能改发给后来连接的服务器。 */
        fun fileRecipient(): ((JSONArray) -> Boolean)? {
            val service = instance ?: return null
            val h = service.handle
            if (h == 0L || service.app.settings.value.hostViewOnly) return null
            val status = HostState.value
            val server = status.clipboardTarget ?: return null
            val cmd = status.command("offerFiles", server) ?: return null
            return { files ->
                val current = HostState.value
                if (service.handle != h || service.app.settings.value.hostViewOnly ||
                    current.clipboardTarget != server || current.eventServer(cmd) != server) {
                    ClipFiles.closeFds(files)
                    false
                } else {
                    // Rust 接管文件描述符后再次核对注册，接收方已离线时也由它关闭。
                    try {
                        Native.hostCall(h, cmd.put("files", files).toString())
                        true
                    } catch (_: IllegalArgumentException) {
                        false
                    }
                }
            }
        }
    }
}
