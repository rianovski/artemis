package com.example.artemis.mobile

import java.security.SecureRandom

/**
 * One session per visit: a new one after 15 minutes without activity or 4
 * hours in all (Datadog's rule), so a tablet left on the counter all day does
 * not become one endless session.
 */
internal class Session(
    @Volatile var sampleRate: Float,
    @Volatile var replayRate: Float,
    private val clock: () -> Long = System::currentTimeMillis,
    private val onNew: (Session) -> Unit = {},
) {
    @Volatile var id: String = ""
        private set
    @Volatile var startedAt: Long = 0
        private set
    @Volatile var sampled: Boolean = false
        private set
    @Volatile var replaySampled: Boolean = false
        private set
    @Volatile private var lastActivity: Long = 0

    /** Called for every event; returns the session it belongs to. */
    @Synchronized
    fun touch(): String {
        val now = clock()
        if (id.isEmpty() || now - lastActivity > INACTIVITY_MS || now - startedAt > MAX_MS) {
            renew(now)
        }
        lastActivity = now
        return id
    }

    @Synchronized
    fun renew(now: Long = clock()) {
        id = newId()
        startedAt = now
        lastActivity = now
        sampled = random.nextFloat() * 100f < sampleRate
        replaySampled = sampled && random.nextFloat() * 100f < replayRate
        onNew(this)
    }

    companion object {
        const val INACTIVITY_MS = 15 * 60 * 1000L
        const val MAX_MS = 4 * 60 * 60 * 1000L
        private val random = SecureRandom()

        fun newId(): String {
            val b = ByteArray(16)
            random.nextBytes(b)
            return b.joinToString("") { "%02x".format(it) }
        }
    }
}
