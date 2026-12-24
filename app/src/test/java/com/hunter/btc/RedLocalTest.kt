package com.hunter.btc

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** Qué se admite sin cifrar, los pares del cliente ligero con Tor y el "ya la tengo" al difundir. */
class RedLocalTest {
    @Test fun soloIpsDeLaRedLocal() {
        for (h in listOf("localhost", "127.0.0.1", "10.0.0.5", "192.168.1.10", "172.16.0.1", "172.31.255.255", "::1", "[::1]"))
            assertTrue(h, RedPrivada.esRedLocal(h))
        for (h in listOf("10.evil.com", "192.168.evil.com", "127.0.0.1.evil.com", "localhost.evil.com", "10.0.0", "10.0.0.256",
                         "10.0.0.1.2", "010.0.0.1", "172.32.0.1", "172.15.0.1", "8.8.8.8", "192.169.1.1", ""))
            assertFalse(h, RedPrivada.esRedLocal(h))
    }

    @Test fun esploraSinCifrarSoloEnCasa() {
        fun va(u: String) = try { MotorLn.cadena("esplora", u, false, null, 8332); true } catch (e: IllegalArgumentException) { false }
        assertTrue(va("http://192.168.1.5:3000/api")); assertTrue(va("http://127.0.0.1:3000")); assertTrue(va("https://evil.com/api"))
        assertFalse(va("http://10.evil.com/api")); assertFalse(va("http://192.168.evil.com")); assertFalse(va("http://10.0.0.1@evil.com/"))
        assertFalse(va("http://localhost.evil.com")); assertFalse(va("http://10.0.0.1\\@evil.com"))
    }

    @Test fun conTorLasSemillasDnsVanSinResolver() {
        val dir = java.nio.file.Files.createTempDirectory("pares").toFile()
        try {
            java.io.File(dir, "pares_btc.txt").writeText("1.2.3.4:8333")
            val r = LightClient.Seeds.resolver(dir, porProxy = true)
            assertEquals("1.2.3.4", r.first().host)
            assertTrue(r.size > 5)
            assertTrue(r.drop(1).all { it.port == 8333 && it.host.any { c -> c.isLetter() } && !it.host.contains(':') })
        } finally { dir.deleteRecursively() }
    }

    @Test fun yaEstabaEnElNodo() {
        for (m in listOf("ERROR: the transaction was rejected by network rules.\n\ntxn-already-in-mempool\n[0200]", "txn-already-known",
                         "Transaction already in block chain", "Transaction outputs already in utxo set"))
            assertTrue(m, ChainInfo.yaEstaba(m))
        for (m in listOf("bad-txns-inputs-missingorspent", "txn-mempool-conflict", "min relay fee not met", "insufficient fee"))
            assertFalse(m, ChainInfo.yaEstaba(m))
    }
}
