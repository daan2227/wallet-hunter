package com.hunter.btc

import java.security.MessageDigest

/**
 * Auditoría de brainwallets (lógica pura, probada en la JVM). Un brainwallet usa
 * como clave privada el SHA-256 de una frase elegida por la persona; si la frase es
 * previsible, la clave es débil. Sirve para comprobar si TUS viejas brainwallets
 * caen en una lista de frases. La clave → direcciones la hace el motor nativo.
 */
object Brainwallet {
    /** Clave privada (64 hex) de un brainwallet clásico: SHA-256 de la frase (bytes UTF-8). */
    fun privHex(frase: String): String =
        MessageDigest.getInstance("SHA-256").digest(frase.toByteArray(Charsets.UTF_8))
            .joinToString("") { "%02x".format(it) }

    fun interface Direcciones { fun de(privHex: String): Set<String> }
    class Hallazgo(val frase: String, val privHex: String, val direccion: String)

    /**
     * Prueba cada frase de [frases]; si alguna de sus direcciones está en [objetivos]
     * devuelve el hallazgo. Para en cuanto [cancelado] es true; informa del avance.
     */
    fun buscar(frases: Sequence<String>, objetivos: Set<String>, dir: Direcciones,
               cancelado: () -> Boolean = { false }, progreso: (Long) -> Unit = {}): Hallazgo? {
        if (objetivos.isEmpty()) return null
        var n = 0L
        for (f in frases) {
            if (cancelado()) return null
            val ph = privHex(f)
            val d = dir.de(ph).firstOrNull { it in objetivos }
            if (d != null) return Hallazgo(f, ph, d)
            if (++n % 100 == 0L) progreso(n)
        }
        progreso(n); return null
    }
}
