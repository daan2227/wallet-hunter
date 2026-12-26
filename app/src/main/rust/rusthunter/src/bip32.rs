//! Derivación HD BIP32, portado de los helpers inline de hunter_jni.cpp
//! (derive_master/derive_child/derive_path) y ruta_bip32.h (parser estricto).

use crate::ec::group::{comprimir, mul_g_be};
use crate::ec::scalar;
use crate::hashes::hmac_sha512;

pub struct Hd { pub key: [u8; 32], pub chain: [u8; 32] }

pub fn master(seed: &[u8; 64]) -> Hd {
    let i = hmac_sha512(b"Bitcoin seed", seed);
    let mut key = [0u8; 32];
    let mut chain = [0u8; 32];
    key.copy_from_slice(&i[..32]);
    chain.copy_from_slice(&i[32..]);
    Hd { key, chain }
}

pub fn derive_child(par: &Hd, idx: u32) -> Hd {
    let mut data = [0u8; 37];
    if idx >= 0x8000_0000 {
        data[0] = 0;
        data[1..33].copy_from_slice(&par.key);
    } else {
        let p = comprimir(&mul_g_be(&par.key)).unwrap_or([0u8; 33]);
        data[..33].copy_from_slice(&p);
    }
    data[33..37].copy_from_slice(&idx.to_be_bytes());
    let i = hmac_sha512(&par.chain, &data);
    let key = scalar::ckd_tweak(&par.key, &i[..32]);
    let mut chain = [0u8; 32];
    chain.copy_from_slice(&i[32..]);
    Hd { key, chain }
}

/// Parser estricto de ruta BIP32 ("m/84'/0'/0'/0/5"). None si no es exactamente válida.
pub fn ruta_parse(p: &str) -> Option<Vec<u32>> {
    let b = p.as_bytes();
    if b.is_empty() || b[0] != b'm' { return None; }
    let mut i = 1;
    let mut out = Vec::new();
    while i < b.len() {
        if b[i] != b'/' { return None; }
        i += 1;
        if i >= b.len() || !b[i].is_ascii_digit() { return None; }
        let mut v: u64 = 0;
        while i < b.len() && b[i].is_ascii_digit() {
            v = v * 10 + (b[i] - b'0') as u64;
            if v >= 0x8000_0000 { return None; }
            i += 1;
        }
        let mut dura = false;
        if i < b.len() && (b[i] == b'\'' || b[i] == b'h' || b[i] == b'H') { dura = true; i += 1; }
        out.push(v as u32 | if dura { 0x8000_0000 } else { 0 });
    }
    Some(out)
}

/// Deriva la clave privada de una ruta desde la semilla. None si la ruta no es válida.
pub fn derive_path(seed: &[u8; 64], path: &str) -> Option<[u8; 32]> {
    let idx = ruta_parse(path)?;
    let mut hd = master(seed);
    for i in idx { hd = derive_child(&hd, i); }
    Some(hd.key)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn hx(s: &str) -> Vec<u8> { crate::sweep::de_hex(s).unwrap() }

    #[test]
    fn vector_bip32_1() {
        // Vector oficial BIP32: seed de 16 bytes 000102...0f (master por HMAC directo,
        // porque derive_path espera semilla de 64 bytes de BIP39).
        let i = hmac_sha512(b"Bitcoin seed", &hx("000102030405060708090a0b0c0d0e0f"));
        let mut hd = Hd { key: [0; 32], chain: [0; 32] };
        hd.key.copy_from_slice(&i[..32]);
        hd.chain.copy_from_slice(&i[32..]);
        assert_eq!(&hd.key[..], &hx("e8f32e723decf4051aefac8e2c93c9c5b214313817cdb01a1494b917c8436b35")[..]);
        for idx in [0x80000000u32, 1, 0x80000002, 2, 1000000000] {
            hd = derive_child(&hd, idx);
        }
        assert_eq!(&hd.key[..], &hx("471b76e389e528d6de6d816857e012c5455051cad6660850e58372a6c3e6e7c8")[..]);
    }

    #[test]
    fn rutas_estrictas() {
        assert_eq!(ruta_parse("m/44'/0'/0'/0/0").unwrap(), vec![0x8000002c, 0x80000000, 0x80000000, 0, 0]);
        assert_eq!(ruta_parse("m/84h/0H/0'/0/5").unwrap(), vec![0x80000054, 0x80000000, 0x80000000, 0, 5]);
        assert_eq!(ruta_parse("m").unwrap(), Vec::<u32>::new());
        assert!(ruta_parse("44'/0'/0'/0/0").is_none());   // sin m
        assert!(ruta_parse("m/0/").is_none());            // barra colgando
        assert!(ruta_parse("m//0").is_none());
        assert!(ruta_parse("m/4294967296").is_none());    // >= 2^31 por nivel
    }

    #[test]
    fn deriveruta_end_to_end() {
        // frase (sin passphrase) + m/44'/0'/0'/0/0 -> privada (oráculo por Python).
        let m = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let seed = crate::bip39::semilla_de_frase(m);
        let k = derive_path(&seed, "m/44'/0'/0'/0/0").unwrap();
        assert_eq!(&k[..], &hx("e284129cc0922579a535bbf4d1a3b25773090d28c909bc0fed73b5e0222cc372")[..]);
    }
}
