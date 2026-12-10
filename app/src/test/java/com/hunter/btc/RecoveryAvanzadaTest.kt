package com.hunter.btc

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class RecoveryAvanzadaTest {
    private val words: List<String> = javaClass.getResourceAsStream("/bip39-en.txt")!!
        .bufferedReader().readLines().filter { it.isNotBlank() }
    private val index: Map<String, Int> = words.withIndex().associate { (i, w) -> w to i }
    private fun idx(w: String) = index[w] ?: -1
    private val canon = List(11) { "abandon" } + "about"

    @Test fun wordlistEsLaOficial() { assertEquals(2048, words.size); assertEquals(0, idx("abandon")); assertEquals(3, idx("about")) }

    @Test fun checksum() {
        assertTrue(RecoveryAvanzada.checksumValido(canon, ::idx))
        assertFalse(RecoveryAvanzada.checksumValido(List(10) { "abandon" } + listOf("about", "abandon"), ::idx))  // orden roto
        assertFalse(RecoveryAvanzada.checksumValido(List(11) { "abandon" }, ::idx))                               // longitud inválida
        assertFalse(RecoveryAvanzada.checksumValido(List(11) { "abandon" } + "zzzz", ::idx))                      // palabra fuera del diccionario
    }

    @Test fun distanciaDeEdicion() {
        assertTrue(RecoveryAvanzada.distancia1("abandon", "abandon"))
        assertTrue(RecoveryAvanzada.distancia1("abandom", "abandon"))   // sustitución
        assertTrue(RecoveryAvanzada.distancia1("abandn", "abandon"))    // borrado
        assertTrue(RecoveryAvanzada.distancia1("abanddon", "abandon"))  // inserción
        assertFalse(RecoveryAvanzada.distancia1("xyz", "abandon"))
        assertFalse(RecoveryAvanzada.distancia1("aandom", "abandon"))   // dos cambios (borra b y cambia n→m)
    }

    @Test fun cercanasAUnaErrata() {
        val c = RecoveryAvanzada.cercanas("abandom", words)
        assertTrue("abandon" in c)
        assertTrue(c.none { it == "zoo" })
    }

    @Test fun reconstruyeUnaErrataConChecksum() {
        // la última palabra escrita con errata ("abou"); solo "about" completa un checksum válido aquí
        val slots = List(11) { "abandon" as String? } + listOf<String?>(null)
        val cand = RecoveryAvanzada.porErrata(slots, mapOf(11 to "abou"), words, ::idx, tope = 100)
        assertTrue(cand.any { it == canon })
        assertTrue(cand.all { RecoveryAvanzada.checksumValido(it, ::idx) })
    }

    @Test fun ordenRecuperaConVolteo() {
        // 12 palabras válidas en el orden canónico, barajadas: porOrden debe recuperar el canónico
        val barajado = canon.shuffled(java.util.Random(1))
        val cand = RecoveryAvanzada.porOrden(barajado, ::idx, maxPermutar = 4, tope = 50_000)
        // con 12 > maxPermutar solo prueba volteo/adyacentes; forzamos el camino de permutación completa con pocas palabras:
        val pocas = listOf("abandon", "ability", "able").let { it }  // no exige checksum válido necesariamente
        RecoveryAvanzada.porOrden(pocas, ::idx, maxPermutar = 4)     // no lanza
        // caso real pequeño: una semilla válida de 12 con solo las dos últimas intercambiadas
        val casi = List(10) { "abandon" } + listOf("about", "abandon")   // inválida
        val arr = RecoveryAvanzada.porOrden(casi, ::idx, maxPermutar = 4)
        assertTrue(arr.any { it == canon })                          // un intercambio adyacente la arregla
    }

    @Test fun passphrasesConMayusculas() {
        val p = RecoveryAvanzada.passphrases(listOf(" clave ", "clave"), variarMayusculas = true)
        assertTrue("clave" in p); assertTrue("Clave" in p); assertTrue("CLAVE" in p)
        assertEquals(p.toSet().size, p.size)                         // sin duplicados
    }

    @Test fun buscaPorPassphrase() {
        // el "monedero correcto" es canon con passphrase "clave": el derivador falso solo esa combinación da la dirección objetivo
        val objetivo = "bc1qOBJETIVO"
        val der = RecoveryAvanzada.Derivador { frase -> if (frase == canon.joinToString(" ") + "|clave") setOf(objetivo) else setOf("otra") }
        val h = RecoveryAvanzada.buscar(sequenceOf(canon), RecoveryAvanzada.passphrases(listOf("x", "clave", "y")), objetivo, der)
        assertEquals(canon.joinToString(" ") + "|clave", h?.frase)
        assertEquals(objetivo, h?.direccion)
    }

    @Test fun buscaPorOrdenYSeDetiene() {
        val casi = List(10) { "abandon" } + listOf("about", "abandon")      // dos últimas intercambiadas
        val objetivo = "addrOK"
        val der = RecoveryAvanzada.Derivador { frase -> if (frase == canon.joinToString(" ")) setOf(objetivo) else setOf("no") }
        val cand = RecoveryAvanzada.porOrden(casi, ::idx, maxPermutar = 4).asSequence()
        assertEquals(objetivo, RecoveryAvanzada.buscar(cand, emptyList(), objetivo, der)?.direccion)
        // cancelado de inmediato: no encuentra nada
        assertEquals(null, RecoveryAvanzada.buscar(cand, emptyList(), objetivo, der, cancelado = { true }))
    }
}
