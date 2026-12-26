//! Milk Sad (RNG roto de bx: MT19937 sembrado por tiempo), Trust Wallet 2022
//! (MT19937, byte bajo) y Trust iOS 2018 / CVE-2024-23660 (MINSTD_RAND0 sembrado
//! por la hora). Porta milksad.h. Reutiliza el núcleo MT19937 ya validado de phpmt.
//!   modo 0 = byte alto (mt()>>24, como bx)     modo 1 = byte bajo (mt()&0xFF, Trust)
//!   iOS var 0 = r % 0xFF  (variante A)          var 1 = r & 0xFF  (variante B)

use crate::weak::phpmt::{Mt, MT19937};

#[inline]
fn byte_de(w: u32, modo: i32) -> u8 {
    if modo == 1 { w as u8 } else { (w >> 24) as u8 }
}

/// Entropía de referencia (reload completo del MT). Sólo la usan los tests de paridad.
#[allow(dead_code)]
pub fn entropia(sem: u32, out: &mut [u8], modo: i32) {
    let mut g = Mt::nuevo();
    g.sembrar(sem, MT19937);
    for b in out.iter_mut() { *b = byte_de(g.next(), modo); }
}

/// Entropía por el camino rápido (sólo retuerce las palabras consumidas; una por byte).
pub fn entropia_rapida(sem: u32, out: &mut [u8], modo: i32) {
    let mut g = Mt::nuevo();
    g.sembrar_parcial(sem, MT19937, out.len());
    for b in out.iter_mut() { *b = byte_de(g.next(), modo); }
}

/// MINSTD_RAND0 (Park–Miller, 16807 / 2^31-1). Igual que milksad.h: seed(0) se queda en 0
/// (difiere a propósito de std::minstd_rand0, que lo llevaría a 1).
pub struct Minstd { s: u32 }
impl Minstd {
    pub fn seed(x: u32) -> Minstd { Minstd { s: x } }
    #[inline]
    pub fn next(&mut self) -> u32 {
        self.s = ((self.s as u64 * 16807) % 2147483647) as u32;
        self.s
    }
}

pub fn entropia_ios(t: u32, out: &mut [u8], var: i32) {
    let mut g = Minstd::seed(t);
    for b in out.iter_mut() {
        let r = g.next();
        *b = if var == 1 { r as u8 } else { (r % 0xFF) as u8 };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn hx(s: &str) -> Vec<u8> { crate::sweep::de_hex(s).unwrap() }

    #[test]
    fn milksad_seed0_ancla() {
        // Ancla publicada (milk sad): seed 0, 16 bytes.
        let esperado = hx("8c97b7d89adb8bd86c9fa562704ce40e");
        let mut got = [0u8; 16];
        entropia(0, &mut got, 0);
        assert_eq!(&got[..], &esperado[..]);
    }
    #[test]
    fn modos_difieren_y_rapida_igual() {
        for sem in [0u32, 1, 2, 255, 256, 424242, 123456789, 0xFFFFFFFF, 0x80000000, 1700000000] {
            for modo in [0, 1] {
                for n in [16usize, 24, 32] {
                    let mut a = vec![0u8; n];
                    let mut b = vec![0u8; n];
                    entropia(sem, &mut a, modo);
                    entropia_rapida(sem, &mut b, modo);
                    assert_eq!(a, b, "rapida!=ref sem={sem} modo={modo} n={n}");
                }
            }
        }
        let mut a = [0u8; 16];
        let mut b = [0u8; 16];
        entropia(2022, &mut a, 0);
        entropia(2022, &mut b, 1);
        assert_ne!(a, b);
    }
    #[test]
    fn minstd_park_miller() {
        // Secuencia clásica de MINSTD con semilla 1: 16807, 282475249, 1622650073.
        let mut g = Minstd::seed(1);
        assert_eq!(g.next(), 16807);
        assert_eq!(g.next(), 282475249);
        assert_eq!(g.next(), 1622650073);
        // seed 0 se queda en 0 → entropía todo-ceros en ambas variantes (ancla milksad test_keys).
        let mut z = [0u8; 16];
        entropia_ios(0, &mut z, 0); assert_eq!(z, [0u8; 16]);
        entropia_ios(0, &mut z, 1); assert_eq!(z, [0u8; 16]);
        // las variantes A (%0xFF) y B (&0xFF) difieren para una hora real
        let mut a = [0u8; 16];
        let mut b = [0u8; 16];
        entropia_ios(1546300800, &mut a, 0);
        entropia_ios(1546300800, &mut b, 1);
        assert_ne!(a, b);
    }
}
