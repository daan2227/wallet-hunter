package com.hunter.btc

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class BrainwalletTest {
    @Test fun privHexEsSha256() {
        assertEquals("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad", Brainwallet.privHex("abc"))
        assertEquals("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855", Brainwallet.privHex(""))
    }

    @Test fun encuentraFraseEnObjetivos() {
        val objetivo = "1BrainAddr"
        val claveBuena = Brainwallet.privHex("correct horse")
        val dir = Brainwallet.Direcciones { ph -> if (ph == claveBuena) setOf(objetivo, "otra") else setOf("x") }
        val h = Brainwallet.buscar(sequenceOf("a", "correct horse", "b"), setOf(objetivo), dir)
        assertEquals("correct horse", h?.frase); assertEquals(claveBuena, h?.privHex); assertEquals(objetivo, h?.direccion)
    }

    @Test fun sinObjetivosOCancelado() {
        val dir = Brainwallet.Direcciones { setOf("x") }
        assertNull(Brainwallet.buscar(sequenceOf("a"), emptySet(), dir))
        assertNull(Brainwallet.buscar(sequenceOf("a"), setOf("x"), dir, cancelado = { true }))
    }
}
