package com.hunter.btc

/**
 * Indicadores avanzados escritos desde las fórmulas públicas (no hay código copiado
 * de scripts de terceros). Puros, probados en la JVM. Ninguno usa datos futuros
 * para un valor pasado: lo que se dibuja desplazado (nube de Ichimoku, Chikou) se
 * calcula con lo ya cerrado.
 */
object IndicadoresExtra {

    private fun maxEn(h: FloatArray, i: Int, n: Int): Float { var m = -Float.MAX_VALUE; for (k in i - n + 1..i) if (h[k] > m) m = h[k]; return m }
    private fun minEn(l: FloatArray, i: Int, n: Int): Float { var m = Float.MAX_VALUE; for (k in i - n + 1..i) if (l[k] < m) m = l[k]; return m }

    // ── Supertrend ──
    class Supertrend(val linea: FloatArray, /** +1 alcista, −1 bajista, 0 sin dato. */ val dir: IntArray)
    fun supertrend(h: FloatArray, l: FloatArray, c: FloatArray, n: Int = 10, mult: Float = 3f): Supertrend {
        val sz = c.size; val linea = FloatArray(sz) { Float.NaN }; val dir = IntArray(sz)
        val atr = Indicadores.atr(h, l, c, n)
        var arriba = Float.NaN; var abajo = Float.NaN; var d = 1
        for (i in 0 until sz) {
            if (atr[i].isNaN()) continue
            val m = (h[i] + l[i]) / 2
            val ub = m + mult * atr[i]; val lb = m - mult * atr[i]
            val prevC = if (i > 0) c[i - 1] else c[i]
            arriba = if (arriba.isNaN() || ub < arriba || prevC > arriba) ub else arriba
            abajo = if (abajo.isNaN() || lb > abajo || prevC < abajo) lb else abajo
            d = when { c[i] > arriba -> 1; c[i] < abajo -> -1; else -> d }
            dir[i] = d; linea[i] = if (d == 1) abajo else arriba
        }
        return Supertrend(linea, dir)
    }

    // ── Ichimoku (9, 26, 52) ──
    /** [spanA]/[spanB] ya desplazados: el valor en i es la nube que corresponde a la vela i (calculada en i−26). */
    class Ichimoku(val tenkan: FloatArray, val kijun: FloatArray, val spanA: FloatArray, val spanB: FloatArray, val chikou: FloatArray)
    fun ichimoku(h: FloatArray, l: FloatArray, c: FloatArray, t: Int = 9, k: Int = 26, s: Int = 52): Ichimoku {
        val n = c.size
        fun medio(p: Int) = FloatArray(n) { i -> if (i < p - 1) Float.NaN else (maxEn(h, i, p) + minEn(l, i, p)) / 2 }
        val ten = medio(t); val kij = medio(k); val sb = medio(s)
        val a = FloatArray(n) { i -> val j = i - k; if (j < 0 || ten[j].isNaN() || kij[j].isNaN()) Float.NaN else (ten[j] + kij[j]) / 2 }
        val b = FloatArray(n) { i -> val j = i - k; if (j < 0) Float.NaN else sb[j] }
        // Chikou: el cierre de hoy dibujado 26 velas atrás (solo dibujo)
        val ch = FloatArray(n) { i -> if (i + k < n) c[i + k] else Float.NaN }
        return Ichimoku(ten, kij, a, b, ch)
    }

    // ── ADX / DMI (Wilder) ──
    class Adx(val adx: FloatArray, val masDI: FloatArray, val menosDI: FloatArray)
    fun adx(h: FloatArray, l: FloatArray, c: FloatArray, n: Int = 14): Adx {
        val sz = c.size; val adx = FloatArray(sz) { Float.NaN }; val pdi = FloatArray(sz) { Float.NaN }; val mdi = FloatArray(sz) { Float.NaN }
        if (sz <= 2 * n) return Adx(adx, pdi, mdi)
        var tr = 0.0; var pdm = 0.0; var mdm = 0.0; var dxSum = 0.0; var a = 0.0
        for (i in 1 until sz) {
            val up = h[i] - h[i - 1]; val dn = l[i - 1] - l[i]
            val p = if (up > dn && up > 0) up.toDouble() else 0.0; val m = if (dn > up && dn > 0) dn.toDouble() else 0.0
            val t = maxOf(h[i] - l[i], Math.abs(h[i] - c[i - 1]), Math.abs(l[i] - c[i - 1])).toDouble()
            if (i <= n) { tr += t; pdm += p; mdm += m } else { tr = tr - tr / n + t; pdm = pdm - pdm / n + p; mdm = mdm - mdm / n + m }
            if (i < n || tr <= 0) continue
            val pd = 100 * pdm / tr; val md = 100 * mdm / tr
            pdi[i] = pd.toFloat(); mdi[i] = md.toFloat()
            val dx = if (pd + md > 0) 100 * Math.abs(pd - md) / (pd + md) else 0.0
            if (i < 2 * n - 1) dxSum += dx
            else if (i == 2 * n - 1) { dxSum += dx; a = dxSum / n; adx[i] = a.toFloat() }
            else { a = (a * (n - 1) + dx) / n; adx[i] = a.toFloat() }
        }
        return Adx(adx, pdi, mdi)
    }

    // ── Canales ──
    class Canal(val alta: FloatArray, val media: FloatArray, val baja: FloatArray)
    fun keltner(h: FloatArray, l: FloatArray, c: FloatArray, n: Int = 20, mult: Float = 2f, nAtr: Int = 10): Canal {
        val m = Indicadores.ema(c, n); val a = Indicadores.atr(h, l, c, nAtr)
        return Canal(FloatArray(c.size) { m[it] + mult * a[it] }, m, FloatArray(c.size) { m[it] - mult * a[it] })
    }
    fun donchian(h: FloatArray, l: FloatArray, n: Int = 20): Canal {
        val sz = h.size
        val hi = FloatArray(sz) { i -> if (i < n - 1) Float.NaN else maxEn(h, i, n) }
        val lo = FloatArray(sz) { i -> if (i < n - 1) Float.NaN else minEn(l, i, n) }
        return Canal(hi, FloatArray(sz) { (hi[it] + lo[it]) / 2 }, lo)
    }

    // ── Squeeze (Bollinger dentro de Keltner) + momentum por regresión lineal ──
    class Squeeze(/** true = comprimido (Bollinger dentro de Keltner). */ val on: BooleanArray, val momentum: FloatArray)
    fun squeeze(h: FloatArray, l: FloatArray, c: FloatArray, n: Int = 20, kBb: Float = 2f, kKc: Float = 1.5f): Squeeze {
        val sz = c.size; val bb = Indicadores.bollinger(c, n, kBb); val kc = keltner(h, l, c, n, kKc, n)
        val on = BooleanArray(sz) { i -> !bb.alta[i].isNaN() && !kc.alta[i].isNaN() && bb.alta[i] < kc.alta[i] && bb.baja[i] > kc.baja[i] }
        val dc = donchian(h, l, n); val sm = Indicadores.sma(c, n)
        val dif = FloatArray(sz) { i -> if (dc.media[i].isNaN() || sm[i].isNaN()) Float.NaN else c[i] - (dc.media[i] + sm[i]) / 2 }
        val mom = FloatArray(sz) { Float.NaN }
        for (i in 0 until sz) {
            if (i < n - 1) continue
            var ok = true; var sx = 0.0; var sy = 0.0; var sxy = 0.0; var sxx = 0.0
            for (k in 0 until n) { val y = dif[i - n + 1 + k]; if (y.isNaN()) { ok = false; break }; sx += k; sy += y; sxy += k * y.toDouble(); sxx += k * k.toDouble() }
            if (!ok) continue
            val pend = (n * sxy - sx * sy) / (n * sxx - sx * sx); val corte = (sy - pend * sx) / n
            mom[i] = (corte + pend * (n - 1)).toFloat()
        }
        return Squeeze(on, mom)
    }

    // ── Smart Money: estructura, order blocks y fair value gaps ──
    /** Zona [abajo, arriba] desde la vela [desde] hasta [hasta] (−1 = sigue viva). */
    class Zona(val tipo: String, val alcista: Boolean, val desde: Int, var hasta: Int, val abajo: Float, val arriba: Float)
    class Marca(val i: Int, val precio: Float, val texto: String, val alcista: Boolean)
    class Smc(val zonas: List<Zona>, val marcas: List<Marca>)

    /** Pivote de máximos/mínimos confirmado con [lado] velas a cada lado (se conoce [lado] velas después). */
    fun smc(o: FloatArray, h: FloatArray, l: FloatArray, c: FloatArray, lado: Int = 5, maxZonas: Int = 12): Smc {
        val n = c.size; val zonas = ArrayList<Zona>(); val marcas = ArrayList<Marca>()
        // FVG: hueco entre la vela i−2 y la i
        for (i in 2 until n) {
            if (l[i] > h[i - 2]) zonas.add(Zona("FVG", true, i - 1, -1, h[i - 2], l[i]))
            else if (h[i] < l[i - 2]) zonas.add(Zona("FVG", false, i - 1, -1, h[i], l[i - 2]))
        }
        // estructura: rupturas de los últimos pivotes confirmados (BOS a favor, CHoCH en contra)
        var ultMax = Float.NaN; var ultMin = Float.NaN; var tendencia = 0
        var usadoMax = true; var usadoMin = true
        for (i in 0 until n) {
            val p = i - lado
            if (p >= lado) {
                var esMax = true; var esMin = true
                for (k in p - lado..p + lado) { if (k == p) continue; if (h[k] >= h[p]) esMax = false; if (l[k] <= l[p]) esMin = false }
                if (esMax) { ultMax = h[p]; usadoMax = false }
                if (esMin) { ultMin = l[p]; usadoMin = false }
            }
            if (!usadoMax && !ultMax.isNaN() && c[i] > ultMax) {
                marcas.add(Marca(i, ultMax, if (tendencia == -1) "CHoCH" else "BOS", true)); tendencia = 1; usadoMax = true
                // order block alcista: la última vela bajista antes del impulso
                for (k in i - 1 downTo maxOf(0, i - 15)) if (c[k] < o[k]) { zonas.add(Zona("OB", true, k, -1, l[k], h[k])); break }
            }
            if (!usadoMin && !ultMin.isNaN() && c[i] < ultMin) {
                marcas.add(Marca(i, ultMin, if (tendencia == 1) "CHoCH" else "BOS", false)); tendencia = -1; usadoMin = true
                for (k in i - 1 downTo maxOf(0, i - 15)) if (c[k] > o[k]) { zonas.add(Zona("OB", false, k, -1, l[k], h[k])); break }
            }
        }
        // mitigación: una FVG se cierra cuando el precio la rellena; un OB cuando se cierra al otro lado
        for (z in zonas) for (i in z.desde + 2 until n) {
            val fin = when {
                z.tipo == "FVG" && z.alcista -> l[i] <= z.abajo
                z.tipo == "FVG" -> h[i] >= z.arriba
                z.alcista -> c[i] < z.abajo
                else -> c[i] > z.arriba
            }
            if (fin) { z.hasta = i; break }
        }
        // las vivas primero y las más recientes
        val orden = zonas.sortedWith(compareBy<Zona> { if (it.hasta == -1) 0 else 1 }.thenByDescending { it.desde })
        return Smc(orden.take(maxZonas), marcas.takeLast(10))
    }

    // ── Perfil de volumen ──
    class Perfil(val desde: Float, val paso: Float, val volumen: FloatArray, val poc: Float, val vaBaja: Float, val vaAlta: Float)
    /** Volumen por precio de las velas i0 a i1 en cubos tramos; área de valor del 70 %. */
    fun perfil(h: FloatArray, l: FloatArray, vol: FloatArray, i0: Int, i1: Int, cubos: Int = 24): Perfil? {
        if (i1 < i0 || cubos < 2) return null
        var lo = Float.MAX_VALUE; var hi = -Float.MAX_VALUE
        for (i in i0..i1) { if (l[i] < lo) lo = l[i]; if (h[i] > hi) hi = h[i] }
        if (hi <= lo) return null
        val paso = (hi - lo) / cubos; val v = FloatArray(cubos)
        for (i in i0..i1) {
            // reparte el volumen de la vela entre los tramos que toca
            val a = ((l[i] - lo) / paso).toInt().coerceIn(0, cubos - 1); val b = ((h[i] - lo) / paso).toInt().coerceIn(0, cubos - 1)
            val parte = vol[i] / (b - a + 1); for (k in a..b) v[k] += parte
        }
        var poc = 0; for (k in 1 until cubos) if (v[k] > v[poc]) poc = k
        val total = v.sum(); var acc = v[poc]; var a = poc; var b = poc
        while (acc < total * 0.7f && (a > 0 || b < cubos - 1)) {
            val sigA = if (a > 0) v[a - 1] else -1f; val sigB = if (b < cubos - 1) v[b + 1] else -1f
            if (sigB >= sigA) { b++; acc += v[b] } else { a--; acc += v[a] }
        }
        return Perfil(lo, paso, v, lo + (poc + 0.5f) * paso, lo + a * paso, lo + (b + 1) * paso)
    }

    // ── Pivotes clásicos del día anterior (UTC) ──
    class Pivotes(val p: Float, val r1: Float, val r2: Float, val s1: Float, val s2: Float)
    fun pivotesDiarios(t: LongArray, h: FloatArray, l: FloatArray, c: FloatArray): Pivotes? {
        val n = c.size; if (n < 2) return null
        val hoy = Math.floorDiv(t[n - 1], 86_400L)
        var hi = -Float.MAX_VALUE; var lo = Float.MAX_VALUE; var cierre = Float.NaN; var hay = false
        for (i in 0 until n) if (Math.floorDiv(t[i], 86_400L) == hoy - 1) { hay = true; if (h[i] > hi) hi = h[i]; if (l[i] < lo) lo = l[i]; cierre = c[i] }
        if (!hay) return null
        val p = (hi + lo + cierre) / 3
        return Pivotes(p, 2 * p - lo, p + (hi - lo), 2 * p - hi, p - (hi - lo))
    }

    // ── Fibonacci sobre el último tramo (máximo y mínimo de [i0..i1]) ──
    val NIVELES_FIB = floatArrayOf(0f, 0.236f, 0.382f, 0.5f, 0.618f, 0.786f, 1f)
    /** Niveles de retroceso: si el máximo es posterior al mínimo, se mide la subida (0 = máximo). */
    fun fibonacci(h: FloatArray, l: FloatArray, i0: Int, i1: Int): List<Pair<Float, Float>> {
        if (i1 <= i0) return emptyList()
        var iMax = i0; var iMin = i0
        for (i in i0..i1) { if (h[i] > h[iMax]) iMax = i; if (l[i] < l[iMin]) iMin = i }
        val alto = h[iMax]; val bajo = l[iMin]; if (alto <= bajo) return emptyList()
        val sube = iMax > iMin
        return NIVELES_FIB.map { f -> f to (if (sube) alto - (alto - bajo) * f else bajo + (alto - bajo) * f) }
    }
}
