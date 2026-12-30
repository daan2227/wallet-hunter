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
mod address;
mod ec;
mod bip32;
mod bip38;
mod hdwallet;
mod txbuild;
mod motor;
mod semdir;
mod vanity;
mod bsgs;
mod kangaroo;
mod recovery;
mod minero;
mod btc;
mod ecops;
mod bip39_words;
mod bip39;
mod sweep;
mod warpwallet;
mod weak;
mod gpu;
// Banco de medición: en tests del host (x86) y, con --features bench, en el
// binario `bench_android` (ARM). Nunca entra en el .so del APK (feature apagado).
#[cfg(any(test, feature = "bench"))]
pub mod bench;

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

// ── Direcciones: de WIF / privada / pública (EC puro) ─────────────────────────
use ec::group::Jp;

fn pub_comp_h160(p: &Jp) -> Option<([u8; 33], [u8; 20])> {
    let c = ec::group::comprimir(p)?;
    let h = hashes::hash160(&c);
    Some((c, h))
}

/// Jp desde una entrada ya limpia (minúsculas, sin 0x): privada(64) / comp(66) / sin comp(130).
fn jp_de_entrada(hex: &str) -> Option<Jp> {
    match hex.len() {
        64 => {
            let k = hex32(hex)?;
            if !ec::scalar::seckey_valida(&k) { return None; }
            Some(ec::group::mul_g_be(&k))
        }
        66 if hex.starts_with("02") || hex.starts_with("03") => {
            let b = sweep::de_hex(hex)?;
            ec::group::descomprimir(&b)
        }
        130 if hex.starts_with("04") => {
            let b = sweep::de_hex(hex)?;
            ec::group::desde_sin_comprimir(&b)
        }
        _ => None,
    }
}

fn limpia_hex(s: &str) -> String {
    let t: String = s.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_lowercase();
    t.strip_prefix("0x").map(|x| x.to_string()).unwrap_or(t)
}

/// WIF (mainnet) → su dirección P2PKH (comp o sin comp según el WIF), o "".
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_wifToAddr(
    mut env: JNIEnv, _c: JClass, jwif: JString,
) -> jstring {
    let w = jstr(&mut env, &jwif);
    let (k, comp) = match encoding::wif_decode(&w, false) { Some(x) => x, None => return ret(&env, "") };
    if !ec::scalar::seckey_valida(&k) { return ret(&env, ""); }
    let p = ec::group::mul_g_be(&k);
    let h = if comp {
        hashes::hash160(&ec::group::comprimir(&p).unwrap())
    } else {
        hashes::hash160(&ec::group::sin_comprimir(&p).unwrap())
    };
    ret(&env, &address::p2pkh(&h, false))
}

/// Privada hex (64) → "WIFcomprimida|P2PKH", o "".
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_datosDeClave(
    mut env: JNIEnv, _c: JClass, jhex: JString,
) -> jstring {
    let h = jstr(&mut env, &jhex);
    if h.len() != 64 { return ret(&env, ""); }
    let k = match hex32(&h) { Some(k) if ec::scalar::seckey_valida(&k) => k, _ => return ret(&env, "") };
    let p = ec::group::mul_g_be(&k);
    let (_, h160) = pub_comp_h160(&p).unwrap();
    let wif = encoding::wif_encode(&k, true, false);
    ret(&env, &format!("{wif}|{}", address::p2pkh(&h160, false)))
}

/// Privada/pública → todas sus direcciones, "etiqueta=direccion" por línea (mainnet). "" si no vale.
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_direccionesDe(
    mut env: JNIEnv, _c: JClass, jin: JString,
) -> jstring {
    let hex = limpia_hex(&jstr(&mut env, &jin));
    let p = match jp_de_entrada(&hex) { Some(p) => p, None => return ret(&env, "") };
    let comp = ec::group::comprimir(&p).unwrap();
    let unc = ec::group::sin_comprimir(&p).unwrap();
    let hc = hashes::hash160(&comp);
    let hu = hashes::hash160(&unc);
    let mut r = String::new();
    r.push_str(&format!("P2PKH (compressed)={}\n", address::p2pkh(&hc, false)));
    r.push_str(&format!("P2PKH (uncompressed)={}\n", address::p2pkh(&hu, false)));
    r.push_str(&format!("P2SH-P2WPKH={}\n", address::p2sh_p2wpkh(&hc, false)));
    r.push_str(&format!("P2WPKH (bech32)={}\n", address::p2wpkh(&hc, false)));
    if let Some(a) = address::p2tr_de_pub(&comp, false) {
        r.push_str(&format!("P2TR (taproot)={a}\n"));
    }
    ret(&env, &r)
}

/// Todas las direcciones de un WIF (P2PKH y, si es comprimida, P2WPKH/P2SH-P2WPKH/P2TR). "" si no vale.
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_wifDirecciones(
    mut env: JNIEnv, _c: JClass, jwif: JString, jtestnet: jboolean,
) -> jstring {
    let testnet = jtestnet != 0;
    let w = jstr(&mut env, &jwif);
    let (k, comp) = match encoding::wif_decode(&w, testnet) { Some(x) => x, None => return ret(&env, "") };
    if !ec::scalar::seckey_valida(&k) { return ret(&env, ""); }
    let p = ec::group::mul_g_be(&k);
    let c33 = ec::group::comprimir(&p).unwrap();
    let h = if comp { hashes::hash160(&c33) } else { hashes::hash160(&ec::group::sin_comprimir(&p).unwrap()) };
    let mut r = String::new();
    r.push_str(&format!("P2PKH {}\n", address::p2pkh(&h, testnet)));
    if comp {
        r.push_str(&format!("P2WPKH {}\n", address::p2wpkh(&h, testnet)));
        r.push_str(&format!("P2SH-P2WPKH {}\n", address::p2sh_p2wpkh(&h, testnet)));
        if let Some(a) = address::p2tr_de_pub(&c33, testnet) {
            r.push_str(&format!("P2TR {a}\n"));
        }
    }
    ret(&env, &r)
}

/// Importa WIF (comp/sin comp) o 64 hex → "WIF|P2PKH|{1 si comprimida}", o "".
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_importarClave(
    mut env: JNIEnv, _c: JClass, jentrada: JString, jtestnet: jboolean, jhexcomp: jboolean,
) -> jstring {
    let testnet = jtestnet != 0;
    let s: String = jstr(&mut env, &jentrada).chars().filter(|c| !c.is_whitespace()).collect();
    let (k, comp) = if s.len() == 64 {
        match hex32(&s) { Some(k) => (k, jhexcomp != 0), None => return ret(&env, "") }
    } else {
        match encoding::wif_decode(&s, testnet) { Some(x) => x, None => return ret(&env, "") }
    };
    if !ec::scalar::seckey_valida(&k) { return ret(&env, ""); }
    let wif = encoding::wif_encode(&k, comp, testnet);
    let p = ec::group::mul_g_be(&k);
    let h = if comp { hashes::hash160(&ec::group::comprimir(&p).unwrap()) }
            else { hashes::hash160(&ec::group::sin_comprimir(&p).unwrap()) };
    let addr = address::p2pkh(&h, testnet);
    ret(&env, &format!("{wif}|{addr}|{}", if comp { 1 } else { 0 }))
}

// ── Derivación HD: ruta BIP32 desde la frase (EC puro) ────────────────────────
/// mnemonic + ruta BIP32 → privada hex (64), o "" si la ruta no da una clave válida.
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_deriveRuta(
    mut env: JNIEnv, _c: JClass, jm: JString, jp: JString,
) -> jstring {
    let m = jstr(&mut env, &jm);
    let path = jstr(&mut env, &jp);
    if m.is_empty() || path.is_empty() { return ret(&env, ""); }
    let seed = bip39::semilla_de_frase(&m);
    match bip32::derive_path(&seed, &path) {
        Some(k) if ec::scalar::seckey_valida(&k) => ret(&env, &a_hex(&k)),
        _ => ret(&env, ""),
    }
}

// ── Firma ECDSA (EC puro, RFC6979 como libsecp256k1) ──────────────────────────
/// Hash estilo Bitcoin: dSHA256( 0x18 "Bitcoin Signed Message:\n" + varint(len) + msg ).
fn msg_hash(msg: &[u8]) -> [u8; 32] {
    let mut pre: Vec<u8> = Vec::with_capacity(32 + msg.len());
    pre.push(0x18);
    pre.extend_from_slice(b"Bitcoin Signed Message:\n");
    let n = msg.len();
    if n < 0xfd {
        pre.push(n as u8);
    } else if n <= 0xffff {
        pre.push(0xfd);
        pre.push((n & 0xff) as u8);
        pre.push(((n >> 8) & 0xff) as u8);
    } else {
        pre.push(0xfe);
        for i in 0..4 { pre.push(((n >> (8 * i)) & 0xff) as u8); }
    }
    pre.extend_from_slice(msg);
    hashes::sha256d(&pre)
}

/// Firma un hash de 32 bytes (hex) con una privada hex → firma DER (hex). Para PSBT.
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_firmarHash(
    mut env: JNIEnv, _c: JClass, jpriv: JString, jhash: JString,
) -> jstring {
    let p = match hex32(&jstr(&mut env, &jpriv)) { Some(x) => x, None => return ret(&env, "") };
    let z = match hex32(&jstr(&mut env, &jhash)) { Some(x) => x, None => return ret(&env, "") };
    match ec::ecdsa::sign(&p, &z) {
        Some((r, s, _)) => ret(&env, &a_hex(&ec::ecdsa::der(&r, &s))),
        None => ret(&env, ""),
    }
}

/// Firma un mensaje con una privada hex (64). Firma compacta recuperable de 65
/// bytes hex (cabecera 31+recid para clave comprimida, + r + s).
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_firmarMensaje(
    mut env: JNIEnv, _c: JClass, jhex: JString, jmsg: JString,
) -> jstring {
    let p = match hex32(&jstr(&mut env, &jhex)) { Some(x) => x, None => return ret(&env, "") };
    let m = jstr(&mut env, &jmsg);
    let z = msg_hash(m.as_bytes());
    match ec::ecdsa::sign(&p, &z) {
        Some((r, s, recid)) => {
            let mut out = Vec::with_capacity(65);
            out.push(31 + recid);                 // 27 + recid + 4 (comprimida)
            out.extend_from_slice(&ec::ecdsa::compacta(&r, &s));
            ret(&env, &a_hex(&out))
        }
        None => ret(&env, ""),
    }
}

/// Recupera la clave privada de dos firmas ECDSA que reutilizan el nonce.
/// k = (z1-z2)/(s1-s2) mod n ; d = (s1·k - z1)/r mod n. "" si no se puede.
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_recuperarNonce(
    mut env: JNIEnv, _c: JClass,
    jr: JString, js1: JString, jz1: JString, js2: JString, jz2: JString,
) -> jstring {
    use ec::scalar::{a_hex as sc_hex, de_hex_mod, es_cero, inv_mod, mul_mod, sub_mod};
    let (r, s1, z1, s2, z2) = match (
        de_hex_mod(&jstr(&mut env, &jr)),
        de_hex_mod(&jstr(&mut env, &js1)),
        de_hex_mod(&jstr(&mut env, &jz1)),
        de_hex_mod(&jstr(&mut env, &js2)),
        de_hex_mod(&jstr(&mut env, &jz2)),
    ) {
        (Some(r), Some(s1), Some(z1), Some(s2), Some(z2)) => (r, s1, z1, s2, z2),
        _ => return ret(&env, ""),
    };
    let ds = sub_mod(&s1, &s2);
    if es_cero(&ds) { return ret(&env, ""); }
    let inv = match inv_mod(&ds) { Some(v) => v, None => return ret(&env, "") };
    let rinv = match inv_mod(&r) { Some(v) => v, None => return ret(&env, "") };
    let k = mul_mod(&sub_mod(&z1, &z2), &inv);
    let d = mul_mod(&sub_mod(&mul_mod(&s1, &k), &z1), &rinv);
    if es_cero(&d) { return ret(&env, ""); }
    ret(&env, &sc_hex(&d))
}

/// Verifica una firma de mensaje (65 bytes hex) recuperando la pública y
/// devolviendo su dirección P2PKH (y, si es comprimida, también P2SH-P2WPKH y
/// P2WPKH), una por línea. "" si no se puede. Mainnet (como el C++ original).
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_verificarMensaje(
    mut env: JNIEnv, _c: JClass, jmsg: JString, jsig: JString,
) -> jstring {
    let m = jstr(&mut env, &jmsg);
    let sig_hex = jstr(&mut env, &jsig);
    if sig_hex.len() != 130 { return ret(&env, ""); }
    let full = match sweep::de_hex(&sig_hex) { Some(v) if v.len() == 65 => v, _ => return ret(&env, "") };
    let hdr = full[0] as i32;
    if hdr < 27 || hdr > 42 { return ret(&env, ""); }
    let recid = ((hdr - 27) & 3) as u8;
    let comp = hdr >= 31;
    let z = msg_hash(m.as_bytes());
    let mut r = [0u8; 32]; r.copy_from_slice(&full[1..33]);
    let mut s = [0u8; 32]; s.copy_from_slice(&full[33..65]);
    let q = match ec::ecdsa::recover(&r, &s, recid, &z) { Some(q) => q, None => return ret(&env, "") };
    let h160 = if comp {
        match ec::group::comprimir(&q) { Some(p) => hashes::hash160(&p), None => return ret(&env, "") }
    } else {
        match ec::group::sin_comprimir(&q) { Some(p) => hashes::hash160(&p), None => return ret(&env, "") }
    };
    let mut out = address::p2pkh(&h160, false);
    if comp {
        out.push('\n'); out.push_str(&address::p2sh_p2wpkh(&h160, false));
        out.push('\n'); out.push_str(&address::p2wpkh(&h160, false));
    }
    ret(&env, &out)
}

// ── Cartera HD / xpub (EC puro) ───────────────────────────────────────────────
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_exportarXpub(
    mut env: JNIEnv, _c: JClass, jmn: JString, jpurpose: jint, jtestnet: jboolean,
) -> jstring {
    let mn = jstr(&mut env, &jmn);
    ret(&env, &hdwallet::xpub_de_cuenta(&mn, jpurpose, jtestnet != 0))
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_xpubDeRuta(
    mut env: JNIEnv, _c: JClass, jmn: JString, jpath: JString, jtestnet: jboolean,
) -> jstring {
    let mn = jstr(&mut env, &jmn);
    let path = jstr(&mut env, &jpath);
    match ec::bip32_ruta(&path) {
        Some(r) => ret(&env, &hdwallet::xpub_de_ruta(&mn, &r, jtestnet != 0)),
        None => ret(&env, ""),
    }
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_infoDeRuta(
    mut env: JNIEnv, _c: JClass, jmn: JString, jpath: JString, _jtestnet: jboolean,
) -> jstring {
    let mn = jstr(&mut env, &jmn);
    let path = jstr(&mut env, &jpath);
    ret(&env, &hdwallet::info_de_ruta(&mn, &path))
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_xpubDirecciones(
    mut env: JNIEnv, _c: JClass, jx: JString, jn: jint,
) -> jstring {
    let x = jstr(&mut env, &jx);
    ret(&env, &hdwallet::xpub_direcciones(&x, jn))
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_xpubPubkeys(
    mut env: JNIEnv, _c: JClass, jx: JString, jn: jint,
) -> jstring {
    let x = jstr(&mut env, &jx);
    ret(&env, &hdwallet::xpub_pubkeys(&x, jn))
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_deriveWallet(
    mut env: JNIEnv, _c: JClass, jmn: JString, jtestnet: jboolean,
) -> jstring {
    let mn = jstr(&mut env, &jmn);
    if mn.is_empty() { return ret(&env, ""); }
    ret(&env, &hdwallet::derive_wallet_json(&mn, jtestnet != 0))
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_deriveAddresses(
    mut env: JNIEnv, _c: JClass, jmn: JString,
    purpose: jint, change: jint, from: jint, count: jint, jtestnet: jboolean,
) -> jstring {
    let mn = jstr(&mut env, &jmn);
    ret(&env, &hdwallet::derive_addresses_json(&mn, purpose, change, from, count, jtestnet != 0))
}

// ── BIP38 (scrypt + AES, EC puro) ─────────────────────────────────────────────
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_bip38Cifrar(
    mut env: JNIEnv, _c: JClass, jhex: JString, jpass: JString, comp: jboolean,
) -> jstring {
    let p = match hex32(&jstr(&mut env, &jhex)) { Some(x) => x, None => return ret(&env, "") };
    let pass = jstr(&mut env, &jpass);
    ret(&env, &bip38::cifrar(&p, pass.as_bytes(), comp != 0).unwrap_or_default())
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_bip38Descifrar(
    mut env: JNIEnv, _c: JClass, jkey: JString, jpass: JString,
) -> jstring {
    let k = jstr(&mut env, &jkey);
    let utf8 = jstr(&mut env, &jpass);
    let mut res = bip38::descifrar(&k, utf8.as_bytes());
    // Fallback: bytes UTF-8 "modificado" de Java (codificación antigua de la app)
    // para no dejar inaccesible una clave cifrada aquí con una contraseña no-BMP.
    if res.is_none() {
        if let Ok(js) = env.get_string(&jpass) {
            let raw = js.to_bytes();
            if raw != utf8.as_bytes() { res = bip38::descifrar(&k, raw); }
        }
    }
    ret(&env, &res.unwrap_or_default())
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_bip38Intermediate(
    mut env: JNIEnv, _c: JClass, jpass: JString, jlot: jint, jseq: jint,
) -> jstring {
    let pass = jstr(&mut env, &jpass);
    ret(&env, &bip38::intermediate(pass.as_bytes(), jlot, jseq).unwrap_or_default())
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_bip38GenerarCifrada(
    mut env: JNIEnv, _c: JClass, jinter: JString, comp: jboolean,
) -> jstring {
    let inter = jstr(&mut env, &jinter);
    ret(&env, &bip38::generar_cifrada(&inter, comp != 0).unwrap_or_default())
}

/// Construye y firma una transacción (JSON de entrada). Hex firmado o "ERROR:...".
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_buildAndSignTx(
    mut env: JNIEnv, _c: JClass, jreq: JString,
) -> jstring {
    let req = jstr(&mut env, &jreq);
    if req.is_empty() { return ret(&env, "ERROR:invalid_params"); }
    ret(&env, &txbuild::build_and_sign_tx(&req))
}
