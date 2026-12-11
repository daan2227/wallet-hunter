package com.hunter.btc

import java.security.MessageDigest

/**
 * Auditoría de brainwallets (lógica pura, probada en la JVM). Un brainwallet usa como
 * clave privada un hash de una frase elegida por la persona; si la frase es previsible,
 * la clave es débil. No todos los generadores usaban el mismo hash, así que se prueban
 * varios ESQUEMAS por frase (SHA-256 simple, doble, e iterado), que son los que de
 * verdad se vieron en brainwallet.org y similares. Sirve para auditar TUS propias
 * brainwallets. La clave → direcciones la hace el motor nativo.
 */
object Brainwallet {
    private fun sha256(b: ByteArray) = MessageDigest.getInstance("SHA-256").digest(b)
    private fun hex(b: ByteArray) = b.joinToString("") { "%02x".format(it) }

    /** Esquema de derivación de clave a partir de la frase. */
    enum class Esquema(val etiqueta: String) {
        SHA256("SHA-256"),
        SHA256D("double SHA-256"),
        SHA256_X16("SHA-256 ×16")
    }

    /** Esquemas que se prueban por defecto (los más habituales). */
    fun esquemas(): List<Esquema> = Esquema.values().toList()

    /** Clave privada (64 hex) de la frase con el [esquema] dado. */
    fun privHex(frase: String, esquema: Esquema = Esquema.SHA256): String {
        var h = sha256(frase.toByteArray(Charsets.UTF_8))
        when (esquema) {
            Esquema.SHA256 -> {}
            Esquema.SHA256D -> h = sha256(h)
            Esquema.SHA256_X16 -> repeat(15) { h = sha256(h) }   // 16 pasadas en total
        }
        return hex(h)
    }

    fun interface Direcciones { fun de(privHex: String): Set<String> }
    class Hallazgo(val frase: String, val privHex: String, val direccion: String, val esquema: Esquema)

    /**
     * Prueba cada frase de [frases] con cada esquema de [esquemas]; si alguna clave cae
     * en [objetivos] devuelve el hallazgo. Para en cuanto [cancelado] es true; informa
     * del avance (frases probadas).
     */
    fun buscar(frases: Sequence<String>, objetivos: Set<String>, dir: Direcciones,
               esquemas: List<Esquema> = esquemas(),
               cancelado: () -> Boolean = { false }, progreso: (Long) -> Unit = {}): Hallazgo? {
        if (objetivos.isEmpty() || esquemas.isEmpty()) return null
        var n = 0L
        for (f in frases) {
            if (cancelado()) return null
            for (e in esquemas) {
                val ph = privHex(f, e)
                val d = dir.de(ph).firstOrNull { it in objetivos }
                if (d != null) return Hallazgo(f, ph, d, e)
            }
            if (++n % 100 == 0L) progreso(n)
        }
        progreso(n); return null
    }
}
