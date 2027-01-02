package app.airhand.android.ui.phone

import app.airhand.android.controller.RemoteSession.Mode
import app.airhand.android.core.OsKind
import app.airhand.android.data.CodeMode
import app.airhand.android.data.Settings
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class ConnectModeTest {
    @Test
    fun codeModeRoundTripsIndependentlyOfHostViewOnly() {
        var settings = Settings(hostViewOnly = true)
        for (mode in CodeMode.entries) {
            settings = Settings.parse(settings.copy(codeMode = mode).toJson())
            assertEquals(mode, settings.codeMode)
            assertTrue(settings.hostViewOnly)
        }
        assertEquals(CodeMode.CONTROL, Settings.parse(settings.toJson().put("codeMode", "unknown")).codeMode)
    }

    @Test
    fun onlyTerminalSkipsDesktopSession() {
        assertEquals(Mode.CONTROL, CodeMode.CONTROL.sessionMode)
        assertEquals(Mode.VIEW_ONLY, CodeMode.VIEW_ONLY.sessionMode)
        assertEquals(Mode.EXTENSION, CodeMode.EXTENSION.sessionMode)
        assertEquals(null, CodeMode.TERMINAL.sessionMode)
    }

    @Test
    fun savedDevicesOpenTheDesktopExceptForViewOnlyAppleMobileHosts() {
        for (os in OsKind.entries) {
            assertEquals(if (os == OsKind.IOS) Mode.VIEW_ONLY else Mode.CONTROL, os.deviceMode)
        }
    }
}
