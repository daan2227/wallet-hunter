package com.hunter.btc

import android.content.Context

/**
 * Bot IA del simulador (VUSD): en cada revisión baja las velas de la temporalidad
 * de cada bot, quita la vela que aún se está formando y pasa el motor local de
 * [AnalisisIA] por las cerradas. La decisión la aplica [Simulador.senalIA] en el
 * hilo de la pantalla (o del job), una vez por vela cerrada.
 *
 * Con el co-piloto de Claude activo ([CopilotoIA]) se añade inteligencia encima: un
 * régimen (sesgo, riesgo, pausa) que filtra lo que decide el motor local, y, en los
 * bots de futuros en modo FULL, la decisión completa de cada vela la toma Claude.
 */
object BotIA {
    class Tarea(val id: Long, val clave: String, val activo: Mercado.Activo, val iv: String, val ultVela: Long, val modo: String = "",
                /** Posición abierta del bot al planificar: 1 largo, -1 corto, 0 plano; y su PnL abierto (%). */
                val posDir: Int = 0, val pnlPct: Double = 0.0, val apalMax: Int = 1,
                /** Rendimiento reciente del bot (para el co-piloto): nº de cierres, ganados y neto (%). */
                val histN: Int = 0, val histWins: Int = 0, val histNetPct: Double = 0.0)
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
            val activo = Mercado.Activo.deJson(b.activo) ?: return@mapNotNull null
            // instantánea para el co-piloto: posición abierta, PnL y rendimiento reciente
            val pos = sim.posiciones.firstOrNull { it.id == b.posId }
            val px = sim.precios[b.clave] ?: 0.0
            val posDir = pos?.let { if (it.long) 1 else -1 } ?: 0
            val pnlPct = if (pos != null && px > 0 && b.importe > 0) pos.pnl(px) / b.importe * 100 else 0.0
            val cierres = BotAprendizaje.cierresDe(sim.historial, b.simbolo, b.creado).takeLast(15)
            val netPct = if (b.importe > 0) cierres.sumOf { it.pnl } / b.importe * 100 else 0.0
            Tarea(b.id, b.clave, activo, b.iv, b.ultVela, b.modo, posDir, pnlPct, b.apalMax,
                cierres.size, cierres.count { it.pnl > 0 }, netPct)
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

    /** Red (hilo de fondo). Con [ctx] y el co-piloto activo, añade el régimen y, en FULL, el decisor de futuros. */
    fun calcular(tareas: List<Tarea>, ctx: Context? = null): List<Senal> {
        val copi = if (ctx != null) CopilotoIA.modo(ctx) else CopilotoIA.Modo.OFF
        return tareas.mapNotNull { k ->
            val v = try { Mercado.velas(k.activo, k.iv, if (esScalp(k.iv)) 201 else 251) } catch (e: Throwable) { emptyList() }
            if (v.size < 2) return@mapNotNull null
            val cerradas = v.dropLast(1)
            if (cerradas.last().t <= k.ultVela) return@mapNotNull null
            val esCripto = k.activo.tipo == Mercado.Tipo.CRYPTO
            // decisor de Claude: solo en futuros (15m+), modo FULL, bots del motor IA (no estrategia)
            val usarDecisor = ctx != null && copi == CopilotoIA.Modo.FULL && k.modo.isEmpty() && !esScalp(k.iv) && cerradas.size >= 60
            val senal = when {
                usarDecisor -> decisorFuturos(ctx!!, k, cerradas, esCripto)
                k.modo.isNotEmpty() -> senalEstrategia(k.id, k.clave, cerradas, k.modo)
                esScalp(k.iv) -> {
                    val libro = try { Scalping.desequilibrio(Mercado.libro(k.activo, 50)) } catch (e: Throwable) { null }
                    val sc = senalScalp(k.id, k.clave, cerradas, libro)
                    if (sc == null || sc.dir == 0) sc
                    else {
                        // confirmación con el escáner (motor swing): no operar si la lectura de fondo es la contraria
                        val fondo = AnalisisIA.evaluar(AnalisisIA.Datos(cerradas, esCripto = esCripto)).veredicto
                        val choca = (sc.dir > 0 && fondo == AnalisisIA.Veredicto.SHORT) || (sc.dir < 0 && (fondo == AnalisisIA.Veredicto.LONG || fondo == AnalisisIA.Veredicto.SPOT))
                        if (choca) Senal(k.id, k.clave, 0, 0, 0.0, 0.0, 1, sc.precio, sc.velaT) else sc
                    }
                }
                else -> senalDe(k.id, k.clave, cerradas, esCripto)
            }
            // régimen (nivel supervisor): scalp siempre; futuros solo si NO está el decisor al mando
            if (ctx != null && copi != CopilotoIA.Modo.OFF && k.modo.isEmpty() && !usarDecisor) {
                regimenes[k.id] = CopilotoIA.supervisar(ctx, k) {
                    val datos = AnalisisIA.Datos(cerradas, esCripto = esCripto)
                    RecolectorIA.resumen(k.activo, k.iv, datos, AnalisisIA.evaluar(datos, pesos))
                }
            } else regimenes.remove(k.id)
            senal
        }
    }

    /** Pide a Claude la decisión de esta vela y la convierte en [Senal] (o cae al motor local si no hay respuesta). */
    private fun decisorFuturos(ctx: Context, k: Tarea, cerradas: List<GraficoPrecio.Vela>, esCripto: Boolean): Senal? {
        val datos = AnalisisIA.Datos(cerradas, esCripto = esCripto)
        val r = AnalisisIA.evaluar(datos, pesos)
        val fac = r.factores.filter { it.puntos != 0.0 }.map { it.nombre to it.puntos }
        val precio = cerradas.last().c.toDouble(); val vt = cerradas.last().t
        val d = CopilotoIA.decidir(ctx, k, RecolectorIA.resumen(k.activo, k.iv, datos, r))
            ?: return senalDe(k.id, k.clave, cerradas, esCripto)   // sin respuesta: motor local
        return when (d.accion) {
            CopilotoIA.Decision.Accion.ABRIR_LARGO ->
                Senal(k.id, k.clave, 1, d.confianza, precio * (1 - d.stopPct / 100), precio * (1 + d.objetivoPct / 100), d.apal, precio, vt, factores = fac)
            CopilotoIA.Decision.Accion.ABRIR_CORTO ->
                Senal(k.id, k.clave, -1, d.confianza, precio * (1 + d.stopPct / 100), precio * (1 - d.objetivoPct / 100), d.apal, precio, vt, factores = fac)
            CopilotoIA.Decision.Accion.CERRAR -> Senal(k.id, k.clave, 0, 0, 0.0, 0.0, 1, precio, vt, salir = true)
            CopilotoIA.Decision.Accion.MANTENER -> Senal(k.id, k.clave, 0, 0, 0.0, 0.0, 1, precio, vt)
        }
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
    /** Régimen vigente por bot que fija el co-piloto de Claude (lo escribe [calcular], lo lee [aplicar]). */
    val regimenes: MutableMap<Long, CopilotoIA.Regimen> = java.util.concurrent.ConcurrentHashMap()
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
            var dir = s.dir; var conf = s.confianza; var apal = s.apal
            if (bot != null && dir != 0 && s.factores.isNotEmpty())
                conf = ModeloIA.confianzaAjustada(modelo, ModeloIA.rasgos(s.factores, dir), conf)   // reglas + modelo aprendido
            if (bot != null && dir != 0) {
                val cierres = BotAprendizaje.cierresDe(sim.historial, bot.simbolo, bot.creado)
                val aj = BotAprendizaje.ajustar(cierres, bot.umbral)
                // enfriamiento: si la última operación cerrada fue pérdida y fue hace poco, no reabrir
                val ultima = cierres.lastOrNull()
                val ultT = sim.historial.lastOrNull { it.mercado == Simulador.Mercado.FUT && it.simbolo == bot.simbolo && it.salida > 0 && !it.lado.startsWith("Open") }?.t ?: 0L
                val reg = regimenes[bot.id]
                when {
                    ultima != null && ultima.pnl < 0 && s.velaT - ultT in 1 until ENFRIAR_SEG ->
                        { sim.eventos.add("AI bot ${bot.simbolo}: cooling down after a loss"); dir = 0 }
                    conf < aj.umbralMin -> { sim.eventos.add("AI bot ${bot.simbolo}: ${aj.razon}; confidence $conf% < ${aj.umbralMin}% — waiting"); dir = 0 }
                    dir > 0 && !aj.permitirLargo -> { sim.eventos.add("AI bot ${bot.simbolo}: ${aj.razon}"); dir = 0 }
                    dir < 0 && !aj.permitirCorto -> { sim.eventos.add("AI bot ${bot.simbolo}: ${aj.razon}"); dir = 0 }
                    // filtro del co-piloto de Claude (nivel supervisor)
                    reg != null && reg.pausar -> { sim.eventos.add("AI bot ${bot.simbolo}: Claude paused trading — ${reg.razon}"); dir = 0 }
                    reg != null && dir > 0 && !reg.permitirLargo -> { sim.eventos.add("AI bot ${bot.simbolo}: Claude — ${reg.razon}"); dir = 0 }
                    reg != null && dir < 0 && !reg.permitirCorto -> { sim.eventos.add("AI bot ${bot.simbolo}: Claude — ${reg.razon}"); dir = 0 }
                    reg != null -> {
                        if (reg.apalMax in 1 until apal) apal = reg.apalMax
                        apal = (apal * reg.factorRiesgo).toInt().coerceIn(1, bot.apalMax)
                    }
                }
            }
            cambio = sim.senalIA(s.id, dir, conf, s.stop, s.objetivo, apal, precio, s.velaT, salir = s.salir) or cambio
            // registra los factores de la entrada recién abierta (para aprender al cerrarla)
            if (bot != null && dir != 0 && bot.posId != 0L && s.factores.isNotEmpty() && !entradaFactores.containsKey(bot.id))
                entradaFactores[bot.id] = s.factores to dir
        }
        return cambio
    }

    // ── Bot multi-activo: escanea el top por volumen y reparte slots en las mejores entradas ──
    class TareaMulti(val botId: Long, val iv: String, val slots: Int, val margen: Double, val apalMax: Int, val umbral: Int,
                     /** monedas con hijo y posición abierta (se mantienen), ids de hijos planos (se rotan) y claves ya cubiertas por algún bot IA. */
                     val ocupadas: Set<String>, val hijosPlanos: List<Long>, val clavesIA: Set<String>, val velaStamp: Long)
    class PlanMulti(val botId: Long, val retirar: List<Long>, val abrir: List<Triple<String, String, String>>, val velaStamp: Long)

    /** Qué bots multi toca escanear ahora (una vez por vela cerrada de su temporalidad). Hilo de la UI. */
    fun tareasMulti(sim: Simulador, ahora: Long = System.currentTimeMillis() / 1000): List<TareaMulti> =
        sim.bots.filter { it.tipo == "MULTI" }.mapNotNull { m ->
            val dur = duracion(m.iv); val stamp = (ahora / dur) * dur
            if (m.ultVela > 0 && stamp <= m.ultVela) return@mapNotNull null    // ya escaneado esta vela
            val hijos = sim.hijosDe(m.id)
            TareaMulti(m.id, m.iv, m.n, m.importe, m.apalMax, m.umbral,
                hijos.filter { it.posId != 0L }.map { it.clave }.toSet(),
                hijos.filter { it.posId == 0L }.map { it.id },
                sim.bots.filter { it.tipo == "IA" }.map { it.clave }.toSet(), stamp)
        }

    /** Escaneo del universo (hilo de fondo): rankea con el motor local + [ModeloIA] y elige las mejores entradas libres. */
    fun calcularMulti(tareas: List<TareaMulti>): List<PlanMulti> = tareas.map { k ->
        val libres = (k.slots - k.ocupadas.size).coerceAtLeast(0)
        if (libres == 0) return@map PlanMulti(k.botId, k.hijosPlanos, emptyList(), k.velaStamp)
        val universo = (try { Mercado.movimientos() } catch (e: Throwable) { emptyList() })
            .sortedByDescending { it.volumenUsd }.take(40)
            .map { Mercado.Activo(Mercado.Tipo.CRYPTO, it.simbolo, it.simbolo) }
            .filter { it.clave !in k.clavesIA && it.clave !in k.ocupadas }
        if (universo.isEmpty()) return@map PlanMulti(k.botId, k.hijosPlanos, emptyList(), k.velaStamp)
        val pool = java.util.concurrent.Executors.newFixedThreadPool(6)
        val cands = universo.map { a -> pool.submit<Triple<Triple<String, String, String>, Int, Int>?> {
            val v = try { Mercado.velas(a, k.iv, if (esScalp(k.iv)) 201 else 251) } catch (e: Throwable) { emptyList() }
            if (v.size < 61) return@submit null
            val cerradas = v.dropLast(1)
            val r = AnalisisIA.evaluar(AnalisisIA.Datos(cerradas, esCripto = true), pesos)
            val dir = when (r.veredicto) { AnalisisIA.Veredicto.LONG -> 1; AnalisisIA.Veredicto.SHORT -> -1; else -> 0 }
            if (dir == 0) return@submit null
            val fac = r.factores.filter { it.puntos != 0.0 }.map { it.nombre to it.puntos }
            val conf = ModeloIA.confianzaAjustada(modelo, ModeloIA.rasgos(fac, dir), r.confianza)
            if (conf < k.umbral) null else Triple(Triple(a.clave, a.aJson(), a.simbolo), conf, dir)
        } }.mapNotNull { try { it.get(45, java.util.concurrent.TimeUnit.SECONDS) } catch (e: Exception) { null } }
        pool.shutdown()
        val abrir = cands.sortedByDescending { it.second }.take(libres).map { it.first }
        PlanMulti(k.botId, k.hijosPlanos, abrir, k.velaStamp)
    }

    /** Aplica el escaneo (hilo de la UI): retira hijos planos y abre hijos en las mejores monedas. */
    fun aplicarMulti(sim: Simulador, planes: List<PlanMulti>): Boolean {
        var cambio = false
        for (p in planes) {
            val m = sim.bots.firstOrNull { it.id == p.botId && it.tipo == "MULTI" } ?: continue
            if (p.retirar.isNotEmpty()) cambio = sim.bots.removeAll { it.id in p.retirar && it.posId == 0L } or cambio
            for ((clave, activo, simbolo) in p.abrir) { sim.crearHijoIA(m.id, clave, activo, simbolo, m.iv, m.importe, m.apalMax, m.umbral); cambio = true }
            m.ultVela = p.velaStamp
        }
        return cambio
    }
}
