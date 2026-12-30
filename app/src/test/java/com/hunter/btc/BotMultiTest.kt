package com.hunter.btc

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * Mejoras del bot IA (validadas antes con backtests sobre velas reales en mercado alcista, bajista y
 * lateral): régimen del mercado en el filtro de tendencia, enfriamiento escalado a la temporalidad,
 * límites de riesgo de la cuenta también para los bots IA, y cortacircuitos/enfriamiento del multi-activo.
 */
class BotMultiTest {
    private val H = 3600L
    private val T0 = 1_700_000_000L - 1_700_000_000L % 86_400          // inicio de un día UTC

    private fun cierre(s: Simulador, t: Long, sym: String, pnl: Double, motivo: String = "Stop-loss") =
        s.historial.add(Simulador.Operacion(t, Simulador.Mercado.FUT, sym, "Long 5x", 100.0, 99.0, 1.0, pnl, 0.1, motivo))

    // ── régimen del mercado ──

    /** Caída larga y rebote fuerte: tendencia local alcista pero el precio sigue bajo la EMA200. */
    private fun reboteBajoEma200(): List<GraficoPrecio.Vela> {
        val v = ArrayList<GraficoPrecio.Vela>(); var p = 200f
        for (i in 0 until 200) { val o = p; p -= 0.5f; v.add(GraficoPrecio.Vela(i * H, o, o + 0.3f, p - 0.3f, p, 100f)) }
        for (i in 200 until 250) { val o = p; p += if (i % 3 == 2) -0.3f else 1.0f
            v.add(GraficoPrecio.Vela(i * H, o, maxOf(o, p) + 0.3f, minOf(o, p) - 0.3f, p, 150f)) }
        return v
    }

    @Test fun mercadoBajistaFrenaElLargoApalancadoBajoLaEma200() {
        val v = reboteBajoEma200()
        val neutro = AnalisisIA.evaluar(AnalisisIA.Datos(v))
        assertEquals(AnalisisIA.Veredicto.LONG, neutro.veredicto)        // sin régimen: el rebote da largo
        // con BTC bajista, EMA200 (−1) + mercado (−1) = −2: el largo apalancado se frena
        val bajista = AnalisisIA.evaluar(AnalisisIA.Datos(v, sesgoMercado = -1))
        assertNotEquals(AnalisisIA.Veredicto.LONG, bajista.veredicto)
        assertTrue(bajista.factores.any { it.nombre == "Market regime (BTC)" })
        // con el mercado a favor no se bloquea
        assertEquals(AnalisisIA.Veredicto.LONG, AnalisisIA.evaluar(AnalisisIA.Datos(v, sesgoMercado = 1)).veredicto)
    }

    @Test fun apalancamientoEscaladoPorVolatilidad() {
        // el stop cuesta ~25 % del margen: a más volatilidad, menos apalancamiento
        assertEquals(8, AnalisisIA.apalancamiento(0.03))
        assertEquals(4, AnalisisIA.apalancamiento(0.06))
        assertTrue(AnalisisIA.apalancamiento(0.06) * 0.06 <= 0.25 + 1e-9)
    }

    // ── límites de riesgo de la cuenta ──

    @Test fun elBotIARespetaElLimiteDePerdidaDiaria() {
        val s = Simulador(); s.limiteDia = 50.0
        assertNull(s.crearBotIA("B", "", "BTC", "1h", 100.0, 10, 60, T0))
        cierre(s, T0 + H, "ETH", -60.0)                                  // hoy ya se perdieron 60 > 50
        val b = s.bots.single()
        s.senalIA(b.id, 1, 80, 99.0, 104.0, 5, 100.0, T0 + 2 * H, T0 + 2 * H)
        assertTrue(s.posiciones.isEmpty())
        assertTrue(s.eventos.any { it.contains("Daily loss limit") })
        // sin límite, la misma señal abre
        val s2 = Simulador(); s2.crearBotIA("B", "", "BTC", "1h", 100.0, 10, 60, T0); cierre(s2, T0 + H, "ETH", -60.0)
        s2.senalIA(s2.bots.single().id, 1, 80, 99.0, 104.0, 5, 100.0, T0 + 2 * H, T0 + 2 * H)
        assertEquals(1, s2.posiciones.size)
    }

    // ── enfriamiento tras una pérdida ──

    private fun senal(id: Long, velaT: Long) = BotIA.Senal(id, "B", 1, 80, 99.0, 104.0, 5, 100.0, velaT)

    @Test fun enfriamientoEscaladoALaTemporalidad() {
        val s = Simulador(); s.crearBotIA("B", "", "BTC", "1h", 100.0, 10, 60, T0)
        val b = s.bots.single()
        cierre(s, T0 + 3 * H + 1800, "BTC", -5.0)                         // stop a mitad de la vela de las 3h
        // la vela que contiene el stop: antes no enfriaba (se medía desde su apertura) → ahora sí
        BotIA.aplicar(s, listOf(senal(b.id, T0 + 3 * H)))
        assertTrue(s.posiciones.isEmpty())
        assertTrue(s.eventos.any { it.contains("cooling down") })
        // 3,5 h después del stop: aún dentro de las 4 velas
        BotIA.aplicar(s, listOf(senal(b.id, T0 + 6 * H)))
        assertTrue(s.posiciones.isEmpty())
        // pasadas 4 velas, vuelve a operar
        BotIA.aplicar(s, listOf(senal(b.id, T0 + 8 * H)))
        assertEquals(1, s.posiciones.size)
    }

    @Test fun trasUnaGananciaNoHayEnfriamiento() {
        val s = Simulador(); s.crearBotIA("B", "", "BTC", "1h", 100.0, 10, 60, T0)
        cierre(s, T0 + 3 * H + 1800, "BTC", +5.0, "Take-profit")
        BotIA.aplicar(s, listOf(senal(s.bots.single().id, T0 + 3 * H)))
        assertEquals(1, s.posiciones.size)
    }

    @Test fun elEnfriamientoMinimoSigueSiendoDe20MinEnScalping() {
        assertEquals(BotIA.ENFRIAR_SEG, BotIA.enfriarSeg("1m"))
        assertEquals(4 * 3600L, BotIA.enfriarSeg("1h"))
        assertEquals(4 * 14_400L, BotIA.enfriarSeg("4h"))
    }

    // ── bot multi-activo ──

    @Test fun multiCortacircuitosDiarioYMonedasEnfriandose() {
        val s = Simulador()
        assertNull(s.crearBotMulti("1h", 8, 100.0, 3, 60, T0))       // comprometido 800 → tope diario 64
        val ahora = T0 + 10 * H
        cierre(s, T0 + 1 * H, "ADA", -10.0)                            // pérdida de hace 9 h: ya no enfría
        cierre(s, T0 + 8 * H, "ETH", +5.0, "Take-profit")             // ganancia: no enfría
        cierre(s, T0 + 9 * H, "SOL", -70.0)                            // pérdida de hace 1 h: enfría
        val k = BotIA.tareasMulti(s, ahora).single()
        assertEquals(setOf("SOL"), k.enfriando)
        assertTrue(k.bloqueado)                                         // hoy −75 ≤ −64
        // bloqueado: el escaneo no abre nada (y no necesita red)
        val p = BotIA.calcularMulti(listOf(k)).single()
        assertTrue(p.bloqueado); assertTrue(p.abrir.isEmpty())
        BotIA.aplicarMulti(s, listOf(p))
        assertTrue(s.eventos.any { it.contains("daily loss limit") })
        assertTrue(s.hijosDe(s.bots.single { it.tipo == "MULTI" }.id).isEmpty())
    }

    @Test fun multiSinPerdidasNoSeBloquea() {
        val s = Simulador(); s.crearBotMulti("1h", 8, 100.0, 3, 60, T0)
        cierre(s, T0 + H, "SOL", -20.0)                                 // −20 > −64
        val k = BotIA.tareasMulti(s, T0 + 2 * H).single()
        assertFalse(k.bloqueado)
        assertEquals(setOf("SOL"), k.enfriando)
    }

    @Test fun multiAbreHijosEnLasElegidasYRetiraLosPlanos() {
        val s = Simulador(); s.crearBotMulti("1h", 8, 100.0, 3, 60, T0)
        val m = s.bots.single { it.tipo == "MULTI" }
        val a = Mercado.Activo(Mercado.Tipo.CRYPTO, "SOL", "SOL"); val e = Mercado.Activo(Mercado.Tipo.CRYPTO, "ETH", "ETH")
        BotIA.aplicarMulti(s, listOf(BotIA.PlanMulti(m.id, emptyList(),
            listOf(Triple(a.clave, a.aJson(), "SOL"), Triple(e.clave, e.aJson(), "ETH")), T0 + H)))
        val hijos = s.hijosDe(m.id)
        assertEquals(setOf("SOL", "ETH"), hijos.map { it.simbolo }.toSet())
        assertTrue(hijos.all { it.tipo == "IA" && it.apalMax == 3 && it.umbral == 60 })
        assertEquals(T0 + H, m.ultVela)
        // los planos se retiran en el siguiente escaneo
        BotIA.aplicarMulti(s, listOf(BotIA.PlanMulti(m.id, hijos.map { it.id }, emptyList(), T0 + 2 * H)))
        assertTrue(s.hijosDe(m.id).isEmpty())
    }

    // ── régimen y temporalidad del multi (backtests 5m/15m/1h, 18 monedas, 3 mercados) ──

    private fun ahora() = System.currentTimeMillis() / 1000

    @Test fun multiSoloDe15mEnAdelanteYConListonMasAltoBajo1h() {
        assertNotEquals(null, Simulador().crearBotMulti("5m", 8, 100.0, 3, 60, T0))
        assertNotEquals(null, Simulador().crearBotMulti("1m", 8, 100.0, 3, 60, T0))
        assertNull(Simulador().crearBotMulti("15m", 8, 100.0, 3, 60, T0))
        assertEquals(70, BotIA.umbralMulti(60, "15m"))
        assertEquals(60, BotIA.umbralMulti(60, "1h"))
        assertEquals(95, BotIA.umbralMulti(90, "15m"))
        // un multi guardado en 5m se carga en 15m
        val s = Simulador(); s.crearBotMulti("1h", 8, 100.0, 3, 60, T0)
        val json = s.aJson().replace("\"iv\":\"1h\"", "\"iv\":\"5m\"")
        val s2 = Simulador(); s2.cargar(json)
        assertEquals("15m", s2.bots.single { it.tipo == "MULTI" }.iv)
    }

    @Test fun multiNoAbreNadaConElRegimenLateral() {
        try {
            BotIA.fijarSesgo(0, false, ahora())
            val s = Simulador(); s.crearBotMulti("1h", 8, 100.0, 3, 60, T0)
            val p = BotIA.calcularMulti(BotIA.tareasMulti(s, T0 + H)).single()
            assertTrue(p.neutral); assertTrue(p.abrir.isEmpty())
            BotIA.aplicarMulti(s, listOf(p))
            assertEquals(1, s.eventos.count { it.contains("regime is mixed") })
            BotIA.aplicarMulti(s, listOf(BotIA.PlanMulti(p.botId, emptyList(), emptyList(), T0 + 2 * H, neutral = true)))
            assertEquals(1, s.eventos.count { it.contains("regime is mixed") })   // sin repetir el aviso en cada vela
        } finally { BotIA.fijarSesgo(0, false, 0); BotIA.olvidarAvisos() }
    }

    /**
     * Un fallo de red al leer el régimen NO es "mercado lateral": antes se cacheaba sesgo 0
     * durante 10 min, así que el bot multi dejaba de abrir y avisaba de un mercado lateral que
     * nadie había medido. Ahora se distingue "desconocido" y la vela no se da por escaneada,
     * para reintentar en cuanto vuelva la red.
     */
    @Test fun multiDistingueFalloDeRedDeMercadoLateral() {
        try {
            BotIA.fijarSesgo(0, false, ahora(), ok = false)          // la última lectura falló
            assertNull(BotIA.sesgoEnCache())                         // no hay régimen fiable que enseñar
            val s = Simulador(); s.crearBotMulti("1h", 8, 100.0, 3, 60, T0)
            val m = s.bots.single { it.tipo == "MULTI" }
            val p = BotIA.calcularMulti(BotIA.tareasMulti(s, T0 + H)).single()
            assertTrue(p.sinRegimen); assertFalse(p.neutral); assertTrue(p.abrir.isEmpty())
            BotIA.aplicarMulti(s, listOf(p))
            assertTrue(s.eventos.any { it.contains("could not read the BTC market regime") })
            assertFalse(s.eventos.any { it.contains("regime is mixed") })   // no se miente llamándolo lateral
            // la vela no se consume: el escaneo se reintenta en cuanto haya lectura
            assertEquals(0L, m.ultVela)
            assertEquals(1, BotIA.tareasMulti(s, T0 + H).size)
            // y el aviso no se repite en cada vuelta
            BotIA.aplicarMulti(s, listOf(p))
            assertEquals(1, s.eventos.count { it.contains("could not read the BTC market regime") })
            // en cambio, un lateral MEDIDO de verdad sí consume la vela
            BotIA.fijarSesgo(0, false, ahora(), ok = true)
            val q = BotIA.calcularMulti(BotIA.tareasMulti(s, T0 + H)).single()
            assertTrue(q.neutral); assertFalse(q.sinRegimen)
            BotIA.aplicarMulti(s, listOf(q))
            assertEquals(q.velaStamp, m.ultVela)
        } finally { BotIA.fijarSesgo(0, false, 0); BotIA.olvidarAvisos() }
    }

    @Test fun losHijosDelMultiSoloAbrenAFavorDelRegimen() {
        try {
            BotIA.fijarSesgo(-1, false, ahora())
            val s = Simulador(); s.crearBotMulti("1h", 8, 100.0, 3, 60, T0)
            val m = s.bots.single { it.tipo == "MULTI" }
            s.crearHijoIA(m.id, "B", "", "BTC", "1h", 100.0, 10, 60, T0)
            val h = s.hijosDe(m.id).single()
            BotIA.aplicar(s, listOf(senal(h.id, T0 + 3 * H)))                // largo con BTC bajista
            assertTrue(s.posiciones.isEmpty())
            assertTrue(s.eventos.any { it.contains("against the BTC market regime") })
            BotIA.fijarSesgo(1, false, ahora())
            BotIA.aplicar(s, listOf(senal(h.id, T0 + 4 * H)))                // mismo largo con BTC alcista
            assertEquals(1, s.posiciones.size)
            // un bot IA normal (no hijo) no se ve afectado
            BotIA.fijarSesgo(-1, false, ahora())
            val s2 = Simulador(); s2.crearBotIA("B", "", "BTC", "1h", 100.0, 10, 60, T0)
            BotIA.aplicar(s2, listOf(senal(s2.bots.single().id, T0 + 3 * H)))
            assertEquals(1, s2.posiciones.size)
        } finally { BotIA.fijarSesgo(0, false, 0); BotIA.olvidarAvisos() }
    }
}
