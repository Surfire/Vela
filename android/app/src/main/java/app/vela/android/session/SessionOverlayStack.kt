package app.vela.android.session

/**
 * 2-level task-oriented navigation pages inside the Session Control Center sheet.
 */
enum class ControlCenterSubPage(val title: String) {
    ROOT("控制中心"),
    COMPUTERS_AND_DISPLAYS("电脑与屏幕"),
    DISPLAY_AND_AUDIO("显示与声音"),
    INPUT_AND_GESTURES("输入与手势"),
    CONNECTION_AND_DIAGNOSTICS("连接与诊断")
}

/**
 * Mutually exclusive top transient card slots (L3/L4) so incoming file offers, focus-borrow
 * prompts, and AX inspect cards never physically overlap at hardcoded 48–56dp offsets.
 */
enum class TopOverlaySlotKind {
    NONE,
    INCOMING_FILE_OFFER,
    FOCUS_BORROW_NOTICE,
    AX_INSPECT_CARD
}

object SessionOverlayStack {
    /**
     * Resolves the single active top transient overlay card by strict priority:
     * 1. [TopOverlaySlotKind.INCOMING_FILE_OFFER] (explicit user consent)
     * 2. [TopOverlaySlotKind.FOCUS_BORROW_NOTICE] (HID arbitration prompt)
     * 3. [TopOverlaySlotKind.AX_INSPECT_CARD] (developer/semantic inspection card)
     */
    fun resolveActiveTopOverlaySlot(
        hasIncomingFileOffer: Boolean,
        hasFocusNotice: Boolean,
        hasAxInspect: Boolean
    ): TopOverlaySlotKind = when {
        hasIncomingFileOffer -> TopOverlaySlotKind.INCOMING_FILE_OFFER
        hasFocusNotice -> TopOverlaySlotKind.FOCUS_BORROW_NOTICE
        hasAxInspect -> TopOverlaySlotKind.AX_INSPECT_CARD
        else -> TopOverlaySlotKind.NONE
    }

    /**
     * Computes top offset (dp) for the single active top card so it sits cleanly beneath any
     * status/ambient/unlock/gamepad pill without colliding.
     */
    fun resolveTopTransientCardOffsetDp(
        topStatusInsetDp: Int,
        hasTopBannerVisible: Boolean
    ): Int = topStatusInsetDp + if (hasTopBannerVisible) 44 else 6
}

/**
 * Generation-guarded Voice ASR draft state machine.
 *
 * Guarantees two invariants:
 * 1. Once the user manually edits the preview capsule (`onUserEditedDraft`), late partial/final
 *    Android `SpeechRecognizer` callbacks MUST NEVER clobber their edits.
 * 2. Once the user cancels or commits (`onCancelledOrCommitted`), late ASR callbacks from that
 *    prior session MUST NEVER resurrect a closed voice capsule.
 */
class VoiceDraftGuard {
    var generation: Long = 0L
        private set
    var isSessionActive: Boolean = false
        private set
    var userEditedDraft: Boolean = false
        private set

    fun beginListeningSession(): Long {
        generation += 1L
        isSessionActive = true
        userEditedDraft = false
        return generation
    }

    fun openManualDraft(): Long {
        generation += 1L
        isSessionActive = true
        userEditedDraft = true
        return generation
    }

    fun onUserEditedDraft() {
        if (isSessionActive) {
            userEditedDraft = true
        }
    }

    fun onCancelledOrCommitted() {
        generation += 1L
        isSessionActive = false
        userEditedDraft = false
    }

    fun shouldAcceptAsrCallback(callbackGeneration: Long): Boolean =
        isSessionActive && callbackGeneration == generation && !userEditedDraft
}

/**
 * Honest end-state confirmation tracker for "归位所有窗口" (`ReturnAllWindows`).
 * Never claims success on packet send; waits for host `WindowListResponse` confirming zero
 * pulled windows remain on the active virtual/target screen.
 */
class ReturnAllWindowsConfirmationTracker {
    enum class Outcome {
        NONE,
        CONFIRMED_ALL_RETURNED,
        STILL_PENDING,
        TIMED_OUT_PARTIAL
    }

    var pendingGeneration: Long = 0L
        private set
    var isPending: Boolean = false
        private set
    var isVirtualDisplayContext: Boolean = true
        private set

    fun beginRequest(isVirtualDisplay: Boolean): Long {
        pendingGeneration += 1L
        isPending = true
        isVirtualDisplayContext = isVirtualDisplay
        return pendingGeneration
    }

    fun onWindowListReceived(hasAnyPulledWindows: Boolean): Outcome {
        if (!isPending) return Outcome.NONE
        return if (!hasAnyPulledWindows) {
            isPending = false
            Outcome.CONFIRMED_ALL_RETURNED
        } else {
            Outcome.STILL_PENDING
        }
    }

    fun onTimeout(generation: Long): Outcome {
        if (!isPending || generation != pendingGeneration) return Outcome.NONE
        isPending = false
        return Outcome.TIMED_OUT_PARTIAL
    }

    fun reset() {
        pendingGeneration += 1L
        isPending = false
    }
}

/**
 * Honest delivery tracker for `RefreshRateControl` requests.
 * Uses ordered QUIC control stream fencing (`Pong` for a post-request `Ping` or `DisplayChanged`)
 * so UI reports `"已请求切换刷新率…"` on send, `"主机已收到 …Hz 请求"` once the host processes
 * up to the fence, and `"主机未响应刷新率请求，仍保持当前刷新率"` on timeout.
 */
class RefreshRateConfirmationTracker {
    data class Confirmed(val targetHz: Int)

    private var pendingTargetHz: Int? = null
    private var fencePingTsUs: Long = 0L
    private var requestGeneration: Long = 0L

    val hasPendingRequest: Boolean
        get() = pendingTargetHz != null

    fun beginRequest(targetHz: Int, fencePingTsUs: Long): Long {
        requestGeneration += 1L
        pendingTargetHz = targetHz
        this.fencePingTsUs = fencePingTsUs
        return requestGeneration
    }

    fun onPongReceived(pongTsUs: Long): Confirmed? {
        val target = pendingTargetHz ?: return null
        if (fencePingTsUs <= 0L || pongTsUs >= fencePingTsUs) {
            pendingTargetHz = null
            fencePingTsUs = 0L
            return Confirmed(target)
        }
        return null
    }

    fun onDisplayChanged(): Confirmed? {
        val target = pendingTargetHz ?: return null
        pendingTargetHz = null
        fencePingTsUs = 0L
        return Confirmed(target)
    }

    fun onTimeout(generation: Long): Boolean {
        if (pendingTargetHz == null || generation != requestGeneration) return false
        pendingTargetHz = null
        fencePingTsUs = 0L
        return true
    }

    fun reset() {
        requestGeneration += 1L
        pendingTargetHz = null
        fencePingTsUs = 0L
    }
}
