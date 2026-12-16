package com.example.artemis.mobile.replay

import org.json.JSONArray
import org.json.JSONObject

/**
 * One thing on screen, as the player draws it. Coordinates are window pixels;
 * the segment carries the viewport and density so the player can scale.
 *
 * Types: `shape` (a box: background, border, corners), `text`, `input` (an
 * editable field), `image` (`img` names a resource sent once per session),
 * `placeholder` (something not recorded: masked image, web view, map...).
 */
internal data class Wireframe(
    val id: Long,
    val type: String,
    val x: Int,
    val y: Int,
    val w: Int,
    val h: Int,
    val bg: Int? = null,
    val border: Int? = null,
    val borderWidth: Int = 0,
    val radius: Int = 0,
    val text: String? = null,
    val textColor: Int? = null,
    val textSize: Int = 0,
    val align: String = "",
    val image: String? = null,
    val label: String? = null,
    val checked: Boolean? = null,
    val clip: IntArray? = null,
) {
    fun json(): JSONObject {
        val o = JSONObject()
        o.put("id", id).put("t", type).put("x", x).put("y", y).put("w", w).put("h", h)
        bg?.let { o.put("bg", color(it)) }
        border?.let { o.put("bc", color(it)).put("bw", borderWidth) }
        if (radius > 0) o.put("r", radius)
        text?.let { o.put("tx", it) }
        textColor?.let { o.put("tc", color(it)) }
        if (textSize > 0) o.put("ts", textSize)
        if (align.isNotEmpty()) o.put("ta", align)
        image?.let { o.put("img", it) }
        label?.let { o.put("lbl", it) }
        checked?.let { o.put("ck", it) }
        clip?.let { o.put("clip", JSONArray().put(it[0]).put(it[1]).put(it[2]).put(it[3])) }
        return o
    }

    /** Same content: an unchanged wireframe is not sent again. */
    fun sameAs(o: Wireframe): Boolean =
        type == o.type && x == o.x && y == o.y && w == o.w && h == o.h && bg == o.bg && border == o.border &&
            borderWidth == o.borderWidth && radius == o.radius && text == o.text && textColor == o.textColor &&
            textSize == o.textSize && align == o.align && image == o.image && label == o.label &&
            checked == o.checked && clip.contentEqualsOrNull(o.clip)

    private fun IntArray?.contentEqualsOrNull(other: IntArray?): Boolean =
        if (this == null || other == null) this == other else this.contentEquals(other)

    companion object {
        /** `#rrggbbaa`, as CSS reads it. */
        fun color(c: Int): String {
            val a = (c ushr 24) and 0xff
            val r = (c shr 16) and 0xff
            val g = (c shr 8) and 0xff
            val b = c and 0xff
            return "#%02x%02x%02x%02x".format(r, g, b, a)
        }
    }
}

/** What changed between two captures of the same screen. */
internal class Diff(val added: List<Wireframe>, val updated: List<Wireframe>, val removed: List<Long>, val order: List<Long>?) {
    val empty get() = added.isEmpty() && updated.isEmpty() && removed.isEmpty() && order == null

    companion object {
        fun of(before: List<Wireframe>, after: List<Wireframe>): Diff {
            val old = before.associateBy { it.id }
            val now = after.associateBy { it.id }
            val added = after.filter { it.id !in old }
            val updated = after.filter { o -> old[o.id]?.let { !it.sameAs(o) } == true }
            val removed = before.filter { it.id !in now }.map { it.id }
            // Paint order matters (what is drawn on top): send it when it
            // moved or something new came in, so the new one lands in its place.
            val kept = after.filter { it.id in old }.map { it.id }
            val oldKept = before.filter { it.id in now }.map { it.id }
            val order = if (kept != oldKept || added.isNotEmpty()) after.map { it.id } else null
            return Diff(added, updated, removed, order)
        }
    }
}
