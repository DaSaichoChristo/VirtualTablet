package dev.virtualtablet

import android.app.Activity
import android.graphics.Color
import android.graphics.Point
import android.hardware.display.DisplayManager
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.view.Display
import android.view.Gravity
import android.view.KeyEvent
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.WindowInsets
import android.view.WindowInsetsController
import android.view.WindowManager
import android.view.inputmethod.InputMethodManager
import android.widget.FrameLayout
import android.widget.TextView
import dev.virtualtablet.input.InputController
import dev.virtualtablet.input.InputGrant
import dev.virtualtablet.stream.DeviceSummary
import dev.virtualtablet.stream.StreamListener
import dev.virtualtablet.stream.StreamSession
import dev.virtualtablet.stream.StreamStats
import kotlin.math.abs
import kotlin.math.round

/**
 * Full-screen viewer for a Virtual Tablet stream.
 *
 * Started by vt-host with `--ei port`, `--es token` and optional `--ez show_stats`.
 * `close_on_end` (default true) finishes the activity when the stream ends or the
 * connection is lost instead of reconnecting.
 * The activity owns the SurfaceView and UI only; transport, decoding and reconnects
 * live in StreamSession.
 */
class MainActivity : Activity(), SurfaceHolder.Callback {
    private lateinit var surfaceView: SurfaceView
    private lateinit var statsView: TextView
    private lateinit var inputController: InputController
    private val mainHandler = Handler(Looper.getMainLooper())

    private var port = 27100
    private var token = ""
    private var showStats = true
    private var closeOnEnd = true

    private var session: StreamSession? = null
    private var streamActive = false
    private var streamFps = 0
    private var resumed = false
    private var surfaceReady = false
    private var surfaceRecreated = false
    private var surfaceWidth = 0
    private var surfaceHeight = 0
    @Volatile
    private var currentSurface: Surface? = null

    private val listener = object : StreamListener {
        override fun onWaiting(message: String) {
            mainHandler.post {
                if (isFinishing || isDestroyed || !resumed) return@post
                streamActive = false
                inputController.setStreamActive(false)
                statsView.text = message
                statsView.visibility = TextView.VISIBLE
            }
        }

        override fun onStreamStarted(
            width: Int,
            height: Int,
            fps: Int,
            decoderName: String,
            sessionId: String?
        ) {
            Log.i(
                TAG,
                "stream started: ${width}x${height}@$fps decoder=$decoderName " +
                    "surface=${surfaceWidth}x${surfaceHeight} session=${sessionId ?: "-"}"
            )
            mainHandler.post {
                if (isFinishing || isDestroyed) {
                    Log.w(TAG, "stream started callback ignored: activity finishing/destroyed")
                    return@post
                }
                if (!resumed) {
                    Log.w(TAG, "stream started callback ignored: activity not resumed")
                    return@post
                }
                if (!streamActive) {
                    streamActive = true
                    statsView.text = ""
                    if (!showStats) statsView.visibility = TextView.GONE
                }
                streamFps = fps
                inputController.onStreamStarted(width, height)
                // Re-apply on every (re)connect, not only the first: the panel
                // mode may have been reverted while disconnected, and applyRefreshRate
                // always logs what it did, so each stream start leaves a log trail.
                applyRefreshRate(width, height, fps)
                applySurfaceFrameRate(fps)
            }
        }

        override fun onStats(stats: StreamStats) {
            if (!showStats) return
            val sessionId = stats.sessionId
            val text = buildString {
                append(String.format(java.util.Locale.US, "%.1f fps", stats.shownFps))
                append(String.format(java.util.Locale.US, "  |  decode %.1f ms avg / %.1f ms max", stats.decodeAvgMs, stats.decodeMaxMs))
                append("\nin ${stats.framesReceived}  shown ${stats.framesRendered}  dropped ${stats.framesDropped}")
                append("\n${stats.codecName}")
                if (sessionId != null) {
                    append("\nsession $sessionId")
                }
            }
            mainHandler.post {
                if (isFinishing || isDestroyed || !resumed) return@post
                if (showStats) {
                    statsView.visibility = TextView.VISIBLE
                    statsView.text = text
                }
            }
        }

        override fun onFatal(message: String) {
            Log.e(TAG, "fatal: $message")
            mainHandler.post {
                if (isFinishing || isDestroyed || !resumed) return@post
                streamActive = false
                inputController.setStreamActive(false)
                statsView.visibility = TextView.VISIBLE
                statsView.text = "Stream failed\n$message"
            }
        }

        override fun onClosed(reason: String) {
            Log.i(TAG, "onClosed: reason=$reason — finishing activity")
            mainHandler.post {
                if (isFinishing || isDestroyed) return@post
                finish()
            }
        }

        override fun onInputGranted(grant: InputGrant?) {
            mainHandler.post {
                if (isFinishing || isDestroyed || !resumed) return@post
                if (session == null) return@post
                inputController.onInputGranted(grant)
            }
        }
    }

    @Suppress("DEPRECATION")
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        port = intent.getIntExtra("port", 27100)
        token = intent.getStringExtra("token") ?: ""
        showStats = intent.getBooleanExtra("show_stats", true)
        closeOnEnd = intent.getBooleanExtra("close_on_end", true)

        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        window.setDecorFitsSystemWindows(false)
        // Let the video draw edge-to-edge on the tablet's cutout/rounded corners
        // while the stats overlay stays padded inside the safe area below.
        window.attributes = window.attributes.apply {
            layoutInDisplayCutoutMode =
                WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS
        }

        val root = FrameLayout(this)
        surfaceView = SurfaceView(this)
        inputController = InputController(surfaceView)
        surfaceView.holder.addCallback(this)
        root.addView(
            surfaceView,
            FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT
            )
        )

        statsView = TextView(this).apply {
            setTextColor(Color.WHITE)
            textSize = 14f
            setShadowLayer(3f, 0f, 0f, Color.BLACK)
            // A subtle scrim keeps the overlay legible over bright desktop content.
            setBackgroundColor(Color.argb(150, 0, 0, 0))
            setPadding(STATS_PADDING_H, STATS_PADDING_V, STATS_PADDING_H, STATS_PADDING_V)
            text = "Virtual Tablet — waiting for surface\nport $port\nlast error: none"
            // Never steal touch/stylus input from the video surface.
            isClickable = false
            isLongClickable = false
            isFocusable = false
        }
        root.addView(
            statsView,
            FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.TOP or Gravity.START
            )
        )
        // Keep the overlay clear of cutouts, status bar and navigation bar insets
        // while the SurfaceView itself remains full-bleed underneath.
        root.setOnApplyWindowInsetsListener { _, insets ->
            val safe = insets.getInsets(
                WindowInsets.Type.systemBars() or WindowInsets.Type.displayCutout()
            )
            statsView.setPadding(
                STATS_PADDING_H + safe.left,
                STATS_PADDING_V + safe.top,
                STATS_PADDING_H + safe.right,
                STATS_PADDING_V + safe.bottom
            )
            insets
        }
        setContentView(root)
        hideSystemBars()
    }

    private fun hideSystemBars() {
        // Use the decor view: this tablet's ROM throws if Window.getInsetsController()
        // is called before the decor view has been installed.
        val controller = window.decorView.windowInsetsController ?: return
        controller.hide(WindowInsets.Type.systemBars())
        controller.systemBarsBehavior =
            WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
    }

    /**
     * M5 hardware keyboard capture: translate mapped hardware keys to evdev and
     * enqueue them through InputController. Unmapped/system keys fall through
     * to the platform. A captured hardware key never opens the soft keyboard.
     */
    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        if (::inputController.isInitialized && inputController.onKeyEvent(event)) {
            suppressSoftKeyboard()
            return true
        }
        return super.dispatchKeyEvent(event)
    }

    private fun suppressSoftKeyboard() {
        try {
            val imm = getSystemService(InputMethodManager::class.java) ?: return
            if (imm.isAcceptingText) {
                imm.hideSoftInputFromWindow(surfaceView.windowToken, 0)
            }
        } catch (_: Throwable) {
        }
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) {
            hideSystemBars()
        } else if (::inputController.isInitialized) {
            inputController.cancelAll("focus_lost")
        }
    }

    /**
     * Resolve the display this activity is on.
     *
     * Prefers [Activity.getDisplay]; if that returns null or throws on a given
     * OEM/ROM, falls back to the default display via [DisplayManager]. Each
     * source is tried independently so one failing source cannot abort the
     * other. Returns null only if no display could be obtained at all.
     */
    private fun resolveDisplay(): Display? {
        try {
            display?.let { return it }
            Log.w(TAG, "resolveDisplay: Activity.getDisplay() returned null, trying DisplayManager")
        } catch (error: Throwable) {
            Log.w(
                TAG,
                "resolveDisplay: Activity.getDisplay() failed " +
                    "(${error.javaClass.simpleName}: ${error.message}), trying DisplayManager"
            )
        }
        try {
            getSystemService(DisplayManager::class.java)
                ?.getDisplay(Display.DEFAULT_DISPLAY)
                ?.let { return it }
        } catch (error: Throwable) {
            Log.w(TAG, "resolveDisplay: DisplayManager.getDisplay() failed: ${error.javaClass.simpleName}: ${error.message}")
        }
        return null
    }

    /**
     * Prefer a panel mode whose refresh rate matches the stream. This tablet
     * otherwise stays at 90 Hz for a 60 fps stream, which can add judder.
     * Best effort: leave the display alone if no matching mode exists or the
     * OEM rejects the change. Every path logs under the "applyRefreshRate:"
     * prefix (tag VTMain) so logcat shows whether the request was applied,
     * already active, had no matching mode, or failed.
     */
    /**
     * Best-effort hint to the compositor/display pipeline that the surface
     * content is produced at [fps] (API 30+). Some OEM ROMs reject the call or
     * expose an invalid surface, so failures are logged and ignored.
     */
    private fun applySurfaceFrameRate(fps: Int) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) {
            Log.i(TAG, "setFrameRate: skipped fps=$fps (requires API 30)")
            return
        }
        try {
            val target = surfaceView.holder.surface
            if (target == null || !target.isValid) {
                Log.w(TAG, "setFrameRate: skipped fps=$fps (surface not valid)")
                return
            }
            target.setFrameRate(fps.toFloat(), Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE)
            Log.i(
                TAG,
                "setFrameRate: applied fps=$fps compatibility=FIXED_SOURCE " +
                    "surfaceValid=${target.isValid}"
            )
        } catch (error: Throwable) {
            Log.w(
                TAG,
                "setFrameRate: failed fps=$fps ${error.javaClass.simpleName}: ${error.message}"
            )
        }
    }

    private fun applyRefreshRate(width: Int, height: Int, fps: Int) {
        // Unconditional entry line: distinguishes "never called" from
        // "called but no matching mode / OEM rejected it" in logcat.
        Log.i(TAG, "applyRefreshRate: stream=${width}x${height}@$fps")
        try {
            val currentDisplay = resolveDisplay()
            if (currentDisplay == null) {
                Log.w(TAG, "applyRefreshRate: result=no-display stream=${width}x${height}@$fps")
                return
            }
            val currentMode: Display.Mode? = currentDisplay.mode
            if (currentMode == null) {
                Log.w(TAG, "applyRefreshRate: result=no-current-mode displayId=${currentDisplay.displayId}")
                return
            }
            val modes: Array<Display.Mode> = currentDisplay.supportedModes ?: emptyArray<Display.Mode>()
            if (modes.isEmpty()) {
                Log.w(
                    TAG,
                    "applyRefreshRate: result=no-supported-modes currentMode=" +
                        "${currentMode.modeId}@${currentMode.refreshRate} Hz"
                )
                return
            }
            val streamAspect = width.toDouble() / height.coerceAtLeast(1)
            val matching = modes
                .filter { abs(it.refreshRate - fps.toDouble()) <= 0.6 }
                .minWithOrNull(
                    compareBy(
                        { mode: Display.Mode ->
                            // Prefer the mode whose resolution aspect matches the stream.
                            val physicalAspect =
                                maxOf(mode.physicalWidth, mode.physicalHeight).toDouble() /
                                    minOf(mode.physicalWidth, mode.physicalHeight).coerceAtLeast(1)
                            abs(physicalAspect - streamAspect)
                        },
                        { mode: Display.Mode -> abs(mode.refreshRate - fps.toDouble()) },
                        { mode: Display.Mode -> mode.modeId }
                    )
                )
            if (matching == null) {
                Log.i(
                    TAG,
                    "applyRefreshRate: result=no-matching-mode fps=$fps supported=[" +
                        modes.joinToString { "${it.modeId}@${it.physicalWidth}x${it.physicalHeight}@${it.refreshRate}" } +
                        "] keeping currentMode=${currentMode.modeId}@${currentMode.refreshRate} Hz"
                )
                return
            }
            val alreadyCurrent = currentMode.modeId == matching.modeId
            val attrs = window.attributes
            attrs.preferredDisplayModeId = matching.modeId
            // Reinforce the mode request for OEMs that honour the refresh-rate
            // preference independently of the exact mode id.
            attrs.preferredRefreshRate = matching.refreshRate
            window.attributes = attrs
            val readback = window.attributes
            val modeNow: Display.Mode? = try {
                resolveDisplay()?.mode
            } catch (_: Throwable) {
                null
            }
            val result = if (alreadyCurrent) "already-current" else "requested"
            Log.i(
                TAG,
                "applyRefreshRate: result=$result mode=${matching.modeId} " +
                    "(${matching.physicalWidth}x${matching.physicalHeight}@${matching.refreshRate} Hz) " +
                    "prefModeIdAttr=${readback.preferredDisplayModeId} " +
                    "prefRefreshRateAttr=${readback.preferredRefreshRate} " +
                    "currentModeAtRequest=${currentMode.modeId}@${currentMode.refreshRate} Hz " +
                    "modeImmediatelyAfter=${modeNow?.modeId}@${modeNow?.refreshRate} Hz " +
                    "(panel switch is applied asynchronously by the system)"
            )
            if (readback.preferredDisplayModeId != matching.modeId) {
                Log.w(TAG, "applyRefreshRate: window attribute readback mismatch for mode ${matching.modeId}")
            }
        } catch (error: Throwable) {
            Log.w(TAG, "applyRefreshRate: result=failed ${error.javaClass.simpleName}: ${error.message}")
        }
    }

    override fun surfaceCreated(holder: SurfaceHolder) {
        Log.i(TAG, "surfaceCreated: surfaceValid=${holder.surface.isValid}")
        currentSurface = holder.surface
        surfaceReady = true
        surfaceRecreated = true
        stopSession()
        startSessionIfReady()
    }

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
        surfaceWidth = width
        surfaceHeight = height
        val recreated = surfaceRecreated
        surfaceRecreated = false
        Log.i(
            TAG,
            "surfaceChanged: ${width}x${height} format=$format recreated=$recreated " +
                "active=${session != null}"
        )
        if (recreated) {
            // A new Surface invalidated any decoder buffers; ask for a fresh IDR
            // (StreamSession remembers the request until the connection is ready).
            session?.requestKeyframe()
        }
        inputController.onSurfaceChanged()
        if (streamActive && streamFps > 0) {
            // Geometry/format changes can reset the surface's frame-rate hint;
            // keep the compositor aligned with our fixed-rate decoder output.
            applySurfaceFrameRate(streamFps)
        }
    }

    override fun surfaceDestroyed(holder: SurfaceHolder) {
        Log.i(TAG, "surfaceDestroyed: surfaceValid=${holder.surface.isValid}")
        inputController.cancelAll("surface_destroyed")
        surfaceReady = false
        surfaceRecreated = false
        currentSurface = null
        stopSession()
    }

    /** Start a fresh session (and therefore a fresh decoder) when resumed with a live surface. */
    private fun startSessionIfReady() {
        if (!resumed || session != null) return
        if (!surfaceReady) return
        val surface = currentSurface ?: return
        if (!surface.isValid) {
            Log.w(TAG, "startSessionIfReady: surface is not valid yet")
            return
        }
        val newSession = StreamSession(
            surface = surface,
            port = port,
            token = token,
            device = describeDevice(),
            listener = listener,
            closeOnEnd = closeOnEnd
        )
        inputController.onSessionAttached(newSession.connectionWriter)
        session = newSession
        newSession.start()
        Log.i(TAG, "session started surface=${surfaceWidth}x${surfaceHeight} port=$port")
    }

    private fun stopSession() {
        val old = session
        session = null
        streamActive = false
        inputController.onSessionEnded()
        old?.stop()
    }

    override fun onStart() {
        super.onStart()
        Log.i(
            TAG,
            "lifecycle: onStart resumed=$resumed surface=${surfaceWidth}x${surfaceHeight} " +
                "port=$port"
        )
    }

    override fun onResume() {
        super.onResume()
        resumed = true
        inputController.setResumed(true)
        Log.i(
            TAG,
            "lifecycle: onResume surface=${surfaceWidth}x${surfaceHeight} " +
                "surfaceReady=$surfaceReady port=$port"
        )
        hideSystemBars()
        startSessionIfReady()
    }

    override fun onPause() {
        // Backgrounding and screen-off/sleep stop the decoder and socket
        // promptly; onResume recreates the decoder and reconnects.
        inputController.cancelAll("pause")
        inputController.setResumed(false)
        resumed = false
        Log.i(TAG, "lifecycle: onPause stopping session port=$port")
        stopSession()
        super.onPause()
    }

    override fun onStop() {
        inputController.cancelAll("stop")
        inputController.setResumed(false)
        resumed = false
        Log.i(TAG, "lifecycle: onStop stopping session port=$port")
        stopSession()
        super.onStop()
    }

    override fun onDestroy() {
        inputController.cancelAll("destroy")
        inputController.setResumed(false)
        resumed = false
        Log.i(TAG, "lifecycle: onDestroy stopping session port=$port")
        stopSession()
        inputController.shutdown()
        mainHandler.removeCallbacksAndMessages(null)
        super.onDestroy()
    }

    @Suppress("DEPRECATION")
    private fun describeDevice(): DeviceSummary {
        val display = resolveDisplay()
        val refresh = try {
            display?.refreshRate?.toDouble() ?: 0.0
        } catch (_: Throwable) {
            0.0
        }
        val dm = resources.displayMetrics
        var modeWidth = 0
        var modeHeight = 0
        val refreshRates = mutableListOf<Double>()
        if (display != null) {
            val modes = try {
                display.supportedModes
            } catch (error: Throwable) {
                Log.w(
                    TAG,
                    "describeDevice: supportedModes failed: ${error.javaClass.simpleName}: ${error.message}"
                )
                null
            }
            if (modes != null && modes.isNotEmpty()) {
                val rawRates = mutableListOf<Double>()
                for (mode in modes) {
                    val raw = mode.refreshRate.toDouble()
                    if (!raw.isFinite() || raw <= 0.0) continue
                    rawRates.add(round(raw * 100.0) / 100.0)
                }
                rawRates.sort()
                for (rate in rawRates) {
                    if (refreshRates.isEmpty() || abs(rate - refreshRates.last()) > 0.01) {
                        refreshRates.add(rate)
                    }
                }
                val nativeMode = modes.maxByOrNull {
                    it.physicalWidth.toLong() * it.physicalHeight.toLong()
                }
                if (nativeMode != null && nativeMode.physicalWidth > 0 && nativeMode.physicalHeight > 0) {
                    // Display.Mode physical dimensions are in the panel's natural
                    // orientation; the host expects landscape panel dimensions.
                    modeWidth = maxOf(nativeMode.physicalWidth, nativeMode.physicalHeight)
                    modeHeight = minOf(nativeMode.physicalWidth, nativeMode.physicalHeight)
                }
            }
            if (modeWidth == 0 || modeHeight == 0) {
                try {
                    val realSize = Point()
                    display.getRealSize(realSize)
                    if (realSize.x > 0 && realSize.y > 0) {
                        modeWidth = maxOf(realSize.x, realSize.y)
                        modeHeight = minOf(realSize.x, realSize.y)
                    }
                } catch (error: Throwable) {
                    Log.w(
                        TAG,
                        "describeDevice: getRealSize failed: ${error.javaClass.simpleName}: ${error.message}"
                    )
                }
            }
        }
        if (modeWidth == 0 || modeHeight == 0) {
            modeWidth = maxOf(dm.widthPixels, dm.heightPixels)
            modeHeight = minOf(dm.widthPixels, dm.heightPixels)
        }
        val preferred = when {
            refreshRates.isEmpty() -> 60.0
            refreshRates.any { abs(it - 60.0) <= 0.5 } -> 60.0
            else -> refreshRates.minByOrNull { abs(it - 60.0) } ?: refreshRates[0]
        }
        Log.i(
            TAG,
            "device: orientation=landscape-locked display_mode=${modeWidth}x$modeHeight " +
                "refresh_hz=$refresh supported_rates=$refreshRates preferred_rate=$preferred"
        )
        return DeviceSummary(
            manufacturer = Build.MANUFACTURER ?: "",
            model = Build.MODEL ?: "",
            androidRelease = Build.VERSION.RELEASE ?: "",
            sdk = Build.VERSION.SDK_INT,
            displayWidth = dm.widthPixels,
            displayHeight = dm.heightPixels,
            refreshHz = refresh,
            displayModeWidth = modeWidth,
            displayModeHeight = modeHeight,
            supportedRefreshRates = refreshRates,
            preferredRefreshRate = preferred
        )
    }

    companion object {
        private const val TAG = "VTMain"
        private const val STATS_PADDING_H = 28
        private const val STATS_PADDING_V = 24
    }
}
