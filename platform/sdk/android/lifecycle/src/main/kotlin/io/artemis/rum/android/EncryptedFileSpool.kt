package io.artemis.rum.android

import android.app.Application
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.AtomicFile
import io.artemis.rum.RumSpool
import java.io.ByteArrayOutputStream
import java.io.File
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/** AES-GCM Android Keystore spool in noBackupFilesDir. One instance/name per SDK/project/account scope.
 * No plaintext spool or exportable key is written. Hardware backing depends on the device.
 */
class EncryptedFileSpool(app: Application, name: String, private val maxBytes: Int = 1024 * 1024) : RumSpool {
    init { require(name.matches(Regex("[A-Za-z0-9_-]{1,64}"))); require(maxBytes in 1024..22 * 1024 * 1024) }
    private val file by lazy { AtomicFile(File(app.noBackupFilesDir, "artemis-rum-$name.bin")) }
    private val alias = "${app.packageName}.artemis.rum.$name.v1"
    private fun keystore() = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
    private fun key(create: Boolean): SecretKey? {
        (keystore().getKey(alias, null) as? SecretKey)?.let { return it }
        if (!create) return null
        return KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore").apply {
            init(KeyGenParameterSpec.Builder(alias, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM).setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setRandomizedEncryptionRequired(true).setKeySize(256).build())
        }.generateKey()
    }
    @Synchronized override fun load(maxBytes: Int): ByteArray? {
        val bound = minOf(maxBytes, this.maxBytes)
        if (!file.baseFile.exists()) return null
        return try {
            val bytes = file.openRead().use { input ->
                val out = ByteArrayOutputStream(); val chunk = ByteArray(8192)
                while (true) { val count = input.read(chunk); if (count < 0) break; require(out.size() + count <= bound + 29); out.write(chunk, 0, count) }
                out.toByteArray()
            }
            require(bytes.size >= 29 && bytes[0] == 1.toByte())
            val key = requireNotNull(key(false))
            Cipher.getInstance("AES/GCM/NoPadding").apply {
                init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(128, bytes.copyOfRange(1, 13)))
                updateAAD(alias.toByteArray())
            }.doFinal(bytes.copyOfRange(13, bytes.size)).also { require(it.size <= bound) }
        } catch (_: Exception) { clear(); null }
    }
    @Synchronized override fun write(bytes: ByteArray) {
        require(bytes.size <= maxBytes)
        val cipher = Cipher.getInstance("AES/GCM/NoPadding").apply { init(Cipher.ENCRYPT_MODE, requireNotNull(key(true))); updateAAD(alias.toByteArray()) }
        val encoded = byteArrayOf(1) + cipher.iv + cipher.doFinal(bytes)
        require(cipher.iv.size == 12)
        val output = file.startWrite()
        try {
            android.system.Os.fchmod(output.fd, 0b110000000) // 0600 on the AtomicFile staging inode.
            output.write(encoded); file.finishWrite(output)
        } catch (error: Exception) { file.failWrite(output); throw error }
    }
    @Synchronized override fun clear() { file.delete(); keystore().deleteEntry(alias) }
}
