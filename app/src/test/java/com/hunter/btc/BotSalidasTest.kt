package com.hunter.btc

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class BotSalidasTest {
    private val eps = 1e-6
    private val T0 = 1_700_000_000L - 1_700_000_000L % 86_400

    @Test fun botAbreConParcialesBreakEvenYTrailing() {
        val s = Simulador()
        assertNull(s.crearBotIA("B", "", "BTC", "1h", 100.0, 10, 60, T0))
        val b = s.bots.single()
        // señal larga: stop 99, objetivo 104, apal 5, precio 100  → riesgo 1
        assertTrue(s.senalIA(b.id, 1, 80, 99.0, 104.0, 5, 100.0, T0, T0))
        val p = s.posiciones.single()
        assertEquals(2, p.escalones.size)
        assertEquals(101.0, p.escalones[0][0], eps)              // TP1 a +1R
        assertEquals(p.qty * 0.5, p.escalones[0][1], eps)        // cierra 50%
        assertTrue(p.beTp1); assertTrue(p.trailPct > 0)
        val qty0 = p.qty
        // toca TP1: cierra la mitad y mueve el stop a break-even
        s.procesar("B", 100.0, 101.1, 100.5, T0 + 60)
        assertEquals(qty0 * 0.5, p.qty, 1e-6)
        assertEquals("TP partial", s.historial.last().motivo)
        assertEquals(100.0 * (1 + 2 * Simulador.COM_TAKER), p.sl, eps)   // break-even
        // toca TP2: cierra otro 30% del tamaño original
        s.procesar("B", 100.5, 102.1, 101.5, T0 + 120)
        assertEquals(qty0 * 0.2, p.qty, 1e-6)
        // objetivo final: cierra el resto
        s.procesar("B", 101.5, 104.1, 103.5, T0 + 180)
        assertTrue(s.posiciones.isEmpty())
        assertTrue(b.operaciones >= 1); assertTrue(b.beneficio > 0)
    }

    @Test fun tamanoEscalaConLaConfianza() {
        // a la confianza mínima usa la mitad del margen; a confianza máxima, 1,5×
        assertEquals(50.0, Simulador.margenPorConfianza(100.0, 60, 60), eps)
        assertEquals(150.0, Simulador.margenPorConfianza(100.0, 100, 60), eps)
        assertEquals(100.0, Simulador.margenPorConfianza(100.0, 80, 60), eps)   // a mitad de camino
        // en el motor: más confianza → más tamaño
        fun qty(conf: Int): Double { val s = Simulador(); val b = s.crearBotIA("B","","BTC","1h",100.0,10,60,T0).let { s.bots.single() }
            s.senalIA(b.id, conf, conf, 99.0, 104.0, 5, 100.0, T0, T0); return s.posiciones.single().qty }
        assertTrue(qty(90) > qty(65))
    }
}
