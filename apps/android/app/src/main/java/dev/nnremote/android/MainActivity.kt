package dev.nnremote.android

import android.Manifest
import android.app.AlertDialog
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Color
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Bundle
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.widget.AdapterView
import android.widget.ArrayAdapter
import android.widget.Button
import android.widget.EditText
import android.widget.HorizontalScrollView
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.Spinner
import android.widget.TextView
import android.widget.Toast
import androidx.activity.result.contract.ActivityResultContracts
import androidx.appcompat.app.AppCompatActivity
import androidx.core.content.ContextCompat
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.File
import java.util.concurrent.atomic.AtomicLong

/**
 * NNRemote Android 主界面：
 * - 控制端模式：票据配对 / 已配对主机免票据重连 / 独立远端窗口切换 / MediaCodec 零拷贝渲染 /
 *   直触与触控板切换 / 虚拟快捷键栏（Esc/Tab/Ctrl/Alt/Cmd/Shift/方向键/IME/右键）/ 隐私剪贴板；
 * - 被控端模式：启动 Android Host（MediaProjection 硬件编码 + AccessibilityService 手势注入）并生成一次性票据。
 */
class MainActivity : AppCompatActivity() {

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main)
    private var rtPtr: Long = 0L
    private var ctrlPtr: Long = 0L
    private var hostPtr: Long = 0L
    private var activeWindowEpoch: Long = 0L
    private var activeGeometryEpoch: Long = 1L
    private val inputSeq = AtomicLong(0L)
    private val activeMods = mutableSetOf<Int>()

    private lateinit var i18n: AndroidI18n
    private lateinit var decoder: VideoDecoderSurface
    private lateinit var clipboardSync: AndroidClipboardSync
    private var telemetryJob: Job? = null
    private var remoteWindows: List<RemoteWindowInfo> = emptyList()
    private var remoteDisplayScale: DisplayScaleInfo? = null
    private var remoteDisplayModes: DisplayModesInfo? = null
    private var knownHosts: List<KnownHostRecord> = emptyList()
    private var lastClipboardText: String = ""

    private lateinit var landingContainer: ScrollView
    private lateinit var stageContainer: LinearLayout
    private lateinit var stageView: RemoteStageView
    private lateinit var langSpinner: Spinner
    private lateinit var subtitleLabel: TextView
    private lateinit var policySpinner: Spinner
    private lateinit var relayEdit: EditText
    private lateinit var ticketEdit: EditText
    private lateinit var scanQrBtn: Button
    private lateinit var connectBtn: Button
    private lateinit var statusLabel: TextView
    private lateinit var savedHostsTitle: TextView
    private lateinit var hostSectionTitle: TextView
    private lateinit var hostStartBtn: Button
    private lateinit var hostStopBtn: Button
    private lateinit var pathLabel: TextView
    private lateinit var winPickBtn: Button
    private lateinit var resPickBtn: Button
    private lateinit var scalePickBtn: Button
    private lateinit var clipBtn: Button
    private lateinit var disconnectBtn: Button
    private lateinit var rightClickBtn: Button
    private lateinit var imeBtn: Button
    private lateinit var savedHostsBox: LinearLayout
    private lateinit var hostTicketLabel: TextView
    private lateinit var hostQrImageView: ImageView
    private lateinit var touchModeBtn: Button

    private val qrScanLauncher = registerForActivityResult(
        ActivityResultContracts.StartActivityForResult()
    ) { res ->
        if (res.resultCode == RESULT_OK) {
            val scanned = res.data?.getStringExtra(QrScanActivity.EXTRA_SCANNED_TICKET)?.trim()
            if (!scanned.isNullOrEmpty()) {
                ticketEdit.setText(scanned)
                connectWithTicket(scanned)
            }
        }
    }

    private val cameraPermLauncher = registerForActivityResult(
        ActivityResultContracts.RequestPermission()
    ) { granted ->
        if (granted) {
            qrScanLauncher.launch(Intent(this, QrScanActivity::class.java))
        } else {
            Toast.makeText(this, i18n.t("toast.cam_perm"), Toast.LENGTH_SHORT).show()
        }
    }

    private val projectionLauncher = registerForActivityResult(
        ActivityResultContracts.StartActivityForResult()
    ) { res ->
        if (res.resultCode == RESULT_OK && res.data != null && hostPtr != 0L) {
            val svc = Intent(this, ScreenShareHostService::class.java).apply {
                action = ScreenShareHostService.ACTION_START
                putExtra(ScreenShareHostService.EXTRA_RESULT_CODE, res.resultCode)
                putExtra(ScreenShareHostService.EXTRA_RESULT_DATA, res.data)
                putExtra(ScreenShareHostService.EXTRA_HOST_PTR, hostPtr)
            }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                startForegroundService(svc)
            } else {
                startService(svc)
            }
            statusLabel.text = i18n.t("host.running")
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        i18n = AndroidI18n(this)
        rtPtr = NNCoreJni.nativeCreateRuntime()
        clipboardSync = AndroidClipboardSync(this)
        decoder = VideoDecoderSurface {
            if (ctrlPtr != 0L && activeWindowEpoch != 0L) {
                scope.launch(Dispatchers.IO) {
                    NNCoreJni.nativeControllerRequestKeyFrame(ctrlPtr, activeWindowEpoch)
                }
            }
        }
        setContentView(buildRootLayout())
        refreshKnownHosts()
    }

    private fun dataDir(sub: String): String {
        val dir = File(filesDir, "nnremote/$sub")
        dir.mkdirs()
        return dir.absolutePath
    }

    private fun selectedPolicyCode(): Int = when (policySpinner.selectedItemPosition) {
        1 -> NNCoreJni.POLICY_LAN_AND_TAILNET
        2 -> NNCoreJni.POLICY_TAILNET_ONLY
        3 -> NNCoreJni.POLICY_ALLOW_SELF_HOSTED_WAN
        else -> NNCoreJni.POLICY_PUBLIC_P2P
    }

    private fun buildRootLayout(): View {
        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(Color.parseColor("#070B16"))
            layoutParams = ViewGroup.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT
            )
        }

        // ==================== 未连接首页 ====================
        val form = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(36, 48, 36, 48)
        }
        form.addView(TextView(this).apply {
            text = "NNRemote"
            textSize = 26f
            setTextColor(Color.parseColor("#38BDF8"))
        })
        subtitleLabel = TextView(this).apply {
            text = i18n.t("subtitle")
            textSize = 13f
            setTextColor(Color.parseColor("#94A3B8"))
            setPadding(0, 4, 0, 16)
        }
        form.addView(subtitleLabel)

        langSpinner = Spinner(this).apply {
            adapter = ArrayAdapter(
                this@MainActivity,
                android.R.layout.simple_spinner_dropdown_item,
                i18n.languageOptions()
            )
            setSelection(AndroidLangPref.entries.indexOf(i18n.pref).coerceAtLeast(0), false)
            onItemSelectedListener = object : AdapterView.OnItemSelectedListener {
                override fun onItemSelected(parent: AdapterView<*>?, view: View?, pos: Int, id: Long) {
                    val chosen = AndroidLangPref.entries.getOrElse(pos) { AndroidLangPref.AUTO }
                    if (chosen != i18n.pref) {
                        i18n.pref = chosen
                        applyLanguageStrings()
                    }
                }
                override fun onNothingSelected(parent: AdapterView<*>?) {}
            }
        }
        form.addView(langSpinner)

        policySpinner = Spinner(this).apply {
            adapter = ArrayAdapter(
                this@MainActivity,
                android.R.layout.simple_spinner_dropdown_item,
                i18n.policyOptions()
            )
        }
        form.addView(policySpinner)

        relayEdit = EditText(this).apply {
            hint = i18n.t("hint.relay")
            setTextColor(Color.WHITE)
            setHintTextColor(Color.parseColor("#64748B"))
        }
        form.addView(relayEdit)

        ticketEdit = EditText(this).apply {
            hint = i18n.t("hint.ticket")
            setTextColor(Color.WHITE)
            setHintTextColor(Color.parseColor("#64748B"))
        }
        form.addView(ticketEdit)

        val connectRow = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
        scanQrBtn = Button(this).apply {
            text = i18n.t("btn.scan_qr")
            setOnClickListener { launchQrScanner() }
        }
        connectRow.addView(scanQrBtn)
        connectBtn = Button(this).apply {
            text = i18n.t("btn.connect")
            setOnClickListener {
                val t = ticketEdit.text.toString().trim()
                if (t.isNotEmpty()) connectWithTicket(t)
            }
        }
        connectRow.addView(connectBtn)
        form.addView(connectRow)

        statusLabel = TextView(this).apply {
            text = i18n.t("status.ready")
            setTextColor(Color.parseColor("#FBBF24"))
            setPadding(0, 16, 0, 20)
        }
        form.addView(statusLabel)

        savedHostsTitle = TextView(this).apply {
            text = i18n.t("section.saved")
            textSize = 15f
            setTextColor(Color.WHITE)
        }
        form.addView(savedHostsTitle)
        savedHostsBox = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        form.addView(savedHostsBox)

        // Android Host Mode section
        hostSectionTitle = TextView(this).apply {
            text = i18n.t("section.host")
            textSize = 15f
            setTextColor(Color.WHITE)
            setPadding(0, 24, 0, 8)
        }
        form.addView(hostSectionTitle)
        val hostBtns = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
        hostStartBtn = Button(this).apply {
            text = i18n.t("btn.host_start")
            setOnClickListener { startAndroidHost() }
        }
        hostBtns.addView(hostStartBtn)
        hostStopBtn = Button(this).apply {
            text = i18n.t("btn.host_stop")
            setOnClickListener { stopAndroidHost() }
        }
        hostBtns.addView(hostStopBtn)
        form.addView(hostBtns)
        hostTicketLabel = TextView(this).apply {
            text = ""
            setTextColor(Color.parseColor("#34D399"))
            setTextIsSelectable(true)
        }
        form.addView(hostTicketLabel)
        hostQrImageView = ImageView(this).apply {
            visibility = View.GONE
            layoutParams = LinearLayout.LayoutParams(480, 480).apply {
                topMargin = 16
            }
        }
        form.addView(hostQrImageView)

        landingContainer = ScrollView(this).apply {
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT
            )
            addView(form)
        }
        root.addView(landingContainer)

        // ==================== 远端实时控制舞台 ====================
        stageContainer = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            visibility = View.GONE
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT
            )
        }

        val topBar = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setBackgroundColor(Color.parseColor("#0E1528"))
            setPadding(16, 10, 16, 10)
        }
        pathLabel = TextView(this).apply {
            text = i18n.t("badge.connected")
            textSize = 12f
            setTextColor(Color.parseColor("#34D399"))
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        }
        topBar.addView(pathLabel)
        winPickBtn = Button(this).apply {
            text = i18n.t("btn.windows")
            setOnClickListener { showWindowPickerDialog() }
        }
        topBar.addView(winPickBtn)
        resPickBtn = Button(this).apply {
            text = i18n.t("btn.res")
            visibility = View.GONE
            setOnClickListener { showResPickerDialog() }
        }
        topBar.addView(resPickBtn)
        scalePickBtn = Button(this).apply {
            text = i18n.t("btn.scale")
            visibility = View.GONE
            setOnClickListener { showScalePickerDialog() }
        }
        topBar.addView(scalePickBtn)
        touchModeBtn = Button(this).apply {
            text = i18n.t("mode.touch")
            setOnClickListener {
                stageView.trackpadMode = !stageView.trackpadMode
                text = if (stageView.trackpadMode) i18n.t("mode.trackpad") else i18n.t("mode.touch")
            }
        }
        topBar.addView(touchModeBtn)
        clipBtn = Button(this).apply {
            text = i18n.t("btn.clipboard")
            setOnClickListener { showClipboardDialog() }
        }
        topBar.addView(clipBtn)
        disconnectBtn = Button(this).apply {
            text = i18n.t("btn.disconnect")
            setOnClickListener { disconnectController() }
        }
        topBar.addView(disconnectBtn)
        stageContainer.addView(topBar)

        stageView = RemoteStageView(this).apply {
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                0,
                1f
            )
            onSurfaceAvailable = { holder -> decoder.attachSurface(holder?.surface) }
            onMouseEvent = { kind, btn, nx, ny ->
                sendInputAsync(kind, btn, 0, nx, ny, 0f, 0f, null)
            }
            onScrollEvent = { dx, dy, nx, ny ->
                sendInputAsync(NNCoreJni.INPUT_SCROLL, 0, 0, nx, ny, dx, dy, null)
            }
            onKeyEventHid = { down, hid ->
                sendInputAsync(
                    if (down) NNCoreJni.INPUT_KEY_DOWN else NNCoreJni.INPUT_KEY_UP,
                    0, hid, 0f, 0f, 0f, 0f, null
                )
            }
        }
        stageContainer.addView(stageView)

        // 底部虚拟快捷键与 IME 栏
        val keyBar = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            setBackgroundColor(Color.parseColor("#0E1528"))
            setPadding(8, 6, 8, 6)
        }
        listOf("Esc" to 0x29, "Tab" to 0x2B, "↑" to 0x52, "↓" to 0x51, "←" to 0x50, "→" to 0x4F).forEach { (lbl, hid) ->
            keyBar.addView(Button(this).apply {
                text = lbl
                setOnClickListener {
                    sendInputAsync(NNCoreJni.INPUT_KEY_DOWN, 0, hid, 0f, 0f, 0f, 0f, null)
                    sendInputAsync(NNCoreJni.INPUT_KEY_UP, 0, hid, 0f, 0f, 0f, 0f, null)
                }
            })
        }
        listOf("Ctrl" to 0xE0, "Alt" to 0xE2, "Cmd" to 0xE3, "Shift" to 0xE1).forEach { (lbl, hid) ->
            keyBar.addView(Button(this).apply {
                text = lbl
                setOnClickListener {
                    if (activeMods.remove(hid)) {
                        setTextColor(Color.WHITE)
                        sendInputAsync(NNCoreJni.INPUT_KEY_UP, 0, hid, 0f, 0f, 0f, 0f, null)
                    } else {
                        activeMods.add(hid)
                        setTextColor(Color.parseColor("#38BDF8"))
                        sendInputAsync(NNCoreJni.INPUT_KEY_DOWN, 0, hid, 0f, 0f, 0f, 0f, null)
                    }
                }
            })
        }
        rightClickBtn = Button(this).apply {
            text = i18n.t("btn.right_click")
            setOnClickListener { stageView.sendRightClickAtCursor() }
        }
        keyBar.addView(rightClickBtn)
        imeBtn = Button(this).apply {
            text = i18n.t("btn.ime")
            setOnClickListener { showImeInputDialog() }
        }
        keyBar.addView(imeBtn)
        stageContainer.addView(HorizontalScrollView(this).apply { addView(keyBar) })

        root.addView(stageContainer)
        return root
    }

    private fun launchQrScanner() {
        if (ContextCompat.checkSelfPermission(this, Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED) {
            qrScanLauncher.launch(Intent(this, QrScanActivity::class.java))
        } else {
            cameraPermLauncher.launch(Manifest.permission.CAMERA)
        }
    }

    private fun applyLanguageStrings() {
        val prevPolicy = policySpinner.selectedItemPosition
        val prevLangPos = AndroidLangPref.entries.indexOf(i18n.pref).coerceAtLeast(0)
        langSpinner.adapter = ArrayAdapter(
            this,
            android.R.layout.simple_spinner_dropdown_item,
            i18n.languageOptions()
        )
        langSpinner.setSelection(prevLangPos, false)

        policySpinner.adapter = ArrayAdapter(
            this,
            android.R.layout.simple_spinner_dropdown_item,
            i18n.policyOptions()
        )
        policySpinner.setSelection(prevPolicy.coerceIn(0, 3), false)

        subtitleLabel.text = i18n.t("subtitle")
        relayEdit.hint = i18n.t("hint.relay")
        ticketEdit.hint = i18n.t("hint.ticket")
        scanQrBtn.text = i18n.t("btn.scan_qr")
        connectBtn.text = i18n.t("btn.connect")
        statusLabel.text = i18n.t("status.ready")
        savedHostsTitle.text = i18n.t("section.saved")
        hostSectionTitle.text = i18n.t("section.host")
        hostStartBtn.text = i18n.t("btn.host_start")
        hostStopBtn.text = i18n.t("btn.host_stop")
        winPickBtn.text = i18n.t("btn.windows")
        resPickBtn.text = remoteDisplayModes?.takeIf { it.supported }?.let { "${it.currentWidth}×${it.currentHeight}" }
            ?: i18n.t("btn.res")
        scalePickBtn.text = remoteDisplayScale?.takeIf { it.supported }?.let { "${it.currentScalePct}%" }
            ?: i18n.t("btn.scale")
        touchModeBtn.text = if (stageView.trackpadMode) i18n.t("mode.trackpad") else i18n.t("mode.touch")
        clipBtn.text = i18n.t("btn.clipboard")
        disconnectBtn.text = i18n.t("btn.disconnect")
        rightClickBtn.text = i18n.t("btn.right_click")
        imeBtn.text = i18n.t("btn.ime")
        refreshKnownHosts()
    }

    private fun refreshKnownHosts() {
        val json = NNCoreJni.nativeLoadKnownHostsJson(dataDir("controller"))
        knownHosts = NNCoreJni.parseKnownHosts(json)
        savedHostsBox.removeAllViews()
        for (h in knownHosts) {
            savedHostsBox.addView(Button(this).apply {
                text = "${i18n.t("btn.reconnect")} ${h.label} (${h.hostId.take(12)}...)"
                setOnClickListener { connectPersisted(h.hostId) }
            })
        }
    }

    private fun makeControllerCallback(): ControllerCallback = object : ControllerCallback {
        override fun onVideoFrame(
            windowEpoch: Long,
            ptsUs: Long,
            codec: Int,
            isIdr: Boolean,
            codedWidth: Int,
            codedHeight: Int,
            visibleWidth: Int,
            visibleHeight: Int,
            annexB: ByteArray
        ) {
            decoder.decode(annexB, codec, ptsUs, codedWidth, codedHeight, isIdr)
        }

        override fun onClipboardText(text: String) {
            runOnUiThread {
                lastClipboardText = text
                clipboardSync.applyRemoteText(text)
            }
        }

        override fun onCursorShape(shapeCode: Int, visible: Boolean, capturedInVideo: Boolean) {}
    }

    private fun connectWithTicket(ticket: String) {
        disconnectController()
        statusLabel.text = "正在建立加密 QUIC 连接..."
        val policy = selectedPolicyCode()
        val relay = relayEdit.text.toString().trim().ifEmpty { null }
        val dir = dataDir("controller")
        scope.launch(Dispatchers.IO) {
            val ptr = NNCoreJni.nativeControllerConnectTicket(
                rtPtr, dir, policy, relay, ticket, Build.MODEL, makeControllerCallback()
            )
            withContext(Dispatchers.Main) {
                if (ptr == 0L) {
                    statusLabel.text = "连接失败：请确认票据有效且当前网络符合策略"
                } else {
                    attachConnectedController(ptr)
                    refreshKnownHosts()
                }
            }
        }
    }

    private fun connectPersisted(hostId: String) {
        disconnectController()
        statusLabel.text = "正在免票据重连..."
        val policy = selectedPolicyCode()
        val relay = relayEdit.text.toString().trim().ifEmpty { null }
        val dir = dataDir("controller")
        scope.launch(Dispatchers.IO) {
            val ptr = NNCoreJni.nativeControllerConnectPersisted(
                rtPtr, dir, policy, relay, hostId, Build.MODEL, makeControllerCallback()
            )
            withContext(Dispatchers.Main) {
                if (ptr == 0L) {
                    statusLabel.text = "免票据重连失败（Host 离线或授权已撤销）"
                } else {
                    attachConnectedController(ptr)
                }
            }
        }
    }

    private fun attachConnectedController(ptr: Long) {
        ctrlPtr = ptr
        landingContainer.visibility = View.GONE
        stageContainer.visibility = View.VISIBLE

        scope.launch(Dispatchers.IO) {
            NNCoreJni.nativeControllerAcquireLease(ptr, 30_000L)
            val winsJson = NNCoreJni.nativeControllerListWindowsJson(ptr)
            remoteWindows = NNCoreJni.parseRemoteWindows(winsJson)
            val scaleInfo = NNCoreJni.parseDisplayScale(
                NNCoreJni.nativeControllerGetDisplayScaleJson(ptr, 0)
            )
            val modesInfo = NNCoreJni.parseDisplayModes(
                NNCoreJni.nativeControllerGetDisplayModesJson(ptr, 0)
            )
            withContext(Dispatchers.Main) {
                updateRemoteDisplayScaleUi(scaleInfo)
                updateRemoteDisplayModesUi(modesInfo)
            }
            subscribeTarget(isDisplay = true, targetId = 0L)
        }

        clipboardSync.start { localText ->
            if (ctrlPtr != 0L) {
                scope.launch(Dispatchers.IO) {
                    NNCoreJni.nativeControllerSendClipboard(ctrlPtr, localText)
                }
            }
        }

        telemetryJob?.cancel()
        telemetryJob = scope.launch(Dispatchers.IO) {
            while (isActive && ctrlPtr != 0L) {
                val paths = NNCoreJni.parsePaths(NNCoreJni.nativeControllerPathsJson(ctrlPtr))
                NNCoreJni.nativeControllerAcquireLease(ctrlPtr, 30_000L)
                val sel = paths.firstOrNull { it.isSelected } ?: paths.firstOrNull()
                if (sel != null) {
                    val badge = "${if (sel.isRelay) "Relay" else "P2P"} · ${"%.1f".format(sel.rttMs)} ms"
                    withContext(Dispatchers.Main) { pathLabel.text = badge }
                }
                delay(2_000L)
            }
        }
    }

    private fun subscribeTarget(isDisplay: Boolean, targetId: Long) {
        val ptr = ctrlPtr
        if (ptr == 0L) return
        if (activeWindowEpoch != 0L) {
            NNCoreJni.nativeControllerUnsubscribe(ptr, activeWindowEpoch)
        }
        val res = NNCoreJni.nativeControllerSubscribe(ptr, isDisplay, targetId, true)
        if (res != null && res.size >= 2) {
            activeWindowEpoch = res[0]
            activeGeometryEpoch = res[1]
        }
    }

    private fun sendInputAsync(
        kind: Int,
        button: Int,
        scancode: Int,
        nx: Float,
        ny: Float,
        dx: Float,
        dy: Float,
        utf8: String?
    ) {
        val ptr = ctrlPtr
        val wEpoch = activeWindowEpoch
        if (ptr == 0L || wEpoch == 0L) return
        val seq = inputSeq.incrementAndGet()
        scope.launch(Dispatchers.IO) {
            NNCoreJni.nativeControllerSendInput(
                ptr, wEpoch, activeGeometryEpoch, seq, kind, button, scancode, nx, ny, dx, dy, utf8
            )
        }
    }

    private fun updateRemoteDisplayScaleUi(info: DisplayScaleInfo?) {
        if (info != null && info.supported && info.supportedScalesPct.isNotEmpty()) {
            remoteDisplayScale = info
            scalePickBtn.text = "${info.currentScalePct}%"
            scalePickBtn.visibility = View.VISIBLE
        } else {
            remoteDisplayScale = null
            scalePickBtn.visibility = View.GONE
        }
    }

    private fun updateRemoteDisplayModesUi(info: DisplayModesInfo?) {
        if (info != null && info.supported && info.modes.isNotEmpty()) {
            remoteDisplayModes = info
            resPickBtn.text = "${info.currentWidth}×${info.currentHeight}"
            resPickBtn.visibility = View.VISIBLE
        } else {
            remoteDisplayModes = null
            resPickBtn.visibility = View.GONE
        }
    }

    private fun showResPickerDialog() {
        val info = remoteDisplayModes ?: return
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
                val ptr = ctrlPtr
                if (ptr == 0L) return@setItems
                val dm = resources.displayMetrics
                val (tw, th, thz) = when (which) {
                    0 -> Triple(maxOf(dm.widthPixels, dm.heightPixels), minOf(dm.widthPixels, dm.heightPixels), 60)
                    1 -> Triple(0, 0, 0)
                    else -> {
                        val m = listed.getOrNull(which - 2) ?: return@setItems
                        Triple(m.width, m.height, m.refreshHz)
                    }
                }
                scope.launch(Dispatchers.IO) {
                    val updated = NNCoreJni.parseDisplayModes(
                        NNCoreJni.nativeControllerSetDisplayModeJson(ptr, info.displayIndex, tw, th, thz, true)
                    )
                    val scale = NNCoreJni.parseDisplayScale(
                        NNCoreJni.nativeControllerGetDisplayScaleJson(ptr, info.displayIndex)
                    )
                    if (updated != null && updated.supported) {
                        if (activeWindowEpoch != 0L) {
                            NNCoreJni.nativeControllerRequestKeyFrame(ptr, activeWindowEpoch)
                        }
                        remoteWindows = NNCoreJni.parseRemoteWindows(
                            NNCoreJni.nativeControllerListWindowsJson(ptr)
                        )
                        withContext(Dispatchers.Main) {
                            updateRemoteDisplayModesUi(updated)
                            updateRemoteDisplayScaleUi(scale)
                        }
                    }
                }
            }
            .show()
    }

    private fun showScalePickerDialog() {
        val info = remoteDisplayScale ?: return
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
                val ptr = ctrlPtr
                if (ptr == 0L) return@setItems
                scope.launch(Dispatchers.IO) {
                    val updated = NNCoreJni.parseDisplayScale(
                        NNCoreJni.nativeControllerSetDisplayScaleJson(ptr, info.displayIndex, targetPct)
                    )
                    if (updated != null && updated.supported) {
                        if (activeWindowEpoch != 0L) {
                            NNCoreJni.nativeControllerRequestKeyFrame(ptr, activeWindowEpoch)
                        }
                        remoteWindows = NNCoreJni.parseRemoteWindows(
                            NNCoreJni.nativeControllerListWindowsJson(ptr)
                        )
                        withContext(Dispatchers.Main) {
                            updateRemoteDisplayScaleUi(updated)
                        }
                    }
                }
            }
            .show()
    }

    private fun showWindowPickerDialog() {
        val items = mutableListOf(i18n.t("target.fullscreen"))
        items.addAll(remoteWindows.map { "${it.title} (${it.width}×${it.height})" })
        AlertDialog.Builder(this)
            .setTitle(i18n.t("dialog.windows"))
            .setItems(items.toTypedArray()) { _, which ->
                scope.launch(Dispatchers.IO) {
                    if (which == 0) subscribeTarget(true, 0L)
                    else subscribeTarget(false, remoteWindows[which - 1].windowId)
                }
            }
            .show()
    }

    private fun showClipboardDialog() {
        val input = EditText(this).apply { setText(lastClipboardText) }
        AlertDialog.Builder(this)
            .setTitle(i18n.t("dialog.clipboard"))
            .setView(input)
            .setPositiveButton(i18n.t("dialog.send")) { _, _ ->
                val text = input.text.toString()
                scope.launch(Dispatchers.IO) {
                    if (ctrlPtr != 0L) NNCoreJni.nativeControllerSendClipboard(ctrlPtr, text)
                }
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
        telemetryJob?.cancel()
        telemetryJob = null
        clipboardSync.stop()
        val ptr = ctrlPtr
        ctrlPtr = 0L
        activeWindowEpoch = 0L
        activeMods.clear()
        updateRemoteDisplayScaleUi(null)
        updateRemoteDisplayModesUi(null)
        decoder.release()
        if (ptr != 0L) {
            scope.launch(Dispatchers.IO) {
                NNCoreJni.nativeControllerDisconnect(ptr)
            }
        }
        stageContainer.visibility = View.GONE
        landingContainer.visibility = View.VISIBLE
    }

    private fun startAndroidHost() {
        stopAndroidHost()
        val policy = selectedPolicyCode()
        val relay = relayEdit.text.toString().trim().ifEmpty { null }
        val dir = dataDir("host")
        val cb = object : HostCallback {
            override fun onSubscribe(windowEpoch: Long, codec: Int) {
                ScreenShareHostService.activeService?.setSubscribedWindowEpoch(windowEpoch)
            }
            override fun onUnsubscribe(windowEpoch: Long) {
                ScreenShareHostService.activeService?.setSubscribedWindowEpoch(0L)
            }
            override fun onKeyFrameRequested(windowEpoch: Long) {
                ScreenShareHostService.activeService?.requestKeyFrame()
            }
            override fun onRemoteInput(
                actionKind: Int, button: Int, scancode: Int,
                normX: Float, normY: Float, deltaX: Float, deltaY: Float, utf8Text: String?
            ) {
                NNRemoteAccessibilityService.instance?.injectRemoteInput(
                    actionKind, button, scancode, normX, normY
                )
            }
            override fun onClipboardText(text: String) {
                runOnUiThread { clipboardSync.applyRemoteText(text) }
            }
            override fun onBitrateTarget(bitrateBps: Int, fecRedundancyPct: Int) {
                ScreenShareHostService.activeService?.updateBitrate(bitrateBps)
            }
        }

        scope.launch(Dispatchers.IO) {
            val ptr = NNCoreJni.nativeHostStart(rtPtr, dir, policy, relay, false, cb)
            if (ptr != 0L) {
                val ticket = NNCoreJni.nativeHostIssueTicket(ptr, 300L, false)
                withContext(Dispatchers.Main) {
                    hostPtr = ptr
                    hostTicketLabel.text = "一次性票据（可扫码或长按复制）：\n$ticket"
                    QrScanActivity.renderQrBitmap(ticket, 480)?.let { bmp ->
                        hostQrImageView.setImageBitmap(bmp)
                        hostQrImageView.visibility = View.VISIBLE
                    }
                    clipboardSync.applyRemoteText(ticket)
                    Toast.makeText(this@MainActivity, "已生成二维码并复制票据，请授权录屏", Toast.LENGTH_SHORT).show()
                    val mpm = getSystemService(MEDIA_PROJECTION_SERVICE) as MediaProjectionManager
                    projectionLauncher.launch(mpm.createScreenCaptureIntent())
                }
            }
        }
    }

    private fun stopAndroidHost() {
        startService(Intent(this, ScreenShareHostService::class.java).apply {
            action = ScreenShareHostService.ACTION_STOP
        })
        val ptr = hostPtr
        hostPtr = 0L
        hostTicketLabel.text = ""
        hostQrImageView.setImageDrawable(null)
        hostQrImageView.visibility = View.GONE
        if (ptr != 0L) {
            scope.launch(Dispatchers.IO) { NNCoreJni.nativeHostStop(ptr) }
        }
    }

    override fun onDestroy() {
        disconnectController()
        stopAndroidHost()
        scope.cancel()
        if (rtPtr != 0L) {
            NNCoreJni.nativeDestroyRuntime(rtPtr)
            rtPtr = 0L
        }
        super.onDestroy()
    }
}
