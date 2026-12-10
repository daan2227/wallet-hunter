package com.hunter.btc

import android.content.Context
import org.json.JSONObject

/**
 * Pesos adaptativos de los factores del análisis IA (lógica pura + persistencia).
 *
 * Cada familia de factor (tendencia, RSI, MACD, ruptura, volumen, patrón…) tiene un
 * peso que empieza en 1,0. Cuando una operación del bot se cierra, los factores que
 * apuntaban al lado ganador suben un poco y los que apuntaban al perdedor bajan, en
 * [0,5, 1,5]. Así el motor confía más en lo que le ha venido funcionando en ese
 * mercado. Con pesos vacíos (sin histórico) el comportamiento es el de siempre.
 */
object PesosFactores {
    private const val PREFS = "pesos_ia"
    private const val MIN = 0.5; private const val MAX = 1.5; private const val PASO = 0.04

    /** Clave estable de familia a partir del nombre del factor (ignora las partes variables). */
    fun clave(nombre: String): String = nombre.trim().substringBefore(" ").substringBefore("(").lowercase()

    fun peso(pesos: Map<String, Double>, nombre: String): Double = (pesos[clave(nombre)] ?: 1.0).coerceIn(MIN, MAX)

    /**
     * Actualiza [pesos] con el resultado de una operación: [factores] son (nombre, puntos)
     * en el momento de entrar; [gano] si la operación cerró en verde. Devuelve un mapa nuevo.
     */
    fun actualizar(pesos: Map<String, Double>, factores: List<Pair<String, Double>>, gano: Boolean): Map<String, Double> {
        val out = HashMap(pesos)
        for ((nombre, pts) in factores) {
            if (pts == 0.0) continue
            val k = clave(nombre)
            val acerto = (pts > 0) == gano                 // apuntó al lado que acabó ganando
            val nuevo = (out[k] ?: 1.0) + (if (acerto) PASO else -PASO)
            out[k] = nuevo.coerceIn(MIN, MAX)
        }
        return out
    }

    fun cargar(ctx: Context): MutableMap<String, Double> = try {
        val o = JSONObject(ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE).getString("p", "{}") ?: "{}")
        HashMap<String, Double>().apply { o.keys().forEach { put(it, o.getDouble(it)) } }
    } catch (e: Exception) { HashMap() }

    fun guardar(ctx: Context, pesos: Map<String, Double>) =
        ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit()
            .putString("p", JSONObject(pesos as Map<*, *>).toString()).apply()
}
