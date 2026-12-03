package com.axon.mobile

import android.Manifest
import android.app.Activity
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.provider.Settings
import android.view.HapticFeedbackConstants
import androidx.core.content.ContextCompat
import androidx.core.view.WindowInsetsControllerCompat

object AxonNativeUi {
  @JvmStatic
  fun setSystemBarsDark(context: Context, dark: Boolean): Boolean {
    val activity = context as? Activity ?: return false
    activity.runOnUiThread {
      val window = activity.window ?: return@runOnUiThread
      val controller = WindowInsetsControllerCompat(window, window.decorView)
      controller.isAppearanceLightStatusBars = !dark
      controller.isAppearanceLightNavigationBars = !dark
    }
    return true
  }

  @JvmStatic
  fun haptic(context: Context, kind: String): Boolean {
    val activity = context as? Activity ?: return false
    val code = when (kind) {
      "long_press" -> HapticFeedbackConstants.LONG_PRESS
      "confirm" -> HapticFeedbackConstants.VIRTUAL_KEY
      else -> HapticFeedbackConstants.KEYBOARD_TAP
    }
    activity.runOnUiThread {
      activity.window?.decorView?.performHapticFeedback(code)
    }
    return true
  }

  @JvmStatic
  fun hasMicrophonePermission(context: Context): Boolean {
    return ContextCompat.checkSelfPermission(
      context,
      Manifest.permission.RECORD_AUDIO,
    ) == PackageManager.PERMISSION_GRANTED
  }

  @JvmStatic
  fun openAppSettings(context: Context): Boolean {
    return try {
      val intent = Intent(
        Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
        Uri.fromParts("package", context.packageName, null),
      ).apply {
        addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
      }
      context.startActivity(intent)
      true
    } catch (_: Exception) {
      false
    }
  }
}
