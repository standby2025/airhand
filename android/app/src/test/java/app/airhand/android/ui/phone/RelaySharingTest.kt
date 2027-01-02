package app.airhand.android.ui.phone

import app.airhand.android.R
import app.airhand.android.core.Problem
import app.airhand.android.core.ServerState
import app.airhand.android.data.Pairing
import app.airhand.android.data.Relay
import app.airhand.android.data.Settings
import app.airhand.android.data.selectRelay
import app.airhand.android.data.withoutRelay
import app.airhand.android.host.HostStatus
import app.airhand.android.host.RelayStatus
import app.airhand.android.host.captureTargets
import app.airhand.android.ui.displayName
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class RelaySharingTest {
    private val home = Relay("home:4433", name = "Desk", share = true)
    private val work = Relay("work:4433", name = "Desk")
    private val settings = Settings(relays = listOf(home, work))
    private val saved = SavedSharing("123456", emptyList())
    private val pairing = Pairing("012345", locked = false, paired = emptyList())
    private val status = RelayStatus("first", ServerState.Connected, saved.code, pairing)
    private val host = HostStatus(running = true, relays = mapOf(home.server to status))
    private val target = ShareTarget(home, true, status, saved)

    @Test fun registrationAndCredentialsMustStillMatchAtConfirmation() {
        val both = host.copy(relays = host.relays + (work.server to status.copy(token = "other")))
        assertNotEquals(home.displayName, work.displayName)
        assertTrue(home.displayName.contains(home.server))
        assertTrue(target.matches(settings.selectRelay(work.server), both, saved))
        assertFalse(target.matches(settings.withoutRelay(home.server), host, saved))
        assertFalse(target.matches(settings, host.copy(running = false), saved))
        assertFalse(target.matches(settings, host, saved.copy(code = null)))
        for (changed in listOf(
            status.copy(token = "again"),
            status.copy(code = "234567"),
            status.copy(pairing = pairing.copy(locked = true)),
            status.copy(pairing = pairing.copy(code = "123456")),
            status.copy(server = ServerState.Connecting),
        )) {
            assertFalse(target.matches(settings, host.copy(relays = mapOf(home.server to changed)), saved))
        }
    }

    @Test fun offlineOrRotatingCodesAreNeverOffered() {
        assertEquals("123456", target.code)
        assertEquals("012345", target.pairingCode)
        assertNull(target.copy(status = status.copy(pairing = pairing.copy(locked = true))).pairingCode)
        for (hidden in listOf(
            target.copy(running = false),
            target.copy(relay = home.copy(share = false)),
            target.copy(status = null),
            target.copy(status = status.copy(code = null)),
            target.copy(status = status.copy(server = ServerState.Connecting)),
            target.copy(status = status.copy(server = ServerState.Disconnected(Problem("serverLost")))),
            target.copy(saved = saved.copy(code = null)),
        )) {
            assertNull(hidden.code)
            assertNull(hidden.pairingCode)
        }
    }

    @Test fun oneCaptureApprovalIsBoundToEnabledAddressesAndPinsNotControllerSelection() {
        val targets = captureTargets(settings.relays)
        assertEquals(1, targets.size)
        assertEquals(targets, captureTargets(settings.selectRelay(work.server).relays))
        assertTrue(captureTargets(listOf(work)).isEmpty())
        assertTrue(captureTargets(emptyList()).isEmpty())
        assertNotEquals(targets, captureTargets(listOf(home.copy(fingerprint = "ab".repeat(32)))))
        assertNotEquals(targets, captureTargets(listOf(home.copy(remembered = "ab".repeat(32)))))
        assertNotEquals(targets, captureTargets(listOf(home, work.copy(share = true))))
        assertTrue(host.hosting(home))
        assertFalse(host.hosting(work))
        assertFalse(HostStatus().hosting(home))
    }

    @Test fun editorChecksCanonicalAddressesAndAllowsEditingAnyPeer() {
        assertNull(settings.serverAddressError(home.server, " HOME.:04433 "))
        assertEquals(R.string.server_duplicate, settings.serverAddressError(work.server, "HOME:04433"))
        assertEquals(R.string.server_address_invalid, settings.serverAddressError(null, "home"))
    }
}
