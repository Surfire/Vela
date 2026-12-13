package app.vela.android.service

import androidx.core.app.NotificationCompat
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class VelaSessionServiceTest {

    @Test
    fun needsRuntimeNotificationPermissionOnlyOnApi33AndAboveWhenNotGranted() {
        for (sdkInt in 29..32) {
            assertFalse(
                "API $sdkInt does not require runtime POST_NOTIFICATIONS when denied",
                VelaSessionService.needsRuntimeNotificationPermission(sdkInt = sdkInt, granted = false)
            )
            assertFalse(
                "API $sdkInt does not require runtime POST_NOTIFICATIONS when granted",
                VelaSessionService.needsRuntimeNotificationPermission(sdkInt = sdkInt, granted = true)
            )
        }

        for (sdkInt in listOf(33, 34, 35, 36)) {
            assertTrue(
                "API $sdkInt must require runtime POST_NOTIFICATIONS when not granted",
                VelaSessionService.needsRuntimeNotificationPermission(sdkInt = sdkInt, granted = false)
            )
            assertFalse(
                "API $sdkInt must not require runtime POST_NOTIFICATIONS once granted",
                VelaSessionService.needsRuntimeNotificationPermission(sdkInt = sdkInt, granted = true)
            )
        }
    }

    @Test
    fun keepaliveHealthStatusComputesOptimalAndSummaryLabelsAcrossAllStates() {
        val optimalRunning = KeepaliveHealthStatus(
            notificationsGranted = true,
            ignoringBatteryOptimizations = true,
            fgsRunning = true
        )
        assertTrue(optimalRunning.isOptimal)
        assertEquals("后台保活已开启", optimalRunning.summaryLabel)

        val optimalStandby = KeepaliveHealthStatus(
            notificationsGranted = true,
            ignoringBatteryOptimizations = true,
            fgsRunning = false
        )
        assertTrue(optimalStandby.isOptimal)
        assertEquals("后台保活就绪", optimalStandby.summaryLabel)

        for (fgsRunning in listOf(false, true)) {
            val missingBoth = KeepaliveHealthStatus(
                notificationsGranted = false,
                ignoringBatteryOptimizations = false,
                fgsRunning = fgsRunning
            )
            assertFalse(missingBoth.isOptimal)
            assertTrue(missingBoth.summaryLabel.contains("通知"))
            assertTrue(missingBoth.summaryLabel.contains("省电白名单"))

            val missingNotification = KeepaliveHealthStatus(
                notificationsGranted = false,
                ignoringBatteryOptimizations = true,
                fgsRunning = fgsRunning
            )
            assertFalse(missingNotification.isOptimal)
            assertTrue(missingNotification.summaryLabel.contains("通知"))

            val missingBattery = KeepaliveHealthStatus(
                notificationsGranted = true,
                ignoringBatteryOptimizations = false,
                fgsRunning = fgsRunning
            )
            assertFalse(missingBattery.isOptimal)
            assertTrue(missingBattery.summaryLabel.contains("电池优化"))
        }
    }

    @Test
    fun evaluateKeepaliveHealthCombinesApiLevelRuntimePermissionAndSystemToggle() {
        // API 32 (Android 12): app toggle enabled is sufficient even if runtime flag is false
        val api32Healthy = VelaSessionService.evaluateKeepaliveHealth(
            sdkInt = 32,
            runtimePermissionGranted = false,
            appNotificationsEnabled = true,
            ignoringBatteryOptimizations = true,
            fgsRunning = true
        )
        assertTrue(api32Healthy.notificationsGranted)
        assertTrue(api32Healthy.isOptimal)
        assertTrue(api32Healthy.fgsRunning)

        // API 32: user turned off notifications in system settings -> not granted
        val api32DisabledInSettings = VelaSessionService.evaluateKeepaliveHealth(
            sdkInt = 32,
            runtimePermissionGranted = true,
            appNotificationsEnabled = false,
            ignoringBatteryOptimizations = true,
            fgsRunning = false
        )
        assertFalse(api32DisabledInSettings.notificationsGranted)
        assertFalse(api32DisabledInSettings.isOptimal)

        // API 33-36 (Android 13-16): BOTH runtime POST_NOTIFICATIONS and system toggle must be true
        for (sdkInt in listOf(33, 35, 36)) {
            val runtimeDenied = VelaSessionService.evaluateKeepaliveHealth(
                sdkInt = sdkInt,
                runtimePermissionGranted = false,
                appNotificationsEnabled = true,
                ignoringBatteryOptimizations = true,
                fgsRunning = true
            )
            assertFalse("API $sdkInt must mark notifications missing when runtime denied", runtimeDenied.notificationsGranted)
            assertFalse(runtimeDenied.isOptimal)

            val systemToggleOff = VelaSessionService.evaluateKeepaliveHealth(
                sdkInt = sdkInt,
                runtimePermissionGranted = true,
                appNotificationsEnabled = false,
                ignoringBatteryOptimizations = true,
                fgsRunning = true
            )
            assertFalse("API $sdkInt must mark notifications missing when system toggle off", systemToggleOff.notificationsGranted)
            assertFalse(systemToggleOff.isOptimal)

            val bothGranted = VelaSessionService.evaluateKeepaliveHealth(
                sdkInt = sdkInt,
                runtimePermissionGranted = true,
                appNotificationsEnabled = true,
                ignoringBatteryOptimizations = false,
                fgsRunning = false
            )
            assertTrue(bothGranted.notificationsGranted)
            assertFalse(bothGranted.ignoringBatteryOptimizations)
            assertFalse(bothGranted.isOptimal)
        }
    }

    @Test
    fun settingsIntentTargetSelectionPrefersDedicatedSettingsAndFallsBackToAppDetails() {
        assertEquals(
            VelaSessionService.KeepaliveSettingsTarget.BATTERY_OPTIMIZATION_SETTINGS,
            VelaSessionService.selectBatteryOptimizationTarget(canResolveBatterySettings = true)
        )
        assertEquals(
            VelaSessionService.KeepaliveSettingsTarget.APP_DETAILS_SETTINGS,
            VelaSessionService.selectBatteryOptimizationTarget(canResolveBatterySettings = false)
        )

        assertEquals(
            VelaSessionService.KeepaliveSettingsTarget.APP_NOTIFICATION_SETTINGS,
            VelaSessionService.selectNotificationSettingsTarget(canResolveNotificationSettings = true)
        )
        assertEquals(
            VelaSessionService.KeepaliveSettingsTarget.APP_DETAILS_SETTINGS,
            VelaSessionService.selectNotificationSettingsTarget(canResolveNotificationSettings = false)
        )
    }

    @Test
    fun foregroundServiceNotificationIsImmediateAndExistingLifecycleContractsRemainIntact() {
        assertEquals(
            NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE,
            VelaSessionService.foregroundServiceNotificationBehavior()
        )
        assertEquals("vela_session", VelaSessionService.CHANNEL_ID)
        assertEquals(1001, VelaSessionService.NOTIFICATION_ID)

        assertEquals(
            VelaSessionService.ForegroundServiceAction.START_OR_UPDATE,
            VelaSessionService.decideForegroundServiceAction(
                hasConnectedOrReconnectingSlot = true,
                intentionalDisconnect = false,
                activityDestroyedOrFinishing = false,
                isForegroundEligible = true,
                serviceAlreadyRunning = false
            )
        )
        assertEquals(
            VelaSessionService.ForegroundServiceAction.SKIP_BACKGROUND,
            VelaSessionService.decideForegroundServiceAction(
                hasConnectedOrReconnectingSlot = true,
                intentionalDisconnect = false,
                activityDestroyedOrFinishing = false,
                isForegroundEligible = false,
                serviceAlreadyRunning = false
            )
        )
        assertEquals(
            VelaSessionService.ForegroundServiceAction.STOP,
            VelaSessionService.decideForegroundServiceAction(
                hasConnectedOrReconnectingSlot = false,
                intentionalDisconnect = false,
                activityDestroyedOrFinishing = false,
                isForegroundEligible = true,
                serviceAlreadyRunning = true
            )
        )

        val gen = VelaSessionService.recordStartGenerationForTest()
        assertFalse(VelaSessionService.shouldStopAfterStartCommand(gen))
        VelaSessionService.recordStopGenerationForTest()
        assertTrue(VelaSessionService.shouldStopAfterStartCommand(gen))

        assertEquals(
            "已连接 Studio Mac（+2 台待机）",
            VelaSessionService.formatNotificationContentText(
                hostName = "Studio Mac",
                remoteAddr = "192.168.1.10:47890",
                standbyCount = 2
            )
        )
    }
}
