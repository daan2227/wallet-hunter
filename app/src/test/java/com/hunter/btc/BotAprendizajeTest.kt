package com.hunter.btc

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class BotAprendizajeTest {
    private fun c(largo: Boolean, pnl: Double) = BotAprendizaje.Cierre(largo, pnl)

    @Test fun pocasOperacionesNoAjusta() {
        val a = BotAprendizaje.ajustar(listOf(c(true, -1.0), c(false, -1.0)), 60)
        assertEquals(60, a.umbralMin); assertTrue(a.permitirLargo && a.permitirCorto)
    }

    @Test fun malRendimientoSubeElUmbral() {
        val cierres = List(10) { c(it % 2 == 0, -2.0) } + List(2) { c(true, 1.0) }
        val a = BotAprendizaje.ajustar(cierres, 60)
        assertEquals(85, a.umbralMin)   // win rate bajo (+15) y además neto negativo por comisiones (+10)
    }

    @Test fun buenRendimientoBajaElUmbral() {
        val cierres = List(9) { c(true, 2.0) } + List(3) { c(false, -1.0) }
        val a = BotAprendizaje.ajustar(cierres, 60)
        assertEquals(52, a.umbralMin)
    }

    @Test fun pausaElLadoQuePierde() {
        val cierres = List(6) { c(false, -3.0) } + List(6) { c(true, 2.0) }
        val a = BotAprendizaje.ajustar(cierres, 60)
        assertFalse(a.permitirCorto)
        assertTrue(a.permitirLargo)
    }

    @Test fun extraeCierresDelHistorial() {
        val s = Simulador(); val t = 1_700_000_000L
        s.abrirFuturo("B", "", "BTC", true, 100.0, 3, 100.0, t = t)
        s.cerrarFuturo(s.posiciones[0].id, 103.0, t = t + 60)
        s.abrirFuturo("B", "", "BTC", false, 100.0, 3, 100.0, t = t + 120)
        s.cerrarFuturo(s.posiciones[0].id, 103.0, t = t + 180)
        val cs = BotAprendizaje.cierresDe(s.historial, "BTC", t)
        assertEquals(2, cs.size)
        assertTrue(cs[0].largo && cs[0].pnl > 0)
        assertFalse(cs[1].largo); assertTrue(cs[1].pnl < 0)
    }

    @Test fun horasMalasDetectaLaFranja() {
        val h3 = 3 * 3600L                      // operaciones a las 03:00 UTC, todas perdiendo
        val cierres = List(5) { c(false, -2.0).let { BotAprendizaje.Cierre(it.largo, it.pnl, h3) } } +
                      List(5) { BotAprendizaje.Cierre(true, 2.0, 10 * 3600L) }   // 10:00 ganando
        val malas = BotAprendizaje.horasMalas(cierres)
        assertTrue(3 in malas); assertTrue(10 !in malas)
    }

    @Test fun expectativaNegativaSubeAunqueAcierteMitad() {
        // 6 ganan +0.2 (break-even tras comisiones), 6 pierden -1.3 → 50% aciertos pero neto < 0
        val cierres = List(6) { c(true, 0.2) } + List(6) { c(false, -1.3) }
        val a = BotAprendizaje.ajustar(cierres, 60)
        assertEquals(70, a.umbralMin)   // 50% no toca por tasa, pero neto ≤ 0 → +10
    }
}
