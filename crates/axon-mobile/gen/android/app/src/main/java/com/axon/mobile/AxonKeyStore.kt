package com.axon.mobile

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import java.nio.charset.StandardCharsets
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

object AxonKeyStore {
  private const val PROVIDER = "AndroidKeyStore"
  private const val KEY_ALIAS = "com.axon.mobile.secrets.v1"
  private const val PREFS_NAME = "axon_mobile_keystore_v1"
  private const val TRANSFORMATION = "AES/GCM/NoPadding"
  private const val IV_BYTES = 12
  private const val TAG_BITS = 128

  @Synchronized
  private fun getOrCreateKey(): SecretKey {
    val ks = KeyStore.getInstance(PROVIDER).apply { load(null) }
    val existing = ks.getKey(KEY_ALIAS, null) as? SecretKey
    if (existing != null) {
      return existing
    }
    val keyGenerator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, PROVIDER)
    val spec = KeyGenParameterSpec.Builder(
      KEY_ALIAS,
      KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT
    )
      .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
      .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
      .setKeySize(256)
      .build()
    keyGenerator.init(spec)
    return keyGenerator.generateKey()
  }

  @JvmStatic
  fun isAvailable(context: Context): Boolean {
    return try {
      getOrCreateKey()
      context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
      true
    } catch (_: Throwable) {
      false
    }
  }

  @JvmStatic
  fun store(context: Context, keyId: String, secret: String): Boolean {
    return try {
      val key = getOrCreateKey()
      val cipher = Cipher.getInstance(TRANSFORMATION)
      cipher.init(Cipher.ENCRYPT_MODE, key)
      val iv = cipher.iv
      val cipherBytes = cipher.doFinal(secret.toByteArray(StandardCharsets.UTF_8))
      val packed = ByteArray(iv.size + cipherBytes.size)
      System.arraycopy(iv, 0, packed, 0, iv.size)
      System.arraycopy(cipherBytes, 0, packed, iv.size, cipherBytes.size)
      val encoded = Base64.encodeToString(packed, Base64.NO_WRAP)
      val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
      prefs.edit().putString(keyId, encoded).apply()
      true
    } catch (_: Throwable) {
      false
    }
  }

  @JvmStatic
  fun load(context: Context, keyId: String): String? {
    return try {
      val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
      val encoded = prefs.getString(keyId, null) ?: return null
      val packed = Base64.decode(encoded, Base64.NO_WRAP)
      if (packed.size <= IV_BYTES) {
        return null
      }
      val iv = packed.copyOfRange(0, IV_BYTES)
      val cipherBytes = packed.copyOfRange(IV_BYTES, packed.size)
      val key = getOrCreateKey()
      val cipher = Cipher.getInstance(TRANSFORMATION)
      cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(TAG_BITS, iv))
      val plain = cipher.doFinal(cipherBytes)
      String(plain, StandardCharsets.UTF_8)
    } catch (_: Throwable) {
      null
    }
  }

  @JvmStatic
  fun delete(context: Context, keyId: String): Boolean {
    return try {
      val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
      prefs.edit().remove(keyId).apply()
      true
    } catch (_: Throwable) {
      false
    }
  }
}
