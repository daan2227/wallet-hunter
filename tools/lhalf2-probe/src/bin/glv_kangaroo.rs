//! ¿El endomorfismo GLV (λ) acelera el kangaroo EN INTERVALO? Medición empírica.
//!
//! Contexto: tu motor resuelve DLP en un intervalo acotado [0,W) (puzzles). La
//! negación (±P) sí ayuda (√2) porque equivale a NEGAR la distancia, que sigue
//! siendo pequeña. El endomorfismo λ manda d·P → (λd mod n)·P, y λ es de ~tamaño
//! del grupo, así que la "distancia" deja de ser pequeña: rompe la contabilidad.
//!
//! Este binario lo DEMUESTRA con números sobre una curva real j=0 (y²=x³+b, la
//! familia de secp256k1, la única con el endomorfismo barato φ(x,y)=(βx,y)=λ·P):
//!   1. Genera la curva, calcula β (mod p) y λ (mod ℓ) y VERIFICA φ(G)=λ·G.
//!   2. Mide cómo se dispersa {λ·k mod ℓ : k∈[0,W)}: cubre casi todo [0,ℓ), NO es
//!      un subintervalo → no se puede "plegar" el espacio de búsqueda con λ.
//!   3. Mide el coste del kangaroo en intervalo vs anchura W (ley ~√W) y de ahí
//!      el factor √2 que SÍ aporta la negación (plegar [0,W) en [0,W/2)).

use std::collections::HashMap;
use std::time::Instant;

// ───── aritmética modular F_p (u64 con productos u128) ─────
#[inline] fn addm(a: u64, b: u64, p: u64) -> u64 { ((a as u128 + b as u128) % p as u128) as u64 }
#[inline] fn subm(a: u64, b: u64, p: u64) -> u64 { (a + p - b % p) % p }
#[inline] fn mulm(a: u64, b: u64, p: u64) -> u64 { ((a as u128 * b as u128) % p as u128) as u64 }
fn powm(mut a: u64, mut e: u64, p: u64) -> u64 {
    let mut r = 1u64 % p; a %= p;
    while e > 0 { if e & 1 == 1 { r = mulm(r, a, p); } a = mulm(a, a, p); e >>= 1; } r
}
fn invm(a: u64, p: u64) -> u64 {
    let (mut t, mut nt) = (0i128, 1i128);
    let (mut r, mut nr) = (p as i128, (a % p) as i128);
    while nr != 0 { let q = r / nr; t -= q * nt; std::mem::swap(&mut t, &mut nt); r -= q * nr; std::mem::swap(&mut r, &mut nr); }
    let mut res = t % p as i128; if res < 0 { res += p as i128; } res as u64
}
fn legendre(a: u64, p: u64) -> u64 { powm(a % p, (p - 1) / 2, p) }
fn sqrt_3mod4(a: u64, p: u64) -> u64 { powm(a, (p + 1) / 4, p) }

// ───── curva y²=x³+b (a=0, j=0) ─────
type Pt = Option<(u64, u64)>;
fn ec_add(p1: Pt, p2: Pt, p: u64) -> Pt {
    let (x1, y1) = match p1 { Some(v) => v, None => return p2 };
    let (x2, y2) = match p2 { Some(v) => v, None => return p1 };
    if x1 == x2 && (y1 + y2) % p == 0 { return None; }
    let lam = if x1 == x2 && y1 == y2 {
        mulm(mulm(3, mulm(x1, x1, p), p), invm(mulm(2, y1, p), p), p) // a=0
    } else {
        mulm(subm(y2, y1, p), invm(subm(x2, x1, p), p), p)
    };
    let x3 = subm(subm(mulm(lam, lam, p), x1, p), x2, p);
    Some((x3, subm(mulm(lam, subm(x1, x3, p), p), y1, p)))
}
fn ec_mul(mut k: u64, mut pt: Pt, p: u64) -> Pt {
    let mut r: Pt = None;
    while k > 0 { if k & 1 == 1 { r = ec_add(r, pt, p); } pt = ec_add(pt, pt, p); k >>= 1; } r
}
fn orden_curva(b: u64, p: u64) -> u64 {
    let mut n = 1u64;
    for x in 0..p {
        let rhs = addm(mulm(mulm(x, x, p), x, p), b, p);
        if rhs == 0 { n += 1; } else if legendre(rhs, p) == 1 { n += 2; }
    }
    n
}
fn es_primo(n: u64) -> bool {
    if n < 2 { return false; } if n % 2 == 0 { return n == 2; }
    let mut d = 3; while d * d <= n { if n % d == 0 { return false; } d += 2; } true
}
fn generador(b: u64, p: u64) -> Pt {
    for x in 0..p {
        let rhs = addm(mulm(mulm(x, x, p), x, p), b, p);
        if rhs == 0 { return Some((x, 0)); }
        if legendre(rhs, p) == 1 { return Some((x, sqrt_3mod4(rhs, p))); }
    }
    None
}
fn azar(s: &mut u64) -> u64 { *s ^= *s << 13; *s ^= *s >> 7; *s ^= *s << 17; *s }

/// Raíz cúbica no trivial de 1 mod m (elemento de orden 3). Requiere m ≡ 1 (mod 3).
fn raiz_cubica_unidad(m: u64, s: &mut u64) -> u64 {
    loop {
        let r = 2 + azar(s) % (m - 2);
        let w = powm(r, (m - 1) / 3, m);
        if w != 1 { return w; }
    }
}

fn main() {
    let mut s = 0xDEADBEEFCAFEBABEu64;
    println!("GLV en kangaroo de INTERVALO: ¿ayuda λ? — medición empírica\n");

    // ── 1. curva j=0 real con endomorfismo, orden primo ℓ ≡ 1 (mod 3) ──
    // p ≡ 7 (mod 12): p≡3 mod4 (sqrt fácil) y p≡1 mod3 (existe β).
    let mut p = 1u64 << 18;
    while p % 12 != 7 { p += 1; }       // alinear a 7 (mod 12) antes de saltar de 12 en 12
    let (b, ell, g);
    'buscar: loop {
        if es_primo(p) {
            for _ in 0..2000 {
                let bb = 1 + azar(&mut s) % (p - 1);
                let l = orden_curva(bb, p);
                if es_primo(l) && l != p && l % 3 == 1 {
                    b = bb; ell = l; g = generador(bb, p); break 'buscar;
                }
            }
        }
        p += 12;
    }
    let gx = g.unwrap().0;
    println!("Curva  y² = x³ + {b}  sobre F_{p}");
    println!("Orden de grupo ℓ = {ell} (primo, ℓ≡1 mod 3 → existe λ)\n");

    // β (mod p) y λ (mod ℓ), eligiendo la raíz que casa con φ(G)=(βGx,Gy).
    let beta = raiz_cubica_unidad(p, &mut s);
    let lam0 = raiz_cubica_unidad(ell, &mut s);
    let phi_g = Some((mulm(beta, gx, p), g.unwrap().1)); // (β·x, y)
    let lambda = if ec_mul(lam0, g, p) == phi_g { lam0 }
                 else { let l2 = mulm(lam0, lam0, ell); assert_eq!(ec_mul(l2, g, p), phi_g, "φ(G) no es λ·G"); l2 };
    println!("Endomorfismo verificado:  φ(x,y)=(β·x, y) = λ·(x,y)");
    println!("  β = {beta}  (β²+β+1 ≡ 0 mod p: {})", addm(addm(mulm(beta, beta, p), beta, p), 1, p));
    println!("  λ = {lambda} (λ³ ≡ 1 mod ℓ: {}),  verificado φ(G)==λ·G\n", powm(lambda, 3, ell));

    // ── 2. el OBSTÁCULO: λ·[0,W) se dispersa por todo [0,ℓ), no es un intervalo ──
    let w: u64 = 4096.min(ell - 1);            // un intervalo pequeño [0,W)
    let bins = 64usize;                        // dividir [0,ℓ) en 64 cajas
    let mut cubiertas_int = [false; 64];       // dónde cae el propio [0,W)
    let mut cubiertas_lam = [false; 64];       // dónde cae {λk mod ℓ}
    let mut minv = u64::MAX; let mut maxv = 0u64;
    for k in 0..w {
        cubiertas_int[((k as u128 * bins as u128 / ell as u128) as usize).min(bins - 1)] = true;
        let v = mulm(lambda, k, ell);
        cubiertas_lam[((v as u128 * bins as u128 / ell as u128) as usize).min(bins - 1)] = true;
        minv = minv.min(v); maxv = maxv.max(v);
    }
    let c_int = cubiertas_int.iter().filter(|&&x| x).count();
    let c_lam = cubiertas_lam.iter().filter(|&&x| x).count();
    println!("Dispersión de λ sobre un intervalo [0,{w}) (ℓ dividido en {bins} cajas):");
    println!("  el propio [0,{w})  ocupa {c_int}/{bins} cajas  (un bloque contiguo, ~{:.1}% de [0,ℓ))", 100.0 * w as f64 / ell as f64);
    println!("  {{λ·k mod ℓ}}       ocupa {c_lam}/{bins} cajas  (disperso; rango real [{minv},{maxv}] ≈ todo [0,ℓ))");
    println!("  → λ NO lleva el intervalo a otro intervalo: no se puede encoger la búsqueda con λ.\n");

    // ── 3. coste del kangaroo en intervalo vs anchura W → ley √W y el √2 de la negación ──
    println!("Coste del kangaroo (Pollard lambda) en intervalo [0,W), media de {} ejecuciones:", 300);
    println!("{:>12}  {:>14}  {:>10}", "W", "pasos medios", "√W");
    println!("{}", "-".repeat(42));
    let anchuras: Vec<u64> = [1u64 << 10, 1 << 12, 1 << 14, 1 << 16]
        .iter().copied().filter(|&x| x < ell).collect();
    let mut log_w = Vec::new(); let mut log_pasos = Vec::new();
    let mut pasos_por_w: Vec<(u64, f64)> = Vec::new();
    let t0 = Instant::now();
    for &wd in &anchuras {
        let mut total = 0u64; let trials = 300u64;
        for _ in 0..trials {
            let secreto = azar(&mut s) % wd;
            let q = ec_mul(secreto, g, p);
            total += kangaroo_intervalo(g, q, p, ell, wd, &mut s, secreto);
        }
        let media = total as f64 / trials as f64;
        println!("{:>12}  {:>14.1}  {:>10.1}", wd, media, (wd as f64).sqrt());
        log_w.push((wd as f64).ln()); log_pasos.push(media.ln());
        pasos_por_w.push((wd, media));
    }
    println!("\nPendiente log-log de pasos vs W: {:.2}  (esperado 0.5 → coste ∝ √W)", pendiente(&log_w, &log_pasos));
    println!("(medición en {:.1}s)\n", t0.elapsed().as_secs_f64());

    // negación = plegar [0,W) en [0,W/2): ganancia = √(W)/√(W/2) = √2 ≈ 1.41
    println!("La NEGACIÓN (±P, la simetría que tu motor ya usa) pliega [0,W) en [0,W/2):");
    for i in 1..pasos_por_w.len() {
        let (wa, pa) = pasos_por_w[i - 1];
        let (wb, pb) = pasos_por_w[i];
        println!("  pasos(W={wb}) / pasos(W={wa}) = {:.2}  (W×{} → √ = {:.2}; negar media anchura ⇒ ÷√2)",
                 pb / pa, wb / wa, (wb as f64 / wa as f64).sqrt());
    }

    println!("\n── Conclusión ──");
    println!("• λ existe y es barato, PERO dispersa el intervalo por todo el grupo (parte 2):");
    println!("  no hay forma de usarlo para encoger [0,W), que es de lo que vive el kangaroo.");
    println!("• El coste es ∝ √W (parte 3). La única simetría que lo reduce en intervalo es la");
    println!("  NEGACIÓN (√2), y tu motor YA la usa. El endomorfismo GLV no añade nada aquí;");
    println!("  su √6≈2.45× es para rho de GRUPO COMPLETO, no para kangaroo en intervalo.");
}

/// Pollard lambda en [0,W): tendemos el rastro de la tame y la wild lo persigue.
/// Devuelve nº de pasos (sumas EC) hasta la colisión; verifica que recupera `secreto`.
fn kangaroo_intervalo(g: Pt, q: Pt, p: u64, ell: u64, w: u64, s: &mut u64, secreto: u64) -> u64 {
    // saltos = potencias de 2; salto medio ≈ √W/2 (óptimo del método).
    let kbits = (((64 - w.leading_zeros()) as u64) / 2 + 2).max(2);
    let saltos: Vec<u64> = (0..kbits).map(|i| 1u64 << i).collect();
    let saltos_pt: Vec<Pt> = saltos.iter().map(|&j| ec_mul(j, g, p)).collect(); // precomputado
    let nj = saltos.len() as u64;
    let presup = 12 * ((w as f64).sqrt() as u64 + 1); // pasos por manada antes de reintentar

    let mut pasos = 0u64;

    // tame: desde START=W (justo encima del intervalo), hacia arriba; guarda el rastro una vez
    let mut tabla: HashMap<(u64, u64), u64> = HashMap::new();
    let mut pos_t = w;
    let mut pt = ec_mul(pos_t, g, p);
    for _ in 0..presup {
        match pt { Some((x, y)) => { tabla.insert((x, y), pos_t); let i = (x % nj) as usize; pos_t += saltos[i]; pt = ec_add(pt, saltos_pt[i], p); pasos += 1; } None => break }
    }

    // wild: desde Q+off0·P; si no colisiona en el presupuesto, reintenta con otro off0.
    let mut off0 = 0u64;
    for _ in 0..64 {
        let mut off = off0;
        let mut pw = ec_add(q, ec_mul(off0, g, p), p);
        for _ in 0..presup {
            match pw {
                Some((x, y)) => {
                    if let Some(&pos_hit) = tabla.get(&(x, y)) {
                        // (secreto + off) ≡ pos_hit (mod ℓ) → secreto = pos_hit − off
                        let rec = subm(pos_hit % ell, off % ell, ell);
                        assert_eq!(rec, secreto, "colisión inconsistente (bug)");
                        return pasos;
                    }
                    let i = (x % nj) as usize; off += saltos[i]; pw = ec_add(pw, saltos_pt[i], p); pasos += 1;
                }
                None => break,
            }
        }
        off0 = 1 + azar(s) % (w.max(2)); // resiembra wild con desplazamiento aleatorio
    }
    panic!("kangaroo no colisionó (W={w}) — subir presupuesto");
}

fn pendiente(x: &[f64], y: &[f64]) -> f64 {
    let n = x.len() as f64;
    let sx: f64 = x.iter().sum(); let sy: f64 = y.iter().sum();
    let sxx: f64 = x.iter().map(|v| v * v).sum();
    let sxy: f64 = x.iter().zip(y).map(|(a, bb)| a * bb).sum();
    (n * sxy - sx * sy) / (n * sxx - sx * sx)
}
