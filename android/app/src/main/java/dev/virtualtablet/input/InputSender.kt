package dev.virtualtablet.input

import org.json.JSONArray
import org.json.JSONObject
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.withLock

/**
 * Dedicated sender thread with a bounded queue (~256 events) for tablet -> host
 * input/key lines. Touch moves are coalesced per (tool, contact); key repeats
 * are coalesced per keycode best-effort. Writes are batched per wake-up and
 * share the connection writer lock with StreamSession control messages. The
 * queue is cleared on grant change / reconnect / disable, and batches are
 * tagged with the connection generation they were queued for.
 */
class InputSender {
    data class Stats(val sent: Long, val dropped: Long, val coalesced: Long)

    private sealed interface Outgoing {
        data class Touch(val event: InputEvent) : Outgoing
        data class Key(val event: KeyInputEvent) : Outgoing
    }

    private val lock = ReentrantLock()
    private val wake = lock.newCondition()
    private val queue = ArrayList<Outgoing>(MAX_QUEUE)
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

    /** Enqueue one touch/stylus input event. Returns false when disabled or dropped. */
    fun offer(event: InputEvent): Boolean {
        lock.withLock {
            val w = writer
            if (!enabled || w == null || grant?.hasAnyTool != true) return false
            if (activeGeneration < 0L) activeGeneration = w.currentGeneration()

            if (event.phase == InputMapper.PHASE_MOVE) {
                // Coalesce with the newest queued event for the same contact if
                // it is itself a move (replace in place to preserve ordering).
                for (i in queue.indices.reversed()) {
                    val pending = queue[i]
                    if (pending is Outgoing.Touch &&
                        pending.event.tool == event.tool &&
                        pending.event.contact == event.contact
                    ) {
                        if (pending.event.phase == InputMapper.PHASE_MOVE) {
                            queue[i] = Outgoing.Touch(event)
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
                if (!removeFirstQueuedMove()) {
                    dropped++
                    return false
                }
            }

            queue.add(Outgoing.Touch(event))
            wake.signalAll()
            return true
        }
    }

    /** Enqueue one key event. Returns false when not granted, disabled, or dropped. */
    fun offerKey(key: KeyInputEvent): Boolean {
        if (key.keycode < 0 || key.keycode > MAX_EVDEV_KEYCODE) return false
        if (key.phase != KeyMapper.PHASE_DOWN &&
            key.phase != KeyMapper.PHASE_UP &&
            key.phase != KeyMapper.PHASE_REPEAT
        ) {
            return false
        }
        lock.withLock {
            val w = writer
            if (!enabled || w == null || grant?.hasKeyboard != true) return false
            if (activeGeneration < 0L) activeGeneration = w.currentGeneration()

            if (key.phase == KeyMapper.PHASE_REPEAT) {
                // Best-effort repeat coalescing: replace the newest pending
                // repeat for the same keycode unless a down/up intervened.
                for (i in queue.indices.reversed()) {
                    val pending = queue[i]
                    if (pending is Outgoing.Key && pending.event.keycode == key.keycode) {
                        if (pending.event.phase == KeyMapper.PHASE_REPEAT) {
                            queue[i] = Outgoing.Key(key)
                            coalesced++
                            wake.signalAll()
                            return true
                        }
                        break
                    }
                }
            }

            if (queue.size >= MAX_QUEUE) {
                val evictedMove = removeFirstQueuedMove()
                if (!evictedMove) {
                    if (key.phase == KeyMapper.PHASE_REPEAT) {
                        dropped++
                        return false
                    }
                    val repeatIndex = queue.indexOfFirst {
                        it is Outgoing.Key && it.event.phase == KeyMapper.PHASE_REPEAT
                    }
                    if (repeatIndex >= 0) {
                        queue.removeAt(repeatIndex)
                        dropped++
                    } else {
                        dropped++
                        return false
                    }
                }
            }

            queue.add(Outgoing.Key(key))
            wake.signalAll()
            return true
        }
    }

    /** Caller holds lock. Removes the oldest queued move and counts it as dropped. */
    private fun removeFirstQueuedMove(): Boolean {
        for (i in queue.indices) {
            val pending = queue[i]
            if (pending is Outgoing.Touch && pending.event.phase == InputMapper.PHASE_MOVE) {
                queue.removeAt(i)
                dropped++
                return true
            }
        }
        return false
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
            var batch: List<Outgoing>? = null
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
                val list = ArrayList<Outgoing>(count)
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

    private fun serializeBatch(events: List<Outgoing>): ByteArray {
        val sb = StringBuilder(events.size * 220)
        for (entry in events) {
            val json = when (entry) {
                is Outgoing.Touch -> {
                    val event = entry.event
                    val modifiers = JSONArray()
                    for (m in event.modifiers) modifiers.put(m)
                    JSONObject()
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
                }

                is Outgoing.Key -> {
                    val event = entry.event
                    val modifiers = JSONArray()
                    for (m in event.modifiers) modifiers.put(m)
                    JSONObject()
                        .put("type", "key")
                        .put("keycode", event.keycode)
                        .put("phase", event.phase)
                        .put("modifiers", modifiers)
                        .put("timestamp_us", event.timestampUs)
                }
            }
            sb.append(json.toString()).append('\n')
        }
        return sb.toString().toByteArray(Charsets.UTF_8)
    }

    companion object {
        private const val MAX_QUEUE = 256
        private const val MAX_BATCH = 32
        private const val MAX_EVDEV_KEYCODE = 0x2ff
    }
}
