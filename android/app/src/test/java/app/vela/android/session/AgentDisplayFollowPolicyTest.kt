package app.vela.android.session

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class AgentDisplayFollowPolicyTest {

    @Test
    fun followingModeAutoSwitchesRecordsPreviousAndUndoesToLockedByUser() {
        val policy = AgentDisplayFollowPolicy(undoBannerDurationMs = 2_500L)

        val started = policy.onLiveStarted(currentDisplayId = "primary", hostId = "mac-1")
        assertEquals(AgentDisplayFollowMode.FOLLOWING, started.mode)
        assertEquals("mac-1", started.boundHostId)

        // Same display -> no-op, no banner
        val sameActions = policy.onAgentDisplayChanged(
            displayId = "primary",
            label = "主屏",
            currentDisplayId = "primary",
            nowMs = 100L
        )
        assertTrue(sameActions.isEmpty())
        assertNull(policy.current.activeBanner)

        // Different display -> emits SwitchTo + records previous + shows 2.5s banner
        val switchActions = policy.onAgentDisplayChanged(
            displayId = "virtual",
            label = "Vela 虚拟屏",
            currentDisplayId = "primary",
            nowMs = 1_000L
        )
        assertEquals(listOf(AgentDisplayFollowAction.SwitchTo("virtual")), switchActions)
        assertEquals("primary", policy.current.previousUserDisplayId)
        assertEquals("virtual", policy.current.lastAgentDisplayId)
        val banner = policy.current.activeBanner
        assertNotNull(banner)
        assertEquals("已跟随 AI 切至 Vela 虚拟屏", banner!!.message)
        assertEquals("primary", banner.previousDisplayId)
        assertEquals(3_500L, banner.expiresAtMs)

        // Banner stays alive before 2.5s, expires at 3500ms
        assertFalse(policy.expireBannerIfNeeded(3_499L))
        assertNotNull(policy.current.activeBanner)

        // Undo returns to previous display and locks following
        val undoActions = policy.onUndoAutoFollow()
        assertEquals(
            listOf(
                AgentDisplayFollowAction.SwitchTo("primary"),
                AgentDisplayFollowAction.NotifyHostFollow(false)
            ),
            undoActions
        )
        assertEquals(AgentDisplayFollowMode.LOCKED_BY_USER, policy.mode)
        assertNull(policy.current.activeBanner)
        assertNull(policy.current.previousUserDisplayId)
    }

    @Test
    fun manualSwitchLocksFollowingIgnoresAgentSwitchesUntilResumed() {
        val policy = AgentDisplayFollowPolicy()
        policy.onLiveStarted(currentDisplayId = "virtual", hostId = "mac-1")

        // User manually switches to physical external -> immediately transitions to LOCKED_BY_USER
        val manualActions = policy.onUserManualDisplaySwitch(newDisplayId = "physical:2")
        assertEquals(listOf(AgentDisplayFollowAction.NotifyHostFollow(false)), manualActions)
        assertEquals(AgentDisplayFollowMode.LOCKED_BY_USER, policy.mode)

        // Subsequent manual switch does not spam duplicate NotifyHostFollow(false)
        assertTrue(policy.onUserManualDisplaySwitch(newDisplayId = "primary").isEmpty())

        // Agent switches to virtual while locked -> NEVER hijacks user screen, only records badge
        val ignoredActions = policy.onAgentDisplayChanged(
            displayId = "virtual",
            label = "Vela 虚拟屏",
            currentDisplayId = "primary",
            nowMs = 2_000L
        )
        assertTrue(ignoredActions.isEmpty())
        assertEquals("virtual", policy.current.lastAgentDisplayId)
        assertEquals("Vela 虚拟屏", policy.current.lastAgentDisplayLabel)
        assertNull(policy.current.activeBanner)

        // User resumes following -> notifies host + catches up to agent display if different
        val resumeActions = policy.onResumeFollowing(currentDisplayId = "primary")
        assertEquals(AgentDisplayFollowMode.FOLLOWING, policy.mode)
        assertEquals(
            listOf(
                AgentDisplayFollowAction.NotifyHostFollow(true),
                AgentDisplayFollowAction.SwitchTo("virtual")
            ),
            resumeActions
        )

        // If already on same display when resuming -> only NotifyHostFollow(true)
        policy.onUserManualDisplaySwitch(newDisplayId = "virtual")
        val resumeSame = policy.onResumeFollowing(currentDisplayId = "virtual")
        assertEquals(listOf(AgentDisplayFollowAction.NotifyHostFollow(true)), resumeSame)
    }

    @Test
    fun disconnectResetsStateAndSingleHostIsolationBlocksOtherHosts() {
        val policy = AgentDisplayFollowPolicy()
        policy.onLiveStarted(currentDisplayId = "primary", hostId = "mac-a")

        // Cross-host event from mac-b MUST be ignored
        val crossHostActions = policy.onAgentDisplayChanged(
            displayId = "virtual",
            label = "Windows Virtual",
            currentDisplayId = "primary",
            nowMs = 500L,
            hostId = "win-b"
        )
        assertTrue(crossHostActions.isEmpty())
        assertNull(policy.current.activeBanner)
        assertEquals("primary", policy.current.lastAgentDisplayId)

        // Banner expiration helper check
        policy.onAgentDisplayChanged(
            displayId = "virtual",
            label = "Mac Virtual",
            currentDisplayId = "primary",
            nowMs = 1_000L,
            hostId = "mac-a"
        )
        assertTrue(policy.expireBannerIfNeeded(3_500L))
        assertNull(policy.current.activeBanner)

        // Disconnect / stop resets cleanly to INACTIVE
        val stopped = policy.onLiveStoppedOrDisconnected()
        assertEquals(AgentDisplayFollowMode.INACTIVE, stopped.mode)
        assertNull(stopped.boundHostId)
        assertNull(stopped.lastAgentDisplayId)
        assertTrue(
            policy.onAgentDisplayChanged(
                displayId = "virtual",
                label = "Mac Virtual",
                currentDisplayId = "primary",
                nowMs = 5_000L,
                hostId = "mac-a"
            ).isEmpty()
        )
        assertTrue(policy.onUserManualDisplaySwitch("primary", hostId = "mac-a").isEmpty())
        assertTrue(policy.onUndoAutoFollow(hostId = "mac-a").isEmpty())
        assertTrue(policy.onResumeFollowing("primary", hostId = "mac-a").isEmpty())
    }
}
