package com.hunter.btc

import java.security.MessageDigest

/**
 * Recuperación avanzada de semillas BIP39 (lógica pura, probada en la JVM). Genera
 * frases CANDIDATAS a partir de una frase con problemas; la comprobación de cada
 * candidata contra la dirección objetivo la hace el motor nativo
 * ([HunterEngine.deriveWallet]/[deriveAddresses], que ya aceptan "palabras|passphrase").
 *
 * Tres casos, todos para recuperar TU propia cartera:
 *  - Passphrase (palabra 25) olvidada: se prueba una lista de passphrases.
 *  - Orden equivocado: se prueban reordenaciones cuyo checksum BIP39 es válido.
 *  - Erratas: palabras que no están en el diccionario se cambian por las más
 *    parecidas (distancia de edición ≤ 1) que sí lo están.
 */
object RecoveryAvanzada {

    /** Checksum BIP39: true si la secuencia de palabras (12/15/18/21/24) es válida. */
    fun checksumValido(palabras: List<String>, indiceDe: (String) -> Int): Boolean {
        val n = palabras.size
        if (n !in intArrayOf(12, 15, 18, 21, 24)) return false
        val idx = IntArray(n)
        for (i in 0 until n) { val k = indiceDe(palabras[i]); if (k < 0) return false; idx[i] = k }
        val bits = BooleanArray(n * 11)
        for (i in 0 until n) for (b in 0 until 11) bits[i * 11 + b] = (idx[i] shr (10 - b)) and 1 == 1
        val entBits = n * 11 - n * 11 / 33
        val ent = ByteArray(entBits / 8)
        for (i in ent.indices) { var v = 0; for (b in 0 until 8) if (bits[i * 8 + b]) v = v or (1 shl (7 - b)); ent[i] = v.toByte() }
        val hash = MessageDigest.getInstance("SHA-256").digest(ent)
        val csBits = entBits / 32
        for (b in 0 until csBits) {
            val esperado = (hash[b / 8].toInt() shr (7 - b % 8)) and 1
            if ((if (bits[entBits + b]) 1 else 0) != esperado) return false
        }
        return true
    }

    /** Palabras del diccionario a distancia de edición ≤ 1 de [palabra] (errata). */
    fun cercanas(palabra: String, dic: Collection<String>): List<String> {
        if (palabra.isEmpty()) return emptyList()
        return dic.filter { distancia1(palabra, it) }
    }

    /** true si [a] y [b] están a distancia de edición de 1 (sustitución, inserción o borrado) o son iguales. */
    fun distancia1(a: String, b: String): Boolean {
        if (a == b) return true
        val la = a.length; val lb = b.length
        if (Math.abs(la - lb) > 1) return false
        if (la == lb) { var dif = 0; for (i in 0 until la) if (a[i] != b[i]) { if (++dif > 1) return false }; return dif == 1 }
        val (corta, larga) = if (la < lb) a to b else b to a
        var i = 0; var j = 0; var saltos = 0
        while (i < corta.length && j < larga.length) {
            if (corta[i] == larga[j]) { i++; j++ } else { if (++saltos > 1) return false; j++ }
        }
        return true
    }

    /**
     * Rellena los huecos de [slots] (null = desconocida/errata) con candidatas del
     * diccionario y devuelve las frases completas cuyo checksum es válido, hasta [tope].
     * Para cada hueco con una errata escrita, se usan sus palabras cercanas; para un
     * hueco vacío, todo el diccionario (como el buscador que ya existe, pero aquí para
     * encadenar con passphrase/orden).
     */
    fun porErrata(slots: List<String?>, errata: Map<Int, String>, dic: List<String>, indiceDe: (String) -> Int, tope: Int = 50_000): List<List<String>> {
        val opciones = slots.mapIndexed { i, s -> when {
            s != null -> listOf(s)
            errata.containsKey(i) -> cercanas(errata[i]!!, dic).ifEmpty { dic }
            else -> dic
        } }
        val out = ArrayList<List<String>>()
        producto(opciones, 0, ArrayList(), out, tope) { checksumValido(it, indiceDe) }
        return out
    }

    private fun producto(ops: List<List<String>>, i: Int, actual: ArrayList<String>, out: MutableList<List<String>>, tope: Int, ok: (List<String>) -> Boolean) {
        if (out.size >= tope) return
        if (i == ops.size) { if (ok(actual)) out.add(ArrayList(actual)); return }
        for (w in ops[i]) { actual.add(w); producto(ops, i + 1, actual, out, tope, ok); actual.removeAt(actual.size - 1); if (out.size >= tope) return }
    }

    /**
     * Reordenaciones de [palabras] con checksum válido, hasta [tope]. Todas las palabras
     * tienen que ser válidas; si hay más de [maxPermutar] el espacio es inmanejable, así
     * que solo se prueban volteos y intercambios de pares adyacentes (lo típico al copiar
     * mal el orden). Con pocas palabras se prueban todas las permutaciones.
     */
    fun porOrden(palabras: List<String>, indiceDe: (String) -> Int, maxPermutar: Int = 8, tope: Int = 200_000): List<List<String>> {
        val vistas = LinkedHashSet<List<String>>()
        fun add(l: List<String>) { if (vistas.size < tope && checksumValido(l, indiceDe)) vistas.add(l) }
        if (palabras.size <= maxPermutar) {
            permutar(palabras, 0, tope * 4) { add(it) }
        } else {
            add(palabras); add(palabras.reversed())
            for (i in 0 until palabras.size - 1) { val c = palabras.toMutableList(); val t = c[i]; c[i] = c[i + 1]; c[i + 1] = t; add(c) }
        }
        return vistas.toList()
    }

    private fun permutar(l: List<String>, k: Int, limite: Int, cb: (List<String>) -> Unit) {
        if (k == l.size) { cb(l); return }
        val m = l.toMutableList()
        for (i in k until m.size) { val t = m[k]; m[k] = m[i]; m[i] = t; permutar(m, k + 1, limite, cb); val u = m[k]; m[k] = m[i]; m[i] = u }
    }

    /** Candidatas de passphrase: la lista dada más, opcionalmente, variaciones de mayúsculas comunes. */
    fun passphrases(lista: List<String>, variarMayusculas: Boolean = false): List<String> {
        val out = LinkedHashSet<String>()
        for (p in lista) {
            val t = p.trim(); out.add(t)
            if (variarMayusculas && t.isNotEmpty()) { out.add(t.lowercase()); out.add(t.uppercase()); out.add(t.replaceFirstChar { it.uppercase() }) }
        }
        return out.toList()
    }

    /** Da todas las direcciones de una frase ("palabras" o "palabras|passphrase"). En producción lo hace el motor nativo. */
    fun interface Derivador { fun direcciones(frase: String): Set<String> }
    class Hallazgo(val frase: String, val direccion: String)

    /**
     * Prueba cada frase de [candidatas] con cada passphrase de [passphrases] (lista
     * vacía = sin passphrase) y devuelve la primera cuya dirección derivada coincide
     * con [objetivo]. [progreso] recibe cuántas se han probado; para en cuanto [cancelado] es true.
     */
    fun buscar(candidatas: Sequence<List<String>>, passphrases: List<String>, objetivo: String,
               derivar: Derivador, cancelado: () -> Boolean = { false }, progreso: (Long) -> Unit = {}): Hallazgo? {
        val obj = objetivo.trim()
        val passes = if (passphrases.isEmpty()) listOf("") else passphrases
        var n = 0L
        for (palabras in candidatas) {
            val base = palabras.joinToString(" ")
            for (pass in passes) {
                if (cancelado()) return null
                val frase = if (pass.isEmpty()) base else "$base|$pass"
                if (obj in derivar.direcciones(frase)) return Hallazgo(frase, obj)
                if (++n % 200 == 0L) progreso(n)
            }
        }
        progreso(n)
        return null
    }
}
