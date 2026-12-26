//! Escaneo de semillas de RNG débil DIRIGIDO POR DIRECCIÓN (Milk Sad / Trust Wallet),
//! portado de semilla_dirigida.h a Rust puro.
//!
//! Para cada semilla de 32 bits: entropía (MT19937; byte alto = bx/Milk Sad, byte bajo
//! = Trust Wallet) -> frase BIP39 -> semilla BIP39 (PBKDF2) -> derivación BIP32 -> hash160
//! -> ¿coincide con una dirección objetivo? Cubre P2PKH (m/44'/0'/0'/0/i) y P2WPKH
//! (m/84'/0'/0'/0/i). No ataca a nadie: audita TUS propias direcciones.
//!
//! Reutiliza piezas ya validadas: weak::milksad (MT19937), bip39::semilla_de_frase
//! (PBKDF2), bip32 (derivación) y hashes::hash160.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use jni::objects::{JClass, JString};
use jni::sys::{jboolean, jint, jlong, jstring};
use jni::JNIEnv;

use crate::bip39_words::PALABRAS;
use crate::ec::group;
use crate::hashes::{hash160, sha256};
use crate::{bip32, bip39, encoding};

/// Objetivo a buscar: tipo (44 = P2PKH, 84 = P2WPKH) y su hash160.
#[derive(Clone)]
struct Objetivo {
    purpose: i32,
    h160: [u8; 20],
}

/// Frase BIP39 a partir de `n` bytes de entropía (checksum SHA-256). Igual que
/// semilla_dirigida.h::mnemonico.
fn mnemonico(ent: &[u8]) -> String {
    let n = ent.len();
    let cs = sha256(ent);
    let csbits = n * 8 / 32;
    let total = n * 8 + csbits;
    let mut out = String::new();
    let mut w = 0;
    while w < total {
        let mut idx = 0usize;
        for b in 0..11 {
            let i = w + b;
            let bit = if i < n * 8 {
                (ent[i / 8] >> (7 - i % 8)) & 1
            } else {
                let j = i - n * 8;
                (cs[j / 8] >> (7 - j % 8)) & 1
            };
            idx = (idx << 1) | (bit as usize);
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(PALABRAS[idx]);
        w += 11;
    }
    out
}

/// Clave privada de m/purpose'/0'/0'/0/index (BIP44/84, cuenta y cambio 0).
/// Deriva el nodo de cadena m/purpose'/0'/0'/0 una vez y luego el índice.
fn derivar_chain(seed: &[u8; 64], purpose: u32) -> bip32::Hd {
    const H: u32 = 0x8000_0000;
    let m = bip32::master(seed);
    let a = bip32::derive_child(&m, purpose | H); // purpose'
    let b = bip32::derive_child(&a, H); // 0' (coin bitcoin)
    let c = bip32::derive_child(&b, H); // 0' (cuenta)
    bip32::derive_child(&c, 0) // 0 (cambio externo)
}

/// hash160 de la pubkey comprimida de una privada de 32 bytes.
fn h160_de_priv(priv32: &[u8; 32]) -> Option<[u8; 20]> {
    let jp = group::mul_g_be(priv32);
    let p33 = group::comprimir(&jp)?;
    Some(hash160(&p33))
}

// ───────────────────────── estado global ─────────────────────────

static SD_CANCEL: AtomicBool = AtomicBool::new(false);
static SD_HECHAS: AtomicU64 = AtomicU64::new(0);
static SD_TOTAL: AtomicU64 = AtomicU64::new(0);
static SD_HALLADO: AtomicBool = AtomicBool::new(false);
static SD_CORRIENDO: AtomicBool = AtomicBool::new(false);
/// Resultado ya formateado: "seed|purpose|indice|frase" o vacío.
static SD_RES: Mutex<String> = Mutex::new(String::new());
/// Hallazgo en bruto antes de formatear: (seed, frase, purpose, indice).
static SD_HIT: Mutex<Option<(i64, String, i32, i32)>> = Mutex::new(None);

fn lk<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ───────────────────────── barrido ─────────────────────────

/// Un hilo barre [ini, fin). `depth` índices de recepción por rama.
fn worker(
    objs: &[Objetivo],
    nbytes: usize,
    modo: i32,
    depth: i32,
    purposes: &[u32],
    ini: u64,
    fin: u64,
) {
    let mut ent = [0u8; 32];
    let mut s = ini;
    while s < fin {
        if SD_CANCEL.load(Ordering::Relaxed) || SD_HALLADO.load(Ordering::Relaxed) {
            return;
        }
        crate::weak::milksad::entropia_rapida(s as u32, &mut ent[..nbytes], modo);
        let frase = mnemonico(&ent[..nbytes]);
        let seed = bip39::semilla_de_frase(&frase);
        for &purpose in purposes {
            let chain = derivar_chain(&seed, purpose);
            for i in 0..depth {
                let node = bip32::derive_child(&chain, i as u32);
                let h = match h160_de_priv(&node.key) {
                    Some(h) => h,
                    None => continue,
                };
                for o in objs {
                    if o.purpose == purpose as i32 && o.h160 == h {
                        let mut g = lk(&SD_HIT);
                        if !SD_HALLADO.swap(true, Ordering::SeqCst) {
                            *g = Some((s as i64, frase.clone(), purpose as i32, i));
                        }
                        return;
                    }
                }
            }
        }
        SD_HECHAS.fetch_add(1, Ordering::Relaxed);
        s += 1;
    }
}

/// Barrido completo con `hilos`. Devuelve true si encontró.
fn buscar(
    objs: Arc<Vec<Objetivo>>,
    nbytes: usize,
    modo: i32,
    depth: i32,
    ini: u64,
    fin: u64,
    hilos: i32,
) -> bool {
    if objs.is_empty() || fin <= ini {
        return false;
    }
    if !matches!(nbytes, 16 | 20 | 24 | 28 | 32) {
        return false;
    }
    let mut purposes: Vec<u32> = Vec::new();
    for p in [44u32, 84u32] {
        if objs.iter().any(|o| o.purpose == p as i32) {
            purposes.push(p);
        }
    }
    if purposes.is_empty() {
        return false;
    }
    let hilos = hilos.clamp(1, 64);
    let span = (fin - ini + hilos as u64 - 1) / hilos as u64;
    let purposes = Arc::new(purposes);
    let mut handles = Vec::new();
    for t in 0..hilos {
        let a = ini + t as u64 * span;
        let mut b = a + span;
        if b > fin {
            b = fin;
        }
        if a >= b {
            break;
        }
        let objs = Arc::clone(&objs);
        let purposes = Arc::clone(&purposes);
        handles.push(std::thread::spawn(move || {
            worker(&objs, nbytes, modo, depth, &purposes, a, b);
        }));
    }
    for h in handles {
        let _ = h.join();
    }
    SD_HALLADO.load(Ordering::Relaxed)
}

/// Parsea las direcciones (una por línea). Devuelve (objetivos, no_soportadas).
fn parsear_objetivos(texto: &str) -> (Vec<Objetivo>, i32) {
    let mut objs = Vec::new();
    let mut no_sop = 0;
    for linea in texto.split('\n') {
        let linea = linea.trim_matches(|c| c == ' ' || c == '\t' || c == '\r');
        if linea.is_empty() {
            continue;
        }
        // P2PKH: base58check versión 0x00.
        if let Some(d) = encoding::base58check_decode(linea) {
            if d.len() == 21 && d[0] == 0x00 {
                let mut h = [0u8; 20];
                h.copy_from_slice(&d[1..21]);
                objs.push(Objetivo { purpose: 44, h160: h });
            } else {
                no_sop += 1;
            }
            continue;
        }
        // P2WPKH: bech32 v0 de 20 bytes (bc1q...).
        let mut h = [0u8; 20];
        if crate::motor::bech32_to_h160(linea, &mut h) {
            objs.push(Objetivo { purpose: 84, h160: h });
        } else {
            no_sop += 1;
        }
    }
    (objs, no_sop)
}

// ───────────────────────── JNI ─────────────────────────

fn jgetstr(env: &mut JNIEnv, j: &JString) -> String {
    env.get_string(j).map(|s| s.into()).unwrap_or_default()
}
fn jret(env: &JNIEnv, s: &str) -> jstring {
    env.new_string(s).map(|j| j.into_raw()).unwrap_or(std::ptr::null_mut())
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_semilladirBuscar(
    mut env: JNIEnv,
    _c: JClass,
    jdirs: JString,
    jnbytes: jint,
    jmodo: jint,
    jdepth: jint,
    jini: jlong,
    jfin: jlong,
    jhilos: jint,
) -> jstring {
    if SD_CORRIENDO.load(Ordering::Relaxed) {
        return jret(&env, "already running");
    }
    let dirs = jgetstr(&mut env, &jdirs);
    let (objs, no_sop) = parsear_objetivos(&dirs);
    if objs.is_empty() {
        return jret(
            &env,
            if no_sop > 0 {
                "only P2PKH (1...) and P2WPKH (bc1q...) are supported here"
            } else {
                "no valid address"
            },
        );
    }
    let nbytes = jnbytes as usize;
    let modo = if jmodo != 0 { 1 } else { 0 };
    let depth = (jdepth as i32).clamp(1, 20);
    let ini = jini as u64;
    let mut fin = jfin as u64;
    if fin > 0x1_0000_0000 {
        fin = 0x1_0000_0000;
    }
    if ini >= fin {
        return jret(&env, "empty range");
    }
    let hilos = if jhilos > 0 { jhilos as i32 } else { 1 };

    SD_CANCEL.store(false, Ordering::SeqCst);
    SD_HECHAS.store(0, Ordering::SeqCst);
    SD_HALLADO.store(false, Ordering::SeqCst);
    SD_TOTAL.store(fin - ini, Ordering::SeqCst);
    *lk(&SD_RES) = String::new();
    *lk(&SD_HIT) = None;
    SD_CORRIENDO.store(true, Ordering::SeqCst);

    let objs = Arc::new(objs);
    std::thread::spawn(move || {
        let ok = buscar(objs, nbytes, modo, depth, ini, fin, hilos);
        let mut res = lk(&SD_RES);
        if ok {
            if let Some((seed, frase, purpose, indice)) = lk(&SD_HIT).clone() {
                *res = format!("{}|{}|{}|{}", seed, purpose, indice, frase);
            }
        }
        SD_CORRIENDO.store(false, Ordering::SeqCst);
    });
    jret(&env, "")
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_semilladirDetener(_env: JNIEnv, _c: JClass) {
    SD_CANCEL.store(true, Ordering::SeqCst);
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_semilladirCorriendo(
    _env: JNIEnv,
    _c: JClass,
) -> jboolean {
    SD_CORRIENDO.load(Ordering::Relaxed) as jboolean
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_semilladirHechas(
    _env: JNIEnv,
    _c: JClass,
) -> jlong {
    SD_HECHAS.load(Ordering::Relaxed) as jlong
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_semilladirTotal(
    _env: JNIEnv,
    _c: JClass,
) -> jlong {
    SD_TOTAL.load(Ordering::Relaxed) as jlong
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_semilladirResultado(
    env: JNIEnv,
    _c: JClass,
) -> jstring {
    let s = lk(&SD_RES).clone();
    jret(&env, &s)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Genera una dirección a partir de una semilla concreta y confirma que el
    // barrido la reconstruye (auto-consistencia; las piezas ya están validadas
    // byte a byte contra C++ en sus propios módulos).
    #[test]
    fn semilladir_reconstruye() {
        let seed_rng: u32 = 12345;
        let nbytes = 16usize;
        let modo = 0; // bx / Milk Sad
        let mut ent = [0u8; 32];
        crate::weak::milksad::entropia_rapida(seed_rng, &mut ent[..nbytes], modo);
        let frase = mnemonico(&ent[..nbytes]);
        let seed = bip39::semilla_de_frase(&frase);
        // Dirección P2PKH en índice 3.
        let chain = derivar_chain(&seed, 44);
        let node = bip32::derive_child(&chain, 3);
        let h = h160_de_priv(&node.key).unwrap();
        let objs = Arc::new(vec![Objetivo { purpose: 44, h160: h }]);

        SD_CANCEL.store(false, Ordering::SeqCst);
        SD_HALLADO.store(false, Ordering::SeqCst);
        *lk(&SD_HIT) = None;
        let ok = buscar(objs, nbytes, modo, 5, 12000, 13000, 2);
        assert!(ok, "debería encontrar la semilla");
        let (s, _frase, purpose, indice) = lk(&SD_HIT).clone().unwrap();
        assert_eq!(s, 12345);
        assert_eq!(purpose, 44);
        assert_eq!(indice, 3);
    }

    #[test]
    fn parseo_distingue_tipos() {
        // Deriva dos direcciones conocidas y comprueba el tipo asignado.
        let seed = bip39::semilla_de_frase(
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about",
        );
        let ch44 = derivar_chain(&seed, 44);
        let h44 = h160_de_priv(&bip32::derive_child(&ch44, 0).key).unwrap();
        let ch84 = derivar_chain(&seed, 84);
        let h84 = h160_de_priv(&bip32::derive_child(&ch84, 0).key).unwrap();
        let a44 = crate::address::p2pkh(&h44, false);
        let a84 = crate::address::p2wpkh(&h84, false);
        let (objs, no_sop) = parsear_objetivos(&format!("{}\n{}", a44, a84));
        assert_eq!(no_sop, 0);
        assert_eq!(objs.len(), 2);
        assert!(objs.iter().any(|o| o.purpose == 44 && o.h160 == h44));
        assert!(objs.iter().any(|o| o.purpose == 84 && o.h160 == h84));
    }
}
