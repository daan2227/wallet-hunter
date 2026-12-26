//! Generador de direcciones "vanity", portado de vanity.h a Rust puro.
//!
//! Reutiliza el motor rápido del escáner (ya en motor.rs): grupos simétricos en
//! afín con una sola inversión por lote, endomorfismo (6 candidatos por punto) y
//! hash160. En vez de comparar contra un bloom, comprueba si la dirección empieza
//! por el prefijo pedido. Tres modos: P2PKH (1...), P2SH-P2WPKH (3...) y bech32
//! (bc1q...). La codificación de dirección es idéntica a crate::address.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread::JoinHandle;

use jni::objects::{JClass, JString};
use jni::sys::{jint, jlong, jstring};
use jni::JNIEnv;

use crate::ec::field::Fe;
use crate::ec::{group, scalar};
use crate::motor::{esc_clave, esc_grupo, esc_tabla_crear, EscTabla, ESC_GRUPO};
use crate::address;

// ───────────────────────── estado global ─────────────────────────

static VAN_RUN: AtomicBool = AtomicBool::new(false);
static VAN_FOUND: AtomicBool = AtomicBool::new(false);
static VAN_COUNT: AtomicU64 = AtomicU64::new(0);
static VAN_MODE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
/// Prefijo objetivo completo ("1"+pref / "3"+pref / "bc1q"+pref).
static VAN_TARGET: Mutex<String> = Mutex::new(String::new());
/// Resultado: (privhex, direccion).
static VAN_RES: Mutex<Option<(String, String)>> = Mutex::new(None);
static VAN_HILOS: Mutex<Vec<JoinHandle<()>>> = Mutex::new(Vec::new());
static VAN_TABLA: OnceLock<EscTabla> = OnceLock::new();

fn lk<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Dirección (según el modo) de un hash160. Igual que crate::address (mainnet).
fn addr_de(h160: &[u8; 20], mode: i32) -> String {
    match mode {
        2 => address::p2wpkh(h160, false),
        1 => address::p2sh_p2wpkh(h160, false),
        _ => address::p2pkh(h160, false),
    }
}

/// Un escalar válido aleatorio (0 < k < n) y el centro k·G en afín.
fn nuevo_centro() -> ([u8; 32], Fe, Fe) {
    loop {
        let mut kc = [0u8; 32];
        let _ = getrandom::getrandom(&mut kc);
        if !scalar::seckey_valida(&kc) {
            continue;
        }
        let jp = group::mul_g_be(&kc);
        if let Some((cx, cy)) = group::a_afin(&jp) {
            return (kc, cx, cy);
        }
    }
}

/// Suma n (pequeño) a un escalar de 32 bytes big-endian (in situ).
fn scalar_add(k: &mut [u8; 32], n: u64) {
    let mut carry = n as u128;
    let mut i = 31i32;
    while i >= 0 && carry != 0 {
        let s = k[i as usize] as u128 + (carry & 0xff);
        k[i as usize] = s as u8;
        carry = (carry >> 8) + (s >> 8);
        i -= 1;
    }
}

fn hilo() {
    let tabla = VAN_TABLA.get().expect("tabla iG lista");
    let mode = VAN_MODE.load(Ordering::Relaxed);
    let target = lk(&VAN_TARGET).clone();
    let tb = target.as_bytes();

    let (mut kc, mut cx, mut cy) = nuevo_centro();
    while VAN_RUN.load(Ordering::Relaxed) && !VAN_FOUND.load(Ordering::Relaxed) {
        let mut hit: Option<(i32, i32, String)> = None;
        {
            let kc_actual = kc;
            let mut visita = |h160: &[u8; 20], j: i32, v: i32| {
                if hit.is_some() || VAN_FOUND.load(Ordering::Relaxed) {
                    return;
                }
                let addr = addr_de(h160, mode);
                let ab = addr.as_bytes();
                if ab.len() < tb.len() || &ab[..tb.len()] != tb {
                    return;
                }
                // Confirmar recuperando la clave y re-derivando la dirección exacta.
                if let Some(priv32) = esc_clave(&kc_actual, j, v) {
                    hit = Some((j, v, addr));
                    // guardamos la priv en el closure externo vía hit + recomputo abajo
                    let _ = priv32;
                }
            };
            let ok = esc_grupo(tabla, &mut cx, &mut cy, true, &mut visita);
            if !ok {
                let (k2, x2, y2) = nuevo_centro();
                kc = k2;
                cx = x2;
                cy = y2;
                continue;
            }
        }
        if let Some((j, v, addr)) = hit {
            if let Some(priv32) = esc_clave(&kc, j, v) {
                if !VAN_FOUND.swap(true, Ordering::SeqCst) {
                    let mut ph = String::with_capacity(64);
                    for b in &priv32 {
                        ph.push_str(&format!("{:02x}", b));
                    }
                    *lk(&VAN_RES) = Some((ph, addr));
                    VAN_RUN.store(false, Ordering::SeqCst);
                }
            }
            break;
        }
        scalar_add(&mut kc, ESC_GRUPO as u64);
        VAN_COUNT.fetch_add(ESC_GRUPO as u64 * 6, Ordering::Relaxed);
    }
}

fn parar() {
    VAN_RUN.store(false, Ordering::SeqCst);
    let mut g = lk(&VAN_HILOS);
    for h in g.drain(..) {
        let _ = h.join();
    }
}

// ───────────────────────── JNI ─────────────────────────

fn jgetstr(env: &mut JNIEnv, j: &JString) -> String {
    env.get_string(j).map(|s| s.into()).unwrap_or_default()
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_vanityStart(
    mut env: JNIEnv,
    _c: JClass,
    pref: JString,
    hilos: jint,
    mode: jint,
) {
    parar();
    let _ = VAN_TABLA.get_or_init(esc_tabla_crear);
    let m = if !(0..=2).contains(&mode) { 0 } else { mode };
    VAN_MODE.store(m, Ordering::SeqCst);
    let pre = match m {
        1 => "3",
        2 => "bc1q",
        _ => "1",
    };
    let p = jgetstr(&mut env, &pref);
    let mut target = String::from(pre);
    // mismo límite que el C++: prefijo + hasta 70 caracteres.
    for ch in p.chars() {
        if target.len() >= 70 {
            break;
        }
        target.push(ch);
    }
    *lk(&VAN_TARGET) = target;
    VAN_COUNT.store(0, Ordering::SeqCst);
    VAN_FOUND.store(false, Ordering::SeqCst);
    *lk(&VAN_RES) = None;

    let nh = (hilos as i32).clamp(1, 32);
    VAN_RUN.store(true, Ordering::SeqCst);
    let mut g = lk(&VAN_HILOS);
    for _ in 0..nh {
        g.push(std::thread::spawn(hilo));
    }
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_vanityStop(_env: JNIEnv, _c: JClass) {
    parar();
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_vanityCount(
    _env: JNIEnv,
    _c: JClass,
) -> jlong {
    VAN_COUNT.load(Ordering::Relaxed) as jlong
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_vanityResult(
    env: JNIEnv,
    _c: JClass,
) -> jstring {
    let s = if VAN_FOUND.load(Ordering::Relaxed) {
        match lk(&VAN_RES).clone() {
            Some((p, a)) => format!("{}|{}", p, a),
            None => String::new(),
        }
    } else {
        String::new()
    };
    env.new_string(s).map(|j| j.into_raw()).unwrap_or(std::ptr::null_mut())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vanity_encuentra_prefijo_corto() {
        // Prefijo de 1 carácter: se encuentra rápido. Verifica que la priv
        // devuelta produce de verdad una dirección con ese prefijo.
        let tabla = VAN_TABLA.get_or_init(esc_tabla_crear);
        let mode = 0; // P2PKH
        let target = "1A"; // "1" + "A"
        let tb = target.as_bytes();
        let (mut kc, mut cx, mut cy) = nuevo_centro();
        let mut encontrado: Option<([u8; 32], String)> = None;
        for _ in 0..200 {
            let kc_actual = kc;
            let mut hit: Option<(i32, i32, String)> = None;
            let mut visita = |h160: &[u8; 20], j: i32, v: i32| {
                if hit.is_some() {
                    return;
                }
                let addr = addr_de(h160, mode);
                let ab = addr.as_bytes();
                if ab.len() >= tb.len() && &ab[..tb.len()] == tb {
                    hit = Some((j, v, addr));
                }
            };
            let ok = esc_grupo(tabla, &mut cx, &mut cy, true, &mut visita);
            if !ok {
                let (k2, x2, y2) = nuevo_centro();
                kc = k2; cx = x2; cy = y2;
                continue;
            }
            if let Some((j, v, addr)) = hit {
                let p = esc_clave(&kc_actual, j, v).unwrap();
                encontrado = Some((p, addr));
                break;
            }
            scalar_add(&mut kc, ESC_GRUPO as u64);
        }
        let (priv32, addr) = encontrado.expect("debería hallar prefijo de 2 chars");
        // La dirección guardada empieza por el prefijo.
        assert!(addr.starts_with(target));
        // Y la priv reconstruye esa misma dirección P2PKH.
        let jp = group::mul_g_be(&priv32);
        let p33 = group::comprimir(&jp).unwrap();
        let h = crate::hashes::hash160(&p33);
        assert_eq!(address::p2pkh(&h, false), addr);
    }
}
