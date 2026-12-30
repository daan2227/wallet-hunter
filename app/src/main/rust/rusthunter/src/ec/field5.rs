//! Cuerpo F_p de secp256k1 en representación 5×52 (5 limbs de 52 bits).
//!
//! Es la representación que usa libsecp256k1 en 64 bits: al dejar 12 bits de
//! holgura por limb, la multiplicación acumula sin propagar acarreo en cada paso
//! y la reducción mod p sale más barata. Aquí se usa SÓLO dentro del grupo
//! (coordenadas Jacobianas de `Jp`); los bordes —bytes, afín, tabla del
//! kangaroo— siguen en el 4×64 canónico (`field::Fe`).
//!
//! Correctitud: se contrasta bit a bit contra el cuerpo 4×64 ya validado
//! (`field`) sobre millones de casos aleatorios (ver tests). Esa prueba
//! diferencial es la red de seguridad del cambio.
//!
//! ESTADO: correcto y probado, pero NO cableado al grupo — y descartado por
//! medición. Esta versión *segura* pierde contra el 4×64 en AMBAS plataformas:
//!   · host x86-64 : ~31 ns/mul (5×52) vs ~24 ns (4×64)
//!   · móvil ARM64 : 51.5 ns/mul y 48.8 ns/sqr (5×52) vs 26.6/27.5 ns (4×64) — 2× peor
//!     (medido con `tools/bench-android`; add5 11.2 ns ≈ add 10.9 ns, empate)
//! El motivo: la reducción aquí propaga el acarreo en varias pasadas, mientras que
//! el 4×64 schoolbook con productos u128 lo compila LLVM a cadenas casi óptimas, y
//! aarch64 además tiene umulh rápido. La única forma de que el 5×52 ganara sería la
//! reducción *entrelazada* con la acumulación de libsecp256k1 —código muy delicado,
//! de alto riesgo para la aritmética que deriva claves, y con margen incierto en
//! aarch64 (que ya multiplica 64×64→128 barato). Conclusión: NO vale la pena. Se
//! deja como cimiento probado y documentado; cablearlo hoy haría el motor más lento.

use super::field::{self as f4, Fe};

/// Elemento del cuerpo: 5 limbs de 52 bits, little-endian. Normalizado = cada
/// limb < 2^52 (el 4 < 2^48) y el valor < p.
pub type Fe5 = [u64; 5];

const M52: u64 = (1 << 52) - 1;
/// 2^256 ≡ R (mod p). El límite 2^256 cae DENTRO del limb 4 (bit 48), no en el 2^260.
const R: u128 = 0x1000003D1;
/// Residuo de 2^260 mod p = 16·R (para plegar limbs de peso ≥ 2^260).
const R16: u128 = 0x1000003D10;

/// Pliega los bits ≥ 2^256 (que viven en el limb 4 por encima del bit 48) hacia el
/// limb 0 con factor R, hasta que el limb 4 quede < 2^48. Deja el valor < 2·p.
#[inline]
fn fold_top(r: &mut Fe5) {
    loop {
        let over = (r[4] >> 48) as u128;
        if over == 0 { break; }
        r[4] &= (1u64 << 48) - 1;
        let mut c = over * R;
        for v in r.iter_mut() {
            let s = *v as u128 + (c & (M52 as u128));
            *v = (s & (M52 as u128)) as u64;
            c = (c >> 52) + (s >> 52);
        }
    }
}

pub const ZERO5: Fe5 = [0, 0, 0, 0, 0];
pub const ONE5: Fe5 = [1, 0, 0, 0, 0];

/// 4×64 → 5×52.
#[inline]
pub fn to5(a: &Fe) -> Fe5 {
    [
        a[0] & M52,
        ((a[0] >> 52) | (a[1] << 12)) & M52,
        ((a[1] >> 40) | (a[2] << 24)) & M52,
        ((a[2] >> 28) | (a[3] << 36)) & M52,
        a[3] >> 16,
    ]
}

/// 5×52 → 4×64. Normaliza antes, así que devuelve el representante canónico (<p).
#[inline]
pub fn de5(a: &Fe5) -> Fe {
    let n = normalizar(a);
    [
        n[0] | (n[1] << 52),
        (n[1] >> 12) | (n[2] << 40),
        (n[2] >> 24) | (n[3] << 28),
        (n[3] >> 36) | (n[4] << 16),
    ]
}

/// p en 5×52.
#[inline]
fn p5() -> Fe5 { to5(&f4::FP) }

/// Lleva limbs posiblemente grandes (hasta ~2^63) a canónico: limbs < 2^52 y valor < p.
#[inline]
pub fn normalizar(a: &Fe5) -> Fe5 {
    // propagación de acarreo entre limbs
    let mut t = [a[0] as u128, a[1] as u128, a[2] as u128, a[3] as u128, a[4] as u128];
    let mut carry = 0u128;
    for v in t.iter_mut() {
        let s = *v + carry;
        *v = s & (M52 as u128);
        carry = s >> 52;
    }
    // el acarreo que sale del limb 4 tiene peso 2^260 ≡ R16
    while carry != 0 {
        let mut c = carry * R16;
        carry = 0;
        for v in t.iter_mut() {
            let s = *v + (c & (M52 as u128));
            *v = s & (M52 as u128);
            c = (c >> 52) + (s >> 52);
        }
        carry = c;
    }
    let mut r = [t[0] as u64, t[1] as u64, t[2] as u64, t[3] as u64, t[4] as u64];
    fold_top(&mut r);
    // resta condicional de p (como mucho una vez: el valor ya es < 2·p aquí)
    resta_p_si_procede(&mut r);
    r
}

/// Si r >= p, r -= p. Asume r con limbs < 2^52 (el 4 puede llegar a 2^48-ish).
#[inline]
fn resta_p_si_procede(r: &mut Fe5) {
    let p = p5();
    // ¿r >= p?
    let mut mayor_o_igual = true;
    for i in (0..5).rev() {
        if r[i] < p[i] { mayor_o_igual = false; break; }
        if r[i] > p[i] { break; }
    }
    if mayor_o_igual {
        let mut borrow = 0i128;
        for i in 0..5 {
            let d = r[i] as i128 - p[i] as i128 - borrow;
            if d < 0 { r[i] = (d + (1i128 << 52)) as u64; borrow = 1; }
            else { r[i] = d as u64; borrow = 0; }
        }
    }
}

#[inline]
pub fn es_cero5(a: &Fe5) -> bool {
    let n = normalizar(a);
    n[0] | n[1] | n[2] | n[3] | n[4] == 0
}

#[inline]
pub fn igual5(a: &Fe5, b: &Fe5) -> bool {
    let x = normalizar(a);
    let y = normalizar(b);
    x == y
}

#[inline]
pub fn add5(a: &Fe5, b: &Fe5) -> Fe5 {
    normalizar(&[a[0] + b[0], a[1] + b[1], a[2] + b[2], a[3] + b[3], a[4] + b[4]])
}

/// -a mod p. Usa 2·p (cuyos limbs superan a cualquier limb normalizado) para no pedir prestado.
#[inline]
pub fn neg5(a: &Fe5) -> Fe5 {
    let p = p5();
    let dosp = [p[0] << 1, p[1] << 1, p[2] << 1, p[3] << 1, p[4] << 1];
    let an = normalizar(a);
    normalizar(&[
        dosp[0] - an[0], dosp[1] - an[1], dosp[2] - an[2], dosp[3] - an[3], dosp[4] - an[4],
    ])
}

#[inline]
pub fn sub5(a: &Fe5, b: &Fe5) -> Fe5 { add5(a, &neg5(b)) }

#[inline]
pub fn dbl5(a: &Fe5) -> Fe5 { add5(a, a) }

/// Reduce el producto de 9 limbs (en u128) a un Fe5 normalizado.
#[inline]
fn reducir(d: &[u128; 9]) -> Fe5 {
    // 1) propagar acarreo a limbs de 52 bits → e[0..10]
    let mut e = [0u64; 10];
    let mut carry = 0u128;
    for k in 0..9 {
        let v = d[k] + carry;
        e[k] = (v & (M52 as u128)) as u64;
        carry = v >> 52;
    }
    e[9] = carry as u64; // < 2^55
    // 2) plegar limbs altos (peso >= 2^260) a los bajos con factor R16
    let mut t = [0u128; 5];
    for i in 0..5 { t[i] = e[i] as u128; }
    for k in 5..10 {
        t[k - 5] += (e[k] as u128) * R16;
    }
    // 3) normalizar el acumulador
    let mut r = [0u64; 5];
    let mut c = 0u128;
    for i in 0..5 {
        let s = t[i] + c;
        r[i] = (s & (M52 as u128)) as u64;
        c = s >> 52;
    }
    // acarreo final de peso 2^260
    while c != 0 {
        let mut cc = c * R16;
        c = 0;
        for v in r.iter_mut() {
            let s = *v as u128 + (cc & (M52 as u128));
            *v = (s & (M52 as u128)) as u64;
            cc = (cc >> 52) + (s >> 52);
        }
        c = cc;
    }
    fold_top(&mut r);
    resta_p_si_procede(&mut r);
    r
}

#[inline]
pub fn mul5(a: &Fe5, b: &Fe5) -> Fe5 {
    let mut d = [0u128; 9];
    for i in 0..5 {
        let ai = a[i] as u128;
        for j in 0..5 {
            d[i + j] += ai * (b[j] as u128);
        }
    }
    reducir(&d)
}

#[inline]
pub fn sqr5(a: &Fe5) -> Fe5 {
    let mut d = [0u128; 9];
    for i in 0..5 {
        let ai = a[i] as u128;
        d[2 * i] += ai * ai;
        let mut j = i + 1;
        while j < 5 {
            d[i + j] += 2 * ai * (a[j] as u128);
            j += 1;
        }
    }
    reducir(&d)
}

/// Inverso por Fermat a^(p-2). inv(0)=0. Reutiliza la misma cadena de adición que el 4×64.
pub fn inv5(a: &Fe5) -> Fe5 {
    let sqrn = |mut x: Fe5, n: usize| { for _ in 0..n { x = sqr5(&x); } x };
    let x2 = mul5(&sqr5(a), a);
    let x3 = mul5(&sqr5(&x2), a);
    let x6 = mul5(&sqrn(x3, 3), &x3);
    let x9 = mul5(&sqrn(x6, 3), &x3);
    let x11 = mul5(&sqrn(x9, 2), &x2);
    let x22 = mul5(&sqrn(x11, 11), &x11);
    let x44 = mul5(&sqrn(x22, 22), &x22);
    let x88 = mul5(&sqrn(x44, 44), &x44);
    let x176 = mul5(&sqrn(x88, 88), &x88);
    let x220 = mul5(&sqrn(x176, 44), &x44);
    let x223 = mul5(&sqrn(x220, 3), &x3);
    let mut t = mul5(&sqrn(x223, 23), &x22);
    t = mul5(&sqrn(t, 5), a);
    t = mul5(&sqrn(t, 3), &x2);
    t = mul5(&sqrn(t, 2), a);
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    fn azar(s: &mut u64) -> u64 { *s ^= *s << 13; *s ^= *s >> 7; *s ^= *s << 17; *s }
    fn fe_azar(s: &mut u64) -> Fe {
        let a = [azar(s), azar(s), azar(s), azar(s)];
        f4::mul(&a, &f4::ONE) // reduce al cuerpo
    }

    #[test]
    fn conversion_round_trip() {
        let mut s = 0x1111_2222_3333_4444u64;
        for _ in 0..200_000 {
            let a = fe_azar(&mut s);
            assert_eq!(de5(&to5(&a)), a);
        }
        assert_eq!(de5(&ZERO5), f4::ZERO);
        assert_eq!(de5(&ONE5), f4::ONE);
    }

    // Diferencial: cada operación 5×52 debe coincidir con la 4×64 validada.
    #[test]
    fn diferencial_contra_4x64() {
        let mut s = 0x243F6A8885A308D3u64;
        for _ in 0..2_000_000 {
            let a = fe_azar(&mut s);
            let b = fe_azar(&mut s);
            let (a5, b5) = (to5(&a), to5(&b));
            assert_eq!(de5(&mul5(&a5, &b5)), f4::mul(&a, &b), "mul");
            assert_eq!(de5(&sqr5(&a5)), f4::sqr(&a), "sqr");
            assert_eq!(de5(&add5(&a5, &b5)), f4::add(&a, &b), "add");
            assert_eq!(de5(&sub5(&a5, &b5)), f4::sub(&a, &b), "sub");
            assert_eq!(de5(&neg5(&a5)), f4::neg(&a), "neg");
        }
    }

    #[test]
    fn inversa_diferencial() {
        let mut s = 0xCAFEBABEDEADBEEFu64;
        for _ in 0..20_000 {
            let a = fe_azar(&mut s);
            if f4::es_cero(&a) { continue; }
            assert_eq!(de5(&inv5(&to5(&a))), f4::inv(&a), "inv");
        }
        assert_eq!(de5(&inv5(&ZERO5)), f4::ZERO);
    }

    #[test]
    fn bordes() {
        // Sólo representantes canónicos (<p), que es lo que el 4×64 presupone en su
        // entrada: 0, 1, p-1, p-2, G. (FP=p es un 0 no canónico y no vale de entrada.)
        let casos = [
            f4::ZERO, f4::ONE,
            f4::sub(&f4::FP, &f4::ONE),
            f4::sub(&f4::FP, &[2, 0, 0, 0]),
            f4::GX, f4::GY,
        ];
        for a in &casos {
            for b in &casos {
                assert_eq!(de5(&mul5(&to5(a), &to5(b))), f4::mul(a, b));
                assert_eq!(de5(&add5(&to5(a), &to5(b))), f4::add(a, b));
                assert_eq!(de5(&sub5(&to5(a), &to5(b))), f4::sub(a, b));
            }
            assert_eq!(de5(&sqr5(&to5(a))), f4::sqr(a));
        }
    }
}
