package dev.nnremote.android

import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.Context
import android.os.Build
import android.os.PersistableBundle

/**
 * Android 隐私感知双向剪贴板同步：
 * - Android 13+ 自动检测 `ClipDescription.EXTRA_IS_SENSITIVE`，命中密码管理器敏感项时静默跳过；
 * - 内置 64 KiB 文本上限与回环去重防风暴。
 */
class AndroidClipboardSync(context: Context) {
    private val maxInlineBytes = 64 * 1024
    private val manager = context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
    private var lastRemoteText: String? = null
    private var listener: ClipboardManager.OnPrimaryClipChangedListener? = null

    fun start(onLocalText: (String) -> Unit) {
        stop()
        val l = ClipboardManager.OnPrimaryClipChangedListener {
            val clip = manager.primaryClip ?: return@OnPrimaryClipChangedListener
            val desc = clip.description
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                val sensitive = desc.extras?.getBoolean(ClipDescription.EXTRA_IS_SENSITIVE, false) == true
                if (sensitive) return@OnPrimaryClipChangedListener
            }
            if (clip.itemCount <= 0) return@OnPrimaryClipChangedListener
            val text = clip.getItemAt(0).text?.toString() ?: return@OnPrimaryClipChangedListener
            if (text.isEmpty() || text.toByteArray(Charsets.UTF_8).size > maxInlineBytes) {
                return@OnPrimaryClipChangedListener
            }
            if (text == lastRemoteText) return@OnPrimaryClipChangedListener
            onLocalText(text)
        }
        listener = l
        manager.addPrimaryClipChangedListener(l)
    }

    fun applyRemoteText(text: String) {
        lastRemoteText = text
        val clip = ClipData.newPlainText("NNRemote", text)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            clip.description.extras = PersistableBundle().apply {
                putBoolean(ClipDescription.EXTRA_IS_SENSITIVE, false)
            }
        }
        manager.setPrimaryClip(clip)
    }

    fun stop() {
        listener?.let { manager.removePrimaryClipChangedListener(it) }
        listener = null
    }
}
