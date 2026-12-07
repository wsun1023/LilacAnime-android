package com.lilac.anime.android

import java.security.MessageDigest
import java.security.SecureRandom

object LocalAuth {
    const val HEADER = "X-Lilac-Token"
    const val COOKIE = "lilac_auth"
    val token: String by lazy {
        ByteArray(32).also { SecureRandom().nextBytes(it) }.joinToString("") { "%02x".format(it) }
    }

    fun matches(v: String?): Boolean =
        v != null && MessageDigest.isEqual(v.toByteArray(), token.toByteArray())
}
