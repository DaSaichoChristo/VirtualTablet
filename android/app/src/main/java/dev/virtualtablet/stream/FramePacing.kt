package dev.virtualtablet.stream

/**
 * Fixed-rate presentation timestamps for one decoder session.
 *
 * Timestamps are monotonic and spaced by a fixed frame period derived from
 * the negotiated stream fps. They do not depend on network arrival jitter or
 * the host clock, so the decoder/surface timeline stays stable.
 */
internal class MonotonicPtsClock(fps: Int) {
    val framePeriodUs: Long =
        (1_000_000L / fps.coerceAtLeast(1).toLong()).coerceAtLeast(1L)

    private var baseUs: Long? = null
    private var sequence: Long = 0L

    /** Timestamp the next frame would receive, in microseconds. */
    fun peekPtsUs(nowUs: Long): Long {
        val base = baseUs ?: return nowUs
        return base + sequence * framePeriodUs
    }

    /** Assign the next timestamp and advance the fixed-rate timeline. */
    fun nextPtsUs(nowUs: Long): Long {
        val base = baseUs ?: nowUs.also { baseUs = it }
        val ptsUs = base + sequence * framePeriodUs
        sequence++
        return ptsUs
    }
}

