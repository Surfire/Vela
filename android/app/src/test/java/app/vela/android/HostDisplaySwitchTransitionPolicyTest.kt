package app.vela.android

import app.vela.android.session.SwitchTransitionCoordinator
import app.vela.android.session.SwitchTransitionKind
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class HostDisplaySwitchTransitionPolicyTest {

    @Test
    fun armsForHostPushedDisplaySwitchAndPreventsSurfaceViewTripleBounce() {
        // 1. Host pushes HostDisplaysUpdate changing active display from physical:1 -> physical:2
        assertTrue(
            HostDisplaySwitchTransitionPolicy.shouldArmForHostDisplaysUpdate(
                isActiveSlot = true,
                isConnected = true,
                hasFirstFrame = true,
                previousActiveDisplayId = "physical:1",
                incomingActiveDisplayId = "physical:2",
                hasPendingUserSwitch = false,
                transitionAlreadyActive = false
            )
        )

        // User-initiated switch already armed in selectDisplayTarget -> do not double-arm
        assertFalse(
            HostDisplaySwitchTransitionPolicy.shouldArmForHostDisplaysUpdate(
                isActiveSlot = true,
                isConnected = true,
                hasFirstFrame = true,
                previousActiveDisplayId = "physical:1",
                incomingActiveDisplayId = "physical:2",
                hasPendingUserSwitch = true,
                transitionAlreadyActive = false
            )
        )

        // Same display ID (no display switch) -> never arm
        assertFalse(
            HostDisplaySwitchTransitionPolicy.shouldArmForHostDisplaysUpdate(
                isActiveSlot = true,
                isConnected = true,
                hasFirstFrame = true,
                previousActiveDisplayId = "physical:1",
                incomingActiveDisplayId = "physical:1",
                hasPendingUserSwitch = false,
                transitionAlreadyActive = false
            )
        )

        // 2. DisplayChanged arriving BEFORE HostDisplaysUpdate with landscape->portrait flip (2240x1260 -> 709x1260)
        assertTrue(
            HostDisplaySwitchTransitionPolicy.shouldArmForHostDisplayChanged(
                isActiveSlot = true,
                isConnected = true,
                hasFirstFrame = true,
                displayCount = 2,
                activeDisplayId = "physical:1",
                currentWidth = 2240,
                currentHeight = 1260,
                incomingWidth = 709,
                incomingHeight = 1260,
                isLiveAutoFollowing = true,
                transitionAlreadyActive = false
            )
        )

        // 3. Single-display resize/rotation and virtual display resize NEVER arm (zero freeze risk!)
        assertFalse(
            HostDisplaySwitchTransitionPolicy.shouldArmForHostDisplayChanged(
                isActiveSlot = true,
                isConnected = true,
                hasFirstFrame = true,
                displayCount = 1,
                activeDisplayId = "primary",
                currentWidth = 2240,
                currentHeight = 1260,
                incomingWidth = 709,
                incomingHeight = 1260,
                isLiveAutoFollowing = true,
                transitionAlreadyActive = false
            )
        )
        assertFalse(
            HostDisplaySwitchTransitionPolicy.shouldArmForHostDisplayChanged(
                isActiveSlot = true,
                isConnected = true,
                hasFirstFrame = true,
                displayCount = 3,
                activeDisplayId = "virtual",
                currentWidth = 1179,
                currentHeight = 2556,
                incomingWidth = 2556,
                incomingHeight = 1179,
                isLiveAutoFollowing = true,
                transitionAlreadyActive = false
            )
        )

        // 4. End-to-end bounce guard: 2240x1260 -> DisplayChanged(709x1260) -> stale 2240x1260 frame -> real 709x1260 frame
        val coordinator = SwitchTransitionCoordinator()
        val snap = coordinator.arm(
            targetHostId = "mac-1",
            targetConnectGeneration = 1,
            kind = SwitchTransitionKind.DISPLAY_SWITCH,
            nowMs = 1_000L,
            baselineGopId = 10,
            baselineFrameId = 100,
            baselineWidth = 2240,
            baselineHeight = 1260
        )
        val pendingTarget = 709 to 1260

        // Stale outgoing MacBook frame arriving 120ms later is suppressed cleanly (no bounce!)
        assertTrue(
            HostDisplaySwitchTransitionPolicy.isStaleOutgoingFrameDuringDisplaySwitch(
                switchSnap = snap,
                pendingTargetSize = pendingTarget,
                frameWidth = 2240,
                frameHeight = 1260,
                nowMs = 1_120L
            )
        )

        // First real Dell portrait frame (709x1260) is accepted and clears the transition in ONE step!
        assertFalse(
            HostDisplaySwitchTransitionPolicy.isStaleOutgoingFrameDuringDisplaySwitch(
                switchSnap = snap,
                pendingTargetSize = pendingTarget,
                frameWidth = 709,
                frameHeight = 1260,
                nowMs = 1_260L
            )
        )
        assertTrue(
            coordinator.onRenderedFrame(
                hostId = "mac-1",
                connectGeneration = 1,
                helloAcked = true,
                nowMs = 1_260L,
                gopId = 11,
                frameId = 1,
                width = 709,
                height = 1260,
                callbackToken = snap.token
            )
        )
        assertFalse(coordinator.isActive)

        // 5. Safety bound: if host cancels switch and only outgoing size ever arrives past guard window,
        // stale guard expires so video can NEVER freeze.
        val snap2 = coordinator.arm(
            targetHostId = "mac-1",
            targetConnectGeneration = 1,
            kind = SwitchTransitionKind.DISPLAY_SWITCH,
            nowMs = 2_000L,
            baselineWidth = 2240,
            baselineHeight = 1260
        )
        assertFalse(
            HostDisplaySwitchTransitionPolicy.isStaleOutgoingFrameDuringDisplaySwitch(
                switchSnap = snap2,
                pendingTargetSize = 709 to 1260,
                frameWidth = 2240,
                frameHeight = 1260,
                nowMs = 2_000L + HostDisplaySwitchTransitionPolicy.STALE_OUTGOING_FRAME_GUARD_MS
            )
        )
        assertEquals(1_000L, HostDisplaySwitchTransitionPolicy.STALE_OUTGOING_FRAME_GUARD_MS)
    }

    @Test
    fun tabletPortraitLandscapeAspectFlipsNeverFreezeVirtualOrSameDisplayRotations() {
        // 1. Multi-display host on virtual display (including case-insensitive or isVirtual flag): NEVER arms!
        assertFalse(
            HostDisplaySwitchTransitionPolicy.shouldArmForHostDisplayChanged(
                isActiveSlot = true,
                isConnected = true,
                hasFirstFrame = true,
                displayCount = 3,
                activeDisplayId = "VIRTUAL",
                currentWidth = 2960,
                currentHeight = 1856,
                incomingWidth = 1856,
                incomingHeight = 2960,
                isLiveAutoFollowing = true,
                transitionAlreadyActive = false
            )
        )
        assertFalse(
            HostDisplaySwitchTransitionPolicy.shouldArmForHostDisplayChanged(
                isActiveSlot = true,
                isConnected = true,
                hasFirstFrame = true,
                displayCount = 2,
                activeDisplayId = "vdd:0",
                currentWidth = 2960,
                currentHeight = 1856,
                incomingWidth = 1856,
                incomingHeight = 2960,
                isLiveAutoFollowing = false,
                transitionAlreadyActive = false,
                activeDisplayIsVirtual = true
            )
        )
        // Unresolved empty activeDisplayId before HostDisplaysUpdate -> NEVER arms!
        assertFalse(
            HostDisplaySwitchTransitionPolicy.shouldArmForHostDisplayChanged(
                isActiveSlot = true,
                isConnected = true,
                hasFirstFrame = true,
                displayCount = 2,
                activeDisplayId = "",
                currentWidth = 2960,
                currentHeight = 1856,
                incomingWidth = 1856,
                incomingHeight = 2960,
                isLiveAutoFollowing = false,
                transitionAlreadyActive = false
            )
        )

        // 2. Multi-display physical monitor undergoing exact 90-degree rotation (W x H -> H x W) outside
        //    Vela Live auto-follow -> NEVER arms a blocking transition overlay!
        assertFalse(
            HostDisplaySwitchTransitionPolicy.shouldArmForHostDisplayChanged(
                isActiveSlot = true,
                isConnected = true,
                hasFirstFrame = true,
                displayCount = 2,
                activeDisplayId = "primary",
                currentWidth = 2560,
                currentHeight = 1440,
                incomingWidth = 1440,
                incomingHeight = 2560,
                isLiveAutoFollowing = false,
                transitionAlreadyActive = false
            )
        )

        // 3. Even if a user-initiated switch to virtual display WAS active when tablet rotated to portrait
        //    (2560x1440 primary -> 1856x2960 virtual), valid post-rotation portrait frame clears immediately!
        val coordinator = SwitchTransitionCoordinator()
        val snap = coordinator.arm(
            targetHostId = "mac-1",
            targetConnectGeneration = 2,
            kind = SwitchTransitionKind.DISPLAY_SWITCH,
            nowMs = 5_000L,
            baselineGopId = 20,
            baselineFrameId = 40,
            baselineWidth = 2560,
            baselineHeight = 1440
        )
        assertFalse(
            HostDisplaySwitchTransitionPolicy.isStaleOutgoingFrameDuringDisplaySwitch(
                switchSnap = snap,
                pendingTargetSize = 1856 to 2960,
                frameWidth = 1856,
                frameHeight = 2960,
                nowMs = 5_090L
            )
        )
        assertTrue(
            coordinator.onRenderedFrame(
                hostId = "mac-1",
                connectGeneration = 2,
                helloAcked = true,
                nowMs = 5_090L,
                gopId = 21,
                frameId = 1,
                width = 1856,
                height = 2960,
                isKeyframe = true,
                callbackToken = snap.token
            )
        )
        assertFalse(coordinator.isBlockingInput)
        assertFalse(coordinator.isActive)
    }
}
