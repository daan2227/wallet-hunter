//! Firma Schnorr BIP340 para el gasto por clave de Taproot (BIP341), portado
//! del uso de secp256k1 en build_and_sign_tx: ajuste del par de claves con
//! t = tagged_hash("TapTweak", x(P)) y firma con aux_rand = 32 ceros (nullptr).

use super::field::{self, Fe, ZERO};
use super::{group, scalar};
use crate::hashes::tagged_hash;

fn impar(y: &Fe) -> bool { field::a_be32(y)[31] & 1 == 1 }

/// Gasto por clave Taproot: de la privada interna devuelve (firma 64 bytes,
/// clave x-only de salida). None si la clave o el tweak no son válidos.
pub fn sign_taproot_keypath(d_be: &[u8; 32], msg: &[u8; 32]) -> Option<([u8; 64], [u8; 32])> {
    if !scalar::seckey_valida(d_be) { return None; }
    let d = scalar::de_be32(d_be);
    // d1: secreto cuya pública tiene Y par (clave interna)
    let p = group::mul_g_be(d_be);
    let (px, py) = group::a_afin(&p)?;
    let d1 = if impar(&py) { scalar::sub_mod(&ZERO, &d) } else { d };
    let internal_x = field::a_be32(&px);
    // tweak = tagged_hash("TapTweak", x(P))
    let t = tagged_hash(b"TapTweak", &internal_x);
    if !scalar::seckey_valida(&t) { return None; } // t>=n o 0: libsecp falla
    let d2 = scalar::add_mod(&d1, &scalar::de_be32(&t)); // secreto ajustado
    // Q = d2·G ; clave de salida x-only; secreto de firma con Y par
    let q = group::mul_g_be(&scalar::a_be32(&d2));
    let (qx, qy) = group::a_afin(&q)?;
    let output_x = field::a_be32(&qx);
    let dsign = if impar(&qy) { scalar::sub_mod(&ZERO, &d2) } else { d2 };
    let dsign_be = scalar::a_be32(&dsign);
    // nonce BIP340 con aux_rand = 32 ceros
    let t_aux = tagged_hash(b"BIP0340/aux", &[0u8; 32]);
    let mut tt = [0u8; 32];
    for i in 0..32 { tt[i] = dsign_be[i] ^ t_aux[i]; }
    let mut nb = Vec::with_capacity(96);
    nb.extend_from_slice(&tt);
    nb.extend_from_slice(&output_x);
    nb.extend_from_slice(msg);
    let (k0, _) = scalar::reduce_be(&tagged_hash(b"BIP0340/nonce", &nb));
    if scalar::es_cero(&k0) { return None; }
    let r = group::mul_g_be(&scalar::a_be32(&k0));
    let (rx, ry) = group::a_afin(&r)?;
    let k = if impar(&ry) { scalar::sub_mod(&ZERO, &k0) } else { k0 };
    let rx_be = field::a_be32(&rx);
    // e = tagged_hash("BIP0340/challenge", r_x || P_x || msg) mod n
    let mut eb = Vec::with_capacity(96);
    eb.extend_from_slice(&rx_be);
    eb.extend_from_slice(&output_x);
    eb.extend_from_slice(msg);
    let (e, _) = scalar::reduce_be(&tagged_hash(b"BIP0340/challenge", &eb));
    // s = k + e·dsign mod n
    let s = scalar::add_mod(&k, &scalar::mul_mod(&e, &dsign));
    let mut sig = [0u8; 64];
    sig[..32].copy_from_slice(&rx_be);
    sig[32..].copy_from_slice(&scalar::a_be32(&s));
    Some((sig, output_x))
}

/// Firma Schnorr BIP340 PLANA (sin tweak de Taproot) de `msg` (32) con la
/// privada `d_be` y `aux` (32). Clave pública = x-only de d·G. Para Nostr
/// (NIP-01) y cualquier firma BIP340 directa. None si la clave no es válida.
pub fn sign_bip340(d_be: &[u8; 32], msg: &[u8; 32], aux: &[u8; 32]) -> Option<[u8; 64]> {
    if !scalar::seckey_valida(d_be) { return None; }
    let d = scalar::de_be32(d_be);
    let p = group::mul_g_be(d_be);
    let (px, py) = group::a_afin(&p)?;
    let d1 = if impar(&py) { scalar::sub_mod(&ZERO, &d) } else { d };
    let d1_be = scalar::a_be32(&d1);
    let px_be = field::a_be32(&px);
    let t_aux = tagged_hash(b"BIP0340/aux", aux);
    let mut tt = [0u8; 32];
    for i in 0..32 { tt[i] = d1_be[i] ^ t_aux[i]; }
    let mut nb = Vec::with_capacity(96);
    nb.extend_from_slice(&tt);
    nb.extend_from_slice(&px_be);
    nb.extend_from_slice(msg);
    let (k0, _) = scalar::reduce_be(&tagged_hash(b"BIP0340/nonce", &nb));
    if scalar::es_cero(&k0) { return None; }
    let r = group::mul_g_be(&scalar::a_be32(&k0));
    let (rx, ry) = group::a_afin(&r)?;
    let k = if impar(&ry) { scalar::sub_mod(&ZERO, &k0) } else { k0 };
    let rx_be = field::a_be32(&rx);
    let mut eb = Vec::with_capacity(96);
    eb.extend_from_slice(&rx_be);
    eb.extend_from_slice(&px_be);
    eb.extend_from_slice(msg);
    let (e, _) = scalar::reduce_be(&tagged_hash(b"BIP0340/challenge", &eb));
    let s = scalar::add_mod(&k, &scalar::mul_mod(&e, &d1));
    let mut sig = [0u8; 64];
    sig[..32].copy_from_slice(&rx_be);
    sig[32..].copy_from_slice(&scalar::a_be32(&s));
    Some(sig)
}

/// Verifica una firma BIP340 `sig` (64) de `msg` (32) por la x-only `px` (32).
pub fn verify_bip340(sig: &[u8; 64], msg: &[u8; 32], px: &[u8; 32]) -> bool {
    let p = match group::lift_x_par(px) {
        Some(p) => p,
        None => return false,
    };
    // r < p (campo) y s < n (orden).
    let r_fe = field::de_be32(&sig[0..32]);
    if field::cmp(&r_fe, &field::FP) >= 0 { return false; }
    let s_fe = field::de_be32(&sig[32..64]);
    if field::cmp(&s_fe, &scalar::N) >= 0 { return false; }
    let mut eb = Vec::with_capacity(96);
    eb.extend_from_slice(&sig[0..32]);
    eb.extend_from_slice(px);
    eb.extend_from_slice(msg);
    let (e, _) = scalar::reduce_be(&tagged_hash(b"BIP0340/challenge", &eb));
    // R = s·G - e·P
    let mut s_be = [0u8; 32];
    s_be.copy_from_slice(&sig[32..64]);
    let sg = group::mul_g_be(&s_be);
    let nege = scalar::sub_mod(&ZERO, &e);
    let ep = group::mul_afin_be(&scalar::a_be32(&nege), &p);
    let big_r = match group::a_afin(&ep) {
        Some((epx, epy)) => group::sumar_afin(&sg, &epx, &epy),
        None => return false, // e·P = infinito
    };
    if big_r.es_infinito() { return false; }
    let (rx, ry) = match group::a_afin(&big_r) {
        Some(v) => v,
        None => return false,
    };
    if impar(&ry) { return false; }
    field::a_be32(&rx) == sig[0..32]
}

#[cfg(test)]
mod tests {
    use super::*;
    fn hx(s: &str) -> [u8; 32] { let mut b = [0u8; 32]; for i in 0..32 { b[i] = u8::from_str_radix(&s[i*2..i*2+2], 16).unwrap(); } b }
    fn hexs(b: &[u8]) -> String { let mut s = String::new(); for x in b { s.push_str(&format!("{x:02x}")); } s }

    #[test]
    fn bip340_vector0() {
        // Vector 0 oficial de BIP340.
        let d = hx("0000000000000000000000000000000000000000000000000000000000000003");
        let msg = hx("0000000000000000000000000000000000000000000000000000000000000000");
        let aux = hx("0000000000000000000000000000000000000000000000000000000000000000");
        let sig = sign_bip340(&d, &msg, &aux).unwrap();
        assert_eq!(hexs(&sig),
            "e907831f80848d1069a5371b402410364bdf1c5f8307b0084c55f1ce2dca821525f66a4a85ea8b71e482a74f382d2ce5ebeee8fdb2172f477df4900d310536c0");
        let px = hx("f9308a019258c31049344f85f89d5229b531c845836f99b08601f113bce036f9");
        assert!(verify_bip340(&sig, &msg, &px));
        // una firma manipulada no verifica
        let mut mala = sig;
        mala[63] ^= 1;
        assert!(!verify_bip340(&mala, &msg, &px));
    }

    #[test]
    fn keypath_contra_libsecp() {
        let d = hx("1111111111111111111111111111111111111111111111111111111111111111");
        let msg = hx("cf80cd8aed482d5d1527d7dc72fceff84e6326592848447d2dc0b0e87dfc9a90");
        let (sig, out) = sign_taproot_keypath(&d, &msg).unwrap();
        assert_eq!(hexs(&out), "2a64b1ee3375f3bb4b367b8cb8384a47f73cf231717f827c6c6fbbf5aecf0c36");
        assert_eq!(hexs(&sig),
            "59c152266272b0ddf3dfdd493aa59e69df9f73581a6b538fb53c16c7bc78b6677250db4fde1b1dc6688b859456fae4f8adc0e7d0f038442a3998b9eb0d96988a");
    }
}
