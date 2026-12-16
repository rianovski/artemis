package com.example.artemis.mobile

/** Keeps personal data out of everything the SDK sends. Pure functions, unit-tested. */
internal object Redact {
    private val email = Regex("[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\\.[A-Za-z]{2,}")
    private val phone = Regex("(?<![\\w])(\\+?62|0)8[0-9]{7,12}(?![\\w])")
    private val secret = Regex(
        "(?i)(bearer\\s+|authorization[=: ]+|password[=: ]+|passwd[=: ]+|token[=: ]+|secret[=: ]+|api[_-]?key[=: ]+)[^\\s,;\"']+",
    )
    private val jwt = Regex("eyJ[A-Za-z0-9_-]{8,}\\.[A-Za-z0-9_-]{8,}\\.[A-Za-z0-9_-]{8,}")
    private val longNumber = Regex("(?<![\\w])[0-9]{10,}(?![\\w])")
    private val uuid = Regex("^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$")
    private val hexId = Regex("^[0-9a-fA-F]{16,}$")
    private val numeric = Regex("^[0-9]+$")
    private val mixedId = Regex("^(?=.*[0-9])[A-Za-z0-9_-]{12,}$")

    /** A message or stack line with credentials, emails, phone numbers and long numbers replaced. */
    fun text(s: String?, max: Int = 1024): String {
        if (s.isNullOrEmpty()) return ""
        val out = s
            .replace(jwt, "[jwt]")
            .replace(secret) { it.groupValues[1] + "[redacted]" }
            .replace(email, "[email]")
            .replace(phone, "[phone]")
            .replace(longNumber, "[number]")
        return cut(out, max)
    }

    /**
     * A URL's route template: no scheme, host, query or fragment, and path
     * segments that are identifiers become `{id}` so requests group.
     */
    fun route(url: String): String {
        var rest = url
        val scheme = rest.indexOf("://")
        if (scheme >= 0) {
            val slash = rest.indexOf('/', scheme + 3)
            rest = if (slash >= 0) rest.substring(slash) else "/"
        }
        rest = rest.substringBefore('?').substringBefore('#')
        if (rest.isEmpty()) return "/"
        return rest.split('/').joinToString("/") { seg ->
            when {
                seg.isEmpty() -> seg
                numeric.matches(seg) || uuid.matches(seg) || hexId.matches(seg) ||
                    mixedId.matches(seg) || seg.contains('@') -> "{id}"
                else -> seg
            }
        }
    }

    fun cut(s: String, max: Int): String {
        if (s.length <= max) return s
        var end = max
        if (Character.isHighSurrogate(s[end - 1])) end--
        return s.substring(0, end)
    }

    /** A stable, non-reversible user id: SHA-256 of the input, 16 hex characters. */
    fun hashId(raw: String): String {
        if (raw.isBlank()) return ""
        val digest = java.security.MessageDigest.getInstance("SHA-256")
            .digest(raw.trim().lowercase().toByteArray())
        return digest.take(8).joinToString("") { "%02x".format(it) }
    }
}
