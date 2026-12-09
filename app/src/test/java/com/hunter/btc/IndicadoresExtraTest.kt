package com.hunter.btc

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test

class IndicadoresExtraTest {
    private fun serie(n: Int, f: (Int) -> Float): Triple<FloatArray, FloatArray, FloatArray> {
        val c = FloatArray(n) { f(it) }
        return Triple(FloatArray(n) { c[it] + 1f }, FloatArray(n) { c[it] - 1f }, c)
    }

    @Test fun supertrendCambiaDeLado() {
        // sube 60 velas y luego baja fuerte
        val (h, l, c) = serie(120) { i -> if (i < 60) 100f + i else 160f - (i - 60) * 2 }
        val s = IndicadoresExtra.supertrend(h, l, c, 10, 3f)
        assertEquals(1, s.dir[55]); assertTrue(s.linea[55] < c[55])
        assertEquals(-1, s.dir[119]); assertTrue(s.linea[119] > c[119])
        // la línea alcista nunca baja mientras dura la tendencia
        for (i in 20 until 60) assertTrue(s.linea[i] >= s.linea[i - 1] - 1e-4f)
    }

    @Test fun ichimokuSinMirarElFuturo() {
        val (h, l, c) = serie(120) { 100f + it }
        val k = IndicadoresExtra.ichimoku(h, l, c)
        // Tenkan de 9: (máx + mín) / 2 de las últimas 9 velas
        assertEquals(((c[119] + 1) + (c[111] - 1)) / 2, k.tenkan[119], 1e-4f)
        // la nube en i se calculó en i − 26
        assertEquals((k.tenkan[93] + k.kijun[93]) / 2, k.spanA[119], 1e-4f)
        // cambiar el futuro no cambia lo anterior
        val c2 = c.copyOf().also { it[119] = 0f }; val h2 = h.copyOf().also { it[119] = 1f }; val l2 = l.copyOf().also { it[119] = -1f }
        val k2 = IndicadoresExtra.ichimoku(h2, l2, c2)
        for (i in 0 until 119) { assertEquals(k.tenkan[i], k2.tenkan[i], 0f); if (!k.spanA[i].isNaN()) assertEquals(k.spanA[i], k2.spanA[i], 0f) }
    }

    @Test fun adxAltoEnTendencia() {
        val (h, l, c) = serie(100) { 100f + it * 2 }
        val a = IndicadoresExtra.adx(h, l, c)
        assertTrue(a.adx[99] > 50); assertTrue(a.masDI[99] > a.menosDI[99])
    }

    @Test fun donchianYKeltner() {
        val (h, l, c) = serie(40) { (it % 7).toFloat() + 10 }
        val d = IndicadoresExtra.donchian(h, l, 20)
        assertEquals(17f, d.alta[39], 0f); assertEquals(9f, d.baja[39], 0f)
        val k = IndicadoresExtra.keltner(h, l, c)
        assertTrue(k.alta[39] > k.media[39] && k.media[39] > k.baja[39])
    }

    @Test fun squeezeDetectaCompresion() {
        // plano 60 velas (comprimido) y luego una subida fuerte (se suelta hacia arriba)
        val c = FloatArray(90) { i -> if (i < 60) 100f + (i % 2) * 0.1f else 100f + (i - 59) * 3f }
        val s = IndicadoresExtra.squeeze(FloatArray(90) { c[it] + 0.6f }, FloatArray(90) { c[it] - 0.6f }, c)
        assertTrue(s.on[59]); assertTrue(!s.on[79]); assertTrue(s.momentum[79] > 0)
    }

    @Test fun fvgYOrderBlock() {
        // vela bajista, impulso que deja un hueco y rompe el máximo del pivote
        val o = floatArrayOf(10f, 11f, 12f, 11.5f, 11f, 10.5f, 10f, 10.2f, 10.1f, 10f, 9.8f, 10.5f, 13f, 14f)
        val c = floatArrayOf(11f, 12f, 11.5f, 11f, 10.5f, 10f, 10.2f, 10.1f, 10f, 9.8f, 10.5f, 13f, 14f, 14.5f)
        val h = FloatArray(o.size) { maxOf(o[it], c[it]) + 0.1f }.also { it[2] = 12.5f }   // un máximo claro (sin empates)
        val l = FloatArray(o.size) { minOf(o[it], c[it]) - 0.1f }
        val s = IndicadoresExtra.smc(o, h, l, c, lado = 2)
        val fvg = s.zonas.first { it.tipo == "FVG" && it.alcista }
        assertTrue(fvg.arriba > fvg.abajo)
        assertTrue(s.marcas.any { it.alcista })
        val ob = s.zonas.firstOrNull { it.tipo == "OB" && it.alcista }
        assertNotNull(ob); assertTrue(c[ob!!.desde] < o[ob.desde])                   // la última vela bajista
    }

    @Test fun perfilPivotesYFibonacci() {
        val h = floatArrayOf(10f, 10f, 10f, 20f); val l = floatArrayOf(9f, 9f, 9f, 19f); val v = floatArrayOf(10f, 10f, 10f, 1f)
        val p = IndicadoresExtra.perfil(h, l, v, 0, 3, 11)!!
        assertTrue(p.poc < 11f)                                                       // donde más volumen hubo
        val t = longArrayOf(0, 3600, 86_400, 90_000)
        val pv = IndicadoresExtra.pivotesDiarios(t, floatArrayOf(12f, 14f, 15f, 15f), floatArrayOf(8f, 10f, 13f, 13f), floatArrayOf(11f, 13f, 14f, 14f))!!
        assertEquals((14f + 8f + 13f) / 3, pv.p, 1e-4f); assertEquals(2 * pv.p - 8f, pv.r1, 1e-4f)
        val f = IndicadoresExtra.fibonacci(floatArrayOf(10f, 20f), floatArrayOf(5f, 15f), 0, 1)
        assertEquals(20f, f.first().second, 0f); assertEquals(20f - 15f * 0.618f, f.first { it.first == 0.618f }.second, 1e-4f)
    }
}
