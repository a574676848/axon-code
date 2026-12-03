package com.axon.mobile

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.provider.OpenableColumns
import android.util.Base64
import java.io.ByteArrayOutputStream
import org.json.JSONObject

object AxonShareBridge {
  private const val MAX_SHARED_BYTES = 10 * 1024 * 1024

  @Volatile
  private var pendingPayload: String? = null

  @JvmStatic
  fun record(context: Context, intent: Intent?) {
    if (intent == null || intent.action != Intent.ACTION_SEND) {
      return
    }
    val type = intent.type ?: ""
    if (type.startsWith("text/")) {
      val sharedText = intent.getStringExtra(Intent.EXTRA_TEXT)?.trim().orEmpty()
      val subject = intent.getStringExtra(Intent.EXTRA_SUBJECT)?.trim().orEmpty()
      val combined = when {
        subject.isNotEmpty() && sharedText.isNotEmpty() -> "$subject\n$sharedText"
        sharedText.isNotEmpty() -> sharedText
        else -> subject
      }
      if (combined.isNotEmpty()) {
        val obj = JSONObject()
        obj.put("kind", "text")
        obj.put("text", combined)
        synchronized(this) {
          pendingPayload = obj.toString()
        }
      }
      return
    }
    if (type.startsWith("image/")) {
      val uri = extractStreamUri(intent) ?: return
      val bytes = readBoundedBytes(context, uri) ?: return
      val name = resolveDisplayName(context, uri) ?: "shared-image.png"
      val obj = JSONObject()
      obj.put("kind", "image")
      obj.put("name", name)
      obj.put("dataBase64", Base64.encodeToString(bytes, Base64.NO_WRAP))
      synchronized(this) {
        pendingPayload = obj.toString()
      }
    }
  }

  @JvmStatic
  fun takePending(): String? {
    synchronized(this) {
      val value = pendingPayload
      pendingPayload = null
      return value
    }
  }

  private fun extractStreamUri(intent: Intent): Uri? {
    return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
      intent.getParcelableExtra(Intent.EXTRA_STREAM, Uri::class.java)
    } else {
      @Suppress("DEPRECATION")
      intent.getParcelableExtra(Intent.EXTRA_STREAM)
    }
  }

  private fun readBoundedBytes(context: Context, uri: Uri): ByteArray? {
    return try {
      context.contentResolver.openInputStream(uri)?.use { stream ->
        val out = ByteArrayOutputStream()
        val buf = ByteArray(8192)
        var total = 0
        while (true) {
          val read = stream.read(buf)
          if (read <= 0) break
          total += read
          if (total > MAX_SHARED_BYTES) {
            return null
          }
          out.write(buf, 0, read)
        }
        val raw = out.toByteArray()
        if (raw.isEmpty()) null else raw
      }
    } catch (_: Exception) {
      null
    }
  }

  private fun resolveDisplayName(context: Context, uri: Uri): String? {
    return try {
      context.contentResolver.query(
        uri,
        arrayOf(OpenableColumns.DISPLAY_NAME),
        null,
        null,
        null,
      )?.use { cursor ->
        if (cursor.moveToFirst()) {
          val col = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
          if (col >= 0) cursor.getString(col)?.trim()?.takeIf { it.isNotEmpty() } else null
        } else {
          null
        }
      }
    } catch (_: Exception) {
      null
    }
  }
}
