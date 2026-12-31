package com.hunter.btc

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * Tests del banco walk-forward. Lo que de verdad importa aquí no es que dé un número
 * bonito, sino que el número sea HONESTO: sin mirar al futuro, sin solapar operaciones,
 * sin optimismo dentro de la vela y sin que el modelo aprenda de lo que aún no ha pasado.
 */
class ValidacionIATest {
    private fun vela(i: Int, o: Float, h: Float, l: Float, c: Float, v: Float = 100f) = GraficoPrecio.Vela(i * 3600L, o, h, l, c, v)

    /** Serie que sube con retrocesos (misma forma que usa AnalisisIATest). */
    private fun alcista(n: Int = 400): List<GraficoPrecio.Vela> {
        val out = ArrayList<GraficoPrecio.Vela>(); var p = 100f
        for (i in 0 until n) { val c = p * (1 + if (i % 5 == 4) -0.004f else 0.006f)
            out.add(vela(i, p, maxOf(p, c) * 1.002f, minOf(p, c) * 0.998f, c)); p = c }
        return out
    }

    /** Sierra con tramos alcistas y bajistas: genera señales de los dos lados y stops de verdad. */
    private fun sierra(n: Int = 900): List<GraficoPrecio.Vela> {
        val out = ArrayList<GraficoPrecio.Vela>(); var p = 100f
        for (i in 0 until n) {
            val tramo = (i / 60) % 2 == 0                       // 60 velas arriba, 60 abajo
            val paso = if (tramo) 0.005f else -0.005f
            val c = p * (1 + if (i % 7 == 6) -paso * 0.8f else paso)
            out.add(vela(i, p, maxOf(p, c) * 1.003f, minOf(p, c) * 0.997f, c)); p = c
        }
        return out
    }

    // ── métricas ──

    @Test fun logLossYBrierPremianAcertarConSeguridad() {
        assertTrue(ValidacionIA.logLoss(0.99, true) < ValidacionIA.logLoss(0.60, true))
        assertTrue(ValidacionIA.logLoss(0.01, true) > ValidacionIA.logLoss(0.50, true))
        assertEquals(0.0, ValidacionIA.brier(1.0, true), 1e-9)
        assertEquals(1.0, ValidacionIA.brier(0.0, true), 1e-9)
        assertEquals(0.25, ValidacionIA.brier(0.5, false), 1e-9)
        // una probabilidad imposible no revienta el log-loss (se acota)
        assertTrue(ValidacionIA.logLoss(0.0, true).isFinite())
        assertTrue(ValidacionIA.logLoss(1.0, false).isFinite())
    }

    // ── resolución del desenlace ──

    private val p0 = ValidacionIA.Params()

    @Test fun dentroDeLaMismaVelaCuentaElStopNoElObjetivo() {
        // entrada a 100; la vela siguiente toca ambos: 90 (stop) y 110 (objetivo)
        val v = listOf(vela(0, 100f, 100f, 100f, 100f), vela(1, 100f, 110f, 90f, 105f))
        val plan = AnalisisIA.Plan(true, 100.0, 95.0, 105.0, 110.0, 5)
        val d = ValidacionIA.resolver(v, 0, 1, plan, p0)
        assertNotNull(d)
        assertFalse("con stop y objetivo en la misma vela debe contar el stop", d!!.gano)
    }

    @Test fun elDesenlaceSiempreSeResuelveDespuesDeLaEntrada() {
        val v = listOf(vela(0, 100f, 100f, 100f, 100f), vela(1, 100f, 101f, 99f, 100f), vela(2, 100f, 106f, 99f, 106f))
        val plan = AnalisisIA.Plan(true, 100.0, 95.0, 105.0, 110.0, 5)
        val d = ValidacionIA.resolver(v, 0, 1, plan, p0)!!
        assertTrue(d.gano); assertEquals(2, d.indiceFin); assertEquals(2, d.barras)
    }

    @Test fun descartaElPlanIncoherenteConLaDireccion() {
        val v = listOf(vela(0, 100f, 100f, 100f, 100f), vela(1, 100f, 110f, 90f, 105f))
        // "largo" con el objetivo por debajo de la entrada: no se puede puntuar con honestidad
        assertNull(ValidacionIA.resolver(v, 0, 1, AnalisisIA.Plan(true, 100.0, 95.0, 98.0, 97.0, 5), p0))
    }

    @Test fun elNetoDescuentaComisiones() {
        val v = listOf(vela(0, 100f, 100f, 100f, 100f), vela(1, 100f, 106f, 99.5f, 106f))
        val plan = AnalisisIA.Plan(true, 100.0, 95.0, 105.0, 110.0, 5)
        val d = ValidacionIA.resolver(v, 0, 1, plan, p0)!!
        assertEquals(5.0 - p0.comisionIdaVuelta * 100, d.pnlPct, 1e-9)   // +5 % bruto menos ida y vuelta
    }

    @Test fun sinResolverSeCierraAMercadoAlAgotarElPlazo() {
        val quietas = (0..10).map { vela(it, 100f, 100.5f, 99.5f, 100f) }
        val plan = AnalisisIA.Plan(true, 100.0, 90.0, 110.0, 120.0, 5)
        val d = ValidacionIA.resolver(quietas, 0, 1, plan, ValidacionIA.Params(maxBarras = 5))!!
        assertEquals(5, d.indiceFin)
        assertFalse(d.gano)                                   // plano menos comisiones = pérdida
    }

    // ── recorrido walk-forward ──

    @Test fun losCasosNoSeSolapanYMiranSoloAlPasado() {
        val casos = ValidacionIA.casos(sierra(), ValidacionIA.Params())
        assertTrue("la serie debería producir señales", casos.size >= 5)
        var finAnterior = -1
        for (c in casos) {
            assertTrue("una señal no puede abrirse antes de cerrarse la previa", c.indice >= finAnterior)
            assertTrue(c.barras >= 1)
            assertTrue(c.dir == 1 || c.dir == -1)
            assertTrue(c.confReglas in 0..95)
            assertTrue(c.probBase in 0.0..1.0)
            finAnterior = c.indice + c.barras
        }
    }

    @Test fun elModeloNoInfluyeHastaTenerMuestras() {
        val casos = ValidacionIA.casos(sierra(), ValidacionIA.Params())
        // los primeros casos no pueden llevar probabilidad: el modelo aún no ha entrenado
        assertTrue(casos.first().probModelo.isNaN())
        // y si en algún momento aparece, es una probabilidad válida
        for (c in casos) if (!c.probModelo.isNaN()) assertTrue(c.probModelo in 0.0..1.0)
    }

    @Test fun esDeterminista() {
        val a = ValidacionIA.evaluar(sierra()); val b = ValidacionIA.evaluar(sierra())
        assertEquals(a.casos, b.casos)
        assertEquals(a.netoPct, b.netoPct, 1e-12)
        assertEquals(a.logLossReglas, b.logLossReglas, 1e-12)
        assertEquals(a.casosConModelo, b.casosConModelo)
    }

    @Test fun entrenarConLasDescartadasDaMasMuestras() {
        val normal = ValidacionIA.casos(sierra(), ValidacionIA.Params(umbral = 90))
        val sombra = ValidacionIA.casos(sierra(), ValidacionIA.Params(umbral = 90, entrenarConDescartadas = true))
        // con el umbral muy alto casi nada se toma, así que sin sombras el modelo casi no entrena
        val conModeloNormal = normal.count { !it.probModelo.isNaN() }
        val conModeloSombra = sombra.count { !it.probModelo.isNaN() }
        assertTrue("las señales descartadas deben poder entrenar al modelo", conModeloSombra >= conModeloNormal)
    }

    @Test fun elInformeCuadraConLosCasos() {
        val p = ValidacionIA.Params()
        val casos = ValidacionIA.casos(sierra(), p)
        val inf = ValidacionIA.evaluar(sierra(), p)
        assertEquals(casos.size, inf.casos)
        assertEquals(casos.count { it.tomada }, inf.tomadas)
        assertEquals(casos.filter { it.tomada }.sumOf { it.pnlPct }, inf.netoPct, 1e-9)
        assertTrue(inf.drawdownPct >= 0.0)
        if (inf.tomadas > 0) assertEquals(inf.netoPct / inf.tomadas, inf.esperanzaPct, 1e-9)
    }

    @Test fun sinSenalesElInformeNoRevienta() {
        val planas = (0..300).map { vela(it, 100f, 100f, 100f, 100f) }
        val inf = ValidacionIA.evaluar(planas)
        assertEquals(0, inf.casos)
        assertFalse(inf.modeloAporta)
        assertNotNull(inf.resumen())
    }

    @Test fun noSeAfirmaNadaDelModeloSinCasosSuficientes() {
        // serie corta: habrá pocos o ningún caso comparable → nunca "el modelo aporta"
        val inf = ValidacionIA.evaluar(alcista(200))
        if (inf.casosConModelo < ValidacionIA.MIN_COMPARABLE) assertFalse(inf.modeloAporta)
    }
}
