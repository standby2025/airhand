package app.airhand.android.data

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class HostCredentialsTest {
    private val home = "home:1"
    private val office = "office:2"
    private val fp = "ab".repeat(32)
    private val code = HostCode(123456, "01".repeat(16))
    private val pairing = Pairing("001234", true, listOf(PairedDevice("ac".repeat(32), "PC", 1)))
    private val settings = Settings(relays = listOf(Relay(home, remembered = fp, share = true), Relay(office, fp, share = true)))

    private fun stored() = settings.withHostIdentities()
        .updateHost(home) { it.copy(reclaim = code, pairing = pairing) }
        .updateHost(office) { it.copy(reclaim = code.copy(secret = "cd".repeat(16)), pairing = Pairing("999999", false, emptyList())) }

    @Test fun stableIndependentIdentitiesAndCredentialsEvenWithTheSameControlCode() {
        var file = settings.toJson().toString()
        val store = SettingsStore(file, "Phone") { file = it }
        val controller = store.controllerIdentity()
        val start = store.hostSettings()
        val keys = start.hosts.values.map { it.identity } + controller
        assertEquals(3, keys.distinct().size)
        assertTrue(keys.all { it.matches(Regex("[a-f0-9]{64}")) })
        store.update {
            it.updateHost(home) { host -> host.copy(reclaim = code, pairing = pairing) }
                .updateHost(office) { host -> host.copy(reclaim = code.copy(secret = "cd".repeat(16))) }
        }
        store.update { it.withSharing(home, false).selectRelay(office) }
        val reopened = SettingsStore(file, "Phone") { file = it }
        assertEquals(controller, reopened.controllerIdentity())
        assertEquals(office, reopened.value.selectedServer)
        assertFalse(reopened.value.relay(home)!!.share)
        val codes = HostCodeStore(reopened)
        val pairs = PairingStore(reopened)
        assertEquals(code, codes.load(home))
        assertEquals("cd".repeat(16), codes.load(office)?.secret)
        assertEquals(pairing, pairs.load(home))
        assertNull(pairs.load(office))
        reopened.update { it.withSharing(home, true) }
        assertEquals(start.hosts.mapValues { it.value.identity }, reopened.hostSettings().hosts.mapValues { it.value.identity })
        assertEquals(pairing, pairs.load(home))
        assertEquals(reopened.value, Settings.parse(JSONObject(file)))
    }

    @Test fun offlineForgetAndNewCodeStayWithinTheRequestedAddress() {
        var file = stored().withSharing(home, false).toJson().toString()
        val store = SettingsStore(file, "Phone") { file = it }
        val before = store.value
        val codes = HostCodeStore(store)
        val pairs = PairingStore(store)
        pairs.forget(home)
        assertEquals(pairing.copy(paired = emptyList()), pairs.load(home))
        assertEquals(code, codes.load(home))
        codes.reset(home)
        assertNull(pairs.load(home))
        assertNull(codes.load(home))
        assertEquals(before.hosts[home]?.identity, store.value.hosts[home]?.identity)
        assertEquals(before.hosts[office], store.value.hosts[office])
        val after = file
        codes.reset("unknown:1")
        pairs.forget("unknown:1")
        assertEquals(after, file)
        assertEquals(store.value, Settings.parse(JSONObject(file)))
    }

    @Test fun failedRevocationRemainsVisibleAndRetryUsesNewestState() {
        var file = stored().toJson().toString()
        var fail = true
        val store = SettingsStore(file, "Phone") {
            if (fail) throw java.io.IOException("full")
            file = it
        }
        PairingStore(store).forget(home)
        assertTrue(store.unsaved.value)
        assertTrue(PairingStore(store).load(home)!!.paired.isEmpty())
        store.update { it.withSharing(office, false) }
        fail = false
        store.retrySave()
        assertFalse(store.unsaved.value)
        val reopened = SettingsStore(file, "Phone") {}
        assertTrue(PairingStore(reopened).load(home)!!.paired.isEmpty())
        assertFalse(reopened.value.relay(office)!!.share)
    }

    @Test fun renameAndVerifiedRepinKeepCredentialsButAddressAndTrustResetDoNot() {
        val original = stored()
        val renamed = original.withRelay(home, "HOME.:01", "", "Room")
        val pinned = renamed.withRelay(home, home, "fe".repeat(32))
        val cleared = pinned.withRelay(home, home, "")
        assertEquals(original.hosts, cleared.hosts)
        assertEquals("fe".repeat(32), cleared.relay(home)?.remembered)
        for (removed in listOf(
            cleared.withRelay(home, home, "", forget = true),
            original.withoutRelay(home),
            original.withRelay(home, "elsewhere:1", ""),
        )) {
            val saved = removed.toJson()
            assertFalse(saved.toString().contains(code.secret))
            assertFalse(saved.toString().contains(original.hosts.getValue(home).identity))
            val reopened = Settings.parse(saved)
            assertNull(reopened.hosts[home])
            assertNull(reopened.hosts["elsewhere:1"])
            assertEquals(original.hosts[office], reopened.hosts[office])
            val fresh = reopened.withRelay(null, home, "").withSharing(home, true).withHostIdentities()
            assertNotEquals(original.hosts[home]?.identity, fresh.hosts.getValue(home).identity)
            assertNull(fresh.hosts.getValue(home).reclaim)
            assertNull(fresh.hosts.getValue(home).pairing)
        }
    }

    @Test fun noLateOrDuplicateKeyCanRestoreAnUnconfiguredOrUntrustedHost() {
        val key = "cd".repeat(32)
        val first = settings.copy(controllerIdentity = fp).withHostIdentity(home, "7e".repeat(32))
        assertEquals(first, first.withHostIdentity(home, key))
        assertEquals(first, first.withHostIdentity(office, fp))
        assertEquals(first, first.withHostIdentity(office, first.hosts.getValue(home).identity))
        val paused = first.withSharing(office, false)
        assertEquals(paused, paused.withHostIdentity(office, key))
        val gone = first.withoutRelay(home)
        assertEquals(gone, gone.withHostIdentity(home, key))
        assertEquals(gone, gone.updateHost(home) { error("must not create from a callback") })
        val corrupt = stored().toJson().put("controllerIdentity", key)
        val hosts = corrupt.getJSONObject("hosts")
        hosts.getJSONObject(home).put("identity", key)
        hosts.put("missing:5", hosts.getJSONObject(office))
        val loaded = Settings.parse(corrupt)
        assertEquals(setOf(office), loaded.hosts.keys)
        val untrusted = stored().copy(relays = listOf(Relay(home, share = true)))
        assertNull(Settings.parse(untrusted.toJson()).hosts[home]?.reclaim)
    }

    @Test fun simultaneousFirstUseCannotAcceptDifferentCertificates() {
        val initial = Settings(relays = listOf(Relay(home, share = true), Relay(office)))
        var file = initial.toJson().toString()
        val store = SettingsStore(file, "Phone") { file = it }
        val other = "de".repeat(32)
        assertTrue(store.learnTrust(home, fp))
        assertTrue(store.learnTrust(home, fp.uppercase()))
        assertFalse(store.learnTrust(home, other))
        assertFalse(store.learnTrust(home, ""))
        assertTrue(store.learnTrust(office, other))
        assertFalse(store.learnTrust("missing:1", fp))
        val saved = Settings.parse(JSONObject(file))
        assertEquals(fp, saved.relay(home)?.remembered)
        assertEquals(other, saved.relay(office)?.remembered)
    }
}
