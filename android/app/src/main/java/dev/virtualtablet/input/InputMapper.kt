package dev.virtualtablet.input

import java.util.Locale
import kotlin.math.cos
import kotlin.math.sin

/**
 * Pure input helpers shared by capture and (potentially) JVM unit tests.
 * No Android framework types are referenced here so the math is testable on a
 * plain JVM.
 */
data class InputGrant(
    val version: Int,
    val touch: Boolean,
    val pen: Boolean,
    val eraser: Boolean,
    val maxContacts: Int,
    val coordinateSpace: String = "video_content",
    val keyboard: Boolean = false
) {
    val hasAnyTool: Boolean
        get() = coordinateSpace == "video_content" && maxContacts >= 1 && (touch || pen)

    val hasKeyboard: Boolean
        get() = keyboard

    val hasAnyInput: Boolean
        get() = hasAnyTool || keyboard

    fun allows(tool: String): Boolean = when (tool) {
        InputMapper.TOOL_TOUCH -> touch
        InputMapper.TOOL_PEN -> pen
        InputMapper.TOOL_ERASER -> pen && eraser
        else -> false
    }

    fun summary(): String = buildString {
        append("touch=").append(if (touch) "on" else "off")
        append(" pen=").append(if (pen) "on" else "off")
        append(" eraser=").append(if (eraser && pen) "on" else "off")
        append(" keyboard=").append(if (keyboard) "on" else "off")
        append(" space=").append(coordinateSpace)
    }
}

data class ContentRect(
    val left: Double,
    val top: Double,
    val width: Double,
    val height: Double
) {
    val right: Double get() = left + width
    val bottom: Double get() = top + height

    fun contains(viewX: Double, viewY: Double): Boolean =
        viewX.isFinite() && viewY.isFinite() &&
            viewX >= left && viewX <= right && viewY >= top && viewY <= bottom

    fun brief(): String = String.format(
        Locale.US, "%.1f,%.1f,%.1f,%.1f", left, top, width, height
    )
}

data class NormalizedPoint(val x: Double, val y: Double)
data class Tilt(val x: Double, val y: Double)

data class InputEvent(
    val tool: String,
    val phase: String,
    val contact: Int,
    val x: Double,
    val y: Double,
    val pressure: Double,
    val tiltX: Double,
    val tiltY: Double,
    val timestampUs: Long,
    val modifiers: List<String>
)

object InputMapper {
    const val TOOL_TOUCH = "touch"
    const val TOOL_PEN = "pen"
    const val TOOL_ERASER = "eraser"

    const val PHASE_HOVER = "hover"
    const val PHASE_DOWN = "down"
    const val PHASE_MOVE = "move"
    const val PHASE_UP = "up"
    const val PHASE_CANCEL = "cancel"

    // MotionEvent.TOOL_TYPE_* values (compile-time constants in the framework).
    const val TOOL_TYPE_UNKNOWN = 0
    const val TOOL_TYPE_FINGER = 1
    const val TOOL_TYPE_STYLUS = 2
    const val TOOL_TYPE_MOUSE = 3
    const val TOOL_TYPE_ERASER = 4
    // Platform palm tool type when exposed; anything not finger/stylus/eraser is dropped.
    const val TOOL_TYPE_PALM = 5

    // KeyEvent.META_*_ON masks (compile-time constants in the framework).
    const val META_SHIFT_ON = 0x1
    const val META_ALT_ON = 0x2
    const val META_CTRL_ON = 0x1000
    const val META_META_ON = 0x10000

    /** Aspect-fit content rectangle inside the view; null when geometry is not valid. */
    fun contentRect(
        viewWidth: Int,
        viewHeight: Int,
        streamWidth: Int,
        streamHeight: Int
    ): ContentRect? {
        if (viewWidth <= 0 || viewHeight <= 0 || streamWidth <= 0 || streamHeight <= 0) {
            return null
        }
        val scale = minOf(
            viewWidth.toDouble() / streamWidth.toDouble(),
            viewHeight.toDouble() / streamHeight.toDouble()
        )
        if (!scale.isFinite() || scale <= 0.0) return null
        val contentWidth = streamWidth.toDouble() * scale
        val contentHeight = streamHeight.toDouble() * scale
        return ContentRect(
            left = (viewWidth.toDouble() - contentWidth) / 2.0,
            top = (viewHeight.toDouble() - contentHeight) / 2.0,
            width = contentWidth,
            height = contentHeight
        )
    }

    /** Map view coordinates to normalized content coordinates, clamped to [0,1]. */
    fun normalizeClamped(viewX: Double, viewY: Double, rect: ContentRect): NormalizedPoint {
        val nx = ((viewX - rect.left) / rect.width).let {
            if (it.isFinite()) it.coerceIn(0.0, 1.0) else 0.0
        }
        val ny = ((viewY - rect.top) / rect.height).let {
            if (it.isFinite()) it.coerceIn(0.0, 1.0) else 0.0
        }
        return NormalizedPoint(nx, ny)
    }

    /** Classify a MotionEvent tool type; palm, mouse and unknown tools map to null. */
    fun classifyTool(toolType: Int): String? = when (toolType) {
        TOOL_TYPE_FINGER -> TOOL_TOUCH
        TOOL_TYPE_STYLUS -> TOOL_PEN
        TOOL_TYPE_ERASER -> TOOL_ERASER
        else -> null // includes TOOL_TYPE_MOUSE, TOOL_TYPE_UNKNOWN, TOOL_TYPE_PALM
    }

    fun pressureClamp(pressure: Double): Double =
        if (pressure.isFinite()) pressure.coerceIn(0.0, 1.0) else 0.0

    /**
     * Convert AXIS_TILT (radians from normal) and AXIS_ORIENTATION (radians;
     * 0 = top, pi/2 = right, pi = bottom) into tilt_x/tilt_y degrees.
     * Positive tilt_x points right, positive tilt_y points down.
     */
    fun tiltFromAxes(tiltRadians: Double, orientationRadians: Double): Tilt {
        if (!tiltRadians.isFinite()) return Tilt(0.0, 0.0)
        val orientation = if (orientationRadians.isFinite()) orientationRadians else 0.0
        val degrees = Math.toDegrees(tiltRadians)
        val tx = degrees * sin(orientation)
        val ty = -degrees * cos(orientation)
        return Tilt(clampTilt(tx), clampTilt(ty))
    }

    private fun clampTilt(value: Double): Double =
        if (value.isFinite()) value.coerceIn(-90.0, 90.0) else 0.0

    fun modifiersFromMetaState(metaState: Int): List<String> {
        if (metaState == 0) return emptyList()
        val modifiers = ArrayList<String>(4)
        if ((metaState and META_SHIFT_ON) != 0) modifiers.add("shift")
        if ((metaState and META_CTRL_ON) != 0) modifiers.add("ctrl")
        if ((metaState and META_ALT_ON) != 0) modifiers.add("alt")
        if ((metaState and META_META_ON) != 0) modifiers.add("meta")
        return modifiers
    }

    /**
     * Convert a MotionEvent eventTime (uptimeMillis) to the client monotonic
     * elapsedRealtime microseconds timebase requested by the protocol.
     */
    fun timestampUs(sampleEventTimeMs: Long, nowUptimeMs: Long, nowElapsedUs: Long): Long {
        val deltaMs = nowUptimeMs - sampleEventTimeMs
        return nowElapsedUs - deltaMs * 1000L
    }
}
