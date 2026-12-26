//! Motor nativo de Hunter, portado de forma incremental desde el C++ de
//! `app/src/main/cpp`. Cada bloque portado expone sus funciones JNI aquí y se
//! BORRA del C++, de modo que cada símbolo `Java_com_hunter_btc_HunterEngine_*`
//! viva en un único `.so` (libhunter_jni.so en C++, librusthunter.so en Rust),
//! con los dos cargados a la vez durante la transición.
//!
//! La lógica va en módulos puros con tests de host (`cargo test`), el equivalente
//! del banco `tools/ec-harness` de C++: verifican bit a bit contra los mismos
//! vectores de referencia.

mod encoding;
mod hashes;
mod ec;
mod sweep;
mod warpwallet;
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

fn jstr(env: &mut JNIEnv, j: &JString) -> String {
    env.get_string(j).map(|s| s.into()).unwrap_or_default()
}

fn a_hex(b: &[u8]) -> String {
    const H: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(b.len() * 2);
    for &x in b {
        s.push(H[(x >> 4) as usize] as char);
        s.push(H[(x & 0xF) as usize] as char);
    }
    s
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

// ── WarpWallet ───────────────────────────────────────────────────────────────
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_warpwallet(
    mut env: JNIEnv, _c: JClass, jfrase: JString, jsal: JString,
) -> jstring {
    let frase = jstr(&mut env, &jfrase);
    let sal = jstr(&mut env, &jsal);
    match warpwallet::clave(frase.as_bytes(), sal.as_bytes()) {
        Some(k) => ret(&env, &a_hex(&k)),
        None => ret(&env, ""),   // sin memoria para scrypt (como el C++)
    }
}

// ── Grupo Milk Sad / Trust Wallet / Trust iOS (comparten el mismo estado MS) ──
static MS: Sweep = Sweep::new();

fn lanzar_ms<G>(env: &JNIEnv, ent: Option<Vec<u8>>, jini: jlong, jfin: jlong, jhilos: jint, gen: G) -> jstring
where G: Fn(u64, &mut [u8]) + Sync + Send + 'static {
    if MS.corriendo() { return ret(env, "already running"); }
    let ent = match ent { Some(v) => v, None => return ret(env, "entropy must be 16/24/32 bytes") };
    let ini = jini as u64;
    let mut fin = jfin as u64;
    if fin > 0x1_0000_0000 { fin = 0x1_0000_0000; }
    if ini >= fin { return ret(env, "empty range"); }
    sweep::lanzar(&MS, ent, ini, fin, jhilos as i32, gen);
    ret(env, "")
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_milksadBuscar(
    mut env: JNIEnv, _c: JClass, jent: JString, jini: jlong, jfin: jlong, jhilos: jint,
) -> jstring {
    let ent = leer_hex(&mut env, &jent);
    lanzar_ms(&env, ent, jini, jfin, jhilos, |s, buf| weak::milksad::entropia_rapida(s as u32, buf, 0))
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_trustBuscar(
    mut env: JNIEnv, _c: JClass, jent: JString, jini: jlong, jfin: jlong, jhilos: jint,
) -> jstring {
    let ent = leer_hex(&mut env, &jent);
    lanzar_ms(&env, ent, jini, jfin, jhilos, |s, buf| weak::milksad::entropia_rapida(s as u32, buf, 1))
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_iosBuscar(
    mut env: JNIEnv, _c: JClass, jent: JString, jini: jlong, jfin: jlong, jhilos: jint, jvar: jint,
) -> jstring {
    let ent = leer_hex(&mut env, &jent);
    let var = jvar as i32;
    lanzar_ms(&env, ent, jini, jfin, jhilos, move |s, buf| weak::milksad::entropia_ios(s as u32, buf, var))
}
estado_jni!(MS,
    Java_com_hunter_btc_HunterEngine_milksadDetener,
    Java_com_hunter_btc_HunterEngine_milksadCorriendo,
    Java_com_hunter_btc_HunterEngine_milksadHechas,
    Java_com_hunter_btc_HunterEngine_milksadTotal,
    Java_com_hunter_btc_HunterEngine_milksadResultado);

// ── Herramientas de clave: privada → pública / WIF (EC puro) ──────────────────
fn hex32(s: &str) -> Option<[u8; 32]> {
    let v = sweep::de_hex(s)?;
    if v.len() != 32 { return None; }
    let mut k = [0u8; 32];
    k.copy_from_slice(&v);
    Some(k)
}

/// Privada hex (64) → pública comprimida hex (66), o "" si la clave no es válida.
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_pubDeHex(
    mut env: JNIEnv, _c: JClass, jhex: JString,
) -> jstring {
    let h = jstr(&mut env, &jhex);
    let k = match hex32(&h) { Some(k) if ec::scalar::seckey_valida(&k) => k, _ => return ret(&env, "") };
    match ec::group::comprimir(&ec::group::mul_g_be(&k)) {
        Some(p) => ret(&env, &a_hex(&p)),
        None => ret(&env, ""),
    }
}

/// Privada hex (64, admite prefijo 0x) → "WIFcomprimida|WIFsin_comprimir" (mainnet), o "".
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_wifDeHex(
    mut env: JNIEnv, _c: JClass, jhex: JString,
) -> jstring {
    let mut h = jstr(&mut env, &jhex);
    if let Some(s) = h.strip_prefix("0x") { h = s.to_string(); }
    let k = match hex32(&h) { Some(k) if ec::scalar::seckey_valida(&k) => k, _ => return ret(&env, "") };
    let comp = encoding::wif_encode(&k, true, false);
    let uncomp = encoding::wif_encode(&k, false, false);
    ret(&env, &format!("{comp}|{uncomp}"))
}

/// WIF (mainnet) → privada hex (64), o "" si el WIF no es válido.
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_hexDeWif(
    mut env: JNIEnv, _c: JClass, jwif: JString,
) -> jstring {
    let w = jstr(&mut env, &jwif);
    match encoding::wif_decode(&w, false) {
        Some((k, _)) => ret(&env, &a_hex(&k)),
        None => ret(&env, ""),
    }
}
