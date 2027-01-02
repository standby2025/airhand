package app.airhand.android.controller

import app.airhand.android.core.Codec
import app.airhand.android.core.Preset
import app.airhand.android.core.ServerState
import app.airhand.android.data.Lan
import app.airhand.android.data.Relay
import app.airhand.android.data.SavedDevice
import app.airhand.android.data.Settings
import app.airhand.android.data.SettingsStore
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class LanControllerTest {
    private val host = "192.168.1.2:4434"
    private val pin = "1b".repeat(32)

    @Test fun lanHasNoRelayTrustOrWatchSubscription() {
        val relay = Relay("relay:1", remembered = "ab".repeat(32))
        for (relays in listOf(emptyList(), listOf(relay))) {
            val settings = Settings(relays = relays, lanControl = true)
            val store = SettingsStore(settings.toJson().toString(), "Phone") {}
            val config = store.controllerConfig(store.value.controllerServer, "Android")!!
            assertEquals("lan", config.getString("server"))
            assertEquals("", config.getString("fingerprint"))
            assertTrue(config.isNull("trust"))
            assertEquals(store.controllerIdentity(), config.getString("identity"))
            assertEquals("Phone", config.getString("name"))
            assertFalse(config.toString().contains(relay.remembered!!))
            assertNull(store.controllerConfig("other:2", "Android"))
        }
        val presence = DevicePresence(Lan.SERVER)
        val damaged = SavedDevice("123456", "lan", resume = "ff".repeat(16))
        assertNull(presence.replace(listOf(damaged, damaged.copy(server = relay.server))))
        assertTrue(presence.online.value.isEmpty())
    }

    @Test fun directReconnectUsesTheAddressAndHostPinWithoutReplayingPairingOrSendingResume() {
        val attempts = mutableListOf<JSONObject>()
        val replies = listOf(
            JSONObject().put("ok", JSONObject().put("sid", 3).put("code", host).put("hostKey", pin).put("resume", JSONObject.NULL)),
            JSONObject("""{"err":{"kind":"hostKeyChanged","recovery":{"action":"stop"}}}"""),
        )
        val connection = SessionConnection(host) { _, command ->
            if (command.getString("cmd") == "disconnect") return@SessionConnection JSONObject()
            attempts += command
            replies[attempts.lastIndex]
        }
        var hostKey: String? = null
        connection.relay(7, ServerState.Connected)
        connection.run("001234", {}, { pairing, failures, automatic ->
            Commands.connect(host, null, Preset.DEFAULT.quality(Codec.H264),
                SessionMode.Desktop, hostKey, pairing, automatic = automatic, failures = failures)
        }) { _, reply ->
            assertNull(Resume.fromJson(reply.optJSONArray("resume")))
            hostKey = reply.getString("hostKey")
            SessionFailure.closed(JSONObject("""{"reason":{"kind":"hostEnded"},"recovery":{"action":"after","delayMs":1,"failures":0}}"""))
        }
        assertEquals(2, attempts.size)
        assertEquals("001234", attempts[0].getString("pairing"))
        assertTrue(attempts[1].isNull("pairing"))
        assertTrue(attempts[1].getBoolean("automatic"))
        assertEquals(pin, attempts[1].getString("hostKey"))
        val action = Commands.deviceAction(SavedDevice(host, "lan", hostKey = pin, resume = "ff".repeat(16)), DeviceAction.LOCK_SCREEN)
        assertEquals(pin, action.getString("hostKey"))
        for (cmd in attempts + action) {
            assertEquals(host, cmd.getString("code"))
            assertTrue(cmd.isNull("resume"))
        }
    }
}
