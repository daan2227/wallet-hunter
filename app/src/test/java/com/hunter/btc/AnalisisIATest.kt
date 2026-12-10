package com.hunter.btc

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test

class AnalisisIATest {
    private fun vela(i: Int, o: Float, h: Float, l: Float, c: Float, v: Float = 100f) = GraficoPrecio.Vela(i * 3600L, o, h, l, c, v)

    /** Serie que sube con retrocesos: tendencia alcista clara (acaba en una vela a favor de la tendencia). */
    private fun alcista(n: Int = 259): List<GraficoPrecio.Vela> {
        val out = ArrayList<GraficoPrecio.Vela>(); var p = 100f
        for (i in 0 until n) { val c = p * (1 + if (i % 5 == 4) -0.004f else 0.006f)
            out.add(vela(i, p, maxOf(p, c) * 1.002f, minOf(p, c) * 0.998f, c)); p = c }
        return out
    }

    @Test fun tendenciaAlcistaDaLong() {
        val r = AnalisisIA.evaluar(AnalisisIA.Datos(alcista()))
        assertTrue(r.puntuacion > 0)
        assertTrue(r.veredicto == AnalisisIA.Veredicto.LONG || r.veredicto == AnalisisIA.Veredicto.SPOT)
        val p = r.plan; assertNotNull(p)
        assertTrue(p!!.largo); assertTrue(p.stop < p.entrada); assertTrue(p.objetivo1 > p.entrada); assertTrue(p.objetivo2 > p.objetivo1)
        assertTrue(p.apalancamientoMax in 1..10)
    }

    @Test fun tendenciaBajistaDaShort() {
        val sube = alcista()
        // espejo: el mismo camino hacia abajo
        val baja = sube.map { k -> vela((k.t / 3600).toInt(), 20000f / k.o, 20000f / k.l, 20000f / k.h, 20000f / k.c) }
        val r = AnalisisIA.evaluar(AnalisisIA.Datos(baja))
        assertTrue(r.puntuacion < 0)
        assertEquals(AnalisisIA.Veredicto.SHORT, r.veredicto)
        assertTrue(r.plan!!.stop > r.plan!!.entrada)
    }

    @Test fun derivadosCargadosPasanASpot() {
        val r = AnalisisIA.evaluar(AnalisisIA.Datos(alcista(), funding = 0.001, pctLong = 78.0))
        assertTrue(r.veredicto == AnalisisIA.Veredicto.SPOT || r.veredicto == AnalisisIA.Veredicto.ESPERAR)
    }

    @Test fun bolsaNoDaCortos() {
        val sube = alcista()
        val baja = sube.map { k -> vela((k.t / 3600).toInt(), 20000f / k.o, 20000f / k.l, 20000f / k.h, 20000f / k.c) }
        val r = AnalisisIA.evaluar(AnalisisIA.Datos(baja, esCripto = false))
        assertTrue(r.veredicto != AnalisisIA.Veredicto.SHORT && r.veredicto != AnalisisIA.Veredicto.LONG)
    }

    @Test fun patronEnvolventeAlcista() {
        val v = ArrayList<GraficoPrecio.Vela>()
        for (i in 0 until 8) v.add(vela(i, 110f - i, 111f - i, 108f - i, 109f - i))      // bajada
        v.add(vela(8, 102f, 102.5f, 100f, 100.5f))                                          // bajista
        v.add(vela(9, 100f, 104f, 99.8f, 103.5f))                                           // envuelve (última cerrada)
        v.add(vela(10, 103.5f, 104f, 103f, 103.8f))                                         // en curso
        assertTrue(AnalisisIA.patronesVelas(v).any { it.nombre == "Bullish engulfing" && it.alcista == true })
    }

    @Test fun nivelesYApalancamiento() {
        val (s, r) = AnalisisIA.niveles(alcista())
        val ult = alcista().last().c
        assertTrue(s.all { it < ult }); assertTrue(r.all { it > ult })
        assertEquals(10, AnalisisIA.apalancamiento(0.01)); assertEquals(4, AnalisisIA.apalancamiento(0.1)); assertEquals(1, AnalisisIA.apalancamiento(0.5))
    }

    @Test fun tonoDeTitulares() {
        assertEquals(1, AnalisisIA.tono("Bitcoin surges to new all-time high"))
        assertEquals(-1, AnalisisIA.tono("Exchange hack leads to crash"))
        assertEquals(0, AnalisisIA.tono("Weekly discussion thread"))
    }

    @Test fun tendenciaPorTemporalidad() {
        val sube = alcista()
        val baja = sube.map { k -> vela((k.t / 3600).toInt(), 20000f / k.o, 20000f / k.l, 20000f / k.h, 20000f / k.c) }
        assertEquals(1, AnalisisIA.tendenciaTF(sube))
        assertEquals(-1, AnalisisIA.tendenciaTF(baja))
        assertEquals(0, AnalisisIA.tendenciaTF(sube.take(40)))                       // pocas velas: sin opinión
    }

    @Test fun temporalidadesAlineadasSuman() {
        val base = AnalisisIA.evaluar(AnalisisIA.Datos(alcista()))
        val alineado = AnalisisIA.evaluar(AnalisisIA.Datos(alcista(), tendencias = mapOf("15m" to 1, "1h" to 1, "4h" to 1, "1d" to 1)))
        val contra = AnalisisIA.evaluar(AnalisisIA.Datos(alcista(), tendencias = mapOf("15m" to -1, "1h" to -1, "4h" to -1, "1d" to -1)))
        assertEquals(base.puntuacion + 1.5, alineado.puntuacion, 1e-6)
        assertEquals(base.puntuacion - 1.5, contra.puntuacion, 1e-6)
        assertTrue(alineado.factores.any { it.nombre == "Timeframes aligned" })
    }

    @Test fun filtroDeTendenciaPuro() {
        // corto contra tendencia de fondo al alza → ESPERAR
        assertEquals(AnalisisIA.Veredicto.ESPERAR, AnalisisIA.filtrarTendencia(AnalisisIA.Veredicto.SHORT, 1, -3.0))
        assertEquals(AnalisisIA.Veredicto.ESPERAR, AnalisisIA.filtrarTendencia(AnalisisIA.Veredicto.SHORT, 3, -5.0))
        // corto a favor de la bajada → se respeta
        assertEquals(AnalisisIA.Veredicto.SHORT, AnalisisIA.filtrarTendencia(AnalisisIA.Veredicto.SHORT, -1, -3.0))
        assertEquals(AnalisisIA.Veredicto.SHORT, AnalisisIA.filtrarTendencia(AnalisisIA.Veredicto.SHORT, 0, -3.0))
        // largo apalancado contra bajada fuerte → Spot (si la señal aguanta) o ESPERAR
        assertEquals(AnalisisIA.Veredicto.SPOT, AnalisisIA.filtrarTendencia(AnalisisIA.Veredicto.LONG, -2, 3.0))
        assertEquals(AnalisisIA.Veredicto.ESPERAR, AnalisisIA.filtrarTendencia(AnalisisIA.Veredicto.LONG, -3, 1.0))
        // largo a favor → se respeta
        assertEquals(AnalisisIA.Veredicto.LONG, AnalisisIA.filtrarTendencia(AnalisisIA.Veredicto.LONG, 2, 3.0))
    }

    @Test fun filtroDeTendenciaEnElMotor() {
        // serie bajista pero con todas las temporalidades y el diario al alza: el corto se bloquea
        val sube = alcista()
        val baja = sube.map { k -> vela((k.t / 3600).toInt(), 20000f / k.o, 20000f / k.l, 20000f / k.h, 20000f / k.c) }
        val r = AnalisisIA.evaluar(AnalisisIA.Datos(baja, diarias = alcista(60),
            tendencias = mapOf("15m" to 1, "1h" to 1, "4h" to 1, "1d" to 1)))
        assertTrue(r.veredicto != AnalisisIA.Veredicto.SHORT)   // ya no shortea contra la subida de fondo
    }

    @Test fun filtroDeRangoPuro() {
        assertEquals(AnalisisIA.Veredicto.ESPERAR, AnalisisIA.filtrarChop(AnalisisIA.Veredicto.SHORT, 10f))
        assertEquals(AnalisisIA.Veredicto.SPOT, AnalisisIA.filtrarChop(AnalisisIA.Veredicto.LONG, 10f))
        assertEquals(AnalisisIA.Veredicto.LONG, AnalisisIA.filtrarChop(AnalisisIA.Veredicto.LONG, 25f))   // con tendencia, intacto
        assertEquals(AnalisisIA.Veredicto.SHORT, AnalisisIA.filtrarChop(AnalisisIA.Veredicto.SHORT, Float.NaN))
    }

    @Test fun evaluarRespetaLosPesos() {
        val base = AnalisisIA.evaluar(AnalisisIA.Datos(alcista())).puntuacion
        // bajar el peso de la familia "trend" reduce la puntuación de una tendencia alcista
        val conPeso = AnalisisIA.evaluar(AnalisisIA.Datos(alcista()), mapOf("trend" to 0.5)).puntuacion
        assertTrue(conPeso < base)
        // sin pesos = comportamiento de siempre
        assertEquals(base, AnalisisIA.evaluar(AnalisisIA.Datos(alcista()), emptyMap()).puntuacion, 1e-9)
    }
}
