package app.vela.android.session

import app.vela.android.input.MacModifiers
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class SessionInputOwnerAndOverlayStackTest {

    @Test
    fun inputOwnerPrioritizesOverlaysAndBlocksRemoteLeakForTapSwitcherVoiceLockAndExternal() {
        // Normal connected canvas owns remote keyboard, mouse, and gamepad
        val canvasInputs = SessionInputOwnerInputs(isRemoteCanvasAllowed = true)
        val canvasOwner = SessionInputOwnership.resolve(canvasInputs)
        assertEquals(SessionInputOwner.REMOTE_CANVAS, canvasOwner)
        assertTrue(canvasOwner.allowsRemoteHardwareKeyboard)
        assertTrue(canvasOwner.allowsRemoteHardwareMouse)
        assertTrue(canvasOwner.allowsRemoteHardwareGamepad)

        // Tap Quick Switcher MUST block remote keyboard/mouse/gamepad
        val tapSwitcherOwner = SessionInputOwnership.resolve(
            canvasInputs.copy(showTapQuickSwitcher = true)
        )
        assertEquals(SessionInputOwner.MODAL_PANEL, tapSwitcherOwner)
        assertFalse(tapSwitcherOwner.allowsRemoteHardwareKeyboard)
        assertFalse(tapSwitcherOwner.allowsRemoteHardwareMouse)
        assertFalse(tapSwitcherOwner.allowsRemoteHardwareGamepad)

        // Voice Preview Capsule -> LOCAL_EDIT (zero remote leak)
        val voiceOwner = SessionInputOwnership.resolve(
            canvasInputs.copy(hasVoiceCapsule = true, showTapQuickSwitcher = true)
        )
        assertEquals(SessionInputOwner.LOCAL_EDIT, voiceOwner)
        assertFalse(voiceOwner.allowsRemoteHardwareKeyboard)
        assertFalse(voiceOwner.allowsRemoteHardwareMouse)

        // External overlay hook (e.g. expanded Pro panel) outranks local edit & modal panels
        val externalOwner = SessionInputOwnership.resolve(
            canvasInputs.copy(externalOverlayCapturesInput = true, hasVoiceCapsule = true)
        )
        assertEquals(SessionInputOwner.EXTERNAL_OVERLAY, externalOwner)
        assertFalse(externalOwner.allowsRemoteHardwareKeyboard)
        assertFalse(externalOwner.allowsRemoteHardwareMouse)

        // Lock/Unlock outranks everything and allows RFB keyboard ONLY when rfbConnected == true
        val lockOwner = SessionInputOwnership.resolve(
            canvasInputs.copy(showRfbUnlockUi = true, externalOverlayCapturesInput = true)
        )
        assertEquals(SessionInputOwner.LOCK_UNLOCK, lockOwner)
        assertFalse(lockOwner.allowsRemoteHardwareKeyboard)
        assertFalse(lockOwner.allowsRfbLiveHardwareKeyboard(rfbConnected = false))
        assertTrue(lockOwner.allowsRfbLiveHardwareKeyboard(rfbConnected = true))

        // Virtual gamepad pauses remote mouse/keyboard while allowing hardware gamepad
        val vpadOwner = SessionInputOwnership.resolve(
            canvasInputs.copy(virtualGamepadVisible = true, virtualGamepadEditMode = false)
        )
        assertEquals(SessionInputOwner.VIRTUAL_GAMEPAD, vpadOwner)
        assertFalse(vpadOwner.allowsRemoteHardwareKeyboard)
        assertFalse(vpadOwner.allowsRemoteHardwareMouse)
        assertTrue(vpadOwner.allowsRemoteHardwareGamepad)

        // Incoming file offer & AX inspect capture modal ownership
        assertEquals(
            SessionInputOwner.MODAL_PANEL,
            SessionInputOwnership.resolve(canvasInputs.copy(hasPendingIncomingFileOffer = true))
        )
        assertEquals(
            SessionInputOwner.MODAL_PANEL,
            SessionInputOwnership.resolve(canvasInputs.copy(hasAxInspectSnapshot = true))
        )
    }

    @Test
    fun inputOwnerTrackerAtomicallyFlushesOnceWhenLeavingRemoteOwnership() {
        val tracker = SessionInputOwnerTracker(SessionInputOwner.BLOCKED)
        val transitions = mutableListOf<Pair<SessionInputOwner, SessionInputOwner>>()

        // Enter REMOTE_CANVAS: should not flush
        tracker.update(SessionInputOwnerInputs(isRemoteCanvasAllowed = true)) { prev, next ->
            transitions.add(prev to next)
        }
        assertEquals(SessionInputOwner.REMOTE_CANVAS, tracker.currentOwner)
        assertTrue(transitions.isEmpty())

        // Open Tap Quick Switcher -> transitions REMOTE_CANVAS -> MODAL_PANEL => flushes once!
        tracker.update(
            SessionInputOwnerInputs(isRemoteCanvasAllowed = true, showTapQuickSwitcher = true)
        ) { prev, next ->
            transitions.add(prev to next)
        }
        assertEquals(SessionInputOwner.MODAL_PANEL, tracker.currentOwner)
        assertEquals(listOf(SessionInputOwner.REMOTE_CANVAS to SessionInputOwner.MODAL_PANEL), transitions)

        // Escalate MODAL_PANEL -> LOCK_UNLOCK: already non-remote, must not double-flush
        tracker.update(
            SessionInputOwnerInputs(isRemoteCanvasAllowed = true, showTapQuickSwitcher = true, showRfbUnlockUi = true)
        ) { prev, next ->
            transitions.add(prev to next)
        }
        assertEquals(SessionInputOwner.LOCK_UNLOCK, tracker.currentOwner)
        assertEquals(1, transitions.size)
    }

    @Test
    fun voiceDraftGuardPreventsLateAsrCallbacksFromClobberingEditsOrResurrectingCancelledDraft() {
        val guard = VoiceDraftGuard()
        val gen1 = guard.beginListeningSession()
        assertTrue(guard.shouldAcceptAsrCallback(gen1))

        // User edits text manually -> late partial/final ASR callbacks for gen1 MUST be dropped
        guard.onUserEditedDraft()
        assertFalse(guard.shouldAcceptAsrCallback(gen1))

        // Start a fresh dictation session -> new generation accepted, old generation rejected
        val gen2 = guard.beginListeningSession()
        assertFalse(guard.shouldAcceptAsrCallback(gen1))
        assertTrue(guard.shouldAcceptAsrCallback(gen2))

        // User cancels or commits -> late callbacks MUST NOT resurrect the closed capsule
        guard.onCancelledOrCommitted()
        assertFalse(guard.isSessionActive)
        assertFalse(guard.shouldAcceptAsrCallback(gen2))

        // Manual fallback draft starts edited so no ASR callback can overwrite it
        val gen3 = guard.openManualDraft()
        assertTrue(guard.isSessionActive)
        assertFalse(guard.shouldAcceptAsrCallback(gen3))
    }

    @Test
    fun topOverlaySlotPriorityPreventsFileOfferFocusBorrowAndAxCardOverlap() {
        assertEquals(
            TopOverlaySlotKind.INCOMING_FILE_OFFER,
            SessionOverlayStack.resolveActiveTopOverlaySlot(
                hasIncomingFileOffer = true,
                hasFocusNotice = true,
                hasAxInspect = true
            )
        )
        assertEquals(
            TopOverlaySlotKind.FOCUS_BORROW_NOTICE,
            SessionOverlayStack.resolveActiveTopOverlaySlot(
                hasIncomingFileOffer = false,
                hasFocusNotice = true,
                hasAxInspect = true
            )
        )
        assertEquals(
            TopOverlaySlotKind.AX_INSPECT_CARD,
            SessionOverlayStack.resolveActiveTopOverlaySlot(
                hasIncomingFileOffer = false,
                hasFocusNotice = false,
                hasAxInspect = true
            )
        )
        assertEquals(
            TopOverlaySlotKind.NONE,
            SessionOverlayStack.resolveActiveTopOverlaySlot(
                hasIncomingFileOffer = false,
                hasFocusNotice = false,
                hasAxInspect = false
            )
        )
        assertEquals(54, SessionOverlayStack.resolveTopTransientCardOffsetDp(10, hasTopBannerVisible = true))
        assertEquals(16, SessionOverlayStack.resolveTopTransientCardOffsetDp(10, hasTopBannerVisible = false))
    }

    @Test
    fun honestEndStateConfirmTrackersRequireHostConfirmation() {
        // 1. ReturnAllWindows tracker waits for host WindowListResponse confirming 0 pulled windows
        val returnTracker = ReturnAllWindowsConfirmationTracker()
        val gen1 = returnTracker.beginRequest(isVirtualDisplay = true)
        assertTrue(returnTracker.isPending)
        assertEquals(
            ReturnAllWindowsConfirmationTracker.Outcome.STILL_PENDING,
            returnTracker.onWindowListReceived(hasAnyPulledWindows = true)
        )
        assertTrue(returnTracker.isPending)
        assertEquals(
            ReturnAllWindowsConfirmationTracker.Outcome.CONFIRMED_ALL_RETURNED,
            returnTracker.onWindowListReceived(hasAnyPulledWindows = false)
        )
        assertFalse(returnTracker.isPending)
        assertEquals(ReturnAllWindowsConfirmationTracker.Outcome.NONE, returnTracker.onTimeout(gen1))

        // Timeout reports partial when host never cleared pulled windows
        val gen2 = returnTracker.beginRequest(isVirtualDisplay = false)
        assertEquals(
            ReturnAllWindowsConfirmationTracker.Outcome.TIMED_OUT_PARTIAL,
            returnTracker.onTimeout(gen2)
        )
        assertFalse(returnTracker.isPending)

        // 2. RefreshRate tracker ignores older Pong and confirms only after fence Pong or DisplayChanged
        val hzTracker = RefreshRateConfirmationTracker()
        hzTracker.beginRequest(targetHz = 120, fencePingTsUs = 5_000L)
        assertNull(hzTracker.onPongReceived(pongTsUs = 4_999L))
        val confirmed = hzTracker.onPongReceived(pongTsUs = 5_000L)
        assertNotNull(confirmed)
        assertEquals(120, confirmed!!.targetHz)
        assertFalse(hzTracker.hasPendingRequest)

        hzTracker.beginRequest(targetHz = 60, fencePingTsUs = 9_000L)
        val displayConfirmed = hzTracker.onDisplayChanged()
        assertNotNull(displayConfirmed)
        assertEquals(60, displayConfirmed!!.targetHz)

        // Timeout reports true once when host does not respond, and false for stale/cleared generations
        val genTimeout = hzTracker.beginRequest(targetHz = 120, fencePingTsUs = 12_000L)
        assertFalse(hzTracker.onTimeout(genTimeout - 1L))
        assertTrue(hzTracker.onTimeout(genTimeout))
        assertFalse(hzTracker.hasPendingRequest)
        assertFalse(hzTracker.onTimeout(genTimeout))
    }

    @Test
    fun stateStoreControlCenterSubSheetReturnStackRestoresExactSubPage() {
        val store = SessionStateStore()
        store.setShowMoreSheet(true)
        store.setControlCenterSubPage(ControlCenterSubPage.INPUT_AND_GESTURES)
        assertEquals(ControlCenterSubPage.INPUT_AND_GESTURES, store.current.controlCenterSubPage)

        // Opening Gesture Settings from Control Center saves INPUT_AND_GESTURES as return page
        store.openSubSheetFromControlCenter(openGesture = true)
        assertFalse(store.current.showMoreSheet)
        assertTrue(store.current.showGestureSettingsSheet)
        assertEquals(ControlCenterSubPage.INPUT_AND_GESTURES, store.current.controlCenterReturnPage)

        // Dismissing Gesture Settings pops straight back to Control Center -> INPUT_AND_GESTURES!
        store.dismissSubSheetWithControlCenterReturn(dismissGesture = true)
        assertFalse(store.current.showGestureSettingsSheet)
        assertTrue(store.current.showMoreSheet)
        assertEquals(ControlCenterSubPage.INPUT_AND_GESTURES, store.current.controlCenterSubPage)
        assertNull(store.current.controlCenterReturnPage)

        // Popping Control Center sub-page returns to ROOT before dismissing sheet
        assertTrue(store.popControlCenterSubPage())
        assertEquals(ControlCenterSubPage.ROOT, store.current.controlCenterSubPage)
        assertFalse(store.popControlCenterSubPage())

        // Opening Gamepad Settings directly (not from Control Center) returns to canvas on dismiss
        store.setShowMoreSheet(false)
        store.setShowGamepadSettingsSheet(true)
        store.dismissSubSheetWithControlCenterReturn(dismissGamepad = true)
        assertFalse(store.current.showGamepadSettingsSheet)
        assertFalse(store.current.showMoreSheet)
    }

    @Test
    fun stickyImeModifierChordResolverMapsSingleAsciiAndDropsNonAsciiOrMultiChar() {
        // No sticky modifier -> normal text commit path (returns null)
        assertNull(ImeStickyModifierChordResolver.resolveTextCommit("c", 0))

        // Lowercase letter + Ctrl -> Ctrl+C (Mac keycode 8)
        assertEquals(
            StickyImeKeyChord(macKeycode = 8, modifiers = MacModifiers.CONTROL),
            ImeStickyModifierChordResolver.resolveTextCommit("c", MacModifiers.CONTROL)
        )

        // Uppercase letter + Ctrl -> Ctrl+Shift+C
        assertEquals(
            StickyImeKeyChord(macKeycode = 8, modifiers = MacModifiers.CONTROL or MacModifiers.SHIFT),
            ImeStickyModifierChordResolver.resolveTextCommit("C", MacModifiers.CONTROL)
        )

        // Alt + Space / Cmd + [ / shifted punctuation
        assertEquals(
            StickyImeKeyChord(macKeycode = 49, modifiers = MacModifiers.OPTION),
            ImeStickyModifierChordResolver.resolveTextCommit(" ", MacModifiers.OPTION)
        )
        assertEquals(
            StickyImeKeyChord(macKeycode = 33, modifiers = MacModifiers.COMMAND),
            ImeStickyModifierChordResolver.resolveTextCommit("[", MacModifiers.COMMAND)
        )
        assertEquals(
            StickyImeKeyChord(macKeycode = 24, modifiers = MacModifiers.COMMAND or MacModifiers.SHIFT),
            ImeStickyModifierChordResolver.resolveTextCommit("+", MacModifiers.COMMAND)
        )

        // Multi-char paste or CJK text falls back cleanly to normal text commit
        assertNull(ImeStickyModifierChordResolver.resolveTextCommit("cd", MacModifiers.CONTROL))
        assertNull(ImeStickyModifierChordResolver.resolveTextCommit("中", MacModifiers.CONTROL))
    }
}
