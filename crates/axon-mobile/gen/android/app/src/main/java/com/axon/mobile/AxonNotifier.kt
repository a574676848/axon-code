package com.axon.mobile

import android.Manifest
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat

object AxonNotifier {
  private const val CHANNEL_COMPLETED = "axon_turn_completed"
  private const val CHANNEL_QUESTION = "axon_question_pending"

  /** 系统是否允许本应用发通知；Android 13 以下无需运行时授权。 */
  @JvmStatic
  fun hasPermission(context: Context): Boolean {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) {
      return true
    }
    return ContextCompat.checkSelfPermission(
      context,
      Manifest.permission.POST_NOTIFICATIONS
    ) == PackageManager.PERMISSION_GRANTED
  }

  private fun ensureChannels(context: Context) {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) {
      return
    }
    val manager = context.getSystemService(Context.NOTIFICATION_SERVICE) as? NotificationManager
      ?: return
    val completed = NotificationChannel(
      CHANNEL_COMPLETED,
      "回复完成",
      NotificationManager.IMPORTANCE_DEFAULT
    ).apply {
      description = "后台会话完成或中断时的结果提醒"
    }
    val question = NotificationChannel(
      CHANNEL_QUESTION,
      "等待确认",
      NotificationManager.IMPORTANCE_HIGH
    ).apply {
      description = "模型提问需要补充作答时的提醒"
    }
    manager.createNotificationChannels(listOf(completed, question))
  }

  @JvmStatic
  fun show(
    context: Context,
    channelId: String,
    notificationId: Int,
    title: String,
    body: String,
    deepLinkUri: String?
  ): Boolean {
    return try {
      if (!hasPermission(context)) {
        return false
      }
      ensureChannels(context)

      val launchIntent = Intent(context, MainActivity::class.java).apply {
        flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
        if (!deepLinkUri.isNullOrBlank()) {
          action = Intent.ACTION_VIEW
          data = Uri.parse(deepLinkUri)
        }
      }
      val pendingFlags = PendingIntent.FLAG_UPDATE_CURRENT or
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) PendingIntent.FLAG_IMMUTABLE else 0
      val pendingIntent = PendingIntent.getActivity(
        context,
        notificationId,
        launchIntent,
        pendingFlags
      )

      val resolvedChannel = if (channelId == CHANNEL_QUESTION) CHANNEL_QUESTION else CHANNEL_COMPLETED
      val builder = NotificationCompat.Builder(context, resolvedChannel)
        .setSmallIcon(R.drawable.ic_stat_axon)
        .setColor(0xFF2F6F5E.toInt())
        .setContentTitle(title)
        .setContentText(body)
        .setStyle(NotificationCompat.BigTextStyle().bigText(body))
        .setAutoCancel(true)
        .setContentIntent(pendingIntent)

      NotificationManagerCompat.from(context).notify(notificationId, builder.build())
      true
    } catch (_: Throwable) {
      false
    }
  }
}
