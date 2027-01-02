package app.airhand.android.controller

import app.airhand.android.controller.RemoteSession.Phase
import app.airhand.android.core.Codec
import app.airhand.android.core.Problem
import app.airhand.android.core.Quality
import app.airhand.android.core.ServerState
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.concurrent.FutureTask
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import kotlin.concurrent.thread

class SessionConnectionTest {
    private val code = "123456"
    private val quality = Quality(30, 4000, 1080, true, Codec.H264)
    private val offline = JSONObject("""{"err":{"kind":"hostOffline","recovery":{"action":"whenOnline"}}}""")
    private val stop = JSONObject("""{"err":{"kind":"hostBusy","recovery":{"action":"stop"}}}""")

    @Test
    fun failureAndCloseUseSuppliedDelaysAndCountsWithoutReplayingPairing() {
        val phases = mutableListOf<Phase>()
        val attempts = mutableListOf<JSONObject>()
        val disconnected = mutableListOf<Int>()
        val times = mutableListOf<Long>()
        lateinit var connection: SessionConnection
        connection = SessionConnection(code) { _, cmd ->
            if (cmd.getString("cmd") == "disconnect") {
                disconnected += cmd.getInt("sid")
                return@SessionConnection JSONObject()
            }
            attempts += cmd
            times += System.nanoTime()
            connection.hostOnline(code) // must not release an "after" timer
            when (attempts.size) {
                1 -> JSONObject("""{"err":{"kind":"serverLost","recovery":{"action":"after","delayMs":25,"failures":17}}}""")
                2 -> JSONObject("""{"ok":{"sid":4}}""")
                else -> stop
            }
        }
        connection.relay(1, ServerState.Connected)
        connection.run("482913", { phases += it }, { pin, failures, automatic ->
            Commands.connect(code, null, quality, SessionMode.Terminal, pairing = pin, automatic = automatic, failures = failures)
        }) { _, _ ->
            SessionFailure.closed(JSONObject("""{"type":"closed","reason":{"kind":"hostEnded"},"recovery":{"action":"after","delayMs":35,"failures":0}}"""))
        }
        assertEquals(listOf(0, 17, 0), attempts.map { it.optInt("failures") })
        assertEquals(listOf(4), disconnected)
        assertEquals(listOf(false, false, true), attempts.map { it.optBoolean("automatic") })
        assertEquals("482913", attempts.first().getString("pairing"))
        assertTrue(attempts.drop(1).all { it.isNull("pairing") })
        assertTrue(times[1] - times[0] >= TimeUnit.MILLISECONDS.toNanos(25))
        assertTrue(times[2] - times[1] >= TimeUnit.MILLISECONDS.toNanos(35))
        assertEquals(Phase.Reconnecting(Problem("hostEnded")), phases[1])
        assertEquals(Phase.Ended(Problem("hostBusy")), phases.last())
    }

    private fun startAttempts(connection: SessionConnection, phases: LinkedBlockingQueue<Phase>): FutureTask<Unit> {
        connection.relay(1, ServerState.Connected)
        connection.hostOnline(code) // stale notice before the first request
        return FutureTask {
            connection.run(null, { phases.add(it) }, { _, _, _ -> JSONObject() }) { _, _ -> error("unexpected session") }
        }.also { thread(isDaemon = true) { it.run() } }
    }

    @Test
    fun onlineCanBeatReplyButOnlyWakesItsOwnAttemptAndTarget() {
        val phases = LinkedBlockingQueue<Phase>()
        val calls = LinkedBlockingQueue<Long>()
        var first = true
        lateinit var connection: SessionConnection
        connection = SessionConnection(code) { h, _ ->
            calls.add(h)
            if (first) {
                first = false
                connection.hostOnline(code)
            }
            if (h == 1L) offline else stop
        }
        val task = startAttempts(connection, phases)
        try {
            repeat(2) {
                assertEquals(1L, calls.poll(2, TimeUnit.SECONDS))
                assertTrue(phases.poll(2, TimeUnit.SECONDS) is Phase.WaitingHost)
            }
            connection.hostOnline("654321")
            assertNull(calls.poll(50, TimeUnit.MILLISECONDS))
            connection.relay(1, ServerState.Disconnected(Problem("serverLost")))
            assertNull(calls.poll(50, TimeUnit.MILLISECONDS))
            connection.relay(2, ServerState.Connected)
            task.get(2, TimeUnit.SECONDS)
            assertEquals(listOf(2L), calls.toList())
            assertEquals(Phase.Failed(Problem("hostBusy")), phases.poll())
        } finally {
            connection.cancel()
        }
    }

    @Test
    fun relayChangeDuringConnectReRegistersAndResetsTheFailureCount() {
        val attempts = mutableListOf<Pair<Long, Long>>()
        lateinit var connection: SessionConnection
        connection = SessionConnection(code) { h, cmd ->
            attempts += h to cmd.getLong("failures")
            when (attempts.size) {
                1 -> JSONObject("""{"err":{"kind":"serverLost","recovery":{"action":"after","delayMs":1,"failures":8}}}""")
                2 -> {
                    connection.relay(1, ServerState.Connecting)
                    connection.relay(2, ServerState.Connected)
                    offline
                }
                else -> stop
            }
        }
        connection.relay(1, ServerState.Connected)
        val task = FutureTask {
            connection.run(null, {}, { _, failures, _ -> JSONObject().put("failures", failures) }) { _, _ ->
                error("unexpected session")
            }
        }
        thread(isDaemon = true) { task.run() }
        try {
            task.get(2, TimeUnit.SECONDS)
            assertEquals(listOf(1L to 0L, 1L to 8L, 2L to 0L), attempts)
        } finally {
            connection.cancel()
        }
    }

    @Test
    fun onlyManualRetryOrCancellationReleasesQuietWait() {
        val phases = LinkedBlockingQueue<Phase>()
        val connection = SessionConnection(code) { _, _ -> offline }
        val task = startAttempts(connection, phases)
        try {
            assertTrue(phases.poll(2, TimeUnit.SECONDS) is Phase.WaitingHost)
            assertNull(phases.poll(50, TimeUnit.MILLISECONDS))
            connection.retryNow()
            assertTrue(phases.poll(2, TimeUnit.SECONDS) is Phase.WaitingHost)
        } finally {
            connection.cancel()
        }
        task.get(2, TimeUnit.SECONDS)
        assertTrue(phases.isEmpty())
    }

    @Test
    fun cancellationInterruptsBackoff() {
        val phases = LinkedBlockingQueue<Phase>()
        val connection = SessionConnection(code) { _, _ ->
            JSONObject("""{"err":{"kind":"serverLost","recovery":{"action":"after","delayMs":30000,"failures":2}}}""")
        }
        val task = startAttempts(connection, phases)
        try {
            assertEquals(Phase.Connecting, phases.poll(2, TimeUnit.SECONDS))
        } finally {
            connection.cancel()
        }
        task.get(2, TimeUnit.SECONDS)
        assertTrue(phases.isEmpty())
    }

    @Test
    fun closeDuringConnectDisconnectsLateGrant() {
        val sent = mutableListOf<String>()
        lateinit var connection: SessionConnection
        connection = SessionConnection(code) { _, cmd ->
            sent += cmd.getString("cmd")
            connection.cancel()
            JSONObject("""{"ok":{"sid":9}}""")
        }
        connection.relay(1, ServerState.Connected)
        connection.run(null, { error("unexpected phase") }, { _, _, _ ->
            Commands.connect(code, null, quality, SessionMode.Desktop)
        }) { _, _ -> error("cancelled grant") }
        assertEquals(listOf("connect", "disconnect"), sent)
    }

    @Test
    fun cancellationAndSessionExitReleaseTheSameGrantOnce() {
        val releases = LinkedBlockingQueue<Int>()
        val connection = SessionConnection(code) { _, cmd ->
            if (cmd.optString("cmd") == "disconnect") releases.add(cmd.getInt("sid"))
            JSONObject("""{"ok":{"sid":7}}""")
        }
        connection.relay(1, ServerState.Connected)
        connection.run(null, { error("unexpected phase") }, { _, _, _ -> JSONObject() }) { _, _ ->
            connection.cancel()
            assertEquals(7, releases.poll(2, TimeUnit.SECONDS))
            SessionFailure.bridgeLost(Problem("sessionEnded"))
        }
        assertTrue(releases.isEmpty())
    }
}
