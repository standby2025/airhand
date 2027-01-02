package app.airhand.android.data

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class RelaysTest {
    private val home = "home:4433"
    private val work = "work:4433"
    private val a = "ab".repeat(32)
    private val b = "12".repeat(32)

    @Test fun onlyAValidBuildSeedIsInitiallySharedAndItCanBeRemoved() {
        assertTrue(Relay.seed("", "").isEmpty())
        assertTrue(Relay.seed("not-a-relay", a).isEmpty())
        assertTrue(Relay.seed(home, "broken").isEmpty())
        val seed = Settings(relays = Relay.seed(" HOME.:04433 ", a))
        assertEquals(listOf(Relay(home, a, share = true)), seed.relays)
        assertEquals(home, seed.selectedServer)
        val saved = seed.toJson()
        for (old in listOf("server", "fingerprint", "trustedServer", "trustedFp", "identity")) assertFalse(saved.has(old))
        assertTrue(Settings.parse(JSONObject().put("server", home)).relays.isEmpty())
        assertTrue(SettingsStore("", "phone") { }.value.relays.isEmpty())
        val empty = Settings.parse(seed.withoutRelay(home).toJson())
        assertTrue(empty.relays.isEmpty())
        assertEquals("", empty.selectedServer)
        assertEquals(Relay(""), empty.selectedRelay)
        assertNull(empty.relay(""))
        val added = empty.withRelay(null, home, a)
        assertEquals(home, added.selectedServer)
        assertFalse(added.selectedRelay.share)
        assertEquals(added, Settings.parse(added.toJson()))
    }

    @Test fun selectionAndTrustAreIndependentOfTheHost() {
        val old = Settings(relays = Relay.seed(home, "")).withTrust(home, a)
        assertEquals(home, old.selectedRelay.server)
        val added = old.withRelay(null, " $work ", "", " Work ")
        assertEquals(work, added.selectedRelay.server)
        assertEquals("Work", added.selectedRelay.label)
        assertEquals(old.relay(home), added.relay(home))
        assertEquals(JSONObject.NULL, added.selectedRelay.trustJson())
        assertFalse(added.selectedRelay.share)
        val enabled = added.withSharing(work, true)
        assertFalse(added.selectedRelay.needsRestart(enabled.selectedRelay))
        assertEquals(enabled, Settings.parse(enabled.toJson()))
        assertEquals(added, enabled.withSharing(work, false))

        val learned = added.withTrust(work, b)
        assertFalse(added.selectedRelay.needsRestart(learned.selectedRelay))
        assertEquals(learned, learned.withTrust(work, a))
        val renamed = learned.withRelay(work, work, "", "Office")
        assertFalse(learned.selectedRelay.needsRestart(renamed.selectedRelay))
        assertEquals(renamed, Settings.parse(renamed.toJson()))
        assertEquals(b, (renamed.selectedRelay.trustJson() as JSONObject).getString("fp"))
        assertEquals(a, (renamed.relay(home)!!.trustJson() as JSONObject).getString("fp"))
        val switched = renamed.selectRelay(home)
        assertEquals(old.selectedRelay, switched.selectedRelay)
        assertEquals(switched, Settings.parse(switched.toJson()))
        assertEquals(renamed, switched.selectRelay(work))
        assertEquals(renamed, renamed.selectRelay("unknown:1"))
        val movedHost = renamed.withRelay(home, "new:4433", "")
        assertNull(movedHost.relay(home))
        assertNull(movedHost.relay("new:4433")!!.remembered)
        assertFalse(movedHost.relay("new:4433")!!.share)
        assertEquals(renamed.selectedRelay, movedHost.selectedRelay)
        val reset = renamed.withRelay(work, work, "", forget = true)
        assertTrue(renamed.selectedRelay.needsRestart(reset.selectedRelay))
        assertNull(reset.selectedRelay.remembered)
        val pinned = renamed.withRelay(work, work, List(32) { "AB" }.joinToString(":"))
        assertEquals(a, pinned.selectedRelay.fingerprint)
        assertEquals(pinned, pinned.withTrust(work, b))
        assertEquals(JSONObject.NULL, pinned.selectedRelay.trustJson())
        assertEquals(a, pinned.withRelay(work, work, "").selectedRelay.remembered)
        val moved = renamed.withRelay(work, "[::1]:4433", "")
        assertEquals("[::1]:4433", moved.selectedRelay.server)
        assertNull(moved.selectedRelay.remembered)
        assertEquals(moved, moved.withTrust(work, b))
        val removed = moved.withoutRelay("[::1]:4433")
        assertEquals(old, removed)
        assertEquals(old, removed.withTrust("[::1]:4433", b))
    }

    @Test fun canonicalFormsMatchDesktopWithoutResolvingHostnames() {
        for ((input, expected) in mapOf(
            " Relay.Example.:04433 " to "relay.example:4433",
            "127.0.0.1:00080" to "127.0.0.1:80",
            "[2001:0DB8:0:0:0:0:0:1]:04433" to "[2001:db8::1]:4433",
            "[0:0:0:0:0:0:0:0]:1" to "[::]:1",
            "[2001:db8:0:0:1:0:0:3]:5" to "[2001:db8::1:0:0:3]:5",
            "[::ffff:7f00:1]:1" to "[::ffff:127.0.0.1]:1",
            "[fe80::1%02]:10" to "[fe80::1%2]:10",
        )) {
            assertEquals(expected, Relay.canonicalAddress(input))
            assertEquals(expected, Relay.canonicalAddress(expected))
        }
        for (address in listOf(
            "r:0", "r:65536", "r:+80", "r:１２", "a b:1", "no-port", "https://relay:1", "a..b:2",
            "a_b:3", "-name:1", "name-:1", "${"x".repeat(64)}:1", "127.0.0.256:3", "01.0.0.0:1", "123:4",
            "2001:db8::1:123", "[1::1::1]:1", "[1:2]:1", "[::z]:1", "[::1%bad]:1", "[hostname]:2",
            "[1:2:3:4:5:6:7:8:9]:1", "[1:2:3:4:5:6:7::8]:1", "[::ffff:256.0.0.1]:1",
        )) assertNull(address, Relay.canonicalAddress(address))
    }

    @Test fun rejectDuplicateInvalidAndDamagedServers() {
        val settings = Settings(relays = Relay.seed(home, "")).withRelay(null, work, "").withRelay(null, "[::1]:1", "")
        for (address in listOf(" HOME.:04433", "Work:4433", "r:0", "r:+80", "[0:0:0:0:0:0:0:1]:01")) {
            assertEquals(settings, settings.withRelay(null, address, ""))
        }
        assertEquals(settings, settings.withRelay(home, work, ""))
        assertEquals(settings, settings.withRelay(work, home, ""))
        assertEquals(settings, settings.withRelay("missing:1", work, ""))
        assertEquals(settings, settings.withRelay(null, "other:4433", "ab"))
        assertEquals(settings, settings.withRelay(null, "other:4433", "::"))
        assertEquals(settings, settings.withRelay(null, "other:4433", "", "bad\nname"))
        val damaged = settings.toJson().put("relays", JSONArray().put(Relay(work, remembered = "bad").toJson()))
        assertTrue(Settings.parse(damaged).relays.isEmpty())
        val saved = JSONArray().put(Relay("HOME:04433").toJson().put("share", "true"))
            .put(Relay(home, share = true).toJson()).put(Relay(work, share = true).toJson())
        val parsed = Settings.parse(JSONObject().put("relays", saved).put("selectedServer", "WORK.:04433"))
        assertEquals(listOf(Relay(home), Relay(work, share = true)), parsed.relays)
        assertEquals(work, parsed.selectedServer)
        assertEquals(home, parsed.withoutRelay(work).selectedServer)
        assertEquals(work, parsed.withoutRelay(home).selectedServer)
    }

    @Test fun limitIncludesTheSeedAndSelectionSurvivesInPlaceEdits() {
        var settings = Settings(relays = Relay.seed(home, ""))
        assertEquals(16, Relay.MAX_RELAYS)
        for (n in 1 until Relay.MAX_RELAYS) settings = settings.withRelay(null, "r:$n", "")
        assertEquals(16, settings.relays.size)
        assertEquals(settings, settings.withRelay(null, work, b))
        val edited = settings.withRelay("r:15", work, b)
        assertEquals(work, edited.selectedServer)
        assertEquals(edited, Settings.parse(edited.toJson()))
        assertEquals(home, edited.withoutRelay(work).selectedServer)
        val selected = edited.selectRelay(" R:0002 ")
        assertEquals("r:2", selected.selectedServer)
        assertEquals(selected, Settings.parse(selected.toJson()))
        val saved = selected.toJson()
        saved.getJSONArray("relays").put(Relay("extra:32", share = true).toJson())
        assertEquals(selected, Settings.parse(saved))
    }

    @Test fun devicesWithoutAServerAreIgnoredWithoutRewritingTheFile() {
        val desk = SavedDevice("123456", home, resume = "token1", lastUsed = 100)
        val file = JSONArray().put(desk.toJson())
            .put(JSONObject().put("code", "234567").put("resume", "token2"))
            .put(desk.copy(server = "HOME.:04433", resume = "older", lastUsed = 1).toJson())
            .put(desk.copy(server = " ").toJson())
        val store = DeviceStore(file.toString()) { error("loading must not write") }
        assertEquals(listOf(desk), store.flow.value)
        assertEquals(desk.id, deviceKey("HOME.:04433", desk.code))
    }

    @Test fun sameCodesNeverShareCredentialsOrPreferences() {
        val code = "123456"
        val desk = SavedDevice(code, home, alias = "Desk", hostKey = "key1", resume = "token1")
        var file = JSONArray().put(desk.toJson()).toString()
        val homeId = deviceKey(home, code)
        val workId = deviceKey(work, code)
        val store = DeviceStore(file) { file = it }
        assertEquals(desk, store.get(homeId))
        assertNull(store.get(workId))
        store.connected(work, code, "Laptop", "macOS", "token2", "key2")
        store.rename(workId, "Office")
        store.setAutoPrivacy(workId, true)
        store.setAutoHostMute(workId, true)
        store.setSwapCtrlCommand(workId, true)
        store.connected(home, code, "", "", "renewed", null)
        val saved = DeviceStore(file) { file = it }
        assertEquals("renewed", saved.get(homeId)?.resume)
        assertEquals("key1", saved.get(homeId)?.hostKey)
        assertFalse(saved.get(homeId)!!.autoPrivacy)
        val laptop = saved.get(workId)!!
        assertEquals("Office", laptop.title())
        assertEquals("key2", laptop.hostKey)
        assertEquals("token2", laptop.resume)
        assertTrue(laptop.swapCtrlCommand && laptop.autoHostMute && laptop.autoPrivacy)
        saved.delete(homeId)
        assertNull(saved.get(homeId))
        saved.restore(desk)
        assertEquals(laptop, saved.get(workId))
        assertEquals(desk, saved.get(homeId))
    }
}
