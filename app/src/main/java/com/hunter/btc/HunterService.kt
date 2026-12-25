package com.hunter.btc

import android.app.*
import android.content.Intent
import android.graphics.Color
import android.media.AudioAttributes
import android.media.RingtoneManager
import android.os.*

class HunterService : Service() {
    private val handler = Handler(Looper.getMainLooper())
    private var lastFound: Long = 0
    private var currentTemp: Float = 0f
    private var wakeLock: PowerManager.WakeLock? = null
    private var batteryLevel: Int = 100

    companion object {
        const val CHANNEL_FG    = "wh_fg"
        const val CHANNEL_MATCH = "wh_match"
        const val NOTIF_FG      = 10
        const val NOTIF_MATCH   = 1
        var instance: HunterService? = null
        // tempCallback se invocaba en cada lectura y NADIE se suscribia nunca:
        // el otro extremo del cable termico que no estaba conectado. La
        // temperatura va ahora a Termico, que si hace algo con ella.
    }

    private val battReceiver = object : android.content.BroadcastReceiver() {
        override fun onReceive(ctx: android.content.Context?, intent: Intent?) {
            val raw = intent?.getIntExtra(BatteryManager.EXTRA_TEMPERATURE, 0) ?: 0
            currentTemp = raw / 10.0f
            // Nivel de batería
            val level = intent?.getIntExtra(BatteryManager.EXTRA_LEVEL, -1) ?: -1
            val scale = intent?.getIntExtra(BatteryManager.EXTRA_SCALE, -1) ?: -1
            if (level >= 0 && scale > 0) {
                batteryLevel = (level * 100 / scale)
                // Auto-pausa si batería < 15%
                //
                // Cubría sólo la fuerza bruta. Kangaroo corre en sus propios
                // hilos y no pasa por isRunning(), así que seguía quemando la
                // batería hasta apagar el móvil — y es justo el motor que se
                // deja días encendido, sobre todo en un móvil que nadie está
                // mirando.
                //
                // Pararlo no pierde nada: kangarooStop() guarda la tabla de
                // puntos distinguidos, que es donde está todo el trabajo.
                // Enchufado no se pausa: con el móvil cargando al 12 % la pausa saltaba igual y avisaba de que
                // había que cargarlo (Termico.bateriaBaja ya lo tenía en cuenta).
                val enchufado = (intent?.getIntExtra(BatteryManager.EXTRA_PLUGGED, 0) ?: 0) != 0
                if (batteryLevel < 15 && !enchufado) {
                    val bruta = HunterEngine.isRunning()
                    val kang  = try { HunterEngine.kangarooRunning() } catch (e: Throwable) { false }
                    val trAud = try { HunterEngine.taprootCorriendo() } catch (e: Throwable) { false }
                    if (bruta || kang || trAud) {
                        if (bruta) HunterEngine.stopHunting()
                        // En otro hilo: kangarooStop espera a los hilos y guarda la tabla (hasta ~235 MB), y este
                        // receptor corre en el hilo principal.
                        if (kang)  Thread { try { HunterEngine.kangarooStop() } catch (e: Throwable) {} }.start()
                        if (trAud) try { HunterEngine.taprootDetener() } catch (e: Throwable) {}   // para en el sitio, nada que guardar
                        // Y decir que la parada es a propósito. Sin esto la
                        // pausa no servía de nada: el watchdog de la pantalla
                        // principal ve el motor caído, lee estas dos banderas,
                        // y lo relanza a los dos segundos. Con la pantalla
                        // abierta el móvil seguía buscando hasta apagarse, que
                        // es justo lo que la pausa tenía que evitar.
                        //
                        // Se apagan las dos aunque sólo uno estuviera en
                        // marcha: son baratas de escribir y dejar la otra a
                        // medias es como se llega a fallos así.
                        try {
                            getSharedPreferences("hunter",
                                android.content.Context.MODE_PRIVATE).edit()
                                .putBoolean("kangaroo_corriendo", false)
                                .putBoolean("scan_was_running", false).apply()
                        } catch (e: Throwable) {}
                        getSystemService(NotificationManager::class.java)
                            .notify(NOTIF_FG, buildFgNotif(
                                "Paused: battery low",
                                "Battery at ${batteryLevel}%. " +
                                if (kang) "The Kangaroo work is saved."
                                else if (trAud) "The Taproot audit was paused (it does not resume: starting it again scans the range from the start)."
                                else "Charge it and start again."
                            ))
                    }
                }
            }
        }
    }

    override fun onCreate() {
        super.onCreate()
        instance = this
        // El motor puede estar corriendo sin ninguna pantalla abierta: el baúl
        // tiene que poder abrirse desde aquí.
        HunterEngine.conectarBaul(this)
        // Restaurar el modo de segundo plano (10 % CPU) por si el proceso murió
        // y Android relevanta el servicio sin pantalla: el techo debe seguir.
        try {
            val hp = getSharedPreferences("hunter", android.content.Context.MODE_PRIVATE)
            Termico.ponerTecho(hp.getInt("modo_ahorro_pct", Termico.ECO_PCT))
            Termico.modoAhorro(hp.getBoolean("modo_ahorro", false))
        } catch (e: Throwable) {}
        createChannels()
        registerReceiver(battReceiver, android.content.IntentFilter(Intent.ACTION_BATTERY_CHANGED))
        startForeground(NOTIF_FG, buildFgNotif("Hunter Suite running", "Starting..."))
        // WakeLock para mantener CPU activo con pantalla apagada
        val pm = getSystemService(POWER_SERVICE) as PowerManager
        // Con caducidad y sin contar referencias: se renueva en cada vuelta de
        // statsUpdater mientras haya un motor en marcha y se suelta cuando no. Antes
        // se cogía sin tope y sólo se soltaba al parar el escáner a mano: con el
        // motor parado por sí solo (rango terminado, calor, batería) el móvil
        // seguía despierto.
        wakeLock = pm.newWakeLock(
            PowerManager.PARTIAL_WAKE_LOCK,
            "WalletHunter::ScanWakeLock"
        ).also { it.setReferenceCounted(false); it.acquire(WAKE_MS) }
        handler.post(statsUpdater)
        recuperarTrasMorir()
    }

    /**
     * Volver a lo que estábamos haciendo cuando Android nos mató.
     *
     * El servicio es START_STICKY, así que Android lo vuelve a levantar solo,
     * pero volvía con la notificación puesta y nada más. El watchdog que
     * relanza Kangaroo vive en la pantalla principal, así que si muere el
     * proceso entero no queda nadie que lo llame. Lo que se buscaba queda
     * escrito en preferencias, arranque por donde arranque la búsqueda.
     */
    private fun recuperarTrasMorir() = Thread {   // kangarooStart carga la tabla del disco: nunca en el hilo principal
        try {
            val p = getSharedPreferences("hunter", android.content.Context.MODE_PRIVATE)
            val corriendo = p.getBoolean("kangaroo_corriendo", false)
            val viva = try { HunterEngine.kangarooRunning() } catch (e: Throwable) { false }
            if (!corriendo || viva) return@Thread
            val pub = p.getString("kangaroo_pub", "") ?: ""
            val ini = p.getString("kangaroo_ini", "") ?: ""
            val fin = p.getString("kangaroo_fin", "") ?: ""
            if (pub.length != 66 || ini.isEmpty() || fin.isEmpty()) return@Thread
            // Si hubiera fuerza bruta en marcha, se para: los dos motores
            // compiten por los mismos núcleos.
            try { if (HunterEngine.isRunning()) HunterEngine.stopHunting() } catch (e: Throwable) {}
            val nucleos = Runtime.getRuntime().availableProcessors().coerceAtLeast(1)
            val hilos = (p.getInt("puzzle_threads", 3) + 1).coerceIn(1, nucleos)
            val cpu = (p.getInt("puzzle_cpu", 70) + 10).coerceIn(10, 100)
            val porHilo = try { HunterEngine.getBatchSize() } catch (e: Throwable) { 512 }.coerceIn(256, 4096)
            val ruta = java.io.File(filesDir, "kangaroo_${pub.take(16)}.dat").absolutePath
            try { Hardware.aplicarAfinidad(hilos) } catch (e: Throwable) {}
            val ok = try {
                HunterEngine.kangarooStart(pub, ini, fin, hilos, porHilo, ruta,
                                           HunterEngine.topeTablaBits(this))
            } catch (e: Throwable) { false }
            if (ok) { Termico.pedir(cpu); KangarooDueno.actual = KangarooDueno.PUZZLE }
            android.util.Log.i("HunterService", "Kangaroo restarted after the app died: $ok")
        } catch (e: Throwable) {
            android.util.Log.e("HunterService", "recover: ${e.message}", e)
        }
    }.start()

    override fun onDestroy() {
        super.onDestroy()
        handler.removeCallbacks(statsUpdater)
        unregisterReceiver(battReceiver)
        // Liberar WakeLock
        wakeLock?.let { if (it.isHeld) it.release() }
        wakeLock = null
        instance = null
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        return START_STICKY
    }

    private fun createChannels() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val nm = getSystemService(NotificationManager::class.java)
            nm.createNotificationChannel(NotificationChannel(CHANNEL_FG,
                "Hunter running", NotificationManager.IMPORTANCE_LOW).apply {
                setSound(null, null); enableVibration(false)
            })
            val alarmAttr = AudioAttributes.Builder()
                .setUsage(AudioAttributes.USAGE_ALARM)
                .setContentType(AudioAttributes.CONTENT_TYPE_SONIFICATION).build()
            nm.createNotificationChannel(NotificationChannel(CHANNEL_MATCH,
                "Match found", NotificationManager.IMPORTANCE_HIGH).apply {
                enableLights(true); lightColor = Color.YELLOW
                enableVibration(true)
                vibrationPattern = longArrayOf(0,300,150,300,150,300)
                setSound(RingtoneManager.getDefaultUri(RingtoneManager.TYPE_ALARM), alarmAttr)
            })
        }
    }

    fun sendMatchNotif(count: Long, details: String) {
        val pi = PendingIntent.getActivity(this, 0,
            Intent(this, MainActivity::class.java).apply { flags = Intent.FLAG_ACTIVITY_SINGLE_TOP },
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE)

        /* ESTO ENSEÑABA LA CLAVE PRIVADA. `details` es la cadena del motor,
         * "MATCH|ADDR:…|BTC:…|WIF:…|HEX:<clave privada>", y iba tal cual al
         * cuerpo de la notificación. Una notificación sale en la pantalla de
         * bloqueo, se copia al reloj y al historial de notificaciones, y la lee
         * cualquier app con acceso a notificaciones. Una clave hallada es
         * dinero.
         *
         * De la cadena sólo se saca la dirección, que es pública. La clave
         * está en el baúl cifrado, que es donde tiene que estar. */
        val dirs = Regex("ADDR:([^|\\s]+)").findAll(details).map { it.groupValues[1] }.take(5).toList()
        val corto = dirs.firstOrNull()?.let { "Address: $it" } ?: "Open the app to see it"
        val largo = (if (dirs.isEmpty()) "" else dirs.joinToString("\n") { "Address: $it" } + "\n\n") +
                    "The key is saved in the finds vault."

        // En la pantalla de bloqueo, sin dirección: decirle a quien coja el
        // móvil que aquí hay una clave hallada es ya decir demasiado.
        val publica = Notification.Builder(this, CHANNEL_MATCH)
            .setContentTitle("Hunter Suite")
            .setContentText("Match found — unlock to see it")
            .setSmallIcon(R.drawable.ic_notif)
            .build()

        getSystemService(NotificationManager::class.java).notify(NOTIF_MATCH,
            Notification.Builder(this, CHANNEL_MATCH)
                .setContentTitle("WALLET FOUND ($count total)")
                .setContentText(corto)
                .setStyle(Notification.BigTextStyle().bigText(largo))
                .setVisibility(Notification.VISIBILITY_PRIVATE)
                .setPublicVersion(publica)
                .setSmallIcon(R.drawable.ic_notif)
                .setContentIntent(pi).setAutoCancel(true).build())
    }

    private fun buildFgNotif(title: String, text: String): Notification {
        val pi = PendingIntent.getActivity(this, 0,
            Intent(this, MainActivity::class.java).apply { flags = Intent.FLAG_ACTIVITY_SINGLE_TOP },
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE)
        return Notification.Builder(this, CHANNEL_FG)
            .setContentTitle(title)
            .setContentText(text)
            .setSmallIcon(R.drawable.ic_notif)
            .setContentIntent(pi)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .build()
    }

    /** Última velocidad calculada, en operaciones por segundo. */
    // Para sacar los saltos por segundo de Kangaroo, que sólo da el total.
    private var kangUltOps = 0L
    private var kangUltMs  = System.currentTimeMillis()

    private val WAKE_MS = 10 * 60 * 1000L
    private var ultimaClaveGuardada = ""

    private val statsUpdater = object : Runnable {
        override fun run() {
            val running = HunterEngine.isRunning()
            val loaded  = HunterEngine.isCsvLoaded()
            val wps = HunterEngine.getWps()
            val count = HunterEngine.getCount()
            val elapsed = HunterEngine.getElapsed()
            val found = HunterEngine.getFound()
            val h = elapsed/3600; val m = (elapsed%3600)/60; val s = elapsed%60
            // Decía "w/s" y "seeds" en todos los modos: en el puzzle y en clave
            // directa son claves, no frases.
            val hp = getSharedPreferences("hunter", MODE_PRIVATE)
            val frases = !hp.getBoolean("scan_was_puzzle", false) && hp.getInt("scan_mode", 0) == 0
            val unidad = if (frases) "addr" else "keys"
            fun corto(v: Double) = when {
                v >= 1e9 -> "%.2fG".format(v / 1e9)
                v >= 1e6 -> "%.2fM".format(v / 1e6)
                v >= 1e3 -> "%.1fK".format(v / 1e3)
                else -> "%.0f".format(v)
            }
            val wStr = "${corto(wps)} $unidad/s"
            val cStr = "${corto(count.toDouble())} $unidad"

            // Kangaroo va por su cuenta y no aparece en isRunning(): sin esto
            // la notificación se quedaba con el texto de cuando se creó el
            // servicio, así que un móvil llevaba días buscando y el aviso decía
            // otra cosa. Va primero porque cuando Kangaroo corre es el único
            // motor en marcha.
            val kangOps = try {
                if (HunterEngine.kangarooRunning()) HunterEngine.kangarooOps() else -1L
            } catch (e: Throwable) { -1L }
            // La auditoría Taproot no tenía servicio propio ni wake lock (a diferencia de
            // WeakService para BSGS/Kangaroo del Weak-key audit): con la pantalla apagada y nada
            // reclamándolo, Android podía frenar sus hilos nativos sin avisar, justo lo contrario
            // de lo que promete su propia pantalla ("can take days even with several cores"). Se
            // calcula aquí, una vez, para el wake lock de abajo Y para el apagado por inactividad
            // más abajo — ese apagado tenía el MISMO hueco: paraba el servicio (wake lock incluido)
            // a los tres minutos de "nada corriendo" sin mirar nunca si Taproot seguía trabajando.
            val trCorriendo = try { HunterEngine.taprootCorriendo() } catch (e: Throwable) { false }
            // Wake lock: renovado mientras algo trabaje, suelto cuando no.
            try {
                val activo = running || kangOps >= 0 || trCorriendo
                wakeLock?.let { if (activo) it.acquire(WAKE_MS) else if (it.isHeld) it.release() }
            } catch (e: Throwable) {}
            // Un Kangaroo que este servicio relanzó tras morir la app no tiene
            // pantalla que lea su resultado: si la clave aparece con la app cerrada
            // y luego se mata el proceso, se perdía. Se guarda aquí (el baúl no
            // duplica). Con la app a la vista lo hace la pantalla del puzzle, que
            // además sabe si era un puzzle de prueba.
            if (!AppLock.appVisible() && KangarooDueno.actual != KangarooDueno.WEAK) {
                val clave = try { HunterEngine.kangarooResult() } catch (e: Throwable) { "" }
                if (clave.length == 64 && clave != ultimaClaveGuardada) {
                    // Sólo se da por guardada si de verdad quedó en el baúl: si no, se reintenta
                    // en la próxima vuelta (el motor sigue teniendo la clave).
                    if (MatchVault.guardarClave(this@HunterService, clave, "kangaroo", "PUZZLE kangaroo")) {
                        ultimaClaveGuardada = clave
                        // Ya está a salvo: se para el motor y se apaga la bandera de «estaba corriendo»; si no,
                        // BootReceiver o el reinicio por muerte del proceso volvían a lanzar una búsqueda ya
                        // resuelta. Y se avisa, porque con la app cerrada no lo vería nadie.
                        Thread { try { HunterEngine.kangarooStop() } catch (e: Throwable) {} }.start()
                        try {
                            getSharedPreferences("hunter", android.content.Context.MODE_PRIVATE).edit()
                                .putBoolean("kangaroo_corriendo", false).apply()
                        } catch (e: Throwable) {}
                        try { sendMatchNotif(1, "") } catch (e: Throwable) {}
                    } else android.util.Log.e("HunterService", "could not save the Kangaroo find; will retry")
                }
            }
            if (kangOps >= 0) {
                val dt = (System.currentTimeMillis() - kangUltMs).coerceAtLeast(1L)
                val porSeg = if (kangUltOps > 0) (kangOps - kangUltOps) * 1000.0 / dt else 0.0
                kangUltOps = kangOps; kangUltMs = System.currentTimeMillis()
                val pts = try { HunterEngine.kangarooPoints() } catch (e: Throwable) { 0L }
                val vStr = if (porSeg >= 1e6) "${"%.2f".format(porSeg/1e6)}M jumps/s"
                           else "${"%.0f".format(porSeg)} jumps/s"
                getSystemService(NotificationManager::class.java)
                    .notify(NOTIF_FG, buildFgNotif(
                        "Kangaroo · $vStr",
                        "$pts points · ${"%.0f".format(currentTemp)}°C · ${batteryLevel}%"))
            } else if (running) {
                val title = "Hunter Suite · $wStr · $found matches"
                val text = "$cStr · %02d:%02d:%02d · ${"%.0f".format(currentTemp)}°C · ${batteryLevel}%%".format(h,m,s)
                getSystemService(NotificationManager::class.java)
                    .notify(NOTIF_FG, buildFgNotif(title, text))
            } else if (loaded) {
                getSystemService(NotificationManager::class.java)
                    .notify(NOTIF_FG, buildFgNotif("Hunter Suite idle", "CSV loaded, ready to start"))
            }

            // Detectar nuevo match.
            //
            // El motor pone su contador a CERO en cada arranque, asi que `found`
            // BAJA al empezar otra busqueda. lastFound era una marca de maximo
            // historico que no se reiniciaba nunca, y el efecto es que solo
            // avisaba el PRIMER hallazgo de la vida de la app: en el segundo
            // puzzle, found valia 1 y lastFound tambien, asi que "1 > 1" era
            // falso y no sonaba nada. Con treinta puzzles seguidos, veintinueve
            // en silencio.
            if (found < lastFound) lastFound = found
            if (found > lastFound) {
                lastFound = found
                // Lo que el motor no pudiera entregar al baúl al encontrarlo.
                try { MatchVault.recoger(this@HunterService) } catch (e: Throwable) {}
                val detalles = HunterEngine.getMatches()
                sendMatchNotif(found, detalles)
            }

            // ── GOBERNADOR TERMICO ────────────────────────────────────
            //
            // Aqui y no en la pantalla: un gobernador que solo funcione con
            // MainActivity delante deja de funcionar justo cuando hace falta
            // —pantalla apagada, movil en el bolsillo—. Esto corre mientras
            // corra el servicio.
            if (Termico.evaluar(currentTemp)) avisarDeCalor()

            // ── DIAGNOSTICO ──────────────────────────────────────────
            // Lo que escribe el motor y los errores de la app se guardan aunque
            // nadie tenga abierto el modo debug. Va en segundo plano: escribe
            // en disco y volcarLogcat lanza un proceso cada diez segundos.
            val app = applicationContext
            Diagnostico.enSegundoPlano {
                Diagnostico.drenarMotor(app)
                Diagnostico.volcarLogcat(app)
            }

            // Sin nada trabajando durante tres minutos y con la app cerrada el servicio se va: seguía en
            // primer plano para siempre, con su bucle de 2 s y un proceso logcat cada 10 s.
            if (!running && kangOps < 0 && !trCorriendo) {
                if (idleDesde == 0L) idleDesde = System.currentTimeMillis()
                else if (System.currentTimeMillis() - idleDesde > 180_000L && !AppLock.appVisible()) {
                    try { stopForeground(true) } catch (e: Throwable) {}
                    stopSelf()
                    return
                }
            } else idleDesde = 0L

            // Con la pantalla cerrada nadie más anota por dónde va la auditoría Taproot.
            if (trCorriendo) try { TaprootPunto.guardar(this@HunterService) } catch (e: Throwable) {}

            handler.postDelayed(this, 2000L)
        }
    }
    private var idleDesde = 0L

    /**
     * El escalon termico ha cambiado: decirlo y, si toca, parar.
     *
     * Parar de verdad se hace igual que la pausa por bateria baja, incluido
     * apagar las dos banderas de "estaba corriendo". Sin eso la pausa no sirve
     * de nada: el watchdog de la pantalla principal ve el motor caido, lee las
     * banderas y lo relanza a los dos segundos — y el movil se vuelve a
     * calentar, ahora ademas sin que nadie entienda por que.
     */
    private fun avisarDeCalor() {
        val bruta = HunterEngine.isRunning()
        val kang  = try { HunterEngine.kangarooRunning() } catch (e: Throwable) { false }
        // La auditoría Taproot se añadió después de este freno y se quedó fuera: su propia
        // pantalla avisa de que un rango grande "can take days even with several cores", así que
        // es justo el motor que más tiempo pasa corriendo con la pantalla apagada — y el único
        // freno de emergencia que SÍ la cubría hasta ahora era el de batería baja (battReceiver,
        // más abajo), no el de calor.
        val trAud = try { HunterEngine.taprootCorriendo() } catch (e: Throwable) { false }
        // Sin nada buscando no hay nada que frenar ni nada que contar. El
        // escalon sigue subiendo y bajando por dentro —tiene que hacerlo, o no
        // podria enfriarse—, pero callado: el movil puede estar caliente por
        // otra app, y avisar de que "se para por calor" lo que ya estaba parado
        // solo sirve para pisar la notificacion de reposo con un susto.
        if (!bruta && !kang && !trAud) return
        if (Termico.parado) {
            if (bruta) HunterEngine.stopHunting()
            if (kang)  Thread { try { HunterEngine.kangarooStop() } catch (e: Throwable) {} }.start()
            if (trAud) Thread { try { HunterEngine.taprootDetener() } catch (e: Throwable) {} }.start()
            try {
                getSharedPreferences("hunter", android.content.Context.MODE_PRIVATE).edit()
                    .putBoolean("kangaroo_corriendo", false)
                    .putBoolean("scan_was_running", false).apply()
            } catch (e: Throwable) {}
            getSystemService(NotificationManager::class.java)
                .notify(NOTIF_FG, buildFgNotif(
                    "Paused: too hot",
                    "${"%.0f".format(Termico.tempC)} \u00b0C. " +
                    if (kang) "The Kangaroo work is saved."
                    else if (trAud) "The Taproot audit's progress is kept; resume it from its own screen."
                    else "It will not restart on its own: let it cool down first."))
        } else if (Termico.limitando) {
            getSystemService(NotificationManager::class.java)
                .notify(NOTIF_FG, buildFgNotif(
                    "Slowing down: ${"%.0f".format(Termico.tempC)} \u00b0C",
                    "CPU cut to ${Termico.efectivo()} % so the phone cools off."))
        }
    }
}
