//! Mensajes del protocolo P2P de Bitcoin (p2p_btc.h): marco (magic, comando,
//! longitud, checksum) y los mensajes del cliente ligero (BIP157/158). Todo lo
//! que llega de un par es hostil: cada lectura comprueba límites y devuelve Err
//! (el ErrP2P del C++), que quien llama convierte en "desconectar ese par".

use super::cabecera::dsha;
use super::R;
use std::collections::VecDeque;

pub const MAGIC_PRINCIPAL: u32 = 0xd9b4bef9;
pub const MAGIC_TESTNET3: u32 = 0x0709110b;
pub const MAX_PAYLOAD: u32 = 4_000_000;
pub const MAX_CABECERAS: u32 = 2000;
pub const MAX_INV: u32 = 50000;
pub const VERSION_PROTOCOLO: u32 = 70016;
pub const NODE_NETWORK: u64 = 1;
pub const NODE_WITNESS: u64 = 1 << 3;
pub const NODE_COMPACT_FILTERS: u64 = 1 << 6;
pub const INV_TX: u32 = 1;
pub const INV_BLOQUE: u32 = 2;
pub const INV_FLAG_TESTIGO: u32 = 0x4000_0000;

#[derive(Clone, Default)]
pub struct Mensaje {
    pub cmd: String,
    pub payload: Vec<u8>,
}

fn put32(o: &mut Vec<u8>, v: u32) {
    o.extend_from_slice(&v.to_le_bytes());
}
fn put64(o: &mut Vec<u8>, v: u64) {
    o.extend_from_slice(&v.to_le_bytes());
}
fn putvar(o: &mut Vec<u8>, v: u64) {
    if v < 0xfd {
        o.push(v as u8);
    } else if v <= 0xffff {
        o.push(0xfd);
        o.push(v as u8);
        o.push((v >> 8) as u8);
    } else if v <= 0xffff_ffff {
        o.push(0xfe);
        put32(o, v as u32);
    } else {
        o.push(0xff);
        put64(o, v);
    }
}

/// Lector con límites y errores de P2P. CompactSize no canónico se rechaza.
pub struct LectorP2P<'a> {
    pub p: &'a [u8],
    pub pos: usize,
}
impl<'a> LectorP2P<'a> {
    pub fn new(p: &'a [u8]) -> Self {
        LectorP2P { p, pos: 0 }
    }
    fn need(&self, k: u64) -> R<()> {
        if k > (self.p.len() - self.pos) as u64 {
            Err("mensaje cortado".into())
        } else {
            Ok(())
        }
    }
    fn u8(&mut self) -> R<u8> {
        self.need(1)?;
        let v = self.p[self.pos];
        self.pos += 1;
        Ok(v)
    }
    fn u32(&mut self) -> R<u32> {
        self.need(4)?;
        let v = u32::from_le_bytes(self.p[self.pos..self.pos + 4].try_into().unwrap());
        self.pos += 4;
        Ok(v)
    }
    fn u64(&mut self) -> R<u64> {
        self.need(8)?;
        let v = u64::from_le_bytes(self.p[self.pos..self.pos + 8].try_into().unwrap());
        self.pos += 8;
        Ok(v)
    }
    fn varint(&mut self) -> R<u64> {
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
        for i in (0..k as usize).rev() {
            v = (v << 8) | self.p[self.pos + i] as u64;
        }
        self.pos += k as usize;
        if (k == 2 && v < 0xfd) || (k == 4 && v <= 0xffff) || (k == 8 && v <= 0xffff_ffff) {
            return Err("CompactSize no canónico".into());
        }
        Ok(v)
    }
    fn leer(&mut self, dst: &mut [u8]) -> R<()> {
        let k = dst.len();
        self.need(k as u64)?;
        dst.copy_from_slice(&self.p[self.pos..self.pos + k]);
        self.pos += k;
        Ok(())
    }
    fn bytes(&mut self, k: u64) -> R<Vec<u8>> {
        self.need(k)?;
        let k = k as usize;
        let v = self.p[self.pos..self.pos + k].to_vec();
        self.pos += k;
        Ok(v)
    }
    fn fin(&self) -> R<()> {
        if self.pos != self.p.len() {
            Err("bytes sobrantes".into())
        } else {
            Ok(())
        }
    }
}

// ---------- marco ----------

pub fn serializar(magic: u32, cmd: &str, payload: &[u8]) -> R<Vec<u8>> {
    if cmd.is_empty() || cmd.len() > 12 {
        return Err("comando inválido".into());
    }
    if payload.len() > MAX_PAYLOAD as usize {
        return Err("payload demasiado grande".into());
    }
    let mut o = Vec::new();
    put32(&mut o, magic);
    let cb = cmd.as_bytes();
    for i in 0..12 {
        o.push(if i < cb.len() { cb[i] } else { 0 });
    }
    put32(&mut o, payload.len() as u32);
    let h = dsha(payload);
    o.extend_from_slice(&h[..4]);
    o.extend_from_slice(payload);
    Ok(o)
}

/// Decodifica el flujo de bytes de un par.
pub struct Flujo {
    magic: u32,
    buf: Vec<u8>,
    cola: VecDeque<Mensaje>,
    roto: bool,
}
impl Flujo {
    pub fn new(magic: u32) -> Self {
        Flujo {
            magic,
            buf: Vec::new(),
            cola: VecDeque::new(),
            roto: false,
        }
    }
    pub fn alimentar(&mut self, p: &[u8]) -> R<()> {
        if self.roto {
            return Err("flujo roto".into());
        }
        self.buf.extend_from_slice(p);
        match self.extraer() {
            Ok(()) => Ok(()),
            Err(e) => {
                self.roto = true;
                Err(e)
            }
        }
    }
    pub fn siguiente(&mut self) -> Option<Mensaje> {
        self.cola.pop_front()
    }
    pub fn pendiente(&self) -> usize {
        self.buf.len()
    }
    fn extraer(&mut self) -> R<()> {
        loop {
            if self.buf.len() < 24 {
                return Ok(());
            }
            let magic = u32::from_le_bytes(self.buf[0..4].try_into().unwrap());
            if magic != self.magic {
                return Err("magic distinto".into());
            }
            let cmd_bytes = &self.buf[4..16];
            let l = cmd_bytes.iter().position(|&b| b == 0).unwrap_or(12);
            for i in 0..l {
                if cmd_bytes[i] < 0x21 || cmd_bytes[i] > 0x7e {
                    return Err("comando con caracteres raros".into());
                }
            }
            for i in l..12 {
                if cmd_bytes[i] != 0 {
                    return Err("comando mal relleno".into());
                }
            }
            if l == 0 {
                return Err("comando vacío".into());
            }
            let len = u32::from_le_bytes(self.buf[16..20].try_into().unwrap()) as usize;
            if len > MAX_PAYLOAD as usize {
                return Err("payload demasiado grande".into());
            }
            if self.buf.len() < 24 + len {
                return Ok(());
            }
            let h = dsha(&self.buf[24..24 + len]);
            if h[..4] != self.buf[20..24] {
                return Err("checksum erróneo".into());
            }
            let cmd = String::from_utf8_lossy(&cmd_bytes[..l]).into_owned();
            let payload = self.buf[24..24 + len].to_vec();
            self.cola.push_back(Mensaje { cmd, payload });
            self.buf.drain(0..24 + len);
        }
    }
}

// ---------- version ----------

#[derive(Clone)]
pub struct Version {
    pub version: i32,
    pub servicios: u64,
    pub tiempo: i64,
    pub nonce: u64,
    pub agente: String,
    pub altura: i32,
    pub relay: bool,
}
impl Default for Version {
    fn default() -> Self {
        Version {
            version: VERSION_PROTOCOLO as i32,
            servicios: 0,
            tiempo: 0,
            nonce: 0,
            agente: String::new(),
            altura: 0,
            relay: false,
        }
    }
}

fn put_addr(o: &mut Vec<u8>, serv: u64) {
    put64(o, serv);
    o.extend_from_slice(&[0u8; 10]);
    o.push(0xff);
    o.push(0xff); // IPv4 mapeada
    o.extend_from_slice(&[0u8; 4]);
    o.push(0);
    o.push(0); // puerto
}

pub fn crear_version(v: &Version) -> Vec<u8> {
    let mut o = Vec::new();
    put32(&mut o, v.version as u32);
    put64(&mut o, v.servicios);
    put64(&mut o, v.tiempo as u64);
    put_addr(&mut o, 0);
    put_addr(&mut o, v.servicios);
    put64(&mut o, v.nonce);
    putvar(&mut o, v.agente.len() as u64);
    o.extend_from_slice(v.agente.as_bytes());
    put32(&mut o, v.altura as u32);
    o.push(if v.relay { 1 } else { 0 });
    o
}

pub fn leer_version(pl: &[u8]) -> R<Version> {
    let mut r = LectorP2P::new(pl);
    let mut v = Version::default();
    v.version = r.u32()? as i32;
    v.servicios = r.u64()?;
    v.tiempo = r.u64()? as i64;
    let mut basura = [0u8; 26];
    r.leer(&mut basura)?; // addr_recv
    r.leer(&mut basura)?; // addr_from
    v.nonce = r.u64()?;
    let la = r.varint()?;
    if la > 256 {
        return Err("user agent demasiado largo".into());
    }
    let a = r.bytes(la)?;
    v.agente = String::from_utf8_lossy(&a).into_owned();
    v.altura = r.u32()? as i32;
    v.relay = if r.pos < r.p.len() { r.u8()? != 0 } else { true };
    Ok(v)
}

/// ¿Sirve este par? Bloques completos, filtros (BIP157), testigo y versión
/// moderna. Devuelve el motivo (None si sirve).
pub fn par_inservible(v: &Version) -> Option<&'static str> {
    if v.version < 70016 {
        return Some("versión de protocolo antigua");
    }
    if v.servicios & NODE_NETWORK == 0 {
        return Some("no sirve la cadena completa");
    }
    if v.servicios & NODE_COMPACT_FILTERS == 0 {
        return Some("no sirve filtros de bloque");
    }
    if v.servicios & NODE_WITNESS == 0 {
        return Some("sin testigo");
    }
    if v.altura < 0 {
        return Some("altura negativa");
    }
    None
}

// ---------- ping, headers ----------

pub fn crear_nonce(n: u64) -> Vec<u8> {
    let mut o = Vec::new();
    put64(&mut o, n);
    o
}
pub fn leer_nonce(pl: &[u8]) -> R<u64> {
    let mut r = LectorP2P::new(pl);
    let n = r.u64()?;
    r.fin()?;
    Ok(n)
}

pub fn crear_getheaders(localizador: &[[u8; 32]], parar: &[u8; 32]) -> R<Vec<u8>> {
    if localizador.is_empty() || localizador.len() > 101 {
        return Err("localizador inválido".into());
    }
    let mut o = Vec::new();
    put32(&mut o, VERSION_PROTOCOLO);
    putvar(&mut o, localizador.len() as u64);
    for h in localizador {
        o.extend_from_slice(h);
    }
    o.extend_from_slice(parar);
    Ok(o)
}

/// Hasta 2000 cabeceras de 80 bytes, cada una seguida de un contador de
/// transacciones que tiene que ser 0.
pub fn leer_headers(pl: &[u8]) -> R<Vec<[u8; 80]>> {
    let mut r = LectorP2P::new(pl);
    let c = r.varint()?;
    if c > MAX_CABECERAS as u64 {
        return Err("demasiadas cabeceras".into());
    }
    let mut v = Vec::new();
    for _ in 0..c {
        let mut h = [0u8; 80];
        r.leer(&mut h)?;
        if r.varint()? != 0 {
            return Err("cabecera con transacciones".into());
        }
        v.push(h);
    }
    r.fin()?;
    Ok(v)
}
pub fn crear_headers(hs: &[[u8; 80]]) -> Vec<u8> {
    let mut o = Vec::new();
    putvar(&mut o, hs.len() as u64);
    for h in hs {
        o.extend_from_slice(h);
        o.push(0);
    }
    o
}

// ---------- filtros de bloque (BIP157) ----------

#[derive(Clone, Default)]
pub struct PideFiltros {
    pub tipo: u8,
    pub inicio: u32,
    pub parar: [u8; 32],
}
pub fn crear_getcf(q: &PideFiltros) -> Vec<u8> {
    let mut o = Vec::new();
    o.push(q.tipo);
    put32(&mut o, q.inicio);
    o.extend_from_slice(&q.parar);
    o
}
pub fn leer_getcf(pl: &[u8]) -> R<PideFiltros> {
    let mut r = LectorP2P::new(pl);
    let mut q = PideFiltros::default();
    q.tipo = r.u8()?;
    q.inicio = r.u32()?;
    r.leer(&mut q.parar)?;
    r.fin()?;
    Ok(q)
}

#[derive(Clone, Default)]
pub struct CfHeaders {
    pub tipo: u8,
    pub parar: [u8; 32],
    pub previa: [u8; 32],
    pub hashes: Vec<[u8; 32]>, // hash de cada filtro, en orden de altura
}
pub fn leer_cfheaders(pl: &[u8]) -> R<CfHeaders> {
    let mut r = LectorP2P::new(pl);
    let mut c = CfHeaders::default();
    c.tipo = r.u8()?;
    r.leer(&mut c.parar)?;
    r.leer(&mut c.previa)?;
    let k = r.varint()?;
    if k > 2000 {
        return Err("demasiados hashes de filtro".into());
    }
    for _ in 0..k {
        let mut h = [0u8; 32];
        r.leer(&mut h)?;
        c.hashes.push(h);
    }
    r.fin()?;
    Ok(c)
}
pub fn crear_cfheaders(c: &CfHeaders) -> Vec<u8> {
    let mut o = Vec::new();
    o.push(c.tipo);
    o.extend_from_slice(&c.parar);
    o.extend_from_slice(&c.previa);
    putvar(&mut o, c.hashes.len() as u64);
    for h in &c.hashes {
        o.extend_from_slice(h);
    }
    o
}

#[derive(Clone, Default)]
pub struct Cfilter {
    pub tipo: u8,
    pub bloque: [u8; 32],
    pub filtro: Vec<u8>,
}
pub fn leer_cfilter(pl: &[u8]) -> R<Cfilter> {
    let mut r = LectorP2P::new(pl);
    let mut c = Cfilter::default();
    c.tipo = r.u8()?;
    r.leer(&mut c.bloque)?;
    let l = r.varint()?;
    if l > MAX_PAYLOAD as u64 {
        return Err("filtro demasiado grande".into());
    }
    c.filtro = r.bytes(l)?;
    r.fin()?;
    Ok(c)
}
pub fn crear_cfilter(c: &Cfilter) -> Vec<u8> {
    let mut o = Vec::new();
    o.push(c.tipo);
    o.extend_from_slice(&c.bloque);
    putvar(&mut o, c.filtro.len() as u64);
    o.extend_from_slice(&c.filtro);
    o
}

// ---------- inv, getdata ----------

#[derive(Clone)]
pub struct Inv {
    pub tipo: u32,
    pub hash: [u8; 32],
}
pub fn leer_inv(pl: &[u8]) -> R<Vec<Inv>> {
    let mut r = LectorP2P::new(pl);
    let c = r.varint()?;
    if c > MAX_INV as u64 {
        return Err("inv demasiado grande".into());
    }
    let mut v = Vec::new();
    for _ in 0..c {
        let tipo = r.u32()?;
        let mut hash = [0u8; 32];
        r.leer(&mut hash)?;
        v.push(Inv { tipo, hash });
    }
    r.fin()?;
    Ok(v)
}
pub fn crear_inv(v: &[Inv]) -> R<Vec<u8>> {
    if v.len() > MAX_INV as usize {
        return Err("inv demasiado grande".into());
    }
    let mut o = Vec::new();
    putvar(&mut o, v.len() as u64);
    for x in v {
        put32(&mut o, x.tipo);
        o.extend_from_slice(&x.hash);
    }
    Ok(o)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marco_y_flujo() {
        let pl = vec![1u8, 2, 3, 4, 5];
        let msg = serializar(MAGIC_PRINCIPAL, "ping", &pl).unwrap();
        let mut f = Flujo::new(MAGIC_PRINCIPAL);
        // Alimentar en dos trozos para probar el buffer parcial.
        f.alimentar(&msg[..10]).unwrap();
        assert!(f.siguiente().is_none());
        f.alimentar(&msg[10..]).unwrap();
        let m = f.siguiente().unwrap();
        assert_eq!(m.cmd, "ping");
        assert_eq!(m.payload, pl);
        assert!(f.siguiente().is_none());

        // Checksum roto → error y flujo roto.
        let mut mal = msg.clone();
        mal[20] ^= 0xff;
        let mut g = Flujo::new(MAGIC_PRINCIPAL);
        assert!(g.alimentar(&mal).is_err());
        assert!(g.alimentar(&msg).is_err()); // ya roto

        // Magic distinto.
        let mut h = Flujo::new(MAGIC_TESTNET3);
        assert!(h.alimentar(&msg).is_err());
    }

    #[test]
    fn version_ida_vuelta() {
        let v = Version {
            version: 70016,
            servicios: NODE_NETWORK | NODE_WITNESS | NODE_COMPACT_FILTERS,
            tiempo: 1_700_000_000,
            nonce: 0x1122334455667788,
            agente: "/WalletHunter:1/".into(),
            altura: 800000,
            relay: true,
        };
        let w = leer_version(&crear_version(&v)).unwrap();
        assert_eq!(w.version, v.version);
        assert_eq!(w.servicios, v.servicios);
        assert_eq!(w.nonce, v.nonce);
        assert_eq!(w.agente, v.agente);
        assert_eq!(w.altura, v.altura);
        assert!(w.relay);
        assert!(par_inservible(&w).is_none());
        // Sin filtros → inservible.
        let mut mal = v.clone();
        mal.servicios = NODE_NETWORK | NODE_WITNESS;
        assert!(par_inservible(&mal).is_some());
    }

    #[test]
    fn cfheaders_inv_ida_vuelta() {
        let c = CfHeaders {
            tipo: 0,
            parar: [7u8; 32],
            previa: [9u8; 32],
            hashes: vec![[1u8; 32], [2u8; 32], [3u8; 32]],
        };
        let d = leer_cfheaders(&crear_cfheaders(&c)).unwrap();
        assert_eq!(d.parar, c.parar);
        assert_eq!(d.previa, c.previa);
        assert_eq!(d.hashes, c.hashes);

        let invs = vec![
            Inv { tipo: INV_TX, hash: [5u8; 32] },
            Inv { tipo: INV_BLOQUE | INV_FLAG_TESTIGO, hash: [6u8; 32] },
        ];
        let r = leer_inv(&crear_inv(&invs).unwrap()).unwrap();
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].tipo, INV_TX);
        assert_eq!(r[1].tipo, INV_BLOQUE | INV_FLAG_TESTIGO);
        assert_eq!(r[1].hash, [6u8; 32]);
    }

    #[test]
    fn headers_y_compactsize() {
        let h = [0x11u8; 80];
        let hs = vec![h, [0x22u8; 80]];
        let leidas = leer_headers(&crear_headers(&hs)).unwrap();
        assert_eq!(leidas.len(), 2);
        assert_eq!(leidas[0], h);
        // CompactSize no canónico (0xfd con valor < 0xfd) → error.
        let mut mal = vec![0xfdu8, 0x01, 0x00];
        mal.extend_from_slice(&[0u8; 80]);
        assert!(leer_headers(&mal).is_err());
    }
}
