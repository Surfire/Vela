package app.vela.android.security

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyPermanentlyInvalidatedException
import android.security.keystore.KeyProperties
import androidx.biometric.BiometricManager
import java.nio.ByteBuffer
import java.nio.CharBuffer
import java.nio.charset.StandardCharsets
import java.security.KeyStore
import java.security.MessageDigest
import java.security.UnrecoverableKeyException
import java.util.Arrays
import java.util.Base64
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * Hardware-backed Biometric Credential Vault for Mac Lock-Screen RFB unlock.
 *
 * Security invariants:
 * - Zero plaintext passwords are ever persisted to SharedPreferences, disk, or logs.
 * - Each Mac host gets a dedicated non-exportable 256-bit AES-GCM key inside `AndroidKeyStore`
 *   gated on `AUTH_BIOMETRIC_STRONG` with per-operation authentication (`timeout = 0`).
 * - Sensitive `ByteArray` and `CharArray` buffers are zero-wiped immediately in `finally` blocks.
 */
object VelaCredentialVault {
    private const val KEYSTORE_PROVIDER = "AndroidKeyStore"
    private const val PREFS_NAME = "vela_credential_vault"
    private const val TRANSFORMATION = "AES/GCM/NoPadding"
    private const val GCM_TAG_BITS = 128
    private const val GCM_IV_LEN = 12
    private const val ENVELOPE_VERSION = "v1"
    private const val KEY_ALIAS_PREFIX = "vela_rfb_vault_"
    private const val BLOB_PREFIX = "blob_"
    private const val USER_PREFIX = "user_"

    data class EncryptedEnvelope(
        val iv: ByteArray,
        val ciphertext: ByteArray
    ) {
        override fun equals(other: Any?): Boolean {
            if (this === other) return true
            if (other !is EncryptedEnvelope) return false
            return iv.contentEquals(other.iv) && ciphertext.contentEquals(other.ciphertext)
        }

        override fun hashCode(): Int {
            var result = iv.contentHashCode()
            result = 31 * result + ciphertext.contentHashCode()
            return result
        }
    }

    /**
     * Resolves a stable per-host vault identifier shared between Home and Session screens.
     * Prefers the pinned TLS certificate fingerprint when present.
     */
    fun resolveHostKey(
        fingerprint: String,
        lanIp: String,
        remoteIp: String,
        hostName: String
    ): String {
        val cleanFp = fingerprint.trim().lowercase()
        if (cleanFp.isNotEmpty()) return cleanFp
        val cleanLan = lanIp.trim().lowercase()
        if (cleanLan.isNotEmpty()) return "lan:$cleanLan"
        val cleanRemote = remoteIp.trim().lowercase()
        if (cleanRemote.isNotEmpty()) return "remote:$cleanRemote"
        return "host:${hostName.trim().lowercase().ifEmpty { "default" }}"
    }

    /**
     * Pure JVM-testable deterministic AndroidKeyStore alias derived from normalized host key.
     */
    fun keyAliasForHost(hostFingerprintOrKey: String): String {
        val normalized = hostFingerprintOrKey.trim().lowercase().ifEmpty { "default" }
        val digest = MessageDigest.getInstance("SHA-256")
            .digest(normalized.toByteArray(StandardCharsets.UTF_8))
        val sb = StringBuilder(KEY_ALIAS_PREFIX.length + 24)
        sb.append(KEY_ALIAS_PREFIX)
        for (i in 0 until 12) {
            val b = digest[i].toInt() and 0xFF
            sb.append(HEX_CHARS[b ushr 4])
            sb.append(HEX_CHARS[b and 0x0F])
        }
        return sb.toString()
    }

    /**
     * Pure JVM-testable Base64 envelope serializer (`v1:<iv_b64>:<ciphertext_b64>`).
     */
    fun encodeEnvelope(iv: ByteArray, ciphertext: ByteArray): String {
        require(iv.isNotEmpty()) { "IV must not be empty" }
        require(ciphertext.isNotEmpty()) { "Ciphertext must not be empty" }
        val encoder = Base64.getEncoder()
        return "$ENVELOPE_VERSION:${encoder.encodeToString(iv)}:${encoder.encodeToString(ciphertext)}"
    }

    /**
     * Pure JVM-testable Base64 envelope deserializer. Returns null on malformed data.
     */
    fun decodeEnvelope(encoded: String): EncryptedEnvelope? {
        val parts = encoded.trim().split(':')
        if (parts.size != 3 || parts[0] != ENVELOPE_VERSION) return null
        return try {
            val decoder = Base64.getDecoder()
            val iv = decoder.decode(parts[1])
            val ct = decoder.decode(parts[2])
            if (iv.size != GCM_IV_LEN || ct.size < GCM_TAG_BITS / 8) {
                wipeBytes(iv)
                wipeBytes(ct)
                null
            } else {
                EncryptedEnvelope(iv = iv, ciphertext = ct)
            }
        } catch (_: IllegalArgumentException) {
            null
        }
    }

    fun wipeChars(chars: CharArray?) {
        if (chars != null) {
            Arrays.fill(chars, '\u0000')
        }
    }

    fun wipeBytes(bytes: ByteArray?) {
        if (bytes != null) {
            Arrays.fill(bytes, 0.toByte())
        }
    }

    /**
     * Converts a password [CharArray] directly to UTF-8 bytes without creating an immutable [String].
     */
    fun charsToUtf8Bytes(chars: CharArray): ByteArray {
        val charBuf = CharBuffer.wrap(chars)
        val byteBuf: ByteBuffer = StandardCharsets.UTF_8.encode(charBuf)
        val out = ByteArray(byteBuf.remaining())
        return try {
            byteBuf.get(out)
            out
        } finally {
            if (byteBuf.hasArray()) {
                wipeBytes(byteBuf.array())
            }
        }
    }

    /**
     * Converts decrypted UTF-8 bytes directly to a [CharArray] without creating an immutable [String].
     */
    fun utf8BytesToChars(bytes: ByteArray): CharArray {
        val byteBuf = ByteBuffer.wrap(bytes)
        val charBuf: CharBuffer = StandardCharsets.UTF_8.decode(byteBuf)
        val out = CharArray(charBuf.remaining())
        return try {
            charBuf.get(out)
            out
        } finally {
            if (charBuf.hasArray()) {
                wipeChars(charBuf.array())
            }
        }
    }

    fun canUseStrongBiometric(context: Context): Boolean {
        return try {
            BiometricManager.from(context)
                .canAuthenticate(BiometricManager.Authenticators.BIOMETRIC_STRONG) ==
                BiometricManager.BIOMETRIC_SUCCESS
        } catch (_: Throwable) {
            false
        }
    }

    fun hasSavedCredential(context: Context, hostKey: String): Boolean {
        val alias = keyAliasForHost(hostKey)
        val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
        val encoded = prefs.getString("$BLOB_PREFIX$alias", null)
        if (encoded.isNullOrBlank()) return false
        val hasKey = try {
            loadKeyStore().containsAlias(alias)
        } catch (_: Throwable) {
            false
        }
        if (!hasKey) {
            clearCredential(context, hostKey)
            return false
        }
        return true
    }

    fun getSavedUsername(context: Context, hostKey: String): String? {
        val alias = keyAliasForHost(hostKey)
        val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
        return prefs.getString("$USER_PREFIX$alias", null)?.takeIf { it.isNotBlank() }
    }

    /**
     * Prepares an `AES/GCM/NoPadding` encryption [Cipher] backed by a per-host hardware
     * `AndroidKeyStore` key requiring `AUTH_BIOMETRIC_STRONG` per use.
     */
    fun createEncryptCipher(hostKey: String): Cipher {
        val alias = keyAliasForHost(hostKey)
        val key = getOrCreateSecretKey(alias)
        val cipher = Cipher.getInstance(TRANSFORMATION)
        return try {
            cipher.init(Cipher.ENCRYPT_MODE, key)
            cipher
        } catch (_: KeyPermanentlyInvalidatedException) {
            deleteKeyStoreAlias(alias)
            val freshKey = generateSecretKey(alias)
            val retryCipher = Cipher.getInstance(TRANSFORMATION)
            retryCipher.init(Cipher.ENCRYPT_MODE, freshKey)
            retryCipher
        }
    }

    /**
     * Prepares a decryption [Cipher] for the host's saved encrypted envelope.
     * Clears stale data and returns `null` if the key was permanently invalidated
     * (e.g. new fingerprint enrolled) or missing.
     */
    fun createDecryptCipher(context: Context, hostKey: String): Cipher? {
        val alias = keyAliasForHost(hostKey)
        val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
        val encoded = prefs.getString("$BLOB_PREFIX$alias", null) ?: return null
        val envelope = decodeEnvelope(encoded)
        if (envelope == null) {
            clearCredential(context, hostKey)
            return null
        }
        return try {
            val ks = loadKeyStore()
            val key = ks.getKey(alias, null) as? SecretKey
            if (key == null) {
                clearCredential(context, hostKey)
                return null
            }
            val cipher = Cipher.getInstance(TRANSFORMATION)
            cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(GCM_TAG_BITS, envelope.iv))
            cipher
        } catch (_: KeyPermanentlyInvalidatedException) {
            clearCredential(context, hostKey)
            null
        } catch (_: UnrecoverableKeyException) {
            clearCredential(context, hostKey)
            null
        } catch (_: Throwable) {
            clearCredential(context, hostKey)
            null
        } finally {
            wipeBytes(envelope.iv)
            wipeBytes(envelope.ciphertext)
        }
    }

    /**
     * Encrypts [passwordChars] with the BiometricPrompt-authenticated [authenticatedCipher]
     * and persists ONLY the authenticated ciphertext envelope (+ username).
     */
    fun persistEncryptedCredential(
        context: Context,
        hostKey: String,
        username: String,
        passwordChars: CharArray,
        authenticatedCipher: Cipher
    ) {
        val alias = keyAliasForHost(hostKey)
        val plainBytes = charsToUtf8Bytes(passwordChars)
        var ciphertext: ByteArray? = null
        var iv: ByteArray? = null
        try {
            ciphertext = authenticatedCipher.doFinal(plainBytes)
            iv = authenticatedCipher.iv
            val encoded = encodeEnvelope(iv, ciphertext)
            context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
                .edit()
                .putString("$BLOB_PREFIX$alias", encoded)
                .putString("$USER_PREFIX$alias", username.trim())
                .apply()
        } finally {
            wipeBytes(plainBytes)
            wipeBytes(ciphertext)
            wipeBytes(iv)
        }
    }

    /**
     * Decrypts the host's stored password into an ephemeral [CharArray] using the
     * BiometricPrompt-authenticated [authenticatedCipher]. Caller MUST wipe the returned
     * [CharArray] immediately after use via [wipeChars].
     */
    fun decryptPassword(
        context: Context,
        hostKey: String,
        authenticatedCipher: Cipher
    ): CharArray? {
        val alias = keyAliasForHost(hostKey)
        val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
        val encoded = prefs.getString("$BLOB_PREFIX$alias", null) ?: return null
        val envelope = decodeEnvelope(encoded)
        if (envelope == null) {
            clearCredential(context, hostKey)
            return null
        }
        var plainBytes: ByteArray? = null
        return try {
            plainBytes = authenticatedCipher.doFinal(envelope.ciphertext)
            utf8BytesToChars(plainBytes)
        } catch (_: Throwable) {
            clearCredential(context, hostKey)
            null
        } finally {
            wipeBytes(plainBytes)
            wipeBytes(envelope.iv)
            wipeBytes(envelope.ciphertext)
        }
    }

    fun clearCredential(context: Context, hostKey: String) {
        val alias = keyAliasForHost(hostKey)
        context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            .edit()
            .remove("$BLOB_PREFIX$alias")
            .remove("$USER_PREFIX$alias")
            .apply()
        deleteKeyStoreAlias(alias)
    }

    private fun loadKeyStore(): KeyStore {
        return KeyStore.getInstance(KEYSTORE_PROVIDER).apply { load(null) }
    }

    private fun getOrCreateSecretKey(alias: String): SecretKey {
        val ks = loadKeyStore()
        val existing = try {
            ks.getKey(alias, null) as? SecretKey
        } catch (_: Throwable) {
            null
        }
        return existing ?: generateSecretKey(alias)
    }

    private fun generateSecretKey(alias: String): SecretKey {
        val keyGenerator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, KEYSTORE_PROVIDER)
        val spec = KeyGenParameterSpec.Builder(
            alias,
            KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT
        )
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setKeySize(256)
            .setUserAuthenticationRequired(true)
            .setUserAuthenticationParameters(0, KeyProperties.AUTH_BIOMETRIC_STRONG)
            .setInvalidatedByBiometricEnrollment(true)
            .build()
        keyGenerator.init(spec)
        return keyGenerator.generateKey()
    }

    private fun deleteKeyStoreAlias(alias: String) {
        try {
            val ks = loadKeyStore()
            if (ks.containsAlias(alias)) {
                ks.deleteEntry(alias)
            }
        } catch (_: Throwable) {
        }
    }

    private val HEX_CHARS = charArrayOf(
        '0', '1', '2', '3', '4', '5', '6', '7',
        '8', '9', 'a', 'b', 'c', 'd', 'e', 'f'
    )
}
