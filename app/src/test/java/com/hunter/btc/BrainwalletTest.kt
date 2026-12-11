package com.hunter.btc

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class BrainwalletTest {
    @Test fun privHexEsSha256() {
        assertEquals("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad", Brainwallet.privHex("abc"))
        assertEquals("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855", Brainwallet.privHex(""))
    }

    @Test fun esquemasDeHash() {
        assertEquals("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad", Brainwallet.privHex("abc", Brainwallet.Esquema.SHA256))
        assertEquals("4f8b42c22dd3729b519ba6f68d2da7cc5b2d606d05daed5ad5128cc03e6c6358", Brainwallet.privHex("abc", Brainwallet.Esquema.SHA256D))
        assertEquals("cec87e29358dac43139184e301142407309ac83301c7390834aa2f9cf245b695", Brainwallet.privHex("abc", Brainwallet.Esquema.SHA256_X16))
    }

    @Test fun buscaPorEsquemaDoble() {
        val objetivo = "1DoubleHash"
        val claveD = Brainwallet.privHex("hunter2", Brainwallet.Esquema.SHA256D)
        val dir = Brainwallet.Direcciones { ph -> if (ph == claveD) setOf(objetivo) else setOf("x") }
        val h = Brainwallet.buscar(sequenceOf("a", "hunter2"), setOf(objetivo), dir)
        assertEquals("hunter2", h?.frase); assertEquals(Brainwallet.Esquema.SHA256D, h?.esquema)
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
