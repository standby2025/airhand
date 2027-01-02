package app.airhand.android.host

import app.airhand.android.core.ServerState
import app.airhand.android.data.HostCode
import app.airhand.android.data.PairedDevice
import app.airhand.android.data.Pairing
import app.airhand.android.data.Relay
import app.airhand.android.data.Settings
import app.airhand.android.data.selectRelay
import app.airhand.android.data.updateHost
import app.airhand.android.data.withHostIdentities
import app.airhand.android.data.withRelay
import app.airhand.android.data.withSharing
import app.airhand.android.data.withTrust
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
import java.util.UUID

class HostRelaysTest {
    private val home = "home:1"
    private val office = "office:2"
    private val third = "third:3"
    private val fp = "cb".repeat(32)
    private val settings = Settings(
        controllerIdentity = "f0".repeat(32),
        relays = listOf(Relay(home, remembered = fp, share = true), Relay(office, "be".repeat(32), share = true), Relay(third)),
    ).withHostIdentities()
        .updateHost(home) { it.copy(reclaim = HostCode(123456, "aa".repeat(16)), pairing = Pairing("001234", true, emptyList())) }
        .updateHost(office) { it.copy(reclaim = HostCode(123456, "bb".repeat(16)), pairing = Pairing("654321", false, emptyList())) }
    private val viewers = JSONArray().put(JSONObject().put("id", "1").put("key", "same device").put("name", "Desk"))

    @Test fun nativeSnapshotContainsOnlyEnabledAndAddressScopedCredentials() {
        val plan = HostRelays(settings.selectRelay(third))
        val native = plan.configs
        assertEquals(2, native.length())
        assertFalse(native.toString().contains(settings.controllerIdentity))
        assertFalse(native.toString().contains(third))
        assertEquals(setOf(home, office), plan.statuses.keys)
        val first = native.getJSONObject(0)
        val second = native.getJSONObject(1)
        assertEquals(home, first.getString("server"))
        assertEquals(office, second.getString("server"))
        assertEquals(home, first.getJSONObject("trust").getString("server"))
        assertEquals(fp, first.getJSONObject("trust").getString("fp"))
        assertTrue(second.isNull("trust"))
        assertEquals("be".repeat(32), second.getString("fingerprint"))
        assertNotEquals(first.getString("identity"), second.getString("identity"))
        assertEquals("aa".repeat(16), first.getJSONObject("reclaim").getString("secret"))
        assertEquals("bb".repeat(16), second.getJSONObject("reclaim").getString("secret"))
        assertTrue(first.getJSONObject("pairing").getBoolean("locked"))
        assertFalse(second.getJSONObject("pairing").getBoolean("locked"))
        assertEquals("001234", plan.statuses.getValue(home).pairing?.code)
        assertEquals("654321", plan.statuses.getValue(office).pairing?.code)
        assertEquals("123456", plan.statuses.getValue(home).code)
        for (obj in listOf(first, second)) {
            val token = obj.getString("token")
            assertEquals(token, UUID.fromString(token).toString())
            assertEquals(token, plan.statuses.getValue(obj.getString("server")).token)
        }
        assertNotEquals(first.getString("token"), second.getString("token"))
        val noTrust = settings.copy(relays = listOf(Relay(home, share = true)))
        assertTrue(HostRelays(noTrust).configs.getJSONObject(0).isNull("reclaim"))
        assertNull(HostRelays(noTrust).statuses.getValue(home).code)
    }

    @Test fun liveReconciliationPreservesUnaffectedRegistrationsAndRotatesReplacedTokens() {
        val started = HostRelays(settings)
        val live = started.statuses.mapValues { it.value.copy(server = ServerState.Connected).withViewers(viewers) }
        val renamed = settings.withRelay(home, home, "", "My relay").selectRelay(third).copy(deviceName = "New")
        assertEquals(live, HostRelays(renamed, settings, live).statuses)
        val expanded = renamed.withSharing(third, true).withHostIdentities()
        val three = HostRelays(expanded, renamed, live)
        assertSame(live[home], three.statuses[home])
        assertSame(live[office], three.statuses[office])
        val learned = expanded.withTrust(third, fp)
        assertEquals(three.statuses, HostRelays(learned, expanded, three.statuses).statuses)

        val paused = expanded.withSharing(home, false)
        val afterPause = HostRelays(paused, expanded, three.statuses)
        assertSame(live[office], afterPause.statuses[office])
        assertNull(afterPause.statuses[home])
        assertFalse(afterPause.configs.toString().contains("aa".repeat(16)))
        val resumed = HostRelays(expanded, paused, afterPause.statuses)
        assertNotEquals(live[home]?.token, resumed.statuses[home]?.token)
        assertEquals(live[home]?.pairing, resumed.statuses[home]?.pairing)
        assertTrue(resumed.statuses.getValue(home).viewers.isEmpty())
        assertSame(live[office], resumed.statuses[office])

        val repinned = settings.withRelay(home, home, "77".repeat(32))
        val replaced = HostRelays(repinned, settings, live)
        assertNotEquals(live[home]?.token, replaced.statuses[home]?.token)
        assertSame(live[office], replaced.statuses[office])
        val forgotten = settings.withRelay(home, home, "", forget = true).withHostIdentities()
        val reset = HostRelays(forgotten, settings, live)
        assertNotEquals(live[home]?.token, reset.statuses[home]?.token)
        assertNull(reset.statuses[home]?.code)
        assertNull(reset.statuses[home]?.pairing)
        assertSame(live[office], reset.statuses[office])
        val none = settings.withoutRelay(home).withSharing(office, false)
        assertTrue(HostRelays(none, settings, live).statuses.isEmpty())
    }

    @Test fun lateCallbacksAndCommandsRequireBothAddressAndActivation() {
        val before = HostRelays(settings)
        val restarted = HostRelays(settings)
        val active = HostStatus(running = true, relays = restarted.statuses)
        val current = active.relays.getValue(home).token
        for (type in listOf("input", "server", "registered", "released", "controllers", "pairing", "identity",
            "serverTrust", "clipboard", "clipboardFiles")) {
            val event = JSONObject().put("type", type).put("server", home)
            assertNull(active.eventServer(event))
            assertNull(active.eventServer(event.put("token", before.statuses.getValue(home).token)))
            assertNull(active.eventServer(event.put("token", active.relays.getValue(office).token)))
            assertEquals(home, active.eventServer(event.put("token", current)))
            assertNull(active.copy(running = false).eventServer(event))
            assertNull(active.eventServer(event.put("server", third)))
            assertNull(active.eventServer(event.put("server", office)))
        }
        for (op in listOf("newCode", "newPairingCode", "forgetPaired", "kickAll")) {
            val cmd = active.command(op, home)!!
            assertEquals(op, cmd.getString("op"))
            assertEquals(home, cmd.getString("server"))
            assertEquals(current, cmd.getString("token"))
            assertNull(active.command(op, third))
            assertNull(HostStatus().command(op, home))
            if (op != "kickAll") assertNull(active.command(op, null))
        }
        assertEquals(1, active.command("kickAll", null)!!.length())
    }

    @Test fun viewersAndClipboardTargetsAreScopedEvenWithCollidingSessionIds() {
        val plan = HostRelays(settings)
        val active = HostStatus(running = true, relays = plan.statuses.mapValues { it.value.withViewers(viewers) })
        assertEquals(2, active.viewers.size)
        assertEquals(2, active.viewers.map { it.id }.distinct().size)
        assertNull(active.clipboardTarget)
        val onlyViewing = active.relays.getValue(home).withViewers(JSONArray().put(JSONObject().put("id", "1").put("viewOnly", true)))
        val single = active.copy(relays = active.relays + (home to onlyViewing))
        assertEquals(office, single.clipboardTarget)
        val offer = single.command("offerFiles", single.clipboardTarget)!!
        assertEquals(office, single.eventServer(offer))
        val restarted = single.copy(relays = single.relays + (office to single.relays.getValue(office).copy(token = "new")))
        assertNull(restarted.eventServer(offer))
        val left = single.copy(relays = single.relays - office)
        assertEquals(onlyViewing.viewers, left.viewers)
        assertNull(left.clipboardTarget)
        assertTrue(onlyViewing.withViewers(JSONArray()).viewers.isEmpty())
    }

    @Test fun localResetsHideOldCodesAndIgnoreEarlierPairingCallbacks() {
        val previous = Pairing("010101", true, listOf(PairedDevice("12".repeat(32), "Desk", 100)))
        val active = RelayStatus("activation", code = "123456", pairing = previous)
        val forgotten = active.afterCommand("forgetPaired")
        assertEquals(previous.copy(paired = emptyList()), forgotten.pairing)
        assertNull(forgotten.withPairing(previous))
        assertFalse(forgotten.withPairing(previous.copy(paired = emptyList()))!!.forgettingPaired)
        val resetting = active.afterCommand("newCode")
        assertTrue(resetting.resettingCode)
        assertNull(resetting.code)
        assertNull(resetting.pairing)
        assertNull(resetting.withPairing(previous))
        val updated = Pairing("020202", false, emptyList())
        assertEquals(updated, resetting.withPairing(updated)?.pairing)
        assertSame(active, active.afterCommand("kickAll"))
    }
}
