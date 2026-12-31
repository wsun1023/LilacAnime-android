package com.lilac.anime.android

import android.content.res.ColorStateList
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.ColorDrawable
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.RippleDrawable
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.widget.ImageView
import android.widget.ListView
import android.widget.ProgressBar
import android.widget.TextView
import androidx.mediarouter.R as RouterRes
import androidx.mediarouter.app.MediaRouteChooserDialog
import kotlin.math.roundToInt

// Only decorate the AndroidX chooser. MediaRouter retains its adapter, discovery and selection callbacks.
internal fun MediaRouteChooserDialog.styleCastChooser(light: Boolean) {
    val title = findViewById<TextView>(RouterRes.id.mr_chooser_title) ?: return
    val list = findViewById<ListView>(RouterRes.id.mr_chooser_list) ?: return
    val panel = title.parent as? ViewGroup ?: return
    val density = context.resources.displayMetrics.density
    fun dp(value: Int) = (density * value).roundToInt()
    fun tone(day: String, night: String) = Color.parseColor(if (light) day else night)
    val accent = tone("#7542AE", "#D6ADFF")
    val ink = tone("#201827", "#FAF7FF")
    val muted = tone("#645A70", "#CCC2D7")
    val surface = tone("#F2EDF8", "#28242F")
    val rim = tone("#190D0022", "#20FFFFFF")
    window?.setBackgroundDrawable(ColorDrawable(Color.TRANSPARENT))
    panel.background = GradientDrawable(GradientDrawable.Orientation.TL_BR, intArrayOf(
        tone("#F6EEFF", "#251D31"), tone("#FFFFFF", "#141318")
    )).apply {
        cornerRadius = dp(26).toFloat()
        setStroke(dp(1), rim)
    }
    panel.setPadding(dp(18), dp(18), dp(18), dp(18))
    panel.clipToOutline = true
    title.apply {
        setTextColor(ink)
        textSize = 20f
        typeface = Typeface.DEFAULT_BOLD
        minHeight = dp(36)
    }
    findViewById<TextView>(RouterRes.id.mr_chooser_searching)?.setTextColor(muted)
    findViewById<TextView>(RouterRes.id.mr_chooser_wifi_warning_description)?.setTextColor(muted)
    findViewById<TextView>(RouterRes.id.mr_chooser_wifi_learn_more)?.setTextColor(accent)
    findViewById<TextView>(RouterRes.id.mr_chooser_ok_button)?.setTextColor(accent)
    val tint = ColorStateList.valueOf(accent)
    findViewById<ProgressBar>(RouterRes.id.mr_chooser_search_progress_bar)?.indeterminateTintList = tint

    fun decorate(row: View) {
        val name = row.findViewById<TextView>(RouterRes.id.mr_chooser_route_name) ?: return
        val card = GradientDrawable().apply {
            setColor(surface)
            cornerRadius = dp(16).toFloat()
            setStroke(dp(1), rim)
        }
        row.background = RippleDrawable(ColorStateList.valueOf(tone("#257542AE", "#35D6ADFF")), card, null)
        row.minimumHeight = dp(60)
        row.setPaddingRelative(dp(16), dp(10), dp(12), dp(10))
        row.findViewById<ImageView>(RouterRes.id.mr_chooser_route_icon)?.imageTintList = tint
        row.findViewById<ProgressBar>(RouterRes.id.mr_chooser_route_progress_bar)?.indeterminateTintList = tint
        name.setTextColor(ink)
        name.typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
        name.textSize = 16f
        name.gravity = Gravity.START or Gravity.CENTER_VERTICAL
        row.findViewById<TextView>(RouterRes.id.mr_chooser_route_desc)?.setTextColor(muted)
    }

    list.divider = ColorDrawable(Color.TRANSPARENT)
    list.dividerHeight = dp(8)
    for (i in 0 until list.childCount) decorate(list.getChildAt(i))
    list.setOnHierarchyChangeListener(object : ViewGroup.OnHierarchyChangeListener {
        override fun onChildViewAdded(parent: View, child: View) = decorate(child)
        override fun onChildViewRemoved(parent: View, child: View) = Unit
    })
}
