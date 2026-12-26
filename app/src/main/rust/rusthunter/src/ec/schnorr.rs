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

#[cfg(test)]
mod tests {
    use super::*;
    fn hx(s: &str) -> [u8; 32] { let mut b = [0u8; 32]; for i in 0..32 { b[i] = u8::from_str_radix(&s[i*2..i*2+2], 16).unwrap(); } b }
    fn hexs(b: &[u8]) -> String { let mut s = String::new(); for x in b { s.push_str(&format!("{x:02x}")); } s }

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
