package com.hunter.btc

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** Un fallo pasajero del Keystore no aparta el baúl de hallazgos: sólo tras un día sin que aparezca la clave. */
class BaulEsperaTest {
    private val dia = 24 * 60 * 60_000L
    @Test fun esperaUnDia() {
        val t = 1_800_000_000_000L
        assertTrue(MatchVault.esperarClave(0L, t))            // el primer fallo
        assertTrue(MatchVault.esperarClave(t, t + 500))
        assertTrue(MatchVault.esperarClave(t, t + dia - 1))
        assertFalse(MatchVault.esperarClave(t, t + dia))
        assertTrue(MatchVault.esperarClave(t, t - dia))       // el reloj saltó hacia atrás
    }
}
