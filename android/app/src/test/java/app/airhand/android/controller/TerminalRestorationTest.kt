package app.airhand.android.controller

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class TerminalRestorationTest {
    private val empty = JSONObject("""{"terminals":[]}""")

    @Test
    fun interruptedOpenNeverCreatesOrStealsAnotherTabsShell() {
        val initial = TerminalSession.InitialTerminals()
        initial.accept(empty)
        val offered = JSONObject("""{"terminals":[{"token":"a"},{"token":"b"}]}""")
        assertNull(initial.recover(empty, emptySet(), 1))
        assertNull(initial.recover(offered, emptySet(), 1))
        assertNull(initial.recover(offered, setOf("a"), 2))
        assertEquals("b", initial.recover(offered, setOf("a"), 1))
    }

    @Test
    fun restartingUsesTheNewRemoteNumberUnlessRenamed() {
        val title = TerminalSession.TabTitle(1)
        title.number = 8
        assertEquals("#8", title.text)
        title.number = null
        assertEquals("#1", title.text)
        title.custom = "#8"
        title.number = 9
        assertEquals("#8", title.text)
        title.custom = null
        assertEquals("#9", title.text)
    }

    @Test
    fun reconnectBeforeOrDuringOpenUsesTheAcceptedList() {
        val initial = TerminalSession.InitialTerminals()
        assertFalse(initial.shouldReopen(0))
        val offered = JSONObject("""{"terminals":[{"token":"a"},{"token":"b"},{"token":"c"}]}""")
        val tokens = initial.accept(offered)
        // The connection can disappear before any tab, or between two tabs.
        for (opened in 0..2) {
            assertTrue(initial.shouldReopen(opened))
            assertNull(initial.accept(empty))
            assertNull(initial.timeout())
            assertEquals(listOf("a", "b", "c"), tokens)
        }
    }

    @Test
    fun onlyAnAcceptedEmptyListCanStartFreshBeforeTheFirstOpen() {
        val initial = TerminalSession.InitialTerminals()
        assertEquals(listOf<String?>(null), initial.accept(empty))
        assertTrue(initial.shouldReopen(0))
        val timedOut = TerminalSession.InitialTerminals()
        timedOut.timeout()
        assertFalse(timedOut.shouldReopen(0))
        assertTrue(timedOut.shouldReopen(1)) // A later manual restart.
    }
}
