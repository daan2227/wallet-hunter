//! Hashes estándar (RustCrypto): SHA-256, doble SHA-256 y HASH160.
use ripemd::Ripemd160;
use sha2::{Digest, Sha256};

pub fn sha256(d: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(d);
    h.finalize().into()
}

/// SHA256(SHA256(d)), usado en el checksum de Base58Check y en txids.
pub fn sha256d(d: &[u8]) -> [u8; 32] {
    sha256(&sha256(d))
}

/// HASH160 = RIPEMD160(SHA256(d)).
#[allow(dead_code)] // se usa al migrar direcciones (bloque siguiente)
pub fn hash160(d: &[u8]) -> [u8; 20] {
    let s = sha256(d);
    let mut h = Ripemd160::new();
    h.update(s);
    h.finalize().into()
}

use hmac::{Hmac, Mac};
use sha2::Sha512;

/// Tagged hash de BIP340: SHA256( SHA256(tag) || SHA256(tag) || data ).
pub fn tagged_hash(tag: &[u8], data: &[u8]) -> [u8; 32] {
    let th = sha256(tag);
    let mut m = Vec::with_capacity(64 + data.len());
    m.extend_from_slice(&th);
    m.extend_from_slice(&th);
    m.extend_from_slice(data);
    sha256(&m)
}

/// HMAC-SHA256 (RFC6979).
pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut m = <Hmac<Sha256>>::new_from_slice(key).expect("hmac key");
    m.update(msg);
    m.finalize().into_bytes().into()
}

/// HMAC-SHA512 (BIP32).
pub fn hmac_sha512(key: &[u8], msg: &[u8]) -> [u8; 64] {
    let mut m = <Hmac<Sha512>>::new_from_slice(key).expect("hmac key");
    m.update(msg);
    m.finalize().into_bytes().into()
}

/// PBKDF2-HMAC-SHA512, 64 bytes (BIP39).
pub fn pbkdf2_sha512(pw: &[u8], salt: &[u8], rounds: u32) -> [u8; 64] {
    let mut out = [0u8; 64];
    pbkdf2::pbkdf2_hmac::<Sha512>(pw, salt, rounds, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    fn hx(s: &str) -> Vec<u8> { crate::sweep::de_hex(s).unwrap() }
    #[test]
    fn vectores() {
        // SHA256("abc")
        assert_eq!(&sha256(b"abc")[..], &hx("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")[..]);
        // SHA256d("") = SHA256(SHA256(""))
        assert_eq!(&sha256d(b"")[..], &hx("5df6e0e2761359d30a8275058e299fcc0381534545f55cf43e41983f5d4c9456")[..]);
        // HASH160 de la pública comprimida de k=1 (dirección 1BgGZ9tcN4rm9KBzDn7KprQz87SZ26SAMH)
        let pub1 = hx("0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798");
        assert_eq!(&hash160(&pub1)[..], &hx("751e76e8199196d454941c45d1b3a323f1433bd6")[..]);
    }
}
