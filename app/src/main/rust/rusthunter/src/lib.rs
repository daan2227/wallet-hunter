//! Motor nativo de Hunter, portado de forma incremental desde el C++ de
//! `app/src/main/cpp`. Cada bloque portado expone sus funciones JNI aquí y se
//! BORRA del C++, de modo que cada símbolo `Java_com_hunter_btc_HunterEngine_*`
//! viva en un único `.so` (libhunter_jni.so en C++, librusthunter.so en Rust),
//! con los dos cargados a la vez durante la transición.
//!
//! La lógica va en módulos puros con tests de host (`cargo test`), el equivalente
//! del banco `tools/ec-harness` de C++: verifican bit a bit contra los mismos
//! vectores de referencia.

mod sweep;
mod weak;

use jni::objects::{JClass, JString};
use jni::sys::{jboolean, jint, jlong, jstring};
use jni::JNIEnv;
use sweep::Sweep;

/// Prueba del canal Rust↔JNI↔Kotlin.
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_rustPing(env: JNIEnv, _c: JClass) -> jstring {
    ret(&env, "rusthunter 0.1 ok")
}

fn ret(env: &JNIEnv, s: &str) -> jstring {
    match env.new_string(s) {
        Ok(j) => j.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

fn leer_hex(env: &mut JNIEnv, jent: &JString) -> Option<Vec<u8>> {
    let s: String = env.get_string(jent).ok()?.into();
    match sweep::de_hex(&s) {
        Some(v) if matches!(v.len(), 16 | 24 | 32) => Some(v),
        _ => None,
    }
}

// Genera las cinco funciones de estado JNI (Detener/Corriendo/Hechas/Total/Resultado)
// para un modelo con su `Sweep` global.
macro_rules! estado_jni {
    ($st:ident, $det:ident, $cor:ident, $hec:ident, $tot:ident, $res:ident) => {
        #[no_mangle] pub extern "system" fn $det(_e: JNIEnv, _c: JClass) { $st.detener(); }
        #[no_mangle] pub extern "system" fn $cor(_e: JNIEnv, _c: JClass) -> jboolean { $st.corriendo() as jboolean }
        #[no_mangle] pub extern "system" fn $hec(_e: JNIEnv, _c: JClass) -> jlong { $st.hechas() }
        #[no_mangle] pub extern "system" fn $tot(_e: JNIEnv, _c: JClass) -> jlong { $st.total() }
        #[no_mangle] pub extern "system" fn $res(_e: JNIEnv, _c: JClass) -> jlong { $st.resultado() }
    };
}

// ── java.util.Random ─────────────────────────────────────────────────────────
static JR: Sweep = Sweep::new();

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_javarandBuscar(
    mut env: JNIEnv, _c: JClass, jent: JString, jmodo: jint, jini: jlong, jfin: jlong, jhilos: jint,
) -> jstring {
    if JR.corriendo() { return ret(&env, "already running"); }
    let ent = match leer_hex(&mut env, &jent) { Some(v) => v, None => return ret(&env, "entropy must be 16/24/32 bytes") };
    let modo = jmodo as i32;
    if modo != 0 && modo != 1 { return ret(&env, "bad mode"); }
    let (ini, fin) = (jini as u64, jfin as u64);
    if ini >= fin { return ret(&env, "empty range"); }
    if fin - ini > 0x1_0000_0000 { return ret(&env, "range too large (max 2^32)"); }
    sweep::lanzar(&JR, ent, ini, fin, jhilos as i32, move |s, buf| weak::javarand::entropia(s, buf, modo));
    ret(&env, "")
}
estado_jni!(JR,
    Java_com_hunter_btc_HunterEngine_javarandDetener,
    Java_com_hunter_btc_HunterEngine_javarandCorriendo,
    Java_com_hunter_btc_HunterEngine_javarandHechas,
    Java_com_hunter_btc_HunterEngine_javarandTotal,
    Java_com_hunter_btc_HunterEngine_javarandResultado);

// ── rand() de glibc ──────────────────────────────────────────────────────────
static GL: Sweep = Sweep::new();

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_glibcBuscar(
    mut env: JNIEnv, _c: JClass, jent: JString, jmodo: jint, jini: jlong, jfin: jlong, jhilos: jint,
) -> jstring {
    if GL.corriendo() { return ret(&env, "already running"); }
    let ent = match leer_hex(&mut env, &jent) { Some(v) => v, None => return ret(&env, "entropy must be 16/24/32 bytes") };
    let modo = jmodo as i32;
    if modo != 0 && modo != 1 { return ret(&env, "bad mode"); }
    let ini = jini as u64;
    let mut fin = jfin as u64;
    if fin > 0x1_0000_0000 { fin = 0x1_0000_0000; }
    if ini >= fin { return ret(&env, "empty range"); }
    sweep::lanzar(&GL, ent, ini, fin, jhilos as i32, move |s, buf| weak::glibc::entropia(s, buf, modo));
    ret(&env, "")
}
estado_jni!(GL,
    Java_com_hunter_btc_HunterEngine_glibcDetener,
    Java_com_hunter_btc_HunterEngine_glibcCorriendo,
    Java_com_hunter_btc_HunterEngine_glibcHechas,
    Java_com_hunter_btc_HunterEngine_glibcTotal,
    Java_com_hunter_btc_HunterEngine_glibcResultado);

// ── Entropía degenerada ──────────────────────────────────────────────────────
static ED: Sweep = Sweep::new();

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_entdebilBuscar(
    mut env: JNIEnv, _c: JClass, jent: JString, jmodo: jint, jini: jlong, jfin: jlong, jhilos: jint,
) -> jstring {
    if ED.corriendo() { return ret(&env, "already running"); }
    let ent = match leer_hex(&mut env, &jent) { Some(v) => v, None => return ret(&env, "entropy must be 16/24/32 bytes") };
    let modo = jmodo as i32;
    if !(0..=3).contains(&modo) { return ret(&env, "bad mode"); }
    let (mut ini, mut fin) = (jini as u64, jfin as u64);
    if modo == 0 || modo == 1 { ini = 0; fin = 256; }   // sólo 256 valores de byte posibles
    if fin > 0x1_0000_0000 { fin = 0x1_0000_0000; }
    if ini >= fin { return ret(&env, "empty range"); }
    sweep::lanzar(&ED, ent, ini, fin, jhilos as i32, move |s, buf| weak::entdebil::entropia(s, buf, modo));
    ret(&env, "")
}
estado_jni!(ED,
    Java_com_hunter_btc_HunterEngine_entdebilDetener,
    Java_com_hunter_btc_HunterEngine_entdebilCorriendo,
    Java_com_hunter_btc_HunterEngine_entdebilHechas,
    Java_com_hunter_btc_HunterEngine_entdebilTotal,
    Java_com_hunter_btc_HunterEngine_entdebilResultado);

// ── mt_rand() de PHP ─────────────────────────────────────────────────────────
static PM: Sweep = Sweep::new();

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_phpmtBuscar(
    mut env: JNIEnv, _c: JClass, jent: JString, jmodo: jint, jpatron: jint, jini: jlong, jfin: jlong, jhilos: jint,
) -> jstring {
    if PM.corriendo() { return ret(&env, "already running"); }
    let ent = match leer_hex(&mut env, &jent) { Some(v) => v, None => return ret(&env, "entropy must be 16/24/32 bytes") };
    let modo = jmodo as i32;
    if modo != 0 && modo != 1 { return ret(&env, "bad mode"); }
    let patron = jpatron as i32;
    if !(0..=2).contains(&patron) { return ret(&env, "bad pattern"); }
    let ini = jini as u64;
    let mut fin = jfin as u64;
    if fin > 0x1_0000_0000 { fin = 0x1_0000_0000; }
    if ini >= fin { return ret(&env, "empty range"); }
    sweep::lanzar(&PM, ent, ini, fin, jhilos as i32, move |s, buf| weak::phpmt::entropia_rapida(s as u32, buf, modo, patron));
    ret(&env, "")
}
estado_jni!(PM,
    Java_com_hunter_btc_HunterEngine_phpmtDetener,
    Java_com_hunter_btc_HunterEngine_phpmtCorriendo,
    Java_com_hunter_btc_HunterEngine_phpmtHechas,
    Java_com_hunter_btc_HunterEngine_phpmtTotal,
    Java_com_hunter_btc_HunterEngine_phpmtResultado);
