//! Baby-step / Giant-step para el logaritmo discreto en un intervalo pequeño y
//! conocido, portado de bsgs.h a Rust puro.
//!
//! Dado P = k·G con k en [a,b], encuentra k de forma determinista. Con m ~ √W
//! (W = b-a+1): tabla baby { x(j·G) -> j } para j en [1,m); paso giant
//! Q_i = P - (a + i·m)·G, y si x(Q_i) está en la tabla con índice j entonces
//! k = a + i·m ± j, SIEMPRE comprobado con k·G == P antes de aceptarlo (un fallo
//! de tabla o colisión de x nunca devuelve una clave falsa, sólo "no encontrada").
//!
//! La aritmética EC viene de crate::ec (ya validada byte a byte). El formato del
//! estado de reanudación (74 bytes: i|inf|q65) y las cadenas de resultado se
//! conservan igual que el C++ para que Kotlin pueda persistir y reanudar.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::collections::BTreeMap;

use jni::objects::{JClass, JString};
use jni::sys::{jint, jlong, jstring};
use jni::JNIEnv;

use crate::ec::field::{self as f, Fe};
use crate::ec::group::{self, Jp};

const BSGS_HALLADO: i32 = 1;
const BSGS_NO: i32 = 0;
const BSGS_RANGO_GRANDE: i32 = -1;
const BSGS_ERROR: i32 = -2;

const VACIO: u32 = 0xFFFF_FFFF;

// ───────────────────────── helpers ─────────────────────────

#[inline]
fn mix(mut v: u64) -> u64 {
    v ^= v >> 33;
    v = v.wrapping_mul(0xff51afd7ed558ccd);
    v ^= v >> 33;
    v
}

/// k = base + off (big-endian). Devuelve false si k queda en 0 (no debería con off>0).
fn k_mas(base: &[u8; 32], off: u64, out: &mut [u8; 32]) -> bool {
    *out = *base;
    let mut carry = off as u128;
    let mut i = 31i32;
    while i >= 0 && carry != 0 {
        let s = out[i as usize] as u128 + (carry & 0xff);
        out[i as usize] = s as u8;
        carry = (carry >> 8) + (s >> 8);
        i -= 1;
    }
    true
}

/// k = base - off (big-endian). Devuelve false si se va por debajo de 0 o da 0.
fn k_menos(base: &[u8; 32], off: u64, out: &mut [u8; 32]) -> bool {
    *out = *base;
    let mut borrow = off as i128;
    let mut i = 31i32;
    while i >= 0 && borrow != 0 {
        let d = out[i as usize] as i128 - (borrow & 0xff);
        out[i as usize] = d as u8;
        borrow = (borrow >> 8) + if d < 0 { 1 } else { 0 };
        i -= 1;
    }
    if borrow != 0 {
        return false;
    }
    out.iter().any(|&b| b != 0)
}

/// ¿k·G == obj33? Comprobación final.
fn verifica(k: &[u8; 32], obj33: &[u8; 33]) -> bool {
    if k.iter().all(|&b| b == 0) {
        return false;
    }
    let jp = group::mul_g_be(k);
    match group::comprimir(&jp) {
        Some(p) => &p == obj33,
        None => false,
    }
}

/// Q = obj - a·G (Jacobiano). Devuelve (Jp, es_infinito). es_infinito ⇒ k==a.
fn menos_ag(obj: &Jp, a: &[u8; 32]) -> (Jp, bool) {
    if a.iter().all(|&b| b == 0) {
        return (obj.clone(), false);
    }
    let ag = group::mul_g_be(a);
    let (ax, ay) = match group::a_afin(&ag) {
        Some(v) => v,
        None => return (obj.clone(), false),
    };
    let neg_ay = f::sub(&f::ZERO, &ay);
    let q = group::sumar_afin(obj, &ax, &neg_ay);
    let inf = q.es_infinito();
    (q, inf)
}

/// x afín de un Jacobiano (ambas coordenadas), para serializar/estado.
fn a_afin_canon(q: &Jp) -> Option<(Fe, Fe)> {
    group::a_afin(q)
}

// ───────────────────────── tabla + contexto ─────────────────────────

struct Tabla {
    key: Vec<u64>,
    val: Vec<u32>,
    mask: u64,
}
impl Tabla {
    fn insertar(&mut self, xl: u64, j: u32) {
        let mut h = mix(xl) & self.mask;
        while self.val[h as usize] != VACIO {
            if self.key[h as usize] == xl {
                return;
            }
            h = (h + 1) & self.mask;
        }
        self.key[h as usize] = xl;
        self.val[h as usize] = j;
    }
    fn buscar(&self, xl: u64) -> Option<u32> {
        let mut h = mix(xl) & self.mask;
        while self.val[h as usize] != VACIO {
            if self.key[h as usize] == xl {
                return Some(self.val[h as usize]);
            }
            h = (h + 1) & self.mask;
        }
        None
    }
}

pub struct Ctx {
    t: Tabla,
    m: u64,
    big_m: u64,
    a32: [u8; 32],
    sx: Fe,
    neg_sy: Fe,
}

/// Construye la tabla baby + S=m·G. Devuelve el ctx o un código de error.
fn build(a32: &[u8; 32], b32: &[u8; 32], cap_bits: i32, run: &AtomicBool) -> Result<Ctx, i32> {
    // d = b - a (big-endian). Importa la anchura, no los extremos.
    let mut d = [0u8; 32];
    let mut borrow = 0i32;
    for i in (0..32).rev() {
        let v = b32[i] as i32 - a32[i] as i32 - borrow;
        borrow = (v < 0) as i32;
        d[i] = v as u8;
    }
    if borrow != 0 {
        return Err(BSGS_ERROR); // b < a
    }
    for i in 0..24 {
        if d[i] != 0 {
            return Err(BSGS_RANGO_GRANDE);
        }
    }
    let mut dw = 0u64;
    for i in 24..32 {
        dw = (dw << 8) | d[i] as u64;
    }
    if dw > (1u64 << 62) {
        return Err(BSGS_RANGO_GRANDE);
    }
    let w = dw + 1;
    let mut m = (w as f64).sqrt().ceil() as u64;
    if m < 1 {
        m = 1;
    }
    let cap = if cap_bits > 0 && cap_bits < 40 {
        1u64 << cap_bits
    } else {
        1u64 << 22
    };
    if m > cap {
        m = cap;
    }
    let big_m = (w + m - 1) / m;
    if big_m > (1u64 << 40) {
        return Err(BSGS_RANGO_GRANDE);
    }

    let mut cells = 4u64;
    while cells < m * 5 / 3 {
        cells <<= 1;
    }
    let mut t = Tabla {
        key: vec![0u64; cells as usize],
        val: vec![VACIO; cells as usize],
        mask: cells - 1,
    };

    // Baby: jG para j en [1,m), inversión por lotes de 1024.
    const CH: usize = 1024;
    let mut cur = Jp { x: f::GX, y: f::GY, z: f::ONE };
    let mut j: u64 = 1;
    while j < m {
        if !run.load(Ordering::Relaxed) {
            return Err(BSGS_NO);
        }
        let mut buf: Vec<Jp> = Vec::with_capacity(CH);
        let j0 = j;
        while j < m && buf.len() < CH {
            buf.push(cur.clone());
            if j == 1 {
                cur = group::doblar(&cur);
            } else {
                cur = group::sumar_g(&cur);
            }
            j += 1;
        }
        let n = buf.len();
        // producto prefijo de las z
        let mut pfx = vec![f::ZERO; n];
        pfx[0] = buf[0].z;
        for i in 1..n {
            pfx[i] = f::mul(&pfx[i - 1], &buf[i].z);
        }
        if f::es_cero(&pfx[n - 1]) {
            // algún z==0 (imposible para jG con j<m); saltar defensivamente
            continue;
        }
        let mut inv = f::inv(&pfx[n - 1]);
        for i in (0..n).rev() {
            let zi = if i > 0 {
                let d = f::mul(&inv, &pfx[i - 1]);
                inv = f::mul(&inv, &buf[i].z);
                d
            } else {
                inv
            };
            let z2 = f::sqr(&zi);
            let x = f::mul(&buf[i].x, &z2);
            t.insertar(x[0], (j0 as usize + i) as u32);
        }
    }

    // S = m·G afín.
    let mut m32 = [0u8; 32];
    for i in 0..8 {
        m32[31 - i] = (m >> (8 * i)) as u8;
    }
    let sjp = group::mul_g_be(&m32);
    let (sx, sy) = group::a_afin(&sjp).ok_or(BSGS_ERROR)?;
    let neg_sy = f::sub(&f::ZERO, &sy);

    Ok(Ctx { t, m, big_m, a32: *a32, sx, neg_sy })
}

// ───────────────────────── estado de reanudación ─────────────────────────

#[derive(Clone)]
struct Reanuda {
    valido: bool,
    i: u64,
    inf: u8,
    q: [u8; 65],
    confiable: bool,
    obj33: [u8; 33],
    m: u64,
    qj: Jp,
}
impl Reanuda {
    fn vacio() -> Reanuda {
        Reanuda {
            valido: false,
            i: 0,
            inf: 0,
            q: [0u8; 65],
            confiable: false,
            obj33: [0u8; 33],
            m: 0,
            qj: Jp::infinito(),
        }
    }
}

/// Serializa Q (Jacobiano) a estado afín q[65] (0x04 + x_be + y_be).
fn punto_a_estado(q: &Jp, re: &mut Reanuda) {
    let inf = q.es_infinito();
    re.inf = inf as u8;
    re.q = [0u8; 65];
    if inf {
        return;
    }
    if let Some((x, y)) = a_afin_canon(q) {
        re.q[0] = 0x04;
        re.q[1..33].copy_from_slice(&f::a_be32(&x));
        re.q[33..65].copy_from_slice(&f::a_be32(&y));
    }
}

/// 74 bytes -> hex de 148 dígitos.
fn estado_a_hex(re: &Reanuda) -> String {
    let mut b = [0u8; 74];
    for k in 0..8 {
        b[k] = (re.i >> (56 - 8 * k)) as u8;
    }
    b[8] = re.inf;
    b[9..74].copy_from_slice(&re.q);
    let mut h = String::with_capacity(148);
    for byte in &b {
        h.push_str(&format!("{:02x}", byte));
    }
    h
}

fn estado_desde_hex(h: &str, re: &mut Reanuda) -> bool {
    if h.len() != 148 {
        return false;
    }
    let bytes = h.as_bytes();
    let mut b = [0u8; 74];
    for k in 0..74 {
        let hi = hexval(bytes[2 * k]);
        let lo = hexval(bytes[2 * k + 1]);
        if hi < 0 || lo < 0 {
            return false;
        }
        b[k] = (hi * 16 + lo) as u8;
    }
    re.i = 0;
    for k in 0..8 {
        re.i = (re.i << 8) | b[k] as u64;
    }
    re.inf = b[8];
    re.q.copy_from_slice(&b[9..74]);
    re.valido = true;
    true
}

fn hexval(c: u8) -> i32 {
    match c {
        b'0'..=b'9' => (c - b'0') as i32,
        b'a'..=b'f' => (c - b'a' + 10) as i32,
        b'A'..=b'F' => (c - b'A' + 10) as i32,
        _ => -1,
    }
}

fn jp_desde_q65(q: &[u8; 65]) -> Jp {
    group::desde_sin_comprimir(q).unwrap_or_else(Jp::infinito)
}

// ───────────────────────── giant walk ─────────────────────────

/// Busca una pubkey reutilizando una tabla ya construida, con reanudación.
/// Devuelve (código, Option<clave>). pasos_max=0 ⇒ sin límite.
fn giant_ck(
    ctx: &Ctx,
    obj: &Jp,
    obj33: &[u8; 33],
    run: &AtomicBool,
    progress: &AtomicU64,
    re: Option<&mut Reanuda>,
    pasos_max: u64,
) -> (i32, Option<[u8; 32]>) {
    let m = ctx.m;
    let big_m = ctx.big_m;
    let a32 = &ctx.a32;

    let mut q;
    let mut i0 = 0u64;
    let mut reanudado = false;

    // ¿reanudar?
    if let Some(ref r) = re {
        if r.valido && r.confiable && r.i > 0 && r.i < big_m && r.m == m && &r.obj33 == obj33 {
            q = r.qj.clone();
            i0 = r.i;
            reanudado = true;
        } else if r.valido && r.i > 0 && r.i < big_m {
            let mut k = [0u8; 32];
            k_mas(a32, r.i * m, &mut k);
            let (qesp, inf_esp) = menos_ag(obj, &k);
            // comparar estado esperado con el guardado
            let mut qesp_re = Reanuda::vacio();
            punto_a_estado(&qesp, &mut qesp_re);
            if inf_esp == (r.inf != 0) && (inf_esp || qesp_re.q == r.q) {
                i0 = r.i;
                reanudado = true;
                q = if r.inf != 0 { Jp::infinito() } else { jp_desde_q65(&r.q) };
            } else {
                q = Jp::infinito();
            }
        } else {
            q = Jp::infinito();
        }
    } else {
        q = Jp::infinito();
    }

    if !reanudado {
        let (q0, inf) = menos_ag(obj, a32);
        if inf {
            if verifica(a32, obj33) {
                return (BSGS_HALLADO, Some(*a32));
            }
        }
        q = q0;
    }

    // puntero mutable al estado para guardar (si lo hay)
    let mut re = re;

    let guardar = |i: u64, q: &Jp, re: &mut Option<&mut Reanuda>| {
        if let Some(r) = re.as_mut() {
            r.valido = true;
            r.i = i;
            punto_a_estado(q, r);
            r.confiable = true;
            r.qj = q.clone();
            r.m = m;
            r.obj33 = *obj33;
        }
    };

    let mut i = i0;
    while i < big_m {
        if pasos_max != 0 && i - i0 >= pasos_max {
            guardar(i, &q, &mut re);
            return (BSGS_NO, None);
        }
        if !run.load(Ordering::Relaxed) {
            guardar(i, &q, &mut re);
            return (BSGS_NO, None);
        }
        let zz = q.es_infinito();
        let xa = if !zz { group::a_afin(&q).map(|(x, _)| x) } else { None };

        if zz {
            let mut k = [0u8; 32];
            if k_mas(a32, i * m, &mut k) && verifica(&k, obj33) {
                if let Some(r) = re.as_mut() {
                    r.valido = false;
                }
                return (BSGS_HALLADO, Some(k));
            }
        } else if let Some(xa) = xa {
            if let Some(jj) = ctx.t.buscar(xa[0]) {
                let jj = jj as u64;
                let mut k = [0u8; 32];
                if k_mas(a32, i * m + jj, &mut k) && verifica(&k, obj33) {
                    if let Some(r) = re.as_mut() {
                        r.valido = false;
                    }
                    return (BSGS_HALLADO, Some(k));
                }
                if i * m >= jj {
                    if k_mas(a32, i * m - jj, &mut k) && verifica(&k, obj33) {
                        if let Some(r) = re.as_mut() {
                            r.valido = false;
                        }
                        return (BSGS_HALLADO, Some(k));
                    }
                } else if k_menos(a32, jj - i * m, &mut k) && verifica(&k, obj33) {
                    if let Some(r) = re.as_mut() {
                        r.valido = false;
                    }
                    return (BSGS_HALLADO, Some(k));
                }
            }
        }

        // avanzar Q -= m·G, con recomposición en el caso degenerado.
        let degenerado = zz || matches!(xa, Some(x) if x == ctx.sx);
        if degenerado {
            let mut k = [0u8; 32];
            k_mas(a32, (i + 1) * m, &mut k);
            let (q2, inf2) = menos_ag(obj, &k);
            q = if !inf2 { q2 } else { Jp::infinito() };
        } else {
            q = group::sumar_afin(&q, &ctx.sx, &ctx.neg_sy);
        }
        progress.fetch_add(m, Ordering::Relaxed);
        i += 1;
    }
    if let Some(r) = re.as_mut() {
        r.valido = false;
    }
    (BSGS_NO, None)
}

// ───────────────────────── hex de pubkeys/rangos ─────────────────────────

/// hex -> bytes; devuelve los bytes o None si inválido.
fn hex_bytes(h: &str, maxb: usize) -> Option<Vec<u8>> {
    let b = h.as_bytes();
    if b.len() & 1 != 0 || b.len() / 2 > maxb {
        return None;
    }
    let mut out = Vec::with_capacity(b.len() / 2);
    for i in 0..b.len() / 2 {
        let hi = hexval(b[2 * i]);
        let lo = hexval(b[2 * i + 1]);
        if hi < 0 || lo < 0 {
            return None;
        }
        out.push((hi * 16 + lo) as u8);
    }
    Some(out)
}

/// hex de hasta 64 chars -> 32 bytes big-endian alineado a la derecha.
fn hex_be32(h: &str) -> Option<[u8; 32]> {
    if h.len() > 64 {
        return None;
    }
    let mut buf = String::with_capacity(64);
    for _ in 0..(64 - h.len()) {
        buf.push('0');
    }
    buf.push_str(h);
    let v = hex_bytes(&buf, 32)?;
    let mut out = [0u8; 32];
    out.copy_from_slice(&v);
    Some(out)
}

/// Parsea una pubkey hex (33 o 65 bytes) a (Jp, obj33). None si inválida.
fn parse_pub(pub_bytes: &[u8]) -> Option<(Jp, [u8; 33])> {
    let jp = match pub_bytes.len() {
        33 => group::descomprimir(pub_bytes)?,
        65 => group::desde_sin_comprimir(pub_bytes)?,
        _ => return None,
    };
    let obj33 = group::comprimir(&jp)?;
    Some((jp, obj33))
}

// ───────────────────────── estado global single-target ─────────────────────────

static BS_RUN: AtomicBool = AtomicBool::new(false);
static BS_DONE: AtomicBool = AtomicBool::new(false);
static BS_COUNT: AtomicU64 = AtomicU64::new(0);
static BS_RET: AtomicI32 = AtomicI32::new(0);
static BS_PRIV: Mutex<String> = Mutex::new(String::new());
static BS_TH: Mutex<Option<std::thread::JoinHandle<()>>> = Mutex::new(None);

fn lk<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
fn hexstr(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        s.push_str(&format!("{:02x}", x));
    }
    s
}
fn jgetstr(env: &mut JNIEnv, j: &JString) -> String {
    env.get_string(j).map(|s| s.into()).unwrap_or_default()
}
fn jret(env: &JNIEnv, s: &str) -> jstring {
    env.new_string(s).map(|j| j.into_raw()).unwrap_or(std::ptr::null_mut())
}

fn bs_stop_join() {
    BS_RUN.store(false, Ordering::SeqCst);
    if let Some(h) = lk(&BS_TH).take() {
        let _ = h.join();
    }
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_bsgsStart(
    mut env: JNIEnv,
    _c: JClass,
    pub_s: JString,
    ini_s: JString,
    fin_s: JString,
    cap_bits: jint,
) {
    bs_stop_join();
    let ps = jgetstr(&mut env, &pub_s);
    let is = jgetstr(&mut env, &ini_s);
    let fs = jgetstr(&mut env, &fin_s);
    let pubv = hex_bytes(&ps, 65);
    let a = hex_be32(&is);
    let b = hex_be32(&fs);
    BS_COUNT.store(0, Ordering::SeqCst);
    BS_DONE.store(false, Ordering::SeqCst);
    BS_RET.store(0, Ordering::SeqCst);
    *lk(&BS_PRIV) = String::new();

    let (pubv, a, b) = match (pubv, a, b) {
        (Some(p), Some(a), Some(b)) if p.len() == 33 || p.len() == 65 => (p, a, b),
        _ => {
            BS_RET.store(BSGS_ERROR, Ordering::SeqCst);
            BS_DONE.store(true, Ordering::SeqCst);
            return;
        }
    };
    let cap = cap_bits as i32;
    BS_RUN.store(true, Ordering::SeqCst);
    let h = std::thread::spawn(move || {
        let r = match build(&a, &b, cap, &BS_RUN) {
            Ok(ctx) => match parse_pub(&pubv) {
                Some((obj, obj33)) => {
                    let (rc, key) = giant_ck(&ctx, &obj, &obj33, &BS_RUN, &BS_COUNT, None, 0);
                    if rc == BSGS_HALLADO {
                        if let Some(k) = key {
                            *lk(&BS_PRIV) = hexstr(&k);
                        }
                    }
                    rc
                }
                None => BSGS_ERROR,
            },
            Err(code) => code,
        };
        BS_RET.store(r, Ordering::SeqCst);
        BS_DONE.store(true, Ordering::SeqCst);
    });
    *lk(&BS_TH) = Some(h);
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_bsgsStop(_env: JNIEnv, _c: JClass) {
    bs_stop_join();
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_bsgsCount(_env: JNIEnv, _c: JClass) -> jlong {
    BS_COUNT.load(Ordering::Relaxed) as jlong
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_bsgsResult(env: JNIEnv, _c: JClass) -> jstring {
    let mut r = String::new();
    if BS_DONE.load(Ordering::Relaxed) {
        match BS_RET.load(Ordering::Relaxed) {
            BSGS_HALLADO => r = lk(&BS_PRIV).clone(),
            BSGS_NO => r = "NOT_FOUND".into(),
            BSGS_RANGO_GRANDE => r = "RANGE_TOO_BIG".into(),
            _ => r = "ERROR".into(),
        }
    }
    jret(&env, &r)
}

// ───────────────────────── estado global multi-objetivo ─────────────────────────

const BM_TROZO: u64 = 4096;
const BM_HECHA: &str = "DONE";

static BM_RUN: AtomicBool = AtomicBool::new(false);
static BM_DONE: AtomicBool = AtomicBool::new(false);
static BM_COUNT: AtomicU64 = AtomicU64::new(0);
static BM_TOTAL: AtomicI32 = AtomicI32::new(0);
static BM_HECHAS: AtomicI32 = AtomicI32::new(0);
static BM_STATUS: AtomicI32 = AtomicI32::new(0);
static BM_RES: Mutex<String> = Mutex::new(String::new());
static BM_ESTADOS: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());
static BM_TH: Mutex<Option<std::thread::JoinHandle<()>>> = Mutex::new(None);

fn bm_stop_join() {
    BM_RUN.store(false, Ordering::SeqCst);
    if let Some(h) = lk(&BM_TH).take() {
        let _ = h.join();
    }
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_bsgsMultiStart(
    mut env: JNIEnv,
    _c: JClass,
    pubs_s: JString,
    ini_s: JString,
    fin_s: JString,
    cap_bits: jint,
    estados_s: JString,
) {
    bm_stop_join();
    let pubs = jgetstr(&mut env, &pubs_s);
    let is = jgetstr(&mut env, &ini_s);
    let fs = jgetstr(&mut env, &fin_s);
    let es = jgetstr(&mut env, &estados_s);
    let a = hex_be32(&is);
    let b = hex_be32(&fs);

    BM_COUNT.store(0, Ordering::SeqCst);
    BM_TOTAL.store(0, Ordering::SeqCst);
    BM_HECHAS.store(0, Ordering::SeqCst);
    BM_DONE.store(false, Ordering::SeqCst);
    BM_STATUS.store(0, Ordering::SeqCst);
    {
        *lk(&BM_RES) = String::new();
        let mut estados = lk(&BM_ESTADOS);
        estados.clear();
        for linea in es.split(|c| c == '\n' || c == '\r') {
            if let Some(bar) = linea.find('|') {
                estados.insert(linea[..bar].to_string(), linea[bar + 1..].to_string());
            }
        }
    }
    let (a, b) = match (a, b) {
        (Some(a), Some(b)) => (a, b),
        _ => {
            BM_STATUS.store(BSGS_ERROR, Ordering::SeqCst);
            BM_DONE.store(true, Ordering::SeqCst);
            return;
        }
    };
    let cap = cap_bits as i32;
    BM_RUN.store(true, Ordering::SeqCst);

    let h = std::thread::spawn(move || {
        let lst: Vec<String> = pubs
            .split(|c| c == '\n' || c == '\r')
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .collect();
        BM_TOTAL.store(lst.len() as i32, Ordering::SeqCst);

        let ctx = match build(&a, &b, cap, &BM_RUN) {
            Ok(c) => Arc::new(c),
            Err(code) => {
                BM_STATUS.store(
                    if code == BSGS_RANGO_GRANDE { BSGS_RANGO_GRANDE } else { BSGS_ERROR },
                    Ordering::SeqCst,
                );
                BM_DONE.store(true, Ordering::SeqCst);
                return;
            }
        };

        let hw = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2);
        let mut nt = hw.clamp(1, 8);
        if nt > lst.len() {
            nt = lst.len().max(1);
        }
        let lst = Arc::new(lst);
        let idx = Arc::new(AtomicUsize::new(0));
        let mut ws = Vec::new();
        for _ in 0..nt {
            let ctx = Arc::clone(&ctx);
            let lst = Arc::clone(&lst);
            let idx = Arc::clone(&idx);
            ws.push(std::thread::spawn(move || {
                loop {
                    if !BM_RUN.load(Ordering::Relaxed) {
                        break;
                    }
                    let i = idx.fetch_add(1, Ordering::Relaxed);
                    if i >= lst.len() {
                        break;
                    }
                    let pubhex = &lst[i];
                    if let Some(pubv) = hex_bytes(pubhex, 65) {
                        if let Some((obj, obj33)) = parse_pub(&pubv) {
                            let mut re = Reanuda::vacio();
                            let mut hecha = false;
                            {
                                let estados = lk(&BM_ESTADOS);
                                if let Some(st) = estados.get(pubhex) {
                                    if st == BM_HECHA {
                                        hecha = true;
                                    } else {
                                        estado_desde_hex(st, &mut re);
                                    }
                                }
                            }
                            let mut rc = BSGS_NO;
                            let mut clave: Option<[u8; 32]> = None;
                            while !hecha {
                                let (r, k) = giant_ck(
                                    &ctx, &obj, &obj33, &BM_RUN, &BM_COUNT, Some(&mut re), BM_TROZO,
                                );
                                rc = r;
                                clave = k;
                                if r != BSGS_NO {
                                    break;
                                }
                                let mut estados = lk(&BM_ESTADOS);
                                if !re.valido {
                                    estados.insert(pubhex.clone(), BM_HECHA.to_string());
                                    break;
                                }
                                estados.insert(pubhex.clone(), estado_a_hex(&re));
                                if !BM_RUN.load(Ordering::Relaxed) {
                                    break;
                                }
                            }
                            if rc == BSGS_HALLADO {
                                if let Some(k) = clave {
                                    let mut estados = lk(&BM_ESTADOS);
                                    estados.remove(pubhex);
                                    drop(estados);
                                    let mut res = lk(&BM_RES);
                                    res.push_str(pubhex);
                                    res.push('|');
                                    res.push_str(&hexstr(&k));
                                    res.push('\n');
                                }
                            }
                        }
                    }
                    BM_HECHAS.fetch_add(1, Ordering::Relaxed);
                }
            }));
        }
        for w in ws {
            let _ = w.join();
        }
        BM_DONE.store(true, Ordering::SeqCst);
    });
    *lk(&BM_TH) = Some(h);
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_bsgsMultiStop(_env: JNIEnv, _c: JClass) {
    bm_stop_join();
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_bsgsMultiInfo(env: JNIEnv, _c: JClass) -> jstring {
    let st = if !BM_DONE.load(Ordering::Relaxed) {
        "running"
    } else {
        match BM_STATUS.load(Ordering::Relaxed) {
            BSGS_RANGO_GRANDE => "range_too_big",
            BSGS_ERROR => "error",
            _ => "done",
        }
    };
    let mut out = format!(
        "{}\t{}\t{}\t{}\n",
        st,
        BM_HECHAS.load(Ordering::Relaxed),
        BM_TOTAL.load(Ordering::Relaxed),
        BM_COUNT.load(Ordering::Relaxed)
    );
    {
        let res = lk(&BM_RES);
        out.push_str(&res);
        let estados = lk(&BM_ESTADOS);
        for (k, v) in estados.iter() {
            out.push_str("E\t");
            out.push_str(k);
            out.push('\t');
            out.push_str(v);
            out.push('\n');
        }
    }
    jret(&env, &out)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Resuelve un log discreto conocido en un rango pequeño.
    #[test]
    fn bsgs_resuelve_rango_conocido() {
        // k = 0x12345 dentro de [0x10000, 0x20000].
        let k_real: u64 = 0x12345;
        let mut kb = [0u8; 32];
        for i in 0..8 {
            kb[31 - i] = (k_real >> (8 * i)) as u8;
        }
        let obj = group::mul_g_be(&kb);
        let obj33 = group::comprimir(&obj).unwrap();
        let a = hex_be32("10000").unwrap();
        let b = hex_be32("20000").unwrap();
        let run = AtomicBool::new(true);
        let ctx = build(&a, &b, 0, &run).expect("build");
        let prog = AtomicU64::new(0);
        let (rc, key) = giant_ck(&ctx, &obj, &obj33, &run, &prog, None, 0);
        assert_eq!(rc, BSGS_HALLADO);
        assert_eq!(key.unwrap(), kb);
    }

    // Reanudación: trocear en pasos y continuar desde el estado serializado.
    #[test]
    fn bsgs_reanuda_por_trozos() {
        let k_real: u64 = 0x1abcd;
        let mut kb = [0u8; 32];
        for i in 0..8 {
            kb[31 - i] = (k_real >> (8 * i)) as u8;
        }
        let obj = group::mul_g_be(&kb);
        let obj33 = group::comprimir(&obj).unwrap();
        let a = hex_be32("10000").unwrap();
        let b = hex_be32("20000").unwrap();
        let run = AtomicBool::new(true);
        let ctx = build(&a, &b, 0, &run).expect("build");
        let prog = AtomicU64::new(0);

        // Troceamos de 4 pasos y serializamos/deserializamos el estado por hex.
        let mut re = Reanuda::vacio();
        let mut encontrado = None;
        for _ in 0..100000 {
            let (rc, key) = giant_ck(&ctx, &obj, &obj33, &run, &prog, Some(&mut re), 4);
            if rc == BSGS_HALLADO {
                encontrado = key;
                break;
            }
            if rc == BSGS_NO && !re.valido {
                break; // barrido completo sin hallar (no debería)
            }
            // round-trip por hex (como lo persistiría Kotlin), perdiendo confiable
            let hx = estado_a_hex(&re);
            let mut re2 = Reanuda::vacio();
            assert!(estado_desde_hex(&hx, &mut re2));
            re = re2; // confiable=false: fuerza la verificación del estado
        }
        assert_eq!(encontrado.unwrap(), kb);
    }
}
