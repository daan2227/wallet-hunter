package com.hunter.btc

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class ModeloIATest {
    @Test fun rasgosFirmadosPorDireccion() {
        val f = listOf("Trend (EMA 20/50/200)" to 2.0, "RSI(14) 60" to 1.0)
        val xL = ModeloIA.rasgos(f, 1); val xS = ModeloIA.rasgos(f, -1)
        val iT = ModeloIA.FAMILIAS.indexOf("trend"); val iR = ModeloIA.FAMILIAS.indexOf("rsi")
        assertEquals(1.0, xL[iT], 1e-9); assertEquals(0.5, xL[iR], 1e-9)   // 2/2 acotado a 1; 1/2
        assertEquals(-1.0, xS[iT], 1e-9); assertEquals(-0.5, xS[iR], 1e-9) // corto: signo invertido
    }

    @Test fun sinEntrenarNoInfluye() {
        val p = ModeloIA.Pesos()
        assertEquals(76, ModeloIA.confianzaAjustada(p, DoubleArray(ModeloIA.FAMILIAS.size) { 0.5 }, 76))
    }

    @Test fun aprendeUnPatronSeparable() {
        // rasgo "trend" fuerte a favor → gana; en contra → pierde. El modelo debe aprenderlo.
        val p = ModeloIA.Pesos()
        val iT = ModeloIA.FAMILIAS.indexOf("trend")
        val bueno = DoubleArray(ModeloIA.FAMILIAS.size); bueno[iT] = 1.0
        val malo = DoubleArray(ModeloIA.FAMILIAS.size); malo[iT] = -1.0
        repeat(400) { ModeloIA.entrenar(p, bueno, true); ModeloIA.entrenar(p, malo, false) }
        assertTrue(ModeloIA.probabilidad(p, bueno) > 0.8)
        assertTrue(ModeloIA.probabilidad(p, malo) < 0.2)
        assertTrue(p.w[iT] > 0)                       // peso del rasgo aprendido, positivo
        assertEquals(800, p.n)
        // con muestras suficientes, la confianza se mueve hacia el modelo
        val cAlto = ModeloIA.confianzaAjustada(p, bueno, 50)
        val cBajo = ModeloIA.confianzaAjustada(p, malo, 50)
        assertTrue(cAlto > cBajo)
    }

    @Test fun laPerdidaBaja() {
        val p = ModeloIA.Pesos(); val iT = ModeloIA.FAMILIAS.indexOf("macd")
        val x = DoubleArray(ModeloIA.FAMILIAS.size); x[iT] = 1.0
        val l0 = ModeloIA.entrenar(p, x, true)
        var l = l0; repeat(200) { l = ModeloIA.entrenar(p, x, true) }
        assertTrue("la pérdida debería bajar", l < l0)
    }
}
