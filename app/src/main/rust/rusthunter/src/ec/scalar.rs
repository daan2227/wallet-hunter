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

pub fn a_be32(a: &Fe) -> [u8; 32] {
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

// ── Aritmética mod n (para ECDSA y recuperación de nonce) ─────────────────────
// 2^256 ≡ C (mod n), con C = 2^256 - n (129 bits). Reducción por "folding".
const C: [u64; 3] = [0x402da1732fc9bebf, 0x4551231950b75fc4, 0x1];

/// n/2 (LE): umbral de low-S para ECDSA.
pub const N_HALF: Fe = [
    0xdfe92f46681b20a0, 0x5d576e7357a4501d, 0xffffffffffffffff, 0x7fffffffffffffff,
];

#[inline]
pub fn es_cero(a: &Fe) -> bool { a[0] | a[1] | a[2] | a[3] == 0 }

/// true si s > n/2 (firma no canónica; ECDSA exige low-S).
pub fn es_alto(s: &Fe) -> bool { cmp(s, &N_HALF) > 0 }

/// Reduce 32 bytes BE mod n (una resta basta porque el valor < 2^256 < 2n).
/// Devuelve (reducido, hubo_overflow) — overflow = el valor era >= n.
pub fn reduce_be(b: &[u8; 32]) -> (Fe, bool) {
    let v = de_be32(b);
    if cmp(&v, &N) >= 0 { (resta_n(&v), true) } else { (v, false) }
}

#[inline]
fn resta_n(a: &Fe) -> Fe {
    let mut r = [0u64; 4];
    let mut borrow: u128 = 0;
    for i in 0..4 {
        let d = (a[i] as u128).wrapping_sub(N[i] as u128).wrapping_sub(borrow);
        r[i] = d as u64;
        borrow = (d >> 127) & 1;
    }
    r
}

/// (a + b) mod n, con a,b < n.
pub fn add_mod(a: &Fe, b: &Fe) -> Fe {
    let mut s = [0u64; 4];
    let mut carry: u128 = 0;
    for i in 0..4 {
        let t = a[i] as u128 + b[i] as u128 + carry;
        s[i] = t as u64;
        carry = t >> 64;
    }
    if carry != 0 || cmp(&s, &N) >= 0 { resta_n(&s) } else { s }
}

/// (a - b) mod n.
pub fn sub_mod(a: &Fe, b: &Fe) -> Fe {
    let mut d = [0u64; 4];
    let mut borrow: u128 = 0;
    for i in 0..4 {
        let t = (a[i] as u128).wrapping_sub(b[i] as u128).wrapping_sub(borrow);
        d[i] = t as u64;
        borrow = (t >> 127) & 1;
    }
    if borrow != 0 {
        // a<b: sumar n
        let mut s = [0u64; 4];
        let mut carry: u128 = 0;
        for i in 0..4 { let t = d[i] as u128 + N[i] as u128 + carry; s[i] = t as u64; carry = t >> 64; }
        s
    } else { d }
}

/// Producto ancho de 512 bits (8 limbs LE) con acarreo propagado.
fn mul_wide(a: &Fe, b: &Fe) -> [u64; 8] {
    let mut r = [0u64; 8];
    for i in 0..4 {
        let mut carry: u128 = 0;
        for j in 0..4 {
            let t = r[i + j] as u128 + a[i] as u128 * b[j] as u128 + carry;
            r[i + j] = t as u64;
            carry = t >> 64;
        }
        let mut k = i + 4;
        while carry > 0 { let t = r[k] as u128 + carry; r[k] = t as u64; carry = t >> 64; k += 1; }
    }
    r
}

// v (limbs LE, longitud variable) * C -> Vec. C tiene limbs [C0,C1,1].
fn mul_c(v: &[u64]) -> Vec<u64> {
    let m = v.len();
    let mut out = vec![0u64; m + 3];
    let cl = [C[0], C[1], C[2]];
    for i in 0..3 {
        let mut carry: u128 = 0;
        for j in 0..m {
            let t = out[i + j] as u128 + v[j] as u128 * cl[i] as u128 + carry;
            out[i + j] = t as u64;
            carry = t >> 64;
        }
        let mut k = i + m;
        while carry > 0 { let t = out[k] as u128 + carry; out[k] = t as u64; carry = t >> 64; k += 1; }
    }
    out
}

/// (a * b) mod n. Reduce el producto de 512 bits plegando 2^256 ≡ C hasta que
/// la parte alta sea 0, y luego resta n lo necesario.
pub fn mul_mod(a: &Fe, b: &Fe) -> Fe {
    let x = mul_wide(a, b);
    let mut lo = [x[0], x[1], x[2], x[3]];
    let mut hi: Vec<u64> = vec![x[4], x[5], x[6], x[7]];
    loop {
        while hi.last() == Some(&0) { hi.pop(); }
        if hi.is_empty() { break; }
        let prod = mul_c(&hi);               // hi * C
        // acc = lo + prod
        let len = prod.len().max(4);
        let mut acc = vec![0u64; len + 1];
        let mut carry: u128 = 0;
        for i in 0..len {
            let l = if i < 4 { lo[i] as u128 } else { 0 };
            let p = if i < prod.len() { prod[i] as u128 } else { 0 };
            let t = l + p + carry;
            acc[i] = t as u64;
            carry = t >> 64;
        }
        acc[len] = carry as u64;
        lo = [acc[0], acc[1], acc[2], acc[3]];
        hi = acc[4..].to_vec();
    }
    let mut r = lo;
    while cmp(&r, &N) >= 0 { r = resta_n(&r); }
    r
}

/// Inverso modular por Fermat: a^(n-2) mod n. None si a == 0.
pub fn inv_mod(a: &Fe) -> Option<Fe> {
    if es_cero(a) { return None; }
    // n-2 en limbs LE
    let exp: Fe = [N[0] - 2, N[1], N[2], N[3]];
    let mut base = *a;
    let mut res: Fe = [1, 0, 0, 0];
    for i in 0..4 {
        let mut w = exp[i];
        for _ in 0..64 {
            if w & 1 == 1 { res = mul_mod(&res, &base); }
            base = mul_mod(&base, &base);
            w >>= 1;
        }
    }
    Some(res)
}

/// Parsea hex (≤64 dígitos) a escalar reducido mod n. None si es hex inválido o >64.
pub fn de_hex_mod(s: &str) -> Option<Fe> {
    let s = s.trim();
    if s.is_empty() || s.len() > 64 { return None; }
    let mut buf = [0u8; 32];
    // rellenar por la derecha (big-endian); longitud impar -> cero a la izquierda
    let mut bytes = Vec::with_capacity(32);
    let hs = if s.len() % 2 == 1 { format!("0{s}") } else { s.to_string() };
    let hb = hs.as_bytes();
    let mut i = 0;
    while i < hb.len() {
        let hi = (hb[i] as char).to_digit(16)?;
        let lo = (hb[i + 1] as char).to_digit(16)?;
        bytes.push(((hi << 4) | lo) as u8);
        i += 2;
    }
    buf[32 - bytes.len()..].copy_from_slice(&bytes);
    let mut v = de_be32(&buf);
    if cmp(&v, &N) >= 0 { v = resta_n(&v); }   // valor<2^256<2n: una resta basta
    Some(v)
}

/// Escalar -> 64 hex.
pub fn a_hex(a: &Fe) -> String {
    let b = a_be32(a);
    let mut s = String::with_capacity(64);
    for x in b { s.push_str(&format!("{x:02x}")); }
    s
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

    fn h(s: &str) -> Fe { de_hex_mod(s).unwrap() }

    #[test]
    fn aritmetica_mod_n() {
        let a = h("1111111111111111111111111111111111111111111111111111111111111111");
        let b = h("abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789");
        assert_eq!(a_hex(&mul_mod(&a, &b)), "3404cb5f97060e903d4553caf6d5c260be1080e9ed60763e0cce0b1cc822c7e1");
        assert_eq!(a_hex(&sub_mod(&a, &b)), "6543220fedcba9876543220fedcba9861ff1fef69d1449c32515809cbe01eac9");
        assert_eq!(a_hex(&inv_mod(&a).unwrap()), "88c6ff2ac8df283bc73779d656efe5a179e0e12fd46a933b663fc60e85bd8977");
        // a * a^-1 == 1
        assert_eq!(mul_mod(&a, &inv_mod(&a).unwrap()), [1, 0, 0, 0]);
        assert!(inv_mod(&[0, 0, 0, 0]).is_none());
    }

    #[test]
    fn recupera_nonce() {
        // escenario real de nonce reutilizado (oráculo por Python).
        let r = h("dd285e29fbd0d853699087b48ef44607cb791a7ddc4392ef82c571b11f6a922f");
        let s1 = h("9522071880282d7fe2524c195283a1c1c5feab8daca4d74a5e2ebc403af683fc");
        let s2 = h("88fd7676789ed11825971585716d422641c79f15a22fc6a4f312b350e5017355");
        let z1 = h("1111111111111111111111111111111111111111111111111111111111111111");
        let z2 = h("2222222222222222222222222222222222222222222222222222222222222222");
        let ds = sub_mod(&s1, &s2);
        let k = mul_mod(&sub_mod(&z1, &z2), &inv_mod(&ds).unwrap());
        let d = mul_mod(&sub_mod(&mul_mod(&s1, &k), &z1), &inv_mod(&r).unwrap());
        assert_eq!(a_hex(&d), "deadbeef00000000000000000000000000000000000000000000000000001234");
    }
}
