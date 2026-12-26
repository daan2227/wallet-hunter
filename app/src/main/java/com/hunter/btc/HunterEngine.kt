package com.hunter.btc

object HunterEngine {
    init {
        System.loadLibrary("hunter_jni")
        // Motor en Rust (migración incremental): los símbolos JNI ya portados
        // viven aquí, no en libhunter_jni.so. Ver app/src/main/rust/rusthunter.
        System.loadLibrary("rusthunter")
    }

    /** Prueba del canal Rust↔JNI (implementado en librusthunter.so). */
    external fun rustPing(): String

    /**
     * Contexto de la app, para que [alHallar] pueda abrir el baúl. Lo fijan
     * [conectarBaul] la pantalla principal y el servicio: el motor corre en
     * cualquiera de los dos.
     */
    @Volatile private var appCtx: android.content.Context? = null

    fun conectarBaul(ctx: android.content.Context) { appCtx = ctx.applicationContext }

    /** El contexto de la app, si ya se fijó; null si aún no. */
    fun contexto(): android.content.Context? = appCtx

    /**
     * La llama el motor, desde su propio hilo, en cuanto encuentra algo: la
     * clave va cifrada al baúl sin pasar por disco en claro. Antes se escribía
     * en coincidencias.txt y ahí esperaba hasta la siguiente vez que se abría
     * la app.
     *
     * @return false si no se ha podido guardar; el motor la conserva en
     *   memoria y [MatchVault.recoger] la vuelve a intentar.
     */
    @JvmStatic
    fun alHallar(linea: String): Boolean {
        val ctx = appCtx ?: return false
        return MatchVault.guardarHallazgo(ctx, linea)
    }

    /** Un hallazgo que el motor no pudo entregar al baúl, o "" si no queda. */
    external fun popPorGuardar(): String
    /** Devuelve al motor uno que tampoco se pudo guardar ahora. */
    external fun devolverPorGuardar(linea: String)

    external fun loadCsv(path: String)
    external fun setMode(mode: Int)
    external fun setRange(start: String, end: String)
    external fun setTarget(addr: String)
    external fun hasTarget(): Boolean
    external fun startHunting(threads: Int, cpuLimit: Int)
    external fun stopHunting()
    external fun setCpuLimit(v: Int)
    /** Rutas a derivar en modo BIP39: bit0=BIP44 (1...), bit1=BIP84 (bc1q...). */
    external fun setBip39Paths(mask: Int)
    external fun isCsvLoaded(): Boolean
    external fun unloadCsv(): Boolean   // descarga el dataset; false si está ocupado
    external fun isLoading(): Boolean
    external fun isRunning(): Boolean
    /** Parada en curso: los workers aún no han terminado. */
    external fun isStopping(): Boolean
    external fun getLoadStatus(): String
    external fun getWps(): Double
    external fun getCount(): Long
    external fun getFound(): Long
    external fun getElapsed(): Long
    external fun popLog(): String
    external fun getMatches(): String
    external fun wifToAddr(wif: String): String
    /**
     * Importa lo que se pega (WIF comprimida o sin comprimir, o 64 hex) en la red
     * indicada. Devuelve "WIF|direccion|1" (1 si la clave es comprimida) o "".
     */
    external fun importarClave(entrada: String, testnet: Boolean, hexComprimida: Boolean): String
    /** xpub/ypub/zpub (o tpub/upub/vpub) de la cuenta 0 de la frase, para [purpose] 44, 49, 84 o 86. */
    external fun exportarXpub(mnemonic: String, purpose: Int, testnet: Boolean): String
    /** Pool del puzzle: direcciones testigo (hash160 en hex, separados por comas; "" las quita). Motor parado. */
    external fun poolCanarios(h160s: String): Boolean
    /** Los testigos encontrados desde la última llamada: "h160:privhex" separados por comas. */
    external fun poolCanariosHallados(): String
    /** "huella_maestro|xpub" (o tpub) del nodo de una ruta, p. ej. "m/48'/0'/0'/2'" para una multifirma. */
    external fun xpubDeRuta(mnemonic: String, path: String, testnet: Boolean): String
    /** "pub33hex|huella8hex" de una ruta de la frase, para la derivación BIP32 de una PSBT. */
    external fun infoDeRuta(mnemonic: String, path: String, testnet: Boolean): String
    /** Todas las direcciones de un WIF, una por línea: "TIPO direccion". */
    external fun wifDirecciones(wif: String, testnet: Boolean): String
    /**
     * De una clave privada en hexadecimal, su WIF y su dirección: `"WIF|addr"`,
     * o `""` si no vale.
     *
     * Kangaroo devuelve la clave y nada más. Sin esto se guardaba en el baúl con
     * la dirección y el WIF vacíos: la entrada estaba, pero sin nada que la
     * identificara ni nada con lo que gastar, así que parecía que no se había
     * guardado nada.
     */
    external fun datosDeClave(privHex: String): String
    /**
     * Todas las direcciones de una clave privada (64 hex) o pública
     * (02/03 + 64, o 04 + 128): P2PKH comprimida y sin comprimir, P2SH-P2WPKH,
     * bech32 y taproot. Líneas "etiqueta=direccion"; vacío si la entrada no vale.
     */
    external fun direccionesDe(entrada: String): String
    /** De una privada hex (64) a sus dos WIF: "comprimida|sin_comprimir", o "". */
    external fun wifDeHex(privHex: String): String
    /** De un WIF a su privada en hex (64), o "" si no vale. */
    external fun hexDeWif(wif: String): String
    /**
     * Recupera la privada de dos firmas con el MISMO nonce: r común, sus s y
     * los hashes de mensaje z. Devuelve la privada en 64 hex, o "" si no puede.
     */
    external fun recuperarNonce(r: String, s1: String, z1: String,
                                s2: String, z2: String): String
    /** Firma un mensaje (estilo Bitcoin) con una privada hex: firma compacta
     *  recuperable de 65 bytes en hex, o "". */
    external fun firmarMensaje(privHex: String, msg: String): String
    /** Verifica una firma (65 bytes hex) sobre un mensaje: devuelve la dirección
     *  P2PKH que la firmó, o "". */
    external fun verificarMensaje(msg: String, sigHex: String): String
    /** Primeras [n] direcciones de recepción (m/0/i) de un xpub/ypub/zpub.
     *  Líneas "i=direccion", o "" si el extended key no vale. */
    external fun xpubDirecciones(xpub: String, n: Int): String
    /** Claves públicas hijas de un xpub (recepción y cambio), comprimidas, para
     *  auditar un monedero sin esperar a gastos. Líneas "c/i=pubhex", o "". */
    external fun xpubPubkeys(xpub: String, n: Int): String
    /** Privada (64 hex) de una ruta BIP32 concreta desde una frase semilla, o "". */
    external fun deriveRuta(mnemonic: String, path: String): String
    /** Pública comprimida (66 hex) de una privada hex, o "". */
    external fun pubDeHex(privHex: String): String
    // Auditoria Milk Sad (RNG roto de bx; ver milksad.h)
    /** Busca la semilla de 32 bits que genera la entropia [entHex] (16/24/32 bytes) en [ini,fin). "" = arranco. */
    external fun milksadBuscar(entHex: String, ini: Long, fin: Long, hilos: Int): String
    external fun milksadDetener()
    external fun milksadCorriendo(): Boolean
    external fun milksadHechas(): Long
    external fun milksadTotal(): Long
    external fun milksadResultado(): Long

    // ── Escaneo de semilla débil dirigido por dirección (semilla_dirigida.h) ──
    /** Lanza el barrido (no bloquea). [dirs] = direcciones por líneas; [modo] 0 bx, 1 Trust. "" si arrancó. */
    external fun semilladirBuscar(dirs: String, nBytes: Int, modo: Int, depth: Int, ini: Long, fin: Long, hilos: Int): String
    external fun semilladirDetener()
    external fun semilladirCorriendo(): Boolean
    external fun semilladirHechas(): Long
    external fun semilladirTotal(): Long
    /** "" si nada; "seed|purpose|index|frase" si encontró. */
    external fun semilladirResultado(): String

    // Auditoria Trust Wallet 2022 (CVE-2023-31290): mismo MT que Milk Sad, byte = rng()&0xFF. Comparte el
    // estado con las funciones milksad* de arriba (Detener/Corriendo/Hechas/Total/Resultado).
    external fun trustBuscar(entHex: String, ini: Long, fin: Long, hilos: Int): String

    // Auditoria Trust Wallet iOS 2018 (CVE-2024-23660): MINSTD_RAND0 sembrado con la hora. variante 0=A (%0xFF),
    // 1=B (&0xFF). [ini,fin) es una ventana de horas Unix. Comparte el estado con las funciones milksad* de arriba.
    external fun iosBuscar(entHex: String, ini: Long, fin: Long, hilos: Int, variante: Int): String

    // Auditoria de ENTROPIA DEGENERADA (ver entropia_debil.h): modo 0=repetido, 1=secuencial,
    // 2=entero LE, 3=entero BE. Para 0/1 el rango es implicito (0..256); para 2/3 se usa [ini,fin).
    // Estado propio (corre un barrido a la vez, aparte de milksad*).
    external fun entdebilBuscar(entHex: String, modo: Int, ini: Long, fin: Long, hilos: Int): String
    external fun entdebilDetener()
    external fun entdebilCorriendo(): Boolean
    external fun entdebilHechas(): Long
    external fun entdebilTotal(): Long
    external fun entdebilResultado(): Long

    // Auditoria de carteras web hechas con mt_rand() de PHP (ver php_mtrand.h): modo 0=MT19937 (PHP>=7.1),
    // 1=legacy MT_RAND_PHP (<7.1). [ini,fin) es el rango de semillas. Estado propio.
    // patron: 0 = mt_rand()&0xFF (== %256), 1 = mt_rand(0,255), 2 = hex dos mt_rand(0,15) por byte.
    external fun phpmtBuscar(entHex: String, modo: Int, patron: Int, ini: Long, fin: Long, hilos: Int): String
    external fun phpmtDetener()
    external fun phpmtCorriendo(): Boolean
    external fun phpmtHechas(): Long
    external fun phpmtTotal(): Long
    external fun phpmtResultado(): Long

    // Auditoria de claves hechas con java.util.Random (ver java_random.h): LCG de 48 bits de la JDK.
    // modo 0 = nextBytes(byte[]), 1 = nextInt(256) por byte. [ini,fin) = rango de semillas (puede ser
    // de 64 bits, p.ej. una ventana de currentTimeMillis()); el tamano del rango se limita a 2^32. Estado propio.
    external fun javarandBuscar(entHex: String, modo: Int, ini: Long, fin: Long, hilos: Int): String
    external fun javarandDetener()
    external fun javarandCorriendo(): Boolean
    external fun javarandHechas(): Long
    external fun javarandTotal(): Long
    external fun javarandResultado(): Long

    // Auditoria de claves hechas con rand() de glibc tras srand(time) (ver glibc_rand.h): generador
    // TYPE_3 de glibc (NO el de Android). modo 0 = byte bajo (rand()&0xFF), 1 = byte alto (rand()>>23).
    // [ini,fin) = rango de semillas de 32 bits (a menudo una ventana de segundos). Estado propio.
    external fun glibcBuscar(entHex: String, modo: Int, ini: Long, fin: Long, hilos: Int): String
    external fun glibcDetener()
    external fun glibcCorriendo(): Boolean
    external fun glibcHechas(): Long
    external fun glibcTotal(): Long
    external fun glibcResultado(): Long

    // WarpWallet (ver warpwallet.h): clave privada (64 hex) de una frase + sal con el esquema
    // scrypt(2^18) XOR PBKDF2-HMAC-SHA256(2^16). "" si falla (p.ej. sin memoria para scrypt).
    external fun warpwallet(frase: String, sal: String): String

    /**
     * Operaciones de curva sueltas (ver ec_ops.h): "pub", "pub_mul", "pub_tweak", "pub_sum", "tr",
     * "ckd", "priv_sum", "sp_send", "xonly", "schnorr", "schnorr_ok", "ecdsa_ok", "ecdh_x".
     * Hex de entrada y de salida; "" si algo no vale.
     */
    external fun ec(op: String, a: String, b: String): String
    /** Firma un hash de 32 bytes (hex) con una privada hex → DER hex (sin byte
     *  de sighash), para firmar PSBT. */
    external fun firmarHash(privHex: String, hashHex: String): String
    /** BIP38: cifra una privada hex con contraseña → clave "6P…", o "". */
    external fun bip38Cifrar(privHex: String, pass: String, comprimida: Boolean): String
    /** BIP38: descifra una clave "6P…" → "privhex|1" (comp) o "privhex|0", o ""
     *  si la contraseña no es correcta. */
    external fun bip38Descifrar(clave: String, pass: String): String
    /** BIP38 EC-multiplied: código intermedio "passphrase…" desde la contraseña
     *  (lot/seq opcionales; lot<0 = sin ellos). */
    external fun bip38Intermediate(pass: String, lot: Int, seq: Int): String
    /** BIP38 EC-multiplied: de un código intermedio genera una clave cifrada
     *  nueva → "6P…|direccion", sin conocer la contraseña. */
    external fun bip38GenerarCifrada(intermediate: String, comprimida: Boolean): String
    /**
     * Las direcciones principales de la cartera.
     *
     * @param testnet cambia la rama del árbol (coin type 1' en vez de 0') y los
     *   prefijos. Son claves distintas, no la misma dirección repintada.
     */
    external fun deriveWallet(mnemonic: String, testnet: Boolean): String
    /**
     * Direcciones de una rama BIP32 concreta.
     *
     * @param purpose 44, 49, 84 u 86
     * @param change 0 recepción, 1 cambio
     * @param testnet coin type 1' y prefijos de la red de pruebas.
     *
     *   Antes no existía este parámetro, y ahí estaba el fallo: el buscador de
     *   huecos preguntaba al explorador de testnet por direcciones derivadas en
     *   mainnet. Una dirección de mainnet nunca aparece en la cadena de
     *   pruebas, así que la respuesta era siempre "sin usar", el primer hueco
     *   salía siempre en el índice 0, y cada envío reutilizaba la misma
     *   dirección de cambio.
     *
     * @return JSON [{"i":n,"addr":"..."},...]
     */
    external fun deriveAddresses(mnemonic: String, purpose: Int, change: Int,
                                 from: Int, count: Int,
                                 testnet: Boolean): String
    external fun buildAndSignTx(requestJson: String): String
    external fun setBigCores(cores: IntArray, enable: Boolean)
    external fun setBatchSize(size: Int)
    external fun getBatchSize(): Int
    external fun setSequential(seq: Boolean)
    /** El secuencial recorrió el rango entero y el motor se paró solo. */
    external fun rangoCompleto(): Boolean
    external fun getCsvCount(): Long
    external fun getLastKey(): String

    /* ── Kangaroo ─────────────────────────────────────────────────────────
       Logaritmo discreto en un intervalo, O(raíz(n)) en vez de O(n).
       Necesita la CLAVE PÚBLICA del objetivo, no la dirección: de una
       dirección no se puede volver atrás. PubKeyFinder averigua si existe.

       Verificado en tools/ec-harness/kang.cpp contra logaritmos conocidos. */

    /**
     * @param pubHex clave pública comprimida, 66 caracteres
     * @param iniHex inicio del rango, hex (se alinea a la derecha)
     * @param finHex fin del rango
     * @return false si la clave pública no es válida o ya hay una búsqueda
     */
    /**
     * @param rutaEstado fichero donde guardar y de donde recuperar el trabajo.
     *   Lo que se conserva es la tabla de puntos distinguidos, que es DONDE
     *   está el progreso: los canguros se vuelven a soltar y eso cuesta nada.
     *   La cabecera lleva la clave pública y el rango, así que un fichero de
     *   otro puzzle se ignora en vez de mezclarse.
     */
    /**
     * @param topeTablaBits techo del tamaño de la tabla de distinguidos, en
     *   potencias de dos. Sale de la RAM del aparato — ver [topeTablaBits] —
     *   porque la tabla es lo único que crece sin parar y lo que decide cuánto
     *   puede durar una búsqueda antes de atascarse. El motor coge el menor
     *   entre esto y lo que pida el tamaño del rango: para un puzzle pequeño no
     *   tiene sentido reservar cientos de megas.
     */
    // rutaMansos: tabla COMPARTIDA de mansos para auditar muchas claves del mismo rango (Weak).
    // "" la desactiva (puzzle / resume normal). Ver dp_save_mansos/dp_load_mansos en kangaroo.h.
    external fun kangarooStart(pubHex: String, iniHex: String, finHex: String,
                               hilos: Int, canguresPorHilo: Int,
                               rutaEstado: String, topeTablaBits: Int, rutaMansos: String = ""): Boolean

    // MULTIOBJETIVO (auditoría Weak): varias pubkeys del MISMO rango en una pasada contra un rebaño de
    // mansos compartido. pubsHex = pubkeys de 66 hex separadas por '\n' (hasta 64). Devuelve "" si arrancó,
    // o un motivo. Comparte parada/estado con kangarooStop / kangarooRunning / kangarooOps. Ver kangaroo.h.
    external fun kangarooMultiStart(pubsHex: String, iniHex: String, finHex: String,
                                    hilos: Int, canguresPorHilo: Int, topeTablaBits: Int, rutaMansos: String): String
    // Por cada objetivo resuelto, una línea "pubhex\tprivhex".
    external fun kangarooMultiResult(): String
    external fun kangarooStop()


    /**
     * Cuántos puntos caben ANTES de que el motor deje de guardar.
     *
     * No es la capacidad: dp_insert para de guardar al 90 % para no dar vueltas
     * eternamente buscando hueco. Pasado ese punto la búsqueda sigue corriendo y
     * gastando batería, pero ya no acumula nada nuevo — o sea que deja de
     * avanzar sin que nada lo diga. Por eso hay que poder enseñarlo.
     */
    external fun kangarooTope(): Long
    /**
     * Prueba de rendimiento del motor en este móvil: multiplicación de cuerpo
     * en C frente a ensamblador ARM64, y saltos por segundo de Kangaroo en un
     * hilo. Tarda unos cuatro segundos; llamar fuera del hilo principal.
     */
    /**
     * Prueba de la GPU con Vulkan: multiplicaciones de cuerpo por segundo,
     * comprobadas antes contra la CPU. Fuera del hilo principal.
     */
    /**
     * La GPU de este móvil, sin medir: "nombre|fabricante|vulkan|driver|MB|hilos
     * por grupo", o "" si no hay Vulkan.
     */
    external fun gpuInfo(): String
    /** Minero: prueba [cuantos] nonces desde [desde] sobre una cabecera de 80 bytes con [objetivo] (32 bytes,
     *  big-endian). [salida] = {nonce que cumple o -1, ceros del mejor hash, nonce del mejor}. Devuelve los hashes. */
    external fun minar(cabecera: ByteArray, desde: Int, cuantos: Int, objetivo: ByteArray, salida: LongArray): Long
    /** ¿El minero usa las instrucciones SHA-256 del procesador? */
    external fun minarConHw(): Boolean
    /** Minero en la GPU (Vulkan): abrir ("" si va bien, o el motivo), su nombre, una tanda como minar() (−1 si
     *  falla, y entonces queda cerrada) y cerrar. */
    external fun gpuMinarAbrir(): String
    external fun gpuMinarNombre(): String
    external fun gpuMinar(cabecera: ByteArray, desde: Int, cuantos: Int, objetivo: ByteArray, salida: LongArray): Long
    external fun gpuMinarCerrar()
    /** Usar la GPU como trabajador más de Kangaroo, en la próxima búsqueda. */
    external fun setUsarGpu(v: Boolean)
    /** Qué hace la GPU: off, starting, running on X, error: … */
    external fun gpuEstado(): String
    /** Saltos hechos por la GPU en esta búsqueda (ya van en el total). */
    external fun gpuSaltos(): Long
    /** Kangaroo en la GPU, medido con varios repartos. Unos 15 s; motor parado. */

    /**
     * El techo de tabla que aguanta este aparato, en potencias de dos.
     *
     * Cada hueco son 56 bytes — `sizeof(DP)` en kangaroo.h, donde hay un
     * `static_assert` que salta si cambia para que nadie tenga que acordarse de
     * venir aquí —, así que 2^22 son 235 MB. Se reserva como mucho el
     * 4 % de la RAM total: en un móvil de 8 GB eso da el tope de 2^22, y en uno
     * de 3 GB baja solo a 2^21. El 4 % es un juicio, no una medida: por encima
     * empieza a ser probable que Android mate la app por memoria, y una app
     * muerta pierde mucho más que una tabla pequeña.
     */
    fun topeTablaBits(ctx: android.content.Context): Int {
        val ram = try {
            val am = ctx.getSystemService(android.content.Context.ACTIVITY_SERVICE)
                     as android.app.ActivityManager
            val mi = android.app.ActivityManager.MemoryInfo()
            am.getMemoryInfo(mi)
            mi.totalMem
        } catch (e: Throwable) { 3L * 1024 * 1024 * 1024 }
        val presupuesto = ram / 25          // 4 %
        var t = 14
        while (t < 22 && (1L shl (t + 1)) * 56L <= presupuesto) t++
        return t
    }
    /** Operaciones de grupo hechas: es lo que se compara con raíz(W). */
    external fun kangarooOps(): Long
    external fun kangarooRunning(): Boolean

    // Generador de direcciones vanity (P2PKH): corre en el motor nativo del
    // escáner (curva por lotes + endomorfismo + hash160x4). start recibe el
    // prefijo DESPUÉS del "1" y cuántos hilos; result devuelve "privHex|addr".
    external fun vanityStart(prefix: String, threads: Int, mode: Int)   // 0=P2PKH,1=P2SH,2=bech32
    external fun vanityStop()
    external fun vanityCount(): Long
    external fun vanityResult(): String

    // BSGS: resuelve P = k·G con k en un rango [ini, fin] PEQUEÑO y conocido, de
    // forma determinista. ini/fin en hex. capBits acota la tabla (m ≤ 2^capBits).
    // result: "" corriendo; privHex hallado; "NOT_FOUND"/"RANGE_TOO_BIG"/"ERROR".
    external fun bsgsStart(pub: String, ini: String, fin: String, capBits: Int)
    external fun bsgsStop()
    external fun bsgsCount(): Long
    external fun bsgsResult(): String

    // BSGS multi-objetivo: una tabla baby compartida para varias pubkeys del
    // mismo rango (auditar una lista de golpe). pubs = pubkeys hex, una por línea.
    // bsgsMultiInfo: primera línea "<status>\t<hechas>\t<total>\t<giant>", luego
    // líneas "pubhex|privhex" por cada hallazgo. status: running/done/range_too_big/error.
    external fun bsgsMultiStart(pubs: String, ini: String, fin: String, capBits: Int, estados: String)
    external fun bsgsMultiStop()
    external fun bsgsMultiInfo(): String
    /**
     * ¿Ha aparecido ya el objetivo único?
     *
     * En modo puzzle hay UNA dirección que buscar, así que encontrarla es el
     * final del trabajo y el motor se para solo. Esto distingue esa parada de
     * una inesperada, que es lo que el watchdog necesita saber para no volver a
     * lanzar una búsqueda ya terminada.
     */
    external fun objetivoHallado(): Boolean
    /** Clave privada en hex de 64 caracteres, o "" si todavía no está. */
    external fun kangarooResult(): String
    /** Guarda el trabajo ahora mismo. Android puede matar la app sin avisar. */
    external fun kangarooSave(): Boolean
    /** Puntos distinguidos acumulados: el trabajo que sobrevive a un reinicio. */
    external fun kangarooPoints(): Long
    /** Cambia el límite de CPU con la búsqueda en marcha, sin reiniciarla. */
    external fun kangarooSetCpu(pct: Int)

    /** La clave pública con la que se arrancó, en hex. "" si no hay búsqueda. */
    external fun kangarooPub(): String

    // ── Auditoría Taproot (fuerza bruta con el tweak de BIP341; ver taproot_audit.h) ────────────
    //
    // Aparte del resto del motor a propósito: no comparte estado con el Scanner ni con Kangaroo,
    // así que las dos cosas pueden correr a la vez sin pisarse.

    /** Carga la lista de direcciones/claves propias desde un fichero: una por línea (bc1p… o
     *  64 caracteres hex). Asíncrono: mirar [taprootCargando] y [taprootEstadoCarga]. */
    external fun taprootCargarObjetivos(path: String)
    external fun taprootCargando(): Boolean
    /** El resultado de la última carga, en inglés para enseñarlo tal cual. */
    external fun taprootEstadoCarga(): String
    /** Cuántas direcciones distintas quedaron cargadas. */
    external fun taprootObjetivos(): Long

    /**
     * Arranca el barrido de [startHex] (64 hex, 32 bytes) a [startHex] + [anchoDecimal] - 1.
     * @param anchoDecimal el ancho del rango en decimal (hasta 2^40 = 1099511627776), como texto
     *   porque no cabe en un Int.
     * @return "" si arrancó, o el motivo por el que no.
     */
    external fun taprootIniciar(startHex: String, anchoDecimal: String, hilos: Int): String
    external fun taprootDetener()
    external fun taprootCorriendo(): Boolean
    /** Candidatas ya probadas en este barrido. */
    external fun taprootHechas(): Long
    /** Por dónde reanudar sin saltarse nada: todo lo anterior está probado. Con el motor en marcha es una
     *  cota que sólo sube; ya parado es el punto final. Las "hechas" no sirven: no son un prefijo. */
    external fun taprootSeguro(): Long
    /** El ancho del rango en curso (0 si no hay ninguno). */
    external fun taprootAncho(): Long
    /** Antes de [taprootIniciar]: por dónde seguir (candidatas ya probadas de una vez anterior con el
     *  mismo inicio y ancho), o 0 para empezar de cero. De un solo uso: el motor lo deja a 0 en cuanto
     *  arranca, así que una vez gastado, la siguiente vez que se llame a Start sin pedirlo, empieza
     *  desde el principio otra vez. */
    external fun taprootFijarReanudo(desde: Long)

    /**
     * La llama el motor cuando el barrido termina, se haya o no cerrado la pantalla: el hilo que lo
     * reparte entre los núcleos sigue vivo aunque la Activity ya no exista.
     * @param completo true si agotó el rango entero; false si se pidió Stop antes de llegar al final.
     */
    @JvmStatic
    fun taprootTerminado(completo: Boolean) {
        val ctx = appCtx ?: return
        // El punto final queda en disco aunque la pantalla ya no exista.
        try { TaprootPunto.guardar(ctx, forzar = true) } catch (e: Throwable) {}
        try { Avisos.taprootTerminado(ctx, completo) } catch (e: Throwable) {}
    }

}
