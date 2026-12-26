//! Cadena de cabeceras (cadena_btc.h): encadenado, dificultad y tiempo, igual que
//! Bitcoin Core (pow.cpp y ContextualCheckBlockHeader).

use super::cabecera::{bits_a_objetivo, hash_cabecera, parsear_cabecera, prueba_de_trabajo};
use std::collections::BTreeMap;

#[derive(Clone, Copy)]
pub struct ParamsRed {
    pub limite_bits: u32, // nBits del objetivo máximo (dificultad mínima)
    pub intervalo: u32,   // bloques entre ajustes (2016)
    pub objetivo_s: u32,  // segundos que debería durar un periodo (1209600)
    pub reajusta: bool,   // false: sin ajuste (regtest)
}

pub fn red_principal() -> ParamsRed {
    ParamsRed {
        limite_bits: 0x1d00ffff,
        intervalo: 2016,
        objetivo_s: 1209600,
        reajusta: true,
    }
}

/// Núcleo de CalculateNextWorkRequired: nuevo nBits a partir del último del periodo
/// y del tiempo que tardó.
pub fn siguiente_bits(p: &ParamsRed, bits_ultimo: u32, t_primero: u32, t_ultimo: u32) -> u32 {
    let mut real = t_ultimo as i64 - t_primero as i64;
    let minimo = (p.objetivo_s / 4) as i64;
    let maximo = p.objetivo_s as i64 * 4;
    if real < minimo {
        real = minimo;
    }
    if real > maximo {
        real = maximo;
    }
    let t = match bits_a_objetivo(bits_ultimo) {
        Some(t) => t,
        None => return p.limite_bits,
    };
    let lim = match bits_a_objetivo(p.limite_bits) {
        Some(l) => l,
        None => return p.limite_bits,
    };
    // t * real / objetivo_s con 36 bytes de holgura.
    let mut w = [0u8; 36];
    let mut acarreo = 0u64;
    for i in (0..36).rev() {
        let ti = if i >= 4 { t[i - 4] as u64 } else { 0 };
        let v = ti * real as u64 + acarreo;
        w[i] = v as u8;
        acarreo = v >> 8;
    }
    let mut resto = 0u64;
    for i in 0..36 {
        let v = (resto << 8) | w[i] as u64;
        w[i] = (v / p.objetivo_s as u64) as u8;
        resto = v % p.objetivo_s as u64;
    }
    let mut pasa = false;
    for i in 0..4 {
        if w[i] != 0 {
            pasa = true;
        }
    }
    if !pasa && w[4..36] > lim[..] {
        pasa = true;
    }
    if pasa {
        return p.limite_bits;
    }
    // Compacto (GetCompact).
    let mut tam = 32i32;
    let mut ini = 0usize;
    while ini < 32 && w[4 + ini] == 0 {
        ini += 1;
        tam -= 1;
    }
    let mut c: u32;
    if tam <= 3 {
        c = 0;
        for i in 0..tam as usize {
            c = (c << 8) | w[4 + ini + i] as u32;
        }
        c <<= 8 * (3 - tam as u32);
    } else {
        c = ((w[4 + ini] as u32) << 16) | ((w[5 + ini] as u32) << 8) | w[6 + ini] as u32;
    }
    if c & 0x0080_0000 != 0 {
        c >>= 8;
        tam += 1;
    }
    c | ((tam as u32) << 24)
}

#[derive(PartialEq, Eq, Debug, Clone, Copy)]
pub enum ErrCabecera {
    Ok,
    NoEncadena,
    BitsMalos,
    ObjetivoAlto,
    SinTrabajo,
    TiempoBajo,
    TiempoAlto,
    Checkpoint,
}

/// Estado para seguir una cadena sin guardar todas las cabeceras.
#[derive(Clone)]
pub struct PuntoDeControl {
    pub altura: u32,
    pub hash: [u8; 32],
    pub bits: u32,
    pub tiempo: u32,
    pub ultimos: Vec<u32>, // tiempos de los últimos (hasta 11) bloques, el más reciente al final
    pub t_inicio_periodo: u32,
}

/// Comprueba una cabecera frente al estado de su padre, sin modificar nada.
pub fn validar_hijo(
    p: &ParamsRed,
    pc: &PuntoDeControl,
    cab80: &[u8],
    ahora: u32,
    hash_ya: Option<&[u8; 32]>,
) -> ErrCabecera {
    let c = match parsear_cabecera(cab80) {
        Ok(c) => c,
        Err(_) => return ErrCabecera::NoEncadena,
    };
    if c.prev != pc.hash {
        return ErrCabecera::NoEncadena;
    }
    let altura = pc.altura + 1;
    let mut esperados = pc.bits;
    if p.reajusta && altura % p.intervalo == 0 {
        esperados = siguiente_bits(p, pc.bits, pc.t_inicio_periodo, pc.tiempo);
    }
    if c.bits != esperados {
        return ErrCabecera::BitsMalos;
    }
    let t = match bits_a_objetivo(c.bits) {
        Some(t) => t,
        None => return ErrCabecera::BitsMalos,
    };
    let lim = match bits_a_objetivo(p.limite_bits) {
        Some(l) => l,
        None => return ErrCabecera::BitsMalos,
    };
    if t[..] > lim[..] {
        return ErrCabecera::ObjetivoAlto;
    }
    if !prueba_de_trabajo(cab80, hash_ya) {
        return ErrCabecera::SinTrabajo;
    }
    let mut o = pc.ultimos.clone();
    o.sort_unstable();
    if c.tiempo <= o[o.len() / 2] {
        return ErrCabecera::TiempoBajo;
    }
    if c.tiempo as u64 > ahora as u64 + 7200 {
        return ErrCabecera::TiempoAlto;
    }
    ErrCabecera::Ok
}

/// Estado después de aceptar la cabecera (que ya pasó validar_hijo).
pub fn avanzar(p: &ParamsRed, pc: &mut PuntoDeControl, cab80: &[u8]) {
    let c = parsear_cabecera(cab80).expect("cabecera de 80 bytes");
    pc.altura += 1;
    pc.hash = hash_cabecera(cab80);
    pc.bits = c.bits;
    pc.tiempo = c.tiempo;
    pc.ultimos.push(c.tiempo);
    if pc.ultimos.len() > 11 {
        pc.ultimos.remove(0);
    }
    if p.reajusta && pc.altura % p.intervalo == 0 {
        pc.t_inicio_periodo = c.tiempo;
    }
}

pub struct Cadena {
    p: ParamsRed,
    pc: PuntoDeControl,
    exigidos: BTreeMap<u32, [u8; 32]>,
}

impl Cadena {
    pub fn nueva(p: ParamsRed, pc: PuntoDeControl) -> Self {
        Cadena {
            p,
            pc,
            exigidos: BTreeMap::new(),
        }
    }

    /// Arranca desde el génesis (80 bytes).
    pub fn desde_genesis(p: ParamsRed, cab80: &[u8]) -> Self {
        let c = parsear_cabecera(cab80).expect("génesis de 80 bytes");
        let pc = PuntoDeControl {
            altura: 0,
            hash: hash_cabecera(cab80),
            bits: c.bits,
            tiempo: c.tiempo,
            ultimos: vec![c.tiempo],
            t_inicio_periodo: c.tiempo,
        };
        Cadena::nueva(p, pc)
    }

    pub fn exigir_hash(&mut self, altura: u32, hash: [u8; 32]) {
        self.exigidos.insert(altura, hash);
    }

    pub fn anadir(&mut self, cab80: &[u8], ahora: u32) -> ErrCabecera {
        let e = validar_hijo(&self.p, &self.pc, cab80, ahora, None);
        if e != ErrCabecera::Ok {
            return e;
        }
        let h = hash_cabecera(cab80);
        if let Some(reqh) = self.exigidos.get(&(self.pc.altura + 1)) {
            if *reqh != h {
                return ErrCabecera::Checkpoint;
            }
        }
        avanzar(&self.p, &mut self.pc, cab80);
        ErrCabecera::Ok
    }

    pub fn punta(&self) -> &PuntoDeControl {
        &self.pc
    }
    pub fn params(&self) -> &ParamsRed {
        &self.p
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn hx(s: &str) -> Vec<u8> {
        crate::sweep::de_hex(s).unwrap()
    }
    fn genesis() -> Vec<u8> {
        hx(concat!(
            "01000000",
            "0000000000000000000000000000000000000000000000000000000000000000",
            "3ba3edfd7a7b12b27ac72c3e67768f617fc81bc3888a51323a9fb8aa4b1e5e4a",
            "29ab5f49ffff001d1dac2b7c"
        ))
    }
    fn bloque1() -> Vec<u8> {
        hx(concat!(
            "010000006fe28c0ab6f1b372c1a6a246ae63f74f931e8365e15a089c68d61900",
            "00000000982051fd1e4ba744bbbe680e1fee14677ba1a3c3540bf7b1cdb606e8",
            "57233e0e61bc6649ffff001d01e36299"
        ))
    }

    #[test]
    fn retarget_vectores() {
        let p = red_principal();
        // Periodo que dura justo lo esperado → mismos bits.
        assert_eq!(siguiente_bits(&p, 0x1d00ffff, 1000, 1000 + 1209600), 0x1d00ffff);
        // Periodo muy largo → objetivo tope → bits límite.
        assert_eq!(siguiente_bits(&p, 0x1d00ffff, 0, 1_000_000_000), 0x1d00ffff);
        // Periodo mínimo (objetivo_s/4) sobre un objetivo que NO está en el tope
        // (si partiéramos del tope, /4 lo endurecería; aquí bits_ultimo = 0x1b0404cb
        // del bloque 32256) — caso controlado: objetivo/4.
        // Para 0x1d00ffff el /4 queda por debajo del límite: 0x1c3fffc0.
        assert_eq!(siguiente_bits(&p, 0x1d00ffff, 100, 100 + 1209600 / 4), 0x1c3fffc0);
    }

    #[test]
    fn valida_bloque1_desde_genesis() {
        let p = red_principal();
        let mut cad = Cadena::desde_genesis(p, &genesis());
        assert_eq!(cad.punta().altura, 0);
        assert_eq!(cad.anadir(&bloque1(), 2_000_000_000), ErrCabecera::Ok);
        assert_eq!(cad.punta().altura, 1);
        // El bloque 1 no encadena dos veces (su prev ya no es la punta).
        assert_eq!(cad.anadir(&bloque1(), 2_000_000_000), ErrCabecera::NoEncadena);
    }

    #[test]
    fn rechaza_pow_y_tiempo() {
        let p = red_principal();
        let mut b1 = bloque1();
        b1[76] ^= 0x01; // rompe el nonce → sin trabajo
        let cad = Cadena::desde_genesis(p, &genesis());
        assert_eq!(
            validar_hijo(cad.params(), cad.punta(), &b1, 2_000_000_000, None),
            ErrCabecera::SinTrabajo
        );
        // Tiempo en el futuro lejano.
        let cad2 = Cadena::desde_genesis(p, &genesis());
        assert_eq!(
            validar_hijo(cad2.params(), cad2.punta(), &bloque1(), 100, None),
            ErrCabecera::TiempoAlto
        );
    }
}
