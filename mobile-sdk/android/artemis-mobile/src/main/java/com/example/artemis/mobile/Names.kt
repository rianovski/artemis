package com.example.artemis.mobile

/**
 * How the app's own names reach the intake. Pure, unit-tested.
 *
 * The intake keeps an app's values only under `custom.` (attributes become
 * `custom_<key>` on each line, events `kind=custom`), so every app gets the
 * same breakdowns and filters without Artemis Insight knowing its business.
 */
internal object Names {
    /** Outcomes that count an event as failed. */
    val FAILED = setOf("failure", "failed", "error")

    /** Fields of an event the intake reads as they are; any other is the app's own. */
    private val EVENT_FIELDS = setOf("outcome", "error.type", "duration_ms", "journey", "journey.step")

    private fun clean(raw: String, keepDots: Boolean, max: Int): String? {
        val s = raw.trim().replace(if (keepDots) Regex("[^A-Za-z0-9_.]") else Regex("[^A-Za-z0-9_]"), "_")
            .trim('_', '.').take(max).trimEnd('_', '.')
        return s.ifEmpty { null }
    }

    /** `region` → `custom.region`; `user.*` stays (who the user is). */
    fun attribute(key: String): String? {
        val k = key.trim()
        if (k.startsWith("user.")) return clean(k, keepDots = true, max = 64)
        return clean(k.removePrefix("custom."), keepDots = false, max = 48)?.let { "custom.$it" }
    }

    /** `new_checkout` → `flag.new_checkout`: a feature flag, a facet on the Mobile page. */
    fun flag(name: String): String? =
        clean(name.trim().removePrefix("flag."), keepDots = false, max = 48)?.let { "flag.$it" }

    /** `checkout.submit` → `custom.checkout.submit`; `journey.step` stays. */
    fun event(name: String): String? {
        val n = name.trim()
        if (n == "journey.step") return n
        return clean(n.removePrefix("custom."), keepDots = true, max = 57)?.let { "custom.$it" }
    }

    fun eventAttributes(attributes: Map<String, Any?>): Map<String, Any?> = buildMap {
        for ((k, v) in attributes) {
            if (k in EVENT_FIELDS || k.startsWith("custom.")) put(k, v) else attribute(k)?.let { put(it, v) }
        }
    }

    /** The built address, else the manifest's; no trailing slash. */
    fun endpoint(built: String, manifest: String): String = built.trim().ifEmpty { manifest.trim() }.trimEnd('/')
}
