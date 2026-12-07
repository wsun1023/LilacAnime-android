package com.lilac.anime.android

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class EvalSecurityTest {
    @Test
    fun callIdsAreRandomHex() {
        val ids = (1..1000).map { EvalSecurity.newCallId() }
        assertEquals(1000, ids.toSet().size)
        assertTrue(ids.all { it.length == 32 && it.all { c -> c in '0'..'9' || c in 'a'..'f' } })
    }

    @Test
    fun origins() {
        assertEquals("https://a.example", EvalSecurity.originOf("https://A.example:443/x?y#z"))
        assertEquals("http://a.example:8080", EvalSecurity.originOf("http://a.example:8080/"))
        assertEquals("https://a.example", EvalSecurity.originOf("https://a.example"))
        assertNull(EvalSecurity.originOf("null"))
        assertNull(EvalSecurity.originOf("about:blank"))
        assertNull(EvalSecurity.originOf("not a url"))
    }

    @Test
    fun sameOriginComparesSchemeHostPort() {
        assertTrue(EvalSecurity.sameOrigin("https://a.example/page", "https://a.example"))
        assertFalse(EvalSecurity.sameOrigin("http://a.example/page", "https://a.example"))
        assertFalse(EvalSecurity.sameOrigin("https://a.example:8443/", "https://a.example"))
        assertFalse(EvalSecurity.sameOrigin("https://a.example.evil.test/", "https://a.example"))
        assertFalse(EvalSecurity.sameOrigin("null", "null"))
    }

    @Test
    fun framesCannotClaimAnotherOrigin() {
        val origin = "https://player.example"
        assertEquals("https://player.example/embed/1", EvalSecurity.registeredUrl("https://player.example/embed/1", origin))
        assertEquals(origin, EvalSecurity.registeredUrl("https://victim.example/", origin))
        assertEquals(origin, EvalSecurity.registeredUrl("", origin))
        assertEquals("null", EvalSecurity.registeredUrl("https://victim.example/", "null"))
    }
}
