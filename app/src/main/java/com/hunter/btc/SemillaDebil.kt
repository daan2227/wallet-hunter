package com.hunter.btc

import java.security.MessageDigest

/**
 * Auditoría de semillas de RNG débil DIRIGIDA POR DIRECCIÓN (lógica pura, probada en
 * la JVM). A diferencia de los modelos de la pestaña Tools —que comparan la entropía
 * contra una entropía que ya conoces—, aquí solo necesitas TU dirección: para cada
 * semilla de 32 bits se genera la entropía (Mersenne Twister, como el `bx seed` de
 * libbitcoin / Milk Sad, CVE-2023-39910), se arma la frase BIP39 y se deriva la
 * dirección con el motor nativo; si coincide con la tuya, esa semilla era débil.
 *
 * Modo 0 = bx (byte = 8 bits ALTOS de cada palabra del MT). Modo 1 = Trust Wallet
 * (8 bits BAJOS, CVE-2023-31290). Verificado contra milksad.h: seed 0 / 16 bytes da
 * la frase que empieza por "milk sad".
 */
object SemillaDebil {
    /** MT19937 estándar (idéntico a milksad.h). */
    class Mt(seed: Long) {
        private val mt = IntArray(624); private var i = 624
        init { mt[0] = seed.toInt(); for (k in 1 until 624) mt[k] = (1812433253 * (mt[k-1] xor (mt[k-1] ushr 30)) + k) }
        fun next(): Int {
            if (i >= 624) {
                for (k in 0 until 624) {
                    val y = (mt[k] and 0x80000000.toInt()) or (mt[(k+1) % 624] and 0x7fffffff)
                    mt[k] = mt[(k+397) % 624] xor (y ushr 1); if (y and 1 != 0) mt[k] = mt[k] xor 2567483615.toInt()
                }
                i = 0
            }
            var y = mt[i++]; y = y xor (y ushr 11); y = y xor ((y shl 7) and 2636928640.toInt())
            y = y xor ((y shl 15) and 4022730752.toInt()); y = y xor (y ushr 18); return y
        }
    }

    /** [n] bytes de entropía de la semilla [seed]. [modo] 0 = bx (byte alto), 1 = Trust (byte bajo). */
    fun entropia(seed: Long, n: Int, modo: Int = 0): ByteArray {
        val g = Mt(seed)
        return ByteArray(n) { val w = g.next(); (if (modo == 1) (w and 0xFF) else (w ushr 24) and 0xFF).toByte() }
    }

    /** Frase BIP39 (12/15/18/21/24 palabras) a partir de la entropía y la lista oficial. */
    fun mnemonico(ent: ByteArray, words: List<String>): String {
        val cs = ent.size * 8 / 32
        val hash = MessageDigest.getInstance("SHA-256").digest(ent)
        val total = ent.size * 8 + cs
        val sb = StringBuilder()
        fun bit(i: Int): Int = if (i < ent.size * 8) (ent[i / 8].toInt() ushr (7 - i % 8)) and 1
                               else (hash[(i - ent.size * 8) / 8].toInt() ushr (7 - (i - ent.size * 8) % 8)) and 1
        val out = ArrayList<String>()
        var i = 0
        while (i < total) { var idx = 0; for (b in 0 until 11) idx = (idx shl 1) or bit(i + b); out.add(words[idx]); i += 11 }
        return out.joinToString(" ")
    }

    fun interface Direcciones { fun de(frase: String): Set<String> }
    class Hallazgo(val seed: Long, val frase: String, val direccion: String)

    /**
     * Barre [seedIni, seedFin) generando entropía de [nBytes] con [modo], arma la frase
     * y comprueba sus direcciones contra [objetivos]. Para en cuanto [cancelado] es true.
     */
    fun buscar(seedIni: Long, seedFin: Long, nBytes: Int, modo: Int, words: List<String>, objetivos: Set<String>,
               dir: Direcciones, cancelado: () -> Boolean = { false }, progreso: (Long) -> Unit = {}): Hallazgo? {
        if (objetivos.isEmpty() || words.size != 2048 || nBytes !in intArrayOf(16, 20, 24, 28, 32)) return null
        var n = 0L
        var s = seedIni
        while (s < seedFin) {
            if (cancelado()) return null
            val frase = mnemonico(entropia(s, nBytes, modo), words)
            val d = dir.de(frase).firstOrNull { it in objetivos }
            if (d != null) return Hallazgo(s, frase, d)
            if (++n % 500 == 0L) progreso(n)
            s++
        }
        progreso(n); return null
    }
}
