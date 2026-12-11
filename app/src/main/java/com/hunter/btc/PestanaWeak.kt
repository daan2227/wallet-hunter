package com.hunter.btc

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.view.Gravity
import android.view.ViewGroup
import android.widget.*
import java.math.BigInteger

/**
 * Auditoría de claves débiles, como PÁGINA de MainActivity.
 *
 * El estado y los hilos viven en [WeakController], un SINGLETON de proceso, no
 * en la Activity: así la auditoría sobrevive a que el sistema recree la pantalla
 * o mande la app a segundo plano (pasaba que salir a conceder un permiso a mitad
 * de búsqueda la dejaba en un estado inconsistente). Las vistas son anulables y
 * se vuelven a enlazar al reconstruir la pestaña; mientras no hay pantalla, la
 * lógica sigue (Kangaroo, red, guardado) y solo se saltan las actualizaciones de
 * UI. El WakeLock lo pone [WeakService].
 *
 * Kangaroo necesita la clave pública Y un rango donde esté la privada. En una
 * dirección cualquiera la clave puede estar en cualquier punto de [1, 2^256] y
 * encontrarla es justo lo que protege Bitcoin. Lo único auditable es lo MAL
 * generado: carteras cuya privada salió de poca entropía y cayó en un rango
 * pequeño. Si su clave pública está publicada (la dirección gastó), Kangaroo
 * sobre [1, 2^bits) la encuentra en √ del rango. Sirve para revisar TUS propias
 * direcciones, no las de terceros.
 */
internal fun MainActivity.buildWeakTab(): ScrollView = WeakController.construir(this)

object WeakController {

    private const val BITS_MIN = 20
    private const val BITS_MAX = 256   // tope teórico: una privada es un número de 256 bits (justo por debajo de n).
    private const val BITS_SUG = 50
    private const val OPS_POR_SEG = 7_000_000.0
    private const val UMBRAL_LISTA = 2000
    // Cuántas direcciones se resuelven en la red a la vez. Moderado para no
    // toparse con el límite de ritmo del explorador.
    private const val NUCLEOS_RED = 5
    // Por encima de esto, el fichero NO se carga a RAM: se lee desde disco a
    // medida que la auditoría avanza (para ficheros de cientos de MB o GB).
    private const val UMBRAL_STREAM_BYTES = 80L * 1024 * 1024
    private const val FIN = "\u0000FIN"   // centinela de fin de la cola en streaming
    // Valores del deslizador de "max seconds per key": 0 = sin tope, y luego
    // saltos útiles (no una regla lineal con cientos de posiciones inútiles).
    private val TOPES = intArrayOf(0, 1, 2, 3, 5, 10, 15, 30, 60, 120, 300)

    private val h = Handler(Looper.getMainLooper())
    // La Activity actual (para el selector de archivos, que necesita una); el
    // resto usa el contexto de aplicación, que no muere con la pantalla.
    private var act: MainActivity? = null
    private var appCtx: Context? = null
    private fun dp(v: Int) = ((appCtx?.resources?.displayMetrics?.density ?: 3f) * v).toInt()

    private var claves: List<String> = emptyList()
    private var indice = 0
    private var bits = 64
    // División del rango [1, 2^bits) en partes iguales (repartir entre dispositivos). 1 = todo.
    private var wSplitParts = 1
    private var wSplitPart = 1
    private var presupuesto = 2.0
    private var topeSeg = 0.0
    private var claveInicioMs = 0L
    private var ritmoDisp = OPS_POR_SEG
    private var corriendo = false
    private var hallados = 0
    // Desglose del resultado de resolver cada entrada: direcciones sin clave
    // pública publicada (nunca gastaron → nada que auditar) y las que no se
    // pudieron comprobar por red. Son AtomicInteger porque los tocan los hilos.
    private val conPubkey = java.util.concurrent.atomic.AtomicInteger(0)
    private val sinPubkey = java.util.concurrent.atomic.AtomicInteger(0)
    private val fallosRed = java.util.concurrent.atomic.AtomicInteger(0)
    // Las entradas que NO dieron clave, para exportar o reintentar: por red
    // (se pueden reintentar) y sin clave pública publicada. Acotadas por si la
    // lista es enorme. Las tocan los hilos resolutores.
    private val noResueltas = java.util.concurrent.ConcurrentLinkedQueue<String>()
    private val sinClave = java.util.concurrent.ConcurrentLinkedQueue<String>()
    private fun capAdd(q: java.util.concurrent.ConcurrentLinkedQueue<String>, e: String) {
        if (q.size < 100000) q.add(e)
    }

    private var cargadas: List<String> = emptyList()

    // Prefetch de claves públicas: varios hilos resuelven las direcciones de la
    // cola por adelantado mientras Kangaroo cracea la actual. resueltas[i] =
    // clave comprimida, "" = esa línea no da clave; ausencia = resolviéndose.
    private val resueltas = java.util.concurrent.ConcurrentHashMap<Int, String>()
    private val prefetchIdx = java.util.concurrent.atomic.AtomicInteger(0)
    private val generacion = java.util.concurrent.atomic.AtomicInteger(0)

    // Modo streaming (ficheros enormes): las claves no viven en RAM; un hilo
    // productor las lee del disco y las va dejando resueltas en una cola
    // acotada, y el consumidor (el bucle de crackeo) las recoge. Memoria
    // limitada a la cola, sea el fichero de 10 MB o de 10 GB.
    private var streamMode = false
    private var streamUri: Uri? = null
    private var streamTotal = 0   // 0 = desconocido (no se cuenta un fichero enorme)
    private val colaStream = java.util.concurrent.LinkedBlockingQueue<String>(1024)
    // Pipeline del streaming: un lector mete claves CRUDAS en colaRaw, y varios
    // resolutores (NUCLEOS_RED) las resuelven en paralelo a colaStream. Así los
    // lookups de direcciones van en paralelo también en streaming.
    private val colaRaw = java.util.concurrent.LinkedBlockingQueue<String>(1024)
    private val lectorVivo = java.util.concurrent.atomic.AtomicBoolean(false)
    private val resolviendo = java.util.concurrent.atomic.AtomicInteger(0)
    // El productor está vivo: si muere (fin de fichero o error) y la cola se
    // vacía, el consumidor da por terminado en vez de sondear null para siempre.
    private val productorVivo = java.util.concurrent.atomic.AtomicBoolean(false)

    private val reClaves = Regex(
        "0[23][0-9a-fA-F]{64}" +
        "|04[0-9a-fA-F]{128}" +
        "|bc1[a-z0-9]{6,87}" +
        "|[13][a-km-zA-HJ-NP-Z1-9]{25,34}")

    // Vistas anulables: se re-enlazan al reconstruir la pestaña y valen null
    // mientras no hay pantalla (todas las escrituras van con ?. ).
    private var etClaves: EditText? = null
    private var tvCargadas: TextView? = null
    private var sbBits: SeekBar? = null
    private var tvBits: TextView? = null
    private var tvEstim: TextView? = null
    private var sbPresu: SeekBar? = null
    private var tvPresu: TextView? = null
    private var sbTope: SeekBar? = null
    private var tvTope: TextView? = null
    private var sbTam: SeekBar? = null
    private var tvTam: TextView? = null
    // Tamaños de tanda del kangaroo multiobjetivo (claves por pasada). 1 = una a una.
    private val TAMS = intArrayOf(1, 8, 16, 32, 64)
    private var tamTanda = 16
    private fun tamActual(): Int = TAMS[(sbTam?.progress ?: TAMS.indexOf(16)).coerceIn(0, TAMS.size - 1)]
    private var tvEstado: TextView? = null
    private var btnCsv: android.view.View? = null
    private var barraProg: BarraProgreso? = null
    private var vacioWeak: android.view.View? = null
    private var resultadosBox: LinearLayout? = null
    private var logBox: LinearLayout? = null
    private var fuenteNombre = "pasted keys"   // de dónde salió la lista actual
    private var logExpandido = false           // si el terminal muestra el historial antiguo
    @Volatile private var bsgsBatchOn = false   // auditoría BSGS por lotes en curso
    private var bsgsCampana: String? = null     // identidad de la búsqueda BSGS en curso (punto de control)
    private var btnBsgs: Button? = null
    private var anilloCard: AnilloProgreso? = null   // anillo de progreso (propuesta B)
    private var chipHunting: android.view.View? = null
    // Etiqueta en dos líneas del botón 50/50 "otros motores".
    private const val BSGS_CORTO = "Solve BSGS\nsmall range"
    private const val LOG_RECIENTES = 10       // líneas visibles sin desplegar
    private const val LOG_CAP = 50             // cuántas auditorías se recuerdan
    private var btn: Button? = null
    private var statsCard: LinearLayout? = null
    private var tvSpeed: TextView? = null
    private var tvSpeedU: TextView? = null
    private var tvPeak: TextView? = null
    private var chart: SpeedChartView? = null
    private var tvOps: TextView? = null
    private var tvTime: TextView? = null
    private var tvProg: TextView? = null
    private var tvKeys: TextView? = null

    private val tickToken = Any()
    private var intervaloTick = 1000L   // ms entre sondeos; se adapta por clave
    private var inicioMs = 0L
    private var opsPrevias = 0.0
    private var presuActual = 0.0
    private var ultTotalOps = 0.0
    private var ultMs = 0L
    private var pico = 0.0
    private var ultChartMs = 0L

    /** Construye (o reconstruye) la vista y la enlaza al estado actual. Si hay
     *  una auditoría en curso, la restaura sin reiniciarla. */
    fun construir(a: MainActivity): ScrollView {
        act = a
        appCtx = a.applicationContext
        if (!corriendo) ritmoDisp = try {
            a.getSharedPreferences("weakkey", Context.MODE_PRIVATE)
                .getFloat("ritmo", OPS_POR_SEG.toFloat()).toDouble()
        } catch (e: Throwable) { OPS_POR_SEG }

        fun rotulo(t: String) = TextView(a).apply {
            text = t; textSize = AppTheme.SP_CAPTION; setTextColor(AppTheme.TXT_SEC)
            typeface = AppTheme.medium(context); setPadding(0, 0, 0, dp(6))
        }

        val scroll = ScrollView(a).apply { background = AppTheme.fondoApp() }
        val root = LinearLayout(a).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(20), dp(24), dp(20), dp(24))
        }
        scroll.addView(root)

        root.addView(LinearLayout(a).apply {
            orientation = LinearLayout.HORIZONTAL; gravity = Gravity.CENTER_VERTICAL
            addView(TextView(a).apply {
                text = "Weak-key audit"
                textSize = 24f; setTextColor(AppTheme.TXT_PRI)
                typeface = AppTheme.title(context)
                layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
            })
        })
        // El chip "Hunting" ya no se enseña: la cifra con el rosetón girando arriba dice lo mismo.
        // Se crea igual para que el resto del código que lo muestra/oculta no cambie.
        Ui.chipEstado(a, "Hunting").apply {
            visibility = if (corriendo) android.view.View.VISIBLE else android.view.View.GONE
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT,
                ViewGroup.LayoutParams.WRAP_CONTENT).apply { topMargin = dp(10) }
            chipHunting = this
        }
        root.addView(TextView(a).apply {
            text = "Kangaroo over a small range for public keys that have spent. " +
                   "Finds only keys generated with too little entropy (a private key " +
                   "that landed in [1, 2^bits)). A properly generated key will never " +
                   "show up here. Use it to check your own addresses."
            textSize = AppTheme.SP_CAPTION; setTextColor(AppTheme.TXT_SEC)
            typeface = AppTheme.body(context); setLineSpacing(0f, 1.35f)
            setPadding(0, dp(8), 0, dp(16))
        })

        root.addView(rotulo("Public keys (02…/03…/04…) or spent addresses, one per line"))
        val vClaves = EditText(a).apply {
            hint = "02abc…\n03def…\n1Address…"
            setHorizontallyScrolling(false); maxLines = 8; minLines = 4
            gravity = Gravity.TOP or Gravity.START
            textSize = AppTheme.SP_CAPTION
            setTextColor(AppTheme.TXT_PRI); setHintTextColor(AppTheme.TXT_MUTED)
            typeface = AppTheme.mono(context)
            background = Ui.cardBg(AppTheme.R_INNER, AppTheme.BG_ELEV, context)   // como Ui.input
            setPadding(dp(14), dp(12), dp(14), dp(12))
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT)
        }
        etClaves = vClaves
        root.addView(vClaves)

        root.addView(Ui.ghost(a, "Load CSV / text file", AppTheme.TXT_PRI).apply {
            (layoutParams as LinearLayout.LayoutParams).topMargin = dp(10)
            setOnClickListener { elegirCsv() }
            btnCsv = this
        })
        root.addView(Ui.ghost(a, "From xpub / ypub / zpub…", AppTheme.TXT_PRI).apply {
            (layoutParams as LinearLayout.LayoutParams).topMargin = dp(8)
            setOnClickListener { dialogoXpub() }
        })
        root.addView(Ui.ghost(a, "Brainwallet check…", AppTheme.TXT_PRI).apply {
            (layoutParams as LinearLayout.LayoutParams).topMargin = dp(8)
            setOnClickListener { dialogoBrainwallet() }
        })
        root.addView(Ui.ghost(a, "Weak-RNG seed scan…", AppTheme.TXT_PRI).apply {
            (layoutParams as LinearLayout.LayoutParams).topMargin = dp(8)
            setOnClickListener { dialogoSemillaDebil() }
        })
        val vCargadas = TextView(a).apply {
            textSize = AppTheme.SP_CAPTION; setTextColor(AppTheme.ACCENT)
            typeface = AppTheme.medium(context); visibility = android.view.View.GONE
            setPadding(dp(2), dp(10), dp(2), 0)
            setOnClickListener {
                cargadas = emptyList(); streamMode = false; streamUri = null
                fuenteNombre = "pasted keys"
                mostrarResumenCargadas()
                aviso("List cleared.")
            }
        }
        tvCargadas = vCargadas
        root.addView(vCargadas)

        val cabRango = LinearLayout(a).apply {
            orientation = LinearLayout.HORIZONTAL; gravity = Gravity.CENTER_VERTICAL
            setPadding(0, dp(16), 0, dp(2))
        }
        cabRango.addView(rotulo("Search range").apply {
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        })
        val vBits = TextView(a).apply {
            textSize = AppTheme.SP_BODY; setTextColor(AppTheme.TXT_PRI)
            typeface = AppTheme.bold(context)
        }
        tvBits = vBits
        cabRango.addView(vBits)
        root.addView(cabRango)

        val vSb = SeekBar(a).apply {
            Ui.tintarDeslizador(this)
            max = BITS_MAX - BITS_MIN
            progress = (if (corriendo) bits else BITS_SUG) - BITS_MIN
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT)
            setOnSeekBarChangeListener(object : SeekBar.OnSeekBarChangeListener {
                override fun onProgressChanged(sb: SeekBar?, p: Int, u: Boolean) { estimar() }
                override fun onStartTrackingTouch(sb: SeekBar?) {}
                override fun onStopTrackingTouch(sb: SeekBar?) {}
            })
        }
        sbBits = vSb
        root.addView(vSb)
        val ejes = LinearLayout(a).apply {
            orientation = LinearLayout.HORIZONTAL; setPadding(0, dp(2), 0, 0)
        }
        ejes.addView(TextView(a).apply {
            text = "$BITS_MIN"; textSize = AppTheme.SP_MICRO; setTextColor(AppTheme.TXT_MUTED)
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        })
        ejes.addView(TextView(a).apply {
            text = "suggested $BITS_SUG"; textSize = AppTheme.SP_MICRO
            setTextColor(AppTheme.TXT_MUTED); gravity = Gravity.CENTER
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        })
        ejes.addView(TextView(a).apply {
            text = "$BITS_MAX"; textSize = AppTheme.SP_MICRO; setTextColor(AppTheme.TXT_MUTED)
            gravity = Gravity.END
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        })
        root.addView(ejes)

        // ── Dividir [1, 2^bits) en partes iguales (repartir entre dispositivos) ──
        // Lo aplica lanzarMulti() al rango justo antes de arrancar el Kangaroo.
        val tvWS = TextView(a).apply {
            textSize = AppTheme.SP_CAPTION; setTextColor(AppTheme.TXT_SEC)
            typeface = AppTheme.body(context); setPadding(0, dp(14), 0, dp(6))
            text = "Split range into equal parts"
        }
        root.addView(tvWS)
        fun valWS() = TextView(a).apply { textSize = AppTheme.SP_BODY; setTextColor(AppTheme.TXT_PRI); typeface = AppTheme.bold(context) }
        val tvWN = valWS(); val tvWK = valWS()
        val sbWN = SeekBar(a).apply { Ui.tintarDeslizador(this); max = 31; progress = (wSplitParts - 1).coerceIn(0, 31)
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT) }
        val sbWK = SeekBar(a).apply { Ui.tintarDeslizador(this); max = (wSplitParts - 1).coerceAtLeast(0); progress = (wSplitPart - 1).coerceAtLeast(0)
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT) }
        fun filaWS(rot: String, v: TextView, sb: SeekBar) = LinearLayout(a).apply {
            orientation = LinearLayout.VERTICAL
            addView(LinearLayout(a).apply {
                orientation = LinearLayout.HORIZONTAL; gravity = Gravity.CENTER_VERTICAL
                addView(TextView(a).apply {
                    text = rot; textSize = AppTheme.SP_CAPTION; setTextColor(AppTheme.TXT_SEC)
                    typeface = AppTheme.medium(context)
                    layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
                })
                addView(v)
            })
            addView(sb)
        }
        var aplicandoWS = false
        fun aplicarWS() {
            if (aplicandoWS) return
            aplicandoWS = true
            val n = sbWN.progress + 1
            tvWN.text = "$n"
            sbWK.max = (n - 1).coerceAtLeast(0)
            val kk = (sbWK.progress + 1).coerceIn(1, n)
            tvWK.text = "$kk"
            wSplitParts = n; wSplitPart = kk
            tvWS.text = if (n == 1) "Split range into equal parts"
                        else "Part $kk of $n · this device scans only this slice of [1, 2^bits)"
            aplicandoWS = false
        }
        val seekWS = object : SeekBar.OnSeekBarChangeListener {
            override fun onProgressChanged(sb: SeekBar?, p: Int, u: Boolean) { if (u) aplicarWS() }
            override fun onStartTrackingTouch(sb: SeekBar?) {}
            override fun onStopTrackingTouch(sb: SeekBar?) {}
        }
        sbWN.setOnSeekBarChangeListener(seekWS); sbWK.setOnSeekBarChangeListener(seekWS)
        root.addView(filaWS("Parts", tvWN, sbWN))
        root.addView(filaWS("Part", tvWK, sbWK))
        tvWN.text = "$wSplitParts"; tvWK.text = "$wSplitPart"

        // Estimación en un panel con un filo de acento a la izquierda, para que se
        // lea como un aviso y no como texto suelto. Dos capas: debajo, una franja
        // naranja a tamaño completo; encima, el relleno OPACO (panel oscuro con un
        // pelín de tinte cálido) metido 3dp por la izquierda, que tapa la franja
        // salvo esos 3dp — así queda el filo. El relleno tiene que ser opaco: si es
        // translúcido, el naranja de debajo se ve entero (el panel salía todo
        // naranja y el texto no se leía). Va por capas y no por una vista hija
        // porque un alto MATCH_PARENT en un LinearLayout horizontal a veces colapsa.
        val vEstim = TextView(a).apply {
            textSize = AppTheme.SP_CAPTION; setTextColor(AppTheme.WARN)
            typeface = AppTheme.body(context); setLineSpacing(0f, 1.35f)
            val r = dp(AppTheme.R_INNER).toFloat()
            // Relleno = BG_ELEV mezclado un 14 % hacia el naranja (según el tema).
            fun comp(canal: (Int) -> Int, f: Float) =
                (canal(AppTheme.BG_ELEV) * (1 - f) + canal(AppTheme.WARN) * f).toInt().coerceIn(0, 255)
            val fill = android.graphics.Color.rgb(
                comp({ android.graphics.Color.red(it) }, 0.14f),
                comp({ android.graphics.Color.green(it) }, 0.14f),
                comp({ android.graphics.Color.blue(it) }, 0.14f))
            val franja = android.graphics.drawable.GradientDrawable().apply {
                setColor(AppTheme.WARN); cornerRadius = r
            }
            val relleno = android.graphics.drawable.GradientDrawable().apply {
                cornerRadius = r
                setColor(fill)                                                  // opaco
                setStroke(dp(1), (AppTheme.WARN and 0x00FFFFFF) or 0x4D000000)  // borde naranja ~30 %
            }
            background = android.graphics.drawable.LayerDrawable(arrayOf(franja, relleno)).apply {
                setLayerInset(1, dp(3), 0, 0, 0)
            }
            setPadding(dp(16), dp(11), dp(13), dp(11))
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT
            ).apply { topMargin = dp(10) }
        }
        tvEstim = vEstim
        root.addView(vEstim)

        // Deslizadores de presupuesto y de tope por clave, como el del rango.
        fun bloqueSlider(titulo: String, maxProg: Int, prog0: Int,
                         minTxt: String, maxTxt: String): Pair<SeekBar, TextView> {
            val cab = LinearLayout(a).apply {
                orientation = LinearLayout.HORIZONTAL; gravity = Gravity.CENTER_VERTICAL
                setPadding(0, dp(16), 0, dp(2))
            }
            cab.addView(rotulo(titulo).apply {
                layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
            })
            val tv = TextView(a).apply {
                textSize = AppTheme.SP_BODY; setTextColor(AppTheme.TXT_PRI); typeface = AppTheme.bold(context)
            }
            cab.addView(tv)
            root.addView(cab)
            val sb = SeekBar(a).apply {
                Ui.tintarDeslizador(this)
                max = maxProg; progress = prog0
                layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT,
                    ViewGroup.LayoutParams.WRAP_CONTENT)
                setOnSeekBarChangeListener(object : SeekBar.OnSeekBarChangeListener {
                    override fun onProgressChanged(s: SeekBar?, p: Int, u: Boolean) { estimar() }
                    override fun onStartTrackingTouch(s: SeekBar?) {}
                    override fun onStopTrackingTouch(s: SeekBar?) {}
                })
            }
            root.addView(sb)
            val ax = LinearLayout(a).apply {
                orientation = LinearLayout.HORIZONTAL; setPadding(0, dp(2), 0, 0)
            }
            ax.addView(TextView(a).apply {
                text = minTxt; textSize = AppTheme.SP_MICRO; setTextColor(AppTheme.TXT_MUTED)
                layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
            })
            ax.addView(TextView(a).apply {
                text = maxTxt; textSize = AppTheme.SP_MICRO; setTextColor(AppTheme.TXT_MUTED); gravity = Gravity.END
                layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
            })
            root.addView(ax)
            return sb to tv
        }

        val presuProg0 = if (corriendo) Math.round((presupuesto - 2.0) / 0.5).toInt().coerceIn(0, 4) else 0
        val (vSbPresu, vTvPresu) = bloqueSlider("Budget × √ (surer, slower →)", 4, presuProg0, "2.0", "4.0")
        sbPresu = vSbPresu; tvPresu = vTvPresu

        val topeProg0 = if (corriendo && topeSeg > 0)
            TOPES.indexOfFirst { it.toDouble() >= topeSeg }.let { if (it < 0) TOPES.size - 1 else it } else 0
        val (vSbTope, vTvTope) = bloqueSlider("Max seconds per pass", TOPES.size - 1, topeProg0, "no limit", "${TOPES.last()} s")
        sbTope = vSbTope; tvTope = vTvTope

        // Claves por pasada (kangaroo multiobjetivo): varias a la vez comparten el
        // rebaño de mansos, así que el conjunto cuesta ~√(claves) en vez de ×claves.
        // 1 = una a una. Más alto ayuda sobre todo con listas largas.
        val tamProg0 = TAMS.indexOf(tamTanda).let { if (it < 0) 2 else it }
        val (vSbTam, vTvTam) = bloqueSlider("Keys per pass (faster in bulk →)", TAMS.size - 1, tamProg0, "1", "${TAMS.last()}")
        sbTam = vSbTam; tvTam = vTvTam
        tvTam?.text = "${TAMS[tamProg0]}"
        vSbTam.setOnSeekBarChangeListener(object : SeekBar.OnSeekBarChangeListener {
            override fun onProgressChanged(s: SeekBar?, p: Int, u: Boolean) { tvTam?.text = "${TAMS[p.coerceIn(0, TAMS.size - 1)]}"; estimar() }
            override fun onStartTrackingTouch(s: SeekBar?) {}
            override fun onStopTrackingTouch(s: SeekBar?) {}
        })

        // GPU (Vulkan) como rebaño EXTRA de MANSOS sobre la misma tabla: un manso
        // no depende de ningún objetivo, así que suma también en multiobjetivo (el
        // salvaje de cada clave lo lleva la CPU; una colisión GPU-CPU resuelve esa
        // clave). Solo ayuda en rangos grandes: arrancar 65.536 canguros no
        // compensa en los pequeños (el motor lo salta solo). Comparte la pref
        // "usar_gpu" con Puzzle; el flag nativo g_usar_gpu es uno para todo.
        val prefsGpu = a.getSharedPreferences("app_settings", Context.MODE_PRIVATE)
        val filaGpu = LinearLayout(a).apply {
            orientation = LinearLayout.HORIZONTAL; gravity = Gravity.CENTER_VERTICAL
            setPadding(0, dp(18), 0, dp(2))
        }
        val colGpu = LinearLayout(a).apply {
            orientation = LinearLayout.VERTICAL
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        }
        colGpu.addView(rotulo("Use GPU (extra kangaroos)"))
        val tvGpu = TextView(a).apply {
            text = "Checking the GPU…"; textSize = AppTheme.SP_MICRO
            setTextColor(AppTheme.TXT_MUTED); typeface = AppTheme.body(context)
            setPadding(0, dp(2), dp(8), 0)
        }
        colGpu.addView(tvGpu)
        filaGpu.addView(colGpu)
        val swGpu = android.widget.Switch(a).apply {
            isChecked = prefsGpu.getBoolean("usar_gpu", false)
            isEnabled = false
            Ui.tintarInterruptor(this)
        }
        filaGpu.addView(swGpu)
        root.addView(filaGpu)
        HunterEngine.setUsarGpu(swGpu.isChecked)
        swGpu.setOnCheckedChangeListener { _, on ->
            prefsGpu.edit().putBoolean("usar_gpu", on).apply()
            HunterEngine.setUsarGpu(on)
            aviso(if (on) "GPU on: applies when the audit (re)starts."
                  else   "GPU off: applies when the audit (re)starts.")
        }
        Thread {
            val info = try { HunterEngine.gpuInfo() } catch (e: Throwable) { "" }
            val p = info.split("|")
            val ok = p.size >= 5 && p[0].isNotBlank()
            a.runOnUiThread {
                if (ok) {
                    tvGpu.text = "${p[0]} · ${p[4]} MB · adds a full herd (helps on big ranges)"
                    swGpu.isEnabled = true
                } else {
                    tvGpu.text = "No Vulkan GPU on this phone."
                    swGpu.isChecked = false; swGpu.isEnabled = false
                    HunterEngine.setUsarGpu(false)
                }
            }
        }.start()

        val alEscribir = object : android.text.TextWatcher {
            override fun afterTextChanged(e: android.text.Editable?) { estimar() }
            override fun beforeTextChanged(s: CharSequence?, a2: Int, b: Int, c: Int) {}
            override fun onTextChanged(s: CharSequence?, a2: Int, b: Int, c: Int) {}
        }
        vClaves.addTextChangedListener(alEscribir)

        val vEstado = TextView(a).apply {
            textSize = AppTheme.SP_CAPTION; setTextColor(AppTheme.TXT_SEC)
            typeface = AppTheme.body(context); setLineSpacing(0f, 1.35f)
            setPadding(0, dp(16), 0, dp(16))
        }
        tvEstado = vEstado
        root.addView(vEstado)

        val vBtn = Button(a).apply {
            text = if (corriendo) "Stop" else "Start audit"; textSize = AppTheme.SP_BODY
            setTextColor(AppTheme.ON_ACCENT); typeface = AppTheme.bold(context)
            isAllCaps = false; stateListAnimator = null
            background = Ui.botonAccento(context, AppTheme.R_INNER, AppTheme.ACCENT)
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dp(52))
            setOnClickListener { Ui.pulso(this); if (corriendo) parar("Stopped.") else arrancar() }
        }
        btn = vBtn
        root.addView(vBtn)

        // Los dos motores alternativos van juntos, 50/50 y bajo un rótulo, en vez
        // de dos botones a todo ancho con el mismo peso que el principal: así se
        // lee que arriba está LA acción (oro) y aquí "otras formas". Un solo botón
        // de oro por pantalla. BSGS resuelve de forma determinista en rangos
        // pequeños; Taproot es su propia pantalla (ni Kangaroo ni BSGS sirven
        // contra una clave Taproot tweakeada, ver TaprootAuditActivity).
        fun botonDoble(etiqueta: String) = Button(a).apply {
            text = etiqueta; textSize = 14f
            setTextColor(AppTheme.TXT_PRI); typeface = AppTheme.medium(context)
            isAllCaps = false; stateListAnimator = null
            maxLines = 2; gravity = Gravity.CENTER; setLineSpacing(0f, 1.05f)
            setPadding(dp(6), dp(6), dp(6), dp(6))
            background = Ui.cardBg(AppTheme.R_INNER, AppTheme.BG_KEY, context)
            foreground = Ui.toque()
        }
        val vBsgs = botonDoble(if (bsgsBatchOn) "Stop BSGS" else BSGS_CORTO).apply {
            setOnClickListener { Ui.pulso(this); solveBsgsBatch() }
        }
        btnBsgs = vBsgs
        val vTrAudit = botonDoble("Taproot\nyour addresses…").apply {
            setOnClickListener { Ui.pulso(this); a.startActivity(Intent(a, TaprootAuditActivity::class.java)) }
        }
        // Rótulo de grupo: "OTHER ENGINES" entre dos filetes.
        val grupoMotores = LinearLayout(a).apply {
            orientation = LinearLayout.HORIZONTAL; gravity = Gravity.CENTER_VERTICAL
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT).apply { topMargin = dp(16); bottomMargin = dp(10) }
        }
        fun fileteGrupo() = android.view.View(a).apply {
            setBackgroundColor(Ui.filete(oro = false))
            layoutParams = LinearLayout.LayoutParams(0, dp(1), 1f)
        }
        grupoMotores.addView(fileteGrupo())
        grupoMotores.addView(TextView(a).apply {
            text = "OTHER ENGINES"; textSize = 11f; setTextColor(AppTheme.TXT_MUTED)
            typeface = AppTheme.body(context); letterSpacing = 0.12f
            setPadding(dp(10), 0, dp(10), 0)
        })
        grupoMotores.addView(fileteGrupo())
        root.addView(grupoMotores)
        val parMotores = LinearLayout(a).apply {
            orientation = LinearLayout.HORIZONTAL
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT)
        }
        parMotores.addView(vBsgs, LinearLayout.LayoutParams(0, dp(58), 1f))
        parMotores.addView(vTrAudit, LinearLayout.LayoutParams(0, dp(58), 1f).apply { marginStart = dp(10) })
        root.addView(parMotores)

        val vStats = LinearLayout(a).apply {
            orientation = LinearLayout.VERTICAL
            // Sin caja (Security print): cifra sobre el rosetón, la gráfica y las filas. También en
            // pausa (una auditoría a medias): arriba se ve dónde se quedó, no sólo el formulario.
            visibility = if (corriendo || indice > 0) android.view.View.VISIBLE else android.view.View.GONE
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT).apply { topMargin = dp(20) }
        }
        statsCard = vStats
        val filaVel = LinearLayout(a).apply {
            orientation = LinearLayout.HORIZONTAL; gravity = Gravity.CENTER
            isBaselineAligned = true
        }
        val vSpeed = TextView(a).apply {
            text = "0"; textSize = 64f; setTextColor(AppTheme.ACCENT)
            typeface = AppTheme.display(context); letterSpacing = -0.04f
            includeFontPadding = false; fontFeatureSettings = "tnum"
        }
        tvSpeed = vSpeed
        filaVel.addView(vSpeed)
        val vSpeedU = TextView(a).apply {
            text = "keys/s"; textSize = AppTheme.SP_FIGURE; setTextColor(AppTheme.TXT_PRI)
            typeface = AppTheme.title(context)
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT,
                ViewGroup.LayoutParams.WRAP_CONTENT).apply { marginStart = dp(8) }
        }
        tvSpeedU = vSpeedU
        filaVel.addView(vSpeedU)
        val vPeak = TextView(a).apply {
            text = ""; textSize = AppTheme.SP_BODY; setTextColor(AppTheme.TXT_SEC)
            typeface = AppTheme.body(context); gravity = Gravity.CENTER
            setPadding(0, dp(10), 0, 0)
        }
        tvPeak = vPeak
        // Cifra grande + peak a la izquierda, anillo de progreso a la derecha (B).
        val colVel = LinearLayout(a).apply {
            orientation = LinearLayout.VERTICAL; gravity = Gravity.CENTER_HORIZONTAL
            addView(filaVel); addView(vPeak)
        }
        val vAnillo = AnilloProgreso(a).apply {
            layoutParams = LinearLayout.LayoutParams(dp(66), dp(66)).apply { marginStart = dp(12) }
        }
        anilloCard = vAnillo
        if (corriendo) vAnillo.set(actualizarBarraFrac())
        // El anillo de progreso (propuesta B) ya no se enseña: el avance lo dicen la fila
        // "Key budget" y la barra de abajo. Se sigue actualizando, sin estar en pantalla.
        vStats.addView(Ui.heroe(a, Roseton(a) { corriendo }, colVel, alto = 210))
        vStats.addView(Ui.microimpresion(a, "pollard kangaroo  ·  secp256k1 arm64 asm  ·  bsgs  ·  public keys that have spent"))
        val vChart = SpeedChartView(a).apply {
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dp(110))
                .apply { topMargin = dp(8) }
        }
        chart = vChart
        vStats.addView(vChart)
        // La gráfica sigue recibiendo puntos pero no se enseña: la cifra y su pico ya lo dicen.
        vChart.visibility = android.view.View.GONE

        // Rejilla 2×2 "grabada" (Security print): el valor manda —grande, arriba—
        // y la etiqueta pasa a micro-rótulo gris debajo; las celdas se separan con
        // filetes finos, sin cajas. Antes eran cuatro filas etiqueta-izquierda /
        // valor-derecha, que se leían como una lista, no como un panel.
        fun celdaValor(ini: String) = TextView(a).apply {
            text = ini; textSize = 22f; setTextColor(AppTheme.TXT_PRI)
            typeface = AppTheme.display(context); letterSpacing = -0.01f
            includeFontPadding = false; fontFeatureSettings = "tnum"; maxLines = 1
        }
        fun celda(label: String, tv: TextView, izquierda: Boolean) = LinearLayout(a).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(if (izquierda) 0 else dp(18), dp(16), if (izquierda) dp(18) else 0, dp(15))
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
            addView(tv)
            addView(TextView(a).apply {
                text = label.uppercase(); textSize = 11f; setTextColor(AppTheme.TXT_MUTED)
                typeface = AppTheme.body(context); letterSpacing = 0.1f
                setPadding(0, dp(7), 0, 0)
            })
        }
        // Filete vertical entre columnas (con margen para que no toque los bordes).
        fun fileteVert() = android.view.View(a).apply {
            setBackgroundColor(Ui.filete(oro = false))
            layoutParams = LinearLayout.LayoutParams(dp(1), ViewGroup.LayoutParams.MATCH_PARENT)
                .apply { topMargin = dp(14); bottomMargin = dp(14) }
        }
        fun fila2(c1: android.view.View, c2: android.view.View) = LinearLayout(a).apply {
            orientation = LinearLayout.HORIZONTAL
            // Filete superior en cada fila (como las reglas de un impreso).
            background = Ui.lineas(Ui.filete(oro = false), arriba = true, abajo = false)
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT)
            addView(c1); addView(fileteVert()); addView(c2)
        }
        val vOps = celdaValor("0"); tvOps = vOps
        val vTime = celdaValor("00:00:00"); tvTime = vTime
        val vProg = celdaValor("—"); tvProg = vProg
        val vKeys = celdaValor("—"); tvKeys = vKeys
        if (corriendo) vKeys.text = cuentaTexto()
        val rejilla = LinearLayout(a).apply {
            orientation = LinearLayout.VERTICAL
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT).apply { topMargin = dp(16) }
        }
        rejilla.addView(fila2(celda("Operations", vOps, true), celda("Time", vTime, false)))
        rejilla.addView(fila2(celda("Key budget", vProg, true), celda("Keys · found", vKeys, false)))
        vStats.addView(rejilla)
        // Barra de progreso general: claves hechas / total. Sólo tiene sentido
        // aquí, donde hay un total real (una lista finita).
        val vBarra = BarraProgreso(a).apply {
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dp(5))
                .apply { topMargin = dp(16) }
        }
        barraProg = vBarra
        vStats.addView(vBarra)
        if (corriendo) actualizarBarra()
        // Arriba, justo bajo el título: la cifra es lo primero (antes quedaba tres pantallas abajo).
        root.addView(vStats, 1.coerceAtMost(root.childCount))

        // Estado vacío: cuando aún no se ha auditado nada, en vez de dejar un
        // hueco bajo el botón. Al arrancar se oculta y aparece la tarjeta de
        // estadísticas en su lugar.
        val vVacio = Ui.estadoVacio(a, R.drawable.ic_target,
            "Nothing audited yet",
            "Paste a public key (02/03/04) or a spent address above, or load a " +
            "file. Then press Start audit.").apply {
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT).apply { topMargin = dp(20) }
            // Sólo cuando de verdad no hay nada: con una auditoría en pausa ya se ven sus cifras arriba.
            visibility = if (corriendo || indice > 0) android.view.View.GONE else android.view.View.VISIBLE
        }
        vacioWeak = vVacio
        root.addView(vVacio)

        val vRes = LinearLayout(a).apply {
            orientation = LinearLayout.VERTICAL
            visibility = android.view.View.GONE
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT).apply { topMargin = dp(16) }
        }
        resultadosBox = vRes
        root.addView(vRes)

        // Historial de auditorías: de qué lista salió, cuántas revisó / faltan y
        // si hubo hallazgo. Se rellena en pintarLog (oculto si no hay nada).
        val vLog = LinearLayout(a).apply {
            orientation = LinearLayout.VERTICAL
            visibility = android.view.View.GONE
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT).apply { topMargin = dp(8) }
        }
        logBox = vLog
        root.addView(vLog)

        mostrarResumenCargadas()   // restaura el chip de lista grande si la hay
        pintarLog()                // historial de auditorías anteriores
        bloquear(corriendo)        // si vuelve corriendo, deja los parámetros bloqueados
        // Reanudar tras cerrar la app: si hay un checkpoint con su lista y el
        // editor está vacío, la recarga y avisa de que puede continuar.
        if (!corriendo && cargadas.isEmpty() && !streamMode && (etClaves?.text?.isEmpty() != false)) {
            val p = prefsWeak()
            val last = p?.getString("ck_last", "") ?: ""
            val firma = p?.getString("ck_${last}_firma", "") ?: ""
            val ckIdx = p?.getInt("ck_${last}_indice", 0) ?: 0
            val ckTot = p?.getInt("ck_${last}_total", 0) ?: 0
            val f = if (last.isNotBlank()) archivoCk(last) else null
            if (last.isNotBlank() && firma.isNotBlank() && ckIdx > 0 && f != null && f.exists()) {
                val lista = try { f.readText() } catch (e: Throwable) { "" }
                val items = lista.split('\n').map { it.trim() }.filter { it.isNotEmpty() }
                if (items.isNotEmpty()) {
                    // Lista grande (como un CSV de 20k): fuera del editor para no
                    // ralentizar; pequeña: al editor, como se cargó.
                    if (items.size > UMBRAL_LISTA) { cargadas = items; mostrarResumenCargadas() }
                    else etClaves?.setText(items.joinToString("\n"))
                    tvEstado?.text = "Paused audit: $ckIdx/$ckTot checked. Press Start audit to resume " +
                                     "from key ${ckIdx + 1}, or clear the list to start over."
                    // En pausa, la cifra y las filas arriba con dónde se quedó (antes sólo el formulario).
                    statsCard?.visibility = android.view.View.VISIBLE
                    vacioWeak?.visibility = android.view.View.GONE
                    tvSpeed?.text = "0"; tvPeak?.text = "paused"
                    tvKeys?.text = "$ckIdx/$ckTot"
                }
            }
        }
        estimar()
        return scroll
    }

    /** MainActivity.onDestroy: suelta las vistas de esa Activity (para no
     *  filtrarla) pero NO para la auditoría — sigue viva, la mantiene
     *  WeakService y sus ticks corren en el handler del proceso. */
    fun desmontar(a: MainActivity) {
        if (act !== a) return
        act = null
        etClaves = null; tvCargadas = null; sbBits = null; tvBits = null; tvEstim = null
        sbPresu = null; tvPresu = null; sbTope = null; tvTope = null; sbTam = null; tvTam = null; tvEstado = null; btn = null
        btnCsv = null; barraProg = null; vacioWeak = null; resultadosBox = null; logBox = null; btnBsgs = null
        anilloCard = null; chipHunting = null
        statsCard = null; tvSpeed = null; tvSpeedU = null; tvPeak = null; chart = null
        tvOps = null; tvTime = null; tvProg = null; tvKeys = null
    }

    private fun fmt(v: Double) = if (v == Math.floor(v)) v.toLong().toString() else v.toString()

    private fun escala(v: Double): Pair<String, String> = when {
        v >= 1e9 -> "%.2f".format(v / 1e9) to "G op"
        v >= 1e6 -> "%.2f".format(v / 1e6) to "M op"
        v >= 1e3 -> "%.1f".format(v / 1e3) to "K op"
        else     -> "%.0f".format(v) to "op"
    }
    private fun reloj(seg: Long): String {
        val h1 = seg / 3600; val m = (seg % 3600) / 60; val s = seg % 60
        return "%02d:%02d:%02d".format(h1, m, s)
    }

    /** Presupuesto del deslizador: de 2,0 a 4,0 en pasos de 0,5. */
    private fun budgetActual(): Double = 2.0 + (sbPresu?.progress ?: 0) * 0.5
    /** Tope por clave del deslizador, en segundos (0 = sin tope). */
    private fun topeActual(): Double =
        TOPES[(sbTope?.progress ?: 0).coerceIn(0, TOPES.size - 1)].toDouble()

    private fun estimar() {
        val sb = sbBits ?: return   // sin pantalla no hay nada que estimar
        val b = sb.progress + BITS_MIN
        tvBits?.text = "$b bits"
        val c = budgetActual()
        tvPresu?.text = "×${fmt(c)}"
        val ops = c * Math.pow(2.0, b / 2.0)
        val seg = ops / ritmoDisp
        fun log2(x: Double) = "2^%.1f".format(Math.log(x) / Math.log(2.0))
        fun tiempo(s: Double) = when {
            s < 1     -> "under a second"
            s < 60    -> "~${s.toInt()} s"
            s < 3600  -> "~${(s / 60).toInt()} min"
            s < 86400 -> "~${(s / 3600).toInt()} h"
            s < 3.15e7 -> "~${(s / 86400).toInt()} days"
            s < 3.15e10 -> "~${(s / 3.15e7).toInt()} years"
            else -> "millennia"
        }
        val tope = topeActual()
        tvTope?.text = if (tope <= 0) "no limit" else "${tope.toInt()} s"
        val (rv, ru) = escala(ritmoDisp)

        // Dos niveles de lectura: un titular brillante con el número que de verdad
        // importa (el tiempo), y debajo, en gris, el detalle técnico separado por
        // puntos. Antes eran tres líneas del mismo naranja que se leían como un
        // muro. El "×N faster in bulk" va en ámbar (ACCENT) porque es el gancho.
        val sp = android.text.SpannableStringBuilder()
        fun add(s: String, vararg estilos: Any) {
            val ini = sp.length; sp.append(s)
            for (e in estilos) sp.setSpan(e, ini, sp.length,
                android.text.Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        }
        fun gris() = android.text.style.ForegroundColorSpan(AppTheme.TXT_SEC)
        fun acento() = android.text.style.ForegroundColorSpan(AppTheme.ACCENT)
        fun negrita() = android.text.style.StyleSpan(android.graphics.Typeface.BOLD)
        fun grande() = android.text.style.RelativeSizeSpan(1.22f)

        // Claves a buscar: en marcha, las que ya se vio que TIENEN pubkey (las que
        // de verdad entran al kangaroo); antes de arrancar, las cargadas.
        val n = if (corriendo && conPubkey.get() > 0) conPubkey.get() else contarClaves()
        val detalle = StringBuilder()
        fun det(s: String) { if (detalle.isNotEmpty()) detalle.append("  ·  "); detalle.append(s) }

        if (n > 1) {
            // Multiobjetivo: cada pasada audita 'm' claves a la vez contra un rebaño
            // de mansos compartido, así que una pasada cuesta ~√m veces una clave
            // sola, y el lote entero sale ~√m veces más rápido que una a una.
            val m = tamActual().coerceIn(1, 64)
            val pasadas = Math.ceil(n.toDouble() / m).toInt()
            val segPasada = seg * Math.sqrt(m.toDouble())
            val porPasada = (if (tope > 0) Math.min(segPasada, tope) else segPasada).coerceAtLeast(0.05)
            val total = porPasada * pasadas
            // Titular: tiempo total (grande, negrita, naranja) + "for N keys".
            add("≈ ${tiempo(total)}", grande(), negrita())
            add("  for ${"%,d".format(n)} keys")
            if (m > 1) add("   ${"%.0f".format(Math.sqrt(m.toDouble()))}× faster in bulk", acento(), negrita())
            // Detalle en gris.
            if (m > 1) det("$m per pass")
            det("${log2(ops)} ops/key")
            det("finds keys below 2^$b")
            if (tope > 0) det("${tope.toInt()} s cap/pass")
            det("$rv $ru/s")
        } else {
            // Una sola clave (o lista vacía): titular = tiempo por clave.
            add("${tiempo(seg)}", grande(), negrita())
            add("  per key")
            det("${log2(ops)} ops")
            det("finds keys below 2^$b")
            det("$rv $ru/s")
        }
        add("\n")
        add(detalle.toString(), gris())
        tvEstim?.text = sp
    }

    private fun contarClaves(): Int {
        val lineas = (etClaves?.text?.toString() ?: "").split('\n')
            .map { it.trim() }.filter { it.isNotEmpty() }
        return LinkedHashSet<String>(lineas).apply { addAll(cargadas) }.size
    }

    private fun comprimida(k: String): String? = when {
        Regex("^0[23][0-9a-fA-F]{64}$").matches(k) -> k.lowercase()
        Regex("^04[0-9a-fA-F]{128}$").matches(k) ->
            (if (BigInteger(k.substring(66), 16).testBit(0)) "03" else "02") +
            k.substring(2, 66).lowercase()
        // x-only (taproot): la clave del output es x-only, se levanta a y par.
        Regex("^[0-9a-fA-F]{64}$").matches(k) -> "02" + k.lowercase()
        else -> null
    }

    /** Resuelve una entrada a su clave pública comprimida, o "" si no da clave.
     *  De paso lleva la cuenta de por qué no la da: dirección sin clave pública
     *  publicada (nunca gastó) o fallo de red. Lo llaman los hilos resolutores. */
    private fun resolver(bruta: String): String {
        comprimida(bruta)?.let { conPubkey.incrementAndGet(); return it }   // ya es una clave pública
        if (bruta.startsWith("1") || bruta.startsWith("3") || bruta.startsWith("bc1", true)) {
            val r = try { PubKeyFinder.buscar(appCtx, bruta, false) }
                    catch (e: Throwable) { PubKeyFinder.Resultado.SinRed }
            return when (r) {
                is PubKeyFinder.Resultado.Encontrada ->
                    comprimida(r.pubHex)?.also { conPubkey.incrementAndGet() }
                        ?: run { sinPubkey.incrementAndGet(); capAdd(sinClave, bruta); "" }
                is PubKeyFinder.Resultado.SinRed -> {
                    fallosRed.incrementAndGet(); capAdd(noResueltas, bruta)
                    try { Thread.sleep(250) } catch (e: Throwable) {}   // respiro: no martillear el explorador
                    ""
                }
                else -> { sinPubkey.incrementAndGet(); capAdd(sinClave, bruta); "" }   // NoRevelada / Publicada
            }
        }
        return ""   // ni clave ni dirección
    }

    private fun copiar(q: Collection<String>) {
        val ctx = appCtx ?: return
        try {
            val cb = ctx.getSystemService(Context.CLIPBOARD_SERVICE) as android.content.ClipboardManager
            cb.setPrimaryClip(android.content.ClipData.newPlainText("keys", q.joinToString("\n")))
            aviso("Copied ${"%,d".format(q.size)} to the clipboard.")
        } catch (e: Throwable) {}
    }

    /** Vuelve a auditar SOLO las que fallaron por red. */
    private fun reintentarNoResueltas() {
        val reintentar = noResueltas.toList()
        if (reintentar.isEmpty() || corriendo) return
        cargadas = emptyList(); streamMode = false; streamUri = null
        fuenteNombre = "retry unreachable"
        if (reintentar.size <= UMBRAL_LISTA) { etClaves?.setText(reintentar.joinToString("\n")) }
        else { etClaves?.setText(""); cargadas = reintentar; mostrarResumenCargadas() }
        resultadosBox?.visibility = android.view.View.GONE
        arrancar()
    }

    /** Tras una auditoría, ofrece exportar/reintentar lo que no dio clave. */
    private fun pintarResultados() {
        val box = resultadosBox ?: return
        box.removeAllViews()
        val ctx = act ?: return
        val nr = noResueltas.size; val sc = sinClave.size
        if (nr == 0 && sc == 0) { box.visibility = android.view.View.GONE; return }
        box.visibility = android.view.View.VISIBLE
        box.addView(TextView(ctx).apply {
            text = "Not resolved"; textSize = AppTheme.SP_CAPTION; setTextColor(AppTheme.TXT_SEC)
            typeface = AppTheme.medium(context); setPadding(dp(2), 0, 0, dp(6))
        })
        fun fila(txt: String, onTap: () -> Unit) = box.addView(TextView(ctx).apply {
            text = txt; textSize = AppTheme.SP_CAPTION; setTextColor(AppTheme.TXT_PRI)
            typeface = AppTheme.body(context)
            background = Ui.cardBg(AppTheme.R_INNER, AppTheme.BG_ELEV, context)
            setPadding(dp(14), dp(12), dp(14), dp(12))
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT).apply { topMargin = dp(8) }
            isClickable = true; isFocusable = true; foreground = Ui.toque()
            setOnClickListener { onTap() }
        })
        if (nr > 0) {
            fila("Unreachable (network): ${"%,d".format(nr)} · tap to copy") { copiar(noResueltas) }
            box.addView(Ui.ghost(ctx, "Retry unreachable", AppTheme.ACCENT).apply {
                (layoutParams as LinearLayout.LayoutParams).topMargin = dp(8)
                setOnClickListener { Ui.pulso(this); reintentarNoResueltas() }
            })
        }
        if (sc > 0) fila("No public key published: ${"%,d".format(sc)} · tap to copy") { copiar(sinClave) }
    }

    /** Resumen del desglose para los avisos, solo las partes que importan. */
    private fun desglose(): String {
        val cp = conPubkey.get(); val sp = sinPubkey.get(); val fr = fallosRed.get()
        return (if (cp > 0) " · ${"%,d".format(cp)} with pubkey" else "") +
               (if (sp > 0) " · ${"%,d".format(sp)} no pubkey" else "") +
               (if (fr > 0) " · ${"%,d".format(fr)} unreachable" else "")
    }

    // ───────── Historial de auditorías ─────────
    // Una fila por lista: de qué CSV/xpub salió, cuántas direcciones se revisaron,
    // cuántas faltan y si hubo hallazgo. Se persiste en prefs ("ck_log") como JSON
    // para que sobreviva a cerrar la app. Clave por id de lista (upsert): reauditar
    // la misma lista actualiza su fila en vez de duplicarla. Se guardan LOG_CAP.

    /** Total de la lista actual (aprox. en streaming, donde no hay lista en RAM). */
    private fun totalActual(): Int = if (streamMode) streamTotal else claves.size

    /** Nombre visible de un fichero elegido (para mostrar de dónde salió la lista). */
    private fun nombreDe(uri: Uri): String = try {
        appCtx?.contentResolver?.query(uri, arrayOf(android.provider.OpenableColumns.DISPLAY_NAME),
            null, null, null)?.use {
            val idx = it.getColumnIndex(android.provider.OpenableColumns.DISPLAY_NAME)
            if (it.moveToFirst() && idx >= 0 && !it.isNull(idx)) it.getString(idx) else null
        } ?: uri.lastPathSegment ?: "file"
    } catch (e: Throwable) { uri.lastPathSegment ?: "file" }

    /** Anota en el historial el resultado de la auditoría actual. */
    private fun registrarLog(estado: String) {
        val p = prefsWeak() ?: return
        val id = try { idDe(firmaLista()) } catch (e: Throwable) { "" }
        val entrada = org.json.JSONObject().apply {
            put("id", id); put("fuente", fuenteNombre)
            put("total", totalActual()); put("rev", indice)
            put("found", hallados); put("estado", estado)
            put("t", System.currentTimeMillis())
        }
        val arr = try { org.json.JSONArray(p.getString("ck_log", "[]")) } catch (e: Throwable) { org.json.JSONArray() }
        val nueva = org.json.JSONArray().put(entrada)
        for (i in 0 until arr.length()) {
            val o = arr.optJSONObject(i) ?: continue
            if (id.isNotBlank() && o.optString("id") == id) continue   // reemplazada por la nueva
            if (nueva.length() >= LOG_CAP) break
            nueva.put(o)
        }
        p.edit().putString("ck_log", nueva.toString()).apply()
        pintarLog()
    }

    private fun borrarLog() {
        prefsWeak()?.edit()?.remove("ck_log")?.apply()
        pintarLog(); aviso("Audit log cleared.")
    }

    /** Una auditoría en una sola línea de terminal: fecha, fuente, progreso,
     *  cuántas faltan, hallazgo y estado. */
    private fun lineaLog(o: org.json.JSONObject, fmt: java.text.SimpleDateFormat): String {
        val fuente = o.optString("fuente", "list")
        val total = o.optInt("total", 0); val rev = o.optInt("rev", 0)
        val found = o.optInt("found", 0); val estado = o.optString("estado", "")
        val t = o.optLong("t", 0L)
        val faltan = (total - rev).coerceAtLeast(0)
        val fecha = if (t > 0) fmt.format(java.util.Date(t)) else "--/-- --:--"
        val prog = if (total > 0) "${"%,d".format(rev)}/${"%,d".format(total)}" else "%,d".format(rev)
        val faltanTxt = if (total > 0) "  ${"%,d".format(faltan)} left" else ""
        // Registro de terminal (texto plano, monoespaciado): sin emoji, la palabra basta.
        val hitTxt = if (found > 0) "  FOUND $found" else "  · no finds"
        val estTxt = if (estado.isNotBlank()) "  [$estado]" else ""
        return "$fecha  $fuente  $prog$faltanTxt$hitTxt$estTxt"
    }

    /** El historial como un TERMINAL: últimas [LOG_RECIENTES] líneas (una por
     *  auditoría), con una línea para desplegar/plegar el historial anterior. */
    private fun pintarLog() {
        val box = logBox ?: return
        box.removeAllViews()
        val ctx = act ?: return
        val arr = try { org.json.JSONArray(prefsWeak()?.getString("ck_log", "[]") ?: "[]") }
                  catch (e: Throwable) { org.json.JSONArray() }
        if (arr.length() == 0) { box.visibility = android.view.View.GONE; return }
        box.visibility = android.view.View.VISIBLE
        // Ya hay historial: no tiene sentido el vacío "Nothing audited yet"
        // ocupando toda la pantalla y dejando el log debajo del pliegue.
        if (!corriendo) vacioWeak?.visibility = android.view.View.GONE

        box.addView(TextView(ctx).apply {
            text = "Audit log"; textSize = AppTheme.SP_CAPTION; setTextColor(AppTheme.TXT_SEC)
            typeface = AppTheme.medium(context); setPadding(dp(2), dp(8), 0, dp(6))
        })

        val n = arr.length()
        val mostrar = if (logExpandido) n else Math.min(n, LOG_RECIENTES)
        val fmt = java.text.SimpleDateFormat("dd/MM HH:mm", java.util.Locale.US)

        // Panel del terminal: mono, fondo oscuro, borde tenue y esquinas suaves.
        val panel = LinearLayout(ctx).apply {
            orientation = LinearLayout.VERTICAL
            background = android.graphics.drawable.GradientDrawable().apply {
                setColor(AppTheme.BG_DEEP); cornerRadius = dp(AppTheme.R_INNER).toFloat()
                setStroke(dp(1), (AppTheme.TXT_MUTED and 0x00FFFFFF) or 0x40000000)
            }
            setPadding(dp(14), dp(12), dp(14), dp(12))
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT)
        }
        // Cabecera estilo consola.
        panel.addView(TextView(ctx).apply {
            text = "$ weak-audit.log  ·  ${"%,d".format(n)} run(s)"
            textSize = AppTheme.SP_MICRO; setTextColor(AppTheme.TXT_MUTED)
            typeface = AppTheme.mono(context); setPadding(0, 0, 0, dp(8))
        })
        // Cuerpo: una sola línea por auditoría (desplazable en horizontal para no
        // cortar las listas con nombres largos). Verde si hubo hallazgo.
        val cuerpo = LinearLayout(ctx).apply { orientation = LinearLayout.VERTICAL }
        for (i in 0 until mostrar) {
            val o = arr.optJSONObject(i) ?: continue
            val found = o.optInt("found", 0)
            cuerpo.addView(TextView(ctx).apply {
                text = lineaLog(o, fmt); maxLines = 1
                setHorizontallyScrolling(true); ellipsize = null
                textSize = AppTheme.SP_MICRO
                setTextColor(if (found > 0) AppTheme.ACCENT else AppTheme.TXT_SEC)
                typeface = AppTheme.mono(context)
                setPadding(0, dp(3), 0, dp(3))
            })
        }
        panel.addView(android.widget.HorizontalScrollView(ctx).apply {
            isHorizontalScrollBarEnabled = false
            addView(cuerpo)
        })
        // Desplegar / plegar el historial anterior a las recientes.
        if (n > LOG_RECIENTES) {
            panel.addView(TextView(ctx).apply {
                text = if (logExpandido) "  ▾ hide older" else "  ▸ ${n - LOG_RECIENTES} older run(s)…"
                textSize = AppTheme.SP_MICRO; setTextColor(AppTheme.TXT_MUTED)
                typeface = AppTheme.mono(context); setPadding(0, dp(10), 0, dp(2))
                isClickable = true; isFocusable = true
                setOnClickListener { logExpandido = !logExpandido; pintarLog() }
            })
        }
        box.addView(panel)

        box.addView(Ui.ghost(ctx, "Clear log", AppTheme.TXT_SEC).apply {
            (layoutParams as LinearLayout.LayoutParams).topMargin = dp(8)
            setOnClickListener { Ui.pulso(this); logExpandido = false; borrarLog() }
        })
    }

    private fun elegirCsv() {
        val a = act ?: return
        val i = android.content.Intent(android.content.Intent.ACTION_OPEN_DOCUMENT).apply {
            addCategory(android.content.Intent.CATEGORY_OPENABLE)
            type = "*/*"
        }
        try { a.startActivityForResult(i, a.REQ_WEAK_CSV) }
        catch (e: Exception) { aviso("No file picker available on this device.") }
    }

    /** Tamaño del fichero de una URI, o -1 si no se sabe. */
    private fun tamano(uri: Uri): Long = try {
        appCtx?.contentResolver?.query(uri, arrayOf(android.provider.OpenableColumns.SIZE),
            null, null, null)?.use {
            val idx = it.getColumnIndex(android.provider.OpenableColumns.SIZE)
            if (it.moveToFirst() && idx >= 0 && !it.isNull(idx)) it.getLong(idx) else -1L
        } ?: -1L
    } catch (e: Throwable) { -1L }

    /** Deriva las claves públicas de un xpub y las añade a la lista a auditar. */
    /**
     * Escaneo de semillas de RNG débil DIRIGIDO POR DIRECCIÓN (Milk Sad / Trust Wallet).
     * Solo pides tu dirección: por cada semilla se arma la frase BIP39 y se deriva; si
     * coincide, la semilla era débil y la frase se guarda en el baúl.
     */
    private fun dialogoSemillaDebil() {
        val a = act ?: return
        val words = try { a.applicationContext.assets.open("bip39_english.txt").bufferedReader().readLines().filter { it.isNotBlank() } } catch (e: Throwable) { emptyList() }
        if (words.size != 2048) { aviso("BIP39 word list not available."); return }
        fun campo(hint: String, ini: String, numero: Boolean) = EditText(a).apply {
            this.hint = hint; setText(ini); if (numero) inputType = android.text.InputType.TYPE_CLASS_NUMBER else { setHorizontallyScrolling(false); maxLines = 6; minLines = 3 }
            textSize = AppTheme.SP_CAPTION; typeface = AppTheme.mono(context); setTextColor(AppTheme.TXT_PRI); setHintTextColor(AppTheme.TXT_MUTED)
        }
        val etDir = campo("Your addresses, one per line", "", false)
        val ahora = System.currentTimeMillis() / 1000
        val etDesde = campo("From seed (e.g. Unix time)", (ahora - 86400).toString(), true)
        val etHasta = campo("To seed", ahora.toString(), true)
        var palabras = 12; var modo = 0
        val cont = LinearLayout(a).apply {
            orientation = LinearLayout.VERTICAL; setPadding(dp(20), dp(10), dp(20), dp(4))
            addView(TextView(a).apply { text = "Target addresses"; textSize = AppTheme.SP_CAPTION; setTextColor(AppTheme.TXT_SEC); setPadding(0, dp(4), 0, dp(4)) })
            addView(etDir)
            addView(Ui.subpestanas(a, listOf("12 words", "24 words"), 0) { palabras = if (it == 0) 12 else 24 })
            addView(Ui.subpestanas(a, listOf("bx / libbitcoin", "Trust Wallet"), 0) { modo = it })
            addView(TextView(a).apply { text = "Seed range (bx often used the Unix time of creation; a day ≈ 86,400 seeds)"; textSize = AppTheme.SP_CAPTION; setTextColor(AppTheme.TXT_SEC); setPadding(0, dp(10), 0, dp(4)) })
            addView(etDesde); addView(etHasta)
            addView(TextView(a).apply { text = "Only your own wallet. A full 2^32 sweep is slow here — use a time window, or the entropy tools in Tools."; textSize = AppTheme.SP_CAPTION; setTextColor(AppTheme.TXT_MUTED); setPadding(0, dp(10), 0, 0) })
        }
        val dlg = androidx.appcompat.app.AlertDialog.Builder(a).setTitle("Weak-RNG seed scan")
            .setView(ScrollView(a).apply { addView(cont) })
            .setPositiveButton("Scan", null).setNegativeButton("Close", null).create()
        dlg.setOnDismissListener { try { HunterEngine.semilladirDetener() } catch (e: Throwable) {} }
        dlg.show()
        dlg.getButton(androidx.appcompat.app.AlertDialog.BUTTON_POSITIVE).setOnClickListener {
            if (HunterEngine.semilladirCorriendo()) { HunterEngine.semilladirDetener(); aviso("Stopping…"); return@setOnClickListener }
            val dirs = etDir.text.toString().split('\n').map { it.trim() }.filter { it.length > 20 }
            val desde = etDesde.text.toString().toLongOrNull() ?: 0L
            val hasta = etHasta.text.toString().toLongOrNull() ?: 0L
            if (dirs.isEmpty() || hasta <= desde) { aviso("Enter an address and a valid seed range."); return@setOnClickListener }
            val nBytes = if (palabras == 24) 32 else 16; val mo = modo
            val ctx = appCtx ?: return@setOnClickListener
            val hilos = maxOf(1, Runtime.getRuntime().availableProcessors() - 1)
            val err = try { HunterEngine.semilladirBuscar(dirs.joinToString("\n"), nBytes, mo, 3, desde, hasta, hilos) }
                catch (e: Throwable) { "engine error" }
            if (err.isNotEmpty()) { aviso(err); return@setOnClickListener }
            aviso("Scanning ${hasta - desde} seeds…")
            val tick = object : Runnable { override fun run() {
                if (!dlg.isShowing) return
                if (HunterEngine.semilladirCorriendo()) {
                    val he = HunterEngine.semilladirHechas(); val to = HunterEngine.semilladirTotal()
                    aviso("Tried $he / $to seeds…"); h.postDelayed(this, 500)
                } else {
                    val r = HunterEngine.semilladirResultado()
                    if (r.isNotEmpty()) {
                        val p = r.split("|", limit = 4); val frase = p.getOrElse(3) { "" }
                        if (frase.isNotEmpty()) { MatchVault.guardarRecuperada(ctx, frase)
                            aviso("✓ Weak seed ${p[0]} (${if (mo == 1) "Trust" else "bx"}) found. Phrase saved to the vault.") }
                    } else aviso("No weak seed in that range produced your address.")
                }
            } }
            h.postDelayed(tick, 500)
        }
    }

    /**
     * Comprueba brainwallets: para cada frase prueba la clave SHA-256(frase) y mira si
     * alguna de sus direcciones está en la lista de direcciones objetivo. Para auditar
     * TUS propias brainwallets. La frase que acierte se guarda en el baúl.
     */
    private fun dialogoBrainwallet() {
        val a = act ?: return
        fun campo(hint: String, ini: String) = EditText(a).apply {
            this.hint = hint; setText(ini); setHorizontallyScrolling(false); maxLines = 6; minLines = 3
            textSize = AppTheme.SP_CAPTION; typeface = AppTheme.mono(context)
            setTextColor(AppTheme.TXT_PRI); setHintTextColor(AppTheme.TXT_MUTED)
        }
        val etDir = campo("Your addresses, one per line", "")
        val etFrases = campo("Passphrases to try, one per line", "")
        val cont = LinearLayout(a).apply {
            orientation = LinearLayout.VERTICAL; setPadding(dp(20), dp(10), dp(20), dp(4))
            addView(TextView(a).apply { text = "Target addresses"; textSize = AppTheme.SP_CAPTION; setTextColor(AppTheme.TXT_SEC); setPadding(0, dp(4), 0, dp(4)) })
            addView(etDir)
            addView(TextView(a).apply { text = "Passphrases"; textSize = AppTheme.SP_CAPTION; setTextColor(AppTheme.TXT_SEC); setPadding(0, dp(12), 0, dp(4)) })
            addView(etFrases)
            addView(TextView(a).apply { text = "Tries several key schemes per phrase (SHA-256, double, ×16). For auditing your own brainwallets."
                textSize = AppTheme.SP_CAPTION; setTextColor(AppTheme.TXT_MUTED); setPadding(0, dp(10), 0, 0) })
        }
        androidx.appcompat.app.AlertDialog.Builder(a)
            .setTitle("Brainwallet check")
            .setView(ScrollView(a).apply { addView(cont) })
            .setPositiveButton("Search") { _, _ ->
                val objetivos = etDir.text.toString().split('\n').map { it.trim() }.filter { it.length > 20 }.toHashSet()
                val frases = etFrases.text.toString().split('\n').map { it.trim() }.filter { it.isNotEmpty() }
                if (objetivos.isEmpty() || frases.isEmpty()) { aviso("Enter at least one address and one passphrase."); return@setPositiveButton }
                aviso("Checking ${frases.size} passphrase(s)…")
                val ctx = appCtx ?: return@setPositiveButton
                Thread {
                    val der = Brainwallet.Direcciones { ph ->
                        val out = HashSet<String>()
                        try { HunterEngine.direccionesDe(ph).split('\n').forEach { val i = it.indexOf('='); if (i > 0) out.add(it.substring(i + 1).trim()) } } catch (e: Throwable) {}
                        out
                    }
                    val hall = try { Brainwallet.buscar(frases.asSequence(), objetivos, der,
                        progreso = { n -> h.post { if (act != null) aviso("Tried $n…") } }) } catch (e: Throwable) { null }
                    h.post {
                        if (hall != null) {
                            MatchVault.guardarClave(ctx, hall.privHex, "brainwallet", "BRAINWALLET ${hall.esquema.etiqueta} match")
                            aviso("✓ Brainwallet (${hall.esquema.etiqueta}) for \"${hall.frase}\" → ${hall.direccion}. Saved to the vault.")
                        } else aviso("No brainwallet matched those addresses.")
                    }
                }.apply { isDaemon = true; start() }
            }
            .setNegativeButton("Cancel", null).show()
    }

    private fun dialogoXpub() {
        val a = act ?: return
        fun campo(hint: String, numero: Boolean, ini: String) = EditText(a).apply {
            this.hint = hint; setText(ini)
            if (numero) inputType = android.text.InputType.TYPE_CLASS_NUMBER
            else { setHorizontallyScrolling(false); maxLines = 4 }
            textSize = AppTheme.SP_CAPTION; typeface = AppTheme.mono(context)
            setTextColor(AppTheme.TXT_PRI); setHintTextColor(AppTheme.TXT_MUTED)
        }
        val etX = campo("xpub… / ypub… / zpub…", false, "")
        val etN = campo("50", true, "50")
        val cont = LinearLayout(a).apply {
            orientation = LinearLayout.VERTICAL; setPadding(dp(20), dp(10), dp(20), dp(4))
            addView(TextView(a).apply { text = "Extended public key"; textSize = AppTheme.SP_CAPTION
                setTextColor(AppTheme.TXT_SEC); setPadding(0, dp(4), 0, dp(4)) })
            addView(etX)
            addView(TextView(a).apply { text = "Keys per chain (receive + change)"; textSize = AppTheme.SP_CAPTION
                setTextColor(AppTheme.TXT_SEC); setPadding(0, dp(12), 0, dp(4)) })
            addView(etN)
        }
        androidx.appcompat.app.AlertDialog.Builder(a)
            .setTitle("Audit an xpub")
            .setView(cont)
            .setPositiveButton("Add") { _, _ ->
                val n = etN.text.toString().toIntOrNull()?.coerceIn(1, 500) ?: 50
                val xp = etX.text.toString().trim()
                aviso("Deriving keys from the xpub…")
                Thread {
                    val txt = try { HunterEngine.xpubPubkeys(xp, n) } catch (e: Throwable) { "" }
                    val pubs = txt.split('\n').mapNotNull { val i = it.indexOf('='); if (i > 0) it.substring(i + 1).trim() else null }
                        .filter { it.isNotEmpty() }
                    h.post {
                        if (pubs.isEmpty()) { aviso("Not a valid xpub/ypub/zpub."); return@post }
                        fuenteNombre = "xpub"
                        val previas = (etClaves?.text?.toString() ?: "").split('\n').map { it.trim() }.filter { it.isNotEmpty() }
                        val todas = LinkedHashSet<String>(previas).apply { addAll(cargadas); addAll(pubs) }
                        if (todas.size <= UMBRAL_LISTA) {
                            etClaves?.setText(todas.joinToString("\n"))
                            aviso("Added ${pubs.size} keys from the xpub (receive + change).")
                        } else {
                            cargadas = LinkedHashSet<String>(cargadas).apply { addAll(pubs) }.toList()
                            mostrarResumenCargadas()
                            aviso("Added ${pubs.size} keys from the xpub · large list.")
                        }
                    }
                }.apply { isDaemon = true; start() }
            }
            .setNegativeButton("Cancel", null).show()
    }

    /** Lo llama MainActivity.onActivityResult cuando vuelve el selector. */
    fun onCsvResult(uri: Uri) {
        val ctx = appCtx ?: return
        val bytes = tamano(uri)
        if (bytes > UMBRAL_STREAM_BYTES) {
            // Fichero enorme: NO se carga a RAM. Se leerá desde disco durante la
            // auditoría. Se persiste el permiso por si la Activity se recrea.
            try {
                ctx.contentResolver.takePersistableUriPermission(uri,
                    android.content.Intent.FLAG_GRANT_READ_URI_PERMISSION)
            } catch (e: Throwable) {}
            streamMode = true; streamUri = uri; fuenteNombre = nombreDe(uri)
            // Total APROXIMADO por tamaño ÷ longitud media de línea (muestra de 50
            // líneas). Solo para el progreso/%, no hace falta que sea exacto.
            streamTotal = try {
                ctx.contentResolver.openInputStream(uri)?.bufferedReader()?.use { br ->
                    var suma = 0L; var n = 0; var l = br.readLine()
                    while (l != null && n < 50) { suma += l.length + 1; n++; l = br.readLine() }
                    if (n > 0 && suma > 0) (bytes / (suma / n)).toInt() else 0
                } ?: 0
            } catch (e: Throwable) { 0 }
            cargadas = emptyList()
            mostrarResumenCargadas()
            aviso("Huge file (${"%,d".format(bytes / 1024 / 1024)} MB" +
                  (if (streamTotal > 0) ", ~${"%,d".format(streamTotal)} keys" else "") +
                  "): keys will be read from disk as the audit runs. Start when ready.")
            return
        }
        streamMode = false; streamUri = null   // fichero pequeño: modo normal
        aviso("Reading file…")
        Thread {
            val vistos = LinkedHashSet<String>()
            var error: String? = null
            var lineas = 0L
            try {
                val ins = ctx.contentResolver.openInputStream(uri)
                if (ins == null) error = "Could not open the file."
                else ins.bufferedReader().use { br ->
                    br.forEachLine { linea ->
                        for (m in reClaves.findAll(linea)) vistos.add(m.value)
                        if (++lineas % 20000L == 0L) {
                            val n = vistos.size
                            h.post { aviso("Reading file… ${"%,d".format(n)} found") }
                        }
                    }
                }
            } catch (e: Throwable) {
                error = "Could not read the file (${e.javaClass.simpleName})."
            }
            val encontrados = vistos.toList()
            h.post {
                if (error != null) { aviso(error!!); return@post }
                if (encontrados.isEmpty()) {
                    aviso("No public keys or addresses found in the file."); return@post
                }
                fuenteNombre = nombreDe(uri)
                val previas = (etClaves?.text?.toString() ?: "").split('\n')
                    .map { it.trim() }.filter { it.isNotEmpty() }
                val visibles = LinkedHashSet<String>(previas).apply { addAll(encontrados) }
                if (visibles.size <= UMBRAL_LISTA) {
                    etClaves?.setText(visibles.joinToString("\n"))
                    aviso("Loaded ${encontrados.size} from file · ${visibles.size} in the list.")
                } else {
                    cargadas = LinkedHashSet<String>(cargadas).apply { addAll(encontrados) }.toList()
                    mostrarResumenCargadas()
                    aviso("Large list: ${"%,d".format(encontrados.size)} loaded, kept out of the editor to stay responsive.")
                }
            }
        }.start()
    }

    private fun mostrarResumenCargadas() {
        when {
            streamMode -> {
                tvCargadas?.text = "file · streamed from disk during the audit · tap to clear"
                tvCargadas?.visibility = android.view.View.VISIBLE
            }
            cargadas.isEmpty() -> tvCargadas?.visibility = android.view.View.GONE
            else -> {
                tvCargadas?.text = "file · ${"%,d".format(cargadas.size)} keys loaded, kept out of the editor · tap to clear"
                tvCargadas?.visibility = android.view.View.VISIBLE
            }
        }
        estimar()
    }

    /** Bloquea (o desbloquea) los parámetros de configuración mientras corre la
     *  auditoría: no se puede tocar nada hasta pulsar Stop. */
    private fun bloquear(corriendo: Boolean) {
        val activo = !corriendo
        etClaves?.isEnabled = activo
        sbBits?.isEnabled = activo
        sbPresu?.isEnabled = activo
        sbTam?.isEnabled = activo
        sbTope?.isEnabled = activo
        btnCsv?.isEnabled = activo
        btnCsv?.alpha = if (activo) 1f else 0.4f
        tvCargadas?.isEnabled = activo   // el chip que limpia la lista
    }

    /** Firma de la lista actual, para no reanudar un checkpoint de OTRA lista. */
    private fun firmaLista(): String =
        if (streamMode) "stream:${streamUri}"
        else "list:${claves.size}:${claves.joinToString("\n").hashCode()}"

    private fun prefsWeak() = appCtx?.getSharedPreferences("weakkey", Context.MODE_PRIVATE)
    // Checkpoint POR LISTA: cada CSV guarda su propio progreso bajo un id que
    // sale de su contenido, así al intercambiar listas cada una reanuda la suya.
    private fun idDe(firma: String) = Integer.toHexString(firma.hashCode())
    private fun archivoCk(id: String) = appCtx?.let { java.io.File(it.filesDir, "weak_ck_$id.txt") }
    private fun idsCk(): MutableList<String> {
        val s = prefsWeak()?.getString("ck_ids", "") ?: ""
        return if (s.isBlank()) mutableListOf() else s.split(",").filter { it.isNotBlank() }.toMutableList()
    }
    private fun borrarId(id: String) {
        try { archivoCk(id)?.delete() } catch (e: Throwable) {}
        prefsWeak()?.edit()?.remove("ck_${id}_firma")?.remove("ck_${id}_indice")
            ?.remove("ck_${id}_hallados")?.remove("ck_${id}_total")?.apply()
    }

    /** La LISTA se escribe una vez (no cambia) en su fichero, y se registra el
     *  id. Se recuerdan hasta 10 listas; la más antigua se poda. */
    private fun guardarLista() {
        if (streamMode) return
        val firma = firmaLista(); val id = idDe(firma)
        try { archivoCk(id)?.writeText(claves.joinToString("\n")) } catch (e: Throwable) {}
        prefsWeak()?.edit()
            ?.putString("ck_${id}_firma", firma)?.putInt("ck_${id}_total", claves.size)
            ?.putString("ck_last", id)?.apply()
        val ids = idsCk().apply { remove(id); add(id) }
        while (ids.size > 10) borrarId(ids.removeAt(0))
        prefsWeak()?.edit()?.putString("ck_ids", ids.joinToString(","))?.apply()
    }
    /** El AVANCE (índice/hallados) de la lista actual, barato y frecuente. */
    private fun guardarProgreso() {
        if (streamMode) return
        val id = idDe(firmaLista())
        prefsWeak()?.edit()?.putInt("ck_${id}_indice", indice)?.putInt("ck_${id}_hallados", hallados)?.apply()
    }
    /** Borra el checkpoint de la lista ACTUAL (al terminarla). */
    private fun limpiarCheckpoint() {
        val id = idDe(firmaLista()); borrarId(id)
        val ids = idsCk().apply { remove(id) }
        val e = prefsWeak()?.edit()?.putString("ck_ids", ids.joinToString(","))
        if (prefsWeak()?.getString("ck_last", "") == id) e?.remove("ck_last")
        e?.apply()
    }
    /** Índice guardado para ESTA lista; 0 si no hay checkpoint suyo. */
    private fun checkpointDe(): Int {
        val id = idDe(firmaLista()); val p = prefsWeak() ?: return 0
        if (p.getString("ck_${id}_firma", "") != firmaLista()) return 0
        return p.getInt("ck_${id}_indice", 0)
    }
    private fun ckHallados(): Int {
        val id = idDe(firmaLista()); return prefsWeak()?.getInt("ck_${id}_hallados", 0) ?: 0
    }

    /** BSGS por lotes: una tabla baby compartida resuelve TODAS las claves
     *  públicas cargadas sobre [1, 2^bits) de forma determinista. Offline (no
     *  resuelve direcciones por red: solo entradas que YA son clave pública).
     *  Corre aparte del Kangaroo; los hallazgos van al baúl igual. */
    private fun solveBsgsBatch() {
        if (corriendo) { aviso("Stop the audit first."); return }
        if (bsgsBatchOn) { bsgsBatchOn = false; try { HunterEngine.bsgsMultiStop() } catch (e: Throwable) {}; persistirBsgs()
            bloquear(false); btnBsgs?.text = BSGS_CORTO; chipHunting?.visibility = android.view.View.GONE
            aviso("BSGS stopped."); return }
        val b = (sbBits?.progress ?: 0) + BITS_MIN
        if (b > 44) { aviso("Range too big for BSGS ($b bits). Use Start audit (Kangaroo)."); return }
        val lineas = (etClaves?.text?.toString() ?: "").split('\n').map { it.trim() }.filter { it.isNotEmpty() }
        val pubs = LinkedHashSet<String>()
        for (l in lineas) comprimida(l)?.let { pubs.add(it) }
        for (l in cargadas) comprimida(l)?.let { pubs.add(it) }
        if (pubs.isEmpty()) { aviso("BSGS needs public keys (02/03/04 or x-only), not addresses."); return }
        bits = b
        // Mismo rango [1, 2^b) y la misma división en partes que el Kangaroo.
        var iniBI = BigInteger.ONE
        var finBI = BigInteger.ONE.shiftLeft(b).subtract(BigInteger.ONE)
        if (wSplitParts > 1) {
            val (pi, pf) = KgAuto.trozo(iniBI, finBI, wSplitParts, (wSplitPart - 1).coerceIn(0, wSplitParts - 1))
            iniBI = pi; finBI = pf
        }
        val iniHex = iniBI.toString(16); val fin = finBI.toString(16)
        val pubsStr = pubs.joinToString("\n")
        val campana = BsgsCheckpoint.campana(pubsStr, iniHex, fin, 21)
        bsgsCampana = campana
        bsgsBatchOn = true
        try { HunterEngine.bsgsMultiStart(pubsStr, iniHex, fin, 21, BsgsCheckpoint.cargar(appCtx, campana)) }
        catch (e: Throwable) { bsgsBatchOn = false; aviso("Engine error."); return }
        btnBsgs?.text = "Stop BSGS"
        // Mismo cuadro de mando que una auditoría: tarjeta de rendimiento, cifra
        // grande (giant steps/s), operaciones, tiempo, barra de progreso y el
        // contador claves/hallazgos. Así se ve igual que el Kangaroo.
        val nPubs = pubs.size
        statsCard?.visibility = android.view.View.VISIBLE
        vacioWeak?.visibility = android.view.View.GONE
        resultadosBox?.visibility = android.view.View.GONE
        chart?.reset()
        tvSpeed?.text = "0"; tvSpeedU?.text = "op/s"; tvPeak?.text = ""
        tvOps?.text = "0"; tvProg?.text = "BSGS"; tvKeys?.text = "0/$nPubs · 0"
        tvTime?.text = "00:00:00"; barraProg?.set(0f)
        chipHunting?.visibility = android.view.View.VISIBLE
        bloquear(true)
        val vistos = HashSet<String>()
        val ini0 = System.currentTimeMillis()
        var ultMs = ini0; var ultCnt = 0L; var pico = 0.0; var ultChart = 0L; var ultGuardado = ini0
        lateinit var tick: Runnable
        tick = Runnable {
            if (!bsgsBatchOn) return@Runnable
            appCtx?.let { ctx ->
                val b = Termico.muestra(ctx)
                if (Termico.parado || Termico.bateriaBaja(b)) {
                    // Hasta 8 hilos a tope sin freno: se para guardando el progreso.
                    bsgsBatchOn = false
                    try { HunterEngine.bsgsMultiStop() } catch (e: Throwable) {}
                    persistirBsgs(); bloquear(false); btnBsgs?.text = BSGS_CORTO
                    chipHunting?.visibility = android.view.View.GONE
                    aviso(if (Termico.parado) "BSGS paused: the phone is too hot. Run it again to continue."
                          else "BSGS paused: battery below 15 %. Run it again to continue.")
                    return@Runnable
                }
            }
            val info = try { HunterEngine.bsgsMultiInfo() } catch (e: Throwable) { "" }
            val lines = info.split('\n')
            val head = (lines.firstOrNull() ?: "").split('\t')
            val estado = head.getOrNull(0) ?: "running"
            val hechas = head.getOrNull(1)?.toIntOrNull() ?: 0
            val total = head.getOrNull(2)?.toIntOrNull() ?: nPubs
            val giant = head.getOrNull(3)?.toLongOrNull() ?: 0L
            // Punto de control en disco cada 5 s: si la app muere, se reanuda desde ahí.
            if (estado == "running" && System.currentTimeMillis() - ultGuardado > 5000) {
                ultGuardado = System.currentTimeMillis(); BsgsCheckpoint.guardarDesdeInforme(appCtx, campana, info)
            }
            for (i in 1 until lines.size) {
                val ln = lines[i]; if (ln.contains("|")) { val priv = ln.substringAfter("|").trim()
                    if (priv.length == 64 && vistos.add(priv) && !guardar(priv)) vistos.remove(priv) }
            }
            val ahora = System.currentTimeMillis()
            val dt = (ahora - ultMs) / 1000.0
            if (dt > 0.2) {
                val vel = ((giant - ultCnt) / dt).coerceAtLeast(0.0)
                ultCnt = giant; ultMs = ahora
                val (sv, su) = escala(vel); tvSpeed?.text = sv; tvSpeedU?.text = "$su/s"
                if (vel > pico) { pico = vel; val (pv, pu) = escala(pico); tvPeak?.text = "Peak $pv $pu/s" }
                if (ahora - ultChart > 5000) { ultChart = ahora; chart?.addPoint((vel / 1e6).toFloat()) }
            }
            val (ov, ou) = escala(giant.toDouble()); tvOps?.text = "$ov $ou"
            tvTime?.text = reloj((ahora - ini0) / 1000)
            tvProg?.text = "${vistos.size} found"
            tvKeys?.text = "$hechas/$total · ${vistos.size}"
            barraProg?.set(if (total > 0) hechas.toFloat() / total else 0f)
            if (estado == "running") { h.postDelayed(tick, 400) }
            else {
                bsgsBatchOn = false; bloquear(false); btnBsgs?.text = BSGS_CORTO
                chipHunting?.visibility = android.view.View.GONE
                if (estado == "done") BsgsCheckpoint.borrar(appCtx, campana)
                else BsgsCheckpoint.guardarDesdeInforme(appCtx, campana, info)
                aviso(when (estado) {
                    "range_too_big" -> "Range too big for BSGS."
                    "error"         -> "BSGS error (bad key or range)."
                    else            -> "BSGS done: ${vistos.size} weak key(s) found over $total key(s)" +
                                       (if (vistos.isNotEmpty()) " → in the finds vault." else ".")
                })
            }
        }
        h.postDelayed(tick, 400)
    }

    /** Guarda el progreso de la búsqueda BSGS en curso (tras pararla). */
    private fun persistirBsgs() {
        val c = bsgsCampana ?: return
        val info = try { HunterEngine.bsgsMultiInfo() } catch (e: Throwable) { return }
        BsgsCheckpoint.guardarDesdeInforme(appCtx, c, info)
    }

    private fun arrancar() {
        // Un solo motor Kangaroo: si lo está usando la búsqueda de Puzzle, no se
        // le para por debajo (ver KangarooDueno).
        if (KangarooDueno.ocupadoPorOtro(KangarooDueno.WEAK)) {
            aviso("A Puzzle Kangaroo search is running. Stop it first: both use the same engine.")
            return
        }
        KangarooDueno.actual = KangarooDueno.WEAK
        try { HunterEngine.bsgsMultiStop() } catch (e: Throwable) {}; persistirBsgs(); bsgsBatchOn = false; btnBsgs?.text = BSGS_CORTO
        val sb = sbBits ?: return
        bits = sb.progress + BITS_MIN
        presupuesto = budgetActual()
        tamTanda = tamActual()
        topeSeg = topeActual()
        if (bits !in 8..BITS_MAX) { aviso("Range bits: between 8 and $BITS_MAX."); return }
        if (streamMode && streamUri != null) {
            // Fichero enorme: las claves se leen del disco, no hay lista en RAM.
            claves = emptyList()
            resetContadores()
            programarServicio()
            arrancarProductorStream()
            siguiente()
            return
        }
        val lineas = (etClaves?.text?.toString() ?: "").split('\n')
            .map { it.trim() }.filter { it.isNotEmpty() }
        val cola = LinkedHashSet<String>(lineas).apply { addAll(cargadas) }
        if (cola.isEmpty()) { aviso("Paste a key/address, or load a file."); return }
        claves = cola.toList()
        // Reanudar: si hay un checkpoint de ESTA lista, seguir desde donde quedó.
        val ck = checkpointDe()
        val reanudar = ck in 1 until claves.size
        val h0 = if (reanudar) ckHallados() else 0
        resetContadores(if (reanudar) ck else 0, h0)
        tvKeys?.text = cuentaTexto()
        guardarLista()             // la lista a disco (una vez)
        programarServicio()
        arrancarPrefetch()
        if (reanudar) aviso("Resuming from key ${ck + 1}/${claves.size} · $h0 found so far.")
        siguiente()
    }

    /** Arranca el servicio de primer plano (keep-alive) SOLO si la auditoría
     *  sigue viva tras un momento. Una auditoría que termina al instante (p. ej.
     *  un fichero de direcciones sin red: todas se saltan) no lo arranca, y así
     *  no hay carrera entre arrancar el servicio y pararlo —que tumbaba la app
     *  con ForegroundServiceDidNotStartInTimeException—. */
    private fun programarServicio() {
        h.postDelayed({ if (corriendo) appCtx?.let { WeakService.iniciar(it) } }, 1500)
    }

    private fun resetContadores(desdeIndice: Int = 0, desdeHallados: Int = 0) {
        indice = desdeIndice; hallados = desdeHallados; corriendo = true
        streamTermino = false; guardadasLote.clear()
        conPubkey.set(0); sinPubkey.set(0); fallosRed.set(0)
        noResueltas.clear(); sinClave.clear()
        inicioMs = System.currentTimeMillis()
        opsPrevias = 0.0; ultTotalOps = 0.0; ultMs = inicioMs; pico = 0.0; ultChartMs = 0L
        chart?.reset()
        tvSpeed?.text = "0"; tvPeak?.text = ""; tvOps?.text = "0"; tvTime?.text = "00:00:00"
        tvProg?.text = "—"; tvKeys?.text = "0 · 0"
        statsCard?.visibility = android.view.View.VISIBLE
        vacioWeak?.visibility = android.view.View.GONE
        resultadosBox?.visibility = android.view.View.GONE
        chipHunting?.visibility = android.view.View.VISIBLE
        btn?.text = "Stop"
        barraProg?.set(0f)
        bloquear(true)
    }

    /** Productor del modo streaming, en pipeline: un LECTOR lee el fichero y mete
     *  claves crudas en colaRaw; NUCLEOS_RED RESOLUTORES las resuelven en paralelo
     *  (los lookups de direcciones ya no van de una en una) y dejan la clave
     *  pública en colaStream. Todo con colas acotadas (backpressure), así la
     *  memoria queda limitada por grande que sea el fichero. */
    private fun arrancarProductorStream() {
        colaStream.clear(); colaRaw.clear()
        val gen = generacion.incrementAndGet()
        productorVivo.set(true); lectorVivo.set(true); resolviendo.set(NUCLEOS_RED)
        val ctx = appCtx; val uri = streamUri
        val ms = java.util.concurrent.TimeUnit.MILLISECONDS
        // Lector.
        Thread {
            try {
                // Buffer de 1 MB: menos viajes al proveedor de archivos (SAF) que
                // el de 8 KB por defecto, que en ficheros de GB puede atascarse.
                ctx?.contentResolver?.openInputStream(uri!!)?.reader()?.buffered(1 shl 20)?.use { br ->
                    var linea = br.readLine()
                    while (linea != null && corriendo && generacion.get() == gen) {
                        for (m in reClaves.findAll(linea)) {
                            if (!corriendo || generacion.get() != gen) break
                            var puesto = false
                            while (corriendo && generacion.get() == gen && !puesto)
                                puesto = colaRaw.offer(m.value, 200, ms)
                        }
                        linea = br.readLine()
                    }
                }
            } catch (e: Throwable) {}
            lectorVivo.set(false)
        }.apply { isDaemon = true; start() }
        // Resolutores en paralelo.
        repeat(NUCLEOS_RED) {
            Thread {
                try {
                    while (corriendo && generacion.get() == gen) {
                        val bruta = try { colaRaw.poll(200, ms) } catch (e: Throwable) { null }
                        if (bruta == null) {
                            if (!lectorVivo.get() && colaRaw.isEmpty()) break
                            continue
                        }
                        val pub = resolver(bruta.removePrefix("0x"))
                        var puesto = false
                        while (corriendo && generacion.get() == gen && !puesto)
                            puesto = colaStream.offer(pub, 200, ms)
                    }
                } catch (e: Throwable) {}
                // El último resolutor marca el fin del productor y pone el centinela.
                if (resolviendo.decrementAndGet() == 0) {
                    productorVivo.set(false)
                    try { if (corriendo && generacion.get() == gen) colaStream.offer(FIN) } catch (e: Throwable) {}
                }
            }.apply { isDaemon = true; start() }
        }
    }

    /** Lanza [NUCLEOS_RED] hilos que resuelven la cola por adelantado. */
    private fun arrancarPrefetch() {
        resueltas.clear()
        prefetchIdx.set(indice)   // al reanudar, no re-resolver las ya hechas
        val gen = generacion.incrementAndGet()
        val total = claves.size
        val cola = claves
        repeat(NUCLEOS_RED) {
            Thread {
                while (corriendo && generacion.get() == gen) {
                    val i = prefetchIdx.getAndIncrement()
                    if (i >= total) break
                    val pub = resolver(cola[i].removePrefix("0x"))
                    if (generacion.get() == gen) resueltas[i] = pub
                }
            }.apply { isDaemon = true; start() }
        }
    }

    private fun parar(motivo: String, terminado: Boolean = false) {
        corriendo = false
        h.removeCallbacksAndMessages(null)
        appCtx?.let { WeakService.parar(it) }   // suelta el primer plano y el WakeLock
        if (KangarooDueno.actual == KangarooDueno.WEAK) {
            try { HunterEngine.kangarooStop() } catch (e: Throwable) {}
            KangarooDueno.actual = null
        }
        try {
            appCtx?.getSharedPreferences("weakkey", Context.MODE_PRIVATE)?.edit()
                ?.putFloat("ritmo", ritmoDisp.toFloat())?.apply()
        } catch (e: Throwable) {}
        // Al terminar la lista, borra el checkpoint; al parar a mano, guarda el
        // avance para poder continuar desde la misma clave.
        if (terminado) limpiarCheckpoint() else guardarProgreso()
        registrarLog(if (terminado) "done" else "paused")   // anota en el historial
        estimar()
        btn?.text = "Start audit"
        chipHunting?.visibility = android.view.View.GONE
        bloquear(false)
        aviso(motivo + desglose() +
              (if (hallados > 0) "  ·  $hallados key(s) found → in the finds vault." else ""))
        pintarResultados()
    }

    private fun siguiente() {
        if (!corriendo) return
        if (!streamMode && indice >= claves.size) {
            parar("Done: ${claves.size} key(s) checked.", terminado = true)
            return
        }
        if (!streamMode && indice % 5 == 0) guardarProgreso()   // por si se corta
        tvTime?.text = reloj((System.currentTimeMillis() - inicioMs) / 1000)
        recoger()
    }

    /** Recoge la siguiente clave pública ya resuelta (de la prefetch en modo
     *  lista, o de la cola del productor en modo streaming) y la manda a crackear.
     *  Las que no dan clave ("") se saltan en un BUCLE (no recursión: una lista
     *  de miles de saltos seguidos reventaría la pila). "" = sin clave. */
    private fun recoger() {
        if (!corriendo) return
        // Se procesan como mucho unos cuantos saltos por llamada y luego se cede
        // el hilo de pantalla (h.post): si no, con un fichero lleno de líneas que
        // no dan clave el bucle no soltaba nunca el hilo y la app se congelaba.
        // Fin del streaming: una tanda anterior vio el centinela FIN. Se procesó
        // esa tanda; ahora sí se termina.
        if (streamMode && streamTermino && colaStream.isEmpty()) {
            parar("Done: ${"%,d".format(indice)} key(s) checked.", terminado = true); return
        }
        // Reúne una TANDA de hasta tamTanda pubkeys y las audita a la vez
        // (kangaroo multiobjetivo). 'consumidas' cuenta también las líneas vacías,
        // para avanzar el índice en el mismo tramo.
        var procesados = 0
        val tam = tamTanda.coerceIn(1, 64)
        val chunk = ArrayList<String>(tam)
        var consumidas = 0
        while (chunk.size < tam) {
            if (!streamMode && indice + consumidas >= claves.size) break
            val pub: String? = if (streamMode) colaStream.poll() else resueltas[indice + consumidas]
            if (pub == null) {
                if (chunk.isNotEmpty()) break   // lanzar lo reunido; el resto, en la próxima
                if (streamMode && !productorVivo.get() && colaStream.isEmpty()) {
                    parar("Done: ${"%,d".format(indice)} key(s) checked.", terminado = true); return
                }
                val msg = if (streamMode) "Streaming from disk… ${"%,d".format(indice)} checked"
                          else "Key ${indice + 1}/${claves.size}: looking up its public key…"
                aviso(msg + desglose() + (if (hallados > 0) "\n$hallados weak key(s) found so far" else ""))
                tvTime?.text = reloj((System.currentTimeMillis() - inicioMs) / 1000)
                h.postDelayed({ recoger() }, if (streamMode) 40 else 80)
                return
            }
            if (streamMode && pub == FIN) {
                if (chunk.isEmpty()) { parar("Done: ${"%,d".format(indice)} key(s) checked.", terminado = true); return }
                streamTermino = true; break   // procesar la tanda; terminar en la próxima vuelta
            }
            consumidas++
            if (pub.isEmpty()) {   // esta línea no da clave: saltar
                if (++procesados >= 512 && chunk.isEmpty()) {   // solo vacías: ceder el hilo y seguir
                    indice += consumidas
                    tvKeys?.text = cuentaTexto(); actualizarBarra()
                    tvTime?.text = reloj((System.currentTimeMillis() - inicioMs) / 1000)
                    h.post { recoger() }; return
                }
                continue
            }
            chunk.add(pub)
        }
        if (chunk.isEmpty()) {
            indice += consumidas
            if (!streamMode && indice >= claves.size) { parar("Done: ${claves.size} key(s) checked.", terminado = true); return }
            h.post { recoger() }; return
        }
        tvKeys?.text = cuentaTexto()
        actualizarBarra()
        lanzarMulti(chunk, consumidas)
    }

    // Kangaroo MULTIOBJETIVO: se auditan hasta tamTanda pubkeys del mismo rango en
    // una sola pasada, contra un rebaño de mansos compartido. Resolver M objetivos
    // cuesta ~√(M·W) en vez de M·√W: los mansos (la parte cara) se comparten.
    private var loteConsumidas = 0            // cuántos índices gasta la tanda en curso
    private var lotePubs: List<String> = emptyList()
    private val guardadasLote = HashSet<String>()   // claves de esta tanda ya guardadas (reintento de baúl)
    @Volatile private var streamTermino = false

    private fun lanzarMulti(pubs: List<String>, consumidas: Int) {
        val ctx = appCtx ?: return
        loteConsumidas = consumidas; lotePubs = pubs; guardadasLote.clear()
        var fin = BigInteger.ONE.shiftLeft(bits).subtract(BigInteger.ONE)
        var ini = BigInteger.ONE
        // División del rango: este dispositivo barre solo su trozo de [1, 2^bits).
        if (wSplitParts > 1) {
            val (pi, pf) = KgAuto.trozo(ini, fin, wSplitParts, (wSplitPart - 1).coerceIn(0, wSplitParts - 1))
            ini = pi; fin = pf
        }
        try { if (HunterEngine.kangarooRunning()) HunterEngine.kangarooStop() } catch (e: Throwable) {}
        val nucleos = Runtime.getRuntime().availableProcessors().coerceAtLeast(1)
        val porHilo = when {
            bits <= 36 -> 16
            bits <= 44 -> 64
            bits <= 52 -> 256
            else       -> 1024
        }
        // Tabla de mansos compartida por rango (saltos del rango, no de la pubkey):
        // es lo que hace que los objetivos y los mansos caminen igual y se crucen.
        val rutaMansos = try { java.io.File(ctx.filesDir, "weak_mansos_$bits.tbl").absolutePath } catch (e: Throwable) { "" }
        // Afinidad: clava los hilos a los núcleos rápidos si caben (ahora kg_thread
        // lo respeta). Con todos los núcleos no cabe y deja al planificador, igual
        // que antes; en móviles donde todos los núcleos son rápidos, los fija.
        try { Hardware.aplicarAfinidad(nucleos) } catch (e: Throwable) {}
        val err = try {
            HunterEngine.kangarooMultiStart(pubs.joinToString("\n"), ini.toString(16), fin.toString(16),
                nucleos, porHilo, HunterEngine.topeTablaBits(ctx), rutaMansos)
        } catch (e: Throwable) { "engine" }
        if (err.isNotEmpty()) { indice += consumidas; siguiente(); return }
        if (Termico.ahorro || Termico.limitando)
            try { HunterEngine.kangarooSetCpu(Termico.efectivo().coerceAtLeast(1)) } catch (e: Throwable) {}
        // Presupuesto de la tanda: ~√M veces el de una clave sola.
        presuActual = presupuesto * Math.sqrt(pubs.size.toDouble()) * Math.sqrt(Math.pow(2.0, bits.toDouble()))
        claveInicioMs = System.currentTimeMillis()
        intervaloTick = ((presuActual / ritmoDisp) * 250.0).toLong().coerceIn(50L, 1000L)
        programarTick()
    }

    private fun programarTick() {
        h.removeCallbacksAndMessages(tickToken)
        h.postAtTime({ tick() }, tickToken, android.os.SystemClock.uptimeMillis() + intervaloTick)
    }

    private fun tick() {
        if (!corriendo) return
        // Freno por calor y por batería (antes sólo lo tenía el escáner). Parar
        // aquí guarda el punto de control: se continúa luego desde la misma clave.
        appCtx?.let { ctx ->
            val b = Termico.muestra(ctx)
            if (Termico.parado || Termico.bateriaBaja(b)) {
                parar(if (Termico.parado) "Paused: the phone is too hot. Continue when it cools down."
                      else "Paused: battery below 15 %. Plug it in and continue.")
                return
            }
        }
        val ops = try { HunterEngine.kangarooOps().toDouble() } catch (e: Throwable) { 0.0 }
        val corre = try { HunterEngine.kangarooRunning() } catch (e: Throwable) { false }
        val segClave = (System.currentTimeMillis() - claveInicioMs) / 1000.0
        val topeAlcanzado = topeSeg > 0 && segClave >= topeSeg
        // Fin de la tanda: todos resueltos (corre == false), o se agotó el
        // presupuesto o el tope de tiempo. kangarooMultiResult sigue valiendo tras
        // parar: los resultados viven en el motor hasta el siguiente arranque.
        if (!corre || ops >= presuActual || topeAlcanzado) {
            val res = try { HunterEngine.kangarooMultiResult() } catch (e: Throwable) { "" }
            var fallo = false
            for (ln in res.split('\n')) {
                val t = ln.indexOf('\t'); if (t <= 0) continue
                val priv = ln.substring(t + 1).trim()
                if (priv.length != 64 || priv in guardadasLote) continue
                // Si el baúl no admite la clave aún, el motor la conserva y se reintenta: parar la perdería.
                if (guardar(priv)) { guardadasLote.add(priv); hallados++ } else fallo = true
            }
            if (fallo) { programarTick(); return }
            refresco(ops, 100)
            opsPrevias += ops
            try { HunterEngine.kangarooStop() } catch (e: Throwable) {}
            indice += loteConsumidas
            siguiente(); return
        }
        val pct = if (presuActual > 0) (100 * ops / presuActual).toInt() else 0
        refresco(ops, pct)
        aviso("$bits-bit range · ${lotePubs.size} keys in this pass" +
              (if (topeSeg > 0) " · ${segClave.toInt()}/${topeSeg.toInt()} s" else "") + desglose() +
              (if (hallados > 0) "\n$hallados weak key(s) found so far" else ""))
        programarTick()
    }

    private fun refresco(opsClave: Double, pct: Int) {
        val ahora = System.currentTimeMillis()
        val total = opsPrevias + opsClave
        val dt = (ahora - ultMs) / 1000.0
        if (dt > 0.2) {
            val vel = ((total - ultTotalOps) / dt).coerceAtLeast(0.0)
            ultTotalOps = total; ultMs = ahora
            val (sv, su) = escala(vel)
            tvSpeed?.text = sv; tvSpeedU?.text = "$su/s"
            if (vel > pico) { pico = vel; val (pv, pu) = escala(pico); tvPeak?.text = "Peak $pv $pu/s" }
            if (opsClave > 0 && vel > 1e5) ritmoDisp = ritmoDisp * 0.8 + vel * 0.2
            if (ahora - ultChartMs > 5000) { ultChartMs = ahora; chart?.addPoint((vel / 1e6).toFloat()) }
        }
        val (ov, ou) = escala(total)
        tvOps?.text = "$ov $ou"
        tvTime?.text = reloj((ahora - inicioMs) / 1000)
        tvProg?.text = "$pct %"
        tvKeys?.text = cuentaTexto()
        actualizarBarra()
    }

    /** Texto del contador de claves. En streaming no hay lista en RAM, así que
     *  mostramos las procesadas frente al total aproximado (si se pudo estimar). */
    /** Valor de "Keys · found": el recuento en blanco y los hallados (· N) en oro,
     *  para que la celda diga de un vistazo cuántas han caído. */
    private fun cuentaTexto(): CharSequence {
        val izq = if (streamMode) {
            val tot = if (streamTotal > 0) "~${"%,d".format(streamTotal)}" else "?"
            "${"%,d".format(indice)}/$tot"
        } else {
            "${(indice + 1).coerceAtMost(claves.size)}/${claves.size}"
        }
        val sp = android.text.SpannableStringBuilder(izq)
        val ini = sp.length
        sp.append(" · $hallados")
        sp.setSpan(android.text.style.ForegroundColorSpan(AppTheme.ACCENT), ini, sp.length,
            android.text.Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        return sp
    }

    /** Fracción de progreso: claves hechas / total (aprox. en streaming). */
    private fun actualizarBarraFrac(): Float {
        val total = if (streamMode) streamTotal else claves.size
        return if (total > 0) (indice.toFloat() / total).coerceIn(0f, 1f) else 0f
    }
    /** Barra general + anillo: claves hechas / total. */
    private fun actualizarBarra() {
        val f = actualizarBarraFrac()
        barraProg?.set(f); anilloCard?.set(f)
    }

    /** true sólo si la clave quedó dentro del baúl; si no, no se avisa de que está guardada. */
    private fun guardar(claveHex: String): Boolean {
        val ctx = appCtx ?: return false
        val ok = MatchVault.guardarClave(ctx, claveHex, "weak-key", "WEAKKEY audit ($bits-bit range)")
        if (ok) try {
            Avisos.hallazgo(ctx, "Weak key found!", "A key was in the audited range. In the finds vault.")
        } catch (e: Throwable) {}
        else aviso("Weak key found, but it could not be saved to the vault yet. Retrying — do not close the app.")
        return ok
    }

    private fun aviso(t: String) { tvEstado?.text = t }
}
