package com.hunter.btc

import org.json.JSONArray
import org.json.JSONObject

/**
 * Exchange de pruebas (spot y futuros perpetuos) con una moneda virtual, VUSD
 * (1 VUSD = 1 USD de referencia), y precios reales. VUSD no tiene valor, no sale
 * del teléfono y no se puede convertir en nada real: vive en este objeto y se
 * guarda como JSON en las preferencias privadas de la app (sin copia en la nube).
 *
 * Como un exchange: dos cuentas (Spot y Futuros) con transferencias entre ellas,
 * depósitos y retiros de prueba, libro de movimientos, orden mínima de 5 VUSD.
 *  - Spot: comisión 0,1 %. Órdenes límite, stop, stop-límite, trailing stop y OCO
 *    (TP/SL de una tenencia). Convert instantáneo con 0,2 % de diferencial.
 *  - Futuros: margen aislado o cruzado, modo one-way (las órdenes opuestas reducen
 *    la posición y las del mismo lado se suman) o hedge (long y short a la vez),
 *    1–125x, taker 0,05 %, maker 0,02 %, mantenimiento 0,5 %, funding 0,01 % cada
 *    8 h (00/08/16 UTC; los long pagan). Órdenes reduce-only. Liquidación aislada:
 *    se pierde el margen; cruzada: se pierde todo el saldo de Futuros.
 *  - TP/SL salen al precio fijado (taker); si en el mismo tramo se tocan TP y SL se
 *    asume SL (criterio conservador). Stop y trailing se ejecutan al disparo (taker).
 *  - Earn flexible: 5 % TAE sobre VUSD, abonado cada día a las 00:00 UTC.
 *  - Bots: DCA (compra periódica), grid (compra/venta entre dos precios) e IA (futuros
 *    con las señales del motor local de AnalisisIA, una decisión por vela cerrada).
 */
class Simulador {

    enum class Mercado { SPOT, FUT }
    enum class TipoOrden { LIMIT, STOP, STOP_LIMIT, TRAIL }

    class Posicion(val id: Long, val clave: String, val activo: String, val simbolo: String, val long: Boolean,
                   var entrada: Double, var qty: Double, var margen: Double, var apal: Int,
                   var tp: Double, var sl: Double, val abierta: Long, var funding: Double = 0.0, var ultFunding: Long = abierta,
                   val cruzado: Boolean = false) {
        /** Scalping: TP escalonados [precio, cantidad], trailing (% del precio), break-even al tocar el TP1. */
        val escalones = ArrayList<DoubleArray>()
        var trailPct = 0.0; var extremo = 0.0; var beTp1 = false
        /** Máximo y mínimo vistos con la posición abierta (MAE/MFE). */
        var maxP = entrada; var minP = entrada
        val nocional get() = entrada * qty
        fun pnl(precio: Double) = (precio - entrada) * qty * (if (long) 1 else -1)
        /** Margen aislado: se liquida cuando la pérdida deja el margen en el de mantenimiento. */
        val liquidacion: Double get() = (margen - MANT * nocional) / qty.coerceAtLeast(1e-18) * (if (long) -1 else 1) + entrada
    }

    class Tenencia(val clave: String, val activo: String, val simbolo: String, var qty: Double, var coste: Double)

    /**
     * Orden pendiente. Spot: compra con [importe] VUSD o venta de [qty]. Futuros:
     * [importe] = margen, o [qty] a reducir si [reduce]. [precio] es el límite;
     * [disparo] el precio de activación (stop); [callback] la distancia del trailing
     * (0,01 = 1 %) medida desde [extremo]. Las órdenes con el mismo [grupo] son OCO.
     */
    class Orden(val id: Long, val mercado: Mercado, val clave: String, val activo: String, val simbolo: String,
                val compra: Boolean, var precio: Double, val importe: Double, val qty: Double, val apal: Int,
                val tp: Double, val sl: Double, val creada: Long, var reservado: Double,
                var tipo: TipoOrden = TipoOrden.LIMIT, val disparo: Double = 0.0, val callback: Double = 0.0, var extremo: Double = 0.0,
                val grupo: Long = 0, val reduce: Boolean = false, val cruzado: Boolean = false) {
        /** Plan de scalping que se aplica al llenarse ([Plan.aTexto]) y caducidad (s, 0 = nunca). */
        var plan: String = ""; var expira: Long = 0
    }

    class Operacion(val t: Long, val mercado: Mercado, val simbolo: String, val lado: String, val entrada: Double,
                    val salida: Double, val qty: Double, val pnl: Double, val comision: Double, val motivo: String,
                    /** Nota del diario (texto libre; las #etiquetas sirven para agrupar). */ var nota: String = "") {
        /** Cierres de futuros: duración (s) y MAE/MFE (% del precio de entrada, en contra / a favor). */
        var dur: Long = 0; var mae: Double = 0.0; var mfe: Double = 0.0
        /**
         * Bot IA dueño de la posición al cerrarse (0 = sin dueño, o registro anterior a
         * este campo). Sin él, el aprendizaje emparejaba los cierres sólo por símbolo y
         * dos bots sobre la misma moneda podían entrenar con el resultado del otro.
         */
        var botId: Long = 0
    }

    /**
     * Plan de una entrada de scalping: TP y SL en % del precio; TP1/TP2 escalonados
     * ([tp1Pct] % del precio cerrando [tp1Frac] de la posición…); trailing en %;
     * break-even al tocar el TP1.
     */
    data class Plan(val tpPct: Double, val slPct: Double, val tp1Pct: Double = 0.0, val tp1Frac: Double = 0.0,
                    val tp2Pct: Double = 0.0, val tp2Frac: Double = 0.0, val trailPct: Double = 0.0, val be: Boolean = false) {
        fun aTexto() = listOf(tpPct, slPct, tp1Pct, tp1Frac, tp2Pct, tp2Frac, trailPct, if (be) 1.0 else 0.0).joinToString(",")
        companion object {
            fun de(s: String): Plan? = s.split(",").mapNotNull { it.toDoubleOrNull() }.takeIf { it.size == 8 }?.let {
                Plan(it[0], it[1], it[2], it[3], it[4], it[5], it[6], it[7] > 0) }
        }
    }

    /** Movimiento de la cuenta: Deposit, Withdraw, Transfer, Funding, Margin, Earn… [importe] con signo para [cuenta]. */
    class Movimiento(val t: Long, val tipo: String, val cuenta: Mercado, val importe: Double, val nota: String)

    /** Bot de prueba. DCA: compra [importe] cada [cadaSeg]. Grid: [n] celdas entre [lo] y [hi]. */
    class Bot(val id: Long, val tipo: String, val clave: String, val activo: String, val simbolo: String, val creado: Long,
              val importe: Double = 0.0, val cadaSeg: Long = 0, var proximo: Long = 0, var compras: Int = 0, var gastado: Double = 0.0,
              val lo: Double = 0.0, val hi: Double = 0.0, val n: Int = 0, val inversion: Double = 0.0,
              var caja: Double = 0.0, var base: Double = 0.0, val conBase: BooleanArray = BooleanArray(0), val qtyCelda: DoubleArray = DoubleArray(0),
              var beneficio: Double = 0.0, var operaciones: Int = 0,
              /** Bot IA: temporalidad, confianza mínima (%), apalancamiento máximo, posición abierta y última vela decidida. */
              val iv: String = "", val umbral: Int = 0, val apalMax: Int = 0, var posId: Long = 0, var ultVela: Long = 0,
              var ganadas: Int = 0,
              /** Bot de estrategia: nombre de [Backtest.Estrategia] ("" = motor IA). */ val modo: String = "",
              /** Bots nuevos: parámetros, estado y cesta (rebalanceo: JSON [{c,a,s,w}]). */
              val par: DoubleArray = DoubleArray(0), val est: DoubleArray = DoubleArray(0), val cesta: String = "",
              /** Bot multi-activo: id del bot "MULTI" padre (0 = bot normal/independiente). Los hijos se ocultan en la lista. */
              var padre: Long = 0) {
        fun nivel(i: Int) = lo + (hi - lo) * i / n
        fun valor(precio: Double) = caja + base * precio
        /** Grid de futuros: caja + PnL abierto de cada celda (entrada en [est], cantidad con signo en [qtyCelda]). */
        fun valorFGrid(precio: Double): Double { var v = caja; for (i in 0 until n) if (conBase[i]) v += qtyCelda[i] * (precio - est[i]); return v }
        /** Rebalanceo: activos de la cesta (clave, activo JSON, símbolo, peso). */
        fun activosCesta(): List<Cesto> = try { val a = JSONArray(cesta)
            (0 until a.length()).map { val o = a.getJSONObject(it); Cesto(o.getString("c"), o.optString("a"), o.getString("s"), o.getDouble("w")) }
        } catch (e: Exception) { emptyList() }
    }
    class Cesto(val clave: String, val activo: String, val simbolo: String, val peso: Double)

    /** VUSD libres en cada cuenta. */
    var spot = BIENVENIDA; private set
    var fut = BIENVENIDA; private set
    /** Depósitos menos retiros: base para medir el rendimiento. */
    var netoDepositado = 2 * BIENVENIDA; private set
    /** Modo hedge (long y short del mismo par a la vez); si no, one-way. */
    var hedge = false; private set
    var earn = 0.0; private set
    var earnIntereses = 0.0; private set
    private var earnDia = 0L
    val movimientos = ArrayList<Movimiento>()
    val posiciones = ArrayList<Posicion>()
    val tenencias = ArrayList<Tenencia>()
    val ordenes = ArrayList<Orden>()
    val historial = ArrayList<Operacion>()
    val bots = ArrayList<Bot>()
    /** Último precio visto por activo (clave → precio). */
    val precios = HashMap<String, Double>()
    /** Tasa de funding real por par (Binance Futures); sin dato se usa [FUNDING]. */
    val tasaFunding = HashMap<String, Double>()
    /** Último instante (s) procesado por activo, para no reprocesar velas. */
    val revisado = HashMap<String, Long>()
    private var sigId = 1L
    private val costeRes = HashMap<Long, Double>()   // id de orden de venta spot → coste medio reservado

    /** Avisos de lo que ha pasado (llenados, TP, SL, liquidaciones, bots); la UI los vacía. */
    val eventos = ArrayList<String>()

    /** Límite de pérdida diaria en futuros (VUSD, 0 = sin límite): al llegar no se abren posiciones hasta las 00:00 UTC. */
    var limiteDia = 0.0
    fun resultadoHoy(t: Long = ahora()) = resultadoFut(historial.filter { it.t >= t - t % 86_400 })
    fun bloqueadoHoy(t: Long = ahora()) = motivoBloqueo(t) != null

    companion object {
        const val MONEDA = "VUSD"
        /** Depósito de bienvenida en cada cuenta al abrir o reiniciar. */
        const val BIENVENIDA = 10_000.0
        const val MIN_ORDEN = 5.0
        const val MAX_DEPOSITO = 1_000_000.0
        const val COM_SPOT = 0.001
        const val COM_TAKER = 0.0005
        const val COM_MAKER = 0.0002
        /** R mínima del bot IA como múltiplo del coste ida y vuelta (comisiones + funding): el stop no puede
         *  quedar tan pegado que las comisiones se coman una fracción grande del riesgo. 8× ≈ 0.8–1 % del precio. */
        const val MIN_R_COM = 8.0
        const val MANT = 0.005
        const val FUNDING = 0.0001
        const val FUNDING_SEG = 8 * 3600L
        const val APR_EARN = 0.05
        const val SPREAD_CONVERT = 0.002

        fun liquidacionDe(entrada: Double, apal: Int, long: Boolean): Double =
            if (long) entrada * (1 - 1.0 / apal + MANT) else entrada * (1 + 1.0 / apal - MANT)

        fun deJson(s: String?): Simulador = Simulador().apply { cargar(s) }

        /** Resultado neto de operaciones de futuros: PnL de los cierres menos comisiones de apertura. */
        fun resultadoFut(ops: List<Operacion>) = ops.filter { it.mercado == Mercado.FUT }.sumOf { if (it.lado.startsWith("Open")) -it.comision else it.pnl }

        /**
         * Margen escalado por la confianza: a la confianza mínima usa la mitad del
         * [base]; sube hasta 1,5× cuando la confianza es máxima. Así el bot arriesga
         * más en sus mejores señales y menos en las justas.
         */
        fun margenPorConfianza(base: Double, confianza: Int, umbral: Int): Double {
            val lo = umbral.coerceIn(1, 99); val f = ((confianza - lo).toDouble() / (100 - lo)).coerceIn(0.0, 1.0)
            return base * (0.5 + f)
        }
    }

    private fun nuevoId() = sigId++
    private fun dir(long: Boolean) = if (long) 1 else -1

    // ── Valoración ──
    fun precio(clave: String) = precios[clave] ?: 0.0
    fun pnlNoRealizado() = posiciones.sumOf { p -> precios[p.clave]?.let { p.pnl(it) } ?: 0.0 }
    fun valorSpot() = tenencias.sumOf { it.qty * (precios[it.clave] ?: (it.coste / it.qty.coerceAtLeast(1e-18))) }
    fun valorBots() = bots.sumOf { b ->
        val p = precios[b.clave] ?: 0.0
        when (b.tipo) {
            "GRID", "DCAM", "MM" -> b.valor(p)
            "FGRID" -> b.valorFGrid(p).coerceAtLeast(0.0)
            "REBAL" -> b.caja + b.activosCesta().withIndex().sumOf { (k, c) -> b.est[k] * (precios[c.clave] ?: 0.0) }
            else -> 0.0
        }
    }
    /** Patrimonio: saldos + reservado en órdenes + márgenes + PnL abierto + spot + Earn + bots. */
    fun patrimonio() = spot + fut + earn + ordenes.sumOf { o ->
        if (o.mercado == Mercado.SPOT && !o.compra) o.reservado * (precios[o.clave] ?: o.precio) else o.reservado } +
            posiciones.sumOf { it.margen } + pnlNoRealizado() + valorSpot() + valorBots()

    fun rendimiento() = patrimonio() - netoDepositado
    fun reservado(m: Mercado) = ordenes.filter { it.mercado == m && (m == Mercado.FUT || it.compra) }.sumOf { it.reservado }

    /** Precio de liquidación: aislado con su margen; cruzado con todo el saldo de Futuros. */
    fun liquidacion(p: Posicion): Double {
        if (!p.cruzado) return p.liquidacion
        val cruz = posiciones.filter { it.cruzado }
        val e = fut + cruz.sumOf { it.margen + it.pnl(precios[it.clave] ?: it.entrada) }
        val m = cruz.sumOf { MANT * it.nocional }
        val pc = precios[p.clave] ?: p.entrada
        return (pc + (m - e) / (dir(p.long) * p.qty.coerceAtLeast(1e-18))).coerceAtLeast(0.0)
    }

    // ── Cuenta: depósitos, retiros y transferencias de prueba ──
    fun depositar(cuenta: Mercado, x: Double, t: Long = ahora()): String? {
        if (x <= 0 || x.isNaN()) return "Enter an amount"
        if (x > MAX_DEPOSITO) return "Max ${fmtSim(MAX_DEPOSITO)} $MONEDA per deposit"
        if (cuenta == Mercado.SPOT) spot += x else fut += x
        netoDepositado += x; movimientos.add(Movimiento(t, "Deposit", cuenta, x, "Test funds")); return null
    }
    fun retirar(cuenta: Mercado, x: Double, t: Long = ahora()): String? {
        val libre = if (cuenta == Mercado.SPOT) spot else fut
        if (x <= 0 || x.isNaN()) return "Enter an amount"
        if (x > libre + 1e-9) return "Only ${fmtSim(libre)} $MONEDA available"
        val q = minOf(x, libre)
        if (cuenta == Mercado.SPOT) spot -= q else fut -= q
        netoDepositado -= q; movimientos.add(Movimiento(t, "Withdraw", cuenta, -q, "Removed from the test account")); return null
    }
    fun transferir(desde: Mercado, x: Double, t: Long = ahora()): String? {
        val libre = if (desde == Mercado.SPOT) spot else fut
        if (x <= 0 || x.isNaN()) return "Enter an amount"
        if (x > libre + 1e-9) return "Only ${fmtSim(libre)} $MONEDA available"
        val q = minOf(x, libre)
        if (desde == Mercado.SPOT) { spot -= q; fut += q } else { fut -= q; spot += q }
        val hacia = if (desde == Mercado.SPOT) Mercado.FUT else Mercado.SPOT
        movimientos.add(Movimiento(t, "Transfer", desde, -q, "To ${nombre(hacia)}"))
        movimientos.add(Movimiento(t, "Transfer", hacia, q, "From ${nombre(desde)}")); return null
    }
    fun nombre(m: Mercado) = if (m == Mercado.SPOT) "Spot" else "Futures"

    fun ponerHedge(h: Boolean): String? {
        if (h == hedge) return null
        if (posiciones.isNotEmpty() || ordenes.any { it.mercado == Mercado.FUT }) return "Close all futures positions and orders before changing the position mode"
        hedge = h; return null
    }

    // ── Spot ──
    private fun anadirTenencia(clave: String, activo: String, simbolo: String, qty: Double, coste: Double) {
        val h = tenencias.firstOrNull { it.clave == clave }
        if (h == null) tenencias.add(Tenencia(clave, activo, simbolo, qty, coste)) else { h.qty += qty; h.coste += coste }
    }

    /** Compra con [usdt] VUSD. [prefinanciado]: el dinero ya salió de Spot (orden pendiente). */
    fun comprarSpot(clave: String, activo: String, simbolo: String, usdt: Double, precio: Double, maker: Boolean = false, t: Long = ahora(),
                    prefinanciado: Boolean = maker, motivo: String? = null): String? {
        if (usdt <= 0 || precio <= 0) return "Enter an amount"
        if (!prefinanciado && usdt < MIN_ORDEN) return "Minimum order is ${fmtSim(MIN_ORDEN)} $MONEDA"
        if (!prefinanciado && usdt > spot + 1e-9) return "Not enough $MONEDA in Spot"
        if (!prefinanciado) spot -= usdt
        val qty = usdt / precio * (1 - COM_SPOT)
        anadirTenencia(clave, activo, simbolo, qty, usdt)
        historial.add(Operacion(t, Mercado.SPOT, simbolo, "Buy", precio, 0.0, qty, 0.0, usdt * COM_SPOT, motivo ?: if (maker) "Limit" else "Market"))
        precios[clave] = precios[clave] ?: precio
        return null
    }

    /** Vende [qty]; con [costeReservado] la cantidad ya se apartó de la tenencia (orden pendiente) a ese coste medio. */
    fun venderSpot(clave: String, qty: Double, precio: Double, motivo: String = "Market", t: Long = ahora(), costeReservado: Double? = null): String? {
        val yaReservado = costeReservado != null
        val h = tenencias.firstOrNull { it.clave == clave } ?: return "Nothing to sell"
        if (qty <= 0 || precio <= 0) return "Enter an amount"
        if (!yaReservado && qty > h.qty * (1 + 1e-9)) return "Not enough ${h.simbolo}"
        if (!yaReservado && qty * precio < MIN_ORDEN && qty < h.qty * (1 - 1e-9)) return "Minimum order is ${fmtSim(MIN_ORDEN)} $MONEDA"
        val q = if (yaReservado) qty else minOf(qty, h.qty)
        val bruto = q * precio; val com = bruto * COM_SPOT
        val costeMedio = costeReservado ?: (h.coste / h.qty)
        val coste = costeMedio * q
        if (!yaReservado) { h.coste -= coste; h.qty -= q }
        spot += bruto - com
        historial.add(Operacion(t, Mercado.SPOT, h.simbolo, "Sell", costeMedio, precio, q, bruto - com - coste, com, motivo))
        limpiarTenencia(clave)
        return null
    }
    private fun limpiarTenencia(clave: String) {
        val h = tenencias.firstOrNull { it.clave == clave } ?: return
        if (h.qty <= 1e-12 && ordenes.none { it.clave == clave && it.mercado == Mercado.SPOT && !it.compra }) tenencias.remove(h)
    }

    /**
     * Convert instantáneo (sin libro): de VUSD o de una tenencia a otra cripto o a
     * VUSD, a precio de mercado con [SPREAD_CONVERT] de diferencial y sin comisión.
     * [desde]/[hacia] = null es VUSD. [cantidad] en unidades de lo que se entrega.
     */
    fun convertir(desde: String?, cantidad: Double, pDesde: Double, hacia: Triple<String, String, String>?, pHacia: Double, t: Long = ahora()): String? {
        if (cantidad <= 0 || cantidad.isNaN()) return "Enter an amount"
        if (desde == null && hacia == null) return "Choose two different assets"
        if (desde != null && desde == hacia?.first) return "Choose two different assets"
        if ((desde != null && pDesde <= 0) || (hacia != null && pHacia <= 0)) return "Price not available"
        val valor = if (desde == null) cantidad else cantidad * pDesde
        if (valor < MIN_ORDEN) return "Minimum convert is ${fmtSim(MIN_ORDEN)} $MONEDA"
        val recibe: Double = valor * (1 - SPREAD_CONVERT)
        var simDesde = MONEDA; var coste = cantidad
        if (desde == null) { if (cantidad > spot + 1e-9) return "Not enough $MONEDA in Spot"; spot -= minOf(cantidad, spot) }
        else {
            val h = tenencias.firstOrNull { it.clave == desde } ?: return "Nothing to convert"
            if (cantidad > h.qty * (1 + 1e-9)) return "Not enough ${h.simbolo}"
            val q = minOf(cantidad, h.qty); coste = h.coste / h.qty * q
            h.qty -= q; h.coste -= coste; simDesde = h.simbolo; precios[desde] = pDesde
        }
        if (hacia == null) {
            spot += recibe
            historial.add(Operacion(t, Mercado.SPOT, simDesde, "Convert to $MONEDA", coste / cantidad, pDesde, cantidad, recibe - coste, valor * SPREAD_CONVERT, "Convert"))
        } else {
            val q = recibe / pHacia
            anadirTenencia(hacia.first, hacia.second, hacia.third, q, if (desde == null) cantidad else coste)
            precios[hacia.first] = pHacia
            if (desde != null) historial.add(Operacion(t, Mercado.SPOT, simDesde, "Convert to ${hacia.third}", coste / cantidad, pDesde, cantidad,
                valor - coste, valor * SPREAD_CONVERT, "Convert"))
            historial.add(Operacion(t, Mercado.SPOT, hacia.third, "Convert from $simDesde", pHacia, 0.0, q, 0.0, valor * SPREAD_CONVERT, "Convert"))
        }
        if (desde != null) limpiarTenencia(desde)
        return null
    }

    // ── Futuros ──
    /**
     * Abre (o, en one-way, suma o reduce) una posición. [maker] decide la comisión;
     * [prefinanciado] indica que margen y comisión ya salieron de Futuros (orden pendiente).
     */
    fun abrirFuturo(clave: String, activo: String, simbolo: String, long: Boolean, margen: Double, apal: Int, precio: Double,
                    tp: Double = 0.0, sl: Double = 0.0, maker: Boolean = false, t: Long = ahora(),
                    prefinanciado: Boolean = maker, cruzado: Boolean = false): String? {
        if (margen <= 0 || precio <= 0) return "Enter a margin amount"
        if (apal !in 1..125) return "Leverage must be 1–125x"
        if (!prefinanciado && (hedge || posiciones.none { it.clave == clave && it.long != long })) motivoBloqueo(t)?.let { return it }
        val nocional = margen * apal; val com = nocional * (if (maker) COM_MAKER else COM_TAKER)
        if (!prefinanciado && nocional < MIN_ORDEN) return "Minimum position is ${fmtSim(MIN_ORDEN)} $MONEDA notional"
        if (!prefinanciado && margen + com > fut + 1e-9) return "Not enough $MONEDA in Futures (margin + fee)"
        val liq = liquidacionDe(precio, apal, long)
        if (tp > 0 && (if (long) tp <= precio else tp >= precio)) return "Take-profit must be ${if (long) "above" else "below"} entry"
        if (sl > 0 && (if (long) sl >= precio else sl <= precio)) return "Stop-loss must be ${if (long) "below" else "above"} entry"
        if (!cruzado && sl > 0 && (if (long) sl <= liq else sl >= liq)) return "Stop-loss is beyond the liquidation price"
        if (!prefinanciado) fut -= margen + com
        val qtyTotal = nocional / precio
        var qty = qtyTotal
        // One-way: una orden contraria primero reduce lo abierto en el otro lado.
        if (!hedge) for (op in posiciones.filter { it.clave == clave && it.long != long }.toList()) {
            if (qty <= 1e-12) break
            val q = minOf(qty, op.qty)
            cerrarFuturo(op.id, precio, "Reduced by opposite order", t, q / op.qty)
            qty -= q
        }
        val usado = (qty / qtyTotal).coerceIn(0.0, 1.0)
        if (usado < 1.0) fut += (margen + com) * (1 - usado)       // lo que solo redujo no usa margen ni paga apertura
        if (qty <= 1e-12) { precios[clave] = precios[clave] ?: precio; return null }
        val m = margen * usado; val c = com * usado
        val misma = if (hedge) null else posiciones.firstOrNull { it.clave == clave && it.long == long && it.cruzado == cruzado }
        if (misma != null) {
            misma.entrada = (misma.entrada * misma.qty + precio * qty) / (misma.qty + qty)
            misma.qty += qty; misma.margen += m
            misma.apal = Math.round(misma.nocional / misma.margen).toInt().coerceIn(1, 125)
            if (tp > 0) misma.tp = tp; if (sl > 0) misma.sl = sl
        } else posiciones.add(Posicion(nuevoId(), clave, activo, simbolo, long, precio, qty, m, apal, tp, sl, t, cruzado = cruzado))
        historial.add(Operacion(t, Mercado.FUT, simbolo, (if (long) "Open long " else "Open short ") + "${apal}x" + if (cruzado) " cross" else "",
            precio, 0.0, qty, 0.0, c, if (maker) "Limit" else "Market"))
        precios[clave] = precios[clave] ?: precio
        return null
    }

    /** Duración, MAE/MFE y bot dueño del último cierre de [p]. */
    private fun metricas(p: Posicion, t: Long) {
        val h = historial.lastOrNull() ?: return
        val e = p.entrada.coerceAtLeast(1e-18)
        h.dur = (t - p.abierta).coerceAtLeast(0)
        if (p.long) { h.mfe = (p.maxP / e - 1) * 100; h.mae = (p.minP / e - 1) * 100 }
        else { h.mfe = (1 - p.minP / e) * 100; h.mae = (1 - p.maxP / e) * 100 }
        h.botId = duenoIA(p.id)
    }

    /** Bot IA que tiene abierta la posición [posId] (0 si ninguno). Válido hasta que [cuentaBot] limpia posId. */
    private fun duenoIA(posId: Long): Long = bots.firstOrNull { it.tipo == "IA" && it.posId == posId }?.id ?: 0L

    /** Cierra la posición entera o una [fraccion] (0–1) a mercado. */
    fun cerrarFuturo(id: Long, precio: Double, motivo: String = "Close", t: Long = ahora(), fraccion: Double = 1.0) {
        val p = posiciones.firstOrNull { it.id == id } ?: return
        val lado = "${if (p.long) "Long" else "Short"} ${p.apal}x" + if (p.cruzado) " cross" else ""
        if (fraccion < 0.999 && motivo != "Liquidated") {
            val f = fraccion.coerceIn(1e-9, 0.999); val q = p.qty * f; val m = p.margen * f
            val pnl = p.pnl(precio) * f; val com = precio * q * COM_TAKER
            fut += (m + pnl - com).coerceAtLeast(0.0)
            p.qty -= q; p.margen -= m
            historial.add(Operacion(t, Mercado.FUT, p.simbolo, lado, p.entrada, precio, q, pnl - com,
                com, if (motivo == "Close") "Close ${Math.round(f * 100)}%" else motivo))
            metricas(p, t)
            bots.firstOrNull { it.tipo == "IA" && it.posId == id }?.let { it.beneficio += pnl - com }   // PnL del parcial al bot
            return
        }
        posiciones.remove(p)
        if (motivo == "Liquidated") {
            historial.add(Operacion(t, Mercado.FUT, p.simbolo, lado, p.entrada, precio, p.qty, -p.margen + p.funding, 0.0, motivo))
            metricas(p, t)
            cuentaBot(p.id, -p.margen + p.funding)
            return
        }
        val pnl = p.pnl(precio); val com = precio * p.qty * COM_TAKER
        fut += (p.margen + pnl - com).coerceAtLeast(0.0)
        historial.add(Operacion(t, Mercado.FUT, p.simbolo, lado, p.entrada, precio, p.qty, pnl - com + p.funding, com, motivo))
        metricas(p, t)
        cuentaBot(p.id, pnl - com + p.funding)
    }

    /** Liquidación cruzada: se cierran todas las posiciones cruzadas y se pierde el saldo de Futuros. */
    private fun liquidarCruzado(clave: String, precio: Double, t: Long) {
        val cruz = posiciones.filter { it.cruzado }
        for (p in cruz) {
            posiciones.remove(p)
            val px = if (p.clave == clave) precio else precios[p.clave] ?: p.entrada
            historial.add(Operacion(t, Mercado.FUT, p.simbolo, "${if (p.long) "Long" else "Short"} ${p.apal}x cross", p.entrada, px, p.qty,
                -p.margen + p.funding, 0.0, "Liquidated").apply { botId = duenoIA(p.id) })
        }
        if (fut > 0) movimientos.add(Movimiento(t, "Liquidation", Mercado.FUT, -fut, "Cross margin liquidation"))
        fut = 0.0
    }

    /** Cierra hasta [qty] (0 = todo) de las posiciones long ([cierraLong]) o short de un par. */
    private fun reducirFuturo(clave: String, cierraLong: Boolean, qty: Double, precio: Double, motivo: String, t: Long): Boolean {
        val ps = posiciones.filter { it.clave == clave && it.long == cierraLong }
        if (ps.isEmpty()) return false
        var resto = if (qty <= 0) Double.MAX_VALUE else qty
        for (p in ps) { if (resto <= 1e-12) break; val q = minOf(resto, p.qty); cerrarFuturo(p.id, precio, motivo, t, q / p.qty); resto -= q }
        return true
    }

    /** Añade margen aislado desde la cuenta de Futuros (aleja la liquidación). */
    fun agregarMargen(id: Long, x: Double, t: Long = ahora()): String? {
        val p = posiciones.firstOrNull { it.id == id } ?: return "Position closed"
        if (p.cruzado) return "Cross positions already use the whole Futures balance"
        if (x <= 0) return "Enter an amount"; if (x > fut + 1e-9) return "Only ${fmtSim(fut)} $MONEDA in Futures"
        val q = minOf(x, fut); fut -= q; p.margen += q
        if (p.sl > 0 && (if (p.long) p.sl <= p.liquidacion else p.sl >= p.liquidacion)) p.sl = 0.0
        movimientos.add(Movimiento(t, "Margin", Mercado.FUT, -q, "Added to ${if (p.long) "long" else "short"} ${p.simbolo} #${p.id}"))
        return null
    }

    fun ponerTpSl(id: Long, tp: Double, sl: Double): String? {
        val p = posiciones.firstOrNull { it.id == id } ?: return "Position closed"
        val ref = precios[p.clave] ?: p.entrada
        if (tp > 0 && (if (p.long) tp <= ref else tp >= ref)) return "Take-profit must be ${if (p.long) "above" else "below"} the current price"
        if (sl > 0 && (if (p.long) sl >= ref else sl <= ref)) return "Stop-loss must be ${if (p.long) "below" else "above"} the current price"
        val liq = liquidacion(p)
        if (sl > 0 && (if (p.long) sl <= liq else sl >= liq)) return "Stop-loss is beyond the liquidation price"
        p.tp = tp; p.sl = sl; return null
    }

    // ── Órdenes pendientes ──
    fun ordenLimite(mercado: Mercado, clave: String, activo: String, simbolo: String, compra: Boolean, precio: Double,
                    importe: Double, qty: Double, apal: Int, tp: Double, sl: Double, t: Long = ahora()): String? =
        nuevaOrden(mercado, clave, activo, simbolo, compra, TipoOrden.LIMIT, precio, 0.0, 0.0, importe, qty, apal, tp, sl, t = t)

    /**
     * Crea una orden pendiente de cualquier tipo. [ref] es el precio actual (para
     * validar stops y arrancar el trailing). Devuelve un error o null.
     */
    fun nuevaOrden(mercado: Mercado, clave: String, activo: String, simbolo: String, compra: Boolean, tipo: TipoOrden,
                   precio: Double, disparo: Double, callback: Double, importe: Double, qty: Double, apal: Int, tp: Double, sl: Double,
                   reduce: Boolean = false, cruzado: Boolean = false, ref: Double = precios[clave] ?: 0.0, t: Long = ahora()): String? {
        when (tipo) {
            TipoOrden.LIMIT -> if (precio <= 0) return "Enter a limit price"
            TipoOrden.STOP, TipoOrden.STOP_LIMIT -> {
                if (disparo <= 0) return "Enter a trigger price"
                if (tipo == TipoOrden.STOP_LIMIT && precio <= 0) return "Enter a limit price"
                if (ref > 0 && (if (compra) disparo <= ref else disparo >= ref))
                    return "A ${if (compra) "buy" else "sell"} stop must trigger ${if (compra) "above" else "below"} the current price"
            }
            TipoOrden.TRAIL -> {
                if (callback !in 0.001..0.2) return "Trailing callback must be 0.1%–20%"
                if (ref <= 0) return "Price not loaded yet"
            }
        }
        val id = nuevoId()
        val reservado: Double
        when {
            mercado == Mercado.SPOT && compra -> {
                if (importe <= 0) return "Enter an amount"; if (importe < MIN_ORDEN) return "Minimum order is ${fmtSim(MIN_ORDEN)} $MONEDA"
                if (importe > spot + 1e-9) return "Not enough $MONEDA in Spot"
                spot -= importe; reservado = importe
            }
            mercado == Mercado.SPOT -> {
                val h = tenencias.firstOrNull { it.clave == clave } ?: return "Nothing to sell"
                if (qty <= 0) return "Enter an amount"; if (qty > h.qty * (1 + 1e-9)) return "Not enough ${h.simbolo}"
                val pRef = if (precio > 0) precio else if (disparo > 0) disparo else ref
                if (qty * pRef < MIN_ORDEN) return "Minimum order is ${fmtSim(MIN_ORDEN)} $MONEDA"
                val q = minOf(qty, h.qty); val cm = h.coste / h.qty
                h.qty -= q; h.coste -= cm * q; costeRes[id] = cm; reservado = q
            }
            reduce -> {
                if (posiciones.none { it.clave == clave && it.long == !compra }) return "No ${if (compra) "short" else "long"} position to reduce"
                reservado = 0.0
            }
            else -> {
                if (importe <= 0) return "Enter a margin amount"; if (apal !in 1..125) return "Leverage must be 1–125x"
                motivoBloqueo(t)?.let { return it }
                if (importe * apal < MIN_ORDEN) return "Minimum position is ${fmtSim(MIN_ORDEN)} $MONEDA notional"
                if (tipo == TipoOrden.LIMIT) {
                    val liq = liquidacionDe(precio, apal, compra)
                    if (tp > 0 && (if (compra) tp <= precio else tp >= precio)) return "Take-profit must be ${if (compra) "above" else "below"} the limit price"
                    if (sl > 0 && (if (compra) sl >= precio else sl <= precio)) return "Stop-loss must be ${if (compra) "below" else "above"} the limit price"
                    if (!cruzado && sl > 0 && (if (compra) sl <= liq else sl >= liq)) return "Stop-loss is beyond the liquidation price"
                }
                val res = importe + importe * apal * (if (tipo == TipoOrden.LIMIT) COM_MAKER else COM_TAKER)
                if (res > fut + 1e-9) return "Not enough $MONEDA in Futures (margin + fee)"
                fut -= res; reservado = res
            }
        }
        ordenes.add(Orden(id, mercado, clave, activo, simbolo, compra, precio, importe, qty, apal, tp, sl, t, reservado,
            tipo, disparo, callback, if (tipo == TipoOrden.TRAIL) ref else 0.0, 0, reduce, cruzado))
        return null
    }

    /** TP/SL de una tenencia spot: una venta límite (TP) y una venta stop (SL) en OCO. */
    fun ocoSpot(clave: String, qty: Double, tp: Double, sl: Double, t: Long = ahora()): String? {
        val h = tenencias.firstOrNull { it.clave == clave } ?: return "Nothing to protect"
        val ref = precios[clave] ?: 0.0
        if (tp <= 0 && sl <= 0) return "Enter a take-profit and/or a stop-loss"
        if (ref > 0 && tp > 0 && tp <= ref) return "Take-profit must be above the current price"
        if (ref > 0 && sl > 0 && sl >= ref) return "Stop-loss must be below the current price"
        if (qty <= 0) return "Enter an amount"; if (qty > h.qty * (1 + 1e-9)) return "Not enough ${h.simbolo}"
        val q = minOf(qty, h.qty)
        if (q * (if (sl > 0) sl else tp) < MIN_ORDEN) return "Minimum order is ${fmtSim(MIN_ORDEN)} $MONEDA"
        val cm = h.coste / h.qty; h.qty -= q; h.coste -= cm * q
        val idA = nuevoId(); costeRes[idA] = cm
        val grupo = if (tp > 0 && sl > 0) idA else 0L
        if (tp > 0) ordenes.add(Orden(idA, Mercado.SPOT, clave, h.activo, h.simbolo, false, tp, 0.0, q, 1, 0.0, 0.0, t, q, TipoOrden.LIMIT, grupo = grupo))
        if (sl > 0) {
            val idB = if (tp > 0) nuevoId() else idA
            ordenes.add(Orden(idB, Mercado.SPOT, clave, h.activo, h.simbolo, false, 0.0, 0.0, q, 1, 0.0, 0.0, t, if (tp > 0) 0.0 else q,
                TipoOrden.STOP, disparo = sl, grupo = grupo))
        }
        return null
    }

    private fun quitarGrupo(o: Orden): List<Orden> {
        val g = if (o.grupo != 0L) ordenes.filter { it.grupo == o.grupo } else listOf(o)
        ordenes.removeAll(g.toSet()); return g
    }

    fun cancelarOrden(id: Long) {
        val o = ordenes.firstOrNull { it.id == id } ?: return
        val g = quitarGrupo(o)
        val res = g.sumOf { it.reservado }
        if (o.mercado == Mercado.SPOT && !o.compra) {
            val cm = g.firstNotNullOfOrNull { costeRes.remove(it.id) } ?: 0.0
            g.forEach { costeRes.remove(it.id) }
            anadirTenencia(o.clave, o.activo, o.simbolo, res, cm * res)
        } else if (o.mercado == Mercado.SPOT) spot += res else fut += res
    }

    private fun nombreOrden(o: Orden) = (when (o.tipo) { TipoOrden.LIMIT -> "Limit"; TipoOrden.STOP -> "Stop"; TipoOrden.STOP_LIMIT -> "Stop-limit"; TipoOrden.TRAIL -> "Trailing stop" }) +
        " " + (if (o.mercado == Mercado.FUT) (if (o.reduce) "reduce " else "") + (if (o.compra) "long" else "short") else (if (o.compra) "buy" else "sell"))

    private fun llenar(o: Orden, px: Double, maker: Boolean, t: Long) {
        val g = quitarGrupo(o)
        val motivo = when (o.tipo) { TipoOrden.LIMIT -> if (o.grupo != 0L) "Take-profit (OCO)" else "Limit"; TipoOrden.STOP -> if (o.grupo != 0L) "Stop-loss (OCO)" else "Stop"
            TipoOrden.STOP_LIMIT -> "Stop-limit"; TipoOrden.TRAIL -> "Trailing stop" }
        when {
            o.mercado == Mercado.SPOT && o.compra -> comprarSpot(o.clave, o.activo, o.simbolo, o.reservado, px, maker, t, prefinanciado = true, motivo = motivo)
            o.mercado == Mercado.SPOT -> {
                val total = g.sumOf { it.reservado }
                val cm = g.firstNotNullOfOrNull { costeRes.remove(it.id) } ?: 0.0
                g.forEach { costeRes.remove(it.id) }
                if (tenencias.none { it.clave == o.clave }) tenencias.add(Tenencia(o.clave, o.activo, o.simbolo, 0.0, 0.0))
                venderSpot(o.clave, total, px, motivo, t, cm)
            }
            o.reduce -> if (!reducirFuturo(o.clave, !o.compra, o.qty, px, motivo, t)) eventos.add("${nombreOrden(o)} ${o.simbolo}: no position left to reduce")
            else -> {
                val com = o.importe * o.apal * (if (maker) COM_MAKER else COM_TAKER)
                fut += (o.reservado - o.importe - com).coerceAtLeast(0.0)
                abrirFuturo(o.clave, o.activo, o.simbolo, o.compra, o.importe, o.apal, px, o.tp, o.sl, maker, t, prefinanciado = true, cruzado = o.cruzado)
                Plan.de(o.plan)?.let { pl -> posiciones.lastOrNull { it.clave == o.clave && it.long == o.compra && it.cruzado == o.cruzado }?.let { aplicarPlan(it, pl) } }
            }
        }
        eventos.add("${nombreOrden(o)} ${o.simbolo} filled at ${fmtSim(px)}")
    }

    // ── Earn flexible ──
    fun suscribirEarn(x: Double, t: Long = ahora()): String? {
        if (x <= 0) return "Enter an amount"; if (x > spot + 1e-9) return "Only ${fmtSim(spot)} $MONEDA in Spot"
        devengar(t); if (earn <= 0) earnDia = t / 86_400
        val q = minOf(x, spot); spot -= q; earn += q
        movimientos.add(Movimiento(t, "Earn", Mercado.SPOT, -q, "Subscribed to Flexible Earn")); return null
    }
    fun redimirEarn(x: Double, t: Long = ahora()): String? {
        devengar(t)
        if (x <= 0) return "Enter an amount"; if (x > earn + 1e-9) return "Only ${fmtSim(earn)} $MONEDA in Earn"
        val q = minOf(x, earn); earn -= q; spot += q
        movimientos.add(Movimiento(t, "Earn", Mercado.SPOT, q, "Redeemed from Flexible Earn")); return null
    }
    /** Abona el interés de cada día completo (00:00 UTC) desde el último abono. */
    fun devengar(t: Long = ahora()): Boolean {
        val hoy = t / 86_400
        if (earn <= 0) { earnDia = hoy; return false }
        var cambio = false
        while (earnDia < hoy) {
            earnDia++
            val i = earn * APR_EARN / 365; earn += i; earnIntereses += i; cambio = true
            movimientos.add(Movimiento(earnDia * 86_400, "Earn interest", Mercado.SPOT, i, "Flexible Earn, ${"%.1f".format(APR_EARN * 100)}% APR"))
        }
        return cambio
    }
    /** Interés estimado acumulado hoy (se abona a las 00:00 UTC). */
    fun earnHoy(t: Long = ahora()) = earn * APR_EARN / 365 * ((t % 86_400) / 86_400.0)

    // ── Bots ──
    /** Bot IA: abre futuros aislados de [margen] VUSD con el plan del motor IA cuando la confianza llega a [umbral]. */
    fun crearBotIA(clave: String, activo: String, simbolo: String, iv: String, margen: Double, apalMax: Int, umbral: Int, t: Long = ahora(),
                   modo: String = ""): String? {
        if (iv !in listOf("1m", "5m", "15m", "1h", "4h", "1d")) return "Choose a timeframe"
        if (margen < MIN_ORDEN) return "Minimum ${fmtSim(MIN_ORDEN)} $MONEDA margin per trade"
        if (apalMax !in 1..20) return "Max leverage must be 1–20x"
        if (umbral !in 30..95) return "Minimum confidence must be 30–95%"
        if (bots.any { it.tipo == "IA" && it.clave == clave }) return "There is already an AI bot on $simbolo"
        if (margen * (1 + apalMax * COM_TAKER) > fut + 1e-9) return "Not enough $MONEDA in Futures for one trade"
        if (modo.isNotEmpty() && Backtest.Estrategia.values().none { it.name == modo }) return "Unknown strategy"
        bots.add(Bot(nuevoId(), "IA", clave, activo, simbolo, t, importe = margen, iv = iv, umbral = umbral, apalMax = apalMax, modo = modo)); return null
    }

    /**
     * Bot multi-activo: escanea el top por volumen y mantiene hasta [slots] posiciones en las mejores
     * entradas, abriendo bots IA "hijos" por moneda (ocultos en la lista). El escaneo y la rotación de
     * slots los lleva [BotIA.calcularMulti]/[BotIA.aplicarMulti]; cada hijo opera como un bot IA normal.
     */
    fun crearBotMulti(iv: String, slots: Int, margen: Double, apalMax: Int, umbral: Int, t: Long = ahora()): String? {
        if (iv !in BotIA.IV_MULTI) return "Choose a timeframe of 15m or longer"
        if (slots !in 2..20) return "Slots must be 2–20"
        if (margen < MIN_ORDEN) return "Minimum ${fmtSim(MIN_ORDEN)} $MONEDA margin per trade"
        if (apalMax !in 1..20) return "Max leverage must be 1–20x"
        if (umbral !in 30..95) return "Minimum confidence must be 30–95%"
        if (bots.any { it.tipo == "MULTI" }) return "There is already a multi-asset bot"
        if (margen * (1 + apalMax * COM_TAKER) > fut + 1e-9) return "Not enough $MONEDA in Futures for one trade"
        bots.add(Bot(nuevoId(), "MULTI", "", "", "Multi-asset", t, importe = margen, n = slots, iv = iv, umbral = umbral, apalMax = apalMax)); return null
    }

    /** Crea un bot IA hijo de un bot multi-activo (lo gestiona el escaneo; oculto en la lista). */
    fun crearHijoIA(padre: Long, clave: String, activo: String, simbolo: String, iv: String, margen: Double, apalMax: Int, umbral: Int, t: Long = ahora()) {
        if (bots.any { it.tipo == "IA" && it.clave == clave }) return   // ya hay un bot IA en esa moneda
        if (margen * (1 + apalMax * COM_TAKER) > fut + 1e-9) return      // sin saldo para una más
        bots.add(Bot(nuevoId(), "IA", clave, activo, simbolo, t, importe = margen, iv = iv, umbral = umbral, apalMax = apalMax, padre = padre))
    }

    /** Hijos vivos de un bot multi-activo. */
    fun hijosDe(padre: Long) = bots.filter { it.padre == padre }

    /** Apunta el resultado de una posición del bot IA al cerrarse del todo (TP, SL, liquidación, cierre a mano). */
    private fun cuentaBot(posId: Long, resultado: Double) {
        val b = bots.firstOrNull { it.tipo == "IA" && it.posId == posId } ?: return
        b.beneficio += resultado; b.operaciones++; if (resultado > 0) b.ganadas++; b.posId = 0
    }

    /**
     * Decisión del bot IA [id] al cierre de la vela [velaT]: [dir] +1 largo, −1 corto,
     * 0 sin señal, con su [confianza] (%) y el plan ([stop], [objetivo], [apalPlan]).
     * Si la señal contraria pasa el umbral, cierra y gira; sin posición, abre. Una
     * sola decisión por vela. Devuelve true si cambió algo.
     */
    fun senalIA(id: Long, dir: Int, confianza: Int, stop: Double, objetivo: Double, apalPlan: Int,
                precio: Double, velaT: Long, t: Long = ahora(), salir: Boolean = false): Boolean {
        val b = bots.firstOrNull { it.id == id && it.tipo == "IA" } ?: return false
        if (velaT <= b.ultVela || precio <= 0) return false
        b.ultVela = velaT
        val pos = posiciones.firstOrNull { it.id == b.posId }
        if (pos == null) b.posId = 0
        val fuerte = dir != 0 && confianza >= b.umbral
        if (!fuerte) {
            // estrategias: señal de salida (vuelve a plano)
            if (salir && pos != null) { cerrarFuturo(pos.id, precio, "Bot: exit signal", t); eventos.add("Strategy bot ${b.simbolo}: exit signal, position closed") }
            return true
        }
        val largo = dir > 0
        if (pos != null) {
            if (pos.long == largo) return true
            cerrarFuturo(pos.id, precio, "AI bot: opposite signal", t)
            eventos.add("AI bot ${b.simbolo}: closed ${if (pos.long) "long" else "short"} on an opposite signal")
        }
        // en one-way no se mezcla con posiciones del usuario en el mismo par
        if (!hedge && posiciones.any { it.clave == b.clave }) { eventos.add("AI bot ${b.simbolo}: you have a position on this pair, signal skipped"); return true }
        // límites de riesgo de la cuenta (pérdida diaria, máx. operaciones, pausa tras rachas): también para los bots IA
        motivoBloqueo(t)?.let { eventos.add("AI bot ${b.simbolo}: $it"); return true }
        val margen = margenPorConfianza(b.importe, confianza, b.umbral).coerceAtMost(fut / (1 + b.apalMax * COM_TAKER)).coerceAtLeast(MIN_ORDEN / b.apalMax)
        if (fut + 1e-9 < margen * (1 + b.apalMax * COM_TAKER)) { eventos.add("AI bot ${b.simbolo}: not enough $MONEDA in Futures, signal skipped"); return true }
        var sl = if (stop > 0 && (if (largo) stop < precio else stop > precio)) stop else 0.0
        var tp = if (objetivo > 0 && (if (largo) objetivo > precio else objetivo < precio)) objetivo else 0.0
        val costeRel = 2 * COM_TAKER + Math.abs(tasaFunding[b.clave] ?: FUNDING)
        // R mínima frente a comisiones: si el stop queda más estrecho que MIN_R_COM×(coste ida y vuelta),
        // ensancha stop y objetivo a la vez (conserva el R:R del plan) y reduce el tamaño para que el riesgo
        // en VUSD sea parecido. Así las comisiones dejan de comerse una fracción grande de cada R.
        var margenAj = margen
        if (sl > 0) {
            val dStop = Math.abs(precio - sl); val dMin = precio * MIN_R_COM * costeRel
            if (dStop > 1e-9 && dStop < dMin) {
                val g = dMin / dStop
                if (tp > 0) { val dTp = Math.abs(tp - precio); tp = if (largo) precio + dTp * g else precio - dTp * g }
                sl = if (largo) precio - dMin else precio + dMin
                margenAj = (margen / g).coerceAtLeast(MIN_ORDEN / b.apalMax)
            }
        }
        // coste de funding + comisiones: si el objetivo no lo cubre con holgura, no vale la pena entrar
        if (tp > 0 && Math.abs(tp - precio) / precio < 2.5 * costeRel) {
            eventos.add("AI bot ${b.simbolo}: target too small vs fees+funding (${"%.2f".format(2.5 * costeRel * 100)}%) — skipped"); return true }
        var x = apalPlan.coerceIn(1, b.apalMax)
        // el stop tiene que quedar antes de la liquidación
        while (x > 1 && sl > 0 && (if (largo) sl <= liquidacionDe(precio, x, true) else sl >= liquidacionDe(precio, x, false))) x--
        val err = abrirFuturo(b.clave, b.activo, b.simbolo, largo, margenAj, x, precio, tp, sl, t = t)
        if (err != null) { eventos.add("AI bot ${b.simbolo}: $err"); return true }
        b.posId = posiciones.lastOrNull { it.clave == b.clave && it.long == largo }?.id ?: 0
        // plan de salida del bot: deja correr las ganancias. Parcial pequeño en TP1 (+1R 30%) para asegurar
        // algo y pasar a break-even, otro en TP2 (+2,5R 25%), y el 45% restante corre con el trailing (~1R
        // del máximo). Así los ganadores grandes compensan a los perdedores de tamaño completo.
        posiciones.firstOrNull { it.id == b.posId }?.let { p ->
            if (sl > 0) {
                val r = Math.abs(precio - sl); val dd = if (largo) 1 else -1
                p.escalones.clear()
                p.escalones.add(doubleArrayOf(precio + dd * r, p.qty * 0.3))
                p.escalones.add(doubleArrayOf(precio + dd * 2.5 * r, p.qty * 0.25))
                p.escalones.sortBy { Math.abs(it[0] - precio) }
                p.beTp1 = true; p.trailPct = (r / precio * 100).coerceIn(0.05, 20.0); p.extremo = precio
            }
        }
        historial.lastOrNull()?.let { if (it.motivo == "Market") historial[historial.size - 1] = Operacion(it.t, it.mercado, it.simbolo, it.lado, it.entrada, it.salida, it.qty, it.pnl, it.comision, "AI bot", "confidence $confianza%") }
        eventos.add("AI bot ${b.simbolo}: opened ${if (largo) "long" else "short"} ${x}x at ${fmtSim(precio)} (confidence $confianza%)")
        return true
    }

    fun crearDca(clave: String, activo: String, simbolo: String, importe: Double, cadaSeg: Long, t: Long = ahora()): String? {
        if (importe < MIN_ORDEN) return "Minimum ${fmtSim(MIN_ORDEN)} $MONEDA per buy"
        if (cadaSeg < 3600) return "Interval must be at least 1 hour"
        bots.add(Bot(nuevoId(), "DCA", clave, activo, simbolo, t, importe, cadaSeg, proximo = t)); return null
    }

    fun crearGrid(clave: String, activo: String, simbolo: String, lo: Double, hi: Double, n: Int, inversion: Double, precio: Double, t: Long = ahora()): String? {
        if (lo <= 0 || hi <= lo) return "The upper price must be above the lower price"
        if (n !in 2..100) return "Grids must be 2–100"
        if (precio <= 0) return "Price not loaded yet"
        if (inversion / n < MIN_ORDEN) return "At least ${fmtSim(MIN_ORDEN)} $MONEDA per grid (${fmtSim(MIN_ORDEN * n)} total)"
        if (inversion > spot + 1e-9) return "Not enough $MONEDA in Spot"
        if ((hi - lo) / n / lo <= COM_SPOT * 2) return "Grid too dense: each step must be wider than the fees (0.2%)"
        spot -= inversion
        val b = Bot(nuevoId(), "GRID", clave, activo, simbolo, t, lo = lo, hi = hi, n = n, inversion = inversion, caja = inversion,
            conBase = BooleanArray(n), qtyCelda = DoubleArray(n))
        val por = inversion / n
        for (i in 0 until n) if (precio < b.nivel(i + 1)) {   // celdas por encima del precio: se compra ya para venderlas al subir
            val q = por / precio * (1 - COM_SPOT); b.caja -= por; b.base += q; b.conBase[i] = true; b.qtyCelda[i] = q; b.operaciones++
        }
        bots.add(b); precios[clave] = precio
        return null
    }

    /** Para un bot. Grid: vende lo que tenga a [precio] y devuelve todo a Spot. */
    fun pararBot(id: Long, precio: Double, t: Long = ahora()) {
        val b = bots.firstOrNull { it.id == id } ?: return
        if (b.tipo == "MULTI") {   // para todos los hijos (cada uno a su precio) y luego el gestor
            bots.filter { it.padre == b.id }.toList().forEach { h ->
                val px = precios[h.clave]?.takeIf { it > 0 } ?: posiciones.firstOrNull { it.id == h.posId }?.entrada ?: 0.0
                pararBot(h.id, px, t)
            }
            bots.remove(b); return
        }
        bots.remove(b)
        if (b.tipo == "IA") { if (b.posId != 0L && precio > 0) cerrarFuturo(b.posId, precio, "AI bot stopped", t); return }
        if (b.tipo in listOf("FGRID", "DCAM", "MM", "REBAL")) { liquidarBotNuevo(b, precio, t); return }
        if (b.tipo == "GRID") {
            val venta = b.base * precio * (1 - COM_SPOT); val total = b.caja + venta
            spot += total
            historial.add(Operacion(t, Mercado.SPOT, b.simbolo, "Grid bot stopped", b.inversion, total, b.base, total - b.inversion, b.base * precio * COM_SPOT, "Grid bot"))
        }
    }

    // ── Bots nuevos: grid de futuros, DCA con promedio, market making y rebalanceo ──

    /** Grid de futuros con [apal]x en [lo, hi] con [n] celdas: [lado] +1 largo, −1 corto, 0 neutral. Margen desde Futuros. */
    fun crearFGrid(clave: String, activo: String, simbolo: String, lo: Double, hi: Double, n: Int, margen: Double, apal: Int, lado: Int,
                   precio: Double, t: Long = ahora()): String? {
        if (lo <= 0 || hi <= lo) return "The upper price must be above the lower price"
        if (n !in 2..100) return "Grids must be 2–100"
        if (apal !in 1..20) return "Leverage must be 1–20x"
        if (precio <= 0) return "Price not loaded yet"
        if (margen * apal / n < MIN_ORDEN) return "At least ${fmtSim(MIN_ORDEN)} $MONEDA notional per grid"
        if (margen > fut + 1e-9) return "Not enough $MONEDA in Futures"
        if ((hi - lo) / n / lo <= COM_MAKER * 2) return "Grid too dense: each step must be wider than the fees"
        motivoBloqueo(t)?.let { return it }
        fut -= margen
        val b = Bot(nuevoId(), "FGRID", clave, activo, simbolo, t, lo = lo, hi = hi, n = n, inversion = margen, caja = margen, apalMax = apal,
            conBase = BooleanArray(n), qtyCelda = DoubleArray(n), par = doubleArrayOf(lado.coerceIn(-1, 1).toDouble(), precio), est = DoubleArray(n))
        val noc = margen * apal / n
        val ld = lado.coerceIn(-1, 1)
        for (i in 0 until n) {
            if (ld == 0) break                                                     // neutral: sin posiciones al empezar
            val lado0 = ladoCelda(b, i)
            // como el grid de spot: las celdas que ya están "del otro lado" del precio se abren al empezar
            val abrir = (ld == 1 && precio < b.nivel(i + 1)) || (ld == -1 && precio > b.nivel(i))
            if (abrir) { val q = noc / precio * lado0; b.conBase[i] = true; b.qtyCelda[i] = q; b.est[i] = precio; b.caja -= Math.abs(q) * precio * COM_MAKER; b.operaciones++ }
        }
        bots.add(b); precios[clave] = precio
        return null
    }
    /** Lado de una celda: el del grid, o en neutral largo bajo el precio inicial y corto por encima. */
    private fun ladoCelda(b: Bot, i: Int): Int = when (b.par[0].toInt()) { 1 -> 1; -1 -> -1; else -> if (b.nivel(i + 1) <= b.par[1] || b.nivel(i) < b.par[1]) 1 else -1 }

    /** DCA con promedio: compra [base] y hasta [maxSeg] órdenes de seguridad (cada una ×[escVol]) cada [desvPct] % (×[escPaso]); vende todo a +[tpPct] % del precio medio. */
    fun crearDcaM(clave: String, activo: String, simbolo: String, base: Double, seguridad: Double, maxSeg: Int, desvPct: Double,
                  escVol: Double, escPaso: Double, tpPct: Double, precio: Double, t: Long = ahora()): String? {
        if (base < MIN_ORDEN || seguridad < MIN_ORDEN) return "Orders must be at least ${fmtSim(MIN_ORDEN)} $MONEDA"
        if (maxSeg !in 0..25) return "Safety orders must be 0–25"
        if (desvPct !in 0.1..50.0 || tpPct !in 0.1..100.0) return "Check the deviation and take-profit %"
        if (escVol !in 1.0..3.0 || escPaso !in 1.0..3.0) return "Scales must be 1–3"
        if (precio <= 0) return "Price not loaded yet"
        val presupuesto = base + (0 until maxSeg).sumOf { seguridad * Math.pow(escVol, it.toDouble()) }
        // el precio de la última orden de seguridad no puede ser ≤ 0
        val caidaMax = desvPct * (0 until maxSeg).sumOf { Math.pow(escPaso, it.toDouble()) }
        if (caidaMax >= 95) return "Safety orders would go below zero: lower the deviation or the step scale"
        if (presupuesto > spot + 1e-9) return "Needs ${fmtSim(presupuesto)} $MONEDA in Spot (base + all safety orders)"
        spot -= presupuesto
        val b = Bot(nuevoId(), "DCAM", clave, activo, simbolo, t, importe = base, n = maxSeg, inversion = presupuesto, caja = presupuesto,
            par = doubleArrayOf(seguridad, desvPct, escVol, escPaso, tpPct), est = doubleArrayOf(precio))
        dcamComprar(b, base, precio, t, "Base order")
        bots.add(b); precios[clave] = precio
        return null
    }
    private fun dcamComprar(b: Bot, importe: Double, precio: Double, t: Long, motivo: String) {
        val imp = minOf(importe, b.caja); if (imp <= 0) return
        val q = imp / precio * (1 - COM_SPOT); b.caja -= imp; b.base += q; b.gastado += imp
        historial.add(Operacion(t, Mercado.SPOT, b.simbolo, "Buy", precio, 0.0, q, 0.0, imp * COM_SPOT, "DCA+ $motivo"))
    }
    /** Precio de la orden de seguridad número [k] (1…) desde el precio de inicio del ciclo. */
    fun dcamPrecioSeg(b: Bot, k: Int): Double = b.est[0] * (1 - b.par[1] / 100 * (0 until k).sumOf { Math.pow(b.par[3], it.toDouble()) })
    fun dcamObjetivo(b: Bot): Double = if (b.base > 0) b.gastado / b.base * (1 + b.par[4] / 100) else 0.0

    /** Market making Avellaneda-Stoikov en Spot con [inversion] VUSD: órdenes de [orden] VUSD, aversión al riesgo [gamma], profundidad [kappa]. */
    fun crearMM(clave: String, activo: String, simbolo: String, inversion: Double, orden: Double, gamma: Double, kappa: Double,
                horizonteSeg: Long, precio: Double, t: Long = ahora()): String? {
        if (orden < MIN_ORDEN) return "Orders must be at least ${fmtSim(MIN_ORDEN)} $MONEDA"
        if (inversion < orden * 2) return "Investment must be at least two orders"
        if (gamma !in 0.01..10.0 || kappa !in 10.0..100_000.0) return "Check gamma (0.01–10) and kappa (10–100000)"
        if (horizonteSeg !in 300L..604_800L) return "Horizon must be 5 min – 7 days"
        if (precio <= 0) return "Price not loaded yet"
        if (inversion > spot + 1e-9) return "Not enough $MONEDA in Spot"
        spot -= inversion
        // empieza con la mitad en el activo (inventario objetivo 50 %)
        val b = Bot(nuevoId(), "MM", clave, activo, simbolo, t, importe = orden, cadaSeg = horizonteSeg, inversion = inversion, caja = inversion,
            par = doubleArrayOf(gamma, kappa), est = doubleArrayOf(1e-8, precio, 0.0, 0.0, t.toDouble(), t.toDouble()))
        val mitad = inversion / 2; b.caja -= mitad; b.base = mitad / precio * (1 - COM_SPOT)
        bots.add(b); precios[clave] = precio
        mmCotizar(b, precio, t)
        return null
    }
    /** Precio de reserva y horquilla de Avellaneda-Stoikov en términos relativos (σ² por segundo, τ en segundos que quedan). */
    fun mmCotizar(b: Bot, s: Double, t: Long) {
        val gamma = b.par[0]; val kappa = b.par[1]; val var1 = b.est[0]
        if (t >= b.est[4] + b.cadaSeg) b.est[4] = t.toDouble()                      // nuevo ciclo
        val tau = (b.est[4] + b.cadaSeg - t).coerceAtLeast(1.0)
        val valor = b.caja + b.base * s
        val q = (b.base * s - valor / 2) / b.importe                                 // inventario en órdenes sobre el objetivo 50 %
        val reserva = s * (1 - q * gamma * var1 * tau)
        val medio = s * (gamma * var1 * tau + (2 / gamma) * Math.log(1 + gamma / kappa)) / 2
        b.est[2] = minOf(reserva - medio, s * (1 - 1e-4))
        b.est[3] = maxOf(reserva + medio, s * (1 + 1e-4))
    }

    /** Rebalanceo: [cesta] (clave, activo, símbolo, peso 0–1; el resto queda en VUSD) con [inversion] VUSD de Spot. */
    fun crearRebal(cesta: List<Cesto>, inversion: Double, umbralPct: Double, cadaSeg: Long, t: Long = ahora()): String? {
        if (cesta.size !in 1..8) return "Choose 1–8 assets"
        if (cesta.any { it.peso <= 0 } || cesta.sumOf { it.peso } > 1.0 + 1e-9) return "Weights must be positive and add up to 100% or less"
        if (cesta.any { (precios[it.clave] ?: 0.0) <= 0 }) return "Prices not loaded yet"
        if (umbralPct !in 0.5..50.0) return "Deviation threshold must be 0.5–50%"
        if (inversion < MIN_ORDEN * cesta.size) return "Investment too small"
        if (inversion > spot + 1e-9) return "Not enough $MONEDA in Spot"
        spot -= inversion
        val js = JSONArray().apply { cesta.forEach { put(JSONObject().put("c", it.clave).put("a", it.activo).put("s", it.simbolo).put("w", it.peso)) } }.toString()
        val b = Bot(nuevoId(), "REBAL", "REBAL#" + (sigId), "", cesta.joinToString("/") { it.simbolo }, t, cadaSeg = cadaSeg, proximo = if (cadaSeg > 0) t + cadaSeg else 0,
            inversion = inversion, caja = inversion, par = doubleArrayOf(umbralPct), est = DoubleArray(cesta.size), cesta = js)
        bots.add(b)
        rebalancear(b, t, "Initial allocation")
        return null
    }
    /** Desviación máxima (puntos %) de la cesta respecto a sus pesos. */
    fun rebalDesvio(b: Bot): Double {
        val c = b.activosCesta(); val total = b.caja + c.withIndex().sumOf { (k, x) -> b.est[k] * (precios[x.clave] ?: 0.0) }
        if (total <= 0) return 0.0
        return c.withIndex().maxOfOrNull { (k, x) -> Math.abs(b.est[k] * (precios[x.clave] ?: 0.0) / total - x.peso) * 100 } ?: 0.0
    }
    private fun rebalancear(b: Bot, t: Long, motivo: String) {
        val c = b.activosCesta(); val total = b.caja + c.withIndex().sumOf { (k, x) -> b.est[k] * (precios[x.clave] ?: 0.0) }
        var com = 0.0; var hecho = false
        // primero las ventas (liberan VUSD), luego las compras
        for (venta in listOf(true, false)) for ((k, x) in c.withIndex()) {
            val p = precios[x.clave] ?: continue
            val dif = x.peso * total - b.est[k] * p
            if (Math.abs(dif) < MIN_ORDEN || (dif < 0) != venta) continue
            if (venta) { val q = minOf(-dif / p, b.est[k]); b.est[k] -= q; b.caja += q * p * (1 - COM_SPOT); com += q * p * COM_SPOT }
            else { val imp = minOf(dif, b.caja); if (imp < MIN_ORDEN) continue; b.est[k] += imp / p * (1 - COM_SPOT); b.caja -= imp; com += imp * COM_SPOT }
            hecho = true
        }
        if (hecho) { b.operaciones++
            historial.add(Operacion(t, Mercado.SPOT, b.simbolo, "Rebalance", total, 0.0, 0.0, 0.0, com, motivo)) }
    }

    private fun procesarBotsNuevos(clave: String, lo: Double, hi: Double, ultimo: Double, t: Long, inicio: Long): Boolean {
        var cambio = false
        for (b in bots.filter { it.creado <= inicio && (it.clave == clave || (it.tipo == "REBAL" && it.activosCesta().any { c -> c.clave == clave })) }.toList()) {
            if (b !in bots) continue
            when (b.tipo) {
                "FGRID" -> {
                    // liquidación: el peor precio de la vela deja el valor en 0
                    val peor = minOf(b.valorFGrid(lo), b.valorFGrid(hi))
                    if (peor <= b.inversion * MANT) {
                        bots.remove(b)
                        historial.add(Operacion(t, Mercado.FUT, b.simbolo, "Futures grid", b.inversion, 0.0, 0.0, -b.inversion, 0.0, "Liquidated").apply { botId = b.id })
                        eventos.add("FUTURES GRID ${b.simbolo} LIQUIDATED: margin lost"); cambio = true; continue
                    }
                    for (i in 0 until b.n) {
                        val lado = ladoCelda(b, i); val noc = b.inversion * b.apalMax / b.n
                        if (lado == 1) {
                            if (!b.conBase[i] && lo <= b.nivel(i)) { val px = b.nivel(i); val q = noc / px
                                b.conBase[i] = true; b.qtyCelda[i] = q; b.est[i] = px; b.caja -= q * px * COM_MAKER; b.operaciones++; cambio = true }
                            else if (b.conBase[i] && hi >= b.nivel(i + 1)) { val px = b.nivel(i + 1); val q = b.qtyCelda[i]
                                val pnl = q * (px - b.est[i]) - q * px * COM_MAKER
                                b.caja += pnl; b.beneficio += pnl; b.conBase[i] = false; b.qtyCelda[i] = 0.0; b.operaciones++; cambio = true
                                historial.add(Operacion(t, Mercado.FUT, b.simbolo, "Grid long ${b.apalMax}x", b.est[i], px, q, pnl, q * px * COM_MAKER, "Futures grid").apply { botId = b.id }) }
                        } else {
                            if (!b.conBase[i] && hi >= b.nivel(i + 1)) { val px = b.nivel(i + 1); val q = noc / px
                                b.conBase[i] = true; b.qtyCelda[i] = -q; b.est[i] = px; b.caja -= q * px * COM_MAKER; b.operaciones++; cambio = true }
                            else if (b.conBase[i] && lo <= b.nivel(i)) { val px = b.nivel(i); val q = -b.qtyCelda[i]
                                val pnl = q * (b.est[i] - px) - q * px * COM_MAKER
                                b.caja += pnl; b.beneficio += pnl; b.conBase[i] = false; b.qtyCelda[i] = 0.0; b.operaciones++; cambio = true
                                historial.add(Operacion(t, Mercado.FUT, b.simbolo, "Grid short ${b.apalMax}x", b.est[i], px, q, pnl, q * px * COM_MAKER, "Futures grid").apply { botId = b.id }) }
                        }
                    }
                }
                "DCAM" -> {
                    val obj = dcamObjetivo(b)
                    if (b.base > 0 && hi >= obj) {
                        val ingreso = b.base * obj * (1 - COM_SPOT); val ben = ingreso - b.gastado
                        historial.add(Operacion(t, Mercado.SPOT, b.simbolo, "Sell", b.gastado / b.base, obj, b.base, ben, b.base * obj * COM_SPOT, "DCA+ take-profit"))
                        b.caja += ingreso; b.beneficio += ben; b.operaciones++; b.base = 0.0; b.gastado = 0.0; b.compras = 0
                        eventos.add("DCA+ bot ${b.simbolo}: cycle closed at ${fmtSim(obj)} (${signoSim(ben)} $MONEDA)")
                        // nuevo ciclo desde el precio de venta
                        b.est[0] = obj; dcamComprar(b, b.importe, obj, t, "Base order"); cambio = true
                    } else {
                        while (b.compras < b.n) {
                            val px = dcamPrecioSeg(b, b.compras + 1); if (lo > px) break
                            dcamComprar(b, b.par[0] * Math.pow(b.par[2], b.compras.toDouble()), px, t, "Safety order ${b.compras + 1}")
                            b.compras++; cambio = true
                        }
                    }
                }
                "MM" -> {
                    val bid = b.est[2]; val ask = b.est[3]
                    if (bid > 0 && lo <= bid && b.caja >= b.importe) {
                        val q = b.importe / bid; b.caja -= b.importe + b.importe * COM_MAKER; b.base += q; b.operaciones++; cambio = true }
                    if (ask > 0 && hi >= ask && b.base > 1e-12) {
                        val q = minOf(b.importe / ask, b.base); b.caja += q * ask * (1 - COM_MAKER); b.base -= q; b.operaciones++; cambio = true }
                    // volatilidad: media exponencial de r²/dt
                    val dt = (t - b.est[5]).coerceAtLeast(1.0); val ant = b.est[1]
                    if (ant > 0 && ultimo > 0) { val r = Math.log(ultimo / ant); b.est[0] = 0.9 * b.est[0] + 0.1 * (r * r / dt) }
                    b.est[1] = ultimo; b.est[5] = t.toDouble()
                    mmCotizar(b, ultimo, t)
                    b.beneficio = b.valor(ultimo) - b.inversion
                }
                "REBAL" -> {
                    if ((b.cadaSeg > 0 && t >= b.proximo) || rebalDesvio(b) >= b.par[0]) {
                        if (b.activosCesta().all { (precios[it.clave] ?: 0.0) > 0 }) {
                            rebalancear(b, t, if (b.cadaSeg > 0 && t >= b.proximo) "Scheduled" else "Deviation")
                            if (b.cadaSeg > 0) b.proximo = t - (t - b.proximo) % b.cadaSeg + b.cadaSeg
                            cambio = true
                        }
                    }
                }
            }
        }
        return cambio
    }

    /** Para un bot nuevo: cierra lo que tenga a [precio] y devuelve el dinero a su cuenta. */
    private fun liquidarBotNuevo(b: Bot, precio: Double, t: Long) {
        when (b.tipo) {
            "FGRID" -> {
                var v = b.caja
                for (i in 0 until b.n) if (b.conBase[i]) { val q = b.qtyCelda[i]; v += q * (precio - b.est[i]) - Math.abs(q) * precio * COM_TAKER }
                v = v.coerceAtLeast(0.0); fut += v
                historial.add(Operacion(t, Mercado.FUT, b.simbolo, "Futures grid stopped", b.inversion, v, 0.0, v - b.inversion, 0.0, "Futures grid").apply { botId = b.id })
            }
            "DCAM", "MM" -> {
                val venta = b.base * precio * (1 - COM_SPOT); val total = b.caja + venta; spot += total
                historial.add(Operacion(t, Mercado.SPOT, b.simbolo, if (b.tipo == "MM") "Market maker stopped" else "DCA+ stopped", b.inversion, total, b.base, total - b.inversion, b.base * precio * COM_SPOT, if (b.tipo == "MM") "Market maker" else "DCA+ bot"))
            }
            "REBAL" -> {
                var total = b.caja
                for ((k, c) in b.activosCesta().withIndex()) total += b.est[k] * (precios[c.clave] ?: 0.0) * (1 - COM_SPOT)
                spot += total
                historial.add(Operacion(t, Mercado.SPOT, b.simbolo, "Rebalancing stopped", b.inversion, total, 0.0, total - b.inversion, 0.0, "Rebalancing bot"))
            }
        }
    }

    private fun procesarBots(clave: String, lo: Double, hi: Double, ultimo: Double, t: Long, inicio: Long): Boolean {
        var cambio = false
        for (b in bots.filter { it.clave == clave && it.creado <= inicio }) {
            if (b.tipo == "IA") continue                     // decide fuera (BotIA); sus salidas (parciales, BE, trailing) las lleva el bucle de posiciones
            if (b.tipo != "DCA" && b.tipo != "GRID") continue            // los bots nuevos van en procesarBotsNuevos
            if (b.tipo == "DCA") {
                if (t < b.proximo) continue
                if (spot + 1e-9 >= b.importe) {
                    comprarSpot(b.clave, b.activo, b.simbolo, b.importe, ultimo, t = t, motivo = "DCA bot")
                    b.compras++; b.gastado += b.importe; eventos.add("DCA bot bought ${fmtSim(b.importe)} $MONEDA of ${b.simbolo}")
                } else eventos.add("DCA bot ${b.simbolo}: not enough $MONEDA in Spot, buy skipped")
                b.proximo = t - (t - b.proximo) % b.cadaSeg + b.cadaSeg
                cambio = true
            } else {
                val por = b.inversion / b.n
                for (i in 0 until b.n) {
                    if (!b.conBase[i] && lo <= b.nivel(i) && b.caja + 1e-9 >= por) {
                        val q = por / b.nivel(i) * (1 - COM_SPOT); b.caja -= por; b.base += q; b.conBase[i] = true; b.qtyCelda[i] = q
                        b.operaciones++; cambio = true
                    } else if (b.conBase[i] && hi >= b.nivel(i + 1)) {
                        val q = b.qtyCelda[i]; val ingreso = q * b.nivel(i + 1) * (1 - COM_SPOT)
                        b.caja += ingreso; b.base -= q; b.conBase[i] = false; b.qtyCelda[i] = 0.0
                        b.beneficio += ingreso - por; b.operaciones++; cambio = true
                        historial.add(Operacion(t, Mercado.SPOT, b.simbolo, "Grid sell", b.nivel(i), b.nivel(i + 1), q, ingreso - por, q * b.nivel(i + 1) * COM_SPOT, "Grid bot"))
                    }
                }
            }
        }
        return cambio
    }

    /**
     * Procesa un tramo de precio de un activo: mínimo [lo], máximo [hi] y último
     * [ultimo], ocurrido hasta el instante [t] (s). Llena órdenes, dispara stops,
     * TP/SL, liquida, cobra funding, mueve los bots y abona Earn. [inicio] es cuándo
     * empezó el tramo: lo creado después no se evalúa con él. Devuelve true si algo cambió.
     */
    fun procesar(clave: String, lo: Double, hi: Double, ultimo: Double, t: Long = ahora(), inicio: Long = t): Boolean {
        if (ultimo <= 0) return false
        precios[clave] = ultimo
        var cambio = devengar(t)
        for (o in ordenes.filter { it.clave == clave && it.creada <= inicio }) {
            if (o !in ordenes) continue
            when (o.tipo) {
                TipoOrden.LIMIT -> if (if (o.compra) lo <= o.precio else hi >= o.precio) { llenar(o, o.precio, true, t); cambio = true }
                    else if (o.expira in 1..t) { cancelarOrden(o.id); cambio = true
                        eventos.add("Limit ${if (o.compra) "long" else "short"} ${o.simbolo} at ${fmtSim(o.precio)} not filled in time: cancelled") }
                TipoOrden.STOP -> if (if (o.compra) hi >= o.disparo else lo <= o.disparo) { llenar(o, o.disparo, false, t); cambio = true }
                TipoOrden.STOP_LIMIT -> if (if (o.compra) hi >= o.disparo else lo <= o.disparo) {
                    o.tipo = TipoOrden.LIMIT; cambio = true
                    eventos.add("Stop-limit ${o.simbolo} triggered at ${fmtSim(o.disparo)}: limit order at ${fmtSim(o.precio)} placed")
                }
                TipoOrden.TRAIL -> {
                    val ext = if (o.compra) minOf(o.extremo, lo) else maxOf(o.extremo, hi)
                    if (ext != o.extremo) { o.extremo = ext; cambio = true }
                    val disp = if (o.compra) ext * (1 + o.callback) else ext * (1 - o.callback)
                    if (if (o.compra) hi >= disp else lo <= disp) { llenar(o, disp, false, t); cambio = true }
                }
            }
        }
        for (p in posiciones.filter { it.clave == clave && it.abierta <= inicio }) {
            if (p !in posiciones) continue
            var f = (p.ultFunding / FUNDING_SEG + 1) * FUNDING_SEG
            while (f <= t) { val pago = p.nocional * (tasaFunding[clave] ?: FUNDING) * (if (p.long) -1 else 1); p.funding += pago; fut += pago; p.ultFunding = f
                movimientos.add(Movimiento(f, "Funding", Mercado.FUT, pago, "${if (p.long) "Long" else "Short"} ${p.simbolo} #${p.id}")); f += FUNDING_SEG }
            val liq = liquidacion(p)
            val slToca = p.sl > 0 && (if (p.long) lo <= p.sl else hi >= p.sl)
            val liqToca = if (p.long) lo <= liq else hi >= liq
            val lado = "${if (p.long) "Long" else "Short"} ${p.simbolo}"
            p.maxP = maxOf(p.maxP, hi); p.minP = minOf(p.minP, lo)
            val cerrada = when {
                slToca && (if (p.long) p.sl > liq else p.sl < liq) -> { cerrarFuturo(p.id, p.sl, if (p.trailPct > 0 && (if (p.long) p.sl > p.entrada else p.sl < p.entrada)) "Trailing stop" else "Stop-loss", t); eventos.add("$lado: stop hit at ${fmtSim(p.sl)}"); true }
                liqToca && p.cruzado -> { liquidarCruzado(clave, liq, t); eventos.add("CROSS MARGIN LIQUIDATED ($lado at ${fmtSim(liq)}): all cross positions closed"); true }
                liqToca -> { cerrarFuturo(p.id, liq, "Liquidated", t); eventos.add("$lado LIQUIDATED at ${fmtSim(liq)}"); true }
                else -> false
            }
            if (cerrada) { cambio = true; continue }
            // TP escalonados (antes que el TP final: están más cerca)
            val d = if (p.long) 1 else -1
            var k = 0
            while (k < p.escalones.size && p in posiciones) {
                val (px, q) = p.escalones[k].let { it[0] to it[1] }
                if (if (p.long) hi >= px else lo <= px) {
                    p.escalones.removeAt(k)
                    cerrarFuturo(p.id, px, if (q >= p.qty * 0.999) "Take-profit" else "TP partial", t, (q / p.qty).coerceAtMost(1.0))
                    eventos.add("$lado: partial take-profit at ${fmtSim(px)}"); cambio = true
                    if (p.beTp1 && p in posiciones) {
                        val be = p.entrada * (1 + d * 2 * COM_TAKER)
                        if (p.sl <= 0 || (if (p.long) be > p.sl else be < p.sl)) { p.sl = be; eventos.add("$lado: stop moved to break-even") }
                        p.beTp1 = false
                    }
                } else k++
            }
            if (p !in posiciones) continue
            if (p.tp > 0 && (if (p.long) hi >= p.tp else lo <= p.tp)) {
                cerrarFuturo(p.id, p.tp, "Take-profit", t); eventos.add("$lado: take-profit hit at ${fmtSim(p.tp)}"); cambio = true; continue
            }
            // trailing: se mueve con el extremo a favor (después de comprobar el stop de esta vela: criterio prudente)
            if (p.trailPct > 0) {
                p.extremo = if (p.long) maxOf(p.extremo, hi) else minOf(p.extremo, lo)
                val activo = if (p.long) p.extremo >= p.entrada * (1 + p.trailPct / 100) else p.extremo <= p.entrada * (1 - p.trailPct / 100)
                if (activo) {
                    val nsl = p.extremo * (1 - d * p.trailPct / 100)
                    if (p.sl <= 0 || (if (p.long) nsl > p.sl else nsl < p.sl)) { p.sl = nsl; cambio = true }
                }
            }
        }
        if (procesarBots(clave, lo, hi, ultimo, t, inicio)) cambio = true
        if (procesarBotsNuevos(clave, lo, hi, ultimo, t, inicio)) cambio = true
        revisado[clave] = maxOf(revisado[clave] ?: 0L, t)
        return cambio
    }

    /**
     * Revisa con velas de [paso] s (normalmente 1m) lo que no se haya revisado aún:
     * incluye la vela en curso que ya se revisó a medias (antes se saltaba y un toque
     * de TP/SL dentro de ese minuto entre dos revisiones se perdía). Lo abierto dentro
     * de una vela no se evalúa con ella (no se sabe si el extremo fue antes o después).
     */
    fun procesarVelas(clave: String, v: List<GraficoPrecio.Vela>, ahora: Long = ahora(), paso: Long = 60): Boolean {
        if (v.isEmpty()) return false
        val desde = revisado[clave] ?: ahora
        var cambio = false
        // también la vela anterior: los ticks en vivo adelantan [revisado] y su final pudo quedar sin ver
        for (k in v) if (k.t + 2 * paso > desde && k.t <= ahora)
            cambio = procesar(clave, k.l.toDouble(), k.h.toDouble(), k.c.toDouble(), minOf(k.t + paso, ahora), k.t) or cambio
        val u = v.last().c.toDouble()
        return procesar(clave, u, u, u, ahora) or cambio
    }

    /** TP y SL a [tpPct]/[slPct] % del precio de entrada (0 = sin). */
    fun nivelesPct(entrada: Double, largo: Boolean, tpPct: Double, slPct: Double): Pair<Double, Double> {
        val d = if (largo) 1 else -1
        return (if (tpPct > 0) entrada * (1 + d * tpPct / 100) else 0.0) to (if (slPct > 0) entrada * (1 - d * slPct / 100) else 0.0)
    }

    /** Abre a mercado con TP/SL en % (ver [abrirConPlan]). */
    fun abrirConPct(clave: String, activo: String, simbolo: String, largo: Boolean, margen: Double, apal: Int, precio: Double,
                    tpPct: Double, slPct: Double, t: Long = ahora()): String? =
        abrirConPlan(clave, activo, simbolo, largo, margen, apal, precio, Plan(tpPct, slPct), t)

    /**
     * Abre a mercado y aplica el [plan] sobre la entrada (la media, si se sumó a una
     * posición del mismo lado en one-way). Devuelve error o null.
     */
    fun abrirConPlan(clave: String, activo: String, simbolo: String, largo: Boolean, margen: Double, apal: Int, precio: Double,
                     plan: Plan, t: Long = ahora()): String? {
        val (tp, sl) = nivelesPct(precio, largo, plan.tpPct, plan.slPct)
        abrirFuturo(clave, activo, simbolo, largo, margen, apal, precio, tp, sl, t = t)?.let { return it }
        posiciones.lastOrNull { it.clave == clave && it.long == largo && !it.cruzado }?.let { aplicarPlan(it, plan) }
        return null
    }

    /** Pone TP, SL, escalones, trailing y break-even del [plan] sobre la entrada actual de [p]. */
    fun aplicarPlan(p: Posicion, plan: Plan) {
        val (tp, sl) = nivelesPct(p.entrada, p.long, plan.tpPct, plan.slPct)
        val liq = liquidacion(p)
        p.tp = tp
        if (sl > 0 && (p.cruzado || (if (p.long) sl > liq else sl < liq))) p.sl = sl
        p.escalones.clear()
        val d = if (p.long) 1 else -1
        var resto = 1.0
        for ((pct, fr) in listOf(plan.tp1Pct to plan.tp1Frac, plan.tp2Pct to plan.tp2Frac)) {
            if (pct <= 0 || fr <= 0 || resto <= 1e-9) continue
            val f = minOf(fr, resto); resto -= f
            p.escalones.add(doubleArrayOf(p.entrada * (1 + d * pct / 100), p.qty * f))
        }
        p.escalones.sortBy { Math.abs(it[0] - p.entrada) }
        p.trailPct = plan.trailPct.coerceAtLeast(0.0); p.extremo = p.entrada; p.beTp1 = plan.be
    }

    /** Orden límite de scalping (maker) con plan y caducidad en [caducaSeg] segundos (0 = no caduca). */
    fun limiteConPlan(clave: String, activo: String, simbolo: String, largo: Boolean, margen: Double, apal: Int, precio: Double,
                      plan: Plan, caducaSeg: Long, t: Long = ahora()): String? {
        val (tp, sl) = nivelesPct(precio, largo, plan.tpPct, plan.slPct)
        nuevaOrden(Mercado.FUT, clave, activo, simbolo, largo, TipoOrden.LIMIT, precio, 0.0, 0.0, margen, 0.0, apal, tp, sl, t = t)?.let { return it }
        val txt = plan.aTexto(); val fin = if (caducaSeg > 0) t + caducaSeg else 0L
        ordenes.last().apply { this.plan = txt; expira = fin }
        return null
    }

    // ── Reglas de riesgo (scalping) ──
    /** Máx. aperturas de futuros por día (0 = sin), pausa de [pausaMin] min tras [perdidasSeguidas] pérdidas, objetivo diario (VUSD). */
    var maxOpsDia = 0; var perdidasSeguidas = 0; var pausaMin = 30; var objetivoDia = 0.0
    fun aperturasHoy(t: Long = ahora()) = historial.count { it.mercado == Mercado.FUT && it.t >= t - t % 86_400 && it.lado.startsWith("Open") }

    /** Por qué no se pueden abrir posiciones ahora (null = se puede). */
    fun motivoBloqueo(t: Long = ahora()): String? {
        val hoy = resultadoHoy(t)
        if (limiteDia > 0 && hoy <= -limiteDia) return "Daily loss limit reached (${fmtSim(hoy)} of −${fmtSim(limiteDia)} $MONEDA): new positions are blocked until 00:00 UTC"
        if (objetivoDia > 0 && hoy >= objetivoDia) return "Daily target reached (+${fmtSim(hoy)} $MONEDA): done for today, new positions are blocked until 00:00 UTC"
        if (maxOpsDia > 0 && aperturasHoy(t) >= maxOpsDia) return "Max $maxOpsDia trades per day reached: new positions are blocked until 00:00 UTC"
        if (perdidasSeguidas > 0) {
            val cierres = historial.filter { it.mercado == Mercado.FUT && !it.lado.startsWith("Open") }
            val ult = cierres.takeLast(perdidasSeguidas)
            if (ult.size == perdidasSeguidas && ult.all { it.pnl < 0 }) {
                val fin = ult.last().t + pausaMin * 60L
                if (t < fin) return "$perdidasSeguidas losses in a row: paused until ${java.text.SimpleDateFormat("HH:mm", java.util.Locale.getDefault()).format(java.util.Date(fin * 1000))}"
            }
        }
        return null
    }

    fun clavesActivas(): Set<String> = (posiciones.map { it.clave } + ordenes.map { it.clave } +
        bots.filter { it.tipo != "REBAL" }.map { it.clave } + bots.filter { it.tipo == "REBAL" }.flatMap { b -> b.activosCesta().map { it.clave } }).toSet()
    /** JSON del Activo guardado para una clave (para pedir sus precios aunque no esté en el gráfico). */
    fun activoDe(clave: String): String? = posiciones.firstOrNull { it.clave == clave }?.activo ?: ordenes.firstOrNull { it.clave == clave }?.activo
        ?: bots.firstOrNull { it.clave == clave }?.activo ?: tenencias.firstOrNull { it.clave == clave }?.activo
        ?: bots.asSequence().filter { it.tipo == "REBAL" }.flatMap { it.activosCesta().asSequence() }.firstOrNull { it.clave == clave }?.activo

    /** Cuenta nueva: borra todo y vuelve a dar el depósito de bienvenida en Spot y Futuros. */
    fun reiniciar(t: Long = ahora()) {
        posiciones.clear(); tenencias.clear(); ordenes.clear(); historial.clear(); costeRes.clear(); eventos.clear(); revisado.clear()
        movimientos.clear(); bots.clear()
        spot = BIENVENIDA; fut = BIENVENIDA; netoDepositado = 2 * BIENVENIDA; earn = 0.0; earnIntereses = 0.0; earnDia = t / 86_400
        movimientos.add(Movimiento(t, "Deposit", Mercado.SPOT, BIENVENIDA, "Welcome test funds"))
        movimientos.add(Movimiento(t, "Deposit", Mercado.FUT, BIENVENIDA, "Welcome test funds"))
    }
    init { reiniciar() }

    /**
     * Borra el historial de operaciones y las estadísticas, dejando los saldos, las
     * posiciones y órdenes abiertas y los bots en marcha tal como están (solo se
     * ponen a cero los contadores que muestran los bots, para que cuadren con el
     * historial vacío). El registro de movimientos de cuenta (depósitos/traspasos,
     * que explican el saldo) no se toca. El aprendizaje del bot IA parte de cero.
     */
    fun limpiarHistorial() {
        historial.clear()
        for (b in bots) { b.beneficio = 0.0; b.operaciones = 0; b.ganadas = 0 }
    }

    // ── Estadísticas ──
    class Stats(val operaciones: Int, val ganadoras: Int, val pnl: Double, val comisiones: Double, val mejor: Double, val peor: Double)
    fun cerradas() = historial.filter { it.salida > 0 }
    fun stats(): Stats {
        val c = cerradas()
        return Stats(c.size, c.count { it.pnl > 0 }, c.sumOf { it.pnl }, historial.sumOf { it.comision },
            c.maxOfOrNull { it.pnl } ?: 0.0, c.minOfOrNull { it.pnl } ?: 0.0)
    }
    /** PnL realizado acumulado en el tiempo (t, VUSD). */
    fun curva(): List<Pair<Long, Double>> {
        var acc = 0.0; val out = arrayListOf((historial.firstOrNull()?.t ?: ahora()) to acc)
        for (o in historial) if (o.salida > 0) { acc += o.pnl; out.add(o.t to acc) }
        return out
    }

    // ── Persistencia ──
    fun aJson(): String = JSONObject().apply {
        put("spot", spot); put("fut", fut); put("neto", netoDepositado); put("sig", sigId); put("hedge", hedge)
        put("earn", earn); put("earnI", earnIntereses); put("earnD", earnDia)
        put("mov", JSONArray().apply { movimientos.takeLast(500).forEach { m -> put(JSONObject().put("t", m.t).put("ti", m.tipo).put("c", m.cuenta.name)
            .put("i", m.importe).put("n", m.nota)) } })
        put("pos", JSONArray().apply { posiciones.forEach { p -> put(JSONObject().put("id", p.id).put("c", p.clave).put("a", p.activo).put("s", p.simbolo)
            .put("l", p.long).put("e", p.entrada).put("q", p.qty).put("m", p.margen).put("x", p.apal).put("tp", p.tp).put("sl", p.sl)
            .put("t", p.abierta).put("f", p.funding).put("uf", p.ultFunding).put("cr", p.cruzado)
            .put("esc", JSONArray().apply { p.escalones.forEach { put(JSONArray().put(it[0]).put(it[1])) } })
            .put("tr", p.trailPct).put("ext", p.extremo).put("be", p.beTp1).put("mx", p.maxP).put("mn", p.minP)) } })
        put("ten", JSONArray().apply { tenencias.forEach { h -> put(JSONObject().put("c", h.clave).put("a", h.activo).put("s", h.simbolo).put("q", h.qty).put("k", h.coste)) } })
        put("ord", JSONArray().apply { ordenes.forEach { o -> put(JSONObject().put("id", o.id).put("mk", o.mercado.name).put("c", o.clave).put("a", o.activo)
            .put("s", o.simbolo).put("b", o.compra).put("p", o.precio).put("i", o.importe).put("q", o.qty).put("x", o.apal).put("tp", o.tp)
            .put("sl", o.sl).put("t", o.creada).put("r", o.reservado).put("cm", costeRes[o.id] ?: JSONObject.NULL)
            .put("ty", o.tipo.name).put("d", o.disparo).put("cb", o.callback).put("ex", o.extremo).put("g", o.grupo).put("ro", o.reduce).put("cr", o.cruzado).put("pl", o.plan).put("exp", o.expira)) } })
        put("bots", JSONArray().apply { bots.forEach { b -> put(JSONObject().put("id", b.id).put("ty", b.tipo).put("c", b.clave).put("a", b.activo)
            .put("s", b.simbolo).put("t", b.creado).put("i", b.importe).put("cada", b.cadaSeg).put("prox", b.proximo).put("nc", b.compras)
            .put("gas", b.gastado).put("lo", b.lo).put("hi", b.hi).put("n", b.n).put("inv", b.inversion).put("caja", b.caja).put("base", b.base)
            .put("cb", JSONArray().apply { b.conBase.forEach { put(it) } }).put("qc", JSONArray().apply { b.qtyCelda.forEach { put(it) } })
            .put("ben", b.beneficio).put("ops", b.operaciones).put("iv", b.iv).put("um", b.umbral).put("am", b.apalMax)
            .put("pid", b.posId).put("uv", b.ultVela).put("gan", b.ganadas).put("md", b.modo)
            .put("par", JSONArray().apply { b.par.forEach { put(it) } }).put("est", JSONArray().apply { b.est.forEach { put(it) } }).put("ces", b.cesta).put("pa", b.padre)) } })
        put("his", JSONArray().apply { historial.takeLast(500).forEach { h -> put(JSONObject().put("t", h.t).put("mk", h.mercado.name).put("s", h.simbolo)
            .put("ld", h.lado).put("e", h.entrada).put("x", h.salida).put("q", h.qty).put("p", h.pnl).put("c", h.comision).put("m", h.motivo).put("nt", h.nota).put("du", h.dur).put("ae", h.mae).put("fe", h.mfe).put("bi", h.botId)) } })
        put("pre", JSONObject().apply { precios.forEach { (k, v) -> put(k, v) } })
        put("rev", JSONObject().apply { revisado.forEach { (k, v) -> put(k, v) } })
        put("fr", JSONObject().apply { tasaFunding.forEach { (k, v) -> put(k, v) } })
        put("lpd", limiteDia); put("mo", maxOpsDia); put("ps", perdidasSeguidas); put("pm", pausaMin); put("od", objetivoDia)
    }.toString()

    fun cargar(s: String?) {
        reiniciar(); if (s.isNullOrEmpty()) return
        try {
            val o = JSONObject(s)
            movimientos.clear()
            if (o.has("fut")) { spot = o.getDouble("spot"); fut = o.getDouble("fut"); netoDepositado = o.optDouble("neto", 2 * BIENVENIDA) }
            else {   // versión anterior: un solo saldo → cuenta de Futuros
                spot = 0.0; fut = o.optDouble("saldo", BIENVENIDA); netoDepositado = BIENVENIDA
                movimientos.add(Movimiento(ahora(), "Deposit", Mercado.FUT, BIENVENIDA, "Migrated test balance"))
            }
            sigId = o.optLong("sig", 1); hedge = o.optBoolean("hedge", false)
            earn = o.optDouble("earn", 0.0); earnIntereses = o.optDouble("earnI", 0.0); earnDia = o.optLong("earnD", ahora() / 86_400)
            o.optJSONArray("mov")?.let { a -> for (i in 0 until a.length()) { val m = a.getJSONObject(i)
                movimientos.add(Movimiento(m.getLong("t"), m.getString("ti"), Mercado.valueOf(m.getString("c")), m.getDouble("i"), m.optString("n"))) } }
            o.optJSONArray("pos")?.let { a -> for (i in 0 until a.length()) { val p = a.getJSONObject(i)
                posiciones.add(Posicion(p.getLong("id"), p.getString("c"), p.optString("a"), p.getString("s"), p.getBoolean("l"), p.getDouble("e"),
                    p.getDouble("q"), p.getDouble("m"), p.getInt("x"), p.optDouble("tp", 0.0), p.optDouble("sl", 0.0), p.getLong("t"),
                    p.optDouble("f", 0.0), p.optLong("uf", p.getLong("t")), p.optBoolean("cr", false)).apply {
                    p.optJSONArray("esc")?.let { e -> for (k in 0 until e.length()) e.optJSONArray(k)?.let { x -> escalones.add(doubleArrayOf(x.getDouble(0), x.getDouble(1))) } }
                    trailPct = p.optDouble("tr", 0.0); extremo = p.optDouble("ext", entrada); beTp1 = p.optBoolean("be", false)
                    maxP = p.optDouble("mx", entrada); minP = p.optDouble("mn", entrada) }) } }
            o.optJSONArray("ten")?.let { a -> for (i in 0 until a.length()) { val h = a.getJSONObject(i)
                tenencias.add(Tenencia(h.getString("c"), h.optString("a"), h.getString("s"), h.getDouble("q"), h.getDouble("k"))) } }
            o.optJSONArray("ord")?.let { a -> for (i in 0 until a.length()) { val r = a.getJSONObject(i)
                val ord = Orden(r.getLong("id"), Mercado.valueOf(r.getString("mk")), r.getString("c"), r.optString("a"), r.getString("s"), r.getBoolean("b"),
                    r.getDouble("p"), r.getDouble("i"), r.getDouble("q"), r.getInt("x"), r.optDouble("tp", 0.0), r.optDouble("sl", 0.0), r.getLong("t"), r.getDouble("r"),
                    TipoOrden.valueOf(r.optString("ty", "LIMIT")), r.optDouble("d", 0.0), r.optDouble("cb", 0.0), r.optDouble("ex", 0.0),
                    r.optLong("g", 0), r.optBoolean("ro", false), r.optBoolean("cr", false)).apply { plan = r.optString("pl"); expira = r.optLong("exp", 0) }
                ordenes.add(ord); if (ord.mercado == Mercado.SPOT && !ord.compra && r.has("cm") && !r.isNull("cm")) costeRes[ord.id] = r.optDouble("cm", 0.0) } }
            o.optJSONArray("bots")?.let { a -> for (i in 0 until a.length()) { val b = a.getJSONObject(i)
                val cb = b.optJSONArray("cb"); val qc = b.optJSONArray("qc")
                // el bot multi ya no opera en 1m/5m (perdía en backtests tras comisiones): se pasa a 15m
                val ivB = b.optString("iv").let { if (b.getString("ty") == "MULTI" && it !in BotIA.IV_MULTI) "15m" else it }
                bots.add(Bot(b.getLong("id"), b.getString("ty"), b.getString("c"), b.optString("a"), b.getString("s"), b.getLong("t"),
                    b.optDouble("i", 0.0), b.optLong("cada", 0), b.optLong("prox", 0), b.optInt("nc", 0), b.optDouble("gas", 0.0),
                    b.optDouble("lo", 0.0), b.optDouble("hi", 0.0), b.optInt("n", 0), b.optDouble("inv", 0.0), b.optDouble("caja", 0.0), b.optDouble("base", 0.0),
                    BooleanArray(cb?.length() ?: 0) { cb!!.getBoolean(it) }, DoubleArray(qc?.length() ?: 0) { qc!!.getDouble(it) },
                    b.optDouble("ben", 0.0), b.optInt("ops", 0), ivB, b.optInt("um", 0), b.optInt("am", 0),
                    b.optLong("pid", 0), b.optLong("uv", 0), b.optInt("gan", 0), b.optString("md"),
                    b.optJSONArray("par").let { x -> DoubleArray(x?.length() ?: 0) { x!!.getDouble(it) } },
                    b.optJSONArray("est").let { x -> DoubleArray(x?.length() ?: 0) { x!!.getDouble(it) } }, b.optString("ces"), b.optLong("pa", 0))) } }
            o.optJSONArray("his")?.let { a -> for (i in 0 until a.length()) { val h = a.getJSONObject(i)
                historial.add(Operacion(h.getLong("t"), Mercado.valueOf(h.getString("mk")), h.getString("s"), h.getString("ld"), h.getDouble("e"),
                    h.getDouble("x"), h.getDouble("q"), h.getDouble("p"), h.getDouble("c"), h.getString("m"), h.optString("nt")).apply {
                    dur = h.optLong("du", 0); mae = h.optDouble("ae", 0.0); mfe = h.optDouble("fe", 0.0); botId = h.optLong("bi", 0L) }) } }
            o.optJSONObject("pre")?.let { p -> p.keys().forEach { k -> precios[k] = p.getDouble(k) } }
            o.optJSONObject("rev")?.let { p -> p.keys().forEach { k -> revisado[k] = p.getLong(k) } }
            o.optJSONObject("fr")?.let { p -> p.keys().forEach { k -> tasaFunding[k] = p.getDouble(k) } }
            limiteDia = o.optDouble("lpd", 0.0); maxOpsDia = o.optInt("mo", 0); perdidasSeguidas = o.optInt("ps", 0)
            pausaMin = o.optInt("pm", 30); objetivoDia = o.optDouble("od", 0.0)
        } catch (e: Exception) { reiniciar() }
    }

    private fun ahora() = System.currentTimeMillis() / 1000
}

/** Formato de precio para avisos del simulador. */
internal fun signoSim(x: Double) = (if (x >= 0) "+" else "") + fmtSim(x)
internal fun fmtSim(x: Double): String = when { x == 0.0 -> "0"; Math.abs(x) >= 1 -> "%,.2f".format(x); else -> "%.6g".format(x) }
