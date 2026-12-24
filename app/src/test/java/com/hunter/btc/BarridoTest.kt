package com.hunter.btc

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

/** El importe que se firma al barrer sale de la transacción anterior comprobada con su hash, no del servidor. */
class BarridoTest {
    private val spk = Descriptor.bytes("76a914" + "11".repeat(20) + "88ac")
    private val otro = Descriptor.bytes("76a914" + "22".repeat(20) + "88ac")
    private fun tx(valor: Long) = Psbt.sinFirmar(listOf("ab".repeat(32) to 1), listOf(otro to 5_000L, spk to valor), 0)

    @Test fun importeDeLaTransaccionAnterior() {
        val raw = tx(1_000_000_000L); val id = Psbt.txidDeRaw(raw)!!
        assertEquals(1_000_000_000L, Barrido.importe(raw, id, 1, spk))
        assertEquals(1_000_000_000L, Barrido.importe("$raw\n", id.uppercase(), 1, spk))
    }

    @Test fun unImporteFalsoNoPasa() {
        val id = Psbt.txidDeRaw(tx(1_000_000_000L))!!
        // El servidor dice que la moneda vale 0,001 BTC en vez de 10: esa transacción tiene otro txid.
        assertNull(Barrido.importe(tx(100_000L), id, 1, spk))
    }

    @Test fun salidaQueNoEsNuestraOBasura() {
        val raw = tx(1_000L); val id = Psbt.txidDeRaw(raw)!!
        assertNull(Barrido.importe(raw, id, 0, spk))
        assertNull(Barrido.importe(raw, id, 2, spk))
        assertNull(Barrido.importe(raw, id, -1, spk))
        assertNull(Barrido.importe("zz", id, 1, spk))
        assertNull(Barrido.importe("", id, 1, spk))
        assertNull(Barrido.importe(raw.dropLast(10), id, 1, spk))
    }

    @Test fun comisionPorTamano() {
        // 1 entrada P2PKH y 1 salida P2PKH: 148 + 34 + 11 = 193 vB (el tamaño real es 192).
        assertEquals(193L, Barrido.comision(1, "1BoatSLRHtKNngkdXEeobR76b53LETtpyT", 1))
        assertEquals((148L * 50 + 31 + 11) * 12, Barrido.comision(50, "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4", 12))
    }
}
