//! Entropía degenerada: repetida (0), secuencial (1), entero little-endian (2) y
//! big-endian (3). Porta entropia_debil.h.

pub fn entropia(sem: u64, out: &mut [u8], modo: i32) {
    let n = out.len();
    match modo {
        0 => for k in 0..n { out[k] = (sem & 0xFF) as u8; },
        1 => for k in 0..n { out[k] = ((sem + k as u64) & 0xFF) as u8; },
        2 => for k in 0..n { let sh = 8 * k; out[k] = if sh < 64 { ((sem >> sh) & 0xFF) as u8 } else { 0 }; },
        3 => for k in 0..n { let sh = 8 * (n - 1 - k); out[k] = if sh < 64 { ((sem >> sh) & 0xFF) as u8 } else { 0 }; },
        _ => for b in out.iter_mut() { *b = 0; },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn modelos() {
        let mut b = [0u8; 16];
        entropia(0, &mut b, 0); assert_eq!(b, [0u8; 16]); // todo ceros
        entropia(0xAB, &mut b, 0); assert!(b.iter().all(|&x| x == 0xAB));
        entropia(0, &mut b, 1); assert_eq!(&b[..4], &[0, 1, 2, 3]);   // secuencial
        let mut c = [0u8; 8];
        entropia(0x0102030405060708, &mut c, 2); assert_eq!(c, [8, 7, 6, 5, 4, 3, 2, 1]); // LE
        entropia(0x0102030405060708, &mut c, 3); assert_eq!(c, [1, 2, 3, 4, 5, 6, 7, 8]); // BE
    }
}
