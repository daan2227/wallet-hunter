//! java.util.Random (LCG de 48 bits de la JDK/Android). Porta java_random.h.
//! modo 0 = nextBytes(byte[]), 1 = nextInt(256) por byte.

const MASK: u64 = (1 << 48) - 1;
const MULT: u64 = 0x5DEECE66D;
const ADDV: u64 = 0xB;

pub struct R { s: u64 }

impl R {
    #[inline] pub fn seed(init: u64) -> R { R { s: (init ^ MULT) & MASK } }
    #[inline]
    pub fn next(&mut self, bits: u32) -> u32 {
        self.s = self.s.wrapping_mul(MULT).wrapping_add(ADDV) & MASK;
        (self.s >> (48 - bits)) as u32
    }
}

pub fn entropia(sem: u64, out: &mut [u8], modo: i32) {
    let mut r = R::seed(sem);
    if modo == 1 {
        for b in out.iter_mut() { *b = (r.next(31) >> 23) as u8; }
        return;
    }
    // modo 0: nextBytes(byte[n]) exacto de la JDK
    let n = out.len();
    let mut i = 0;
    while i < n {
        let mut rnd = r.next(32);
        let mut m = (n - i).min(4);
        while m > 0 { out[i] = rnd as u8; rnd >>= 8; i += 1; m -= 1; }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn hx(s: &str) -> Vec<u8> { crate::sweep::de_hex(s).unwrap() }
    // Vectores del java.util.Random REAL (OpenJDK). seed, modo, hex.
    const V: &[(u64, i32, &str)] = &[
        (0, 0, "60b420bb3851d9d47acb933dbe70399b"),
        (0, 1, "bbd43d9ba34f8c1d98c85540629cfcfb"),
        (1, 0, "73d51abbd89cb8196f0efb6892f94d68"),
        (1, 1, "bb196868350955a8f7b50127f628f08d"),
        (42, 0, "359d41baf78afe0de1bbe7ae28c0450ce43c084f4bbb2bf1839dee466d852cb5"),
        (42, 1, "ba0dae0c4ff146b5aa17e7735e6146b076c3c8ffeb266f70bfee62cc2d269856"),
        (1700000000000, 0, "83a93e1389fd89b85dba6376fd46e266caa07619b1478b2fffd5508e0caf1e32"),
        (0xFFFFFFFF, 1, "2be376a2ecd1f33c412e5341666ceec9a90082b5c1e433bb8e3478af626c1c93"),
    ];
    #[test]
    fn contra_openjdk() {
        for &(seed, modo, hex) in V {
            let esperado = hx(hex);
            let mut got = vec![0u8; esperado.len()];
            entropia(seed, &mut got, modo);
            assert_eq!(got, esperado, "seed={seed} modo={modo}");
        }
    }
}
