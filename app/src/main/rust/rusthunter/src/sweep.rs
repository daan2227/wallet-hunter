//! Barrido de semillas en segundo plano, común a todos los audits de RNG débil.
//! Reproduce el patrón del C++: estado global por modelo (corriendo/cancel/hechas/
//! total/resultado) y una función que lanza N hilos sobre [ini,fin) sin bloquear.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering::Relaxed};

/// Estado de un barrido (equivale a los `g_xx_*` atómicos del C++).
pub struct Sweep {
    running: AtomicBool,
    cancel: AtomicBool,
    hechas: AtomicU64,
    total: AtomicU64,
    resultado: AtomicI64,
}

impl Sweep {
    pub const fn new() -> Self {
        Sweep {
            running: AtomicBool::new(false),
            cancel: AtomicBool::new(false),
            hechas: AtomicU64::new(0),
            total: AtomicU64::new(0),
            resultado: AtomicI64::new(-1),
        }
    }
    pub fn detener(&self) { self.cancel.store(true, Relaxed); }
    pub fn corriendo(&self) -> bool { self.running.load(Relaxed) }
    pub fn hechas(&self) -> i64 { self.hechas.load(Relaxed) as i64 }
    pub fn total(&self) -> i64 { self.total.load(Relaxed) as i64 }
    pub fn resultado(&self) -> i64 { self.resultado.load(Relaxed) }
}

/// Lanza el barrido de [ini,fin) con `hilos` hilos en segundo plano. `gen(seed, buf)`
/// rellena la entropía candidata en `buf` (longitud = tamaño objetivo). No bloquea.
pub fn lanzar<G>(st: &'static Sweep, objetivo: Vec<u8>, ini: u64, fin: u64, hilos: i32, gen: G)
where
    G: Fn(u64, &mut [u8]) + Sync + Send + 'static,
{
    st.cancel.store(false, Relaxed);
    st.hechas.store(0, Relaxed);
    st.resultado.store(-1, Relaxed);
    st.total.store(fin - ini, Relaxed);
    st.running.store(true, Relaxed);
    std::thread::spawn(move || {
        let nh = hilos.clamp(1, 32) as u64;
        let paso = (fin - ini + nh - 1) / nh;
        std::thread::scope(|scope| {
            for t in 0..nh {
                let a = ini + t * paso;
                let b = (a + paso).min(fin);
                if a >= b { break; }
                let obj = &objetivo;
                let genr = &gen;
                scope.spawn(move || {
                    let r = recorrer(obj, a, b, &st.cancel, &st.hechas, genr);
                    if r >= 0 {
                        st.resultado.store(r, Relaxed);
                        st.cancel.store(true, Relaxed);
                    }
                });
            }
        });
        st.running.store(false, Relaxed);
    });
}

/// Recorre [ini,fin): devuelve la semilla (>=0), -1 si no aparece, -2 si se canceló.
fn recorrer<G: Fn(u64, &mut [u8])>(
    obj: &[u8], ini: u64, fin: u64, cancel: &AtomicBool, hechas: &AtomicU64, gen: &G,
) -> i64 {
    let n = obj.len();
    let mut buf = [0u8; 64];
    let mut lote: u64 = 0;
    let mut s = ini;
    while s < fin {
        lote += 1;
        if lote & 0x3FFFF == 0 {
            hechas.fetch_add(0x40000, Relaxed);
            if cancel.load(Relaxed) { return -2; }
        }
        gen(s, &mut buf[..n]);
        if buf[..n] == *obj {
            hechas.fetch_add(lote & 0x3FFFF, Relaxed);
            return s as i64;
        }
        s += 1;
    }
    hechas.fetch_add(lote & 0x3FFFF, Relaxed);
    -1
}

/// Decodifica hex (ignora espacios; acepta mayúsculas/minúsculas). None si es inválido.
pub fn de_hex(s: &str) -> Option<Vec<u8>> {
    let t: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if t.len() % 2 != 0 { return None; }
    let mut v = Vec::with_capacity(t.len() / 2);
    let mut i = 0;
    while i < t.len() {
        let hi = (t[i] as char).to_digit(16)?;
        let lo = (t[i + 1] as char).to_digit(16)?;
        v.push((hi * 16 + lo) as u8);
        i += 2;
    }
    Some(v)
}
