package app.vela.android.security

import android.content.Context
import android.content.SharedPreferences
import android.os.Build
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
 * Hardware-backed Biometric Credential Vault for Mac Lock-Screen RFB & Windows unlock.
 *
 * Security invariants:
 * - Zero plaintext passwords are ever persisted to SharedPreferences, disk, or logs.
 * - Each host gets a dedicated non-exportable 256-bit AES-GCM key inside `AndroidKeyStore`
 *   gated on per-operation strong biometric auth (API 30+ `AUTH_BIOMETRIC_STRONG` timeout=0;
 *   API 29 `setUserAuthenticationValidityDurationSeconds(-1)`).
 * - Sensitive `ByteArray` and `CharArray` buffers are zero-wiped immediately in `finally` blocks.
 * - Supports seamless host-key migration (`lan:<ip>` / `remote:<ip>` -> pinned 64-hex fingerprint)
 *   on TOFU pinning without losing the existing hardware-backed encrypted credential.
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
    private const val KEYSTORE_ALIAS_PREFIX = "ks_alias_"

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
     * Resolves the active KeyStore alias for [hostKey], honoring any TOFU migration pointer.
     */
    internal fun resolveKeyStoreAlias(prefs: SharedPreferences, hostKey: String): String {
        val logicalAlias = keyAliasForHost(hostKey)
        return prefs.getString("$KEYSTORE_ALIAS_PREFIX$logicalAlias", null)
            ?.takeIf { it.isNotBlank() }
            ?: logicalAlias
    }

    /**
     * Migrates a saved encrypted credential & KeyStore alias pointer when TOFU pins a fingerprint
     * (e.g. `lan:192.168.1.10` -> `<64-hex-fp>`) without requiring biometric decryption during connect.
     */
    fun migrateHostKey(context: Context, oldHostKey: String, newHostKey: String): Boolean =
        migrateHostKey(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE), oldHostKey, newHostKey)

    internal fun migrateHostKey(
        prefs: SharedPreferences,
        oldHostKey: String,
        newHostKey: String
    ): Boolean {
        val oldLogical = keyAliasForHost(oldHostKey)
        val newLogical = keyAliasForHost(newHostKey)
        if (oldLogical == newLogical) return false

        // Do not overwrite an already-saved credential under the new pinned fingerprint.
        if (!prefs.getString("$BLOB_PREFIX$newLogical", null).isNullOrBlank()) {
            return false
        }
        val oldBlob = prefs.getString("$BLOB_PREFIX$oldLogical", null)
        if (oldBlob.isNullOrBlank()) return false

        val oldUser = prefs.getString("$USER_PREFIX$oldLogical", null)
        val effectiveKsAlias = resolveKeyStoreAlias(prefs, oldHostKey)
        prefs.edit().apply {
            putString("$BLOB_PREFIX$newLogical", oldBlob)
            if (oldUser != null) {
                putString("$USER_PREFIX$newLogical", oldUser)
            }
            putString("$KEYSTORE_ALIAS_PREFIX$newLogical", effectiveKsAlias)
            remove("$BLOB_PREFIX$oldLogical")
            remove("$USER_PREFIX$oldLogical")
            remove("$KEYSTORE_ALIAS_PREFIX$oldLogical")
            apply()
        }
        return true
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
        val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
        val logicalAlias = keyAliasForHost(hostKey)
        val encoded = prefs.getString("$BLOB_PREFIX$logicalAlias", null)
        if (encoded.isNullOrBlank()) return false
        val ksAlias = resolveKeyStoreAlias(prefs, hostKey)
        val hasKey = try {
            loadKeyStore().containsAlias(ksAlias)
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
     * `AndroidKeyStore` key requiring per-use strong biometric authentication.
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
     */
    fun createDecryptCipher(context: Context, hostKey: String): Cipher? {
        val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
        val logicalAlias = keyAliasForHost(hostKey)
        val encoded = prefs.getString("$BLOB_PREFIX$logicalAlias", null) ?: return null
        val envelope = decodeEnvelope(encoded)
        if (envelope == null) {
            clearCredential(context, hostKey)
            return null
        }
        val ksAlias = resolveKeyStoreAlias(prefs, hostKey)
        return try {
            val ks = loadKeyStore()
            val key = ks.getKey(ksAlias, null) as? SecretKey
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
        val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
        val logicalAlias = keyAliasForHost(hostKey)
        val previousMigratedAlias = prefs.getString("$KEYSTORE_ALIAS_PREFIX$logicalAlias", null)
        val plainBytes = charsToUtf8Bytes(passwordChars)
        var ciphertext: ByteArray? = null
        var iv: ByteArray? = null
        try {
            ciphertext = authenticatedCipher.doFinal(plainBytes)
            iv = authenticatedCipher.iv
            val encoded = encodeEnvelope(iv, ciphertext)
            prefs.edit()
                .putString("$BLOB_PREFIX$logicalAlias", encoded)
                .putString("$USER_PREFIX$logicalAlias", username.trim())
                .remove("$KEYSTORE_ALIAS_PREFIX$logicalAlias")
                .apply()
            if (!previousMigratedAlias.isNullOrBlank() && previousMigratedAlias != logicalAlias) {
                deleteKeyStoreAlias(previousMigratedAlias)
            }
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
        val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
        val logicalAlias = keyAliasForHost(hostKey)
        val ksAlias = resolveKeyStoreAlias(prefs, hostKey)
        prefs.edit()
            .remove("$BLOB_PREFIX$logicalAlias")
            .remove("$USER_PREFIX$logicalAlias")
            .remove("$KEYSTORE_ALIAS_PREFIX$logicalAlias")
            .apply()
        deleteKeyStoreAlias(logicalAlias)
        if (ksAlias != logicalAlias) {
            deleteKeyStoreAlias(ksAlias)
        }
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
        val builder = KeyGenParameterSpec.Builder(
            alias,
            KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT
        )
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setKeySize(256)
            .setUserAuthenticationRequired(true)
            .setInvalidatedByBiometricEnrollment(true)

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            builder.setUserAuthenticationParameters(0, KeyProperties.AUTH_BIOMETRIC_STRONG)
        } else {
            @Suppress("DEPRECATION")
            builder.setUserAuthenticationValidityDurationSeconds(-1)
        }

        keyGenerator.init(builder.build())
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
