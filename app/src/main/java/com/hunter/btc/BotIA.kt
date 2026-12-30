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

    // ── Régimen del mercado global (BTC) ──
    // Casi toda la cripto se mueve con BTC; entrar a favor del régimen y no en contra evita las rachas
    // de stops correlacionados. Se calcula con la tendencia de BTC en 4h y en diario (−1/0/+1) y se
    // cachea 10 min para no machacar la red (la vigilancia corre cada ~20 s).
    @Volatile private var sesgoCache = 0
    @Volatile private var sesgoFuerteCache = false
    @Volatile private var sesgoCacheT = 0L
    /** La lectura cacheada salió de la red de verdad (false = la última falló). */
    @Volatile private var sesgoOkCache = false
    /** Validez de una lectura buena (10 min) y reintento tras un fallo de red (1 min). */
    private const val TTL_OK = 600L
    private const val TTL_ERR = 60L
    /** Régimen del mercado: suma de la tendencia de BTC en 4h y diario, acotada a −1/0/+1. */
    fun sesgoMercado(ahora: Long = System.currentTimeMillis() / 1000): Int { calcularSesgo(ahora); return sesgoCache }
    /** true si BTC está claramente alineado (4h y diario coinciden): no conviene operar en contra. */
    fun sesgoFuerte(ahora: Long = System.currentTimeMillis() / 1000): Boolean { calcularSesgo(ahora); return sesgoFuerteCache }
    /**
     * true si el régimen que se devuelve viene de una lectura real. Con false NO se sabe
     * cuál es el régimen (falló la red): eso NO es lo mismo que "mercado lateral", que es
     * una lectura legítima con sesgo 0, y quien decide abrir posiciones debe distinguirlo.
     */
    fun sesgoConocido(ahora: Long = System.currentTimeMillis() / 1000): Boolean { calcularSesgo(ahora); return sesgoOkCache }
    /** Último régimen leído de verdad, SIN red (para la pantalla): null si no hay lectura buena. */
    fun sesgoEnCache(): Pair<Int, Boolean>? = if (sesgoCacheT > 0 && sesgoOkCache) sesgoCache to sesgoFuerteCache else null
    /** Solo tests: fija el régimen en caché (con [t] = 0 lo borra; [ok] = false simula un fallo de red). */
    internal fun fijarSesgo(sesgo: Int, fuerte: Boolean, t: Long, ok: Boolean = true) {
        sesgoCache = sesgo; sesgoFuerteCache = fuerte; sesgoCacheT = t; sesgoOkCache = ok && t > 0L
    }
    private fun calcularSesgo(ahora: Long) {
        // tras un fallo se reintenta en 1 min, no en 10: si no, un corte de red dejaba el bot
        // multi sin abrir durante diez minutos enteros.
        if (sesgoCacheT > 0 && ahora - sesgoCacheT < (if (sesgoOkCache) TTL_OK else TTL_ERR)) return
        try {
            val btc = Mercado.Activo(Mercado.Tipo.CRYPTO, "BTC", "BTC")
            val t4 = AnalisisIA.tendenciaTF(Mercado.velas(btc, "4h", 220))
            val td = AnalisisIA.tendenciaTF(Mercado.velas(btc, "1d", 220))
            val s = t4 + td
            sesgoCache = if (s > 0) 1 else if (s < 0) -1 else 0
            sesgoFuerteCache = t4 != 0 && t4 == td          // 4h y diario coinciden y no son laterales
            sesgoOkCache = true
        } catch (e: Throwable) {
            // Falló la red: el régimen queda DESCONOCIDO. Antes se guardaba 0 ("lateral") y el
            // bot multi avisaba de un mercado lateral que nadie había medido. Se conserva el
            // último valor por si sirve de sesgo, pero marcado como no fiable.
            sesgoOkCache = false
        }
        sesgoCacheT = ahora
    }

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
            val cierres = BotAprendizaje.cierresDe(sim.historial, b.simbolo, b.creado, b.id).takeLast(15)
            val netPct = if (b.importe > 0) cierres.sumOf { it.pnl } / b.importe * 100 else 0.0
            Tarea(b.id, b.clave, activo, b.iv, b.ultVela, b.modo, posDir, pnlPct, b.apalMax,
                cierres.size, cierres.count { it.pnl > 0 }, netPct)
        }

    /** Decisión pura sobre velas ya CERRADAS (la última es la más reciente cerrada). */
    fun senalDe(id: Long, clave: String, cerradas: List<GraficoPrecio.Vela>, esCripto: Boolean = true, sesgo: Int = 0): Senal? {
        if (cerradas.size < 60) return null
        val r = AnalisisIA.evaluar(AnalisisIA.Datos(cerradas, esCripto = esCripto, sesgoMercado = sesgo), pesos)
        val dir = when (r.veredicto) { AnalisisIA.Veredicto.LONG -> 1; AnalisisIA.Veredicto.SHORT -> -1; else -> 0 }
        val p = r.plan
        val fac = r.factores.filter { it.puntos != 0.0 }.map { it.nombre to it.puntos }
        return Senal(id, clave, dir, r.confianza, p?.stop ?: 0.0, p?.objetivo1 ?: 0.0, p?.apalancamientoMax ?: 1,
            cerradas.last().c.toDouble(), cerradas.last().t, factores = fac)
    }

    /** Red (hilo de fondo). Con [ctx] y el co-piloto activo, añade el régimen y, en FULL, el decisor de futuros. */
    fun calcular(tareas: List<Tarea>, ctx: Context? = null): List<Senal> {
        val copi = if (ctx != null) CopilotoIA.modo(ctx) else CopilotoIA.Modo.OFF
        val sesgo = if (tareas.any { !esScalp(it.iv) && it.modo.isEmpty() }) sesgoMercado() else 0   // régimen de mercado (swing)
        return tareas.mapNotNull { k ->
            val v = try { Mercado.velas(k.activo, k.iv, if (esScalp(k.iv)) 201 else 251) } catch (e: Throwable) { emptyList() }
            if (v.size < 2) return@mapNotNull null
            val cerradas = v.dropLast(1)
            if (cerradas.last().t <= k.ultVela) return@mapNotNull null
            val esCripto = k.activo.tipo == Mercado.Tipo.CRYPTO
            // decisor de Claude: solo en futuros (15m+), modo FULL, bots del motor IA (no estrategia)
            val usarDecisor = ctx != null && copi == CopilotoIA.Modo.FULL && k.modo.isEmpty() && !esScalp(k.iv) && cerradas.size >= 60
            val senal = when {
                usarDecisor -> decisorFuturos(ctx!!, k, cerradas, esCripto, sesgo)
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
                else -> senalDe(k.id, k.clave, cerradas, esCripto, if (esScalp(k.iv)) 0 else sesgo)
            }
            // régimen (nivel supervisor): scalp siempre; futuros solo si NO está el decisor al mando
            if (ctx != null && copi != CopilotoIA.Modo.OFF && k.modo.isEmpty() && !usarDecisor) {
                regimenes[k.id] = CopilotoIA.supervisar(ctx, k) {
                    val datos = AnalisisIA.Datos(cerradas, esCripto = esCripto, sesgoMercado = if (esScalp(k.iv)) 0 else sesgo)
                    RecolectorIA.resumen(k.activo, k.iv, datos, AnalisisIA.evaluar(datos, pesos))
                }
            } else regimenes.remove(k.id)
            senal
        }
    }

    /** Pide a Claude la decisión de esta vela y la convierte en [Senal] (o cae al motor local si no hay respuesta). */
    private fun decisorFuturos(ctx: Context, k: Tarea, cerradas: List<GraficoPrecio.Vela>, esCripto: Boolean, sesgo: Int = 0): Senal? {
        val datos = AnalisisIA.Datos(cerradas, esCripto = esCripto, sesgoMercado = sesgo)
        val r = AnalisisIA.evaluar(datos, pesos)
        val fac = r.factores.filter { it.puntos != 0.0 }.map { it.nombre to it.puntos }
        val precio = cerradas.last().c.toDouble(); val vt = cerradas.last().t
        val d = CopilotoIA.decidir(ctx, k, RecolectorIA.resumen(k.activo, k.iv, datos, r))
            ?: return senalDe(k.id, k.clave, cerradas, esCripto, sesgo)   // sin respuesta: motor local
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

    /** Enfriamiento mínimo tras una pérdida antes de volver a abrir esa moneda (pensado para el scalping). */
    const val ENFRIAR_SEG = 20 * 60L
    /**
     * Velas de enfriamiento tras un cierre en pérdida: evita la "venganza" (reentrar en la misma moneda
     * justo después de un stop). Con 20 min fijos no hacía nada en 1h o más; escalado a la temporalidad
     * (4 velas) mejoró el resultado y el drawdown en backtests sobre mercado alcista, bajista y lateral.
     */
    const val ENFRIAR_VELAS = 4
    fun enfriarSeg(iv: String) = maxOf(ENFRIAR_SEG, ENFRIAR_VELAS * duracion(iv))

    /** Último cierre completo de futuros de [simbolo] (sin parciales ni cierres manuales). */
    private fun ultimoCierre(sim: Simulador, simbolo: String) = sim.historial.lastOrNull {
        it.mercado == Simulador.Mercado.FUT && it.simbolo == simbolo && it.salida > 0 && !it.lado.startsWith("Open") &&
            !it.motivo.contains("partial") && !it.motivo.startsWith("Close ") }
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
                BotAprendizaje.cierresDe(sim.historial, bot.simbolo, bot.creado, bot.id).lastOrNull()?.let {
                    val gano = it.pnl > 0
                    pesos = PesosFactores.actualizar(pesos, fac, gano).toMutableMap()
                    ModeloIA.entrenar(modelo, ModeloIA.rasgos(fac, dEntrada), gano)   // un paso de descenso de gradiente
                }
            }
            var dir = s.dir; var conf = s.confianza; var apal = s.apal
            if (bot != null && dir != 0 && s.factores.isNotEmpty())
                conf = ModeloIA.confianzaAjustada(modelo, ModeloIA.rasgos(s.factores, dir), conf)   // reglas + modelo aprendido
            if (bot != null && dir != 0) {
                val cierres = BotAprendizaje.cierresDe(sim.historial, bot.simbolo, bot.creado, bot.id)
                val aj = BotAprendizaje.ajustar(cierres, bot.umbral)
                // enfriamiento: sin posición, si el último cierre de esta moneda fue pérdida y hace menos de
                // [ENFRIAR_VELAS] velas, no reabrir. Se mide desde el cierre de la vela actual (antes se medía desde
                // su apertura y un stop dentro de la última vela nunca activaba el enfriamiento).
                val ultima = ultimoCierre(sim, bot.simbolo)
                val ahoraVela = s.velaT + duracion(bot.iv)
                val reg = regimenes[bot.id]
                val sesgoBtc = if (bot.padre != 0L) sesgoEnCache()?.first ?: 0 else 0
                when {
                    // hijo del bot multi: solo abre a favor del régimen de BTC (como el escaneo que lo eligió)
                    bot.posId == 0L && sesgoBtc != 0 && dir != sesgoBtc ->
                        { sim.eventos.add("AI bot ${bot.simbolo}: against the BTC market regime — skipped"); dir = 0 }
                    bot.posId == 0L && ultima != null && ultima.pnl < 0 && ahoraVela - ultima.t < enfriarSeg(bot.iv) ->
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
                     val ocupadas: Set<String>, val hijosPlanos: List<Long>, val clavesIA: Set<String>, val velaStamp: Long,
                     /** cortacircuitos diario: el resultado de hoy ya superó el tope de pérdida del bot → no abrir más. */
                     val bloqueado: Boolean,
                     /** símbolos enfriándose: su último cierre fue pérdida hace menos de [ENFRIAR_VELAS] velas. */
                     val enfriando: Set<String> = emptySet())
    class PlanMulti(val botId: Long, val retirar: List<Long>, val abrir: List<Triple<String, String, String>>, val velaStamp: Long,
                    val bloqueado: Boolean = false,
                    /** régimen de BTC lateral: el escaneo no abre nada. */ val neutral: Boolean = false,
                    /** no se pudo LEER el régimen (red): tampoco se abre, pero no es "lateral". */ val sinRegimen: Boolean = false)

    /**
     * Temporalidades del bot multi. 1m/5m quedan fuera: en backtests sobre 18 monedas (mercado alcista, bajista
     * y lateral) perdían en todas las variantes probadas; con ~2000 entradas al mes la comisión se come el margen.
     */
    val IV_MULTI = listOf("15m", "1h", "4h", "1d")
    /** Puntos de confianza extra que exige el bot multi por debajo de 1h (menos entradas, menos ruido). */
    const val BONO_CORTO = 10
    /** Confianza mínima efectiva del bot multi y de sus hijos en la temporalidad [iv]. */
    fun umbralMulti(umbral: Int, iv: String) = (umbral + if (duracion(iv) < 3600) BONO_CORTO else 0).coerceAtMost(95)

    /** Fracción del capital comprometido (slots × margen) que, perdida en un día, corta las aperturas del bot multi. */
    const val TOPE_PERDIDA_DIA = 0.08

    /** Qué bots multi toca escanear ahora (una vez por vela cerrada de su temporalidad). Hilo de la UI. */
    fun tareasMulti(sim: Simulador, ahora: Long = System.currentTimeMillis() / 1000): List<TareaMulti> =
        sim.bots.filter { it.tipo == "MULTI" }.mapNotNull { m ->
            val dur = duracion(m.iv); val stamp = (ahora / dur) * dur
            if (m.ultVela > 0 && stamp <= m.ultVela) return@mapNotNull null    // ya escaneado esta vela
            val hijos = sim.hijosDe(m.id)
            val tope = m.n * m.importe * TOPE_PERDIDA_DIA
            // último cierre completo por moneda: las que acaban de perder se enfrían unas velas
            val ult = HashMap<String, Simulador.Operacion>()
            for (op in sim.historial) if (op.mercado == Simulador.Mercado.FUT && op.salida > 0 && !op.lado.startsWith("Open") &&
                !op.motivo.contains("partial") && !op.motivo.startsWith("Close ")) ult[op.simbolo] = op
            val desde = ahora - enfriarSeg(m.iv)
            TareaMulti(m.id, m.iv, m.n, m.importe, m.apalMax, m.umbral,
                hijos.filter { it.posId != 0L }.map { it.clave }.toSet(),
                hijos.filter { it.posId == 0L }.map { it.id },
                sim.bots.filter { it.tipo == "IA" }.map { it.clave }.toSet(), stamp,
                bloqueado = tope > 0 && sim.resultadoHoy(ahora) <= -tope,
                enfriando = ult.values.filter { it.pnl < 0 && it.t > desde }.map { it.simbolo }.toSet())
        }

    /**
     * Escaneo del universo (hilo de fondo): rankea con el motor local + [ModeloIA] filtrado por el
     * régimen del mercado (BTC) y elige las mejores entradas libres. Reglas para evitar las rachas de
     * stops que sangran: no operar en contra de un régimen fuerte; en mercado lateral ser más exigente;
     * dar ventaja a las entradas alineadas con el mercado; y no volver a una moneda que acaba de perder.
     * (Validado con backtests sobre velas reales en mercado alcista, bajista y lateral.)
     */
    fun calcularMulti(tareas: List<TareaMulti>): List<PlanMulti> {
        if (tareas.isEmpty()) return emptyList()
        val regimen by lazy { Triple(sesgoMercado(), sesgoFuerte(), sesgoConocido()) }   // red solo si de verdad hay que escanear
        return tareas.map { k ->
            if (k.bloqueado) return@map PlanMulti(k.botId, k.hijosPlanos, emptyList(), k.velaStamp, bloqueado = true)
            val libres = (k.slots - k.ocupadas.size).coerceAtLeast(0)
            if (libres == 0) return@map PlanMulti(k.botId, k.hijosPlanos, emptyList(), k.velaStamp)
            val (sesgo, _, conocido) = regimen
            // sin lectura fiable del régimen no se abre, pero no se llama "lateral" a lo que no se ha medido
            if (!conocido) return@map PlanMulti(k.botId, k.hijosPlanos, emptyList(), k.velaStamp, sinRegimen = true)
            // régimen de BTC lateral: no abrir nada nuevo (en lateral el bot multi perdía en todas las temporalidades)
            if (sesgo == 0) return@map PlanMulti(k.botId, k.hijosPlanos, emptyList(), k.velaStamp, neutral = true)
            val universo = (try { Mercado.movimientos() } catch (e: Throwable) { emptyList() })
                .sortedByDescending { it.volumenUsd }.take(40)
                .map { Mercado.Activo(Mercado.Tipo.CRYPTO, it.simbolo, it.simbolo) }
                .filter { it.clave !in k.clavesIA && it.clave !in k.ocupadas && it.simbolo !in k.enfriando }
            if (universo.isEmpty()) return@map PlanMulti(k.botId, k.hijosPlanos, emptyList(), k.velaStamp)
            val minConf = umbralMulti(k.umbral, k.iv)
            val pool = java.util.concurrent.Executors.newFixedThreadPool(6)
            // try/finally: sin él, cualquier excepción entre crear el pool y el shutdown dejaba
            // 6 hilos colgados por escaneo (en un móvil eso se acumula).
            val cands = try { universo.map { a -> pool.submit<Triple<Triple<String, String, String>, Int, Int>?> {
                val v = try { Mercado.velas(a, k.iv, if (esScalp(k.iv)) 201 else 251) } catch (e: Throwable) { emptyList() }
                if (v.size < 61) return@submit null
                val cerradas = v.dropLast(1)
                val r = AnalisisIA.evaluar(AnalisisIA.Datos(cerradas, esCripto = true, sesgoMercado = sesgo), pesos)
                val dir = when (r.veredicto) { AnalisisIA.Veredicto.LONG -> 1; AnalisisIA.Veredicto.SHORT -> -1; else -> 0 }
                if (dir == 0) return@submit null
                if (dir != sesgo) return@submit null       // solo a favor del régimen de BTC (las alts se mueven con él)
                val fac = r.factores.filter { it.puntos != 0.0 }.map { it.nombre to it.puntos }
                val conf = ModeloIA.confianzaAjustada(modelo, ModeloIA.rasgos(fac, dir), r.confianza)
                if (conf < minConf) return@submit null
                Triple(Triple(a.clave, a.aJson(), a.simbolo), conf, dir)
            } }.mapNotNull { try { it.get(45, java.util.concurrent.TimeUnit.SECONDS) } catch (e: Exception) { null } }
            } finally { pool.shutdownNow() }   // shutdownNow: también corta las tareas que agotaron el plazo
            val abrir = cands.sortedByDescending { it.second }.take(libres).map { it.first }
            PlanMulti(k.botId, k.hijosPlanos, abrir, k.velaStamp)
        }
    }

    private val avisoNeutral = HashSet<Long>()
    private val avisoSinRegimen = HashSet<Long>()
    /** Solo tests: olvida qué avisos ya se emitieron (este objeto es un singleton entre tests). */
    internal fun olvidarAvisos() { avisoNeutral.clear(); avisoSinRegimen.clear() }

    /** Aplica el escaneo (hilo de la UI): retira hijos planos y abre hijos en las mejores monedas. */
    fun aplicarMulti(sim: Simulador, planes: List<PlanMulti>): Boolean {
        var cambio = false
        for (p in planes) {
            val m = sim.bots.firstOrNull { it.id == p.botId && it.tipo == "MULTI" } ?: continue
            if (p.retirar.isNotEmpty()) cambio = sim.bots.removeAll { it.id in p.retirar && it.posId == 0L } or cambio
            if (p.bloqueado && m.ultVela != p.velaStamp)
                sim.eventos.add("Multi-asset bot: daily loss limit reached — no new positions until 00:00 UTC")
            // aviso una sola vez por tramo lateral (no en cada vela)
            if (p.neutral && avisoNeutral.add(m.id)) sim.eventos.add("Multi-asset bot: BTC market regime is mixed — waiting for a clear trend before opening")
            if (!p.neutral) avisoNeutral.remove(m.id)
            // no se pudo leer el régimen: decirlo tal cual, sin hacerlo pasar por mercado lateral
            if (p.sinRegimen && avisoSinRegimen.add(m.id))
                sim.eventos.add("Multi-asset bot: could not read the BTC market regime (no connection) — not opening until it is available")
            if (!p.sinRegimen) avisoSinRegimen.remove(m.id)
            for ((clave, activo, simbolo) in p.abrir) { sim.crearHijoIA(m.id, clave, activo, simbolo, m.iv, m.importe, m.apalMax, umbralMulti(m.umbral, m.iv)); cambio = true }
            // sin lectura del régimen la vela NO se da por escaneada: así reintenta en cuanto vuelva
            // la red (con el reintento corto de calcularSesgo) en vez de esperar a la vela siguiente.
            if (!p.sinRegimen) m.ultVela = p.velaStamp
        }
        return cambio
    }
}
