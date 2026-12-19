package app.vela.android.input

import android.content.Context
import android.graphics.Rect
import android.text.Editable
import android.text.InputType
import android.text.Selection
import android.text.SpannableStringBuilder
import android.view.KeyEvent
import android.view.View
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputMethodManager

internal enum class SentinelDeleteDecision {
    DELEGATE_COMPOSING,
    BACKSPACE_AND_RESET,
    NO_OP
}

internal enum class VoiceCapsuleCommitAction {
    NO_OP_EMPTY,
    BLOCKED_DISCONNECTED,
    SEND_TEXT,
    SEND_TEXT_AND_ENTER
}

/**
 * Pure policy gating voice preview capsule submission so empty text never sends a bogus
 * commit and disconnected/frame-recovering states keep the user's draft intact.
 */
internal fun decideVoiceCapsuleCommit(
    text: String,
    inputAllowed: Boolean,
    withEnter: Boolean
): VoiceCapsuleCommitAction = when {
    text.isEmpty() -> VoiceCapsuleCommitAction.NO_OP_EMPTY
    !inputAllowed -> VoiceCapsuleCommitAction.BLOCKED_DISCONNECTED
    withEnter -> VoiceCapsuleCommitAction.SEND_TEXT_AND_ENTER
    else -> VoiceCapsuleCommitAction.SEND_TEXT
}

/**
 * Pure Kotlin state machine for SentinelInputConnection so composing, commit,
 * accidental focus-loss cancellation (never leaking raw uncommitted Pinyin!),
 * deleteSurroundingText, and deleteSurroundingTextInCodePoints transitions are
 * directly unit-testable on the JVM without Android framework dependencies.
 */
internal class SentinelImeState(
    private val onComposingChanged: (String) -> Unit,
    private val onCommitText: (String) -> Unit,
    private val onBackspace: (count: Int) -> Unit,
    private val onEnter: () -> Unit,
    private val onResetBuffer: () -> Unit,
    private val onAfterCommitBuffer: (committedLength: Int) -> Unit = { onResetBuffer() },
    private val onAfterBackspaceBuffer: (deletedCount: Int) -> Unit = { onResetBuffer() }
) {
    var currentComposing: String = ""
        private set

    /**
     * Handles setComposingText(text, ...). Returns true when composing was cleared to empty
     * so the InputConnection can immediately ensure the sentinel buffer stays armed.
     */
    fun onSetComposingText(text: String): Boolean {
        currentComposing = text
        onComposingChanged(text)
        return text.isEmpty()
    }

    fun onCommitTextInput(text: String) {
        val bufferAdvanceLength = when {
            text.isEmpty() -> 0
            text == "\n" -> {
                onEnter()
                1
            }
            // Never leak synthetic sentinel ZWSPs back to the remote host if an IME scrub-undo
            // attempts to re-insert a deleted sentinel character. (ZWJ \u200D is untouched.)
            text.all { it == VelaImeProxyView.SENTINEL_CHAR } -> 0
            else -> {
                onCommitText(text)
                text.length
            }
        }
        clearComposingAfterBufferOp { onAfterCommitBuffer(bufferAdvanceLength) }
    }

    /**
     * Explicitly finishes composing. When [allowCommit] is `false` (e.g. accidental focus loss,
     * keyboard dismissal, or InputConnection close), uncommitted raw Pinyin is discarded cleanly
     * instead of leaking into the remote terminal or editor.
     */
    fun onFinishComposing(allowCommit: Boolean = true) {
        val pending = currentComposing
        if (allowCommit && pending.isNotEmpty()) {
            onCommitText(pending)
            clearComposingAfterBufferOp { onAfterCommitBuffer(pending.length) }
        } else {
            reset()
        }
    }

    /**
     * Discards any uncommitted composing text without emitting `onCommitText`.
     */
    fun onCancelComposing() {
        reset()
    }

    fun decideDeleteSurrounding(beforeLength: Int): SentinelDeleteDecision {
        if (currentComposing.isNotEmpty()) {
            return SentinelDeleteDecision.DELEGATE_COMPOSING
        }
        if (beforeLength > 0) {
            onBackspace(beforeLength)
            clearComposingAfterBufferOp { onAfterBackspaceBuffer(beforeLength) }
            return SentinelDeleteDecision.BACKSPACE_AND_RESET
        }
        return SentinelDeleteDecision.NO_OP
    }

    fun onComposingSynced(updatedComposing: String) {
        if (updatedComposing != currentComposing) {
            currentComposing = updatedComposing
            onComposingChanged(updatedComposing)
        }
        if (updatedComposing.isEmpty()) {
            reset()
        }
    }

    fun onDelKeyDown(): Boolean {
        if (currentComposing.isEmpty()) {
            onBackspace(1)
            clearComposingAfterBufferOp { onAfterBackspaceBuffer(1) }
            return true
        }
        return false
    }

    fun onEnterKeyDown() {
        if (currentComposing.isNotEmpty()) {
            onFinishComposing(allowCommit = true)
        }
        onEnter()
        clearComposingAfterBufferOp { onAfterCommitBuffer(1) }
    }

    fun reset() {
        clearComposingAfterBufferOp(onResetBuffer)
    }

    private inline fun clearComposingAfterBufferOp(bufferOp: () -> Unit) {
        bufferOp()
        if (currentComposing.isNotEmpty()) {
            currentComposing = ""
            onComposingChanged("")
        }
    }
}

/**
 * Sentinel-Buffered Native InputConnection specifically engineered for 100% compatibility
 * with Chinese Android IMEs (WeType/微信输入法, Sogou, Baidu, vivo Jovi, Gboard, Fcitx5):
 *
 * 1) Never uses TYPE_NULL (which breaks Pinyin composing on OEM IMEs).
 * 2) Keeps a 2-char invisible sentinel buffer so `deleteSurroundingText`,
 *    `deleteSurroundingTextInCodePoints` (Emoji/CJK backspace), & empty-state Backspace
 *    always trigger cleanly without swallowing or double-committing characters.
 * 3) Streams live composing text locally at 120Hz to a preview pill above the keyboard,
 *    then dispatches clean UTF-8 `onCommitText` over QUIC to Mac's 3-tier Unicode pipeline.
 * 4) Discards raw uncommitted Pinyin on accidental focus loss / window blur / keyboard hide
 *    so stray Pinyin letters are never leaked into a remote terminal or code editor.
 */
class VelaImeProxyView(
    context: Context,
    private val onComposingChanged: (String) -> Unit,
    private val onCommitText: (String) -> Unit,
    private val onBackspace: (count: Int) -> Unit,
    private val onEnter: () -> Unit
) : View(context) {

    private var activeConnection: SentinelInputConnection? = null
    @Volatile
    private var suppressFinishCommit: Boolean = false
    internal var selectionUpdateObserverForTest: ((Int, Int, Int, Int) -> Unit)? = null

    init {
        isFocusable = true
        isFocusableInTouchMode = true
    }

    fun isComposing(): Boolean = activeConnection?.isComposing() == true

    fun showKeyboard() {
        suppressFinishCommit = false
        requestFocus()
        post {
            val imm = context.getSystemService(Context.INPUT_METHOD_SERVICE) as InputMethodManager
            imm.showSoftInput(this, InputMethodManager.SHOW_IMPLICIT)
        }
    }

    fun hideKeyboard() {
        suppressFinishCommit = true
        activeConnection?.discardComposing()
        clearFocus()
        val imm = context.getSystemService(Context.INPUT_METHOD_SERVICE) as InputMethodManager
        imm.hideSoftInputFromWindow(windowToken, 0)
    }

    fun discardUncommittedComposing() {
        suppressFinishCommit = true
        activeConnection?.discardComposing()
    }

    override fun onFocusChanged(gainFocus: Boolean, direction: Int, previouslyFocusedRect: Rect?) {
        if (!gainFocus) {
            suppressFinishCommit = true
            activeConnection?.discardComposing()
        } else {
            suppressFinishCommit = false
        }
        super.onFocusChanged(gainFocus, direction, previouslyFocusedRect)
    }

    override fun onWindowFocusChanged(hasWindowFocus: Boolean) {
        if (!hasWindowFocus) {
            suppressFinishCommit = true
            activeConnection?.discardComposing()
        } else if (hasFocus()) {
            suppressFinishCommit = false
        }
        super.onWindowFocusChanged(hasWindowFocus)
    }

    override fun onDetachedFromWindow() {
        suppressFinishCommit = true
        activeConnection?.discardComposing()
        activeConnection = null
        super.onDetachedFromWindow()
    }

    override fun onCheckIsTextEditor(): Boolean = true

    override fun onCreateInputConnection(outAttrs: EditorInfo): InputConnection {
        suppressFinishCommit = false
        outAttrs.inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE
        outAttrs.imeOptions = EditorInfo.IME_FLAG_NO_EXTRACT_UI or EditorInfo.IME_ACTION_NONE
        outAttrs.initialSelStart = SENTINEL_DEFAULT_LENGTH
        outAttrs.initialSelEnd = SENTINEL_DEFAULT_LENGTH
        return SentinelInputConnection(this).also { activeConnection = it }
    }

    private inner class SentinelInputConnection(targetView: View) : BaseInputConnection(targetView, true) {
        private val buffer = SpannableStringBuilder(sentinelOf(SENTINEL_DEFAULT_LENGTH))
        private var batchEditDepth: Int = 0
        private var pendingSelectionNotify: Boolean = false
        private var lastReportedSelStart: Int = SENTINEL_DEFAULT_LENGTH
        private var lastReportedSelEnd: Int = SENTINEL_DEFAULT_LENGTH
        private var lastReportedCompStart: Int = -1
        private var lastReportedCompEnd: Int = -1

        private val state = SentinelImeState(
            onComposingChanged = onComposingChanged,
            onCommitText = onCommitText,
            onBackspace = onBackspace,
            onEnter = onEnter,
            onResetBuffer = ::discardComposingAndEnsureSentinel,
            onAfterCommitBuffer = ::advanceBufferForCommit,
            onAfterBackspaceBuffer = ::consumeSentinelBeforeCursor
        )

        init {
            Selection.setSelection(buffer, SENTINEL_DEFAULT_LENGTH)
        }

        fun isComposing(): Boolean = state.currentComposing.isNotEmpty()

        fun discardComposing() {
            state.onCancelComposing()
        }

        override fun getEditable(): Editable = buffer

        private fun notifySelectionChanged() {
            if (batchEditDepth > 0) {
                pendingSelectionNotify = true
                return
            }
            val selStart = Selection.getSelectionStart(buffer).coerceIn(0, buffer.length)
            val selEnd = Selection.getSelectionEnd(buffer).coerceIn(0, buffer.length)
            val compStart = getComposingSpanStart(buffer)
            val compEnd = getComposingSpanEnd(buffer)
            if (selStart == lastReportedSelStart &&
                selEnd == lastReportedSelEnd &&
                compStart == lastReportedCompStart &&
                compEnd == lastReportedCompEnd
            ) {
                return
            }
            lastReportedSelStart = selStart
            lastReportedSelEnd = selEnd
            lastReportedCompStart = compStart
            lastReportedCompEnd = compEnd
            selectionUpdateObserverForTest?.invoke(selStart, selEnd, compStart, compEnd)
            val imm = context.getSystemService(Context.INPUT_METHOD_SERVICE) as? InputMethodManager
            imm?.updateSelection(this@VelaImeProxyView, selStart, selEnd, compStart, compEnd)
        }

        private fun refillBufferAvoiding(prevSel: Int) {
            val refillLen = refillLengthAvoiding(prevSel)
            removeComposingSpans(buffer)
            buffer.replace(0, buffer.length, sentinelOf(refillLen))
            Selection.setSelection(buffer, refillLen)
        }

        /**
         * Discards any active composing span without disturbing surrounding rolling sentinel
         * length unless the buffer would become empty or exceed [SENTINEL_MAX_LENGTH].
         */
        private fun discardComposingAndEnsureSentinel() {
            val prevSel = Selection.getSelectionEnd(buffer).coerceIn(0, buffer.length)
            val compStart = getComposingSpanStart(buffer)
            val compEnd = getComposingSpanEnd(buffer)
            removeComposingSpans(buffer)
            if (compStart >= 0 && compEnd > compStart && compEnd <= buffer.length) {
                buffer.delete(compStart, compEnd)
                Selection.setSelection(buffer, compStart.coerceIn(0, buffer.length))
            }
            if (buffer.length < SENTINEL_MIN_LENGTH || buffer.length > SENTINEL_MAX_LENGTH) {
                refillBufferAvoiding(prevSel)
            } else {
                val sel = Selection.getSelectionEnd(buffer).coerceIn(0, buffer.length)
                Selection.setSelection(buffer, sel)
            }
            notifySelectionChanged()
        }

        /**
         * Advances the rolling sentinel buffer by [committedLength] UTF-16 code units (replacing
         * any active composing/selection range) and emits `imm.updateSelection(...)`, matching
         * standard Android `EditText` selection-echo semantics for voice/candidate commits.
         */
        private fun advanceBufferForCommit(committedLength: Int) {
            val prevSel = Selection.getSelectionEnd(buffer).coerceIn(0, buffer.length)
            val compStart = getComposingSpanStart(buffer)
            val compEnd = getComposingSpanEnd(buffer)
            val selStart = Selection.getSelectionStart(buffer).coerceIn(0, buffer.length)
            val selEnd = Selection.getSelectionEnd(buffer).coerceIn(0, buffer.length)
            val replaceStart = if (compStart >= 0 && compEnd >= compStart && compEnd <= buffer.length) {
                compStart
            } else {
                minOf(selStart, selEnd)
            }
            val replaceEnd = if (compStart >= 0 && compEnd >= compStart && compEnd <= buffer.length) {
                compEnd
            } else {
                maxOf(selStart, selEnd)
            }
            removeComposingSpans(buffer)
            val advance = committedLength.coerceAtLeast(0)
            val targetLen = replaceStart + advance + (buffer.length - replaceEnd)
            if (targetLen in SENTINEL_MIN_LENGTH..SENTINEL_MAX_LENGTH) {
                buffer.replace(replaceStart, replaceEnd, sentinelOf(advance))
                val newCaret = (replaceStart + advance).coerceIn(0, buffer.length)
                Selection.setSelection(buffer, newCaret)
            } else {
                refillBufferAvoiding(prevSel)
            }
            notifySelectionChanged()
        }

        /**
         * Shrinks the rolling sentinel buffer by [deletedCount] UTF-16 code units on Backspace
         * (`KEYCODE_DEL` or `deleteSurroundingText*`) and reports the moved selection via
         * `imm.updateSelection(...)` so editor-delegating IMEs (e.g. Metasequoia MSIME, Gboard,
         * Fcitx5) receive immediate confirmation instead of firing a 500ms fallback second delete.
         */
        private fun consumeSentinelBeforeCursor(deletedCount: Int) {
            val prevSel = Selection.getSelectionEnd(buffer).coerceIn(0, buffer.length)
            removeComposingSpans(buffer)
            val deleteCount = deletedCount.coerceAtLeast(1)
            val selStart = Selection.getSelectionStart(buffer).coerceIn(0, buffer.length)
            val selEnd = Selection.getSelectionEnd(buffer).coerceIn(0, buffer.length)
            val caret = minOf(selStart, selEnd)
            val tailLen = buffer.length - maxOf(selStart, selEnd)
            val remaining = (caret - deleteCount) + tailLen
            if (caret >= deleteCount && remaining in SENTINEL_MIN_LENGTH..SENTINEL_MAX_LENGTH) {
                buffer.delete(caret - deleteCount, maxOf(selStart, selEnd))
                val newCaret = (caret - deleteCount).coerceIn(0, buffer.length)
                Selection.setSelection(buffer, newCaret)
            } else {
                refillBufferAvoiding(prevSel)
            }
            notifySelectionChanged()
        }

        private fun syncComposingFromBuffer() {
            val start = getComposingSpanStart(buffer)
            val end = getComposingSpanEnd(buffer)
            val updated = if (start >= 0 && end > start && end <= buffer.length) {
                buffer.subSequence(start, end).toString()
            } else {
                ""
            }
            state.onComposingSynced(updated)
            notifySelectionChanged()
        }

        override fun beginBatchEdit(): Boolean {
            batchEditDepth++
            return true
        }

        override fun endBatchEdit(): Boolean {
            if (batchEditDepth > 0) {
                batchEditDepth--
            }
            if (batchEditDepth == 0 && pendingSelectionNotify) {
                pendingSelectionNotify = false
                notifySelectionChanged()
            }
            return batchEditDepth > 0
        }

        override fun setSelection(start: Int, end: Int): Boolean {
            val handled = super.setSelection(start, end)
            notifySelectionChanged()
            return handled
        }

        override fun setComposingText(text: CharSequence?, newCursorPosition: Int): Boolean {
            suppressFinishCommit = false
            val s = text?.toString().orEmpty()
            val cleared = state.onSetComposingText(s)
            val handled = super.setComposingText(text, newCursorPosition)
            if (cleared) {
                discardComposingAndEnsureSentinel()
            } else {
                notifySelectionChanged()
            }
            return handled
        }

        override fun commitText(text: CharSequence?, newCursorPosition: Int): Boolean {
            suppressFinishCommit = false
            state.onCommitTextInput(text?.toString().orEmpty())
            return true
        }

        override fun finishComposingText(): Boolean {
            val allowCommit = !suppressFinishCommit && hasFocus() && hasWindowFocus()
            state.onFinishComposing(allowCommit = allowCommit)
            return true
        }

        override fun closeConnection() {
            state.onCancelComposing()
            super.closeConnection()
        }

        override fun deleteSurroundingText(beforeLength: Int, afterLength: Int): Boolean {
            return when (state.decideDeleteSurrounding(beforeLength)) {
                SentinelDeleteDecision.DELEGATE_COMPOSING -> {
                    val handled = super.deleteSurroundingText(beforeLength, afterLength)
                    syncComposingFromBuffer()
                    handled
                }
                SentinelDeleteDecision.BACKSPACE_AND_RESET,
                SentinelDeleteDecision.NO_OP -> true
            }
        }

        override fun deleteSurroundingTextInCodePoints(beforeLength: Int, afterLength: Int): Boolean {
            return when (state.decideDeleteSurrounding(beforeLength)) {
                SentinelDeleteDecision.DELEGATE_COMPOSING -> {
                    val handled = super.deleteSurroundingTextInCodePoints(beforeLength, afterLength)
                    syncComposingFromBuffer()
                    handled
                }
                SentinelDeleteDecision.BACKSPACE_AND_RESET,
                SentinelDeleteDecision.NO_OP -> true
            }
        }

        override fun sendKeyEvent(event: KeyEvent): Boolean {
            when (event.keyCode) {
                KeyEvent.KEYCODE_DEL -> {
                    if (event.action == KeyEvent.ACTION_DOWN) {
                        if (state.onDelKeyDown()) {
                            return true
                        }
                        val handled = super.sendKeyEvent(event)
                        syncComposingFromBuffer()
                        return handled
                    }
                    if (event.action == KeyEvent.ACTION_UP && state.currentComposing.isEmpty()) {
                        return true
                    }
                }
                KeyEvent.KEYCODE_ENTER -> {
                    if (event.action == KeyEvent.ACTION_DOWN) {
                        state.onEnterKeyDown()
                        return true
                    }
                    if (event.action == KeyEvent.ACTION_UP) {
                        return true
                    }
                }
            }
            return super.sendKeyEvent(event)
        }
    }

    companion object {
        // Rolling zero-width-space sentinel pool gives OEM IMEs a non-empty cursor context for
        // Backspace while allowing genuine cursor decrement + `imm.updateSelection(...)` echo
        // confirmations on `KEYCODE_DEL` and `commitText`.
        internal const val SENTINEL_CHAR: Char = '\u200B'
        internal const val SENTINEL_DEFAULT_LENGTH: Int = 16
        internal const val SENTINEL_MIN_LENGTH: Int = 1
        internal const val SENTINEL_MAX_LENGTH: Int = 256

        internal fun sentinelOf(length: Int): String =
            if (length <= 0) "" else SENTINEL_CHAR.toString().repeat(length)

        internal fun refillLengthAvoiding(prevSel: Int): Int =
            if (prevSel == SENTINEL_DEFAULT_LENGTH) SENTINEL_DEFAULT_LENGTH + 1 else SENTINEL_DEFAULT_LENGTH
    }
}
