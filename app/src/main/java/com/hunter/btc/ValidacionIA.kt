package com.hunter.btc

import kotlin.math.ln
import kotlin.math.max
import kotlin.math.min

/**
 * Banco walk-forward del motor IA: mide si ACIERTA, no si compila.
 *
 * Hasta ahora nada medía la calidad predictiva del bot: `Backtest` sólo cubre las
 * siete estrategias con nombre, y los tests de [AnalisisIA] y [ModeloIA] comprueban
 * mecánica (que los rasgos se firman, que la pérdida baja), no acierto. Aun así
 * [ModeloIA.confianzaAjustada] le da al modelo aprendido hasta el 60 % del voto, con
 * un peso que crece sólo por número de muestras y nunca por rendimiento. Esto es el
 * instrumento que faltaba para poder decir "esto mejora" con datos.
 *
 * Reglas del banco (las que evitan engañarse solo):
 *  - **Sin mirar al futuro**: la decisión en la vela i usa sólo velas ≤ i. Las velas
 *    posteriores se usan únicamente para RESOLVER el desenlace, nunca para decidir.
 *  - **Entrenar con el pasado, evaluar con el futuro**: una operación sólo entrena al
 *    modelo (y mueve los pesos) cuando ya se ha resuelto, y sólo influye en decisiones
 *    POSTERIORES a su resolución. Por eso hay una cola de pendientes.
 *  - **Casos independientes**: tras una señal se salta a su vela de resolución, así que
 *    no se solapan (el bot tampoco lleva dos posiciones a la vez en una moneda).
 *  - **Pesimista dentro de la vela**: si en la misma vela se tocan stop y objetivo, se
 *    cuenta el stop. Sin datos intravela no se puede saber el orden, y pasarse de
 *    optimista aquí es la forma clásica de inflar un backtest.
 *
 * Métricas de calidad predictiva (menor es mejor): log-loss y Brier, comparando tres
 * predictores sobre EL MISMO subconjunto: la tasa base del pasado, la confianza por
 * reglas y la probabilidad del modelo. Si el modelo no le gana a los dos, no aporta.
 */
object ValidacionIA {

    /** Una señal ya resuelta: lo que el motor predijo y lo que de verdad pasó. */
    class Caso(
        val indice: Int, val t: Long, val dir: Int,
        /** Confianza por reglas (0–95). */ val confReglas: Int,
        /** Probabilidad del modelo (0–1), o NaN si aún no tenía muestras para influir. */ val probModelo: Double,
        /** Tasa de acierto observada ANTES de este caso (línea base honesta). */ val probBase: Double,
        val gano: Boolean,
        /** Resultado neto tras comisiones, en % del precio de entrada. */ val pnlPct: Double,
        val barras: Int,
        /** Pasó el umbral de confianza; si no, es una señal "sombra" (sólo para medir). */ val tomada: Boolean,
    )

    class Informe(
        val casos: Int, val tomadas: Int, val ganadas: Int,
        val tasaAcierto: Double, val netoPct: Double, val esperanzaPct: Double, val drawdownPct: Double,
        /** Calidad de la confianza por reglas sobre TODOS los casos resueltos. */
        val logLossReglas: Double, val brierReglas: Double,
        /** Subconjunto en el que el modelo ya influía (la comparación justa se hace aquí). */
        val casosConModelo: Int,
        val logLossModelo: Double, val brierModelo: Double,
        val logLossReglasComp: Double, val brierReglasComp: Double,
        val logLossBase: Double, val brierBase: Double,
        val tasaBase: Double,
    ) {
        /**
         * El modelo sólo "aporta" si con muestras suficientes le gana en log-loss a la
         * confianza por reglas Y a la tasa base. Con menos de [MIN_COMPARABLE] casos no
         * se afirma nada: no hay con qué.
         */
        val modeloAporta: Boolean
            get() = casosConModelo >= MIN_COMPARABLE && logLossModelo < logLossReglasComp && logLossModelo < logLossBase

        fun resumen(): String = buildString {
            appendLine("Señales resueltas: $casos (tomadas $tomadas, acierto ${pct(tasaAcierto)})")
            appendLine("Neto ${"%+.2f".format(netoPct)} %  ·  esperanza ${"%+.3f".format(esperanzaPct)} %/op  ·  drawdown ${"%.2f".format(drawdownPct)} %")
            appendLine("Calidad predictiva (menor es mejor), sobre $casosConModelo casos comparables:")
            appendLine("  tasa base  log-loss ${"%.4f".format(logLossBase)}   Brier ${"%.4f".format(brierBase)}   (base ${pct(tasaBase)})")
            appendLine("  reglas     log-loss ${"%.4f".format(logLossReglasComp)}   Brier ${"%.4f".format(brierReglasComp)}")
            appendLine("  modelo     log-loss ${"%.4f".format(logLossModelo)}   Brier ${"%.4f".format(brierModelo)}")
            append(if (modeloAporta) "  → el modelo mejora a reglas y base" else "  → el modelo NO mejora a reglas y base (o faltan casos)")
        }
        private fun pct(x: Double) = if (x.isNaN()) "—" else "${"%.1f".format(x * 100)} %"
    }

    class Params(
        /** Velas mínimas para que el motor opine (igual que en producción). */ val minVelas: Int = 60,
        /** Ventana que se le pasa al motor, como hace el bot (251 velas). */ val ventana: Int = 251,
        /** Máximo de velas que se mantiene una operación antes de cerrarla a mercado. */ val maxBarras: Int = 48,
        /** Confianza mínima para considerar la señal "tomada". */ val umbral: Int = 60,
        val comisionIdaVuelta: Double = 2 * Simulador.COM_TAKER,
        val esCripto: Boolean = true,
        /** Entrenar también con las señales descartadas por umbral ("operaciones sombra"). */
        val entrenarConDescartadas: Boolean = false,
        /** Mover los pesos de familia como en producción. */ val pesosAdaptativos: Boolean = true,
    )

    /** Mínimo de casos comparables para pronunciarse sobre el modelo. */
    const val MIN_COMPARABLE = 20
    private const val EPS = 1e-6

    internal fun logLoss(p: Double, gano: Boolean): Double {
        val q = p.coerceIn(EPS, 1 - EPS)
        return if (gano) -ln(q) else -ln(1 - q)
    }
    internal fun brier(p: Double, gano: Boolean): Double {
        val q = p.coerceIn(0.0, 1.0); val y = if (gano) 1.0 else 0.0
        return (q - y) * (q - y)
    }

    internal class Desenlace(val gano: Boolean, val pnlPct: Double, val indiceFin: Int, val barras: Int)
    private class Pendiente(val finIdx: Int, val x: DoubleArray, val fac: List<Pair<String, Double>>,
                            val gano: Boolean, val entrenar: Boolean)

    /** Recorre [velas] hacia delante y devuelve el informe. Determinista: mismas velas → mismo informe. */
    fun evaluar(velas: List<GraficoPrecio.Vela>, p: Params = Params()): Informe = informe(casos(velas, p))

    /** El recorrido en sí; devuelve cada señal resuelta (para tests y diagnóstico). */
    internal fun casos(velas: List<GraficoPrecio.Vela>, p: Params = Params()): List<Caso> {
        val casos = ArrayList<Caso>()
        var pesos: MutableMap<String, Double> = HashMap()
        val modelo = ModeloIA.Pesos()
        val pendientes = ArrayList<Pendiente>()
        var vistos = 0; var ganados = 0          // tasa base, sólo con lo ya resuelto

        var i = p.minVelas
        while (i < velas.size - 1) {
            // 1) incorporar lo que YA se resolvió antes de esta vela (nunca lo de después)
            val quedan = ArrayList<Pendiente>(pendientes.size)
            for (q in pendientes) {
                if (q.finIdx > i) { quedan.add(q); continue }
                vistos++; if (q.gano) ganados++
                if (q.entrenar) {
                    ModeloIA.entrenar(modelo, q.x, q.gano)
                    if (p.pesosAdaptativos) pesos = PesosFactores.actualizar(pesos, q.fac, q.gano).toMutableMap()
                }
            }
            pendientes.clear(); pendientes.addAll(quedan)

            // 2) decidir con lo que se sabía en la vela i (ventana hacia atrás, como el bot)
            val desde = max(0, i + 1 - p.ventana)
            val cerradas = velas.subList(desde, i + 1)
            if (cerradas.size < p.minVelas) { i++; continue }
            val r = AnalisisIA.evaluar(AnalisisIA.Datos(cerradas, esCripto = p.esCripto), pesos)
            val dir = when (r.veredicto) {
                AnalisisIA.Veredicto.LONG -> 1; AnalisisIA.Veredicto.SHORT -> -1; else -> 0
            }
            val plan = r.plan
            if (dir == 0 || plan == null) { i++; continue }

            // 3) resolver el desenlace con las velas posteriores (sólo para la etiqueta)
            val d = resolver(velas, i, dir, plan, p)
            if (d == null) { i++; continue }

            // 4) registrar la predicción tal y como era ANTES de aprender de ella
            val fac = r.factores.filter { it.puntos != 0.0 }.map { it.nombre to it.puntos }
            val x = ModeloIA.rasgos(fac, dir)
            val prob = if (modelo.n >= ModeloIA.MIN_ENTRENADO) ModeloIA.probabilidad(modelo, x) else Double.NaN
            val base = if (vistos > 0) ganados.toDouble() / vistos else 0.5
            val tomada = r.confianza >= p.umbral
            casos.add(Caso(i, velas[i].t, dir, r.confianza, prob, base, d.gano, d.pnlPct, d.barras, tomada))

            // 5) encolar para que entrene cuando se resuelva (no antes)
            pendientes.add(Pendiente(d.indiceFin, x, fac, d.gano, tomada || p.entrenarConDescartadas))

            // casos independientes: se salta a la resolución, sin solapar operaciones
            i = max(i + 1, d.indiceFin)
        }
        return casos
    }

    /** Desenlace de entrar al cierre de [i] en dirección [dir] con el plan del motor. */
    internal fun resolver(v: List<GraficoPrecio.Vela>, i: Int, dir: Int, plan: AnalisisIA.Plan, p: Params): Desenlace? {
        val entrada = v[i].c.toDouble()
        if (entrada <= 0) return null
        val stop = plan.stop; val obj = plan.objetivo1
        // plan incoherente con la dirección: no se puede resolver de forma honesta
        if (dir > 0 && !(stop < entrada && obj > entrada)) return null
        if (dir < 0 && !(stop > entrada && obj < entrada)) return null
        val fin = min(i + p.maxBarras, v.size - 1)
        for (j in i + 1..fin) {
            val hi = v[j].h.toDouble(); val lo = v[j].l.toDouble()
            val tocaStop = if (dir > 0) lo <= stop else hi >= stop
            val tocaObj = if (dir > 0) hi >= obj else lo <= obj
            // ambos en la misma vela → se cuenta el stop (pesimista a propósito)
            if (tocaStop) return Desenlace(false, neto(dir, entrada, stop, p), j, j - i)
            if (tocaObj) return Desenlace(true, neto(dir, entrada, obj, p), j, j - i)
        }
        val px = v[fin].c.toDouble()
        val r = neto(dir, entrada, px, p)
        return Desenlace(r > 0, r, fin, fin - i)
    }

    private fun neto(dir: Int, entrada: Double, salida: Double, p: Params): Double =
        (salida - entrada) / entrada * dir * 100 - p.comisionIdaVuelta * 100

    private fun informe(casos: List<Caso>): Informe {
        if (casos.isEmpty())
            return Informe(0, 0, 0, Double.NaN, 0.0, Double.NaN, 0.0,
                Double.NaN, Double.NaN, 0, Double.NaN, Double.NaN, Double.NaN, Double.NaN, Double.NaN, Double.NaN, Double.NaN)

        val tomadas = casos.filter { it.tomada }
        var acum = 0.0; var pico = 0.0; var dd = 0.0
        for (c in tomadas) { acum += c.pnlPct; pico = max(pico, acum); dd = max(dd, pico - acum) }
        val ganadas = tomadas.count { it.gano }

        fun media(xs: List<Double>) = if (xs.isEmpty()) Double.NaN else xs.sum() / xs.size
        val llReglas = media(casos.map { logLoss(it.confReglas / 100.0, it.gano) })
        val brReglas = media(casos.map { brier(it.confReglas / 100.0, it.gano) })

        val comp = casos.filter { !it.probModelo.isNaN() }     // subconjunto donde el modelo influía
        return Informe(
            casos = casos.size, tomadas = tomadas.size, ganadas = ganadas,
            tasaAcierto = if (tomadas.isEmpty()) Double.NaN else ganadas.toDouble() / tomadas.size,
            netoPct = acum, esperanzaPct = if (tomadas.isEmpty()) Double.NaN else acum / tomadas.size, drawdownPct = dd,
            logLossReglas = llReglas, brierReglas = brReglas,
            casosConModelo = comp.size,
            logLossModelo = media(comp.map { logLoss(it.probModelo, it.gano) }),
            brierModelo = media(comp.map { brier(it.probModelo, it.gano) }),
            logLossReglasComp = media(comp.map { logLoss(it.confReglas / 100.0, it.gano) }),
            brierReglasComp = media(comp.map { brier(it.confReglas / 100.0, it.gano) }),
            logLossBase = media(comp.map { logLoss(it.probBase, it.gano) }),
            brierBase = media(comp.map { brier(it.probBase, it.gano) }),
            tasaBase = if (comp.isEmpty()) Double.NaN else comp.count { it.gano }.toDouble() / comp.size,
        )
    }
}
