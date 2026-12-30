package dev.virtualtablet.input

import org.json.JSONArray
import org.json.JSONObject
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.withLock

/**
 * Dedicated sender thread with a bounded queue (~256 events) for tablet -> host
 * input lines. Moves are coalesced per (tool, contact); writes are batched per
 * wake-up and share the connection writer lock with StreamSession control
 * messages. The queue is cleared on grant change / reconnect / disable, and
 * batches are tagged with the connection generation they were queued for.
 */
class InputSender {
    data class Stats(val sent: Long, val dropped: Long, val coalesced: Long)

    private val lock = ReentrantLock()
    private val wake = lock.newCondition()
    private val queue = ArrayList<InputEvent>(MAX_QUEUE)
    private var writer: ConnectionWriter? = null
    private var grant: InputGrant? = null
    private var enabled = false
    private var activeGeneration = -1L
    private var running = true
    private var sent = 0L
    private var dropped = 0L
    private var coalesced = 0L

    private val thread = Thread({ runLoop() }, "vt-input-send").apply {
        isDaemon = true
        start()
    }

    fun attachWriter(newWriter: ConnectionWriter) {
        lock.withLock {
            writer = newWriter
            grant = null
            enabled = false
            activeGeneration = -1L
            queue.clear()
            sent = 0L
            dropped = 0L
            coalesced = 0L
            wake.signalAll()
        }
    }

    fun detach() {
        lock.withLock {
            writer = null
            grant = null
            enabled = false
            activeGeneration = -1L
            queue.clear()
            wake.signalAll()
        }
    }

    fun setGrant(newGrant: InputGrant?) {
        lock.withLock {
            if (grant != newGrant) {
                queue.clear()
            }
            grant = newGrant
            if (newGrant == null) {
                enabled = false
                activeGeneration = -1L
                queue.clear()
            } else if (enabled && writer != null) {
                activeGeneration = writer!!.currentGeneration()
            }
            wake.signalAll()
        }
    }

    fun setEnabled(value: Boolean) {
        lock.withLock {
            if (enabled != value) {
                enabled = value
                if (!value) {
                    queue.clear()
                    activeGeneration = -1L
                } else {
                    activeGeneration = writer?.currentGeneration() ?: -1L
                }
                wake.signalAll()
            }
        }
    }

    fun stats(): Stats = lock.withLock { Stats(sent, dropped, coalesced) }

    /** Enqueue one input event. Returns false when disabled or dropped. */
    fun offer(event: InputEvent): Boolean {
        lock.withLock {
            val w = writer
            if (!enabled || w == null || grant == null) return false
            if (activeGeneration < 0L) activeGeneration = w.currentGeneration()

            if (event.phase == InputMapper.PHASE_MOVE) {
                // Coalesce with the newest queued event for the same contact if
                // it is itself a move (replace in place to preserve ordering).
                for (i in queue.indices.reversed()) {
                    val pending = queue[i]
                    if (pending.tool == event.tool && pending.contact == event.contact) {
                        if (pending.phase == InputMapper.PHASE_MOVE) {
                            queue[i] = event
                            coalesced++
                            wake.signalAll()
                            return true
                        }
                        break
                    }
                }
            }

            if (queue.size >= MAX_QUEUE) {
                if (event.phase == InputMapper.PHASE_MOVE) {
                    dropped++
                    return false
                }
                var removedMove = false
                for (i in queue.indices) {
                    if (queue[i].phase == InputMapper.PHASE_MOVE) {
                        queue.removeAt(i)
                        dropped++
                        removedMove = true
                        break
                    }
                }
                if (!removedMove) {
                    dropped++
                    return false
                }
            }

            queue.add(event)
            wake.signalAll()
            return true
        }
    }

    fun shutdown() {
        lock.withLock {
            running = false
            queue.clear()
            wake.signalAll()
        }
        thread.interrupt()
    }

    private fun runLoop() {
        while (true) {
            var batch: List<InputEvent>? = null
            var target: ConnectionWriter? = null
            var generation = -1L
            lock.withLock {
                while (running && (queue.isEmpty() || !enabled || writer == null || grant == null)) {
                    try {
                        wake.await()
                    } catch (_: InterruptedException) {
                        if (!running) return
                    }
                }
                if (!running) return
                target = writer
                generation = activeGeneration
                val count = minOf(queue.size, MAX_BATCH)
                if (count <= 0) return@withLock
                val list = ArrayList<InputEvent>(count)
                for (i in 0 until count) list.add(queue.removeAt(0))
                batch = list
            }
            val events = batch ?: continue
            val out = target ?: continue
            val bytes = serializeBatch(events)
            val ok = out.writeBytesIfGeneration(bytes, generation)
            lock.withLock {
                if (ok) {
                    sent += events.size
                } else {
                    dropped += events.size
                }
            }
        }
    }

    private fun serializeBatch(events: List<InputEvent>): ByteArray {
        val sb = StringBuilder(events.size * 220)
        for (event in events) {
            val modifiers = JSONArray()
            for (m in event.modifiers) modifiers.put(m)
            val json = JSONObject()
                .put("type", "input")
                .put("tool", event.tool)
                .put("phase", event.phase)
                .put("contact", event.contact)
                .put("x", event.x)
                .put("y", event.y)
                .put("pressure", event.pressure)
                .put("tilt_x", event.tiltX)
                .put("tilt_y", event.tiltY)
                .put("timestamp_us", event.timestampUs)
                .put("modifiers", modifiers)
            sb.append(json.toString()).append('\n')
        }
        return sb.toString().toByteArray(Charsets.UTF_8)
    }

    companion object {
        private const val MAX_QUEUE = 256
        private const val MAX_BATCH = 32
    }
}
