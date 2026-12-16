package io.artemis.rum

/** Private app storage only. Bound reads, commit atomically, and encrypt at rest.
 * The SDK serializes every load/write/clear on its worker. Never call directly while attached.
 * One owner per spool; await setConsentAsync(false)/resetSessionAsync/closeAsync before transfer.
 */
interface RumSpool {
    fun load(maxBytes: Int): ByteArray?
    fun write(bytes: ByteArray)
    fun clear()
}
