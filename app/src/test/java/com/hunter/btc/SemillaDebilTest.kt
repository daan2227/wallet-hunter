package com.hunter.btc

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class SemillaDebilTest {
    private val words: List<String> = javaClass.getResourceAsStream("/bip39-en.txt")!!
        .bufferedReader().readLines().filter { it.isNotBlank() }

    @Test fun entropiaDeMilkSadSeed0() {
        assertEquals("8c97b7d89adb8bd86c9fa562704ce40e",
            SemillaDebil.entropia(0, 16, 0).joinToString("") { "%02x".format(it) })
    }

    @Test fun mnemonicoSeed0EsMilkSad() {
        val mn = SemillaDebil.mnemonico(SemillaDebil.entropia(0, 16, 0), words)
        assertEquals("milk sad wage cup reward umbrella raven visa give list decorate broccoli", mn)
    }

    @Test fun modoTrustUsaElByteBajo() {
        val bx = SemillaDebil.entropia(1, 16, 0)
        val trust = SemillaDebil.entropia(1, 16, 1)
        assertTrue(!bx.contentEquals(trust))   // distinto byte → distinta entropía
    }

    @Test fun buscaPorDireccion() {
        val objetivo = "bc1qMILKSAD"
        val fraseBuena = SemillaDebil.mnemonico(SemillaDebil.entropia(42, 16, 0), words)
        val dir = SemillaDebil.Direcciones { f -> if (f == fraseBuena) setOf(objetivo) else setOf("otra") }
        val h = SemillaDebil.buscar(0, 100, 16, 0, words, setOf(objetivo), dir)
        assertEquals(42L, h?.seed); assertEquals(objetivo, h?.direccion)
        // cancelado → nada
        assertNull(SemillaDebil.buscar(0, 100, 16, 0, words, setOf(objetivo), dir, cancelado = { true }))
        // nBytes inválido → nada
        assertNull(SemillaDebil.buscar(0, 100, 17, 0, words, setOf(objetivo), dir))
    }
}
