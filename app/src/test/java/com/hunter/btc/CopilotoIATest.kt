package com.hunter.btc

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * Núcleo del co-piloto: interpretar la respuesta de Claude con guardarraíles y
 * degradar con gracia cuando el texto no se puede leer. Sin red ni Context.
 */
class CopilotoIATest {

    @Test fun regimenLimpioSeParsea() {
        val r = CopilotoIA.interpretarRegimen(
            """{"allow_long": true, "allow_short": false, "risk_factor": 0.8, "max_leverage": 5, "pause": false, "reason": "downtrend, longs only off"}""")
        assertTrue(r.permitirLargo); assertFalse(r.permitirCorto)
        assertEquals(0.8, r.factorRiesgo, 1e-9); assertEquals(5, r.apalMax); assertFalse(r.pausar)
        assertEquals("downtrend, longs only off", r.razon)
    }

    @Test fun regimenExtraeJsonEntreProsaYFences() {
        val r = CopilotoIA.interpretarRegimen(
            "Sure, here is the regime:\n```json\n{\"allow_long\": false, \"allow_short\": true, \"pause\": true, \"reason\": \"choppy\"}\n```\nHope it helps.")
        assertFalse(r.permitirLargo); assertTrue(r.permitirCorto); assertTrue(r.pausar); assertEquals("choppy", r.razon)
    }

    @Test fun regimenAcotaValoresFueraDeRango() {
        val r = CopilotoIA.interpretarRegimen("""{"risk_factor": 9.0, "max_leverage": 999}""")
        assertEquals(1.5, r.factorRiesgo, 1e-9)   // 0.3..1.5
        assertEquals(125, r.apalMax)              // 0..125
    }

    @Test fun regimenBasuraEsPermisivo() {
        val r = CopilotoIA.interpretarRegimen("I cannot help with that.")
        assertTrue(r.permitirLargo); assertTrue(r.permitirCorto)
        assertEquals(1.0, r.factorRiesgo, 1e-9); assertFalse(r.pausar); assertTrue(r.razon.isNotBlank())
    }

    @Test fun decisionAbrirLargoAcotaApalancamiento() {
        val d = CopilotoIA.interpretarDecision(
            """{"action":"OPEN_LONG","confidence":72,"stop_pct":1.5,"target_pct":3.0,"leverage":50,"reason":"breakout"}""", apalMax = 10)!!
        assertEquals(CopilotoIA.Decision.Accion.ABRIR_LARGO, d.accion)
        assertEquals(72, d.confianza); assertEquals(1.5, d.stopPct, 1e-9); assertEquals(3.0, d.objetivoPct, 1e-9)
        assertEquals(10, d.apal)   // recortado a apalMax
    }

    @Test fun decisionCerrarYMantener() {
        assertEquals(CopilotoIA.Decision.Accion.CERRAR,
            CopilotoIA.interpretarDecision("""{"action":"CLOSE"}""", 5)!!.accion)
        assertEquals(CopilotoIA.Decision.Accion.MANTENER,
            CopilotoIA.interpretarDecision("""{"action":"WHATEVER"}""", 5)!!.accion)
    }

    @Test fun decisionBasuraEsNull() {
        assertNull(CopilotoIA.interpretarDecision("no json here", 5))
    }

    @Test fun decisionAcotaStopYObjetivo() {
        val d = CopilotoIA.interpretarDecision(
            """{"action":"OPEN_SHORT","stop_pct":-999,"target_pct":500,"leverage":0}""", apalMax = 20)!!
        assertEquals(CopilotoIA.Decision.Accion.ABRIR_CORTO, d.accion)
        assertEquals(50.0, d.stopPct, 1e-9)       // |−999| acotado a 50
        assertEquals(100.0, d.objetivoPct, 1e-9)  // acotado a 100
        assertEquals(1, d.apal)                   // >=1
    }
}
