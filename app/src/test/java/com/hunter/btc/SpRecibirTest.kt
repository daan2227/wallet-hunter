package com.hunter.btc

import org.json.JSONArray
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * Recibir con Silent Payments: los casos de recepción sin etiquetas de los vectores oficiales de BIP352. Con
 * el tweak (lo que da un servidor de tweaks) y las claves, salen la dirección, las salidas nuestras, su ajuste
 * y la firma BIP340 con la privada de gasto + ajuste (mensaje sha256("message"), aux sha256("random auxiliary data")).
 */
class SpRecibirTest {
    private val casos by lazy { JSONArray(javaClass.classLoader!!.getResourceAsStream("sp_recibir.json")!!.bufferedReader().readText()) }
    private val ec = EcLentoOps.ec
    private fun sha(s: String) = Descriptor.hex(java.security.MessageDigest.getInstance("SHA-256").digest(s.toByteArray()))

    @Test fun vectoresBip352() {
        var salidas = 0
        for (i in 0 until casos.length()) {
            val c = casos.getJSONObject(i); val nombre = c.getString("comment")
            val scanPub = ec.op("pub", c.getString("scan"), ""); val spendPub = ec.op("pub", c.getString("spend"), "")
            assertEquals(nombre, c.getString("address"), SilentPayments.codificar(Descriptor.bytes(scanPub), Descriptor.bytes(spendPub), false))
            assertEquals(Descriptor.bytes(scanPub).toList(), SilentPayments.decodificar(c.getString("address"), false)!!.first.toList())
            val outs = c.getJSONArray("outputs").let { a -> List(a.length()) { a.getString(it) } }
            val r = SilentPayments.escanear(ec, c.getString("scan"), spendPub, c.getString("tweak"), outs)
            val esperadas = c.getJSONArray("found")
            assertEquals(nombre, esperadas.length(), r.size)
            for (k in 0 until esperadas.length()) {
                val e = esperadas.getJSONObject(k)
                val m = r.single { it.x == e.getString("x") }
                assertEquals(nombre, e.getString("t"), m.t)
                val d = SilentPayments.privada(ec, c.getString("spend"), m.t)!!
                assertEquals(nombre, m.x, ec.op("pub", d, "").substring(2))
                val firma = EcLentoNostr.curva.op("schnorr", d, sha("message") + "|" + sha("random auxiliary data"))
                assertEquals(nombre, e.getString("sig"), firma)
                salidas++
            }
        }
        assertEquals(21, salidas)
    }

    @Test fun ajenasNoCoinciden() {
        val c = casos.getJSONObject(0)
        val spendPub = ec.op("pub", c.getString("spend"), "")
        assertTrue(SilentPayments.escanear(ec, c.getString("scan"), spendPub, c.getString("tweak"), listOf("11".repeat(32))).isEmpty())
        // Con la clave de escaneo equivocada no se encuentra nada.
        assertTrue(SilentPayments.escanear(ec, c.getString("spend"), spendPub, c.getString("tweak"),
            c.getJSONArray("outputs").let { a -> List(a.length()) { a.getString(it) } }).isEmpty())
    }

    /** Dos carteras en el mismo móvil: cada moneda es sólo de la que la puede gastar, y sus datos van aparte. */
    @Test fun cadaMonedaEsDeSuCartera() {
        val c = (0 until casos.length()).map { casos.getJSONObject(it) }.first { it.getJSONArray("found").length() > 0 }
        val f = c.getJSONArray("found").getJSONObject(0)
        val m = SpRecibir.Pago("aa".repeat(32), 0, 1000, f.getString("x"), f.getString("t"), 1)
        val ajena = "00".repeat(31) + "07"
        assertTrue(SpRecibir.esMia(ec, c.getString("spend"), m))
        assertTrue(!SpRecibir.esMia(ec, ajena, m))
        val a = SpRecibir.Claves(c.getString("scan"), ec.op("pub", c.getString("spend"), ""), c.getString("spend"))
        val b = SpRecibir.Claves(c.getString("scan"), ec.op("pub", ajena, ""), ajena)
        assertTrue(Regex("[0-9a-f]{16}").matches(a.id)); assertTrue(a.id != b.id)
    }

    @Test fun unirNoRepiteNiResucitaGastadas() {
        fun p(v: Int, g: Boolean) = SpRecibir.Pago("aa".repeat(32), v, 1, "x", "t", 1, g)
        val r = SpRecibir.unir(listOf(p(0, false), p(1, true)), listOf(p(0, true), p(1, false), p(2, false)))
        assertEquals(listOf(0 to true, 1 to true, 2 to false), r.map { it.vout to it.gastada })
    }
}
