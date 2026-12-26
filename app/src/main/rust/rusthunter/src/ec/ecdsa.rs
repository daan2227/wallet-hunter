//! Firma ECDSA sobre secp256k1 con nonce RFC6979 IDÉNTICO al de libsecp256k1
//! (semilla CRUDA seckey||msg, sin bits2octets), low-S y serialización DER.
//! Replica secp256k1_ecdsa_sign para que las firmas de PSBT sean bit-exactas.

use super::{field, group, scalar};
use super::field::Fe;
use crate::hashes::hmac_sha256;

// ── HMAC-DRBG de RFC6979 tal como lo implementa libsecp256k1 ──────────────────
struct Drbg { k: [u8; 32], v: [u8; 32], retry: bool }

impl Drbg {
    fn init(seed: &[u8]) -> Drbg {
        let mut v = [0x01u8; 32];
        let mut k = [0x00u8; 32];
        let mut m = Vec::with_capacity(33 + seed.len());
        m.extend_from_slice(&v); m.push(0x00); m.extend_from_slice(seed);
        k = hmac_sha256(&k, &m); v = hmac_sha256(&k, &v);
        let mut m = Vec::with_capacity(33 + seed.len());
        m.extend_from_slice(&v); m.push(0x01); m.extend_from_slice(seed);
        k = hmac_sha256(&k, &m); v = hmac_sha256(&k, &v);
        Drbg { k, v, retry: false }
    }
    fn generate(&mut self) -> [u8; 32] {
        if self.retry {
            let mut m = Vec::with_capacity(33);
            m.extend_from_slice(&self.v); m.push(0x00);
            self.k = hmac_sha256(&self.k, &m);
            self.v = hmac_sha256(&self.k, &self.v);
        }
        self.v = hmac_sha256(&self.k, &self.v);
        self.retry = true;
        self.v
    }
}

/// Firma (r, s, recid) de z con la privada, determinista y low-S. None si la
/// privada no es válida.
pub fn sign(priv_be: &[u8; 32], z_be: &[u8; 32]) -> Option<(Fe, Fe, u8)> {
    if !scalar::seckey_valida(priv_be) { return None; }
    let d = scalar::de_be32(priv_be);
    let (z, _) = scalar::reduce_be(z_be);
    let mut seed = [0u8; 64];
    seed[..32].copy_from_slice(priv_be);
    seed[32..].copy_from_slice(z_be);
    let mut drbg = Drbg::init(&seed);
    loop {
        let kb = drbg.generate();
        if !scalar::seckey_valida(&kb) { continue; }   // k ∈ [1, n)
        let k = scalar::de_be32(&kb);
        let rp = group::mul_g_be(&kb);
        let (rx, ry) = match group::a_afin(&rp) { Some(v) => v, None => continue };
        let (r, overflow) = scalar::reduce_be(&field::a_be32(&rx));
        if scalar::es_cero(&r) { continue; }
        let mut recid = ((field::a_be32(&ry)[31] & 1) as u8) | ((overflow as u8) << 1);
        let kinv = match scalar::inv_mod(&k) { Some(v) => v, None => continue };
        let s = scalar::mul_mod(&kinv, &scalar::add_mod(&z, &scalar::mul_mod(&r, &d)));
        if scalar::es_cero(&s) { continue; }
        let s = if scalar::es_alto(&s) {
            recid ^= 1;
            scalar::sub_mod(&field::ZERO, &s)   // n - s
        } else { s };
        return Some((r, s, recid));
    }
}

fn der_int(be: &[u8; 32], out: &mut Vec<u8>) {
    let mut i = 0;
    while i < 31 && be[i] == 0 { i += 1; }
    out.push(0x02);
    let len = 32 - i + if be[i] & 0x80 != 0 { 1 } else { 0 };
    out.push(len as u8);
    if be[i] & 0x80 != 0 { out.push(0x00); }
    out.extend_from_slice(&be[i..]);
}

/// Firma DER (como secp256k1_ecdsa_signature_serialize_der).
pub fn der(r: &Fe, s: &Fe) -> Vec<u8> {
    let mut body = Vec::with_capacity(72);
    der_int(&scalar::a_be32(r), &mut body);
    der_int(&scalar::a_be32(s), &mut body);
    let mut out = Vec::with_capacity(body.len() + 2);
    out.push(0x30);
    out.push(body.len() as u8);
    out.extend_from_slice(&body);
    out
}

/// Firma compacta r||s (64 bytes).
pub fn compacta(r: &Fe, s: &Fe) -> [u8; 64] {
    let mut out = [0u8; 64];
    out[..32].copy_from_slice(&scalar::a_be32(r));
    out[32..].copy_from_slice(&scalar::a_be32(s));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    fn hx(s: &str) -> [u8; 32] { let mut b = [0u8; 32]; for i in 0..32 { b[i] = u8::from_str_radix(&s[i*2..i*2+2], 16).unwrap(); } b }
    fn hexs(b: &[u8]) -> String { let mut s = String::new(); for x in b { s.push_str(&format!("{x:02x}")); } s }

    #[test]
    fn firma_contra_libsecp() {
        // Oráculos generados con la propia libsecp256k1 del proyecto (arnés host).
        let p = hx("1111111111111111111111111111111111111111111111111111111111111111");
        let z = hx("cf80cd8aed482d5d1527d7dc72fceff84e6326592848447d2dc0b0e87dfc9a90");
        let (r, s, recid) = sign(&p, &z).unwrap();
        assert_eq!(hexs(&compacta(&r, &s)),
            "b7efb2f8ff1f963c37e5a9807e4ff13b3bd599e56ae88d55d0e5d22f5bdf185c547eef8b7596cb38b7fdf31df4d25d0049aaa8370ad0d12aa3f3e12a879f1c4c");
        assert_eq!(hexs(&der(&r, &s)),
            "3045022100b7efb2f8ff1f963c37e5a9807e4ff13b3bd599e56ae88d55d0e5d22f5bdf185c0220547eef8b7596cb38b7fdf31df4d25d0049aaa8370ad0d12aa3f3e12a879f1c4c");
        assert_eq!(recid, 1);

        let p2 = hx("abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789");
        let z2 = hx("0000000000000000000000000000000000000000000000000000000000000001");
        let (r2, s2, _) = sign(&p2, &z2).unwrap();
        assert_eq!(hexs(&der(&r2, &s2)),
            "3045022100fcb306f6def9179cb52f6031be8337088e4df8999201f4f5ae3847ac7f8d20fd02207e6394ecdcc35e9996d585d46728cb59ccb2b7a90004437ad6856df0b21748f2");
    }
}
