package com.hunter.btc

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class PesosFactoresTest {
    @Test fun claveIgnoraLoVariable() {
        assertEquals("rsi", PesosFactores.clave("RSI(14) 62"))
        assertEquals("volume", PesosFactores.clave("Volume spike x1.8"))
        assertEquals("trend", PesosFactores.clave("Trend (EMA 20/50/200)"))
        assertEquals("timeframes", PesosFactores.clave("Timeframes aligned"))
    }

    @Test fun pesoPorDefectoEsUno() {
        assertEquals(1.0, PesosFactores.peso(emptyMap(), "MACD"), 1e-9)
        assertEquals(1.3, PesosFactores.peso(mapOf("macd" to 1.3), "MACD"), 1e-9)
        assertEquals(1.5, PesosFactores.peso(mapOf("macd" to 9.0), "MACD"), 1e-9)   // acotado
    }

    @Test fun subeLosQueAciertanYBajaLosQueFallan() {
        val f = listOf("Breakout" to 1.5, "Daily trend" to -1.0)   // uno alcista, otro bajista
        // la operación (larga) GANÓ: el alcista acierta (sube), el bajista falla (baja)
        val p1 = PesosFactores.actualizar(emptyMap(), f, gano = true)
        assertTrue(p1["breakout"]!! > 1.0); assertTrue(p1["daily"]!! < 1.0)
        // si hubiera PERDIDO, al revés
        val p2 = PesosFactores.actualizar(emptyMap(), f, gano = false)
        assertTrue(p2["breakout"]!! < 1.0); assertTrue(p2["daily"]!! > 1.0)
        // factor con 0 puntos no cambia nada
        assertTrue(PesosFactores.actualizar(emptyMap(), listOf("Bollinger squeeze" to 0.0), true).isEmpty())
    }

    @Test fun seMantieneEnLimites() {
        var p = emptyMap<String, Double>()
        repeat(50) { p = PesosFactores.actualizar(p, listOf("MACD" to 1.0), gano = true) }
        assertEquals(1.5, p["macd"]!!, 1e-9)
        repeat(100) { p = PesosFactores.actualizar(p, listOf("MACD" to 1.0), gano = false) }
        assertEquals(0.5, p["macd"]!!, 1e-9)
    }
}
