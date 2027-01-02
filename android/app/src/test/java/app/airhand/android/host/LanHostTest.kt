package app.airhand.android.host

import app.airhand.android.data.HostCode
import app.airhand.android.data.Lan
import app.airhand.android.data.PairedDevice
import app.airhand.android.data.Pairing
import app.airhand.android.data.PairingStore
import app.airhand.android.data.Relay
import app.airhand.android.data.Settings
import app.airhand.android.data.SettingsStore
import app.airhand.android.data.updateHost
import app.airhand.android.data.withHostIdentities
import app.airhand.android.data.withoutRelay
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test

class LanHostTest {
    private val home = Relay("home:1", remembered = "ab".repeat(32), share = true)
    private val pair = Pairing("001234", true, listOf(PairedDevice("ff".repeat(32), "Desk", 1)))
    private val code = HostCode(123456, "12".repeat(16))
    private val active = Settings(relays = listOf(home), controllerIdentity = "cd".repeat(32), lanEnabled = true)
        .withHostIdentities()
        .updateHost(home.server) { it.copy(reclaim = code, pairing = pair.copy(code = "555555")) }
        .updateHost(Lan.SERVER) { it.copy(pairing = pair) }

    @Test fun isolatedLanCredentialsSurviveDisablingSharingAndDeletingAllRelays() {
        val paused = active.copy(lanEnabled = false)
        val saved = paused.toJson()
        saved.getJSONObject("hosts").getJSONObject("lan").put("reclaim", code.toJson())
        val reopened = Settings.parse(saved)
        assertEquals(paused, reopened)
        assertEquals(3, (active.hosts.values.map { it.identity } + active.controllerIdentity).distinct().size)
        assertEquals(code, reopened.hosts[home.server]?.reclaim)
        assertNull(reopened.hosts["lan"]?.reclaim)
        assertEquals(reopened, reopened.withoutRelay("lan"))
        assertFalse(HostRelays(reopened).statuses.containsKey("lan"))
        val store = SettingsStore(saved.toString(), "Phone") {}
        PairingStore(store).forget("lan")
        assertEquals(pair.copy(paired = emptyList()), store.value.hosts["lan"]?.pairing)
        assertEquals(active.hosts[home.server], store.value.hosts[home.server])
        val lanOnly = reopened.withoutRelay(home.server).copy(lanEnabled = true, lanPort = 8888).withHostIdentities()
        assertEquals(active.hosts["lan"], lanOnly.hosts["lan"])
        val plan = HostRelays(lanOnly)
        assertEquals(setOf("lan"), plan.statuses.keys)
        assertNull(plan.statuses.getValue("lan").code)
        assertEquals(1, plan.configs.length())
        val cfg = plan.configs.getJSONObject(0)
        assertEquals("lan", cfg.getString("server"))
        assertEquals(8888, cfg.getInt("lanPort"))
        assertEquals(plan.statuses.getValue("lan").token, cfg.getString("token"))
        assertEquals(active.hosts.getValue("lan").identity, cfg.getString("identity"))
        assertEquals(pair, Pairing.parse(cfg.getJSONObject("pairing")))
        for (key in listOf("reclaim", "code", "fingerprint", "trust")) assertFalse(cfg.has(key))
    }

    @Test fun lanDoesNotUseARelaySlotAndPortChangesRotateOnlyTheListener() {
        val full = active.copy(relays = listOf(home) + (2..Relay.MAX_RELAYS).map { Relay("host:$it", share = true) })
            .withHostIdentities()
        val first = HostRelays(full)
        val live = first.statuses
        assertEquals(Relay.MAX_RELAYS + 1, first.configs.length())
        assertEquals(captureTargets(full), captureTargets(full.copy(lanControl = true)))
        assertNotEquals(captureTargets(full), captureTargets(full.copy(lanEnabled = false)))
        val changed = full.copy(lanPort = 64000)
        assertNotEquals(captureTargets(full), captureTargets(changed))
        val replaced = HostRelays(changed, full, live)
        assertSame(live[home.server], replaced.statuses[home.server])
        assertNotEquals(live["lan"]?.token, replaced.statuses["lan"]?.token)
        assertEquals(pair, replaced.statuses["lan"]?.pairing)
        assertEquals(64000, replaced.configs.getJSONObject(Relay.MAX_RELAYS).getInt("lanPort"))
        val removed = HostRelays(full.withoutRelay(home.server), full, live)
        assertSame(live["lan"], removed.statuses["lan"])
        assertTrue(captureTargets(Settings(relays = emptyList())).isEmpty())
        assertEquals(listOf("lan\n4434"), captureTargets(active.withoutRelay(home.server)))
    }

    @Test fun onlyCurrentLanAddressEventsCanExposeValidatedAddresses() {
        val live = HostStatus(running = true, relays = HostRelays(active).statuses)
        val listener = live.relays.getValue("lan")
        val event = JSONObject().put("type", "lanAddresses").put("token", listener.token).put("server", "lan")
        assertEquals("lan", live.eventServer(event))
        assertNull(live.copy(running = false).eventServer(event))
        assertNull(HostStatus(true, HostRelays(active).statuses).eventServer(event))
        assertNull(live.eventServer(event.put("server", home.server).put("token", live.relays[home.server]?.token)))
        val list = JSONArray(listOf("10.0.1.2:4434", "10.0.1.2:4434", "8.8.8.8:4434", "10.0.1.2:12345",
            "[FD00:0::1]:4434", "bad:4434", "192.168.1.2", "airhand://lan/10.0.0.1:4434"))
        val ready = listener.withLanAddresses(list, 4434)
        assertEquals(listOf("10.0.1.2:4434", "[fd00::1]:4434"), ready.lanAddresses)
        assertTrue(ready.withLanAddresses(JSONArray(), 4434).lanAddresses.isEmpty())
        for (type in listOf("registered", "released", "serverTrust")) {
            assertNull(live.eventServer(JSONObject().put("server", "lan").put("token", listener.token).put("type", type)))
        }
        assertNull(live.command("newCode", "lan"))
        for (op in listOf("newPairingCode", "forgetPaired", "kickAll")) {
            assertEquals(listener.token, live.command(op, "lan")?.getString("token"))
        }
    }
}
