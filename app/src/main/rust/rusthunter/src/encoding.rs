//! Base58 / Base58Check y WIF, portado de addr_encode.h / wif_direcciones.h.
use crate::hashes::sha256d;

const B58: &[u8; 58] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";

pub fn base58_encode(data: &[u8]) -> String {
    let mut digits: Vec<u8> = vec![0];
    for &byte in data {
        let mut carry = byte as u32;
        for d in digits.iter_mut() {
            carry += (*d as u32) << 8;
            *d = (carry % 58) as u8;
            carry /= 58;
        }
        while carry > 0 { digits.push((carry % 58) as u8); carry /= 58; }
    }
    let mut s = String::new();
    for &b in data { if b == 0 { s.push('1'); } else { break; } }
    for &d in digits.iter().rev() { s.push(B58[d as usize] as char); }
    s
}

/// payload || primeros 4 bytes de SHA256d(payload), en Base58.
pub fn base58check_encode(payload: &[u8]) -> String {
    let ck = sha256d(payload);
    let mut v = payload.to_vec();
    v.extend_from_slice(&ck[..4]);
    base58_encode(&v)
}

pub fn base58_decode(s: &str) -> Option<Vec<u8>> {
    let mut bytes: Vec<u8> = vec![0];
    for ch in s.bytes() {
        let val = B58.iter().position(|&c| c == ch)? as u32;
        let mut carry = val;
        for b in bytes.iter_mut() {
            carry += (*b as u32) * 58;
            *b = (carry & 0xff) as u8;
            carry >>= 8;
        }
        while carry > 0 { bytes.push((carry & 0xff) as u8); carry >>= 8; }
    }
    let mut n_zeros = 0;
    for ch in s.bytes() { if ch == b'1' { n_zeros += 1; } else { break; } }
    let mut result = vec![0u8; n_zeros];
    result.extend(bytes.iter().rev());
    Some(result)
}

/// Decodifica Base58Check y valida el checksum; devuelve el payload sin los 4 bytes.
pub fn base58check_decode(s: &str) -> Option<Vec<u8>> {
    let raw = base58_decode(s)?;
    if raw.len() < 5 { return None; }
    let (payload, ck) = raw.split_at(raw.len() - 4);
    if &sha256d(payload)[..4] != ck { return None; }
    Some(payload.to_vec())
}

/// WIF de una privada: 0x80|clave|[0x01 si comprimida], Base58Check. testnet → 0xEF.
pub fn wif_encode(key: &[u8; 32], comprimida: bool, testnet: bool) -> String {
    let mut v = Vec::with_capacity(34);
    v.push(if testnet { 0xEF } else { 0x80 });
    v.extend_from_slice(key);
    if comprimida { v.push(0x01); }
    base58check_encode(&v)
}

/// Decodifica un WIF validándolo entero. Devuelve (clave, comprimida). None si no vale.
pub fn wif_decode(wif: &str, testnet: bool) -> Option<([u8; 32], bool)> {
    let p = base58check_decode(wif)?;
    if p.len() != 33 && p.len() != 34 { return None; }
    if p[0] != (if testnet { 0xEF } else { 0x80 }) { return None; }
    let comprimida = p.len() == 34;
    if comprimida && p[33] != 0x01 { return None; }
    let mut k = [0u8; 32];
    k.copy_from_slice(&p[1..33]);
    Some((k, comprimida))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn k1() -> [u8; 32] { let mut k = [0u8; 32]; k[31] = 1; k }
    #[test]
    fn wif_privada_1() {
        // Vectores canónicos de la privada = 1 (mainnet).
        assert_eq!(wif_encode(&k1(), true, false), "KwDiBf89QgGbjEhKnhXJuH7LrciVrZi3qYjgd9M7rFU73sVHnoWn");
        assert_eq!(wif_encode(&k1(), false, false), "5HpHagT65TZzG1PH3CSu63k8DbpvD8s5ip4nEB3kEsreAnchuDf");
        // round-trip
        let (k, c) = wif_decode("KwDiBf89QgGbjEhKnhXJuH7LrciVrZi3qYjgd9M7rFU73sVHnoWn", false).unwrap();
        assert_eq!(k, k1()); assert!(c);
        let (k2, c2) = wif_decode("5HpHagT65TZzG1PH3CSu63k8DbpvD8s5ip4nEB3kEsreAnchuDf", false).unwrap();
        assert_eq!(k2, k1()); assert!(!c2);
        // checksum corrupto -> None
        assert!(wif_decode("KwDiBf89QgGbjEhKnhXJuH7LrciVrZi3qYjgd9M7rFU73sVHnoWm", false).is_none());
    }
    #[test]
    fn base58check_roundtrip() {
        // P2PKH de k=1: versión 0x00 + hash160.
        let h = crate::hashes::hash160(&crate::sweep::de_hex("0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798").unwrap());
        let mut payload = vec![0u8]; payload.extend_from_slice(&h);
        let addr = base58check_encode(&payload);
        assert_eq!(addr, "1BgGZ9tcN4rm9KBzDn7KprQz87SZ26SAMH");
        assert_eq!(base58check_decode(&addr).unwrap(), payload);
    }
}
