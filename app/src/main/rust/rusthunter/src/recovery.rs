//! Recuperación de frase semilla por fuerza bruta, portado de recovery_engine.cpp.
//!
//! Dada una frase BIP39 con huecos (posiciones desconocidas) y, opcionalmente, una
//! dirección objetivo, prueba todas las combinaciones de las palabras que faltan.
//! Filtra con el checksum BIP39 (un SHA-256 barato) antes de derivar, y para las
//! que pasan deriva la semilla (PBKDF2) y comprueba si produce la dirección
//! objetivo en m/purpose'/0'/0'/0/0..N (P2PKH, P2SH-P2WPKH o P2WPKH). Sin objetivo,
//! devuelve la primera frase con checksum válido y su dirección legacy de
//! referencia.
//!
//! La clase JNI es com.hunter.btc.recovery.RecoveryEngine; bruteForceSeeds informa
//! el progreso llamando a onProgress(J,J,String) sobre el propio objeto. La
//! aritmética (BIP39/BIP32/EC/direcciones) viene de los módulos ya validados. No se
//! usa el PBKDF2 ×2/×4 con SIMD del C++ (NEON): se deriva de una en una (más lento,
//! aceptado en el paso a Rust puro).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jni::objects::{JIntArray, JObject, JObjectArray, JString, JValue};
use jni::sys::jstring;
use jni::JNIEnv;

use crate::bip32::{self, derive_child, Hd};
use crate::ec::group::{comprimir, mul_g_be};
use crate::hashes::{hash160, sha256};

const MAX_ADDRESS_INDEX: i32 = 4;

#[derive(Clone, Copy, PartialEq, Eq)]
enum AddrKind {
    P2pkh,
    P2sh,
    P2wpkh,
    Unknown,
}

fn purpose_for(k: AddrKind) -> u32 {
    match k {
        AddrKind::P2sh => 49,    // m/49' → P2SH-P2WPKH "3..."
        AddrKind::P2wpkh => 84,  // m/84' → P2WPKH "bc1q..."
        _ => 44,                 // m/44' → P2PKH "1..."
    }
}

// ───────────────────────── direcciones objetivo ─────────────────────────

/// Decodifica Bech32 (sólo v0, 20 bytes → P2WPKH) verificando el checksum.
fn bech32_program(addr: &str) -> Option<[u8; 20]> {
    const CS: &[u8] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";
    let lower: Vec<u8> = addr.bytes().map(|c| c.to_ascii_lowercase()).collect();
    let sep = lower.iter().rposition(|&c| c == b'1')?;
    if sep < 1 {
        return None;
    }
    let hrp = &lower[..sep];
    if hrp != b"bc" && hrp != b"tb" {
        return None;
    }
    let mut data: Vec<i32> = Vec::new();
    for i in sep + 1..lower.len() {
        let p = CS.iter().position(|&x| x == lower[i])?;
        data.push(p as i32);
    }
    if data.len() < 7 {
        return None;
    }
    const GEN: [u32; 5] = [0x3b6a57b2, 0x26508e6d, 0x1ea119fa, 0x3d4233dd, 0x2a1462b3];
    let mut values: Vec<i32> = Vec::new();
    for &c in hrp {
        values.push((c >> 5) as i32);
    }
    values.push(0);
    for &c in hrp {
        values.push((c & 31) as i32);
    }
    for &v in &data {
        values.push(v);
    }
    let mut chk = 1u32;
    for &v in &values {
        let b = chk >> 25;
        chk = ((chk & 0x1ffffff) << 5) ^ (v as u32);
        for i in 0..5 {
            if (b >> i) & 1 == 1 {
                chk ^= GEN[i];
            }
        }
    }
    if data[0] != 0 || chk != 1 {
        return None; // sólo witness v0 (bech32)
    }
    let mut acc = 0u32;
    let mut bits = 0i32;
    let mut prog: Vec<u8> = Vec::new();
    let mut i = 1usize;
    while i + 6 < data.len() {
        acc = (acc << 5) | data[i] as u32;
        bits += 5;
        while bits >= 8 {
            bits -= 8;
            prog.push(((acc >> bits) & 0xff) as u8);
        }
        i += 1;
    }
    if prog.len() != 20 {
        return None;
    }
    let mut out = [0u8; 20];
    out.copy_from_slice(&prog);
    Some(out)
}

/// Determina el tipo del objetivo y extrae su hash160 (o programa witness).
fn parse_target(addr: &str) -> (AddrKind, [u8; 20]) {
    let mut h = [0u8; 20];
    if addr.len() > 3 && (addr.starts_with("bc1") || addr.starts_with("tb1")) {
        return match bech32_program(addr) {
            Some(p) => (AddrKind::P2wpkh, p),
            None => (AddrKind::Unknown, h),
        };
    }
    let payload = match crate::encoding::base58check_decode(addr) {
        Some(p) if p.len() == 21 => p,
        _ => return (AddrKind::Unknown, h),
    };
    h.copy_from_slice(&payload[1..21]);
    let kind = match payload[0] {
        0x00 | 0x6f => AddrKind::P2pkh,
        0x05 | 0xc4 => AddrKind::P2sh,
        _ => AddrKind::Unknown,
    };
    (kind, h)
}

/// hash160 esperado para un candidato, según el tipo de dirección objetivo.
fn candidate_h160(privkey: &[u8; 32], kind: AddrKind) -> [u8; 20] {
    let pub33 = match comprimir(&mul_g_be(privkey)) {
        Some(p) => p,
        None => return [0u8; 20],
    };
    let h = hash160(&pub33);
    if kind == AddrKind::P2sh {
        // P2SH-P2WPKH: hash160 del script redentor 0x0014<h160>
        let mut script = [0u8; 22];
        script[0] = 0x00;
        script[1] = 0x14;
        script[2..].copy_from_slice(&h);
        hash160(&script)
    } else {
        // P2PKH y P2WPKH comparten hash160(pubkey comprimida)
        h
    }
}

// ───────────────────────── BIP39 checksum ─────────────────────────

/// Verifica el checksum BIP39 a partir de los índices de palabra (0..2047).
fn bip39_checksum_ok(idx: &[usize]) -> bool {
    let nw = idx.len();
    if nw < 12 || nw > 24 || nw % 3 != 0 {
        return false;
    }
    let total_bits = nw * 11;
    let cs_bits = total_bits / 33;
    let ent_bits = total_bits - cs_bits;
    if cs_bits == 0 || ent_bits % 8 != 0 {
        return false;
    }
    let mut ent = [0u8; 32];
    let mut bit = 0usize;
    for w in 0..nw {
        for b in (0..=10).rev() {
            if bit < ent_bits && ((idx[w] >> b) & 1) == 1 {
                ent[bit / 8] |= 1 << (7 - (bit % 8));
            }
            bit += 1;
        }
    }
    let h = sha256(&ent[..ent_bits / 8]);
    let mut got = 0i32;
    for i in 0..cs_bits {
        let p = ent_bits + i;
        got = (got << 1) | (((idx[p / 11] >> (10 - (p % 11))) & 1) as i32);
    }
    got == (h[0] >> (8 - cs_bits)) as i32
}

// ───────────────────────── derivación ─────────────────────────

/// m/purpose'/0'/0'/0 (la "cadena"): se calcula una vez y vale para los índices.
fn derive_chain(seed: &[u8; 64], purpose: u32) -> Hd {
    let m = bip32::master(seed);
    let a = derive_child(&m, 0x8000_0000 + purpose);
    let b = derive_child(&a, 0x8000_0000);
    let c = derive_child(&b, 0x8000_0000);
    derive_child(&c, 0)
}

/// ¿Sale el objetivo de esta semilla? Mira m/purpose'/0'/0'/0/0..max_index.
fn semilla_da_objetivo(seed: &[u8; 64], kind: AddrKind, target_h160: &[u8; 20], max_index: i32) -> bool {
    let chain = derive_chain(seed, purpose_for(kind));
    for ai in 0..=max_index {
        let child = derive_child(&chain, ai as u32);
        if &candidate_h160(&child.key, kind) == target_h160 {
            return true;
        }
    }
    false
}

// ───────────────────────── estado compartido ─────────────────────────

static REC_CANCEL: AtomicBool = AtomicBool::new(false);
static REC_FOUND: AtomicBool = AtomicBool::new(false);
static REC_ATTEMPTS: AtomicI64 = AtomicI64::new(0);
static REC_FILTERED: AtomicI64 = AtomicI64::new(0);
static REC_RESULT: Mutex<String> = Mutex::new(String::new());

fn lk<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn set_found(mn: &str, extra: &str) {
    let mut r = lk(&REC_RESULT);
    if !REC_FOUND.load(Ordering::SeqCst) {
        *r = format!("{}{}", mn, extra);
        REC_FOUND.store(true, Ordering::SeqCst);
    }
}

// ───────────────────────── worker ─────────────────────────

struct Wargs {
    wordlist: Arc<Vec<String>>,
    word_idx: Arc<Vec<usize>>,
    missing: Arc<Vec<usize>>,
    has_target: bool,
    target_h160: [u8; 20],
    target_kind: AddrKind,
    wl_size: usize,
    n_missing: usize,
    start: i64,
    end: i64,
}

fn worker(a: Wargs) {
    let n = a.n_missing;
    let wl = a.wl_size as i64;
    let nw = a.word_idx.len();

    let mut counters = vec![0usize; n];
    let mut tmp = a.start;
    for i in (0..n).rev() {
        counters[i] = (tmp % wl) as usize;
        tmp /= wl;
    }

    let mut combo = a.start;
    let mut widx = (*a.word_idx).clone();
    let mut pendientes = 0i64;

    while combo < a.end && !REC_FOUND.load(Ordering::Relaxed) && !REC_CANCEL.load(Ordering::Relaxed) {
        for i in 0..n {
            widx[a.missing[i]] = counters[i];
        }
        // Descartar antes de derivar: el checksum es un SHA-256 barato frente a
        // PBKDF2 con 2048 iteraciones.
        if bip39_checksum_ok(&widx) {
            let mut mn = String::new();
            for i in 0..nw {
                if i > 0 {
                    mn.push(' ');
                }
                mn.push_str(&a.wordlist[widx[i]]);
            }
            let seed = crate::bip39::semilla_de_frase(&mn);
            if a.has_target {
                REC_FILTERED.fetch_add(1, Ordering::Relaxed);
                if semilla_da_objetivo(&seed, a.target_kind, &a.target_h160, MAX_ADDRESS_INDEX) {
                    set_found(&mn, "");
                }
            } else {
                // Sin objetivo: la primera frase válida, con su dirección legacy.
                let chain = derive_chain(&seed, 44);
                let e = derive_child(&chain, 0); // m/44'/0'/0'/0/0
                if let Some(p) = comprimir(&mul_g_be(&e.key)) {
                    let h = hash160(&p);
                    let addr = crate::address::p2pkh(&h, false);
                    set_found(&mn, &format!("|ADDR:{}", addr));
                }
            }
        }

        if pendientes + 1 >= 256 {
            REC_ATTEMPTS.fetch_add(pendientes + 1, Ordering::Relaxed);
            pendientes = 0;
        } else {
            pendientes += 1;
        }

        // incrementar los contadores en base wl
        let mut carry = 1;
        let mut i = n as i32 - 1;
        while i >= 0 && carry == 1 {
            counters[i as usize] += 1;
            if counters[i as usize] >= a.wl_size {
                counters[i as usize] = 0;
                carry = 1;
            } else {
                carry = 0;
            }
            i -= 1;
        }
        combo += 1;
    }
    REC_ATTEMPTS.fetch_add(pendientes, Ordering::Relaxed);
}

// ───────────────────────── orquestación ─────────────────────────

/// La búsqueda, sin JNI (para poder probarla en el escritorio). Devuelve la frase
/// ("frase" o "frase|ADDR:..."), "" si no hay, o "ERROR:..." si la entrada no vale.
fn recovery_run(
    slots: &[String],
    wordlist: &[String],
    missing: &[usize],
    target: &str,
    n_threads_pedidos: i32,
    mut progreso: impl FnMut(i64, i64, &str),
) -> String {
    REC_CANCEL.store(false, Ordering::SeqCst);
    REC_FOUND.store(false, Ordering::SeqCst);
    REC_ATTEMPTS.store(0, Ordering::SeqCst);
    REC_FILTERED.store(0, Ordering::SeqCst);
    *lk(&REC_RESULT) = String::new();

    let sc = slots.len();
    let wc = wordlist.len();
    let mc = missing.len();
    let has_target = !target.is_empty();

    let mut wpos: HashMap<&str, usize> = HashMap::with_capacity(wc * 2);
    for (i, w) in wordlist.iter().enumerate() {
        wpos.insert(w.as_str(), i);
    }
    let word_idx: Vec<usize> = slots
        .iter()
        .map(|s| *wpos.get(s.as_str()).unwrap_or(&0))
        .collect();

    if wc == 0 || sc < 12 || sc > 24 {
        return "ERROR:BAD_INPUT".to_string();
    }
    for &m in missing {
        if m >= sc {
            return "ERROR:BAD_INPUT".to_string();
        }
    }
    if mc < 1 || mc > 5 {
        return "ERROR:TOO_MANY_MISSING".to_string();
    }
    let mut total: i64 = 1;
    for _ in 0..mc {
        total = total.saturating_mul(wc as i64);
    }

    let (target_kind, target_h160) = if has_target {
        let (k, h) = parse_target(target);
        if k == AddrKind::Unknown {
            return "ERROR:INVALID_TARGET".to_string();
        }
        (k, h)
    } else {
        (AddrKind::P2pkh, [0u8; 20])
    };

    let hw = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4) as i32;
    let mut n_threads = if n_threads_pedidos > 0 {
        n_threads_pedidos
    } else {
        hw - 1
    };
    if n_threads < 1 {
        n_threads = 1;
    }
    if n_threads > 16 {
        n_threads = 16;
    }
    if (total as i64) < n_threads as i64 {
        n_threads = total as i32;
    }
    let chunk = total / n_threads as i64;

    let wordlist_arc = Arc::new(wordlist.to_vec());
    let word_idx_arc = Arc::new(word_idx);
    let missing_arc = Arc::new(missing.to_vec());

    let mut threads = Vec::new();
    for t in 0..n_threads {
        let args = Wargs {
            wordlist: Arc::clone(&wordlist_arc),
            word_idx: Arc::clone(&word_idx_arc),
            missing: Arc::clone(&missing_arc),
            has_target,
            target_h160,
            target_kind,
            wl_size: wc,
            n_missing: mc,
            start: t as i64 * chunk,
            end: if t == n_threads - 1 {
                total
            } else {
                (t as i64 + 1) * chunk
            },
        };
        threads.push(std::thread::spawn(move || worker(args)));
    }

    while !REC_FOUND.load(Ordering::Relaxed) && !REC_CANCEL.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(300));
        let att = REC_ATTEMPTS.load(Ordering::Relaxed);
        let status = if has_target {
            format!("{} (filtro: {} full)", att, REC_FILTERED.load(Ordering::Relaxed))
        } else {
            att.to_string()
        };
        progreso(att, total, &status);
        if att >= total {
            break;
        }
    }
    for t in threads {
        let _ = t.join();
    }
    lk(&REC_RESULT).clone()
}

// ───────────────────────── JNI ─────────────────────────

fn jobj_to_string(env: &mut JNIEnv, o: JObject) -> String {
    let js = unsafe { JString::from_raw(o.into_raw()) };
    env.get_string(&js).map(|s| s.into()).unwrap_or_default()
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_recovery_RecoveryEngine_bruteForceSeeds<'local>(
    mut env: JNIEnv<'local>,
    thiz: JObject<'local>,
    slots_arr: JObjectArray<'local>,
    wordlist_arr: JObjectArray<'local>,
    missing_arr: JIntArray<'local>,
    target_j: JString<'local>,
) -> jstring {
    let sc = env.get_array_length(&slots_arr).unwrap_or(0);
    let mut slots = Vec::with_capacity(sc as usize);
    for i in 0..sc {
        let o = env.get_object_array_element(&slots_arr, i).unwrap_or(JObject::null());
        slots.push(jobj_to_string(&mut env, o));
    }
    let wc = env.get_array_length(&wordlist_arr).unwrap_or(0);
    let mut wordlist = Vec::with_capacity(wc as usize);
    for i in 0..wc {
        let o = env
            .get_object_array_element(&wordlist_arr, i)
            .unwrap_or(JObject::null());
        wordlist.push(jobj_to_string(&mut env, o));
    }
    let mc = env.get_array_length(&missing_arr).unwrap_or(0);
    let mut mbuf = vec![0i32; mc as usize];
    if mc > 0 {
        let _ = env.get_int_array_region(&missing_arr, 0, &mut mbuf);
    }
    let missing: Vec<usize> = mbuf.iter().map(|&x| x as usize).collect();
    let target: String = env.get_string(&target_j).map(|s| s.into()).unwrap_or_default();

    let res = {
        let env_ref = &mut env;
        recovery_run(&slots, &wordlist, &missing, &target, 0, |att, total, status| {
            if let Ok(s) = env_ref.new_string(status) {
                let _ = env_ref.call_method(
                    &thiz,
                    "onProgress",
                    "(JJLjava/lang/String;)V",
                    &[JValue::Long(att), JValue::Long(total), JValue::Object(&s)],
                );
                let _ = env_ref.exception_clear();
            }
        })
    };

    if res.is_empty() {
        return std::ptr::null_mut();
    }
    env.new_string(&res)
        .map(|j| j.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_recovery_RecoveryEngine_cancelRecovery(
    _env: JNIEnv,
    _thiz: JObject,
) {
    REC_CANCEL.store(true, Ordering::SeqCst);
}

// ───────────────────────── tests ─────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bip39_words::PALABRAS;

    fn wordlist() -> Vec<String> {
        PALABRAS.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn checksum_bip39() {
        // Entropía toda cero → última palabra "about" (índice 3).
        let mut idx = vec![0usize; 12];
        idx[11] = 3;
        assert!(bip39_checksum_ok(&idx));
        // 12 ceros: checksum incorrecto.
        assert!(!bip39_checksum_ok(&vec![0usize; 12]));
        // longitud inválida.
        assert!(!bip39_checksum_ok(&vec![0usize; 13]));
    }

    #[test]
    fn target_p2pkh_y_bech32() {
        // Génesis (P2PKH).
        let (k, h) = parse_target("1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa");
        assert!(k == AddrKind::P2pkh);
        assert_eq!(
            h,
            [
                0x62, 0xe9, 0x07, 0xb1, 0x5c, 0xbf, 0x27, 0xd5, 0x42, 0x53, 0x99, 0xeb, 0xf6, 0xf0,
                0xfb, 0x50, 0xeb, 0xb8, 0x8f, 0x18
            ]
        );
        // Ejemplo BIP173 (P2WPKH).
        let (k2, h2) = parse_target("bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4");
        assert!(k2 == AddrKind::P2wpkh);
        assert_eq!(
            h2,
            [
                0x75, 0x1e, 0x76, 0xe8, 0x19, 0x91, 0x96, 0xd4, 0x54, 0x94, 0x1c, 0x45, 0xd1, 0xb3,
                0xa3, 0x23, 0xf1, 0x43, 0x3b, 0xd6
            ]
        );
        // Dirección basura.
        assert!(parse_target("no-es-una-direccion").0 == AddrKind::Unknown);
    }

    // Un solo test para los dos casos: comparten estado global (REC_*), así que no
    // pueden correr en paralelo (el runner de cargo lo haría).
    #[test]
    fn recupera_con_y_sin_objetivo() {
        let wl = wordlist();
        // Mnemónico de entropía cero (12 palabras), válido.
        let full: Vec<String> = {
            let mut v = vec!["abandon".to_string(); 11];
            v.push("about".to_string());
            v
        };
        let frase = full.join(" ");
        let seed = crate::bip39::semilla_de_frase(&frase);
        // Objetivo = P2PKH de m/44'/0'/0'/0/0.
        let chain = derive_chain(&seed, 44);
        let e = derive_child(&chain, 0);
        let pub33 = comprimir(&mul_g_be(&e.key)).unwrap();
        let target = crate::address::p2pkh(&hash160(&pub33), false);

        // Borramos la palabra 0 y recuperamos.
        let mut slots = full.clone();
        slots[0] = "?".to_string();
        let res = recovery_run(&slots, &wl, &[0usize], &target, 2, |_, _, _| {});
        assert_eq!(res, frase);

        // Sin objetivo: la primera combinación válida es "...about" con su dirección.
        let mut slots2 = vec!["abandon".to_string(); 11];
        slots2.push("?".to_string());
        let res2 = recovery_run(&slots2, &wl, &[11usize], "", 1, |_, _, _| {});
        assert!(res2.starts_with("abandon abandon"));
        assert!(res2.contains("|ADDR:1"));
    }
}
