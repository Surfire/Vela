package app.vela.android.input

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class SentinelImeStateTest {

    @Test
    fun deleteInCodePointsWhenNotComposingEmitsBackspaceAndResetsSentinel() {
        val composingEvents = mutableListOf<String>()
        val committed = mutableListOf<String>()
        val backspaces = mutableListOf<Int>()
        var enters = 0
        var resets = 0

        val state = SentinelImeState(
            onComposingChanged = { composingEvents.add(it) },
            onCommitText = { committed.add(it) },
            onBackspace = { backspaces.add(it) },
            onEnter = { enters++ },
            onResetBuffer = { resets++ }
        )

        // Simulates Gboard/WeType/Jovi calling deleteSurroundingTextInCodePoints(1, 0) for Emoji/CJK
        val decision = state.decideDeleteSurrounding(beforeLength = 1)
        assertEquals(SentinelDeleteDecision.BACKSPACE_AND_RESET, decision)
        assertEquals(listOf(1), backspaces)
        assertEquals(1, resets)
        assertTrue(committed.isEmpty())
        assertEquals(0, enters)

        // Multi-codepoint delete forwards exact count
        assertEquals(SentinelDeleteDecision.BACKSPACE_AND_RESET, state.decideDeleteSurrounding(beforeLength = 2))
        assertEquals(listOf(1, 2), backspaces)
        assertEquals(2, resets)
    }

    @Test
    fun deleteInCodePointsWhileComposingDelegatesAndSyncsCleanly() {
        val composingEvents = mutableListOf<String>()
        val backspaces = mutableListOf<Int>()
        var resets = 0

        val state = SentinelImeState(
            onComposingChanged = { composingEvents.add(it) },
            onCommitText = {},
            onBackspace = { backspaces.add(it) },
            onEnter = {},
            onResetBuffer = { resets++ }
        )

        assertFalse(state.onSetComposingText("ni"))
        assertEquals("ni", state.currentComposing)

        // Backspace during composing must delegate to super, NOT send remote Mac backspace
        assertEquals(SentinelDeleteDecision.DELEGATE_COMPOSING, state.decideDeleteSurrounding(1))
        assertTrue(backspaces.isEmpty())

        // After super deletes 'i', buffer composing becomes "n"
        state.onComposingSynced("n")
        assertEquals("n", state.currentComposing)
        assertEquals(listOf("ni", "n"), composingEvents)
        assertEquals(0, resets)

        // After super deletes 'n', buffer composing becomes "" -> notifies "" and resets sentinel
        state.onComposingSynced("")
        assertEquals("", state.currentComposing)
        assertEquals(listOf("ni", "n", ""), composingEvents)
        assertEquals(1, resets)

        // Next backspace MUST NOT be swallowed: immediately emits remote backspace
        assertEquals(SentinelDeleteDecision.BACKSPACE_AND_RESET, state.decideDeleteSurrounding(1))
        assertEquals(listOf(1), backspaces)
    }

    @Test
    fun setComposingTextEmptyClearsStateAndAllowsImmediateNextBackspace() {
        val composingEvents = mutableListOf<String>()
        val backspaces = mutableListOf<Int>()
        var resets = 0

        val state = SentinelImeState(
            onComposingChanged = { composingEvents.add(it) },
            onCommitText = {},
            onBackspace = { backspaces.add(it) },
            onEnter = {},
            onResetBuffer = { resets++ }
        )

        assertFalse(state.onSetComposingText("nihao"))
        // IME clears composing via setComposingText("", 1)
        assertTrue(state.onSetComposingText(""))
        assertEquals("", state.currentComposing)
        assertEquals(listOf("nihao", ""), composingEvents)

        // Next backspace immediately triggers onBackspace(1) without being swallowed
        assertEquals(SentinelDeleteDecision.BACKSPACE_AND_RESET, state.decideDeleteSurrounding(1))
        assertEquals(listOf(1), backspaces)
        assertEquals(1, resets)
    }

    @Test
    fun commitAndFinishAndNewlineBehaveCleanly() {
        val composingEvents = mutableListOf<String>()
        val committed = mutableListOf<String>()
        var enters = 0
        var resets = 0

        val state = SentinelImeState(
            onComposingChanged = { composingEvents.add(it) },
            onCommitText = { committed.add(it) },
            onBackspace = {},
            onEnter = { enters++ },
            onResetBuffer = { resets++ }
        )

        state.onSetComposingText("你好")
        state.onCommitTextInput("你好👋")
        assertEquals(listOf("你好👋"), committed)
        assertEquals("", state.currentComposing)
        assertEquals(listOf("你好", ""), composingEvents)

        state.onCommitTextInput("\n")
        assertEquals(1, enters)

        state.onSetComposingText("测试")
        state.onFinishComposing()
        assertEquals(listOf("你好👋", "测试"), committed)
        assertEquals("", state.currentComposing)
        assertEquals(3, resets)
    }

    @Test
    fun focusLossCancelNeverLeaksRawUncommittedPinyin() {
        val composingEvents = mutableListOf<String>()
        val committed = mutableListOf<String>()
        var resets = 0

        val state = SentinelImeState(
            onComposingChanged = { composingEvents.add(it) },
            onCommitText = { committed.add(it) },
            onBackspace = {},
            onEnter = {},
            onResetBuffer = { resets++ }
        )

        state.onSetComposingText("nihaoshijie")
        state.onFinishComposing(allowCommit = false)
        assertTrue("Focus loss must NOT commit raw Pinyin", committed.isEmpty())
        assertEquals("", state.currentComposing)
        assertEquals(listOf("nihaoshijie", ""), composingEvents)
        assertEquals(1, resets)

        state.onSetComposingText("ceshi")
        state.onCancelComposing()
        assertTrue(committed.isEmpty())
        assertEquals("", state.currentComposing)
        assertEquals(2, resets)
    }

    @Test
    fun delKeyDownConsumesOneSentinelAndVoiceCommitAdvancesBufferWhileFilteringPureSentinel() {
        val committed = mutableListOf<String>()
        val backspaces = mutableListOf<Int>()
        val commitAdvances = mutableListOf<Int>()
        val backspaceConsumes = mutableListOf<Int>()

        val state = SentinelImeState(
            onComposingChanged = {},
            onCommitText = { committed.add(it) },
            onBackspace = { backspaces.add(it) },
            onEnter = {},
            onResetBuffer = {},
            onAfterCommitBuffer = { commitAdvances.add(it) },
            onAfterBackspaceBuffer = { backspaceConsumes.add(it) }
        )

        // Voice dictation commit advances buffer by committed UTF-16 length (6 chars)
        state.onCommitTextInput("今天天气真好")
        assertEquals(listOf("今天天气真好"), committed)
        assertEquals(listOf(6), commitAdvances)

        // First KEYCODE_DEL emits exactly 1 backspace AND notifies buffer to shrink by 1
        assertTrue(state.onDelKeyDown())
        assertEquals(listOf(1), backspaces)
        assertEquals(listOf(1), backspaceConsumes)

        // Synthetic ZWSP scrub-undo commit MUST NOT leak to remote host; ZWJ emoji MUST pass
        state.onCommitTextInput("\u200B")
        state.onCommitTextInput("\u200B\u200B")
        state.onCommitTextInput("👨‍👩‍👧‍👦")
        assertEquals(listOf("今天天气真好", "👨‍👩‍👧‍👦"), committed)
        assertEquals(listOf(6, 0, 0, "👨‍👩‍👧‍👦".length), commitAdvances)
    }

    @Test
    fun voiceCapsuleCommitGuardHandlesEmptyDisconnectedAndSendModes() {
        assertEquals(
            VoiceCapsuleCommitAction.NO_OP_EMPTY,
            decideVoiceCapsuleCommit("", inputAllowed = true, withEnter = false)
        )
        assertEquals(
            VoiceCapsuleCommitAction.NO_OP_EMPTY,
            decideVoiceCapsuleCommit("", inputAllowed = false, withEnter = true)
        )
        assertEquals(
            VoiceCapsuleCommitAction.BLOCKED_DISCONNECTED,
            decideVoiceCapsuleCommit("你好", inputAllowed = false, withEnter = false)
        )
        assertEquals(
            VoiceCapsuleCommitAction.BLOCKED_DISCONNECTED,
            decideVoiceCapsuleCommit("你好", inputAllowed = false, withEnter = true)
        )
        assertEquals(
            VoiceCapsuleCommitAction.SEND_TEXT,
            decideVoiceCapsuleCommit("你好世界", inputAllowed = true, withEnter = false)
        )
        assertEquals(
            VoiceCapsuleCommitAction.SEND_TEXT_AND_ENTER,
            decideVoiceCapsuleCommit("你好世界", inputAllowed = true, withEnter = true)
        )
    }
}
