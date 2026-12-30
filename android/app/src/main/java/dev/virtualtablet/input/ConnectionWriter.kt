package dev.virtualtablet.input

import org.json.JSONObject
import java.io.BufferedOutputStream
import java.io.IOException

/**
 * Shared, thread-safe handle to the active connection's JSON output stream.
 * StreamSession control messages and InputSender input lines both write through
 * this object under the same lock, so lines can never interleave. The
 * generation counter lets InputSender detect a reconnect and drop batches that
 * were queued for a previous connection.
 */
class ConnectionWriter {
    private val lock = Any()
    private var output: BufferedOutputStream? = null
    private var generation: Long = 0L

    fun attach(out: BufferedOutputStream) {
        synchronized(lock) {
            output = out
            generation++
        }
    }

    fun detach() {
        synchronized(lock) {
            output = null
            generation++
        }
    }

    fun currentGeneration(): Long = synchronized(lock) { generation }

    @Throws(IOException::class)
    fun writeJson(json: JSONObject) {
        val bytes = (json.toString() + "\n").toByteArray(Charsets.UTF_8)
        synchronized(lock) {
            val out = output ?: throw IOException("connection not attached")
            out.write(bytes)
            out.flush()
        }
    }

    fun writeBytesIfGeneration(bytes: ByteArray, expectedGeneration: Long): Boolean {
        synchronized(lock) {
            val out = output ?: return false
            if (generation != expectedGeneration) return false
            return try {
                out.write(bytes)
                out.flush()
                true
            } catch (_: IOException) {
                false
            }
        }
    }
}
