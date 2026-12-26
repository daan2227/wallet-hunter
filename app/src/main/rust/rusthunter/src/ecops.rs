//! Operaciones de curva sueltas para lo que arma Kotlin (xpub vigiladas, Taproot
//! BIP86, multifirma, Nostr NIP-01/04/44, Silent Payments BIP352), portado de
//! ec_ops.h + el dispatcher ec_op de hunter_jni.cpp a Rust puro.
//!
//! Una sola entrada JNI `ec(op, a, b)` con nombre de operación: hex de entrada y
//! salida, "" si algo no vale. Toda la aritmética viene de crate::ec (validada).

use jni::objects::{JClass, JString};
use jni::sys::jstring;
use jni::JNIEnv;

use crate::ec::field::{self as f, Fe};
use crate::ec::group::{self, Jp};
use crate::ec::{ecdsa, scalar, schnorr};
use crate::hashes::{hmac_sha512, tagged_hash};

// ───────────────────────── hex ─────────────────────────

fn de_hex(s: &str) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    if b.len() % 2 != 0 {
        return None;
    }
    let mut o = Vec::with_capacity(b.len() / 2);
    for i in 0..b.len() / 2 {
        let hi = hexval(b[2 * i])?;
        let lo = hexval(b[2 * i + 1])?;
        o.push((hi << 4) | lo);
    }
    Some(o)
}
fn hexval(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}
fn a_hex(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        s.push_str(&format!("{:02x}", x));
    }
    s
}

// ───────────────────────── puntos y escalares ─────────────────────────

/// Suma general de dos puntos (maneja P==Q, P==-Q e infinito).
fn punto_mas(acc: &Jp, q: &Jp) -> Jp {
    if acc.es_infinito() {
        return q.clone();
    }
    if q.es_infinito() {
        return acc.clone();
    }
    let ((ax, ay), (qx, qy)) = match (group::a_afin(acc), group::a_afin(q)) {
        (Some(a), Some(b)) => (a, b),
        _ => return Jp::infinito(),
    };
    if ax == qx {
        if ay == qy {
            group::doblar(acc)
        } else {
            Jp::infinito() // P + (-P) = infinito
        }
    } else {
        group::sumar_afin(acc, &qx, &qy)
    }
}

fn pub_de_priv(k: &[u8; 32]) -> Option<[u8; 33]> {
    if !scalar::seckey_valida(k) {
        return None;
    }
    group::comprimir(&group::mul_g_be(k))
}

fn pub_mul(p33: &[u8], t: &[u8; 32]) -> Option<[u8; 33]> {
    if !scalar::seckey_valida(t) {
        return None;
    }
    let p = group::descomprimir(p33)?;
    let r = group::mul_afin_be(t, &p);
    if r.es_infinito() {
        return None;
    }
    group::comprimir(&r)
}

fn pub_add_tweak(p33: &[u8], t: &[u8; 32]) -> Option<[u8; 33]> {
    // tweak < n (t==0 permitido: P + 0 = P).
    let t_fe = f::de_be32(t);
    if f::cmp(&t_fe, &scalar::N) >= 0 {
        return None;
    }
    let p = group::descomprimir(p33)?;
    let tg = group::mul_g_be(t);
    let r = punto_mas(&p, &tg);
    if r.es_infinito() {
        return None;
    }
    group::comprimir(&r)
}

fn pub_sumar(ps: &[Vec<u8>]) -> Option<[u8; 33]> {
    if ps.is_empty() {
        return None;
    }
    let mut acc = Jp::infinito();
    for p in ps {
        if p.len() != 33 {
            return None;
        }
        let jp = group::descomprimir(p)?;
        acc = punto_mas(&acc, &jp);
    }
    if acc.es_infinito() {
        return None;
    }
    group::comprimir(&acc)
}

/// (a·b) mod n, con a,b validados y resultado no nulo.
fn priv_mul(a: &[u8; 32], b: &[u8; 32]) -> Option<[u8; 32]> {
    if !scalar::seckey_valida(a) || !scalar::seckey_valida(b) {
        return None;
    }
    let r = scalar::mul_mod(&scalar::de_be32(a), &scalar::de_be32(b));
    if scalar::es_cero(&r) {
        return None;
    }
    Some(scalar::a_be32(&r))
}

/// Σ ±k_i mod n. Cada k_i validada; resultado no nulo y < n.
fn priv_sumar(ks: &[Vec<u8>], neg: &[bool]) -> Option<[u8; 32]> {
    let mut acc: Fe = f::ZERO;
    for (j, kv) in ks.iter().enumerate() {
        if kv.len() != 32 {
            return None;
        }
        let mut kb = [0u8; 32];
        kb.copy_from_slice(kv);
        if !scalar::seckey_valida(&kb) {
            return None;
        }
        let mut k = scalar::de_be32(&kb);
        if j < neg.len() && neg[j] {
            k = scalar::sub_mod(&f::ZERO, &k);
        }
        acc = scalar::add_mod(&acc, &k);
    }
    if scalar::es_cero(&acc) {
        return None;
    }
    Some(scalar::a_be32(&acc))
}

/// Derivación pública BIP32 (sin endurecer) de una xpub.
fn ckd_pub_ruta(clave33: &[u8], cadena: &[u8], ruta: &[u32]) -> Option<[u8; 33]> {
    let mut k = [0u8; 33];
    k.copy_from_slice(clave33);
    let mut c = [0u8; 32];
    c.copy_from_slice(cadena);
    for &i in ruta {
        if i & 0x8000_0000 != 0 {
            return None;
        }
        let mut d = Vec::with_capacity(37);
        d.extend_from_slice(&k);
        d.extend_from_slice(&i.to_be_bytes());
        let big_i = hmac_sha512(&c, &d);
        let mut tweak = [0u8; 32];
        tweak.copy_from_slice(&big_i[..32]);
        let nk = pub_add_tweak(&k, &tweak)?;
        k = nk;
        c.copy_from_slice(&big_i[32..]);
    }
    Some(k)
}

/// x del secreto compartido k·P (P = x-only levantada con y par). NIP-04/44.
fn ecdh_x(k: &[u8; 32], px: &[u8; 32]) -> Option<[u8; 32]> {
    if !scalar::seckey_valida(k) {
        return None;
    }
    let p = group::lift_x_par(px)?;
    let r = group::mul_afin_be(k, &p);
    if r.es_infinito() {
        return None;
    }
    group::x_only(&r)
}

// ───────────────────────── Silent Payments (BIP352) ─────────────────────────

/// Claves x-only de las salidas P2TR para los destinatarios dados. a = suma de
/// privadas de entradas elegibles, outpoint_min = menor outpoint (36 bytes),
/// dest = [(scan33, spend33)] en orden de salida.
fn sp_salidas(a: &[u8; 32], outpoint_min: &[u8], dest: &[([u8; 33], [u8; 33])]) -> Option<Vec<[u8; 32]>> {
    let a_pub = pub_de_priv(a)?;
    let mut m = Vec::with_capacity(36 + 33);
    m.extend_from_slice(outpoint_min);
    m.extend_from_slice(&a_pub);
    let ih = tagged_hash(b"BIP0352/Inputs", &m);
    let ia = priv_mul(a, &ih)?; // input_hash · a
    let mut scans: Vec<[u8; 33]> = Vec::new();
    let mut cuenta: Vec<u32> = Vec::new();
    let mut out = Vec::with_capacity(dest.len());
    for (scan, spend) in dest {
        let g = match scans.iter().position(|s| s == scan) {
            Some(g) => g,
            None => {
                scans.push(*scan);
                cuenta.push(0);
                scans.len() - 1
            }
        };
        let ecdh = pub_mul(scan, &ia)?;
        if cuenta[g] >= 2323 {
            return None;
        }
        let k = cuenta[g];
        cuenta[g] += 1;
        let mut ss = Vec::with_capacity(37);
        ss.extend_from_slice(&ecdh);
        ss.extend_from_slice(&k.to_be_bytes());
        let t = tagged_hash(b"BIP0352/SharedSecret", &ss);
        let p = pub_add_tweak(spend, &t)?;
        let mut x = [0u8; 32];
        x.copy_from_slice(&p[1..33]);
        out.push(x);
    }
    Some(out)
}

// ───────────────────────── dispatcher ─────────────────────────

fn b32(v: &[u8]) -> Option<[u8; 32]> {
    if v.len() == 32 {
        let mut o = [0u8; 32];
        o.copy_from_slice(v);
        Some(o)
    } else {
        None
    }
}
fn parse_pub(v: &[u8]) -> Option<Jp> {
    match v.len() {
        33 => group::descomprimir(v),
        65 => group::desde_sin_comprimir(v),
        _ => None,
    }
}

fn ec_op(op: &str, a: &str, b: &str) -> String {
    match op {
        "pub" => de_hex(a)
            .and_then(|x| b32(&x))
            .and_then(|k| pub_de_priv(&k))
            .map(|o| a_hex(&o))
            .unwrap_or_default(),
        "pub_mul" | "pub_tweak" => {
            let (x, y) = match (de_hex(a), de_hex(b)) {
                (Some(x), Some(y)) => (x, y),
                _ => return String::new(),
            };
            if x.len() != 33 || y.len() != 32 {
                return String::new();
            }
            let t = b32(&y).unwrap();
            let r = if op == "pub_mul" {
                pub_mul(&x, &t)
            } else {
                pub_add_tweak(&x, &t)
            };
            r.map(|o| a_hex(&o)).unwrap_or_default()
        }
        "pub_sum" => {
            let mut ps = Vec::new();
            for t in a.split(',') {
                match de_hex(t) {
                    Some(p) if p.len() == 33 => ps.push(p),
                    _ => return String::new(),
                }
            }
            pub_sumar(&ps).map(|o| a_hex(&o)).unwrap_or_default()
        }
        "tr" => {
            let x = match de_hex(a) {
                Some(x) if x.len() == 32 || x.len() == 33 => x,
                _ => return String::new(),
            };
            let ix: [u8; 32] = if x.len() == 33 {
                x[1..33].try_into().unwrap()
            } else {
                x[..].try_into().unwrap()
            };
            crate::address::taproot_salida_xonly(&ix)
                .map(|o| a_hex(&o))
                .unwrap_or_default()
        }
        "ckd" => {
            let x = match de_hex(a) {
                Some(x) if x.len() == 65 => x,
                _ => return String::new(),
            };
            let mut ruta = Vec::new();
            for t in b.split('/') {
                if t.is_empty() || t.len() > 10 {
                    return String::new();
                }
                match t.parse::<u64>() {
                    Ok(v) if v < 0x8000_0000 => ruta.push(v as u32),
                    _ => return String::new(),
                }
            }
            ckd_pub_ruta(&x[..33], &x[33..65], &ruta)
                .map(|o| a_hex(&o))
                .unwrap_or_default()
        }
        "priv_sum" => {
            let mut ks = Vec::new();
            for t in a.split(',') {
                match de_hex(t) {
                    Some(k) if k.len() == 32 => ks.push(k),
                    _ => return String::new(),
                }
            }
            let neg: Vec<bool> = b.split(',').map(|t| t == "1").collect();
            priv_sumar(&ks, &neg).map(|o| a_hex(&o)).unwrap_or_default()
        }
        "xonly" => {
            let x = match de_hex(a) {
                Some(x) if x.len() == 32 => x,
                _ => return String::new(),
            };
            let k = b32(&x).unwrap();
            if !scalar::seckey_valida(&k) {
                return String::new();
            }
            match group::x_only(&group::mul_g_be(&k)) {
                Some(o) => a_hex(&o),
                None => String::new(),
            }
        }
        "schnorr" => {
            let pb: Vec<&str> = b.split('|').collect();
            let x = de_hex(a);
            if pb.len() != 2 {
                return String::new();
            }
            let (x, m, aux) = match (x, de_hex(pb[0]), de_hex(pb[1])) {
                (Some(x), Some(m), Some(aux)) if x.len() == 32 && m.len() == 32 && aux.len() == 32 => {
                    (b32(&x).unwrap(), b32(&m).unwrap(), b32(&aux).unwrap())
                }
                _ => return String::new(),
            };
            schnorr::sign_bip340(&x, &m, &aux)
                .map(|s| a_hex(&s))
                .unwrap_or_default()
        }
        "schnorr_ok" => {
            let pb: Vec<&str> = b.split('|').collect();
            if pb.len() != 2 {
                return String::new();
            }
            let (x, m, sg) = match (de_hex(a), de_hex(pb[0]), de_hex(pb[1])) {
                (Some(x), Some(m), Some(sg)) if x.len() == 32 && m.len() == 32 && sg.len() == 64 => {
                    (b32(&x).unwrap(), b32(&m).unwrap(), sg)
                }
                _ => return String::new(),
            };
            let mut sig = [0u8; 64];
            sig.copy_from_slice(&sg);
            if schnorr::verify_bip340(&sig, &m, &x) {
                "1".into()
            } else {
                String::new()
            }
        }
        "ecdsa_ok" => {
            let pb: Vec<&str> = b.split('|').collect();
            if pb.len() != 2 {
                return String::new();
            }
            let (pv, m, sg) = match (de_hex(a), de_hex(pb[0]), de_hex(pb[1])) {
                (Some(p), Some(m), Some(sg))
                    if (p.len() == 33 || p.len() == 65) && m.len() == 32 && sg.len() >= 8 && sg.len() <= 72 =>
                {
                    (p, b32(&m).unwrap(), sg)
                }
                _ => return String::new(),
            };
            let point = match parse_pub(&pv) {
                Some(p) => p,
                None => return String::new(),
            };
            let (r, s) = match ecdsa::parse_der(&sg) {
                Some(rs) => rs,
                None => return String::new(),
            };
            if ecdsa::verify(&r, &s, &point, &m) {
                "1".into()
            } else {
                String::new()
            }
        }
        "ecdh_x" => {
            let (x, y) = match (de_hex(a), de_hex(b)) {
                (Some(x), Some(y)) if x.len() == 32 && y.len() == 32 => {
                    (b32(&x).unwrap(), b32(&y).unwrap())
                }
                _ => return String::new(),
            };
            ecdh_x(&x, &y).map(|o| a_hex(&o)).unwrap_or_default()
        }
        "sp_send" => {
            let pa: Vec<&str> = a.split('|').collect();
            if pa.len() != 2 {
                return String::new();
            }
            let (suma, op36) = match (de_hex(pa[0]), de_hex(pa[1])) {
                (Some(s), Some(o)) if s.len() == 32 && o.len() == 36 => (b32(&s).unwrap(), o),
                _ => return String::new(),
            };
            let mut ds = Vec::new();
            for t in b.split(',') {
                let kv: Vec<&str> = t.split(':').collect();
                if kv.len() != 2 {
                    return String::new();
                }
                match (de_hex(kv[0]), de_hex(kv[1])) {
                    (Some(sc), Some(sp)) if sc.len() == 33 && sp.len() == 33 => {
                        let mut scan = [0u8; 33];
                        scan.copy_from_slice(&sc);
                        let mut spend = [0u8; 33];
                        spend.copy_from_slice(&sp);
                        ds.push((scan, spend));
                    }
                    _ => return String::new(),
                }
            }
            if ds.is_empty() {
                return String::new();
            }
            match sp_salidas(&suma, &op36, &ds) {
                Some(out) => out.iter().map(|x| a_hex(x)).collect::<Vec<_>>().join(","),
                None => String::new(),
            }
        }
        _ => String::new(),
    }
}

// ───────────────────────── JNI ─────────────────────────

fn jgetstr(env: &mut JNIEnv, j: &JString) -> String {
    env.get_string(j).map(|s| s.into()).unwrap_or_default()
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_ec(
    mut env: JNIEnv,
    _c: JClass,
    jop: JString,
    ja: JString,
    jb: JString,
) -> jstring {
    let op = jgetstr(&mut env, &jop);
    let a = jgetstr(&mut env, &ja);
    let b = jgetstr(&mut env, &jb);
    let r = ec_op(&op, &a, &b);
    env.new_string(r).map(|j| j.into_raw()).unwrap_or(std::ptr::null_mut())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(s: &str) -> Vec<u8> {
        de_hex(s).unwrap()
    }

    #[test]
    fn pub_de_priv_vector() {
        // privada 1 -> G comprimida.
        assert_eq!(
            ec_op("pub", "0000000000000000000000000000000000000000000000000000000000000001", ""),
            "0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798"
        );
    }

    #[test]
    fn schnorr_firma_y_verifica() {
        let d = "0000000000000000000000000000000000000000000000000000000000000003";
        let msg = "0000000000000000000000000000000000000000000000000000000000000000";
        let aux = "0000000000000000000000000000000000000000000000000000000000000000";
        let sig = ec_op("schnorr", d, &format!("{}|{}", msg, aux));
        assert_eq!(sig.len(), 128);
        let px = ec_op("xonly", d, "");
        assert_eq!(ec_op("schnorr_ok", &px, &format!("{}|{}", msg, sig)), "1");
        // firma alterada -> ""
        let mut mala = h(&sig);
        mala[0] ^= 1;
        assert_eq!(ec_op("schnorr_ok", &px, &format!("{}|{}", msg, a_hex(&mala))), "");
    }

    #[test]
    fn ecdsa_verifica_firma_propia() {
        // Firmamos con el ecdsa ya validado y verificamos vía dispatcher.
        let p = [0x11u8; 32];
        let z = {
            let mut z = [0u8; 32];
            z.copy_from_slice(&h("cf80cd8aed482d5d1527d7dc72fceff84e6326592848447d2dc0b0e87dfc9a90"));
            z
        };
        let (r, s, _) = ecdsa::sign(&p, &z).unwrap();
        let der = a_hex(&ecdsa::der(&r, &s));
        let pubhex = ec_op("pub", &a_hex(&p), "");
        let zhex = a_hex(&z);
        assert_eq!(ec_op("ecdsa_ok", &pubhex, &format!("{}|{}", zhex, der)), "1");
        // mensaje distinto -> ""
        let z2 = "0000000000000000000000000000000000000000000000000000000000000001";
        assert_eq!(ec_op("ecdsa_ok", &pubhex, &format!("{}|{}", z2, der)), "");
    }

    #[test]
    fn pub_sum_y_priv_sum_coherentes() {
        // (k1+k2)·G == k1·G + k2·G
        let k1 = "0000000000000000000000000000000000000000000000000000000000000002";
        let k2 = "0000000000000000000000000000000000000000000000000000000000000005";
        let suma_priv = ec_op("priv_sum", &format!("{},{}", k1, k2), "0,0");
        let p_suma = ec_op("pub", &suma_priv, "");
        let p1 = ec_op("pub", k1, "");
        let p2 = ec_op("pub", k2, "");
        let p_sum_pts = ec_op("pub_sum", &format!("{},{}", p1, p2), "");
        assert_eq!(p_suma, p_sum_pts);
        assert!(!p_suma.is_empty());
    }

    #[test]
    fn ckd_pub_igual_que_privada() {
        // Derivación pública m/0/1 desde una xpub == pública de la derivación privada.
        use crate::bip32;
        let seed = crate::bip39::semilla_de_frase(
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about",
        );
        let m = bip32::master(&seed);
        // nodo padre en m/0 (no endurecido)
        let padre = bip32::derive_child(&m, 0);
        let padre_pub = ec_op("pub", &a_hex(&padre.key), "");
        let clave33 = h(&padre_pub);
        let mut arg = clave33.clone();
        arg.extend_from_slice(&padre.chain);
        // clave33 ‖ cadena32 -> 65 bytes; ruta "1"
        let pub_derivada = ec_op("ckd", &a_hex(&arg), "1");
        // privada equivalente m/0/1
        let hijo = bip32::derive_child(&padre, 1);
        let esperada = ec_op("pub", &a_hex(&hijo.key), "");
        assert_eq!(pub_derivada, esperada);
    }
}
