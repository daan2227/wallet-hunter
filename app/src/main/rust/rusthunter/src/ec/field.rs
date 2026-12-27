//! Aritmética del cuerpo F_p de secp256k1, portada bit a bit de jac_batch.h.
//! Representación: 4 limbs u64 little-endian. p = 2^256 - 2^32 - 977.
//! 2^256 ≡ 0x1000003D1 (mod p), que es la constante de reducción C.

pub type Fe = [u64; 4];

pub const FP: Fe = [
    0xFFFFFFFEFFFFFC2F, 0xFFFFFFFFFFFFFFFF, 0xFFFFFFFFFFFFFFFF, 0xFFFFFFFFFFFFFFFF,
];
/// Generador G de secp256k1 (coordenadas afines).
pub const GX: Fe = [0x59F2815B16F81798, 0x029BFCDB2DCE28D9, 0x55A06295CE870B07, 0x79BE667EF9DCBBAC];
pub const GY: Fe = [0x9C47D08FFB10D4B8, 0xFD17B448A6855419, 0x5DA4FBFC0E1108A8, 0x483ADA7726A3C465];

pub const ZERO: Fe = [0, 0, 0, 0];
pub const ONE: Fe = [1, 0, 0, 0];

#[inline]
pub fn es_cero(a: &Fe) -> bool { a[0] | a[1] | a[2] | a[3] == 0 }

/// 1 si a>b, -1 si a<b, 0 si iguales.
#[inline]
pub fn cmp(a: &Fe, b: &Fe) -> i32 {
    for i in (0..4).rev() {
        if a[i] > b[i] { return 1; }
        if a[i] < b[i] { return -1; }
    }
    0
}

/// Resta modular sin saltos dependientes del dato.
#[inline]
pub fn sub(a: &Fe, b: &Fe) -> Fe {
    let mut t = [0u64; 4];
    let mut borrow: u64 = 0;
    for i in 0..4 {
        let d = (a[i] as u128).wrapping_sub(b[i] as u128).wrapping_sub(borrow as u128);
        t[i] = d as u64;
        borrow = ((d >> 127) & 1) as u64;
    }
    let m = 0u64.wrapping_sub(borrow);
    let mut r = [0u64; 4];
    let mut carry: u128 = 0;
    for i in 0..4 {
        let s = t[i] as u128 + (FP[i] & m) as u128 + carry;
        r[i] = s as u64;
        carry = s >> 64;
    }
    r
}

/// Suma modular sin saltos dependientes del dato.
#[inline]
pub fn add(a: &Fe, b: &Fe) -> Fe {
    let mut t = [0u64; 4];
    let mut carry: u128 = 0;
    for i in 0..4 {
        let s = a[i] as u128 + b[i] as u128 + carry;
        t[i] = s as u64;
        carry = s >> 64;
    }
    let carry_out = carry as u64;
    let mut d = [0u64; 4];
    let mut borrow: u64 = 0;
    for i in 0..4 {
        let x = (t[i] as u128).wrapping_sub(FP[i] as u128).wrapping_sub(borrow as u128);
        d[i] = x as u64;
        borrow = ((x >> 127) & 1) as u64;
    }
    // restar p si hubo acarreo, o si a+b >= p (no hubo préstamo)
    let m = 0u64.wrapping_sub(carry_out | (borrow ^ 1));
    let mut r = [0u64; 4];
    for i in 0..4 {
        r[i] = (d[i] & m) | (t[i] & !m);
    }
    r
}

#[inline]
pub fn dbl(a: &Fe) -> Fe { add(a, a) }

/// Reduce un producto de 8 limbs a un elemento del cuerpo.
#[inline]
fn reduce8(t: &mut [u64; 8]) -> Fe {
    const C: u128 = 0x1000003D1;
    // parte baja + C * parte alta
    let mut carry: u128 = 0;
    for i in 0..4 {
        let p = (t[i + 4] as u128) * C + t[i] as u128 + carry;
        t[i] = p as u64;
        carry = p >> 64;
    }
    // doblar el sobrante hacia abajo, otra vez por C, hasta que no salga acarreo
    while carry != 0 {
        let c = carry;
        let p = c * C + t[0] as u128;
        t[0] = p as u64;
        let mut c2 = p >> 64;
        for i in 1..4 {
            let q = t[i] as u128 + c2;
            t[i] = q as u64;
            c2 = q >> 64;
        }
        carry = c2;
    }
    let mut r = [t[0], t[1], t[2], t[3]];
    if cmp(&r, &FP) >= 0 {
        let mut borrow: u64 = 0;
        for i in 0..4 {
            let p = (r[i] as u128).wrapping_sub(FP[i] as u128).wrapping_sub(borrow as u128);
            r[i] = p as u64;
            borrow = ((p >> 127) & 1) as u64;
        }
    }
    r
}

/// Multiplicación modular (escolar 4x4 -> 8 limbs -> reduce).
#[inline]
pub fn mul(a: &Fe, b: &Fe) -> Fe {
    let mut t = [0u64; 8];
    for i in 0..4 {
        let mut carry: u128 = 0;
        for j in 0..4 {
            let cur = (a[i] as u128) * (b[j] as u128) + t[i + j] as u128 + carry;
            t[i + j] = cur as u64;
            carry = cur >> 64;
        }
        t[i + 4] = carry as u64;
    }
    reduce8(&mut t)
}

/// Cuadrado modular. Se deja como `mul(a,a)`: un Comba dedicado (10 multiplicaciones
/// de limbs en vez de 16) se midió y NO gana en 4×64, porque LLVM ya compila la
/// multiplicación escolar a cadenas de acarreo casi óptimas y la simetría del
/// cuadrado alarga la dependencia serial del acumulador. El cuadrado dedicado sólo
/// rinde con la representación 5×52. Ver banco en `src/bench.rs`.
#[inline]
pub fn sqr(a: &Fe) -> Fe { mul(a, a) }

/// Inverso modular a^(p-2) por cadena de adición (255 cuadrados + 15 mult). inv(0)=0.
pub fn inv(a: &Fe) -> Fe {
    let sqrn = |mut x: Fe, n: usize| { for _ in 0..n { x = sqr(&x); } x };

    let mut x2 = sqr(a); x2 = mul(&x2, a);        // 2^2-1
    let mut x3 = sqr(&x2); x3 = mul(&x3, a);      // 2^3-1
    let x6 = mul(&sqrn(x3, 3), &x3);              // 2^6-1
    let x9 = mul(&sqrn(x6, 3), &x3);              // 2^9-1
    let x11 = mul(&sqrn(x9, 2), &x2);             // 2^11-1
    let x22 = mul(&sqrn(x11, 11), &x11);          // 2^22-1
    let x44 = mul(&sqrn(x22, 22), &x22);
    let x88 = mul(&sqrn(x44, 44), &x44);
    let x176 = mul(&sqrn(x88, 88), &x88);
    let x220 = mul(&sqrn(x176, 44), &x44);
    let x223 = mul(&sqrn(x220, 3), &x3);
    // cola: los 33 bits bajos de p-2
    let mut t = mul(&sqrn(x223, 23), &x22);
    t = mul(&sqrn(t, 5), a);
    t = mul(&sqrn(t, 3), &x2);
    t = mul(&sqrn(t, 2), a);
    t
}

/// Negación modular: -a = p - a (0 -> 0).
#[inline]
pub fn neg(a: &Fe) -> Fe { sub(&ZERO, a) }

/// Exponente (p+1)/4, para la raíz cuadrada modular (p ≡ 3 mod 4).
pub const SQRT_EXP: Fe = [
    0xFFFFFFFFBFFFFF0C, 0xFFFFFFFFFFFFFFFF, 0xFFFFFFFFFFFFFFFF, 0x3FFFFFFFFFFFFFFF,
];

/// a^e mod p por cuadrado-y-multiplica (exponente en limbs LE).
pub fn pow(a: &Fe, e: &Fe) -> Fe {
    let mut r = ONE;
    for i in (0..4).rev() {
        for b in (0..64).rev() {
            r = sqr(&r);
            if (e[i] >> b) & 1 == 1 { r = mul(&r, a); }
        }
    }
    r
}

/// Raíz cuadrada modular. None si a no es residuo cuadrático.
pub fn sqrt(a: &Fe) -> Option<Fe> {
    let r = pow(a, &SQRT_EXP);
    if sqr(&r) == *a { Some(r) } else { None }
}

/// Carga un Fe desde 32 bytes big-endian.
pub fn de_be32(b: &[u8]) -> Fe {
    let mut r = [0u64; 4];
    for i in 0..4 {
        let mut w = 0u64;
        for j in 0..8 { w = (w << 8) | b[i * 8 + j] as u64; }
        r[3 - i] = w;
    }
    r
}

/// Escribe un Fe en 32 bytes big-endian.
pub fn a_be32(a: &Fe) -> [u8; 32] {
    let mut out = [0u8; 32];
    for i in 0..4 {
        let w = a[3 - i];
        for j in 0..8 { out[i * 8 + j] = (w >> (56 - j * 8)) as u8; }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // xorshift para elementos pseudoaleatorios reproducibles
    fn azar(s: &mut u64) -> u64 { *s ^= *s << 13; *s ^= *s >> 7; *s ^= *s << 17; *s }
    fn fe_azar(s: &mut u64) -> Fe { let f = [azar(s), azar(s), azar(s), azar(s)]; reduce_dbg(f) }
    fn reduce_dbg(f: Fe) -> Fe { let mut t = [f[0], f[1], f[2], f[3], 0, 0, 0, 0]; reduce8(&mut t) }

    #[test]
    fn sqr_igual_a_mul() {
        let mut s = 0x243F6A8885A308D3u64;
        for _ in 0..20000 {
            let a = fe_azar(&mut s);
            assert_eq!(sqr(&a), mul(&a, &a));
        }
    }

    #[test]
    fn inv_correcto() {
        let mut s = 0x1234567890ABCDEFu64;
        for _ in 0..3000 {
            let a = fe_azar(&mut s);
            if es_cero(&a) { continue; }
            let i = inv(&a);
            assert_eq!(mul(&a, &i), ONE);
        }
        assert_eq!(inv(&ZERO), ZERO);
    }

    #[test]
    fn suma_resta_round_trip() {
        let mut s = 0xDEADBEEFCAFEBABEu64;
        for _ in 0..5000 {
            let a = fe_azar(&mut s);
            let b = fe_azar(&mut s);
            assert_eq!(sub(&add(&a, &b), &b), a);
        }
        // p ≡ 0
        assert_eq!(add(&FP, &ONE), ONE);     // p+1 ≡ 1
        assert_eq!(sub(&ZERO, &ONE), sub(&FP, &ONE)); // -1 ≡ p-1
    }

    #[test]
    fn io_be32() {
        let x = GX;
        assert_eq!(de_be32(&a_be32(&x)), x);
        // GX big-endian conocido
        let be = a_be32(&GX);
        assert_eq!(be[0], 0x79);
        assert_eq!(be[31], 0x98);
    }
}
