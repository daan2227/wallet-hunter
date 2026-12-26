//! mt_rand() de PHP. Porta php_mtrand.h: MT19937 estándar (PHP >= 7.1) y el bug de
//! twist legacy (< 7.1), con los tres patrones de bytes vistos en generadores web.
//! Se usa el camino rápido (sembrar_parcial) para el barrido; `entropia` (reload
//! completo) queda como referencia de los tests.
#![allow(dead_code)] // sembrar()/entropia() (reload completo) y constantes: referencia de los tests de paridad

pub const MT19937: i32 = 0;
pub const PHP_LEGACY: i32 = 1;
pub const AND_FF: i32 = 0;
pub const RANGE255: i32 = 1;
pub const HEXNIB: i32 = 2;

#[inline] fn hi_bit(u: u32) -> u32 { u & 0x80000000 }
#[inline] fn lo_bit(u: u32) -> u32 { u & 1 }
#[inline] fn lo_bits(u: u32) -> u32 { u & 0x7FFFFFFF }
#[inline] fn mix(u: u32, v: u32) -> u32 { hi_bit(u) | lo_bits(v) }

/// MT19937 usa loBit(v) (palabra siguiente); el bug legacy usa loBit(u) (actual).
#[inline]
fn twist(modo: i32, m: u32, u: u32, v: u32) -> u32 {
    let sel = if modo == MT19937 { lo_bit(v) } else { lo_bit(u) };
    m ^ (mix(u, v) >> 1) ^ (0u32.wrapping_sub(sel) & 0x9908b0df)
}

pub struct Mt { s: [u32; 624], idx: usize, modo: i32 }

impl Mt {
    pub fn nuevo() -> Mt { Mt { s: [0u32; 624], idx: 624, modo: 0 } }

    pub fn sembrar(&mut self, seed: u32, m: i32) {
        self.modo = m;
        self.s[0] = seed;
        for i in 1..624 {
            let prev = self.s[i - 1];
            self.s[i] = 1812433253u32.wrapping_mul(prev ^ (prev >> 30)).wrapping_add(i as u32);
        }
        self.idx = 624;
    }

    /// Siembra y retuerce sólo las primeras `budget` palabras (budget <= 128 < 227): byte-idéntico
    /// al reload completo para esas palabras, que es cuanto consume un patrón sobre n bytes.
    pub fn sembrar_parcial(&mut self, seed: u32, m: i32, budget: usize) {
        self.modo = m;
        self.s[0] = seed;
        const MM: usize = 397;
        let tope = budget + MM - 1;
        for i in 1..=tope {
            let prev = self.s[i - 1];
            self.s[i] = 1812433253u32.wrapping_mul(prev ^ (prev >> 30)).wrapping_add(i as u32);
        }
        for i in 0..budget {
            self.s[i] = twist(self.modo, self.s[i + MM], self.s[i], self.s[i + 1]);
        }
        self.idx = 0;
    }

    fn reload(&mut self) {
        const N: usize = 624;
        const MM: usize = 397;
        for i in 0..(N - MM) {
            self.s[i] = twist(self.modo, self.s[i + MM], self.s[i], self.s[i + 1]);
        }
        for i in (N - MM)..(N - 1) {
            self.s[i] = twist(self.modo, self.s[i + MM - N], self.s[i], self.s[i + 1]);
        }
        let last = twist(self.modo, self.s[MM - 1], self.s[N - 1], self.s[0]);
        self.s[N - 1] = last;
        self.idx = 0;
    }

    pub fn next(&mut self) -> u32 {
        if self.idx >= 624 { self.reload(); }
        let mut y = self.s[self.idx];
        self.idx += 1;
        y ^= y >> 11;
        y ^= (y << 7) & 0x9d2c5680;
        y ^= (y << 15) & 0xefc60000;
        y ^= y >> 18;
        y
    }

    pub fn mt_rand(&mut self) -> u32 { self.next() >> 1 }

    /// mt_rand(0, m) exacto de PHP. Para 255/15 (umax potencia de 2) es máscara directa.
    pub fn rand_rango(&mut self, m: u32) -> u32 {
        if self.modo == MT19937 {
            let umax = m.wrapping_add(1);
            let mut result = self.next();
            if umax & umax.wrapping_sub(1) == 0 {
                return result & umax.wrapping_sub(1);
            }
            let limit = 0xFFFFFFFFu32 - (0xFFFFFFFF % umax) - 1;
            let mut intentos = 0;
            while result > limit {
                result = self.next();
                intentos += 1;
                if intentos > 1_000_000 { break; }
            }
            result % umax
        } else {
            let r = (self.next() >> 1) as u64;
            (((m as u64 + 1) * r) >> 31) as u32
        }
    }
}

fn volcar(mt: &mut Mt, out: &mut [u8], patron: i32) {
    let n = out.len();
    match patron {
        RANGE255 => for k in 0..n { out[k] = mt.rand_rango(255) as u8; },
        HEXNIB => for k in 0..n {
            let hi = mt.rand_rango(15);
            let lo = mt.rand_rango(15);
            out[k] = ((hi << 4) | lo) as u8;
        },
        _ => for k in 0..n { out[k] = (mt.mt_rand() & 0xFF) as u8; },
    }
}

#[inline]
fn palabras_de(n: usize, patron: i32) -> usize { if patron == HEXNIB { 2 * n } else { n } }

/// Entropía de referencia (reload completo).
pub fn entropia(seed: u32, out: &mut [u8], modo: i32, patron: i32) {
    let mut mt = Mt::nuevo();
    mt.sembrar(seed, modo);
    volcar(&mut mt, out, patron);
}

/// Entropía por el camino rápido (sólo retuerce las palabras consumidas).
pub fn entropia_rapida(seed: u32, out: &mut [u8], modo: i32, patron: i32) {
    let mut mt = Mt::nuevo();
    mt.sembrar_parcial(seed, modo, palabras_de(out.len(), patron));
    volcar(&mut mt, out, patron);
}

#[cfg(test)]
mod tests {
    use super::*;
    // Vectores autoritativos de PHP 8.3 (mt_srand(1)/mt_rand), 16 bytes.
    const V_MT_ANDFF: [u8; 16] = [18,117,198,36,127,196,101,66,167,224,72,64,230,35,118,254];
    const V_MT_R255:  [u8; 16] = [37,235,140,72,255,137,203,133,79,192,144,129,204,71,237,252];
    const V_MT_HEX:   [u8; 16] = [91,200,249,181,240,1,199,220,105,36,229,36,188,172,222,36];
    const V_PH_ANDFF: [u8; 16] = [100,3,198,36,9,178,19,66,209,150,62,54,230,85,0,136];
    const V_PH_R255:  [u8; 16] = [148,1,184,238,254,222,179,255,219,194,233,155,47,157,166,85];
    const V_PH_HEX:   [u8; 16] = [144,190,253,191,220,233,41,165,110,125,101,88,56,236,247,94];

    #[test]
    fn primer_mt_rand() {
        let mut a = Mt::nuevo(); a.sembrar(1, MT19937);    assert_eq!(a.mt_rand(), 895547922);
        let mut b = Mt::nuevo(); b.sembrar(1, PHP_LEGACY); assert_eq!(b.mt_rand(), 1244335972);
    }
    #[test]
    fn contra_php_real() {
        let casos: &[(i32, i32, &[u8; 16])] = &[
            (MT19937, AND_FF, &V_MT_ANDFF), (MT19937, RANGE255, &V_MT_R255), (MT19937, HEXNIB, &V_MT_HEX),
            (PHP_LEGACY, AND_FF, &V_PH_ANDFF), (PHP_LEGACY, RANGE255, &V_PH_R255), (PHP_LEGACY, HEXNIB, &V_PH_HEX),
        ];
        for &(modo, patron, esperado) in casos {
            let mut got = [0u8; 16];
            entropia(1, &mut got, modo, patron);
            assert_eq!(&got, esperado, "modo={modo} patron={patron}");
        }
    }
    #[test]
    fn rapida_igual_a_referencia() {
        for seed in [0u32, 1, 2, 424242, 99999, 123456789, 0xFFFFFFFF, 0x80000000] {
            for modo in [MT19937, PHP_LEGACY] {
                for patron in [AND_FF, RANGE255, HEXNIB] {
                    for n in [16usize, 24, 32] {
                        let mut a = vec![0u8; n];
                        let mut b = vec![0u8; n];
                        entropia(seed, &mut a, modo, patron);
                        entropia_rapida(seed, &mut b, modo, patron);
                        assert_eq!(a, b, "seed={seed} modo={modo} patron={patron} n={n}");
                    }
                }
            }
        }
    }
}
