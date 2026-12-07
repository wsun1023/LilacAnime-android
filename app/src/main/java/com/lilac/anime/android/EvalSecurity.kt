package com.lilac.anime.android

import java.net.URI
import java.security.SecureRandom
import java.util.Locale

/**
 * The checks the hidden WebView applies to its eval channel (HiddenWebViewManager): random call ids, so a frame
 * cannot guess another frame's pending eval, and origins, so a frame cannot answer or register as another site.
 * Plain JVM code, tested in app/src/test.
 */
object EvalSecurity {
    private val random = SecureRandom()

    /** A 128-bit random call id (hex). */
    fun newCallId(): String {
        val bytes = ByteArray(16)
        random.nextBytes(bytes)
        return bytes.joinToString("") { "%02x".format(it) }
    }

    /** `scheme://host[:port]` of [url], lower-cased and without a default port; null when it has none (opaque, invalid). */
    fun originOf(url: String): String? {
        val uri = try { URI(url.trim()) } catch (_: Exception) { return null }
        val scheme = uri.scheme?.lowercase(Locale.ROOT) ?: return null
        val host = uri.host?.lowercase(Locale.ROOT) ?: return null
        val port = uri.port
        val defaultPort = (scheme == "https" && port == 443) || (scheme == "http" && port == 80)
        return if (port == -1 || defaultPort) "$scheme://$host" else "$scheme://$host:$port"
    }

    /** Whether two origins (or URLs) are the same origin; false when either has none. */
    fun sameOrigin(a: String, b: String): Boolean {
        val left = originOf(a) ?: return false
        return left == originOf(b)
    }

    /**
     * The URL to record for a frame: the one it claims when that is on the origin its message came from, else the
     * origin itself (a frame cannot pose as another site's page).
     */
    fun registeredUrl(claimed: String, sourceOrigin: String): String =
        if (claimed.isNotEmpty() && sameOrigin(claimed, sourceOrigin)) claimed else sourceOrigin
}
