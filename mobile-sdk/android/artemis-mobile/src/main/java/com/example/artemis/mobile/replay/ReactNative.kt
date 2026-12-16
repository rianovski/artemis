package com.example.artemis.mobile.replay

import android.content.res.Resources
import android.graphics.Color
import android.graphics.drawable.Drawable
import android.view.View

/**
 * React Native's own backgrounds, read back for the replay. React Native gives a view one
 * `CompositeBackgroundDrawable` (a LayerDrawable) holding a `BackgroundDrawable` (fill and
 * corner radius) and a `BorderDrawable`; before the new drawables (or with them turned
 * off) it is one `CSSBackgroundDrawable`. None is a ColorDrawable or GradientDrawable, so
 * without this a React Native screen records no box colours or borders.
 *
 * The SDK does not depend on React Native: classes are matched by name and read by
 * reflection, and anything unexpected reads as nothing. Values are as last drawn.
 */
internal object ReactNativeViews {
    private const val PKG = "com.facebook.react.uimanager.drawable."
    private const val COMPOSITE = PKG + "CompositeBackgroundDrawable"
    private const val CSS = PKG + "CSSBackgroundDrawable"
    private const val TOP = 1 // com.facebook.react.uimanager.Spacing.TOP

    /** Fill, corner radius (px) and border (colour, width px); null when [d] is not React Native's. */
    fun read(d: Drawable): Triple<Int?, Int, Pair<Int, Int>?>? = try {
        when (d.javaClass.name) {
            COMPOSITE -> composite(d)
            CSS -> css(d)
            else -> null
        }
    } catch (_: Throwable) {
        null
    }

    private fun composite(d: Drawable): Triple<Int?, Int, Pair<Int, Int>?>? {
        (call(d, "getCssBackground") as? Drawable)?.let { return css(it) }
        val background = call(d, "getBackground") as? Drawable
        val border = call(d, "getBorder") as? Drawable
        val fill = (background?.let { call(it, "getBackgroundColor") } as? Int)?.takeIf { Color.alpha(it) > 0 }
        val radius = (background ?: border)?.let { radiusPx(it) } ?: 0
        val stroke = border?.let { b ->
            val widths = call(b, "getBorderWidth") ?: return@let null
            val width = widths.javaClass.getMethod("get", Int::class.javaPrimitiveType).invoke(widths, TOP) as? Float
            val colours = field(b, "computedBorderColors") ?: return@let null
            val colour = call(colours, "getTop") as? Int
            if (width == null || width.isNaN() || width <= 0f || colour == null || Color.alpha(colour) == 0) null
            else colour to width.toInt().coerceAtLeast(1)
        }
        if (fill == null && stroke == null) return null
        return Triple(fill, radius, stroke)
    }

    private fun css(d: Drawable): Triple<Int?, Int, Pair<Int, Int>?>? {
        val fill = (call(d, "getColor") as? Int)?.takeIf { Color.alpha(it) > 0 }
        val width = call(d, "getFullBorderWidth") as? Float
        val colour = d.javaClass.getMethod("getBorderColor", Int::class.javaPrimitiveType).invoke(d, TOP) as? Int
        val stroke = if (width != null && !width.isNaN() && width > 0f && colour != null && Color.alpha(colour) > 0) colour to width.toInt() else null
        if (fill == null && stroke == null) return null
        return Triple(fill, radiusPx(d), stroke)
    }

    @Volatile private var testIdKey = 0 // 0: not looked up yet; -1: the app has no React Native

    /**
     * A React Native view's `testID`. React Native keeps it as a view tag under its own
     * resource id `react_test_id` (the view's id is React's tag, not a resource), so the
     * usual resource-name lookup finds nothing.
     */
    fun testId(v: View): String? {
        var key = testIdKey
        if (key == 0) {
            key = try {
                v.resources.getIdentifier("react_test_id", "id", v.context.packageName).takeIf { it != 0 } ?: -1
            } catch (_: Throwable) {
                -1
            }
            testIdKey = key
        }
        if (key == -1) return null
        return (v.getTag(key) as? String)?.takeIf { it.isNotBlank() }
    }

    /** The top-left radius the drawable last resolved, in dp, as pixels. */
    private fun radiusPx(d: Drawable): Int {
        val computed = field(d, "computedBorderRadius") ?: return 0
        val corner = call(computed, "getTopLeft") ?: return 0
        val dp = call(corner, "getHorizontal") as? Float ?: return 0
        return (dp * Resources.getSystem().displayMetrics.density).toInt()
    }

    private fun call(target: Any, name: String): Any? = target.javaClass.getMethod(name).invoke(target)

    private fun field(target: Any, name: String): Any? {
        var c: Class<*>? = target.javaClass
        while (c != null) {
            try {
                return c.getDeclaredField(name).apply { isAccessible = true }.get(target)
            } catch (_: NoSuchFieldException) {
                c = c.superclass
            }
        }
        return null
    }
}
