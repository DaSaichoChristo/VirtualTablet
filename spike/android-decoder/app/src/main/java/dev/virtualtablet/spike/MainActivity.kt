package dev.virtualtablet.spike

import android.app.Activity
import android.graphics.Color
import android.media.MediaCodec
import android.media.MediaFormat
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.view.Gravity
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.WindowInsets
import android.view.WindowInsetsController
import android.view.WindowManager
import android.widget.FrameLayout
import android.widget.TextView
import java.io.BufferedInputStream
import java.io.DataInputStream
import java.io.EOFException
import java.net.InetSocketAddress
import java.net.Socket
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import kotlin.concurrent.thread

/**
 * Milestone 0 decode harness.
 *
 * Connects to 127.0.0.1:$port (forwarded from the host with `adb reverse`), parses the
 * VTM0 stream protocol, decodes H.264 with MediaCodec into a full-screen SurfaceView,
 * and overlays simple throughput/latency statistics.
 */
class MainActivity : Activity(), SurfaceHolder.Callback {

    private lateinit var surfaceView: SurfaceView
    private lateinit var statsView: TextView
    private val mainHandler = Handler(Looper.getMainLooper())
    private var session: StreamSession? = null
    private var port = 27100

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        port = intent.getIntExtra("port", 27100)

        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        window.setDecorFitsSystemWindows(false)

        val root = FrameLayout(this)
        surfaceView = SurfaceView(this)
        surfaceView.holder.addCallback(this)
        root.addView(
            surfaceView,
            FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT
            )
        )

        statsView = TextView(this).apply {
            setTextColor(Color.WHITE)
            textSize = 14f
            setShadowLayer(3f, 0f, 0f, Color.BLACK)
            setPadding(28, 24, 28, 24)
            text = "VT Spike — waiting for surface"
        }
        root.addView(
            statsView,
            FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.TOP or Gravity.START
            )
        )
        setContentView(root)
        hideSystemBars()
    }

    private fun hideSystemBars() {
        // Use the decor view: this tablet's ROM throws if Window.getInsetsController()
        // is called before the decor view has been installed.
        val controller = window.decorView.windowInsetsController ?: return
        controller.hide(WindowInsets.Type.systemBars())
        controller.systemBarsBehavior =
            WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) hideSystemBars()
    }

    override fun surfaceCreated(holder: SurfaceHolder) {
        val newSession = StreamSession(holder.surface, port) { stats ->
            mainHandler.post { statsView.text = stats }
        }
        session = newSession
        newSession.start()
    }

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) = Unit

    override fun surfaceDestroyed(holder: SurfaceHolder) {
        session?.stop()
        session = null
    }

    override fun onDestroy() {
        session?.stop()
        session = null
        super.onDestroy()
    }
}

private data class Frame(val data: ByteArray, val keyframe: Boolean, val arrivalUs: Long)
private data class WireMessage(val type: Int, val flags: Int, val ptsUs: Long, val payload: ByteArray)

/**
 * Owns the socket, decoder, and decode worker for one Surface.
 */
private class StreamSession(
    private val surface: Surface,
    private val port: Int,
    private val onStats: (String) -> Unit
) {
    private val running = AtomicBoolean(true)
    @Volatile private var socket: Socket? = null
    @Volatile private var worker: Thread? = null

    fun start() {
        check(worker == null)
        worker = thread(name = "vt-session", isDaemon = true) { sessionLoop() }
    }

    fun stop() {
        if (!running.getAndSet(false)) return
        try {
            socket?.close()
        } catch (_: Exception) {
        }
        worker?.interrupt()
        worker?.join(1500)
    }

    private fun sessionLoop() {
        while (running.get()) {
            try {
                connectAndStream()
                if (running.get()) {
                    onStats("Stream ended — reconnecting…")
                    Thread.sleep(300)
                }
            } catch (e: Exception) {
                if (running.get()) {
                    onStats("Waiting for host on 127.0.0.1:$port\n${e.javaClass.simpleName}: ${e.message ?: ""}")
                    try {
                        Thread.sleep(500)
                    } catch (_: InterruptedException) {
                        return
                    }
                }
            }
        }
    }

    private fun connectAndStream() {
        val s = Socket()
        s.tcpNoDelay = true
        socket = s
        try {
            s.connect(InetSocketAddress("127.0.0.1", port), 1000)
            s.soTimeout = 0
            val input = DataInputStream(BufferedInputStream(s.getInputStream(), 1 shl 16))

            val magic = ByteArray(4)
            input.readFully(magic)
            check(String(magic, Charsets.US_ASCII) == "VTM0") { "bad stream magic" }

            val handshake = ByteArray(16)
            input.readFully(handshake)
            val hb = ByteBuffer.wrap(handshake).order(ByteOrder.LITTLE_ENDIAN)
            val width = hb.int
            val height = hb.int
            val fps = hb.int
            val bitrate = hb.int
            check(width in 16..8192 && height in 16..8192 && fps in 1..240) { "bad stream parameters" }

            var sps: ByteArray? = null
            var pps: ByteArray? = null
            var firstFrame: WireMessage? = null
            while (running.get() && firstFrame == null) {
                val msg = readMessage(input)
                when (msg.type) {
                    TYPE_SPS -> sps = msg.payload
                    TYPE_PPS -> pps = msg.payload
                    TYPE_FRAME -> firstFrame = msg
                }
            }
            if (!running.get()) return
            val configSps = checkNotNull(sps) { "stream has no SPS" }
            val configPps = checkNotNull(pps) { "stream has no PPS" }
            val initialFrame = checkNotNull(firstFrame) { "stream ended before first frame" }

            val format = MediaFormat.createVideoFormat(
                MediaFormat.MIMETYPE_VIDEO_AVC, width, height
            ).apply {
                setByteBuffer("csd-0", ByteBuffer.wrap(START_CODE + configSps))
                setByteBuffer("csd-1", ByteBuffer.wrap(START_CODE + configPps))
                setInteger(MediaFormat.KEY_FRAME_RATE, fps)
                setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, maxOf(width * height * 3, 4 * 1024 * 1024))
                setInteger(MediaFormat.KEY_PRIORITY, 0)
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                    setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                }
            }

            val codec = MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
            try {
                codec.configure(format, surface, null, 0)
                codec.start()
                val codecName = codec.name
                onStats("$width×$height@$fps  $bitrate bps\ncodec: $codecName\nwarming up…")

                val queue = ArrayBlockingQueue<Frame>(8)
                val streamEnded = AtomicBoolean(false)
                val awaitingKeyframe = AtomicBoolean(false)
                val received = AtomicLong(0)
                val dropped = AtomicLong(0)
                val rendered = AtomicLong(0)

                submitFrame(initialFrame, queue, awaitingKeyframe, dropped)
                received.incrementAndGet()

                val reader = thread(name = "vt-reader", isDaemon = true) {
                    try {
                        while (running.get() && !streamEnded.get()) {
                            val msg = readMessage(input)
                            if (msg.type != TYPE_FRAME) continue
                            received.incrementAndGet()
                            submitFrame(msg, queue, awaitingKeyframe, dropped)
                        }
                    } catch (_: EOFException) {
                    } catch (_: Exception) {
                    } finally {
                        streamEnded.set(true)
                    }
                }

                try {
                    decodeLoop(
                        codec, queue, streamEnded, width, height, fps, codecName,
                        received, dropped, rendered
                    )
                } finally {
                    streamEnded.set(true)
                    try {
                        s.close()
                    } catch (_: Exception) {
                    }
                    reader.join(1000)
                }
            } finally {
                try {
                    codec.stop()
                } catch (_: Exception) {
                }
                try {
                    codec.release()
                } catch (_: Exception) {
                }
            }
        } finally {
            if (socket === s) socket = null
            try {
                s.close()
            } catch (_: Exception) {
            }
        }
    }

    private fun submitFrame(
        msg: WireMessage,
        queue: ArrayBlockingQueue<Frame>,
        awaitingKeyframe: AtomicBoolean,
        dropped: AtomicLong
    ) {
        val isKey = (msg.flags and FLAG_KEYFRAME) != 0
        if (awaitingKeyframe.get()) {
            if (!isKey) {
                dropped.incrementAndGet()
                return
            }
            awaitingKeyframe.set(false)
        }
        val arrivalUs = System.nanoTime() / 1000
        val frame = Frame(msg.payload, isKey, arrivalUs)
        if (!queue.offer(frame)) {
            val queued = queue.size
            queue.clear()
            dropped.addAndGet(queued.toLong())
            if (isKey) {
                if (!queue.offer(frame)) dropped.incrementAndGet()
            } else {
                awaitingKeyframe.set(true)
                dropped.incrementAndGet()
            }
        }
    }

    private fun decodeLoop(
        codec: MediaCodec,
        queue: ArrayBlockingQueue<Frame>,
        streamEnded: AtomicBoolean,
        width: Int,
        height: Int,
        fps: Int,
        codecName: String,
        received: AtomicLong,
        dropped: AtomicLong,
        rendered: AtomicLong
    ) {
        val info = MediaCodec.BufferInfo()
        var lastReportNs = System.nanoTime()
        var lastRendered = 0L
        var intervalFrames = 0
        var latencySumUs = 0L
        var latencyMaxUs = 0L

        while (running.get() && !streamEnded.get()) {
            val frame = queue.poll(2, TimeUnit.MILLISECONDS)
            if (frame != null) {
                var inputIndex = codec.dequeueInputBuffer(10_000)
                while (inputIndex < 0 && running.get() && !streamEnded.get()) {
                    drainOutput(codec, info, rendered, { lat ->
                        intervalFrames++
                        latencySumUs += lat
                        if (lat > latencyMaxUs) latencyMaxUs = lat
                    })
                    inputIndex = codec.dequeueInputBuffer(10_000)
                }
                if (inputIndex >= 0) {
                    val buffer = checkNotNull(codec.getInputBuffer(inputIndex))
                    buffer.clear()
                    buffer.put(frame.data)
                    codec.queueInputBuffer(
                        inputIndex,
                        0,
                        frame.data.size,
                        frame.arrivalUs,
                        if (frame.keyframe) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0
                    )
                }
            }

            drainOutput(codec, info, rendered, { lat ->
                intervalFrames++
                latencySumUs += lat
                if (lat > latencyMaxUs) latencyMaxUs = lat
            })

            val nowNs = System.nanoTime()
            val elapsedNs = nowNs - lastReportNs
            if (elapsedNs >= 500_000_000L) {
                val renderedDelta = rendered.get() - lastRendered
                val shownFps = renderedDelta * 1_000_000_000.0 / elapsedNs
                val avgMs = if (intervalFrames > 0) latencySumUs / intervalFrames / 1000.0 else 0.0
                val maxMs = latencyMaxUs / 1000.0
                onStats(
                    "%d×%d@%d  shown %.1f fps\n".format(width, height, fps, shownFps) +
                        "decode+queue avg %.1f ms  max %.1f ms\n".format(avgMs, maxMs) +
                        "frames in %d  rendered %d  dropped %d\n".format(
                            received.get(), rendered.get(), dropped.get()
                        ) +
                        "codec: $codecName"
                )
                lastReportNs = nowNs
                lastRendered = rendered.get()
                intervalFrames = 0
                latencySumUs = 0
                latencyMaxUs = 0
            }
        }
    }

    private fun drainOutput(
        codec: MediaCodec,
        info: MediaCodec.BufferInfo,
        rendered: AtomicLong,
        onRendered: (Long) -> Unit
    ) {
        var outputIndex = codec.dequeueOutputBuffer(info, 0)
        while (outputIndex >= 0) {
            if (info.size > 0) {
                val latencyUs = (System.nanoTime() / 1000 - info.presentationTimeUs).coerceAtLeast(0)
                onRendered(latencyUs)
            }
            codec.releaseOutputBuffer(outputIndex, true)
            rendered.incrementAndGet()
            outputIndex = codec.dequeueOutputBuffer(info, 0)
        }
    }

    private fun readMessage(input: DataInputStream): WireMessage {
        val header = ByteArray(16)
        input.readFully(header)
        val bb = ByteBuffer.wrap(header).order(ByteOrder.LITTLE_ENDIAN)
        val type = bb.get().toInt() and 0xff
        val flags = bb.get().toInt() and 0xff
        bb.short // reserved
        val length = bb.int
        val ptsUs = bb.long
        require(length in 0..(16 * 1024 * 1024)) { "frame too large: $length" }
        val payload = ByteArray(length)
        input.readFully(payload)
        return WireMessage(type, flags, ptsUs, payload)
    }

    companion object {
        private const val TYPE_SPS = 1
        private const val TYPE_PPS = 2
        private const val TYPE_FRAME = 3
        private const val FLAG_KEYFRAME = 1
        private val START_CODE = byteArrayOf(0, 0, 0, 1)
    }
}
