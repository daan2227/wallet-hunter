//! Escalares mod n (orden del grupo de secp256k1). De momento: validación de
//! clave privada y E/S big-endian. La aritmética mod n (suma/mult para BIP32)
//! se añadirá cuando se migre la derivación HD.

use super::field::Fe;

/// Orden del grupo n, en limbs u64 little-endian.
pub const N: Fe = [
    0xBFD25E8CD0364141, 0xBAAEDCE6AF48A03B, 0xFFFFFFFFFFFFFFFE, 0xFFFFFFFFFFFFFFFF,
];

#[inline]
fn cmp(a: &Fe, b: &Fe) -> i32 {
    for i in (0..4).rev() {
        if a[i] > b[i] { return 1; }
        if a[i] < b[i] { return -1; }
    }
    0
}

/// Parsea 32 bytes big-endian a limbs u64 LE.
pub fn de_be32(b: &[u8]) -> Fe {
    let mut r = [0u64; 4];
    for i in 0..4 {
        let mut w = 0u64;
        for j in 0..8 { w = (w << 8) | b[i * 8 + j] as u64; }
        r[3 - i] = w;
    }
    r
}

/// Clave privada válida de secp256k1: 1 <= k < n (equivale a secp256k1_ec_seckey_verify).
pub fn seckey_valida(k_be: &[u8; 32]) -> bool {
    let k = de_be32(k_be);
    !(k[0] | k[1] | k[2] | k[3] == 0) && cmp(&k, &N) < 0
}

fn a_be32(a: &Fe) -> [u8; 32] {
    let mut b = [0u8; 32];
    for i in 0..4 { let w = a[3 - i]; for j in 0..8 { b[i * 8 + j] = (w >> (56 - j * 8)) as u8; } }
    b
}

/// Tweak de BIP32: clave hija = (padre + IL) mod n. Si IL>=n o el resultado es 0,
/// libsecp256k1 falla y el C++ deja la clave del padre sin cambiar: se replica.
pub fn ckd_tweak(padre_be: &[u8; 32], il_be: &[u8]) -> [u8; 32] {
    let il = de_be32(il_be);
    if cmp(&il, &N) >= 0 { return *padre_be; }           // IL>=n: libsecp falla
    let p = de_be32(padre_be);
    // suma de 256 bits con posible acarreo (padre<n, il<n => suma<2n)
    let mut s = [0u64; 4];
    let mut carry: u128 = 0;
    for i in 0..4 {
        let t = p[i] as u128 + il[i] as u128 + carry;
        s[i] = t as u64;
        carry = t >> 64;
    }
    // reducir mod n: si hubo acarreo o s>=n, restar n una vez
    if carry != 0 || cmp(&s, &N) >= 0 {
        let mut borrow: u64 = 0;
        for i in 0..4 {
            let d = (s[i] as u128).wrapping_sub(N[i] as u128).wrapping_sub(borrow as u128);
            s[i] = d as u64;
            borrow = ((d >> 127) & 1) as u64;
        }
    }
    if s[0] | s[1] | s[2] | s[3] == 0 { return *padre_be; } // resultado 0: libsecp falla
    a_be32(&s)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn be(n: u8) -> [u8; 32] { let mut k = [0u8; 32]; k[31] = n; k }

    #[test]
    fn validacion() {
        assert!(!seckey_valida(&[0u8; 32]));             // 0 inválida
        assert!(seckey_valida(&be(1)));                  // 1 válida
        // n-1 válida, n inválida, n+1 inválida
        let n_be: [u8; 32] = {
            let mut b = [0u8; 32];
            for i in 0..4 { let w = N[3 - i]; for j in 0..8 { b[i * 8 + j] = (w >> (56 - j * 8)) as u8; } }
            b
        };
        let mut nm1 = n_be; nm1[31] -= 1;
        assert!(seckey_valida(&nm1));
        assert!(!seckey_valida(&n_be));
        let mut np1 = n_be; np1[31] += 1;
        assert!(!seckey_valida(&np1));
        assert!(!seckey_valida(&[0xFF; 32]));            // > n
    }
}
