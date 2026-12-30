package dev.virtualtablet.input

import android.os.SystemClock
import android.util.Log
import android.view.MotionEvent
import android.view.View

/**
 * Maps MotionEvents on the video view to protocol input events using the
 * displayed video content rectangle. Owns only input gesture state; it never
 * touches the decoder, frame queue, or video surface.
 */
class InputCapture(
    private val view: View,
    private val sink: (InputEvent) -> Unit
) : View.OnTouchListener, View.OnGenericMotionListener {

    private data class TouchContact(
        val pointerId: Int,
        val contact: Int,
        var lastX: Double,
        var lastY: Double,
        var lastPressure: Double,
        var lastTiltX: Double,
        var lastTiltY: Double,
        var lastTimestampUs: Long,
        var lastModifiers: List<String>
    )

    private data class PenContact(
        val tool: String,
        var lastX: Double,
        var lastY: Double,
        var lastPressure: Double,
        var lastTiltX: Double,
        var lastTiltY: Double,
        var lastTimestampUs: Long,
        var lastModifiers: List<String>
    )

    private var contentRect: ContentRect? = null
    private var grant: InputGrant? = null
    private var enabled = false

    private val touchContacts = HashMap<Int, TouchContact>() // pointerId -> contact
    private val usedContacts = BooleanArray(MAX_CONTACTS)
    private var activePen: PenContact? = null
    private var hoverPen: PenContact? = null
    private var lastErrorLogNs = 0L

    init {
        view.setOnTouchListener(this)
        view.setOnGenericMotionListener(this)
    }

    fun updateContentRect(rect: ContentRect?) {
        contentRect = rect
    }

    fun setGrant(newGrant: InputGrant?) {
        grant = newGrant
    }

    fun setEnabled(value: Boolean) {
        enabled = value
    }

    fun hasActiveContacts(): Boolean =
        touchContacts.isNotEmpty() || activePen != null || hoverPen != null

    /**
     * Emit cancel for every active touch contact and active/hover pen/eraser,
     * then clear local state. Returns the number of contacts cancelled.
     */
    fun cancelAll(reason: String, send: Boolean = true): Int {
        val hadTouch = touchContacts.isNotEmpty()
        val hadPen = activePen != null
        val hadHover = hoverPen != null
        if (!hadTouch && !hadPen && !hadHover) {
            resetState()
            return 0
        }
        var count = 0
        if (send) {
            val nowUs = nowElapsedUs()
            for (contact in touchContacts.values) {
                sink(
                    InputEvent(
                        tool = InputMapper.TOOL_TOUCH,
                        phase = InputMapper.PHASE_CANCEL,
                        contact = contact.contact,
                        x = contact.lastX,
                        y = contact.lastY,
                        pressure = 0.0,
                        tiltX = contact.lastTiltX,
                        tiltY = contact.lastTiltY,
                        timestampUs = nowUs,
                        modifiers = contact.lastModifiers
                    )
                )
                count++
            }
            activePen?.let { pen ->
                sink(cancelEvent(pen, nowUs))
                count++
            }
            hoverPen?.let { pen ->
                sink(cancelEvent(pen, nowUs))
                count++
            }
        } else {
            count = touchContacts.size + (if (hadPen) 1 else 0) + (if (hadHover) 1 else 0)
        }
        resetState()
        return count
    }

    private fun resetState() {
        touchContacts.clear()
        usedContacts.fill(false)
        activePen = null
        hoverPen = null
    }

    override fun onTouch(v: View, event: MotionEvent): Boolean {
        if (!enabled) return false
        val rect = contentRect ?: return false
        try {
            handleTouch(event, rect)
        } catch (error: Throwable) {
            logEventError(error)
        }
        return true
    }

    override fun onGenericMotion(v: View, event: MotionEvent): Boolean {
        if (!enabled) return false
        val rect = contentRect ?: return false
        val action = event.actionMasked
        if (action != MotionEvent.ACTION_HOVER_ENTER &&
            action != MotionEvent.ACTION_HOVER_MOVE &&
            action != MotionEvent.ACTION_HOVER_EXIT
        ) {
            return false
        }
        return try {
            handleHover(event, rect, action)
        } catch (error: Throwable) {
            logEventError(error)
            true
        }
    }

    private fun handleTouch(event: MotionEvent, rect: ContentRect) {
        val action = event.actionMasked
        if ((event.flags and MotionEvent.FLAG_CANCELED) != 0 && action != MotionEvent.ACTION_CANCEL) {
            cancelAll("flag_canceled")
            return
        }
        val nowUptimeMs = SystemClock.uptimeMillis()
        val nowElapsedUs = SystemClock.elapsedRealtimeNanos() / 1000L
        val metaState = event.metaState
        when (action) {
            MotionEvent.ACTION_DOWN, MotionEvent.ACTION_POINTER_DOWN -> {
                try {
                    view.requestUnbufferedDispatch(event)
                } catch (_: Throwable) {
                }
                handleDown(event, rect, event.actionIndex, nowUptimeMs, nowElapsedUs, metaState)
            }

            MotionEvent.ACTION_MOVE -> {
                handleMove(event, rect, nowUptimeMs, nowElapsedUs, metaState)
            }

            MotionEvent.ACTION_UP, MotionEvent.ACTION_POINTER_UP -> {
                handleUp(event, rect, event.actionIndex, nowUptimeMs, nowElapsedUs, metaState)
            }

            MotionEvent.ACTION_CANCEL -> {
                cancelAll("action_cancel")
            }

            else -> {
                // Hover/button/outside actions are not sent through the touch path.
            }
        }
    }

    private fun handleDown(
        event: MotionEvent,
        rect: ContentRect,
        pointerIndex: Int,
        nowUptimeMs: Long,
        nowElapsedUs: Long,
        metaState: Int
    ) {
        val tool = InputMapper.classifyTool(event.getToolType(pointerIndex)) ?: return
        if (!toolAllowed(tool)) return
        val rawX = event.getX(pointerIndex).toDouble()
        val rawY = event.getY(pointerIndex).toDouble()
        // New contacts in the letterbox bars are dropped.
        if (!rect.contains(rawX, rawY)) return
        val pointerId = event.getPointerId(pointerIndex)
        val timestampUs = InputMapper.timestampUs(event.eventTime, nowUptimeMs, nowElapsedUs)
        val modifiers = InputMapper.modifiersFromMetaState(metaState)
        val pressure = InputMapper.pressureClamp(event.getPressure(pointerIndex).toDouble())
        val point = InputMapper.normalizeClamped(rawX, rawY, rect)

        when (tool) {
            InputMapper.TOOL_TOUCH -> {
                if (touchContacts.containsKey(pointerId)) return
                val contact = allocateContact() ?: return
                sink(
                    InputEvent(
                        tool = InputMapper.TOOL_TOUCH,
                        phase = InputMapper.PHASE_DOWN,
                        contact = contact,
                        x = point.x,
                        y = point.y,
                        pressure = pressure,
                        tiltX = 0.0,
                        tiltY = 0.0,
                        timestampUs = timestampUs,
                        modifiers = modifiers
                    )
                )
                touchContacts[pointerId] = TouchContact(
                    pointerId = pointerId,
                    contact = contact,
                    lastX = point.x,
                    lastY = point.y,
                    lastPressure = pressure,
                    lastTiltX = 0.0,
                    lastTiltY = 0.0,
                    lastTimestampUs = timestampUs,
                    lastModifiers = modifiers
                )
            }

            InputMapper.TOOL_PEN, InputMapper.TOOL_ERASER -> {
                val tilt = tiltFor(event, pointerIndex, -1)
                // Duplicate down or tool switch while a pen contact is active:
                // cancel the old contact first.
                activePen?.let { existing ->
                    sink(cancelEvent(existing, nowElapsedUs))
                    activePen = null
                }
                hoverPen?.let { existing ->
                    if (existing.tool != tool) sink(cancelEvent(existing, nowElapsedUs))
                    hoverPen = null
                }
                sink(
                    InputEvent(
                        tool = tool,
                        phase = InputMapper.PHASE_DOWN,
                        contact = 0,
                        x = point.x,
                        y = point.y,
                        pressure = pressure,
                        tiltX = tilt.x,
                        tiltY = tilt.y,
                        timestampUs = timestampUs,
                        modifiers = modifiers
                    )
                )
                activePen = PenContact(
                    tool = tool,
                    lastX = point.x,
                    lastY = point.y,
                    lastPressure = pressure,
                    lastTiltX = tilt.x,
                    lastTiltY = tilt.y,
                    lastTimestampUs = timestampUs,
                    lastModifiers = modifiers
                )
            }
        }
    }

    private fun handleMove(
        event: MotionEvent,
        rect: ContentRect,
        nowUptimeMs: Long,
        nowElapsedUs: Long,
        metaState: Int
    ) {
        val pointerCount = event.pointerCount
        val historySize = event.historySize
        val historyStart = maxOf(0, historySize - MAX_HISTORICAL_SAMPLES)
        for (pointerIndex in 0 until pointerCount) {
            val tool = InputMapper.classifyTool(event.getToolType(pointerIndex)) ?: continue
            if (!toolAllowed(tool)) continue
            val pointerId = event.getPointerId(pointerIndex)
            when (tool) {
                InputMapper.TOOL_TOUCH -> {
                    val contact = touchContacts[pointerId] ?: continue
                    for (h in historyStart until historySize) {
                        emitTouchMove(event, pointerIndex, contact, h, rect, nowUptimeMs, nowElapsedUs, metaState)
                    }
                    emitTouchMove(event, pointerIndex, contact, -1, rect, nowUptimeMs, nowElapsedUs, metaState)
                }

                InputMapper.TOOL_PEN, InputMapper.TOOL_ERASER -> {
                    val active = activePen ?: continue
                    if (active.tool != tool) continue
                    for (h in historyStart until historySize) {
                        emitPenMove(event, pointerIndex, active, h, rect, nowUptimeMs, nowElapsedUs, metaState)
                    }
                    emitPenMove(event, pointerIndex, active, -1, rect, nowUptimeMs, nowElapsedUs, metaState)
                }
            }
        }
    }

    private fun emitTouchMove(
        event: MotionEvent,
        pointerIndex: Int,
        contact: TouchContact,
        historyPos: Int,
        rect: ContentRect,
        nowUptimeMs: Long,
        nowElapsedUs: Long,
        metaState: Int
    ) {
        val rawX: Float
        val rawY: Float
        val rawPressure: Float
        val sampleTimeMs: Long
        if (historyPos >= 0) {
            rawX = event.getHistoricalX(pointerIndex, historyPos)
            rawY = event.getHistoricalY(pointerIndex, historyPos)
            rawPressure = event.getHistoricalPressure(pointerIndex, historyPos)
            sampleTimeMs = event.getHistoricalEventTime(historyPos)
        } else {
            rawX = event.getX(pointerIndex)
            rawY = event.getY(pointerIndex)
            rawPressure = event.getPressure(pointerIndex)
            sampleTimeMs = event.eventTime
        }
        val point = InputMapper.normalizeClamped(rawX.toDouble(), rawY.toDouble(), rect)
        val pressure = InputMapper.pressureClamp(rawPressure.toDouble())
        val timestampUs = InputMapper.timestampUs(sampleTimeMs, nowUptimeMs, nowElapsedUs)
        val modifiers = InputMapper.modifiersFromMetaState(metaState)
        sink(
            InputEvent(
                tool = InputMapper.TOOL_TOUCH,
                phase = InputMapper.PHASE_MOVE,
                contact = contact.contact,
                x = point.x,
                y = point.y,
                pressure = pressure,
                tiltX = 0.0,
                tiltY = 0.0,
                timestampUs = timestampUs,
                modifiers = modifiers
            )
        )
        contact.lastX = point.x
        contact.lastY = point.y
        contact.lastPressure = pressure
        contact.lastTimestampUs = timestampUs
        contact.lastModifiers = modifiers
    }

    private fun emitPenMove(
        event: MotionEvent,
        pointerIndex: Int,
        active: PenContact,
        historyPos: Int,
        rect: ContentRect,
        nowUptimeMs: Long,
        nowElapsedUs: Long,
        metaState: Int
    ) {
        val rawX: Float
        val rawY: Float
        val rawPressure: Float
        val sampleTimeMs: Long
        if (historyPos >= 0) {
            rawX = event.getHistoricalX(pointerIndex, historyPos)
            rawY = event.getHistoricalY(pointerIndex, historyPos)
            rawPressure = event.getHistoricalPressure(pointerIndex, historyPos)
            sampleTimeMs = event.getHistoricalEventTime(historyPos)
        } else {
            rawX = event.getX(pointerIndex)
            rawY = event.getY(pointerIndex)
            rawPressure = event.getPressure(pointerIndex)
            sampleTimeMs = event.eventTime
        }
        val point = InputMapper.normalizeClamped(rawX.toDouble(), rawY.toDouble(), rect)
        val pressure = InputMapper.pressureClamp(rawPressure.toDouble())
        val tilt = tiltFor(event, pointerIndex, historyPos)
        val timestampUs = InputMapper.timestampUs(sampleTimeMs, nowUptimeMs, nowElapsedUs)
        val modifiers = InputMapper.modifiersFromMetaState(metaState)
        sink(
            InputEvent(
                tool = active.tool,
                phase = InputMapper.PHASE_MOVE,
                contact = 0,
                x = point.x,
                y = point.y,
                pressure = pressure,
                tiltX = tilt.x,
                tiltY = tilt.y,
                timestampUs = timestampUs,
                modifiers = modifiers
            )
        )
        active.lastX = point.x
        active.lastY = point.y
        active.lastPressure = pressure
        active.lastTiltX = tilt.x
        active.lastTiltY = tilt.y
        active.lastTimestampUs = timestampUs
        active.lastModifiers = modifiers
    }

    private fun handleUp(
        event: MotionEvent,
        rect: ContentRect,
        pointerIndex: Int,
        nowUptimeMs: Long,
        nowElapsedUs: Long,
        metaState: Int
    ) {
        val tool = InputMapper.classifyTool(event.getToolType(pointerIndex)) ?: return
        val pointerId = event.getPointerId(pointerIndex)
        if (!toolAllowed(tool)) {
            if (tool == InputMapper.TOOL_TOUCH) {
                touchContacts.remove(pointerId)?.let { freeContact(it.contact) }
            }
            return
        }
        val rawX = event.getX(pointerIndex).toDouble()
        val rawY = event.getY(pointerIndex).toDouble()
        // Active contacts dragged into a letterbox bar are clamped, not dropped.
        val point = InputMapper.normalizeClamped(rawX, rawY, rect)
        val timestampUs = InputMapper.timestampUs(event.eventTime, nowUptimeMs, nowElapsedUs)
        val modifiers = InputMapper.modifiersFromMetaState(metaState)
        val pressure = InputMapper.pressureClamp(event.getPressure(pointerIndex).toDouble())

        when (tool) {
            InputMapper.TOOL_TOUCH -> {
                val contact = touchContacts.remove(pointerId) ?: return
                freeContact(contact.contact)
                sink(
                    InputEvent(
                        tool = InputMapper.TOOL_TOUCH,
                        phase = InputMapper.PHASE_UP,
                        contact = contact.contact,
                        x = point.x,
                        y = point.y,
                        pressure = pressure,
                        tiltX = 0.0,
                        tiltY = 0.0,
                        timestampUs = timestampUs,
                        modifiers = modifiers
                    )
                )
            }

            InputMapper.TOOL_PEN, InputMapper.TOOL_ERASER -> {
                val active = activePen ?: return
                if (active.tool != tool) return
                val tilt = tiltFor(event, pointerIndex, -1)
                sink(
                    InputEvent(
                        tool = active.tool,
                        phase = InputMapper.PHASE_UP,
                        contact = 0,
                        x = point.x,
                        y = point.y,
                        pressure = pressure,
                        tiltX = tilt.x,
                        tiltY = tilt.y,
                        timestampUs = timestampUs,
                        modifiers = modifiers
                    )
                )
                activePen = null
            }
        }
    }

    private fun handleHover(event: MotionEvent, rect: ContentRect, action: Int): Boolean {
        val pointerIndex = 0
        val tool = InputMapper.classifyTool(event.getToolType(pointerIndex))
        if (action == MotionEvent.ACTION_HOVER_EXIT) {
            if (activePen != null || hoverPen != null) {
                cancelPen(nowElapsedUs())
                return true
            }
            return tool != null && tool != InputMapper.TOOL_TOUCH && toolAllowed(tool)
        }
        if (tool == null || tool == InputMapper.TOOL_TOUCH) return false
        if (!toolAllowed(tool)) return false
        if (activePen != null) return true

        val rawX = event.getX(pointerIndex).toDouble()
        val rawY = event.getY(pointerIndex).toDouble()
        if (!rect.contains(rawX, rawY)) return true

        val nowUptimeMs = SystemClock.uptimeMillis()
        val nowElapsedUs = SystemClock.elapsedRealtimeNanos() / 1000L
        val timestampUs = InputMapper.timestampUs(event.eventTime, nowUptimeMs, nowElapsedUs)
        val point = InputMapper.normalizeClamped(rawX, rawY, rect)
        val tilt = tiltFor(event, pointerIndex, -1)
        val modifiers = InputMapper.modifiersFromMetaState(event.metaState)

        val existing = hoverPen
        if (existing != null && existing.tool != tool) {
            sink(cancelEvent(existing, nowElapsedUs))
            hoverPen = null
        }
        sink(
            InputEvent(
                tool = tool,
                phase = InputMapper.PHASE_HOVER,
                contact = 0,
                x = point.x,
                y = point.y,
                pressure = 0.0,
                tiltX = tilt.x,
                tiltY = tilt.y,
                timestampUs = timestampUs,
                modifiers = modifiers
            )
        )
        hoverPen = PenContact(
            tool = tool,
            lastX = point.x,
            lastY = point.y,
            lastPressure = 0.0,
            lastTiltX = tilt.x,
            lastTiltY = tilt.y,
            lastTimestampUs = timestampUs,
            lastModifiers = modifiers
        )
        return true
    }

    private fun cancelPen(nowUs: Long): Int {
        var count = 0
        activePen?.let { pen ->
            sink(cancelEvent(pen, nowUs))
            activePen = null
            count++
        }
        hoverPen?.let { pen ->
            sink(cancelEvent(pen, nowUs))
            hoverPen = null
            count++
        }
        return count
    }

    private fun cancelEvent(pen: PenContact, timestampUs: Long): InputEvent =
        InputEvent(
            tool = pen.tool,
            phase = InputMapper.PHASE_CANCEL,
            contact = 0,
            x = pen.lastX,
            y = pen.lastY,
            pressure = 0.0,
            tiltX = pen.lastTiltX,
            tiltY = pen.lastTiltY,
            timestampUs = timestampUs,
            modifiers = pen.lastModifiers
        )

    private fun tiltFor(event: MotionEvent, pointerIndex: Int, historyPos: Int): Tilt {
        val tiltRadians: Float
        val orientationRadians: Float
        if (historyPos >= 0) {
            tiltRadians = event.getHistoricalAxisValue(MotionEvent.AXIS_TILT, pointerIndex, historyPos)
            orientationRadians =
                event.getHistoricalAxisValue(MotionEvent.AXIS_ORIENTATION, pointerIndex, historyPos)
        } else {
            tiltRadians = event.getAxisValue(MotionEvent.AXIS_TILT, pointerIndex)
            orientationRadians = event.getAxisValue(MotionEvent.AXIS_ORIENTATION, pointerIndex)
        }
        return InputMapper.tiltFromAxes(tiltRadians.toDouble(), orientationRadians.toDouble())
    }

    private fun toolAllowed(tool: String): Boolean = grant?.allows(tool) == true

    private fun allocateContact(): Int? {
        val max = (grant?.maxContacts ?: return null).coerceIn(1, MAX_CONTACTS)
        for (i in 0 until max) {
            if (!usedContacts[i]) {
                usedContacts[i] = true
                return i
            }
        }
        return null
    }

    private fun freeContact(contact: Int) {
        if (contact in usedContacts.indices) usedContacts[contact] = false
    }

    private fun nowElapsedUs(): Long = SystemClock.elapsedRealtimeNanos() / 1000L

    private fun logEventError(error: Throwable) {
        val nowNs = System.nanoTime()
        if (lastErrorLogNs == 0L || nowNs - lastErrorLogNs >= ERROR_LOG_INTERVAL_NS) {
            lastErrorLogNs = nowNs
            Log.w(TAG, "event error: ${error.javaClass.simpleName}: ${error.message}")
        }
    }

    companion object {
        private const val TAG = "VTInput"
        private const val MAX_CONTACTS = 10
        private const val MAX_HISTORICAL_SAMPLES = 16
        private const val ERROR_LOG_INTERVAL_NS = 1_000_000_000L
    }
}
