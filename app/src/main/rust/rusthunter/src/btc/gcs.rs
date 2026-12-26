//! Filtro GCS (Golomb-Rice) de BIP158 — el "basic filter" (gcs_bip158.h) — y
//! SipHash-2-4 (siphash.h). Un filtro comprueba si un script está en el bloque
//! sin bajarlo; da falsos positivos (~1/M por elemento), nunca falsos negativos.

use super::R;

const P: i32 = 19; // bits del resto de Golomb-Rice
const M: u64 = 784931; // tasa de falsos positivos: 1/M

/// SipHash-2-4 (Aumasson y Bernstein).
pub fn siphash24(k0: u64, k1: u64, inp: &[u8]) -> u64 {
    let mut v0 = 0x736f6d6570736575u64 ^ k0;
    let mut v1 = 0x646f72616e646f6du64 ^ k1;
    let mut v2 = 0x6c7967656e657261u64 ^ k0;
    let mut v3 = 0x7465646279746573u64 ^ k1;
    macro_rules! ronda {
        () => {{
            v0 = v0.wrapping_add(v1);
            v1 = v1.rotate_left(13);
            v1 ^= v0;
            v0 = v0.rotate_left(32);
            v2 = v2.wrapping_add(v3);
            v3 = v3.rotate_left(16);
            v3 ^= v2;
            v0 = v0.wrapping_add(v3);
            v3 = v3.rotate_left(21);
            v3 ^= v0;
            v2 = v2.wrapping_add(v1);
            v1 = v1.rotate_left(17);
            v1 ^= v2;
            v2 = v2.rotate_left(32);
        }};
    }
    let n = inp.len();
    let mut i = 0;
    while i + 8 <= n {
        let m = u64::from_le_bytes(inp[i..i + 8].try_into().unwrap());
        v3 ^= m;
        ronda!();
        ronda!();
        v0 ^= m;
        i += 8;
    }
    let mut b = (n as u64) << 56;
    let mut j = 0;
    while i + j < n {
        b |= (inp[i + j] as u64) << (8 * j);
        j += 1;
    }
    v3 ^= b;
    ronda!();
    ronda!();
    v0 ^= b;
    v2 ^= 0xff;
    ronda!();
    ronda!();
    ronda!();
    ronda!();
    v0 ^ v1 ^ v2 ^ v3
}

/// Reparto uniforme de x en [0, n): (x * n) >> 64, sin sesgo apreciable.
#[inline]
fn rango(x: u64, n: u64) -> u64 {
    ((x as u128 * n as u128) >> 64) as u64
}

/// Valor de un elemento dentro del filtro: SipHash con la clave del bloque.
#[inline]
fn valor(k0: u64, k1: u64, e: &[u8], f: u64) -> u64 {
    rango(siphash24(k0, k1, e), f)
}

// ───────── varint CompactSize ─────────

fn varint_put(o: &mut Vec<u8>, v: u64) {
    if v < 0xfd {
        o.push(v as u8);
    } else if v <= 0xffff {
        o.push(0xfd);
        o.push(v as u8);
        o.push((v >> 8) as u8);
    } else if v <= 0xffff_ffff {
        o.push(0xfe);
        for i in 0..4 {
            o.push((v >> (8 * i)) as u8);
        }
    } else {
        o.push(0xff);
        for i in 0..8 {
            o.push((v >> (8 * i)) as u8);
        }
    }
}

fn varint_get(p: &[u8], pos: &mut usize) -> R<u64> {
    if *pos >= p.len() {
        return Err("varint cortado".into());
    }
    let f = p[*pos];
    *pos += 1;
    let k = match f {
        0xfd => 2,
        0xfe => 4,
        0xff => 8,
        _ => return Ok(f as u64),
    };
    if *pos + k > p.len() {
        return Err("varint cortado".into());
    }
    let mut v = 0u64;
    for i in (0..k).rev() {
        v = (v << 8) | p[*pos + i] as u64;
    }
    *pos += k;
    Ok(v)
}

// ───────── escritura de bits (construir) ─────────

struct Escritor {
    bytes: Vec<u8>,
    bit: i32,
}
impl Escritor {
    fn new() -> Self {
        Escritor {
            bytes: Vec::new(),
            bit: 0,
        }
    }
    fn bit1(&mut self, b: u64) {
        if self.bit == 0 {
            self.bytes.push(0);
        }
        if b != 0 {
            *self.bytes.last_mut().unwrap() |= 0x80u8 >> self.bit;
        }
        self.bit = (self.bit + 1) & 7;
    }
    fn bits(&mut self, v: u64, n: i32) {
        for i in (0..n).rev() {
            self.bit1((v >> i) & 1);
        }
    }
}

/// Lector por palabras: parte unaria contada con leading-zeros; mismas
/// excepciones con un filtro cortado que el lector bit a bit.
struct LectorRapido<'a> {
    p: &'a [u8],
    byte: usize,
    buf: u64,
    disp: i32,
}
impl<'a> LectorRapido<'a> {
    fn new(p: &'a [u8]) -> Self {
        LectorRapido {
            p,
            byte: 0,
            buf: 0,
            disp: 0,
        }
    }
    #[inline]
    fn recargar(&mut self) {
        while self.disp <= 56 && self.byte < self.p.len() {
            self.buf |= (self.p[self.byte] as u64) << (56 - self.disp);
            self.byte += 1;
            self.disp += 8;
        }
    }
    #[inline]
    fn unos(&mut self) -> R<u64> {
        let mut q = 0u64;
        loop {
            if self.disp == 0 {
                self.recargar();
                if self.disp == 0 {
                    return Err("filtro cortado".into());
                }
            }
            let inv = !self.buf;
            let lz = if inv != 0 { inv.leading_zeros() as i32 } else { 64 };
            if lz < self.disp {
                q += lz as u64;
                self.buf = self.buf.checked_shl((lz + 1) as u32).unwrap_or(0);
                self.disp -= lz + 1;
                return Ok(q);
            }
            q += self.disp as u64;
            self.buf = 0;
            self.disp = 0;
        }
    }
    #[inline]
    fn bits(&mut self, k: i32) -> R<u64> {
        if self.disp < k {
            self.recargar();
            if self.disp < k {
                return Err("filtro cortado".into());
            }
        }
        let v = self.buf >> (64 - k);
        self.buf = self.buf.checked_shl(k as u32).unwrap_or(0);
        self.disp -= k;
        Ok(v)
    }
}

/// Filtro de un conjunto de elementos (quien llama los pasa sin vacíos). Devuelve
/// varint(N) seguido de los bits. Internamente ordena y quita repetidos (BIP158).
pub fn construir(elementos: &[Vec<u8>], k0: u64, k1: u64) -> Vec<u8> {
    let mut out = Vec::new();
    let mut unicos: Vec<Vec<u8>> = elementos.to_vec();
    unicos.sort();
    unicos.dedup();
    let n = unicos.len() as u64;
    varint_put(&mut out, n);
    if n == 0 {
        return out;
    }
    let f = n * M;
    let mut v: Vec<u64> = unicos.iter().map(|e| valor(k0, k1, e, f)).collect();
    v.sort_unstable();
    v.dedup();
    let mut w = Escritor::new();
    let mut last = 0u64;
    for x in v {
        let delta = x - last;
        let q = delta >> P;
        for _ in 0..q {
            w.bit1(1);
        }
        w.bit1(0);
        w.bits(delta & ((1u64 << P) - 1), P);
        last = x;
    }
    out.extend_from_slice(&w.bytes);
    out
}

/// El filtro decodificado una sola vez, para preguntar por muchos elementos.
pub struct Conjunto {
    v: Vec<u64>,
    f: u64,
    k0: u64,
    k1: u64,
}
impl Conjunto {
    pub fn tiene(&self, e: &[u8]) -> bool {
        if self.v.is_empty() {
            return false;
        }
        self.v.binary_search(&valor(self.k0, self.k1, e, self.f)).is_ok()
    }
}

/// Decodifica el filtro. Error si está cortado o promete más elementos de los que
/// caben en sus bytes (quien llama debe tomar el error como "no lo sé").
pub fn decodificar(filtro: &[u8], k0: u64, k1: u64) -> R<Conjunto> {
    let mut c = Conjunto {
        v: Vec::new(),
        f: 0,
        k0,
        k1,
    };
    let mut pos = 0;
    let n = varint_get(filtro, &mut pos)?;
    if n == 0 {
        return Ok(c);
    }
    // Cada elemento ocupa al menos P+1 bits: un N mayor miente.
    if n > (filtro.len() - pos) as u64 * 8 / (P as u64 + 1) {
        return Err("filtro con N imposible".into());
    }
    c.f = n * M;
    c.v.reserve(n as usize);
    let mut r = LectorRapido::new(&filtro[pos..]);
    let mut x = 0u64;
    for _ in 0..n {
        let q = r.unos()?;
        x += (q << P) | r.bits(P)?;
        c.v.push(x);
    }
    Ok(c)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn hx(s: &str) -> Vec<u8> {
        crate::sweep::de_hex(s).unwrap()
    }

    #[test]
    fn siphash_vector() {
        // Vector de referencia SipHash-2-4: clave 00..0f, entrada 00..0e (15 bytes).
        let k0 = 0x0706050403020100u64;
        let k1 = 0x0f0e0d0c0b0a0908u64;
        let inp: Vec<u8> = (0u8..15).collect();
        assert_eq!(siphash24(k0, k1, &inp), 0xa129ca6149be45e5);
        // Entrada vacía.
        assert_eq!(siphash24(k0, k1, &[]), 0x726fdb47dd0e0e31);
    }

    // Clave del filtro desde el hash de bloque (orden interno), como sincro.
    fn clave(h: &[u8; 32]) -> (u64, u64) {
        (
            u64::from_le_bytes(h[0..8].try_into().unwrap()),
            u64::from_le_bytes(h[8..16].try_into().unwrap()),
        )
    }

    #[test]
    fn bip158_filtro_genesis() {
        // Cabecera génesis → hash interno → clave del filtro.
        let g = hx(concat!(
            "01000000",
            "0000000000000000000000000000000000000000000000000000000000000000",
            "3ba3edfd7a7b12b27ac72c3e67768f617fc81bc3888a51323a9fb8aa4b1e5e4a",
            "29ab5f49ffff001d1dac2b7c"
        ));
        let h = super::super::cabecera::hash_cabecera(&g);
        let (k0, k1) = clave(&h);
        // scriptPubKey de la coinbase génesis (único elemento del filtro básico).
        let spk = hx(concat!(
            "4104678afdb0fe5548271967f1a67130b7105cd6a828e03909a67962e0ea1f61",
            "deb649f6bc3f4cef38c4f35504e51ec112de5c384df7ba0b8d578a4c702b6bf1",
            "1d5fac"
        ));
        // Filtro básico del bloque 0 (vector BIP158).
        let filtro = hx("017fa880");
        let c = decodificar(&filtro, k0, k1).unwrap();
        assert!(c.tiene(&spk));
        // Un script ajeno no debería estar (salvo falso positivo improbable).
        assert!(!c.tiene(&hx("76a914000000000000000000000000000000000000000088ac")));
        // Construir reproduce exactamente el filtro del vector.
        assert_eq!(construir(&[spk.clone()], k0, k1), filtro);
    }

    #[test]
    fn construir_decodificar_ida_vuelta() {
        let k0 = 0x1234_5678_9abc_def0;
        let k1 = 0x0fed_cba9_8765_4321;
        let els: Vec<Vec<u8>> = vec![
            hx("0014aabbccddeeff00112233445566778899aabbcc"),
            hx("76a914112233445566778899aabbccddeeff001122334488ac"),
            hx("51"),
        ];
        let f = construir(&els, k0, k1);
        let c = decodificar(&f, k0, k1).unwrap();
        for e in &els {
            assert!(c.tiene(e));
        }
        // N imposible (N=65535 sin bytes de filtro) → error.
        assert!(decodificar(&hx("fdffff"), k0, k1).is_err());
    }
}
