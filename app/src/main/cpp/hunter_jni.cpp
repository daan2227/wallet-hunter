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
#include "milksad.h"   /* auditoría del RNG roto de bx (Milk Sad) */
#include "semilla_dirigida.h"   /* escaneo de semilla débil dirigido por dirección */
#include "entropia_debil.h"   /* auditoría de entropía degenerada (repetida/secuencial/entero) */
#include "php_mtrand.h"       /* auditoría de carteras web hechas con mt_rand() de PHP */
#include "java_random.h"      /* auditoría de claves hechas con java.util.Random (LCG de 48 bits) */
#include "glibc_rand.h"       /* auditoría de claves hechas con rand() de glibc (TYPE_3, sembrado por tiempo) */
#include "warpwallet.h"       /* auditoría de brainwallets WarpWallet (scrypt 2^18 XOR pbkdf2-sha256 2^16) */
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
#include "xpub_export.h"   /* xpub/ypub/zpub de la cuenta de una semilla */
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

/* Paths BIP44 para modo BIP39 */
static const char *PATHS[N_PATHS]={
    "m/44'/0'/0'/0/0","m/44'/0'/0'/0/1","m/44'/0'/0'/0/2","m/44'/0'/0'/0/3",
    "m/44'/0'/0'/0/4","m/49'/0'/0'/0/0","m/84'/0'/0'/0/0","m/44'/0'/0'/1/0",
    "m/86'/0'/0'/0/0"
};

/* =========================================================
   Estado global compartido
   ========================================================= */
static uint8_t  *g_h160   = nullptr;
static uint64_t  g_total  = 0;
static Bloom     g_bloom  = {nullptr,0,0};
/* P2TR: store 32-byte x-only pubkeys separately */
static uint8_t  *g_xonly  = nullptr;
static uint64_t  g_total_tr = 0;
static Bloom     g_bloom_tr = {nullptr,0,0};
/* El indice de 9 bytes (indice9.h), si lo que se cargo es eso. */
static Indice9   g_i9;
/* Que tipo de direccion dio la ultima coincidencia en este hilo (0 P2PKH,
   1 P2WPKH, 2 P2SH, 3 P2TR, -1 no se sabe: formato viejo). Para guardar el
   hallazgo con la direccion que de verdad esta en la lista. */
static thread_local int g_tipo_hallado=-1;
static char      g_csv_path[1024] = "";
/* Hallazgos que no se han podido entregar al baul (ver save_match). Se
   quedan en memoria, nunca en disco, hasta que la app los recoja con
   popPorGuardar(). */
static std::deque<std::string> g_por_guardar;
static std::mutex              g_por_guardar_mtx;

/* Para llamar a HunterEngine.alHallar() desde los hilos del motor. La clase
   se busca en JNI_OnLoad porque desde un hilo nativo FindClass usa el
   cargador del sistema, que no conoce las clases de la app. */
static JavaVM   *g_vm          = nullptr;
static jclass    g_engine_cls  = nullptr;
static jmethodID g_al_hallar   = nullptr;
static jmethodID g_tr_terminado = nullptr;   /* HunterEngine.taprootTerminado(Z): aviso de fin, en segundo plano o no */

static std::atomic<long>   g_count(0);
static std::atomic<long>   g_found(0);
static std::atomic<bool>   g_running(false);
static std::atomic<bool>   g_stop(false);
static std::atomic<double> g_wps(0.0);
static std::atomic<int>    g_cpu_limit(100);
static std::atomic<int>    g_batch_size(1); // minimo para debug
/* Rutas a derivar por mnemónico: bit0 = BIP44 (m/44'), bit1 = BIP84 (m/84').
   Derivar ambas duplica las derivaciones y los hash160 por candidato. PBKDF2
   domina el coste, así que el ahorro de usar sólo una es del 2-5%, pero si el
   dataset sólo contiene un tipo de dirección la otra mitad no sirve de nada. */
static std::atomic<int>    g_bip39_paths(3);
static std::atomic<int>    g_nthreads(6);
static std::atomic<bool>   g_csv_loaded(false);
/* Parada en curso. stopHunting() no espera a los workers —hacerlo bloquearía el
   hilo de UI—, así que entre pulsar STOP y que g_running pase a false hay una
   ventana. Sin marcarla, una segunda pulsación en esa ventana volvía a entrar y
   lanzaba un segundo joiner sobre unos pthread_t que el primero ya estaba
   uniendo: pthread_join dos veces sobre el mismo hilo es comportamiento
   indefinido. Y desde Kotlin la ventana se veía como "isRunning() sigue true",
   así que el botón de START ejecutaba la rama de STOP y no arrancaba nada. */
static std::atomic<bool>   g_stopping(false);
static std::atomic<bool>   g_loading(false);
static std::atomic<int>    g_mode(0); /* 0=BIP39 1=PUZZLE 2=RAWKEY */

static uint8_t g_range_start[32] = {0};
static uint8_t g_range_end[32]   = {0};
static std::atomic<int> g_sequential(0);  /* 0=random, 1=sequential */
static uint8_t g_seq_pos[32]     = {0};   /* posición actual en modo secuencial */
static std::mutex g_seq_mutex;
/* Secuencial: el bloque se recorre UNA vez, de principio a fin. Antes, al
   llegar al final volvia al principio y seguia para siempre, asi que nunca
   se sabia si el bloque estaba hecho. Ahora, cuando no queda nada que repartir
   y el ultimo lote en curso termina, el motor se para solo y avisa. */
static std::atomic<int> g_seq_en_curso(0);   /* lotes repartidos y aun sin acabar */
/* Inicio de cada lote repartido y NO terminado (bajo g_seq_mutex). Al parar, un hilo abandona su lote a
 * medias; reanudar desde el último lote repartido saltaba para siempre la cola de esos. La clave de reanudación
 * es la más baja de aquí (getLastKey). */
static std::map<std::string,int> g_en_vuelo;
static std::atomic<int> g_seq_agotado(0);    /* ya no queda rango que repartir */
static std::atomic<int> g_rango_completo(0); /* recorrido entero: la UI lo marca */
static uint8_t g_last_key[32]     = {0};
static std::mutex g_last_key_mutex;
static uint8_t g_target_h160[20]  = {0};
static int     g_has_target       = 0;
/* El objetivo unico ya ha aparecido. Ver por que existe donde se pone. */
static std::atomic<int> g_objetivo_hallado{0};
/* Para el motor entero: avisa a los hilos, los recoge y baja g_running. Se
 * declara aqui porque se usa desde los buscadores, que van mas arriba que su
 * definicion. */
static void parar_motor();

static std::mutex               g_log_mutex;
static std::deque<std::string>  g_log;
static Coincidencias            g_matches;

static char   g_load_status[256] = "";
static time_t g_start_time = 0;
static long   g_last_count = 0;
static time_t g_last_wps_t = 0;

static void add_log(const std::string &msg){
    std::lock_guard<std::mutex> lk(g_log_mutex);
    g_log.push_front(msg);
    if(g_log.size()>200) g_log.pop_back();
    LOGI("%s", msg.c_str());
}

/* =========================================================
   Crypto helpers
   ========================================================= */
static void trim_str(char *s){
    if(!s||!s[0])return;
    if(s[0]=='"'){int n=(int)strlen(s);memmove(s,s+1,n);n=(int)strlen(s);if(n>0&&s[n-1]=='"')s[n-1]='\0';}
    int n=(int)strlen(s);
    while(n>0&&(s[n-1]==' '||s[n-1]=='\r'||s[n-1]=='\n'))s[--n]='\0';
    while(s[0]==' ')memmove(s,s+1,strlen(s));
}
static const char *B58A="123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
static int base58_to_h160(const char *addr,uint8_t *out){
    if(!addr||strlen(addr)<25||strlen(addr)>35)return 0;
    BIGNUM *n=BN_new(),*t=BN_new(),*b=BN_new();BN_CTX *ctx=BN_CTX_new();BN_zero(n);BN_set_word(b,58);
    for(int i=0;addr[i];i++){const char *p=strchr(B58A,addr[i]);if(!p){BN_free(n);BN_free(t);BN_free(b);BN_CTX_free(ctx);return 0;}BN_mul(n,n,b,ctx);BN_set_word(t,(unsigned long)(p-B58A));BN_add(n,n,t);}
    if(BN_num_bytes(n)>25){BN_free(n);BN_free(t);BN_free(b);BN_CTX_free(ctx);return 0;}
    uint8_t raw[25]={0};BN_bn2binpad(n,raw,25);BN_free(n);BN_free(t);BN_free(b);BN_CTX_free(ctx);
    uint8_t ck[32];SHA256_CTX sc;SHA256_Init(&sc);SHA256_Update(&sc,raw,21);SHA256_Final(ck,&sc);SHA256_Init(&sc);SHA256_Update(&sc,ck,32);SHA256_Final(ck,&sc);
    if(memcmp(ck,raw+21,4))return 0;if(raw[0]!=0x00&&raw[0]!=0x05)return 0;memcpy(out,raw+1,20);return 1;
}
static const char BC32[]="qpzry9x8gf2tvdw0s3jn54khce6mua7l";
static int b32val(char c){if(c>='A'&&c<='Z')c=(char)(c-'A'+'a');for(int i=0;i<32;i++)if(BC32[i]==c)return i;return -1;}
/* Suma de comprobación de bech32 (BIP173): hrp "bc", versión 0 (la q) y los 38 caracteres. */
static int bech32_checksum_ok(const uint8_t *d38){
    static const uint32_t G[5]={0x3b6a57b2,0x26508e6d,0x1ea119fa,0x3d4233dd,0x2a1462b3};
    uint8_t v[5+1+38]={3,3,0,2,3, 0};   /* expansión de "bc" y la versión 0 */
    memcpy(v+6,d38,38);
    uint32_t chk=1;
    for(size_t i=0;i<sizeof v;i++){
        uint8_t b=(uint8_t)(chk>>25); chk=((chk&0x1ffffff)<<5)^v[i];
        for(int j=0;j<5;j++) if((b>>j)&1) chk^=G[j];
    }
    return chk==1;
}
static int bech32_to_h160(const char *a,uint8_t *out){
    if((int)strlen(a)!=42)return 0;if(a[0]!='b'||a[1]!='c'||a[2]!='1'||a[3]!='q')return 0;
    uint8_t d[38];for(int i=0;i<38;i++){int v=b32val(a[4+i]);if(v<0)return 0;d[i]=(uint8_t)v;}
    if(!bech32_checksum_ok(d))return 0;   /* un bc1q mal tecleado daba un objetivo falso que no se encuentra nunca */
    uint32_t acc=0;int bits=0,idx=0;
    for(int i=0;i<32&&idx<20;i++){acc=(acc<<5)|d[i];bits+=5;if(bits>=8){bits-=8;out[idx++]=(uint8_t)((acc>>bits)&0xFF);}}
    return(idx==20)?1:0;
}
static int addr_to_h160(const char *a,uint8_t *out){
    if(!a||!a[0])return 0;
    if(a[0]=='b'&&a[1]=='c'&&a[2]=='1'&&a[3]=='q')return bech32_to_h160(a,out);
    if(a[0]=='b'&&a[1]=='c'&&a[2]=='1')return 0;
    return base58_to_h160(a,out);
}
typedef struct{uint8_t h[HASH160_BYTES];}LE;
static int cmp_le(const void *a,const void *b){return memcmp(((LE*)a)->h,((LE*)b)->h,HASH160_BYTES);}

static int64_t bsearch_xonly(const uint8_t *t){
    if(!bloom_check(&g_bloom_tr,t)) return -1;
    int64_t lo=0,hi=(int64_t)g_total_tr-1;
    while(lo<=hi){int64_t mid=(lo+hi)>>1;int c=memcmp(g_xonly+mid*32,t,32);if(!c)return mid;if(c<0)lo=mid+1;else hi=mid-1;}
    return -1;
}
static int64_t bsearch_h160(const uint8_t *t){
    if(g_i9.d){
        /* El mismo hash160 es a la vez la direccion 1... y la bc1q...: una
           sola consulta al bloom para las dos (ver i9_buscar_h160). */
        int tipo=-1; int64_t r=i9_buscar_h160(&g_i9,t,&tipo);
        if(r>=0) g_tipo_hallado=tipo;
        return r;
    }
    g_tipo_hallado=-1;
    if(!bloom_check(&g_bloom,t)) return -1; /* bloom filter: skip bsearch */
    int64_t lo=0,hi=(int64_t)g_total-1;
    while(lo<=hi){int64_t mid=(lo+hi)>>1;int c=memcmp(g_h160+mid*HASH160_BYTES,t,HASH160_BYTES);if(!c)return mid;if(c<0)lo=mid+1;else hi=mid-1;}
    return -1;
}
/* P2SH (hash del script) y P2TR (clave x-only de salida, 32 bytes). */
static int64_t buscar_p2sh(const uint8_t *script_h160){
    if(g_i9.d){ int64_t r=i9_buscar(&g_i9,2,script_h160); if(r>=0) g_tipo_hallado=2; return r; }
    int64_t r=bsearch_h160(script_h160); if(r>=0) g_tipo_hallado=2; return r;   /* el CSV guarda los 3... por su hash */
}
static int64_t buscar_p2tr(const uint8_t *xonly32){
    if(g_i9.d){ int64_t r=i9_buscar(&g_i9,3,xonly32); if(r>=0) g_tipo_hallado=3; return r; }
    if(!g_xonly) return -1;
    int64_t r=bsearch_xonly(xonly32); if(r>=0) g_tipo_hallado=3; return r;
}
static char g_sep=',';
static int split_line(char *line,char **f,int mx){
    int n=0;char *p=line;
    while(n<mx){f[n++]=p;while(*p&&*p!=g_sep&&*p!='\n'&&*p!='\r')p++;if(*p==g_sep){*p++='\0';}else{*p='\0';break;}}
    return n;
}
static const char *BIP39[]={
#include "bip39_words.h"
};
/* /dev/urandom se abría y cerraba en cada mnemónico: tres syscalls por
   candidato, en todos los hilos. Se mantiene abierto por hilo, con destructor
   para que arrancar y parar el scanner no acumule descriptores. */
struct UrandomHandle {
    FILE *f = nullptr;
    ~UrandomHandle(){ if(f) fclose(f); }
};
static thread_local UrandomHandle tl_ur;

static void gen_mnemonic(char *out,size_t sz){
    uint8_t ent[16],h[32];
    if(!tl_ur.f) tl_ur.f=fopen("/dev/urandom","rb");
    if(tl_ur.f){ if(fread(ent,1,16,tl_ur.f)!=16) memset(ent,0,16); }
    else memset(ent,0,16);
    SHA256(ent,16,h);uint32_t bits[132];int bi=0;
    for(int i=0;i<16;i++)for(int b=7;b>=0;b--)bits[bi++]=(ent[i]>>b)&1;
    /* Checksum BIP39: los 4 bits ALTOS de SHA256(entropía)[0].
       Antes se hacía cs=h[0]>>4 y luego se leían los bits 7..4 de cs, es decir
       se desplazaba dos veces: los cuatro bits escritos eran siempre 0000. Sólo
       1 de cada 16 mnemónicos generados era válido en BIP39, así que el 93,6%
       del PBKDF2 se gastaba en frases que ninguna wallet pudo producir. */
    for(int b=7;b>=4;b--)bits[bi++]=(h[0]>>b)&1;
    out[0]='\0';for(int w=0;w<12;w++){uint32_t idx=0;for(int b=0;b<11;b++)idx=(idx<<1)|bits[w*11+b];if(w>0)strncat(out," ",sz-strlen(out)-1);strncat(out,BIP39[idx%2048],sz-strlen(out)-1);}
}
typedef struct{uint8_t key[32];uint8_t chain[32];}HDKey;
static void derive_master(const uint8_t *s,HDKey *o){uint8_t I[64];hmac_sha512((const uint8_t*)"Bitcoin seed",12,s,64,I);memcpy(o->key,I,32);memcpy(o->chain,I+32,32);}
static void get_pub33(secp256k1_context *ctx,const uint8_t *pk,uint8_t *p33){secp256k1_pubkey pub;secp256k1_ec_pubkey_create(ctx,&pub,pk);size_t len=33;secp256k1_ec_pubkey_serialize(ctx,p33,&len,&pub,SECP256K1_EC_COMPRESSED);}
static void derive_child(secp256k1_context *ctx,const HDKey *par,uint32_t idx,HDKey *child){
    uint8_t data[37];uint8_t I[64];
    if(idx>=0x80000000){data[0]=0;memcpy(data+1,par->key,32);}else get_pub33(ctx,par->key,data);
    data[33]=(uint8_t)(idx>>24);data[34]=(uint8_t)(idx>>16);data[35]=(uint8_t)(idx>>8);data[36]=(uint8_t)idx;
    hmac_sha512(par->chain,32,data,37,I);
    memcpy(child->key,par->key,32);secp256k1_ec_seckey_tweak_add(ctx,child->key,I);memcpy(child->chain,I+32,32);
}
/*
 * Deriva una ruta BIP32 completa: m/84'/0'/0'/0/0 son CINCO niveles.
 *
 * Había un `if(*p=='/')p++;` al final del cuerpo que consumía el separador
 * ANTES de que la condición `while(*p=='/')` volviera a mirarlo. Tras el primer
 * segmento p quedaba apuntando al dígito siguiente, no a la barra, así que el
 * bucle salía: sólo se derivaba m/84'.
 *
 * O sea, build_and_sign_tx firmaba con la clave de CUENTA en lugar de con la
 * hoja. Esa clave no es dueña del UTXO, de modo que la firma no podía satisfacer
 * el script y la red rechazaba la transacción — cualquier transacción, de
 * cualquier tipo de dirección. Comprobado ejecutando el código: para
 * m/84'/0'/0'/0/0 sobre la seed de prueba usaba el hash160 de m/84'.
 *
 * El separador lo consume ya el `p++` de la cabecera del bucle.
 */
/* Texto de Java a UTF-8 DE VERDAD.
 *
 * GetStringUTFChars da el "UTF-8 modificado" de Java: un emoji sale como dos
 * mitades sustitutas (CESU-8) y un NUL como C0 80. Para una contraseña de BIP38
 * o un mensaje firmado esos bytes son el dato: cifrado o firmado aquí, no lo
 * abría ni lo verificaba ninguna otra cartera. Se piden los bytes a Java con
 * String.getBytes("UTF-8"). */
static std::string utf8_de(JNIEnv *env, jstring js){
    if(!js) return std::string();
    jclass cs=env->FindClass("java/lang/String");
    jmethodID gb=cs?env->GetMethodID(cs,"getBytes","(Ljava/lang/String;)[B"):nullptr;
    jstring enc=env->NewStringUTF("UTF-8");
    jbyteArray arr=(gb&&enc)?(jbyteArray)env->CallObjectMethod(js,gb,enc):nullptr;
    std::string out;
    if(env->ExceptionCheck()){ env->ExceptionClear(); arr=nullptr; }
    if(arr){
        jsize n=env->GetArrayLength(arr);
        out.resize((size_t)n);
        if(n>0) env->GetByteArrayRegion(arr,0,n,(jbyte*)&out[0]);
        env->DeleteLocalRef(arr);
    }
    if(enc) env->DeleteLocalRef(enc);
    if(cs) env->DeleteLocalRef(cs);
    return out;
}

/* false si la ruta no es válida (ver ruta_bip32.h): entonces NO hay clave. */
static bool derive_path(secp256k1_context *ctx,const uint8_t *s64,const char *path,HDKey *o){
    uint32_t idx[32]; int n=ruta_bip32_parse(path,idx,32);
    if(n<0){ memset(o,0,sizeof(*o)); return false; }
    uint8_t seed[64];memcpy(seed,s64,64);derive_master(seed,o);
    for(int k=0;k<n;k++){ HDKey c;derive_child(ctx,o,idx[k],&c);*o=c; }
    OPENSSL_cleanse(seed,sizeof seed);
    return true;
}
static void pk_to_h160(secp256k1_context *ctx,const uint8_t *pk,uint8_t *out){uint8_t pub[33];get_pub33(ctx,pk,pub);hash160_inline(pub,out);}

/* =========================================================
   Rango hex -> bytes
   ========================================================= */
static void hex_to_bytes32(const char *hex, uint8_t *out){
    memset(out,0,32);
    int hlen=(int)strlen(hex);
    for(int i=0;i<hlen&&i<64;i++){
        char c=hex[hlen-1-i];
        uint8_t v=(c>='0'&&c<='9')?c-'0':(c>='a'&&c<='f')?c-'a'+10:(c>='A'&&c<='F')?c-'A'+10:0;
        out[31-i/2]|=(i%2==0)?v:(v<<4);
    }
}



/* =========================================================
   Wallet address encoding helpers
   ========================================================= */

/* === TAPROOT (BIP86) === */
/* Tagged hash: SHA256(SHA256(tag) || SHA256(tag) || msg) */
/* Precomputed SHA256("TapTweak") */
static const uint8_t TAPLEAF_TAG_HASH[32] = {
    0xe8,0x0f,0xe1,0x63,0x9c,0x9c,0xa0,0x50,0xe3,0xaf,0x1b,0x39,0xc1,0x43,0xc6,0x34,
    0x12,0x75,0x15,0x51,0x58,0x19,0x24,0x06,0x13,0x10,0x00,0x00,0x00,0x00,0x00,0x00
};
static void tagged_hash(const char *tag, const uint8_t *msg, size_t mlen, uint8_t *out) {
    /* Use precomputed tag hash for TapTweak */
    uint8_t tag_hash[32];
    if(strcmp(tag,"TapTweak")==0){
        /* Una vez, de forma segura entre hilos: un static de función se inicializa
           una sola vez aunque entren varios a la vez (C++11). Con el "done" de
           antes, otro hilo podía ver done=1 antes que los bytes y usar un hash de
           etiqueta a ceros: una dirección P2TR equivocada. */
        struct Tag { uint8_t h[32]; Tag(){ SHA256((const uint8_t*)"TapTweak",8,h); } };
        static const Tag cached;
        memcpy(tag_hash,cached.h,32);
    } else {
        SHA256((const uint8_t*)tag,strlen(tag),tag_hash);
    }
    SHA256_CTX ctx2;
    SHA256_Init(&ctx2);
    SHA256_Update(&ctx2, tag_hash, 32);
    SHA256_Update(&ctx2, tag_hash, 32);
    SHA256_Update(&ctx2, msg, mlen);
    SHA256_Final(out, &ctx2);
}

/* Tweak x-only pubkey for keypath spend (no script): output = internal + t*G
   Returns x-only output pubkey (32 bytes) */
static int taproot_tweak_pubkey(secp256k1_context *ctx,
                                 const uint8_t *internal_xonly, /* 32 bytes */
                                 uint8_t *output_xonly)          /* 32 bytes out */ {
    uint8_t tweak[32];
    tagged_hash("TapTweak", internal_xonly, 32, tweak);
    /* Parse x-only pubkey into full pubkey */
    uint8_t pub33[33]; pub33[0] = 0x02;
    memcpy(pub33+1, internal_xonly, 32);
    secp256k1_pubkey pub;
    if (!secp256k1_ec_pubkey_parse(ctx, &pub, pub33, 33)) return 0;
    /* Add tweak*G */
    if (!secp256k1_ec_pubkey_tweak_add(ctx, &pub, tweak)) return 0;
    /* Serialize and take x coordinate */
    uint8_t out33[33]; size_t len=33;
    secp256k1_ec_pubkey_serialize(ctx, out33, &len, &pub, SECP256K1_EC_COMPRESSED);
    memcpy(output_xonly, out33+1, 32);
    return 1;
}



/* Derive wallet: returns JSON string with 8 addresses */
static std::string derive_wallet_json(const char *mnemonic, bool testnet=false){
    /* Coin type 0' en mainnet, 1' en testnet. Ver la nota en h160_to_addr. */
    const uint32_t COIN = 0x80000000u + (testnet?1u:0u);
    secp256k1_context *ctx=secp256k1_context_create(SECP256K1_CONTEXT_SIGN);
    uint8_t seed[64];
    uint32_t cta=0;   /* cuenta de la frase: 0' si no tiene */
    semilla_de_frase(mnemonic,strlen(mnemonic),seed,&cta);
    HDKey master; derive_master(seed,&master);
    std::string json="{";
    /* BIP44: m/44'/0'/0'/0/0-2 */
    HDKey h44,h44_0,h44_00,h44_ext;
    derive_child(ctx,&master,0x80000000u+44,&h44);
    derive_child(ctx,&h44,COIN,&h44_0);
    derive_child(ctx,&h44_0,0x80000000u+cta,&h44_00);
    derive_child(ctx,&h44_00,0,&h44_ext);
    for(int i=0;i<3;i++){
        HDKey leaf; derive_child(ctx,&h44_ext,i,&leaf);
        uint8_t h160[20]; pk_to_h160(ctx,leaf.key,h160);
        char addr[MAX_ADDR]={0}; h160_to_addr(h160,addr,testnet);
        char key[32]; snprintf(key,32,"\"p2pkh_%d\"",i);
        json+=key; json+=":\""; json+=addr; json+="\",";
    }
    /* BIP49: m/49'/0'/0'/0/0 */
    HDKey h49,h49_0,h49_00,h49_ext,h49_leaf;
    derive_child(ctx,&master,0x80000000u+49,&h49);
    derive_child(ctx,&h49,COIN,&h49_0);
    derive_child(ctx,&h49_0,0x80000000u+cta,&h49_00);
    derive_child(ctx,&h49_00,0,&h49_ext);
    derive_child(ctx,&h49_ext,0,&h49_leaf);
    {uint8_t h160[20]; pk_to_h160(ctx,h49_leaf.key,h160);
     char addr[MAX_ADDR]={0}; h160_to_p2sh(h160,addr,testnet);
     json+="\"p2sh_0\":\""; json+=addr; json+="\",";}
    /* BIP84: m/84'/0'/0'/0/0-1 */
    HDKey h84,h84_0,h84_00,h84_ext;
    derive_child(ctx,&master,0x80000000u+84,&h84);
    derive_child(ctx,&h84,COIN,&h84_0);
    derive_child(ctx,&h84_0,0x80000000u+cta,&h84_00);
    derive_child(ctx,&h84_00,0,&h84_ext);
    for(int i=0;i<2;i++){
        HDKey leaf; derive_child(ctx,&h84_ext,i,&leaf);
        uint8_t h160[20]; pk_to_h160(ctx,leaf.key,h160);
        char addr[MAX_ADDR]={0}; h160_to_bech32(h160,addr,testnet);
        char key[32]; snprintf(key,32,"\"p2wpkh_%d\"",i);
        json+=key; json+=":\""; json+=addr; json+="\",";
    }
    /* BIP86: m/86'/0'/0'/0/0-1 P2TR */
    HDKey h86,h86_0,h86_00,h86_ext;
    derive_child(ctx,&master,0x80000000u+86,&h86);
    derive_child(ctx,&h86,COIN,&h86_0);
    derive_child(ctx,&h86_0,0x80000000u+cta,&h86_00);
    derive_child(ctx,&h86_00,0,&h86_ext);
    for(int i=0;i<2;i++){
        HDKey leaf; derive_child(ctx,&h86_ext,i,&leaf);
        uint8_t pub33[33]; get_pub33(ctx,leaf.key,pub33);
        uint8_t xonly[32]; memcpy(xonly,pub33+1,32);
        uint8_t tweaked[32];
        if(taproot_tweak_pubkey(ctx,xonly,tweaked)){
            char addr[MAX_ADDR]={0}; xonly_to_p2tr(tweaked,addr,testnet);
            char key[32]; snprintf(key,32,"\"p2tr_%d\"",i);
            // En C++ los literales adyacentes se concatenan: ":"" es ":" y
            // "", es ",". Faltaban las comillas del valor, así que la entrada
            // p2tr salía como  "p2tr_0":bc1p...,  y el objeto entero dejaba de
            // ser JSON válido.
            json+=key; json+=":\""; json+=addr; json+="\",";
        }
    }
    /* Remove trailing comma */
    if(json.back()==',') json.pop_back();
    json+="}";
    secp256k1_context_destroy(ctx);
    return json;
}

/* === FAST RNG para puzzle mode ===
   Usa xorshift128+ por thread - sin malloc, sin syscall, sin BN
   Range en bytes: calcula bits activos y genera solo esos bits */

/* Calcula cuantos bytes/bits son el rango */
static int       g_range_bits  = 0;   /* bits activos del rango */
static uint8_t   g_range_mask  = 0;   /* mascara para el byte superior */
static uint8_t   g_range_diff[32] = {0}; /* end - start, para acotar el offset */

static void precompute_range(){
    /* Encontrar el bit mas alto del rango */
    /* end - start para saber el tamano */
    uint8_t diff[32];
    int borrow=0;
    for(int i=31;i>=0;i--){
        int d=(int)g_range_end[i]-(int)g_range_start[i]-borrow;
        if(d<0){d+=256;borrow=1;}else borrow=0;
        diff[i]=(uint8_t)d;
    }
    memcpy(g_range_diff,diff,32);
    /* Longitud en bits de diff.
       El cálculo anterior partía de (32-i)*8 y restaba un bit por cada
       desplazamiento de diff[i], lo que sobrestimaba o subestimaba según el
       byte: para diff[i]=0x01 daba 73 bits en vez de 65, y para 0xFF daba 66
       en vez de 72. La máscara derivada de ahí limitaba el byte superior a
       unos pocos bits, de modo que el generador sólo cubría una fracción del
       rango (1,6% en varios puzzles). */
    g_range_bits=0; g_range_mask=0;   /* con inicio == fin no se pone nunca: que no quede el de un rango anterior */
    for(int i=0;i<32;i++){
        if(diff[i]){
            g_range_bits=(31-i)*8;          /* bytes completos por debajo */
            uint8_t b=diff[i];
            while(b){ g_range_bits++; b>>=1; }
            int bits_in_top=g_range_bits%8;
            g_range_mask=(bits_in_top==0)?0xFF:((1<<bits_in_top)-1);
            break;
        }
    }
}

/* xorshift128+ - ultra rapido, un estado por thread */
struct XR128 { uint64_t s0,s1; };

static void xr_init(XR128 *x){
    /* seed con urandom una vez por thread */
    FILE *ur=fopen("/dev/urandom","rb");
    if(ur){fread(&x->s0,8,1,ur);fread(&x->s1,8,1,ur);fclose(ur);}
    if(!x->s0) x->s0=0xdeadbeefcafeULL;
    if(!x->s1) x->s1=0x123456789abcULL;
}

static uint64_t xr_next(XR128 *x){
    uint64_t s1=x->s0, s0=x->s1;
    x->s0=s0; s1^=s1<<23; s1^=s1>>17; s1^=s0; s1^=s0>>26;
    x->s1=s1; return s0+s1;
}

/* Genera una clave uniforme dentro de [g_range_start, g_range_end].
   Antes se copiaba g_range_start en `out` como base y luego se volvía a SUMAR
   entero: los bytes por encima del offset aleatorio acababan valiendo el doble
   del inicio del rango. Para muchos puzzles eso dejaba el 100% de las claves
   fuera del rango, y como el fallback era memcpy(out, g_range_start, 32), el
   worker probaba una y otra vez exactamente la misma clave. */
static void gen_privkey_fast(uint8_t *out, XR128 *rng){
    /* Rango de un solo valor (inicio == fin): no hay nada que sortear. Sin esto top_idx valía 32 y
     * `out[32] &= mask` escribía fuera de la clave. */
    if(g_range_bits<=0){ memcpy(out, g_range_start, 32); return; }
    int range_bytes = (g_range_bits+7)/8;
    int top_idx     = 32 - range_bytes;
    if(top_idx < 0) top_idx = 0;

    /* Offset aleatorio en [0, 2^range_bits). La máscara deja el offset por
       encima de diff con probabilidad < 1/2, así que unos pocos reintentos
       bastan para que quede uniforme dentro de [0, diff]. */
    for(int attempt=0; attempt<8; attempt++){
        memset(out, 0, 32);
        for(int i=31; i>=top_idx; i-=8){
            uint64_t r=xr_next(rng);
            for(int j=0;j<8&&(i-j)>=top_idx;j++)
                out[i-j]=(uint8_t)(r>>(j*8));
        }
        out[top_idx] &= g_range_mask;
        if(memcmp(out, g_range_diff, 32) <= 0) break;   /* offset dentro de diff */
    }

    /* out = start + offset */
    int carry=0;
    for(int i=31;i>=0;i--){
        int s=(int)out[i]+(int)g_range_start[i]+carry;
        out[i]=(uint8_t)(s&0xFF); carry=s>>8;
    }
    /* Red de seguridad: acotar al final del rango, no al inicio, para no
       reintroducir la clave repetida. */
    if(memcmp(out, g_range_end, 32)>0)
        memcpy(out, g_range_end, 32);
}

/* Entrega una coincidencia al baul cifrado, en el momento.
 *
 * Antes se escribia en files/coincidencias.txt, en claro y con la clave
 * privada, y la app lo pasaba al baul la proxima vez que se abria. Entre medias
 * la clave estaba en un fichero legible por cualquiera con acceso al
 * almacenamiento de la app (root, una copia por adb, una herramienta forense).
 * El motor no puede cifrar —el Keystore es de la capa Java—, asi que ahora
 * llama a HunterEngine.alHallar(), que la cifra y la guarda antes de que el
 * hilo siga buscando.
 *
 * @return true si el baul la ha guardado. */
static bool entregar_al_baul(const std::string &linea){
    if(!g_vm || !g_engine_cls || !g_al_hallar) return false;
    JNIEnv *env=nullptr;
    bool adjuntado=false;
    jint st=g_vm->GetEnv((void**)&env,JNI_VERSION_1_6);
    if(st==JNI_EDETACHED){
        if(g_vm->AttachCurrentThread(&env,nullptr)!=JNI_OK) return false;
        adjuntado=true;
    }else if(st!=JNI_OK) return false;
    bool ok=false;
    jstring js=env->NewStringUTF(linea.c_str());
    if(js){
        ok=env->CallStaticBooleanMethod(g_engine_cls,g_al_hallar,js)==JNI_TRUE;
        if(env->ExceptionCheck()){ env->ExceptionClear(); ok=false; }
        env->DeleteLocalRef(js);
    }
    /* Un hilo nativo que termina adjuntado tumba el proceso: se suelta aqui
       mismo, que es quien lo adjunto. */
    if(adjuntado) g_vm->DetachCurrentThread();
    return ok;
}

/* Guardar match */
static void save_match(const char *privhex, const char *addr, double btc, const char *wif, const char *extra){
    /* Primero a la lista, que es quien sabe si ya estaba.
     *
     * Lo de mirar si se repite no es cosmetico: el escaneo secuencial vuelve a
     * empezar al terminar el rango, asi que con un rango pequeno encuentra la
     * MISMA clave una y otra vez. Sin este filtro, cada vuelta anadia una
     * entrada a la lista y una llamada al baul, y la app se quedaba sin
     * memoria en minutos. Ver coincidencias.h. */
    std::ostringstream full;full<<"MATCH|ADDR:"<<addr<<"|BTC:"<<btc<<"|WIF:"<<wif<<"|HEX:"<<privhex;
    if(!coinc_add(&g_matches,full.str())) return;   /* ya estaba */

    /* El formato es el que lee MatchVault.deLinea(). */
    char btcs[32]; snprintf(btcs,sizeof(btcs),"%.8f",btc);
    std::string linea=std::string(extra)+" ADDR:"+addr+" BTC:"+btcs+" WIF:"+wif;
    if(!entregar_al_baul(linea)){
        /* Si el baul no ha podido (Keystore sin desbloquear tras reiniciar,
           app aun sin conectar) se guarda en memoria y la app la recoge con
           popPorGuardar(). En memoria y no en disco: es justo lo que se quiere
           evitar. */
        std::lock_guard<std::mutex> lk(g_por_guardar_mtx);
        g_por_guardar.push_back(linea);
    }
    std::ostringstream oss;oss<<"MATCH! "<<addr<<" "<<btc<<" BTC";
    add_log(oss.str());
}

/* =========================================================
   Worker BIP39 (modo 0)
   ========================================================= */
typedef struct{int64_t idx;char mn[256];uint8_t pk[PRIVKEY_BYTES];int pi;int tipo;}Hit;

/* ── CPU Affinity ── */
static int  g_big_cores[8]  = {4,5,6,7,-1,-1,-1,-1};
static int  g_n_big_cores   = 4;
static bool g_use_affinity  = false;


static void set_thread_affinity(int thread_idx) {
    if (!g_use_affinity) return;
    cpu_set_t cpuset;
    CPU_ZERO(&cpuset);
    int core = g_big_cores[thread_idx % g_n_big_cores];
    if (core >= 0) CPU_SET(core, &cpuset);
    sched_setaffinity(0, sizeof(cpu_set_t), &cpuset);
}

static void *worker_bip39_fn(void *arg){
    /* El índice del hilo llega en el argumento: antes se pasaba 0 literal y
       set_thread_affinity fijaba TODOS los hilos al mismo núcleo. */
    set_thread_affinity((int)(intptr_t)arg);
    secp256k1_context *ctx=secp256k1_context_create(SECP256K1_CONTEXT_SIGN);
    char mn[256]; uint8_t seed[64],h160[HASH160_BYTES];
    /* 4 rutas activas como mucho (RUTAS), no N_PATHS=9: PATHS lista 9 pero el worker sólo prueba cuatro. */
    Hit hits[LOCAL_BATCH*4]; int nhits=0; long local_done=0;
    while(!g_stop.load()){
        auto t0=std::chrono::high_resolution_clock::now();
        nhits=0; local_done=0;
        /* De dos en dos: con las instrucciones SHA-512 las dos PBKDF2 van
           entrelazadas (ver sha512.h); sin ellas es lo mismo que una y otra. */
        /* De cuatro en cuatro: con instrucciones SHA-512 las PBKDF2 van
           entrelazadas (2 o 4, lo que mida mejor sha512.cpp); sin ellas, una
           detras de otra. */
        for(int bi=0;bi<LOCAL_BATCH&&!g_stop.load();bi+=4){
            char mn2[4][256]; uint8_t seeds[4][64];
            const uint8_t *pw[4]; size_t pl[4];
            for(int q=0;q<4;q++){ gen_mnemonic(mn2[q],sizeof(mn2[q])); pw[q]=(const uint8_t*)mn2[q]; pl[q]=strlen(mn2[q]); }
            pbkdf2_sha512_x4(pw,pl,(const uint8_t*)"mnemonic",8,2048,seeds);
          for(int q=0;q<4;q++){
            strcpy(mn,mn2[q]); memcpy(seed,seeds[q],64);
            HDKey master; derive_master(seed,&master);
            const int paths=g_bip39_paths.load();
            /* bit0 m/44' (1...), bit1 m/84' (bc1q), bit2 m/49' (3...),
               bit3 m/86' (bc1p). Cada una: la hoja .../0'/0'/0/0. */
            static const struct { int bit, purpose, pi; } RUTAS[]={{1,44,0},{2,84,6},{4,49,5},{8,86,8}};
            for(const auto &r: RUTAS){
                if(!(paths&r.bit)) continue;
                HDKey a1,a2,a3,a4,hoja;
                derive_child(ctx,&master,0x80000000u+r.purpose,&a1);
                derive_child(ctx,&a1,0x80000000u+0,&a2);
                derive_child(ctx,&a2,0x80000000u+0,&a3);
                derive_child(ctx,&a3,0,&a4);
                derive_child(ctx,&a4,0,&hoja);
                int64_t ix=-1;
                if(r.purpose==86){
                    uint8_t p33[33],salida[32]; get_pub33(ctx,hoja.key,p33);
                    if(taproot_tweak_pubkey(ctx,p33+1,salida)) ix=buscar_p2tr(salida);
                }else{
                    pk_to_h160(ctx,hoja.key,h160);
                    if(r.purpose==49){
                        uint8_t red[22]={0x00,0x14}; memcpy(red+2,h160,20);
                        uint8_t sh[32],scr[20]; SHA256(red,22,sh); RIPEMD160(sh,32,scr);
                        ix=buscar_p2sh(scr);
                    }else ix=bsearch_h160(h160);
                }
                local_done++;
                if(ix>=0){ hits[nhits].idx=ix; strcpy(hits[nhits].mn,mn); memcpy(hits[nhits].pk,hoja.key,PRIVKEY_BYTES);
                           hits[nhits].pi=r.pi; hits[nhits].tipo=g_tipo_hallado; nhits++; }
            }
          }
        }
        double work_ms=std::chrono::duration<double,std::milli>(std::chrono::high_resolution_clock::now()-t0).count();
        int cpu=g_cpu_limit.load();
        if(cpu<100){double sl=work_ms*(100.0-cpu)/cpu;if(sl>0.5)std::this_thread::sleep_for(std::chrono::milliseconds((int)sl));}
        g_count.fetch_add(local_done);
        for(int i=0;i<nhits;i++){
            g_found.fetch_add(1);
            char addr[MAX_ADDR]={0},wif[60]={0},pkhex[65]={0};
            {   /* La direccion que de verdad esta en la lista, segun la ruta
                   y el tipo que coincidio (antes siempre la 1..., tambien
                   para m/84', cuya direccion es la bc1q). */
                uint8_t h160b[20]; pk_to_h160(ctx,hits[i].pk,h160b);
                int pi=hits[i].pi, t=hits[i].tipo;
                if(pi==5) h160_to_p2sh(h160b,addr);
                else if(pi==8){ uint8_t p33[33],sal[32]; get_pub33(ctx,hits[i].pk,p33);
                                if(taproot_tweak_pubkey(ctx,p33+1,sal)) xonly_to_p2tr(sal,addr); }
                else if(t==1 || (t<0 && pi==6)) h160_to_bech32(h160b,addr);
                else h160_to_addr(h160b,addr);
                pk_to_wif(hits[i].pk,wif);
            }
            for(int b=0;b<32;b++) sprintf(pkhex+b*2,"%02x",hits[i].pk[b]);
            double btc=0.0; /* sats not available in .bin format — check via Electrum */
            char extra[512]; snprintf(extra,sizeof(extra),"SEED:%s PATH:%s PRIV:%s%s",hits[i].mn,PATHS[hits[i].pi],pkhex,
                                      g_i9.d?" CHECK:8-byte-index":"");
            save_match(pkhex,addr,btc,wif,extra);
        }
    }
    secp256k1_context_destroy(ctx); return nullptr;
}

/* Callback para jac_batch: hash160 + check match por cada clave del batch */
struct PuzzleBatchCtx {
    uint8_t priv_base[32]; /* privkey del punto[0] */
    long    done;
};
static PuzzleBatchCtx g_pbctx;

/* Pool del puzzle: direcciones "testigo" (canarios) que el servidor siembra en el trozo del rango que
 * reparte. Encontrar sus claves demuestra que el trozo se barrió entero. Se apuntan aparte (no van al baúl,
 * no paran el motor: no valen nada). Pocas (<= 16) y se mira primero un prefijo de 4 bytes: apenas cuesta. */
static const int MAX_CANARIOS = 16;
static uint32_t g_can_pref[MAX_CANARIOS];
static uint8_t  g_can_h160[MAX_CANARIOS][20];
static std::atomic<int> g_n_can(0);
static std::mutex g_can_mtx;
static std::vector<std::string> g_can_hallados;   /* "h160hex:privhex" */

static void puzzle_h160(PuzzleBatchCtx *c, long idx, const uint8_t *h160){
    c->done++;
    int nc=g_n_can.load(std::memory_order_relaxed);
    if(nc){
        uint32_t pre; memcpy(&pre,h160,4);
        for(int k=0;k<nc;k++) if(pre==g_can_pref[k] && memcmp(h160,g_can_h160[k],20)==0){
            uint8_t pk[32]; memcpy(pk,c->priv_base,32);
            { uint64_t add=(uint64_t)idx; for(int b=31;b>=0&&add;b--){ uint64_t sm=(uint64_t)pk[b]+(add&0xFF); pk[b]=(uint8_t)sm; add=(add>>8)+(sm>>8); } }
            char t[20*2+1+64+1]; int n=0;
            for(int b=0;b<20;b++) n+=snprintf(t+n,sizeof(t)-n,"%02x",h160[b]);
            t[n++]=':'; for(int b=0;b<32;b++) n+=snprintf(t+n,sizeof(t)-n,"%02x",pk[b]);
            std::lock_guard<std::mutex> lk(g_can_mtx);
            if(g_can_hallados.size()<256) g_can_hallados.push_back(t);
        }
    }
    int match=0;
    if(g_has_target){
        if(memcmp(h160,g_target_h160,HASH160_BYTES)==0) match=1;
    } else if(g_csv_loaded.load()){
        int64_t i=bsearch_h160(h160);
        if(i>=0){match=1;}  /* sats not in .bin */
    }
    /* Con objetivo unico, solo el PRIMER hilo que lo encuentra lo guarda.
       Varios hilos pueden estar en el mismo rango diminuto (los primeros
       puzzles) a la vez, y antes de que parar_motor() llegara a todos cada
       uno guardaba y avisaba: "WALLET FOUND (3 total)" con el puzzle #1. */
    if(match && g_has_target && g_objetivo_hallado.exchange(1)) match=0;
    if(match){
        g_found.fetch_add(1);
        /* Reconstruir privkey = base + idx */
        uint8_t privkey[32]; memcpy(privkey,c->priv_base,32);
        { uint64_t add=(uint64_t)idx;             /* base + idx, con acarreo */
          for(int b=31;b>=0&&add;b--){ uint64_t sm=(uint64_t)privkey[b]+(add&0xFF); privkey[b]=(uint8_t)sm; add=(add>>8)+(sm>>8); } }
        char addr[MAX_ADDR]={0},wif[60]={0},pkhex[65]={0};
        if(g_tipo_hallado==1) h160_to_bech32(h160,addr); else h160_to_addr(h160,addr);
        pk_to_wif(privkey,wif);
        for(int b=0;b<32;b++) sprintf(pkhex+b*2,"%02x",privkey[b]);
        double btc=0.0; /* check via Electrum */
        char extra[160]; snprintf(extra,sizeof(extra),"PRIV:%s%s",pkhex,g_i9.d?" CHECK:8-byte-index":"");
        save_match(pkhex,addr,btc,wif,extra);
        /* Sin la clave. Este log lo ensena la pantalla de Debug y su boton
           "Copy" lo manda al portapapeles: la clave privada del puzzle
           resuelto iba entera. La clave ya viaja por save_match al baul
           cifrado, que es el unico sitio donde tiene que estar. */
        add_log(std::string("*** PUZZLE SOLVED *** ADDR:")+addr+" (key saved to the vault)");
        /* SE ACABO.
         *
         * Con un objetivo unico —que es lo que hay en modo puzzle— encontrarlo
         * es el final del trabajo. Antes no paraba nadie: el escaneo secuencial
         * llega al final del rango, vuelve a empezar, y encuentra la MISMA clave
         * otra vez. Con el puzzle #1, que tiene una sola clave, eso son cientos
         * de miles de "PUZZLE SOLVED" por minuto y el movil calentando para
         * nada. Visto en pantalla: 409.494 coincidencias de la misma clave.
         *
         * Con un CSV cargado es al reves —hay muchas direcciones y encontrar una
         * no agota la lista— asi que solo se para cuando el objetivo es unico. */
        g_objetivo_hallado.store(1);
        parar_motor();
    }
}
/* Para esc_grupo: la clave es base + g*ESC_GRUPO + ESC_M + j. Lo que se sale
 * del lote (el final del rango) se ignora. */
struct PuzzleGrupoCtx { PuzzleBatchCtx *pb; long g, cuenta; };
static void puzzle_visto(const uint8_t *h160, int j, int, void *raw){
    PuzzleGrupoCtx *c=(PuzzleGrupoCtx*)raw;
    long idx=c->g*ESC_GRUPO+ESC_M+j;
    if(idx<0 || idx>=c->cuenta) return;
    puzzle_h160(c->pb,idx,h160);
}



/* =========================================================
   RAW KEY WORKER - modo 2
   Claves al azar: cada hilo parte de una al azar y recorre grupos de
   ESC_GRUPO claves de curva, seis claves publicas por punto (escaner_raw.h).
   ========================================================= */
static EscTabla g_esc_tabla;
static std::once_flag g_esc_tabla_hecha;

struct RawCtx {
    secp256k1_context *ctx;
    uint8_t kc[32];              /* clave del centro del grupo en curso */
};

static void raw_visto(const uint8_t *h160, int j, int v, void *raw){
    int match=0;
    if(g_has_target){
        if(memcmp(h160, g_target_h160, HASH160_BYTES)==0) match=1;
    } else if(g_csv_loaded.load()){
        if(bsearch_h160(h160)>=0) match=1;
    }
    if(match && g_has_target && g_objetivo_hallado.exchange(1)) match=0;  /* ver puzzle_h160 */
    if(!match) return;
    RawCtx *c=(RawCtx*)raw;
    uint8_t pk[32];
    if(!esc_clave(c->ctx,c->kc,j,v,pk)) return;
    g_found.fetch_add(1);
    char addr[MAX_ADDR]={0},wif[60]={0},pkhex[65]={0};
    if(g_tipo_hallado==1) h160_to_bech32(h160,addr); else h160_to_addr(h160,addr);
    pk_to_wif(pk,wif);
    for(int b=0;b<32;b++) sprintf(pkhex+b*2,"%02x",pk[b]);
    char extra[160]; snprintf(extra,sizeof(extra),"RAW:%s%s",pkhex,g_i9.d?" CHECK:8-byte-index":"");
    save_match(pkhex,addr,0.0,wif,extra);
    add_log(std::string("*** RAW MATCH *** ADDR:")+addr);
    /* Igual que en modo puzzle: con objetivo unico, encontrarlo es el final.
       Con CSV no, que hay muchas direcciones. */
    if(g_has_target){ g_objetivo_hallado.store(1); parar_motor(); }
}

static void *worker_rawkey_fn(void *arg){
    /* El índice del hilo llega en el argumento: antes se pasaba 0 literal y
       set_thread_affinity fijaba TODOS los hilos al mismo núcleo. */
    set_thread_affinity((int)(intptr_t)arg);
    secp256k1_context *ctx = secp256k1_context_create(SECP256K1_CONTEXT_SIGN);
    if(!ctx) return nullptr;
    std::call_once(g_esc_tabla_hecha,[]{ esc_tabla_crear(&g_esc_tabla); });
    fe_t *dx=(fe_t*)malloc((ESC_M+1)*sizeof(fe_t));
    fe_t *pfx=(fe_t*)malloc((ESC_M+1)*sizeof(fe_t));
    if(!dx||!pfx){ free(dx); free(pfx); secp256k1_context_destroy(ctx); return nullptr; }

    RawCtx rc; rc.ctx=ctx;
    uint8_t paso[32]={0}; paso[30]=(uint8_t)(ESC_GRUPO>>8); paso[31]=(uint8_t)ESC_GRUPO;
    fe_t cx,cy;
    auto nuevo_centro=[&]{
        XR128 rng; xr_init(&rng);
        do{
            for(int i=0;i<4;i++){ uint64_t r=xr_next(&rng); memcpy(rc.kc+8*i,&r,8); }
        }while(!secp256k1_ec_seckey_verify(ctx,rc.kc));
        secp256k1_pubkey pk; (void)secp256k1_ec_pubkey_create(ctx,&pk,rc.kc);
        uint8_t p65[65]; size_t l=65;
        secp256k1_ec_pubkey_serialize(ctx,p65,&l,&pk,SECP256K1_EC_UNCOMPRESSED);
        JP P; jp_from_affine(&P,p65); memcpy(cx,P.x,32); memcpy(cy,P.y,32);
    };
    nuevo_centro();

    while(!g_stop.load()){
        auto t0 = std::chrono::high_resolution_clock::now();
        /* Unos cuantos grupos por vuelta: cada uno son 6150 claves. */
        long hechas=0;
        for(int g=0; g<8 && !g_stop.load(); g++){
            if(!esc_grupo(&g_esc_tabla,cx,cy,dx,pfx,raw_visto,&rc)){ nuevo_centro(); continue; }
            hechas+=6L*ESC_GRUPO;
            if(!secp256k1_ec_seckey_tweak_add(ctx,rc.kc,paso)) nuevo_centro();
        }
        g_count.fetch_add(hechas);

        {std::lock_guard<std::mutex> lk(g_last_key_mutex);
         memcpy(g_last_key, rc.kc, 32);}

        double work_ms = std::chrono::duration<double,std::milli>(
            std::chrono::high_resolution_clock::now()-t0).count();
        int cpu = g_cpu_limit.load();
        if(cpu<100){
            double sl=work_ms*(100.0-cpu)/cpu;
            if(sl>0.5) std::this_thread::sleep_for(
                std::chrono::milliseconds((int)sl));
        }
    }

    free(dx); free(pfx);
    secp256k1_context_destroy(ctx);
    return nullptr;
}


static void *worker_puzzle_fn(void *arg){
    /* El índice del hilo llega en el argumento: antes se pasaba 0 literal y
       set_thread_affinity fijaba TODOS los hilos al mismo núcleo. */
    set_thread_affinity((int)(intptr_t)arg);
    secp256k1_context *ctx = secp256k1_context_create(
        SECP256K1_CONTEXT_SIGN | SECP256K1_CONTEXT_VERIFY);
    if(!ctx) return nullptr;

    const int MAX_SAFE = JAC_BATCH;
    std::call_once(g_esc_tabla_hecha,[]{ esc_tabla_crear(&g_esc_tabla); });
    fe_t *dx=(fe_t*)malloc((ESC_M+1)*sizeof(fe_t));
    fe_t *pfxg=(fe_t*)malloc((ESC_M+1)*sizeof(fe_t));
    if(!dx||!pfxg){ free(dx); free(pfxg); secp256k1_context_destroy(ctx); return nullptr; }

    XR128 rng; xr_init(&rng);

    while(!g_stop.load()){
        auto t0 = std::chrono::high_resolution_clock::now();

        int cur_batch = g_batch_size.load();
        if(cur_batch < 1) cur_batch = 1;
        if(cur_batch > MAX_SAFE) cur_batch = MAX_SAFE;

        /* Generar clave base - aleatorio o secuencial */
        uint8_t privkey[32];
        std::string inicio_lote;
        const bool secuencial = g_sequential.load()!=0;
        if(secuencial) {
            /* Modo secuencial: tomar posición actual y avanzar batch */
            std::unique_lock<std::mutex> lk(g_seq_mutex);
            memcpy(privkey, g_seq_pos, 32);
            /* ¿Pasado el fin? Ya no hay nada que repartir. */
            if(g_seq_agotado.load() || memcmp(privkey, g_range_end, 32) > 0) {
                g_seq_agotado.store(1);
                bool ultimo=(g_seq_en_curso.load()==0);
                lk.unlock();
                // Con una parada en curso otro hilo puede haber dejado su lote a medias: no es «rango completo».
                if(ultimo && !g_stop.load()){ g_rango_completo.store(1); add_log("Block done: range scanned end to end"); parar_motor(); }
                break;
            }
            g_seq_en_curso.fetch_add(1);
            inicio_lote.assign((const char*)privkey, 32);
            g_en_vuelo[inicio_lote]++;
            /* Avanzar la posición para el siguiente hilo.
               Antes se releía g_batch_size aquí: si el usuario movía el slider
               entre las dos lecturas, el avance no coincidía con lo que este
               hilo iba a procesar y quedaban claves sin escanear o repetidas.
               Se usa cur_batch, el mismo valor con el que se construye el lote.
               Además el avance era un bucle de cur_batch incrementos de 32
               bytes CON EL MUTEX TOMADO — con lotes de 16000 eso serializaba a
               todos los hilos. Ahora es una suma con acarreo, O(32). */
            uint64_t add = (uint64_t)cur_batch;
            for(int b = 31; b >= 0 && add; b--){
                uint64_t sum = (uint64_t)g_seq_pos[b] + (add & 0xFF);
                g_seq_pos[b] = (uint8_t)(sum & 0xFF);
                add = (add >> 8) + (sum >> 8);
            }
        } else {
            gen_privkey_fast(privkey, &rng);
        }
        if(!secp256k1_ec_seckey_verify(ctx, privkey))
            memcpy(privkey, g_range_start, 32);

        {std::lock_guard<std::mutex> lk(g_last_key_mutex);
         memcpy(g_last_key, privkey, 32);}

        /* Cuantas claves de este lote caben antes del final del rango. */
        long cuenta=cur_batch;
        {
            sc_t fin,ini,dif; sc_from_be32(fin,g_range_end); sc_from_be32(ini,privkey);
            if(!sc_sub(dif,fin,ini)) cuenta=1;
            else if(!dif[1]&&!dif[2]&&!dif[3]&&dif[0]<(uint64_t)cur_batch) cuenta=(long)dif[0]+1;
        }

        /* Grupos de ESC_GRUPO claves con centro en base+ESC_M, base+ESC_M+
           ESC_GRUPO... (escaner_raw.h): una inversion por lotes para C+iG y
           C-iG a la vez, y hash160 de cuatro en cuatro. */
        PuzzleBatchCtx pctx;
        memcpy(pctx.priv_base, privkey, 32);
        pctx.done = 0;
        PuzzleGrupoCtx gc; gc.pb=&pctx; gc.cuenta=cuenta;
        long ngrupos=(cuenta+ESC_GRUPO-1)/ESC_GRUPO;
        fe_t cx,cy; bool hay_centro=false;
        long g=0;
        for(; g<ngrupos && !g_stop.load(); g++){
            gc.g=g;
            if(!hay_centro){
                /* centro = base + g*ESC_GRUPO + ESC_M, con una multiplicacion */
                uint8_t kc[32]; memcpy(kc,privkey,32);
                uint64_t add=(uint64_t)(g*ESC_GRUPO+ESC_M);
                for(int b2=31;b2>=0&&add;b2--){ uint64_t sm=(uint64_t)kc[b2]+(add&0xFF); kc[b2]=(uint8_t)sm; add=(add>>8)+(sm>>8); }
                secp256k1_pubkey pk;
                if(!secp256k1_ec_pubkey_create(ctx,&pk,kc)) break;
                uint8_t p65[65]; size_t l=65;
                secp256k1_ec_pubkey_serialize(ctx,p65,&l,&pk,SECP256K1_EC_UNCOMPRESSED);
                JP P; jp_from_affine(&P,p65); memcpy(cx,P.x,32); memcpy(cy,P.y,32);
                hay_centro=true;
            }
            if(esc_grupo(&g_esc_tabla,cx,cy,dx,pfxg,puzzle_visto,&gc,0)) continue;
            /* Centro en +-iG: rangos diminutos (los primeros puzzles). Ese
               grupo, clave a clave. */
            for(long k=0;k<ESC_GRUPO;k++){
                long idx=g*ESC_GRUPO+k; if(idx>=cuenta) break;
                uint8_t kk[32]; memcpy(kk,privkey,32);
                uint64_t add=(uint64_t)idx;
                for(int b2=31;b2>=0&&add;b2--){ uint64_t sm=(uint64_t)kk[b2]+(add&0xFF); kk[b2]=(uint8_t)sm; add=(add>>8)+(sm>>8); }
                secp256k1_pubkey pk; if(!secp256k1_ec_pubkey_create(ctx,&pk,kk)) continue;
                uint8_t p33[33]; size_t l=33;
                secp256k1_ec_pubkey_serialize(ctx,p33,&l,&pk,SECP256K1_EC_COMPRESSED);
                uint8_t h[20]; hash160_inline(p33,h); puzzle_h160(&pctx,idx,h);
            }
            hay_centro=false;
        }
        // Con una parada a mitad de lote sólo cuentan los grupos hechos (antes se sumaba el lote entero).
        const bool lote_completo=(g>=ngrupos);
        long actual=lote_completo ? cuenta : std::min<long>(cuenta, g*(long)ESC_GRUPO);

        g_count.fetch_add(actual);
        if(secuencial && lote_completo){
            std::lock_guard<std::mutex> lk2(g_seq_mutex);
            auto it=g_en_vuelo.find(inicio_lote);
            if(it!=g_en_vuelo.end() && --it->second<=0) g_en_vuelo.erase(it);
        }
        if(secuencial){
            /* El ultimo lote en terminar, con el rango ya repartido, cierra. */
            int quedan=g_seq_en_curso.fetch_sub(1)-1;
            if(quedan==0 && g_seq_agotado.load() && !g_stop.load()){
                g_rango_completo.store(1);
                add_log("Block done: range scanned end to end");
                parar_motor();
            }
        }

        double work_ms = std::chrono::duration<double,std::milli>(
            std::chrono::high_resolution_clock::now() - t0).count();
        int cpu = g_cpu_limit.load();
        if(cpu < 100){
            double sl = work_ms * (100.0 - cpu) / cpu;
            if(sl > 0.5)
                std::this_thread::sleep_for(
                    std::chrono::milliseconds((int)sl));
        }
    }

    free(dx); free(pfxg);
    secp256k1_context_destroy(ctx);
    return nullptr;
}


static pthread_t g_workers[MAX_THREADS];
static int g_active=0;
static std::atomic<bool> g_arrancando(false);   /* startHunting está creando hilos: la parada espera */

/* =========================================================
   CSV loader
   ========================================================= */
static void i9_progreso(uint64_t h,uint64_t n){
    snprintf(g_load_status,sizeof(g_load_status),"Indexing %.0f%%",100.0*(double)h/(double)(n?n:1));
}

static void* load_bin_fn(void*) {
    g_loading.store(true); g_csv_loaded.store(false);
    snprintf(g_load_status,sizeof(g_load_status),"Loading .bin...");
    add_log(std::string("BIN path: ")+g_csv_path);
    /* Primero, el indice de 9 bytes (tipo + 8 bytes de hash, ordenado, sin
       cabecera). Si no lo es, el formato de siempre. */
    {
        Indice9 nuevo;
        if(i9_abrir(&nuevo,g_csv_path,i9_progreso)){
            if(g_h160){free(g_h160);g_h160=nullptr;} g_total=0;
            if(g_xonly){free(g_xonly);g_xonly=nullptr;} g_total_tr=0;
            if(g_bloom.bits) bloom_free(&g_bloom);
            if(g_bloom_tr.bits) bloom_free(&g_bloom_tr);
            i9_cerrar(&g_i9); g_i9=nuevo;
            g_total=g_i9.n;
            snprintf(g_load_status,sizeof(g_load_status),
                     "Ready: %.1fM | 1:%.1fM bc1q:%.1fM 3:%.1fM bc1p/wsh:%.1fM",
                     g_i9.n/1e6,g_i9.por_tipo[0]/1e6,g_i9.por_tipo[1]/1e6,g_i9.por_tipo[2]/1e6,g_i9.por_tipo[3]/1e6);
            add_log(std::string("9-byte index: ")+g_load_status+" | bloom "+
                    std::to_string(g_i9.nbloques*64/1024/1024)+"MB, file mapped (not copied)");
            g_csv_loaded.store(true); g_loading.store(false);
            return nullptr;
        }
    }
    i9_cerrar(&g_i9);
    int fd=open(g_csv_path,O_RDONLY);
    if(fd<0){snprintf(g_load_status,sizeof(g_load_status),"Error: cannot open .bin");g_loading.store(false);return nullptr;}
    struct stat st; fstat(fd,&st); size_t fsz=(size_t)st.st_size;
    if(fsz<8){snprintf(g_load_status,sizeof(g_load_status),"Error: .bin too small");close(fd);g_loading.store(false);return nullptr;}
    void* mapped=mmap(nullptr,fsz,PROT_READ,MAP_PRIVATE,fd,0); close(fd);
    if(mapped==MAP_FAILED){snprintf(g_load_status,sizeof(g_load_status),"Error: mmap failed");g_loading.store(false);return nullptr;}
    madvise(mapped,fsz,MADV_SEQUENTIAL);
    uint64_t n; memcpy(&n,mapped,8);
    add_log("BIN n="+std::to_string(n)+" fsz="+std::to_string(fsz));
    /* n viene del fichero: 8+n*20 desbordaba con un n enorme (p. ej.
       0x199999999999999A da 8) y pasaba la comprobación, con malloc(8) y lecturas
       fuera del montón. Se compara por división, que no desborda. */
    if(n==0 || n>(uint64_t)(fsz-8)/HASH160_BYTES){snprintf(g_load_status,sizeof(g_load_status),"Error: .bin truncated n=%llu",(unsigned long long)n);munmap(mapped,fsz);g_loading.store(false);return nullptr;}
    if(g_h160){free(g_h160);g_h160=nullptr;}g_total=0;
    if(g_xonly){free(g_xonly);g_xonly=nullptr;}g_total_tr=0;
    if(g_bloom.bits){bloom_free(&g_bloom);g_bloom.bits=nullptr;g_bloom.nbits=0;}
    if(g_bloom_tr.bits){bloom_free(&g_bloom_tr);g_bloom_tr.bits=nullptr;g_bloom_tr.nbits=0;}
    g_h160=(uint8_t*)malloc(n*HASH160_BYTES);
    if(!g_h160){snprintf(g_load_status,sizeof(g_load_status),"Error: OOM");munmap(mapped,fsz);g_loading.store(false);return nullptr;}
    memcpy(g_h160,(uint8_t*)mapped+8,n*HASH160_BYTES);
    munmap(mapped,fsz); g_total=n;
    snprintf(g_load_status,sizeof(g_load_status),"Building bloom...");
    g_bloom=bloom_create(g_total);
    for(uint64_t i=0;i<g_total;i++) bloom_set(&g_bloom,g_h160+i*HASH160_BYTES);
    add_log("Bloom: "+std::to_string(g_bloom.nbits/8/1024/1024)+"MB");
    snprintf(g_load_status,sizeof(g_load_status),"Ready: %.1fM | %.0fMB",(double)n/1e6,(double)(n*HASH160_BYTES)/1e6);
    g_csv_loaded.store(true); g_loading.store(false);
    add_log(std::string("BIN loaded: ")+g_load_status);
    return nullptr;
}


static void *load_fn(void *){
    g_loading.store(true);snprintf(g_load_status,sizeof(g_load_status),"Opening CSV...");
    add_log(std::string("PATH:")+g_csv_path);
    {size_t pl=strlen(g_csv_path);if(pl>4&&strcmp(g_csv_path+pl-4,".bin")==0){add_log("DETECTED BIN");return load_bin_fn(nullptr);}add_log("NOT BIN pl="+std::to_string(pl));}
    FILE *f=fopen(g_csv_path,"r");
    if(!f){snprintf(g_load_status,sizeof(g_load_status),"Error: could not open file");g_loading.store(false);return nullptr;}
    if(g_h160){free(g_h160);g_h160=nullptr;}g_total=0;g_csv_loaded.store(false);
    i9_cerrar(&g_i9);
    if(g_xonly){free(g_xonly);g_xonly=nullptr;}g_total_tr=0;
    if(g_bloom_tr.bits){bloom_free(&g_bloom_tr);}
    LE *tmp=(LE*)malloc(MAX_CSV_ROWS*sizeof(LE));
    if(!tmp){snprintf(g_load_status,sizeof(g_load_status),"Error: out of memory");fclose(f);g_loading.store(false);return nullptr;}
    char line[MAX_LINE],*fields[8];
    if(!fgets(line,sizeof(line),f)){fclose(f);free(tmp);g_loading.store(false);return nullptr;}
    if(strchr(line,';'))g_sep=';';else if(strchr(line,'\t'))g_sep='\t';else g_sep=',';
    int ca=0;
    {
        char hdr[MAX_LINE];strncpy(hdr,line,MAX_LINE-1);hdr[MAX_LINE-1]='\0';int n=split_line(hdr,fields,8);
        bool hay_direccion=false;
        for(int i=0;i<n;i++){
            trim_str(fields[i]);
            if(!strcmp(fields[i],"address"))ca=i;
            uint8_t h[20];
            if(addr_to_h160(fields[i],h)||(fields[i][0]=='b'&&fields[i][1]=='c'&&fields[i][2]=='1'))hay_direccion=true;
        }
        /* Un CSV sin cabecera empieza ya por una dirección: se vuelve al principio para no perderla. */
        if(hay_direccion&&ca==0&&strcmp(fields[0],"address")!=0) rewind(f);
    }
    uint64_t rows=0,ok=0,skip=0;
    while(fgets(line,sizeof(line),f)&&ok<MAX_CSV_ROWS){
        rows++;
        /* strncpy no pone el terminador si la línea (o el campo) llena el búfer:
           split_line y trim_str seguían leyendo más allá de la pila. */
        char tl[MAX_LINE];strncpy(tl,line,MAX_LINE-1);tl[MAX_LINE-1]='\0';int n=split_line(tl,fields,8);if(n<=ca){skip++;continue;}
        char addr[MAX_ADDR];strncpy(addr,fields[ca],MAX_ADDR-1);addr[MAX_ADDR-1]='\0';trim_str(addr);if(!addr[0]){skip++;continue;}
        uint8_t h160[HASH160_BYTES];if(!addr_to_h160(addr,h160)){skip++;continue;}
        memcpy(tmp[ok].h,h160,HASH160_BYTES);ok++;
        if(rows%1000000==0)snprintf(g_load_status,sizeof(g_load_status),"Leyendo %.0fM... OK:%llu",(double)rows/1e6,(unsigned long long)ok);
    }
    fclose(f);
    snprintf(g_load_status,sizeof(g_load_status),"Ordenando %llu entradas...",(unsigned long long)ok);
    qsort(tmp,ok,sizeof(LE),cmp_le);
    g_h160=(uint8_t*)malloc(ok*HASH160_BYTES);
    if(!g_h160){snprintf(g_load_status,sizeof(g_load_status),"Error: out of memory");free(tmp);g_loading.store(false);return nullptr;}
    for(uint64_t i=0;i<ok;i++){memcpy(g_h160+i*HASH160_BYTES,tmp[i].h,HASH160_BYTES);}
    free(tmp);g_total=ok;
    snprintf(g_load_status,sizeof(g_load_status),"Listo: %.1fM dir | %.2f GB",(double)ok/1e6,ok*20.0/1e9);
    /* Sort p2tr xonly array */
    if(g_xonly && g_total_tr>1){
        qsort(g_xonly, g_total_tr, 32, [](const void *a,const void *b){return memcmp(a,b,32);});
    }
    /* Build bloom for p2tr */
    if(g_bloom_tr.bits){bloom_free(&g_bloom_tr);}
    if(g_xonly && g_total_tr>0){
        g_bloom_tr=bloom_create(g_total_tr);
        for(uint64_t bi=0;bi<g_total_tr;bi++) bloom_set(&g_bloom_tr,g_xonly+bi*32);
    }
    add_log("P2TR loaded: "+std::to_string(g_total_tr)+" taproot entries");
    /* Build bloom filter */
    if(g_bloom.bits){bloom_free(&g_bloom);}
    g_bloom=bloom_create(g_total);
    for(uint64_t bi=0;bi<g_total;bi++) bloom_set(&g_bloom,g_h160+bi*HASH160_BYTES);
    add_log("Bloom filter ready: "+std::to_string(g_bloom.nbits/8/1024/1024)+"MB for "+std::to_string(g_total)+" entries");
    g_csv_loaded.store(true);g_loading.store(false);
    add_log(std::string("CSV ready: ")+g_load_status);
    return nullptr;
}

/* =========================================================
   JNI exports
   ========================================================= */
extern "C" {

JNIEXPORT void JNICALL
Java_com_hunter_btc_HunterEngine_loadCsv(JNIEnv *env,jobject,jstring path){
    /* La carga libera y vuelve a reservar (o desmapea) g_h160, el bloom y el
       índice que leen los hilos del escáner. Con el escáner en marcha eso era
       leer memoria liberada; y dos cargas seguidas liberaban lo mismo dos
       veces. Se rechaza mientras corre, y la carga se reserva ANTES de lanzar
       el hilo (no dentro), para que una segunda llamada vea que ya hay una. */
    if(g_running.load()){
        snprintf(g_load_status,sizeof(g_load_status),"Stop the scan before loading another dataset");
        return;
    }
    bool libre=false;
    if(!g_loading.compare_exchange_strong(libre,true)){
        snprintf(g_load_status,sizeof(g_load_status),"A dataset is already loading");
        return;
    }
    const char *p=path?env->GetStringUTFChars(path,nullptr):nullptr;
    if(!p){ g_loading.store(false); return; }
    strncpy(g_csv_path,p,sizeof(g_csv_path)-1); g_csv_path[sizeof(g_csv_path)-1]='\0';
    env->ReleaseStringUTFChars(path,p);
    pthread_t t;
    if(pthread_create(&t,nullptr,load_fn,nullptr)!=0){ g_loading.store(false); return; }
    pthread_detach(t);
}

/* Se llama al cargar la libreria, desde el hilo de System.loadLibrary y con el
   cargador de clases de la app: es el unico momento en que FindClass encuentra
   HunterEngine. */
JNIEXPORT jint JNICALL JNI_OnLoad(JavaVM *vm, void *){
    g_vm=vm;
    JNIEnv *env=nullptr;
    if(vm->GetEnv((void**)&env,JNI_VERSION_1_6)!=JNI_OK) return JNI_VERSION_1_6;
    jclass c=env->FindClass("com/hunter/btc/HunterEngine");
    if(c){
        g_engine_cls=(jclass)env->NewGlobalRef(c);
        g_al_hallar=env->GetStaticMethodID(c,"alHallar","(Ljava/lang/String;)Z");
        g_tr_terminado=env->GetStaticMethodID(c,"taprootTerminado","(Z)V");
        env->DeleteLocalRef(c);
    }
    if(env->ExceptionCheck()){
        env->ExceptionClear();
        g_al_hallar=nullptr;
        g_tr_terminado=nullptr;
    }
    return JNI_VERSION_1_6;
}

/* Saca un hallazgo que no se pudo entregar al baul, o "" si no queda. */
JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_popPorGuardar(JNIEnv *env,jobject){
    std::lock_guard<std::mutex> lk(g_por_guardar_mtx);
    if(g_por_guardar.empty()) return env->NewStringUTF("");
    std::string s=g_por_guardar.front(); g_por_guardar.pop_front();
    return env->NewStringUTF(s.c_str());
}

/* Devuelve uno que la app no pudo guardar, para que no se pierda. */
JNIEXPORT void JNICALL
Java_com_hunter_btc_HunterEngine_devolverPorGuardar(JNIEnv *env,jobject,jstring l){
    const char *p=env->GetStringUTFChars(l,nullptr);
    if(!p) return;
    {
        std::lock_guard<std::mutex> lk(g_por_guardar_mtx);
        g_por_guardar.push_front(std::string(p));
    }
    env->ReleaseStringUTFChars(l,p);
}

JNIEXPORT void JNICALL
Java_com_hunter_btc_HunterEngine_setMode(JNIEnv *,jobject,jint mode){
    g_mode.store(mode);
}



JNIEXPORT void JNICALL
Java_com_hunter_btc_HunterEngine_setRange(JNIEnv *env,jobject,jstring start,jstring end){
    /* Los hilos leen g_range_* sin cerrojo: cambiarlo con el motor en marcha
       daba claves fuera del rango elegido. Con el motor parado, sin problema. */
    if(g_running.load()){ add_log("setRange ignored: the engine is running"); return; }
    const char *s=start?env->GetStringUTFChars(start,nullptr):nullptr;
    const char *e=end?env->GetStringUTFChars(end,nullptr):nullptr;
    if(!s||!e){ if(s) env->ReleaseStringUTFChars(start,s); if(e) env->ReleaseStringUTFChars(end,e); return; }
    hex_to_bytes32(s,g_range_start);
    hex_to_bytes32(e,g_range_end);
    env->ReleaseStringUTFChars(start,s);
    env->ReleaseStringUTFChars(end,e);
    precompute_range();
    /* El secuencial empieza SIEMPRE en el principio del rango nuevo. Antes la
       posicion solo se ponia al tocar el selector, asi que tras cambiar de
       bloque seguia donde se quedo el anterior (o en 0). */
    { std::lock_guard<std::mutex> lk(g_seq_mutex); memcpy(g_seq_pos,g_range_start,32); }
}

JNIEXPORT void JNICALL
Java_com_hunter_btc_HunterEngine_startHunting(JNIEnv *,jobject,jint threads,jint cpuLimit){
    install_crash_handlers();
    if(g_stopping.load())return;   /* workers de la sesión anterior aún vivos */
    if(g_loading.load())return;    /* el dataset se está cargando: g_h160 cambia */
    if(!g_csv_loaded.load()&&g_mode.load()!=1&&g_mode.load()!=2)return;
    /* Se reserva el motor de forma atómica: antes se miraba g_running aquí y se
       ponía a true más abajo, y dos llamadas a la vez (la pantalla y el
       watchdog) arrancaban dos tandas de hilos sobre el mismo g_workers[]. */
    { bool libre=false; if(!g_running.compare_exchange_strong(libre,true)) return; }
    g_nthreads.store(threads);g_cpu_limit.store(cpuLimit);
    g_stop.store(false);g_count.store(0);g_found.store(0);g_wps.store(0);
    g_objetivo_hallado.store(0);
    g_seq_en_curso.store(0); g_seq_agotado.store(0); g_rango_completo.store(0);
    { std::lock_guard<std::mutex> lk(g_seq_mutex); memcpy(g_seq_pos,g_range_start,32); g_en_vuelo.clear(); }
    g_last_count=0;g_last_wps_t=time(nullptr);
    g_start_time=time(nullptr);
    int n=threads>MAX_THREADS?MAX_THREADS:threads;
    void *(*fn)(void*) = (g_mode.load()==1) ? worker_puzzle_fn :
                          (g_mode.load()==2) ? worker_rawkey_fn : worker_bip39_fn;
    /* Se pasaba nullptr, así que ningún worker conocía su índice y todos
       acababan compitiendo por un único núcleo. */
    // Mientras se crean los hilos, la parada espera: un worker que acierta de inmediato (puzzle #1) llamaba a
    // parar_motor con g_active aún sin fijar, el joiner no recogía a nadie y se quedaban hilos sueltos. Y si
    // pthread_create falla, no se une un pthread_t que nunca existió.
    g_arrancando.store(true);
    int creados=0;
    for(int i=0;i<n;i++){
        if(pthread_create(&g_workers[i],nullptr,fn,(void*)(intptr_t)i)!=0) break;
        creados++;
    }
    g_active=creados;
    g_arrancando.store(false);
    if(creados==0){
        g_running.store(false);
        add_log("Could not start any worker thread");
        return;
    }
    if(creados<n) add_log("Only "+std::to_string(creados)+" of "+std::to_string(n)+" worker threads could start");
    n=creados;
    const char *modeStr=(g_mode.load()==1)?"PUZZLE":(g_mode.load()==2)?"RAWKEY":"BIP39";
    add_log(std::string("Started | mode:")+modeStr+" | threads:"+std::to_string(n)+" | CPU:"+std::to_string(cpuLimit)+"%");
}

/* Parar de verdad.
 *
 * Poner g_stop a mano NO basta: los hilos salen del bucle, si, pero nadie los
 * recoge y g_running se queda en true. Desde fuera eso se ve como un motor que
 * ha dejado de trabajar y sigue diciendo que trabaja: el boton se queda en
 * rojo y el reloj corriendo. Paso de verdad al hacer que el motor se parara
 * solo al encontrar el objetivo.
 *
 * Esta es la secuencia entera, y la usan los dos sitios que paran: el boton y
 * el hallazgo del objetivo. */
static void parar_motor(){
    if(!g_running.load())return;
    /* Idempotente: si ya se está parando, no montar otro joiner. */
    bool expected=false;
    if(!g_stopping.compare_exchange_strong(expected,true))return;
    g_stop.store(true);
    std::thread([]{
        while(g_arrancando.load()) std::this_thread::sleep_for(std::chrono::milliseconds(1));
        for(int i=0;i<g_active;i++) pthread_join(g_workers[i],nullptr);
        g_running.store(false);g_active=0;
        g_stopping.store(false);
        add_log("Stopped | total:"+std::to_string(g_count.load())+" | matches:"+std::to_string(g_found.load()));
    }).detach();
}

JNIEXPORT void JNICALL
Java_com_hunter_btc_HunterEngine_stopHunting(JNIEnv *,jobject){
    parar_motor();
}

/* ¿Hay una parada en curso? La UI lo usa para no aceptar pulsaciones mientras
   los workers todavía no han terminado. */
JNIEXPORT jboolean JNICALL
Java_com_hunter_btc_HunterEngine_isStopping(JNIEnv *,jobject){return (jboolean)g_stopping.load();}

JNIEXPORT void JNICALL
Java_com_hunter_btc_HunterEngine_setCpuLimit(JNIEnv *,jobject,jint v){g_cpu_limit.store(v);}

/* Máscara de rutas BIP39: bit0 = BIP44, bit1 = BIP84, bit2 = BIP49, bit3 = BIP86. Al menos una.
 * Antes se recortaba a (mask&3): marcar sólo BIP86 daba 0 y caía en BIP44+BIP84, y BIP49/BIP86 no se
 * podían activar nunca (falso negativo sin aviso). */
JNIEXPORT void JNICALL
Java_com_hunter_btc_HunterEngine_setBip39Paths(JNIEnv *,jobject,jint mask){
    g_bip39_paths.store((mask&15)==0 ? 3 : (mask&15));
}


JNIEXPORT jlong JNICALL
Java_com_hunter_btc_HunterEngine_getCsvCount(JNIEnv *,jobject){
    return (jlong)g_total;
}

JNIEXPORT jboolean JNICALL
Java_com_hunter_btc_HunterEngine_isCsvLoaded(JNIEnv *,jobject){return (jboolean)g_csv_loaded.load();}

/* Descarga el dataset y libera su memoria (bloom, hashes, el índice mmap).
 * No hace nada si el motor está escaneando o cargando. Devuelve si descargó. */
JNIEXPORT jboolean JNICALL
Java_com_hunter_btc_HunterEngine_unloadCsv(JNIEnv *,jobject){
    if(g_running.load() || g_loading.load()) return JNI_FALSE;
    g_csv_loaded.store(false);
    if(g_h160){free(g_h160); g_h160=nullptr;} g_total=0;
    if(g_xonly){free(g_xonly); g_xonly=nullptr;} g_total_tr=0;
    if(g_bloom.bits){ bloom_free(&g_bloom); g_bloom.bits=nullptr; g_bloom.nbits=0; }
    if(g_bloom_tr.bits){ bloom_free(&g_bloom_tr); g_bloom_tr.bits=nullptr; g_bloom_tr.nbits=0; }
    if(g_i9.d) i9_cerrar(&g_i9);
    g_csv_path[0]='\0';
    return JNI_TRUE;
}

JNIEXPORT jboolean JNICALL
Java_com_hunter_btc_HunterEngine_isLoading(JNIEnv *,jobject){return (jboolean)g_loading.load();}

JNIEXPORT jboolean JNICALL
Java_com_hunter_btc_HunterEngine_isRunning(JNIEnv *,jobject){return (jboolean)g_running.load();}

JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_getLoadStatus(JNIEnv *env,jobject){return env->NewStringUTF(g_load_status);}

JNIEXPORT jdouble JNICALL
Java_com_hunter_btc_HunterEngine_getWps(JNIEnv *,jobject){
    time_t now=time(nullptr);
    if(now!=g_last_wps_t&&g_last_wps_t>0){
        long cur=g_count.load();double el=difftime(now,g_last_wps_t);
        if(el>0)g_wps.store((cur-g_last_count)/el);
        g_last_count=cur;g_last_wps_t=now;
    } else if(g_last_wps_t==0) g_last_wps_t=now;
    return g_wps.load();
}

JNIEXPORT jlong JNICALL
Java_com_hunter_btc_HunterEngine_getCount(JNIEnv *,jobject){return (jlong)g_count.load();}

JNIEXPORT jlong JNICALL
Java_com_hunter_btc_HunterEngine_getFound(JNIEnv *,jobject){return (jlong)g_found.load();}

JNIEXPORT jlong JNICALL
Java_com_hunter_btc_HunterEngine_getElapsed(JNIEnv *,jobject){
    if(g_start_time==0)return 0;
    return (jlong)difftime(time(nullptr),g_start_time);
}

JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_popLog(JNIEnv *env,jobject){
    std::lock_guard<std::mutex> lk(g_log_mutex);
    if(g_log.empty())return env->NewStringUTF("");
    std::string s=g_log.front();g_log.pop_front();
    return env->NewStringUTF(s.c_str());
}

/* ¿Ha aparecido ya el objetivo unico?
 *
 * Sirve para distinguir "el motor se ha parado solo porque ha terminado" de
 * "el motor se ha parado y no se sabe por que", que es lo que mira el watchdog
 * para decidir si relanzar. Sin esto, encontrar la clave y que el watchdog la
 * vuelva a buscar es lo mismo desde fuera. */
JNIEXPORT jboolean JNICALL
Java_com_hunter_btc_HunterEngine_objetivoHallado(JNIEnv *,jobject){
    return (jboolean)(g_objetivo_hallado.load()!=0);
}

JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_getMatches(JNIEnv *env,jobject){
    std::string all=coinc_texto(&g_matches);
    return env->NewStringUTF(all.c_str());
}


JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_wifToAddr(JNIEnv *env, jobject, jstring jwif) {
    const char *wif = env->GetStringUTFChars(jwif, nullptr);
    if (!wif || strlen(wif) < 50) { env->ReleaseStringUTFChars(jwif, wif); return env->NewStringUTF(""); }
    uint8_t privkey[32] = {0};
    bool comprimida = true;
    bool ok = wif_decode(wif, privkey, &comprimida);
    env->ReleaseStringUTFChars(jwif, wif);
    if (!ok) return env->NewStringUTF("");
    secp256k1_context *ctx = secp256k1_context_create(SECP256K1_CONTEXT_SIGN);
    /* Un WIF puede tener checksum correcto y aun así llevar un escalar fuera de
       rango (0, o >= n). get_pub33() ignora el fallo de pubkey_create y deja la
       clave pública a ceros, de donde saldría una dirección inventada. */
    if (!secp256k1_ec_seckey_verify(ctx, privkey)) {
        secp256k1_context_destroy(ctx);
        return env->NewStringUTF("");
    }
    uint8_t h160[20]; char addr[64] = {0};
    if (comprimida) pk_to_h160(ctx, privkey, h160);
    else {
        /* Un WIF 5... es de la clave pública SIN comprimir: sus fondos están en
           OTRA dirección. Antes se daba siempre la comprimida, y la cartera de un
           WIF antiguo parecía vacía teniendo saldo. */
        secp256k1_pubkey pk; uint8_t p65[65]; size_t l=65;
        if (!secp256k1_ec_pubkey_create(ctx, &pk, privkey)) { secp256k1_context_destroy(ctx); return env->NewStringUTF(""); }
        secp256k1_ec_pubkey_serialize(ctx, p65, &l, &pk, SECP256K1_EC_UNCOMPRESSED);
        { uint8_t sh[32]; SHA256(p65, 65, sh); RIPEMD160(sh, 32, h160); }
    }
    h160_to_addr(h160, addr);
    secp256k1_context_destroy(ctx);
    return env->NewStringUTF(addr);
}

/* Todas las direcciones de un WIF (P2PKH y, si es comprimida, P2WPKH, P2SH-P2WPKH
 * y P2TR), una por línea como "TIPO direccion". Vacío si el WIF no vale. La red
 * la pone la cartera: en testnet las direcciones son de testnet. */
extern "C" JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_wifDirecciones(JNIEnv *env, jobject, jstring jwif, jboolean jtestnet) {
    const char *wif = env->GetStringUTFChars(jwif, nullptr);
    std::string out = wif ? wif_direcciones(wif, jtestnet != JNI_FALSE) : std::string();
    if (wif) env->ReleaseStringUTFChars(jwif, wif);
    return env->NewStringUTF(out.c_str());
}

/* Importa lo que se pega: WIF comprimida o sin comprimir, o 64 hex. Devuelve
 * "WIF|direccion|1" (1 si la clave es comprimida), o "" si no vale. */
extern "C" JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_importarClave(JNIEnv *env, jobject, jstring jentrada,
                                               jboolean jtestnet, jboolean jhexComprimida) {
    const char *in = env->GetStringUTFChars(jentrada, nullptr);
    std::string out = in ? wif_importar(in, jtestnet != JNI_FALSE, jhexComprimida != JNI_FALSE) : std::string();
    if (in) env->ReleaseStringUTFChars(jentrada, in);
    return env->NewStringUTF(out.c_str());
}

/* xpub/ypub/zpub de la cuenta 0 de la frase (propósito 44, 49, 84 o 86). Sólo
 * la pública: la semilla no sale. Cadena vacía si algo no vale. */
extern "C" JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_exportarXpub(JNIEnv *env, jobject, jstring jmn, jint jpurpose, jboolean jtestnet) {
    const char *m = env->GetStringUTFChars(jmn, nullptr);
    std::string out;
    if (m && (jpurpose == 44 || jpurpose == 49 || jpurpose == 84 || jpurpose == 86)) {
        uint8_t seed[64] = {0};
        uint32_t cta=0;
        semilla_de_frase(m, strlen(m), seed, &cta);
        out = xpub_de_cuenta(seed, jpurpose, jtestnet != JNI_FALSE, cta);
        OPENSSL_cleanse(seed, sizeof seed);
    }
    if (m) env->ReleaseStringUTFChars(jmn, m);
    return env->NewStringUTF(out.c_str());
}

/* "huella|xpub" del nodo de [jpath] ("m/48'/0'/0'/2'"), para dar la clave de esta cartera a una
 * multifirma. Sólo la pública sale del motor. */
extern "C" JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_xpubDeRuta(JNIEnv *env, jobject, jstring jmn, jstring jpath, jboolean jtestnet) {
    const char *m = env->GetStringUTFChars(jmn, nullptr);
    const char *p = env->GetStringUTFChars(jpath, nullptr);
    std::string out;
    if (m && p) {
        std::vector<uint32_t> ruta; std::string s(p); bool ok = s.rfind("m/", 0) == 0;
        if (ok) { std::string t; s = s.substr(2) + "/";
            for (char c : s) { if (c == '/') { if (t.empty() || t.size() > 11) { ok = false; break; }
                bool h = t.back() == '\'' || t.back() == 'h'; if (h) t.pop_back();
                char *e = nullptr; unsigned long v = strtoul(t.c_str(), &e, 10);
                if (*e || v >= 0x80000000UL) { ok = false; break; }
                ruta.push_back((uint32_t)v + (h ? 0x80000000u : 0)); t.clear(); } else t += c; } }
        if (ok && !ruta.empty()) {
            uint8_t seed[64] = {0}; uint32_t cta = 0;
            semilla_de_frase(m, strlen(m), seed, &cta);
            out = xpub_de_ruta(seed, ruta.data(), (int)ruta.size(), jtestnet != JNI_FALSE);
            OPENSSL_cleanse(seed, sizeof seed);
        }
    }
    if (m) env->ReleaseStringUTFChars(jmn, m);
    if (p) env->ReleaseStringUTFChars(jpath, p);
    return env->NewStringUTF(out.c_str());
}

/* Para una PSBT: la clave pública de una ruta de la frase y la huella del maestro
 * (los 4 primeros bytes del hash160 de la clave maestra), como "pub33hex|fp8hex".
 * Así un firmador externo reconoce sus entradas por la derivación BIP32. Vacío si
 * la ruta no vale. La frase no sale del motor. */
extern "C" JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_infoDeRuta(JNIEnv *env, jobject, jstring jmn, jstring jpath, jboolean jtestnet) {
    (void)jtestnet;   /* la red no cambia la clave: sólo la ruta, que ya lleva el coin type */
    const char *m = env->GetStringUTFChars(jmn, nullptr);
    const char *p = env->GetStringUTFChars(jpath, nullptr);
    std::string out;
    if (m && p) {
        uint8_t seed[64] = {0};
        semilla_de_frase(m, strlen(m), seed);
        secp256k1_context *ctx = secp256k1_context_create(SECP256K1_CONTEXT_SIGN);
        HDKey master; derive_master(seed, &master);
        uint8_t pubm[33]; get_pub33(ctx, master.key, pubm);
        uint8_t h160[20]; wif_hash160(pubm, 33, h160);
        HDKey hd; memset(&hd, 0, sizeof hd);
        if (derive_path(ctx, seed, p, &hd)) {
            uint8_t pub[33]; get_pub33(ctx, hd.key, pub);
            auto hx=[](const uint8_t *b, int n){ std::string r; char t[3]; for(int i=0;i<n;i++){ snprintf(t,3,"%02x",b[i]); r+=t; } return r; };
            out = hx(pub, 33) + "|" + hx(h160, 4);
        }
        OPENSSL_cleanse(seed, sizeof seed);
        OPENSSL_cleanse(&master, sizeof master);
        OPENSSL_cleanse(&hd, sizeof hd);
        secp256k1_context_destroy(ctx);
    }
    if (m) env->ReleaseStringUTFChars(jmn, m);
    if (p) env->ReleaseStringUTFChars(jpath, p);
    return env->NewStringUTF(out.c_str());
}

/* De una clave privada en hexadecimal, su WIF y su direccion.
 *
 * Kangaroo devuelve la clave y nada mas, y asi es como se guardaba en el baul:
 * con la direccion y el WIF vacios. La entrada quedaba ahi, pero sin nada que
 * la identificara ni nada con lo que gastar, o sea que parecia que no se habia
 * guardado. Encontrar una clave y que no se vea es de lo peor que puede hacer
 * este programa.
 *
 * @return "WIF|direccion", o "" si la clave no es valida.
 */
JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_datosDeClave(JNIEnv *env, jobject, jstring jhex){
    const char *hex = env->GetStringUTFChars(jhex, nullptr);
    if(!hex || strlen(hex)!=64){ if(hex) env->ReleaseStringUTFChars(jhex,hex);
                                 return env->NewStringUTF(""); }
    uint8_t privkey[32]={0};
    int malo=0;
    for(int i=0;i<32;i++){
        int a=-1,b=-1;
        char c1=hex[i*2], c2=hex[i*2+1];
        if(c1>='0'&&c1<='9')a=c1-'0'; else if(c1>='a'&&c1<='f')a=c1-'a'+10;
        else if(c1>='A'&&c1<='F')a=c1-'A'+10;
        if(c2>='0'&&c2<='9')b=c2-'0'; else if(c2>='a'&&c2<='f')b=c2-'a'+10;
        else if(c2>='A'&&c2<='F')b=c2-'A'+10;
        if(a<0||b<0){ malo=1; break; }
        privkey[i]=(uint8_t)((a<<4)|b);
    }
    env->ReleaseStringUTFChars(jhex,hex);
    if(malo) return env->NewStringUTF("");
    secp256k1_context *ctx = secp256k1_context_create(SECP256K1_CONTEXT_SIGN);
    if(!secp256k1_ec_seckey_verify(ctx,privkey)){
        secp256k1_context_destroy(ctx);
        return env->NewStringUTF("");
    }
    uint8_t h160[20]; char addr[64]={0}, wif[60]={0};
    pk_to_h160(ctx,privkey,h160);
    h160_to_addr(h160,addr);
    pk_to_wif(privkey,wif);
    secp256k1_context_destroy(ctx);
    std::string r=std::string(wif)+"|"+addr;
    return env->NewStringUTF(r.c_str());
}



/* Todas las direcciones de una clave: privada (64 hex) o pública (02/03 + 64, o
 * 04 + 128). Devuelve líneas "etiqueta=direccion". Reutiliza los codificadores
 * de addr_encode.h y OpenSSL para el hash160 de la pública sin comprimir. */
static void h160_de(const uint8_t *pub, size_t len, uint8_t out20[20]){
    uint8_t sha[32]; SHA256(pub, len, sha); RIPEMD160(sha, 32, out20);
}
JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_direccionesDe(JNIEnv *env,jobject,jstring jin){
    const char *in = env->GetStringUTFChars(jin, nullptr);
    std::string s = in ? in : "";
    if(in) env->ReleaseStringUTFChars(jin, in);
    // Quitar espacios y 0x, pasar a minúsculas.
    std::string hex; for(char c: s){ if(c=='\n'||c==' '||c=='\t'||c=='\r') continue; hex+=(char)tolower(c); }
    if(hex.rfind("0x",0)==0) hex=hex.substr(2);
    auto hexbytes=[&](const std::string &h, uint8_t *o, size_t n)->bool{
        if(h.size()!=n*2) return false;
        for(size_t i=0;i<n;i++){ int a=-1,b=-1; char c1=h[i*2],c2=h[i*2+1];
            if(c1>='0'&&c1<='9')a=c1-'0'; else if(c1>='a'&&c1<='f')a=c1-'a'+10;
            if(c2>='0'&&c2<='9')b=c2-'0'; else if(c2>='a'&&c2<='f')b=c2-'a'+10;
            if(a<0||b<0) return false; o[i]=(uint8_t)((a<<4)|b); }
        return true;
    };
    secp256k1_context *ctx=secp256k1_context_create(SECP256K1_CONTEXT_SIGN|SECP256K1_CONTEXT_VERIFY);
    secp256k1_pubkey pub; bool ok=false;
    if(hex.size()==64){                       // privada hex
        uint8_t pk[32];
        if(hexbytes(hex,pk,32) && secp256k1_ec_seckey_verify(ctx,pk))
            ok = secp256k1_ec_pubkey_create(ctx,&pub,pk)!=0;
    } else if(hex.size()==66 && (hex.rfind("02",0)==0||hex.rfind("03",0)==0)){
        uint8_t p[33]; if(hexbytes(hex,p,33)) ok=secp256k1_ec_pubkey_parse(ctx,&pub,p,33)!=0;
    } else if(hex.size()==130 && hex.rfind("04",0)==0){
        uint8_t p[65]; if(hexbytes(hex,p,65)) ok=secp256k1_ec_pubkey_parse(ctx,&pub,p,65)!=0;
    }
    if(!ok){ secp256k1_context_destroy(ctx); return env->NewStringUTF(""); }
    uint8_t comp[33]; size_t lc=33; secp256k1_ec_pubkey_serialize(ctx,comp,&lc,&pub,SECP256K1_EC_COMPRESSED);
    uint8_t unc[65];  size_t lu=65; secp256k1_ec_pubkey_serialize(ctx,unc,&lu,&pub,SECP256K1_EC_UNCOMPRESSED);
    uint8_t hC[20],hU[20]; h160_de(comp,33,hC); h160_de(unc,65,hU);
    std::string r; char a[MAX_ADDR];
    a[0]=0; h160_to_addr(hC,a);   r+="P2PKH (compressed)="; r+=a; r+="\n";
    a[0]=0; h160_to_addr(hU,a);   r+="P2PKH (uncompressed)="; r+=a; r+="\n";
    a[0]=0; h160_to_p2sh(hC,a);   r+="P2SH-P2WPKH="; r+=a; r+="\n";
    a[0]=0; h160_to_bech32(hC,a); r+="P2WPKH (bech32)="; r+=a; r+="\n";
    uint8_t tw[32];
    if(taproot_tweak_pubkey(ctx,comp+1,tw)){ a[0]=0; xonly_to_p2tr(tw,a); r+="P2TR (taproot)="; r+=a; r+="\n"; }
    secp256k1_context_destroy(ctx);
    return env->NewStringUTF(r.c_str());
}

/* Pública comprimida (66 hex) de una privada hex, o "". */
JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_pubDeHex(JNIEnv *env,jobject,jstring jhex){
    const char *hx=env->GetStringUTFChars(jhex,nullptr); std::string h=hx?hx:""; if(hx) env->ReleaseStringUTFChars(jhex,hx);
    if(h.size()!=64) return env->NewStringUTF("");
    LimpiaCadena lh{&h};
    uint8_t k[32]; LimpiaT<uint8_t[32]> lk{&k};
    for(int i=0;i<32;i++){ int a=-1,b=-1; char c1=tolower(h[i*2]),c2=tolower(h[i*2+1]);
        if(c1>='0'&&c1<='9')a=c1-'0'; else if(c1>='a'&&c1<='f')a=c1-'a'+10;
        if(c2>='0'&&c2<='9')b=c2-'0'; else if(c2>='a'&&c2<='f')b=c2-'a'+10;
        if(a<0||b<0) return env->NewStringUTF(""); k[i]=(uint8_t)((a<<4)|b); }
    secp256k1_context *ctx=secp256k1_context_create(SECP256K1_CONTEXT_SIGN);
    std::string out="";
    if(secp256k1_ec_seckey_verify(ctx,k)){ uint8_t p33[33]; get_pub33(ctx,k,p33);
        char hex[67]; for(int i=0;i<33;i++) snprintf(hex+i*2,3,"%02x",p33[i]); out=hex; }
    secp256k1_context_destroy(ctx);
    return env->NewStringUTF(out.c_str());
}

/* Firma un hash de 32 bytes (hex) con una privada hex → firma DER (hex, sin el
 * byte de sighash). Para firmar PSBT. */
JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_firmarHash(JNIEnv *env,jobject,jstring jpriv,jstring jhash){
    const char *pv=env->GetStringUTFChars(jpriv,nullptr); std::string ps=pv?pv:""; if(pv) env->ReleaseStringUTFChars(jpriv,pv);
    const char *hs=env->GetStringUTFChars(jhash,nullptr); std::string hh=hs?hs:""; if(hs) env->ReleaseStringUTFChars(jhash,hs);
    LimpiaCadena lps{&ps};
    if(ps.size()!=64||hh.size()!=64) return env->NewStringUTF("");
    uint8_t k[32],z[32];
    LimpiaT<uint8_t[32]> lk{&k};
    auto hx=[&](const std::string&s,uint8_t*o)->bool{ for(int i=0;i<32;i++){ int a=-1,b=-1; char c1=tolower(s[i*2]),c2=tolower(s[i*2+1]);
        if(c1>='0'&&c1<='9')a=c1-'0'; else if(c1>='a'&&c1<='f')a=c1-'a'+10; if(c2>='0'&&c2<='9')b=c2-'0'; else if(c2>='a'&&c2<='f')b=c2-'a'+10;
        if(a<0||b<0) return false; o[i]=(uint8_t)((a<<4)|b);} return true; };
    if(!hx(ps,k)||!hx(hh,z)) return env->NewStringUTF("");
    secp256k1_context *ctx=secp256k1_context_create(SECP256K1_CONTEXT_SIGN);
    std::string out="";
    secp256k1_ecdsa_signature sig;
    if(secp256k1_ec_seckey_verify(ctx,k) && secp256k1_ecdsa_sign(ctx,&sig,z,k,nullptr,nullptr)){
        uint8_t der[72]; size_t dl=72;
        if(secp256k1_ecdsa_signature_serialize_der(ctx,der,&dl,&sig)){
            char hex[160]; for(size_t i=0;i<dl;i++) snprintf(hex+i*2,3,"%02x",der[i]); out=hex; }
    }
    secp256k1_context_destroy(ctx);
    return env->NewStringUTF(out.c_str());
}

/* Deriva la privada de una ruta BIP32 concreta desde una frase semilla.
 * Devuelve la privada en 64 hex, o "" si la ruta no da una clave válida. */
JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_deriveRuta(JNIEnv *env,jobject,jstring jm,jstring jp){
    const char *mn=env->GetStringUTFChars(jm,nullptr); std::string m=mn?mn:""; if(mn) env->ReleaseStringUTFChars(jm,mn);
    const char *pp=env->GetStringUTFChars(jp,nullptr); std::string path=pp?pp:""; if(pp) env->ReleaseStringUTFChars(jp,pp);
    LimpiaCadena lm{&m};
    if(m.empty()||path.empty()) return env->NewStringUTF("");
    uint8_t seed[64]; semilla_de_frase(m.c_str(),m.size(),seed);
    secp256k1_context *ctx=secp256k1_context_create(SECP256K1_CONTEXT_SIGN);
    HDKey hd; memset(&hd,0,sizeof(hd));
    derive_path(ctx,seed,path.c_str(),&hd);   /* ruta inválida: hd a cero y out vacío */
    std::string out="";
    if(secp256k1_ec_seckey_verify(ctx,hd.key)){
        char hx[65]; for(int i=0;i<32;i++) snprintf(hx+i*2,3,"%02x",hd.key[i]); out=hx;
        OPENSSL_cleanse(hx,sizeof hx);
    }
    secp256k1_context_destroy(ctx);
    OPENSSL_cleanse(seed,sizeof seed); OPENSSL_cleanse(&hd,sizeof hd);
    return env->NewStringUTF(out.c_str());
}

/* ── BIP38: clave privada cifrada con contraseña (no multiplicada por EC) ──
 * scrypt estándar (EVP_PBE_scrypt) + AES-256-ECB, para que las "6P..." sean
 * compatibles con otras carteras. */
static void sha256d(const uint8_t *d, size_t n, uint8_t out32[32]){
    uint8_t h[32]; SHA256(d,n,h); SHA256(h,32,out32);
}
/* La dirección P2PKH (comprimida o no) de una pública ya serializada. */
static void pub_to_addr(const uint8_t *ser, size_t l, char *addr){
    uint8_t sha[32],h160[20]; SHA256(ser,l,sha); RIPEMD160(sha,32,h160); h160_to_addr(h160,addr);
}
static void bip38_addrhash(secp256k1_context *ctx, const uint8_t *priv, bool comp, uint8_t out4[4]){
    secp256k1_pubkey pub; secp256k1_ec_pubkey_create(ctx,&pub,priv);
    uint8_t ser[65]; size_t l=comp?33:65;
    secp256k1_ec_pubkey_serialize(ctx,ser,&l,&pub,comp?SECP256K1_EC_COMPRESSED:SECP256K1_EC_UNCOMPRESSED);
    uint8_t sha[32],h160[20]; SHA256(ser,l,sha); RIPEMD160(sha,32,h160);
    char addr[MAX_ADDR]={0}; h160_to_addr(h160,addr);
    uint8_t a1[32],a2[32]; SHA256((const uint8_t*)addr,strlen(addr),a1); SHA256(a1,32,a2);
    memcpy(out4,a2,4);
}
JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_bip38Cifrar(JNIEnv *env,jobject,jstring jhex,jstring jpass,jboolean comp){
    const char *hx=env->GetStringUTFChars(jhex,nullptr); std::string h=hx?hx:""; if(hx) env->ReleaseStringUTFChars(jhex,hx);
    std::string pass=utf8_de(env,jpass);   /* UTF-8 de verdad: ver utf8_de */
    LimpiaCadena lh{&h}, lpass{&pass};
    if(h.size()!=64) return env->NewStringUTF("");
    uint8_t priv[32]; LimpiaT<uint8_t[32]> lpriv{&priv};
    for(int i=0;i<32;i++){ int a=-1,b=-1; char c1=tolower(h[i*2]),c2=tolower(h[i*2+1]);
        if(c1>='0'&&c1<='9')a=c1-'0'; else if(c1>='a'&&c1<='f')a=c1-'a'+10;
        if(c2>='0'&&c2<='9')b=c2-'0'; else if(c2>='a'&&c2<='f')b=c2-'a'+10;
        if(a<0||b<0) return env->NewStringUTF(""); priv[i]=(uint8_t)((a<<4)|b); }
    secp256k1_context *ctx=secp256k1_context_create(SECP256K1_CONTEXT_SIGN);
    if(!secp256k1_ec_seckey_verify(ctx,priv)){ secp256k1_context_destroy(ctx); return env->NewStringUTF(""); }
    uint8_t ah[4]; bip38_addrhash(ctx,priv,comp,ah);
    uint8_t dk[64]; LimpiaT<uint8_t[64]> ldk{&dk};
    if(EVP_PBE_scrypt(pass.c_str(),pass.size(),ah,4,16384,8,8,0,dk,64)!=1){ secp256k1_context_destroy(ctx); return env->NewStringUTF(""); }
    uint8_t x1[16],x2[16]; LimpiaT<uint8_t[16]> lx1{&x1}, lx2{&x2};
    for(int i=0;i<16;i++){ x1[i]=priv[i]^dk[i]; x2[i]=priv[16+i]^dk[16+i]; }
    AES_KEY ak; LimpiaT<AES_KEY> lak{&ak}; AES_set_encrypt_key(dk+32,256,&ak);
    uint8_t e1[16],e2[16]; AES_encrypt(x1,e1,&ak); AES_encrypt(x2,e2,&ak);
    uint8_t rec[39]; rec[0]=0x01; rec[1]=0x42; rec[2]=(uint8_t)(0xC0|(comp?0x20:0));
    memcpy(rec+3,ah,4); memcpy(rec+7,e1,16); memcpy(rec+23,e2,16);
    char out[128]={0}; b58enc(rec,39,out,128);
    secp256k1_context_destroy(ctx);
    return env->NewStringUTF(out);
}
/* Descifrado BIP38 con una contraseña en bytes. Ver el envoltorio JNI. */
static std::string bip38_descifrar_con(const std::string &k, const std::string &pass){
    // base58check decode → 43 bytes (39 payload + 4 checksum)
    BIGNUM *bn=BN_new(),*t=BN_new(),*b=BN_new(); BN_CTX *bc=BN_CTX_new(); BN_zero(bn); BN_set_word(b,58);
    bool okb=true; for(char ch: k){ const char *p=strchr(B58A,ch); if(!p){okb=false;break;} BN_mul(bn,bn,b,bc); BN_set_word(t,(unsigned long)(p-B58A)); BN_add(bn,bn,t); }
    std::string res="";
    if(okb && BN_num_bytes(bn)<=43){
        uint8_t raw[43]={0}; BN_bn2binpad(bn,raw,43);
        uint8_t h1[32],h2[32]; SHA256(raw,39,h1); SHA256(h1,32,h2);
        bool okck=(memcmp(h2,raw+39,4)==0 && raw[0]==0x01);
        if(okck && raw[1]==0x42){
            bool comp=(raw[2]&0x20)!=0; uint8_t ah[4]; memcpy(ah,raw+3,4);
            uint8_t dk[64]; LimpiaT<uint8_t[64]> ldk{&dk};
            if(EVP_PBE_scrypt(pass.c_str(),pass.size(),ah,4,16384,8,8,0,dk,64)==1){
                AES_KEY ak; LimpiaT<AES_KEY> lak{&ak}; AES_set_decrypt_key(dk+32,256,&ak);
                uint8_t d1[16],d2[16]; LimpiaT<uint8_t[16]> ld1{&d1}, ld2{&d2};
                AES_decrypt(raw+7,d1,&ak); AES_decrypt(raw+23,d2,&ak);
                uint8_t priv[32]; LimpiaT<uint8_t[32]> lpriv{&priv};
                for(int i=0;i<16;i++){ priv[i]=d1[i]^dk[i]; priv[16+i]=d2[i]^dk[16+i]; }
                secp256k1_context *ctx=secp256k1_context_create(SECP256K1_CONTEXT_SIGN);
                uint8_t ah2[4]; if(secp256k1_ec_seckey_verify(ctx,priv)){ bip38_addrhash(ctx,priv,comp,ah2);
                    if(memcmp(ah,ah2,4)==0){ char hx[65]; for(int i=0;i<32;i++) snprintf(hx+i*2,3,"%02x",priv[i]); res=std::string(hx)+(comp?"|1":"|0"); OPENSSL_cleanse(hx,sizeof hx); } }
                secp256k1_context_destroy(ctx);
            }
        } else if(okck && raw[1]==0x43){
            // EC-multiplied
            uint8_t flag=raw[2]; bool comp=(flag&0x20)!=0; bool hasLot=(flag&0x04)!=0;
            uint8_t ah[4]; memcpy(ah,raw+3,4);
            uint8_t ownerentropy[8]; memcpy(ownerentropy,raw+7,8);
            uint8_t enc1a[8]; memcpy(enc1a,raw+15,8);
            uint8_t enc2[16]; memcpy(enc2,raw+23,16);
            uint8_t passfactor[32]={0}; LimpiaT<uint8_t[32]> lpf{&passfactor};
            if(hasLot){
                uint8_t prefactor[32]; LimpiaT<uint8_t[32]> lpre{&prefactor};
                if(EVP_PBE_scrypt(pass.c_str(),pass.size(),ownerentropy,4,16384,8,8,0,prefactor,32)==1){
                    uint8_t buf[40]; LimpiaT<uint8_t[40]> lbuf{&buf}; memcpy(buf,prefactor,32); memcpy(buf+32,ownerentropy,8); sha256d(buf,40,passfactor);
                }
            } else EVP_PBE_scrypt(pass.c_str(),pass.size(),ownerentropy,8,16384,8,8,0,passfactor,32);
            secp256k1_context *ctx=secp256k1_context_create(SECP256K1_CONTEXT_SIGN|SECP256K1_CONTEXT_VERIFY);
            secp256k1_pubkey pp;
            if(secp256k1_ec_seckey_verify(ctx,passfactor) && secp256k1_ec_pubkey_create(ctx,&pp,passfactor)){
                uint8_t passpoint[33]; size_t l=33; secp256k1_ec_pubkey_serialize(ctx,passpoint,&l,&pp,SECP256K1_EC_COMPRESSED);
                uint8_t salt[12]; memcpy(salt,ah,4); memcpy(salt+4,ownerentropy,8);
                uint8_t dk[64]; LimpiaT<uint8_t[64]> ldk{&dk};
                if(EVP_PBE_scrypt((const char*)passpoint,33,salt,12,1024,1,1,0,dk,64)==1){
                    AES_KEY ak; LimpiaT<AES_KEY> lak{&ak}; AES_set_decrypt_key(dk+32,256,&ak);
                    uint8_t d2[16]; LimpiaT<uint8_t[16]> ld2{&d2}; AES_decrypt(enc2,d2,&ak); for(int i=0;i<16;i++) d2[i]^=dk[16+i];
                    uint8_t enc1full[16]; memcpy(enc1full,enc1a,8); memcpy(enc1full+8,d2,8);
                    uint8_t d1[16]; LimpiaT<uint8_t[16]> ld1{&d1}; AES_decrypt(enc1full,d1,&ak); for(int i=0;i<16;i++) d1[i]^=dk[i];
                    uint8_t seedb[24]; LimpiaT<uint8_t[24]> lsb{&seedb}; memcpy(seedb,d1,16); memcpy(seedb+16,d2+8,8);
                    uint8_t factorb[32]; LimpiaT<uint8_t[32]> lfb{&factorb}; sha256d(seedb,24,factorb);
                    uint8_t priv[32]; LimpiaT<uint8_t[32]> lpriv{&priv}; memcpy(priv,passfactor,32);
                    if(secp256k1_ec_seckey_tweak_mul(ctx,priv,factorb)){
                        uint8_t ah2[4]; bip38_addrhash(ctx,priv,comp,ah2);
                        if(memcmp(ah,ah2,4)==0){ char hx[65]; for(int i=0;i<32;i++) snprintf(hx+i*2,3,"%02x",priv[i]); res=std::string(hx)+(comp?"|1":"|0"); OPENSSL_cleanse(hx,sizeof hx); }
                    }
                }
            }
            secp256k1_context_destroy(ctx);
        }
    }
    BN_free(bn);BN_free(t);BN_free(b);BN_CTX_free(bc);
    return res;
}

JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_bip38Descifrar(JNIEnv *env,jobject,jstring jkey,jstring jpass){
    const char *ky=env->GetStringUTFChars(jkey,nullptr); std::string k=ky?ky:""; if(ky) env->ReleaseStringUTFChars(jkey,ky);
    /* Primero en UTF-8 de verdad (lo que hacen las demás carteras). Si no abre y
       la contraseña tenía caracteres fuera del BMP (emoji), se prueba con los
       bytes que usaba esta app antes, para no dejar inaccesible una clave que
       se cifró aquí con la codificación anterior. */
    std::string res=bip38_descifrar_con(k,utf8_de(env,jpass));
    if(res.empty() && jpass){
        const char *pw=env->GetStringUTFChars(jpass,nullptr); std::string viejo=pw?pw:""; if(pw) env->ReleaseStringUTFChars(jpass,pw);
        if(viejo!=utf8_de(env,jpass)) res=bip38_descifrar_con(k,viejo);
    }
    return env->NewStringUTF(res.c_str());
}

/* BIP38 EC-multiplied, paso 1 (dueño): código intermedio "passphrase…" a
 * partir de la contraseña. lot/seq opcionales (lot<0 = sin ellos). */
JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_bip38Intermediate(JNIEnv *env,jobject,jstring jpass,jint jlot,jint jseq){
    std::string pass=utf8_de(env,jpass);   /* UTF-8 de verdad: ver utf8_de */
    bool useLot=(jlot>=0);
    /* BIP38: el lote va en 20 bits (0..1048575) y la secuencia en 12 (0..4095). Fuera de eso el código
     * resultante codificaba otro lote y otra secuencia que los pedidos. */
    if(useLot && (jlot>1048575 || jseq<0 || jseq>4095)) return env->NewStringUTF("");
    uint8_t ownerentropy[8]={0}; uint8_t passfactor[32]={0};
    if(!useLot){
        /* Si el generador falla, nada de usar memoria sin inicializar como sal. */
        uint8_t salt[8]; if(RAND_bytes(salt,8)!=1) return env->NewStringUTF(""); memcpy(ownerentropy,salt,8);
        if(EVP_PBE_scrypt(pass.c_str(),pass.size(),salt,8,16384,8,8,0,passfactor,32)!=1) return env->NewStringUTF("");
    } else {
        uint8_t salt[4]; if(RAND_bytes(salt,4)!=1) return env->NewStringUTF("");
        uint32_t ls=(uint32_t)jlot*4096u+(uint32_t)jseq;
        memcpy(ownerentropy,salt,4);
        ownerentropy[4]=(uint8_t)((ls>>24)&0xff); ownerentropy[5]=(uint8_t)((ls>>16)&0xff);
        ownerentropy[6]=(uint8_t)((ls>>8)&0xff);  ownerentropy[7]=(uint8_t)(ls&0xff);
        uint8_t prefactor[32];
        if(EVP_PBE_scrypt(pass.c_str(),pass.size(),salt,4,16384,8,8,0,prefactor,32)!=1) return env->NewStringUTF("");
        uint8_t buf[40]; memcpy(buf,prefactor,32); memcpy(buf+32,ownerentropy,8); sha256d(buf,40,passfactor);
    }
    secp256k1_context *ctx=secp256k1_context_create(SECP256K1_CONTEXT_SIGN);
    std::string res="";
    secp256k1_pubkey pp;
    if(secp256k1_ec_seckey_verify(ctx,passfactor) && secp256k1_ec_pubkey_create(ctx,&pp,passfactor)){
        uint8_t passpoint[33]; size_t l=33; secp256k1_ec_pubkey_serialize(ctx,passpoint,&l,&pp,SECP256K1_EC_COMPRESSED);
        uint8_t rec[49]={0x2C,0xE9,0xB3,0xE1,0xFF,0x39,0xE2,(uint8_t)(useLot?0x51:0x53)};
        memcpy(rec+8,ownerentropy,8); memcpy(rec+16,passpoint,33);
        char out[128]={0}; b58enc(rec,49,out,128); res=out;
    }
    secp256k1_context_destroy(ctx);
    return env->NewStringUTF(res.c_str());
}

/* BIP38 EC-multiplied, paso 2 (tercero): del código intermedio genera una
 * clave cifrada "6P…" NUEVA y su dirección, sin conocer la contraseña.
 * Devuelve "6P…|direccion", o "". */
JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_bip38GenerarCifrada(JNIEnv *env,jobject,jstring jinter,jboolean comp){
    const char *ic=env->GetStringUTFChars(jinter,nullptr); std::string code=ic?ic:""; if(ic) env->ReleaseStringUTFChars(jinter,ic);
    // base58check decode → 53 bytes (49 + 4 checksum)
    BIGNUM *bn=BN_new(),*t=BN_new(),*b=BN_new(); BN_CTX *bc=BN_CTX_new(); BN_zero(bn); BN_set_word(b,58);
    bool okb=true; for(char ch: code){ const char *p=strchr(B58A,ch); if(!p){okb=false;break;} BN_mul(bn,bn,b,bc); BN_set_word(t,(unsigned long)(p-B58A)); BN_add(bn,bn,t); }
    std::string res="";
    if(okb && BN_num_bytes(bn)<=53){
        uint8_t rec[53]={0}; BN_bn2binpad(bn,rec,53);
        uint8_t h1[32],h2[32]; SHA256(rec,49,h1); SHA256(h1,32,h2);
        bool magicOk = rec[0]==0x2C&&rec[1]==0xE9&&rec[2]==0xB3&&rec[3]==0xE1&&rec[4]==0xFF&&rec[5]==0x39&&rec[6]==0xE2&&(rec[7]==0x51||rec[7]==0x53);
        if(memcmp(h2,rec+49,4)==0 && magicOk){
            bool hasLot=(rec[7]==0x51);
            uint8_t ownerentropy[8]; memcpy(ownerentropy,rec+8,8);
            uint8_t passpoint[33]; memcpy(passpoint,rec+16,33);
            secp256k1_context *ctx=secp256k1_context_create(SECP256K1_CONTEXT_SIGN|SECP256K1_CONTEXT_VERIFY);
            secp256k1_pubkey pp;
            if(secp256k1_ec_pubkey_parse(ctx,&pp,passpoint,33)){
                uint8_t seedb[24],factorb[32]; secp256k1_pubkey gen; bool ok=false;
                for(int tries=0;tries<8 && !ok;tries++){
                    /* seedb es el factor de la clave privada nueva: si el generador
                       falla, no se usa basura de la pila. */
                    if(RAND_bytes(seedb,24)!=1) break;
                    sha256d(seedb,24,factorb);
                    gen=pp; if(secp256k1_ec_pubkey_tweak_mul(ctx,&gen,factorb)) ok=true;
                }
                if(ok){
                    uint8_t pub[65]; size_t l=comp?33:65;
                    secp256k1_ec_pubkey_serialize(ctx,pub,&l,&gen,comp?SECP256K1_EC_COMPRESSED:SECP256K1_EC_UNCOMPRESSED);
                    char address[MAX_ADDR]={0}; pub_to_addr(pub,l,address);
                    uint8_t ah32[32]; sha256d((const uint8_t*)address,strlen(address),ah32);
                    uint8_t ah[4]; memcpy(ah,ah32,4);
                    uint8_t salt[12]; memcpy(salt,ah,4); memcpy(salt+4,ownerentropy,8);
                    uint8_t dk[64];
                    if(EVP_PBE_scrypt((const char*)passpoint,33,salt,12,1024,1,1,0,dk,64)==1){
                        AES_KEY ak; AES_set_encrypt_key(dk+32,256,&ak);
                        uint8_t block1[16],enc1[16]; for(int i=0;i<16;i++) block1[i]=seedb[i]^dk[i]; AES_encrypt(block1,enc1,&ak);
                        uint8_t block2[16],enc2[16];
                        for(int i=0;i<8;i++) block2[i]=enc1[8+i]^dk[16+i];
                        for(int i=0;i<8;i++) block2[8+i]=seedb[16+i]^dk[24+i];
                        AES_encrypt(block2,enc2,&ak);
                        uint8_t out39[39]; out39[0]=0x01; out39[1]=0x43;
                        out39[2]=(uint8_t)((comp?0x20:0)|(hasLot?0x04:0));
                        memcpy(out39+3,ah,4); memcpy(out39+7,ownerentropy,8);
                        memcpy(out39+15,enc1,8); memcpy(out39+23,enc2,16);
                        char six[128]={0}; b58enc(out39,39,six,128);
                        res=std::string(six)+"|"+address;
                    }
                }
            }
            secp256k1_context_destroy(ctx);
        }
    }
    BN_free(bn);BN_free(t);BN_free(b);BN_CTX_free(bc);
    return env->NewStringUTF(res.c_str());
}

/* De una privada hex (64) a sus dos WIF: comprimida | sin comprimir. */
JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_wifDeHex(JNIEnv *env,jobject,jstring jhex){
    const char *hex=env->GetStringUTFChars(jhex,nullptr);
    std::string h=hex?hex:""; if(hex) env->ReleaseStringUTFChars(jhex,hex);
    if(h.rfind("0x",0)==0) h=h.substr(2);
    if(h.size()!=64) return env->NewStringUTF("");
    uint8_t k[32];
    for(int i=0;i<32;i++){ int a=-1,b=-1; char c1=tolower(h[i*2]),c2=tolower(h[i*2+1]);
        if(c1>='0'&&c1<='9')a=c1-'0'; else if(c1>='a'&&c1<='f')a=c1-'a'+10;
        if(c2>='0'&&c2<='9')b=c2-'0'; else if(c2>='a'&&c2<='f')b=c2-'a'+10;
        if(a<0||b<0) return env->NewStringUTF(""); k[i]=(uint8_t)((a<<4)|b); }
    secp256k1_context *ctx=secp256k1_context_create(SECP256K1_CONTEXT_SIGN);
    bool okk=secp256k1_ec_seckey_verify(ctx,k)!=0; secp256k1_context_destroy(ctx);
    if(!okk) return env->NewStringUTF("");
    char wc[60]={0}; pk_to_wif(k,wc);                       // comprimida (sufijo 0x01)
    uint8_t v[33]; v[0]=0x80; memcpy(v+1,k,32); char wu[60]={0}; b58enc(v,33,wu,60); // sin comprimir
    std::string r=std::string(wc)+"|"+wu;
    return env->NewStringUTF(r.c_str());
}

/* De un WIF a su privada en hex (64), o "" si el WIF no vale. */
JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_hexDeWif(JNIEnv *env,jobject,jstring jwif){
    const char *w=env->GetStringUTFChars(jwif,nullptr);
    std::string s=w?w:""; if(w) env->ReleaseStringUTFChars(jwif,w);
    uint8_t k[32];
    if(!wif_decode(s.c_str(),k)) return env->NewStringUTF("");
    char out[65]; for(int i=0;i<32;i++) snprintf(out+i*2,3,"%02x",k[i]);
    return env->NewStringUTF(out);
}

/* Recuperación por nonce reutilizado. Dadas dos firmas (misma r) con sus s y
 * sus hashes de mensaje z, despeja la privada:
 *   k = (z1 - z2) / (s1 - s2)   mod n
 *   d = (s1·k - z1) / r         mod n
 * Devuelve la privada en 64 hex, o "" si no se puede (p. ej. s1==s2). Toda la
 * aritmética va mod n (orden de secp256k1) con BIGNUM de OpenSSL. */
JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_recuperarNonce(JNIEnv *env,jobject,
        jstring jr,jstring js1,jstring jz1,jstring js2,jstring jz2){
    auto bn=[&](jstring js)->BIGNUM*{ const char*c=env->GetStringUTFChars(js,nullptr);
        BIGNUM*b=nullptr; if(c) BN_hex2bn(&b,c); if(c) env->ReleaseStringUTFChars(js,c); return b; };
    BIGNUM *n=nullptr; BN_hex2bn(&n,"FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEBAAEDCE6AF48A03BBFD25E8CD0364141");
    BIGNUM *r=bn(jr),*s1=bn(js1),*z1=bn(jz1),*s2=bn(js2),*z2=bn(jz2);
    std::string res="";
    BN_CTX *c=BN_CTX_new();
    if(n&&r&&s1&&z1&&s2&&z2&&c){
        BIGNUM *ds=BN_new(),*inv=BN_new(),*dz=BN_new(),*k=BN_new();
        BIGNUM *sk=BN_new(),*num=BN_new(),*rinv=BN_new(),*d=BN_new();
        BN_mod_sub(ds,s1,s2,n,c);
        if(!BN_is_zero(ds) && BN_mod_inverse(inv,ds,n,c) && BN_mod_inverse(rinv,r,n,c)){
            BN_mod_sub(dz,z1,z2,n,c);
            BN_mod_mul(k,dz,inv,n,c);
            BN_mod_mul(sk,s1,k,n,c);
            BN_mod_sub(num,sk,z1,n,c);
            BN_mod_mul(d,num,rinv,n,c);
            if(!BN_is_zero(d)){
                uint8_t raw[32]={0}; int nb=BN_num_bytes(d);
                if(nb<=32){ BN_bn2bin(d,raw+(32-nb));
                    char out[65]; for(int i=0;i<32;i++) snprintf(out+i*2,3,"%02x",raw[i]); res=out;
                    OPENSSL_cleanse(out,sizeof out); }
                OPENSSL_cleanse(raw,sizeof raw);
            }
        }
        // BN_clear_free: k y d son el nonce y la clave privada; BN_free no borra su memoria.
        BN_clear_free(ds);BN_clear_free(inv);BN_clear_free(dz);BN_clear_free(k);BN_clear_free(sk);BN_clear_free(num);BN_clear_free(rinv);BN_clear_free(d);
    }
    if(n)BN_free(n); if(r)BN_free(r); if(s1)BN_free(s1); if(z1)BN_free(z1);
    if(s2)BN_free(s2); if(z2)BN_free(z2); if(c)BN_CTX_free(c);
    return env->NewStringUTF(res.c_str());
}

/* Hash de un mensaje al estilo Bitcoin: dSHA256( 0x18 "Bitcoin Signed
 * Message:\n" + varint(len) + msg ). */
static void msg_hash(const std::string &msg, uint8_t out32[32]){
    std::string pre; pre += (char)0x18; pre += "Bitcoin Signed Message:\n";
    size_t n=msg.size();
    if(n<0xfd) pre+=(char)n;
    else if(n<=0xffff){ pre+=(char)0xfd; pre+=(char)(n&0xff); pre+=(char)((n>>8)&0xff); }
    else { pre+=(char)0xfe; for(int i=0;i<4;i++) pre+=(char)((n>>(8*i))&0xff); }
    pre+=msg;
    uint8_t h1[32]; SHA256((const uint8_t*)pre.data(),pre.size(),h1); SHA256(h1,32,out32);
}

/* Firma un mensaje con una privada hex (64). Devuelve la firma compacta
 * recuperable en 65 bytes hex (cabecera 27+recid+4 comprimida, + r + s). */
JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_firmarMensaje(JNIEnv *env,jobject,jstring jhex,jstring jmsg){
    const char *hx=env->GetStringUTFChars(jhex,nullptr); std::string h=hx?hx:""; if(hx) env->ReleaseStringUTFChars(jhex,hx);
    std::string m=utf8_de(env,jmsg);   /* UTF-8 de verdad: ver utf8_de */
    LimpiaCadena lh{&h};
    if(h.size()!=64) return env->NewStringUTF("");
    uint8_t k[32]; LimpiaT<uint8_t[32]> lk{&k};
    for(int i=0;i<32;i++){ int a=-1,b=-1; char c1=tolower(h[i*2]),c2=tolower(h[i*2+1]);
        if(c1>='0'&&c1<='9')a=c1-'0'; else if(c1>='a'&&c1<='f')a=c1-'a'+10;
        if(c2>='0'&&c2<='9')b=c2-'0'; else if(c2>='a'&&c2<='f')b=c2-'a'+10;
        if(a<0||b<0) return env->NewStringUTF(""); k[i]=(uint8_t)((a<<4)|b); }
    secp256k1_context *ctx=secp256k1_context_create(SECP256K1_CONTEXT_SIGN);
    uint8_t hash[32]; msg_hash(m,hash);
    secp256k1_ecdsa_recoverable_signature rsig;
    std::string out="";
    if(secp256k1_ec_seckey_verify(ctx,k) &&
       secp256k1_ecdsa_sign_recoverable(ctx,&rsig,hash,k,nullptr,nullptr)){
        uint8_t comp[64]; int recid=0;
        secp256k1_ecdsa_recoverable_signature_serialize_compact(ctx,comp,&recid,&rsig);
        uint8_t full[65]; full[0]=(uint8_t)(27+recid+4);  // +4: clave comprimida
        memcpy(full+1,comp,64);
        char hex[131]; for(int i=0;i<65;i++) snprintf(hex+i*2,3,"%02x",full[i]); out=hex;
    }
    secp256k1_context_destroy(ctx);
    return env->NewStringUTF(out.c_str());
}

/* Verifica una firma (65 bytes hex) sobre un mensaje: recupera la pública y
 * devuelve su dirección P2PKH (comprimida o no según la cabecera), o "". Quien
 * llama compara esa dirección con la que dice ser el firmante. */
JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_verificarMensaje(JNIEnv *env,jobject,jstring jmsg,jstring jsig){
    std::string m=utf8_de(env,jmsg);   /* UTF-8 de verdad: ver utf8_de */
    const char *sg=env->GetStringUTFChars(jsig,nullptr); std::string s=sg?sg:""; if(sg) env->ReleaseStringUTFChars(jsig,sg);
    if(s.size()!=130) return env->NewStringUTF("");
    uint8_t full[65];
    for(int i=0;i<65;i++){ int a=-1,b=-1; char c1=tolower(s[i*2]),c2=tolower(s[i*2+1]);
        if(c1>='0'&&c1<='9')a=c1-'0'; else if(c1>='a'&&c1<='f')a=c1-'a'+10;
        if(c2>='0'&&c2<='9')b=c2-'0'; else if(c2>='a'&&c2<='f')b=c2-'a'+10;
        if(a<0||b<0) return env->NewStringUTF(""); full[i]=(uint8_t)((a<<4)|b); }
    /* Cabecera (BIP137): 27-30 sin comprimir (1...), 31-34 comprimida,
       35-38 P2SH-P2WPKH (3...) y 39-42 P2WPKH (bc1q...). Antes se rechazaba
       todo lo que pasara de 34, así que una firma válida de una dirección 3... o
       bc1q... salía siempre "no coincide". */
    int hdr=full[0]; if(hdr<27||hdr>42) return env->NewStringUTF("");
    int recid=(hdr-27)&3; bool comp=hdr>=31;
    secp256k1_context *ctx=secp256k1_context_create(SECP256K1_CONTEXT_VERIFY);
    uint8_t hash[32]; msg_hash(m,hash);
    secp256k1_ecdsa_recoverable_signature rsig; secp256k1_pubkey pub;
    std::string out="";
    if(secp256k1_ecdsa_recoverable_signature_parse_compact(ctx,&rsig,full+1,recid) &&
       secp256k1_ecdsa_recover(ctx,&pub,&rsig,hash)){
        uint8_t ser[65]; size_t len=comp?33:65;
        secp256k1_ec_pubkey_serialize(ctx,ser,&len,&pub,comp?SECP256K1_EC_COMPRESSED:SECP256K1_EC_UNCOMPRESSED);
        uint8_t sha[32],h160[20]; SHA256(ser,len,sha); RIPEMD160(sha,32,h160);
        char addr[MAX_ADDR]={0}; h160_to_addr(h160,addr); out=addr;
        /* Una clave comprimida firma igual para sus tres direcciones (Electrum y
           Sparrow usan 31-34 también para segwit): se devuelven todas, una por
           línea, y quien llama mira si la que le dicen está entre ellas. */
        if(comp){
            char a3[MAX_ADDR]={0}; h160_to_p2sh(h160,a3);   /* calcula el redeemScript por dentro */
            char ab[MAX_ADDR]={0}; h160_to_bech32(h160,ab);
            out+="\n"; out+=a3; out+="\n"; out+=ab;
        }
    }
    secp256k1_context_destroy(ctx);
    return env->NewStringUTF(out.c_str());
}

/* Derivación pública no endurecida (CKDpub): hijo i de un nodo (pub, chain). */
static bool ckd_pub(secp256k1_context *ctx, const secp256k1_pubkey *par,
                    const uint8_t parChain[32], uint32_t i,
                    secp256k1_pubkey *out, uint8_t outChain[32]){
    uint8_t comp[33]; size_t l=33;
    secp256k1_ec_pubkey_serialize(ctx,comp,&l,par,SECP256K1_EC_COMPRESSED);
    uint8_t data[37]; memcpy(data,comp,33);
    data[33]=(uint8_t)((i>>24)&0xff); data[34]=(uint8_t)((i>>16)&0xff);
    data[35]=(uint8_t)((i>>8)&0xff);  data[36]=(uint8_t)(i&0xff);
    uint8_t I[64]; hmac_sha512(parChain,32,data,37,I);
    *out=*par;
    if(!secp256k1_ec_pubkey_tweak_add(ctx,out,I)) return false;   // + IL·G
    memcpy(outChain,I+32,32);
    return true;
}

/* Primeras [n] direcciones de recepción (m/0/i) de un xpub/ypub/zpub. El tipo
 * de dirección sale de la versión del extended key. Líneas "i=direccion". */
JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_xpubDirecciones(JNIEnv *env,jobject,jstring jx,jint jn){
    const char *xp=env->GetStringUTFChars(jx,nullptr); std::string x=xp?xp:""; if(xp) env->ReleaseStringUTFChars(jx,xp);
    int n=jn; if(n<1)n=1; if(n>50)n=50;
    // base58 → bytes
    BIGNUM *bn=BN_new(),*t=BN_new(),*b=BN_new(); BN_CTX *bc=BN_CTX_new(); BN_zero(bn); BN_set_word(b,58);
    bool okb=true;
    for(char ch: x){ const char *p=strchr(B58A,ch); if(!p){okb=false;break;} BN_mul(bn,bn,b,bc); BN_set_word(t,(unsigned long)(p-B58A)); BN_add(bn,bn,t); }
    std::string res="";
    if(okb && BN_num_bytes(bn)==82){
        uint8_t raw[82]; BN_bn2binpad(bn,raw,82);
        uint8_t h1[32],h2[32]; SHA256(raw,78,h1); SHA256(h1,32,h2);
        if(memcmp(h2,raw+78,4)==0){
            uint32_t ver=((uint32_t)raw[0]<<24)|((uint32_t)raw[1]<<16)|((uint32_t)raw[2]<<8)|raw[3];
            // xpub/ypub/zpub (mainnet) y tpub/upub/vpub (testnet): antes todo lo que no era y/zpub salía como una
            // xpub de mainnet, y un vpub daba direcciones 1... en vez de tb1q...
            bool tn=false; int tipo=0;
            switch(ver){
                case 0x049d7cb2u: tipo=1; break;                  // ypub
                case 0x04b24746u: tipo=2; break;                  // zpub
                case 0x043587cfu: tn=true; break;                 // tpub
                case 0x044a5262u: tn=true; tipo=1; break;         // upub
                case 0x045f1cf6u: tn=true; tipo=2; break;         // vpub
                default: break;
            }
            const uint8_t *chain=raw+13; const uint8_t *key=raw+45;
            secp256k1_context *ctx=secp256k1_context_create(SECP256K1_CONTEXT_VERIFY);
            secp256k1_pubkey acct;
            if(secp256k1_ec_pubkey_parse(ctx,&acct,key,33)){
                secp256k1_pubkey ext; uint8_t extChain[32];
                if(ckd_pub(ctx,&acct,chain,0,&ext,extChain)){   // cadena externa /0
                    for(int i=0;i<n;i++){
                        secp256k1_pubkey child; uint8_t cch[32];
                        if(!ckd_pub(ctx,&ext,extChain,(uint32_t)i,&child,cch)) break;
                        uint8_t c33[33]; size_t cl=33; secp256k1_ec_pubkey_serialize(ctx,c33,&cl,&child,SECP256K1_EC_COMPRESSED);
                        uint8_t sha[32],h160[20]; SHA256(c33,33,sha); RIPEMD160(sha,32,h160);
                        char a[MAX_ADDR]={0};
                        if(tipo==2) h160_to_bech32(h160,a,tn); else if(tipo==1) h160_to_p2sh(h160,a,tn); else h160_to_addr(h160,a,tn);
                        char pre[8]; snprintf(pre,8,"%d=",i); res+=pre; res+=a; res+="\n";
                    }
                }
            }
            secp256k1_context_destroy(ctx);
        }
    }
    BN_free(bn);BN_free(t);BN_free(b);BN_CTX_free(bc);
    return env->NewStringUTF(res.c_str());
}

/* Claves PÚBLICAS hijas de un xpub (cadenas /0/i y /1/i), comprimidas. Para
 * auditar un monedero sin esperar a que las direcciones gasten. Líneas
 * "c/i=pubhex". */
JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_xpubPubkeys(JNIEnv *env,jobject,jstring jx,jint jn){
    const char *xp=env->GetStringUTFChars(jx,nullptr); std::string x=xp?xp:""; if(xp) env->ReleaseStringUTFChars(jx,xp);
    int n=jn; if(n<1)n=1; if(n>500)n=500;
    BIGNUM *bn=BN_new(),*t=BN_new(),*b=BN_new(); BN_CTX *bc=BN_CTX_new(); BN_zero(bn); BN_set_word(b,58);
    bool okb=true; for(char ch: x){ const char *p=strchr(B58A,ch); if(!p){okb=false;break;} BN_mul(bn,bn,b,bc); BN_set_word(t,(unsigned long)(p-B58A)); BN_add(bn,bn,t); }
    std::string res="";
    if(okb && BN_num_bytes(bn)==82){
        uint8_t raw[82]; BN_bn2binpad(bn,raw,82);
        uint8_t h1[32],h2[32]; SHA256(raw,78,h1); SHA256(h1,32,h2);
        if(memcmp(h2,raw+78,4)==0){
            const uint8_t *chain=raw+13; const uint8_t *key=raw+45;
            secp256k1_context *ctx=secp256k1_context_create(SECP256K1_CONTEXT_VERIFY);
            secp256k1_pubkey acct;
            if(secp256k1_ec_pubkey_parse(ctx,&acct,key,33)){
                for(int c=0;c<2;c++){   // 0 = recepción, 1 = cambio
                    secp256k1_pubkey node; uint8_t nch[32];
                    if(!ckd_pub(ctx,&acct,chain,(uint32_t)c,&node,nch)) continue;
                    for(int i=0;i<n;i++){
                        secp256k1_pubkey child; uint8_t cch[32];
                        if(!ckd_pub(ctx,&node,nch,(uint32_t)i,&child,cch)) break;
                        uint8_t c33[33]; size_t cl=33; secp256k1_ec_pubkey_serialize(ctx,c33,&cl,&child,SECP256K1_EC_COMPRESSED);
                        char pre[12]; snprintf(pre,12,"%d/%d=",c,i); res+=pre;
                        for(int k=0;k<33;k++){ char hh[3]; snprintf(hh,3,"%02x",c33[k]); res+=hh; }
                        res+="\n";
                    }
                }
            }
            secp256k1_context_destroy(ctx);
        }
    }
    BN_free(bn);BN_free(t);BN_free(b);BN_CTX_free(bc);
    return env->NewStringUTF(res.c_str());
}

JNIEXPORT void JNICALL
Java_com_hunter_btc_HunterEngine_setTarget(JNIEnv *env,jobject,jstring addr){
    /* Los hilos comparan con g_target_h160 sin cerrojo: con el motor en marcha
       se podía comparar contra un objetivo a medio escribir. */
    if(g_running.load()){ add_log("setTarget ignored: the engine is running"); return; }
    const char *a=addr?env->GetStringUTFChars(addr,nullptr):nullptr;
    if(a&&a[0]){
        uint8_t h160[20]={0};
        if(addr_to_h160(a,h160)){
            memcpy(g_target_h160,h160,20);
            g_has_target=1;
            add_log(std::string("Target: ")+a);
        } else {
            g_has_target=0;
            add_log("ERROR: invalid address");
        }
    } else {
        g_has_target=0;
    }
    if(a) env->ReleaseStringUTFChars(addr,a);
}

JNIEXPORT jboolean JNICALL
Java_com_hunter_btc_HunterEngine_hasTarget(JNIEnv *,jobject){
    return (jboolean)(g_has_target==1);
}

/*
 * Deriva un tramo de direcciones de una rama cualquiera.
 *
 * derive_wallet_json() sólo emitía los índices 0..2 de la rama de recepción, así
 * que la app no podía ni buscar fondos más allá del índice 0 al restaurar una
 * seed, ni elegir una dirección de cambio sin estrenar. Esto expone la
 * derivación completa: propósito (44/49/84/86), rama (0 recepción, 1 cambio),
 * índice inicial y cuántas.
 *
 * Devuelve [{"i":n,"addr":"..."},...]; "[]" si los parámetros no valen.
 */
extern "C" JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_deriveAddresses(JNIEnv *env, jobject, jstring jmn,
                                                 jint purpose, jint change,
                                                 jint from, jint count,
                                                 jboolean jtestnet){
    const bool testnet = (jtestnet==JNI_TRUE);
    /* from+count no puede pasar de 2^31-1: más allá, el índice se vuelve hardened al pasar a uint32 (y from+i
     * desbordaba un int con signo). */
    if(count<=0||count>200||from<0||from>2147483647-count||change<0||change>1) return env->NewStringUTF("[]");
    if(purpose!=44&&purpose!=49&&purpose!=84&&purpose!=86) return env->NewStringUTF("[]");
    const char *mn=env->GetStringUTFChars(jmn,nullptr);
    if(!mn||!mn[0]){ if(mn)env->ReleaseStringUTFChars(jmn,mn); return env->NewStringUTF("[]"); }

    uint8_t seed[64];
    uint32_t cta=0;
    semilla_de_frase(mn,strlen(mn),seed,&cta);
    env->ReleaseStringUTFChars(jmn,mn);

    secp256k1_context *ctx=secp256k1_context_create(SECP256K1_CONTEXT_SIGN);
    HDKey master; { uint8_t s2[64]; memcpy(s2,seed,64); derive_master(s2,&master); OPENSSL_cleanse(s2,sizeof s2); }
    HDKey a,b,c,branch;
    LimpiaT<uint8_t[64]> lseed{&seed};
    LimpiaT<HDKey> lm{&master}, la{&a}, lb{&b}, lc{&c}, lbr{&branch};
    derive_child(ctx,&master,0x80000000u+(uint32_t)purpose,&a);
    /* Coin type: 0' en mainnet, 1' en testnet (SLIP-44). No es cosmetico: son
       ramas distintas del arbol, con claves distintas. Derivar en 0' y luego
       pintar la direccion con el prefijo de testnet daria una direccion que no
       corresponde a ninguna cartera de pruebas de ningun otro programa. */
    derive_child(ctx,&a,0x80000000u+(testnet?1u:0u),&b);
    derive_child(ctx,&b,0x80000000u+cta,&c);
    derive_child(ctx,&c,(uint32_t)change,&branch);

    std::string json="[";
    for(int i=0;i<count;i++){
        HDKey leaf; derive_child(ctx,&branch,(uint32_t)(from+i),&leaf);
        LimpiaT<HDKey> lleaf{&leaf};
        char addr[MAX_ADDR]={0};
        if(purpose==86){
            secp256k1_keypair kp; secp256k1_xonly_pubkey xo; int par=0;
            uint8_t internal[32], tweaked[32];
            if(!secp256k1_keypair_create(ctx,&kp,leaf.key) ||
               !secp256k1_keypair_xonly_pub(ctx,&xo,&par,&kp)) continue;
            secp256k1_xonly_pubkey_serialize(ctx,internal,&xo);
            if(!taproot_tweak_pubkey(ctx,internal,tweaked)) continue;
            xonly_to_p2tr(tweaked,addr,testnet);
        } else {
            uint8_t h160[20]; pk_to_h160(ctx,leaf.key,h160);
            if(purpose==44)      h160_to_addr(h160,addr,testnet);
            else if(purpose==49) h160_to_p2sh(h160,addr,testnet);
            else                 h160_to_bech32(h160,addr,testnet);
        }
        if(!addr[0]) continue;
        if(json.size()>1) json+=",";
        json+="{\"i\":"; json+=std::to_string(from+i);
        json+=",\"addr\":\""; json+=addr; json+="\"}";
    }
    json+="]";
    secp256k1_context_destroy(ctx);
    return env->NewStringUTF(json.c_str());
}

extern "C" JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_deriveWallet(JNIEnv *env, jobject, jstring jmn,
                                              jboolean jtestnet){
    /* Sin comprobar null: con poca memoria GetStringUTFChars devuelve NULL y se
       derivaba de un puntero nulo. */
    const char *mn=jmn?env->GetStringUTFChars(jmn,nullptr):nullptr;
    if(!mn) return env->NewStringUTF("");
    std::string result=derive_wallet_json(mn,jtestnet==JNI_TRUE);
    env->ReleaseStringUTFChars(jmn,mn);
    return env->NewStringUTF(result.c_str());
}

/* =========================================================
   Build + Sign raw Bitcoin transaction
   Input JSON: {"mnemonic":"...","path":"m/44'/0'/0'/0/0",
                "utxos":[{"txid":"...","vout":0,"amount":1000}],
                "to":"1Addr...","amount":900,"fee":100}
   Returns: hex-encoded signed raw tx
   ========================================================= */
static std::string uint64_le(uint64_t v){
    char buf[16];
    for(int i=0;i<8;i++) buf[i]=(char)((v>>(i*8))&0xFF);
    return std::string(buf,8);
}
static std::string uint32_le(uint32_t v){
    char buf[4];
    for(int i=0;i<4;i++) buf[i]=(char)((v>>(i*8))&0xFF);
    return std::string(buf,4);
}
static std::string varint(uint64_t v){
    char buf[9]; int n=0;
    if(v<0xFD){buf[n++]=(char)v;}
    else if(v<=0xFFFF){buf[n++]=0xFD;buf[n++]=v&0xFF;buf[n++]=(v>>8)&0xFF;}
    else{buf[n++]=0xFE;for(int i=0;i<4;i++)buf[n++]=(v>>(i*8))&0xFF;}
    return std::string(buf,n);
}
static std::string hex_decode(const std::string &hex){
    std::string r; r.resize(hex.size()/2);
    for(size_t i=0;i<r.size();i++){
        int hi=hex[i*2],lo=hex[i*2+1];
        hi=(hi>='a')?hi-'a'+10:(hi>='A')?hi-'A'+10:hi-'0';
        lo=(lo>='a')?lo-'a'+10:(lo>='A')?lo-'A'+10:lo-'0';
        r[i]=(char)((hi<<4)|lo);
    }
    return r;
}
static std::string to_hex(const uint8_t *d,int n){
    static const char *h="0123456789abcdef";
    std::string r; r.resize(n*2);
    for(int i=0;i<n;i++){r[i*2]=h[d[i]>>4];r[i*2+1]=h[d[i]&0xF];}
    return r;
}
static std::string reverse_bytes(const std::string &s){
    std::string r(s.rbegin(),s.rend()); return r;
}
/* BIP341 usa SHA256 SIMPLE para sha_prevouts/amounts/scriptpubkeys/sequences
   y sha_outputs, al contrario que BIP143, que lo hace doble. */
static std::string sha256(const std::string &data){
    uint8_t h[32];
    SHA256((const uint8_t*)data.data(),data.size(),h);
    return std::string((char*)h,32);
}
static std::string sha256d(const std::string &data){
    uint8_t h1[32],h2[32];
    SHA256((const uint8_t*)data.data(),data.size(),h1);
    SHA256(h1,32,h2);
    return std::string((char*)h2,32);
}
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
/* red: 0 mainnet, 1 testnet. El destino tiene que ser de la red de la petición. */
static std::string addr_to_spk(const char *addr, int red) { return addr_destino_spk(addr, red); }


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
static const uint32_t TX_SEQUENCE = 0xFFFFFFFD;

static std::string build_and_sign_tx(const std::string &req){
    secp256k1_context *ctx=secp256k1_context_create(SECP256K1_CONTEXT_SIGN);
    std::string mnemonic=json_str(req,"mnemonic");
    std::string path=json_str(req,"path");
    std::string to_addr=json_str(req,"to");
    int64_t send_sat=json_int(req,"amount");
    int64_t fee_sat=json_int(req,"fee");
    /* nLockTime. Iba fijo a 0 en los seis sitios donde aparece —tres preimágenes
       de firma y tres serializaciones—, lo que permite reminar el último bloque
       e incluir esta transacción (fee sniping). Con la altura actual sólo vale a
       partir del siguiente. Tiene que ser IDÉNTICO en la firma y en la
       transacción; por eso es una sola variable.
       Si Kotlin no pudo consultar la altura manda 0 y se mantiene lo de antes:
       inventar un número dejaría la transacción sin validez hasta alcanzarlo. */
    int64_t lt=json_int(req,"locktime");
    uint32_t locktime=(lt>0&&lt<500000000)?(uint32_t)lt:0u;
    /* Tres formas de gastar. Antes sólo existía is_segwit —"la ruta contiene
       84'"— y un is_p2sh que no se usaba en ningún sitio, así que m/49' caía en
       la rama heredada y se firmaba como P2PKH. La firma no satisface el script
       P2SH real, así que la red rechazaba la transacción sin más explicación.

       P2SH-P2WPKH (BIP49) firma con el MISMO sighash BIP143 que P2WPKH —el
       scriptCode es el mismo 76a914<h160>88ac—; lo único que cambia es el
       scriptPubKey del cambio y que el input lleva el redeemScript en su
       scriptSig. Verificado contra el vector P2SH-P2WPKH de BIP143. */
    enum SpendType { SP_LEGACY, SP_P2SH_P2WPKH, SP_P2WPKH, SP_P2TR };
    /* El tipo sale del PROPÓSITO, que es el primer nivel ("m/86'/…"). Buscar la
       subcadena "86'" también casaba con una cuenta 86' o un índice; no. */
    // «84h» / «84H» son «84'» (ruta_bip32_parse los acepta): mirar el texto tal cual daba la clave BIP84 pero
    // firmaba como P2PKH, y la red rechazaba la transacción sin explicación.
    std::string ruta_tipo=path; for(char &ch: ruta_tipo) if(ch=='h'||ch=='H') ch='\'';
    auto propositoEs=[&](const char *p){ return ruta_tipo.rfind(p,0)==0; };
    SpendType stype = propositoEs("m/86'/") ? SP_P2TR
                    : propositoEs("m/84'/") ? SP_P2WPKH
                    : propositoEs("m/49'/") ? SP_P2SH_P2WPKH
                    : SP_LEGACY;
    bool is_segwit = (stype==SP_P2SH_P2WPKH || stype==SP_P2WPKH);
    /* La clave: de la seed y la ruta, o de un WIF.
     *
     * Con una cartera WIF —las claves sueltas, los hallazgos pasados a la
     * cartera— no había forma de firmar: esto sólo sabía derivar de una seed,
     * y Kotlin paraba antes con "Unsupported address type". Así que los
     * hallazgos se podían ver pero no gastar desde la app.
     *
     * Sólo WIF comprimido (K/L): la dirección que enseña la app para un WIF
     * es la de la clave pública comprimida, P2PKH, y es la que se gasta aquí.
     * Uno sin comprimir (5...) tendría los fondos en OTRA dirección. */
    std::string wif=json_str(req,"wif");
    /* Comprimida (K/L, o c en testnet) o sin comprimir (5, o 9 en testnet). La
       red la dice la petición: una WIF de la otra red no se acepta. */
    bool wif_comprimida=true;
    bool red_testnet=(json_int(req,"testnet")==1);
    uint8_t seed[64]={0};
    HDKey hd; memset(&hd,0,sizeof(hd));
    /* Al salir por cualquier camino (también los ERROR tempranos) se borran la
       semilla, la clave y la frase/WIF. Antes sólo algunos returns lo hacían. */
    struct LimpiaBytes { uint8_t *p; size_t n; ~LimpiaBytes(){ OPENSSL_cleanse(p,n); } };
    struct LimpiaTexto { std::string *t; ~LimpiaTexto(){ if(!t->empty()) OPENSSL_cleanse(&(*t)[0],t->size()); } };
    LimpiaBytes guarda_seed{seed,sizeof seed}, guarda_hd{(uint8_t*)&hd,sizeof hd};
    LimpiaTexto guarda_wif{&wif}, guarda_mn{&mnemonic};
    if(!wif.empty()){
        if(!wif_decode(wif.c_str(),hd.key,&wif_comprimida,red_testnet)||!secp256k1_ec_seckey_verify(ctx,hd.key)){
            secp256k1_context_destroy(ctx);return "ERROR:bad_wif";
        }
        /* El tipo de dirección de la clave: la petición lo dice ("wif_tipo"). Sin
           él, P2PKH como antes. Las tres de segwit necesitan la clave comprimida. */
        std::string wif_tipo=json_str(req,"wif_tipo");
        if(wif_tipo=="p2wpkh")      stype=SP_P2WPKH;
        else if(wif_tipo=="p2sh")   stype=SP_P2SH_P2WPKH;
        else if(wif_tipo=="p2tr")   stype=SP_P2TR;
        else                        stype=SP_LEGACY;
        if(stype!=SP_LEGACY && !wif_comprimida){secp256k1_context_destroy(ctx);return "ERROR:segwit_needs_compressed_wif";}
        is_segwit=(stype==SP_P2WPKH||stype==SP_P2SH_P2WPKH);
    }else{
        semilla_de_frase(mnemonic.c_str(),mnemonic.size(),seed);
        if(!derive_path(ctx,seed,path.empty()?"m/44'/0'/0'/0/0":path.c_str(),&hd)){
            OPENSSL_cleanse(seed,sizeof seed);
            secp256k1_context_destroy(ctx); return "ERROR:bad_path";
        }
    }
    uint8_t pub33[33]; get_pub33(ctx,hd.key,pub33);
    uint8_t h160[20]; pk_to_h160(ctx,hd.key,h160);
    /* Una WIF sin comprimir controla OTRA dirección: la P2PKH del hash de su clave
       de 65 bytes. La firma y el scriptSig llevan esa clave, no la comprimida. */
    uint8_t pubUso[65]; size_t pubUsoLen=33;
    memcpy(pubUso,pub33,33);
    if(!wif.empty() && !wif_comprimida){
        secp256k1_pubkey pk65; size_t l65=65;
        secp256k1_ec_pubkey_create(ctx,&pk65,hd.key);
        secp256k1_ec_pubkey_serialize(ctx,pubUso,&l65,&pk65,SECP256K1_EC_UNCOMPRESSED);
        pubUsoLen=65;
        wif_hash160(pubUso,65,h160);
    }
    /* redeemScript de BIP49: OP_0 <h160>, 22 bytes. La dirección 3... es
       base58(0x05 | hash160(redeemScript)). */
    std::string redeem;
    redeem+='\x00'; redeem+='\x14'; redeem+=std::string((char*)h160,20);
    uint8_t redeem_h160[20];
    { uint8_t sh[32]; SHA256((const uint8_t*)redeem.data(),redeem.size(),sh);
      RIPEMD160(sh,32,redeem_h160); }

    /* Taproot BIP86: la clave que va en el script es la INTERNA ajustada con
       t = tagged_hash("TapTweak", xonly(P)), sin árbol de scripts. El par de
       claves se ajusta con la misma t, así que keypair_xonly_tweak_add resuelve
       de paso la paridad —que es donde es fácil equivocarse—. */
    secp256k1_keypair tr_kp;
    uint8_t tr_xonly[32] = {0};
    bool tr_ok = false;
    if(stype==SP_P2TR){
        secp256k1_xonly_pubkey xo; int par=0;
        if(secp256k1_keypair_create(ctx,&tr_kp,hd.key) &&
           secp256k1_keypair_xonly_pub(ctx,&xo,&par,&tr_kp)){
            uint8_t internal[32];
            secp256k1_xonly_pubkey_serialize(ctx,internal,&xo);
            uint8_t tweak[32];
            tagged_hash("TapTweak",internal,32,tweak);
            if(secp256k1_keypair_xonly_tweak_add(ctx,&tr_kp,tweak) &&
               secp256k1_keypair_xonly_pub(ctx,&xo,&par,&tr_kp)){
                secp256k1_xonly_pubkey_serialize(ctx,tr_xonly,&xo);
                tr_ok = true;
            }
        }
        if(!tr_ok){secp256k1_context_destroy(ctx);return "ERROR:taproot_key";}
    }

    /* scriptPubKey de la ENTRADA que se gasta. Ojo: en la firma heredada esto
       hace también de scriptCode del input, así que no puede ser la dirección
       de cambio — por eso spk_change va aparte. */
    std::string spk_me;
    if(stype==SP_P2TR){
        spk_me+='\x51'; spk_me+='\x20'; spk_me+=std::string((char*)tr_xonly,32);
    } else if(stype==SP_P2WPKH){
        spk_me+='\x00'; spk_me+='\x14'; spk_me+=std::string((char*)h160,20);
    } else if(stype==SP_P2SH_P2WPKH){
        spk_me+='\xa9'; spk_me+='\x14';
        spk_me+=std::string((char*)redeem_h160,20); spk_me+='\x87';
    } else {
        spk_me+='\x76'; spk_me+='\xa9'; spk_me+='\x14';
        spk_me+=std::string((char*)h160,20); spk_me+='\x88'; spk_me+='\xac';
    }
    // parse UTXOs
    struct UTXO { std::string txid; uint32_t vout; int64_t amount; };
    std::vector<UTXO> utxos;
    size_t ap=json_find_key(req,"utxos");
    if(ap!=std::string::npos&&ap<req.size()&&req[ap]=='['){
        ap+=1;
        while(ap<req.size()&&req[ap]!=']'){
            size_t ob=req.find('{',ap); if(ob==std::string::npos)break;
            size_t cb=req.find('}',ob); if(cb==std::string::npos)break;
            std::string u=req.substr(ob,cb-ob+1);
            UTXO ut; ut.txid=json_str(u,"txid"); ut.vout=(uint32_t)json_int(u,"vout"); ut.amount=json_int(u,"amount");
            utxos.push_back(ut); ap=cb+1;
        }
    }
    /* Salidas. Con "outputs" son varias: cada una con "to" y "amount", o con
       "data" (hex) para un OP_RETURN de importe 0. Sin "outputs" sigue valiendo
       el par "to"/"amount" de siempre. */
    struct Salida { std::string spk; int64_t valor; };
    std::vector<Salida> salidas;
    size_t op=json_find_key(req,"outputs");
    if(op!=std::string::npos && op<req.size() && req[op]=='['){
        size_t p=op+1;
        while(p<req.size() && req[p]!=']'){
            size_t ob=req.find('{',p); if(ob==std::string::npos) break;
            size_t cb=req.find('}',ob); if(cb==std::string::npos) break;
            std::string o=req.substr(ob,cb-ob+1);
            Salida sa;
            std::string dato=json_str(o,"data");
            if(!dato.empty()){ sa.spk=op_return_spk(dato); sa.valor=0; }
            else { sa.spk=addr_to_spk(json_str(o,"to").c_str(), red_testnet?1:0); sa.valor=json_int(o,"amount"); }
            if(sa.spk.empty()){secp256k1_context_destroy(ctx);return "ERROR:bad_to_address";}
            if(sa.valor<0){secp256k1_context_destroy(ctx);return "ERROR:invalid_params";}
            salidas.push_back(sa); p=cb+1;
        }
    } else if(!to_addr.empty()){
        Salida sa; sa.spk=addr_to_spk(to_addr.c_str(), red_testnet?1:0); sa.valor=send_sat;
        if(sa.spk.empty()){secp256k1_context_destroy(ctx);return "ERROR:bad_to_address";}
        salidas.push_back(sa);
    }
    /* Ningún importe puede pasar del total de bitcoin; así las sumas no desbordan. */
    const int64_t MAX_SAT=2100000000000000LL;
    /* La comisión también tiene tope: con fee = LLONG_MAX, `total_in-send_total-fee_sat` desbordaba (UB) y
       salía un "cambio" de ~9e18 sat que pasaba la comprobación de más abajo. */
    if(fee_sat<0||fee_sat>MAX_SAT){secp256k1_context_destroy(ctx);return "ERROR:invalid_params";}
    int64_t send_total=0;
    for(auto &sa:salidas){
        /* Sólo un OP_RETURN puede ir a 0: una salida de pago sin importe se firmaba tal cual. */
        bool es_datos=!sa.spk.empty()&&(uint8_t)sa.spk[0]==0x6a;
        if(sa.valor<0||(sa.valor==0&&!es_datos)||sa.valor>MAX_SAT){secp256k1_context_destroy(ctx);return "ERROR:invalid_params";}
        send_total+=sa.valor;
        if(send_total>MAX_SAT){secp256k1_context_destroy(ctx);return "ERROR:invalid_params";}
    }
    if(utxos.empty()||salidas.empty()||send_total<=0){secp256k1_context_destroy(ctx);return "ERROR:invalid_params";}
    int64_t total_in=0;
    for(auto &u:utxos){
        if(u.amount<0||u.amount>MAX_SAT){secp256k1_context_destroy(ctx);return "ERROR:invalid_params";}
        /* El txid es de 32 bytes: uno más corto firmaba una transacción con un outpoint de otro tamaño. */
        if(u.txid.size()!=64){secp256k1_context_destroy(ctx);return "ERROR:invalid_params";}
        total_in+=u.amount;
        if(total_in>MAX_SAT){secp256k1_context_destroy(ctx);return "ERROR:invalid_params";}
    }
    int64_t change=total_in-send_total-fee_sat;
    /* Sin esto, si las entradas no cubren importe+comisión, has_change quedaba
       en false y se firmaba una transacción que gasta más de lo que entra: la
       red la rechaza y no hay forma de saber por qué. Kotlin ya lo comprueba,
       pero esto firma dinero y no debe fiarse de quien le llame. */
    if(change<0){secp256k1_context_destroy(ctx);return "ERROR:insufficient_funds";}
    /* Límite de polvo de la salida de cambio: el de su tipo de dirección (294 en
       bc1q, 330 en bc1p, 546 en P2PKH), el mismo que usa la app al decidir. */
    int64_t dust_sat=json_int(req,"dust");
    if(dust_sat<=0) dust_sat=546;
    bool has_change=(change>dust_sat);

    /* Dirección de cambio.
     *
     * El cambio volvía a la MISMA dirección de la que se gastaba. Eso deja en la
     * cadena la constancia de que esas monedas siguen siendo tuyas y va
     * encadenando tu historial: cualquiera que mire una transacción sabe cuál de
     * las dos salidas es el cambio. Las carteras usan la rama .../1/k para esto.
     *
     * Si la petición trae "change_path" se deriva esa clave y el cambio va allí.
     * Sin ella se mantiene el comportamiento anterior, para no romper a quien
     * llame sin el campo. */
    std::string spk_change = spk_me;
    /* Con WIF no hay seed de la que derivar el cambio: vuelve a la misma
       dirección. */
    std::string change_path = wif.empty() ? json_str(req,"change_path") : std::string();
    if(has_change && !change_path.empty()){
        HDKey ch;
        /* Ruta de cambio inválida: no se manda el cambio a una clave que ninguna
           cartera derivaría jamás. */
        if(!derive_path(ctx,seed,change_path.c_str(),&ch)){
            OPENSSL_cleanse(seed,sizeof seed); OPENSSL_cleanse(&hd,sizeof hd);
            secp256k1_context_destroy(ctx); return "ERROR:bad_change_path";
        }
        if(stype==SP_P2TR){
            secp256k1_keypair kp; secp256k1_xonly_pubkey xo; int par=0;
            uint8_t internal[32], tw[32];
            if(secp256k1_keypair_create(ctx,&kp,ch.key) &&
               secp256k1_keypair_xonly_pub(ctx,&xo,&par,&kp)){
                secp256k1_xonly_pubkey_serialize(ctx,internal,&xo);
                if(taproot_tweak_pubkey(ctx,internal,tw)){
                    spk_change.clear();
                    spk_change+='\x51'; spk_change+='\x20';
                    spk_change+=std::string((char*)tw,32);
                }
            }
        } else {
            uint8_t ch160[20]; pk_to_h160(ctx,ch.key,ch160);
            spk_change.clear();
            if(stype==SP_P2WPKH){
                spk_change+='\x00'; spk_change+='\x14';
                spk_change+=std::string((char*)ch160,20);
            } else if(stype==SP_P2SH_P2WPKH){
                std::string rd; rd+='\x00'; rd+='\x14'; rd+=std::string((char*)ch160,20);
                uint8_t sh[32], rh[20];
                SHA256((const uint8_t*)rd.data(),rd.size(),sh); RIPEMD160(sh,32,rh);
                spk_change+='\xa9'; spk_change+='\x14';
                spk_change+=std::string((char*)rh,20); spk_change+='\x87';
            } else {
                spk_change+='\x76'; spk_change+='\xa9'; spk_change+='\x14';
                spk_change+=std::string((char*)ch160,20);
                spk_change+='\x88'; spk_change+='\xac';
            }
        }
        /* Si algo falló arriba, spk_change sigue siendo spk_me: se pierde
           privacidad pero el dinero vuelve a una dirección propia. */
    }

    // Build outputs bytes (shared for sighash)
    std::string outs_bytes;
    for(auto &sa:salidas){ outs_bytes+=uint64_le((uint64_t)sa.valor); outs_bytes+=varint(sa.spk.size()); outs_bytes+=sa.spk; }
    if(has_change){outs_bytes+=uint64_le((uint64_t)change);outs_bytes+=varint(spk_change.size());outs_bytes+=spk_change;}
    /* Número de salidas: las de la petición más la de cambio, si la hay. */
    const size_t n_outs = salidas.size() + (has_change ? 1 : 0);
    /* Sin firmar ("unsigned": 1): la transacción sin scriptSig ni testigos, con las
       mismas entradas, salidas y locktime que la firmada. Es la base de una PSBT
       que firmará otro aparato. No toca la clave. */
    if(json_int(req,"unsigned")==1){
        std::string u;
        u+=uint32_le(1);
        u+=varint(utxos.size());
        for(auto &ut:utxos){ u+=reverse_bytes(hex_decode(ut.txid)); u+=uint32_le(ut.vout); u+='\x00'; u+=uint32_le(TX_SEQUENCE); }
        u+=varint(n_outs); u+=outs_bytes; u+=uint32_le(locktime);
        secp256k1_context_destroy(ctx);
        OPENSSL_cleanse(seed,sizeof seed); OPENSSL_cleanse(&hd,sizeof hd);
        return to_hex((const uint8_t*)u.data(),(int)u.size());
    }
    std::vector<std::string> sigs;
    if(stype==SP_P2TR){
        /* BIP341, gasto por clave con SIGHASH_DEFAULT (0x00) y sin annex.
           Todas las entradas son de la misma dirección, así que comparten
           scriptPubKey. Verificado contra los vectores de BIP341: los cinco
           hashes intermedios y los siete sigHash de keyPathSpending. */
        std::string prevouts, amounts, spks, seqs;
        for(auto &u:utxos){
            prevouts+=reverse_bytes(hex_decode(u.txid));
            prevouts+=uint32_le(u.vout);
            amounts+=uint64_le(u.amount);
            spks+=varint(spk_me.size()); spks+=spk_me;
            seqs+=uint32_le(TX_SEQUENCE);
        }
        std::string sha_prevouts=sha256(prevouts), sha_amounts=sha256(amounts);
        std::string sha_spks=sha256(spks), sha_seqs=sha256(seqs);
        std::string sha_outs=sha256(outs_bytes);

        for(size_t ii=0;ii<utxos.size();ii++){
            std::string m;
            m+='\x00';                 /* epoch */
            m+='\x00';                 /* hash_type = SIGHASH_DEFAULT */
            m+=uint32_le(1);           /* nVersion */
            m+=uint32_le(locktime);           /* nLockTime */
            m+=sha_prevouts; m+=sha_amounts; m+=sha_spks; m+=sha_seqs;
            m+=sha_outs;
            m+='\x00';                 /* spend_type: clave, sin annex */
            m+=uint32_le((uint32_t)ii);/* input_index */

            uint8_t sighash[32];
            tagged_hash("TapSighash",(const uint8_t*)m.data(),m.size(),sighash);

            uint8_t sig64[64];
            if(!secp256k1_schnorrsig_sign32(ctx,sig64,sighash,&tr_kp,nullptr)){
                secp256k1_context_destroy(ctx);return "ERROR:schnorr_sign";
            }
            /* Con SIGHASH_DEFAULT la firma son 64 bytes pelados: NO se le añade
               el byte de tipo, al revés que en ECDSA. */
            sigs.push_back(std::string((char*)sig64,64));
        }

        std::string tx;
        tx+=uint32_le(1);
        tx+='\x00'; tx+='\x01';        /* marker + flag */
        tx+=varint(utxos.size());
        for(auto &u:utxos){
            tx+=reverse_bytes(hex_decode(u.txid));
            tx+=uint32_le(u.vout);
            tx+='\x00';                /* scriptSig vacío */
            tx+=uint32_le(TX_SEQUENCE);
        }
        tx+=varint(n_outs);
        tx+=outs_bytes;
        for(size_t i=0;i<utxos.size();i++){
            tx+='\x01';                /* un solo elemento de testigo */
            tx+=varint(sigs[i].size()); tx+=sigs[i];
        }
        tx+=uint32_le(locktime);
        secp256k1_context_destroy(ctx);
        /* La semilla y la clave no se quedan en la pila al volver. */
        OPENSSL_cleanse(seed,sizeof seed); OPENSSL_cleanse(&hd,sizeof hd);
        return to_hex((const uint8_t*)tx.data(),(int)tx.size());
    }
    if(is_segwit){
        // BIP143
        // hashPrevouts
        std::string all_prevouts;
        for(auto &u:utxos){all_prevouts+=reverse_bytes(hex_decode(u.txid));all_prevouts+=uint32_le(u.vout);}
        std::string hPrevouts=sha256d(all_prevouts);
        // hashSequence
        std::string all_seq;
        for(size_t i=0;i<utxos.size();i++) all_seq+=uint32_le(TX_SEQUENCE);
        std::string hSequence=sha256d(all_seq);
        // hashOutputs
        std::string hOutputs=sha256d(outs_bytes);
        for(size_t ii=0;ii<utxos.size();ii++){
            // scriptCode for P2WPKH
            std::string scriptCode;
            scriptCode+='\x76'; scriptCode+='\xa9'; scriptCode+='\x14';
            scriptCode+=std::string((char*)h160,20);
            scriptCode+='\x88'; scriptCode+='\xac';
            std::string pre;
            pre+=uint32_le(1); // version
            pre+=hPrevouts;
            pre+=hSequence;
            pre+=reverse_bytes(hex_decode(utxos[ii].txid));
            pre+=uint32_le(utxos[ii].vout);
            pre+=varint(scriptCode.size()); pre+=scriptCode;
            pre+=uint64_le(utxos[ii].amount);
            pre+=uint32_le(TX_SEQUENCE);
            pre+=hOutputs;
            pre+=uint32_le(locktime); // locktime
            pre+=uint32_le(1); // SIGHASH_ALL
            std::string hash=sha256d(pre);
            secp256k1_ecdsa_signature sig;
            secp256k1_ecdsa_sign(ctx,&sig,(const uint8_t*)hash.data(),hd.key,nullptr,nullptr);
            secp256k1_ecdsa_signature_normalize(ctx,&sig,&sig);
            uint8_t der[72]; size_t dlen=72;
            secp256k1_ecdsa_signature_serialize_der(ctx,der,&dlen,&sig);
            std::string sigder; sigder+=std::string((char*)der,dlen); sigder+='\x01';
            sigs.push_back(sigder);
        }
        // Segwit tx: version + marker + flag + inputs + outputs + witness + locktime
        std::string tx;
        tx+=uint32_le(1);
        tx+='\x00'; tx+='\x01'; // marker + flag
        tx+=varint(utxos.size());
        /* P2WPKH nativo va con scriptSig vacío. P2SH-P2WPKH lleva ahí un único
           empujón del redeemScript (0x16 seguido de sus 22 bytes): eso es lo que
           satisface el script P2SH y hace que el nodo trate el input como
           SegWit. Sin esto la transacción no es gastable. */
        std::string ssig;
        if(stype==SP_P2SH_P2WPKH){ ssig+=(char)redeem.size(); ssig+=redeem; }
        for(auto &u:utxos){
            tx+=reverse_bytes(hex_decode(u.txid));
            tx+=uint32_le(u.vout);
            tx+=varint(ssig.size()); tx+=ssig;
            tx+=uint32_le(TX_SEQUENCE);
        }
        tx+=varint(n_outs);
        tx+=outs_bytes;
        // witness for each input
        for(size_t i=0;i<utxos.size();i++){
            tx+='\x02'; // 2 witness items
            tx+=varint(sigs[i].size()); tx+=sigs[i];
            tx+=(char)33; tx+=std::string((char*)pub33,33);
        }
        tx+=uint32_le(locktime);
        secp256k1_context_destroy(ctx);
        /* La semilla y la clave no se quedan en la pila al volver. */
        OPENSSL_cleanse(seed,sizeof seed); OPENSSL_cleanse(&hd,sizeof hd);
        return to_hex((const uint8_t*)tx.data(),(int)tx.size());
    } else {
        // Legacy P2PKH
        for(size_t ii=0;ii<utxos.size();ii++){
            std::string pre;
            pre+=uint32_le(1);
            pre+=varint(utxos.size());
            for(size_t j=0;j<utxos.size();j++){
                pre+=reverse_bytes(hex_decode(utxos[j].txid));
                pre+=uint32_le(utxos[j].vout);
                if(j==ii){pre+=varint(spk_me.size());pre+=spk_me;}
                else{pre+='\x00';}
                pre+=uint32_le(TX_SEQUENCE);
            }
            pre+=varint(n_outs);
            pre+=outs_bytes;
            pre+=uint32_le(locktime);
            pre+=uint32_le(1);
            std::string hash=sha256d(pre);
            secp256k1_ecdsa_signature sig;
            secp256k1_ecdsa_sign(ctx,&sig,(const uint8_t*)hash.data(),hd.key,nullptr,nullptr);
            secp256k1_ecdsa_signature_normalize(ctx,&sig,&sig);
            uint8_t der[72]; size_t dlen=72;
            secp256k1_ecdsa_signature_serialize_der(ctx,der,&dlen,&sig);
            std::string sigscript;
            sigscript+=(char)(dlen+1); sigscript+=std::string((char*)der,dlen); sigscript+='\x01';
            sigscript+=(char)pubUsoLen; sigscript+=std::string((char*)pubUso,pubUsoLen);
            sigs.push_back(sigscript);
        }
        std::string tx;
        tx+=uint32_le(1);
        tx+=varint(utxos.size());
        for(size_t i=0;i<utxos.size();i++){
            tx+=reverse_bytes(hex_decode(utxos[i].txid));
            tx+=uint32_le(utxos[i].vout);
            tx+=varint(sigs[i].size()); tx+=sigs[i];
            tx+=uint32_le(TX_SEQUENCE);
        }
        tx+=varint(n_outs);
        tx+=outs_bytes;
        tx+=uint32_le(locktime);
        secp256k1_context_destroy(ctx);
        /* La semilla y la clave no se quedan en la pila al volver. */
        OPENSSL_cleanse(seed,sizeof seed); OPENSSL_cleanse(&hd,sizeof hd);
        return to_hex((const uint8_t*)tx.data(),(int)tx.size());
    }
}

extern "C" JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_buildAndSignTx(JNIEnv *env,jobject,jstring jreq){
    const char *req=jreq?env->GetStringUTFChars(jreq,nullptr):nullptr;
    if(!req) return env->NewStringUTF("ERROR:invalid_params");
    std::string copia(req);
    env->ReleaseStringUTFChars(jreq,req);
    std::string result=build_and_sign_tx(copia);
    /* La petición lleva la semilla o el WIF: no se deja en la memoria del proceso. */
    if(!copia.empty()) OPENSSL_cleanse(&copia[0],copia.size());
    return env->NewStringUTF(result.c_str());
}

JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_getLastKey(JNIEnv *env,jobject){
    // En secuencial, desde donde hay que reanudar: el lote sin terminar más bajo (lo que otros hilos dejaron a
    // medias al parar), no el último repartido.
    uint8_t reanuda[32]; bool hay_en_vuelo=false;
    if(g_sequential.load()!=0){
        std::lock_guard<std::mutex> ls(g_seq_mutex);
        if(!g_en_vuelo.empty()){ memcpy(reanuda,g_en_vuelo.begin()->first.data(),32); hay_en_vuelo=true; }
    }
    std::lock_guard<std::mutex> lk(g_last_key_mutex);
    char hex[65];
    for(int i=0;i<32;i++) sprintf(hex+i*2,"%02x",hay_en_vuelo?reanuda[i]:g_last_key[i]);
    hex[64]=0;
    return env->NewStringUTF(hex);
}

JNIEXPORT void JNICALL
Java_com_hunter_btc_HunterEngine_setBigCores(JNIEnv *env, jobject, jintArray cores, jboolean enable){
    g_use_affinity = enable;
    if (!enable) return;
    jint *c = env->GetIntArrayElements(cores, nullptr);
    int n = env->GetArrayLength(cores);
    g_n_big_cores = 0;
    for(int i=0;i<n&&i<8;i++){
        g_big_cores[i]=c[i];
        if(c[i]>=0) g_n_big_cores++;
    }
    env->ReleaseIntArrayElements(cores, c, JNI_ABORT);
}

JNIEXPORT void JNICALL
Java_com_hunter_btc_HunterEngine_setBatchSize(JNIEnv *env, jobject, jint size){
    g_batch_size.store(size);
}

JNIEXPORT void JNICALL
Java_com_hunter_btc_HunterEngine_setSequential(JNIEnv *env, jobject, jboolean seq){
    g_sequential.store(seq ? 1 : 0);
    if(seq) {
        std::lock_guard<std::mutex> lk(g_seq_mutex);
        memcpy(g_seq_pos, g_range_start, 32);
    }
}



/* ¿Se paro el motor porque el secuencial recorrio el rango entero? */
JNIEXPORT jboolean JNICALL
Java_com_hunter_btc_HunterEngine_rangoCompleto(JNIEnv *, jobject){
    return (jboolean)(g_rango_completo.load()!=0);
}

JNIEXPORT jint JNICALL
Java_com_hunter_btc_HunterEngine_getBatchSize(JNIEnv *env, jobject){
    return g_batch_size.load();
}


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

/* =========================================================
   AUDITORÍA TAPROOT: fuerza bruta con el tweak de BIP341.
   Aparte del motor del Scanner (g_running/g_mode/g_h160…): no comparte
   estado con él, así que se puede dejar corriendo a la vez que un escaneo
   normal sin que se pisen. Ver taproot_audit.h para el porqué (ni Kangaroo
   ni BSGS sirven con una clave tweakeada) y tools/ec-harness/taproot_audit.cpp
   para las pruebas del motor en sí, sin Android.
   ========================================================= */
static tr_audit::Objetivos g_tr_obj;
static std::atomic<bool> g_tr_cargando(false);
static std::atomic<bool> g_tr_corriendo(false);
static std::atomic<bool> g_tr_parar(false);
static std::atomic<uint64_t> g_tr_claimed(0);   /* siguiente offset sin repartir */
static std::atomic<uint64_t> g_tr_done(0);      /* candidatas ya probadas */
static uint64_t g_tr_width = 0;                 /* ancho del rango (candidatas totales) */
static uint8_t  g_tr_start[32] = {0};
static char g_tr_status[256] = "";
static std::mutex g_tr_status_mtx;
static std::string g_tr_path;
static std::atomic<uint64_t> g_tr_reanudo_desde(0);   /* por dónde seguir: 0 = desde el principio */
/* Reanudación EXACTA. Los lotes se reparten en orden pero terminan en cualquier orden, así que
   g_tr_done (cuántas se probaron) no es un prefijo: reanudar desde ahí se saltaría lo que quedó a
   medias. Cada hilo anota el principio del lote que lleva entre manos (TR_LIBRE si ninguno), y el
   punto seguro es el mínimo de esos y de lo repartido: todo lo anterior está probado. A cambio, al
   reanudar se repite como mucho un lote por hilo. */
static const uint64_t TR_LIBRE = ~0ULL;
static const int TR_MAX_HILOS = 64;
static std::atomic<uint64_t> g_tr_en_curso[TR_MAX_HILOS];

/* Mismo patrón que entregar_al_baul: adjunta el hilo nativo a la JVM sólo para esta llamada. Se usa para
   avisar de que el barrido ha terminado (solo o parado), también si la pantalla no está abierta: el hilo
   envoltorio de taprootIniciar sigue vivo aunque se cierre la Activity. */
static void avisar_tr_terminado(bool completo){
    if(!g_vm || !g_engine_cls || !g_tr_terminado) return;
    JNIEnv *env=nullptr; bool adjuntado=false;
    jint st=g_vm->GetEnv((void**)&env,JNI_VERSION_1_6);
    if(st==JNI_EDETACHED){ if(g_vm->AttachCurrentThread(&env,nullptr)!=JNI_OK) return; adjuntado=true; }
    else if(st!=JNI_OK) return;
    env->CallStaticVoidMethod(g_engine_cls,g_tr_terminado,(jboolean)(completo?JNI_TRUE:JNI_FALSE));
    if(env->ExceptionCheck()) env->ExceptionClear();
    if(adjuntado) g_vm->DetachCurrentThread();
}

static void *tr_load_fn(void*){
    char status[256];
    bool ok = tr_audit::cargar(g_tr_path.c_str(), &g_tr_obj, 2'000'000, status, sizeof(status));
    { std::lock_guard<std::mutex> lk(g_tr_status_mtx);
      snprintf(g_tr_status,sizeof(g_tr_status),"%s",status); }
    add_log(std::string("Taproot audit: ")+status);
    (void)ok;
    g_tr_cargando.store(false);
    return nullptr;
}

static const int TR_HILO_LOTE = 4096;   /* candidatas que reclama un hilo de una vez */

static void *tr_worker_fn(void *arg){
    std::atomic<uint64_t> &mio = g_tr_en_curso[(int)(intptr_t)arg];
    secp256k1_context *ctx = secp256k1_context_create(SECP256K1_CONTEXT_SIGN|SECP256K1_CONTEXT_VERIFY);
    if(!ctx){ mio.store(TR_LIBRE); return nullptr; }
    while(!g_tr_parar.load()){
        /* Cota inferior ANTES de reclamar: entre el fetch_add y el store de abajo, quien calcule el
           punto seguro ve un valor que no pasa de este lote. */
        mio.store(g_tr_claimed.load());
        uint64_t desde = g_tr_claimed.fetch_add(TR_HILO_LOTE);
        mio.store(desde);
        if(desde >= g_tr_width){ mio.store(TR_LIBRE); break; }
        uint64_t cuenta = std::min((uint64_t)TR_HILO_LOTE, g_tr_width - desde);
        uint64_t hecho = tr_audit::escanear_bloque_rapido(ctx,&g_tr_obj,g_tr_start,desde,cuenta,g_tr_parar,
            [&](const char *privhex, const char *addr){
                g_found.fetch_add(1);
                char extra[128]; snprintf(extra,sizeof(extra),"TRAUDIT HEX:%s",privhex);
                char wif[60]={0}; uint8_t pk[32];
                for(int b=0;b<32;b++) sscanf(privhex+b*2,"%2hhx",&pk[b]);
                pk_to_wif(pk,wif);
                save_match(privhex,addr,0.0,wif,extra);
                add_log(std::string("*** TAPROOT AUDIT MATCH *** ")+addr);
            });
        g_tr_done.fetch_add(hecho);
        if(hecho < cuenta) break;   /* parar() a mitad de un lote: no pedir más; mio queda en su inicio */
        mio.store(TR_LIBRE);
    }
    secp256k1_context_destroy(ctx);
    return nullptr;
}

extern "C" JNIEXPORT void JNICALL
Java_com_hunter_btc_HunterEngine_taprootCargarObjetivos(JNIEnv *env, jobject, jstring path){
    if(g_tr_corriendo.load()){ add_log("taprootCargarObjetivos: stop the scan first"); return; }
    const char *p = path?env->GetStringUTFChars(path,nullptr):nullptr;
    if(!p) return;
    g_tr_path.assign(p);
    env->ReleaseStringUTFChars(path,p);
    bool libre=false;
    if(!g_tr_cargando.compare_exchange_strong(libre,true)) return;
    std::thread(tr_load_fn, nullptr).detach();
}
extern "C" JNIEXPORT jboolean JNICALL
Java_com_hunter_btc_HunterEngine_taprootCargando(JNIEnv*, jobject){ return g_tr_cargando.load(); }
extern "C" JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_taprootEstadoCarga(JNIEnv *env, jobject){
    std::lock_guard<std::mutex> lk(g_tr_status_mtx);
    return env->NewStringUTF(g_tr_status);
}
extern "C" JNIEXPORT jlong JNICALL
Java_com_hunter_btc_HunterEngine_taprootObjetivos(JNIEnv*, jobject){ return (jlong)g_tr_obj.n; }

/* [startHex] 64 hex (32 bytes, big-endian): el principio del rango. [anchoStr] el número de
   candidatas a probar (decimal, hasta 2^40), como texto porque no cabe en un jint. */
extern "C" JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_taprootIniciar(JNIEnv *env, jobject, jstring startHex, jstring anchoStr, jint hilos){
    if(g_tr_corriendo.load()) return env->NewStringUTF("Already running");
    if(g_tr_cargando.load()) return env->NewStringUTF("Still loading the target list");
    if(!g_tr_obj.n) return env->NewStringUTF("No target addresses loaded");
    const char *sh = startHex?env->GetStringUTFChars(startHex,nullptr):nullptr;
    const char *aw = anchoStr?env->GetStringUTFChars(anchoStr,nullptr):nullptr;
    if(!sh || !aw || strlen(sh)!=64){
        if(sh) env->ReleaseStringUTFChars(startHex,sh); if(aw) env->ReleaseStringUTFChars(anchoStr,aw);
        return env->NewStringUTF("Bad start/width");
    }
    hex_to_bytes32(sh,g_tr_start);
    uint64_t ancho = strtoull(aw,nullptr,10);
    env->ReleaseStringUTFChars(startHex,sh); env->ReleaseStringUTFChars(anchoStr,aw);
    if(ancho==0 || ancho>(1ULL<<40)) return env->NewStringUTF("Width must be between 1 and 2^40");
    g_tr_width = ancho; g_tr_claimed.store(g_tr_reanudo_desde.exchange(0)); g_tr_done.store(g_tr_claimed.load());
    g_tr_parar.store(false); g_tr_corriendo.store(true);
    int n = hilos>0 ? (hilos<TR_MAX_HILOS?hilos:TR_MAX_HILOS) : 1;
    for(int i=0;i<TR_MAX_HILOS;i++) g_tr_en_curso[i].store(TR_LIBRE);
    std::thread([n]{
        std::vector<std::thread> ts;
        for(int i=0;i<n;i++) ts.emplace_back(tr_worker_fn, (void*)(intptr_t)i);
        for(auto &t: ts) t.join();
        // Completo = agotó el rango sin que se pidiera parar antes. Si se pidió parar, aunque el
        // último lote reclamado llegara justo al final, se cuenta como parado: fue a propósito.
        bool completo = !g_tr_parar.load() && g_tr_claimed.load() >= g_tr_width;
        g_tr_corriendo.store(false);
        add_log(completo ? "Taproot audit: finished (range scanned end to end)" : "Taproot audit: stopped");
        avisar_tr_terminado(completo);
    }).detach();
    return env->NewStringUTF("");
}
extern "C" JNIEXPORT void JNICALL
Java_com_hunter_btc_HunterEngine_taprootDetener(JNIEnv*, jobject){ g_tr_parar.store(true); }
/* Por dónde seguir la próxima vez que se llame a taprootIniciar (0 = desde el principio). Hay que
   llamarlo ANTES de taprootIniciar: éste lo lee y lo deja otra vez a 0, así que una reanudación es de
   un solo uso y la siguiente, sin pedirlo, empieza de cero. */
extern "C" JNIEXPORT void JNICALL
Java_com_hunter_btc_HunterEngine_taprootFijarReanudo(JNIEnv*, jobject, jlong desde){
    g_tr_reanudo_desde.store(desde>0?(uint64_t)desde:0);
}
extern "C" JNIEXPORT jboolean JNICALL
Java_com_hunter_btc_HunterEngine_taprootCorriendo(JNIEnv*, jobject){ return g_tr_corriendo.load(); }
/* Por dónde se puede reanudar sin saltarse nada: todo lo anterior está probado (ver g_tr_en_curso).
   Válido también una vez parado el barrido. */
extern "C" JNIEXPORT jlong JNICALL
Java_com_hunter_btc_HunterEngine_taprootSeguro(JNIEnv*, jobject){
    uint64_t m = g_tr_claimed.load();          /* PRIMERO lo repartido, luego los lotes en marcha */
    for(int i=0;i<TR_MAX_HILOS;i++){ uint64_t v=g_tr_en_curso[i].load(); if(v<m) m=v; }
    if(m > g_tr_width) m = g_tr_width;
    return (jlong)m;
}
extern "C" JNIEXPORT jlong JNICALL
Java_com_hunter_btc_HunterEngine_taprootHechas(JNIEnv*, jobject){ return (jlong)g_tr_done.load(); }
extern "C" JNIEXPORT jlong JNICALL
Java_com_hunter_btc_HunterEngine_taprootAncho(JNIEnv*, jobject){ return (jlong)g_tr_width; }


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


/* Pool: fija los canarios (h160 en hex separados por comas; "" los quita). Sólo con el motor parado. */
extern "C" JNIEXPORT jboolean JNICALL
Java_com_hunter_btc_HunterEngine_poolCanarios(JNIEnv *env, jobject, jstring jc){
    if(g_running.load()) return JNI_FALSE;
    const char *c=jc?env->GetStringUTFChars(jc,nullptr):nullptr; std::string s=c?c:""; if(c) env->ReleaseStringUTFChars(jc,c);
    int n=0; std::vector<uint8_t> b;
    for(auto &t: trocear(s,',')){
        if(t.empty()) continue;
        if(n>=MAX_CANARIOS || !de_hex(t,b) || b.size()!=20){ g_n_can.store(0); return JNI_FALSE; }
        memcpy(g_can_h160[n],b.data(),20); memcpy(&g_can_pref[n],b.data(),4); n++;
    }
    { std::lock_guard<std::mutex> lk(g_can_mtx); g_can_hallados.clear(); }
    g_n_can.store(n);
    return JNI_TRUE;
}
/* Los canarios encontrados desde la última llamada: "h160:priv" separados por comas. */
extern "C" JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_poolCanariosHallados(JNIEnv *env, jobject){
    std::string r;
    { std::lock_guard<std::mutex> lk(g_can_mtx);
      for(size_t i=0;i<g_can_hallados.size();i++){ if(i) r+=","; r+=g_can_hallados[i]; }
      for(auto &x: g_can_hallados) OPENSSL_cleanse(&x[0],x.size());
      g_can_hallados.clear(); }
    return env->NewStringUTF(r.c_str());
}

/* ── Auditoría Milk Sad ─────────────────────────────────────────────────────────────────────────── */
static std::atomic<bool>     g_ms_cancel(false);
static std::atomic<bool>     g_ms_corriendo(false);
static std::atomic<uint64_t> g_ms_hechas(0);
static std::atomic<int64_t>  g_ms_resultado(-1);
static std::atomic<uint64_t> g_ms_total(0);

/* Arranca el barrido de [ini, fin) buscando la semilla de 32 bits de la entropia [ent] (hex de 16/24/32
 * bytes), con [hilos] hilos. Devuelve "" si arrancó, o un motivo. */
extern "C" JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_milksadBuscar(JNIEnv *env, jobject, jstring jent, jlong jini, jlong jfin, jint jhilos) {
    if (g_ms_corriendo.load()) return env->NewStringUTF("already running");
    const char *e = jent ? env->GetStringUTFChars(jent, nullptr) : nullptr;
    std::string eh = e ? e : ""; if (e) env->ReleaseStringUTFChars(jent, e);
    std::vector<uint8_t> ent;
    if (!de_hex(eh, ent) || (ent.size() != 16 && ent.size() != 24 && ent.size() != 32)) return env->NewStringUTF("entropy must be 16/24/32 bytes");
    uint64_t ini = (uint64_t)jini, fin = (uint64_t)jfin;
    if (fin > 0x100000000ULL) fin = 0x100000000ULL;
    if (ini >= fin) return env->NewStringUTF("empty range");
    int n = jhilos > 0 ? (jhilos < 32 ? jhilos : 32) : 1;
    g_ms_cancel.store(false); g_ms_hechas.store(0); g_ms_resultado.store(-1);
    g_ms_total.store(fin - ini); g_ms_corriendo.store(true);
    auto objetivo = std::make_shared<std::vector<uint8_t>>(ent);
    std::thread([objetivo, ini, fin, n]{
        std::vector<std::thread> ts;
        uint64_t paso = (fin - ini + n - 1) / n;
        for (int t = 0; t < n; t++) {
            uint64_t a = ini + (uint64_t)t * paso, b = std::min(fin, a + paso);
            if (a >= b) break;
            ts.emplace_back([objetivo, a, b]{
                int64_t r = milksad::buscar(objetivo->data(), (int)objetivo->size(), a, b, &g_ms_cancel, &g_ms_hechas);
                if (r >= 0) { g_ms_resultado.store(r); g_ms_cancel.store(true); }
            });
        }
        for (auto &th : ts) th.join();
        g_ms_corriendo.store(false);
    }).detach();
    return env->NewStringUTF("");
}
extern "C" JNIEXPORT void JNICALL
Java_com_hunter_btc_HunterEngine_milksadDetener(JNIEnv*, jobject){ g_ms_cancel.store(true); }
extern "C" JNIEXPORT jboolean JNICALL
Java_com_hunter_btc_HunterEngine_milksadCorriendo(JNIEnv*, jobject){ return g_ms_corriendo.load(); }
extern "C" JNIEXPORT jlong JNICALL
Java_com_hunter_btc_HunterEngine_milksadHechas(JNIEnv*, jobject){ return (jlong)g_ms_hechas.load(); }
extern "C" JNIEXPORT jlong JNICALL
Java_com_hunter_btc_HunterEngine_milksadTotal(JNIEnv*, jobject){ return (jlong)g_ms_total.load(); }
/* La semilla hallada (>=0), -1 si aún nada / terminó sin encontrarla. */
extern "C" JNIEXPORT jlong JNICALL
Java_com_hunter_btc_HunterEngine_milksadResultado(JNIEnv*, jobject){ return (jlong)g_ms_resultado.load(); }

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

/* ── Trust Wallet 2022 (CVE-2023-31290): mismo MT que Milk Sad pero byte = rng()&0xFF (modo 1). Reutiliza
 * el MISMO estado global (sólo corre un barrido a la vez) y las mismas funciones de estado/Detener. */
extern "C" JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_trustBuscar(JNIEnv *env, jobject, jstring jent, jlong jini, jlong jfin, jint jhilos) {
    if (g_ms_corriendo.load()) return env->NewStringUTF("already running");
    const char *e = jent ? env->GetStringUTFChars(jent, nullptr) : nullptr;
    std::string eh = e ? e : ""; if (e) env->ReleaseStringUTFChars(jent, e);
    std::vector<uint8_t> ent;
    if (!de_hex(eh, ent) || (ent.size() != 16 && ent.size() != 24 && ent.size() != 32)) return env->NewStringUTF("entropy must be 16/24/32 bytes");
    uint64_t ini = (uint64_t)jini, fin = (uint64_t)jfin;
    if (fin > 0x100000000ULL) fin = 0x100000000ULL;
    if (ini >= fin) return env->NewStringUTF("empty range");
    int n = jhilos > 0 ? (jhilos < 32 ? jhilos : 32) : 1;
    g_ms_cancel.store(false); g_ms_hechas.store(0); g_ms_resultado.store(-1);
    g_ms_total.store(fin - ini); g_ms_corriendo.store(true);
    auto objetivo = std::make_shared<std::vector<uint8_t>>(ent);
    std::thread([objetivo, ini, fin, n]{
        std::vector<std::thread> ts;
        uint64_t paso = (fin - ini + n - 1) / n;
        for (int t = 0; t < n; t++) {
            uint64_t a = ini + (uint64_t)t * paso, b = std::min(fin, a + paso);
            if (a >= b) break;
            ts.emplace_back([objetivo, a, b]{
                int64_t r = milksad::buscar(objetivo->data(), (int)objetivo->size(), a, b, &g_ms_cancel, &g_ms_hechas, 1);
                if (r >= 0) { g_ms_resultado.store(r); g_ms_cancel.store(true); }
            });
        }
        for (auto &th : ts) th.join();
        g_ms_corriendo.store(false);
    }).detach();
    return env->NewStringUTF("");
}

/* ── Trust Wallet iOS 2018 (CVE-2024-23660): MINSTD_RAND0 sembrado con la hora. [jvar] 0=variante A (% 0xFF),
 * 1=variante B (& 0xFF). [jini,jfin) es una ventana de horas Unix. Reutiliza el MISMO estado global. */
extern "C" JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_iosBuscar(JNIEnv *env, jobject, jstring jent, jlong jini, jlong jfin, jint jhilos, jint jvar) {
    if (g_ms_corriendo.load()) return env->NewStringUTF("already running");
    const char *e = jent ? env->GetStringUTFChars(jent, nullptr) : nullptr;
    std::string eh = e ? e : ""; if (e) env->ReleaseStringUTFChars(jent, e);
    std::vector<uint8_t> ent;
    if (!de_hex(eh, ent) || (ent.size() != 16 && ent.size() != 24 && ent.size() != 32)) return env->NewStringUTF("entropy must be 16/24/32 bytes");
    uint64_t ini = (uint64_t)jini, fin = (uint64_t)jfin;
    if (fin > 0x100000000ULL) fin = 0x100000000ULL;
    if (ini >= fin) return env->NewStringUTF("empty range");
    int n = jhilos > 0 ? (jhilos < 32 ? jhilos : 32) : 1;
    int var = (int)jvar;
    g_ms_cancel.store(false); g_ms_hechas.store(0); g_ms_resultado.store(-1);
    g_ms_total.store(fin - ini); g_ms_corriendo.store(true);
    auto objetivo = std::make_shared<std::vector<uint8_t>>(ent);
    std::thread([objetivo, ini, fin, n, var]{
        std::vector<std::thread> ts;
        uint64_t paso = (fin - ini + n - 1) / n;
        for (int t = 0; t < n; t++) {
            uint64_t a = ini + (uint64_t)t * paso, b = std::min(fin, a + paso);
            if (a >= b) break;
            ts.emplace_back([objetivo, a, b, var]{
                int64_t r = milksad::buscar_ios(objetivo->data(), (int)objetivo->size(), a, b, &g_ms_cancel, &g_ms_hechas, var);
                if (r >= 0) { g_ms_resultado.store(r); g_ms_cancel.store(true); }
            });
        }
        for (auto &th : ts) th.join();
        g_ms_corriendo.store(false);
    }).detach();
    return env->NewStringUTF("");
}

/* ── Entropía degenerada: estado propio (corre un barrido a la vez, aparte de milksad). */
static std::atomic<bool>     g_ed_corriendo(false);
static std::atomic<bool>     g_ed_cancel(false);
static std::atomic<uint64_t> g_ed_hechas(0);
static std::atomic<int64_t>  g_ed_resultado(-1);
static std::atomic<uint64_t> g_ed_total(0);
/* Arranca el barrido de [ini,fin) del modelo [modo] (0 repetido, 1 secuencial, 2 entero LE, 3 entero BE)
 * contra la entropía [ent] (hex de 16/24/32 bytes), con [hilos] hilos. "" si arrancó, o un motivo. */
extern "C" JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_entdebilBuscar(JNIEnv *env, jobject, jstring jent, jint jmodo, jlong jini, jlong jfin, jint jhilos) {
    if (g_ed_corriendo.load()) return env->NewStringUTF("already running");
    const char *e = jent ? env->GetStringUTFChars(jent, nullptr) : nullptr;
    std::string eh = e ? e : ""; if (e) env->ReleaseStringUTFChars(jent, e);
    std::vector<uint8_t> ent;
    if (!de_hex(eh, ent) || (ent.size() != 16 && ent.size() != 24 && ent.size() != 32)) return env->NewStringUTF("entropy must be 16/24/32 bytes");
    int modo = (int)jmodo; if (modo < 0 || modo > 3) return env->NewStringUTF("bad mode");
    uint64_t ini = (uint64_t)jini, fin = (uint64_t)jfin;
    /* modos repetido/secuencial sólo tienen 256 valores de byte de salida */
    if (modo == 0 || modo == 1) { ini = 0; fin = 256; }
    if (fin > 0x100000000ULL) fin = 0x100000000ULL;
    if (ini >= fin) return env->NewStringUTF("empty range");
    int n = jhilos > 0 ? (jhilos < 32 ? jhilos : 32) : 1;
    g_ed_cancel.store(false); g_ed_hechas.store(0); g_ed_resultado.store(-1);
    g_ed_total.store(fin - ini); g_ed_corriendo.store(true);
    auto objetivo = std::make_shared<std::vector<uint8_t>>(ent);
    std::thread([objetivo, ini, fin, n, modo]{
        std::vector<std::thread> ts;
        uint64_t paso = (fin - ini + n - 1) / n;
        for (int t = 0; t < n; t++) {
            uint64_t a = ini + (uint64_t)t * paso, b = std::min(fin, a + paso);
            if (a >= b) break;
            ts.emplace_back([objetivo, a, b, modo]{
                int64_t r = entdebil::buscar(objetivo->data(), (int)objetivo->size(), a, b, &g_ed_cancel, &g_ed_hechas, modo);
                if (r >= 0) { g_ed_resultado.store(r); g_ed_cancel.store(true); }
            });
        }
        for (auto &th : ts) th.join();
        g_ed_corriendo.store(false);
    }).detach();
    return env->NewStringUTF("");
}
extern "C" JNIEXPORT void JNICALL
Java_com_hunter_btc_HunterEngine_entdebilDetener(JNIEnv*, jobject){ g_ed_cancel.store(true); }
extern "C" JNIEXPORT jboolean JNICALL
Java_com_hunter_btc_HunterEngine_entdebilCorriendo(JNIEnv*, jobject){ return g_ed_corriendo.load(); }
extern "C" JNIEXPORT jlong JNICALL
Java_com_hunter_btc_HunterEngine_entdebilHechas(JNIEnv*, jobject){ return (jlong)g_ed_hechas.load(); }
extern "C" JNIEXPORT jlong JNICALL
Java_com_hunter_btc_HunterEngine_entdebilTotal(JNIEnv*, jobject){ return (jlong)g_ed_total.load(); }
extern "C" JNIEXPORT jlong JNICALL
Java_com_hunter_btc_HunterEngine_entdebilResultado(JNIEnv*, jobject){ return (jlong)g_ed_resultado.load(); }

/* ── mt_rand() de PHP: estado propio (corre un barrido a la vez, aparte de milksad/entdebil). */
static std::atomic<bool>     g_pm_corriendo(false);
static std::atomic<bool>     g_pm_cancel(false);
static std::atomic<uint64_t> g_pm_hechas(0);
static std::atomic<int64_t>  g_pm_resultado(-1);
static std::atomic<uint64_t> g_pm_total(0);
/* Barrido de [ini,fin) del mt_rand() de PHP, modo 0=MT19937 (>=7.1), 1=legacy MT_RAND_PHP (<7.1),
 * contra la entropía [ent] (hex 16/24/32), con [hilos] hilos. "" si arrancó, o un motivo. */
extern "C" JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_phpmtBuscar(JNIEnv *env, jobject, jstring jent, jint jmodo, jint jpatron, jlong jini, jlong jfin, jint jhilos) {
    if (g_pm_corriendo.load()) return env->NewStringUTF("already running");
    const char *e = jent ? env->GetStringUTFChars(jent, nullptr) : nullptr;
    std::string eh = e ? e : ""; if (e) env->ReleaseStringUTFChars(jent, e);
    std::vector<uint8_t> ent;
    if (!de_hex(eh, ent) || (ent.size() != 16 && ent.size() != 24 && ent.size() != 32)) return env->NewStringUTF("entropy must be 16/24/32 bytes");
    int modo = (int)jmodo; if (modo != 0 && modo != 1) return env->NewStringUTF("bad mode");
    int patron = (int)jpatron; if (patron < 0 || patron > 2) return env->NewStringUTF("bad pattern");
    uint64_t ini = (uint64_t)jini, fin = (uint64_t)jfin;
    if (fin > 0x100000000ULL) fin = 0x100000000ULL;
    if (ini >= fin) return env->NewStringUTF("empty range");
    int n = jhilos > 0 ? (jhilos < 32 ? jhilos : 32) : 1;
    g_pm_cancel.store(false); g_pm_hechas.store(0); g_pm_resultado.store(-1);
    g_pm_total.store(fin - ini); g_pm_corriendo.store(true);
    auto objetivo = std::make_shared<std::vector<uint8_t>>(ent);
    std::thread([objetivo, ini, fin, n, modo, patron]{
        std::vector<std::thread> ts;
        uint64_t paso = (fin - ini + n - 1) / n;
        for (int t = 0; t < n; t++) {
            uint64_t a = ini + (uint64_t)t * paso, b = std::min(fin, a + paso);
            if (a >= b) break;
            ts.emplace_back([objetivo, a, b, modo, patron]{
                int64_t r = phpmt::buscar(objetivo->data(), (int)objetivo->size(), a, b, &g_pm_cancel, &g_pm_hechas, modo, patron);
                if (r >= 0) { g_pm_resultado.store(r); g_pm_cancel.store(true); }
            });
        }
        for (auto &th : ts) th.join();
        g_pm_corriendo.store(false);
    }).detach();
    return env->NewStringUTF("");
}
extern "C" JNIEXPORT void JNICALL
Java_com_hunter_btc_HunterEngine_phpmtDetener(JNIEnv*, jobject){ g_pm_cancel.store(true); }
extern "C" JNIEXPORT jboolean JNICALL
Java_com_hunter_btc_HunterEngine_phpmtCorriendo(JNIEnv*, jobject){ return g_pm_corriendo.load(); }
extern "C" JNIEXPORT jlong JNICALL
Java_com_hunter_btc_HunterEngine_phpmtHechas(JNIEnv*, jobject){ return (jlong)g_pm_hechas.load(); }
extern "C" JNIEXPORT jlong JNICALL
Java_com_hunter_btc_HunterEngine_phpmtTotal(JNIEnv*, jobject){ return (jlong)g_pm_total.load(); }
extern "C" JNIEXPORT jlong JNICALL
Java_com_hunter_btc_HunterEngine_phpmtResultado(JNIEnv*, jobject){ return (jlong)g_pm_resultado.load(); }

/* ── java.util.Random: estado propio (un barrido a la vez, aparte de los demás). */
static std::atomic<bool>     g_jr_corriendo(false);
static std::atomic<bool>     g_jr_cancel(false);
static std::atomic<uint64_t> g_jr_hechas(0);
static std::atomic<int64_t>  g_jr_resultado(-1);
static std::atomic<uint64_t> g_jr_total(0);
/* Barrido de [ini,fin) de java.util.Random, modo 0=nextBytes, 1=nextInt(256), contra la
 * entropía [ent] (hex 16/24/32), con [hilos] hilos. La semilla puede ser de 64 bits (p.ej.
 * una ventana de currentTimeMillis()), pero se limita el TAMAÑO del rango. "" si arrancó. */
extern "C" JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_javarandBuscar(JNIEnv *env, jobject, jstring jent, jint jmodo, jlong jini, jlong jfin, jint jhilos) {
    if (g_jr_corriendo.load()) return env->NewStringUTF("already running");
    const char *e = jent ? env->GetStringUTFChars(jent, nullptr) : nullptr;
    std::string eh = e ? e : ""; if (e) env->ReleaseStringUTFChars(jent, e);
    std::vector<uint8_t> ent;
    if (!de_hex(eh, ent) || (ent.size() != 16 && ent.size() != 24 && ent.size() != 32)) return env->NewStringUTF("entropy must be 16/24/32 bytes");
    int modo = (int)jmodo; if (modo != 0 && modo != 1) return env->NewStringUTF("bad mode");
    uint64_t ini = (uint64_t)jini, fin = (uint64_t)jfin;
    if (ini >= fin) return env->NewStringUTF("empty range");
    if (fin - ini > 0x100000000ULL) return env->NewStringUTF("range too large (max 2^32)");
    int n = jhilos > 0 ? (jhilos < 32 ? jhilos : 32) : 1;
    g_jr_cancel.store(false); g_jr_hechas.store(0); g_jr_resultado.store(-1);
    g_jr_total.store(fin - ini); g_jr_corriendo.store(true);
    auto objetivo = std::make_shared<std::vector<uint8_t>>(ent);
    std::thread([objetivo, ini, fin, n, modo]{
        std::vector<std::thread> ts;
        uint64_t paso = (fin - ini + n - 1) / n;
        for (int t = 0; t < n; t++) {
            uint64_t a = ini + (uint64_t)t * paso, b = std::min(fin, a + paso);
            if (a >= b) break;
            ts.emplace_back([objetivo, a, b, modo]{
                int64_t r = javarand::buscar(objetivo->data(), (int)objetivo->size(), a, b, &g_jr_cancel, &g_jr_hechas, modo);
                if (r >= 0) { g_jr_resultado.store(r); g_jr_cancel.store(true); }
            });
        }
        for (auto &th : ts) th.join();
        g_jr_corriendo.store(false);
    }).detach();
    return env->NewStringUTF("");
}
extern "C" JNIEXPORT void JNICALL
Java_com_hunter_btc_HunterEngine_javarandDetener(JNIEnv*, jobject){ g_jr_cancel.store(true); }
extern "C" JNIEXPORT jboolean JNICALL
Java_com_hunter_btc_HunterEngine_javarandCorriendo(JNIEnv*, jobject){ return g_jr_corriendo.load(); }
extern "C" JNIEXPORT jlong JNICALL
Java_com_hunter_btc_HunterEngine_javarandHechas(JNIEnv*, jobject){ return (jlong)g_jr_hechas.load(); }
extern "C" JNIEXPORT jlong JNICALL
Java_com_hunter_btc_HunterEngine_javarandTotal(JNIEnv*, jobject){ return (jlong)g_jr_total.load(); }
extern "C" JNIEXPORT jlong JNICALL
Java_com_hunter_btc_HunterEngine_javarandResultado(JNIEnv*, jobject){ return (jlong)g_jr_resultado.load(); }

/* ── rand() de glibc: estado propio (un barrido a la vez, aparte de los demás). */
static std::atomic<bool>     g_gl_corriendo(false);
static std::atomic<bool>     g_gl_cancel(false);
static std::atomic<uint64_t> g_gl_hechas(0);
static std::atomic<int64_t>  g_gl_resultado(-1);
static std::atomic<uint64_t> g_gl_total(0);
/* Barrido de [ini,fin) de rand() de glibc, modo 0=byte bajo, 1=byte alto, contra la entropía
 * [ent] (hex 16/24/32), con [hilos] hilos. La semilla es de 32 bits (srand). "" si arrancó. */
extern "C" JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_glibcBuscar(JNIEnv *env, jobject, jstring jent, jint jmodo, jlong jini, jlong jfin, jint jhilos) {
    if (g_gl_corriendo.load()) return env->NewStringUTF("already running");
    const char *e = jent ? env->GetStringUTFChars(jent, nullptr) : nullptr;
    std::string eh = e ? e : ""; if (e) env->ReleaseStringUTFChars(jent, e);
    std::vector<uint8_t> ent;
    if (!de_hex(eh, ent) || (ent.size() != 16 && ent.size() != 24 && ent.size() != 32)) return env->NewStringUTF("entropy must be 16/24/32 bytes");
    int modo = (int)jmodo; if (modo != 0 && modo != 1) return env->NewStringUTF("bad mode");
    uint64_t ini = (uint64_t)jini, fin = (uint64_t)jfin;
    if (fin > 0x100000000ULL) fin = 0x100000000ULL;
    if (ini >= fin) return env->NewStringUTF("empty range");
    int n = jhilos > 0 ? (jhilos < 32 ? jhilos : 32) : 1;
    g_gl_cancel.store(false); g_gl_hechas.store(0); g_gl_resultado.store(-1);
    g_gl_total.store(fin - ini); g_gl_corriendo.store(true);
    auto objetivo = std::make_shared<std::vector<uint8_t>>(ent);
    std::thread([objetivo, ini, fin, n, modo]{
        std::vector<std::thread> ts;
        uint64_t paso = (fin - ini + n - 1) / n;
        for (int t = 0; t < n; t++) {
            uint64_t a = ini + (uint64_t)t * paso, b = std::min(fin, a + paso);
            if (a >= b) break;
            ts.emplace_back([objetivo, a, b, modo]{
                int64_t r = glibcrand::buscar(objetivo->data(), (int)objetivo->size(), a, b, &g_gl_cancel, &g_gl_hechas, modo);
                if (r >= 0) { g_gl_resultado.store(r); g_gl_cancel.store(true); }
            });
        }
        for (auto &th : ts) th.join();
        g_gl_corriendo.store(false);
    }).detach();
    return env->NewStringUTF("");
}
extern "C" JNIEXPORT void JNICALL
Java_com_hunter_btc_HunterEngine_glibcDetener(JNIEnv*, jobject){ g_gl_cancel.store(true); }
extern "C" JNIEXPORT jboolean JNICALL
Java_com_hunter_btc_HunterEngine_glibcCorriendo(JNIEnv*, jobject){ return g_gl_corriendo.load(); }
extern "C" JNIEXPORT jlong JNICALL
Java_com_hunter_btc_HunterEngine_glibcHechas(JNIEnv*, jobject){ return (jlong)g_gl_hechas.load(); }
extern "C" JNIEXPORT jlong JNICALL
Java_com_hunter_btc_HunterEngine_glibcTotal(JNIEnv*, jobject){ return (jlong)g_gl_total.load(); }
extern "C" JNIEXPORT jlong JNICALL
Java_com_hunter_btc_HunterEngine_glibcResultado(JNIEnv*, jobject){ return (jlong)g_gl_resultado.load(); }

/* ── WarpWallet (brainwallet reforzado, keybase.io/warp): clave = scrypt(frase|01,sal|01,N=2^18)
 *    XOR PBKDF2-HMAC-SHA256(frase|02,sal|02,2^16). Devuelve 64 hex, o "" si falla (p.ej. sin RAM). */
extern "C" JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_warpwallet(JNIEnv *env, jobject, jstring jpass, jstring jsalt) {
    const char *p = jpass ? env->GetStringUTFChars(jpass, nullptr) : nullptr;
    std::string pass = p ? p : ""; if (p) env->ReleaseStringUTFChars(jpass, p);
    const char *s = jsalt ? env->GetStringUTFChars(jsalt, nullptr) : nullptr;
    std::string sal = s ? s : ""; if (s) env->ReleaseStringUTFChars(jsalt, s);
    uint8_t out[32];
    if (!warpwallet::clave(pass, sal, out)) return env->NewStringUTF("");
    std::string r = a_hex(out, 32);
    OPENSSL_cleanse(out, 32);
    return env->NewStringUTF(r.c_str());
}

}
