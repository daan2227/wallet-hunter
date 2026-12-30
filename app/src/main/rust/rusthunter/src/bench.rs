//! Banco de medición del núcleo EC (sólo en tests; sin dependencias externas).
//!
//! No es una prueba de correctitud —de eso se encargan los tests de cada módulo—
//! sino un cronómetro para comparar antes/después de una optimización. Corre en
//! release para que las cifras valgan:
//!
//!     cargo test --release --lib bench -- --nocapture --ignored
//!
//! Va marcado `#[ignore]` para que `cargo test` normal (correctitud) no lo arrastre.
//!
//! En el teléfono (ARM, que es donde corre el motor) se mide con el binario
//! `bench_android` (ver tools/bench-android/README). La lógica es la misma
//! `run()`; aquí sólo la envuelve un `#[test]` para el host x86.

use crate::ec::field::{self as f, Fe};
use crate::ec::group;
use std::hint::black_box;
use std::time::Instant;

fn azar(s: &mut u64) -> u64 { *s ^= *s << 13; *s ^= *s >> 7; *s ^= *s << 17; *s }
fn fe_azar(s: &mut u64) -> Fe {
    // reduce un valor de 256 bits al cuerpo usando la propia mul (vale como generador).
    let a = [azar(s), azar(s), azar(s), azar(s)];
    f::mul(&a, &f::ONE)
}

/// Mide `iters` repeticiones de `op` y devuelve millones de operaciones por segundo.
fn mops(nombre: &str, iters: u64, mut op: impl FnMut()) {
    // calentamiento
    for _ in 0..(iters / 10).max(1) { op(); }
    let t = Instant::now();
    for _ in 0..iters { op(); }
    let s = t.elapsed().as_secs_f64();
    let mops = (iters as f64 / s) / 1e6;
    let ns = s * 1e9 / iters as f64;
    println!("  {nombre:<16} {mops:>10.2} Mop/s   {ns:>8.2} ns/op");
}

#[test]
#[ignore]
fn bench() { run(); }

/// Cuerpo del banco de medición. Público para poder llamarlo desde el binario
/// `bench_android` (cross-compilado a ARM) además de desde el test del host.
pub fn run() {
    let mut s = 0x243F6A8885A308D3u64;
    let a = fe_azar(&mut s);
    let b = fe_azar(&mut s);

    println!("\n=== Banco EC (release) ===");
    // Aritmética de cuerpo
    {
        let mut x = a;
        mops("field::add", 50_000_000, || { x = f::add(black_box(&x), black_box(&b)); });
    }
    {
        let mut x = a;
        mops("field::mul", 20_000_000, || { x = f::mul(black_box(&x), black_box(&b)); });
    }
    {
        let mut x = a;
        mops("field::sqr", 20_000_000, || { x = f::sqr(black_box(&x)); });
    }
    {
        let mut x = a;
        mops("field::inv", 200_000, || { x = f::inv(black_box(&x)); });
    }

    // Cuerpo 5×52 (candidato). Las conversiones quedan FUERA del bucle: medimos la
    // operación pura, como se usará dentro del grupo (Jp lleva Fe5 entre operaciones).
    {
        use crate::ec::field5 as f5;
        let a5 = f5::to5(&a);
        let b5 = f5::to5(&b);
        {
            let mut x = a5;
            mops("field5::mul5", 20_000_000, || { x = f5::mul5(black_box(&x), black_box(&b5)); });
        }
        {
            let mut x = a5;
            mops("field5::sqr5", 20_000_000, || { x = f5::sqr5(black_box(&x)); });
        }
        {
            let mut x = a5;
            mops("field5::add5", 50_000_000, || { x = f5::add5(black_box(&x), black_box(&b5)); });
        }
    }

    // Grupo (coordenadas Jacobianas)
    let g = group::mul_g_be(&{ let mut k = [0u8; 32]; k[31] = 7; k });
    {
        let mut p = g;
        mops("group::doblar", 5_000_000, || { p = group::doblar(black_box(&p)); });
    }
    {
        let mut p = g;
        mops("group::sumar_g", 5_000_000, || { p = group::sumar_g(black_box(&p)); });
    }
    {
        // k·G completo (una derivación de clave pública). k variable para que no se pliegue.
        let mut k = [0u8; 32];
        let mut cnt = 0u64;
        mops("group::mul_g_be", 50_000, || {
            cnt = cnt.wrapping_add(1);
            k[24..].copy_from_slice(&cnt.to_be_bytes());
            black_box(group::mul_g_be(black_box(&k)));
        });
    }
    println!("===========================\n");
}
