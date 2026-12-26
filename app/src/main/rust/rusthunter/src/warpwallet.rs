//! WarpWallet (keybase.io/warp): brainwallet reforzado. Porta warpwallet.h.
//!   s1 = scrypt(frase||0x01, sal||0x01, N=2^18, r=8, p=1, 32)
//!   s2 = PBKDF2-HMAC-SHA256(frase||0x02, sal||0x02, c=2^16, 32)
//!   clave = s1 XOR s2
//! scrypt/pbkdf2 son los estándar RFC 7914 / RFC 8018 (RustCrypto, no OpenSSL).
//! scrypt N=2^18,r=8 usa ~256 MB; si no hay memoria se devuelve None (no aborta).

use scrypt::{scrypt, Params};
use sha2::Sha256;

/// Deriva la clave privada WarpWallet de (frase, sal). None si falta memoria para scrypt.
pub fn clave(frase: &[u8], sal: &[u8]) -> Option<[u8; 32]> {
    // scrypt N=2^18, r=8 necesita 128*r*N = ~256 MB. Preflight para no abortar en móviles con poca RAM.
    let bytes_scrypt: usize = 128 * 8 * (1usize << 18);
    let mut sonda: Vec<u8> = Vec::new();
    if sonda.try_reserve_exact(bytes_scrypt).is_err() {
        return None;
    }
    drop(sonda);

    let mut p1 = frase.to_vec(); p1.push(0x01);
    let mut s1 = sal.to_vec(); s1.push(0x01);
    let mut p2 = frase.to_vec(); p2.push(0x02);
    let mut s2 = sal.to_vec(); s2.push(0x02);

    let params = Params::new(18, 8, 1, 32).ok()?;
    let mut a = [0u8; 32];
    scrypt(&p1, &s1, &params, &mut a).ok()?;

    let mut b = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<Sha256>(&p2, &s2, 1 << 16, &mut b);

    let mut out = [0u8; 32];
    for i in 0..32 { out[i] = a[i] ^ b[i]; }

    // limpiar material intermedio
    a.fill(0); b.fill(0);
    p1.fill(0); s1.fill(0); p2.fill(0); s2.fill(0);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn hx(s: &str) -> Vec<u8> { crate::sweep::de_hex(s).unwrap() }
    // Autoridad: scrypt/pbkdf2 nativos de Node v22 (RFC 7914 / RFC 8018), XOR. frase, sal, hex.
    const V: &[(&str, &str, &str)] = &[
        ("testpassword", "testsalt", "41659e61d31d6e0f09c21c550e959360154f95c15182d81530a9cb517734ca3d"),
        ("ER8FT+HFjk0", "7DpniYifN6c", "6f2552e159f2a1e1e26c2262da459818fd56c81c363fcc70b94c423def42e59f"),
        ("correct horse battery staple", "", "c90807930d5d909c37fea68600aff8f0cc284ff4ad006414711040e228599d46"),
        ("", "", "9d3e1dd8abeab7a4c13798f3d455990f594c60f8a0d1933a43767954dd62e25c"),
    ];
    #[test]
    fn contra_node() {
        for &(frase, sal, hex) in V {
            let esperado = hx(hex);
            let got = clave(frase.as_bytes(), sal.as_bytes()).expect("scrypt ok");
            assert_eq!(&got[..], &esperado[..], "frase={frase:?} sal={sal:?}");
        }
    }
    #[test]
    fn sal_cambia_la_clave() {
        let x = clave(b"pass", b"a").unwrap();
        let y = clave(b"pass", b"b").unwrap();
        assert_ne!(x, y);
    }
}
