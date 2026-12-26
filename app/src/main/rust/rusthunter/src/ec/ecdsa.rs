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

/// x = r + n como entero de 256 bits; Some(bytes BE) si es un elemento de campo
/// válido (< p), None si no (recid inválido).
fn r_mas_n(r_be: &[u8; 32]) -> Option<[u8; 32]> {
    let r = scalar::de_be32(r_be);
    let mut s = [0u64; 4];
    let mut carry: u128 = 0;
    for i in 0..4 {
        let t = r[i] as u128 + scalar::N[i] as u128 + carry;
        s[i] = t as u64;
        carry = t >> 64;
    }
    if carry != 0 || field::cmp(&s, &field::FP) >= 0 { return None; }
    Some(scalar::a_be32(&s))
}

/// Recupera la clave pública de una firma (r, s, recid) sobre z.
/// Q = r⁻¹·(s·R − z·G), con R el punto de abscisa r (+n si recid&2) y paridad recid&1.
pub fn recover(r_be: &[u8; 32], s_be: &[u8; 32], recid: u8, z_be: &[u8; 32]) -> Option<group::Jp> {
    if !scalar::seckey_valida(r_be) || !scalar::seckey_valida(s_be) { return None; }
    let rx_be = if recid & 2 != 0 { r_mas_n(r_be)? } else { *r_be };
    let mut p33 = [0u8; 33];
    p33[0] = 0x02 | (recid & 1);
    p33[1..].copy_from_slice(&rx_be);
    let rp = group::descomprimir(&p33)?;
    let rinv = scalar::inv_mod(&scalar::de_be32(r_be))?;
    let (z, _) = scalar::reduce_be(z_be);
    let u1 = scalar::mul_mod(&scalar::sub_mod(&field::ZERO, &z), &rinv);   // −z·r⁻¹
    let u2 = scalar::mul_mod(&scalar::de_be32(s_be), &rinv);               //  s·r⁻¹
    let a = group::mul_g_be(&scalar::a_be32(&u1));
    let b = group::mul_afin_be(&scalar::a_be32(&u2), &rp);
    let q = match group::a_afin(&b) {
        Some((bx, by)) => group::sumar_afin(&a, &bx, &by),
        None => a,
    };
    if q.es_infinito() { None } else { Some(q) }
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

/// Parsea un entero DER estricto desde `d[pos..]`: 0x02, longitud corta, sin
/// ceros de relleno indebidos ni byte de signo negativo, 1..=33 bytes y el de
/// 33 sólo con 0x00 inicial. Devuelve (valor big-endian a 32, nueva posición).
fn der_leer_int(d: &[u8], pos: usize) -> Option<([u8; 32], usize)> {
    if pos + 2 > d.len() || d[pos] != 0x02 {
        return None;
    }
    let len = d[pos + 1] as usize;
    if len == 0 || len > 33 || pos + 2 + len > d.len() {
        return None;
    }
    let v = &d[pos + 2..pos + 2 + len];
    if v[0] & 0x80 != 0 {
        return None; // negativo: no permitido
    }
    if v[0] == 0x00 && len > 1 && v[1] & 0x80 == 0 {
        return None; // relleno de cero indebido
    }
    // quita el posible 0x00 de signo y alinea a la derecha en 32 bytes.
    let mut vv = v;
    if vv[0] == 0x00 && vv.len() > 1 {
        vv = &vv[1..];
    }
    if vv.len() > 32 {
        return None;
    }
    let mut out = [0u8; 32];
    out[32 - vv.len()..].copy_from_slice(vv);
    Some((out, pos + 2 + len))
}

/// Parsea una firma DER ESTRICTA (como secp256k1_ecdsa_signature_parse_der):
/// 0x30, longitud corta que cuadra con el total, y dos enteros DER. Devuelve
/// (r_be, s_be) sin reducir. None si el formato no es estricto.
pub fn parse_der(der_bytes: &[u8]) -> Option<([u8; 32], [u8; 32])> {
    if der_bytes.len() < 2 || der_bytes[0] != 0x30 {
        return None;
    }
    let total = der_bytes[1] as usize;
    if total + 2 != der_bytes.len() {
        return None; // longitud larga o sobrante: no estricto
    }
    let (r, p1) = der_leer_int(der_bytes, 2)?;
    let (s, p2) = der_leer_int(der_bytes, p1)?;
    if p2 != der_bytes.len() {
        return None;
    }
    Some((r, s))
}

/// Verifica ECDSA de `z` (32) por la pública `p` con la firma (r,s) en bytes
/// big-endian. Exige, como secp256k1_ecdsa_verify: 0 < r,s < n y S baja
/// (s <= n/2). Devuelve false si algo no cuadra.
pub fn verify(r_be: &[u8; 32], s_be: &[u8; 32], p: &group::Jp, z_be: &[u8; 32]) -> bool {
    let r = field::de_be32(r_be);
    let s = field::de_be32(s_be);
    if scalar::es_cero(&r) || scalar::es_cero(&s) {
        return false;
    }
    if field::cmp(&r, &scalar::N) >= 0 || field::cmp(&s, &scalar::N) >= 0 {
        return false;
    }
    if scalar::es_alto(&s) {
        return false; // S alta: rechazada
    }
    let w = match scalar::inv_mod(&s) {
        Some(w) => w,
        None => return false,
    };
    let (z, _) = scalar::reduce_be(z_be);
    let u1 = scalar::mul_mod(&z, &w);
    let u2 = scalar::mul_mod(&r, &w);
    // R = u1·G + u2·P
    let u1g = group::mul_g_be(&scalar::a_be32(&u1));
    let u2p = group::mul_afin_be(&scalar::a_be32(&u2), p);
    let big_r = match group::a_afin(&u2p) {
        Some((x, y)) => group::sumar_afin(&u1g, &x, &y),
        None => return false,
    };
    if big_r.es_infinito() {
        return false;
    }
    let (rx, _) = match group::a_afin(&big_r) {
        Some(v) => v,
        None => return false,
    };
    // r == x(R) mod n
    let (rxn, _) = scalar::reduce_be(&field::a_be32(&rx));
    rxn == r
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

    #[test]
    fn recupera_pubkey() {
        // de la firma recuperable de priv=0x11..11 debe salir su pública.
        let r = hx("b7efb2f8ff1f963c37e5a9807e4ff13b3bd599e56ae88d55d0e5d22f5bdf185c");
        let s = hx("547eef8b7596cb38b7fdf31df4d25d0049aaa8370ad0d12aa3f3e12a879f1c4c");
        let z = hx("cf80cd8aed482d5d1527d7dc72fceff84e6326592848447d2dc0b0e87dfc9a90");
        let q = recover(&r, &s, 1, &z).unwrap();
        assert_eq!(hexs(&group::comprimir(&q).unwrap()),
            "034f355bdcb7cc0af728ef3cceb9615d90684bb5b2ca5f859ab0f0b704075871aa");
        // recid equivocado -> otra pública (no la correcta)
        let q0 = recover(&r, &s, 0, &z).unwrap();
        assert_ne!(hexs(&group::comprimir(&q0).unwrap()),
            "034f355bdcb7cc0af728ef3cceb9615d90684bb5b2ca5f859ab0f0b704075871aa");
    }
}
