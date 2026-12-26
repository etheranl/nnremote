package dev.nnremote.android

import android.Manifest
import android.app.AlertDialog
import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.Intent
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.PersistableBundle
import android.os.SystemClock
import android.view.WindowManager
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.Toast
import androidx.activity.OnBackPressedCallback
import androidx.activity.result.contract.ActivityResultContracts
import androidx.appcompat.app.AppCompatActivity
import androidx.core.content.ContextCompat
import androidx.core.view.WindowCompat
import androidx.core.view.isVisible
import java.io.File
import java.util.concurrent.Executors

class MainActivity : AppCompatActivity() {
    // The worker owns all native handles. Disconnect and release run behind outstanding
    // calls, including a handshake that finished after the user tapped Cancel.
    private val io = Executors.newSingleThreadExecutor()
    private val main = Handler(Looper.getMainLooper())
    private var rtPtr = 0L
    private var ctrlPtr = 0L
    private var hostPtr = 0L
    @Volatile private var activeWindowEpoch = 0L
    @Volatile private var targetGeneration = 0L
    private var activeGeometryEpoch = 1L
    private var inputSeq = 0L

    @Volatile private var connectionId = 0L
    @Volatile private var shareId = 0L
    @Volatile private var closed = false
    private var connecting = false
    private var connected = false
    private var shareState = ShareState.OFF
    private var shareTicket: String? = null
    private var shareFailure: String? = null
    private var expiresAt = 0L
    private lateinit var i18n: AndroidI18n
    private lateinit var settings: MobileSettings
    private lateinit var decoder: VideoDecoderSurface
    private lateinit var clipboardSync: AndroidClipboardSync
    private lateinit var home: MobileHome
    private lateinit var session: SessionControls
    private lateinit var theme: MobileTheme
    private var lastClipboardText = ""
    private var knownHosts: List<KnownHostRecord> = emptyList()

    private val qrScanLauncher = registerForActivityResult(
        ActivityResultContracts.StartActivityForResult()
    ) { result ->
        val code = result.data?.getStringExtra(QrScanActivity.EXTRA_SCANNED_TICKET)?.trim()
        if (result.resultCode == RESULT_OK && !code.isNullOrEmpty()) {
            home.setTicket(code)
            connect(code)
        } else if (result.resultCode == QrScanActivity.CAMERA_UNAVAILABLE) {
            home.message("status.no_camera")
        }
    }

    private val cameraPermLauncher = registerForActivityResult(
        ActivityResultContracts.RequestPermission()
    ) { granted ->
        if (granted) qrScanLauncher.launch(Intent(this, QrScanActivity::class.java))
        else home.message("status.no_camera")
    }

    private val projectionLauncher = registerForActivityResult(
        ActivityResultContracts.StartActivityForResult()
    ) { result ->
        if (shareState != ShareState.STARTING) return@registerForActivityResult
        val data = result.data
        if (result.resultCode == RESULT_OK && data != null) startAndroidHost(data)
        else stopAndroidHost("host.permission")
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        i18n = AndroidI18n(this)
        settings = MobileSettings.load(this)
        clipboardSync = AndroidClipboardSync(this)
        decoder = VideoDecoderSurface {
            val id = connectionId
            main.post { if (connectionId == id) onController { requestFrame(it) } }
        }
        buildHome()
        io.execute {
            rtPtr = NNCoreJni.nativeCreateRuntime()
            if (rtPtr == 0L) main.post { if (!closed) home.message("status.runtime") }
        }
        refreshKnownHosts()
        onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
            override fun handleOnBackPressed() {
                when {
                    connected || connecting -> disconnectController()
                    home.showingShare -> home.showShare(false)
                    else -> moveTaskToBack(true)
                }
            }
        })
    }

    private fun buildHome() {
        val draft = if (::home.isInitialized) home.ticket() else ""
        val sharing = ::home.isInitialized && home.showingShare
        val viewOnly = ::home.isInitialized && home.readOnly
        theme = MobileTheme(this)
        home = MobileHome(
            theme, i18n, ::showPreferences, ::launchQrScanner, { connect(it) },
            { connect(it, persisted = true) }, ::requestSharing, { stopAndroidHost() },
            ::newShareCode, ::copyShareCode
        )
        home.readOnly = viewOnly
        home.bindCancel(::disconnectController)
        home.setTicket(draft)
        home.updateHosts(knownHosts)
        home.showProgress(connecting)
        home.showShare(sharing)
        home.updateShare(shareState, shareTicket, shareFailure)
        val stage = RemoteStageView(this).apply {
            onSurfaceAvailable = { holder -> decoder.attachSurface(holder?.surface) }
            onMouseEvent = { kind, btn, nx, ny ->
                sendInputAsync(kind, btn, 0, nx, ny, 0f, 0f, null)
            }
            onScrollEvent = { dx, dy, nx, ny ->
                sendInputAsync(NNCoreJni.INPUT_SCROLL, 0, 0, nx, ny, dx, dy, null)
            }
            onKeyEventHid = { down, hid -> sendKey(hid, down) }
        }
        session = SessionControls(
            MobileTheme(this, true), i18n, stage, ::showWindowPickerDialog,
            ::showResPickerDialog, ::showScalePickerDialog, ::showClipboardDialog,
            ::showPreferences, ::showImeInputDialog, {
                settings = settings.copy(trackpad = !settings.trackpad)
                settings.save(this)
                session.setTrackpad(settings.trackpad)
            }, ::sendKey, ::disconnectController
        )
        session.setTrackpad(settings.trackpad)
        session.view.isVisible = false
        setContentView(FrameLayout(this).apply {
            addView(home.view)
            addView(session.view)
        })
        updateBars()
    }

    private fun updateBars() {
        val colors = if (connected) MobileTheme(this, true) else theme
        val background = if (connected) colors.panel else colors.canvas
        window.statusBarColor = background
        window.navigationBarColor = background
        WindowCompat.getInsetsController(window, window.decorView).apply {
            isAppearanceLightStatusBars = !colors.dark
            isAppearanceLightNavigationBars = !colors.dark
        }
        if (connected) window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        else window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        if (!connected && theme.dark != MobileTheme(this).dark) buildHome()
    }

    private fun showPreferences() {
        val original = i18n.pref
        settings.present(MobileTheme(this), i18n, connected, shareState != ShareState.OFF) { updated ->
            settings = updated
            if (original != i18n.pref && !connected) buildHome()
            session.setTrackpad(updated.trackpad)
            onController { applyPreferences(it, updated) }
        }
    }

    private fun applyPreferences(ptr: Long, prefs: MobileSettings) {
        NNCoreJni.nativeControllerSetStreamPrefs(ptr, prefs.fps, prefs.bitrate, prefs.cursor)
    }

    private fun dataDir(sub: String): String {
        val dir = File(filesDir, "nnremote/$sub")
        dir.mkdirs()
        return dir.absolutePath
    }

    private fun launchQrScanner() {
        if (ContextCompat.checkSelfPermission(this, Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED) {
            qrScanLauncher.launch(Intent(this, QrScanActivity::class.java))
        } else {
            cameraPermLauncher.launch(Manifest.permission.CAMERA)
        }
    }

    private fun refreshKnownHosts() {
        io.execute {
            val hosts = NNCoreJni.parseKnownHosts(NNCoreJni.nativeLoadKnownHostsJson(dataDir("controller")))
            main.post {
                if (!closed) {
                    knownHosts = hosts
                    home.updateHosts(hosts)
                }
            }
        }
    }

    private fun onController(block: (Long) -> Unit) {
        if (closed || !connected) return
        val id = connectionId
        io.execute {
            if (id == connectionId && ctrlPtr != 0L) block(ctrlPtr)
        }
    }

    private fun showForSession(id: Long, block: () -> Unit) {
        main.post { if (!closed && id == connectionId && connected) block() }
    }

    private fun makeControllerCallback(id: Long) = object : ControllerCallback {
        private var lastWidth = 0
        private var lastHeight = 0
        private var lastTarget = 0L

        override fun onVideoFrame(
            windowEpoch: Long, ptsUs: Long, codec: Int, isIdr: Boolean,
            codedWidth: Int, codedHeight: Int, visibleWidth: Int, visibleHeight: Int, annexB: ByteArray
        ) {
            if (id != connectionId) return
            val target = targetGeneration
            val epoch = activeWindowEpoch
            if (epoch != 0L && epoch != windowEpoch) return
            if (!decoder.decode(annexB, codec, ptsUs, codedWidth, codedHeight, isIdr)) return
            if (windowEpoch != activeWindowEpoch || target != targetGeneration) return
            val width = visibleWidth.takeIf { it > 0 } ?: codedWidth
            val height = visibleHeight.takeIf { it > 0 } ?: codedHeight
            if (target != lastTarget || width != lastWidth || height != lastHeight) {
                lastTarget = target
                lastWidth = width
                lastHeight = height
                showForSession(id) {
                    if (target == targetGeneration) session.setVideoSize(width, height)
                }
            }
        }

        override fun onClipboardText(text: String) = showForSession(id) {
            lastClipboardText = text
            if (settings.clipboard) clipboardSync.applyRemoteText(text)
        }

        override fun onCursorShape(shapeCode: Int, visible: Boolean, capturedInVideo: Boolean) {}
    }

    private fun connect(value: String, persisted: Boolean = false) {
        if (connecting || connected) return
        val id = ++connectionId
        val prefs = settings
        connecting = true
        home.message(null)
        home.showProgress(true)
        io.execute {
            if (connectionId != id) return@execute
            val dir = dataDir("controller")
            val callback = makeControllerCallback(id)
            ctrlPtr = if (persisted) {
                NNCoreJni.nativeControllerConnectPersisted(
                    rtPtr, dir, prefs.policy, prefs.relayUrl, value, Build.MODEL, callback
                )
            } else {
                NNCoreJni.nativeControllerConnectTicket(
                    rtPtr, dir, prefs.policy, prefs.relayUrl, value, Build.MODEL, callback
                )
            }
            val success = ctrlPtr != 0L
            main.post {
                if (connectionId != id) return@post
                connecting = false
                home.showProgress(false)
                if (success) attachConnectedController()
                else home.message(if (persisted) "status.reconnect_failed" else "status.connect_failed")
            }
        }
    }

    private fun attachConnectedController() {
        connected = true
        home.setTicket("")
        home.view.isVisible = false
        session.view.isVisible = true
        session.surface.requestFocus()
        updateBars()
        val id = connectionId
        val prefs = settings
        onController { ptr ->
            NNCoreJni.nativeControllerAcquireLease(ptr, 30_000L)
            applyPreferences(ptr, prefs)
            subscribeTarget(ptr, null)
            val scale = NNCoreJni.parseDisplayScale(NNCoreJni.nativeControllerGetDisplayScaleJson(ptr, 0))
            val modes = NNCoreJni.parseDisplayModes(NNCoreJni.nativeControllerGetDisplayModesJson(ptr, 0))
            showForSession(id) {
                updateRemoteDisplayScaleUi(scale)
                updateRemoteDisplayModesUi(modes)
            }
        }
        if (settings.clipboard) clipboardSync.start { text ->
            onController { NNCoreJni.nativeControllerSendClipboard(it, text) }
        }
        refreshKnownHosts()
        updatePath()
    }

    private fun updatePath() {
        val id = connectionId
        onController { ptr ->
            val paths = NNCoreJni.parsePaths(NNCoreJni.nativeControllerPathsJson(ptr))
            NNCoreJni.nativeControllerAcquireLease(ptr, 30_000L)
            val sel = paths.firstOrNull { it.isSelected } ?: paths.firstOrNull()
            showForSession(id) {
                if (sel != null) {
                    val route = if (sel.isRelay) "Relay" else "P2P"
                    session.badge.text = getString(R.string.route_latency, route, sel.rttMs)
                }
                main.postDelayed({ if (id == connectionId) updatePath() }, 2_000L)
            }
        }
    }

    private fun requestFrame(ptr: Long) {
        if (activeWindowEpoch != 0L) NNCoreJni.nativeControllerRequestKeyFrame(ptr, activeWindowEpoch)
    }

    private fun subscribeTarget(ptr: Long, target: RemoteWindowInfo?) {
        val id = connectionId
        if (activeWindowEpoch != 0L) NNCoreJni.nativeControllerUnsubscribe(ptr, activeWindowEpoch)
        activeWindowEpoch = 0L
        ++targetGeneration
        decoder.release()
        val res = NNCoreJni.nativeControllerSubscribe(ptr, target == null, target?.windowId ?: 0L, true)
        if (res != null && res.size >= 2) {
            activeWindowEpoch = res[0]
            activeGeometryEpoch = res[1]
            requestFrame(ptr)
            showForSession(id) { session.setTarget(target?.title) }
        } else showForSession(id) {
            session.waitForVideo(failed = true)
        }
    }

    private fun sendKey(hid: Int, down: Boolean) {
        val kind = if (down) NNCoreJni.INPUT_KEY_DOWN else NNCoreJni.INPUT_KEY_UP
        sendInputAsync(kind, 0, hid, 0f, 0f, 0f, 0f, null)
    }

    private fun sendInputAsync(
        kind: Int, button: Int, scancode: Int, nx: Float, ny: Float, dx: Float, dy: Float, utf8: String?
    ) {
        onController { ptr ->
            if (activeWindowEpoch != 0L) NNCoreJni.nativeControllerSendInput(
                ptr, activeWindowEpoch, activeGeometryEpoch, ++inputSeq, kind, button, scancode, nx, ny, dx, dy, utf8
            )
        }
    }

    private fun updateRemoteDisplayScaleUi(info: DisplayScaleInfo?) {
        session.displayScale = info?.takeIf { it.supported && it.supportedScalesPct.isNotEmpty() }
    }

    private fun updateRemoteDisplayModesUi(info: DisplayModesInfo?) {
        session.displayModes = info?.takeIf { it.supported && it.modes.isNotEmpty() }
    }

    private fun showResPickerDialog() {
        val info = session.displayModes ?: return
        if (!info.supported || info.modes.isEmpty()) return
        val listed = info.modes.take(12)
        val items = mutableListOf(
            i18n.t("res.match_client"),
            "${i18n.t("res.restore")} (${info.nativeWidth}×${info.nativeHeight})"
        )
        listed.forEach { m ->
            val cur = if (m.width == info.currentWidth && m.height == info.currentHeight) " ✓" else ""
            items.add("${m.width}×${m.height}$cur")
        }
        AlertDialog.Builder(this)
            .setTitle(i18n.t("dialog.res"))
            .setItems(items.toTypedArray()) { _, which ->
                val id = connectionId
                val dm = resources.displayMetrics
                val (tw, th, thz) = when (which) {
                    0 -> Triple(maxOf(dm.widthPixels, dm.heightPixels), minOf(dm.widthPixels, dm.heightPixels), 60)
                    1 -> Triple(0, 0, 0)
                    else -> {
                        val m = listed.getOrNull(which - 2) ?: return@setItems
                        Triple(m.width, m.height, m.refreshHz)
                    }
                }
                onController { ptr ->
                    val updated = NNCoreJni.parseDisplayModes(
                        NNCoreJni.nativeControllerSetDisplayModeJson(ptr, info.displayIndex, tw, th, thz, true)
                    )
                    val scale = NNCoreJni.parseDisplayScale(
                        NNCoreJni.nativeControllerGetDisplayScaleJson(ptr, info.displayIndex)
                    )
                    if (updated != null && updated.supported) {
                        requestFrame(ptr)
                        showForSession(id) {
                            updateRemoteDisplayModesUi(updated)
                            updateRemoteDisplayScaleUi(scale)
                        }
                    }
                }
            }
            .show()
    }

    private fun showScalePickerDialog() {
        val info = session.displayScale ?: return
        if (!info.supported || info.supportedScalesPct.isEmpty()) return
        val recTag = i18n.t("scale.rec")
        val items = info.supportedScalesPct.map { pct ->
            val rec = if (pct == info.recommendedScalePct) " ($recTag)" else ""
            val cur = if (pct == info.currentScalePct) " ✓" else ""
            "$pct%$rec$cur"
        }.toTypedArray()
        AlertDialog.Builder(this)
            .setTitle(i18n.t("dialog.scale"))
            .setItems(items) { _, which ->
                val targetPct = info.supportedScalesPct.getOrNull(which) ?: return@setItems
                val id = connectionId
                onController { ptr ->
                    val updated = NNCoreJni.parseDisplayScale(
                        NNCoreJni.nativeControllerSetDisplayScaleJson(ptr, info.displayIndex, targetPct)
                    )
                    if (updated != null && updated.supported) {
                        requestFrame(ptr)
                        showForSession(id) {
                            updateRemoteDisplayScaleUi(updated)
                        }
                    }
                }
            }
            .show()
    }

    private fun showWindowPickerDialog() {
        val id = connectionId
        onController { ptr ->
            val windows = NNCoreJni.parseRemoteWindows(NNCoreJni.nativeControllerListWindowsJson(ptr))
            showForSession(id) {
                val items = listOf(i18n.t("target.fullscreen")) +
                    windows.map { it.title + " (" + it.width + "×" + it.height + ")" }
                AlertDialog.Builder(this)
                    .setTitle(i18n.t("dialog.windows"))
                    .setItems(items.toTypedArray()) { _, index ->
                        session.releaseModifiers()
                        session.waitForVideo()
                        onController { subscribeTarget(it, windows.getOrNull(index - 1)) }
                    }
                    .setNegativeButton(i18n.t("btn.cancel"), null)
                    .show()
            }
        }
    }

    private fun showClipboardDialog() {
        val input = EditText(this).apply { setText(lastClipboardText) }
        AlertDialog.Builder(this)
            .setTitle(i18n.t("dialog.clipboard"))
            .setView(input)
            .setPositiveButton(i18n.t("dialog.send")) { _, _ ->
                val text = input.text.toString()
                onController { NNCoreJni.nativeControllerSendClipboard(it, text) }
            }
            .setNegativeButton(i18n.t("dialog.cancel"), null)
            .show()
    }

    private fun showImeInputDialog() {
        val input = EditText(this).apply { hint = i18n.t("hint.ime") }
        AlertDialog.Builder(this)
            .setTitle(i18n.t("dialog.ime"))
            .setView(input)
            .setPositiveButton(i18n.t("dialog.send")) { _, _ ->
                val text = input.text.toString()
                if (text.isNotEmpty()) {
                    sendInputAsync(NNCoreJni.INPUT_IME_COMMIT, 0, 0, 0f, 0f, 0f, 0f, text)
                }
            }
            .setNegativeButton(i18n.t("dialog.cancel"), null)
            .show()
    }

    private fun disconnectController() {
        session.reset()
        ++connectionId
        connected = false
        connecting = false
        clipboardSync.stop()
        lastClipboardText = ""
        decoder.release()
        io.execute {
            if (ctrlPtr != 0L) NNCoreJni.nativeControllerDisconnect(ctrlPtr)
            ctrlPtr = 0L
            activeWindowEpoch = 0L
        }
        if (closed) return
        session.view.isVisible = false
        home.view.isVisible = true
        home.showProgress(false)
        if (theme.dark != MobileTheme(this).dark) buildHome()
        updateBars()
    }

    private fun requestSharing() {
        if (shareState != ShareState.OFF) return
        shareState = ShareState.STARTING
        shareFailure = null
        home.updateShare(shareState, null, null)
        val manager = getSystemService(MEDIA_PROJECTION_SERVICE) as MediaProjectionManager
        runCatching { projectionLauncher.launch(manager.createScreenCaptureIntent()) }
            .onFailure { stopAndroidHost("host.permission") }
    }

    private fun startAndroidHost(data: Intent) {
        val id = ++shareId
        val prefs = settings
        val cb = object : HostCallback {
            override fun onSubscribe(windowEpoch: Long, codec: Int) {
                if (id == shareId) ScreenShareHostService.activeService?.setSubscribedWindowEpoch(windowEpoch)
            }
            override fun onUnsubscribe(windowEpoch: Long) {
                if (id == shareId) ScreenShareHostService.activeService?.setSubscribedWindowEpoch(0L)
            }
            override fun onKeyFrameRequested(windowEpoch: Long) {
                if (id == shareId) ScreenShareHostService.activeService?.requestKeyFrame()
            }
            override fun onRemoteInput(
                actionKind: Int, button: Int, scancode: Int,
                normX: Float, normY: Float, deltaX: Float, deltaY: Float, utf8Text: String?
            ) {
                if (id == shareId) NNRemoteAccessibilityService.instance?.injectRemoteInput(
                    actionKind, button, scancode, normX, normY
                )
            }
            override fun onClipboardText(text: String) {
                main.post {
                    if (id == shareId && settings.clipboard) clipboardSync.applyRemoteText(text)
                }
            }
            override fun onBitrateTarget(bitrateBps: Int, fecRedundancyPct: Int) {
                if (id == shareId) ScreenShareHostService.activeService?.updateBitrate(bitrateBps)
            }
        }

        io.execute {
            if (id != shareId) return@execute
            hostPtr = NNCoreJni.nativeHostStart(rtPtr, dataDir("host"), prefs.policy, prefs.relayUrl, false, cb)
            val ptr = hostPtr
            main.post {
                if (id != shareId) return@post
                if (ptr == 0L) {
                    stopAndroidHost("host.failed")
                    return@post
                }
                ScreenShareHostService.prepare(ptr) { active ->
                    if (id == shareId) {
                        if (active) newShareCode()
                        else stopAndroidHost(if (shareState == ShareState.STARTING) "host.failed" else null)
                    }
                }
                val service = Intent(this, ScreenShareHostService::class.java).apply {
                    action = ScreenShareHostService.ACTION_START
                    putExtra(ScreenShareHostService.EXTRA_RESULT_CODE, RESULT_OK)
                    putExtra(ScreenShareHostService.EXTRA_RESULT_DATA, data)
                    putExtra(ScreenShareHostService.EXTRA_HOST_PTR, ptr)
                }
                runCatching { startForegroundService(service) }.onFailure { stopAndroidHost("host.failed") }
            }
        }
    }

    private val countdown = object : Runnable {
        override fun run() {
            if (closed || shareTicket == null) return
            val remaining = expiresAt - SystemClock.elapsedRealtime()
            if (remaining <= 0) {
                shareTicket = null
                home.updateShare(shareState, null, null)
                return
            }
            home.updateCountdown((remaining + 999L) / 1000L)
            main.postDelayed(this, minOf(remaining, 1_000L))
        }
    }

    private fun newShareCode() {
        val id = shareId
        val viewOnly = home.readOnly
        io.execute {
            if (id != shareId || hostPtr == 0L) return@execute
            val expiry = SystemClock.elapsedRealtime() + 300_000L
            val code = NNCoreJni.nativeHostIssueTicket(hostPtr, 300L, viewOnly)
            main.post {
                if (id != shareId) return@post
                if (code.isBlank()) {
                    stopAndroidHost("host.failed")
                    return@post
                }
                shareState = ShareState.ACTIVE
                shareTicket = code
                home.updateShare(shareState, code, null)
                expiresAt = expiry
                main.removeCallbacks(countdown)
                countdown.run()
            }
        }
    }

    private fun copyShareCode() {
        val code = shareTicket ?: return
        if (expiresAt <= SystemClock.elapsedRealtime()) return
        val clip = ClipData.newPlainText("NNRemote", code)
        clip.description.extras = PersistableBundle().apply {
            val sensitive = if (Build.VERSION.SDK_INT >= 33) ClipDescription.EXTRA_IS_SENSITIVE
                else "android.content.extra.IS_SENSITIVE"
            putBoolean(sensitive, true)
        }
        getSystemService(ClipboardManager::class.java)?.setPrimaryClip(clip)
        if (Build.VERSION.SDK_INT < 33) Toast.makeText(this, i18n.t("host.copy_done"), Toast.LENGTH_SHORT).show()
    }

    private fun stopAndroidHost(failure: String? = null) {
        ++shareId
        main.removeCallbacks(countdown)
        ScreenShareHostService.finishSharing()
        shareState = ShareState.OFF
        shareTicket = null
        shareFailure = failure
        if (!closed) home.updateShare(shareState, null, failure)
        io.execute {
            if (hostPtr != 0L) NNCoreJni.nativeHostStop(hostPtr)
            hostPtr = 0L
        }
    }

    override fun onResume() {
        super.onResume()
        if (shareState == ShareState.ACTIVE) {
            home.updateShare(shareState, shareTicket, null)
            main.removeCallbacks(countdown)
            countdown.run()
        }
    }

    override fun onPause() {
        if (connected) session.releaseModifiers()
        super.onPause()
    }

    override fun onDestroy() {
        closed = true
        disconnectController()
        if (shareState != ShareState.OFF) stopAndroidHost()
        main.removeCallbacksAndMessages(null)
        io.execute { if (rtPtr != 0L) NNCoreJni.nativeDestroyRuntime(rtPtr) }
        io.shutdown()
        super.onDestroy()
    }
}
