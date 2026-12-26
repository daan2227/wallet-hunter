//! Lectura de un bloque serializado (bloques_btc.h): lector de bytes y extracción
//! de los scripts de salida para el filtro de BIP158.

use super::R;

/// Lector de bytes little-endian con comprobación de límites.
pub struct Lector<'a> {
    pub p: &'a [u8],
    pub pos: usize,
}

impl<'a> Lector<'a> {
    pub fn new(p: &'a [u8]) -> Self {
        Lector { p, pos: 0 }
    }
    pub fn n(&self) -> usize {
        self.p.len()
    }
    #[inline]
    pub fn need(&self, k: usize) -> R<()> {
        if self.pos + k > self.p.len() {
            Err("bloque cortado".into())
        } else {
            Ok(())
        }
    }
    pub fn u8(&mut self) -> R<u8> {
        self.need(1)?;
        let v = self.p[self.pos];
        self.pos += 1;
        Ok(v)
    }
    pub fn u32(&mut self) -> R<u32> {
        self.need(4)?;
        let v = u32::from_le_bytes([
            self.p[self.pos],
            self.p[self.pos + 1],
            self.p[self.pos + 2],
            self.p[self.pos + 3],
        ]);
        self.pos += 4;
        Ok(v)
    }
    pub fn u64(&mut self) -> R<u64> {
        self.need(8)?;
        let mut v = 0u64;
        for i in (0..8).rev() {
            v = (v << 8) | self.p[self.pos + i] as u64;
        }
        self.pos += 8;
        Ok(v)
    }
    pub fn varint(&mut self) -> R<u64> {
        let f = self.u8()?;
        if f < 0xfd {
            return Ok(f as u64);
        }
        let k = if f == 0xfd {
            2
        } else if f == 0xfe {
            4
        } else {
            8
        };
        self.need(k)?;
        let mut v = 0u64;
        for i in (0..k).rev() {
            v = (v << 8) | self.p[self.pos + i] as u64;
        }
        self.pos += k;
        Ok(v)
    }
    pub fn bytes(&mut self, k: u64) -> R<Vec<u8>> {
        if k > (self.p.len() - self.pos) as u64 {
            return Err("bloque cortado".into());
        }
        let k = k as usize;
        let v = self.p[self.pos..self.pos + k].to_vec();
        self.pos += k;
        Ok(v)
    }
    pub fn saltar(&mut self, k: u64) -> R<()> {
        if k > (self.p.len() - self.pos) as u64 {
            return Err("bloque cortado".into());
        }
        self.pos += k as usize;
        Ok(())
    }
}

/// Scripts de salida de todas las transacciones del bloque, sin OP_RETURN y sin
/// vacíos (0x6a = OP_RETURN).
pub fn scripts_de_salida(bloque: &[u8]) -> R<Vec<Vec<u8>>> {
    let mut r = Lector::new(bloque);
    let mut out = Vec::new();
    r.saltar(80)?; // cabecera
    let ntx = r.varint()?;
    for _ in 0..ntx {
        r.u32()?; // versión
        let mut segwit = false;
        if r.pos + 2 <= r.n() && r.p[r.pos] == 0x00 && r.p[r.pos + 1] == 0x01 {
            segwit = true;
            r.pos += 2;
        }
        let nin = r.varint()?;
        for _ in 0..nin {
            r.saltar(32)?;
            r.u32()?; // outpoint
            let l = r.varint()?;
            r.saltar(l)?; // scriptSig
            r.u32()?; // secuencia
        }
        let nout = r.varint()?;
        for _ in 0..nout {
            r.u64()?; // importe
            let l = r.varint()?;
            let spk = r.bytes(l)?;
            if !spk.is_empty() && spk[0] != 0x6a {
                out.push(spk);
            }
        }
        if segwit {
            for _ in 0..nin {
                let items = r.varint()?;
                for _ in 0..items {
                    let l = r.varint()?;
                    r.saltar(l)?;
                }
            }
        }
        r.u32()?; // locktime
    }
    Ok(out)
}
