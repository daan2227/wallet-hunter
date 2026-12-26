//! Grupo de secp256k1 en coordenadas Jacobianas, portado de jac_batch.h.
//! Añade k·G por doble-y-suma y compresión de la pública, para derivar claves.

use super::field::{self as f, Fe, GX, GY, ONE};

#[derive(Clone, Copy)]
pub struct Jp { pub x: Fe, pub y: Fe, pub z: Fe }

impl Jp {
    pub fn infinito() -> Jp { Jp { x: ONE, y: ONE, z: [0, 0, 0, 0] } }
    pub fn es_infinito(&self) -> bool { f::es_cero(&self.z) }
}

/// Doblado Jacobiano para a=0 (dbl-2009-l). dbl(infinito) = infinito.
pub fn doblar(p: &Jp) -> Jp {
    let a = f::sqr(&p.x);
    let b = f::sqr(&p.y);
    let c = f::sqr(&b);
    let mut t1 = f::add(&p.x, &b);
    t1 = f::sqr(&t1);
    t1 = f::sub(&t1, &a);
    t1 = f::sub(&t1, &c);
    let d = f::dbl(&t1);
    let mut e = f::dbl(&a);
    e = f::add(&e, &a);               // 3*A
    let ff = f::sqr(&e);
    let t2d = f::dbl(&d);
    let x3 = f::sub(&ff, &t2d);       // F - 2D
    let mut t = f::sub(&d, &x3);
    t = f::mul(&e, &t);
    let mut c8 = f::dbl(&c);
    c8 = f::dbl(&c8);
    c8 = f::dbl(&c8);                 // 8C
    let y3 = f::sub(&t, &c8);
    let tz = f::mul(&p.y, &p.z);
    let z3 = f::dbl(&tz);             // 2*Y*Z (Y vieja)
    Jp { x: x3, y: y3, z: z3 }
}

/// Suma mixta R = P (Jacobiano) + Q (afín). Maneja P=infinito, P=Q (dobla) y P=-Q (infinito).
pub fn sumar_afin(p: &Jp, qx: &Fe, qy: &Fe) -> Jp {
    if p.es_infinito() {
        return Jp { x: *qx, y: *qy, z: ONE };
    }
    let z1z1 = f::sqr(&p.z);
    let u2 = f::mul(qx, &z1z1);
    let mut s2 = f::mul(qy, &p.z);
    s2 = f::mul(&s2, &z1z1);
    let h = f::sub(&u2, &p.x);
    let r2 = f::sub(&s2, &p.y);
    if f::es_cero(&h) {
        if f::es_cero(&r2) { return doblar(p); } // P == Q
        return Jp::infinito();                    // P == -Q
    }
    let hh = f::sqr(&h);
    let hhh = f::mul(&h, &hh);
    let v = f::mul(&p.x, &hh);
    let mut x3 = f::sqr(&r2);
    x3 = f::sub(&x3, &hhh);
    let tmp = f::dbl(&v);
    x3 = f::sub(&x3, &tmp);
    let t2 = f::sub(&v, &x3);
    let mut y3 = f::mul(&r2, &t2);
    let t3 = f::mul(&p.y, &hhh);
    y3 = f::sub(&y3, &t3);
    let z3 = f::mul(&h, &p.z);
    Jp { x: x3, y: y3, z: z3 }
}

/// R = P + G.
pub fn sumar_g(p: &Jp) -> Jp { sumar_afin(p, &GX, &GY) }

/// k·G con k de 32 bytes big-endian. Doble-y-suma de MSB a LSB. infinito si k=0.
pub fn mul_g_be(k: &[u8; 32]) -> Jp {
    let mut r = Jp::infinito();
    for &byte in k.iter() {
        for b in (0..8).rev() {
            r = doblar(&r);
            if (byte >> b) & 1 == 1 {
                r = sumar_afin(&r, &GX, &GY);
            }
        }
    }
    r
}

/// k·P con k de 32 bytes big-endian y P arbitrario. Doble-y-suma. infinito si k=0 o P=inf.
pub fn mul_afin_be(k: &[u8; 32], p: &Jp) -> Jp {
    let (qx, qy) = match a_afin(p) { Some(v) => v, None => return Jp::infinito() };
    let mut r = Jp::infinito();
    for &byte in k.iter() {
        for b in (0..8).rev() {
            r = doblar(&r);
            if (byte >> b) & 1 == 1 { r = sumar_afin(&r, &qx, &qy); }
        }
    }
    r
}

/// Coordenadas afines (x,y) de un punto Jacobiano. None si es infinito.
pub fn a_afin(p: &Jp) -> Option<(Fe, Fe)> {
    if p.es_infinito() { return None; }
    let zinv = f::inv(&p.z);
    let iz2 = f::sqr(&zinv);
    let iz3 = f::mul(&iz2, &zinv);
    Some((f::mul(&p.x, &iz2), f::mul(&p.y, &iz3)))
}

/// Pública comprimida de 33 bytes (0x02/0x03 || x big-endian). None si es infinito.
pub fn comprimir(p: &Jp) -> Option<[u8; 33]> {
    let (x, y) = a_afin(p)?;
    let mut out = [0u8; 33];
    out[0] = if y[0] & 1 == 1 { 0x03 } else { 0x02 };
    out[1..].copy_from_slice(&f::a_be32(&x));
    Some(out)
}

/// Pública sin comprimir de 65 bytes (0x04 || x || y). None si es infinito.
pub fn sin_comprimir(p: &Jp) -> Option<[u8; 65]> {
    let (x, y) = a_afin(p)?;
    let mut out = [0u8; 65];
    out[0] = 0x04;
    out[1..33].copy_from_slice(&f::a_be32(&x));
    out[33..].copy_from_slice(&f::a_be32(&y));
    Some(out)
}

/// b = x^3 + 7 (curva secp256k1: y^2 = x^3 + 7).
fn rhs_curva(x: &Fe) -> Fe {
    let x3 = f::mul(&f::sqr(x), x);
    f::add(&x3, &[7, 0, 0, 0])
}

/// Descomprime una pública de 33 bytes (0x02/0x03 || x) a punto afín (z=1). None si no está en la curva.
pub fn descomprimir(pub33: &[u8]) -> Option<Jp> {
    if pub33.len() != 33 || (pub33[0] != 0x02 && pub33[0] != 0x03) { return None; }
    let x = f::de_be32(&pub33[1..33]);
    if f::cmp(&x, &f::FP) >= 0 { return None; }
    let y0 = f::sqrt(&rhs_curva(&x))?;
    let impar = pub33[0] & 1;
    let y = if (y0[0] & 1) as u8 != impar { f::neg(&y0) } else { y0 };
    Some(Jp { x, y, z: ONE })
}

/// Parsea una pública sin comprimir (0x04 || x || y). None si no está en la curva.
pub fn desde_sin_comprimir(pub65: &[u8]) -> Option<Jp> {
    if pub65.len() != 65 || pub65[0] != 0x04 { return None; }
    let x = f::de_be32(&pub65[1..33]);
    let y = f::de_be32(&pub65[33..65]);
    if f::cmp(&x, &f::FP) >= 0 || f::cmp(&y, &f::FP) >= 0 { return None; }
    if f::sqr(&y) != rhs_curva(&x) { return None; }
    Some(Jp { x, y, z: ONE })
}

/// Punto interno de Taproot (BIP340): levanta x a su punto de Y par (z=1). None si x no es válida.
pub fn lift_x_par(x_be: &[u8; 32]) -> Option<Jp> {
    let x = f::de_be32(x_be);
    if f::cmp(&x, &f::FP) >= 0 { return None; }
    let y0 = f::sqrt(&rhs_curva(&x))?;
    let y = if y0[0] & 1 == 1 { f::neg(&y0) } else { y0 };
    Some(Jp { x, y, z: ONE })
}

/// Clave x-only (32 bytes) de un punto. None si es infinito.
pub fn x_only(p: &Jp) -> Option<[u8; 32]> {
    let (x, _) = a_afin(p)?;
    Some(f::a_be32(&x))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hx(s: &str) -> Vec<u8> { crate::sweep::de_hex(s).unwrap() }
    fn k_be(n: u8) -> [u8; 32] { let mut k = [0u8; 32]; k[31] = n; k }

    #[test]
    fn k_por_g_vectores_conocidos() {
        // Públicas comprimidas oficiales de secp256k1 para k = 1..7.
        let v: &[(u8, &str)] = &[
            (1, "0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798"),
            (2, "02c6047f9441ed7d6d3045406e95c07cd85c778e4b8cef3ca7abac09b95c709ee5"),
            (3, "02f9308a019258c31049344f85f89d5229b531c845836f99b08601f113bce036f9"),
            (4, "02e493dbf1c10d80f3581e4904930b1404cc6c13900ee0758474fa94abe8c4cd13"),
            (5, "022f8bde4d1a07209355b4a7250a5c5128e88b84bddc619ab7cba8d569b240efe4"),
            (6, "03fff97bd5755eeea420453a14355235d382f6472f8568a18b2f057a1460297556"),
            (7, "025cbdf0646e5db4eaa398f365f2ea7a0e3d419b7e0330e39ce92bddedcac4f9bc"),
        ];
        for &(k, hex) in v {
            let p = mul_g_be(&k_be(k));
            assert_eq!(&comprimir(&p).unwrap()[..], &hx(hex)[..], "k={k}");
        }
    }

    #[test]
    fn suma_y_doblado_coherentes() {
        // 2·G por mul_g == G+G por doblar, y G+G+G == 3·G.
        let g = mul_g_be(&k_be(1));
        let g2 = doblar(&g);
        assert_eq!(comprimir(&g2).unwrap(), comprimir(&mul_g_be(&k_be(2))).unwrap());
        let g3 = sumar_g(&g2);
        assert_eq!(comprimir(&g3).unwrap(), comprimir(&mul_g_be(&k_be(3))).unwrap());
        // sin comprimir de G empieza por 0x04 y lleva x,y correctas
        let u = sin_comprimir(&g).unwrap();
        assert_eq!(u[0], 0x04);
        assert_eq!(&u[1..33], &hx("79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798")[..]);
    }
}
