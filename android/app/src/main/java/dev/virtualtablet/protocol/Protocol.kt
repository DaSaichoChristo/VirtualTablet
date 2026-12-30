package dev.virtualtablet.protocol

import java.io.DataInputStream
import java.io.IOException
import java.nio.ByteBuffer
import java.nio.ByteOrder

/** Wire protocol v1 shared with host/src/protocol.rs. */
const val PROTOCOL_VERSION = 1

const val MSG_SPS = 1
const val MSG_PPS = 2
const val MSG_FRAME = 3
const val MSG_JSON = 16

const val FLAG_KEYFRAME = 1

const val MEDIA_HEADER_SIZE = 16
const val MAX_MEDIA_PAYLOAD = 16 * 1024 * 1024

data class WireMessage(
    val type: Int,
    val flags: Int,
    val ptsUs: Long,
    val payload: ByteArray
)

object Wire {
    /**
     * Reads one host -> client frame:
     * u8 type, u8 flags, u16 reserved, u32 length, u64 pts_us (all little-endian), payload.
     */
    fun readMessage(input: DataInputStream): WireMessage {
        val header = ByteArray(MEDIA_HEADER_SIZE)
        input.readFully(header)
        val buffer = ByteBuffer.wrap(header).order(ByteOrder.LITTLE_ENDIAN)
        val type = buffer.get().toInt() and 0xff
        val flags = buffer.get().toInt() and 0xff
        val reserved = buffer.short
        val length = buffer.int
        val ptsUs = buffer.long
        // protocol/README.md: reserved must be 0 and the receiver rejects non-zero.
        if (type == 0 || reserved.toInt() != 0 || length < 0 || length > MAX_MEDIA_PAYLOAD) {
            throw IOException("invalid media frame: type=$type reserved=$reserved length=$length")
        }
        val payload = ByteArray(length)
        input.readFully(payload)
        return WireMessage(type, flags, ptsUs, payload)
    }
}
