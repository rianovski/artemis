package com.example.artemis.mobile.replay

import com.example.artemis.mobile.ImagePrivacy
import com.example.artemis.mobile.Redact
import com.example.artemis.mobile.TextPrivacy

/** What the replay keeps of text and images. Pure, unit-tested. */
internal class Privacy(@Volatile var text: TextPrivacy, val image: ImagePrivacy, val density: Float) {

    /** Fields that hold secrets or contact details are masked at every level. */
    enum class Field { STATIC, INPUT, SENSITIVE_INPUT, PASSWORD }

    fun text(value: String?, field: Field, hidden: Boolean): String? {
        if (value == null) return null
        if (hidden) return mask(value)
        val masked = when (field) {
            Field.PASSWORD -> true
            Field.SENSITIVE_INPUT -> true
            Field.INPUT -> text != TextPrivacy.MASK_SENSITIVE_INPUTS
            Field.STATIC -> text == TextPrivacy.MASK_ALL
        }
        // Kept text still loses emails, phone numbers, tokens and long numbers.
        return if (masked) mask(value) else Redact.text(value, 512)
    }

    /** Whether an image of this size (pixels) is recorded or left a placeholder. */
    fun keepImage(widthPx: Int, heightPx: Int): Boolean = when (image) {
        ImagePrivacy.MASK_ALL -> false
        ImagePrivacy.MASK_NONE -> true
        ImagePrivacy.MASK_LARGE_ONLY -> widthPx / density <= LARGE_DP && heightPx / density <= LARGE_DP
    }

    companion object {
        const val LARGE_DP = 100f

        /** Same length and line breaks, no content: the layout stays readable. */
        fun mask(s: String): String = buildString(s.length) {
            for (c in s) append(if (c == '\n' || c == ' ') c else 'x')
        }
    }
}
