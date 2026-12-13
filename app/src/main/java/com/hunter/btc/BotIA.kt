package com.hunter.btc

/**
 * Bot IA del simulador (VUSD): en cada revisión baja las velas de la temporalidad
 * de cada bot, quita la vela que aún se está formando y pasa el motor local de
 * [AnalisisIA] por las cerradas. La decisión la aplica [Simulador.senalIA] en el
 * hilo de la pantalla (o del job), una vez por vela cerrada.
 */
object BotIA {
    class Tarea(val id: Long, val clave: String, val activo: Mercado.Activo, val iv: String, val ultVela: Long, val modo: String = "")
    class Senal(val id: Long, val clave: String, val dir: Int, val confianza: Int, val stop: Double, val objetivo: Double,
                val apal: Int, val precio: Double, val velaT: Long, val salir: Boolean = false,
                /** Factores (nombre, puntos) de la entrada swing, para el aprendizaje de pesos. */ val factores: List<Pair<String, Double>> = emptyList())

    fun esScalp(iv: String) = iv == "1m" || iv == "5m"
    fun duracion(iv: String): Long = when (iv) { "1m" -> 60L; "5m" -> 300L; "15m" -> 900L; "1h" -> 3600L; "4h" -> 14_400L; "1d" -> 86_400L; else -> 3600L }

    /** Qué bots IA toca revisar ahora (hilo de la UI: lee el simulador). */
    fun tareas(sim: Simulador, ahora: Long = System.currentTimeMillis() / 1000): List<Tarea> =
        sim.bots.filter { it.tipo == "IA" }.mapNotNull { b ->
            // la siguiente vela cerrada termina en ultVela + 2·duración: antes no hay nada nuevo
            if (b.ultVela > 0 && ahora < b.ultVela + 2 * duracion(b.iv)) return@mapNotNull null
            Mercado.Activo.deJson(b.activo)?.let { Tarea(b.id, b.clave, it, b.iv, b.ultVela, b.modo) }
        }

    /** Decisión pura sobre velas ya CERRADAS (la última es la más reciente cerrada). */
    fun senalDe(id: Long, clave: String, cerradas: List<GraficoPrecio.Vela>, esCripto: Boolean = true): Senal? {
        if (cerradas.size < 60) return null
        val r = AnalisisIA.evaluar(AnalisisIA.Datos(cerradas, esCripto = esCripto), pesos)
        val dir = when (r.veredicto) { AnalisisIA.Veredicto.LONG -> 1; AnalisisIA.Veredicto.SHORT -> -1; else -> 0 }
        val p = r.plan
        val fac = r.factores.filter { it.puntos != 0.0 }.map { it.nombre to it.puntos }
        return Senal(id, clave, dir, r.confianza, p?.stop ?: 0.0, p?.objetivo1 ?: 0.0, p?.apalancamientoMax ?: 1,
            cerradas.last().c.toDouble(), cerradas.last().t, factores = fac)
    }

    /** Red (hilo de fondo). */
    fun calcular(tareas: List<Tarea>): List<Senal> = tareas.mapNotNull { k ->
        val v = try { Mercado.velas(k.activo, k.iv, if (esScalp(k.iv)) 201 else 251) } catch (e: Throwable) { emptyList() }
        if (v.size < 2) return@mapNotNull null
        val cerradas = v.dropLast(1)
        if (cerradas.last().t <= k.ultVela) return@mapNotNull null
        if (k.modo.isNotEmpty()) senalEstrategia(k.id, k.clave, cerradas, k.modo)
        else if (esScalp(k.iv)) {
            val libro = try { Scalping.desequilibrio(Mercado.libro(k.activo, 50)) } catch (e: Throwable) { null }
            val sc = senalScalp(k.id, k.clave, cerradas, libro)
            if (sc == null || sc.dir == 0) sc
            else {
                // confirmación con el escáner (motor swing): no operar si la lectura de fondo es la contraria
                val fondo = AnalisisIA.evaluar(AnalisisIA.Datos(cerradas, esCripto = k.activo.tipo == Mercado.Tipo.CRYPTO)).veredicto
                val choca = (sc.dir > 0 && fondo == AnalisisIA.Veredicto.SHORT) || (sc.dir < 0 && (fondo == AnalisisIA.Veredicto.LONG || fondo == AnalisisIA.Veredicto.SPOT))
                if (choca) Senal(k.id, k.clave, 0, 0, 0.0, 0.0, 1, sc.precio, sc.velaT) else sc
            }
        } else senalDe(k.id, k.clave, cerradas, k.activo.tipo == Mercado.Tipo.CRYPTO)
    }

    /**
     * Bot de estrategia: la señal de [Backtest] en la última vela cerrada. Entra con
     * stop a 2 ATR y objetivo a 3 ATR; una señal de salida (0) cierra la posición.
     */
    fun senalEstrategia(id: Long, clave: String, cerradas: List<GraficoPrecio.Vela>, modo: String): Senal? {
        val est = Backtest.Estrategia.values().firstOrNull { it.name == modo } ?: return null
        if (cerradas.size < 60) return null
        val s = Backtest.senalActual(cerradas, Backtest.Params(est))
        val n = cerradas.size; val p = cerradas.last().c.toDouble()
        val atr = Indicadores.atr(FloatArray(n) { cerradas[it].h }, FloatArray(n) { cerradas[it].l }, FloatArray(n) { cerradas[it].c }, 14)[n - 1]
            .toDouble().takeIf { !it.isNaN() && it > 0 } ?: (p * 0.01)
        val dir = s ?: 0
        val apal = (0.5 / (2 * atr / p)).toInt().coerceIn(1, 20)
        return Senal(id, clave, dir, if (dir != 0) 100 else 0, if (dir >= 0) p - 2 * atr else p + 2 * atr,
            if (dir >= 0) p + 3 * atr else p - 3 * atr, apal, p, cerradas.last().t, salir = s == 0)
    }

    /** Modo scalping (1m/5m): señal rápida de [Scalping] con el desequilibrio del libro. */
    fun senalScalp(id: Long, clave: String, cerradas: List<GraficoPrecio.Vela>, libro: Double?): Senal? {
        val s = Scalping.senal(cerradas, libro) ?: return null
        return Senal(id, clave, s.dir, s.confianza, s.stop, s.objetivo, s.apal, cerradas.last().c.toDouble(), cerradas.last().t)
    }

    /** Aplica las señales (mismo hilo que el resto del simulador). */
    /** Segundos de enfriamiento tras una pérdida antes de volver a abrir. */
    const val ENFRIAR_SEG = 20 * 60L
    /** Pesos de factores (familia → peso); los cargan/guardan los que llaman desde prefs. */
    @Volatile var pesos: MutableMap<String, Double> = HashMap()
    /** Modelo entrenable (regresión logística); lo cargan/guardan los que llaman. */
    @Volatile var modelo = ModeloIA.Pesos()
    /** Factores de la última entrada abierta por cada bot, para actualizar los pesos al cerrar. */
    private val entradaFactores = HashMap<Long, Pair<List<Pair<String, Double>>, Int>>()   // bot id -> (factores, dir)

    fun aplicar(sim: Simulador, senales: List<Senal>): Boolean {
        var cambio = false
        for (s in senales) {
            val precio = sim.precios[s.clave]?.takeIf { it > 0 } ?: s.precio
            val bot = sim.bots.firstOrNull { it.id == s.id && it.tipo == "IA" }
            // aprendizaje de pesos: si la posición de una entrada registrada ya se cerró, actualiza con su resultado
            if (bot != null && bot.posId == 0L && entradaFactores.containsKey(bot.id)) {
                val (fac, dEntrada) = entradaFactores.remove(bot.id)!!
                BotAprendizaje.cierresDe(sim.historial, bot.simbolo, bot.creado).lastOrNull()?.let {
                    val gano = it.pnl > 0
                    pesos = PesosFactores.actualizar(pesos, fac, gano).toMutableMap()
                    ModeloIA.entrenar(modelo, ModeloIA.rasgos(fac, dEntrada), gano)   // un paso de descenso de gradiente
                }
            }
            var dir = s.dir; var conf = s.confianza
            if (bot != null && dir != 0 && s.factores.isNotEmpty())
                conf = ModeloIA.confianzaAjustada(modelo, ModeloIA.rasgos(s.factores, dir), conf)   // reglas + modelo aprendido
            if (bot != null && dir != 0) {
                val cierres = BotAprendizaje.cierresDe(sim.historial, bot.simbolo, bot.creado)
                val aj = BotAprendizaje.ajustar(cierres, bot.umbral)
                // enfriamiento: si la última operación cerrada fue pérdida y fue hace poco, no reabrir
                val ultima = cierres.lastOrNull()
                val ultT = sim.historial.lastOrNull { it.mercado == Simulador.Mercado.FUT && it.simbolo == bot.simbolo && it.salida > 0 && !it.lado.startsWith("Open") }?.t ?: 0L
                when {
                    ultima != null && ultima.pnl < 0 && s.velaT - ultT in 1 until ENFRIAR_SEG ->
                        { sim.eventos.add("AI bot ${bot.simbolo}: cooling down after a loss"); dir = 0 }
                    conf < aj.umbralMin -> { sim.eventos.add("AI bot ${bot.simbolo}: ${aj.razon}; confidence $conf% < ${aj.umbralMin}% — waiting"); dir = 0 }
                    dir > 0 && !aj.permitirLargo -> { sim.eventos.add("AI bot ${bot.simbolo}: ${aj.razon}"); dir = 0 }
                    dir < 0 && !aj.permitirCorto -> { sim.eventos.add("AI bot ${bot.simbolo}: ${aj.razon}"); dir = 0 }
                }
            }
            cambio = sim.senalIA(s.id, dir, conf, s.stop, s.objetivo, s.apal, precio, s.velaT, salir = s.salir) or cambio
            // registra los factores de la entrada recién abierta (para aprender al cerrarla)
            if (bot != null && dir != 0 && bot.posId != 0L && s.factores.isNotEmpty() && !entradaFactores.containsKey(bot.id))
                entradaFactores[bot.id] = s.factores to dir
        }
        return cambio
    }
}
