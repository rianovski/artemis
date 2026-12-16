package com.example.artemis.mobile.replay

import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.drawable.BitmapDrawable
import android.graphics.drawable.ColorDrawable
import android.graphics.drawable.Drawable
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.InsetDrawable
import android.graphics.drawable.LayerDrawable
import android.graphics.drawable.RippleDrawable
import android.os.Build
import android.text.InputType
import android.text.Spanned
import android.text.style.AbsoluteSizeSpan
import android.text.style.ForegroundColorSpan
import android.util.Base64
import android.view.Gravity
import android.view.SurfaceView
import android.view.TextureView
import android.view.View
import android.view.ViewGroup
import android.webkit.WebView
import android.widget.Checkable
import android.widget.EditText
import android.widget.ImageView
import android.widget.ProgressBar
import android.widget.TextView
import com.example.artemis.mobile.ArtemisMobile
import com.example.artemis.mobile.ComposeSemantics
import java.io.ByteArrayOutputStream
import java.security.MessageDigest
import java.util.WeakHashMap

/**
 * Turns the window into wireframes, on the main thread. Views are read
 * directly (backgrounds, text, images); Compose is read from its semantics
 * tree, and since semantics carry no colours, the Compose root is drawn once
 * into a quarter-size bitmap that never leaves this class: only the colours
 * sampled from it under each node are kept.
 */
internal class Capturer(private val privacy: Privacy) {

    /** Image resources captured this session: hash → WebP bytes, sent once. */
    val newResources = LinkedHashMap<String, ByteArray>()
    private val sentResources = HashSet<String>()
    private val imageCache = WeakHashMap<Drawable, String?>()
    private val loc = IntArray(2)

    fun resourcesSent(hashes: Collection<String>) {
        sentResources.addAll(hashes)
    }

    fun capture(root: View): List<Wireframe> {
        val out = ArrayList<Wireframe>(128)
        root.getLocationInWindow(loc)
        walk(root, intArrayOf(loc[0], loc[1], loc[0] + root.width, loc[1] + root.height), out, false)
        return out
    }

    private fun walk(v: View, clipIn: IntArray, out: MutableList<Wireframe>, hiddenIn: Boolean) {
        if (v.visibility != View.VISIBLE || v.alpha <= 0.01f || v.width == 0 || v.height == 0) return
        v.getLocationInWindow(loc)
        val x = loc[0]
        val y = loc[1]
        val r = intArrayOf(x, y, x + v.width, y + v.height)
        val visible = intersect(r, clipIn) ?: return
        val clip = if (visible.contentEquals(r)) null else intArrayOf(visible[0], visible[1], visible[2] - visible[0], visible[3] - visible[1])
        val hidden = hiddenIn || ArtemisMobile.isHidden(v)
        val id = System.identityHashCode(v).toLong() shl 2

        if (hidden) {
            out += Wireframe(id, "placeholder", x, y, v.width, v.height, label = "Hidden", clip = clip)
            return
        }
        if (v is WebView || v is SurfaceView || v is TextureView || v.javaClass.name.contains("MapView")) {
            out += Wireframe(id, "placeholder", x, y, v.width, v.height, label = labelOf(v), clip = clip)
            return
        }
        if (ComposeSemantics.isComposeRoot(v)) {
            background(v, id, x, y, clip)?.let { out += it }
            compose(v, out, clip, visible)
            return
        }
        background(v, id, x, y, clip)?.let { out += it }
        when (v) {
            is TextView -> text(v, id, x, y, clip)?.let { out += it }
            is ImageView -> image(v, id, x, y, clip)?.let { out += it }
            is ProgressBar -> out += Wireframe(id + 1, "shape", x, y, v.width, v.height, bg = 0x22000000, radius = v.height / 2, clip = clip)
        }
        if (v is ViewGroup) {
            val childClip = if (v.clipChildren) visible else clipIn
            for (i in 0 until v.childCount) walk(v.getChildAt(i), childClip, out, hidden)
        }
    }

    // --- Views ---

    private fun background(v: View, id: Long, x: Int, y: Int, clip: IntArray?): Wireframe? {
        val (bg, radius, stroke) = drawableColor(v.background) ?: cardColor(v) ?: return null
        if (bg == null && stroke == null) return null
        return Wireframe(
            id, "shape", x, y, v.width, v.height,
            bg = bg, border = stroke?.first, borderWidth = stroke?.second ?: 0, radius = radius, clip = clip,
        )
    }

    private fun drawableColor(d: Drawable?): Triple<Int?, Int, Pair<Int, Int>?>? {
        return when (d) {
            null -> null
            is ColorDrawable -> if (Color.alpha(d.color) == 0) null else Triple(d.color, 0, null)
            is GradientDrawable -> {
                val color = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) d.color?.defaultColor else null
                val radius = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) d.cornerRadius.toInt() else 0
                if (color == null || Color.alpha(color) == 0) null else Triple(color, radius, null)
            }
            is RippleDrawable -> if (d.numberOfLayers > 0) drawableColor(d.getDrawable(0)) else null
            is InsetDrawable -> drawableColor(d.drawable)
            is LayerDrawable -> ReactNativeViews.read(d) ?: if (d.numberOfLayers > 0) drawableColor(d.getDrawable(0)) else null
            else -> ReactNativeViews.read(d) ?: materialShape(d)
        }
    }

    /** MaterialShapeDrawable (cards, buttons, sheets), read by name so Material is not required. */
    private fun materialShape(d: Drawable): Triple<Int?, Int, Pair<Int, Int>?>? = try {
        if (!d.javaClass.name.endsWith("MaterialShapeDrawable")) {
            null
        } else {
            val fill = (d.javaClass.getMethod("getFillColor").invoke(d) as? android.content.res.ColorStateList)?.defaultColor
            val stroke = (d.javaClass.getMethod("getStrokeColor").invoke(d) as? android.content.res.ColorStateList)?.defaultColor
            val strokeWidth = (d.javaClass.getMethod("getStrokeWidth").invoke(d) as? Float)?.toInt() ?: 0
            val radius = (d.javaClass.getMethod("getTopLeftCornerResolvedSize").invoke(d) as? Float)?.toInt() ?: 0
            Triple(
                fill?.takeIf { Color.alpha(it) > 0 }, radius,
                if (stroke != null && strokeWidth > 0 && Color.alpha(stroke) > 0) stroke to strokeWidth else null,
            )
        }
    } catch (_: Throwable) {
        null
    }

    private fun cardColor(v: View): Triple<Int?, Int, Pair<Int, Int>?>? = try {
        val m = v.javaClass.getMethod("getCardBackgroundColor")
        val c = (m.invoke(v) as? android.content.res.ColorStateList)?.defaultColor
        val r = (v.javaClass.getMethod("getRadius").invoke(v) as? Float)?.toInt() ?: 0
        if (c == null) null else Triple(c, r, null)
    } catch (_: Throwable) {
        null
    }

    private fun text(v: TextView, id: Long, x: Int, y: Int, clip: IntArray?): Wireframe? {
        val raw = v.text?.toString().orEmpty()
        val showingHint = raw.isEmpty() && v.hint != null
        val value = if (showingHint) v.hint.toString() else raw
        if (value.isEmpty() && v !is EditText) return null
        val field = when {
            showingHint -> Privacy.Field.STATIC
            isPassword(v.inputType) -> Privacy.Field.PASSWORD
            v is EditText && isSensitive(v.inputType) -> Privacy.Field.SENSITIVE_INPUT
            v is EditText -> Privacy.Field.INPUT
            else -> Privacy.Field.STATIC
        }
        // Styled text (React Native's always is) keeps colour and size in spans, not on the
        // view: like iOS, use the span over the first character.
        val first = if (showingHint) null else (v.text as? Spanned)?.takeIf { it.isNotEmpty() }
        val spanColor = first?.getSpans(0, 1, ForegroundColorSpan::class.java)?.lastOrNull()?.foregroundColor
        val spanSize = first?.getSpans(0, 1, AbsoluteSizeSpan::class.java)?.lastOrNull()?.let {
            if (it.dip) (it.size * v.resources.displayMetrics.density).toInt() else it.size
        }
        val color = spanColor ?: if (showingHint) v.currentHintTextColor else v.currentTextColor
        return Wireframe(
            id + 1, if (v is EditText) "input" else "text",
            x + v.paddingLeft, y + v.paddingTop,
            (v.width - v.paddingLeft - v.paddingRight).coerceAtLeast(1),
            (v.height - v.paddingTop - v.paddingBottom).coerceAtLeast(1),
            text = privacy.text(value, field, false),
            textColor = color,
            textSize = spanSize ?: v.textSize.toInt(),
            align = alignOf(v.gravity),
            checked = (v as? Checkable)?.isChecked,
            clip = clip,
        )
    }

    private fun isPassword(t: Int): Boolean {
        val variation = t and InputType.TYPE_MASK_VARIATION
        val cls = t and InputType.TYPE_MASK_CLASS
        return (cls == InputType.TYPE_CLASS_TEXT && (
            variation == InputType.TYPE_TEXT_VARIATION_PASSWORD ||
                variation == InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD ||
                variation == InputType.TYPE_TEXT_VARIATION_WEB_PASSWORD
            )) || (cls == InputType.TYPE_CLASS_NUMBER && variation == InputType.TYPE_NUMBER_VARIATION_PASSWORD)
    }

    private fun isSensitive(t: Int): Boolean {
        val variation = t and InputType.TYPE_MASK_VARIATION
        val cls = t and InputType.TYPE_MASK_CLASS
        return cls == InputType.TYPE_CLASS_PHONE ||
            variation == InputType.TYPE_TEXT_VARIATION_EMAIL_ADDRESS ||
            variation == InputType.TYPE_TEXT_VARIATION_WEB_EMAIL_ADDRESS ||
            variation == InputType.TYPE_TEXT_VARIATION_POSTAL_ADDRESS ||
            variation == InputType.TYPE_TEXT_VARIATION_PERSON_NAME
    }

    private fun alignOf(gravity: Int): String = when (gravity and Gravity.HORIZONTAL_GRAVITY_MASK) {
        Gravity.CENTER_HORIZONTAL -> "c"
        Gravity.RIGHT, Gravity.END -> "r"
        else -> ""
    }

    private fun image(v: ImageView, id: Long, x: Int, y: Int, clip: IntArray?): Wireframe? {
        val d = v.drawable ?: return null
        if (!privacy.keepImage(v.width, v.height)) {
            return Wireframe(id + 1, "placeholder", x, y, v.width, v.height, label = "Image", clip = clip)
        }
        val hash = resourceOf(d, v.width, v.height)
            ?: return Wireframe(id + 1, "placeholder", x, y, v.width, v.height, label = "Image", clip = clip)
        return Wireframe(id + 1, "image", x, y, v.width, v.height, image = hash, clip = clip)
    }

    /** The drawable as a small WebP, hashed; kept for sending if new this session. */
    private fun resourceOf(d: Drawable, w: Int, h: Int): String? {
        if (imageCache.containsKey(d)) return imageCache[d]
        val hash = try {
            val maxSide = if (privacy.image == com.example.artemis.mobile.ImagePrivacy.MASK_NONE) 256 else 128
            val scale = minOf(1f, maxSide.toFloat() / maxOf(w, h, 1))
            val bw = (w * scale).toInt().coerceAtLeast(1)
            val bh = (h * scale).toInt().coerceAtLeast(1)
            val bmp = if (d is BitmapDrawable && d.bitmap != null) {
                Bitmap.createScaledBitmap(d.bitmap, bw, bh, true)
            } else {
                Bitmap.createBitmap(bw, bh, Bitmap.Config.ARGB_8888).also {
                    val c = Canvas(it)
                    val old = d.copyBounds()
                    d.setBounds(0, 0, bw, bh)
                    d.draw(c)
                    d.bounds = old
                }
            }
            val out = ByteArrayOutputStream()
            @Suppress("DEPRECATION")
            val fmt = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) Bitmap.CompressFormat.WEBP_LOSSY else Bitmap.CompressFormat.WEBP
            bmp.compress(fmt, 70, out)
            val bytes = out.toByteArray()
            val digest = MessageDigest.getInstance("MD5").digest(bytes).joinToString("") { "%02x".format(it) }
            if (digest !in sentResources && bytes.size <= 48 * 1024) newResources[digest] = bytes
            if (bytes.size > 48 * 1024) null else digest
        } catch (_: Throwable) {
            null
        }
        imageCache[d] = hash
        return hash
    }

    private fun labelOf(v: View): String = when {
        v is WebView -> "Web view"
        v.javaClass.name.contains("MapView") -> "Map"
        else -> "Video or camera"
    }

    // --- Compose ---

    private var sampleBitmap: Bitmap? = null
    private var sampleKey = 0

    private fun compose(root: View, out: MutableList<Wireframe>, clip: IntArray?, visible: IntArray) {
        val tree = ComposeSemantics.tree(root) ?: run {
            out += Wireframe(System.identityHashCode(root).toLong(), "placeholder", visible[0], visible[1], visible[2] - visible[0], visible[3] - visible[1], label = "Screen")
            return
        }
        val sampler = sampler(root, tree)
        root.getLocationInWindow(loc)
        val ox = loc[0]
        val oy = loc[1]
        val base = (System.identityHashCode(root).toLong() and 0x7fffffffL) shl 18
        fun node(n: ComposeSemantics.Node, hiddenIn: Boolean) {
            val x = n.left.toInt()
            val y = n.top.toInt()
            val w = (n.right - n.left).toInt()
            val h = (n.bottom - n.top).toInt()
            if (w <= 0 || h <= 0) return
            val r = intArrayOf(x, y, x + w, y + h)
            val vis = intersect(r, visible) ?: return
            val c = if (vis.contentEquals(r)) null else intArrayOf(vis[0], vis[1], vis[2] - vis[0], vis[3] - vis[1])
            val id = base + (n.id.toLong() and 0x3ffffL)
            val hidden = hiddenIn || n.hidden
            if (hidden) {
                out += Wireframe(id, "placeholder", x, y, w, h, label = "Hidden", clip = c)
                return
            }
            val bg = sampler?.background(x - ox, y - oy, w, h)
            val button = n.role == "Button" || n.role == "Tab"
            if (bg != null || button) {
                out += Wireframe(id shl 2, "shape", x, y, w, h, bg = bg, border = if (button && bg == null) 0x33000000 else null, borderWidth = if (button && bg == null) 2 else 0, radius = if (button) minOf(h / 2, (8 * privacy.density).toInt()) else 0, clip = c)
            }
            if (n.isImage && n.text == null) {
                out += Wireframe((id shl 2) + 1, "placeholder", x, y, w, h, label = "Image", clip = c)
            } else if (n.text != null && (n.children.isEmpty() || n.editable)) {
                val field = when {
                    n.password -> Privacy.Field.PASSWORD
                    n.editable && sensitiveTag(n) -> Privacy.Field.SENSITIVE_INPUT
                    n.editable -> Privacy.Field.INPUT
                    else -> Privacy.Field.STATIC
                }
                val lines = n.text.count { it == '\n' } + 1
                val size = (h / lines.toFloat() * 0.72f).toInt().coerceIn((10 * privacy.density).toInt(), (28 * privacy.density).toInt())
                out += Wireframe(
                    (id shl 2) + 2, if (n.editable) "input" else "text", x, y, w, h,
                    text = privacy.text(n.text, field, false),
                    textColor = sampler?.foreground(x - ox, y - oy, w, h, bg) ?: 0xff222222.toInt(),
                    textSize = size,
                    align = if (button) "c" else "",
                    clip = c,
                )
            }
            n.children.forEach { node(it, hidden) }
        }
        node(tree, false)
    }

    private fun sensitiveTag(n: ComposeSemantics.Node): Boolean {
        val t = (n.testTag ?: n.contentDescription ?: "").lowercase()
        return listOf("email", "phone", "telp", "hp", "nik", "ktp", "npwp", "password", "pin", "otp").any { t.contains(it) }
    }

    /** Colours under a node, from the root drawn at quarter size (redrawn when the tree changes). */
    private class Sampler(private val bmp: Bitmap, private val scale: Float) {
        private fun px(x: Int, y: Int): Int {
            val sx = (x * scale).toInt().coerceIn(0, bmp.width - 1)
            val sy = (y * scale).toInt().coerceIn(0, bmp.height - 1)
            return bmp.getPixel(sx, sy)
        }

        /** The node's own background: its corners agree and differ from just outside it. */
        fun background(x: Int, y: Int, w: Int, h: Int): Int? {
            if (w < 8 || h < 8) return null
            val inset = 3
            val corners = listOf(px(x + inset, y + inset), px(x + w - inset, y + inset), px(x + inset, y + h - inset), px(x + w - inset, y + h - inset))
            val c = corners[0]
            if (corners.any { distance(it, c) > 24 }) return null
            val outside = px(x - 2, y + h / 2)
            return if (distance(outside, c) > 12 && Color.alpha(c) > 0) c else null
        }

        /** The colour most unlike the background in the node's middle row: its text. */
        fun foreground(x: Int, y: Int, w: Int, h: Int, bg: Int?): Int? {
            val back = bg ?: px(x + 1, y + 1)
            var best: Int? = null
            var bestD = 60
            val row = y + h / 2
            val step = maxOf(1, (w / 40))
            var i = x
            while (i < x + w) {
                val p = px(i, row)
                val d = distance(p, back)
                if (d > bestD) {
                    bestD = d
                    best = p
                }
                i += step
            }
            return best
        }

        private fun distance(a: Int, b: Int): Int =
            Math.abs(Color.red(a) - Color.red(b)) + Math.abs(Color.green(a) - Color.green(b)) + Math.abs(Color.blue(a) - Color.blue(b))
    }

    private fun sampler(root: View, tree: ComposeSemantics.Node): Sampler? {
        return try {
            val scale = 0.25f
            val w = (root.width * scale).toInt().coerceAtLeast(1)
            val h = (root.height * scale).toInt().coerceAtLeast(1)
            val key = structureKey(tree) * 31 + w * 7 + h
            var bmp = sampleBitmap
            if (bmp == null || bmp.width != w || bmp.height != h || key != sampleKey) {
                if (bmp == null || bmp.width != w || bmp.height != h) {
                    bmp = Bitmap.createBitmap(w, h, Bitmap.Config.ARGB_8888)
                    sampleBitmap = bmp
                }
                bmp!!.eraseColor(Color.WHITE)
                val c = Canvas(bmp)
                c.scale(scale, scale)
                root.draw(c)
                sampleKey = key
            }
            Sampler(bmp!!, scale)
        } catch (_: Throwable) {
            null
        }
    }

    private fun structureKey(n: ComposeSemantics.Node): Int {
        var k = n.id * 17 + n.left.toInt() * 3 + n.top.toInt() * 5 + (n.text?.hashCode() ?: 0)
        for (c in n.children) k = k * 31 + structureKey(c)
        return k
    }

    companion object {
        fun intersect(a: IntArray, b: IntArray): IntArray? {
            val l = maxOf(a[0], b[0])
            val t = maxOf(a[1], b[1])
            val r = minOf(a[2], b[2])
            val btm = minOf(a[3], b[3])
            return if (l < r && t < btm) intArrayOf(l, t, r, btm) else null
        }

        fun base64(b: ByteArray): String = Base64.encodeToString(b, Base64.NO_WRAP)
    }
}
