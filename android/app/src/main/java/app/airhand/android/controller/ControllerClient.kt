package app.airhand.android.controller

import android.os.Build
import android.os.Handler
import android.os.Looper
import android.util.Log
import app.airhand.android.core.Native
import app.airhand.android.core.Problem
import app.airhand.android.core.RoutePolicy
import app.airhand.android.core.ServerState
import app.airhand.android.data.DeviceStore
import app.airhand.android.data.Lan
import app.airhand.android.data.SavedDevice
import app.airhand.android.data.SettingsStore
import app.airhand.android.data.relay
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import org.json.JSONObject
import kotlin.concurrent.thread

/** 没有中转也能启动局域网控制端；绝不借用上次中转的证书或指纹。 */
internal fun SettingsStore.controllerConfig(address: String, os: String): JSONObject? {
    val relay = if (address == Lan.SERVER) null else value.relay(address) ?: return null
    return JSONObject()
        .put("server", address)
        .put("fingerprint", relay?.fingerprint.orEmpty())
        .put("trust", relay?.trustJson() ?: JSONObject.NULL)
        .put("name", deviceName())
        .put("os", os)
        .put("identity", controllerIdentity())
}

/**
 * 控制端与中转服务器的连接（Rust 的 `ControllerService`）：应用在前台、或者有会话时保持连接，
 * 掉线后 Rust 那边自动重连。应用退到后台、也没有会话一段时间后断开，省电。
 */
class ControllerClient(private val settings: SettingsStore, val address: String, private val devices: DeviceStore) {
    private val lock = Any()
    private val lan get() = address == Lan.SERVER
    internal val route get() = if (lan) RoutePolicy.AUTO else settings.value.route

    @Volatile
    private var handle = 0L
    private var foreground = false
    private var disposed = false
    private var users = 0
    private val main = Handler(Looper.getMainLooper())
    private val stopLater = Runnable {
        synchronized(lock) {
            if (!foreground && users == 0) stopLocked()
        }
    }

    private val _server = MutableStateFlow<ServerState>(ServerState.Connecting)
    val server: StateFlow<ServerState> = _server.asStateFlow()

    private val presence = DevicePresence(address)
    val devicePresence = presence.online
    private var presenceJob: Job? = null

    /** watchDevices 只更新 Rust 本地订阅，不等待网络。在锁内提交，避免新旧列表乱序。 */
    private fun refreshPresenceLocked() {
        val active = handle != 0L && foreground && _server.value == ServerState.Connected
        val command = presence.replace(if (active) devices.flow.value else emptyList()) ?: return
        if (handle != 0L) Native.ctlCall(handle, command.toString())
    }

    // 会话线程直接收到通知，不经过可能合并状态或丢掉上线通知的 UI 队列。
    private val sessions = mutableSetOf<SessionConnection>()

    private fun setServerLocked(state: ServerState) {
        _server.value = state
        sessions.forEach { it.relay(handle, state) }
    }

    private val _pendingActions = MutableStateFlow<Set<String>>(emptySet())
    val pendingActions = _pendingActions.asStateFlow()

    /** 与桌面和终端会话互不影响。即使页面重建，同一设备也只能有一个操作在途。 */
    suspend fun deviceAction(device: SavedDevice, action: DeviceAction): Problem? {
        if (!device.server.equals(address, ignoreCase = true)) return Problem("notConnected")
        if (device.hostKey.isNullOrBlank()) return Problem("pairingRequired")
        val h = synchronized(lock) {
            if (handle == 0L || server.value != ServerState.Connected) return Problem("notConnected")
            if (device.code in _pendingActions.value) return Problem("hostBusy")
            _pendingActions.value += device.code
            acquire()
            handle
        }
        return try {
            withContext(Dispatchers.IO) {
                val cmd = Commands.deviceAction(device, action)
                val reply = runCatching { JSONObject(Native.ctlCall(h, cmd.toString())) }.getOrNull()
                DeviceAction.problem(reply)
            }
        } finally {
            synchronized(lock) {
                _pendingActions.value -= device.code
                release()
            }
        }
    }

    /** 应用进入 / 离开前台 */
    fun setForeground(fg: Boolean, stopIdle: Boolean = false) = synchronized(lock) {
        if (disposed) return@synchronized
        foreground = fg
        if (fg) {
            main.removeCallbacks(stopLater)
            startLocked()
        } else if (users == 0) {
            main.removeCallbacks(stopLater)
            if (stopIdle) stopLocked() else main.postDelayed(stopLater, IDLE_STOP_MS)
        }
        refreshPresenceLocked()
    }

    /** 会话开始用这条连接（会话结束时 [release]） */
    internal fun acquire(session: SessionConnection? = null) = synchronized(lock) {
        users++
        main.removeCallbacks(stopLater)
        startLocked()
        if (session != null) {
            sessions += session
            session.relay(handle, _server.value)
        }
    }

    internal fun release(session: SessionConnection? = null) = synchronized(lock) {
        if (session != null) sessions -= session
        users = (users - 1).coerceAtLeast(0)
        if (users == 0 && !foreground) {
            main.removeCallbacks(stopLater)
            main.postDelayed(stopLater, IDLE_STOP_MS)
        }
    }

    /** 地址被删除或信任设置改变。旧会话即使稍后才 acquire，也不能用新设置重启。 */
    fun dispose() = synchronized(lock) {
        disposed = true
        main.removeCallbacks(stopLater)
        stopLocked()
    }

    private fun startLocked() {
        if (disposed || address.isEmpty() || handle != 0L) return
        val cfg = settings.controllerConfig(address, osName()) ?: return
        val h = try {
            Native.ctlStart(cfg.toString())
        } catch (e: IllegalArgumentException) {
            Log.w(TAG, "can't start the controller: ${e.message}")
            setServerLocked(ServerState.Disconnected(Problem("failed", e.message)))
            return
        }
        handle = h
        setServerLocked(ServerState.Connecting)
        if (!lan) presenceJob = CoroutineScope(Dispatchers.Default).launch {
            devices.flow.collect {
                synchronized(lock) { if (handle == h) refreshPresenceLocked() }
            }
        }
        thread(name = "airhand-ctl-events", isDaemon = true) { pump(h) }
    }

    private fun stopLocked() {
        val h = handle
        if (h == 0L) return
        handle = 0L
        presenceJob?.cancel()
        presenceJob = null
        refreshPresenceLocked()
        Native.ctlStop(h)
        setServerLocked(ServerState.Connecting)
    }

    private fun pump(h: Long) {
        while (handle == h) {
            val text = Native.ctlPollEvent(h, 500) ?: continue
            val e = runCatching { JSONObject(text) }.getOrNull() ?: continue
            when (e.optString("type")) {
                "server" -> synchronized(lock) {
                    if (handle == h) {
                        setServerLocked(ServerState.parse(e.getJSONObject("state")))
                        refreshPresenceLocked()
                    }
                }
                "devicePresence" -> synchronized(lock) {
                    if (handle == h) presence.snapshot(e)
                }
                "hostOnline" -> synchronized(lock) {
                    if (handle == h) {
                        val code = e.optInt("code").toString()
                        sessions.forEach { it.hostOnline(code) }
                    }
                }
                // 仅阻塞这个地址的后台事件线程。先与主线程上的设置编辑、共享端首次信任串行，
                // 再处理 connected，避免信任冲突的连接唤醒等待中的会话。
                "serverTrust" -> if (!lan && e.optString("server") == address) runBlocking(Dispatchers.Main.immediate) {
                    synchronized(lock) {
                        if (handle == h && !disposed && !settings.learnTrust(address, e.optString("fp"))) {
                            // 若被控端先记住了另一张证书，必须按已保存的指纹重新验证。
                            stopLocked()
                            if (foreground || users > 0) startLocked()
                        }
                    }
                }
            }
        }
    }

    /** 当前的句柄，没有连接（例如设置不对）时为 0。会话的命令见 [Commands] */
    fun handle(): Long = handle

    companion object {
        private const val TAG = "airhand"
        private const val IDLE_STOP_MS = 60_000L

        fun osName(): String = "Android ${Build.VERSION.RELEASE}"
    }
}
