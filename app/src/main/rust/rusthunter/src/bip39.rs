//! Semilla BIP39, portado de frase_semilla.h. La frase que guarda la app es
//! "palabras[|passphrase][#cuenta]": passphrase es la palabra 25; #cuenta (0..99)
//! la usa la cartera, no la semilla. Sin normalización NFKD (la app limita a ASCII).

use crate::hashes::pbkdf2_sha512;

/// Devuelve la frase sin el sufijo "#cuenta" (si lo tiene y es válido 0..99).
fn sin_cuenta(frase: &[u8]) -> &[u8] {
    if let Some(h) = frase.iter().rposition(|&c| c == b'#') {
        let d = frase.len() - (h + 1);
        if d >= 1 && d <= 2 {
            let mut ok = true;
            let mut c = 0u32;
            for j in 0..d {
                let ch = frase[h + 1 + j];
                if !ch.is_ascii_digit() { ok = false; break; }
                c = c * 10 + (ch - b'0') as u32;
            }
            if ok && c <= 99 { return &frase[..h]; }
        }
    }
    frase
}

fn bip39_semilla(frase: &[u8], pass: &[u8]) -> [u8; 64] {
    let mut salt = b"mnemonic".to_vec();
    salt.extend_from_slice(pass);
    pbkdf2_sha512(frase, &salt, 2048)
}

/// Cuenta (#N, 0..99) de la frase; 0 si no la lleva.
pub fn cuenta(frase: &str) -> u32 {
    let b = frase.as_bytes();
    if let Some(h) = b.iter().rposition(|&c| c == b'#') {
        let d = b.len() - (h + 1);
        if d >= 1 && d <= 2 {
            let mut ok = true;
            let mut c = 0u32;
            for j in 0..d {
                let ch = b[h + 1 + j];
                if !ch.is_ascii_digit() { ok = false; break; }
                c = c * 10 + (ch - b'0') as u32;
            }
            if ok && c <= 99 { return c; }
        }
    }
    0
}

/// Semilla de 64 bytes de la frase que guarda la app (palabras[|passphrase][#cuenta]).
pub fn semilla_de_frase(frase: &str) -> [u8; 64] {
    let b = sin_cuenta(frase.as_bytes());
    match b.iter().position(|&c| c == b'|') {
        Some(i) => bip39_semilla(&b[..i], &b[i + 1..]),
        None => bip39_semilla(b, b""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn hx(s: &str) -> Vec<u8> { crate::sweep::de_hex(s).unwrap() }
    #[test]
    fn vector_bip39_trezor() {
        // mnemonic estándar + passphrase "TREZOR" (vector oficial BIP39).
        let m = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about|TREZOR";
        let esperado = hx("c55257c360c07c72029aebc1b53c05ed0362ada38ead3e3e9efa3708e53495531f09a6987599d18264c1e1c92f2cf141630c7a3c4ab7c81b2f001698e7463b04");
        assert_eq!(&semilla_de_frase(m)[..], &esperado[..]);
        // el sufijo #cuenta no cambia la semilla
        assert_eq!(semilla_de_frase(&format!("{m}#5")), semilla_de_frase(m));
    }
}
