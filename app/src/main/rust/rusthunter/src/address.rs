//! Direcciones de Bitcoin, portado de addr_encode.h / wif_direcciones.h.
//! P2PKH y P2SH-P2WPKH en Base58Check; P2WPKH (bech32) y P2TR (bech32m).

use crate::ec::group;
use crate::encoding::base58check_encode;
use crate::hashes::{hash160, sha256};

pub(crate) const CHARSET: &[u8; 32] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";
const GEN: [u32; 5] = [0x3b6a57b2, 0x26508e6d, 0x1ea119fa, 0x3d4233dd, 0x2a1462b3];

pub(crate) fn polymod(values: &[u8]) -> u32 {
    let mut chk = 1u32;
    for &v in values {
        let b = (chk >> 25) as u8;
        chk = ((chk & 0x1ffffff) << 5) ^ (v as u32);
        for i in 0..5 {
            if (b >> i) & 1 == 1 { chk ^= GEN[i]; }
        }
    }
    chk
}

fn hrp_expand(hrp: &str) -> Vec<u8> {
    let mut v = Vec::new();
    for &c in hrp.as_bytes() { v.push(c >> 5); }
    v.push(0);
    for &c in hrp.as_bytes() { v.push(c & 31); }
    v
}

fn convertbits_8_5(data: &[u8]) -> Vec<u8> {
    let mut acc = 0u32;
    let mut bits = 0u32;
    let mut out = Vec::new();
    for &b in data {
        acc = (acc << 8) | b as u32;
        bits += 8;
        while bits >= 5 { bits -= 5; out.push(((acc >> bits) & 31) as u8); }
    }
    if bits > 0 { out.push(((acc << (5 - bits)) & 31) as u8); }
    out
}

/// bech32 (m=false) o bech32m (m=true): hrp || 1 || data || checksum.
fn bech32_encode(hrp: &str, witver: u8, prog: &[u8], m: bool) -> String {
    let mut data = vec![witver];
    data.extend(convertbits_8_5(prog));
    let mut values = hrp_expand(hrp);
    values.extend_from_slice(&data);
    values.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    let cte = if m { 0x2bc830a3 } else { 1 };
    let pm = polymod(&values) ^ cte;
    let mut s = String::with_capacity(hrp.len() + 1 + data.len() + 6);
    s.push_str(hrp);
    s.push('1');
    for &d in &data { s.push(CHARSET[d as usize] as char); }
    for i in 0..6 { s.push(CHARSET[((pm >> (5 * (5 - i))) & 31) as usize] as char); }
    s
}

fn hrp(testnet: bool) -> &'static str { if testnet { "tb" } else { "bc" } }

pub fn p2pkh(h: &[u8; 20], testnet: bool) -> String {
    let mut v = vec![if testnet { 0x6f } else { 0x00 }];
    v.extend_from_slice(h);
    base58check_encode(&v)
}

pub fn p2sh_p2wpkh(h: &[u8; 20], testnet: bool) -> String {
    let mut redeem = vec![0x00, 0x14];
    redeem.extend_from_slice(h);
    let rh = hash160(&redeem);
    let mut v = vec![if testnet { 0xc4 } else { 0x05 }];
    v.extend_from_slice(&rh);
    base58check_encode(&v)
}

pub fn p2wpkh(h: &[u8; 20], testnet: bool) -> String {
    bech32_encode(hrp(testnet), 0, h, false)
}

/// P2TR a partir de la clave x-only DE SALIDA (ya tweakeada).
pub fn p2tr_de_salida(xonly: &[u8; 32], testnet: bool) -> String {
    bech32_encode(hrp(testnet), 1, xonly, true)
}

/// Clave x-only de salida Taproot (BIP341, keypath sin script): output = lift_x_par(interna) + t·G,
/// t = TaggedHash("TapTweak", interna). None si la x interna no es válida.
pub fn taproot_salida_xonly(interna_xonly: &[u8; 32]) -> Option<[u8; 32]> {
    let th = sha256(b"TapTweak");
    let mut m = Vec::with_capacity(96);
    m.extend_from_slice(&th);
    m.extend_from_slice(&th);
    m.extend_from_slice(interna_xonly);
    let tweak = sha256(&m);
    let interna = group::lift_x_par(interna_xonly)?;
    let tg = group::mul_g_be(&tweak);
    let res = match group::a_afin(&tg) {
        Some((tx, ty)) => group::sumar_afin(&interna, &tx, &ty),
        None => interna, // tweak ≡ 0 (imposible en la práctica)
    };
    group::x_only(&res)
}

/// P2TR de una pública comprimida (usa su x como clave interna). None si no es válida.
pub fn p2tr_de_pub(pub33: &[u8; 33], testnet: bool) -> Option<String> {
    let mut x = [0u8; 32];
    x.copy_from_slice(&pub33[1..33]);
    let out = taproot_salida_xonly(&x)?;
    Some(p2tr_de_salida(&out, testnet))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ec::group::{comprimir, mul_g_be, sin_comprimir};
    fn k1() -> [u8; 32] { let mut k = [0u8; 32]; k[31] = 1; k }

    #[test]
    fn direcciones_de_k1() {
        let p = mul_g_be(&k1());
        let comp = comprimir(&p).unwrap();
        let hc = hash160(&comp);
        assert_eq!(p2pkh(&hc, false), "1BgGZ9tcN4rm9KBzDn7KprQz87SZ26SAMH");
        assert_eq!(p2wpkh(&hc, false), "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4");
        assert_eq!(p2sh_p2wpkh(&hc, false), "3JvL6Ymt8MVWiCNHC7oWU6nLeHNJKLZGLN");
        assert_eq!(p2tr_de_pub(&comp, false).unwrap(),
                   "bc1pmfr3p9j00pfxjh0zmgp99y8zftmd3s5pmedqhyptwy6lm87hf5sspknck9");
        // P2PKH sin comprimir (otra dirección)
        let unc = sin_comprimir(&p).unwrap();
        let hu = hash160(&unc);
        assert_eq!(p2pkh(&hu, false), "1EHNa6Q4Jz2uvNExL497mE43ikXhwF6kZm");
    }
}
