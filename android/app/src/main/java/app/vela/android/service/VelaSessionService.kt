package app.vela.android.service

import android.Manifest
import android.app.Activity
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.net.Uri
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import android.provider.Settings
import android.util.Log
import androidx.annotation.StringRes
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import app.vela.android.R
import app.vela.android.SessionActivity
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong

/**
 * Snapshot of Android background keepalive health for Vela remote sessions.
 *
 * - [notificationsGranted]: runtime `POST_NOTIFICATIONS` (API 33+) AND system app notification
 *   toggle are enabled so Android 13–16 displays the foreground-service notification cleanly.
 * - [ignoringBatteryOptimizations]: Vela is whitelisted from Doze/App Standby battery
 *   optimizations so Chinese ROMs and stock Android do not freeze or kill idle background sockets.
 * - [fgsRunning]: `VelaSessionService` is currently active in foreground mode.
 */
data class KeepaliveHealthStatus(
    val notificationsGranted: Boolean,
    val ignoringBatteryOptimizations: Boolean,
    val fgsRunning: Boolean
) {
    val isOptimal: Boolean
        get() = notificationsGranted && ignoringBatteryOptimizations

    @get:StringRes
    val summaryLabelRes: Int
        get() = when {
            notificationsGranted && ignoringBatteryOptimizations && fgsRunning ->
                R.string.keepalive_active
            notificationsGranted && ignoringBatteryOptimizations ->
                R.string.keepalive_ready
            !notificationsGranted && !ignoringBatteryOptimizations ->
                R.string.keepalive_need_both
            !notificationsGranted ->
                R.string.keepalive_need_notifications
            else ->
                R.string.keepalive_need_battery
        }

    val summaryLabel: String
        get() = when {
            notificationsGranted && ignoringBatteryOptimizations && fgsRunning ->
                "后台保活已开启"
            notificationsGranted && ignoringBatteryOptimizations ->
                "后台保活就绪"
            !notificationsGranted && !ignoringBatteryOptimizations ->
                "需开启通知与省电白名单"
            !notificationsGranted ->
                "需开启通知权限（防后台被杀）"
            else ->
                "建议关闭电池优化（防息屏断连）"
        }
}

/**
 * Foreground Service (`dataSync`) keeping an active Vela QUIC remote-display session alive
 * when the user switches apps or briefly locks the screen.
 *
 * Implements Android 14/15/16 (`targetSdk = 36`) `onTimeout()` and `onTaskRemoved()` compliance
 * so FGS quota expiration or Recents swipe-away releases foreground state cleanly without crashes.
 */
class VelaSessionService : Service() {

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_STOP -> {
                desiredRunning.set(false)
                stopForegroundSafely()
                stopSelf(startId)
                return START_NOT_STICKY
            }
            ACTION_DISCONNECT_REQUEST -> {
                desiredRunning.set(false)
                sendBroadcast(
                    Intent(ACTION_DISCONNECT_REQUEST).setPackage(packageName)
                )
                stopForegroundSafely()
                stopSelf(startId)
                return START_NOT_STICKY
            }
            else -> {
                val remoteAddr = intent?.getStringExtra(EXTRA_REMOTE_ADDR).orEmpty()
                val hostName = intent?.getStringExtra(EXTRA_HOST_NAME).orEmpty()
                val standbyCount = intent?.getIntExtra(EXTRA_STANDBY_COUNT, 0)?.coerceAtLeast(0) ?: 0
                val intentGeneration = intent?.getLongExtra(EXTRA_SERVICE_GENERATION, 0L) ?: 0L
                // Always satisfy Android 12-16's startForegroundService() contract first, then
                // immediately tear down if stop() raced ahead of onStartCommand delivery.
                val enteredForeground = startSessionForeground(remoteAddr, hostName, standbyCount, startId)
                if (enteredForeground && shouldStopAfterStartCommand(intentGeneration)) {
                    stopForegroundSafely()
                    stopSelf(startId)
                }
                return START_NOT_STICKY
            }
        }
    }

    /**
     * Android 14 (API 34) FGS timeout callback — must stop foreground promptly to avoid
     * `RemoteServiceException` termination.
     */
    @Suppress("OVERRIDE_DEPRECATION")
    override fun onTimeout(startId: Int) {
        Log.w(TAG, "Foreground service timeout reached (startId=$startId); releasing FGS cleanly")
        desiredRunning.set(false)
        notifyTimeoutReached()
        stopForegroundSafely()
        stopSelf(startId)
    }

    /**
     * Android 15+ (API 35/36) typed `dataSync` FGS timeout callback (6-hour quota compliance).
     */
    override fun onTimeout(startId: Int, fgsType: Int) {
        Log.w(TAG, "Foreground service timeout reached (startId=$startId, fgsType=$fgsType); releasing FGS cleanly")
        desiredRunning.set(false)
        notifyTimeoutReached()
        stopForegroundSafely()
        stopSelf(startId)
    }

    private fun notifyTimeoutReached() {
        try {
            sendBroadcast(Intent(ACTION_SERVICE_TIMEOUT).setPackage(packageName))
        } catch (_: Throwable) {
        }
    }

    override fun onTaskRemoved(rootIntent: Intent?) {
        Log.i(TAG, "Task removed from Recents; disconnecting active Vela session service")
        try {
            sendBroadcast(Intent(ACTION_DISCONNECT_REQUEST).setPackage(packageName))
        } catch (_: Throwable) {
        }
        stopForegroundSafely()
        stopSelf()
        super.onTaskRemoved(rootIntent)
    }

    override fun onDestroy() {
        stopForegroundSafely()
        super.onDestroy()
    }

    private fun startSessionForeground(
        remoteAddr: String,
        hostName: String,
        standbyCount: Int,
        startId: Int
    ): Boolean {
        ensureNotificationChannel()

        val resumeIntent = Intent(this, SessionActivity::class.java).apply {
            addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP)
        }
        val resumePendingIntent = PendingIntent.getActivity(
            this,
            REQ_RESUME,
            resumeIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )

        val disconnectIntent = Intent(this, VelaSessionService::class.java).apply {
            action = ACTION_DISCONNECT_REQUEST
        }
        val disconnectPendingIntent = PendingIntent.getService(
            this,
            REQ_DISCONNECT,
            disconnectIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )

        val contentText = formatNotificationContentText(
            context = this,
            hostName = hostName,
            remoteAddr = remoteAddr,
            standbyCount = standbyCount
        )

        val notification = NotificationCompat.Builder(this, CHANNEL_ID)
            .setSmallIcon(R.drawable.ic_vela_notification)
            .setContentTitle(getString(R.string.service_notif_title))
            .setContentText(contentText)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setSilent(true)
            .setCategory(NotificationCompat.CATEGORY_SERVICE)
            .setPriority(NotificationCompat.PRIORITY_LOW)
            .setForegroundServiceBehavior(foregroundServiceNotificationBehavior())
            .setContentIntent(resumePendingIntent)
            .addAction(0, getString(R.string.common_disconnect), disconnectPendingIntent)
            .build()

        return try {
            val fgType = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC
            } else {
                0
            }
            ServiceCompat.startForeground(this, NOTIFICATION_ID, notification, fgType)
            isRunning = true
            true
        } catch (t: Throwable) {
            isRunning = false
            Log.w(TAG, "Unable to enter foreground for session service: ${t.message}")
            stopSelf(startId)
            false
        }
    }

    private fun ensureNotificationChannel() {
        val manager = getSystemService(NotificationManager::class.java) ?: return
        if (manager.getNotificationChannel(CHANNEL_ID) != null) return
        val channel = NotificationChannel(
            CHANNEL_ID,
            getString(R.string.service_channel_name),
            NotificationManager.IMPORTANCE_LOW
        ).apply {
            description = getString(R.string.service_channel_desc)
            setSound(null, null)
            enableVibration(false)
            setShowBadge(false)
        }
        manager.createNotificationChannel(channel)
    }

    private fun stopForegroundSafely() {
        isRunning = false
        try {
            ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
        } catch (_: Throwable) {
        }
    }

    enum class ForegroundServiceAction {
        START_OR_UPDATE,
        STOP,
        SKIP_BACKGROUND
    }

    internal enum class KeepaliveSettingsTarget {
        BATTERY_OPTIMIZATION_SETTINGS,
        APP_NOTIFICATION_SETTINGS,
        APP_DETAILS_SETTINGS
    }

    companion object {
        private const val TAG = "VelaSessionService"
        const val CHANNEL_ID = "vela_session"
        const val NOTIFICATION_ID = 1001
        const val ACTION_START = "app.vela.android.action.SESSION_START"
        const val ACTION_STOP = "app.vela.android.action.SESSION_STOP"
        const val ACTION_DISCONNECT_REQUEST = "app.vela.android.action.SESSION_DISCONNECT_REQUEST"
        const val ACTION_SERVICE_TIMEOUT = "app.vela.android.action.SESSION_SERVICE_TIMEOUT"
        const val EXTRA_REMOTE_ADDR = "remote_addr"
        const val EXTRA_HOST_NAME = "host_name"
        const val EXTRA_STANDBY_COUNT = "standby_count"
        const val EXTRA_SERVICE_GENERATION = "service_generation"

        private const val REQ_RESUME = 2001
        private const val REQ_DISCONNECT = 2002
        private const val API_LEVEL_POST_NOTIFICATIONS = 33

        private val serviceGeneration = AtomicLong(0L)
        private val lastStopGeneration = AtomicLong(0L)
        private val desiredRunning = AtomicBoolean(false)

        @Volatile
        var isRunning: Boolean = false
            internal set

        /**
         * Pure JVM-testable guard against `startForegroundService()` vs `stopService()` races:
         * returns `true` when [intentGeneration] was superseded by a subsequent `stop()` call
         * before AMS delivered `onStartCommand(ACTION_START)`, telling `onStartCommand` to enter
         * foreground briefly (satisfying Android 12-16's FGS contract) and stop itself immediately.
         */
        internal fun shouldStopAfterStartCommand(
            intentGeneration: Long,
            isDesiredRunning: Boolean = desiredRunning.get(),
            stopGen: Long = lastStopGeneration.get()
        ): Boolean {
            if (!isDesiredRunning) return true
            return intentGeneration > 0L && intentGeneration < stopGen
        }

        internal fun recordStartGenerationForTest(): Long {
            desiredRunning.set(true)
            return serviceGeneration.incrementAndGet()
        }

        internal fun recordStopGenerationForTest(): Long {
            desiredRunning.set(false)
            val gen = serviceGeneration.incrementAndGet()
            lastStopGeneration.set(gen)
            isRunning = false
            return gen
        }

        /**
         * Pure JVM-testable Android 12-16 ForegroundService lifecycle policy:
         * - Stops the service whenever zero slots are connected or actively reconnecting
         *   (e.g. auth rejected, reconnect exhausted, or intentional disconnect).
         * - Skips `startForegroundService` when the Activity is not foreground-eligible
         *   (`!lifecycle.currentState.isAtLeast(STARTED)`) unless the FGS is already running
         *   (reconciled in `SessionActivity.onResume()`).
         */
        fun decideForegroundServiceAction(
            hasConnectedOrReconnectingSlot: Boolean,
            intentionalDisconnect: Boolean,
            activityDestroyedOrFinishing: Boolean,
            isForegroundEligible: Boolean,
            serviceAlreadyRunning: Boolean = isRunning
        ): ForegroundServiceAction {
            if (intentionalDisconnect || activityDestroyedOrFinishing || !hasConnectedOrReconnectingSlot) {
                return ForegroundServiceAction.STOP
            }
            if (!isForegroundEligible && !serviceAlreadyRunning) {
                return ForegroundServiceAction.SKIP_BACKGROUND
            }
            return ForegroundServiceAction.START_OR_UPDATE
        }

        internal fun formatNotificationContentText(
            context: Context,
            hostName: String,
            remoteAddr: String,
            standbyCount: Int
        ): String {
            val cleanHost = hostName.trim()
            val cleanAddr = remoteAddr.trim()
            val cleanStandby = standbyCount.coerceAtLeast(0)
            return when {
                cleanStandby > 0 && cleanHost.isNotEmpty() ->
                    context.getString(R.string.service_text_connected_standby_format, cleanHost, cleanStandby)
                cleanStandby > 0 && cleanAddr.isNotEmpty() ->
                    context.getString(R.string.service_text_connected_standby_format, cleanAddr, cleanStandby)
                cleanStandby > 0 ->
                    context.getString(R.string.service_text_running_standby_format, cleanStandby)
                cleanHost.isNotEmpty() ->
                    context.getString(R.string.service_text_connected_format, cleanHost)
                cleanAddr.isNotEmpty() ->
                    context.getString(R.string.service_text_connected_format, cleanAddr)
                else ->
                    context.getString(R.string.service_text_running)
            }
        }

        internal fun formatNotificationContentText(
            hostName: String,
            remoteAddr: String,
            standbyCount: Int
        ): String {
            val cleanHost = hostName.trim()
            val cleanAddr = remoteAddr.trim()
            val cleanStandby = standbyCount.coerceAtLeast(0)
            return when {
                cleanStandby > 0 && cleanHost.isNotEmpty() -> "已连接 $cleanHost（+$cleanStandby 台待机）"
                cleanStandby > 0 && cleanAddr.isNotEmpty() -> "已连接 $cleanAddr（+$cleanStandby 台待机）"
                cleanStandby > 0 -> "远程副屏运行中（+$cleanStandby 台待机）"
                cleanHost.isNotEmpty() -> "已连接 $cleanHost"
                cleanAddr.isNotEmpty() -> "已连接 $cleanAddr"
                else -> "远程副屏会话运行中"
            }
        }

        internal fun foregroundServiceNotificationBehavior(): Int =
            NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE

        /**
         * Pure JVM-testable check for whether runtime `POST_NOTIFICATIONS` must be requested
         * (Android 13 / API 33+ only).
         */
        fun needsRuntimeNotificationPermission(sdkInt: Int, granted: Boolean): Boolean =
            sdkInt >= API_LEVEL_POST_NOTIFICATIONS && !granted

        /**
         * Pure JVM-testable notification grant evaluation combining API 33+ runtime permission
         * with the system-level app notifications toggle.
         */
        internal fun resolveNotificationsGranted(
            sdkInt: Int,
            runtimePermissionGranted: Boolean,
            appNotificationsEnabled: Boolean
        ): Boolean {
            if (!appNotificationsEnabled) return false
            return !needsRuntimeNotificationPermission(sdkInt, runtimePermissionGranted)
        }

        /**
         * Pure JVM-testable builder for [KeepaliveHealthStatus] from raw platform probe signals.
         */
        internal fun evaluateKeepaliveHealth(
            sdkInt: Int,
            runtimePermissionGranted: Boolean,
            appNotificationsEnabled: Boolean,
            ignoringBatteryOptimizations: Boolean,
            fgsRunning: Boolean
        ): KeepaliveHealthStatus = KeepaliveHealthStatus(
            notificationsGranted = resolveNotificationsGranted(
                sdkInt = sdkInt,
                runtimePermissionGranted = runtimePermissionGranted,
                appNotificationsEnabled = appNotificationsEnabled
            ),
            ignoringBatteryOptimizations = ignoringBatteryOptimizations,
            fgsRunning = fgsRunning
        )

        internal fun selectBatteryOptimizationTarget(
            canResolveBatterySettings: Boolean
        ): KeepaliveSettingsTarget = if (canResolveBatterySettings) {
            KeepaliveSettingsTarget.BATTERY_OPTIMIZATION_SETTINGS
        } else {
            KeepaliveSettingsTarget.APP_DETAILS_SETTINGS
        }

        internal fun selectNotificationSettingsTarget(
            canResolveNotificationSettings: Boolean
        ): KeepaliveSettingsTarget = if (canResolveNotificationSettings) {
            KeepaliveSettingsTarget.APP_NOTIFICATION_SETTINGS
        } else {
            KeepaliveSettingsTarget.APP_DETAILS_SETTINGS
        }

        /**
         * Safely inspects notification permission, Doze/battery-optimization whitelist status,
         * and foreground-service running state across API 29–36.
         */
        fun inspectKeepaliveHealth(context: Context): KeepaliveHealthStatus {
            val sdkInt = Build.VERSION.SDK_INT
            val runtimePermissionGranted = if (sdkInt >= Build.VERSION_CODES.TIRAMISU) {
                try {
                    ContextCompat.checkSelfPermission(
                        context,
                        Manifest.permission.POST_NOTIFICATIONS
                    ) == PackageManager.PERMISSION_GRANTED
                } catch (_: Throwable) {
                    false
                }
            } else {
                true
            }
            val appNotificationsEnabled = try {
                NotificationManagerCompat.from(context).areNotificationsEnabled()
            } catch (_: Throwable) {
                false
            }
            val ignoringBatteryOptimizations = try {
                val powerManager = context.getSystemService(PowerManager::class.java)
                powerManager?.isIgnoringBatteryOptimizations(context.packageName) ?: false
            } catch (_: Throwable) {
                false
            }
            return evaluateKeepaliveHealth(
                sdkInt = sdkInt,
                runtimePermissionGranted = runtimePermissionGranted,
                appNotificationsEnabled = appNotificationsEnabled,
                ignoringBatteryOptimizations = ignoringBatteryOptimizations,
                fgsRunning = isRunning
            )
        }

        /**
         * Opens the standard battery-optimization settings list (requiring no Play-restricted
         * `REQUEST_IGNORE_BATTERY_OPTIMIZATIONS` permission), falling back to Vela's app details
         * settings page on OEMs that omit the battery optimization intent.
         */
        fun buildBatteryOptimizationIntent(context: Context): Intent {
            val batteryIntent = Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS).apply {
                if (context !is Activity) {
                    addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                }
            }
            val canResolve = canResolveActivity(context, batteryIntent)
            return when (selectBatteryOptimizationTarget(canResolve)) {
                KeepaliveSettingsTarget.BATTERY_OPTIMIZATION_SETTINGS -> batteryIntent
                else -> buildAppDetailsSettingsIntent(context)
            }
        }

        /**
         * Opens Vela's system notification settings screen in 1 tap so users who previously denied
         * `POST_NOTIFICATIONS` can re-enable keepalive notifications, falling back to app details
         * settings if unresolvable.
         */
        fun buildNotificationSettingsIntent(context: Context): Intent {
            val notificationIntent = Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS).apply {
                putExtra(Settings.EXTRA_APP_PACKAGE, context.packageName)
                putExtra("app_package", context.packageName)
                context.applicationInfo?.uid?.let { putExtra("app_uid", it) }
                if (context !is Activity) {
                    addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                }
            }
            val canResolve = canResolveActivity(context, notificationIntent)
            return when (selectNotificationSettingsTarget(canResolve)) {
                KeepaliveSettingsTarget.APP_NOTIFICATION_SETTINGS -> notificationIntent
                else -> buildAppDetailsSettingsIntent(context)
            }
        }

        private fun buildAppDetailsSettingsIntent(context: Context): Intent =
            Intent(
                Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
                Uri.fromParts("package", context.packageName, null)
            ).apply {
                if (context !is Activity) {
                    addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                }
            }

        private fun canResolveActivity(context: Context, intent: Intent): Boolean = try {
            val pm = context.packageManager
            pm != null && intent.resolveActivity(pm) != null
        } catch (_: Throwable) {
            false
        }

        fun start(
            context: Context,
            remoteAddr: String,
            hostName: String = "",
            standbyCount: Int = 0
        ) {
            desiredRunning.set(true)
            val gen = serviceGeneration.incrementAndGet()
            val intent = Intent(context, VelaSessionService::class.java).apply {
                action = ACTION_START
                putExtra(EXTRA_REMOTE_ADDR, remoteAddr)
                putExtra(EXTRA_HOST_NAME, hostName)
                putExtra(EXTRA_STANDBY_COUNT, standbyCount.coerceAtLeast(0))
                putExtra(EXTRA_SERVICE_GENERATION, gen)
            }
            try {
                ContextCompat.startForegroundService(context, intent)
            } catch (t: Throwable) {
                if (serviceGeneration.get() == gen) {
                    desiredRunning.set(false)
                }
                Log.w(TAG, "startForegroundService skipped: ${t.message}")
            }
        }

        fun stop(context: Context) {
            desiredRunning.set(false)
            val stopGen = serviceGeneration.incrementAndGet()
            lastStopGeneration.set(stopGen)
            isRunning = false
            try {
                context.stopService(Intent(context, VelaSessionService::class.java))
            } catch (_: Throwable) {
            }
        }
    }
}
