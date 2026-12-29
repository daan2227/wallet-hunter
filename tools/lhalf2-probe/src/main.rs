//! Prototipo de prueba: ¿sirve de algo el "recovery L[1/2,2]" del zip?
//!
//! Porta FIELMENTE a Rust la recuperación de logaritmo discreto más autocontenida
//! de ese paquete (prototype/part3, "1D plane-sum / Theorem D"): evalúa
//!     F_1D(Z) = Σ_{j=0}^{ℓ-1} Σ_{k=0}^{ℓ-1} (j·k)·x(Z + jP + kQ)
//! y de la diferencia de coeficientes de polo C1−C0 = ℓ(ℓ−1)/2 − ℓ·(x⁻¹ mod ℓ)
//! despeja el secreto x, donde Q = x·P.
//!
//! El quid: ese doble sumatorio recorre (j,k) ∈ [0,ℓ)² haciendo una suma de curva
//! por iteración → Θ(ℓ²) operaciones EC. Es intrínseco: sin conocer x no se sabe
//! qué pares cumplen jP+kQ=O salvo probándolos todos. Como contraste, BSGS resuelve
//! el MISMO logaritmo discreto en O(√ℓ). El programa ejecuta ambos sobre curvas
//! reales E/F_p de orden primo ℓ creciente, verifica que los dos recuperan el
//! secreto, cronometra, y ajusta el exponente de crecimiento (pendiente log-log).
//!
//! Aritmética en u64 con productos en u128 (primos hasta ~2^32 de sobra). Sin deps.

use std::collections::HashMap;
use std::time::Instant;

// ───────────────────────── aritmética modular F_p ─────────────────────────

#[inline] fn addm(a: u64, b: u64, p: u64) -> u64 { let s = a as u128 + b as u128; (s % p as u128) as u64 }
#[inline] fn subm(a: u64, b: u64, p: u64) -> u64 { (a + p - b % p) % p }
#[inline] fn mulm(a: u64, b: u64, p: u64) -> u64 { ((a as u128 * b as u128) % p as u128) as u64 }

fn powm(mut a: u64, mut e: u64, p: u64) -> u64 {
    let mut r = 1u64 % p;
    a %= p;
    while e > 0 {
        if e & 1 == 1 { r = mulm(r, a, p); }
        a = mulm(a, a, p);
        e >>= 1;
    }
    r
}

/// Inverso modular por Euclides extendido (más rápido que Fermat para el bucle caliente).
fn invm(a: u64, p: u64) -> u64 {
    let (mut t, mut newt) = (0i128, 1i128);
    let (mut r, mut newr) = (p as i128, (a % p) as i128);
    while newr != 0 {
        let q = r / newr;
        t -= q * newt; std::mem::swap(&mut t, &mut newt);
        r -= q * newr; std::mem::swap(&mut r, &mut newr);
    }
    debug_assert_eq!(r, 1, "no invertible");
    let mut res = t % p as i128;
    if res < 0 { res += p as i128; }
    res as u64
}

/// Símbolo de Legendre: 1 (residuo), p-1 (no residuo), 0.
fn legendre(a: u64, p: u64) -> u64 { powm(a % p, (p - 1) / 2, p) }

/// Raíz cuadrada mod p para p ≡ 3 (mod 4).
fn sqrt_3mod4(a: u64, p: u64) -> u64 { powm(a, (p + 1) / 4, p) }

// ───────────────────────── curva elíptica y²=x³+ax+b ─────────────────────────

type Pt = Option<(u64, u64)>; // None = punto en el infinito O

fn ec_neg(pt: Pt, p: u64) -> Pt { pt.map(|(x, y)| (x, (p - y) % p)) }

fn ec_add(p1: Pt, p2: Pt, a: u64, p: u64) -> Pt {
    let (x1, y1) = match p1 { Some(v) => v, None => return p2 };
    let (x2, y2) = match p2 { Some(v) => v, None => return p1 };
    if x1 == x2 && (y1 + y2) % p == 0 { return None; } // P + (−P) = O
    let lam = if x1 == x2 && y1 == y2 {
        // doblado: (3x1²+a)/(2y1)
        let num = addm(mulm(3, mulm(x1, x1, p), p), a, p);
        mulm(num, invm(mulm(2, y1, p), p), p)
    } else {
        mulm(subm(y2, y1, p), invm(subm(x2, x1, p), p), p)
    };
    let x3 = subm(subm(mulm(lam, lam, p), x1, p), x2, p);
    let y3 = subm(mulm(lam, subm(x1, x3, p), p), y1, p);
    Some((x3, y3))
}

fn ec_mul(mut k: u64, mut pt: Pt, a: u64, p: u64) -> Pt {
    let mut r: Pt = None;
    while k > 0 {
        if k & 1 == 1 { r = ec_add(r, pt, a, p); }
        pt = ec_add(pt, pt, a, p);
        k >>= 1;
    }
    r
}

/// #E(F_p) por conteo directo con el símbolo de Legendre (O(p)). Vale para p pequeño.
fn orden_curva(a: u64, b: u64, p: u64) -> u64 {
    let mut n = 1u64; // punto en el infinito
    for x in 0..p {
        let rhs = addm(addm(mulm(mulm(x, x, p), x, p), mulm(a, x, p), p), b, p);
        if rhs == 0 { n += 1; }
        else { let l = legendre(rhs, p); if l == 1 { n += 2; } }
    }
    n
}

fn es_primo(n: u64) -> bool {
    if n < 2 { return false; }
    if n % 2 == 0 { return n == 2; }
    let mut d = 3;
    while d * d <= n { if n % d == 0 { return false; } d += 2; }
    true
}

/// Primer punto ≠ O de la curva (generador si el orden es primo).
fn generador(a: u64, b: u64, p: u64) -> Pt {
    for x in 0..p {
        let rhs = addm(addm(mulm(mulm(x, x, p), x, p), mulm(a, x, p), p), b, p);
        if rhs == 0 { return Some((x, 0)); }
        if legendre(rhs, p) == 1 { return Some((x, sqrt_3mod4(rhs, p))); }
    }
    None
}

/// Busca una curva de ORDEN PRIMO con p ≡ 3 (mod 4) cerca de `objetivo`. Devuelve (a,b,p,ℓ,P).
fn curva_orden_primo(objetivo: u64, semilla: &mut u64) -> (u64, u64, u64, u64, Pt) {
    // primo p ≡ 3 (mod 4) >= objetivo
    let mut p = objetivo | 3;
    loop {
        if p % 4 == 3 && es_primo(p) {
            for _ in 0..200 {
                let a = azar(semilla) % p;
                let b = azar(semilla) % p;
                // no singular: 4a³+27b² ≠ 0
                let disc = addm(mulm(4, mulm(mulm(a, a, p), a, p), p), mulm(27, mulm(b, b, p), p), p);
                if disc == 0 { continue; }
                let l = orden_curva(a, b, p);
                // ℓ debe ser primo y ≠ p: el recovery divide por ℓ mod p, que se anula
                // en curvas anómalas (p = ℓ). part3 también las evita implícitamente.
                if es_primo(l) && l != p {
                    return (a, b, p, l, generador(a, b, p));
                }
            }
        }
        p += 4;
    }
}

fn azar(s: &mut u64) -> u64 { *s ^= *s << 13; *s ^= *s >> 7; *s ^= *s << 17; *s }

// ───────────── recovery del zip (part3): doble sumatorio Θ(ℓ²) ─────────────

/// Coeficiente de polo t^{-2} de F_1D(Z+R(t)) = Σ_{j,k} j·k·x(Z+jP+kQ):
/// es Σ_{(j,k): Z+jP+kQ = O} j·k (mod p). Se evalúa recorriendo los ℓ² pares.
fn coef_polo(z: Pt, jp: &[Pt], kq: &[Pt], a: u64, p: u64, l: u64) -> u64 {
    let mut c = 0u64;
    for j in 0..l as usize {
        let zjp = ec_add(z, jp[j], a, p);
        for k in 0..l as usize {
            let s = ec_add(zjp, kq[k], a, p);
            if s.is_none() {
                c = addm(c, mulm(j as u64 % p, k as u64 % p, p), p);
            }
        }
    }
    c
}

/// Recupera x de Q=xP con el método part3. Devuelve x (y cuesta Θ(ℓ²) sumas EC).
fn recovery_lhalf2(gp: Pt, gq: Pt, a: u64, p: u64, l: u64) -> u64 {
    let jp: Vec<Pt> = (0..l).map(|j| ec_mul(j, gp, a, p)).collect();
    let kq: Vec<Pt> = (0..l).map(|k| ec_mul(k, gq, a, p)).collect();
    let c0 = coef_polo(None, &jp, &kq, a, p, l);              // Z = O
    let c1 = coef_polo(ec_neg(gp, p), &jp, &kq, a, p, l);     // Z = −P
    // C1 − C0 = ℓ(ℓ−1)/2 − ℓ·(x⁻¹ mod ℓ)  (mod p)  →  despejar x⁻¹ mod ℓ
    let diff = subm(c1, c0, p);
    let half = mulm((l - 1) % p, invm(2, p), p);
    let xinv_modp = subm(half, mulm(diff, invm(l % p, p), p), p);
    // levantar a [1,ℓ) (si p<ℓ puede hacer falta sumar p) y verificar
    let mut cand = xinv_modp;
    while cand < l {
        if cand > 0 {
            let x = invm(cand, l);
            if ec_mul(x, gp, a, p) == gq { return x; }
        }
        cand += p;
    }
    u64::MAX // no recuperado (no debería ocurrir)
}

// ───────────────────────── línea base: BSGS O(√ℓ) ─────────────────────────

/// Clave de hash para un punto, con O codificado como centinela (coords < p < u64::MAX).
#[inline] fn clave(pt: Pt) -> (u64, u64) { pt.unwrap_or((u64::MAX, u64::MAX)) }

fn bsgs(gp: Pt, gq: Pt, a: u64, p: u64, l: u64) -> u64 {
    let m = (l as f64).sqrt().ceil() as u64 + 1;
    // pasos de bebé: b·P → b  (incluye b=0 → O vía el centinela)
    let mut tabla: HashMap<(u64, u64), u64> = HashMap::with_capacity(m as usize);
    let mut cur: Pt = None;
    for b in 0..m {
        tabla.entry(clave(cur)).or_insert(b);
        cur = ec_add(cur, gp, a, p);
    }
    // pasos gigantes: γ = Q − i·m·P
    let neg_mp = ec_neg(ec_mul(m, gp, a, p), p);
    let mut gamma = gq;
    for i in 0..=m {
        if let Some(&b) = tabla.get(&clave(gamma)) { return (i * m + b) % l; }
        gamma = ec_add(gamma, neg_mp, a, p);
    }
    u64::MAX
}

// ───────────────────────────────── main ─────────────────────────────────

fn main() {
    println!("Prototipo: recovery L[1/2,2] (part3 del zip) vs BSGS, sobre E/F_p de orden primo ℓ.\n");
    println!("{:>8}  {:>12}  {:>14}  {:>14}  {:>10}", "ℓ", "p", "recovery(ms)", "bsgs(ms)", "lento×");
    println!("{}", "-".repeat(66));

    let objetivos = [200u64, 400, 800, 1600, 3200, 6400, 12800];
    let mut semilla = 0x9E3779B97F4A7C15u64;
    let mut datos: Vec<(f64, f64)> = Vec::new();   // (ln ℓ, ln t_recovery)
    let mut datos_b: Vec<(f64, f64)> = Vec::new();  // (ln ℓ, ln t_bsgs)

    for &obj in &objetivos {
        let (a, b, p, l, gp) = curva_orden_primo(obj, &mut semilla);
        let secreto = 1 + azar(&mut semilla) % (l - 1);
        let gq = ec_mul(secreto, gp, a, p);
        let _ = b;

        let t0 = Instant::now();
        let x_rec = recovery_lhalf2(gp, gq, a, p, l);
        let t_rec = t0.elapsed().as_secs_f64();

        let t1 = Instant::now();
        let x_bsgs = bsgs(gp, gq, a, p, l);
        let t_bsgs = t1.elapsed().as_secs_f64();

        assert_eq!(x_rec, secreto, "recovery falló para ℓ={l}");
        assert_eq!(x_bsgs, secreto, "bsgs falló para ℓ={l}");

        let ratio = if t_bsgs > 0.0 { t_rec / t_bsgs } else { f64::INFINITY };
        println!("{:>8}  {:>12}  {:>14.3}  {:>14.3}  {:>10.0}",
                 l, p, t_rec * 1e3, t_bsgs * 1e3, ratio);
        datos.push(((l as f64).ln(), t_rec.max(1e-9).ln()));
        datos_b.push(((l as f64).ln(), t_bsgs.max(1e-9).ln()));
    }

    println!("\nAmbos recuperan el MISMO secreto (verificado con assert).");
    println!("Pendiente del coste en log-log (exponente empírico t ∝ ℓ^pendiente):");
    println!("  recovery L[1/2,2]:  {:.2}   (esperado ≈ 2  → Θ(ℓ²))", pendiente(&datos));
    println!("  BSGS            :   {:.2}   (esperado ≈ 0.5 → O(√ℓ))", pendiente(&datos_b));
    println!("\nConclusión: el 'L[1/2,2]' de este paquete crece como ℓ², peor que la fuerza");
    println!("bruta (ℓ) y mucho peor que BSGS (√ℓ). No es subexponencial ni útil a tamaño real.");
}

/// Pendiente por mínimos cuadrados de (x,y).
fn pendiente(d: &[(f64, f64)]) -> f64 {
    let n = d.len() as f64;
    let sx: f64 = d.iter().map(|p| p.0).sum();
    let sy: f64 = d.iter().map(|p| p.1).sum();
    let sxx: f64 = d.iter().map(|p| p.0 * p.0).sum();
    let sxy: f64 = d.iter().map(|p| p.0 * p.1).sum();
    (n * sxy - sx * sy) / (n * sxx - sx * sx)
}
