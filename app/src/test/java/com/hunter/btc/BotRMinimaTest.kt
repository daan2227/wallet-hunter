package com.hunter.btc

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * R mínima frente a comisiones: un stop demasiado pegado se ensancha (conservando el
 * R:R del plan) y el tamaño se reduce para que el riesgo en VUSD sea parecido.
 */
class BotRMinimaTest {
    private val eps = 1e-6
    private val T0 = 1_700_000_000L - 1_700_000_000L % 86_400
    private val dMin = 100.0 * Simulador.MIN_R_COM * (2 * Simulador.COM_TAKER + Simulador.FUNDING)  // 0.88 a precio 100

    @Test fun stopEstrechoSeEnsanchaConservandoRiesgoRecompensa() {
        // stop a 0,2 % (99,8) con objetivo a 0,4 % (100,4): R:R = 2
        val s = Simulador(); assertNull(s.crearBotIA("B", "", "BTC", "1h", 100.0, 10, 60, T0))
        val b = s.bots.single()
        assertTrue(s.senalIA(b.id, 1, 80, 99.8, 100.4, 5, 100.0, T0, T0))
        val p = s.posiciones.single()
        assertEquals(dMin, 100.0 - p.sl, eps)                           // stop ensanchado a la R mínima
        assertEquals(2.0, (p.tp - 100.0) / (100.0 - p.sl), 1e-4)        // R:R del plan conservado
        assertEquals(100.0 + dMin, p.escalones[0][0], 1e-4)            // TP1 a +1R con la R nueva
    }

    @Test fun stopAnchoNoSeToca() {
        // stop ya ancho (0,88 %): no se modifica
        val s = Simulador(); s.crearBotIA("B", "", "BTC", "1h", 100.0, 10, 60, T0)
        val b = s.bots.single()
        s.senalIA(b.id, 1, 80, 100.0 - dMin, 100.0 + 2 * dMin, 5, 100.0, T0, T0)
        val p = s.posiciones.single()
        assertEquals(dMin, 100.0 - p.sl, eps)
    }

    @Test fun elTamanoSeReduceParaMantenerElRiesgoEnVusd() {
        // caso estrecho (0,2 %)
        val s1 = Simulador(); s1.crearBotIA("B", "", "BTC", "1h", 100.0, 10, 60, T0)
        s1.senalIA(s1.bots.single().id, 1, 80, 99.8, 100.4, 5, 100.0, T0, T0)
        val pEstr = s1.posiciones.single()
        // control con el stop ya ancho (0,88 %): tamaño completo
        val s2 = Simulador(); s2.crearBotIA("B", "", "BTC", "1h", 100.0, 10, 60, T0)
        s2.senalIA(s2.bots.single().id, 1, 80, 100.0 - dMin, 100.0 + 2 * dMin, 5, 100.0, T0, T0)
        val pAncho = s2.posiciones.single()
        val g = dMin / 0.2                                               // factor de ensanchado
        assertEquals(pAncho.qty / g, pEstr.qty, 1e-4)                    // tamaño reducido por g
        // riesgo en VUSD del caso estrecho ≈ el que habría tenido el stop original de 0,2 % a tamaño completo
        assertEquals(0.2 * pAncho.qty, (100.0 - pEstr.sl) * pEstr.qty, 1e-3)
    }
}
