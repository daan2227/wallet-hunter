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
    class Cierre(val largo: Boolean, val pnl: Double, val t: Long = 0, val botId: Long = 0)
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
        val neto = rec.sumOf { it.pnl }               // resultado neto reciente (ya con comisiones)
        var umbral = base
        val notas = ArrayList<String>()
        when {
            tasa < 40 -> { umbral = (base + 15).coerceAtMost(95); notas.add("win rate ${tasa}% low → stricter ($umbral%)") }
            tasa > 60 -> { umbral = (base - 8).coerceAtLeast(40); notas.add("win rate ${tasa}% good → ($umbral%)") }
            else -> notas.add("win rate ${tasa}%")
        }
        // expectativa: aunque acierte ~50%, si pierde dinero neto (comisiones) hay que ser más exigente
        if (neto <= 0) { umbral = (umbral + 10).coerceAtMost(95); notas.add("net ${"%+.1f".format(neto)} ≤ 0 (fees) → stricter ($umbral%)") }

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

    /** Horas del día (UTC) a evitar: con ≥4 operaciones, menos del 25% de aciertos y resultado negativo. */
    fun horasMalas(cierres: List<Cierre>): Set<Int> {
        val rec = cierres.takeLast(80).filter { it.t > 0 }
        return (0..23).filter { hora ->
            val h = rec.filter { (Math.floorDiv(it.t, 3600L) % 24).toInt() == hora }
            h.size >= 4 && h.count { it.pnl > 0 } * 100 / h.size < 25 && h.sumOf { it.pnl } < 0
        }.toSet()
    }

    /**
     * Operaciones cerradas del bot [simbolo] desde [creado] (más antigua primero), para alimentar [ajustar].
     *
     * Con [botId] != 0 descarta los cierres que pertenecen a OTRO bot. Emparejar sólo por
     * símbolo mezclaba histórico ajeno: no hay guarda entre TIPOS de bot, así que un bot
     * de rejilla de futuros y un bot IA pueden convivir en la misma moneda, y los cierres
     * del primero ("Grid long 5x"…) entraban en el aprendizaje del segundo.
     *
     * Los registros sin dueño (botId 0: histórico anterior al campo, backups antiguos y
     * operaciones hechas a mano) se siguen aceptando, para no borrar el histórico al
     * actualizar. Es decir: esto aísla a los bots entre sí, no de tus propias operaciones
     * manuales sobre la misma moneda.
     */
    fun cierresDe(historial: List<Simulador.Operacion>, simbolo: String, creado: Long, botId: Long = 0L): List<Cierre> =
        historial.filter { it.mercado == Simulador.Mercado.FUT && it.simbolo == simbolo && it.t >= creado &&
                !it.lado.startsWith("Open") && it.salida > 0 && !it.motivo.contains("partial") && !it.motivo.startsWith("Close ") &&
                (botId == 0L || it.botId == 0L || it.botId == botId) }
            .map { Cierre(it.lado.contains("Long", true), it.pnl, it.t, it.botId) }
}
