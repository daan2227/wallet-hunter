//! Motor de escaneo (hunting) portado de hunter_jni.cpp a Rust puro.
//!
//! Estado global compartido, tres modos (BIP39/PUZZLE/RAWKEY), bloom + índice de
//! 9 bytes mapeado en memoria, carga de CSV/.bin, hilos de trabajo y las ~35
//! funciones JNI del motor. Los kernels EC usan `crate::ec` (campo a mano); se
//! porta el truco de inversión por lotes para puzzle/raw. No usa NEON: el modo
//! BIP39 es más lento que el C++ (decisión aceptada: Rust puro total).

#![allow(dead_code)]

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, RwLock};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use jni::objects::{GlobalRef, JClass, JIntArray, JString};
use jni::sys::{jboolean, jdouble, jint, jlong, jstring, JNI_VERSION_1_6};
use jni::{JNIEnv, JavaVM};

use crate::ec::field::{self as f, Fe};
use crate::ec::{group, scalar};
use crate::hashes::{hash160, sha256d};
use crate::{address, bip32, bip39, encoding};

// ───────────────────────── constantes ─────────────────────────
const HASH160_BYTES: usize = 20;
const MAX_THREADS: usize = 16;
const LOCAL_BATCH: usize = 128;
const MAX_CSV_ROWS: u64 = 120_000_000;
const JAC_BATCH: i64 = 16000;
const ESC_M: i64 = 512;
pub(crate) const ESC_GRUPO: i64 = 2 * ESC_M + 1;
const MAX_CANARIOS: usize = 16;
const COINC_TOPE: usize = 200;
const I9_REG: usize = 9;

/// Rutas BIP44/49/84/86 (modo BIP39). Índices usados por RUTAS: 0,5,6,8.
const PATHS: [&str; 9] = [
    "m/44'/0'/0'/0/0", "m/44'/0'/0'/0/1", "m/44'/0'/0'/0/2", "m/44'/0'/0'/0/3",
    "m/44'/0'/0'/0/4", "m/49'/0'/0'/0/0", "m/84'/0'/0'/0/0", "m/44'/0'/0'/1/0",
    "m/86'/0'/0'/0/0",
];

/// beta: raíz cúbica de 1 mod p (endomorfismo), limbs LE.
const ESC_BETA: Fe = [
    0xc1396c28719501ee, 0x9cf0497512f58995, 0x6e64479eac3434e9, 0x7ae96a2b657c0710,
];
/// lambda en big-endian (para reconstruir la privada de un hallazgo raw).
const ESC_LAMBDA_BE: [u8; 32] = [
    0x53, 0x63, 0xad, 0x4c, 0xc0, 0x5c, 0x30, 0xe0, 0xa5, 0x26, 0x1c, 0x02, 0x88, 0x12, 0x64, 0x5a,
    0x12, 0x2e, 0x22, 0xea, 0x20, 0x81, 0x66, 0x78, 0xdf, 0x02, 0x96, 0x7c, 0x1b, 0x23, 0xbd, 0x72,
];

// ───────────────────────── estado atómico ─────────────────────────
static COUNT: AtomicI64 = AtomicI64::new(0);
static FOUND: AtomicI64 = AtomicI64::new(0);
static RUNNING: AtomicBool = AtomicBool::new(false);
static STOP: AtomicBool = AtomicBool::new(false);
static STOPPING: AtomicBool = AtomicBool::new(false);
static ARRANCANDO: AtomicBool = AtomicBool::new(false);
static LOADING: AtomicBool = AtomicBool::new(false);
static CSV_LOADED: AtomicBool = AtomicBool::new(false);
static WPS_BITS: AtomicU64 = AtomicU64::new(0);
static CPU_LIMIT: AtomicI32 = AtomicI32::new(100);
static BATCH_SIZE: AtomicI32 = AtomicI32::new(1);
static BIP39_PATHS: AtomicI32 = AtomicI32::new(3);
static NTHREADS: AtomicI32 = AtomicI32::new(6);
static MODE: AtomicI32 = AtomicI32::new(0);
static SEQUENTIAL: AtomicI32 = AtomicI32::new(0);
static SEQ_EN_CURSO: AtomicI32 = AtomicI32::new(0);
static SEQ_AGOTADO: AtomicI32 = AtomicI32::new(0);
static RANGO_COMPLETO: AtomicI32 = AtomicI32::new(0);
static OBJETIVO_HALLADO: AtomicI32 = AtomicI32::new(0);
static HAS_TARGET: AtomicBool = AtomicBool::new(false);
static START_TIME: AtomicI64 = AtomicI64::new(0);
static LAST_COUNT: AtomicI64 = AtomicI64::new(0);
static LAST_WPS_T: AtomicI64 = AtomicI64::new(0);
static USE_AFFINITY: AtomicBool = AtomicBool::new(false);

// ───────────────────────── estado con cerrojo ─────────────────────────
static LOG: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
static POR_GUARDAR: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
static LOAD_STATUS: Mutex<String> = Mutex::new(String::new());
static WORKERS: Mutex<Vec<JoinHandle<()>>> = Mutex::new(Vec::new());
static BIG_CORES: Mutex<(Vec<i32>, i32)> = Mutex::new((Vec::new(), 0));

struct Matches {
    lista: VecDeque<String>,
    total: u64,
    repetidas: u64,
}
static MATCHES: Mutex<Matches> = Mutex::new(Matches { lista: VecDeque::new(), total: 0, repetidas: 0 });

struct SeqState {
    pos: [u8; 32],
    en_vuelo: BTreeMap<[u8; 32], i32>,
    last_key: [u8; 32],
}
static SEQ: Mutex<SeqState> =
    Mutex::new(SeqState { pos: [0; 32], en_vuelo: BTreeMap::new(), last_key: [0; 32] });

#[derive(Clone)]
struct RangeCfg {
    start: [u8; 32],
    end: [u8; 32],
    diff: [u8; 32],
    bits: i32,
    mask: u8,
}
static RANGE: Mutex<RangeCfg> =
    Mutex::new(RangeCfg { start: [0; 32], end: [0; 32], diff: [0; 32], bits: 0, mask: 0 });

static TARGET: Mutex<[u8; 20]> = Mutex::new([0; 20]);

struct CanState {
    pref: [u32; MAX_CANARIOS],
    h160: [[u8; 20]; MAX_CANARIOS],
    n: usize,
    hallados: Vec<String>,
}
static CAN: Mutex<CanState> =
    Mutex::new(CanState { pref: [0; MAX_CANARIOS], h160: [[0; 20]; MAX_CANARIOS], n: 0, hallados: Vec::new() });

// dataset (sólo se reemplaza con el motor parado; los workers clonan el Arc)
static DATASET: RwLock<Option<Arc<Dataset>>> = RwLock::new(None);

// callback a Java
static VM: OnceLock<JavaVM> = OnceLock::new();
static ENGINE_CLS: OnceLock<GlobalRef> = OnceLock::new();

thread_local! {
    static TIPO_HALLADO: std::cell::Cell<i32> = const { std::cell::Cell::new(-1) };
}

fn lk<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
fn ahora_seg() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}
fn add_log(msg: impl Into<String>) {
    let mut g = lk(&LOG);
    g.push_front(msg.into());
    while g.len() > 200 {
        g.pop_back();
    }
}
fn set_load_status(s: impl Into<String>) {
    *lk(&LOAD_STATUS) = s.into();
}

// ───────────────────────── bloom ─────────────────────────
struct Bloom {
    bits: Vec<u8>,
    nbits: u64,
}
#[inline]
fn bloom_rango(v: u64, nbits: u64) -> u64 {
    (((v as u128) * (nbits as u128)) >> 64) as u64
}
#[inline]
fn mix(mut v: u64, k: u64) -> u64 {
    v ^= v >> 33;
    v = v.wrapping_mul(k);
    v ^= v >> 33;
    v
}
impl Bloom {
    fn create(n_entries: u64) -> Bloom {
        let nbits = n_entries.saturating_mul(10);
        let nbytes = ((nbits + 7) / 8) as usize;
        let bits = vec![0u8; nbytes];
        Bloom { bits, nbits }
    }
    #[inline]
    fn idxs(&self, h: &[u8]) -> [u64; 4] {
        let r = |off: usize, k: u64| {
            let v = u64::from_le_bytes(h[off..off + 8].try_into().unwrap());
            bloom_rango(mix(v, k), self.nbits)
        };
        [
            r(0, 0xff51afd7ed558ccd),
            r(4, 0xc4ceb9fe1a85ec53),
            r(8, 0x9e3779b97f4a7c15),
            r(12, 0x6c62272e07bb0142),
        ]
    }
    fn set(&mut self, h160: &[u8]) {
        if self.nbits == 0 {
            return;
        }
        for i in self.idxs(h160) {
            self.bits[(i >> 3) as usize] |= 1 << (i & 7);
        }
    }
    #[inline]
    fn check(&self, h160: &[u8]) -> bool {
        if self.nbits == 0 {
            return true;
        }
        for i in self.idxs(h160) {
            if self.bits[(i >> 3) as usize] & (1 << (i & 7)) == 0 {
                return false;
            }
        }
        true
    }
}

// ───────────────────────── índice de 9 bytes (mmap) ─────────────────────────
struct Indice9 {
    map: memmap2::Mmap,
    n: u64,
    bloom: Vec<u64>,
    nbloques: u64,
    por_tipo: [u64; 10],
}
#[inline]
fn i9_mezcla(mut v: u64) -> u64 {
    v ^= v >> 33;
    v = v.wrapping_mul(0xff51afd7ed558ccd);
    v ^= v >> 33;
    v = v.wrapping_mul(0xc4ceb9fe1a85ec53);
    v ^= v >> 33;
    v
}
#[inline]
fn i9_hash(tipo: u8, p8: &[u8]) -> u64 {
    let v = u64::from_le_bytes(p8[..8].try_into().unwrap());
    i9_mezcla(v ^ ((tipo as u64 + 1).wrapping_mul(0x9E3779B97F4A7C15)))
}
#[inline]
fn i9_grupo_bloom(tipo: u8) -> u8 {
    if tipo <= 1 {
        0
    } else {
        tipo
    }
}
impl Indice9 {
    fn d(&self) -> &[u8] {
        &self.map
    }
    fn bloque(&self, h: u64) -> usize {
        8 * (((h as u128 * self.nbloques as u128) >> 64) as usize)
    }
    fn bloom_poner(&mut self, h: u64) {
        let base = self.bloque(h);
        let g = i9_mezcla(h.wrapping_add(0x632BE59BD9B4E019));
        for k in 0..6 {
            let bit = ((g >> (9 * k)) & 511) as usize;
            self.bloom[base + (bit >> 6)] |= 1u64 << (bit & 63);
        }
    }
    fn bloom_ver(&self, h: u64) -> bool {
        let base = self.bloque(h);
        let g = i9_mezcla(h.wrapping_add(0x632BE59BD9B4E019));
        for k in 0..6 {
            let bit = ((g >> (9 * k)) & 511) as usize;
            if self.bloom[base + (bit >> 6)] & (1u64 << (bit & 63)) == 0 {
                return false;
            }
        }
        true
    }
    fn bsearch(&self, tipo: u8, hash8: &[u8]) -> i64 {
        let d = self.d();
        let mut key = [0u8; I9_REG];
        key[0] = tipo;
        key[1..9].copy_from_slice(&hash8[..8]);
        let (mut lo, mut hi) = (0i64, self.n as i64 - 1);
        while lo <= hi {
            let m = (lo + hi) >> 1;
            let off = m as usize * I9_REG;
            let c = d[off..off + I9_REG].cmp(&key[..]);
            match c {
                std::cmp::Ordering::Equal => return m,
                std::cmp::Ordering::Less => lo = m + 1,
                std::cmp::Ordering::Greater => hi = m - 1,
            }
        }
        -1
    }
    fn buscar_h160(&self, hash: &[u8]) -> (i64, i32) {
        if !self.bloom_ver(i9_hash(0, hash)) {
            return (-1, -1);
        }
        let r = self.bsearch(0, hash);
        if r >= 0 {
            return (r, 0);
        }
        let r = self.bsearch(1, hash);
        if r >= 0 {
            return (r, 1);
        }
        (-1, -1)
    }
    fn buscar(&self, tipo: u8, hash: &[u8]) -> i64 {
        if !self.bloom_ver(i9_hash(i9_grupo_bloom(tipo), hash)) {
            return -1;
        }
        self.bsearch(tipo, hash)
    }
}
fn i9_parece(d: &[u8]) -> bool {
    let len = d.len();
    if len < I9_REG || len % I9_REG != 0 {
        return false;
    }
    if len >= 8 {
        let n = u64::from_le_bytes(d[..8].try_into().unwrap());
        if n != 0 && 8u64.saturating_add(n.saturating_mul(20)) == len as u64 {
            return false; // formato viejo
        }
    }
    let n = (len / I9_REG) as u64;
    let paso = if n > 2000 { n / 2000 } else { 1 };
    let mut prev: Option<&[u8]> = None;
    let mut i = 0u64;
    while i < n {
        let off = i as usize * I9_REG;
        let r = &d[off..off + I9_REG];
        if r[0] > 3 && r[0] != 9 {
            return false;
        }
        if let Some(p) = prev {
            if p.cmp(r) == std::cmp::Ordering::Greater {
                return false;
            }
        }
        prev = Some(r);
        i += paso;
    }
    true
}
fn i9_abrir(ruta: &str) -> Option<Indice9> {
    let file = std::fs::File::open(ruta).ok()?;
    let map = unsafe { memmap2::Mmap::map(&file).ok()? };
    if !i9_parece(&map) {
        return None;
    }
    let n = (map.len() / I9_REG) as u64;
    let mut nbloques = (n * 16 + 511) / 512;
    if nbloques == 0 {
        nbloques = 1;
    }
    let bloom = vec![0u64; (nbloques * 8) as usize];
    let mut x = Indice9 { map, n, bloom, nbloques, por_tipo: [0; 10] };
    for i in 0..n {
        let off = i as usize * I9_REG;
        let tipo = x.map[off];
        x.por_tipo[if (tipo as usize) < 10 { tipo as usize } else { 9 }] += 1;
        let h = i9_hash(i9_grupo_bloom(tipo), &x.map[off + 1..off + 9]);
        x.bloom_poner(h);
    }
    Some(x)
}

// ───────────────────────── dataset ─────────────────────────
struct Dataset {
    h160: Vec<u8>, // ordenado, 20 bytes/entrada
    total: u64,
    xonly: Vec<u8>, // 32 bytes/entrada
    total_tr: u64,
    bloom: Bloom,
    bloom_tr: Bloom,
    i9: Option<Indice9>,
}
impl Dataset {
    /// Busca un hash160 de clave pública (P2PKH o P2WPKH). Fija TIPO_HALLADO.
    fn bsearch_h160(&self, t: &[u8]) -> i64 {
        if let Some(i9) = &self.i9 {
            let (r, tipo) = i9.buscar_h160(t);
            if r >= 0 {
                TIPO_HALLADO.with(|c| c.set(tipo));
            }
            return r;
        }
        TIPO_HALLADO.with(|c| c.set(-1));
        if !self.bloom.check(t) {
            return -1;
        }
        let (mut lo, mut hi) = (0i64, self.total as i64 - 1);
        while lo <= hi {
            let m = (lo + hi) >> 1;
            let off = m as usize * HASH160_BYTES;
            match self.h160[off..off + HASH160_BYTES].cmp(t) {
                std::cmp::Ordering::Equal => return m,
                std::cmp::Ordering::Less => lo = m + 1,
                std::cmp::Ordering::Greater => hi = m - 1,
            }
        }
        -1
    }
    fn buscar_p2sh(&self, script_h160: &[u8]) -> i64 {
        if let Some(i9) = &self.i9 {
            let r = i9.buscar(2, script_h160);
            if r >= 0 {
                TIPO_HALLADO.with(|c| c.set(2));
            }
            return r;
        }
        let r = self.bsearch_h160(script_h160);
        if r >= 0 {
            TIPO_HALLADO.with(|c| c.set(2));
        }
        r
    }
    fn buscar_p2tr(&self, xonly32: &[u8]) -> i64 {
        if let Some(i9) = &self.i9 {
            let r = i9.buscar(3, xonly32);
            if r >= 0 {
                TIPO_HALLADO.with(|c| c.set(3));
            }
            return r;
        }
        if self.xonly.is_empty() {
            return -1;
        }
        if !self.bloom_tr.check(xonly32) {
            return -1;
        }
        let (mut lo, mut hi) = (0i64, self.total_tr as i64 - 1);
        while lo <= hi {
            let m = (lo + hi) >> 1;
            let off = m as usize * 32;
            match self.xonly[off..off + 32].cmp(xonly32) {
                std::cmp::Ordering::Equal => return m,
                std::cmp::Ordering::Less => lo = m + 1,
                std::cmp::Ordering::Greater => hi = m - 1,
            }
        }
        -1
    }
}

// ───────────────────────── dirección -> hash160 ─────────────────────────
const BC32: &[u8; 32] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";
fn b32val(c: u8) -> i32 {
    let c = c.to_ascii_lowercase();
    BC32.iter().position(|&x| x == c).map(|p| p as i32).unwrap_or(-1)
}
fn bech32_checksum_ok(d38: &[u8]) -> bool {
    const G: [u32; 5] = [0x3b6a57b2, 0x26508e6d, 0x1ea119fa, 0x3d4233dd, 0x2a1462b3];
    let mut v = vec![3u8, 3, 0, 2, 3, 0];
    v.extend_from_slice(d38);
    let mut chk: u32 = 1;
    for &x in &v {
        let b = (chk >> 25) as u8;
        chk = ((chk & 0x1ffffff) << 5) ^ x as u32;
        for j in 0..5 {
            if (b >> j) & 1 != 0 {
                chk ^= G[j];
            }
        }
    }
    chk == 1
}
pub(crate) fn bech32_to_h160(a: &str, out: &mut [u8; 20]) -> bool {
    let b = a.as_bytes();
    if b.len() != 42 || &b[..4] != b"bc1q" {
        return false;
    }
    let mut d = [0u8; 38];
    for i in 0..38 {
        let v = b32val(b[4 + i]);
        if v < 0 {
            return false;
        }
        d[i] = v as u8;
    }
    if !bech32_checksum_ok(&d) {
        return false;
    }
    let (mut acc, mut bits, mut idx) = (0u32, 0i32, 0usize);
    for i in 0..32 {
        if idx >= 20 {
            break;
        }
        acc = (acc << 5) | d[i] as u32;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out[idx] = ((acc >> bits) & 0xFF) as u8;
            idx += 1;
        }
    }
    idx == 20
}
fn base58_to_h160(a: &str, out: &mut [u8; 20]) -> bool {
    if a.len() < 25 || a.len() > 35 {
        return false;
    }
    let raw = match encoding::base58_decode(a) {
        Some(r) if r.len() <= 25 => r,
        _ => return false,
    };
    let mut r = [0u8; 25];
    r[25 - raw.len()..].copy_from_slice(&raw);
    let h = sha256d(&r[..21]);
    if h[..4] != r[21..25] {
        return false;
    }
    if r[0] != 0x00 && r[0] != 0x05 {
        return false;
    }
    out.copy_from_slice(&r[1..21]);
    true
}
fn addr_to_h160(a: &str, out: &mut [u8; 20]) -> bool {
    let b = a.as_bytes();
    if b.is_empty() {
        return false;
    }
    if b.len() >= 4 && &b[..4] == b"bc1q" {
        return bech32_to_h160(a, out);
    }
    if b.len() >= 3 && &b[..3] == b"bc1" {
        return false;
    }
    base58_to_h160(a, out)
}

// ───────────────────────── dirección de un hallazgo ─────────────────────────
fn h160_a_p2pkh(h: &[u8; 20]) -> String {
    address::p2pkh(h, false)
}
fn h160_a_bech32(h: &[u8; 20]) -> String {
    address::p2wpkh(h, false)
}
fn h160_a_p2sh(h: &[u8; 20]) -> String {
    address::p2sh_p2wpkh(h, false)
}
fn xonly_a_p2tr(x: &[u8; 32]) -> String {
    address::p2tr_de_salida(x, false)
}

// ───────────────────────── utilidades de bytes ─────────────────────────
fn hex_to_bytes32(hex: &str) -> [u8; 32] {
    let mut out = [0u8; 32];
    let hb = hex.as_bytes();
    let hlen = hb.len();
    let mut i = 0;
    while i < hlen && i < 64 {
        let c = hb[hlen - 1 - i];
        let v = match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'f' => c - b'a' + 10,
            b'A'..=b'F' => c - b'A' + 10,
            _ => 0,
        };
        if i % 2 == 0 {
            out[31 - i / 2] |= v;
        } else {
            out[31 - i / 2] |= v << 4;
        }
        i += 1;
    }
    out
}
fn be_hex(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 2);
    for &x in b {
        s.push_str(&format!("{x:02x}"));
    }
    s
}
/// out = out + add (big-endian, con acarreo).
fn be_add_small(out: &mut [u8; 32], add: u64) {
    let mut carry = add as u128;
    let mut i = 31i32;
    while i >= 0 && carry != 0 {
        let s = out[i as usize] as u128 + (carry & 0xFF);
        out[i as usize] = (s & 0xFF) as u8;
        carry = (carry >> 8) + (s >> 8);
        i -= 1;
    }
}
/// (a - b, borrow) en big-endian.
fn be_sub(a: &[u8; 32], b: &[u8; 32]) -> ([u8; 32], bool) {
    let mut d = [0u8; 32];
    let mut borrow = 0i32;
    for i in (0..32).rev() {
        let x = a[i] as i32 - b[i] as i32 - borrow;
        if x < 0 {
            d[i] = (x + 256) as u8;
            borrow = 1;
        } else {
            d[i] = x as u8;
            borrow = 0;
        }
    }
    (d, borrow != 0)
}

// ───────────────────────── rango / RNG ─────────────────────────
fn precompute_range(cfg: &mut RangeCfg) {
    let (diff, _) = be_sub(&cfg.end, &cfg.start);
    cfg.diff = diff;
    cfg.bits = 0;
    cfg.mask = 0;
    for i in 0..32 {
        if diff[i] != 0 {
            let mut bits = (31 - i) as i32 * 8;
            let mut b = diff[i];
            while b != 0 {
                bits += 1;
                b >>= 1;
            }
            cfg.bits = bits;
            let bits_in_top = bits % 8;
            cfg.mask = if bits_in_top == 0 { 0xFF } else { ((1u16 << bits_in_top) - 1) as u8 };
            break;
        }
    }
}
struct Xr128 {
    s0: u64,
    s1: u64,
}
impl Xr128 {
    fn nuevo() -> Xr128 {
        let mut b = [0u8; 16];
        let _ = getrandom::getrandom(&mut b);
        let mut s0 = u64::from_le_bytes(b[0..8].try_into().unwrap());
        let mut s1 = u64::from_le_bytes(b[8..16].try_into().unwrap());
        if s0 == 0 {
            s0 = 0xdeadbeefcafe;
        }
        if s1 == 0 {
            s1 = 0x123456789abc;
        }
        Xr128 { s0, s1 }
    }
    #[inline]
    fn next(&mut self) -> u64 {
        let mut s1 = self.s0;
        let s0 = self.s1;
        self.s0 = s0;
        s1 ^= s1 << 23;
        s1 ^= s1 >> 17;
        s1 ^= s0;
        s1 ^= s0 >> 26;
        self.s1 = s1;
        s0.wrapping_add(s1)
    }
}
fn gen_privkey_fast(out: &mut [u8; 32], rng: &mut Xr128, cfg: &RangeCfg) {
    if cfg.bits <= 0 {
        *out = cfg.start;
        return;
    }
    let range_bytes = ((cfg.bits + 7) / 8) as usize;
    let top_idx = 32usize.saturating_sub(range_bytes);
    for _ in 0..8 {
        *out = [0u8; 32];
        let mut i = 31i32;
        while i >= top_idx as i32 {
            let r = rng.next();
            let mut j = 0;
            while j < 8 && (i - j) >= top_idx as i32 {
                out[(i - j) as usize] = (r >> (j * 8)) as u8;
                j += 1;
            }
            i -= 8;
        }
        out[top_idx] &= cfg.mask;
        if out[..].cmp(&cfg.diff[..]) != std::cmp::Ordering::Greater {
            break;
        }
    }
    let mut carry = 0i32;
    for i in (0..32).rev() {
        let s = out[i] as i32 + cfg.start[i] as i32 + carry;
        out[i] = (s & 0xFF) as u8;
        carry = s >> 8;
    }
    if out[..].cmp(&cfg.end[..]) == std::cmp::Ordering::Greater {
        *out = cfg.end;
    }
}

// ───────────────────────── escáner EC por lotes ─────────────────────────
pub(crate) struct EscTabla {
    gx: Vec<Fe>, // índices 1..=ESC_M
    gy: Vec<Fe>,
    sx: Fe,
    sy: Fe,
}
pub(crate) fn esc_tabla_crear() -> EscTabla {
    let m = ESC_M as usize;
    let mut pts: Vec<group::Jp> = Vec::with_capacity(m + 1);
    pts.push(group::Jp { x: f::GX, y: f::GY, z: f::ONE }); // G
    pts.push(group::doblar(&pts[0])); // 2G
    for i in 2..m {
        let p = group::sumar_g(&pts[i - 1]);
        pts.push(p);
    }
    // pts[m] = 2*(m*G) + G  (= ESC_GRUPO*G)
    let d = group::doblar(&pts[m - 1]);
    pts.push(group::sumar_g(&d));
    let mut gx = vec![f::ZERO; m + 1];
    let mut gy = vec![f::ZERO; m + 1];
    for i in 0..m {
        let (x, y) = group::a_afin(&pts[i]).expect("tabla iG");
        gx[i + 1] = x;
        gy[i + 1] = y;
    }
    let (sx, sy) = group::a_afin(&pts[m]).expect("tabla sG");
    EscTabla { gx, gy, sx, sy }
}

#[inline]
fn pub33(x: &Fe, impar: bool) -> [u8; 33] {
    let mut p = [0u8; 33];
    p[0] = if impar { 0x03 } else { 0x02 };
    p[1..33].copy_from_slice(&f::a_be32(x));
    p
}
#[inline]
fn emite(x: &Fe, impar: bool, j: i32, v: i32, f: &mut dyn FnMut(&[u8; 20], i32, i32)) {
    let p = pub33(x, impar);
    let h = hash160(&p);
    f(&h, j, v);
}
/// Las seis claves de un punto: k, -k, λk, -λk, λ²k, -λ²k (endomorfismo).
#[inline]
fn emite_seis(x: &Fe, impar: bool, j: i32, f: &mut dyn FnMut(&[u8; 20], i32, i32)) {
    let bx = f::mul(x, &ESC_BETA);
    let t = f::add(x, &bx);
    let b2x = f::sub(&f::ZERO, &t); // -x - βx = β²x
    emite(x, impar, j, 0, f);
    emite(x, !impar, j, 1, f);
    emite(&bx, impar, j, 2, f);
    emite(&bx, !impar, j, 3, f);
    emite(&b2x, impar, j, 4, f);
    emite(&b2x, !impar, j, 5, f);
}

/// Un grupo simétrico alrededor de (cx,cy); avanza el centro a +ESC_GRUPO*G.
/// Devuelve false si el denominador es 0 (centro justo en ±iG): el llamador
/// recurre al cálculo clave a clave. seis=false: sólo la clave de cada punto.
pub(crate) fn esc_grupo(
    t: &EscTabla,
    cx: &mut Fe,
    cy: &mut Fe,
    seis: bool,
    f: &mut dyn FnMut(&[u8; 20], i32, i32),
) -> bool {
    let m = ESC_M as usize;
    let n = m + 1;
    let mut dx = vec![f::ZERO; n];
    for i in 1..=m {
        dx[i - 1] = f::sub(&t.gx[i], cx);
    }
    dx[m] = f::sub(&t.sx, cx);
    // producto prefijo
    let mut pfx = vec![f::ZERO; n];
    pfx[0] = dx[0];
    for i in 1..n {
        pfx[i] = f::mul(&pfx[i - 1], &dx[i]);
    }
    if f::es_cero(&pfx[n - 1]) {
        return false;
    }
    let mut inv = f::inv(&pfx[n - 1]);
    let mut sig_x = f::ZERO;
    let mut sig_y = f::ZERO;
    for i in (0..n).rev() {
        let di = if i > 0 {
            let d = f::mul(&inv, &pfx[i - 1]);
            inv = f::mul(&inv, &dx[i]);
            d
        } else {
            inv
        };
        let (qx, qy) = if i == m { (&t.sx, &t.sy) } else { (&t.gx[i + 1], &t.gy[i + 1]) };
        // C + Q
        let l = f::mul(&f::sub(qy, cy), &di);
        let l2 = f::sqr(&l);
        let x3 = f::sub(&f::sub(&l2, cx), qx);
        let y3 = f::sub(&f::mul(&l, &f::sub(cx, &x3)), cy);
        if i == m {
            sig_x = x3;
            sig_y = y3;
            continue;
        }
        let j = (i + 1) as i32;
        if seis {
            emite_seis(&x3, y3[0] & 1 == 1, j, f);
        } else {
            emite(&x3, y3[0] & 1 == 1, j, 0, f);
        }
        // C - Q (misma inversa, -qy)
        let l = f::mul(&f::add(qy, cy), &di);
        let l2 = f::sqr(&l);
        let x3 = f::sub(&f::sub(&l2, cx), qx);
        let y3 = f::sub(&f::mul(&l, &f::sub(&x3, cx)), cy);
        if seis {
            emite_seis(&x3, y3[0] & 1 == 1, -j, f);
        } else {
            emite(&x3, y3[0] & 1 == 1, -j, 0, f);
        }
    }
    // el centro
    if seis {
        emite_seis(cx, cy[0] & 1 == 1, 0, f);
    } else {
        emite(cx, cy[0] & 1 == 1, 0, 0, f);
    }
    *cx = sig_x;
    *cy = sig_y;
    true
}

/// Clave privada de un hallazgo raw: centro kc, desplazamiento j, variante v.
pub(crate) fn esc_clave(kc: &[u8; 32], j: i32, v: i32) -> Option<[u8; 32]> {
    let base = scalar::de_be32(kc);
    let mut s = if j == 0 {
        base
    } else if j > 0 {
        scalar::add_mod(&base, &[j as u64, 0, 0, 0])
    } else {
        scalar::sub_mod(&base, &[(-j) as u64, 0, 0, 0])
    };
    let lam = scalar::de_be32(&ESC_LAMBDA_BE);
    for _ in 0..(v / 2) {
        s = scalar::mul_mod(&s, &lam);
    }
    if v & 1 == 1 {
        s = scalar::sub_mod(&f::ZERO, &s);
    }
    if scalar::es_cero(&s) {
        return None;
    }
    Some(scalar::a_be32(&s))
}

// ───────────────────────── guardar hallazgo + callback ─────────────────────────
fn coinc_add(s: &str) -> bool {
    let mut g = lk(&MATCHES);
    g.total += 1;
    if g.lista.iter().any(|x| x == s) {
        g.repetidas += 1;
        return false;
    }
    g.lista.push_back(s.to_string());
    while g.lista.len() > COINC_TOPE {
        g.lista.pop_front();
    }
    true
}
fn entregar_al_baul(linea: &str) -> bool {
    let vm = match VM.get() {
        Some(v) => v,
        None => return false,
    };
    let cls = match ENGINE_CLS.get() {
        Some(c) => c,
        None => return false,
    };
    let mut env = match vm.attach_current_thread() {
        Ok(e) => e,
        Err(_) => return false,
    };
    let js = match env.new_string(linea) {
        Ok(s) => s,
        Err(_) => return false,
    };
    let clsj = unsafe { JClass::from_raw(cls.as_raw()) };
    let r = env.call_static_method(
        &clsj,
        "alHallar",
        "(Ljava/lang/String;)Z",
        &[(&js).into()],
    );
    match r {
        Ok(v) => v.z().unwrap_or(false),
        Err(_) => {
            env.exception_clear().ok();
            false
        }
    }
}
fn save_match(privhex: &str, addr: &str, wif: &str, extra: &str) {
    let full = format!("MATCH|ADDR:{addr}|BTC:0|WIF:{wif}|HEX:{privhex}");
    if !coinc_add(&full) {
        return;
    }
    let linea = format!("{extra} ADDR:{addr} BTC:0.00000000 WIF:{wif}");
    if !entregar_al_baul(&linea) {
        lk(&POR_GUARDAR).push_back(linea);
    }
    add_log(format!("MATCH! {addr} 0 BTC"));
}
fn wif_de(key: &[u8; 32]) -> String {
    encoding::wif_encode(key, true, false)
}

// ───────────────────────── canarios (modo puzzle) ─────────────────────────
fn canario_check(h160: &[u8; 20], base: &[u8; 32], idx: i64) {
    let nc = { lk(&CAN).n };
    if nc == 0 {
        return;
    }
    let pre = u32::from_le_bytes(h160[..4].try_into().unwrap());
    let mut g = lk(&CAN);
    for k in 0..g.n {
        if pre == g.pref[k] && h160 == &g.h160[k] {
            let mut pk = *base;
            be_add_small(&mut pk, idx as u64);
            if g.hallados.len() < 256 {
                let s = format!("{}:{}", be_hex(h160), be_hex(&pk));
                g.hallados.push(s);
            }
        }
    }
}

// ───────────────────────── afinidad ─────────────────────────
fn set_thread_affinity(idx: usize) {
    if !USE_AFFINITY.load(Ordering::Relaxed) {
        return;
    }
    let (cores, n) = {
        let g = lk(&BIG_CORES);
        (g.0.clone(), g.1)
    };
    if n <= 0 || cores.is_empty() {
        return;
    }
    let core = cores[idx % n as usize];
    if core < 0 {
        return;
    }
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        libc::CPU_ZERO(&mut set);
        libc::CPU_SET(core as usize, &mut set);
        libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set);
    }
}
fn throttle(work_ms: f64) {
    let cpu = CPU_LIMIT.load(Ordering::Relaxed);
    if cpu < 100 {
        let sl = work_ms * (100.0 - cpu as f64) / cpu as f64;
        if sl > 0.5 {
            std::thread::sleep(Duration::from_millis(sl as u64));
        }
    }
}

// ───────────────────────── mnemónico ─────────────────────────
fn gen_mnemonic() -> String {
    let mut ent = [0u8; 16];
    let _ = getrandom::getrandom(&mut ent);
    let h = crate::hashes::sha256(&ent);
    let mut bits = [0u8; 132];
    let mut bi = 0;
    for i in 0..16 {
        for b in (0..8).rev() {
            bits[bi] = (ent[i] >> b) & 1;
            bi += 1;
        }
    }
    for b in (4..8).rev() {
        bits[bi] = (h[0] >> b) & 1;
        bi += 1;
    }
    let mut out = String::with_capacity(120);
    for w in 0..12 {
        let mut idx = 0usize;
        for b in 0..11 {
            idx = (idx << 1) | bits[w * 11 + b] as usize;
        }
        if w > 0 {
            out.push(' ');
        }
        out.push_str(crate::bip39_words::PALABRAS[idx % 2048]);
    }
    out
}

// ───────────────────────── workers ─────────────────────────
fn worker_bip39(idx: usize, ds: Arc<Dataset>) {
    set_thread_affinity(idx);
    let tiene_i9 = ds.i9.is_some();
    const RUTAS: [(i32, i32, usize); 4] = [(1, 44, 0), (2, 84, 6), (4, 49, 5), (8, 86, 8)];
    while !STOP.load(Ordering::Relaxed) {
        let t0 = Instant::now();
        let mut local_done = 0i64;
        for _ in 0..LOCAL_BATCH {
            if STOP.load(Ordering::Relaxed) {
                break;
            }
            let mn = gen_mnemonic();
            let seed = bip39::semilla_de_frase(&mn);
            let paths = BIP39_PATHS.load(Ordering::Relaxed);
            for &(bit, purpose, pi) in RUTAS.iter() {
                if paths & bit == 0 {
                    continue;
                }
                let key = match bip32::derive_path(&seed, PATHS[pi]) {
                    Some(k) if scalar::seckey_valida(&k) => k,
                    _ => continue,
                };
                let jp = group::mul_g_be(&key);
                let p33 = match group::comprimir(&jp) {
                    Some(p) => p,
                    None => continue,
                };
                let mut ix = -1i64;
                if purpose == 86 {
                    let mut internal = [0u8; 32];
                    internal.copy_from_slice(&p33[1..33]);
                    if let Some(sal) = address::taproot_salida_xonly(&internal) {
                        ix = ds.buscar_p2tr(&sal);
                    }
                } else {
                    let h160 = hash160(&p33);
                    if purpose == 49 {
                        let mut red = [0u8; 22];
                        red[0] = 0x00;
                        red[1] = 0x14;
                        red[2..].copy_from_slice(&h160);
                        let scr = hash160(&red);
                        ix = ds.buscar_p2sh(&scr);
                    } else {
                        ix = ds.bsearch_h160(&h160);
                    }
                }
                local_done += 1;
                if ix >= 0 {
                    FOUND.fetch_add(1, Ordering::Relaxed);
                    let t = TIPO_HALLADO.with(|c| c.get());
                    let h160b = hash160(&p33);
                    let addr = if pi == 5 {
                        h160_a_p2sh(&h160b)
                    } else if pi == 8 {
                        let mut internal = [0u8; 32];
                        internal.copy_from_slice(&p33[1..33]);
                        match address::taproot_salida_xonly(&internal) {
                            Some(sal) => xonly_a_p2tr(&sal),
                            None => continue,
                        }
                    } else if t == 1 || (t < 0 && pi == 6) {
                        h160_a_bech32(&h160b)
                    } else {
                        h160_a_p2pkh(&h160b)
                    };
                    let wif = wif_de(&key);
                    let pkhex = be_hex(&key);
                    let check = if tiene_i9 { " CHECK:8-byte-index" } else { "" };
                    let extra = format!("SEED:{mn} PATH:{} PRIV:{pkhex}{check}", PATHS[pi]);
                    save_match(&pkhex, &addr, &wif, &extra);
                }
            }
        }
        COUNT.fetch_add(local_done, Ordering::Relaxed);
        throttle(t0.elapsed().as_secs_f64() * 1000.0);
    }
}

fn worker_puzzle(idx: usize, ds: Arc<Dataset>, cfg: RangeCfg, has_target: bool, target: [u8; 20], tabla: Arc<EscTabla>) {
    set_thread_affinity(idx);
    let tiene_i9 = ds.i9.is_some();
    let csv = CSV_LOADED.load(Ordering::Relaxed);
    let mut rng = Xr128::nuevo();
    while !STOP.load(Ordering::Relaxed) {
        let t0 = Instant::now();
        let mut cur_batch = BATCH_SIZE.load(Ordering::Relaxed) as i64;
        if cur_batch < 1 {
            cur_batch = 1;
        }
        if cur_batch > JAC_BATCH {
            cur_batch = JAC_BATCH;
        }
        // clave base: aleatoria o secuencial
        let mut privkey = [0u8; 32];
        let mut inicio_lote = [0u8; 32];
        let secuencial = SEQUENTIAL.load(Ordering::Relaxed) != 0;
        if secuencial {
            let mut sq = lk(&SEQ);
            privkey = sq.pos;
            if SEQ_AGOTADO.load(Ordering::Relaxed) != 0 || privkey[..].cmp(&cfg.end[..]) == std::cmp::Ordering::Greater {
                SEQ_AGOTADO.store(1, Ordering::Relaxed);
                let ultimo = SEQ_EN_CURSO.load(Ordering::Relaxed) == 0;
                drop(sq);
                if ultimo && !STOP.load(Ordering::Relaxed) {
                    RANGO_COMPLETO.store(1, Ordering::Relaxed);
                    add_log("Block done: range scanned end to end");
                    parar_motor();
                }
                break;
            }
            SEQ_EN_CURSO.fetch_add(1, Ordering::Relaxed);
            inicio_lote = privkey;
            *sq.en_vuelo.entry(inicio_lote).or_insert(0) += 1;
            let mut pos = sq.pos;
            be_add_small(&mut pos, cur_batch as u64);
            sq.pos = pos;
        } else {
            gen_privkey_fast(&mut privkey, &mut rng, &cfg);
        }
        if !scalar::seckey_valida(&privkey) {
            privkey = cfg.start;
        }
        {
            lk(&SEQ).last_key = privkey;
        }
        // cuántas claves caben antes del fin del rango
        let mut cuenta = cur_batch;
        let (dif, borrow) = be_sub(&cfg.end, &privkey);
        if borrow {
            cuenta = 1;
        } else {
            let top_zero = dif[..24].iter().all(|&b| b == 0);
            let low = u64::from_be_bytes(dif[24..32].try_into().unwrap());
            if top_zero && low < cur_batch as u64 {
                cuenta = low as i64 + 1;
            }
        }
        let ngrupos = (cuenta + ESC_GRUPO - 1) / ESC_GRUPO;
        let mut cx = f::ZERO;
        let mut cy = f::ZERO;
        let mut hay_centro = false;
        let mut g = 0i64;
        let base = privkey;
        while g < ngrupos && !STOP.load(Ordering::Relaxed) {
            if !hay_centro {
                let mut kc = base;
                be_add_small(&mut kc, (g * ESC_GRUPO + ESC_M) as u64);
                let jp = group::mul_g_be(&kc);
                match group::a_afin(&jp) {
                    Some((x, y)) => {
                        cx = x;
                        cy = y;
                        hay_centro = true;
                    }
                    None => break,
                }
            }
            let gg = g;
            let avanzado;
            {
                let mut check = |h160: &[u8; 20], j: i32, _v: i32| {
                    let idxk = gg * ESC_GRUPO + ESC_M + j as i64;
                    if idxk < 0 || idxk >= cuenta {
                        return;
                    }
                    canario_check(h160, &base, idxk);
                    let mut matched = false;
                    if has_target {
                        if h160 == &target {
                            matched = true;
                        }
                    } else if csv && ds.bsearch_h160(h160) >= 0 {
                        matched = true;
                    }
                    if matched && has_target && OBJETIVO_HALLADO.swap(1, Ordering::Relaxed) != 0 {
                        matched = false;
                    }
                    if matched {
                        FOUND.fetch_add(1, Ordering::Relaxed);
                        let mut pk = base;
                        be_add_small(&mut pk, idxk as u64);
                        let t = TIPO_HALLADO.with(|c| c.get());
                        let addr = if t == 1 { h160_a_bech32(h160) } else { h160_a_p2pkh(h160) };
                        let wif = wif_de(&pk);
                        let pkhex = be_hex(&pk);
                        let check = if tiene_i9 { " CHECK:8-byte-index" } else { "" };
                        let extra = format!("PRIV:{pkhex}{check}");
                        save_match(&pkhex, &addr, &wif, &extra);
                        add_log(format!("*** PUZZLE SOLVED *** ADDR:{addr} (key saved to the vault)"));
                        OBJETIVO_HALLADO.store(1, Ordering::Relaxed);
                        parar_motor();
                    }
                };
                avanzado = esc_grupo(&tabla, &mut cx, &mut cy, false, &mut check);
                if !avanzado {
                    // rango diminuto: clave a clave
                    for k in 0..ESC_GRUPO {
                        let idxk = gg * ESC_GRUPO + k;
                        if idxk >= cuenta {
                            break;
                        }
                        let mut kk = base;
                        be_add_small(&mut kk, idxk as u64);
                        if !scalar::seckey_valida(&kk) {
                            continue;
                        }
                        let jp = group::mul_g_be(&kk);
                        if let Some(p33) = group::comprimir(&jp) {
                            let h = hash160(&p33);
                            check(&h, (idxk - (gg * ESC_GRUPO + ESC_M)) as i32, 0);
                        }
                    }
                }
            }
            if !avanzado {
                hay_centro = false;
            }
            g += 1;
        }
        let lote_completo = g >= ngrupos;
        let actual = if lote_completo { cuenta } else { cuenta.min(g * ESC_GRUPO) };
        COUNT.fetch_add(actual, Ordering::Relaxed);
        if secuencial && lote_completo {
            let mut sq = lk(&SEQ);
            if let Some(v) = sq.en_vuelo.get_mut(&inicio_lote) {
                *v -= 1;
                if *v <= 0 {
                    sq.en_vuelo.remove(&inicio_lote);
                }
            }
        }
        if secuencial {
            let quedan = SEQ_EN_CURSO.fetch_sub(1, Ordering::Relaxed) - 1;
            if quedan == 0 && SEQ_AGOTADO.load(Ordering::Relaxed) != 0 && !STOP.load(Ordering::Relaxed) {
                RANGO_COMPLETO.store(1, Ordering::Relaxed);
                add_log("Block done: range scanned end to end");
                parar_motor();
            }
        }
        throttle(t0.elapsed().as_secs_f64() * 1000.0);
    }
}

fn worker_raw(idx: usize, ds: Arc<Dataset>, has_target: bool, target: [u8; 20], tabla: Arc<EscTabla>) {
    set_thread_affinity(idx);
    let tiene_i9 = ds.i9.is_some();
    let csv = CSV_LOADED.load(Ordering::Relaxed);
    let mut rng = Xr128::nuevo();
    // centro aleatorio válido
    let nuevo_centro = |rng: &mut Xr128| -> ([u8; 32], Fe, Fe) {
        loop {
            let mut kc = [0u8; 32];
            for i in 0..4 {
                kc[i * 8..i * 8 + 8].copy_from_slice(&rng.next().to_le_bytes());
            }
            if !scalar::seckey_valida(&kc) {
                continue;
            }
            let jp = group::mul_g_be(&kc);
            if let Some((x, y)) = group::a_afin(&jp) {
                return (kc, x, y);
            }
        }
    };
    let (mut kc, mut cx, mut cy) = nuevo_centro(&mut rng);
    while !STOP.load(Ordering::Relaxed) {
        let t0 = Instant::now();
        let mut hechas = 0i64;
        for _ in 0..8 {
            if STOP.load(Ordering::Relaxed) {
                break;
            }
            let kc_grupo = kc;
            let mut check = |h160: &[u8; 20], j: i32, v: i32| {
                let mut matched = false;
                if has_target {
                    if h160 == &target {
                        matched = true;
                    }
                } else if csv && ds.bsearch_h160(h160) >= 0 {
                    matched = true;
                }
                if matched && has_target && OBJETIVO_HALLADO.swap(1, Ordering::Relaxed) != 0 {
                    matched = false;
                }
                if !matched {
                    return;
                }
                let pk = match esc_clave(&kc_grupo, j, v) {
                    Some(p) => p,
                    None => return,
                };
                FOUND.fetch_add(1, Ordering::Relaxed);
                let t = TIPO_HALLADO.with(|c| c.get());
                let addr = if t == 1 { h160_a_bech32(h160) } else { h160_a_p2pkh(h160) };
                let wif = wif_de(&pk);
                let pkhex = be_hex(&pk);
                let check = if tiene_i9 { " CHECK:8-byte-index" } else { "" };
                let extra = format!("RAW:{pkhex}{check}");
                save_match(&pkhex, &addr, &wif, &extra);
                add_log(format!("*** RAW MATCH *** ADDR:{addr}"));
                if has_target {
                    OBJETIVO_HALLADO.store(1, Ordering::Relaxed);
                    parar_motor();
                }
            };
            if !esc_grupo(&tabla, &mut cx, &mut cy, true, &mut check) {
                let (k2, x2, y2) = nuevo_centro(&mut rng);
                kc = k2;
                cx = x2;
                cy = y2;
                continue;
            }
            hechas += 6 * ESC_GRUPO;
            be_add_small(&mut kc, ESC_GRUPO as u64);
            if !scalar::seckey_valida(&kc) {
                let (k2, x2, y2) = nuevo_centro(&mut rng);
                kc = k2;
                cx = x2;
                cy = y2;
            }
        }
        COUNT.fetch_add(hechas, Ordering::Relaxed);
        {
            lk(&SEQ).last_key = kc;
        }
        throttle(t0.elapsed().as_secs_f64() * 1000.0);
    }
}

// ───────────────────────── control del motor ─────────────────────────
fn empty_dataset() -> Dataset {
    Dataset {
        h160: Vec::new(),
        total: 0,
        xonly: Vec::new(),
        total_tr: 0,
        bloom: Bloom { bits: Vec::new(), nbits: 0 },
        bloom_tr: Bloom { bits: Vec::new(), nbits: 0 },
        i9: None,
    }
}

pub fn parar_motor() {
    if !RUNNING.load(Ordering::Relaxed) {
        return;
    }
    if STOPPING.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_err() {
        return;
    }
    STOP.store(true, Ordering::SeqCst);
    std::thread::spawn(|| {
        while ARRANCANDO.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(1));
        }
        let handles = std::mem::take(&mut *lk(&WORKERS));
        for h in handles {
            let _ = h.join();
        }
        RUNNING.store(false, Ordering::SeqCst);
        STOPPING.store(false, Ordering::SeqCst);
        add_log(format!(
            "Stopped | total:{} | matches:{}",
            COUNT.load(Ordering::Relaxed),
            FOUND.load(Ordering::Relaxed)
        ));
    });
}

fn start_hunting(threads: i32, cpu: i32) {
    if STOPPING.load(Ordering::Relaxed) {
        return;
    }
    if LOADING.load(Ordering::Relaxed) {
        return;
    }
    let mode = MODE.load(Ordering::Relaxed);
    if !CSV_LOADED.load(Ordering::Relaxed) && mode != 1 && mode != 2 {
        return;
    }
    if RUNNING.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_err() {
        return;
    }
    NTHREADS.store(threads, Ordering::Relaxed);
    CPU_LIMIT.store(cpu, Ordering::Relaxed);
    STOP.store(false, Ordering::SeqCst);
    COUNT.store(0, Ordering::Relaxed);
    FOUND.store(0, Ordering::Relaxed);
    WPS_BITS.store(0, Ordering::Relaxed);
    OBJETIVO_HALLADO.store(0, Ordering::Relaxed);
    SEQ_EN_CURSO.store(0, Ordering::Relaxed);
    SEQ_AGOTADO.store(0, Ordering::Relaxed);
    RANGO_COMPLETO.store(0, Ordering::Relaxed);
    let cfg = lk(&RANGE).clone();
    {
        let mut sq = lk(&SEQ);
        sq.pos = cfg.start;
        sq.en_vuelo.clear();
    }
    LAST_COUNT.store(0, Ordering::Relaxed);
    let now = ahora_seg();
    LAST_WPS_T.store(now, Ordering::Relaxed);
    START_TIME.store(now, Ordering::Relaxed);

    let n = (threads as usize).min(MAX_THREADS);
    let ds = DATASET.read().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_else(|| Arc::new(empty_dataset()));
    let has_target = HAS_TARGET.load(Ordering::Relaxed);
    let target = *lk(&TARGET);
    let tabla = if mode == 1 || mode == 2 { Arc::new(esc_tabla_crear()) } else { Arc::new(EscTabla { gx: Vec::new(), gy: Vec::new(), sx: f::ZERO, sy: f::ZERO }) };

    ARRANCANDO.store(true, Ordering::SeqCst);
    let mut handles: Vec<JoinHandle<()>> = Vec::new();
    for i in 0..n {
        let dsc = ds.clone();
        let tablac = tabla.clone();
        let cfgc = cfg.clone();
        let h = match mode {
            1 => std::thread::Builder::new().spawn(move || worker_puzzle(i, dsc, cfgc, has_target, target, tablac)),
            2 => std::thread::Builder::new().spawn(move || worker_raw(i, dsc, has_target, target, tablac)),
            _ => std::thread::Builder::new().spawn(move || worker_bip39(i, dsc)),
        };
        match h {
            Ok(j) => handles.push(j),
            Err(_) => break,
        }
    }
    let creados = handles.len();
    *lk(&WORKERS) = handles;
    ARRANCANDO.store(false, Ordering::SeqCst);
    if creados == 0 {
        RUNNING.store(false, Ordering::SeqCst);
        add_log("Could not start any worker thread");
        return;
    }
    if creados < n {
        add_log(format!("Only {creados} of {n} worker threads could start"));
    }
    let modestr = match mode {
        1 => "PUZZLE",
        2 => "RAWKEY",
        _ => "BIP39",
    };
    add_log(format!("Started | mode:{modestr} | threads:{creados} | CPU:{cpu}%"));
}

// ───────────────────────── cargador CSV / .bin ─────────────────────────
fn trim(s: &str) -> String {
    let mut t = s.trim().to_string();
    if t.starts_with('"') {
        t.remove(0);
        if t.ends_with('"') {
            t.pop();
        }
    }
    t.trim().to_string()
}
fn cargar_fichero(path: String) {
    LOADING.store(true, Ordering::SeqCst);
    CSV_LOADED.store(false, Ordering::Relaxed);
    set_load_status("Opening...");
    add_log(format!("PATH:{path}"));

    // ¿.bin? primero intenta el índice de 9 bytes, luego el formato viejo.
    if path.ends_with(".bin") {
        if let Some(i9) = i9_abrir(&path) {
            let n = i9.n;
            let pt = i9.por_tipo;
            let ds = Dataset {
                h160: Vec::new(),
                total: n,
                xonly: Vec::new(),
                total_tr: 0,
                bloom: Bloom { bits: Vec::new(), nbits: 0 },
                bloom_tr: Bloom { bits: Vec::new(), nbits: 0 },
                i9: Some(i9),
            };
            *DATASET.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(ds));
            set_load_status(format!(
                "Ready: {:.1}M | 1:{:.1}M bc1q:{:.1}M 3:{:.1}M bc1p/wsh:{:.1}M",
                n as f64 / 1e6, pt[0] as f64 / 1e6, pt[1] as f64 / 1e6, pt[2] as f64 / 1e6, pt[3] as f64 / 1e6
            ));
            add_log("9-byte index loaded (mmap)");
            CSV_LOADED.store(true, Ordering::Relaxed);
            LOADING.store(false, Ordering::SeqCst);
            return;
        }
        // formato viejo: [n u64][n*20 h160] (ordenado)
        match std::fs::read(&path) {
            Ok(buf) if buf.len() >= 8 => {
                let n = u64::from_le_bytes(buf[..8].try_into().unwrap());
                if n == 0 || n > ((buf.len() - 8) / HASH160_BYTES) as u64 {
                    set_load_status("Error: .bin truncated");
                    LOADING.store(false, Ordering::SeqCst);
                    return;
                }
                let h160 = buf[8..8 + n as usize * HASH160_BYTES].to_vec();
                set_load_status("Building bloom...");
                let mut bloom = Bloom::create(n);
                for i in 0..n as usize {
                    bloom.set(&h160[i * HASH160_BYTES..i * HASH160_BYTES + HASH160_BYTES]);
                }
                let ds = Dataset { h160, total: n, xonly: Vec::new(), total_tr: 0, bloom, bloom_tr: Bloom { bits: Vec::new(), nbits: 0 }, i9: None };
                *DATASET.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(ds));
                set_load_status(format!("Ready: {:.1}M", n as f64 / 1e6));
                CSV_LOADED.store(true, Ordering::Relaxed);
                LOADING.store(false, Ordering::SeqCst);
                return;
            }
            _ => {
                set_load_status("Error: cannot open .bin");
                LOADING.store(false, Ordering::SeqCst);
                return;
            }
        }
    }

    // CSV de texto
    use std::io::BufRead;
    let file = match std::fs::File::open(&path) {
        Ok(f) => f,
        Err(_) => {
            set_load_status("Error: could not open file");
            LOADING.store(false, Ordering::SeqCst);
            return;
        }
    };
    let mut reader = std::io::BufReader::new(file);
    let mut primera = String::new();
    if reader.read_line(&mut primera).unwrap_or(0) == 0 {
        LOADING.store(false, Ordering::SeqCst);
        return;
    }
    let sep = if primera.contains(';') { ';' } else if primera.contains('\t') { '\t' } else { ',' };
    let campos: Vec<String> = primera.split(sep).map(trim).collect();
    let mut ca = 0usize;
    let mut hay_direccion = false;
    for (i, c) in campos.iter().enumerate() {
        if c == "address" {
            ca = i;
        }
        let mut h = [0u8; 20];
        if addr_to_h160(c, &mut h) || c.starts_with("bc1") {
            hay_direccion = true;
        }
    }
    let incluir_primera = hay_direccion && ca == 0 && campos.first().map(|s| s != "address").unwrap_or(true);

    let mut filas: Vec<[u8; 20]> = Vec::new();
    let procesa = |linea: &str, filas: &mut Vec<[u8; 20]>| {
        let campos: Vec<&str> = linea.split(sep).collect();
        if campos.len() <= ca {
            return;
        }
        let addr = trim(campos[ca]);
        if addr.is_empty() {
            return;
        }
        let mut h = [0u8; 20];
        if addr_to_h160(&addr, &mut h) {
            filas.push(h);
        }
    };
    if incluir_primera {
        procesa(primera.trim_end(), &mut filas);
    }
    let mut rows = 0u64;
    for linea in reader.lines() {
        if filas.len() as u64 >= MAX_CSV_ROWS {
            break;
        }
        let linea = match linea {
            Ok(l) => l,
            Err(_) => continue,
        };
        rows += 1;
        procesa(&linea, &mut filas);
        if rows % 1_000_000 == 0 {
            set_load_status(format!("Reading {:.0}M... OK:{}", rows as f64 / 1e6, filas.len()));
        }
    }
    set_load_status(format!("Sorting {} entries...", filas.len()));
    filas.sort_unstable();
    let total = filas.len() as u64;
    let mut h160 = vec![0u8; filas.len() * HASH160_BYTES];
    for (i, h) in filas.iter().enumerate() {
        h160[i * HASH160_BYTES..i * HASH160_BYTES + HASH160_BYTES].copy_from_slice(h);
    }
    set_load_status("Building bloom...");
    let mut bloom = Bloom::create(total);
    for h in &filas {
        bloom.set(h);
    }
    let ds = Dataset { h160, total, xonly: Vec::new(), total_tr: 0, bloom, bloom_tr: Bloom { bits: Vec::new(), nbits: 0 }, i9: None };
    *DATASET.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(ds));
    set_load_status(format!("Ready: {:.1}M addr", total as f64 / 1e6));
    add_log(format!("CSV ready: {total} entries"));
    CSV_LOADED.store(true, Ordering::Relaxed);
    LOADING.store(false, Ordering::SeqCst);
}

// ───────────────────────── JNI ─────────────────────────
fn jgetstr(env: &mut JNIEnv, j: &JString) -> String {
    env.get_string(j).map(|s| s.into()).unwrap_or_default()
}

#[no_mangle]
pub extern "system" fn JNI_OnLoad(vm: JavaVM, _reserved: *mut std::ffi::c_void) -> jint {
    if let Ok(mut env) = vm.get_env() {
        if let Ok(cls) = env.find_class("com/hunter/btc/HunterEngine") {
            if let Ok(gref) = env.new_global_ref(&cls) {
                let _ = ENGINE_CLS.set(gref);
            }
        }
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
        }
    }
    let _ = VM.set(vm);
    JNI_VERSION_1_6
}


#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_startHunting(_env: JNIEnv, _c: JClass, threads: jint, cpu: jint) {
    start_hunting(threads, cpu);
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_stopHunting(_env: JNIEnv, _c: JClass) {
    parar_motor();
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_isRunning(_e: JNIEnv, _c: JClass) -> jboolean {
    RUNNING.load(Ordering::Relaxed) as jboolean
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_isStopping(_e: JNIEnv, _c: JClass) -> jboolean {
    STOPPING.load(Ordering::Relaxed) as jboolean
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_isLoading(_e: JNIEnv, _c: JClass) -> jboolean {
    LOADING.load(Ordering::Relaxed) as jboolean
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_isCsvLoaded(_e: JNIEnv, _c: JClass) -> jboolean {
    CSV_LOADED.load(Ordering::Relaxed) as jboolean
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_getCount(_e: JNIEnv, _c: JClass) -> jlong {
    COUNT.load(Ordering::Relaxed)
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_getFound(_e: JNIEnv, _c: JClass) -> jlong {
    FOUND.load(Ordering::Relaxed)
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_getCsvCount(_e: JNIEnv, _c: JClass) -> jlong {
    DATASET.read().unwrap_or_else(|e| e.into_inner()).as_ref().map(|d| d.total as jlong).unwrap_or(0)
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_getElapsed(_e: JNIEnv, _c: JClass) -> jlong {
    let st = START_TIME.load(Ordering::Relaxed);
    if st == 0 {
        0
    } else {
        (ahora_seg() - st).max(0)
    }
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_getWps(_e: JNIEnv, _c: JClass) -> jdouble {
    let now = ahora_seg();
    let last_t = LAST_WPS_T.load(Ordering::Relaxed);
    if now != last_t && last_t > 0 {
        let cur = COUNT.load(Ordering::Relaxed);
        let el = (now - last_t) as f64;
        if el > 0.0 {
            let w = (cur - LAST_COUNT.load(Ordering::Relaxed)) as f64 / el;
            WPS_BITS.store(w.to_bits(), Ordering::Relaxed);
        }
        LAST_COUNT.store(cur, Ordering::Relaxed);
        LAST_WPS_T.store(now, Ordering::Relaxed);
    } else if last_t == 0 {
        LAST_WPS_T.store(now, Ordering::Relaxed);
    }
    f64::from_bits(WPS_BITS.load(Ordering::Relaxed))
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_rangoCompleto(_e: JNIEnv, _c: JClass) -> jboolean {
    (RANGO_COMPLETO.load(Ordering::Relaxed) != 0) as jboolean
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_objetivoHallado(_e: JNIEnv, _c: JClass) -> jboolean {
    (OBJETIVO_HALLADO.load(Ordering::Relaxed) != 0) as jboolean
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_hasTarget(_e: JNIEnv, _c: JClass) -> jboolean {
    HAS_TARGET.load(Ordering::Relaxed) as jboolean
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_getBatchSize(_e: JNIEnv, _c: JClass) -> jint {
    BATCH_SIZE.load(Ordering::Relaxed)
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_setBatchSize(_e: JNIEnv, _c: JClass, size: jint) {
    BATCH_SIZE.store(size, Ordering::Relaxed);
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_setCpuLimit(_e: JNIEnv, _c: JClass, v: jint) {
    CPU_LIMIT.store(v, Ordering::Relaxed);
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_setMode(_e: JNIEnv, _c: JClass, mode: jint) {
    MODE.store(mode, Ordering::Relaxed);
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_setBip39Paths(_e: JNIEnv, _c: JClass, mask: jint) {
    BIP39_PATHS.store(if mask & 15 == 0 { 3 } else { mask & 15 }, Ordering::Relaxed);
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_setSequential(_e: JNIEnv, _c: JClass, seq: jboolean) {
    SEQUENTIAL.store(if seq != 0 { 1 } else { 0 }, Ordering::Relaxed);
    if seq != 0 {
        let start = lk(&RANGE).start;
        lk(&SEQ).pos = start;
    }
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_setRange(mut env: JNIEnv, _c: JClass, start: JString, end: JString) {
    if RUNNING.load(Ordering::Relaxed) {
        add_log("setRange ignored: the engine is running");
        return;
    }
    let s = jgetstr(&mut env, &start);
    let e = jgetstr(&mut env, &end);
    let mut cfg = lk(&RANGE);
    cfg.start = hex_to_bytes32(&s);
    cfg.end = hex_to_bytes32(&e);
    precompute_range(&mut cfg);
    let st = cfg.start;
    drop(cfg);
    lk(&SEQ).pos = st;
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_setTarget(mut env: JNIEnv, _c: JClass, addr: JString) {
    if RUNNING.load(Ordering::Relaxed) {
        add_log("setTarget ignored: the engine is running");
        return;
    }
    let a = jgetstr(&mut env, &addr);
    if !a.is_empty() {
        let mut h = [0u8; 20];
        if addr_to_h160(&a, &mut h) {
            *lk(&TARGET) = h;
            HAS_TARGET.store(true, Ordering::Relaxed);
            add_log(format!("Target: {a}"));
        } else {
            HAS_TARGET.store(false, Ordering::Relaxed);
            add_log("ERROR: invalid address");
        }
    } else {
        HAS_TARGET.store(false, Ordering::Relaxed);
    }
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_loadCsv(mut env: JNIEnv, _c: JClass, path: JString) {
    if RUNNING.load(Ordering::Relaxed) {
        set_load_status("Stop the scan before loading another dataset");
        return;
    }
    if LOADING.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_err() {
        set_load_status("A dataset is already loading");
        return;
    }
    // LOADING ya está a true; el hilo lo confirma y lo baja al terminar.
    LOADING.store(false, Ordering::SeqCst);
    let p = jgetstr(&mut env, &path);
    if p.is_empty() {
        return;
    }
    std::thread::spawn(move || cargar_fichero(p));
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_unloadCsv(_e: JNIEnv, _c: JClass) -> jboolean {
    if RUNNING.load(Ordering::Relaxed) || LOADING.load(Ordering::Relaxed) {
        return 0;
    }
    CSV_LOADED.store(false, Ordering::Relaxed);
    *DATASET.write().unwrap_or_else(|e| e.into_inner()) = None;
    set_load_status("");
    1
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_getLoadStatus(env: JNIEnv, _c: JClass) -> jstring {
    let s = lk(&LOAD_STATUS).clone();
    env.new_string(s).map(|j| j.into_raw()).unwrap_or(std::ptr::null_mut())
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_popLog(env: JNIEnv, _c: JClass) -> jstring {
    let s = lk(&LOG).pop_front().unwrap_or_default();
    env.new_string(s).map(|j| j.into_raw()).unwrap_or(std::ptr::null_mut())
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_popPorGuardar(env: JNIEnv, _c: JClass) -> jstring {
    let s = lk(&POR_GUARDAR).pop_front().unwrap_or_default();
    env.new_string(s).map(|j| j.into_raw()).unwrap_or(std::ptr::null_mut())
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_devolverPorGuardar(mut env: JNIEnv, _c: JClass, l: JString) {
    let s = jgetstr(&mut env, &l);
    if !s.is_empty() {
        lk(&POR_GUARDAR).push_front(s);
    }
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_getMatches(env: JNIEnv, _c: JClass) -> jstring {
    let g = lk(&MATCHES);
    let mut r = String::new();
    for s in &g.lista {
        r.push_str(s);
        r.push('\n');
    }
    drop(g);
    env.new_string(r).map(|j| j.into_raw()).unwrap_or(std::ptr::null_mut())
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_getLastKey(env: JNIEnv, _c: JClass) -> jstring {
    let mut reanuda = [0u8; 32];
    let mut hay = false;
    if SEQUENTIAL.load(Ordering::Relaxed) != 0 {
        let sq = lk(&SEQ);
        if let Some((k, _)) = sq.en_vuelo.iter().next() {
            reanuda = *k;
            hay = true;
        }
    }
    let key = if hay { reanuda } else { lk(&SEQ).last_key };
    env.new_string(be_hex(&key)).map(|j| j.into_raw()).unwrap_or(std::ptr::null_mut())
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_setBigCores(env: JNIEnv, _c: JClass, cores: JIntArray, enable: jboolean) {
    USE_AFFINITY.store(enable != 0, Ordering::Relaxed);
    if enable == 0 {
        return;
    }
    let len = env.get_array_length(&cores).unwrap_or(0);
    let mut buf = vec![0i32; len as usize];
    if env.get_int_array_region(&cores, 0, &mut buf).is_err() {
        return;
    }
    let mut g = lk(&BIG_CORES);
    g.0.clear();
    let mut nbig = 0;
    for (i, &c) in buf.iter().enumerate() {
        if i >= 8 {
            break;
        }
        g.0.push(c);
        if c >= 0 {
            nbig += 1;
        }
    }
    g.1 = nbig;
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_poolCanarios(mut env: JNIEnv, _c: JClass, jc: JString) -> jboolean {
    if RUNNING.load(Ordering::Relaxed) {
        return 0;
    }
    let s = jgetstr(&mut env, &jc);
    let mut g = lk(&CAN);
    let mut n = 0usize;
    for t in s.split(',') {
        if t.is_empty() {
            continue;
        }
        let b = match crate::sweep::de_hex(t) {
            Some(b) if b.len() == 20 => b,
            _ => {
                g.n = 0;
                return 0;
            }
        };
        if n >= MAX_CANARIOS {
            g.n = 0;
            return 0;
        }
        g.h160[n].copy_from_slice(&b);
        g.pref[n] = u32::from_le_bytes(b[..4].try_into().unwrap());
        n += 1;
    }
    g.hallados.clear();
    g.n = n;
    1
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_poolCanariosHallados(env: JNIEnv, _c: JClass) -> jstring {
    let mut g = lk(&CAN);
    let r = g.hallados.join(",");
    g.hallados.clear();
    drop(g);
    env.new_string(r).map(|j| j.into_raw()).unwrap_or(std::ptr::null_mut())
}

// ───────────────────────── tests ─────────────────────────
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn taproot_encuentra_objetivo() {
        let mut start = [0u8; 32];
        start[31] = 0x50;
        start[20] = 0x7c;
        let mut target_priv = start;
        be_add_small(&mut target_priv, 3);
        let (x, _) = group::a_afin(&group::mul_g_be(&target_priv)).unwrap();
        let internal = f::a_be32(&x);
        let out = address::taproot_salida_xonly(&internal).unwrap();
        let mut obj = vec![out];
        obj.sort_unstable();
        let antes = FOUND.load(Ordering::Relaxed);
        TR_PARAR.store(false, Ordering::Relaxed);
        TR_WIDTH.store(10, Ordering::Relaxed);
        let slot = AtomicU64::new(TR_LIBRE);
        let hecho = tr_escanear(&obj, &start, 0, 10, &slot);
        assert_eq!(hecho, 10);
        assert!(FOUND.load(Ordering::Relaxed) > antes, "no reporto el objetivo taproot");
        let esperada = xonly_a_p2tr(&out);
        let g = lk(&MATCHES);
        assert!(g.lista.iter().any(|m| m.contains(&esperada)), "coincidencia sin direccion taproot");
    }

    #[test]
    fn bloom_consistente() {
        let mut b = Bloom::create(1000);
        let mut items = Vec::new();
        for i in 0..1000u32 {
            let h = crate::hashes::sha256(&i.to_le_bytes());
            let mut h20 = [0u8; 20];
            h20.copy_from_slice(&h[..20]);
            b.set(&h20);
            items.push(h20);
        }
        for h in &items {
            assert!(b.check(h), "falso negativo del bloom");
        }
        // tasa de falsos positivos razonable para ausentes
        let mut fp = 0;
        for i in 1000..3000u32 {
            let h = crate::hashes::sha256(&i.to_le_bytes());
            let mut h20 = [0u8; 20];
            h20.copy_from_slice(&h[..20]);
            if b.check(&h20) {
                fp += 1;
            }
        }
        assert!(fp < 200, "demasiados falsos positivos: {fp}/2000");
    }

    #[test]
    fn addr_h160_roundtrip() {
        let h: [u8; 20] = [
            0x01, 0x09, 0x66, 0x77, 0x60, 0x06, 0x95, 0x3D, 0x55, 0x67, 0x43, 0x9E, 0x5E, 0x39,
            0xf8, 0x6a, 0x0d, 0x27, 0x3b, 0xee,
        ];
        let mut out = [0u8; 20];
        // P2PKH
        assert!(addr_to_h160(&address::p2pkh(&h, false), &mut out));
        assert_eq!(out, h);
        // P2WPKH (bech32)
        out = [0u8; 20];
        assert!(addr_to_h160(&address::p2wpkh(&h, false), &mut out));
        assert_eq!(out, h);
        // P2SH-P2WPKH (base58 versión 5)
        out = [0u8; 20];
        let p2sh = address::p2sh_p2wpkh(&h, false);
        assert!(addr_to_h160(&p2sh, &mut out));
        // dirección inválida
        assert!(!addr_to_h160("no-es-una-direccion", &mut [0u8; 20]));
        assert!(!addr_to_h160("bc1qxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx", &mut [0u8; 20]));
    }

    // h160 comprimido de una clave privada (big-endian).
    fn h160_de_priv(k: &[u8; 32]) -> [u8; 20] {
        let p33 = group::comprimir(&group::mul_g_be(k)).unwrap();
        hash160(&p33)
    }

    #[test]
    fn scanner_raw_reconstruye() {
        // centro fijo
        let mut kc = [0u8; 32];
        kc[31] = 7;
        kc[20] = 0x9a;
        kc[10] = 0x3c;
        let (cx, cy) = group::a_afin(&group::mul_g_be(&kc)).unwrap();
        let tabla = esc_tabla_crear();
        let mut emitidos: Vec<([u8; 20], i32, i32)> = Vec::new();
        let mut cx2 = cx;
        let mut cy2 = cy;
        let mut f = |h: &[u8; 20], j: i32, v: i32| emitidos.push((*h, j, v));
        assert!(esc_grupo(&tabla, &mut cx2, &mut cy2, true, &mut f));
        assert!(emitidos.len() as i64 == ESC_GRUPO * 6);
        // verifica una muestra: la clave reconstruida produce ese mismo h160
        let paso = emitidos.len() / 40 + 1;
        let mut verificados = 0;
        for (idx, (h, j, v)) in emitidos.iter().enumerate() {
            if idx % paso != 0 {
                continue;
            }
            let priv_ = esc_clave(&kc, *j, *v).expect("esc_clave");
            assert_eq!(&h160_de_priv(&priv_), h, "raw j={j} v={v} no reconstruye");
            verificados += 1;
        }
        assert!(verificados > 20);
    }

    #[test]
    fn scanner_puzzle_reconstruye() {
        // base fija; centro = base + ESC_M; j -> idx = ESC_M + j
        let mut base = [0u8; 32];
        base[31] = 0x11;
        base[29] = 0x2a;
        let mut kc = base;
        be_add_small(&mut kc, ESC_M as u64);
        let (cx, cy) = group::a_afin(&group::mul_g_be(&kc)).unwrap();
        let tabla = esc_tabla_crear();
        let mut emitidos: Vec<([u8; 20], i32)> = Vec::new();
        let mut cx2 = cx;
        let mut cy2 = cy;
        let mut f = |h: &[u8; 20], j: i32, _v: i32| emitidos.push((*h, j));
        assert!(esc_grupo(&tabla, &mut cx2, &mut cy2, false, &mut f));
        // seis=false: una clave por punto -> ESC_GRUPO entradas
        assert_eq!(emitidos.len() as i64, ESC_GRUPO);
        let paso = emitidos.len() / 40 + 1;
        for (i, (h, j)) in emitidos.iter().enumerate() {
            if i % paso != 0 {
                continue;
            }
            let idx = ESC_M + *j as i64;
            let mut pk = base;
            be_add_small(&mut pk, idx as u64);
            assert_eq!(&h160_de_priv(&pk), h, "puzzle j={j} no reconstruye");
        }
    }

    #[test]
    fn mnemonic_estructura() {
        for _ in 0..20 {
            let mn = gen_mnemonic();
            let palabras: Vec<&str> = mn.split(' ').collect();
            assert_eq!(palabras.len(), 12);
            for w in &palabras {
                assert!(crate::bip39_words::PALABRAS.contains(w), "palabra fuera de lista: {w}");
            }
            // la semilla se calcula sin pánico
            let _ = bip39::semilla_de_frase(&mn);
        }
    }

    #[test]
    fn rango_genera_dentro() {
        let mut cfg = RangeCfg { start: [0; 32], end: [0; 32], diff: [0; 32], bits: 0, mask: 0 };
        cfg.start[31] = 0x10;
        cfg.end[30] = 0x01;
        cfg.end[31] = 0x00; // rango [0x10, 0x100]
        precompute_range(&mut cfg);
        let mut rng = Xr128::nuevo();
        for _ in 0..1000 {
            let mut k = [0u8; 32];
            gen_privkey_fast(&mut k, &mut rng, &cfg);
            assert!(k[..].cmp(&cfg.start[..]) != std::cmp::Ordering::Less, "por debajo del inicio");
            assert!(k[..].cmp(&cfg.end[..]) != std::cmp::Ordering::Greater, "por encima del fin");
        }
    }

    #[test]
    fn indice9_busca() {
        // construye un índice de 9 bytes en un fichero temporal: tipo 0, 8 bytes de hash, ordenado.
        let mut regs: Vec<[u8; 9]> = Vec::new();
        let mut esperados: Vec<[u8; 20]> = Vec::new();
        for i in 0..500u32 {
            let h = crate::hashes::sha256(&i.to_le_bytes());
            let mut h20 = [0u8; 20];
            h20.copy_from_slice(&h[..20]);
            esperados.push(h20);
            let mut r = [0u8; 9];
            r[0] = 0; // P2PKH
            r[1..9].copy_from_slice(&h[..8]);
            regs.push(r);
        }
        regs.sort();
        let mut bytes = Vec::new();
        for r in &regs {
            bytes.extend_from_slice(r);
        }
        let dir = std::env::temp_dir().join(format!("i9test_{}.bin", std::process::id()));
        std::fs::write(&dir, &bytes).unwrap();
        let i9 = i9_abrir(dir.to_str().unwrap()).expect("i9 abrir");
        assert_eq!(i9.n, 500);
        for h in &esperados {
            let (r, tipo) = i9.buscar_h160(&h[..8]);
            assert!(r >= 0, "no encontró un prefijo insertado");
            assert_eq!(tipo, 0);
        }
        // un prefijo ausente
        let aus = crate::hashes::sha256(b"ausente-xyz");
        let (r, _) = i9.buscar_h160(&aus[..8]);
        assert!(r < 0, "falso positivo improbable (puede fallar muy raramente)");
        std::fs::remove_file(&dir).ok();
    }
}

// ═════════════════════════ AUDITORÍA TAPROOT (BIP341) ═════════════════════════
// Barrido secuencial con el tweak de BIP341 contra una lista de objetivos propia
// (no el dataset del Scanner). Comparte sólo la infra de reporte (FOUND, matches,
// log, callback). Portado de taproot_audit.h + el pegamento JNI de hunter_jni.cpp.
const TR_LIBRE: u64 = u64::MAX;
const TR_MAX_HILOS: usize = 64;
const TR_HILO_LOTE: u64 = 4096;
const TR_LOTE: usize = 256;

static TR_CARGANDO: AtomicBool = AtomicBool::new(false);
static TR_CORRIENDO: AtomicBool = AtomicBool::new(false);
static TR_PARAR: AtomicBool = AtomicBool::new(false);
static TR_CLAIMED: AtomicU64 = AtomicU64::new(0);
static TR_DONE: AtomicU64 = AtomicU64::new(0);
static TR_WIDTH: AtomicU64 = AtomicU64::new(0);
static TR_REANUDO: AtomicU64 = AtomicU64::new(0);
static TR_START: Mutex<[u8; 32]> = Mutex::new([0; 32]);
static TR_STATUS: Mutex<String> = Mutex::new(String::new());
static TR_PATH: Mutex<String> = Mutex::new(String::new());
#[allow(clippy::declare_interior_mutable_const)]
static TR_EN_CURSO: [AtomicU64; TR_MAX_HILOS] = {
    const Z: AtomicU64 = AtomicU64::new(TR_LIBRE);
    [Z; TR_MAX_HILOS]
};
static TR_OBJ: RwLock<Option<Arc<Vec<[u8; 32]>>>> = RwLock::new(None);

fn tr_obj_len() -> u64 {
    TR_OBJ.read().unwrap_or_else(|e| e.into_inner()).as_ref().map(|o| o.len() as u64).unwrap_or(0)
}
fn tr_buscar(obj: &[[u8; 32]], xonly: &[u8; 32]) -> bool {
    obj.binary_search(xonly).is_ok()
}

/// bech32/bech32m -> (versión, programa). Para bc1p/tb1p (v1, 32 bytes).
fn bech32_prog(a: &str) -> Option<(u8, Vec<u8>)> {
    let n = a.len();
    if n < 14 || n > 90 {
        return None;
    }
    let (mut up, mut lo) = (false, false);
    for c in a.bytes() {
        if !(33..=126).contains(&c) {
            return None;
        }
        if c.is_ascii_uppercase() {
            up = true;
        }
        if c.is_ascii_lowercase() {
            lo = true;
        }
    }
    if up && lo {
        return None;
    }
    let s = a.to_ascii_lowercase();
    let sb = s.as_bytes();
    let sep = sb.iter().rposition(|&c| c == b'1')?;
    let hl = sep;
    match &s[..hl] {
        "bc" | "tb" => {}
        _ => return None,
    }
    let dl = n - hl - 1;
    if dl < 7 {
        return None;
    }
    let mut v: Vec<u8> = Vec::new();
    for &c in &sb[..hl] {
        v.push(c >> 5);
    }
    v.push(0);
    for &c in &sb[..hl] {
        v.push(c & 31);
    }
    let dstart = v.len();
    for i in 0..dl {
        let c = sb[sep + 1 + i];
        let p = address::CHARSET.iter().position(|&x| x == c)? as u8;
        v.push(p);
    }
    let pm = address::polymod(&v);
    let ver = v[dstart];
    if ver > 16 {
        return None;
    }
    if (ver == 0 && pm != 1) || (ver != 0 && pm != 0x2bc830a3) {
        return None;
    }
    let d = &v[dstart + 1..v.len() - 6];
    let (mut acc, mut bits) = (0u32, 0i32);
    let mut prog = Vec::new();
    for &x in d {
        acc = (acc << 5) | x as u32;
        bits += 5;
        while bits >= 8 {
            bits -= 8;
            prog.push(((acc >> bits) & 0xff) as u8);
        }
    }
    if bits >= 5 || (acc << (8 - bits)) & 0xff != 0 {
        return None;
    }
    if prog.len() < 2 || prog.len() > 40 {
        return None;
    }
    Some((ver, prog))
}
fn hex2bin32(s: &str) -> Option<[u8; 32]> {
    let b = crate::sweep::de_hex(s)?;
    if b.len() != 32 {
        return None;
    }
    let mut o = [0u8; 32];
    o.copy_from_slice(&b);
    Some(o)
}
fn tr_cargar(path: &str) {
    let cupo = 2_000_000usize;
    let file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(_) => {
            *lk(&TR_STATUS) = "Error: could not open the file".into();
            TR_CARGANDO.store(false, Ordering::SeqCst);
            return;
        }
    };
    use std::io::BufRead;
    let mut tmp: Vec<[u8; 32]> = Vec::new();
    let mut lleno = false;
    for linea in std::io::BufReader::new(file).lines() {
        let linea = match linea {
            Ok(l) => l,
            Err(_) => continue,
        };
        let s = linea.trim();
        if s.is_empty() {
            continue;
        }
        let xonly = if s.len() >= 14
            && (s.starts_with("bc1p") || s.starts_with("BC1P") || s.starts_with("tb1p") || s.starts_with("TB1P"))
        {
            match bech32_prog(s) {
                Some((1, prog)) if prog.len() == 32 => {
                    let mut x = [0u8; 32];
                    x.copy_from_slice(&prog);
                    Some(x)
                }
                _ => None,
            }
        } else if s.len() == 64 {
            hex2bin32(s)
        } else {
            None
        };
        if let Some(x) = xonly {
            if tmp.len() >= cupo {
                lleno = true;
                break;
            }
            tmp.push(x);
        }
    }
    if tmp.is_empty() {
        *lk(&TR_STATUS) = "No Taproot address or x-only key found in that file".into();
        TR_CARGANDO.store(false, Ordering::SeqCst);
        return;
    }
    tmp.sort_unstable();
    tmp.dedup();
    let m = tmp.len();
    *TR_OBJ.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(tmp));
    let st = if lleno {
        format!("Loaded {m} addresses (the file had more; raise the limit to load them all)")
    } else {
        format!("Loaded {m} address(es)")
    };
    *lk(&TR_STATUS) = st.clone();
    add_log(format!("Taproot audit: {st}"));
    TR_CARGANDO.store(false, Ordering::SeqCst);
}

/// x afín de un punto Jacobiano: X * z^-2 (sólo la x; la y no se usa en el tweak).
fn x_afin(p: &group::Jp, zi: &Fe) -> [u8; 32] {
    let z2 = f::sqr(zi);
    let xaff = f::mul(&p.x, &z2);
    f::a_be32(&xaff)
}
/// Escanea [start+desde, +cuenta) con inversión por lotes. Devuelve cuántas probó.
fn tr_escanear(obj: &[[u8; 32]], start: &[u8; 32], desde: u64, cuenta: u64, hilo_slot: &AtomicU64) -> u64 {
    let mut priv0 = *start;
    be_add_small(&mut priv0, desde);
    if cuenta == 0 || !scalar::seckey_valida(&priv0) {
        return tr_escanear_lento(obj, start, desde, cuenta);
    }
    let jp0 = group::mul_g_be(&priv0);
    let mut cur = jp0;
    let mut hecho = 0u64;
    let _ = hilo_slot;
    while hecho < cuenta {
        if TR_PARAR.load(Ordering::Relaxed) {
            break;
        }
        let n = ((cuenta - hecho) as usize).min(TR_LOTE);
        let base = hecho;
        let mut lote: Vec<group::Jp> = Vec::with_capacity(n);
        lote.push(cur);
        for i in 1..n {
            lote.push(group::sumar_g(&lote[i - 1]));
        }
        let mut pfx = vec![f::ZERO; n];
        pfx[0] = lote[0].z;
        for i in 1..n {
            pfx[i] = f::mul(&pfx[i - 1], &lote[i].z);
        }
        if f::es_cero(&pfx[n - 1]) {
            return hecho + tr_escanear_lento(obj, start, desde + hecho, cuenta - hecho);
        }
        let mut inv = f::inv(&pfx[n - 1]);
        for i in (0..n).rev() {
            let zi = if i > 0 {
                let d = f::mul(&inv, &pfx[i - 1]);
                inv = f::mul(&inv, &lote[i].z);
                d
            } else {
                inv
            };
            let internal = x_afin(&lote[i], &zi);
            if let Some(out) = address::taproot_salida_xonly(&internal) {
                if tr_buscar(obj, &out) {
                    let mut privi = priv0;
                    be_add_small(&mut privi, base + i as u64);
                    tr_reportar(&privi, &out);
                }
            }
        }
        cur = group::sumar_g(&lote[n - 1]);
        hecho += n as u64;
    }
    hecho
}
/// Variante clave a clave (caso raro: P==±G en el lote, o priv0 inválido).
fn tr_escanear_lento(obj: &[[u8; 32]], start: &[u8; 32], desde: u64, cuenta: u64) -> u64 {
    let mut pk = *start;
    be_add_small(&mut pk, desde);
    let mut hecho = 0u64;
    for i in 0..cuenta {
        if i & 1023 == 0 && TR_PARAR.load(Ordering::Relaxed) {
            break;
        }
        if scalar::seckey_valida(&pk) {
            if let Some((x, _)) = group::a_afin(&group::mul_g_be(&pk)) {
                let internal = f::a_be32(&x);
                if let Some(out) = address::taproot_salida_xonly(&internal) {
                    if tr_buscar(obj, &out) {
                        tr_reportar(&pk, &out);
                    }
                }
            }
        }
        be_add_small(&mut pk, 1);
        hecho += 1;
    }
    hecho
}
fn tr_reportar(privi: &[u8; 32], out_xonly: &[u8; 32]) {
    FOUND.fetch_add(1, Ordering::Relaxed);
    let addr = xonly_a_p2tr(out_xonly);
    let privhex = be_hex(privi);
    let wif = wif_de(privi);
    let extra = format!("TRAUDIT HEX:{privhex}");
    save_match(&privhex, &addr, &wif, &extra);
    add_log(format!("*** TAPROOT AUDIT MATCH *** {addr}"));
}
fn avisar_tr_terminado(completo: bool) {
    let (vm, cls) = match (VM.get(), ENGINE_CLS.get()) {
        (Some(v), Some(c)) => (v, c),
        _ => return,
    };
    let mut env = match vm.attach_current_thread() {
        Ok(e) => e,
        Err(_) => return,
    };
    let clsj = unsafe { JClass::from_raw(cls.as_raw()) };
    let _ = env.call_static_method(
        &clsj,
        "taprootTerminado",
        "(Z)V",
        &[jni::objects::JValue::Bool(completo as jboolean)],
    );
    let _ = env.exception_clear();
}
fn tr_worker(slot: usize, obj: Arc<Vec<[u8; 32]>>, start: [u8; 32]) {
    let width = TR_WIDTH.load(Ordering::Relaxed);
    let mio = &TR_EN_CURSO[slot];
    while !TR_PARAR.load(Ordering::Relaxed) {
        mio.store(TR_CLAIMED.load(Ordering::Relaxed), Ordering::Relaxed);
        let desde = TR_CLAIMED.fetch_add(TR_HILO_LOTE, Ordering::Relaxed);
        mio.store(desde, Ordering::Relaxed);
        if desde >= width {
            mio.store(TR_LIBRE, Ordering::Relaxed);
            break;
        }
        let cuenta = TR_HILO_LOTE.min(width - desde);
        let hecho = tr_escanear(&obj, &start, desde, cuenta, mio);
        TR_DONE.fetch_add(hecho, Ordering::Relaxed);
        if hecho < cuenta {
            break; // parada a mitad: mio queda en su inicio
        }
        mio.store(TR_LIBRE, Ordering::Relaxed);
    }
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_taprootCargarObjetivos(mut env: JNIEnv, _c: JClass, path: JString) {
    if TR_CORRIENDO.load(Ordering::Relaxed) {
        add_log("taprootCargarObjetivos: stop the scan first");
        return;
    }
    let p = jgetstr(&mut env, &path);
    if p.is_empty() {
        return;
    }
    *lk(&TR_PATH) = p.clone();
    if TR_CARGANDO.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_err() {
        return;
    }
    std::thread::spawn(move || tr_cargar(&p));
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_taprootCargando(_e: JNIEnv, _c: JClass) -> jboolean {
    TR_CARGANDO.load(Ordering::Relaxed) as jboolean
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_taprootEstadoCarga(env: JNIEnv, _c: JClass) -> jstring {
    let s = lk(&TR_STATUS).clone();
    env.new_string(s).map(|j| j.into_raw()).unwrap_or(std::ptr::null_mut())
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_taprootObjetivos(_e: JNIEnv, _c: JClass) -> jlong {
    tr_obj_len() as jlong
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_taprootIniciar(mut env: JNIEnv, _c: JClass, start_hex: JString, ancho_str: JString, hilos: jint) -> jstring {
    let ret = |env: &JNIEnv, s: &str| env.new_string(s).map(|j| j.into_raw()).unwrap_or(std::ptr::null_mut());
    if TR_CORRIENDO.load(Ordering::Relaxed) {
        return ret(&env, "Already running");
    }
    if TR_CARGANDO.load(Ordering::Relaxed) {
        return ret(&env, "Still loading the target list");
    }
    let obj = match TR_OBJ.read().unwrap_or_else(|e| e.into_inner()).clone() {
        Some(o) if !o.is_empty() => o,
        _ => return ret(&env, "No target addresses loaded"),
    };
    let sh = jgetstr(&mut env, &start_hex);
    let aw = jgetstr(&mut env, &ancho_str);
    if sh.len() != 64 {
        return ret(&env, "Bad start/width");
    }
    let start = hex_to_bytes32(&sh);
    let ancho: u64 = aw.trim().parse().unwrap_or(0);
    if ancho == 0 || ancho > (1u64 << 40) {
        return ret(&env, "Width must be between 1 and 2^40");
    }
    *lk(&TR_START) = start;
    TR_WIDTH.store(ancho, Ordering::Relaxed);
    let claimed = TR_REANUDO.swap(0, Ordering::Relaxed);
    TR_CLAIMED.store(claimed, Ordering::Relaxed);
    TR_DONE.store(claimed, Ordering::Relaxed);
    TR_PARAR.store(false, Ordering::SeqCst);
    TR_CORRIENDO.store(true, Ordering::SeqCst);
    let n = if hilos > 0 { (hilos as usize).min(TR_MAX_HILOS) } else { 1 };
    for s in TR_EN_CURSO.iter() {
        s.store(TR_LIBRE, Ordering::Relaxed);
    }
    std::thread::spawn(move || {
        let mut ts = Vec::new();
        for i in 0..n {
            let objc = obj.clone();
            ts.push(std::thread::spawn(move || tr_worker(i, objc, start)));
        }
        for t in ts {
            let _ = t.join();
        }
        let completo = !TR_PARAR.load(Ordering::Relaxed) && TR_CLAIMED.load(Ordering::Relaxed) >= TR_WIDTH.load(Ordering::Relaxed);
        TR_CORRIENDO.store(false, Ordering::SeqCst);
        add_log(if completo {
            "Taproot audit: finished (range scanned end to end)"
        } else {
            "Taproot audit: stopped"
        });
        avisar_tr_terminado(completo);
    });
    ret(&env, "")
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_taprootDetener(_e: JNIEnv, _c: JClass) {
    TR_PARAR.store(true, Ordering::Relaxed);
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_taprootFijarReanudo(_e: JNIEnv, _c: JClass, desde: jlong) {
    TR_REANUDO.store(if desde > 0 { desde as u64 } else { 0 }, Ordering::Relaxed);
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_taprootCorriendo(_e: JNIEnv, _c: JClass) -> jboolean {
    TR_CORRIENDO.load(Ordering::Relaxed) as jboolean
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_taprootSeguro(_e: JNIEnv, _c: JClass) -> jlong {
    let mut m = TR_CLAIMED.load(Ordering::Relaxed);
    for s in TR_EN_CURSO.iter() {
        let v = s.load(Ordering::Relaxed);
        if v < m {
            m = v;
        }
    }
    let w = TR_WIDTH.load(Ordering::Relaxed);
    if m > w {
        m = w;
    }
    m as jlong
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_taprootHechas(_e: JNIEnv, _c: JClass) -> jlong {
    TR_DONE.load(Ordering::Relaxed) as jlong
}
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_taprootAncho(_e: JNIEnv, _c: JClass) -> jlong {
    TR_WIDTH.load(Ordering::Relaxed) as jlong
}
