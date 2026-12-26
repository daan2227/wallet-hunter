//! Cabeceras de bloque (cabecera_btc.h): hash, proof of work y encadenado.
//! Los hashes se guardan en orden interno; el orden "de mostrar" es el inverso.

use super::R;
use crate::hashes::sha256d;

#[derive(Clone, Copy)]
pub struct Cabecera {
    pub version: i32,
    pub prev: [u8; 32],
    pub raiz: [u8; 32],
    pub tiempo: u32,
    pub bits: u32,
    pub nonce: u32,
}

/// Doble SHA-256 (orden interno).
#[inline]
pub fn dsha(p: &[u8]) -> [u8; 32] {
    sha256d(p)
}

pub fn parsear_cabecera(p: &[u8]) -> R<Cabecera> {
    if p.len() < 80 {
        return Err("cabecera corta".into());
    }
    let u32a = |o: usize| u32::from_le_bytes([p[o], p[o + 1], p[o + 2], p[o + 3]]);
    let mut prev = [0u8; 32];
    let mut raiz = [0u8; 32];
    prev.copy_from_slice(&p[4..36]);
    raiz.copy_from_slice(&p[36..68]);
    Ok(Cabecera {
        version: u32a(0) as i32,
        prev,
        raiz,
        tiempo: u32a(68),
        bits: u32a(72),
        nonce: u32a(76),
    })
}

/// Hash de la cabecera (orden interno).
#[inline]
pub fn hash_cabecera(p: &[u8]) -> [u8; 32] {
    dsha(&p[..80])
}

/// Objetivo (256 bits, big-endian) de un campo nBits. None si el formato no vale
/// (negativo o desbordado).
pub fn bits_a_objetivo(bits: u32) -> Option<[u8; 32]> {
    let exp = bits >> 24;
    let mant = bits & 0x007f_ffff;
    if (bits & 0x0080_0000) != 0 && mant != 0 {
        return None;
    }
    if exp > 32 {
        return None;
    }
    let mut t = [0u8; 32];
    if exp <= 3 {
        let m = mant >> (8 * (3 - exp));
        t[31] = m as u8;
        t[30] = (m >> 8) as u8;
        t[29] = (m >> 16) as u8;
    } else {
        let pos = 32 - exp as usize;
        t[pos] = (mant >> 16) as u8;
        t[pos + 1] = (mant >> 8) as u8;
        t[pos + 2] = mant as u8;
    }
    Some(t)
}

/// Prueba de trabajo: el hash (big-endian "de mostrar") no puede pasar el objetivo.
pub fn prueba_de_trabajo(cab80: &[u8], hash_ya: Option<&[u8; 32]>) -> bool {
    let c = match parsear_cabecera(cab80) {
        Ok(c) => c,
        Err(_) => return false,
    };
    let t = match bits_a_objetivo(c.bits) {
        Some(t) => t,
        None => return false,
    };
    let h = match hash_ya {
        Some(h) => *h,
        None => hash_cabecera(cab80),
    };
    let mut mostrar = [0u8; 32];
    for i in 0..32 {
        mostrar[i] = h[31 - i];
    }
    mostrar <= t
}

/// Cabecera de filtro (BIP157): dsha(hash_del_filtro || cabecera_anterior).
pub fn cabecera_de_filtro(filtro: &[u8], prev: &[u8; 32]) -> [u8; 32] {
    let fh = dsha(filtro);
    let mut buf = [0u8; 64];
    buf[..32].copy_from_slice(&fh);
    buf[32..].copy_from_slice(prev);
    dsha(&buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn hx(s: &str) -> Vec<u8> {
        crate::sweep::de_hex(s).unwrap()
    }

    fn genesis_header() -> Vec<u8> {
        hx(concat!(
            "01000000",
            "0000000000000000000000000000000000000000000000000000000000000000",
            "3ba3edfd7a7b12b27ac72c3e67768f617fc81bc3888a51323a9fb8aa4b1e5e4a",
            "29ab5f49",
            "ffff001d",
            "1dac2b7c"
        ))
    }

    #[test]
    fn hash_y_pow_genesis() {
        let g = genesis_header();
        // El hash en orden interno = hash mostrado al revés.
        let mut d = hash_cabecera(&g);
        d.reverse();
        assert_eq!(
            d.to_vec(),
            hx("000000000019d6689c085ae165831e934ff763ae46a2a6c172b3f1b60a8ce26f")
        );
        assert!(prueba_de_trabajo(&g, None));
        // Un nonce roto rompe la PoW.
        let mut malo = g.clone();
        malo[76] ^= 1;
        assert!(!prueba_de_trabajo(&malo, None));
    }

    #[test]
    fn objetivo_de_bits() {
        let t = bits_a_objetivo(0x1d00ffff).unwrap();
        let mut esp = [0u8; 32];
        esp[4] = 0xff;
        esp[5] = 0xff;
        assert_eq!(t, esp);
        // Formato negativo: inválido.
        assert!(bits_a_objetivo(0x01803456).is_none());
        // Exponente desbordado.
        assert!(bits_a_objetivo(0x2100ffff).is_none());
    }

    #[test]
    fn parseo_campos() {
        let g = genesis_header();
        let c = parsear_cabecera(&g).unwrap();
        assert_eq!(c.version, 1);
        assert_eq!(c.bits, 0x1d00ffff);
        assert_eq!(c.tiempo, 1231006505);
        assert_eq!(c.nonce, 2083236893);
        assert_eq!(c.prev, [0u8; 32]);
    }
}
