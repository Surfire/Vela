package app.vela.android.session

/**
 * Process-wide single-owner fence guaranteeing at most ONE active `SessionActivity` instance
 * owns QUIC connections and `VelaSessionService` at any time.
 *
 * Prevents an infinite 1-second ping-pong reconnect duel when a second `SessionActivity` is
 * launched while an older instance is still alive in the back stack (for example via OEM
 * launcher quirks, split-screen, or an external `MainActivity` task stack):
 * 1. Claiming ownership synchronously invokes the prior instance's [onSuperseded] teardown
 *    callback so it marks intentional disconnect, cancels all reconnect timers, enqueues
 *    immediate native socket closure on `sessionTeardownExecutor`, and calls `finish()`.
 * 2. Because the new instance's `SessionConnectGate.awaitTeardownAndShouldDial` drains
 *    `sessionTeardownExecutor` before dialing, the old QUIC session is guaranteed closed
 *    before the new one connects.
 * 3. When the superseded old instance's delayed `onDestroy()` eventually runs,
 *    [releaseIfOwner] returns `false` so it NEVER tears down the new instance's
 *    `VelaSessionService` foreground notification.
 */
internal class ActiveSessionOwnership {
    private data class OwnerEntry(
        val token: Long,
        val onSuperseded: () -> Unit
    )

    private val lock = Any()
    private var nextToken: Long = 0L
    private var current: OwnerEntry? = null

    fun claim(onSuperseded: () -> Unit): Long {
        val previous: OwnerEntry?
        val token: Long
        synchronized(lock) {
            previous = current
            token = ++nextToken
            current = OwnerEntry(token = token, onSuperseded = onSuperseded)
        }
        previous?.onSuperseded?.invoke()
        return token
    }

    fun isOwner(token: Long): Boolean = synchronized(lock) {
        token > 0L && current?.token == token
    }

    fun releaseIfOwner(token: Long): Boolean = synchronized(lock) {
        if (token > 0L && current?.token == token) {
            current = null
            true
        } else {
            false
        }
    }

    internal fun clearForTest() {
        synchronized(lock) {
            current = null
        }
    }

    companion object {
        val default = ActiveSessionOwnership()
    }
}

internal enum class SessionNewIntentAction {
    IGNORE_RESUME_ONLY,
    KEEP_ACTIVE_HOST,
    RECONNECT_ACTIVE_HOST,
    SWITCH_EXISTING_SLOT,
    OPEN_ADDITIONAL_SLOT
}

internal fun decideSessionNewIntentAction(
    hasExplicitTarget: Boolean,
    targetHostId: String,
    activeHostId: String?,
    activeIsLiveOrConnecting: Boolean,
    hasExistingSlot: Boolean
): SessionNewIntentAction {
    if (!hasExplicitTarget || targetHostId.isBlank()) {
        return SessionNewIntentAction.IGNORE_RESUME_ONLY
    }
    if (activeHostId == targetHostId) {
        return if (activeIsLiveOrConnecting) {
            SessionNewIntentAction.KEEP_ACTIVE_HOST
        } else {
            SessionNewIntentAction.RECONNECT_ACTIVE_HOST
        }
    }
    if (hasExistingSlot) {
        return SessionNewIntentAction.SWITCH_EXISTING_SLOT
    }
    return SessionNewIntentAction.OPEN_ADDITIONAL_SLOT
}
