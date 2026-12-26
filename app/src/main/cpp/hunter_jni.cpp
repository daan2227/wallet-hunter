#include <sys/mman.h>
#include <sys/stat.h>
#include <fcntl.h>
#include <unistd.h>
#include <jni.h>
#include <android/log.h>
#include <sched.h>
#include <sys/syscall.h>
#include <string>
#include <map>
#include <atomic>
#include <mutex>
#include <deque>
#include <vector>
#include <ctime>
#include <thread>
#include <memory>
#include <chrono>
#include <sstream>
#include <iomanip>
#include <cstring>
#include <cstdint>
#include <cstdlib>
#include <cstdio>
#include <cmath>
#include <cctype>
#include <pthread.h>
#include <secp256k1.h>
#include <secp256k1_extrakeys.h>
#include <secp256k1_schnorrsig.h>
#include <secp256k1_recovery.h>
#include <openssl/aes.h>
#include <openssl/rand.h>
#include <openssl/sha.h>
#include <openssl/hmac.h>
#include <openssl/evp.h>
#include <openssl/bn.h>
#include <openssl/ripemd.h>
#include "jac_batch.h"
#include "ec_ops.h"
/* Las auditorías javarand/glibc/entdebil/phpmt/warpwallet y el grupo milksad/trust/ios se
   migraron a Rust (librusthunter.so): ver app/src/main/rust/rusthunter/src/. Sus símbolos JNI
   viven ahora sólo allí. milksad.h se conserva porque semilla_dirigida.h lo usa. */
#include "milksad.h"   /* auditoría del RNG roto de bx (Milk Sad) */
#include "semilla_dirigida.h"   /* escaneo de semilla débil dirigido por dirección */
#include "kangaroo.h"
#include "fe_arm64.h"
#include "gpu/gpu_kangaroo.h"
#include "gpu/kangaroo_spv.h"
#include "coincidencias.h"
#include "bloom.h"

#include "sha256_ripemd160.h"
#include "sha512.h"
#include "escaner_raw.h"
#include "indice9.h"

#define TAG "HunterJNI"
#define LOGI(...) __android_log_print(ANDROID_LOG_INFO,  TAG, __VA_ARGS__)
#define LOGE(...) __android_log_print(ANDROID_LOG_ERROR, TAG, __VA_ARGS__)

#include <signal.h>

static void crash_handler(int sig) {
    LOGE("NATIVE CRASH: signal %d", sig);
    FILE *f = fopen("/data/data/com.hunter.btc/files/crash_log.txt", "a");
    if (f) { fprintf(f, "\nNATIVE CRASH: signal %d\n", sig); fclose(f); }
    signal(sig, SIG_DFL);
    raise(sig);
}
static void install_crash_handlers() {
    signal(SIGSEGV, crash_handler);
    signal(SIGBUS,  crash_handler);
    signal(SIGABRT, crash_handler);
    signal(SIGFPE,  crash_handler);
    signal(SIGILL,  crash_handler);
}

#define MAX_THREADS  16
#define LOCAL_BATCH   128
#define MAX_CSV_ROWS  120000000ULL
#define HASH160_BYTES 20
#define PRIVKEY_BYTES 32
#define MAX_LINE      256
#define MAX_ADDR      64
#include "addr_encode.h"   /* b58enc, h160_to_addr, bech32, p2sh, p2tr */
#include "wif_direcciones.h"   /* wif_decode y todas las direcciones de un WIF */
#include "taproot_audit.h"  /* auditoría de Taproot propias: fuerza bruta con el tweak de BIP341 */
#include "frase_semilla.h"   /* semilla_de_frase: palabras o palabras|passphrase */
#include "addr_decode.h"   /* destino -> scriptPubKey, estricto */
#include "ruta_bip32.h"    /* ruta BIP32 estricta */
#include <openssl/crypto.h> /* OPENSSL_cleanse */

/* Limpian al salir del ámbito —también con return o continue— un secreto que vive en la pila o en un std::string. */
template<class T> struct LimpiaT { T *p; ~LimpiaT(){ OPENSSL_cleanse((void*)p, sizeof(T)); } };
struct LimpiaCadena { std::string *s; ~LimpiaCadena(){ if(!s->empty()) OPENSSL_cleanse(&(*s)[0], s->size()); } };
#include "vanity.h"        /* generador de direcciones vanity (motor del escaner) */
#include "bsgs.h"          /* baby-step/giant-step para rangos pequenos */
#define N_PATHS       9

/* ---------------------------------------------------------------------------
 * Lo único del antiguo motor que todavía usan los escáneres en C++ (Kangaroo):
 * el límite de CPU y la afinidad a núcleos. El motor completo vive ahora en Rust
 * (librusthunter). setCpuLimit/setBigCores son funciones JNI de Rust, así que este
 * g_cpu_limit se queda en su valor por defecto hasta que Kangaroo se migre también
 * (Kangaroo ajusta su propio límite en vivo con kangarooSetCpu).
 * --------------------------------------------------------------------------- */
static std::atomic<int> g_cpu_limit(100);
static int  g_big_cores[8] = {4,5,6,7,-1,-1,-1,-1};
static int  g_n_big_cores  = 4;
static bool g_use_affinity = false;
static void set_thread_affinity(int thread_idx){
    if(!g_use_affinity) return;
    cpu_set_t cpuset; CPU_ZERO(&cpuset);
    int core = g_big_cores[thread_idx % g_n_big_cores];
    if(core >= 0) CPU_SET(core, &cpuset);
    sched_setaffinity(0, sizeof(cpu_set_t), &cpuset);
}

extern "C" {


/* Se llama al cargar la libreria, desde el hilo de System.loadLibrary y con el
   cargador de clases de la app: es el unico momento en que FindClass encuentra





























/* Todas las direcciones de un WIF (P2PKH y, si es comprimida, P2WPKH, P2SH-P2WPKH

/* Importa lo que se pega: WIF comprimida o sin comprimir, o 64 hex. Devuelve




/* De una clave privada en hexadecimal, su WIF y su direccion.







/* Parse simple JSON string field */
/*
 * Posición del valor de una clave, buscándola SÓLO en el nivel superior.
 *
 * json_str/json_int hacían un find() de "clave": sobre toda la cadena, así que
 * encontraban la primera aparición estuviera donde estuviera. La petición de
 * firma lleva "utxos":[{...,"amount":N}] ANTES que el "amount" de nivel
 * superior — org.json conserva el orden de inserción y Kotlin pone los utxos
 * primero—, de modo que json_int(req,"amount") devolvía el valor del PRIMER
 * UTXO en lugar del importe a enviar. Cada envío intentaba mandar la entrada
 * entera, el cambio salía negativo y la transacción nunca era válida.
 *
 * De paso tolera espacios tras los dos puntos: antes "clave": con un espacio no
 * se encontraba, lo que ataba el formato exacto del emisor.
 */
static size_t json_find_key(const std::string &j,const char *key){
    const std::string k=std::string("\"")+key+"\"";
    int depth=0; bool instr=false;
    for(size_t i=0;i<j.size();i++){
        char c=j[i];
        if(instr){
            if(c=='\\'){ i++; continue; }
            if(c=='"') instr=false;
            continue;
        }
        if(c=='"'){
            if(depth==1 && j.compare(i,k.size(),k)==0){
                size_t p=i+k.size();
                while(p<j.size()&&(j[p]==' '||j[p]=='\t')) p++;
                if(p<j.size()&&j[p]==':'){
                    p++;
                    while(p<j.size()&&(j[p]==' '||j[p]=='\t')) p++;
                    return p;
                }
            }
            instr=true; continue;
        }
        if(c=='{'||c=='[') depth++;
        else if(c=='}'||c==']') depth--;
    }
    return std::string::npos;
}

static std::string json_str(const std::string &j,const char *key){
    size_t p=json_find_key(j,key);
    if(p==std::string::npos||p>=j.size()||j[p]!='"') return "";
    p++;
    std::string out;
    while(p<j.size()&&j[p]!='"'){
        if(j[p]=='\\'&&p+1<j.size()){ out+=j[p+1]; p+=2; }
        else out+=j[p++];
    }
    return out;
}
static int64_t json_int(const std::string &j,const char *key){
    size_t p=json_find_key(j,key);
    if(p==std::string::npos) return 0;
    return (int64_t)strtoll(j.c_str()+p,nullptr,10);
}

/* Destino del envío: ver addr_decode.h (estricto, con checksum). Antes
   decodificaba base58 sin checksum y bech32 sin polymod. */


/* nSequence de las entradas.
 *
 * Iba a 0xFFFFFFFF, que es el valor "final" y desactiva Replace-By-Fee: si
 * mandabas con una comisión baja y la transacción se quedaba atascada, no había
 * forma de subirla, sólo esperar. Con 0xFFFFFFFD la transacción se señala como
 * reemplazable (BIP125) y además deja activo nLockTime, que 0xFFFFFFFE sí
 * permitiría pero 0xFFFFFFFF no.
 *
 * Tiene que ser el MISMO valor en el preimagen de firma y en la transacción
 * serializada; si divergen, la firma no vale.
 */












/* ===================== KANGAROO ===================== */
/*
 * Verificado en tools/ec-harness/kang.cpp: resuelve logaritmos discretos de los
 * que ya se sabe la respuesta, en intervalos de 20 a 36 bits, con una tanda de
 * 30 claves al azar y con cuatro hilos sobre la misma tabla.
 */
static KangarooCtx g_kg;
static bool        g_kg_vivo=false;
/* Lo que hace falta para volver a guardar sin que Kotlin lo repita. */
static char        g_kg_ruta[1024]={0};
static char        g_kg_ruta_mansos[1024]={0};   /* tabla compartida de mansos (auditoría Weak) */
static std::vector<std::string> g_kg_multi_pub_hex;  /* pub hex por índice de objetivo (multiobjetivo) */
static uint8_t     g_kg_pub[33], g_kg_ini[32], g_kg_fin[32];
static int         g_kg_dbits=0;
/* Operaciones de sesiones anteriores, para que el contador no se reinicie. */
static uint64_t    g_kg_ops_previas=0;
static std::vector<pthread_t> g_kg_hilos;
static std::mutex  g_kg_mtx;

struct KgArg { int n_kang; uint64_t semilla; int idx; };
static std::vector<KgArg> g_kg_args;

static void *kg_thread(void *p){
    KgArg *a=(KgArg*)p;
    /* Clavar a los núcleos rápidos igual que el escáner. set_thread_affinity solo
       actúa si la app activó la afinidad (Hardware.aplicarAfinidad: lo hace solo
       cuando los hilos CABEN en los núcleos rápidos; si no, es un no-op y manda el
       planificador). Antes el kangaroo no lo llamaba y se quedaba suelto aunque el
       escáner sí se clavara: en una búsqueda larga, los núcleos lentos frenan y
       calientan, y el calor tira del reloj de los rápidos hacia abajo. */
    set_thread_affinity(a->idx);
    kg_run(&g_kg,a->n_kang,a->semilla);
    return NULL;
}

/* ---------- La GPU como un trabajador mas ----------
 *
 * Si el usuario la activa, un hilo mas prepara la GPU (Vulkan) y la hace
 * saltar sobre la MISMA tabla que los hilos de CPU: ver gpu/gpu_kangaroo.h.
 * Se prepara dentro del hilo porque soltar los 65.536 canguros de la GPU son
 * otras tantas multiplicaciones escalares, un par de segundos en un movil, y
 * kangarooStart no debe tardar eso. */
static std::atomic<int> g_usar_gpu(0);
static pthread_t   g_gpu_hilo;
static bool        g_gpu_hilo_vivo=false;
static std::mutex  g_gpu_estado_mtx;
static std::string g_gpu_estado="";
static std::atomic<long long> g_gpu_saltos(0);

static void gpu_estado(const std::string &e){
    std::lock_guard<std::mutex> lk(g_gpu_estado_mtx); g_gpu_estado=e;
}
static void *gpu_thread(void *){
    g_gpu_saltos.store(0);
    gpu_estado("starting");
    std::string err;
    GpuKg *g=gpu_kg_crear(&g_kg,KANGAROO_SPV,sizeof(KANGAROO_SPV),1024,64,kg_semilla(0x6770),err);
    if(!g){ gpu_estado(err=="stopped before starting" ? "stopped (the search ended before the GPU started)"
                                                         : "error: "+err); return NULL; }
    gpu_estado("running on "+g->nombre);
    /* Tandas de ~60 ms: Android corta el trabajo de GPU que tarda segundos, y
       asi parar responde enseguida. El freno de CPU del usuario vale tambien
       para la GPU (duerme en proporcion). */
    uint32_t pasos=4;
    while(!g_kg.parar.load() && !g_kg.encontrado.load()){
        double seg=gpu_kg_tanda(g,&g_kg,pasos);
        g_gpu_saltos.store(g->saltos);
        if(seg<0.03 && pasos<4096) pasos*=2;
        else if(seg>0.12 && pasos>1) pasos/=2;
        int cpu=g_kg.cpu_limite.load();
        if(cpu>0 && cpu<100){
            double dormir=seg*(100.0-cpu)/cpu;
            if(dormir>0.0005) std::this_thread::sleep_for(std::chrono::microseconds((long long)(dormir*1e6)));
        }
    }
    gpu_kg_destruir(g);
    gpu_estado("stopped");
    return NULL;
}

static int hex2bin(const char *h,uint8_t *out,int max){
    int n=0;
    while(h[0]&&h[1]&&n<max){
        auto v=[](char c)->int{
            if(c>='0'&&c<='9')return c-'0';
            if(c>='a'&&c<='f')return c-'a'+10;
            if(c>='A'&&c<='F')return c-'A'+10;
            return -1; };
        int hi=v(h[0]),lo=v(h[1]);
        if(hi<0||lo<0) return -1;
        out[n++]=(uint8_t)((hi<<4)|lo); h+=2;
    }
    return (*h)?-1:n;
}

extern "C" JNIEXPORT jboolean JNICALL
Java_com_hunter_btc_HunterEngine_kangarooStart(
        JNIEnv *env, jobject, jstring jpub, jstring jini, jstring jfin,
        jint hilos, jint por_hilo, jstring jruta, jint tope_tabla_bits, jstring jmansos){
    std::lock_guard<std::mutex> lk(g_kg_mtx);
    if(g_kg_vivo) return JNI_FALSE;

    const char *cp=jpub?env->GetStringUTFChars(jpub,0):nullptr;
    const char *ci=jini?env->GetStringUTFChars(jini,0):nullptr;
    const char *cf=jfin?env->GetStringUTFChars(jfin,0):nullptr;
    if(!cp||!ci||!cf){
        if(cp) env->ReleaseStringUTFChars(jpub,cp);
        if(ci) env->ReleaseStringUTFChars(jini,ci);
        if(cf) env->ReleaseStringUTFChars(jfin,cf);
        return JNI_FALSE;
    }
    uint8_t pub[33],ini[32],fin[32];
    memset(ini,0,32); memset(fin,0,32);
    int okp=(hex2bin(cp,pub,33)==33);
    bool oki=kg_hex_a_be32(ci,ini)!=0, okf=kg_hex_a_be32(cf,fin)!=0;
    env->ReleaseStringUTFChars(jpub,cp);
    env->ReleaseStringUTFChars(jini,ci);
    env->ReleaseStringUTFChars(jfin,cf);
    if(!okp||!oki||!okf) return JNI_FALSE;

    /* Tamanos: los distinguidos se eligen para que la tabla no se llene. Con
       2^d puntos por distinguido y ~2^(bits/2+1) operaciones totales, guardar
       del orden de 2^(bits/2+1-d) entradas. d = bits/4 + 4 deja la tabla en
       unos pocos MB hasta bits=80. */
    int bits=0;
    for(int i=0;i<32;i++){
        int idx=i; uint8_t v=fin[idx];
        if(v){ bits=(31-idx)*8; for(int b=7;b>=0;b--) if(v&(1<<b)){ bits+=b+1; break; } break; }
    }
    if(bits<8) return JNI_FALSE;
    /* Lo que cuenta para el coste es el ANCHO del rango, no lo alto que este:
       un trozo de 2^47 claves del #50, o uno pequeno del #135, se trataban
       como el rango entero (50 o 135 bits), con un umbral de distinguidos y
       una tabla de ese tamano. En un puzzle el ancho es 2^(N-1): con el +1 sale
       N, lo mismo que antes, asi que los puzzles enteros no cambian. */
    {
        sc_t a,b,w; sc_from_be32(a,ini); sc_from_be32(b,fin);
        if(!sc_sub(w,b,a)) return JNI_FALSE;          /* From > To */
        int bw=sc_bits(w)+1;
        if(bw<bits) bits=bw<8?8:bw;
    }
    /* Cada cuantas operaciones se apunta un punto distinguido.
     *
     * bits/4+4 es la proporcion sensata, pero con rangos enormes se dispara: en
     * el puzzle #140 (139 bits) daba 38, o sea un punto cada 2^38 operaciones —
     * a 6 M/s, uno cada DOCE HORAS Y MEDIA. Durante ese rato el contador de
     * puntos se queda en cero y el fichero de guardado esta vacio, asi que
     * cerrar la app tiraba todo el trabajo de la sesion.
     *
     * Con el tope en 28 sale uno cada 45 segundos y la tabla de 2^20 tarda
     * un ano y medio en llenarse. Bajar el umbral no hace la busqueda peor:
     * guardar mas puntos solo mejora la deteccion de colisiones, lo unico que
     * cuesta es memoria. */
    int dbits=bits/4+4;
    /* Y con muchos canguros, bits/4+4 es DEMASIADO en rangos medianos.
     *
     * Cada canguro lleva siempre un tramo sin apuntar: el que ha andado desde
     * su ultimo distinguido, de media 2^dbits saltos. Con N canguros eso son
     * unas N*2^dbits operaciones que la tabla todavia no ve, y la colision no
     * se detecta hasta que alguno llega a su siguiente distinguido. Con los
     * 7 hilos x 2048 canguros de la app (N ~ 2^14) y el #61 (dbits 19):
     * 2^14 * 2^19 = 2^33 operaciones "en vuelo", SIETE veces raiz(W). Se vio:
     * el #60 costo 2,5 raices de W, y el #61 iba por 1,8 veces lo esperado
     * sin encontrarla. El banco de pruebas medía 1,4 porque usa pocos canguros.
     *
     * Se limita para que N*2^dbits no pase de raiz(W)/16 con N = 2^14. N es
     * fijo y no el de cuantos hilos se lancen, para que una tabla guardada
     * siga siendo la misma aunque cambie el numero de hilos. Solo
     * cambia algo por debajo de ~88 bits; los puzzles grandes (#135...) siguen
     * con el tope de 28. */
    { int lim=bits/2-4-14; if(dbits>lim) dbits=lim; }
    if(dbits<6) dbits=6; if(dbits>28) dbits=28;
    /* Se esperan del orden de 2*raiz(W)/2^dbits distinguidos hasta dar con la
       clave. La tabla se dimensiona con holgura por encima de eso: si se llena,
       se dejan de guardar y la busqueda se degrada sin avisar. Antes salia
       apenas 1,4 veces lo esperado, que es demasiado justo. */
    /* Cuantos huecos tiene la tabla.
     *
     * El techo estaba fijo en 2^20 —un millon de puntos, 59 MB— y ese es el
     * limite de verdad de una busqueda larga, mucho antes que ningun otro: al
     * 90 % lleno dp_insert deja de guardar, y a partir de ahi la busqueda sigue
     * corriendo, gastando bateria y ensenando sus megasaltos por segundo, pero
     * ya no acumula nada nuevo. O sea que deja de avanzar sin avisar.
     *
     * En el puzzle #140 se llena en 229 dias con un movil.
     *
     * Ahora el techo lo pone quien llama, sacado de la RAM del aparato (ver
     * HunterEngine.topeTablaBits). En un movil de 8 GB son 2^22, que cuadruplica
     * el margen. Se sigue cogiendo el MENOR entre eso y lo que pida el rango:
     * para un puzzle de 40 bits reservar 235 MB seria tirar memoria. */
    if(tope_tabla_bits<14) tope_tabla_bits=14;
    if(tope_tabla_bits>24) tope_tabla_bits=24;
    /* Huecos para 4*raiz(W)/2^dbits puntos: al 90 % de lleno aguanta una
       busqueda de ~3,6 raices de W, y la media son 1,4. Con +4 (16 veces)
       el #50 reservaba 3,7 millones de huecos —unos 200 MB— para los ~250.000
       puntos que necesita. */
    int tbits=bits/2+2-dbits;
    if(tbits<14) tbits=14;
    if(tbits>tope_tabla_bits){
        /* La tabla no da para tantos puntos: subir dbits hasta que quepan,
           antes que dejar que se llene. */
        tbits=tope_tabla_bits;
        int minimo=bits/2+2-tope_tabla_bits;
        if(dbits<minimo) dbits=minimo>28?28:minimo;
    }

    if(!kg_setup(&g_kg,pub,ini,fin,dbits,tbits)) return JNI_FALSE;

    /* Recuperar el trabajo de sesiones anteriores, si lo hay y es del mismo
       puzzle. La cabecera del fichero lo comprueba. */
    memset(g_kg_ruta,0,sizeof(g_kg_ruta));
    if(jruta){
        const char *cr=env->GetStringUTFChars(jruta,0);
        /* Si en esa ruta hay la tabla de otro rango, ésta va aparte: ver kg_ruta_rango. */
        if(cr){ kg_ruta_rango(cr,pub,ini,fin,g_kg_ruta,sizeof(g_kg_ruta));
                env->ReleaseStringUTFChars(jruta,cr); }
    }
    memcpy(g_kg_pub,pub,33); memcpy(g_kg_ini,ini,32); memcpy(g_kg_fin,fin,32);
    g_kg_dbits=dbits; g_kg_ops_previas=0;
    if(g_kg_ruta[0]){
        uint64_t ops_ant=0;
        uint64_t n=dp_load(&g_kg.tabla,g_kg_ruta,pub,ini,fin,dbits,&ops_ant);
        if(n) g_kg_ops_previas=ops_ant;
    }
    /* Tabla COMPARTIDA de mansos (Weak): se reusa entre todas las claves del mismo
       rango. Va aparte de la tabla normal (que aquí está vacía). */
    memset(g_kg_ruta_mansos,0,sizeof(g_kg_ruta_mansos));
    if(jmansos){
        const char *cm=env->GetStringUTFChars(jmansos,0);
        if(cm){ if(cm[0]) snprintf(g_kg_ruta_mansos,sizeof(g_kg_ruta_mansos),"%s",cm);
                env->ReleaseStringUTFChars(jmansos,cm); }
    }
    if(g_kg_ruta_mansos[0]) dp_load_mansos(&g_kg.tabla,g_kg_ruta_mansos,ini,fin,dbits);

    /* La potencia y el tamano de lote los elige el usuario y hasta ahora
       Kangaroo los ignoraba: los hilos iban fijos y el lote a 512. */
    g_kg.cpu_limite.store(g_cpu_limit.load());
    if(hilos<1) hilos=1; if(hilos>16) hilos=16;
    if(por_hilo<16) por_hilo=16; if(por_hilo>4096) por_hilo=4096;
    g_kg_args.assign(hilos,KgArg{});
    g_kg_hilos.assign(hilos,pthread_t{});
    for(int i=0;i<hilos;i++){
        g_kg_args[i].n_kang=por_hilo; g_kg_args[i].idx=i;
        /* Entropia de verdad por hilo. Con la version anterior —el numero de
           hilo revuelto con time(NULL), que va en segundos— dos moviles que
           arrancaran en el mismo segundo soltaban sus canguros en los mismos
           sitios y duplicaban todo su trabajo sin que nada lo dijera. Ver
           kg_semilla() en kangaroo.h. */
        g_kg_args[i].semilla=kg_semilla((uint64_t)(i+1));
        pthread_create(&g_kg_hilos[i],NULL,kg_thread,&g_kg_args[i]);
    }
    /* La GPU, si esta activada. Solo con el motor de negacion, que es el que
       hay en la GPU. */
    g_gpu_hilo_vivo=false;
    /* ¿Le da tiempo a la GPU a aportar algo? Sus 65.536 canguros tienen que
     * andar unos 2^dbits saltos cada uno antes de dar su primer distinguido.
     * Si eso pasa de una vigesima del trabajo esperado (1,4 raices de W), la
     * clave casi siempre aparece antes de que la GPU cuente, y mientras tanto
     * le quita potencia a la CPU (comparten limite de consumo y temperatura).
     * Medido en el A56 con el #60: 14,96 M/s con GPU frente a 16,93 sin ella.
     * En esos rangos no se usa. */
    bool gpu_sirve=true;
    if(g_usar_gpu.load() && hilos>0 && g_kg.negacion){
        double arranque=65536.0*ldexp(1.0,g_kg.dbits);
        double trabajo=1.4*sqrt(ldexp(1.0,g_kg.bits>0?g_kg.bits:1));
        if(arranque>trabajo/20.0) gpu_sirve=false;
    }
    if(g_usar_gpu.load() && hilos>0 && g_kg.negacion && !gpu_sirve){
        gpu_estado("not used: range too small for the GPU to catch up (it only helps from about #100 on)");
    }else
    if(g_usar_gpu.load() && hilos>0 && g_kg.negacion){
        if(pthread_create(&g_gpu_hilo,NULL,gpu_thread,NULL)==0) g_gpu_hilo_vivo=true;
    }else gpu_estado(g_usar_gpu.load()?"not used (collector mode)":"off");
    g_kg_vivo=true;
    return JNI_TRUE;
}

extern "C" JNIEXPORT void JNICALL
Java_com_hunter_btc_HunterEngine_kangarooStop(JNIEnv *, jobject){
    std::lock_guard<std::mutex> lk(g_kg_mtx);
    if(!g_kg_vivo) return;
    g_kg.parar.store(1);
    for(auto &t:g_kg_hilos) pthread_join(t,NULL);
    g_kg_hilos.clear();
    if(g_gpu_hilo_vivo){ pthread_join(g_gpu_hilo,NULL); g_gpu_hilo_vivo=false; }
    /* Guardar ANTES de liberar: si no, parar tiraba a la basura todo el trabajo
       de la sesion y la siguiente empezaba de cero. */
    if(g_kg_ruta[0])
        dp_save(&g_kg.tabla,g_kg_ruta,g_kg_pub,g_kg_ini,g_kg_fin,g_kg_dbits,
                g_kg_ops_previas+(uint64_t)g_kg.saltos.load());
    /* Guarda la tabla compartida de mansos (Weak), acumulada entre claves. */
    if(g_kg_ruta_mansos[0])
        dp_save_mansos(&g_kg.tabla,g_kg_ruta_mansos,g_kg_ini,g_kg_fin,g_kg_dbits);
    kg_free(&g_kg);
    g_kg_vivo=false;
}

/* Usar o no la GPU en la proxima busqueda de Kangaroo. */
extern "C" JNIEXPORT void JNICALL
Java_com_hunter_btc_HunterEngine_setUsarGpu(JNIEnv *, jobject, jboolean v){ g_usar_gpu.store(v?1:0); }

/* Saltos hechos por la GPU en esta busqueda (ya incluidos en el total). */
extern "C" JNIEXPORT jlong JNICALL
Java_com_hunter_btc_HunterEngine_gpuSaltos(JNIEnv *, jobject){ return (jlong)g_gpu_saltos.load(); }

/* Que esta haciendo la GPU: "off", "starting", "running on X", "error: ..." */
extern "C" JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_gpuEstado(JNIEnv *env, jobject){
    std::lock_guard<std::mutex> lk(g_gpu_estado_mtx);
    return env->NewStringUTF(g_gpu_estado.c_str());
}

/* Guardado periodico. Android puede matar la app sin avisar, y entonces no hay
 * ocasion de guardar al parar: quien llame a esto cada pocos minutos limita lo
 * que se puede perder a esos pocos minutos. */
extern "C" JNIEXPORT jboolean JNICALL
Java_com_hunter_btc_HunterEngine_kangarooSave(JNIEnv *, jobject){
    std::lock_guard<std::mutex> lk(g_kg_mtx);
    if(!g_kg_vivo || !g_kg_ruta[0]) return JNI_FALSE;
    return dp_save(&g_kg.tabla,g_kg_ruta,g_kg_pub,g_kg_ini,g_kg_fin,g_kg_dbits,
                   g_kg_ops_previas+(uint64_t)g_kg.saltos.load()) ? JNI_TRUE : JNI_FALSE;
}

/* Distinguidos en la tabla: es la medida real del trabajo acumulado, y lo que
 * sobrevive a un reinicio. */
/* Cambiar la potencia con la busqueda en marcha, sin reiniciarla. */
extern "C" JNIEXPORT void JNICALL
Java_com_hunter_btc_HunterEngine_kangarooSetCpu(JNIEnv *, jobject, jint pct){
    if(pct<1) pct=1; if(pct>100) pct=100;
    if(g_kg_vivo) g_kg.cpu_limite.store(pct);
}

extern "C" JNIEXPORT jlong JNICALL
Java_com_hunter_btc_HunterEngine_kangarooPoints(JNIEnv *, jobject){
    return g_kg_vivo ? (jlong)g_kg.tabla.guardados : 0;
}

extern "C" JNIEXPORT jlong JNICALL
Java_com_hunter_btc_HunterEngine_kangarooOps(JNIEnv *, jobject){
    /* Incluye lo de sesiones anteriores: el contador mide el trabajo total
       hecho contra este puzzle, no el de este arranque. */
    return g_kg_vivo ? (jlong)(g_kg_ops_previas+(uint64_t)g_kg.saltos.load()) : 0;
}

extern "C" JNIEXPORT jboolean JNICALL
Java_com_hunter_btc_HunterEngine_kangarooRunning(JNIEnv *, jobject){
    return (g_kg_vivo && !g_kg.encontrado.load()) ? JNI_TRUE : JNI_FALSE;
}

/* ---------- Generador vanity ---------- */
extern "C" JNIEXPORT void JNICALL
Java_com_hunter_btc_HunterEngine_vanityStart(JNIEnv *env, jobject, jstring pref, jint hilos, jint mode){
    const char *p=env->GetStringUTFChars(pref,nullptr);
    vanity_arrancar(p?p:"", (int)hilos, (int)mode);
    if(p) env->ReleaseStringUTFChars(pref,p);
}
extern "C" JNIEXPORT void JNICALL
Java_com_hunter_btc_HunterEngine_vanityStop(JNIEnv *, jobject){ vanity_parar(); }

extern "C" JNIEXPORT jlong JNICALL
Java_com_hunter_btc_HunterEngine_vanityCount(JNIEnv *, jobject){
    return (jlong)g_van_count.load();
}
extern "C" JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_vanityResult(JNIEnv *env, jobject){
    std::string r;
    if(g_van_found.load()){
        std::lock_guard<std::mutex> lk(g_van_mx);
        if(!g_van_priv.empty()) r=g_van_priv+"|"+g_van_addr;
    }
    return env->NewStringUTF(r.c_str());
}

/* ---------- BSGS (rango pequeno conocido) ---------- */
static std::atomic<bool>     g_bsgs_run{false};
static std::atomic<bool>     g_bsgs_done{false};
static std::atomic<uint64_t> g_bsgs_count{0};
static std::atomic<int>      g_bsgs_ret{0};
static std::mutex            g_bsgs_mx;
static std::string           g_bsgs_priv;
static std::thread           g_bsgs_th;

/* hex -> bytes; devuelve la longitud en bytes, o -1 si es invalido. */
static int bsgs_hex(const char *h, uint8_t *out, int maxb){
    int n=0; while(h[n]) n++; if(n&1 || n/2>maxb) return -1;
    for(int i=0;i<n/2;i++){
        auto nib=[&](char c)->int{ if(c>='0'&&c<='9')return c-'0'; c|=32; if(c>='a'&&c<='f')return c-'a'+10; return -1; };
        int hi=nib(h[i*2]), lo=nib(h[i*2+1]); if(hi<0||lo<0) return -1;
        out[i]=(uint8_t)((hi<<4)|lo);
    }
    return n/2;
}
/* hex de hasta 64 chars -> 32 bytes big-endian (alineado a la derecha). */
static int bsgs_hex_be32(const char *h, uint8_t out[32]){
    char buf[65]; int n=0; while(h[n]) n++; if(n>64) return -1;
    int pad=64-n; for(int i=0;i<pad;i++) buf[i]='0'; for(int i=0;i<n;i++) buf[pad+i]=h[i]; buf[64]=0;
    return bsgs_hex(buf,out,32);
}

static void bsgs_stop_join(){
    g_bsgs_run.store(false);
    if(g_bsgs_th.joinable()) g_bsgs_th.join();
}

extern "C" JNIEXPORT void JNICALL
Java_com_hunter_btc_HunterEngine_bsgsStart(JNIEnv *env, jobject, jstring pubS, jstring iniS, jstring finS, jint capBits){
    bsgs_stop_join();
    const char *ps=env->GetStringUTFChars(pubS,nullptr);
    const char *is=env->GetStringUTFChars(iniS,nullptr);
    const char *fs=env->GetStringUTFChars(finS,nullptr);
    uint8_t pub[65]; int publen=bsgs_hex(ps?ps:"",pub,65);
    uint8_t a[32],b[32]; int ra=bsgs_hex_be32(is?is:"",a), rb=bsgs_hex_be32(fs?fs:"",b);
    if(ps) env->ReleaseStringUTFChars(pubS,ps);
    if(is) env->ReleaseStringUTFChars(iniS,is);
    if(fs) env->ReleaseStringUTFChars(finS,fs);
    g_bsgs_count.store(0); g_bsgs_done.store(false); g_bsgs_ret.store(0);
    { std::lock_guard<std::mutex> lk(g_bsgs_mx); g_bsgs_priv.clear(); }
    if((publen!=33 && publen!=65) || ra!=32 || rb!=32){
        g_bsgs_ret.store(BSGS_ERROR); g_bsgs_done.store(true); return;
    }
    int cap=(int)capBits;
    uint8_t pubc[65]; memcpy(pubc,pub,publen);
    uint8_t ac[32],bc[32]; memcpy(ac,a,32); memcpy(bc,b,32);
    g_bsgs_run.store(true);
    g_bsgs_th=std::thread([pubc,publen,ac,bc,cap](){
        secp256k1_context *ctx=secp256k1_context_create(SECP256K1_CONTEXT_SIGN);
        uint8_t out[32]={0};
        int r=bsgs_solve(ctx,pubc,(size_t)publen,ac,bc,cap,&g_bsgs_run,&g_bsgs_count,out);
        if(r==BSGS_HALLADO){
            char ph[65]; for(int i=0;i<32;i++) sprintf(ph+i*2,"%02x",out[i]);
            std::lock_guard<std::mutex> lk(g_bsgs_mx); g_bsgs_priv=ph;
        }
        g_bsgs_ret.store(r); g_bsgs_done.store(true);
        secp256k1_context_destroy(ctx);
    });
}
extern "C" JNIEXPORT void JNICALL
Java_com_hunter_btc_HunterEngine_bsgsStop(JNIEnv *, jobject){ bsgs_stop_join(); }

extern "C" JNIEXPORT jlong JNICALL
Java_com_hunter_btc_HunterEngine_bsgsCount(JNIEnv *, jobject){ return (jlong)g_bsgs_count.load(); }

/* "" aun corriendo; "privhex" hallado; "NOT_FOUND"/"RANGE_TOO_BIG"/"ERROR". */
extern "C" JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_bsgsResult(JNIEnv *env, jobject){
    std::string r;
    if(g_bsgs_done.load()){
        int rc=g_bsgs_ret.load();
        if(rc==BSGS_HALLADO){ std::lock_guard<std::mutex> lk(g_bsgs_mx); r=g_bsgs_priv; }
        else if(rc==BSGS_NO) r="NOT_FOUND";
        else if(rc==BSGS_RANGO_GRANDE) r="RANGE_TOO_BIG";
        else r="ERROR";
    }
    return env->NewStringUTF(r.c_str());
}

/* ---------- BSGS multi-objetivo (tabla baby compartida) ---------- */
static std::atomic<bool>     g_bm_run{false};
static std::atomic<bool>     g_bm_done{false};
static std::atomic<uint64_t> g_bm_count{0};     /* pasos giant totales */
static std::atomic<int>      g_bm_total{0};      /* pubkeys a auditar */
static std::atomic<int>      g_bm_hechas{0};     /* pubkeys ya procesadas */
static std::atomic<int>      g_bm_status{0};     /* 0 run/done, -1 rango, -2 error */
static std::mutex            g_bm_mx;
static std::string           g_bm_res;           /* "pubhex|privhex\n" por hallazgo */
static std::thread           g_bm_th;
/* Punto de control por pubkey: pubhex -> BsgsReanuda en hex (148 digitos).
   Se guarda cada BM_TROZO pasos y al parar; Kotlin lo persiste y lo devuelve
   al arrancar, así que un corte no pierde más que el último trozo. */
/* 4096 pasos: un corte pierde como mucho eso (milisegundos), y el coste de
   guardar (una inversión, el hex y el mutex) queda en ~0,03 % del trozo. */
static const int BM_TROZO = 4096;
/* Pubkey ya barrida entera sin hallar su clave: al reanudar no se repite. */
static const char *BM_HECHA = "DONE";
static std::map<std::string,std::string> g_bm_estados;   /* guarded by g_bm_mx */

static int bm_hexval(char c){
    if(c>='0'&&c<='9') return c-'0';
    if(c>='a'&&c<='f') return c-'a'+10;
    if(c>='A'&&c<='F') return c-'A'+10;
    return -1;
}
static std::string bm_estado_a_hex(const BsgsReanuda &re){
    uint8_t b[74];
    for(int k=0;k<8;k++) b[k]=(uint8_t)(re.i>>(56-8*k));
    b[8]=re.inf; memcpy(b+9,re.q,65);
    static const char *d="0123456789abcdef";
    std::string h; h.reserve(148);
    for(int k=0;k<74;k++){ h+=d[b[k]>>4]; h+=d[b[k]&15]; }
    return h;
}
static bool bm_estado_desde_hex(const std::string &h, BsgsReanuda &re){
    if(h.size()!=148) return false;
    uint8_t b[74];
    for(int k=0;k<74;k++){
        int hi=bm_hexval(h[2*k]), lo=bm_hexval(h[2*k+1]);
        if(hi<0||lo<0) return false;
        b[k]=(uint8_t)(hi*16+lo);
    }
    re.i=0; for(int k=0;k<8;k++) re.i=(re.i<<8)|b[k];
    re.inf=b[8]; memcpy(re.q,b+9,65); re.valido=1;
    return true;
}

static void bm_stop_join(){ g_bm_run.store(false); if(g_bm_th.joinable()) g_bm_th.join(); }

extern "C" JNIEXPORT void JNICALL
Java_com_hunter_btc_HunterEngine_bsgsMultiStart(JNIEnv *env, jobject, jstring pubsS, jstring iniS, jstring finS, jint capBits, jstring estadosS){
    bm_stop_join();
    const char *ps=env->GetStringUTFChars(pubsS,nullptr);
    const char *is=env->GetStringUTFChars(iniS,nullptr);
    const char *fs=env->GetStringUTFChars(finS,nullptr);
    const char *es=env->GetStringUTFChars(estadosS,nullptr);
    std::string pubs = ps?ps:"";
    uint8_t a[32],b[32]; int ra=bsgs_hex_be32(is?is:"",a), rb=bsgs_hex_be32(fs?fs:"",b);
    if(ps) env->ReleaseStringUTFChars(pubsS,ps);
    if(is) env->ReleaseStringUTFChars(iniS,is);
    if(fs) env->ReleaseStringUTFChars(finS,fs);
    g_bm_count.store(0); g_bm_total.store(0); g_bm_hechas.store(0); g_bm_done.store(false); g_bm_status.store(0);
    {
        std::lock_guard<std::mutex> lk(g_bm_mx); g_bm_res.clear(); g_bm_estados.clear();
        std::string est = es?es:"", cur;
        for(size_t q=0;q<=est.size();q++){
            char c = q<est.size()? est[q] : '\n';
            if(c!='\n' && c!='\r'){ cur+=c; continue; }
            size_t bar=cur.find('|');
            if(bar!=std::string::npos) g_bm_estados[cur.substr(0,bar)] = cur.substr(bar+1);
            cur.clear();
        }
    }
    if(es) env->ReleaseStringUTFChars(estadosS,es);
    if(ra!=32||rb!=32){ g_bm_status.store(BSGS_ERROR); g_bm_done.store(true); return; }
    int cap=(int)capBits;
    uint8_t ac[32],bc[32]; memcpy(ac,a,32); memcpy(bc,b,32);
    g_bm_run.store(true);
    g_bm_th=std::thread([pubs,ac,bc,cap](){
        /* trocear las pubkeys por lineas */
        std::vector<std::string> lst; { std::string cur; for(char c:pubs){ if(c=='\n'||c=='\r'){ if(!cur.empty()){lst.push_back(cur); cur.clear();} } else cur+=c; } if(!cur.empty()) lst.push_back(cur); }
        g_bm_total.store((int)lst.size());
        /* La tabla baby se construye UNA vez; luego los giant walks de cada
           pubkey son independientes y la tabla es de SOLO lectura, así que se
           reparten las claves entre varios hilos (cada uno con su contexto). */
        secp256k1_context *ctx0=secp256k1_context_create(SECP256K1_CONTEXT_SIGN);
        BsgsCtx bc_ctx; int rbld=bsgs_build(ctx0,ac,bc,cap,&g_bm_run,&bc_ctx);
        secp256k1_context_destroy(ctx0);
        if(rbld!=BSGS_HALLADO){ g_bm_status.store(rbld==BSGS_RANGO_GRANDE?BSGS_RANGO_GRANDE:BSGS_ERROR); g_bm_done.store(true); return; }
        unsigned hw=std::thread::hardware_concurrency(); int nt=(int)(hw?hw:2); if(nt<1)nt=1; if(nt>8)nt=8;
        if((size_t)nt>lst.size()) nt=(int)lst.size(); if(nt<1)nt=1;
        std::atomic<size_t> idx{0};
        std::vector<std::thread> ws;
        for(int w=0;w<nt;w++){
            ws.emplace_back([&](){
                secp256k1_context *ctx=secp256k1_context_create(SECP256K1_CONTEXT_SIGN);
                for(;;){
                    if(!g_bm_run.load()) break;
                    size_t i=idx.fetch_add(1);
                    if(i>=lst.size()) break;
                    uint8_t pub[65]; int pl=bsgs_hex(lst[i].c_str(),pub,65);
                    if(pl==33||pl==65){
                        uint8_t out[32]={0};
                        BsgsReanuda re; memset(&re,0,sizeof(re));
                        bool hecha=false;
                        { std::lock_guard<std::mutex> lk(g_bm_mx); auto it=g_bm_estados.find(lst[i]);
                          if(it!=g_bm_estados.end()){ if(it->second==BM_HECHA) hecha=true; else bm_estado_desde_hex(it->second,re); } }
                        int r=BSGS_NO;
                        for(;!hecha;){
                            r=bsgs_giant_ck(ctx,&bc_ctx,pub,(size_t)pl,&g_bm_run,&g_bm_count,out,&re,BM_TROZO);
                            if(r!=BSGS_NO) break;
                            std::lock_guard<std::mutex> lk(g_bm_mx);
                            if(!re.valido){ g_bm_estados[lst[i]] = BM_HECHA; break; }   /* barrida entera, sin hallazgo */
                            g_bm_estados[lst[i]] = bm_estado_a_hex(re);           /* punto de control */
                            if(!g_bm_run.load()) break;
                        }
                        if(r==BSGS_HALLADO){
                            char ph[65]; for(int q=0;q<32;q++) sprintf(ph+q*2,"%02x",out[q]);
                            std::lock_guard<std::mutex> lk(g_bm_mx);
                            g_bm_estados.erase(lst[i]);
                            g_bm_res += lst[i]; g_bm_res += "|"; g_bm_res += ph; g_bm_res += "\n";
                        }
                    }
                    g_bm_hechas.fetch_add(1);
                }
                secp256k1_context_destroy(ctx);
            });
        }
        for(auto &th:ws) th.join();
        bsgs_ctx_free(&bc_ctx);
        g_bm_done.store(true);
    });
}
extern "C" JNIEXPORT void JNICALL
Java_com_hunter_btc_HunterEngine_bsgsMultiStop(JNIEnv *, jobject){ bm_stop_join(); }

/* "<status>\t<hechas>\t<total>\t<giant>\n" + lineas "pubhex|privhex". status:
 * running / done / range_too_big / error. */
extern "C" JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_bsgsMultiInfo(JNIEnv *env, jobject){
    const char *st = !g_bm_done.load() ? "running"
        : (g_bm_status.load()==BSGS_RANGO_GRANDE ? "range_too_big"
        : (g_bm_status.load()==BSGS_ERROR ? "error" : "done"));
    char head[96];
    snprintf(head,sizeof(head),"%s\t%d\t%d\t%llu\n", st, g_bm_hechas.load(), g_bm_total.load(), (unsigned long long)g_bm_count.load());
    std::string out=head;
    {
        std::lock_guard<std::mutex> lk(g_bm_mx);
        out+=g_bm_res;
        for(auto &kv:g_bm_estados){ out+="E\t"; out+=kv.first; out+="\t"; out+=kv.second; out+="\n"; }
    }
    return env->NewStringUTF(out.c_str());
}



/* Cuantos caben antes de que dp_insert deje de guardar. Es el 90 % de la
 * capacidad, y esta aqui —y no calculado en Kotlin— para que salga del mismo
 * sitio que la condicion de dp_insert y no puedan separarse. */
extern "C" JNIEXPORT jlong JNICALL
Java_com_hunter_btc_HunterEngine_kangarooTope(JNIEnv *, jobject){
    if(!g_kg_vivo) return 0;
    return (jlong)(((g_kg.tabla.mask+1)*9)/10);
}

/* La clave publica con la que se arranco. MainActivity la compara con el
 * puzzle elegido para no reanudar otro. */
extern "C" JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_kangarooPub(JNIEnv *env, jobject){
    if(!g_kg_vivo) return env->NewStringUTF("");
    char hex[67];
    for(int i=0;i<33;i++) sprintf(hex+i*2,"%02x",g_kg_pub[i]);
    hex[66]=0;
    return env->NewStringUTF(hex);
}

/* @return la clave privada en hex de 64 caracteres, o "" si aun no esta. */
extern "C" JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_kangarooResult(JNIEnv *env, jobject){
    if(!g_kg_vivo || !g_kg.encontrado.load()) return env->NewStringUTF("");
    uint8_t be[32]; sc_to_be32(g_kg.k,be);
    char hex[65];
    for(int i=0;i<32;i++) sprintf(hex+i*2,"%02x",be[i]);
    hex[64]=0;
    return env->NewStringUTF(hex);
}

/* ── Kangaroo MULTIOBJETIVO (auditoría Weak) ───────────────────────────────
 * Varias pubkeys del MISMO rango en una pasada, contra un único rebaño de mansos.
 * [jpubs] = pubkeys hex de 66 separadas por '\n' (hasta KG_MAX_OBJ). Saltos del
 * rango y tabla de mansos compartida (ambos imprescindibles para que los objetivos
 * y los mansos caminen igual y se crucen). Solo CPU: la GPU es de un objetivo.
 * Reutiliza el estado y las funciones de parada/estado (kangarooStop/Ops/Running). */
extern "C" JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_kangarooMultiStart(
        JNIEnv *env, jobject, jstring jpubs, jstring jini, jstring jfin,
        jint hilos, jint por_hilo, jint tope_tabla_bits, jstring jmansos){
    std::lock_guard<std::mutex> lk(g_kg_mtx);
    if(g_kg_vivo) return env->NewStringUTF("already running");
    std::vector<uint8_t> pubs; g_kg_multi_pub_hex.clear();
    { const char *cp=jpubs?env->GetStringUTFChars(jpubs,0):nullptr;
      std::string s=cp?cp:""; if(cp) env->ReleaseStringUTFChars(jpubs,cp);
      size_t p=0;
      while(p<=s.size() && (int)g_kg_multi_pub_hex.size()<KG_MAX_OBJ){
        size_t nl=s.find('\n',p);
        std::string line=s.substr(p, nl==std::string::npos?std::string::npos:nl-p);
        size_t b=line.find_first_not_of(" \t\r"); size_t e=line.find_last_not_of(" \t\r");
        if(b!=std::string::npos) line=line.substr(b,e-b+1); else line.clear();
        if(line.size()==66){ uint8_t pb[33]; if(hex2bin(line.c_str(),pb,33)==33){
            pubs.insert(pubs.end(),pb,pb+33); g_kg_multi_pub_hex.push_back(line); } }
        if(nl==std::string::npos) break; p=nl+1;
      }
    }
    int n_obj=(int)g_kg_multi_pub_hex.size();
    if(n_obj<1) return env->NewStringUTF("no valid pubkeys");
    const char *ci=jini?env->GetStringUTFChars(jini,0):nullptr;
    const char *cf=jfin?env->GetStringUTFChars(jfin,0):nullptr;
    uint8_t ini[32],fin[32]; memset(ini,0,32); memset(fin,0,32);
    bool oki=ci&&kg_hex_a_be32(ci,ini), okf=cf&&kg_hex_a_be32(cf,fin);
    if(ci) env->ReleaseStringUTFChars(jini,ci);
    if(cf) env->ReleaseStringUTFChars(jfin,cf);
    if(!oki||!okf) return env->NewStringUTF("bad range");
    int bits=0;
    for(int i=0;i<32;i++){ uint8_t v=fin[i]; if(v){ bits=(31-i)*8; for(int b2=7;b2>=0;b2--) if(v&(1<<b2)){ bits+=b2+1; break; } break; } }
    if(bits<8) return env->NewStringUTF("range too small");
    { sc_t a,b,w; sc_from_be32(a,ini); sc_from_be32(b,fin); if(!sc_sub(w,b,a)) return env->NewStringUTF("From>To");
      int bw=sc_bits(w)+1; if(bw<bits) bits=bw<8?8:bw; }
    int dbits=bits/4+4; { int lim=bits/2-4-14; if(dbits>lim) dbits=lim; } if(dbits<6) dbits=6; if(dbits>28) dbits=28;
    if(tope_tabla_bits<14) tope_tabla_bits=14; if(tope_tabla_bits>24) tope_tabla_bits=24;
    int tbits=bits/2+2-dbits; if(tbits<14) tbits=14;
    if(tbits>tope_tabla_bits){ tbits=tope_tabla_bits; int minimo=bits/2+2-tope_tabla_bits; if(dbits<minimo) dbits=minimo>28?28:minimo; }
    if(!kg_setup_multi(&g_kg,pubs.data(),n_obj,ini,fin,dbits,tbits)) return env->NewStringUTF("setup failed");
    memset(g_kg_ruta,0,sizeof(g_kg_ruta));                       /* multi no usa tabla de resume por pubkey */
    memcpy(g_kg_ini,ini,32); memcpy(g_kg_fin,fin,32); g_kg_dbits=dbits; g_kg_ops_previas=0;
    memset(g_kg_ruta_mansos,0,sizeof(g_kg_ruta_mansos));
    if(jmansos){ const char *cm=env->GetStringUTFChars(jmansos,0);
        if(cm){ if(cm[0]) snprintf(g_kg_ruta_mansos,sizeof(g_kg_ruta_mansos),"%s",cm);
                env->ReleaseStringUTFChars(jmansos,cm); } }
    if(g_kg_ruta_mansos[0]) dp_load_mansos(&g_kg.tabla,g_kg_ruta_mansos,ini,fin,dbits);
    g_kg.cpu_limite.store(g_cpu_limit.load());
    if(hilos<1) hilos=1; if(hilos>16) hilos=16;
    if(por_hilo<16) por_hilo=16; if(por_hilo>4096) por_hilo=4096;
    g_kg_args.assign(hilos,KgArg{});
    g_kg_hilos.assign(hilos,pthread_t{});
    for(int i=0;i<hilos;i++){ g_kg_args[i].n_kang=por_hilo; g_kg_args[i].idx=i;
        g_kg_args[i].semilla=kg_semilla((uint64_t)(i+1));
        pthread_create(&g_kg_hilos[i],NULL,kg_thread,&g_kg_args[i]); }
    /* La GPU, si el usuario la activó, entra como rebaño de MANSOS a la misma
       tabla: no depende de ningún objetivo, así que sirve con varias pubkeys. Un
       manso suyo que choque con un salvaje de CPU resuelve el objetivo de ese
       salvaje. Mismo guard que single-target: en rangos pequeños el arranque de
       los 65.536 canguros no compensa (ver kangarooStart). */
    g_gpu_hilo_vivo=false;
    bool gpu_sirve=true;
    if(g_usar_gpu.load() && g_kg.negacion){
        double arranque=65536.0*ldexp(1.0,g_kg.dbits);
        double trabajo=1.4*sqrt(ldexp(1.0,g_kg.bits>0?g_kg.bits:1));
        if(arranque>trabajo/20.0) gpu_sirve=false;
    }
    if(g_usar_gpu.load() && g_kg.negacion && gpu_sirve){
        if(pthread_create(&g_gpu_hilo,NULL,gpu_thread,NULL)==0) g_gpu_hilo_vivo=true;
    }else gpu_estado(g_usar_gpu.load()?"not used (range too small, or no negation)":"off");
    g_kg_vivo=true;
    return env->NewStringUTF("");
}
/* Por cada objetivo YA resuelto, una línea "pubhex\tprivhex". Vale durante y tras
 * la pasada (hasta el siguiente arranque): los resultados viven en g_kg. */
extern "C" JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_kangarooMultiResult(JNIEnv *env, jobject){
    std::string r;
    int n=(int)g_kg_multi_pub_hex.size(); if(n>g_kg.n_obj) n=g_kg.n_obj;
    for(int j=0;j<n;j++){
        if(!g_kg.encontrado_obj[j].load()) continue;
        uint8_t be[32]; sc_to_be32(g_kg.k_obj[j],be);
        char hx[65]; for(int i=0;i<32;i++) sprintf(hx+i*2,"%02x",be[i]); hx[64]=0;
        r += g_kg_multi_pub_hex[j]; r += '\t'; r += hx; r += '\n';
    }
    return env->NewStringUTF(r.c_str());
}





/* ── Operaciones de curva para Kotlin (ver ec_ops.h) ───────────────────────────────────────────────
 * Una sola entrada con un nombre de operación: hex de entrada y salida, "" si algo no vale.
 *   pub        a = privada                                  → pública 33
 *   pub_mul    a = pública 33, b = escalar                  → a·b
 *   pub_tweak  a = pública 33, b = escalar                  → a + b·G
 *   pub_sum    a = "p1,p2,…"                                → suma
 *   tr         a = x-only 32 (o pública 33)                 → x-only de la salida BIP86
 *   ckd        a = clave33 ‖ cadena32 de una xpub, b = "c/i" → pública 33 (derivación pública)
 *   priv_sum   a = "k1,k2,…", b = "0,1,…" (negar)           → suma mod n
 *   sp_send    a = "suma32|outpoint36", b = "scan:spend,…"  → "x1,x2,…" (BIP352)
 *   xonly      a = privada                                  → x-only 32 (pubkey de Nostr)
 *   schnorr    a = privada, b = "mensaje32|aux32"           → firma BIP340 de 64
 *   ecdh_x     a = privada, b = x-only del otro             → x del secreto compartido (NIP-04/44)
 *   schnorr_ok a = x-only, b = "mensaje32|firma64"          → "1" si la firma BIP340 vale
 *   ecdsa_ok   a = pública 33/65, b = "mensaje32|firmaDER"  → "1" si la firma ECDSA vale (DER estricto, s bajo) */
static bool de_hex(const std::string &s, std::vector<uint8_t> &o) {
    if (s.size() % 2) return false; o.resize(s.size() / 2);
    for (size_t i = 0; i < o.size(); i++) {
        int a = -1, b = -1; char c1 = tolower(s[2*i]), c2 = tolower(s[2*i+1]);
        if (c1 >= '0' && c1 <= '9') a = c1 - '0'; else if (c1 >= 'a' && c1 <= 'f') a = c1 - 'a' + 10;
        if (c2 >= '0' && c2 <= '9') b = c2 - '0'; else if (c2 >= 'a' && c2 <= 'f') b = c2 - 'a' + 10;
        if (a < 0 || b < 0) return false; o[i] = (uint8_t)((a << 4) | b);
    }
    return true;
}
static std::string a_hex(const uint8_t *b, size_t n) { static const char *H = "0123456789abcdef"; std::string s(n * 2, '0');
    for (size_t i = 0; i < n; i++) { s[2*i] = H[b[i] >> 4]; s[2*i+1] = H[b[i] & 15]; } return s; }
static std::vector<std::string> trocear(const std::string &s, char c) {
    std::vector<std::string> v; std::string t; for (char x : s) { if (x == c) { v.push_back(t); t.clear(); } else t += x; }
    if (!t.empty() || !v.empty()) v.push_back(t); return v; }

static std::string ec_op(const std::string &op, const std::string &a, const std::string &b) {
    static secp256k1_context *ctx = secp256k1_context_create(SECP256K1_CONTEXT_SIGN | SECP256K1_CONTEXT_VERIFY);
    std::vector<uint8_t> x, y; uint8_t o33[33], o32[32];
    if (op == "pub") { if (!de_hex(a, x) || x.size() != 32 || !ecops::pub_de_priv(ctx, x.data(), o33)) return ""; OPENSSL_cleanse(x.data(), x.size()); return a_hex(o33, 33); }
    if (op == "pub_mul" || op == "pub_tweak") {
        if (!de_hex(a, x) || x.size() != 33 || !de_hex(b, y) || y.size() != 32) return "";
        bool ok = op == "pub_mul" ? ecops::pub_mul(ctx, x.data(), y.data(), o33) : ecops::pub_add_tweak(ctx, x.data(), y.data(), o33);
        return ok ? a_hex(o33, 33) : "";
    }
    if (op == "pub_sum") {
        std::vector<std::vector<uint8_t>> ps;
        for (auto &t : trocear(a, ',')) { std::vector<uint8_t> p; if (!de_hex(t, p) || p.size() != 33) return ""; ps.push_back(p); }
        return ecops::pub_sumar(ctx, ps, o33) ? a_hex(o33, 33) : "";
    }
    if (op == "tr") {
        if (!de_hex(a, x) || (x.size() != 32 && x.size() != 33)) return "";
        const uint8_t *ix = x.size() == 33 ? x.data() + 1 : x.data();
        return ecops::tr_salida(ctx, ix, o32) ? a_hex(o32, 32) : "";
    }
    if (op == "ckd") {
        if (!de_hex(a, x) || x.size() != 65) return "";
        std::vector<uint32_t> ruta;
        for (auto &t : trocear(b, '/')) { if (t.empty() || t.size() > 10) return ""; char *e = nullptr; unsigned long v = strtoul(t.c_str(), &e, 10);
            if (*e || v >= 0x80000000UL) return ""; ruta.push_back((uint32_t)v); }
        return ecops::ckd_pub_ruta(ctx, x.data(), x.data() + 33, ruta, o33) ? a_hex(o33, 33) : "";
    }
    if (op == "priv_sum") {
        std::vector<std::vector<uint8_t>> ks; std::vector<bool> neg;
        for (auto &t : trocear(a, ',')) { std::vector<uint8_t> k; if (!de_hex(t, k) || k.size() != 32) return ""; ks.push_back(k); }
        for (auto &t : trocear(b, ',')) neg.push_back(t == "1");
        bool ok = ecops::priv_sumar(ctx, ks, neg, o32);
        for (auto &k : ks) OPENSSL_cleanse(k.data(), k.size());
        std::string r = ok ? a_hex(o32, 32) : ""; OPENSSL_cleanse(o32, 32); return r;
    }
    if (op == "xonly") { if (!de_hex(a, x) || x.size() != 32 || !ecops::xonly_de_priv(ctx, x.data(), o32)) return ""; OPENSSL_cleanse(x.data(), x.size()); return a_hex(o32, 32); }
    if (op == "schnorr") {          /* b = "mensaje32|aux32" */
        auto pb = trocear(b, '|'); std::vector<uint8_t> m, aux; uint8_t sig[64];
        if (!de_hex(a, x) || x.size() != 32 || pb.size() != 2 || !de_hex(pb[0], m) || m.size() != 32 || !de_hex(pb[1], aux) || aux.size() != 32) return "";
        bool ok = ecops::schnorr_firmar(ctx, x.data(), m.data(), aux.data(), sig);
        OPENSSL_cleanse(x.data(), x.size());
        return ok ? a_hex(sig, 64) : "";
    }
    if (op == "schnorr_ok") {       /* a = x-only, b = "mensaje32|firma64" → "1" o "" */
        auto pb = trocear(b, '|'); std::vector<uint8_t> m, sg;
        if (!de_hex(a, x) || x.size() != 32 || pb.size() != 2 || !de_hex(pb[0], m) || m.size() != 32 || !de_hex(pb[1], sg) || sg.size() != 64) return "";
        return ecops::schnorr_verificar(ctx, sg.data(), m.data(), x.data()) ? "1" : "";
    }
    if (op == "ecdsa_ok") {         /* a = pública 33/65, b = "mensaje32|firmaDER" → "1" o "" */
        auto pb = trocear(b, '|'); std::vector<uint8_t> m, sg;
        if (!de_hex(a, x) || (x.size() != 33 && x.size() != 65) || pb.size() != 2 || !de_hex(pb[0], m) || m.size() != 32
            || !de_hex(pb[1], sg) || sg.size() < 8 || sg.size() > 72) return "";
        return ecops::ecdsa_verificar(ctx, sg.data(), sg.size(), m.data(), x.data(), x.size()) ? "1" : "";
    }
    if (op == "ecdh_x") {           /* a = privada, b = x-only del otro */
        if (!de_hex(a, x) || x.size() != 32 || !de_hex(b, y) || y.size() != 32) return "";
        bool ok = ecops::ecdh_x(ctx, x.data(), y.data(), o32);
        OPENSSL_cleanse(x.data(), x.size());
        std::string r = ok ? a_hex(o32, 32) : ""; OPENSSL_cleanse(o32, 32); return r;
    }
    if (op == "sp_send") {
        auto pa = trocear(a, '|'); std::vector<uint8_t> suma, op36;
        if (pa.size() != 2 || !de_hex(pa[0], suma) || suma.size() != 32 || !de_hex(pa[1], op36) || op36.size() != 36) return "";
        std::vector<ecops::Destinatario> ds;
        for (auto &t : trocear(b, ',')) {
            auto kv = trocear(t, ':'); std::vector<uint8_t> sc, sp;
            if (kv.size() != 2 || !de_hex(kv[0], sc) || sc.size() != 33 || !de_hex(kv[1], sp) || sp.size() != 33) return "";
            ecops::Destinatario d; memcpy(d.scan, sc.data(), 33); memcpy(d.spend, sp.data(), 33); ds.push_back(d);
        }
        std::vector<std::vector<uint8_t>> out;
        bool ok = !ds.empty() && ecops::sp_salidas(ctx, suma.data(), op36.data(), ds, out);
        OPENSSL_cleanse(suma.data(), suma.size());
        if (!ok) return "";
        std::string r; for (size_t i = 0; i < out.size(); i++) { if (i) r += ","; r += a_hex(out[i].data(), 32); }
        return r;
    }
    return "";
}

extern "C" JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_ec(JNIEnv *env, jobject, jstring jop, jstring ja, jstring jb) {
    auto leer = [&](jstring j) { if (!j) return std::string(); const char *c = env->GetStringUTFChars(j, nullptr); std::string s = c ? c : ""; if (c) env->ReleaseStringUTFChars(j, c); return s; };
    std::string op = leer(jop), a = leer(ja), b = leer(jb);
    std::string r = ec_op(op, a, b);
    OPENSSL_cleanse(&a[0], a.size());
    return env->NewStringUTF(r.c_str());
}



/* ── Escaneo de semilla débil DIRIGIDO POR DIRECCIÓN (semilla_dirigida.h) ──
 * No bloqueante: lanza un hilo, Kotlin consulta corriendo/hechas/total y recoge el resultado. */
static semdir::Estado g_sd;
static std::atomic<bool> g_sd_corriendo(false);
static std::string g_sd_res; static std::mutex g_sd_resmtx;

extern "C" JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_semilladirBuscar(JNIEnv *env, jobject, jstring jdirs, jint jnBytes, jint jmodo, jint jdepth, jlong jini, jlong jfin, jint jhilos) {
    if (g_sd_corriendo.load()) return env->NewStringUTF("already running");
    const char *d = jdirs ? env->GetStringUTFChars(jdirs, nullptr) : nullptr;
    std::string all = d ? d : ""; if (d) env->ReleaseStringUTFChars(jdirs, d);
    std::vector<semdir::Objetivo> objs; int noSop = 0;
    size_t pos = 0;
    while (pos <= all.size()) {
        size_t nl = all.find('\n', pos); std::string line = all.substr(pos, nl == std::string::npos ? std::string::npos : nl - pos);
        pos = (nl == std::string::npos) ? all.size() + 1 : nl + 1;
        // recorta espacios
        size_t a = line.find_first_not_of(" \t\r"); if (a == std::string::npos) continue;
        size_t b = line.find_last_not_of(" \t\r"); line = line.substr(a, b - a + 1);
        if (line.empty()) continue;
        uint8_t o25[25];
        if (ad_b58check25(line.c_str(), o25)) { if (o25[0] == 0x00) { semdir::Objetivo o; o.purpose = 44; memcpy(o.h160, o25 + 1, 20); objs.push_back(o); } else noSop++; continue; }
        uint8_t prog[40]; int plen = 0; int ver = ad_segwit(line.c_str(), -1, prog, &plen);
        if (ver == 0 && plen == 20) { semdir::Objetivo o; o.purpose = 84; memcpy(o.h160, prog, 20); objs.push_back(o); } else noSop++;
    }
    if (objs.empty()) return env->NewStringUTF(noSop > 0 ? "only P2PKH (1...) and P2WPKH (bc1q...) are supported here" : "no valid address");
    int nBytes = jnBytes, modo = jmodo ? 1 : 0, depth = jdepth < 1 ? 1 : (jdepth > 20 ? 20 : jdepth);
    uint64_t ini = (uint64_t)jini, fin = (uint64_t)jfin; if (fin > 0x100000000ULL) fin = 0x100000000ULL;
    if (ini >= fin) return env->NewStringUTF("empty range");
    int hilos = jhilos > 0 ? jhilos : 1;
    g_sd.cancel.store(false); g_sd.hechas.store(0); g_sd.hallado.store(false); g_sd.total = fin - ini; g_sd.seed = -1; g_sd.frase.clear();
    { std::lock_guard<std::mutex> lk(g_sd_resmtx); g_sd_res.clear(); }
    g_sd_corriendo.store(true);
    auto objsp = std::make_shared<std::vector<semdir::Objetivo>>(std::move(objs));
    std::thread([objsp, nBytes, modo, depth, ini, fin, hilos]{
        bool ok = semdir::buscar(&g_sd, *objsp, nBytes, modo, depth, ini, fin, hilos);
        std::lock_guard<std::mutex> lk(g_sd_resmtx);
        if (ok) { char buf[64]; snprintf(buf, sizeof buf, "%lld|%d|%d|", (long long)g_sd.seed, g_sd.purpose, g_sd.indice); g_sd_res = std::string(buf) + g_sd.frase; }
        g_sd_corriendo.store(false);
    }).detach();
    return env->NewStringUTF("");
}
extern "C" JNIEXPORT void JNICALL
Java_com_hunter_btc_HunterEngine_semilladirDetener(JNIEnv*, jobject){ g_sd.cancel.store(true); }
extern "C" JNIEXPORT jboolean JNICALL
Java_com_hunter_btc_HunterEngine_semilladirCorriendo(JNIEnv*, jobject){ return g_sd_corriendo.load(); }
extern "C" JNIEXPORT jlong JNICALL
Java_com_hunter_btc_HunterEngine_semilladirHechas(JNIEnv*, jobject){ return (jlong)g_sd.hechas.load(); }
extern "C" JNIEXPORT jlong JNICALL
Java_com_hunter_btc_HunterEngine_semilladirTotal(JNIEnv*, jobject){ return (jlong)g_sd.total; }
extern "C" JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_semilladirResultado(JNIEnv *env, jobject){ std::lock_guard<std::mutex> lk(g_sd_resmtx); return env->NewStringUTF(g_sd_res.c_str()); }



}
