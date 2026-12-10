package com.hunter.btc

/**
 * Aprendizaje adaptativo del bot IA de futuros (lógica pura, probada en la JVM).
 *
 * No es una red neuronal: es un lazo de realimentación honesto sobre los RESULTADOS
 * del propio bot. Con sus operaciones cerradas recientes decide:
 *  - subir la confianza mínima exigida cuando viene perdiendo (ser más selectivo),
 *  - bajarla un poco cuando viene ganando,
 *  - y pausar temporalmente el lado (largo o corto) que acumula pérdidas, que es lo
 *    que pasa al shortear contra una tendencia alcista.
 */
object BotAprendizaje {
    class Cierre(val largo: Boolean, val pnl: Double)
    class Ajuste(val umbralMin: Int, val permitirLargo: Boolean, val permitirCorto: Boolean, val razon: String)

    /**
     * @param cierres operaciones cerradas del bot, de más antigua a más reciente.
     * @param umbralBase confianza mínima configurada por el usuario.
     */
    fun ajustar(cierres: List<Cierre>, umbralBase: Int): Ajuste {
        val base = umbralBase.coerceIn(30, 95)
        val rec = cierres.takeLast(20)
        if (rec.size < 6) return Ajuste(base, true, true, "learning: warming up (${rec.size}/6 trades)")

        val gan = rec.count { it.pnl > 0 }
        val tasa = gan * 100 / rec.size
        var umbral = base
        val notas = ArrayList<String>()
        when {
            tasa < 40 -> { umbral = (base + 15).coerceAtMost(95); notas.add("win rate ${tasa}% low → stricter ($umbral%)") }
            tasa > 60 -> { umbral = (base - 8).coerceAtLeast(40); notas.add("win rate ${tasa}% good → ($umbral%)") }
            else -> notas.add("win rate ${tasa}%")
        }

        fun pausa(largo: Boolean): Boolean {
            val lado = rec.filter { it.largo == largo }
            if (lado.size < 5) return false
            val g = lado.count { it.pnl > 0 }
            val malo = g * 100 / lado.size < 30 && lado.sumOf { it.pnl } < 0
            if (malo) notas.add("${if (largo) "longs" else "shorts"} losing (${g}/${lado.size}) → paused")
            return malo
        }
        val permitirLargo = !pausa(true)
        val permitirCorto = !pausa(false)
        return Ajuste(umbral, permitirLargo, permitirCorto, "learning: " + notas.joinToString("; "))
    }

    /** Operaciones cerradas del bot [simbolo] desde [creado] (más antigua primero), para alimentar [ajustar]. */
    fun cierresDe(historial: List<Simulador.Operacion>, simbolo: String, creado: Long): List<Cierre> =
        historial.filter { it.mercado == Simulador.Mercado.FUT && it.simbolo == simbolo && it.t >= creado &&
                !it.lado.startsWith("Open") && it.salida > 0 && !it.motivo.contains("partial") && !it.motivo.startsWith("Close ") }
            .map { Cierre(it.lado.contains("Long", true), it.pnl) }
}
