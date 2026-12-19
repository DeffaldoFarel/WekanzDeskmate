package id.wekanz.deskmate

import android.media.MediaCodec
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.util.Log
import android.view.Surface
import io.flutter.plugin.common.MethodCall
import io.flutter.plugin.common.MethodChannel
import io.flutter.view.TextureRegistry

/**
 * H.264 decoder for the remote screen (ADR-0009): `MediaCodec` renders
 * straight into a Flutter `Texture`, so decoded pictures never cross the
 * Dart boundary.
 *
 * Channel `deskmate/video`:
 * - `supported` → whether the phone has an AVC decoder,
 * - `create {width, height}` → texture id; (re)starts the decoder for that
 *   size on the same texture,
 * - `decode {data, tsUs, keyframe}` → pictures rendered by this call; an
 *   error ("DECODER") means the app should fall back to MJPEG,
 * - `release`.
 *
 * Kotlin → Dart: `keyframe` when the decoder had to restart (new surface) and
 * needs an IDR from the host.
 *
 * Every frame is one Annex-B access unit; an IDR carries SPS/PPS, so the
 * decoder is configured from the stream itself. All `MediaCodec` work runs on
 * one worker thread, in the order the frames arrive.
 */
class VideoDecoder(
    private val textures: TextureRegistry,
    private val channel: MethodChannel,
) : MethodChannel.MethodCallHandler {
    private val main = Handler(Looper.getMainLooper())
    private var thread: HandlerThread? = null
    private var worker: Handler? = null
    private var producer: TextureRegistry.SurfaceProducer? = null
    private var width = 0
    private var height = 0

    // Worker thread only.
    private var codec: MediaCodec? = null
    private var waitForIdr = true
    private var startError: String? = null
    private val info = MediaCodec.BufferInfo()
    private val drainLater = Runnable { codec?.let { drain(it, 0) } }

    override fun onMethodCall(call: MethodCall, result: MethodChannel.Result) {
        when (call.method) {
            "supported" -> result.success(hasAvcDecoder())
            "create" -> {
                val w = call.argument<Int>("width") ?: 0
                val h = call.argument<Int>("height") ?: 0
                if (w <= 0 || h <= 0) {
                    result.error("DECODER", "invalid size ${w}x$h", null)
                    return
                }
                try {
                    result.success(create(w, h))
                } catch (e: Exception) {
                    result.error("DECODER", describe(e), null)
                }
            }
            "decode" -> {
                val data = call.argument<ByteArray>("data")
                val ts = call.argument<Number>("tsUs")?.toLong() ?: 0L
                val key = call.argument<Boolean>("keyframe") ?: false
                val w = worker
                if (data == null || w == null) {
                    result.error("DECODER", "decoder not created", null)
                    return
                }
                w.post { decode(data, ts, key, result) }
            }
            "release" -> {
                release()
                result.success(null)
            }
            else -> result.notImplemented()
        }
    }

    /** Main thread: one texture for the session, a new decoder per size. */
    private fun create(w: Int, h: Int): Long {
        if (thread == null) {
            thread = HandlerThread("deskmate-h264").also { it.start() }
            worker = Handler(thread!!.looper)
        }
        val p = producer ?: textures.createSurfaceProducer().also { created ->
            producer = created
            created.setCallback(object : TextureRegistry.SurfaceProducer.Callback {
                override fun onSurfaceAvailable() {
                    // A new surface (e.g. after the app was in the background):
                    // restart on it and ask the host for a fresh IDR.
                    val surface = created.surface
                    worker?.post { start(surface) }
                    channel.invokeMethod("keyframe", null)
                }

                override fun onSurfaceCleanup() {
                    // The surface goes away right after this returns.
                    val done = Object()
                    synchronized(done) {
                        val posted = worker?.post {
                            stop()
                            synchronized(done) { done.notifyAll() }
                        } ?: false
                        if (posted) done.wait(CLEANUP_WAIT_MS)
                    }
                }
            })
        }
        width = w
        height = h
        p.setSize(w, h)
        val surface = p.surface
        worker!!.post { start(surface) }
        return p.id()
    }

    /** Worker thread. */
    private fun start(surface: Surface) {
        stop()
        waitForIdr = true
        startError = null
        var c: MediaCodec? = null
        try {
            c = MediaCodec.createDecoderByType(MIME)
            try {
                configure(c, surface, lowLatency = Build.VERSION.SDK_INT >= Build.VERSION_CODES.R)
            } catch (e: Exception) {
                // Some decoders refuse the low-latency hint; plain mode still works.
                c.reset()
                configure(c, surface, lowLatency = false)
            }
            c.start()
            codec = c
        } catch (e: Exception) {
            // Reported by the next `decode`, which makes the app use MJPEG.
            c?.release()
            startError = describe(e)
            Log.w(TAG, "decoder start failed: ${startError}")
        }
    }

    private fun configure(c: MediaCodec, surface: Surface, lowLatency: Boolean) {
        val format = MediaFormat.createVideoFormat(MIME, width, height)
        format.setInteger(MediaFormat.KEY_PRIORITY, 0) // realtime
        if (lowLatency && Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            format.setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
        }
        c.configure(format, surface, null, 0)
    }

    /** Worker thread. */
    private fun decode(data: ByteArray, ts: Long, key: Boolean, result: MethodChannel.Result) {
        try {
            val c = codec ?: error(startError ?: "decoder not started")
            if (waitForIdr && !key) {
                // Nothing to predict from yet; the host sends an IDR soon.
                reply { result.success(0) }
                return
            }
            waitForIdr = false
            var rendered = 0
            var index = -1
            val deadline = System.nanoTime() + INPUT_DEADLINE_NS
            while (index < 0) {
                index = c.dequeueInputBuffer(INPUT_WAIT_US)
                if (index < 0) {
                    rendered += drain(c, 0)
                    check(System.nanoTime() < deadline) { "decoder does not take input" }
                }
            }
            val buffer = c.getInputBuffer(index) ?: error("no input buffer")
            buffer.clear()
            check(buffer.capacity() >= data.size) { "frame of ${data.size} bytes does not fit" }
            buffer.put(data)
            c.queueInputBuffer(index, 0, data.size, ts, if (key) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0)
            rendered += drain(c, OUTPUT_WAIT_US)
            // A decoder may hold the last picture back; show it even when no
            // further frame follows (static screen).
            worker?.removeCallbacks(drainLater)
            worker?.postDelayed(drainLater, DRAIN_LATER_MS)
            reply { result.success(rendered) }
        } catch (e: Exception) {
            Log.w(TAG, "decode failed: ${describe(e)}")
            reply { result.error("DECODER", describe(e), null) }
        }
    }

    /** Render every picture the decoder has ready; wait up to `firstWaitUs` for the first. */
    private fun drain(c: MediaCodec, firstWaitUs: Long): Int {
        var rendered = 0
        var wait = firstWaitUs
        while (true) {
            val out = c.dequeueOutputBuffer(info, wait)
            wait = 0
            when {
                out >= 0 -> {
                    c.releaseOutputBuffer(out, info.size > 0)
                    if (info.size > 0) rendered++
                }
                out == MediaCodec.INFO_TRY_AGAIN_LATER -> return rendered
                else -> Unit // format or buffers changed: keep draining
            }
        }
    }

    /** Worker thread. */
    private fun stop() {
        worker?.removeCallbacks(drainLater)
        val c = codec ?: return
        codec = null
        try {
            c.stop()
        } catch (_: Exception) {
        }
        c.release()
    }

    private fun release() {
        val w = worker
        val t = thread
        worker = null
        thread = null
        w?.post { stop() }
        t?.quitSafely()
        producer?.release()
        producer = null
    }

    private fun reply(block: () -> Unit) {
        main.post(block)
    }

    private fun hasAvcDecoder(): Boolean =
        MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos.any { info ->
            !info.isEncoder && info.supportedTypes.any { it.equals(MIME, ignoreCase = true) }
        }

    private fun describe(e: Exception): String = e.message ?: e.javaClass.simpleName

    companion object {
        private const val TAG = "deskmate-video"
        private const val MIME = MediaFormat.MIMETYPE_VIDEO_AVC
        private const val INPUT_WAIT_US = 10_000L
        private const val INPUT_DEADLINE_NS = 500_000_000L
        private const val OUTPUT_WAIT_US = 8_000L
        private const val DRAIN_LATER_MS = 30L
        private const val CLEANUP_WAIT_MS = 500L
    }
}
