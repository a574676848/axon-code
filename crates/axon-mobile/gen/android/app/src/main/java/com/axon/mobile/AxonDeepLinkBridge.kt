package com.axon.mobile

object AxonDeepLinkBridge {
  @Volatile
  private var pendingUri: String? = null

  @JvmStatic
  fun record(uri: String?) {
    if (uri != null && uri.trim().startsWith("axon://")) {
      pendingUri = uri.trim()
    }
  }

  @JvmStatic
  @Synchronized
  fun takePending(): String? {
    val current = pendingUri
    pendingUri = null
    return current
  }
}
