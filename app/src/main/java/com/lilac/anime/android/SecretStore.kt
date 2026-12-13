package com.lilac.anime.android

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import android.util.Log
import java.security.KeyStore
import java.security.SecureRandom
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * Manages a 256-bit data encryption key (DEK) wrapped by a hardware-backed Android Keystore
 * AES-256-GCM master key. The DEK is unwrapped in memory at startup and passed to the Rust
 * backend so API keys in tmdb.json and translation.json are encrypted at rest.
 */
object SecretStore {
    private const val TAG = "LilacSecretStore"
    private const val KEYSTORE_PROVIDER = "AndroidKeyStore"
    private const val MASTER_ALIAS = "lilac_api_key_master_v1"
    private const val PREFS_NAME = "lilac_secret_store"
    private const val PREF_WRAPPED_DEK = "wrapped_dek_v1"
    private const val TRANSFORMATION = "AES/GCM/NoPadding"
    private const val GCM_IV_LEN = 12
    private const val GCM_TAG_BITS = 128
    private const val DEK_LEN = 32

    @Synchronized
    fun getOrCreateKeyBase64(context: Context): String {
        return try {
            val prefs = context.applicationContext.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            val master = getOrCreateMasterKey()
            val stored = prefs.getString(PREF_WRAPPED_DEK, null)
            if (!stored.isNullOrEmpty()) {
                val unwrapped = unwrap(master, stored)
                if (unwrapped != null && unwrapped.size == DEK_LEN) {
                    return Base64.encodeToString(unwrapped, Base64.NO_WRAP)
                }
                Log.w(TAG, "Stored DEK could not be unwrapped; regenerating")
            }
            val dek = ByteArray(DEK_LEN).also { SecureRandom().nextBytes(it) }
            val wrapped = wrap(master, dek)
            if (!prefs.edit().putString(PREF_WRAPPED_DEK, wrapped).commit()) {
                Log.e(TAG, "Failed to persist wrapped DEK")
                return ""
            }
            Base64.encodeToString(dek, Base64.NO_WRAP)
        } catch (t: Throwable) {
            Log.e(TAG, "Failed to initialize SecretStore", t)
            ""
        }
    }

    private fun getOrCreateMasterKey(): SecretKey {
        val ks = KeyStore.getInstance(KEYSTORE_PROVIDER).apply { load(null) }
        val existing = ks.getEntry(MASTER_ALIAS, null) as? KeyStore.SecretKeyEntry
        if (existing != null) return existing.secretKey

        val spec = KeyGenParameterSpec.Builder(
            MASTER_ALIAS,
            KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT
        )
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setKeySize(256)
            .build()
        return KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, KEYSTORE_PROVIDER).run {
            init(spec)
            generateKey()
        }
    }

    private fun wrap(master: SecretKey, dek: ByteArray): String {
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.ENCRYPT_MODE, master)
        val iv = cipher.iv
        val ct = cipher.doFinal(dek)
        val out = ByteArray(iv.size + ct.size)
        System.arraycopy(iv, 0, out, 0, iv.size)
        System.arraycopy(ct, 0, out, iv.size, ct.size)
        return Base64.encodeToString(out, Base64.NO_WRAP)
    }

    private fun unwrap(master: SecretKey, wrappedB64: String): ByteArray? {
        return try {
            val raw = Base64.decode(wrappedB64, Base64.NO_WRAP)
            if (raw.size <= GCM_IV_LEN) return null
            val iv = raw.copyOfRange(0, GCM_IV_LEN)
            val ct = raw.copyOfRange(GCM_IV_LEN, raw.size)
            val cipher = Cipher.getInstance(TRANSFORMATION)
            cipher.init(Cipher.DECRYPT_MODE, master, GCMParameterSpec(GCM_TAG_BITS, iv))
            cipher.doFinal(ct)
        } catch (t: Throwable) {
            Log.w(TAG, "DEK unwrap failed: ${t.message}")
            null
        }
    }
}
