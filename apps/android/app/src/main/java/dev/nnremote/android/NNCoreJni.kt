package dev.nnremote.android

import org.json.JSONArray
import org.json.JSONObject

data class KnownHostRecord(
    val hostId: String,
    val label: String
)

data class RemoteWindowInfo(
    val windowId: Long,
    val title: String,
    val width: Int,
    val height: Int,
    val minimized: Boolean,
    val protectedContent: Boolean
)

data class PathInfo(
    val remoteAddr: String,
    val isSelected: Boolean,
    val isRelay: Boolean,
    val rttMs: Double
)

data class DisplayScaleInfo(
    val displayIndex: Int,
    val supported: Boolean,
    val currentScalePct: Int,
    val recommendedScalePct: Int,
    val supportedScalesPct: List<Int>
)

data class DisplayMode(
    val width: Int,
    val height: Int,
    val refreshHz: Int
)

data class DisplayModesInfo(
    val displayIndex: Int,
    val supported: Boolean,
    val currentWidth: Int,
    val currentHeight: Int,
    val currentRefreshHz: Int,
    val nativeWidth: Int,
    val nativeHeight: Int,
    val modes: List<DisplayMode>
)

interface ControllerCallback {
    fun onVideoFrame(
        windowEpoch: Long,
        ptsUs: Long,
        codec: Int,
        isIdr: Boolean,
        codedWidth: Int,
        codedHeight: Int,
        visibleWidth: Int,
        visibleHeight: Int,
        annexB: ByteArray
    )
    fun onClipboardText(text: String)
    fun onCursorShape(shapeCode: Int, visible: Boolean, capturedInVideo: Boolean)
}

interface HostCallback {
    fun onSubscribe(windowEpoch: Long, codec: Int)
    fun onUnsubscribe(windowEpoch: Long)
    fun onKeyFrameRequested(windowEpoch: Long)
    fun onRemoteInput(
        actionKind: Int,
        button: Int,
        scancode: Int,
        normX: Float,
        normY: Float,
        deltaX: Float,
        deltaY: Float,
        utf8Text: String?
    )
    fun onClipboardText(text: String)
    fun onBitrateTarget(bitrateBps: Int, fecRedundancyPct: Int) {}
}

/**
 * 直连 Rust `crates/nn-jni` (`libnn_jni.so`) 的 Android JNI 桥接声明。
 */
object NNCoreJni {
    const val POLICY_TAILNET_ONLY = 1
    const val POLICY_LAN_AND_TAILNET = 2
    const val POLICY_ALLOW_SELF_HOSTED_WAN = 3
    const val POLICY_PUBLIC_P2P = 5

    const val INPUT_KEY_DOWN = 1
    const val INPUT_KEY_UP = 2
    const val INPUT_MOUSE_MOVE = 3
    const val INPUT_MOUSE_DOWN = 4
    const val INPUT_MOUSE_UP = 5
    const val INPUT_MOUSE_CLICK = 6
    const val INPUT_SCROLL = 7
    const val INPUT_IME_COMMIT = 8

    const val CODEC_H264 = 1
    const val CODEC_HEVC = 2

    init {
        System.loadLibrary("nn_jni")
    }

    external fun nativeCreateRuntime(): Long
    external fun nativeDestroyRuntime(rtPtr: Long)
    external fun nativeLoadKnownHostsJson(dataDir: String): String
    external fun nativeAndroidKeycodeToHid(androidKeyCode: Int): Int

    external fun nativeControllerConnectTicket(
        rtPtr: Long,
        dataDir: String,
        policyCode: Int,
        relayUrl: String?,
        ticketStr: String,
        clientLabel: String,
        callback: ControllerCallback
    ): Long

    external fun nativeControllerConnectPersisted(
        rtPtr: Long,
        dataDir: String,
        policyCode: Int,
        relayUrl: String?,
        hostIdStr: String,
        clientLabel: String,
        callback: ControllerCallback
    ): Long

    external fun nativeControllerListWindowsJson(ctrlPtr: Long): String
    external fun nativeControllerPathsJson(ctrlPtr: Long): String
    external fun nativeControllerSubscribe(
        ctrlPtr: Long,
        isDisplay: Boolean,
        targetId: Long,
        preferHevc: Boolean
    ): LongArray?
    external fun nativeControllerUnsubscribe(ctrlPtr: Long, windowEpoch: Long)
    external fun nativeControllerAcquireLease(ctrlPtr: Long, ttlMs: Long): Boolean
    external fun nativeControllerRequestKeyFrame(ctrlPtr: Long, windowEpoch: Long)
    external fun nativeControllerSendInput(
        ctrlPtr: Long,
        windowEpoch: Long,
        geometryEpoch: Long,
        seq: Long,
        actionKind: Int,
        button: Int,
        scancode: Int,
        normX: Float,
        normY: Float,
        deltaX: Float,
        deltaY: Float,
        utf8Text: String?
    )
    external fun nativeControllerSendClipboard(ctrlPtr: Long, text: String)
    external fun nativeControllerGetDisplayScaleJson(ctrlPtr: Long, displayIndex: Int): String?
    external fun nativeControllerSetDisplayScaleJson(ctrlPtr: Long, displayIndex: Int, scalePct: Int): String?
    external fun nativeControllerGetDisplayModesJson(ctrlPtr: Long, displayIndex: Int): String?
    external fun nativeControllerSetDisplayModeJson(
        ctrlPtr: Long,
        displayIndex: Int,
        width: Int,
        height: Int,
        refreshHz: Int,
        restoreOnDisconnect: Boolean
    ): String?
    external fun nativeControllerSetStreamPrefs(
        ctrlPtr: Long,
        maxFps: Int,
        maxBitrateMbps: Int,
        showRemoteCursor: Boolean
    ): Boolean
    external fun nativeControllerDisconnect(ctrlPtr: Long)

    // Android 被控端 Host Mode JNI
    external fun nativeHostStart(
        rtPtr: Long,
        dataDir: String,
        policyCode: Int,
        relayUrl: String?,
        supportHevc: Boolean,
        callback: HostCallback
    ): Long
    external fun nativeHostEndpointId(hostPtr: Long): String
    external fun nativeHostIssueTicket(hostPtr: Long, ttlSecs: Long, readOnly: Boolean): String
    external fun nativeHostPublishVideoFrame(
        hostPtr: Long,
        windowEpoch: Long,
        ptsUs: Long,
        codecCode: Int,
        isIdr: Boolean,
        codedW: Int,
        codedH: Int,
        visW: Int,
        visH: Int,
        data: ByteArray
    )
    external fun nativeHostSendClipboard(hostPtr: Long, text: String)
    external fun nativeHostStop(hostPtr: Long)

    fun parseKnownHosts(json: String): List<KnownHostRecord> {
        val out = mutableListOf<KnownHostRecord>()
        runCatching {
            val arr = JSONArray(json)
            for (i in 0 until arr.length()) {
                val o = arr.getJSONObject(i)
                out.add(KnownHostRecord(o.getString("host_id"), o.optString("label", "Host")))
            }
        }
        return out
    }

    fun parseRemoteWindows(json: String): List<RemoteWindowInfo> {
        val out = mutableListOf<RemoteWindowInfo>()
        runCatching {
            val arr = JSONArray(json)
            for (i in 0 until arr.length()) {
                val o = arr.getJSONObject(i)
                val rect = o.getJSONObject("logical_rect")
                out.add(
                    RemoteWindowInfo(
                        windowId = o.getLong("window_id"),
                        title = o.optString("title", "Window"),
                        width = rect.optInt("width", 1280),
                        height = rect.optInt("height", 720),
                        minimized = o.optBoolean("minimized", false),
                        protectedContent = o.optBoolean("protected_content", false)
                    )
                )
            }
        }
        return out
    }

    fun parsePaths(json: String): List<PathInfo> {
        val out = mutableListOf<PathInfo>()
        runCatching {
            val arr = JSONArray(json)
            for (i in 0 until arr.length()) {
                val o = arr.getJSONObject(i)
                out.add(
                    PathInfo(
                        remoteAddr = o.optString("remote_addr", ""),
                        isSelected = o.optBoolean("is_selected", false),
                        isRelay = o.optBoolean("is_relay", false),
                        rttMs = o.optDouble("rtt_ms", 0.0)
                    )
                )
            }
        }
        return out
    }

    fun parseDisplayScale(json: String?): DisplayScaleInfo? {
        if (json.isNullOrBlank()) return null
        return runCatching {
            val o = JSONObject(json)
            val arr = o.optJSONArray("supported_scales_pct")
            val scales = mutableListOf<Int>()
            if (arr != null) {
                for (i in 0 until arr.length()) {
                    scales.add(arr.optInt(i, 100))
                }
            }
            DisplayScaleInfo(
                displayIndex = o.optInt("display_index", 0),
                supported = o.optBoolean("supported", false),
                currentScalePct = o.optInt("current_scale_pct", 100),
                recommendedScalePct = o.optInt("recommended_scale_pct", 100),
                supportedScalesPct = scales
            )
        }.getOrNull()
    }

    fun parseDisplayModes(json: String?): DisplayModesInfo? {
        if (json.isNullOrBlank()) return null
        return runCatching {
            val o = JSONObject(json)
            val arr = o.optJSONArray("modes")
            val modes = mutableListOf<DisplayMode>()
            if (arr != null) {
                for (i in 0 until arr.length()) {
                    val m = arr.getJSONObject(i)
                    modes.add(
                        DisplayMode(
                            width = m.optInt("width", 1920),
                            height = m.optInt("height", 1080),
                            refreshHz = m.optInt("refresh_hz", 60)
                        )
                    )
                }
            }
            DisplayModesInfo(
                displayIndex = o.optInt("display_index", 0),
                supported = o.optBoolean("supported", false),
                currentWidth = o.optInt("current_width", 0),
                currentHeight = o.optInt("current_height", 0),
                currentRefreshHz = o.optInt("current_refresh_hz", 60),
                nativeWidth = o.optInt("native_width", 0),
                nativeHeight = o.optInt("native_height", 0),
                modes = modes
            )
        }.getOrNull()
    }
}
