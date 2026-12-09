package com.hunter.btc

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class BotsNuevosTest {
    private val eps = 1e-6
    private val T0 = 1_700_000_000L - 1_700_000_000L % 86_400

    @Test fun gridDeFuturosLargoGanaEnRango() {
        val s = Simulador()
        // 90–110, 10 celdas de 2, 1000 de margen a 5x: 500 de nocional por celda
        assertNull(s.crearFGrid("B", "", "BTC", 90.0, 110.0, 10, 1000.0, 5, 1, 100.0, T0))
        val b = s.bots.single()
        assertEquals(Simulador.BIENVENIDA - 1000.0, s.fut, eps)
        assertEquals(5, b.conBase.count { it })                                        // celdas por encima del precio: abiertas
        s.procesar("B", 98.0, 100.0, 98.5, T0 + 60)                                     // baja: compra en 98
        assertTrue(b.conBase[4])
        s.procesar("B", 98.5, 100.2, 100.0, T0 + 120)                                   // sube: vende en 100 (celda 98–100)
        val h = s.historial.last { it.motivo == "Futures grid" }
        assertEquals(98.0, h.entrada, eps); assertEquals(100.0, h.salida, eps)
        val q = 500.0 / 98
        assertEquals(q * 2 - q * 100 * Simulador.COM_MAKER, h.pnl, eps)
        assertTrue(b.beneficio > 0)
        val antes = s.fut; s.pararBot(b.id, 100.0, T0 + 180)
        assertTrue(s.bots.isEmpty()); assertTrue(s.fut > antes)
    }

    @Test fun gridNeutralYLiquidacion() {
        val s = Simulador()
        s.crearFGrid("B", "", "BTC", 90.0, 110.0, 10, 100.0, 20, 0, 100.0, T0)
        val b = s.bots.single(); assertEquals(0, b.conBase.count { it })                  // neutral: sin posiciones al empezar
        s.procesar("B", 99.0, 102.0, 101.0, T0 + 60)                                    // la celda 100–102 vende en corto en 102
        assertTrue(b.conBase[5] && b.qtyCelda[5] < 0); assertTrue(!b.conBase[4])
        s.procesar("B", 60.0, 101.0, 60.0, T0 + 120)                                    // desplome: cubre el corto y compra todas las de abajo
        assertTrue(b.conBase[0] && b.qtyCelda[0] > 0)
        s.procesar("B", 59.0, 61.0, 60.0, T0 + 180)                                     // a 20x esas compras liquidan el grid
        assertTrue(s.bots.isEmpty()); assertEquals("Liquidated", s.historial.last().motivo)
    }

    @Test fun dcaConPromedio() {
        val s = Simulador()
        // base 100, seguridad 100 ×2, 3 órdenes cada 2 % (paso ×1), TP 1 %
        assertNull(s.crearDcaM("B", "", "BTC", 100.0, 100.0, 3, 2.0, 2.0, 1.0, 1.0, 100.0, T0))
        val b = s.bots.single()
        assertEquals(100.0 + 100 + 200 + 400, b.inversion, eps)
        assertEquals(98.0, s.dcamPrecioSeg(b, 1), eps); assertEquals(96.0, s.dcamPrecioSeg(b, 2), eps)
        s.procesar("B", 95.5, 100.0, 96.0, T0 + 60)                                     // llena las dos primeras de seguridad
        assertEquals(2, b.compras); assertEquals(400.0, b.gastado, eps)
        val obj = s.dcamObjetivo(b)
        assertTrue(obj < 100.0)                                                          // el promedio baja el objetivo
        s.procesar("B", 96.0, obj + 0.01, obj, T0 + 120)
        assertEquals(1, b.operaciones); assertTrue(b.beneficio > 0)
        assertEquals(0, b.compras); assertEquals(100.0, b.gastado, eps)                  // nuevo ciclo con la orden base
        assertTrue(s.crearDcaM("E", "", "ETH", 100.0, 100.0, 10, 10.0, 1.0, 1.5, 1.0, 100.0, T0) != null)   // bajaría de cero
    }

    @Test fun marketMakerGanaElSpread() {
        val s = Simulador()
        assertNull(s.crearMM("B", "", "BTC", 1000.0, 50.0, 0.5, 1000.0, 3600, 100.0, T0))
        val b = s.bots.single()
        assertTrue(b.est[2] < 100.0 && b.est[3] > 100.0)                                 // compra debajo, vende encima
        assertEquals(500.0, b.caja, eps)
        // oscila tocando bid y ask varias veces
        var t = T0
        repeat(10) { t += 30; s.procesar("B", b.est[2] - 0.01, b.est[3] + 0.01, 100.0, t) }
        assertTrue(b.operaciones >= 10)
        assertTrue(b.valor(100.0) > 1000.0 - 1000.0 * Simulador.COM_SPOT)               // el spread cubre comisiones
        // con mucho inventario el precio de reserva baja (quiere vender)
        b.base += 5.0; s.mmCotizar(b, 100.0, t)
        val medio = (b.est[2] + b.est[3]) / 2
        assertTrue(medio < 100.0)
    }

    @Test fun rebalanceoVuelveALosPesos() {
        val s = Simulador()
        s.procesar("B", 100.0, 100.0, 100.0, T0); s.procesar("E", 10.0, 10.0, 10.0, T0)
        val cesta = listOf(Simulador.Cesto("B", "{}", "BTC", 0.5), Simulador.Cesto("E", "{}", "ETH", 0.3))
        assertNull(s.crearRebal(cesta, 1000.0, 5.0, 0, T0))
        val b = s.bots.single()
        assertEquals(500.0 / 100 * (1 - Simulador.COM_SPOT), b.est[0], eps)
        assertTrue(s.rebalDesvio(b) < 0.5)
        assertTrue("B" in s.clavesActivas() && "E" in s.clavesActivas())
        s.procesar("B", 130.0, 130.0, 130.0, T0 + 60)                                   // BTC +30 %: se desvía y rebalancea
        assertTrue(s.rebalDesvio(b) < 0.5)
        assertEquals("Rebalance", s.historial.last().lado)
        val r = Simulador.deJson(s.aJson()).bots.single()
        assertEquals(2, r.activosCesta().size); assertEquals(b.est[0], r.est[0], eps)
        s.pararBot(b.id, 130.0, T0 + 120); assertTrue(s.bots.isEmpty())
    }
}
