//! Pollard's Kangaroo para el logaritmo discreto en un intervalo, portado de
//! kangaroo.h a Rust puro.
//!
//! Dado P = k·G con k en [a,b], encuentra k en ~√W operaciones (W = b-a). Dos
//! rebaños de "canguros" saltan por la curva; cada salto depende solo de la x del
//! punto, así que dos canguros que pisan el mismo punto se quedan pegados. Los
//! MANSOS salen de d·G (log conocido), los SALVAJES de P + d·G (log k+d). Al
//! coincidir un manso y un salvaje: k = dist_manso − dist_salvaje. Solo se apuntan
//! los PUNTOS DISTINGUIDOS (x con dbits bajos a cero) en una tabla con persistencia
//! a disco, para sobrevivir entre sesiones.
//!
//! Motor por defecto: Gaudry-Schost con mapa de negación (−P = (x,−y) comparte x,
//! parte el espacio por √2). Trae ciclos estériles que se detectan con una ventana
//! y se escapan con un salto fuera de la tabla; ver los comentarios de kg_run.
//!
//! La aritmética EC viene de crate::ec (validada contra vectores oficiales). El
//! formato binario de la tabla (cabecera KgCab/KgCabM + entradas) se conserva byte
//! a byte igual que el C++ para que Kotlin reanude tablas ya guardadas. La
//! aceleración por GPU (Vulkan) de kangaroo.h NO se porta aquí: comparte el mismo
//! contexto y se restaura en el bloque del host GPU (ash); mientras tanto las JNI
//! setUsarGpu/gpuSaltos/gpuEstado quedan inertes en C++.

#![allow(clippy::needless_range_loop)]

use std::sync::atomic::{AtomicI32, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::io::{Read, Write};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use jni::objects::{JClass, JString};
use jni::sys::{jboolean, jint, jlong, jstring, JNI_FALSE, JNI_TRUE};
use jni::JNIEnv;

use crate::ec::field::{self as f, Fe};
use crate::ec::group::{self, Jp};

// El host GPU (Vulkan/ash) es submódulo: ve los elementos privados de kangaroo
// (el contexto Kg, la tabla, las ops escalares, kg_resolver) por `super::`.
#[path = "kangaroo_gpu.rs"]
mod gpu_host;

// ───────────────────────── parámetros fijos ─────────────────────────

const KG_MAX_JUMPS: usize = 128;
const KG_MAX_OBJ: usize = 64;
const KG_VENTANA: usize = 16;
const KG_RESERVA: usize = 512;
const KG_FACTOR_SIN_DP: u64 = 20;

/// Mapa de negación: la app siempre lo usa (Gaudry-Schost).
const KG_NEGACION: bool = true;
/// Tabla de saltos: 0 = potencias de dos (solo para el motor sin negación).
const KG_POLITICA_SALTOS: i32 = 0;

const KG_MAGIC: u32 = 0x474E414B; // "KANG"
const KG_VER_GS: u32 = 6;
const KG_VER_SIN_CENTRAR: u32 = 3;
const KG_VER_CON_ENVIADO: u32 = 2;
const KG_VER_SIN_ENVIADO: u32 = 1;
const KG_BITS_SALTOS_ROTOS: i32 = 118;
const KG_MAGIC_MANSOS: u32 = 0x534D474B; // "KGMS"

// ───────────────────────── escalares de 256 bits ─────────────────────────

type Sc = [u64; 4];

/// Orden del grupo secp256k1.
const SC_N: Sc = [
    0xBFD25E8CD0364141,
    0xBAAEDCE6AF48A03B,
    0xFFFFFFFFFFFFFFFE,
    0xFFFFFFFFFFFFFFFF,
];

#[inline]
fn sc_is_zero(a: &Sc) -> bool {
    a[0] | a[1] | a[2] | a[3] == 0
}
#[inline]
fn sc_cmp(a: &Sc, b: &Sc) -> i32 {
    for i in (0..4).rev() {
        if a[i] > b[i] {
            return 1;
        }
        if a[i] < b[i] {
            return -1;
        }
    }
    0
}
#[inline]
fn sc_add_u64(r: &mut Sc, v: u64) {
    let mut c = v as u128;
    let mut i = 0;
    while i < 4 && c != 0 {
        let s = r[i] as u128 + c;
        r[i] = s as u64;
        c = s >> 64;
        i += 1;
    }
}
/// Suma plana de 256 bits (descarta el acarreo final, como el C++).
#[inline]
fn sc_add(a: &Sc, b: &Sc) -> Sc {
    let mut r = [0u64; 4];
    let mut c = 0u128;
    for i in 0..4 {
        let t = a[i] as u128 + b[i] as u128 + c;
        r[i] = t as u64;
        c = t >> 64;
    }
    r
}
/// r = a − b. Devuelve (r, true) si a ≥ b, (r, false) si se fue en negativo.
#[inline]
fn sc_sub(a: &Sc, b: &Sc) -> (Sc, bool) {
    let mut r = [0u64; 4];
    let mut borrow = 0u128;
    for i in 0..4 {
        let t = (a[i] as u128)
            .wrapping_sub(b[i] as u128)
            .wrapping_sub(borrow);
        r[i] = t as u64;
        borrow = (t >> 127) & 1;
    }
    (r, borrow == 0)
}
/// r = (a + b) mod n. Exige a,b < n.
#[inline]
fn sc_add_n(a: &Sc, b: &Sc) -> Sc {
    let mut t = [0u64; 4];
    let mut c = 0u128;
    for i in 0..4 {
        let s = a[i] as u128 + b[i] as u128 + c;
        t[i] = s as u64;
        c = s >> 64;
    }
    if c != 0 || sc_cmp(&t, &SC_N) >= 0 {
        sc_sub(&t, &SC_N).0
    } else {
        t
    }
}
/// r = −a mod n. Exige a < n.
#[inline]
fn sc_neg_n(a: &Sc) -> Sc {
    if sc_is_zero(a) {
        return [0; 4];
    }
    sc_sub(&SC_N, a).0
}
/// r = (a − b) mod n. Exige a,b < n.
#[inline]
fn sc_sub_n(a: &Sc, b: &Sc) -> Sc {
    let nb = sc_neg_n(b);
    sc_add_n(a, &nb)
}
/// r = a >> s.
fn sc_shr(a: &Sc, s: i32) -> Sc {
    if s >= 256 {
        return [0; 4];
    }
    let pal = (s / 64) as usize;
    let bit = s % 64;
    let mut r = [0u64; 4];
    for i in 0..4 {
        let mut v = 0u64;
        if i + pal < 4 {
            v = a[i + pal] >> bit;
            if bit != 0 && i + pal + 1 < 4 {
                v |= a[i + pal + 1] << (64 - bit);
            }
        }
        r[i] = v;
    }
    r
}
/// Cuántos bits ocupa. 0 para el cero.
fn sc_bits(a: &Sc) -> i32 {
    for w in (0..4).rev() {
        for i in (0..64).rev() {
            if (a[w] >> i) & 1 == 1 {
                return (w * 64 + i + 1) as i32;
            }
        }
    }
    0
}
fn sc_from_be32(be: &[u8]) -> Sc {
    let mut r = [0u64; 4];
    for i in 0..4 {
        let mut v = 0u64;
        for j in 0..8 {
            v |= (be[i * 8 + j] as u64) << (56 - j * 8);
        }
        r[3 - i] = v;
    }
    r
}
fn sc_to_be32(a: &Sc) -> [u8; 32] {
    let mut be = [0u8; 32];
    for i in 0..4 {
        for j in 0..8 {
            be[i * 8 + j] = (a[3 - i] >> (56 - j * 8)) as u8;
        }
    }
    be
}

// ───────────────────────── semilla de salida ─────────────────────────

/// Entropía para los puntos de salida. No criptográfica; solo hace falta que NO
/// se repita entre aparatos. /dev/urandom y, si falla, reloj + pid + pila.
fn kg_semilla(mezcla: u64) -> u64 {
    let mut s = 0u64;
    if let Ok(mut fd) = std::fs::File::open("/dev/urandom") {
        let mut b = [0u8; 8];
        if fd.read_exact(&mut b).is_ok() {
            s = u64::from_le_bytes(b);
        }
    }
    if s == 0 {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        s = now.subsec_nanos() as u64;
        s ^= now.as_secs().wrapping_mul(0x9E3779B97F4A7C15);
        s ^= (std::process::id() as u64).wrapping_mul(0xC2B2AE3D27D4EB4F);
        let stackvar = 0u8;
        s ^= (&stackvar as *const u8) as u64;
        s ^= now.as_secs();
    }
    s ^= mezcla.wrapping_mul(0x9E3779B97F4A7C15);
    s = s.wrapping_add(0x9E3779B97F4A7C15);
    let mut z = s;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
    z ^ (z >> 31)
}

// ───────────────────────── EC auxiliar ─────────────────────────

/// k·G con k escalar (limbs LE). infinito si k = 0.
#[inline]
fn kg_mul_g(k: &Sc) -> Jp {
    group::mul_g_be(&sc_to_be32(k))
}

/// Descomprime 33 bytes a (x,y) afín. None si no está en la curva (= kg_decompress).
fn kg_decompress(pub33: &[u8]) -> Option<(Fe, Fe)> {
    let p = group::descomprimir(pub33)?;
    Some((p.x, p.y)) // descomprimir devuelve z=1, así que x,y ya son afines
}

// ───────────────────────── tabla de puntos distinguidos ─────────────────────────

#[derive(Clone)]
struct Dp {
    kx: [u64; 2],
    dist: Sc,
    manso: u8,
    usado: u8,
    obj: u16,
}
impl Dp {
    fn vacio() -> Dp {
        Dp {
            kx: [0; 2],
            dist: [0; 4],
            manso: 0,
            usado: 0,
            obj: 0,
        }
    }
}

struct DpTable {
    slots: Vec<Dp>,
    mask: u64,
    guardados: u64,
}

/// Resultado de insertar un distinguido.
struct Colision {
    res: bool,       // colisión útil (otro rebaño en el mismo punto)
    otro: Sc,        // distancia del que ya estaba
    otro_obj: i32,   // objetivo del que ya estaba (para mansos que chocan con salvajes)
    mismo: bool,     // mismo rebaño: canguro pegado (no útil)
}

impl DpTable {
    fn nueva(bits: i32) -> Option<DpTable> {
        if !(1..=40).contains(&bits) {
            return None;
        }
        let cap = 1u64 << bits;
        Some(DpTable {
            slots: vec![Dp::vacio(); cap as usize],
            mask: cap - 1,
            guardados: 0,
        })
    }

    /// Inserta un distinguido. Ver dp_insert en kangaroo.h.
    fn insert(&mut self, kx: &[u64; 2], dist: &Sc, manso: i32, obj: i32) -> Colision {
        let mut out = Colision {
            res: false,
            otro: [0; 4],
            otro_obj: 0,
            mismo: false,
        };
        let h = (kx[0] ^ kx[1].wrapping_mul(0x9E3779B97F4A7C15)) & self.mask;
        let mut i = 0u64;
        while i <= self.mask {
            let idx = (h.wrapping_add(i) & self.mask) as usize;
            let (usado, skx0, skx1, smanso, sdist, sobj) = {
                let s = &self.slots[idx];
                (s.usado, s.kx[0], s.kx[1], s.manso, s.dist, s.obj)
            };
            if usado == 0 {
                // Hueco libre: si la tabla está casi llena se deja de guardar.
                if self.guardados * 10 < (self.mask + 1) * 9 {
                    let s = &mut self.slots[idx];
                    s.kx = *kx;
                    s.dist = *dist;
                    s.manso = manso as u8;
                    s.usado = 1;
                    s.obj = obj as u16;
                    self.guardados += 1;
                }
                break;
            }
            if skx0 == kx[0] && skx1 == kx[1] {
                if smanso != manso as u8 {
                    out.otro = sdist;
                    out.otro_obj = sobj as i32;
                    out.res = true;
                } else {
                    out.mismo = true;
                }
                break;
            }
            i += 1;
        }
        out
    }
}

// ───────────────────────── cabeceras de persistencia ─────────────────────────

/// KgCab de 128 bytes: magic,ver,pub[33],ini[32],fin[32], (3 pad), dbits, ops, n.
#[allow(clippy::too_many_arguments)]
fn kgcab_bytes(
    ver: u32,
    pub33: &[u8; 33],
    ini: &[u8; 32],
    fin: &[u8; 32],
    dbits: u32,
    ops: u64,
    n: u64,
) -> [u8; 128] {
    let mut c = [0u8; 128];
    c[0..4].copy_from_slice(&KG_MAGIC.to_le_bytes());
    c[4..8].copy_from_slice(&ver.to_le_bytes());
    c[8..41].copy_from_slice(pub33);
    c[41..73].copy_from_slice(ini);
    c[73..105].copy_from_slice(fin);
    // 105..108 relleno de alineación (ceros)
    c[108..112].copy_from_slice(&dbits.to_le_bytes());
    c[112..120].copy_from_slice(&ops.to_le_bytes());
    c[120..128].copy_from_slice(&n.to_le_bytes());
    c
}

struct KgCab {
    magic: u32,
    ver: u32,
    pub33: [u8; 33],
    ini: [u8; 32],
    fin: [u8; 32],
    dbits: u32,
    ops: u64,
    n: u64,
}
fn kgcab_parse(c: &[u8; 128]) -> KgCab {
    let mut pub33 = [0u8; 33];
    pub33.copy_from_slice(&c[8..41]);
    let mut ini = [0u8; 32];
    ini.copy_from_slice(&c[41..73]);
    let mut fin = [0u8; 32];
    fin.copy_from_slice(&c[73..105]);
    KgCab {
        magic: u32::from_le_bytes(c[0..4].try_into().unwrap()),
        ver: u32::from_le_bytes(c[4..8].try_into().unwrap()),
        pub33,
        ini,
        fin,
        dbits: u32::from_le_bytes(c[108..112].try_into().unwrap()),
        ops: u64::from_le_bytes(c[112..120].try_into().unwrap()),
        n: u64::from_le_bytes(c[120..128].try_into().unwrap()),
    }
}

/// KgCabM de 88 bytes: magic,ver,ini[32],fin[32],dbits, (4 pad), n.
fn kgcabm_bytes(ver: u32, ini: &[u8; 32], fin: &[u8; 32], dbits: u32, n: u64) -> [u8; 88] {
    let mut c = [0u8; 88];
    c[0..4].copy_from_slice(&KG_MAGIC_MANSOS.to_le_bytes());
    c[4..8].copy_from_slice(&ver.to_le_bytes());
    c[8..40].copy_from_slice(ini);
    c[40..72].copy_from_slice(fin);
    c[72..76].copy_from_slice(&dbits.to_le_bytes());
    // 76..80 relleno
    c[80..88].copy_from_slice(&n.to_le_bytes());
    c
}

// ───────────────────────── guardar / recuperar ─────────────────────────

/// Ruta de la tabla para ESTE rango. Si en `base` hay una tabla de otra clave u
/// otro rango, se usa `base.r<hash>`. Ver kg_ruta_rango en kangaroo.h.
fn kg_ruta_rango(base: &str, pub33: &[u8; 33], ini: &[u8; 32], fin: &[u8; 32]) -> String {
    if base.is_empty() {
        return String::new();
    }
    let datos = match std::fs::File::open(base) {
        Ok(mut fd) => {
            let mut c = [0u8; 128];
            if fd.read_exact(&mut c).is_ok() {
                Some(kgcab_parse(&c))
            } else {
                None
            }
        }
        Err(_) => return base.to_string(), // no hay nada: se usa tal cual
    };
    if let Some(c) = datos {
        if c.magic == KG_MAGIC && &c.pub33 == pub33 && &c.ini == ini && &c.fin == fin {
            return base.to_string(); // es de este rango
        }
        if c.magic != KG_MAGIC {
            return base.to_string(); // no es una tabla: se reescribe como antes
        }
        // FNV-1a de pub|ini|fin
        let mut hh = 2166136261u32;
        for &b in pub33.iter() {
            hh ^= b as u32;
            hh = hh.wrapping_mul(16777619);
        }
        for &b in ini.iter() {
            hh ^= b as u32;
            hh = hh.wrapping_mul(16777619);
        }
        for &b in fin.iter() {
            hh ^= b as u32;
            hh = hh.wrapping_mul(16777619);
        }
        format!("{}.r{:08x}", base, hh)
    } else {
        base.to_string()
    }
}

/// Escribe a `ruta.tmp` y renombra: si matan la app a mitad, lo anterior queda entero.
fn dp_save(
    t: &DpTable,
    ruta: &str,
    pub33: &[u8; 33],
    ini: &[u8; 32],
    fin: &[u8; 32],
    dbits: i32,
    ops: u64,
) -> bool {
    if ruta.is_empty() {
        return false;
    }
    let tmp = format!("{}.tmp", ruta);
    let mut f = match std::fs::File::create(&tmp) {
        Ok(f) => f,
        Err(_) => return false,
    };
    let ver = if KG_NEGACION { KG_VER_GS } else { KG_VER_SIN_CENTRAR };
    let n = t.guardados;
    let mut ok = f
        .write_all(&kgcab_bytes(ver, pub33, ini, fin, dbits as u32, ops, n))
        .is_ok();
    let mut escritas = 0u64;
    if ok {
        let mut buf = Vec::with_capacity(50);
        for s in &t.slots {
            if s.usado == 0 {
                continue;
            }
            buf.clear();
            buf.extend_from_slice(&s.kx[0].to_le_bytes());
            buf.extend_from_slice(&s.kx[1].to_le_bytes());
            for w in 0..4 {
                buf.extend_from_slice(&s.dist[w].to_le_bytes());
            }
            buf.push(s.manso);
            buf.push(0u8); // columna_vieja (KG_VER_CON_ENVIADO: se escribe 0 y se ignora)
            if f.write_all(&buf).is_err() {
                ok = false;
                break;
            }
            escritas += 1;
        }
    }
    if ok && f.flush().is_err() {
        ok = false;
    }
    drop(f);
    if !ok || escritas != n {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    if std::fs::rename(&tmp, ruta).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    true
}

/// Carga una tabla. Devuelve (entradas, ops). (0,0) si el fichero no sirve.
fn dp_load(
    t: &mut DpTable,
    ruta: &str,
    pub33: &[u8; 33],
    ini: &[u8; 32],
    fin: &[u8; 32],
    dbits: i32,
) -> (u64, u64) {
    if ruta.is_empty() {
        return (0, 0);
    }
    let f = match std::fs::File::open(ruta) {
        Ok(f) => f,
        Err(_) => return (0, 0),
    };
    let mut r = std::io::BufReader::new(f);
    let mut cab = [0u8; 128];
    if r.read_exact(&mut cab).is_err() {
        return (0, 0);
    }
    let c = kgcab_parse(&cab);
    let es_gs = c.ver == KG_VER_GS;
    let motor_gs = KG_NEGACION;
    if c.magic != KG_MAGIC
        || es_gs != motor_gs
        || (c.ver != KG_VER_GS
            && c.ver != KG_VER_SIN_CENTRAR
            && c.ver != KG_VER_CON_ENVIADO
            && c.ver != KG_VER_SIN_ENVIADO)
        || c.dbits != dbits as u32
        || &c.pub33 != pub33
        || &c.ini != ini
        || &c.fin != fin
    {
        return (0, 0);
    }
    let (ancho, ok) = sc_sub(&sc_from_be32(fin), &sc_from_be32(ini));
    if !ok {
        return (0, 0);
    }
    let medio = sc_shr(&ancho, 1);
    if (c.ver == KG_VER_SIN_ENVIADO || c.ver == KG_VER_CON_ENVIADO)
        && sc_bits(&ancho) > KG_BITS_SALTOS_ROTOS
    {
        return (0, 0);
    }
    let fichero_centrado = es_gs;
    let motor_centrado = KG_NEGACION;
    if fichero_centrado && !motor_centrado {
        return (0, 0);
    }
    let con_enviado = c.ver != KG_VER_SIN_ENVIADO;
    let mut leidas = 0u64;
    for _ in 0..c.n {
        let mut kxb = [0u8; 16];
        if r.read_exact(&mut kxb).is_err() {
            break;
        }
        let mut distb = [0u8; 32];
        if r.read_exact(&mut distb).is_err() {
            break;
        }
        let mut mb = [0u8; 1];
        if r.read_exact(&mut mb).is_err() {
            break;
        }
        if con_enviado {
            let mut cb = [0u8; 1];
            if r.read_exact(&mut cb).is_err() {
                break;
            }
        }
        let kx = [
            u64::from_le_bytes(kxb[0..8].try_into().unwrap()),
            u64::from_le_bytes(kxb[8..16].try_into().unwrap()),
        ];
        let mut d = [0u64; 4];
        for w in 0..4 {
            d[w] = u64::from_le_bytes(distb[w * 8..w * 8 + 8].try_into().unwrap());
        }
        let manso = mb[0];
        if manso == 0 && fichero_centrado != motor_centrado {
            if motor_centrado {
                d = sc_add_n(&d, &medio);
            } else {
                d = sc_sub_n(&d, &medio);
            }
        }
        t.insert(&kx, &d, manso as i32, 0);
        leidas += 1;
    }
    (leidas, c.ops)
}

/// Guarda solo los mansos (tabla compartida de la auditoría Weak).
fn dp_save_mansos(t: &DpTable, ruta: &str, ini: &[u8; 32], fin: &[u8; 32], dbits: i32) -> bool {
    if ruta.is_empty() {
        return false;
    }
    let tmp = format!("{}.tmp", ruta);
    let mut f = match std::fs::File::create(&tmp) {
        Ok(f) => f,
        Err(_) => return false,
    };
    let nm = t.slots.iter().filter(|s| s.usado != 0 && s.manso != 0).count() as u64;
    let ver = if KG_NEGACION { KG_VER_GS } else { KG_VER_SIN_CENTRAR };
    let mut ok = f.write_all(&kgcabm_bytes(ver, ini, fin, dbits as u32, nm)).is_ok();
    let mut escritas = 0u64;
    if ok {
        let mut buf = Vec::with_capacity(48);
        for s in &t.slots {
            if s.usado == 0 || s.manso == 0 {
                continue;
            }
            buf.clear();
            buf.extend_from_slice(&s.kx[0].to_le_bytes());
            buf.extend_from_slice(&s.kx[1].to_le_bytes());
            for w in 0..4 {
                buf.extend_from_slice(&s.dist[w].to_le_bytes());
            }
            if f.write_all(&buf).is_err() {
                ok = false;
                break;
            }
            escritas += 1;
        }
    }
    if ok && f.flush().is_err() {
        ok = false;
    }
    drop(f);
    if !ok || escritas != nm {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    if std::fs::rename(&tmp, ruta).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    true
}

fn dp_load_mansos(t: &mut DpTable, ruta: &str, ini: &[u8; 32], fin: &[u8; 32], dbits: i32) -> u64 {
    if ruta.is_empty() {
        return 0;
    }
    let f = match std::fs::File::open(ruta) {
        Ok(f) => f,
        Err(_) => return 0,
    };
    let mut r = std::io::BufReader::new(f);
    let mut cab = [0u8; 88];
    if r.read_exact(&mut cab).is_err() {
        return 0;
    }
    let magic = u32::from_le_bytes(cab[0..4].try_into().unwrap());
    let ver = u32::from_le_bytes(cab[4..8].try_into().unwrap());
    let dbits_f = u32::from_le_bytes(cab[72..76].try_into().unwrap());
    let n = u64::from_le_bytes(cab[80..88].try_into().unwrap());
    let es_gs = ver == KG_VER_GS;
    if magic != KG_MAGIC_MANSOS
        || es_gs != KG_NEGACION
        || dbits_f != dbits as u32
        || &cab[8..40] != &ini[..]
        || &cab[40..72] != &fin[..]
    {
        return 0;
    }
    let mut leidas = 0u64;
    for _ in 0..n {
        let mut kxb = [0u8; 16];
        if r.read_exact(&mut kxb).is_err() {
            break;
        }
        let mut distb = [0u8; 32];
        if r.read_exact(&mut distb).is_err() {
            break;
        }
        let kx = [
            u64::from_le_bytes(kxb[0..8].try_into().unwrap()),
            u64::from_le_bytes(kxb[8..16].try_into().unwrap()),
        ];
        let mut d = [0u64; 4];
        for w in 0..4 {
            d[w] = u64::from_le_bytes(distb[w * 8..w * 8 + 8].try_into().unwrap());
        }
        t.insert(&kx, &d, 1, 0); // todos mansos
        leidas += 1;
    }
    leidas
}

// ───────────────────────── hex ─────────────────────────

fn hexval(c: u8) -> i32 {
    match c {
        b'0'..=b'9' => (c - b'0') as i32,
        b'a'..=b'f' => (c - b'a' + 10) as i32,
        b'A'..=b'F' => (c - b'A' + 10) as i32,
        _ => -1,
    }
}

fn hex_a_bytes(h: &str, maxb: usize) -> Option<Vec<u8>> {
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

/// hex a 32 bytes big-endian alineado a la derecha (admite 0x y longitud impar).
fn kg_hex_a_be32(h: &str) -> Option<[u8; 32]> {
    let mut b = h.as_bytes();
    if b.len() > 2 && b[0] == b'0' && (b[1] == b'x' || b[1] == b'X') {
        b = &b[2..];
    }
    let mut start = 0;
    while b.len() - start > 1 && b[start] == b'0' {
        start += 1;
    }
    let b = &b[start..];
    let l = b.len();
    if l == 0 || l > 64 {
        return None;
    }
    let mut out = [0u8; 32];
    let mut byte = 31i32;
    let mut alto = false;
    for i in (0..l).rev() {
        let v = match b[i] {
            c @ b'0'..=b'9' => c - b'0',
            c @ b'a'..=b'f' => c - b'a' + 10,
            c @ b'A'..=b'F' => c - b'A' + 10,
            _ => return None,
        };
        if byte < 0 {
            return None;
        }
        if !alto {
            out[byte as usize] = v;
            alto = true;
        } else {
            out[byte as usize] |= v << 4;
            alto = false;
            byte -= 1;
        }
    }
    Some(out)
}

fn hexstr(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        s.push_str(&format!("{:02x}", x));
    }
    s
}

// ───────────────────────── contexto de la búsqueda ─────────────────────────

struct Res {
    k: Sc,
    k_obj: Vec<Sc>,
}

pub struct Kg {
    n_obj: usize,
    objetivo: Vec<Jp>,
    obj_x: Vec<Fe>,
    obj_y: Vec<Fe>,
    rango_ini: Sc,
    ancho: Sc,
    bits: i32,
    desp: Sc,
    medio: Sc,
    negacion: bool,
    nesc: usize,
    njumps: usize,
    jx: Vec<Fe>,
    jy: Vec<Fe>,
    jlen: Vec<Sc>,
    dbits: i32,
    dmask: u64,
    politica_salida: i32,
    salvaje_shift: i32,
    soltar_muertos: bool,

    tabla: Mutex<DpTable>,
    encontrado: AtomicI32,
    encontrado_obj: Vec<AtomicI32>,
    n_encontrados: AtomicI32,
    res: Mutex<Res>,
    saltos: AtomicI64,
    pegados: AtomicI64,
    rescatados: AtomicI64,
    escapes: AtomicI64,
    escapes_repe: AtomicI64,
    parar: AtomicI32,
    cpu_limite: AtomicI32,
}

/// Rellena la tabla de saltos a partir de una semilla fija (del rango o de la
/// clave pública), con longitudes de `lb` bits. `n0..n0+n` casillas.
fn construir_saltos(jx: &mut [Fe], jy: &mut [Fe], jlen: &mut [Sc], n: usize, s0: u64, lb: i32) {
    let mut s = s0;
    for i in 0..n {
        let mut jl = [0u64; 4];
        for w in 0..4 {
            s = s.wrapping_add(0x9E3779B97F4A7C15);
            let mut z = s;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
            jl[w] = z ^ (z >> 31);
        }
        let top = ((lb - 1) / 64) as usize;
        let sh = (lb - 1) % 64;
        for w in (top + 1..4).rev() {
            jl[w] = 0;
        }
        if sh < 63 {
            jl[top] &= (1u64 << (sh + 1)) - 1;
        }
        if sc_bits(&jl) == 0 {
            jl = [1, 0, 0, 0];
        }
        let sp = kg_mul_g(&jl);
        let (x, y) = group::a_afin(&sp).unwrap_or((f::ZERO, f::ZERO));
        jx[i] = x;
        jy[i] = y;
        jlen[i] = jl;
    }
}

/// Prepara la búsqueda. pubs33 = n_obj claves comprimidas pegadas (33 bytes c/u).
fn kg_setup_full(
    pubs33: &[u8],
    n_obj: usize,
    saltos_rango: bool,
    ini: &[u8; 32],
    fin: &[u8; 32],
    dp_bits: i32,
    tabla_bits: i32,
) -> Option<Kg> {
    if n_obj < 1 || n_obj > KG_MAX_OBJ {
        return None;
    }
    if pubs33.len() < 33 * n_obj {
        return None;
    }
    let rango_ini = sc_from_be32(ini);
    let b = sc_from_be32(fin);
    let (ancho, ok) = sc_sub(&b, &rango_ini);
    if !ok {
        return None;
    }
    let bits = sc_bits(&ancho);
    if bits < 4 {
        return None;
    }
    let medio = sc_shr(&ancho, 1);
    let negacion = KG_NEGACION;
    let desp = if negacion {
        sc_add(&rango_ini, &medio)
    } else {
        rango_ini
    };

    let tiene_desp = !sc_is_zero(&desp);
    let (ax, nay) = if tiene_desp {
        let ag = kg_mul_g(&desp);
        let (axx, ayy) = group::a_afin(&ag)?;
        (axx, f::neg(&ayy))
    } else {
        (f::ZERO, f::ZERO)
    };

    let mut objetivo: Vec<Jp> = Vec::with_capacity(n_obj);
    let mut obj_x: Vec<Fe> = vec![f::ZERO; n_obj];
    let mut obj_y: Vec<Fe> = vec![f::ZERO; n_obj];
    let mut k_obj: Vec<Sc> = vec![[0u64; 4]; n_obj];
    let encontrado_obj: Vec<AtomicI32> = (0..n_obj).map(|_| AtomicI32::new(0)).collect();
    let mut n_encontrados = 0i32;
    let mut k_global = [0u64; 4];

    for j in 0..n_obj {
        let (px, py) = kg_decompress(&pubs33[33 * j..33 * j + 33])?;
        let p = Jp { x: px, y: py, z: f::ONE };
        let o = if !tiene_desp {
            p
        } else {
            let o = group::sumar_afin(&p, &ax, &nay); // P − desp·G
            if o.es_infinito() {
                // la clave es exactamente desp: objetivo resuelto, sin salvajes
                k_obj[j] = desp;
                k_global = desp;
                encontrado_obj[j].store(1, Ordering::SeqCst);
                n_encontrados += 1;
                objetivo.push(o);
                continue; // obj_x/obj_y quedan a cero
            }
            o
        };
        if let Some((x, y)) = group::a_afin(&o) {
            obj_x[j] = x;
            obj_y[j] = y;
        }
        objetivo.push(o);
    }

    // ---- Tabla de saltos ----
    let mut jx = vec![f::ZERO; KG_MAX_JUMPS];
    let mut jy = vec![f::ZERO; KG_MAX_JUMPS];
    let mut jlen = vec![[0u64; 4]; KG_MAX_JUMPS];
    let njumps;
    let mut nesc = 0usize;

    if negacion {
        // Gaudry-Schost con negación: 64 normales + 64 de escape, al azar de una
        // semilla fija, todas de media 2^(lb-1) con lb = 1,5·dbits + 11.
        let n = (KG_MAX_JUMPS / 2).min(64);
        njumps = n;
        nesc = KG_MAX_JUMPS - n;
        let mut s = 0xA5A5A5A5DEADBEEFu64;
        if saltos_rango {
            for i in 0..4 {
                s = s.wrapping_mul(0x100000001B3) ^ ancho[i];
            }
            s = s.wrapping_mul(0x100000001B3) ^ dp_bits as u64;
        } else {
            for i in 0..33 {
                s = s.wrapping_mul(0x100000001B3) ^ pubs33[i] as u64;
            }
        }
        let mut lb = (3 * dp_bits) / 2 + 11;
        if lb > bits - 3 {
            lb = bits - 3;
        }
        if lb < 4 {
            lb = 4;
        }
        construir_saltos(&mut jx, &mut jy, &mut jlen, n + nesc, s, lb);
    } else {
        // Potencias de dos: S[i] = 2^i·G.
        let objetivo_n = bits as f64 / 2.0 - 1.0;
        let mut nd = if objetivo_n > 1.0 { objetivo_n } else { 1.0 };
        for _ in 0..40 {
            let mut l = 0.0;
            let mut v = if nd > 1.0 { nd } else { 1.0 };
            while v >= 2.0 {
                v /= 2.0;
                l += 1.0;
            }
            l += v - 1.0;
            nd = objetivo_n + l;
        }
        let mut n = (nd + 0.5) as i32;
        if n > (KG_MAX_JUMPS - 1) as i32 {
            n = (KG_MAX_JUMPS - 1) as i32;
        }
        if n < 4 {
            n = 4;
        }
        njumps = n as usize;
        let mut sp = Jp { x: f::GX, y: f::GY, z: f::ONE };
        for i in 0..njumps {
            let (x, y) = group::a_afin(&sp).unwrap_or((f::ZERO, f::ZERO));
            jx[i] = x;
            jy[i] = y;
            let mut jl = [0u64; 4];
            jl[i / 64] = 1u64 << (i % 64);
            jlen[i] = jl;
            sp = group::doblar(&sp);
        }
        let _ = KG_POLITICA_SALTOS; // solo potencias de dos implementadas aquí
    }

    // Salto de escape (solo sin negación): en la casilla njumps, fuera de la tabla.
    if !negacion {
        let mut le = [3u64, 0, 0, 0]; // 3 no es potencia de dos
        for _ in 0..64 {
            let mut choca = false;
            for i in 0..njumps {
                if sc_cmp(&jlen[i], &le) == 0 {
                    choca = true;
                    break;
                }
            }
            if !choca {
                break;
            }
            sc_add_u64(&mut le, 2);
        }
        jlen[njumps] = le;
        let e = kg_mul_g(&le);
        let (x, y) = group::a_afin(&e).unwrap_or((f::ZERO, f::ZERO));
        jx[njumps] = x;
        jy[njumps] = y;
    }

    let dmask = if dp_bits >= 64 {
        !0u64
    } else {
        (1u64 << dp_bits) - 1
    };
    let tabla = DpTable::nueva(tabla_bits)?;

    let encontrado = if n_encontrados >= n_obj as i32 { 1 } else { 0 };

    Some(Kg {
        n_obj,
        objetivo,
        obj_x,
        obj_y,
        rango_ini,
        ancho,
        bits,
        desp,
        medio,
        negacion,
        nesc,
        njumps,
        jx,
        jy,
        jlen,
        dbits: dp_bits,
        dmask,
        politica_salida: 2,
        salvaje_shift: 3,
        soltar_muertos: true,
        tabla: Mutex::new(tabla),
        encontrado: AtomicI32::new(encontrado),
        encontrado_obj,
        n_encontrados: AtomicI32::new(n_encontrados),
        res: Mutex::new(Res { k: k_global, k_obj }),
        saltos: AtomicI64::new(0),
        pegados: AtomicI64::new(0),
        rescatados: AtomicI64::new(0),
        escapes: AtomicI64::new(0),
        escapes_repe: AtomicI64::new(0),
        parar: AtomicI32::new(0),
        cpu_limite: AtomicI32::new(100),
    })
}

fn kg_setup(pub33: &[u8], ini: &[u8; 32], fin: &[u8; 32], dp_bits: i32, tabla_bits: i32) -> Option<Kg> {
    kg_setup_full(pub33, 1, false, ini, fin, dp_bits, tabla_bits)
}
fn kg_setup_multi(
    pubs33: &[u8],
    n_obj: usize,
    ini: &[u8; 32],
    fin: &[u8; 32],
    dp_bits: i32,
    tabla_bits: i32,
) -> Option<Kg> {
    kg_setup_full(pubs33, n_obj, true, ini, fin, dp_bits, tabla_bits)
}

// ───────────────────────── resolver una colisión ─────────────────────────

fn lk<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Prueba UN candidato kp (incógnita trasladada). Guarda la clave si cuadra.
fn kg_resolver_uno(c: &Kg, kp: &Sc, obj: usize) -> bool {
    let chk = kg_mul_g(kp);
    if chk.es_infinito() {
        return false;
    }
    let (cx, cy) = match group::a_afin(&chk) {
        Some(v) => v,
        None => return false,
    };
    if cx != c.obj_x[obj] || cy != c.obj_y[obj] {
        return false;
    }
    let kfinal = sc_add_n(kp, &c.desp);
    let (rel, ok) = sc_sub(&kfinal, &c.rango_ini);
    if !ok {
        return false;
    }
    if sc_cmp(&rel, &c.ancho) > 0 {
        return false;
    }
    {
        let mut r = lk(&c.res);
        r.k_obj[obj] = kfinal;
        r.k = kfinal;
    }
    if c.encontrado_obj[obj]
        .compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
        && c.n_encontrados.fetch_add(1, Ordering::SeqCst) + 1 >= c.n_obj as i32
    {
        c.encontrado.store(1, Ordering::SeqCst);
    }
    true
}

fn kg_resolver(c: &Kg, d_mio: &Sc, manso_mio: bool, d_otro: &Sc, obj: usize) -> bool {
    let (manso, salvaje) = if manso_mio {
        (*d_mio, *d_otro)
    } else {
        (*d_otro, *d_mio)
    };
    let kp = sc_sub_n(&manso, &salvaje);
    if kg_resolver_uno(c, &kp, obj) {
        return true;
    }
    if c.negacion {
        let nm = sc_neg_n(&manso);
        let kp2 = sc_sub_n(&nm, &salvaje);
        if kg_resolver_uno(c, &kp2, obj) {
            return true;
        }
    }
    false
}

// ───────────────────────── el rebaño ─────────────────────────

#[derive(Clone)]
struct Kangaroo {
    x: Fe,
    y: Fe,
    dist: Sc,
    manso: bool,
    obj: usize,
    eps: i32,
    ventana: [[u64; 2]; KG_VENTANA],
    vn: usize,
    vpos: usize,
    esc_obj: [u64; 2],
    esc_act: bool,
    ult_esc: [u64; 2],
    ult_esc_ok: bool,
    pasos_sin_dp: u64,
    gs_esc: [[u64; 2]; 4],
    gs_ep: usize,
}
impl Kangaroo {
    fn nuevo() -> Kangaroo {
        Kangaroo {
            x: f::ZERO,
            y: f::ZERO,
            dist: [0; 4],
            manso: false,
            obj: 0,
            eps: 1,
            ventana: [[0; 2]; KG_VENTANA],
            vn: 0,
            vpos: 0,
            esc_obj: [0; 2],
            esc_act: false,
            ult_esc: [0; 2],
            ult_esc_ok: false,
            pasos_sin_dp: 0,
            gs_esc: [[0; 2]; 4],
            gs_ep: 0,
        }
    }
}

struct Reserva {
    x: Vec<Fe>,
    y: Vec<Fe>,
    d: Vec<Sc>,
    n: usize,
}
impl Reserva {
    fn nueva() -> Reserva {
        Reserva {
            x: Vec::new(),
            y: Vec::new(),
            d: Vec::new(),
            n: 0,
        }
    }
}

struct Walk {
    rng: u64,
    reserva: [Reserva; 2], // [0] salvajes, [1] mansos
    disp_bits: i32,
    tope_sin_dp: u64,
    disp_s: Sc,
    rango_m: Sc,
    bits_disp: i32,
    bits_rm: i32,
    centro: Sc,
    gs_octavo: Sc,
    gs_dieciseisavo: Sc,
    bits_medio: i32,
    bits_octavo: i32,
}

#[inline]
fn elige_salto(njumps: usize, jmask: u64, x0: u64) -> usize {
    if jmask != 0 {
        (x0 & jmask) as usize
    } else {
        (x0 % njumps as u64) as usize
    }
}

impl Walk {
    #[inline]
    fn next(&mut self) -> u64 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        self.rng
    }

    /// Un valor al azar en [0, lim) por rechazo.
    fn azar_bajo(&mut self, lim: &Sc, lim_bits: i32) -> Sc {
        for _ in 0..64 {
            let mut out = [0u64; 4];
            for j in 0..4 {
                out[j] = self.next();
            }
            let top = ((lim_bits - 1) / 64) as usize;
            let sh = (lim_bits - 1) % 64;
            for j in (top + 1..4).rev() {
                out[j] = 0;
            }
            if sh < 63 {
                out[top] &= (1u64 << (sh + 1)) - 1;
            }
            if sc_cmp(&out, lim) < 0 {
                return out;
            }
        }
        [1, 0, 0, 0]
    }

    /// Rellena la reserva batcheada de salidas (Gaudry-Schost). true si hay ≥1.
    fn rellenar(&mut self, c: &Kg, manso: bool) -> bool {
        let (ini, zona) = if manso {
            ([0u64; 4], c.medio)
        } else {
            (sc_neg_n(&self.gs_dieciseisavo), self.gs_octavo)
        };
        let dstep = sc_shr(&zona, 9); // /512
        if sc_bits(&dstep) < 2 {
            return false; // rango diminuto: una a una
        }
        let off = self.azar_bajo(&dstep, sc_bits(&dstep));
        let mut dd = sc_add_n(&ini, &off);
        let dgj = kg_mul_g(&dstep);
        let (dx, dy) = match group::a_afin(&dgj) {
            Some(v) => v,
            None => return false,
        };

        let punto = |d: &Sc| -> Option<Jp> {
            if sc_is_zero(d) {
                if manso {
                    return None;
                }
                return Some(c.objetivo[0].clone());
            }
            let dg = kg_mul_g(d);
            let r = if !manso {
                let (ax, ay) = group::a_afin(&dg)?;
                group::sumar_afin(&c.objetivo[0], &ax, &ay)
            } else {
                dg
            };
            if r.es_infinito() {
                None
            } else {
                Some(r)
            }
        };

        let mut pts: Vec<Jp> = Vec::with_capacity(KG_RESERVA);
        let mut dist: Vec<Sc> = Vec::with_capacity(KG_RESERVA);
        let mut ok: Vec<bool> = Vec::with_capacity(KG_RESERVA);

        let mut valido;
        match punto(&dd) {
            Some(p) => {
                pts.push(p);
                valido = true;
            }
            None => {
                pts.push(Jp::infinito());
                valido = false;
            }
        }
        dist.push(dd);
        ok.push(valido);

        for j in 1..KG_RESERVA {
            dd = sc_add_n(&dd, &dstep);
            if valido {
                let p = group::sumar_afin(&pts[j - 1], &dx, &dy);
                let inf = p.es_infinito();
                pts.push(p);
                valido = !inf;
            } else {
                pts.push(Jp::infinito());
            }
            if !valido {
                // infinito o doblado: se rehace
                match punto(&dd) {
                    Some(p) => {
                        pts[j] = p;
                        valido = true;
                    }
                    None => {
                        valido = false;
                    }
                }
            }
            dist.push(dd);
            ok.push(valido);
        }

        // inversión por lotes de las z de los válidos
        let mut acc = f::ONE;
        let mut pf = vec![f::ZERO; KG_RESERVA];
        for j in 0..KG_RESERVA {
            if ok[j] {
                acc = f::mul(&acc, &pts[j].z);
            }
            pf[j] = acc;
        }
        let mut inv = f::inv(&acc);

        let r = &mut self.reserva[if manso { 1 } else { 0 }];
        r.x.clear();
        r.y.clear();
        r.d.clear();
        r.n = 0;
        // reservar para no realocar
        r.x.reserve(KG_RESERVA);
        r.y.reserve(KG_RESERVA);
        r.d.reserve(KG_RESERVA);
        for j in (0..KG_RESERVA).rev() {
            if !ok[j] {
                continue;
            }
            let zi = if j > 0 {
                let d = f::mul(&inv, &pf[j - 1]);
                inv = f::mul(&inv, &pts[j].z);
                d
            } else {
                inv
            };
            let z2 = f::sqr(&zi);
            let z3 = f::mul(&z2, &zi);
            r.x.push(f::mul(&pts[j].x, &z2));
            r.y.push(f::mul(&pts[j].y, &z3));
            r.d.push(dist[j]);
            r.n += 1;
        }
        r.n > 0
    }

    /// Coloca (o recoloca) un canguro en un punto de salida.
    fn soltar(&mut self, c: &Kg, k: &mut [Kangaroo], i: usize, mut manso: bool) {
        // Multiobjetivo: cada salvaje lleva un objetivo; si el suyo ya salió, pasa
        // al siguiente, y si no queda ninguno, ayuda de manso.
        if !manso && c.n_obj > 1 {
            let mut t = k[i].obj;
            if t >= c.n_obj {
                t = 0;
            }
            if c.encontrado_obj[t].load(Ordering::Relaxed) != 0 {
                let mut nuevo: i32 = -1;
                for s in 1..=c.n_obj {
                    let cand = (t + s) % c.n_obj;
                    if c.encontrado_obj[cand].load(Ordering::Relaxed) == 0 {
                        nuevo = cand as i32;
                        break;
                    }
                }
                if nuevo < 0 {
                    manso = true;
                } else {
                    t = nuevo as usize;
                }
            }
            k[i].obj = t;
        }

        if c.negacion {
            let usa_reserva = manso || c.n_obj == 1;
            let ridx = if manso { 1 } else { 0 };
            if usa_reserva && (self.reserva[ridx].n > 0 || self.rellenar(c, manso)) {
                let r = &mut self.reserva[ridx];
                r.n -= 1;
                let n = r.n;
                let (rx, ry, rd) = (r.x[n], r.y[n], r.d[n]);
                k[i].manso = manso;
                k[i].dist = rd;
                k[i].x = rx;
                k[i].y = ry;
                k[i].eps = 1;
                k[i].vn = 0;
                k[i].vpos = 0;
                k[i].esc_act = false;
                k[i].ult_esc_ok = false;
                k[i].pasos_sin_dp = 0;
                if k[i].y[0] & 1 == 1 {
                    k[i].y = f::neg(&k[i].y);
                    k[i].eps = -1;
                }
                return;
            }
        }

        // Camino escalar: se elige la distancia d según la política.
        let d: Sc = if c.negacion {
            if manso {
                let lim = c.medio;
                self.azar_bajo(&lim, self.bits_medio)
            } else {
                let lim = self.gs_octavo;
                let lb = self.bits_octavo;
                let u = self.azar_bajo(&lim, lb);
                sc_sub_n(&u, &self.gs_dieciseisavo)
            }
        } else if c.politica_salida == 1 {
            let mut d = [0u64; 4];
            for j in 0..4 {
                d[j] = self.next();
            }
            let top = (self.disp_bits / 64) as usize;
            let sh = self.disp_bits % 64;
            for j in (top + 1..4).rev() {
                d[j] = 0;
            }
            d[top] &= if sh != 0 { (1u64 << sh) - 1 } else { 0 };
            if manso {
                d = sc_add(&d, &self.centro);
            }
            d
        } else if c.politica_salida == 2 {
            if manso {
                let lim = self.rango_m;
                let lb = self.bits_rm;
                self.azar_bajo(&lim, lb)
            } else {
                let lim = self.disp_s;
                let lb = self.bits_disp;
                self.azar_bajo(&lim, lb)
            }
        } else {
            let w = ((c.bits + 63) / 64) as usize;
            let mut d = [0u64; 4];
            for j in 0..w.min(4) {
                d[j] = self.next();
            }
            if c.bits < 256 {
                let top = ((c.bits - 1) / 64) as usize;
                let sh = (c.bits - 1) % 64;
                for j in (top + 1..4).rev() {
                    d[j] = 0;
                }
                if sh < 63 {
                    d[top] &= (1u64 << (sh + 1)) - 1;
                }
            }
            if sc_cmp(&d, &c.ancho) >= 0 {
                d = sc_sub(&d, &c.ancho).0;
            }
            d
        };

        let mut d = d;
        if sc_is_zero(&d) {
            d = [1, 0, 0, 0];
        }
        k[i].manso = manso;
        k[i].dist = d;
        k[i].eps = 1;
        k[i].vn = 0;
        k[i].vpos = 0;
        k[i].esc_act = false;
        k[i].ult_esc_ok = false;
        k[i].pasos_sin_dp = 0;
        let dg = kg_mul_g(&d);
        if manso {
            if let Some((x, y)) = group::a_afin(&dg) {
                k[i].x = x;
                k[i].y = y;
            }
        } else {
            let ob = k[i].obj;
            if let Some((dx, dy)) = group::a_afin(&dg) {
                let w2 = group::sumar_afin(&c.objetivo[ob], &dx, &dy);
                if w2.es_infinito() {
                    k[i].x = c.obj_x[ob];
                    k[i].y = c.obj_y[ob];
                    k[i].dist = [0; 4];
                } else if let Some((x, y)) = group::a_afin(&w2) {
                    k[i].x = x;
                    k[i].y = y;
                }
            }
        }
        if c.negacion && (k[i].y[0] & 1 == 1) {
            k[i].y = f::neg(&k[i].y);
            k[i].eps = -1;
        }
    }
}

/// Suelta un rebaño de n_kang canguros y los hace saltar hasta hallar o parar.
/// Puede correr desde varios hilos con el MISMO c (la tabla lleva su cerrojo).
fn kg_run(c: &Kg, n_kang: usize, semilla: u64) {
    if n_kang < 1 || c.objetivo.is_empty() {
        return;
    }

    // dispersión de salida (política 1)
    let disp_bits = {
        let lm = c.njumps as i32 - 1;
        let mut ln = 0i32;
        while (1i32 << ln) < n_kang as i32 && ln < 20 {
            ln += 1;
        }
        let mut d = lm + ln + 3;
        if d > c.bits - 2 {
            d = c.bits - 2;
        }
        if d < 1 {
            d = 1;
        }
        d
    };
    let tope_sin_dp = if c.dbits < 58 {
        KG_FACTOR_SIN_DP << c.dbits
    } else {
        !0u64
    };

    let terreno = {
        let t = if c.negacion { c.medio } else { c.ancho };
        if sc_bits(&t) == 0 {
            [1, 0, 0, 0]
        } else {
            t
        }
    };
    let mut disp_s = sc_shr(&terreno, c.salvaje_shift);
    if sc_bits(&disp_s) == 0 {
        disp_s = [1, 0, 0, 0];
    }
    let rango_m = sc_add(&terreno, &disp_s);
    let bits_disp = sc_bits(&disp_s);
    let bits_rm = sc_bits(&rango_m);

    let centro = sc_shr(&c.ancho, 1);
    let gs_octavo = {
        let g = sc_shr(&c.medio, 2); // W/8
        if sc_bits(&g) == 0 {
            [2, 0, 0, 0]
        } else {
            g
        }
    };
    let gs_dieciseisavo = sc_shr(&gs_octavo, 1);
    let bits_medio = sc_bits(&c.medio);
    let bits_octavo = sc_bits(&gs_octavo);

    let mut w = Walk {
        rng: if semilla != 0 {
            semilla
        } else {
            0x2545F4914F6CDD1D
        },
        reserva: [Reserva::nueva(), Reserva::nueva()],
        disp_bits,
        tope_sin_dp,
        disp_s,
        rango_m,
        bits_disp,
        bits_rm,
        centro,
        gs_octavo,
        gs_dieciseisavo,
        bits_medio,
        bits_octavo,
    };

    let mut k: Vec<Kangaroo> = vec![Kangaroo::nuevo(); n_kang];
    let mut den: Vec<Fe> = vec![f::ZERO; n_kang];
    let mut pfx: Vec<Fe> = vec![f::ZERO; n_kang];
    let mut jmp: Vec<usize> = vec![0; n_kang];
    let mut mal: Vec<bool> = vec![false; n_kang];

    // suelta inicial: mitad mansos (i impar), mitad salvajes (i par)
    for i in 0..n_kang {
        k[i].obj = if c.n_obj > 1 { (i >> 1) % c.n_obj } else { 0 };
        let manso = i & 1 == 1;
        w.soltar(c, &mut k, i, manso);
    }

    let jmask = if c.njumps > 0 && (c.njumps & (c.njumps - 1)) == 0 {
        (c.njumps - 1) as u64
    } else {
        0
    };

    while c.parar.load(Ordering::Relaxed) == 0 && c.encontrado.load(Ordering::Relaxed) == 0 {
        let t_ini = Instant::now();

        // 1) elegir salto y preparar denominador de cada uno
        for i in 0..n_kang {
            let mut h = elige_salto(c.njumps, jmask, k[i].x[0]);
            if k[i].esc_act && k[i].x[0] == k[i].esc_obj[0] && k[i].x[1] == k[i].esc_obj[1] {
                if c.negacion {
                    h = c.njumps + (k[i].x[1] % c.nesc as u64) as usize;
                    let mut visto = false;
                    for q in 0..4 {
                        if k[i].gs_esc[q][0] == k[i].x[0] && k[i].gs_esc[q][1] == k[i].x[1] {
                            visto = true;
                        }
                    }
                    if visto {
                        c.escapes_repe.fetch_add(1, Ordering::Relaxed);
                        let m = k[i].manso;
                        w.soltar(c, &mut k, i, m);
                        let hh = elige_salto(c.njumps, jmask, k[i].x[0]);
                        jmp[i] = hh;
                        den[i] = f::sub(&c.jx[hh], &k[i].x);
                        mal[i] = false;
                        if f::es_cero(&den[i]) {
                            den[i] = f::ONE;
                            mal[i] = true;
                        }
                        continue;
                    }
                    let ep = k[i].gs_ep;
                    k[i].gs_esc[ep][0] = k[i].x[0];
                    k[i].gs_esc[ep][1] = k[i].x[1];
                    k[i].gs_ep = (ep + 1) & 3;
                } else {
                    h = c.njumps;
                }
                k[i].esc_act = false;
                k[i].vn = 0;
                k[i].vpos = 0;
                c.escapes.fetch_add(1, Ordering::Relaxed);
                if k[i].ult_esc_ok && k[i].ult_esc[0] == k[i].x[0] && k[i].ult_esc[1] == k[i].x[1] {
                    c.escapes_repe.fetch_add(1, Ordering::Relaxed);
                }
                k[i].ult_esc[0] = k[i].x[0];
                k[i].ult_esc[1] = k[i].x[1];
                k[i].ult_esc_ok = true;
            }
            jmp[i] = h;
            den[i] = f::sub(&c.jx[h], &k[i].x);
            mal[i] = false;
            if f::es_cero(&den[i]) {
                let m = k[i].manso;
                w.soltar(c, &mut k, i, m);
                let hh = elige_salto(c.njumps, jmask, k[i].x[0]);
                jmp[i] = hh;
                den[i] = f::sub(&c.jx[hh], &k[i].x);
                if f::es_cero(&den[i]) {
                    den[i] = f::ONE;
                    mal[i] = true;
                }
            }
        }

        // 2) una sola inversión para todo el rebaño
        pfx[0] = den[0];
        for i in 1..n_kang {
            pfx[i] = f::mul(&pfx[i - 1], &den[i]);
        }
        let mut inv = f::inv(&pfx[n_kang - 1]);

        // 3) recorrer al revés deshaciendo prefijos y saltar
        for i in (0..n_kang).rev() {
            let dinv = if i > 0 {
                let d = f::mul(&inv, &pfx[i - 1]);
                inv = f::mul(&inv, &den[i]);
                d
            } else {
                inv
            };

            if mal[i] {
                let m = k[i].manso;
                w.soltar(c, &mut k, i, m);
                continue;
            }

            k[i].pasos_sin_dp += 1;
            if k[i].pasos_sin_dp > w.tope_sin_dp {
                c.rescatados.fetch_add(1, Ordering::Relaxed);
                let m = k[i].manso;
                w.soltar(c, &mut k, i, m);
                continue;
            }

            if k[i].x[0] & c.dmask == 0 {
                k[i].pasos_sin_dp = 0;
                let kx = [k[i].x[0], k[i].x[1]];
                let dist = k[i].dist;
                let manso = k[i].manso;
                let obj = k[i].obj;
                let col = {
                    let mut t = lk(&c.tabla);
                    t.insert(&kx, &dist, manso as i32, obj as i32)
                };
                if col.res {
                    let o = if manso { col.otro_obj as usize } else { obj };
                    kg_resolver(c, &dist, manso, &col.otro, o);
                }
                if c.negacion {
                    let m = k[i].manso;
                    w.soltar(c, &mut k, i, m);
                    continue;
                } else if col.mismo {
                    c.pegados.fetch_add(1, Ordering::Relaxed);
                    if c.soltar_muertos {
                        let m = k[i].manso;
                        w.soltar(c, &mut k, i, m);
                        continue;
                    }
                }
            }

            // suma afín con la inversión amortizada
            let h = jmp[i];
            let t1 = f::sub(&c.jy[h], &k[i].y);
            let lam = f::mul(&t1, &dinv);
            let mut x3 = f::sqr(&lam);
            x3 = f::sub(&x3, &k[i].x);
            x3 = f::sub(&x3, &c.jx[h]);
            let t1b = f::sub(&k[i].x, &x3);
            let mut y3 = f::mul(&lam, &t1b);
            y3 = f::sub(&y3, &k[i].y);

            if !c.negacion {
                k[i].x = x3;
                k[i].y = y3;
                k[i].dist = sc_add(&k[i].dist, &c.jlen[h]);
            } else {
                if k[i].eps > 0 {
                    k[i].dist = sc_add_n(&k[i].dist, &c.jlen[h]);
                } else {
                    k[i].dist = sc_sub_n(&k[i].dist, &c.jlen[h]);
                }
                // canonizar: quedarse con y par (le da la vuelta al punto → cambia eps)
                if y3[0] & 1 == 1 {
                    y3 = f::neg(&y3);
                    k[i].eps = -k[i].eps;
                }
                // ¿ciclo? comparar con la ventana
                let jmax = if k[i].pasos_sin_dp & 15 == 0 {
                    k[i].vn
                } else if k[i].vn < 2 {
                    k[i].vn
                } else {
                    2
                };
                for j in 1..=jmax {
                    let idx = (k[i].vpos + KG_VENTANA - j) % KG_VENTANA;
                    if k[i].ventana[idx][0] != x3[0] || k[i].ventana[idx][1] != x3[1] {
                        continue;
                    }
                    let mut m0 = k[i].ventana[idx][0];
                    let mut m1 = k[i].ventana[idx][1];
                    for q in 1..j {
                        let p2 = (k[i].vpos + KG_VENTANA - q) % KG_VENTANA;
                        let a0 = k[i].ventana[p2][0];
                        let a1 = k[i].ventana[p2][1];
                        if a1 < m1 || (a1 == m1 && a0 < m0) {
                            m0 = a0;
                            m1 = a1;
                        }
                    }
                    k[i].esc_obj[0] = m0;
                    k[i].esc_obj[1] = m1;
                    k[i].esc_act = true;
                    break;
                }
                let vp = k[i].vpos;
                k[i].ventana[vp][0] = x3[0];
                k[i].ventana[vp][1] = x3[1];
                k[i].vpos = (vp + 1) % KG_VENTANA;
                if k[i].vn < KG_VENTANA {
                    k[i].vn += 1;
                }
                k[i].x = x3;
                k[i].y = y3;
            }
        }
        c.saltos.fetch_add(n_kang as i64, Ordering::Relaxed);
        if c.encontrado.load(Ordering::Relaxed) != 0 {
            break;
        }

        // freno de CPU: dormir en proporción a lo trabajado
        let cpu = c.cpu_limite.load(Ordering::Relaxed);
        if cpu > 0 && cpu < 100 {
            let ms = t_ini.elapsed().as_secs_f64() * 1000.0;
            let mut dormir = ms * (100.0 - cpu as f64) / cpu as f64;
            if dormir > 0.5 {
                if dormir > 250.0 {
                    dormir = 250.0;
                }
                std::thread::sleep(Duration::from_secs_f64(dormir / 1000.0));
            }
        }
    }
}

// ───────────────────────── estado global + JNI ─────────────────────────

struct KgGlobal {
    kg: Arc<Kg>,
    hilos: Vec<JoinHandle<()>>,
    ruta: String,
    ruta_mansos: String,
    pub33: [u8; 33],
    ini: [u8; 32],
    fin: [u8; 32],
    dbits: i32,
    ops_previas: u64,
    multi_pub_hex: Vec<String>,
    gpu: Option<JoinHandle<()>>,
}

static KG: Mutex<Option<KgGlobal>> = Mutex::new(None);

// ───────────────────────── control de la GPU ─────────────────────────
// Reconecta setUsarGpu/gpuSaltos/gpuEstado (antes inertes en C++). Un hilo más
// prepara la GPU y la hace saltar sobre la MISMA tabla que los hilos de CPU.
static USAR_GPU: AtomicI32 = AtomicI32::new(0);
static GPU_SALTOS: AtomicI64 = AtomicI64::new(0);
static GPU_ESTADO: Mutex<String> = Mutex::new(String::new());

fn gpu_estado(s: &str) {
    *lk(&GPU_ESTADO) = s.to_string();
}

/// El hilo de la GPU: prepara el dispositivo (soltar 65.536 canguros tarda un
/// par de segundos, por eso va dentro del hilo) y hace tandas de ~60 ms, que
/// Android no corta, hasta que se pare o se encuentre la clave.
fn gpu_thread(kg: Arc<Kg>) {
    GPU_SALTOS.store(0, Ordering::Relaxed);
    gpu_estado("starting");
    let mut g = match gpu_host::GpuKg::crear(&kg, 1024, 64, kg_semilla(0x6770)) {
        Ok(g) => g,
        Err(e) => {
            gpu_estado(&format!("error: {}", e));
            return;
        }
    };
    gpu_estado(&format!("running on {}", g.nombre));
    let mut pasos = 4u32;
    while kg.parar.load(Ordering::Relaxed) == 0 && kg.encontrado.load(Ordering::Relaxed) == 0 {
        let seg = g.tanda(&kg, pasos);
        GPU_SALTOS.store(g.saltos(), Ordering::Relaxed);
        if seg < 0.03 && pasos < 4096 {
            pasos *= 2;
        } else if seg > 0.12 && pasos > 1 {
            pasos /= 2;
        }
        let cpu = kg.cpu_limite.load(Ordering::Relaxed);
        if cpu > 0 && cpu < 100 {
            let dormir = seg * (100.0 - cpu as f64) / cpu as f64;
            if dormir > 0.0005 {
                std::thread::sleep(Duration::from_micros((dormir * 1e6) as u64));
            }
        }
    }
    drop(g);
    gpu_estado("stopped");
}

/// ¿Le da tiempo a la GPU a aportar algo? Sus 65.536 canguros tienen que andar
/// ~2^dbits saltos antes del primer distinguido; si eso pasa de una vigésima del
/// trabajo esperado (1,4·√W), la clave casi siempre aparece antes de que la GPU
/// cuente, y mientras le quita potencia a la CPU. En esos rangos no se usa.
fn gpu_sirve(kg: &Kg) -> bool {
    let arranque = 65536.0_f64 * (kg.dbits as f64).exp2();
    let trabajo = 1.4 * ((if kg.bits > 0 { kg.bits } else { 1 }) as f64).exp2().sqrt();
    arranque <= trabajo / 20.0
}

fn hilo_gpu(kg: &Arc<Kg>) -> Option<JoinHandle<()>> {
    let kgc = Arc::clone(kg);
    Some(std::thread::spawn(move || gpu_thread(kgc)))
}

/// Lanzamiento en la búsqueda de un objetivo (igual que el single-target del C++).
fn lanzar_gpu(kg: &Arc<Kg>, hilos: i32) -> Option<JoinHandle<()>> {
    let usar = USAR_GPU.load(Ordering::Relaxed) != 0;
    if usar && hilos > 0 && kg.negacion {
        if !gpu_sirve(kg) {
            gpu_estado("not used: range too small for the GPU to catch up (it only helps from about #100 on)");
            return None;
        }
        return hilo_gpu(kg);
    }
    gpu_estado(if usar { "not used (collector mode)" } else { "off" });
    None
}

/// Lanzamiento en la búsqueda multiobjetivo (Weak): sin exigir hilos>0.
fn lanzar_gpu_multi(kg: &Arc<Kg>) -> Option<JoinHandle<()>> {
    let usar = USAR_GPU.load(Ordering::Relaxed) != 0;
    if usar && kg.negacion && gpu_sirve(kg) {
        return hilo_gpu(kg);
    }
    gpu_estado(if usar {
        "not used (range too small, or no negation)"
    } else {
        "off"
    });
    None
}

fn jgetstr(env: &mut JNIEnv, j: &JString) -> String {
    env.get_string(j).map(|s| s.into()).unwrap_or_default()
}
fn jret(env: &JNIEnv, s: &str) -> jstring {
    env.new_string(s)
        .map(|j| j.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

/// Dimensiona dbits y tbits a partir del ancho del rango (igual que el C++).
fn dimensionar(ini: &[u8; 32], fin: &[u8; 32], tope_tabla_bits: i32) -> Option<(i32, i32)> {
    let mut bits = 0i32;
    for i in 0..32 {
        let v = fin[i];
        if v != 0 {
            bits = (31 - i) as i32 * 8;
            for b in (0..8).rev() {
                if v & (1 << b) != 0 {
                    bits += b + 1;
                    break;
                }
            }
            break;
        }
    }
    if bits < 8 {
        return None;
    }
    let (wsc, ok) = sc_sub(&sc_from_be32(fin), &sc_from_be32(ini));
    if !ok {
        return None; // From > To
    }
    let bw = sc_bits(&wsc) + 1;
    if bw < bits {
        bits = if bw < 8 { 8 } else { bw };
    }
    let mut dbits = bits / 4 + 4;
    let lim = bits / 2 - 4 - 14;
    if dbits > lim {
        dbits = lim;
    }
    if dbits < 6 {
        dbits = 6;
    }
    if dbits > 28 {
        dbits = 28;
    }
    let mut tope = tope_tabla_bits;
    if tope < 14 {
        tope = 14;
    }
    if tope > 24 {
        tope = 24;
    }
    let mut tbits = bits / 2 + 2 - dbits;
    if tbits < 14 {
        tbits = 14;
    }
    if tbits > tope {
        tbits = tope;
        let minimo = bits / 2 + 2 - tope;
        if dbits < minimo {
            dbits = if minimo > 28 { 28 } else { minimo };
        }
    }
    Some((dbits, tbits))
}

/// Lanza los hilos de salto sobre el contexto ya preparado.
fn lanzar_hilos(kg: &Arc<Kg>, hilos: i32, por_hilo: i32) -> Vec<JoinHandle<()>> {
    let mut hs = Vec::with_capacity(hilos as usize);
    for i in 0..hilos {
        let kg = Arc::clone(kg);
        let semilla = kg_semilla((i + 1) as u64);
        let n = por_hilo as usize;
        hs.push(std::thread::spawn(move || {
            kg_run(&kg, n, semilla);
        }));
    }
    hs
}

#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_kangarooStart(
    mut env: JNIEnv,
    _c: JClass,
    jpub: JString,
    jini: JString,
    jfin: JString,
    hilos: jint,
    por_hilo: jint,
    jruta: JString,
    tope_tabla_bits: jint,
    jmansos: JString,
) -> jboolean {
    let mut g = lk(&KG);
    if g.is_some() {
        return JNI_FALSE;
    }
    let ps = jgetstr(&mut env, &jpub);
    let is = jgetstr(&mut env, &jini);
    let fs = jgetstr(&mut env, &jfin);
    let pubv = match hex_a_bytes(&ps, 33) {
        Some(v) if v.len() == 33 => v,
        _ => return JNI_FALSE,
    };
    let (ini, fin) = match (kg_hex_a_be32(&is), kg_hex_a_be32(&fs)) {
        (Some(a), Some(b)) => (a, b),
        _ => return JNI_FALSE,
    };
    let (dbits, tbits) = match dimensionar(&ini, &fin, tope_tabla_bits as i32) {
        Some(v) => v,
        None => return JNI_FALSE,
    };
    let kg = match kg_setup(&pubv, &ini, &fin, dbits, tbits) {
        Some(k) => Arc::new(k),
        None => return JNI_FALSE,
    };

    // recuperar trabajo anterior del mismo rango
    let base = jgetstr(&mut env, &jruta);
    let mut pub33 = [0u8; 33];
    pub33.copy_from_slice(&pubv);
    let ruta = if base.is_empty() {
        String::new()
    } else {
        kg_ruta_rango(&base, &pub33, &ini, &fin)
    };
    let mut ops_previas = 0u64;
    if !ruta.is_empty() {
        let mut t = lk(&kg.tabla);
        let (n, ops) = dp_load(&mut t, &ruta, &pub33, &ini, &fin, dbits);
        if n != 0 {
            ops_previas = ops;
        }
    }
    // tabla compartida de mansos (Weak)
    let ruta_mansos = jgetstr(&mut env, &jmansos);
    if !ruta_mansos.is_empty() {
        let mut t = lk(&kg.tabla);
        dp_load_mansos(&mut t, &ruta_mansos, &ini, &fin, dbits);
    }

    let mut hilos = hilos;
    let mut por_hilo = por_hilo;
    if hilos < 1 {
        hilos = 1;
    }
    if hilos > 16 {
        hilos = 16;
    }
    if por_hilo < 16 {
        por_hilo = 16;
    }
    if por_hilo > 4096 {
        por_hilo = 4096;
    }
    let hs = lanzar_hilos(&kg, hilos, por_hilo);
    let gpu = lanzar_gpu(&kg, hilos);

    *g = Some(KgGlobal {
        kg,
        hilos: hs,
        ruta,
        ruta_mansos,
        pub33,
        ini,
        fin,
        dbits,
        ops_previas,
        multi_pub_hex: Vec::new(),
        gpu,
    });
    JNI_TRUE
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_kangarooStop(_env: JNIEnv, _c: JClass) {
    let mut g = lk(&KG);
    if let Some(st) = g.as_mut() {
        st.kg.parar.store(1, Ordering::SeqCst);
        let handles: Vec<JoinHandle<()>> = st.hilos.drain(..).collect();
        for h in handles {
            let _ = h.join();
        }
        if let Some(h) = st.gpu.take() {
            let _ = h.join();
        }
        // guardar ANTES de liberar
        let ops = st.ops_previas + st.kg.saltos.load(Ordering::Relaxed) as u64;
        if !st.ruta.is_empty() {
            let t = lk(&st.kg.tabla);
            dp_save(&t, &st.ruta, &st.pub33, &st.ini, &st.fin, st.dbits, ops);
        }
        if !st.ruta_mansos.is_empty() {
            let t = lk(&st.kg.tabla);
            dp_save_mansos(&t, &st.ruta_mansos, &st.ini, &st.fin, st.dbits);
        }
    }
    *g = None;
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_kangarooSave(_env: JNIEnv, _c: JClass) -> jboolean {
    let g = lk(&KG);
    if let Some(st) = g.as_ref() {
        if !st.ruta.is_empty() {
            let ops = st.ops_previas + st.kg.saltos.load(Ordering::Relaxed) as u64;
            let t = lk(&st.kg.tabla);
            if dp_save(&t, &st.ruta, &st.pub33, &st.ini, &st.fin, st.dbits, ops) {
                return JNI_TRUE;
            }
        }
    }
    JNI_FALSE
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_kangarooSetCpu(_env: JNIEnv, _c: JClass, pct: jint) {
    let mut p = pct;
    if p < 1 {
        p = 1;
    }
    if p > 100 {
        p = 100;
    }
    let g = lk(&KG);
    if let Some(st) = g.as_ref() {
        st.kg.cpu_limite.store(p, Ordering::Relaxed);
    }
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_kangarooPoints(_env: JNIEnv, _c: JClass) -> jlong {
    let g = lk(&KG);
    match g.as_ref() {
        Some(st) => lk(&st.kg.tabla).guardados as jlong,
        None => 0,
    }
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_kangarooOps(_env: JNIEnv, _c: JClass) -> jlong {
    let g = lk(&KG);
    match g.as_ref() {
        Some(st) => (st.ops_previas + st.kg.saltos.load(Ordering::Relaxed) as u64) as jlong,
        None => 0,
    }
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_kangarooRunning(_env: JNIEnv, _c: JClass) -> jboolean {
    let g = lk(&KG);
    match g.as_ref() {
        Some(st) if st.kg.encontrado.load(Ordering::Relaxed) == 0 => JNI_TRUE,
        _ => JNI_FALSE,
    }
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_kangarooTope(_env: JNIEnv, _c: JClass) -> jlong {
    let g = lk(&KG);
    match g.as_ref() {
        Some(st) => {
            let mask = lk(&st.kg.tabla).mask;
            (((mask + 1) * 9) / 10) as jlong
        }
        None => 0,
    }
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_kangarooPub(env: JNIEnv, _c: JClass) -> jstring {
    let g = lk(&KG);
    let s = match g.as_ref() {
        Some(st) => hexstr(&st.pub33),
        None => String::new(),
    };
    jret(&env, &s)
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_kangarooResult(env: JNIEnv, _c: JClass) -> jstring {
    let g = lk(&KG);
    let s = match g.as_ref() {
        Some(st) if st.kg.encontrado.load(Ordering::Relaxed) != 0 => {
            let k = lk(&st.kg.res).k;
            hexstr(&sc_to_be32(&k))
        }
        _ => String::new(),
    };
    jret(&env, &s)
}

#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_kangarooMultiStart(
    mut env: JNIEnv,
    _c: JClass,
    jpubs: JString,
    jini: JString,
    jfin: JString,
    hilos: jint,
    por_hilo: jint,
    tope_tabla_bits: jint,
    jmansos: JString,
) -> jstring {
    let mut g = lk(&KG);
    if g.is_some() {
        return jret(&env, "already running");
    }
    let pubs_s = jgetstr(&mut env, &jpubs);
    let is = jgetstr(&mut env, &jini);
    let fs = jgetstr(&mut env, &jfin);
    let mansos = jgetstr(&mut env, &jmansos);

    let mut pubs: Vec<u8> = Vec::new();
    let mut multi_pub_hex: Vec<String> = Vec::new();
    for linea in pubs_s.split('\n') {
        if multi_pub_hex.len() >= KG_MAX_OBJ {
            break;
        }
        let t = linea.trim();
        if t.len() == 66 {
            if let Some(pb) = hex_a_bytes(t, 33) {
                if pb.len() == 33 {
                    pubs.extend_from_slice(&pb);
                    multi_pub_hex.push(t.to_string());
                }
            }
        }
    }
    let n_obj = multi_pub_hex.len();
    if n_obj < 1 {
        return jret(&env, "no valid pubkeys");
    }
    let (ini, fin) = match (kg_hex_a_be32(&is), kg_hex_a_be32(&fs)) {
        (Some(a), Some(b)) => (a, b),
        _ => return jret(&env, "bad range"),
    };
    let (dbits, tbits) = match dimensionar(&ini, &fin, tope_tabla_bits as i32) {
        Some(v) => v,
        None => return jret(&env, "range too small"),
    };
    let kg = match kg_setup_multi(&pubs, n_obj, &ini, &fin, dbits, tbits) {
        Some(k) => Arc::new(k),
        None => return jret(&env, "setup failed"),
    };
    if !mansos.is_empty() {
        let mut t = lk(&kg.tabla);
        dp_load_mansos(&mut t, &mansos, &ini, &fin, dbits);
    }
    let mut hilos = hilos;
    let mut por_hilo = por_hilo;
    if hilos < 1 {
        hilos = 1;
    }
    if hilos > 16 {
        hilos = 16;
    }
    if por_hilo < 16 {
        por_hilo = 16;
    }
    if por_hilo > 4096 {
        por_hilo = 4096;
    }
    let hs = lanzar_hilos(&kg, hilos, por_hilo);
    let gpu = lanzar_gpu_multi(&kg);
    *g = Some(KgGlobal {
        kg,
        hilos: hs,
        ruta: String::new(), // multi no usa resume por pubkey
        ruta_mansos: mansos,
        pub33: [0u8; 33],
        ini,
        fin,
        dbits,
        ops_previas: 0,
        multi_pub_hex,
        gpu,
    });
    jret(&env, "")
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_kangarooMultiResult(env: JNIEnv, _c: JClass) -> jstring {
    let g = lk(&KG);
    let mut r = String::new();
    if let Some(st) = g.as_ref() {
        let n = st.multi_pub_hex.len().min(st.kg.n_obj);
        let res = lk(&st.kg.res);
        for j in 0..n {
            if st.kg.encontrado_obj[j].load(Ordering::Relaxed) == 0 {
                continue;
            }
            r.push_str(&st.multi_pub_hex[j]);
            r.push('\t');
            r.push_str(&hexstr(&sc_to_be32(&res.k_obj[j])));
            r.push('\n');
        }
    }
    jret(&env, &r)
}

/// Usar o no la GPU en la próxima búsqueda de Kangaroo.
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_setUsarGpu(
    _env: JNIEnv,
    _c: JClass,
    v: jboolean,
) {
    USAR_GPU.store(if v != 0 { 1 } else { 0 }, Ordering::Relaxed);
}

/// Saltos hechos por la GPU en esta búsqueda (ya incluidos en el total).
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_gpuSaltos(
    _env: JNIEnv,
    _c: JClass,
) -> jlong {
    GPU_SALTOS.load(Ordering::Relaxed)
}

/// Qué está haciendo la GPU: "off", "starting", "running on X", "error: ...".
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_gpuEstado(
    env: JNIEnv,
    _c: JClass,
) -> jstring {
    let s = lk(&GPU_ESTADO).clone();
    jret(&env, &s)
}

// ───────────────────────── tests ─────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn k_a_be(k: u64) -> [u8; 32] {
        let mut b = [0u8; 32];
        for i in 0..8 {
            b[31 - i] = (k >> (8 * i)) as u8;
        }
        b
    }

    #[test]
    fn escalares_mod_n() {
        let a = [0x1234_5678_9abc_def0, 0x11, 0, 0];
        let b = [0xffff_ffff_ffff_ffff, 0x22, 0, 0];
        let s = sc_add_n(&a, &b);
        let back = sc_sub_n(&s, &b);
        assert_eq!(back, a);
        // -a + a = 0
        let z = sc_add_n(&sc_neg_n(&a), &a);
        assert!(sc_is_zero(&z));
        // shr / bits
        assert_eq!(sc_bits(&[0, 1, 0, 0]), 65);
        assert_eq!(sc_shr(&[0, 1, 0, 0], 1), [1u64 << 63, 0, 0, 0]);
        // be32 ida y vuelta
        let be = sc_to_be32(&a);
        assert_eq!(sc_from_be32(&be), a);
    }

    #[test]
    fn cabeceras_tamano() {
        let z33 = [0u8; 33];
        let z32 = [0u8; 32];
        assert_eq!(kgcab_bytes(KG_VER_GS, &z33, &z32, &z32, 7, 1, 2).len(), 128);
        assert_eq!(kgcabm_bytes(KG_VER_GS, &z32, &z32, 7, 2).len(), 88);
        // round-trip de la cabecera
        let mut pub33 = [0u8; 33];
        pub33[0] = 0x02;
        pub33[1] = 0xAB;
        let ini = k_a_be(0x1000);
        let fin = k_a_be(0x2000);
        let bytes = kgcab_bytes(KG_VER_GS, &pub33, &ini, &fin, 9, 777, 42);
        let c = kgcab_parse(&bytes);
        assert_eq!(c.magic, KG_MAGIC);
        assert_eq!(c.ver, KG_VER_GS);
        assert_eq!(c.pub33, pub33);
        assert_eq!(c.ini, ini);
        assert_eq!(c.fin, fin);
        assert_eq!(c.dbits, 9);
        assert_eq!(c.ops, 777);
        assert_eq!(c.n, 42);
    }

    // Byte a byte contra el struct KgCab del C++ (oráculo g++): garantiza que
    // Kotlin pueda reanudar tablas guardadas por la versión anterior.
    #[test]
    fn cabecera_byte_exacta_vs_cpp() {
        let mut pub33 = [0u8; 33];
        pub33[0] = 0x02;
        pub33[1] = 0xAB;
        let mut ini = [0u8; 32];
        ini[30] = 0x10;
        let mut fin = [0u8; 32];
        fin[30] = 0x20;
        let b = kgcab_bytes(6, &pub33, &ini, &fin, 9, 777, 42);
        let esperado = "4b414e470600000002ab00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000100000000000000000000000000000000000000000000000000000000000000020000000000900000009030000000000002a00000000000000";
        assert_eq!(hexstr(&b), esperado);
    }

    #[test]
    fn decompress_g() {
        // G comprimido = 02 || GX_be
        let mut g33 = [0u8; 33];
        g33[0] = 0x02;
        g33[1..].copy_from_slice(&f::a_be32(&f::GX));
        let (x, y) = kg_decompress(&g33).unwrap();
        assert_eq!(x, f::GX);
        assert_eq!(y, f::GY);
    }

    #[test]
    fn dp_save_load_roundtrip() {
        let dir = std::env::temp_dir();
        let ruta = dir
            .join(format!("kgtest_{}.tbl", std::process::id()))
            .to_string_lossy()
            .to_string();
        let _ = std::fs::remove_file(&ruta);

        let mut t = DpTable::nueva(12).unwrap();
        let pub33 = {
            let mut p = [0u8; 33];
            p[0] = 0x02;
            p[1] = 0x99;
            p
        };
        let ini = k_a_be(0);
        let fin = k_a_be(0x1_0000);
        // insertar unos cuantos (mansos y salvajes)
        for i in 0..50u64 {
            let kx = [i.wrapping_mul(0x9E3779B97F4A7C15), i + 1];
            let dist = [i + 100, 0, 0, 0];
            t.insert(&kx, &dist, (i % 2) as i32, 0);
        }
        let guardados = t.guardados;
        assert!(dp_save(&t, &ruta, &pub33, &ini, &fin, 7, 12345));

        let mut t2 = DpTable::nueva(12).unwrap();
        let (n, ops) = dp_load(&mut t2, &ruta, &pub33, &ini, &fin, 7);
        assert_eq!(n, guardados);
        assert_eq!(ops, 12345);
        assert_eq!(t2.guardados, guardados);
        // una tabla de otro dbits no se lee
        let mut t3 = DpTable::nueva(12).unwrap();
        let (n3, _) = dp_load(&mut t3, &ruta, &pub33, &ini, &fin, 8);
        assert_eq!(n3, 0);
        let _ = std::fs::remove_file(&ruta);
    }

    #[test]
    fn resuelve_log_discreto_negacion() {
        // Rango [0, 2^28); clave cerca del centro para que converja rápido.
        let w_bits = 28;
        let a = k_a_be(0);
        let fin = k_a_be(1u64 << w_bits);
        let k_real: u64 = (1u64 << (w_bits - 1)) + 0x3039; // centro + 12345
        let pk = group::mul_g_be(&k_a_be(k_real));
        let pub33 = group::comprimir(&pk).unwrap();

        // dp_bits y tabla a mano para un test rápido.
        let kg = Arc::new(kg_setup(&pub33, &a, &fin, 7, 18).expect("setup"));
        assert!(kg.negacion);

        let kg2 = Arc::clone(&kg);
        let h = std::thread::spawn(move || kg_run(&kg2, 256, 0xDEADBEEF12345678));

        let t0 = Instant::now();
        let mut found = false;
        while t0.elapsed() < Duration::from_secs(60) {
            if kg.encontrado.load(Ordering::Relaxed) != 0 {
                found = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        kg.parar.store(1, Ordering::SeqCst);
        let _ = h.join();
        assert!(found, "kangaroo (negación) no convergió");
        let k = lk(&kg.res).k;
        assert_eq!(sc_to_be32(&k), k_a_be(k_real));
    }

    // Segundo rango, más pequeño y con otra clave, para no depender de un solo caso.
    #[test]
    fn resuelve_log_discreto_rango_pequeno() {
        let w_bits = 24;
        let a = k_a_be(0);
        let fin = k_a_be(1u64 << w_bits);
        let k_real: u64 = (1u64 << (w_bits - 1)) + 777;
        let pk = group::mul_g_be(&k_a_be(k_real));
        let pub33 = group::comprimir(&pk).unwrap();

        let kg = Arc::new(kg_setup(&pub33, &a, &fin, 6, 18).expect("setup"));
        let kg2 = Arc::clone(&kg);
        let h = std::thread::spawn(move || kg_run(&kg2, 128, 0x0BADC0DE5EED));
        let t0 = Instant::now();
        let mut found = false;
        while t0.elapsed() < Duration::from_secs(60) {
            if kg.encontrado.load(Ordering::Relaxed) != 0 {
                found = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        kg.parar.store(1, Ordering::SeqCst);
        let _ = h.join();
        assert!(found, "kangaroo rango pequeño no convergió");
        assert_eq!(sc_to_be32(&lk(&kg.res).k), k_a_be(k_real));
    }
}
