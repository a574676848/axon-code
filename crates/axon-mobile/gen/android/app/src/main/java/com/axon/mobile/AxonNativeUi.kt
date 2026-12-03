package com.axon.mobile

import android.app.Activity
import android.content.Context
import android.view.HapticFeedbackConstants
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
}
