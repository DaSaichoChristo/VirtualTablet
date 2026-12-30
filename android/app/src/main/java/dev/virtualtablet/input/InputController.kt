package dev.virtualtablet.input

import android.os.SystemClock
import android.util.Log
import android.view.KeyEvent
import android.view.View
import java.util.Locale

/**
 * MainActivity-owned coordinator for M4/M5 input. Lives outside StreamSession
 * and the decoder: it tracks session/grant/resume/view geometry, owns the
 * capture listener, the hardware-keyboard path and the sender thread, and logs
 * lifecycle transitions under VTInput.
 */
class InputController(private val view: View) {
    private val sender = InputSender()
    private val capture = InputCapture(view) { event -> sender.offer(event) }

    private var resumed = false
    private var streamActive = false
    private var streamWidth = 0
    private var streamHeight = 0
    private var grant: InputGrant? = null
    private var writer: ConnectionWriter? = null
    private var contentRect: ContentRect? = null
    private var enabled = false
    private var keyboardEnabled = false
    private var senderEnabled = false
    // evdev keycode -> modifiers sampled on its most recent down/repeat.
    private val pressedKeys = LinkedHashMap<Int, List<String>>()

    init {
        view.addOnLayoutChangeListener { _, left, top, right, bottom, oldLeft, oldTop, oldRight, oldBottom ->
            val width = right - left
            val height = bottom - top
            val oldWidth = oldRight - oldLeft
            val oldHeight = oldBottom - oldTop
            if (width != oldWidth || height != oldHeight) {
                refreshGeometry("layout")
            }
        }
    }

    fun setResumed(value: Boolean) {
        if (resumed == value) return
        resumed = value
        if (!value) {
            cancelAllInternal("not_resumed")
        }
        updateEnabled(if (value) "resumed" else "not_resumed")
    }

    fun onSessionAttached(connectionWriter: ConnectionWriter) {
        writer = connectionWriter
        sender.attachWriter(connectionWriter)
        grant = null
        capture.setGrant(null)
        pressedKeys.clear()
        streamActive = false
        streamWidth = 0
        streamHeight = 0
        if (contentRect != null) {
            contentRect = null
            capture.updateContentRect(null)
        }
        updateEnabled("session_attached")
    }

    fun onInputGranted(newGrant: InputGrant?) {
        if (newGrant == null) {
            cancelAllInternal("connection_end")
            grant = null
            capture.setGrant(null)
            sender.setGrant(null)
            updateEnabled("input_disconnected")
            return
        }
        if (grant != null && grant != newGrant) {
            cancelAllInternal("grant_changed")
        }
        grant = newGrant
        capture.setGrant(newGrant)
        sender.setGrant(newGrant)
        updateEnabled("input_granted")
    }

    fun onStreamStarted(width: Int, height: Int) {
        streamWidth = width
        streamHeight = height
        streamActive = true
        refreshGeometry("stream_started")
        if (grant == null) {
            Log.i(
                TAG,
                "disabled reason=no_input_grant stream=${width}x$height " +
                    "view=${view.width}x${view.height}"
            )
        }
        updateEnabled("stream_started")
    }

    fun setStreamActive(active: Boolean) {
        if (streamActive == active) return
        streamActive = active
        if (!active) {
            cancelAllInternal("stream_inactive")
        }
        updateEnabled(if (active) "stream_active" else "stream_inactive")
    }

    fun onSurfaceChanged() {
        refreshGeometry("surface_changed")
    }

    /**
     * Capture a hardware key event (M5). Returns true when the event was
     * translated and enqueued (or intentionally consumed while the keyboard
     * grant is active); false lets the system handle it. Unmapped keycodes
     * (system keys, unknown keys) always fall through.
     */
    fun onKeyEvent(event: KeyEvent): Boolean {
        if (!keyboardEnabled) return false
        val evdev = KeyMapper.mapKeyCode(event.keyCode)
        if (evdev == KeyMapper.EVDEV_NONE) return false
        val phase = KeyMapper.phaseForAction(event.action, event.repeatCount) ?: return false
        val modifiers = KeyMapper.modifiersFromMetaState(event.metaState)
        val timestampUs = InputMapper.timestampUs(
            event.eventTime,
            SystemClock.uptimeMillis(),
            SystemClock.elapsedRealtimeNanos() / 1000L
        )
        val accepted = sender.offerKey(
            KeyInputEvent(
                keycode = evdev,
                phase = phase,
                modifiers = modifiers,
                timestampUs = timestampUs
            )
        )
        if (accepted) {
            when (phase) {
                KeyMapper.PHASE_DOWN, KeyMapper.PHASE_REPEAT -> pressedKeys[evdev] = modifiers
                KeyMapper.PHASE_UP -> pressedKeys.remove(evdev)
            }
        }
        return true
    }

    /** Explicitly emit cancel for active contacts (lifecycle/focus loss). */
    fun cancelAll(reason: String) {
        val count = capture.cancelAll(reason)
        releaseAllKeys(reason)
        if (count > 0) {
            Log.i(TAG, "cancel reason=$reason contacts=$count")
        }
    }

    private fun cancelAllInternal(reason: String) {
        val count = capture.cancelAll(reason)
        releaseAllKeys(reason)
        if (count > 0) {
            Log.i(TAG, "cancel reason=$reason contacts=$count")
        }
    }

    /** Best-effort key-up for every key still held when capture is lost. */
    private fun releaseAllKeys(reason: String) {
        if (pressedKeys.isEmpty()) return
        val nowUs = SystemClock.elapsedRealtimeNanos() / 1000L
        val pending = ArrayList(pressedKeys.entries)
        pressedKeys.clear()
        for ((keycode, modifiers) in pending) {
            sender.offerKey(
                KeyInputEvent(
                    keycode = keycode,
                    phase = KeyMapper.PHASE_UP,
                    modifiers = modifiers,
                    timestampUs = nowUs
                )
            )
        }
        Log.i(TAG, "release_keys reason=$reason keys=${pending.size}")
    }

    fun onSessionEnded() {
        val cancelled = capture.cancelAll("session_end")
        releaseAllKeys("session_end")
        if (cancelled > 0) {
            Log.i(TAG, "cancel reason=session_end contacts=$cancelled")
        }
        val wasEnabled = enabled || keyboardEnabled || senderEnabled
        sender.setEnabled(false)
        sender.detach()
        writer = null
        grant = null
        capture.setGrant(null)
        pressedKeys.clear()
        streamActive = false
        streamWidth = 0
        streamHeight = 0
        contentRect = null
        capture.updateContentRect(null)
        enabled = false
        keyboardEnabled = false
        senderEnabled = false
        capture.setEnabled(false)
        if (wasEnabled) {
            Log.i(TAG, "disabled reason=session_end")
        }
    }

    fun shutdown() {
        cancelAllInternal("destroy")
        pressedKeys.clear()
        sender.shutdown()
    }

    private fun refreshGeometry(reason: String) {
        val newRect = InputMapper.contentRect(
            view.width, view.height, streamWidth, streamHeight
        )
        if (newRect == contentRect) return
        contentRect = newRect
        capture.updateContentRect(newRect)
        if (newRect != null) {
            Log.i(
                TAG,
                "content_rect left=${fmt(newRect.left)} top=${fmt(newRect.top)} " +
                    "width=${fmt(newRect.width)} height=${fmt(newRect.height)} " +
                    "stream=${streamWidth}x$streamHeight view=${view.width}x${view.height} " +
                    "reason=$reason"
            )
        } else if (streamWidth > 0 && streamHeight > 0) {
            Log.i(
                TAG,
                "content_rect invalid stream=${streamWidth}x$streamHeight " +
                    "view=${view.width}x${view.height} reason=$reason"
            )
        }
        updateEnabled("geometry:$reason")
    }

    private fun updateEnabled(reason: String) {
        val g = grant
        val newCaptureEnabled = resumed &&
            streamActive &&
            g?.hasAnyTool == true &&
            contentRect != null &&
            writer != null
        val newKeyboardEnabled = resumed &&
            streamActive &&
            g?.hasKeyboard == true &&
            writer != null
        val newSenderEnabled = newCaptureEnabled || newKeyboardEnabled
        if (newCaptureEnabled == enabled &&
            newKeyboardEnabled == keyboardEnabled &&
            newSenderEnabled == senderEnabled
        ) {
            return
        }
        val rectText = contentRect?.brief() ?: "none"
        if (keyboardEnabled && !newKeyboardEnabled) {
            releaseAllKeys("keyboard_disabled:$reason")
        }
        if (newCaptureEnabled != enabled) {
            enabled = newCaptureEnabled
            capture.setEnabled(newCaptureEnabled)
        }
        keyboardEnabled = newKeyboardEnabled
        if (newSenderEnabled != senderEnabled) {
            senderEnabled = newSenderEnabled
            sender.setEnabled(newSenderEnabled)
        }
        if (!newSenderEnabled) {
            val stats = sender.stats()
            Log.i(
                TAG,
                "disabled reason=$reason tools=${g?.summary() ?: "none"} " +
                    "max_contacts=${g?.maxContacts ?: 0} rect=$rectText " +
                    "sent=${stats.sent} dropped=${stats.dropped}"
            )
        } else {
            Log.i(
                TAG,
                "enabled reason=$reason tools=${g?.summary() ?: "none"} " +
                    "max_contacts=${g?.maxContacts ?: 0} rect=$rectText"
            )
        }
    }

    private fun fmt(value: Double): String = String.format(Locale.US, "%.1f", value)

    companion object {
        private const val TAG = "VTInput"
    }
}
