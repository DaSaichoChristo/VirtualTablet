package dev.virtualtablet.stream

import android.media.MediaCodec
import android.media.MediaFormat
import android.util.Log
import android.view.Surface
import dev.virtualtablet.protocol.FLAG_KEYFRAME
import dev.virtualtablet.protocol.MSG_FRAME
import dev.virtualtablet.protocol.MSG_JSON
import dev.virtualtablet.protocol.MSG_PPS
import dev.virtualtablet.protocol.MSG_SPS
import dev.virtualtablet.protocol.PROTOCOL_VERSION
import dev.virtualtablet.protocol.Wire
import dev.virtualtablet.input.ConnectionWriter
import dev.virtualtablet.input.InputGrant
import org.json.JSONArray
import org.json.JSONObject
import java.io.BufferedInputStream
import java.io.BufferedOutputStream
import java.io.DataInputStream
import java.io.EOFException
import java.io.IOException
import java.net.InetSocketAddress
import java.net.Socket
import java.nio.ByteBuffer
import java.util.ArrayDeque
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.atomic.AtomicReference
import kotlin.concurrent.thread

data class DeviceSummary(
    val manufacturer: String,
    val model: String,
    val androidRelease: String,
    val sdk: Int,
    val displayWidth: Int,
    val displayHeight: Int,
    val refreshHz: Double,
    /** Physical panel mode width in landscape orientation, 0 if unknown. */
    val displayModeWidth: Int = 0,
    /** Physical panel mode height in landscape orientation, 0 if unknown. */
    val displayModeHeight: Int = 0,
    /** Refresh rates advertised by the panel, ascending, deduplicated. */
    val supportedRefreshRates: List<Double> = emptyList(),
    /** Refresh rate the client prefers for the stream. */
    val preferredRefreshRate: Double = 0.0
)

data class StreamStats(
    val shownFps: Double,
    val decodeAvgMs: Double,
    val decodeMaxMs: Double,
    val framesReceived: Long,
    val framesRendered: Long,
    val framesDropped: Long,
    val codecName: String,
    val sessionId: String? = null
)

interface StreamListener {
    fun onWaiting(message: String)
    fun onStreamStarted(width: Int, height: Int, fps: Int, decoderName: String, sessionId: String?)
    fun onStats(stats: StreamStats)
    fun onFatal(message: String)
    /** Session ended with close_on_end enabled; reason is "stream_ended" or "connection_lost". */
    fun onClosed(reason: String)
    /** Host granted (or, with null, revoked due to connection end) M4 input. */
    fun onInputGranted(grant: InputGrant?) {}
}

private data class Frame(val data: ByteArray, val keyframe: Boolean, val arrivalUs: Long)
private data class StreamStartInfo(
    val width: Int,
    val height: Int,
    val fps: Int,
    val sessionId: String?,
    val colorDescription: String?,
    val input: InputGrant?
)
private class FatalSessionException(message: String) : Exception(message)

/**
 * Owns the socket, handshake, MediaCodec decoder, and reconnect loop for one Surface.
 *
 * Current protocol v1 is implemented in protocol/README.md at the repository root.
 */
class StreamSession(
    private val surface: Surface,
    private val port: Int,
    private val token: String,
    private val device: DeviceSummary,
    private val listener: StreamListener,
    private val closeOnEnd: Boolean = true
) {
    private val running = AtomicBoolean(true)
    @Volatile
    private var socket: Socket? = null
    @Volatile
    private var worker: Thread? = null
    @Volatile
    private var lastError: String? = null
    @Volatile
    private var lastSessionId: String? = null

    /** Pending keyframe request (e.g. surface recreated before the stream is ready). */
    private val keyframePending = AtomicBoolean(false)
    @Volatile
    private var keyframeSender: (() -> Unit)? = null

    /** Thread-safe writer handle shared with InputSender for the active connection. */
    val connectionWriter = ConnectionWriter()

    /** Report a waiting-screen status line that always includes port and last error. */
    private fun reportWaiting(status: String) {
        val detail = lastError
        val sessionId = lastSessionId
        listener.onWaiting(
            buildString {
                append(status)
                if (sessionId != null) {
                    append("\nsession ").append(sessionId)
                }
                append("\nport ").append(port)
                if (detail != null) {
                    append("\nlast error: ").append(detail)
                } else {
                    append("\nlast error: none")
                }
            }
        )
    }

    fun start() {
        check(worker == null) { "session already started" }
        worker = thread(name = "vt-session", isDaemon = true) { sessionLoop() }
    }

    /**
     * Ask the host for an IDR on the current connection. If the stream is not
     * connected yet the request is remembered and sent once the decoder is ready.
     */
    fun requestKeyframe() {
        keyframePending.set(true)
        val sender = keyframeSender ?: return
        if (keyframePending.compareAndSet(true, false)) {
            Log.i(TAG, "requestKeyframe: requesting keyframe from host")
            sender()
        }
    }

    fun stop() {
        if (!running.getAndSet(false)) return
        keyframePending.set(false)
        keyframeSender = null
        closeQuietly(socket)
        val currentWorker = worker
        currentWorker?.interrupt()
        if (currentWorker != null && currentWorker !== Thread.currentThread()) {
            currentWorker.join(1500)
            if (currentWorker.isAlive) {
                Log.w(TAG, "session worker still exiting after stop")
            }
        }
    }

    private fun sessionLoop() {
        var failures = 0
        while (running.get()) {
            try {
                val streamed = connectAndStream()
                if (!running.get()) return
                if (streamed) failures = 0
                lastSessionId = null
                lastError = "stream ended (host closed connection)"
                if (closeOnEnd) {
                    Log.i(TAG, "session closed: reason=stream_ended (host closed stream)")
                    listener.onClosed("stream_ended")
                    return
                }
                failures++
                reportWaiting("Stream ended — reconnecting…")
                if (!sleepInterruptibly(backoffDelayMs(failures))) return
            } catch (fatal: FatalSessionException) {
                if (running.get()) listener.onFatal(fatal.message ?: "Fatal session error")
                return
            } catch (_: InterruptedException) {
                return
            } catch (error: Exception) {
                if (!running.get()) return
                val detail = error.message?.takeIf { it.isNotBlank() }
                lastError = "${error.javaClass.simpleName}: ${detail ?: "no details"}"
                lastSessionId = null
                if (closeOnEnd) {
                    Log.i(TAG, "session closed: reason=connection_lost error=$lastError")
                    listener.onClosed("connection_lost")
                    return
                }
                failures++
                reportWaiting("Waiting for host on 127.0.0.1:$port…")
                if (!sleepInterruptibly(backoffDelayMs(failures))) return
            }
        }
    }

    /** Reconnect backoff: 400 ms, 800 ms, 1.6 s, then 2 s while no host is reachable. */
    private fun backoffDelayMs(failures: Int): Long {
        val shift = (failures - 1).coerceIn(0, 4)
        return (RECONNECT_BASE_DELAY_MS shl shift).coerceAtMost(RECONNECT_MAX_DELAY_MS)
    }

    private fun sleepInterruptibly(millis: Long): Boolean =
        try {
            Thread.sleep(millis)
            true
        } catch (_: InterruptedException) {
            false
        }

    private fun connectAndStream(): Boolean {
        val connection = Socket()
        connection.tcpNoDelay = true
        socket = connection
        lastSessionId = null
        var inputAnnounced = false
        try {
            connection.connect(InetSocketAddress("127.0.0.1", port), 1000)
            // Bound every blocking read so a host that accepts TCP but then goes
            // silent cannot hang the session forever outside the reconnect loop:
            // a timeout surfaces as an IOException and is retried like any other
            // non-fatal disconnect. The generous handshake value covers host
            // encoder startup; stop() closes the socket to unblock reads sooner.
            connection.soTimeout = HANDSHAKE_TIMEOUT_MS

            val output = BufferedOutputStream(connection.getOutputStream(), 16 * 1024)
            connectionWriter.attach(output)
            fun sendJson(json: JSONObject) {
                connectionWriter.writeJson(json)
            }

            val input = DataInputStream(BufferedInputStream(connection.getInputStream(), 64 * 1024))

            sendJson(buildHello())
            reportWaiting("Connected — waiting for stream start…")

            val start = readStreamStart(input)
            lastSessionId = start.sessionId
            reportWaiting("${start.width}×${start.height}@${start.fps} — configuring decoder…")
            sendJson(JSONObject().put("type", "ready"))
            if (start.input != null) {
                inputAnnounced = true
                listener.onInputGranted(start.input)
            }

            // The host sends SPS and PPS before any access unit.
            var sps: ByteArray? = null
            var pps: ByteArray? = null
            while (sps == null || pps == null) {
                val message = Wire.readMessage(input)
                when (message.type) {
                    MSG_SPS -> sps = message.payload
                    MSG_PPS -> pps = message.payload
                    MSG_JSON -> handleHostJson(message.payload)
                    else -> throw IOException("unexpected message type ${message.type} before decoder config")
                }
            }
            val spsBytes = sps ?: throw IOException("incomplete decoder config (missing SPS)")
            val ppsBytes = pps ?: throw IOException("incomplete decoder config (missing PPS)")
            if (spsBytes.isEmpty() || ppsBytes.isEmpty()) {
                throw FatalSessionException(
                    "Host sent empty decoder config (SPS ${spsBytes.size} bytes, PPS ${ppsBytes.size} bytes)"
                )
            }

            val codec = createDecoder(spsBytes, ppsBytes, start)
            val sendKeyframeRequest = {
                try {
                    sendJson(JSONObject().put("type", "request_keyframe"))
                } catch (_: Exception) {
                    // The disconnect will be noticed by one of the loops.
                }
            }
            try {
                val codecName = codec.name ?: "unknown"
                Log.i(
                    TAG,
                    "decoder=$codecName stream=${start.width}x${start.height}@${start.fps} " +
                        "session=${start.sessionId ?: "-"} color=${start.colorDescription ?: "unknown"}"
                )
                listener.onStreamStarted(start.width, start.height, start.fps, codecName, start.sessionId)
                keyframeSender = sendKeyframeRequest
                if (keyframePending.getAndSet(false)) sendKeyframeRequest()

                val queue = ArrayBlockingQueue<Frame>(FRAME_QUEUE_CAPACITY)
                val streamEnded = AtomicBoolean(false)
                val awaitingKeyframe = AtomicBoolean(false)
                val received = AtomicLong(0)
                val rendered = AtomicLong(0)
                val dropped = AtomicLong(0)
                val readerFailure = AtomicReference<Throwable?>(null)
                val lastKeyframeRequestNs = AtomicLong(0)

                // A live stream sends frames continuously; several seconds of
                // socket silence means the host stalled without closing TCP.
                // Timing out here ends the stream and re-enters the reconnect
                // loop (with a fresh decoder) instead of freezing on the last frame.
                connection.soTimeout = STREAM_STALL_TIMEOUT_MS

                val reader = thread(name = "vt-reader", isDaemon = true) {
                    try {
                        while (running.get() && !streamEnded.get()) {
                            val message = Wire.readMessage(input)
                            when (message.type) {
                                MSG_FRAME -> {
                                    received.incrementAndGet()
                                    val keyframe = (message.flags and FLAG_KEYFRAME) != 0
                                    val needKeyframe = submitFrame(
                                        message.payload, keyframe, queue, awaitingKeyframe, dropped
                                    )
                                    if (needKeyframe) {
                                        val nowNs = System.nanoTime()
                                        val lastNs = lastKeyframeRequestNs.get()
                                        if (nowNs - lastNs >= KEYFRAME_REQUEST_INTERVAL_NS &&
                                            lastKeyframeRequestNs.compareAndSet(lastNs, nowNs)
                                        ) {
                                            try {
                                                sendJson(JSONObject().put("type", "request_keyframe"))
                                            } catch (_: Exception) {
                                                // The disconnect will be noticed by one of the loops.
                                            }
                                        }
                                    }
                                }

                                MSG_JSON -> {
                                    try {
                                        handleHostJson(message.payload)
                                    } catch (failure: Throwable) {
                                        readerFailure.compareAndSet(null, failure)
                                        break
                                    }
                                }

                                MSG_SPS, MSG_PPS -> {
                                    // Parameter sets are fixed for the life of a protocol v1 session.
                                }

                                else -> Log.w(TAG, "ignoring unknown host message type ${message.type}")
                            }
                        }
                    } catch (_: EOFException) {
                    } catch (error: Exception) {
                        if (running.get()) readerFailure.compareAndSet(null, error)
                    } finally {
                        streamEnded.set(true)
                    }
                }

                val sendStats: (StreamStats) -> Unit = { stats ->
                    try {
                        sendJson(statsToJson(stats))
                    } catch (_: Exception) {
                        // If the socket is gone, the decoder loop will end shortly.
                    }
                }

                try {
                    decodeLoop(
                        codec, queue, streamEnded, start, codecName,
                        received, dropped, rendered, sendStats
                    )
                } finally {
                    streamEnded.set(true)
                    closeQuietly(connection)
                    reader.join(1000)
                }

                if (running.get()) {
                    readerFailure.get()?.let { throw it }
                }
                return true
            } finally {
                if (keyframeSender === sendKeyframeRequest) keyframeSender = null
                stopAndRelease(codec)
            }
        } finally {
            connectionWriter.detach()
            if (inputAnnounced) listener.onInputGranted(null)
            if (socket === connection) socket = null
            closeQuietly(connection)
        }
    }

    private fun buildHello(): JSONObject {
        val deviceJson = JSONObject()
            .put("manufacturer", device.manufacturer)
            .put("model", device.model)
            .put("android_release", device.androidRelease)
            .put("sdk", device.sdk)
            .put("display_width", device.displayWidth)
            .put("display_height", device.displayHeight)
            .put("refresh_hz", device.refreshHz)
        // M3 optional fields: physical panel mode (landscape) and refresh rates.
        // Omitted when unknown so older/minimal hosts keep working.
        if (device.displayModeWidth > 0 && device.displayModeHeight > 0) {
            deviceJson
                .put("display_mode_width", device.displayModeWidth)
                .put("display_mode_height", device.displayModeHeight)
        }
        if (device.supportedRefreshRates.isNotEmpty()) {
            val rates = JSONArray()
            for (rate in device.supportedRefreshRates) rates.put(rate)
            deviceJson.put("supported_refresh_rates", rates)
        }
        if (device.preferredRefreshRate > 0.0) {
            deviceJson.put("preferred_refresh_rate", device.preferredRefreshRate)
        }
        return JSONObject()
            .put("type", "hello")
            .put("protocol", PROTOCOL_VERSION)
            .put("token", token)
            .put("device", deviceJson)
            .put("codecs", JSONArray().put("h264"))
            .put(
                "input",
                JSONObject()
                    .put("version", 1)
                    .put("touch", true)
                    .put("pen", true)
                    .put("max_contacts", 10)
                    .put("keyboard", true)
            )
    }

    private fun parseInputGrant(input: JSONObject?): InputGrant? {
        if (input == null) return null
        if (input.optInt("version", -1) != 1) return null
        val coordinateSpace = input.optString("coordinate_space", "video_content")
        if (coordinateSpace != "video_content") return null
        val touch = input.optBoolean("touch", false)
        val pen = input.optBoolean("pen", false)
        val eraser = pen && input.optBoolean("eraser", false)
        val keyboard = input.optBoolean("keyboard", false)
        if (!touch && !pen && !keyboard) return null
        val maxContacts = input.optInt("max_contacts", 10).coerceIn(1, 10)
        return InputGrant(
            version = 1,
            touch = touch,
            pen = pen,
            eraser = eraser,
            maxContacts = maxContacts,
            coordinateSpace = coordinateSpace,
            keyboard = keyboard
        )
    }

    private fun readStreamStart(input: DataInputStream): StreamStartInfo {
        while (true) {
            val message = Wire.readMessage(input)
            if (message.type != MSG_JSON) {
                throw IOException("expected stream_start, got binary message type ${message.type}")
            }
            val json = JSONObject(String(message.payload, Charsets.UTF_8))
            when (json.optString("type")) {
                "stream_start" -> {
                    val protocol = json.optInt("protocol", -1)
                    if (protocol != PROTOCOL_VERSION) {
                        throw FatalSessionException(
                            "Host protocol $protocol is not supported (need $PROTOCOL_VERSION)"
                        )
                    }
                    val codec = json.optString("codec")
                    if (codec != "h264") {
                        throw FatalSessionException("Unsupported codec from host: $codec")
                    }
                    val width = json.optInt("width", 0)
                    val height = json.optInt("height", 0)
                    val fps = json.optInt("fps", 0)
                    if (width !in 16..8192 || height !in 16..8192 || fps !in 1..240) {
                        throw FatalSessionException("Invalid stream geometry: ${width}x${height}@$fps")
                    }
                    val sessionId = json.optString("session_id").takeIf { it.isNotBlank() }
                    val colorDescription = json.optJSONObject("color")?.let { color ->
                        listOf("primaries", "transfer", "matrix", "range").joinToString("/") {
                            color.optString(it, "?")
                        }
                    }
                    val inputGrant = parseInputGrant(json.optJSONObject("input"))
                    return StreamStartInfo(
                        width, height, fps, sessionId, colorDescription, inputGrant
                    )
                }

                "error" -> throwHostError(json)
                "info" -> Log.i(TAG, "host: ${json.optString("message")}")
                else -> throw IOException(
                    "unexpected control message before stream_start: ${json.optString("type")}"
                )
            }
        }
    }

    private fun handleHostJson(payload: ByteArray) {
        val json = JSONObject(String(payload, Charsets.UTF_8))
        when (json.optString("type")) {
            "error" -> throwHostError(json)
            "info" -> Log.i(TAG, "host: ${json.optString("message")}")
            else -> Log.i(TAG, "host control: ${json.optString("type")}")
        }
    }

    private fun throwHostError(json: JSONObject): Nothing {
        val code = json.optString("code", "error")
        val message = json.optString("message", "")
        val text = "$code: $message"
        if (json.optBoolean("fatal", false)) throw FatalSessionException(text)
        throw IOException(text)
    }

    private fun statsToJson(stats: StreamStats): JSONObject =
        JSONObject()
            .put("type", "stats")
            .put("shown_fps", stats.shownFps)
            .put("decode_avg_ms", stats.decodeAvgMs)
            .put("decode_max_ms", stats.decodeMaxMs)
            .put("frames_received", stats.framesReceived)
            .put("frames_rendered", stats.framesRendered)
            .put("frames_dropped", stats.framesDropped)
            .put("codec", stats.codecName)

    private fun createDecoder(sps: ByteArray, pps: ByteArray, start: StreamStartInfo): MediaCodec {
        // A destroyed/backgrounded surface is not a fatal decoder failure: it
        // just ends this attempt and the session reconnects on a live surface.
        if (!surface.isValid) {
            throw IOException("surface is not valid; waiting for surface recreation")
        }
        val format = MediaFormat.createVideoFormat(
            MediaFormat.MIMETYPE_VIDEO_AVC, start.width, start.height
        ).apply {
            setByteBuffer("csd-0", ByteBuffer.wrap(START_CODE + sps))
            setByteBuffer("csd-1", ByteBuffer.wrap(START_CODE + pps))
            setInteger(MediaFormat.KEY_FRAME_RATE, start.fps)
            setInteger(
                MediaFormat.KEY_MAX_INPUT_SIZE,
                maxOf(start.width * start.height * 3, 4 * 1024 * 1024)
            )
            setInteger(MediaFormat.KEY_PRIORITY, 0)
            setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
        }

        // Color handling: intentionally do NOT set KEY_COLOR_* overrides.
        // The host emits H.264 Main with BT.709 primaries/transfer/matrix and
        // limited (tv) range in the SPS VUI; the decoder (c2.mtk.avc.decoder on
        // the XP-Pen Magic Note Pad, Android 14) applies that metadata to the
        // Surface directly. Forcing color keys has caused crushed blacks and
        // double matrix conversion on some OEM decoders, so only add a targeted
        // override if a concrete device defect is measured and documented.

        val codec = MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
        try {
            codec.configure(format, surface, null, 0)
            codec.start()
        } catch (error: Exception) {
            stopAndRelease(codec)
            if (!surface.isValid) {
                throw IOException(
                    "surface became invalid during decoder configuration: " +
                        "${error.javaClass.simpleName}: ${error.message}"
                )
            }
            throw FatalSessionException(
                "Decoder rejected ${start.width}×${start.height}@${start.fps}: " +
                    "${error.javaClass.simpleName}: ${error.message}"
            )
        }
        if (!surface.isValid) {
            stopAndRelease(codec)
            throw IOException("surface became invalid after decoder start")
        }
        return codec
    }

    private fun decodeLoop(
        codec: MediaCodec,
        queue: ArrayBlockingQueue<Frame>,
        streamEnded: AtomicBoolean,
        start: StreamStartInfo,
        codecName: String,
        received: AtomicLong,
        dropped: AtomicLong,
        rendered: AtomicLong,
        sendStats: (StreamStats) -> Unit
    ) {
        val info = MediaCodec.BufferInfo()
        val ptsClock = MonotonicPtsClock(start.fps)
        val inputArrivals = ArrayDeque<Long>()
        var heldInput: Frame? = null
        var lastReportNs = System.nanoTime()
        var lastHostSendNs = lastReportNs
        var lastRendered = 0L
        var intervalFrames = 0
        var latencySumUs = 0L
        var latencyMaxUs = 0L

        val onRendered: (Long) -> Unit = { latencyUs ->
            intervalFrames++
            latencySumUs += latencyUs
            if (latencyUs > latencyMaxUs) latencyMaxUs = latencyUs
        }

        fun surfaceUsable(): Boolean =
            running.get() && !streamEnded.get() && surface.isValid

        // releaseOutputBuffer(render=true) is the only call that pushes a frame
        // into the SurfaceView's BLASTBufferQueue. If the surface is gone or
        // the session is stopping, never render; release the buffer back to the
        // codec without touching the surface.
        fun releaseOutput(index: Int, render: Boolean): Boolean {
            if (index < 0) return false
            val renderNow = render && surfaceUsable()
            codec.releaseOutputBuffer(index, renderNow)
            return renderNow
        }

        while (running.get() && !streamEnded.get()) {
            var didWork = false

            if (!surface.isValid) {
                throw IOException("surface became invalid during decode")
            }

            // Continuously drain all ready decoder output without blocking.
            // Input is already paced to the fixed-rate presentation clock,
            // so every decoded frame is rendered immediately instead of
            // being held or collapsed (which would drop frames whenever the
            // independent render schedule drifted against input pacing).
            var surfaceFailed = false
            while (true) {
                val outputIndex = codec.dequeueOutputBuffer(info, 0)
                if (outputIndex < 0) {
                    if (outputIndex == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                        Log.i(TAG, "decoder output format changed: ${codec.outputFormat}")
                    }
                    break
                }

                val isConfig =
                    (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG) != 0
                val hasFrame = info.size > 0 && !isConfig
                if (!hasFrame) {
                    releaseOutput(outputIndex, false)
                    continue
                }

                val outputNowUs = System.nanoTime() / 1000
                val arrivalUs =
                    if (inputArrivals.isNotEmpty()) inputArrivals.removeFirst() else outputNowUs
                val latencyUs = (outputNowUs - arrivalUs).coerceAtLeast(0L)

                if (!surfaceUsable()) {
                    releaseOutput(outputIndex, false)
                    dropped.incrementAndGet()
                    surfaceFailed = true
                    break
                }

                val didRender = releaseOutput(outputIndex, true)
                if (didRender) {
                    rendered.incrementAndGet()
                    onRendered(latencyUs)
                } else {
                    dropped.incrementAndGet()
                }
                didWork = true
            }

            if (surfaceFailed) {
                if (running.get() && !streamEnded.get()) {
                    throw IOException("surface became invalid while draining decoder output")
                }
                break
            }

            // Pull one frame without blocking (drain queue only as paced).
            if (heldInput == null) {
                val nextFrame = queue.poll()
                if (nextFrame != null) {
                    heldInput = nextFrame
                    didWork = true
                }
            }

            // Feed at most one input frame, paced to the monotonic fixed-rate
            // presentation clock so presentation timestamps stay stable and
            // can never run far ahead of wall clock during network bursts.
            val frame = heldInput
            if (frame != null) {
                val nowFeedUs = System.nanoTime() / 1000
                val duePtsUs = ptsClock.peekPtsUs(nowFeedUs)
                if (nowFeedUs >= duePtsUs) {
                    if (!surfaceUsable()) {
                        heldInput = null
                        if (running.get() && !streamEnded.get()) {
                            throw IOException("surface became invalid before queueInputBuffer")
                        }
                        break
                    }
                    val inputIndex = codec.dequeueInputBuffer(0)
                    if (inputIndex >= 0) {
                        val buffer = codec.getInputBuffer(inputIndex)
                            ?: throw IOException(
                                "MediaCodec returned null for input buffer $inputIndex"
                            )
                        if (buffer.capacity() < frame.data.size) {
                            throw IOException(
                                "input buffer too small: ${frame.data.size} bytes > ${buffer.capacity()}"
                            )
                        }
                        buffer.clear()
                        buffer.put(frame.data)
                        val ptsUs = ptsClock.nextPtsUs(nowFeedUs)
                        codec.queueInputBuffer(
                            inputIndex,
                            0,
                            frame.data.size,
                            ptsUs,
                            if (frame.keyframe) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0
                        )
                        inputArrivals.addLast(frame.arrivalUs)
                        if (inputArrivals.size > MAX_TRACKED_INPUT_ARRIVALS) {
                            inputArrivals.removeFirst()
                        }
                        heldInput = null
                        didWork = true
                    }
                }
            }

            val nowNs = System.nanoTime()
            val elapsedNs = nowNs - lastReportNs
            if (elapsedNs >= REPORT_INTERVAL_NS) {
                val renderedDelta = rendered.get() - lastRendered
                val shownFps = renderedDelta * 1_000_000_000.0 / elapsedNs
                val avgMs = if (intervalFrames > 0) {
                    latencySumUs.toDouble() / intervalFrames / 1000.0
                } else {
                    0.0
                }
                val stats = StreamStats(
                    shownFps = shownFps,
                    decodeAvgMs = avgMs,
                    decodeMaxMs = latencyMaxUs / 1000.0,
                    framesReceived = received.get(),
                    framesRendered = rendered.get(),
                    framesDropped = dropped.get(),
                    codecName = codecName,
                    sessionId = start.sessionId
                )
                listener.onStats(stats)
                if (nowNs - lastHostSendNs >= HOST_STATS_INTERVAL_NS) {
                    sendStats(stats)
                    lastHostSendNs = nowNs
                }
                lastReportNs = nowNs
                lastRendered = rendered.get()
                intervalFrames = 0
                latencySumUs = 0
                latencyMaxUs = 0
            }

            if (didWork) continue

            // Never block long: wake at the next input slot or after at
            // most 1 ms so decoder output is drained continuously.
            val loopNowUs = nowNs / 1000
            var waitUs = MAX_DECODE_WAIT_US
            if (heldInput != null) {
                val dueUs = ptsClock.peekPtsUs(loopNowUs)
                waitUs = minOf(waitUs, (dueUs - loopNowUs).coerceAtLeast(1L))
            }
            val waitMs = ((waitUs + 999L) / 1000L).coerceAtLeast(1L)
            if (heldInput == null) {
                val nextFrame = queue.poll(waitMs, TimeUnit.MILLISECONDS)
                if (nextFrame != null) heldInput = nextFrame
            } else {
                Thread.sleep(waitMs)
            }
        }
    }

    /**
     * Enqueue a frame into the bounded queue. Returns true if the caller should
     * ask the host for a new keyframe because an incomplete frame was dropped.
     */
    private fun submitFrame(
        data: ByteArray,
        keyframe: Boolean,
        queue: ArrayBlockingQueue<Frame>,
        awaitingKeyframe: AtomicBoolean,
        dropped: AtomicLong
    ): Boolean {
        if (awaitingKeyframe.get()) {
            if (!keyframe) {
                dropped.incrementAndGet()
                return false
            }
            awaitingKeyframe.set(false)
        }

        val frame = Frame(data, keyframe, System.nanoTime() / 1000)
        if (queue.offer(frame)) return false

        // Count frames actually removed: queue.size + clear() would race the
        // decoder thread's poll() and could count a frame that gets decoded
        // as dropped. drainTo() only counts frames this call removed.
        val discardedFrames = mutableListOf<Frame>()
        queue.drainTo(discardedFrames)
        dropped.addAndGet(discardedFrames.size.toLong())

        if (keyframe) {
            if (!queue.offer(frame)) {
                dropped.incrementAndGet()
                awaitingKeyframe.set(true)
                return true
            }
            return false
        }

        dropped.incrementAndGet()
        awaitingKeyframe.set(true)
        return true
    }

    companion object {
        private const val TAG = "VTSession"
        private const val FRAME_QUEUE_CAPACITY = 8
        private const val MAX_TRACKED_INPUT_ARRIVALS = 64
        private const val MAX_DECODE_WAIT_US = 1_000L
        private const val REPORT_INTERVAL_NS = 500_000_000L
        private const val HOST_STATS_INTERVAL_NS = 1_000_000_000L
        private const val KEYFRAME_REQUEST_INTERVAL_NS = 1_000_000_000L
        private const val HANDSHAKE_TIMEOUT_MS = 15_000
        private const val STREAM_STALL_TIMEOUT_MS = 5_000
        private const val RECONNECT_BASE_DELAY_MS = 400L
        private const val RECONNECT_MAX_DELAY_MS = 2_000L
        private val START_CODE = byteArrayOf(0, 0, 0, 1)

        private fun closeQuietly(socket: Socket?) {
            try {
                socket?.close()
            } catch (_: Exception) {
            }
        }

        private fun stopAndRelease(codec: MediaCodec) {
            try {
                codec.stop()
            } catch (_: Exception) {
            }
            try {
                codec.release()
            } catch (_: Exception) {
            }
        }
    }
}
