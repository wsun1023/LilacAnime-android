package com.lilac.anime.android

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class LocalAuthTest {
    @Test
    fun tokenIs64CharLowercaseHexAndStable() {
        val first = LocalAuth.token
        val second = LocalAuth.token
        assertEquals(64, first.length)
        assertTrue(first.matches(Regex("^[0-9a-f]{64}$")))
        assertEquals(first, second)
    }

    @Test
    fun matchesAcceptsOnlyExactToken() {
        val token = LocalAuth.token
        assertTrue(LocalAuth.matches(token))
        assertFalse(LocalAuth.matches(null))
        assertFalse(LocalAuth.matches(""))
        assertFalse(LocalAuth.matches(token.dropLast(1)))
        assertFalse(LocalAuth.matches("${token}0"))
        assertFalse(LocalAuth.matches(token.uppercase()))
    }

    @Test
    fun constantsMatchRustServerContract() {
        assertEquals("X-Lilac-Token", LocalAuth.HEADER)
        assertEquals("lilac_auth", LocalAuth.COOKIE)
    }
}
