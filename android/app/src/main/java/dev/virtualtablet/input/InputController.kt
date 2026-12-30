package dev.virtualtablet.input

import android.util.Log
import android.view.View
import java.util.Locale

/**
 * MainActivity-owned coordinator for M4 input. Lives outside StreamSession and
 * the decoder: it tracks session/grant/resume/view geometry, owns the capture
 * listener and the sender thread, and logs lifecycle transitions under VTInput.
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

    /** Explicitly emit cancel for active contacts (lifecycle/focus loss). */
    fun cancelAll(reason: String) {
        val count = capture.cancelAll(reason)
        if (count > 0) {
            Log.i(TAG, "cancel reason=$reason contacts=$count")
        }
    }

    private fun cancelAllInternal(reason: String) {
        val count = capture.cancelAll(reason)
        if (count > 0) {
            Log.i(TAG, "cancel reason=$reason contacts=$count")
        }
    }

    fun onSessionEnded() {
        val cancelled = capture.cancelAll("session_end")
        if (cancelled > 0) {
            Log.i(TAG, "cancel reason=session_end contacts=$cancelled")
        }
        sender.setEnabled(false)
        sender.detach()
        writer = null
        grant = null
        capture.setGrant(null)
        streamActive = false
        streamWidth = 0
        streamHeight = 0
        contentRect = null
        capture.updateContentRect(null)
        if (enabled) {
            enabled = false
            capture.setEnabled(false)
            Log.i(TAG, "disabled reason=session_end")
        } else {
            capture.setEnabled(false)
        }
    }

    fun shutdown() {
        cancelAllInternal("destroy")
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
        val newEnabled = resumed &&
            streamActive &&
            grant?.hasAnyTool == true &&
            contentRect != null &&
            writer != null
        if (newEnabled == enabled) return
        val g = grant
        val rectText = contentRect?.brief() ?: "none"
        if (!newEnabled) {
            capture.setEnabled(false)
            sender.setEnabled(false)
            enabled = false
            val stats = sender.stats()
            Log.i(
                TAG,
                "disabled reason=$reason tools=${g?.summary() ?: "none"} " +
                    "max_contacts=${g?.maxContacts ?: 0} rect=$rectText " +
                    "sent=${stats.sent} dropped=${stats.dropped}"
            )
        } else {
            enabled = true
            capture.setEnabled(true)
            sender.setEnabled(true)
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
