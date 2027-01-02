package app.vela.android.ui

import app.vela.android.R
import androidx.compose.ui.res.stringResource
import android.Manifest
import android.annotation.SuppressLint
import android.content.Context
import android.content.pm.PackageManager
import android.graphics.ImageFormat
import android.graphics.Matrix
import android.graphics.RectF
import android.graphics.SurfaceTexture
import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraDevice
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CaptureRequest
import android.media.Image
import android.media.ImageReader
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.os.SystemClock
import android.util.Log
import android.util.Size
import android.view.Surface
import android.view.TextureView
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.geometry.Size as ComposeSize
import androidx.compose.ui.graphics.BlendMode
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.CompositingStrategy
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.content.ContextCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import app.vela.android.prefs.VelaHardwareCapabilities
import app.vela.android.transport.VelaPairingPayload
import com.google.zxing.BarcodeFormat
import com.google.zxing.BinaryBitmap
import com.google.zxing.DecodeHintType
import com.google.zxing.MultiFormatReader
import com.google.zxing.NotFoundException
import com.google.zxing.PlanarYUVLuminanceSource
import com.google.zxing.common.HybridBinarizer
import java.util.EnumMap
import kotlin.math.abs

/**
 * Pure JVM-testable Camera2 TextureView center-crop transform calculator using BOTH
 * `CameraCharacteristics.SENSOR_ORIENTATION` and the active display rotation so portrait phones,
 * landscape tablets, and foldables never suffer stretched or sideways QR camera previews.
 */
internal data class QrPreviewTransformParams(
    val rotationDegrees: Float,
    val scaleX: Float,
    val scaleY: Float,
    val swapBufferDimensions: Boolean
)

internal object QrPreviewTransformCalculator {
    fun surfaceRotationToDegrees(surfaceRotation: Int): Int = when (surfaceRotation) {
        Surface.ROTATION_90 -> 90
        Surface.ROTATION_180 -> 180
        Surface.ROTATION_270 -> 270
        else -> 0
    }

    /**
     * Computes rotation & center-crop scale for a `TextureView` receiving Camera2 buffers of
     * `(bufferWidth x bufferHeight)` from a camera sensor mounted at [sensorOrientationDegrees]
     * while the display is rotated by [displayRotationDegrees].
     */
    fun compute(
        viewWidth: Int,
        viewHeight: Int,
        bufferWidth: Int,
        bufferHeight: Int,
        displayRotationDegrees: Int,
        sensorOrientationDegrees: Int,
        isFrontFacing: Boolean = false
    ): QrPreviewTransformParams {
        if (viewWidth <= 0 || viewHeight <= 0 || bufferWidth <= 0 || bufferHeight <= 0) {
            return QrPreviewTransformParams(0f, 1f, 1f, false)
        }
        val normSensor = ((sensorOrientationDegrees % 360) + 360) % 360
        val normDisplay = ((displayRotationDegrees % 360) + 360) % 360

        // TextureView automatically compensates for the sensor orientation relative to natural
        // portrait/landscape display orientation; we apply the residual display rotation relative
        // to the sensor axis so landscape tablets (sensor=0 or 90) and portrait phones align cleanly.
        val relativeDegrees = if (isFrontFacing) {
            (normSensor + normDisplay) % 360
        } else {
            (normSensor - normDisplay + 360) % 360
        }
        val swapDims = (relativeDegrees == 90 || relativeDegrees == 270)

        // Effective upright camera aspect in view coordinates
        val effectiveW = if (swapDims) bufferHeight.toFloat() else bufferWidth.toFloat()
        val effectiveH = if (swapDims) bufferWidth.toFloat() else bufferHeight.toFloat()

        val viewW = viewWidth.toFloat()
        val viewH = viewHeight.toFloat()
        val fillScale = maxOf(viewW / effectiveW, viewH / effectiveH)
        val scaledW = effectiveW * fillScale
        val scaledH = effectiveH * fillScale

        // Camera2 SurfaceTexture always orients buffers for Display.ROTATION_0 regardless of
        // SENSOR_ORIENTATION, so display rotation maps directly to TextureView post-rotation.
        val textureRotate = when (normDisplay) {
            90 -> -90f
            180 -> 180f
            270 -> 90f
            else -> 0f
        }
        return QrPreviewTransformParams(
            rotationDegrees = textureRotate,
            scaleX = scaledW / viewW,
            scaleY = scaledH / viewH,
            swapBufferDimensions = swapDims
        )
    }

    /**
     * Computes viewfinder square side using `minOf(width, height)` so landscape tablets/foldables
     * never overflow vertically into top/bottom chrome.
     */
    fun computeViewfinderSidePx(widthPx: Float, heightPx: Float, maxSidePx: Float): Float {
        val minEdge = minOf(widthPx, heightPx).coerceAtLeast(0f)
        return minOf(minEdge * 0.68f, maxSidePx)
    }
}

/**
 * Full-screen OLED QR scanner backed by native Android Camera2 + TextureView + ImageReader
 * (`YUV_420_888` Y-plane -> ZXing `PlanarYUVLuminanceSource`). Zero Play Services / CameraX.
 */
@Composable
fun VelaQrScannerOverlay(
    onPairingScanned: (VelaPairingPayload) -> Unit,
    onDismiss: () -> Unit,
    onPasteInstead: (() -> Unit)? = null
) {
    val context = LocalContext.current
    val hostView = LocalView.current
    val lifecycleOwner = LocalLifecycleOwner.current

    var hasCameraPermission by remember {
        mutableStateOf(
            ContextCompat.checkSelfPermission(context, Manifest.permission.CAMERA) ==
                PackageManager.PERMISSION_GRANTED
        )
    }
    var cameraError by remember { mutableStateOf<String?>(null) }
    var invalidQrHint by remember { mutableStateOf<String?>(null) }
    var isResumed by remember { mutableStateOf(true) }

    val permissionLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.RequestPermission()
    ) { granted ->
        hasCameraPermission = granted
        if (!granted) {
            cameraError = context.getString(R.string.qr_error_no_permission)
        } else {
            cameraError = null
        }
    }

    LaunchedEffect(Unit) {
        if (!hasCameraPermission) {
            permissionLauncher.launch(Manifest.permission.CAMERA)
        }
    }

    LaunchedEffect(invalidQrHint) {
        if (invalidQrHint != null) {
            kotlinx.coroutines.delay(2200L)
            invalidQrHint = null
        }
    }

    DisposableEffect(lifecycleOwner) {
        val observer = LifecycleEventObserver { _, event ->
            when (event) {
                Lifecycle.Event.ON_RESUME -> isResumed = true
                Lifecycle.Event.ON_PAUSE -> isResumed = false
                else -> Unit
            }
        }
        lifecycleOwner.lifecycle.addObserver(observer)
        onDispose { lifecycleOwner.lifecycle.removeObserver(observer) }
    }

    BackHandler(onBack = onDismiss)

    val latestOnScanned by rememberUpdatedState(onPairingScanned)

    Box(
        modifier = Modifier
            .fillMaxSize()
            .background(VelaColors.OledBlack)
    ) {
        if (hasCameraPermission && cameraError == null) {
            Camera2QrPreview(
                active = isResumed,
                onPayloadScanned = { payload ->
                    VelaHaptics.confirm(hostView)
                    latestOnScanned(payload)
                },
                onInvalidQrDetected = { invalidQrHint = context.getString(R.string.qr_error_invalid_code) },
                onCameraError = { err -> cameraError = err }
            )

            // Translucent OLED scrim with rounded cutout & Abyssal Cyan corner brackets
            QrViewfinderMask(modifier = Modifier.fillMaxSize())
        } else {
            Column(
                modifier = Modifier
                    .align(Alignment.Center)
                    .padding(horizontal = 32.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.spacedBy(14.dp)
            ) {
                Icon(
                    imageVector = VelaIcons.QrCode,
                    contentDescription = null,
                    tint = VelaColors.TextSecondary,
                    modifier = Modifier.size(44.dp)
                )
                Text(
                    text = cameraError ?: stringResource(R.string.qr_permission_rationale),
                    fontSize = 15.sp,
                    color = VelaColors.TextPrimary,
                    textAlign = TextAlign.Center
                )
                Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                    if (!hasCameraPermission) {
                        Button(
                            onClick = { permissionLauncher.launch(Manifest.permission.CAMERA) },
                            colors = ButtonDefaults.buttonColors(containerColor = VelaColors.AccentCyan),
                            shape = RoundedCornerShape(22.dp)
                        ) {
                            Text(stringResource(R.string.qr_grant_camera), color = VelaColors.OnAccent, fontWeight = FontWeight.SemiBold)
                        }
                    }
                    if (onPasteInstead != null) {
                        OutlinedButton(
                            onClick = onPasteInstead,
                            shape = RoundedCornerShape(22.dp),
                            border = BorderStroke(1.dp, VelaColors.HairlineStrong)
                        ) {
                            Text(stringResource(R.string.main_paste_pairing_code), color = VelaColors.TextPrimary)
                        }
                    }
                }
            }
        }

        // Top Bar: Title + Close × button
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .statusBarsPadding()
                .padding(horizontal = 20.dp, vertical = 14.dp),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically
        ) {
            Surface(
                color = VelaColors.GlassPillHigh,
                shape = RoundedCornerShape(20.dp),
                border = BorderStroke(1.dp, VelaColors.Hairline)
            ) {
                Text(
                    text = stringResource(R.string.main_scan_qr_pair),
                    fontSize = 15.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = VelaColors.TextPrimary,
                    modifier = Modifier.padding(horizontal = 14.dp, vertical = 8.dp)
                )
            }

            Surface(
                color = VelaColors.GlassPillHigh,
                shape = CircleShape,
                border = BorderStroke(1.dp, VelaColors.Hairline),
                modifier = Modifier
                    .size(48.dp)
                    .clip(CircleShape)
                    .clickable(onClick = onDismiss)
            ) {
                Box(contentAlignment = Alignment.Center) {
                    Icon(
                        imageVector = VelaIcons.CloseX,
                        contentDescription = stringResource(R.string.qr_cd_close),
                        tint = VelaColors.TextPrimary,
                        modifier = Modifier.size(20.dp)
                    )
                }
            }
        }

        // Bottom Hint Pill + Optional Paste Fallback
        Column(
            modifier = Modifier
                .align(Alignment.BottomCenter)
                .navigationBarsPadding()
                .padding(horizontal = 24.dp, vertical = 28.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(12.dp)
        ) {
            Surface(
                color = VelaColors.GlassPillHigh,
                shape = RoundedCornerShape(22.dp),
                border = BorderStroke(
                    1.dp,
                    if (invalidQrHint != null) VelaColors.DestructiveRed else VelaColors.Hairline
                )
            ) {
                Text(
                    text = invalidQrHint ?: stringResource(R.string.qr_hint_align),
                    fontSize = 14.sp,
                    fontWeight = FontWeight.Medium,
                    color = if (invalidQrHint != null) VelaColors.DestructiveRed else VelaColors.TextPrimary,
                    textAlign = TextAlign.Center,
                    modifier = Modifier.padding(horizontal = 18.dp, vertical = 10.dp)
                )
            }

            if (onPasteInstead != null) {
                Surface(
                    color = VelaColors.GlassPill,
                    shape = RoundedCornerShape(20.dp),
                    border = BorderStroke(1.dp, VelaColors.Hairline),
                    modifier = Modifier
                        .clip(RoundedCornerShape(20.dp))
                        .clickable(onClick = onPasteInstead)
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 14.dp, vertical = 8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp)
                    ) {
                        Icon(
                            imageVector = VelaIcons.Clipboard,
                            contentDescription = null,
                            tint = VelaColors.TextSecondary,
                            modifier = Modifier.size(16.dp)
                        )
                        Text(
                            text = stringResource(R.string.qr_paste_instead),
                            fontSize = 13.sp,
                            color = VelaColors.TextSecondary
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun QrViewfinderMask(modifier: Modifier = Modifier) {
    Canvas(
        modifier = modifier.graphicsLayer {
            compositingStrategy = CompositingStrategy.Offscreen
        }
    ) {
        val frameSide = QrPreviewTransformCalculator.computeViewfinderSidePx(
            widthPx = size.width,
            heightPx = size.height,
            maxSidePx = 260.dp.toPx()
        )
        val left = (size.width - frameSide) / 2f
        val verticalShift = if (size.height > size.width) 24.dp.toPx() else 0f
        val top = ((size.height - frameSide) / 2f - verticalShift)
            .coerceIn(16.dp.toPx(), (size.height - frameSide - 16.dp.toPx()).coerceAtLeast(16.dp.toPx()))
        val cutoutCorner = 22.dp.toPx()

        // Translucent OLED scrim
        drawRect(color = Color(0xA6000000))

        // Clear rounded viewfinder window
        drawRoundRect(
            color = Color.Transparent,
            topLeft = Offset(left, top),
            size = ComposeSize(frameSide, frameSide),
            cornerRadius = CornerRadius(cutoutCorner, cutoutCorner),
            blendMode = BlendMode.Clear
        )

        // Subtle inner hairline border
        drawRoundRect(
            color = Color(0x33FFFFFF),
            topLeft = Offset(left, top),
            size = ComposeSize(frameSide, frameSide),
            cornerRadius = CornerRadius(cutoutCorner, cutoutCorner),
            style = Stroke(width = 1.dp.toPx())
        )

        // Rounded Abyssal Cyan corner brackets
        val strokePx = 3.5.dp.toPx()
        val arm = 28.dp.toPx()
        val r = cutoutCorner
        val right = left + frameSide
        val bottom = top + frameSide
        val bracketStroke = Stroke(width = strokePx, cap = StrokeCap.Round)

        val tl = Path().apply {
            moveTo(left, top + arm)
            lineTo(left, top + r)
            arcTo(Rect(left, top, left + 2 * r, top + 2 * r), 180f, 90f, false)
            lineTo(left + arm, top)
        }
        val tr = Path().apply {
            moveTo(right - arm, top)
            lineTo(right - r, top)
            arcTo(Rect(right - 2 * r, top, right, top + 2 * r), 270f, 90f, false)
            lineTo(right, top + arm)
        }
        val br = Path().apply {
            moveTo(right, bottom - arm)
            lineTo(right, bottom - r)
            arcTo(Rect(right - 2 * r, bottom - 2 * r, right, bottom), 0f, 90f, false)
            lineTo(right - arm, bottom)
        }
        val bl = Path().apply {
            moveTo(left + arm, bottom)
            lineTo(left + r, bottom)
            arcTo(Rect(left, bottom - 2 * r, left + 2 * r, bottom), 90f, 90f, false)
            lineTo(left, bottom - arm)
        }

        drawPath(tl, color = VelaColors.AccentCyan, style = bracketStroke)
        drawPath(tr, color = VelaColors.AccentCyan, style = bracketStroke)
        drawPath(br, color = VelaColors.AccentCyan, style = bracketStroke)
        drawPath(bl, color = VelaColors.AccentCyan, style = bracketStroke)
    }
}

@Composable
private fun Camera2QrPreview(
    active: Boolean,
    onPayloadScanned: (VelaPairingPayload) -> Unit,
    onInvalidQrDetected: () -> Unit,
    onCameraError: (String) -> Unit
) {
    val context = LocalContext.current
    val controller = remember {
        Camera2QrController(
            context = context.applicationContext,
            onPayloadScanned = onPayloadScanned,
            onInvalidQrDetected = onInvalidQrDetected,
            onCameraError = onCameraError
        )
    }

    LaunchedEffect(active) {
        controller.setActive(active)
    }

    DisposableEffect(controller) {
        onDispose { controller.release() }
    }

    AndroidView(
        modifier = Modifier.fillMaxSize(),
        factory = { ctx ->
            TextureView(ctx).apply {
                surfaceTextureListener = controller.surfaceTextureListener
                controller.attachTextureView(this)
            }
        }
    )
}

private class Camera2QrController(
    private val context: Context,
    private val onPayloadScanned: (VelaPairingPayload) -> Unit,
    private val onInvalidQrDetected: () -> Unit,
    private val onCameraError: (String) -> Unit
) {
    private val mainHandler = Handler(Looper.getMainLooper())
    private var bgThread: HandlerThread? = null
    private var bgHandler: Handler? = null

    private var textureView: TextureView? = null
    private var previewSize: Size = Size(1280, 720)
    private var analysisSize: Size = Size(1280, 720)
    private var sensorOrientation: Int = 90
    private var isFrontFacing: Boolean = false

    private var cameraDevice: CameraDevice? = null
    private var captureSession: CameraCaptureSession? = null
    private var imageReader: ImageReader? = null
    private var previewSurface: Surface? = null

    @Volatile
    private var active: Boolean = true
    @Volatile
    private var released: Boolean = false
    @Volatile
    private var deliveredResult: Boolean = false

    private var lastDecodeElapsedMs: Long = 0L
    private var yBuffer: ByteArray = ByteArray(0)
    private var rowBuffer: ByteArray = ByteArray(0)

    private val qrReader = MultiFormatReader().apply {
        val hints = EnumMap<DecodeHintType, Any>(DecodeHintType::class.java)
        hints[DecodeHintType.POSSIBLE_FORMATS] = listOf(BarcodeFormat.QR_CODE)
        hints[DecodeHintType.TRY_HARDER] = true
        setHints(hints)
    }

    val surfaceTextureListener = object : TextureView.SurfaceTextureListener {
        override fun onSurfaceTextureAvailable(surface: SurfaceTexture, width: Int, height: Int) {
            configureTransform(width, height)
            if (active && !released) {
                openCamera()
            }
        }

        override fun onSurfaceTextureSizeChanged(surface: SurfaceTexture, width: Int, height: Int) {
            configureTransform(width, height)
        }

        override fun onSurfaceTextureDestroyed(surface: SurfaceTexture): Boolean {
            closeCamera()
            return true
        }

        override fun onSurfaceTextureUpdated(surface: SurfaceTexture) = Unit
    }

    fun attachTextureView(view: TextureView) {
        textureView = view
        if (view.isAvailable && active && !released) {
            configureTransform(view.width, view.height)
            openCamera()
        }
    }

    fun setActive(isActive: Boolean) {
        active = isActive
        if (released) return
        if (isActive) {
            val tv = textureView
            if (tv != null && tv.isAvailable) {
                openCamera()
            }
        } else {
            closeCamera()
        }
    }

    private fun ensureBackgroundThread(): Handler {
        bgHandler?.let { return it }
        val thread = HandlerThread("VelaQrCamera2").apply { start() }
        bgThread = thread
        return Handler(thread.looper).also { bgHandler = it }
    }

    @SuppressLint("MissingPermission")
    private fun openCamera() {
        if (released || !active || deliveredResult || cameraDevice != null) return
        val tv = textureView ?: return
        if (!tv.isAvailable) return

        val handler = ensureBackgroundThread()
        val manager = context.getSystemService(Context.CAMERA_SERVICE) as? CameraManager
        if (manager == null) {
            mainHandler.post { onCameraError(context.getString(R.string.qr_error_camera_service)) }
            return
        }

        try {
            val cameraId = selectCameraId(manager)
            if (cameraId == null) {
                mainHandler.post { onCameraError(context.getString(R.string.qr_error_no_camera)) }
                return
            }

            val characteristics = manager.getCameraCharacteristics(cameraId)
            sensorOrientation = characteristics.get(CameraCharacteristics.SENSOR_ORIENTATION) ?: 90
            isFrontFacing = characteristics.get(CameraCharacteristics.LENS_FACING) ==
                CameraCharacteristics.LENS_FACING_FRONT

            val map = characteristics.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP)
            if (map == null) {
                mainHandler.post { onCameraError(context.getString(R.string.qr_error_camera_config)) }
                return
            }

            analysisSize = chooseOptimalSize(
                map.getOutputSizes(ImageFormat.YUV_420_888),
                targetWidth = 1280,
                targetHeight = 720,
                maxWidth = 1280
            )
            previewSize = chooseOptimalSize(
                map.getOutputSizes(SurfaceTexture::class.java),
                targetWidth = 1920,
                targetHeight = 1080,
                maxWidth = 1920,
                preferredRatio = analysisSize.width.toFloat() / analysisSize.height.toFloat()
            )
            mainHandler.post {
                val view = textureView ?: return@post
                if (view.width > 0 && view.height > 0) {
                    configureTransform(view.width, view.height)
                }
            }

            manager.openCamera(
                cameraId,
                object : CameraDevice.StateCallback() {
                    override fun onOpened(camera: CameraDevice) {
                        if (released || !active || deliveredResult) {
                            camera.close()
                            return
                        }
                        cameraDevice = camera
                        createCaptureSession(camera, handler)
                    }

                    override fun onDisconnected(camera: CameraDevice) {
                        camera.close()
                        if (cameraDevice === camera) cameraDevice = null
                    }

                    override fun onError(camera: CameraDevice, error: Int) {
                        camera.close()
                        if (cameraDevice === camera) cameraDevice = null
                        mainHandler.post { onCameraError(context.getString(R.string.qr_error_camera_start_format, error)) }
                    }
                },
                handler
            )
        } catch (se: SecurityException) {
            mainHandler.post { onCameraError(context.getString(R.string.qr_error_no_permission)) }
        } catch (t: Throwable) {
            Log.w(TAG, "openCamera failed", t)
            mainHandler.post { onCameraError(context.getString(R.string.qr_error_camera_open_format, t.message ?: context.getString(R.string.common_unknown_error))) }
        }
    }

    private fun createCaptureSession(camera: CameraDevice, handler: Handler) {
        val tv = textureView ?: return
        val surfaceTexture = tv.surfaceTexture ?: return
        surfaceTexture.setDefaultBufferSize(previewSize.width, previewSize.height)
        val surface = Surface(surfaceTexture)
        previewSurface = surface

        val reader = ImageReader.newInstance(
            analysisSize.width,
            analysisSize.height,
            ImageFormat.YUV_420_888,
            2
        ).apply {
            setOnImageAvailableListener({ ir ->
                val image = ir.acquireLatestImage() ?: return@setOnImageAvailableListener
                try {
                    processImage(image)
                } finally {
                    image.close()
                }
            }, handler)
        }
        imageReader = reader

        try {
            val requestBuilder = camera.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW).apply {
                addTarget(surface)
                addTarget(reader.surface)
                set(CaptureRequest.CONTROL_AF_MODE, CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE)
                set(CaptureRequest.CONTROL_AE_MODE, CaptureRequest.CONTROL_AE_MODE_ON)
            }

            @Suppress("DEPRECATION")
            camera.createCaptureSession(
                listOf(surface, reader.surface),
                object : CameraCaptureSession.StateCallback() {
                    override fun onConfigured(session: CameraCaptureSession) {
                        if (released || !active || deliveredResult) {
                            session.close()
                            return
                        }
                        captureSession = session
                        try {
                            session.setRepeatingRequest(requestBuilder.build(), null, handler)
                        } catch (t: Throwable) {
                            Log.w(TAG, "setRepeatingRequest failed", t)
                        }
                    }

                    override fun onConfigureFailed(session: CameraCaptureSession) {
                        mainHandler.post { onCameraError(context.getString(R.string.qr_error_session_config)) }
                    }
                },
                handler
            )
        } catch (t: Throwable) {
            Log.w(TAG, "createCaptureSession failed", t)
            mainHandler.post { onCameraError(context.getString(R.string.qr_error_preview_start)) }
        }
    }

    private fun processImage(image: Image) {
        if (released || !active || deliveredResult) return
        val now = SystemClock.elapsedRealtime()
        if (now - lastDecodeElapsedMs < DECODE_INTERVAL_MS) return
        lastDecodeElapsedMs = now

        val width = image.width
        val height = image.height
        if (width <= 0 || height <= 0) return

        val yBytes = extractYPlane(image, width, height)
        val source = PlanarYUVLuminanceSource(
            yBytes,
            width,
            height,
            0,
            0,
            width,
            height,
            false
        )

        val decodedText = decodeQr(source) ?: decodeQr(source.invert()) ?: return
        val payload = VelaPairingPayload.parse(decodedText)
        if (payload != null) {
            deliveredResult = true
            mainHandler.post {
                closeCamera()
                onPayloadScanned(payload)
            }
        } else {
            mainHandler.post { onInvalidQrDetected() }
        }
    }

    private fun decodeQr(source: com.google.zxing.LuminanceSource): String? {
        return try {
            qrReader.decodeWithState(BinaryBitmap(HybridBinarizer(source))).text
        } catch (_: NotFoundException) {
            null
        } catch (_: Throwable) {
            null
        } finally {
            qrReader.reset()
        }
    }

    private fun extractYPlane(image: Image, width: Int, height: Int): ByteArray {
        val needed = width * height
        if (yBuffer.size != needed) {
            yBuffer = ByteArray(needed)
        }
        val plane = image.planes[0]
        val buffer = plane.buffer
        buffer.rewind()
        val rowStride = plane.rowStride
        val pixelStride = plane.pixelStride

        if (pixelStride == 1 && rowStride == width) {
            buffer.get(yBuffer, 0, minOf(needed, buffer.remaining()))
        } else {
            if (rowBuffer.size < rowStride) {
                rowBuffer = ByteArray(rowStride)
            }
            for (row in 0 until height) {
                val remaining = buffer.remaining()
                if (remaining <= 0) break
                val toRead = minOf(rowStride, remaining)
                buffer.get(rowBuffer, 0, toRead)
                if (pixelStride == 1) {
                    System.arraycopy(rowBuffer, 0, yBuffer, row * width, minOf(width, toRead))
                } else {
                    var dst = row * width
                    var src = 0
                    var col = 0
                    while (col < width && src < toRead) {
                        yBuffer[dst++] = rowBuffer[src]
                        src += pixelStride
                        col++
                    }
                }
            }
        }
        return yBuffer
    }

    private fun configureTransform(viewWidth: Int, viewHeight: Int) {
        val tv = textureView ?: return
        if (viewWidth <= 0 || viewHeight <= 0) return

        val surfaceRotation = tv.display?.rotation
            ?: VelaHardwareCapabilities.resolveDisplay(context)?.rotation
            ?: Surface.ROTATION_0
        val displayDegrees = QrPreviewTransformCalculator.surfaceRotationToDegrees(surfaceRotation)

        val params = QrPreviewTransformCalculator.compute(
            viewWidth = viewWidth,
            viewHeight = viewHeight,
            bufferWidth = previewSize.width,
            bufferHeight = previewSize.height,
            displayRotationDegrees = displayDegrees,
            sensorOrientationDegrees = sensorOrientation,
            isFrontFacing = isFrontFacing
        )

        val matrix = Matrix()
        val viewRect = RectF(0f, 0f, viewWidth.toFloat(), viewHeight.toFloat())
        val centerX = viewRect.centerX()
        val centerY = viewRect.centerY()

        if (params.rotationDegrees == 90f || params.rotationDegrees == -90f) {
            val effectiveW = if (params.swapBufferDimensions) previewSize.height.toFloat() else previewSize.width.toFloat()
            val effectiveH = if (params.swapBufferDimensions) previewSize.width.toFloat() else previewSize.height.toFloat()
            val bufferRect = RectF(0f, 0f, effectiveH, effectiveW)
            bufferRect.offset(centerX - bufferRect.centerX(), centerY - bufferRect.centerY())
            matrix.setRectToRect(viewRect, bufferRect, Matrix.ScaleToFit.FILL)
            val fillScale = maxOf(
                viewWidth.toFloat() / effectiveW,
                viewHeight.toFloat() / effectiveH
            )
            matrix.postScale(fillScale, fillScale, centerX, centerY)
            matrix.postRotate(params.rotationDegrees, centerX, centerY)
        } else {
            matrix.setScale(params.scaleX, params.scaleY, centerX, centerY)
            if (params.rotationDegrees != 0f) {
                matrix.postRotate(params.rotationDegrees, centerX, centerY)
            }
        }
        tv.setTransform(matrix)
    }

    private fun closeCamera() {
        try {
            captureSession?.close()
        } catch (_: Throwable) {
        }
        captureSession = null

        try {
            cameraDevice?.close()
        } catch (_: Throwable) {
        }
        cameraDevice = null

        try {
            imageReader?.close()
        } catch (_: Throwable) {
        }
        imageReader = null

        try {
            previewSurface?.release()
        } catch (_: Throwable) {
        }
        previewSurface = null
    }

    fun release() {
        released = true
        active = false
        closeCamera()
        bgThread?.quitSafely()
        bgThread = null
        bgHandler = null
        textureView = null
    }

    private fun selectCameraId(manager: CameraManager): String? {
        var fallback: String? = null
        for (id in manager.cameraIdList) {
            if (fallback == null) fallback = id
            val facing = manager.getCameraCharacteristics(id)
                .get(CameraCharacteristics.LENS_FACING)
            if (facing == CameraCharacteristics.LENS_FACING_BACK) {
                return id
            }
        }
        return fallback
    }

    private fun chooseOptimalSize(
        choices: Array<Size>?,
        targetWidth: Int,
        targetHeight: Int,
        maxWidth: Int,
        preferredRatio: Float = targetWidth.toFloat() / targetHeight.toFloat()
    ): Size {
        if (choices.isNullOrEmpty()) return Size(targetWidth, targetHeight)
        val filtered = choices.filter { it.width in 480..maxWidth && it.height >= 360 }
        val pool = filtered.ifEmpty { choices.toList() }
        return pool.minByOrNull { s ->
            val ratioPenalty = abs((s.width.toFloat() / s.height.toFloat()) - preferredRatio) * 1000f
            val sizePenalty = abs(s.width - targetWidth) + abs(s.height - targetHeight)
            ratioPenalty + sizePenalty
        } ?: Size(targetWidth, targetHeight)
    }

    companion object {
        private const val TAG = "VelaQrScanner"
        private const val DECODE_INTERVAL_MS = 100L
    }
}
