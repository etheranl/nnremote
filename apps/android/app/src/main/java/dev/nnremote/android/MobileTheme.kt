package dev.nnremote.android

import android.content.Context
import android.content.res.ColorStateList
import android.content.res.Configuration
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.ColorFilter
import android.graphics.Paint
import android.graphics.PixelFormat
import android.graphics.Typeface
import android.graphics.drawable.Drawable
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.RippleDrawable
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.Button
import android.widget.ImageButton
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.TextView
import androidx.core.graphics.PathParser
import kotlin.math.roundToInt

internal fun Context.dp(value: Int): Int =
    if (value <= 0) value else (value * resources.displayMetrics.density).roundToInt()

internal fun LinearLayout.place(
    child: View, width: Int = MATCH_PARENT, height: Int = WRAP_CONTENT,
    weight: Float = 0f, top: Int = 0, start: Int = 0, align: Int = -1
) {
    addView(child, LinearLayout.LayoutParams(context.dp(width), context.dp(height), weight).apply {
        topMargin = context.dp(top)
        marginStart = context.dp(start)
        gravity = align
    })
}

internal fun View.pad(horizontal: Int, vertical: Int = horizontal) {
    val x = context.dp(horizontal)
    val y = context.dp(vertical)
    setPadding(x, y, x, y)
}

// Small, single-weight line icons. Native buttons keep TalkBack names and keyboard focus.
internal enum class Symbol(val strokes: String) {
    DISPLAY("M4,4 H20 Q22,4 22,6 V16 Q22,18 20,18 H4 Q2,18 2,16 V6 Q2,4 4,4 Z M12,18 V21 M8,21 H16"),
    PHONE("M8,2 H16 Q19,2 19,5 V19 Q19,22 16,22 H8 Q5,22 5,19 V5 Q5,2 8,2 Z M10,19 H14"),
    SCAN("M3,8 V5 Q3,3 5,3 H8 M16,3 H19 Q21,3 21,5 V8 M21,16 V19 Q21,21 19,21 H16 M8,21 H5 Q3,21 3,19 V16 M7,7 H10 V10 H7 Z M14,7 H17 V10 H14 Z M7,14 H10 V17 H7 Z M14,14 H17 V17 M14,17 H14.1"),
    GEAR("M10,2 H14 L14.7,4.5 L16.1,5.1 L18.4,3.9 L21,6.7 L19.7,9 L20.2,10.3 L22,10.9 V14 L19.7,14.6 L19,16.1 L20.2,18.4 L17.4,21 L15,19.6 L14,20.1 L13.5,22 H10.4 L9.8,19.8 L8,19.1 L5.8,20.3 L3.3,17.6 L4.6,15.3 L4,13.9 L2,13.4 V10.4 L4.3,9.6 L5,8 L3.8,5.9 L6.6,3.2 L8.9,4.5 L10,4 Z M15.6,12 A3.6,3.6 0 1,1 8.4,12 A3.6,3.6 0 1,1 15.6,12 Z"),
    NEXT("M9,5 L16,12 L9,19"),
    BACK("M15,5 L8,12 L15,19"),
    UP_RIGHT("M5,19 L19,5 M6,5 H19 V18"),
    SEND("M4,12 H20 M13,5 L20,12 L13,19"),
    CLOSE("M6,6 L18,18 M6,18 L18,6"),
    KEYBOARD("M4,5 H20 Q22,5 22,7 V17 Q22,19 20,19 H4 Q2,19 2,17 V7 Q2,5 4,5 Z M6,9 H6.1 M10,9 H10.1 M14,9 H14.1 M18,9 H18.1 M6,12 H6.1 M10,12 H10.1 M14,12 H14.1 M18,12 H18.1 M8,15.5 H16"),
    SHORTCUTS("M8.5,8.5 H5.5 A3,3 0 1,1 8.5,5.5 V18.5 A3,3 0 1,1 5.5,15.5 H18.5 A3,3 0 1,1 15.5,18.5 V5.5 A3,3 0 1,1 18.5,8.5 Z"),
    MOUSE("M5,9 A7,7 0 0,1 19,9 V15 A7,7 0 0,1 5,15 Z M5,10 H19 M12,2 V10 M15,5 V8"),
    TOUCH("M8,12 V4 A1.8,1.8 0 0,1 11.6,4 V10 L18.5,11 Q21,11.5 20.5,15 L19.5,19 Q19,22 16,22 H11 Q9,22 7.5,20 L3,14 Q2,11.5 5,12 L8,15 Z"),
    PAD("M4,4 H20 Q22,4 22,6 V18 Q22,20 20,20 H4 Q2,20 2,18 V6 Q2,4 4,4 Z M2,15 H22 M12,15 V20"),
    MORE("M22,12 A10,10 0 1,1 2,12 A10,10 0 1,1 22,12 M7.5,12 H7.6 M12,12 H12.1 M16.5,12 H16.6"),
    WINDOWS("M8,3 H20 Q22,3 22,5 V14 H8 Z M5,8 H2 V21 H16 V17")
}

private class LineIcon(context: Context, symbol: Symbol, color: Int, size: Int) : Drawable() {
    private val pixels = context.dp(size)
    private val path = PathParser.createPathFromPathData(symbol.strokes)
    private val stroke = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        style = Paint.Style.STROKE
        strokeWidth = 1.8f
        strokeCap = Paint.Cap.ROUND
        strokeJoin = Paint.Join.ROUND
        this.color = color
    }
    override fun draw(canvas: Canvas) {
        val state = canvas.save()
        canvas.translate(bounds.left.toFloat(), bounds.top.toFloat())
        canvas.scale(bounds.width() / 24f, bounds.height() / 24f)
        canvas.drawPath(path, stroke)
        canvas.restoreToCount(state)
    }
    override fun setAlpha(alpha: Int) { stroke.alpha = alpha }
    override fun setColorFilter(filter: ColorFilter?) { stroke.colorFilter = filter }
    @Deprecated("Android Drawable API")
    override fun getOpacity() = PixelFormat.TRANSLUCENT
    override fun getIntrinsicWidth() = pixels
    override fun getIntrinsicHeight() = pixels
}

internal class MobileTheme(val context: Context, forceDark: Boolean = false) {
    val dark = forceDark || context.resources.configuration.uiMode and
        Configuration.UI_MODE_NIGHT_MASK == Configuration.UI_MODE_NIGHT_YES
    val canvas = if (dark) Color.BLACK else 0xfff2f2f7.toInt()
    val panel = if (dark) 0xff1c1c1e.toInt() else Color.WHITE
    val field = if (dark) 0xff303033.toInt() else 0xfff1f1f4.toInt()
    val text = if (dark) 0xfff5f5f7.toInt() else 0xff1c1c1e.toInt()
    val secondary = if (dark) 0xffb0b0b7.toInt() else 0xff65656d.toInt()
    val blue = if (dark) 0xff64afff.toInt() else 0xff0967d8.toInt()
    val primary = if (dark) 0xff087be9.toInt() else 0xff1475ed.toInt()
    val destructive = if (dark) 0xffff7670.toInt() else 0xffbd3027.toInt()
    val divider = if (dark) 0xff39393d.toInt() else 0xffe4e4e9.toInt()

    fun shape(color: Int, radius: Int) = GradientDrawable().apply {
        setColor(color)
        cornerRadius = context.dp(radius).toFloat()
    }

    fun feedback(color: Int, radius: Int) = RippleDrawable(
        ColorStateList.valueOf(if (dark || color == primary) 0x30ffffff else 0x180066cc),
        shape(color, radius), shape(Color.WHITE, radius)
    )

    fun column() = LinearLayout(context).apply { orientation = LinearLayout.VERTICAL }
    fun row() = LinearLayout(context).apply {
        orientation = LinearLayout.HORIZONTAL
        gravity = Gravity.CENTER_VERTICAL
    }

    fun card() = column().apply {
        background = shape(panel, 24)
        if (!dark) elevation = context.dp(1).toFloat()
        pad(22, 28)
    }

    fun label(value: String, size: Int = 16, color: Int = text, bold: Boolean = false) =
        TextView(context).apply {
            text = value
            textSize = size.toFloat()
            setTextColor(color)
            if (bold) typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
            includeFontPadding = false
            setLineSpacing(context.dp(3).toFloat(), 1f)
        }

    fun action(
        value: String, fill: Int = primary, color: Int = Color.WHITE,
        onTap: () -> Unit
    ) = Button(context).apply {
        text = value
        isAllCaps = false
        textSize = 16f
        letterSpacing = 0f
        typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
        setTextColor(color)
        minWidth = context.dp(48)
        minimumWidth = context.dp(48)
        minHeight = context.dp(48)
        minimumHeight = context.dp(48)
        gravity = Gravity.CENTER
        stateListAnimator = null
        backgroundTintList = null
        background = feedback(fill, 14)
        pad(12, 11)
        setOnClickListener { onTap() }
    }

    fun image(symbol: Symbol, color: Int = secondary, size: Int = 22) = ImageView(context).apply {
        setImageDrawable(LineIcon(context, symbol, color, size))
        scaleType = ImageView.ScaleType.CENTER
        importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
    }

    fun icon(symbol: Symbol, title: String, tint: Int = text, onTap: () -> Unit) = ImageButton(context).apply {
        contentDescription = title
        tooltipText = title
        setImageDrawable(LineIcon(context, symbol, tint, 23))
        background = feedback(Color.TRANSPARENT, 24)
        minimumWidth = context.dp(48)
        minimumHeight = context.dp(48)
        pad(12)
        setOnClickListener { onTap() }
    }
}
