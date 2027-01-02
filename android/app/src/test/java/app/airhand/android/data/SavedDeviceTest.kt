package app.airhand.android.data

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Test

class SavedDeviceTest {
    private val device = SavedDevice("482913", "home:4433")

    @Test
    fun autoPrivacyIsOptInPerDevice() {
        assertFalse(device.autoPrivacy)
        val enabled = device.copy(autoPrivacy = true)
        assertEquals(enabled, SavedDevice.parse(enabled.toJson()))
        assertFalse(SavedDevice.parse(enabled.toJson().put("autoPrivacy", "true")).autoPrivacy)
    }

    @Test
    fun autoHostMuteIsOptInAndIndependentOfPrivacy() {
        val privateDevice = device.copy(autoPrivacy = true)
        assertFalse(privateDevice.autoHostMute)
        val enabled = privateDevice.copy(autoPrivacy = false, autoHostMute = true)
        assertEquals(enabled, SavedDevice.parse(enabled.toJson()))
        assertFalse(SavedDevice.parse(enabled.toJson().put("autoHostMute", "true")).autoHostMute)
    }

    /** 互换 Ctrl 和 ⌘：默认关闭，打开之后记得住 */
    @Test
    fun ctrlCommandSwapIsOffByDefaultAndRemembered() {
        assertFalse(device.swapCtrlCommand)
        val on = device.copy(swapCtrlCommand = true)
        assertEquals(on, SavedDevice.parse(on.toJson()))
    }
}
