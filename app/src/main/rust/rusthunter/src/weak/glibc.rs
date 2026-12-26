//! rand()/random() de glibc (TYPE_3, realimentación aditiva de 31 palabras, 310 de
//! calentamiento) tras srand(time). Reproduce GLIBC a propósito (no bionic). Porta
//! glibc_rand.h. modo 0 = byte bajo, 1 = byte alto.

pub struct Gen { r: [u32; 31], fp: usize, rp: usize }

impl Gen {
    /// __srandom_r de glibc para TYPE_3.
    pub fn seed(s0: u32) -> Gen {
        let mut s = s0;
        if s == 0 { s = 1; }
        let mut r = [0u32; 31];
        r[0] = s;
        for i in 1..31 {
            let mut w = (16807i64 * (r[i - 1] as i32 as i64)) % 2147483647i64;
            if w < 0 { w += 2147483647; }
            r[i] = w as u32;
        }
        let mut g = Gen { r, fp: 3, rp: 0 };
        for _ in 0..310 { g.next(); }
        g
    }
    /// __random_r de glibc para TYPE_3: devuelve [0, 2^31).
    #[inline]
    pub fn next(&mut self) -> u32 {
        self.r[self.fp] = self.r[self.fp].wrapping_add(self.r[self.rp]);
        let res = self.r[self.fp] >> 1;
        self.fp += 1; if self.fp >= 31 { self.fp = 0; }
        self.rp += 1; if self.rp >= 31 { self.rp = 0; }
        res
    }
}

pub fn entropia(sem: u64, out: &mut [u8], modo: i32) {
    let mut g = Gen::seed(sem as u32);
    if modo == 1 {
        for b in out.iter_mut() { *b = ((g.next() >> 23) & 0xFF) as u8; }
    } else {
        for b in out.iter_mut() { *b = (g.next() & 0xFF) as u8; }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn hx(s: &str) -> Vec<u8> { crate::sweep::de_hex(s).unwrap() }
    // Autoridad: el rand() REAL de glibc (srand(seed); 16× rand()). seed, modo, hex.
    const V: &[(u32, i32, &str)] = &[
        (0, 0, "67c6697351ff4aec29cdbaabf2fbe346"),
        (0, 1, "d764c8cce93255c4478d7aa05d83f3ea"),
        (1, 0, "67c6697351ff4aec29cdbaabf2fbe346"),   // glibc trata srand(0) como srand(1)
        (42, 0, "466431296486ed9cd71fc207254820a2"),
        (42, 1, "0854b06c3440a2dd4d065dc351221bc2"),
        (1337, 0, "e9ce2f53b6aac5d4c853176bcca35c7b"),
        (123456789, 0, "c81fa2d1f64e20b099c61326df81a97a"),
        (123456789, 1, "eac354e508887b705e37690544aa5909"),
        (0xFFFFFFFF, 0, "3bcc08e1e4aee6fb5028c0e936efed6d"),
        (0xFFFFFFFF, 1, "1e8f2ba709bf9b2b27e0724a8de574fc"),
        (1700000000, 0, "270a8e14fc3f030c2e49f60c024aa289"),
        (1700000000, 1, "214a0761ae616adb545dfcc1756757b3"),
    ];
    #[test]
    fn contra_glibc_real() {
        for &(seed, modo, hex) in V {
            let esperado = hx(hex);
            let mut got = vec![0u8; esperado.len()];
            entropia(seed as u64, &mut got, modo);
            assert_eq!(got, esperado, "seed={seed} modo={modo}");
        }
    }
    #[test]
    fn primer_valor_conocido() {
        // glibc: srand(1) -> primer random() = 1804289383 (valor clásico documentado).
        let mut g = Gen::seed(1);
        assert_eq!(g.next(), 1804289383);
    }
}
