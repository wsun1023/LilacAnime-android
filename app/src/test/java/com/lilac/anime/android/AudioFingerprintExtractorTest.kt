package com.lilac.anime.android

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test
import kotlin.math.abs
import kotlin.math.sin
import kotlin.math.sqrt

class AudioFingerprintExtractorTest {
    @Test
    fun computeLogMelProducesNormalizedFramesAndDistinguishesTones() {
        val sampleRate = 44100
        val seconds = 2.0
        val count = (sampleRate * seconds).toInt()
        val toneLow = FloatArray(count) { i -> (0.5 * sin(2.0 * Math.PI * 440.0 * i / sampleRate)).toFloat() }
        val toneHigh = FloatArray(count) { i -> (0.5 * sin(2.0 * Math.PI * 3520.0 * i / sampleRate)).toFloat() }

        val fpLow = AudioFingerprintExtractor.computeLogMel(toneLow, sampleRate)
        val fpLowCopy = AudioFingerprintExtractor.computeLogMel(toneLow, sampleRate)
        val fpHigh = AudioFingerprintExtractor.computeLogMel(toneHigh, sampleRate)

        assertNotNull(fpLow)
        assertNotNull(fpLowCopy)
        assertNotNull(fpHigh)
        val bins = AudioFingerprintExtractor.FINGERPRINT_BINS
        assertEquals(0, fpLow!!.size % bins)
        val frames = fpLow.size / bins
        assertTrue("expected ~20 frames, got $frames", frames in 18..22)

        // Each frame should be zero-mean and ~unit variance.
        var mean = 0.0
        for (b in 0 until bins) mean += fpLow[b]
        mean /= bins
        assertTrue("frame mean should be ~0, was $mean", abs(mean) < 1e-4)

        val sameSim = frameCosine(fpLow, 5, fpLowCopy!!, 5, bins)
        val diffSim = frameCosine(fpLow, 5, fpHigh!!, 5, bins)
        assertTrue("identical tone cosine=$sameSim", sameSim > 0.999)
        assertTrue("distinct tones should have lower similarity: same=$sameSim diff=$diffSim", diffSim < 0.7)
    }

    private fun frameCosine(a: FloatArray, af: Int, b: FloatArray, bf: Int, bins: Int): Double {
        var dot = 0.0
        var aa = 0.0
        var bb = 0.0
        for (k in 0 until bins) {
            val x = a[af * bins + k].toDouble()
            val y = b[bf * bins + k].toDouble()
            dot += x * y
            aa += x * x
            bb += y * y
        }
        return dot / sqrt(aa * bb)
    }
}
