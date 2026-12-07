package app.vela.android.input

import android.content.Context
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

/**
 * Pure Kotlin state machine for SentinelInputConnection so composing, commit,
 * deleteSurroundingText, and deleteSurroundingTextInCodePoints transitions are
 * directly unit-testable on the JVM without Android framework dependencies.
 */
internal class SentinelImeState(
    private val onComposingChanged: (String) -> Unit,
    private val onCommitText: (String) -> Unit,
    private val onBackspace: (count: Int) -> Unit,
    private val onEnter: () -> Unit,
    private val onResetBuffer: () -> Unit
) {
    var currentComposing: String = ""
        private set

    /**
     * Handles setComposingText(text, ...). Returns true when composing was cleared to empty
     * so the InputConnection can immediately re-arm the sentinel buffer.
     */
    fun onSetComposingText(text: String): Boolean {
        currentComposing = text
        onComposingChanged(text)
        return text.isEmpty()
    }

    fun onCommitTextInput(text: String) {
        if (text.isNotEmpty()) {
            if (text == "\n") {
                onEnter()
            } else {
                onCommitText(text)
            }
        }
        reset()
    }

    fun onFinishComposing() {
        val pending = currentComposing
        if (pending.isNotEmpty()) {
            onCommitText(pending)
        }
        reset()
    }

    fun decideDeleteSurrounding(beforeLength: Int): SentinelDeleteDecision {
        if (currentComposing.isNotEmpty()) {
            return SentinelDeleteDecision.DELEGATE_COMPOSING
        }
        if (beforeLength > 0) {
            onBackspace(beforeLength)
            reset()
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
            return true
        }
        return false
    }

    fun onEnterKeyDown() {
        if (currentComposing.isNotEmpty()) {
            onFinishComposing()
        }
        onEnter()
    }

    fun reset() {
        onResetBuffer()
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
 */
class VelaImeProxyView(
    context: Context,
    private val onComposingChanged: (String) -> Unit,
    private val onCommitText: (String) -> Unit,
    private val onBackspace: (count: Int) -> Unit,
    private val onEnter: () -> Unit
) : View(context) {

    init {
        isFocusable = true
        isFocusableInTouchMode = true
    }

    fun showKeyboard() {
        requestFocus()
        post {
            val imm = context.getSystemService(Context.INPUT_METHOD_SERVICE) as InputMethodManager
            imm.showSoftInput(this, InputMethodManager.SHOW_IMPLICIT)
        }
    }

    fun hideKeyboard() {
        val imm = context.getSystemService(Context.INPUT_METHOD_SERVICE) as InputMethodManager
        imm.hideSoftInputFromWindow(windowToken, 0)
    }

    override fun onCheckIsTextEditor(): Boolean = true

    override fun onCreateInputConnection(outAttrs: EditorInfo): InputConnection {
        outAttrs.inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE
        outAttrs.imeOptions = EditorInfo.IME_FLAG_NO_EXTRACT_UI or EditorInfo.IME_ACTION_NONE
        outAttrs.initialSelStart = SENTINEL.length
        outAttrs.initialSelEnd = SENTINEL.length
        return SentinelInputConnection(this)
    }

    private inner class SentinelInputConnection(targetView: View) : BaseInputConnection(targetView, true) {
        private val buffer = SpannableStringBuilder(SENTINEL)
        private val state = SentinelImeState(
            onComposingChanged = onComposingChanged,
            onCommitText = onCommitText,
            onBackspace = onBackspace,
            onEnter = onEnter,
            onResetBuffer = ::resetBuffer
        )

        init {
            Selection.setSelection(buffer, SENTINEL.length)
        }

        override fun getEditable(): Editable = buffer

        private fun resetBuffer() {
            removeComposingSpans(buffer)
            buffer.replace(0, buffer.length, SENTINEL)
            Selection.setSelection(buffer, SENTINEL.length)
        }

        private fun resetSentinel() {
            state.reset()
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
        }

        override fun setComposingText(text: CharSequence?, newCursorPosition: Int): Boolean {
            val s = text?.toString().orEmpty()
            val cleared = state.onSetComposingText(s)
            val handled = super.setComposingText(text, newCursorPosition)
            if (cleared) {
                resetBuffer()
            }
            return handled
        }

        override fun commitText(text: CharSequence?, newCursorPosition: Int): Boolean {
            state.onCommitTextInput(text?.toString().orEmpty())
            return true
        }

        override fun finishComposingText(): Boolean {
            state.onFinishComposing()
            return true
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
            if (event.action == KeyEvent.ACTION_DOWN) {
                when (event.keyCode) {
                    KeyEvent.KEYCODE_DEL -> {
                        if (state.onDelKeyDown()) {
                            return true
                        }
                        val handled = super.sendKeyEvent(event)
                        syncComposingFromBuffer()
                        return handled
                    }
                    KeyEvent.KEYCODE_ENTER -> {
                        state.onEnterKeyDown()
                        return true
                    }
                }
            }
            return super.sendKeyEvent(event)
        }
    }

    companion object {
        // Two zero-width spaces give OEM IMEs a non-empty cursor context for reliable Backspace.
        private const val SENTINEL = "\u200B\u200B"
    }
}
