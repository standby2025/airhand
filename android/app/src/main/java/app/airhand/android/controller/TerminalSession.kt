package app.airhand.android.controller

import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.util.Log
import android.widget.Toast
import app.airhand.android.AirhandApp
import app.airhand.android.R
import app.airhand.android.core.Codec
import app.airhand.android.core.Native
import app.airhand.android.core.OsKind
import app.airhand.android.core.Problem
import app.airhand.android.core.Quality
import app.airhand.android.core.optStringOrNull
import app.airhand.android.data.Settings
import app.airhand.android.data.deviceKey
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import org.json.JSONObject
import kotlin.concurrent.thread

/**
 * 一台电脑一条连接。每个 Tab 有自己的伪终端、Rust 终端屏幕、输入状态和重连位置。
 * pump 在线程里驱动原生解析器；主线程只收到处理后的字节数、响铃和应答，不搬运输出文本。
 */
class TerminalSession(
    private val app: AirhandApp,
    val code: String,
    /** 配对码（对方要求配对、或者对方的身份变了要重新配对时用户输入的），只用于这一次连接 */
    pairing: String? = null,
) {
    /** 终端现在怎么样（会话连着的时候）：正在开 / 接回、开着、里面的程序退出了、开不了 */
    enum class TermState { OPENING, OPEN, EXITED, FAILED }

    /** 开不了的原因（Rust 的 `TermError` 或本地超时）和技术信息 */
    data class TermError(val error: String, val detail: String?)

    internal class TabTitle(private val id: Int) {
        var number: Long? = null
        var custom: String? = null
        val text get() = custom ?: "#${number ?: id}"
    }

    /** 首次列表只处理一次。只有明确的空列表才需要新建终端（一个 null 凭证）。 */
    internal class InitialTerminals {
        private enum class State { WAITING, ACCEPTED, TIMED_OUT }
        private var state = State.WAITING
        val waiting get() = state == State.WAITING

        // 收到列表后可能还没分配第一个 termId 就断线。超时后则只接回用户手动开的标签。
        fun shouldReopen(nextTerm: Int) = state == State.ACCEPTED || nextTerm > 0

        // An unacknowledged Open may already have spawned a shell. Never
        // substitute another tab's token or silently issue a second creation.
        fun recover(event: JSONObject, known: Set<String>, pending: Int): String? {
            if (pending != 1) return null
            return InitialTerminals().accept(event)?.filterNotNull()?.filterNot { it in known }?.singleOrNull()
        }

        fun accept(event: JSONObject): List<String?>? {
            if (!waiting) return null
            val list = event.optJSONArray("terminals") ?: return null
            val tokens = (0 until minOf(list.length(), MAX_TABS)).map { i ->
                val token = list.optJSONObject(i)?.opt("token") as? String ?: return null
                token.takeIf { it.isNotBlank() } ?: return null
            }
            state = State.ACCEPTED
            return if (tokens.isEmpty()) listOf(null) else tokens
        }

        fun timeout(): TermError? {
            if (!waiting) return null
            state = State.TIMED_OUT
            return TermError("listTimeout", null)
        }
    }

    /** 终端上的手势，界面来处理 */
    enum class Gesture { TAP, LONG_PRESS, BELL }

    private val client = app.controller
    val server = client.address
    val deviceId = deviceKey(server, code)
    private val main = Handler(Looper.getMainLooper())
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main)

    private val _phase = MutableStateFlow<RemoteSession.Phase>(RemoteSession.Phase.Connecting)
    val phase = _phase.asStateFlow()

    private val saved = app.devices.get(deviceId)
    val hostName = MutableStateFlow(saved?.title() ?: "")
    val hostOs = MutableStateFlow(saved?.hostOs ?: "")

    /** 对方报告的平台（Hello 之后才有） */
    val platform = MutableStateFlow(OsKind.UNKNOWN)

    /** 往返时延（输入、输出都走控制通道） */
    val rttMs = MutableStateFlow<Float?>(null)

    /** 安全码（连上之后才有）：对方屏幕上显示的是同一个 */
    val safety = MutableStateFlow<String?>(null)
    val fontSize = MutableStateFlow(app.settings.value.terminalFont)
    var presented = false

    @Volatile
    private var resume: String? = saved?.resume

    @Volatile
    private var hostKey: String? = saved?.hostKey

    @Volatile
    private var pairing: String? = pairing

    @Volatile
    private var handle = 0L

    @Volatile
    private var sid = -1

    private val connection = SessionConnection(code)
    private val closed get() = connection.closed

    // ── 终端的状态（主线程）──

    private val initialTerminals = InitialTerminals()
    private var nextTerm = 0
    private val _listReady = MutableStateFlow(false)
    val listReady = _listReady.asStateFlow()
    private var nextNumber = 1
    private val _active = MutableStateFlow(Tab(nextNumber, initialSize()))
    val active = _active.asStateFlow()
    private val _tabs = MutableStateFlow(listOf(active.value))
    val tabs = _tabs.asStateFlow()

    fun select(tab: Tab) {
        if (closed || tab !in tabs.value) return
        tab.unread.value = false
        _active.value = tab
    }

    fun addTab() {
        if (closed || !listReady.value || phase.value != RemoteSession.Phase.Live || tabs.value.size >= MAX_TABS) return
        val tab = Tab(++nextNumber, active.value.size)
        _tabs.value += tab
        select(tab)
        tab.open()
    }

    fun closeTab(tab: Tab) {
        val index = tabs.value.indexOf(tab)
        if (index < 0 || closed) return
        if (tab.termState.value == TermState.OPEN) command { Commands.terminalClose(it, tab.termId) }
        if (tabs.value.size == 1) return app.endTerminal(this)
        val remaining = tabs.value - tab
        if (active.value === tab) select(remaining[minOf(index, remaining.lastIndex)])
        _tabs.value = remaining
        tab.dispose()
    }

    fun start() {
        thread(name = "airhand-terminal") { run() }
    }

    // ───────────────────────────── 连接 ─────────────────────────────

    private fun ui(f: () -> Unit) {
        main.post { if (!closed) f() }
    }

    private fun run() {
        client.acquire(connection)
        try {
            connection.run(
                pairing = pairing.also { pairing = null },
                phase = { _phase.value = it },
                command = { pin, failures, automatic ->
                    Commands.connect(code, resume, SETTINGS, SessionMode.Terminal, hostKey, pin,
                        route = client.route, automatic = automatic, failures = failures)
                },
            ) { h, ok ->
                onConnected(h, ok)
                val end = pump(h, ok.getInt("sid"))
                sid = -1
                rttMs.value = null
                end
            }
        } catch (e: Exception) {
            Log.e(TAG, "terminal thread failed", e)
            _phase.value = RemoteSession.Phase.Failed(Problem("failed", e.toString()))
        } finally {
            client.release(connection)
            if (closed) _phase.value = RemoteSession.Phase.Closed
        }
    }

    /** 连上了（第一次和每次重连）：记进"我的设备"，开终端（断线前开着的就接回来） */
    private fun onConnected(h: Long, ok: JSONObject) {
        handle = h
        val connectedSid = ok.getInt("sid")
        sid = connectedSid
        resume = Resume.fromJson(ok.optJSONArray("resume")) ?: resume
        ok.optString("hostKey").takeIf { it.isNotBlank() }?.let { hostKey = it }
        safety.value = ok.optString("safety").takeIf { it.isNotBlank() }
        pairing = null
        val name = ok.optString("hostName")
        val os = ok.optString("hostOs")
        if (name.isNotBlank() && saved?.alias.isNullOrBlank()) hostName.value = name
        if (os.isNotBlank()) hostOs.value = os
        // 和桌面一样：画质这些远程画面的偏好不动，只记下这台电脑和重连凭证
        app.devices.connected(server, code, name, os, resume, hostKey) { !closed }
        ui {
            if (handle != h || sid != connectedSid) return@ui
            if (initialTerminals.waiting) {
                active.value.waitForOpen()
            } else if (initialTerminals.shouldReopen(nextTerm)) {
                tabs.value.forEach { it.reconnect() }
            }
            _phase.value = RemoteSession.Phase.Live
        }
        Log.i(TAG, "terminal session connected to $code ($name, $os)")
    }

    /** 读到 Rust 的 closed 事件；用户关闭时返回 null。 */
    private fun pump(h: Long, sid: Int): SessionFailure? {
        var quickNulls = 0
        while (!closed) {
            if (client.handle() != h) return SessionFailure.bridgeLost(Problem("serverLost", "connection restarted"))
            val t0 = SystemClock.elapsedRealtime()
            val b = Native.ctlPollSession(h, sid, 250)
            if (b == null) {
                if (SystemClock.elapsedRealtime() - t0 < 50 && ++quickNulls > 20) return SessionFailure.bridgeLost(Problem("sessionEnded"))
                continue
            }
            quickNulls = 0
            // 终端会话只有事件（JSON），没有画面、声音
            if (b.isEmpty() || b[0] != '{'.code.toByte()) continue
            val e = runCatching { JSONObject(String(b, Charsets.UTF_8)) }.getOrNull() ?: continue
            if (e.optString("type") == "closed") return SessionFailure.closed(e)
            handleEvent(e)
        }
        return null
    }

    private fun handleEvent(e: JSONObject) {
        when (e.optString("type")) {
            "hello" -> {
                val p = OsKind.fromWire(e.optString("platform"))
                val name = e.optString("hostname")
                ui {
                    platform.value = p
                    if (name.isNotBlank() && saved?.alias.isNullOrBlank()) hostName.value = name
                }
            }
            "stats" -> rttMs.value = if (e.isNull("rttMs")) null else e.optDouble("rttMs").toFloat()
            "terminalAvailable" -> {
                val h = handle
                val connectedSid = sid
                ui { if (handle == h && sid == connectedSid) restore(e) }
            }
            "terminalOpened", "terminalUpdate", "terminalExited", "terminalFailed" -> {
                val term = e.optInt("term").takeIf { it > 0 } ?: return
                ui { tabs.value.firstOrNull { it.termId == term }?.event(e) }
            }
        }
    }

    // ───────────────────────────── 终端（主线程）─────────────────────────────

    /** 仅在没有本地屏幕的首次连接恢复全部标签；网络重连按每个标签自己的位置补发。 */
    private fun restore(event: JSONObject) {
        if (sid < 0) return
        val pending = tabs.value.filter { it.recovering }
        if (pending.isNotEmpty()) {
            val known = tabs.value.mapNotNull { it.token }.toSet()
            val token = initialTerminals.recover(event, known, pending.size)
            pending.forEach { it.recover(token) }
            return
        }
        val tokens = initialTerminals.accept(event) ?: return
        val first = active.value
        val restored = listOf(first) + tokens.drop(1).map { Tab(++nextNumber, first.size) }
        // 开任意一个标签之前就记下所有凭证；中途掉线也不能把剩下的标签当成新终端。
        restored.forEachIndexed { index, tab -> tab.restoreToken(tokens[index]) }
        _tabs.value = restored
        restored.forEach { it.open() }
    }

    private fun initialSize(): Pair<Int, Int> {
        val dm = app.resources.displayMetrics
        val w = dm.widthPixels / dm.density
        val h = dm.heightPixels / dm.density
        val font = fontSize.value.toFloat()
        // 等宽字大约 0.6 个字号宽，一行大约 1.3 个字号高；上下还有状态栏、标题栏、快捷键栏
        return ((w - 8) / (font * 0.6f)).toInt().coerceIn(20, 500) to ((h - 220) / (font * 1.3f)).toInt().coerceIn(5, 300)
    }

    fun setFont(size: Int) {
        val s = size.coerceIn(Settings.TERMINAL_FONT_MIN, Settings.TERMINAL_FONT_MAX)
        fontSize.value = s
        if (app.settings.value.terminalFont != s) app.updateSettings { it.copy(terminalFont = s) }
    }

    /** number 是界面中稳定的编号，termId 每次打开（包括接回）都不同。 */
    inner class Tab(val number: Int, initial: Pair<Int, Int>) {
        val session get() = this@TerminalSession
        val termState = MutableStateFlow(TermState.OPENING)
        val exitCode = MutableStateFlow<Int?>(null)
        val termError = MutableStateFlow<TermError?>(null)
        val scrolledBack = MutableStateFlow(false)
        val unread = MutableStateFlow(false)
        private val title = TabTitle(number)
        val label = MutableStateFlow(title.text)
        fun rename(name: String) {
            title.custom = name.takeIf { it.isNotBlank() }
            label.value = title.text
        }
        val gestures = MutableSharedFlow<Gesture>(extraBufferCapacity = 8)
        internal val commands = TerminalCommands()
        var editing = false
        var size = initial
            private set
        var screen = Native.screenCreate(size.first, size.second)
            private set
        var refresh: (() -> Unit)? = null
        var termId = 0
            private set
        internal var token: String? = null
            private set
        internal var recovering = false
            private set
        private var received = 0L
        private var replay = 0L
        private var acked = 0L
        private var ackPending = false
        private var timeout: Runnable? = null
        private val ack = Runnable {
            ackPending = false
            if (termState.value == TermState.OPEN && received > acked) {
                acked = received
                command { Commands.terminalAck(it, termId, received) }
            }
        }

        internal fun restoreToken(savedToken: String?) {
            token = savedToken
        }

        internal fun reconnect() {
            if (termState.value == TermState.OPENING && token == null && (termId != 0 || recovering)) {
                recovering = true
                termId = 0
                termError.value = null
                waitForOpen()
            } else open()
        }

        internal fun recover(savedToken: String?) {
            recovering = false
            cancelTimers()
            if (savedToken != null) {
                token = savedToken
                open()
            } else {
                termError.value = TermError("openInterrupted", null)
                termState.value = TermState.FAILED
            }
        }

        internal fun open() {
            if (sid < 0 || screen == 0L || termState.value in listOf(TermState.EXITED, TermState.FAILED)) return
            cancelTimers()
            termId = ++nextTerm
            _listReady.value = true
            termState.value = TermState.OPENING
            termError.value = null
            command { Commands.terminalOpen(it, termId, size.first, size.second, token?.let { t -> t to received }, screen) }
            waitForOpen()
        }

        internal fun waitForOpen() {
            timeout?.let(main::removeCallbacks)
            val h = handle
            val s = sid
            val id = termId
            val timer = Runnable {
                if (closed || s < 0 || handle != h || sid != s || termId != id || termState.value != TermState.OPENING) return@Runnable
                if (recovering) {
                    recover(null)
                } else if (id == 0) {
                    termError.value = initialTerminals.timeout() ?: return@Runnable
                    termState.value = TermState.FAILED
                } else {
                    // Keep accepting the one outstanding Opened.
                    termError.value = TermError("openTimeout", null)
                }
            }
            timeout = timer
            main.postDelayed(timer, OPEN_TIMEOUT_MS)
        }

        internal fun event(e: JSONObject) {
            when (e.optString("type")) {
                "terminalOpened" -> {
                    if (termState.value != TermState.OPENING) return
                    cancelTimers()
                    val offset = e.optLong("offset")
                    if (offset > received) notice(R.string.terminal_gap)
                    token = e.optString("token")
                    title.number = e.getLong("number")
                    label.value = title.text
                    termError.value = null
                    replay = e.getLong("replay")
                    received = offset
                    acked = offset
                    termState.value = TermState.OPEN
                    sendResize()
                }
                "terminalUpdate" -> {
                    if (termState.value != TermState.OPEN) return
                    received += e.optLong("bytes")
                    // 解析完才确认。小包合并，不能等到画面可见才确认后台终端。
                    if (received - acked >= 32 * 1024) {
                        main.removeCallbacks(ack)
                        ack.run()
                    } else if (!ackPending) {
                        ackPending = true
                        main.postDelayed(ack, 30)
                    }
                    if (received > replay) send(e.optString("reply"))
                    if (active.value !== this) unread.value = true
                    else {
                        refresh?.invoke()
                        if (e.optBoolean("bell")) gestures.tryEmit(Gesture.BELL)
                    }
                }
                "terminalExited" -> {
                    if (termState.value != TermState.OPEN) return
                    cancelTimers()
                    token = null
                    exitCode.value = if (e.isNull("code")) null else e.optInt("code")
                    termState.value = TermState.EXITED
                }
                "terminalFailed" -> {
                    if (termState.value != TermState.OPENING) return
                    cancelTimers()
                    val error = e.optString("error").ifBlank { "unavailable" }
                    if (error == "expired") token = null
                    termError.value = TermError(error, e.optStringOrNull("detail"))
                    termState.value = TermState.FAILED
                }
            }
        }

        private fun notice(res: Int) = Toast.makeText(app, "${label.value} · ${app.getString(res)}", Toast.LENGTH_LONG).show()

        fun restart() {
            if (closed || sid < 0 || screen == 0L || termState.value !in listOf(TermState.EXITED, TermState.FAILED)) return
            cancelTimers()
            Native.screenRelease(screen)
            screen = Native.screenCreate(size.first, size.second)
            token = null
            title.number = null
            label.value = title.text
            received = 0
            replay = 0
            acked = 0
            exitCode.value = null
            termError.value = null
            termState.value = TermState.OPENING
            refresh?.invoke()
            open()
        }

        private fun cancelTimers() {
            timeout?.let(main::removeCallbacks)
            timeout = null
            main.removeCallbacks(ack)
            ackPending = false
        }

        internal fun dispose() {
            cancelTimers()
            refresh = null
            Native.screenRelease(screen)
            screen = 0
            commands.clearHistory()
            commands.draft = ""
        }

        private fun action(op: String, args: JSONObject = JSONObject()): String {
            val result = Native.screenAction(screen, args.put("op", op).toString()) ?: return ""
            return JSONObject(result).optString("data")
        }

        private fun sendResize() {
            if (termState.value == TermState.OPEN) command { Commands.terminalResize(it, termId, size.first, size.second) }
        }

        fun resize(cols: Int, rows: Int) {
            if (screen == 0L || size.first == cols && size.second == rows) return
            size = cols to rows
            action("resize", JSONObject().put("cols", cols).put("rows", rows))
            sendResize()
            refresh?.invoke()
        }

        val acceptsInput: Boolean
            get() = !closed && sid >= 0 && active.value === this && phase.value == RemoteSession.Phase.Live &&
                screen != 0L && termState.value == TermState.OPEN

        private fun send(data: String) {
            if (data.isEmpty()) return
            for (part in chunks(data, INPUT_CHUNK)) command { Commands.terminalInput(it, termId, part) }
        }

        private fun input(op: String, args: JSONObject): Boolean {
            if (!acceptsInput) return false
            val data = action(op, args)
            if (data.isEmpty()) return false
            send(data)
            if (scrolledBack.value || op == "scroll") refresh?.invoke()
            return true
        }

        private fun mods(ctrl: Boolean, alt: Boolean, shift: Boolean = false) =
            (if (ctrl) 4 else 0) + (if (alt) 2 else 0) + (if (shift) 1 else 0)

        fun key(name: String, ctrl: Boolean = false, alt: Boolean = false, shift: Boolean = false) {
            input("key", JSONObject().put("name", name).put("mods", mods(ctrl, alt, shift)))
        }

        fun text(s: String, ctrl: Boolean = false, alt: Boolean = false) {
            input("text", JSONObject().put("text", s).put("mods", mods(ctrl, alt)))
        }

        fun paste(s: String, enter: Boolean = false): Boolean =
            s.isNotEmpty() && s.length <= MAX_PASTE && input("paste", JSONObject().put("text", s).put("enter", enter))

        fun scroll(lines: Int, x: Int, y: Int) {
            if (!acceptsInput) return
            send(action("scroll", JSONObject().put("lines", lines).put("x", x).put("y", y)))
            refresh?.invoke()
        }

        fun scrollToBottom() {
            action("bottom")
            refresh?.invoke()
        }

        fun copyText(done: (String) -> Unit) {
            val id = screen
            scope.launch(Dispatchers.Default) {
                val text = Native.screenAction(id, """{"op":"copy"}""")?.let { JSONObject(it).optString("data") }.orEmpty()
                ui { if (active.value === this@Tab && id == screen) done(text) }
            }
        }
    }

    // ───────────────────────────── 其他 ─────────────────────────────

    /** 给当前会话发命令（`make` 拿到会话的 sid）。没连上时丢掉 */
    private fun command(make: (sid: Int) -> JSONObject) {
        val h = handle
        val s = sid
        if (h == 0L || s < 0 || closed) return
        val cmd = make(s)
        val r = Native.ctlCall(h, cmd.toString())
        if (r.contains("\"err\"")) Log.w(TAG, "${cmd.optString("cmd")} failed: $r")
    }

    /** 立即重试（等对方上线时用户点了"重试"） */
    fun retryNow() = connection.retryNow()

    /** 断开这台电脑，释放本地屏幕；被控端继续运行。只有 closeTab 才结束程序。 */
    fun close() {
        if (closed) return
        connection.cancel()
        tabs.value.forEach { it.dispose() }
        scope.cancel()
        _phase.value = RemoteSession.Phase.Closed
    }

    companion object {
        private const val TAG = "airhand"

        /** 等待首次终端列表或打开终端的答复。 */
        private const val OPEN_TIMEOUT_MS = 15_000L

        /** 一次最多粘贴这么多（和桌面一样） */
        const val MAX_PASTE = 512 * 1024

        /** 一条输入最多这么长（长的粘贴分几条发） */
        private const val INPUT_CHUNK = 64 * 1024

        const val MAX_TABS = 8

        /** 终端会话用不上画质，Rust 那边要一个：按默认的 */
        private val SETTINGS = Quality(30, 4000, 1080, true, Codec.H264)

        /** 切开的位置不在代理对中间（和桌面的 term-text.ts 一样）：不超过 `max`，`max` 落在代理对中间时往前退一个 */
        fun cut(s: String, max: Int): Int {
            if (max >= s.length) return s.length
            if (max <= 0) return 0
            return if (Character.isHighSurrogate(s[max - 1]) && Character.isLowSurrogate(s[max])) max - 1 else max
        }

        /** 长的输入切成几条，每条都是完整的字符 */
        fun chunks(s: String, max: Int): List<String> {
            require(max > 0)
            val out = ArrayList<String>()
            var i = 0
            while (i < s.length) {
                var end = cut(s, i + minOf(max, s.length - i))
                if (end == i) end += 2 // max=1 且第一个字符是代理对
                out += s.substring(i, end)
                i = end
            }
            return out
        }
    }
}
