package com.hunter.btc

import android.content.Context
import org.json.JSONObject
import kotlin.math.exp
import kotlin.math.ln
import kotlin.math.round

/**
 * Modelo entrenable on-device para el bot IA de futuros (regresión logística, lógica
 * pura y probada en la JVM). Aprende DE SUS PROPIOS resultados: con los factores del
 * análisis en el momento de entrar y si la operación ganó, ajusta por descenso de
 * gradiente unos pesos que estiman la probabilidad de acierto. Es un clasificador
 * lineal: explicable (un peso por familia de factor) y ligero, no una red neuronal.
 *
 * Los rasgos se firman en la dirección de la operación (en un corto se invierte el
 * signo), así que un único modelo sirve para largos y cortos: un rasgo positivo = "a
 * favor de la operación". Sin entrenamiento (n < [MIN_ENTRENADO]) no influye y el bot
 * se comporta como antes.
 */
object ModeloIA {
    /** Familias de factor que son los rasgos del modelo (orden fijo). */
    val FAMILIAS = listOf(
        "trend", "market", "rsi", "macd", "bullish", "bearish", "breakout", "breakdown",
        "bollinger", "volume", "daily", "timeframes", "funding", "accounts", "taker"
    )
    const val MIN_ENTRENADO = 30      // muestras antes de que el modelo influya
    private const val LR = 0.05       // tasa de aprendizaje
    private const val L2 = 1e-4       // regularización

    class Pesos(val w: DoubleArray = DoubleArray(FAMILIAS.size), var b: Double = 0.0, var n: Int = 0)

    /** Rasgos a partir de (nombre, puntos) de los factores, firmados por [dir] (+1 largo, −1 corto). */
    fun rasgos(factores: List<Pair<String, Double>>, dir: Int): DoubleArray {
        val x = DoubleArray(FAMILIAS.size)
        val idx = HashMap<String, Int>(); FAMILIAS.forEachIndexed { i, f -> idx[f] = i }
        for ((nombre, pts) in factores) {
            val k = PesosFactores.clave(nombre); val i = idx[k] ?: continue
            x[i] += pts
        }
        val s = if (dir < 0) -1.0 else 1.0
        for (i in x.indices) x[i] = (x[i] * s / 2.0).coerceIn(-1.0, 1.0)   // escala y acota
        return x
    }

    private fun sigmoide(z: Double) = 1.0 / (1.0 + exp(-z))

    /** Probabilidad de acierto estimada para los rasgos [x] (0–1). */
    fun probabilidad(p: Pesos, x: DoubleArray): Double {
        var z = p.b; for (i in x.indices) z += p.w[i] * x[i]
        return sigmoide(z)
    }

    /** Un paso de descenso de gradiente (pérdida logística + L2). Modifica [p] y devuelve la pérdida. */
    fun entrenar(p: Pesos, x: DoubleArray, gano: Boolean): Double {
        val y = if (gano) 1.0 else 0.0
        val pr = probabilidad(p, x); val err = pr - y
        for (i in x.indices) p.w[i] -= LR * (err * x[i] + L2 * p.w[i])
        p.b -= LR * err
        p.n++
        val eps = 1e-9
        return -(y * ln(pr + eps) + (1 - y) * ln(1 - pr + eps))
    }

    /**
     * Confianza ajustada (0–95) mezclando la [confReglas] con la del modelo, con peso
     * que crece con las muestras hasta [pesoMax]. Sin suficientes muestras, devuelve la
     * de reglas intacta.
     */
    fun confianzaAjustada(p: Pesos, x: DoubleArray, confReglas: Int, pesoMax: Double = 0.6): Int {
        if (p.n < MIN_ENTRENADO) return confReglas
        val alfa = (p.n.toDouble() / 300.0).coerceAtMost(pesoMax)
        val mezcla = (1 - alfa) * confReglas + alfa * probabilidad(p, x) * 100
        return round(mezcla).toInt().coerceIn(0, 95)
    }

    private const val PREFS = "modelo_ia"
    fun cargar(ctx: Context): Pesos = try {
        val o = JSONObject(ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE).getString("m", "{}") ?: "{}")
        val w = DoubleArray(FAMILIAS.size); val a = o.optJSONArray("w")
        if (a != null) for (i in 0 until minOf(a.length(), w.size)) w[i] = a.getDouble(i)
        Pesos(w, o.optDouble("b", 0.0), o.optInt("n", 0))
    } catch (e: Exception) { Pesos() }

    fun guardar(ctx: Context, p: Pesos) = ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit()
        .putString("m", JSONObject().put("w", org.json.JSONArray().apply { p.w.forEach { put(it) } }).put("b", p.b).put("n", p.n).toString()).apply()
}
