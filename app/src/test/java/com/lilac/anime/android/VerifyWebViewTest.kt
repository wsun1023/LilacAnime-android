package com.lilac.anime.android

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class VerifyWebViewTest {
    @Test
    fun privateHosts() {
        for (host in listOf(null, "", "localhost", "a.localhost", "printer.local", "127.0.0.1", "10.0.0.1", "172.16.0.1", "172.31.9.9", "192.168.0.1", "169.254.1.1", "100.64.0.1", "0.0.0.0", "[::1]", "fd00::1", "fe80::1", "::ffff:127.0.0.1", "2130706433", "0x7f000001", "0177.0.0.1", "0x7f.1", "127.1", "127.0.0.1.")) {
            assertTrue("$host", VerifyWebView.isPrivateHost(host))
        }
        for (host in listOf("example.com", "challenges.cloudflare.com", "8.8.8.8", "172.32.0.1", "192.169.0.1", "2606:4700::1", "1.manga.site", "0x.site")) {
            assertFalse(host, VerifyWebView.isPrivateHost(host))
        }
    }
}
