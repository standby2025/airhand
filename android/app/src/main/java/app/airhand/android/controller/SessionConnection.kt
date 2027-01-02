package app.airhand.android.controller

import app.airhand.android.controller.Commands.Recovery
import app.airhand.android.controller.RemoteSession.Phase
import app.airhand.android.core.Native
import app.airhand.android.core.Problem
import app.airhand.android.core.ServerState
import org.json.JSONObject
import java.util.concurrent.TimeUnit
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.thread
import kotlin.concurrent.withLock

internal data class SessionFailure(val reason: Problem, val recovery: Recovery) {
    companion object {
        fun failed(error: JSONObject?) = SessionFailure(Problem.parse(error), Commands.recovery(error))

        fun closed(event: JSONObject) = SessionFailure(
            Problem.parse(event.optJSONObject("reason")),
            Commands.recovery(event).takeUnless { it == Recovery.WhenOnline } ?: Recovery.Stop,
        )

        /** 本地句柄或会话队列已消失，收不到 Rust 的 closed 事件。 */
        fun bridgeLost(reason: Problem) = SessionFailure(reason, Recovery.After(1_000, 0))
    }
}

/** 桌面和终端共用的连接线程逻辑。只在等通知时持锁，调用 Rust 和更新界面时不持锁。 */
internal class SessionConnection(
    private val code: String,
    private val call: (Long, JSONObject) -> JSONObject = { h, cmd ->
        val reply = Native.ctlCall(h, cmd.toString())
        runCatching { JSONObject(reply) }.getOrElse {
            JSONObject().put("err", JSONObject().put("kind", "failed").put("detail", "bad reply"))
        }
    },
) {
    private val lock = ReentrantLock()
    private val changed = lock.newCondition()
    private var server: ServerState = ServerState.Connecting
    private var handle = 0L
    private var notified = false
    private var active: Pair<Long, Int>? = null

    @Volatile
    var closed = false
        private set

    /** 每次换中转连接都要重新登记等待，即使其间的断线发生在 connect 返回之前。 */
    fun relay(handle: Long, state: ServerState) = lock.withLock {
        this.handle = handle
        server = state
        notifyWaiter()
    }

    fun hostOnline(target: String) {
        if (target == code) retryNow()
    }

    fun retryNow() = lock.withLock { notifyWaiter() }

    fun cancel() {
        val grant = lock.withLock {
            closed = true
            notifyWaiter()
            takeGrantLocked()
        }
        if (grant != null) thread(name = "airhand-close") { disconnect(grant) }
    }

    /** 取消可能发生在 connect 返回和界面拿到 sid 之间。每次授权只断开一次。 */
    private fun takeGrantLocked() = active.also { active = null }

    private fun disconnect(grant: Pair<Long, Int>) {
        call(grant.first, Commands.disconnect(grant.second))
    }

    private fun notifyWaiter() {
        notified = true
        changed.signalAll()
    }

    /** 读取就绪的句柄和清掉上一次的通知必须是同一个操作；之后的通知留给这次 connect。 */
    private fun awaitRelay(keepWaiting: Boolean): Pair<Long, Problem?> = lock.withLock {
        var left = TimeUnit.SECONDS.toNanos(12)
        while (!closed) {
            if (server == ServerState.Connected && handle != 0L) {
                notified = false
                return handle to null
            }
            val reason = (server as? ServerState.Disconnected)?.reason
            if (handle == 0L || reason?.kind in setOf("incompatible", "certMismatch", "failed")) {
                return 0L to (reason ?: Problem("notConnected"))
            }
            if (keepWaiting) changed.await()
            else if (left <= 0) return 0L to (reason ?: Problem("serverTimeout"))
            else left = changed.awaitNanos(left)
        }
        0L to null
    }

    /** 上线通知不能缩短 Rust 要求的退避；等上线则没有定时器。 */
    private fun awaitOnline() = lock.withLock {
        while (!closed && !notified) changed.await()
    }

    private fun awaitDelay(ms: Long) = lock.withLock {
        var left = TimeUnit.MILLISECONDS.toNanos(ms)
        while (!closed && left > 0) left = changed.awaitNanos(left)
    }

    fun run(
        pairing: String?,
        phase: (Phase) -> Unit,
        command: (pairing: String?, failures: Long, automatic: Boolean) -> JSONObject,
        session: (handle: Long, ok: JSONObject) -> SessionFailure?,
    ) {
        var nextPairing = pairing
        var failures = 0L
        var established = false
        var waitingForHost = false
        while (!closed) {
            // A relay replacement does not turn an offline wait into a new
            // user request with a 12-second deadline.
            val (h, problem) = awaitRelay(established || waitingForHost)
            if (closed) return
            if (problem != null) return phase(Phase.Failed(problem))
            val cmd = command(nextPairing, failures, established)
            nextPairing = null
            if (closed) return
            val reply = call(h, cmd)
            val ok = reply.optJSONObject("ok")
            val end = if (ok == null) {
                SessionFailure.failed(reply.optJSONObject("err"))
            } else {
                // The handshake has granted a session, even if the transport
                // is lost before Hello. Never retry a revoked grant manually.
                established = true
                lock.withLock { active = h to ok.getInt("sid") }
                try {
                    if (closed) return
                    session(h, ok) ?: return
                } finally {
                    lock.withLock { takeGrantLocked() }?.let(::disconnect)
                }
            }
            if (closed) return
            when (val plan = end.recovery) {
                Recovery.Stop -> return phase(if (established) Phase.Ended(end.reason) else Phase.Failed(end.reason))
                Recovery.WhenOnline -> {
                    waitingForHost = true
                    failures = 0
                    phase(Phase.WaitingHost(end.reason))
                    awaitOnline()
                }
                is Recovery.After -> {
                    failures = plan.failures
                    phase(if (established) Phase.Reconnecting(end.reason) else Phase.Connecting)
                    awaitDelay(plan.delayMs)
                }
            }
        }
    }
}
