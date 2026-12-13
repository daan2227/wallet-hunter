package com.hunter.btc

import android.content.Context
import org.json.JSONObject

/**
 * Co-piloto de Claude para el bot IA del simulador (VUSD, dinero virtual). Dos
 * niveles, con la clave de API del propio usuario (la misma que [ClaudeIA], por Tor
 * si la red privada está activa):
 *
 *  - SUPERVISOR: cada cierto tiempo Claude fija el "régimen" de cada bot (permitir
 *    largos/cortos, multiplicador de riesgo, apalancamiento máximo, pausar) a partir
 *    del análisis y del rendimiento reciente. El motor local + [ModeloIA] siguen
 *    disparando las entradas dentro de ese marco. Vale para scalp y futuros, y la
 *    respuesta se cachea para no llamar en cada vela.
 *  - FULL: además, en los bots de futuros (15m+) Claude decide la operación de cada
 *    vela cerrada (abrir largo/corto, cerrar, mantener) con stop, objetivo y
 *    apalancamiento. En scalp (1m/5m) se queda solo en supervisor (una llamada por
 *    tick sería demasiado lenta y cara).
 *
 * Todo degrada con gracia: sin clave, con error de red o con una respuesta que no se
 * puede interpretar, el régimen queda permisivo y el decisor devuelve null, así el
 * bot se comporta igual que sin co-piloto. Nunca se envía nada de la cartera ni de
 * las cuentas: solo el resumen del análisis del par y el rendimiento del propio bot.
 */
object CopilotoIA {
    enum class Modo { OFF, SUPERVISOR, FULL }

    /** Marco operativo que Claude fija para un bot durante un rato. */
    data class Regimen(
        val permitirLargo: Boolean = true,
        val permitirCorto: Boolean = true,
        val factorRiesgo: Double = 1.0,   // 0.3..1.5 sobre el apalancamiento del plan
        val apalMax: Int = 0,             // 0 = sin tope extra
        val pausar: Boolean = false,
        val razon: String = "",
        val t: Long = 0                   // epoch s en que se fijó (para cachear)
    )

    /** Decisión de Claude para una vela cerrada de un bot de futuros. */
    data class Decision(
        val accion: Accion,
        val confianza: Int = 0,
        val stopPct: Double = 0.0,        // distancia del stop al precio, en %
        val objetivoPct: Double = 0.0,    // distancia del objetivo al precio, en %
        val apal: Int = 1,
        val razon: String = ""
    ) { enum class Accion { ABRIR_LARGO, ABRIR_CORTO, CERRAR, MANTENER } }

    private const val REFRESCO_SUP = 45 * 60L    // el régimen se revisa como mucho cada 45 min
    private val PERMISIVO = Regimen()

    // ── ajustes (comparten prefs con la clave de ClaudeIA) ──
    private fun prefs(ctx: Context) = ctx.getSharedPreferences("dex_ia", Context.MODE_PRIVATE)
    fun modo(ctx: Context): Modo = Modo.values().getOrElse(prefs(ctx).getInt("copiloto", 0)) { Modo.OFF }
        .let { if (it != Modo.OFF && !ClaudeIA.tieneClave(ctx)) Modo.OFF else it }
    fun guardarModo(ctx: Context, m: Modo) { prefs(ctx).edit().putInt("copiloto", m.ordinal).apply() }

    // ── supervisor (nivel 1): régimen cacheado ──
    /** Devuelve el régimen del bot; solo llama a Claude si la caché está vieja. */
    fun supervisar(ctx: Context, k: BotIA.Tarea, analisis: () -> String): Regimen {
        val p = prefs(ctx); val clave = "reg_${k.id}"; val ahora = System.currentTimeMillis() / 1000
        leerRegimen(p.getString(clave, null))?.let { if (ahora - it.t < REFRESCO_SUP) return it }
        val reg = try { pedirRegimen(ctx, k, analisis()) } catch (e: Exception) { PERMISIVO.copy(razon = "Claude unavailable — running on the local engine") }
            .copy(t = ahora)
        p.edit().putString(clave, guardarRegimen(reg)).apply()
        return reg
    }

    private fun pedirRegimen(ctx: Context, k: BotIA.Tarea, analisisJson: String): Regimen {
        val usuario = """Pair: ${k.activo.par}   timeframe: ${k.iv}
Recent closed trades of this bot: ${k.histN} (${k.histWins} wins), net ${"%+.2f".format(k.histNetPct)}% on margin.
${if (k.posDir != 0) "Currently ${if (k.posDir > 0) "long" else "short"}, open PnL ${"%+.2f".format(k.pnlPct)}%." else "Currently flat."}

Analysis JSON:
$analisisJson"""
        return interpretarRegimen(ClaudeIA.responder(ctx, SIST_SUP, usuario, 700))
    }

    /** Convierte la respuesta de Claude en un régimen; si no se puede leer, uno permisivo. */
    internal fun interpretarRegimen(txt: String): Regimen {
        val o = json(txt) ?: return PERMISIVO.copy(razon = "Could not read Claude's answer")
        return Regimen(
            permitirLargo = o.optBoolean("allow_long", true),
            permitirCorto = o.optBoolean("allow_short", true),
            factorRiesgo = o.optDouble("risk_factor", 1.0).let { if (it.isNaN()) 1.0 else it }.coerceIn(0.3, 1.5),
            apalMax = o.optInt("max_leverage", 0).coerceIn(0, 125),
            pausar = o.optBoolean("pause", false),
            razon = o.optString("reason", "").take(140)
        )
    }

    // ── decisor (nivel 2): una decisión por vela cerrada de futuros ──
    /** Decisión de Claude, o null para que decida el motor local (sin clave / error / modo != FULL). */
    fun decidir(ctx: Context, k: BotIA.Tarea, analisisJson: String): Decision? {
        val usuario = """Pair: ${k.activo.par}   timeframe: ${k.iv}   max leverage allowed: ${k.apalMax}x
Recent closed trades of this bot: ${k.histN} (${k.histWins} wins), net ${"%+.2f".format(k.histNetPct)}% on margin.
${if (k.posDir != 0) "Open position: ${if (k.posDir > 0) "LONG" else "SHORT"}, open PnL ${"%+.2f".format(k.pnlPct)}%. You may keep it, close it, or reverse by opening the opposite side." else "No open position."}

Analysis JSON:
$analisisJson"""
        val txt = try { ClaudeIA.responder(ctx, SIST_DEC, usuario, 700) } catch (e: Exception) { return null }
        return interpretarDecision(txt, k.apalMax)
    }

    /** Convierte la respuesta de Claude en una decisión; null si no se puede leer (→ motor local). */
    internal fun interpretarDecision(txt: String, apalMax: Int): Decision? {
        val o = json(txt) ?: return null
        val accion = when (o.optString("action", "").trim().uppercase()) {
            "OPEN_LONG", "LONG" -> Decision.Accion.ABRIR_LARGO
            "OPEN_SHORT", "SHORT" -> Decision.Accion.ABRIR_CORTO
            "CLOSE", "EXIT", "FLAT" -> Decision.Accion.CERRAR
            else -> Decision.Accion.MANTENER
        }
        return Decision(
            accion = accion,
            confianza = o.optInt("confidence", 0).coerceIn(0, 100),
            stopPct = o.optDouble("stop_pct", 0.0).let { if (it.isNaN()) 0.0 else Math.abs(it) }.coerceIn(0.1, 50.0),
            objetivoPct = o.optDouble("target_pct", 0.0).let { if (it.isNaN()) 0.0 else Math.abs(it) }.coerceIn(0.1, 100.0),
            apal = o.optInt("leverage", 1).coerceIn(1, apalMax.coerceAtLeast(1)),
            razon = o.optString("reason", "").take(140)
        )
    }

    // ── parseo tolerante ──
    private fun json(txt: String): JSONObject? = try {
        val i = txt.indexOf('{'); val j = txt.lastIndexOf('}')
        if (i < 0 || j <= i) null else JSONObject(txt.substring(i, j + 1))
    } catch (e: Exception) { null }

    private fun leerRegimen(s: String?): Regimen? = if (s.isNullOrBlank()) null else try {
        val o = JSONObject(s)
        Regimen(o.optBoolean("aL", true), o.optBoolean("aS", true), o.optDouble("rf", 1.0),
            o.optInt("lev", 0), o.optBoolean("p", false), o.optString("why", ""), o.optLong("t", 0))
    } catch (e: Exception) { null }

    private fun guardarRegimen(r: Regimen): String = JSONObject().put("aL", r.permitirLargo).put("aS", r.permitirCorto)
        .put("rf", r.factorRiesgo).put("lev", r.apalMax).put("p", r.pausar).put("why", r.razon).put("t", r.t).toString()

    private const val SIST_SUP = """You are the risk manager of an automated paper-trading bot (virtual money, no real orders) that trades one pair.
From the analysis JSON and the bot's recent performance, set the operating regime for the next period (about an hour).
Be conservative when recent trades lose or the trend is choppy/against the bot; loosen up when the edge is clear.
Reply with ONLY a JSON object, no prose, no code fence:
{"allow_long": bool, "allow_short": bool, "risk_factor": number 0.3-1.5, "max_leverage": integer 1-50 (0 = no extra cap), "pause": bool, "reason": short string <=120 chars}
Use the data given; do not invent prices or news. This is educational, not financial advice."""

    private const val SIST_DEC = """You are the decision-maker of an automated futures paper-trading bot (virtual money, no real orders) on one pair.
Given the analysis JSON, the open position (if any) and recent performance, choose the action for THIS closed candle.
Prefer HOLD when the setup is unclear; only open with a real edge; respect the max leverage given; keep stops and targets sensible for the timeframe's volatility (ATR is in the JSON).
Reply with ONLY a JSON object, no prose, no code fence:
{"action": "OPEN_LONG" | "OPEN_SHORT" | "CLOSE" | "HOLD", "confidence": integer 0-100, "stop_pct": number >0 (stop distance from price in %), "target_pct": number >0 (target distance in %), "leverage": integer >=1, "reason": short string <=120 chars}
Use the data given; do not invent prices or news. This is educational, not financial advice."""
}
