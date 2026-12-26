//! Almacén de cabeceras (almacen_btc.h): la cadena principal más las ramas
//! recientes, con reorganizaciones por trabajo acumulado (no por longitud), como
//! Bitcoin Core. La persistencia (exportar/cargar) es byte-compatible: el fichero
//! es la concatenación de las cabeceras 1..punta (el génesis va en el programa).

use super::cabecera::{bits_a_objetivo, hash_cabecera, parsear_cabecera};
use super::cadena::{validar_hijo, ErrCabecera, ParamsRed, PuntoDeControl};
use std::collections::{BTreeMap, HashMap};

pub type Hash32 = [u8; 32];
pub type Cab80 = [u8; 80];

/// Aritmética de 256 bits big-endian: lo justo para el trabajo acumulado.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Num256 {
    pub b: [u8; 32],
}
impl Num256 {
    fn cero() -> Self {
        Num256 { b: [0u8; 32] }
    }
    fn mayor(&self, o: &Num256) -> bool {
        self.b > o.b
    }
    fn sumar(&mut self, o: &Num256) {
        let mut c = 0i32;
        for i in (0..32).rev() {
            let v = self.b[i] as i32 + o.b[i] as i32 + c;
            self.b[i] = v as u8;
            c = v >> 8;
        }
    }
}

/// Trabajo de un bloque: 2^256 / (objetivo + 1) = (~objetivo / (objetivo+1)) + 1.
pub fn trabajo_de_bits(bits: u32) -> Num256 {
    let mut w = Num256::cero();
    let t = match bits_a_objetivo(bits) {
        Some(t) => t,
        None => return w,
    };
    let mut n = [0u8; 32];
    for i in 0..32 {
        n[i] = !t[i];
    }
    let mut d = t;
    for i in (0..32).rev() {
        d[i] = d[i].wrapping_add(1);
        if d[i] != 0 {
            break;
        }
    }
    if d.iter().all(|&x| x == 0) {
        return w; // objetivo = 2^256-1: no pasa nunca
    }
    let mut q = [0u8; 32];
    let mut r = [0u8; 32];
    for bit in 0..256usize {
        let sale = r[0] >> 7;
        for i in 0..31 {
            r[i] = (r[i] << 1) | (r[i + 1] >> 7);
        }
        r[31] = (r[31] << 1) | ((n[bit >> 3] >> (7 - (bit & 7))) & 1);
        if sale != 0 || r[..] >= d[..] {
            let mut c = 0i32;
            for i in (0..32).rev() {
                let v = r[i] as i32 - d[i] as i32 - c;
                c = (v < 0) as i32;
                r[i] = v as u8;
            }
            q[bit >> 3] |= 0x80 >> (bit & 7);
        }
    }
    w.b = q;
    let mut uno = Num256::cero();
    uno.b[31] = 1;
    w.sumar(&uno);
    w
}

#[derive(PartialEq, Eq, Debug, Clone, Copy)]
pub enum Estado {
    Extiende,
    Duplicada,
    Rama,
    Reorg,
    Huerfana,
    Rechazada,
    MuyProfunda,
}

#[derive(Clone, Copy)]
pub struct Resultado {
    pub estado: Estado,
    pub err: ErrCabecera,
    pub fork: u32,
    pub deshechos: u32,
    pub nuevos: u32,
}
impl Resultado {
    fn nuevo() -> Self {
        Resultado {
            estado: Estado::Rechazada,
            err: ErrCabecera::Ok,
            fork: 0,
            deshechos: 0,
            nuevos: 0,
        }
    }
}

#[derive(Clone, Copy)]
struct Rama {
    cab: Cab80,
    altura: u32,
}

pub struct Almacen {
    p: ParamsRed,
    max_reorg: u32,
    ventana: u32,
    reorg_min: i64,
    principal: Vec<Cab80>,
    indice: HashMap<Hash32, u32>,
    ramas: HashMap<Hash32, Rama>,
    exigidos: BTreeMap<u32, Hash32>,
    anillo: Vec<Hash32>,
}

#[inline]
fn hash_de(c: &Cab80) -> Hash32 {
    hash_cabecera(c)
}

impl Almacen {
    pub fn nuevo(p: ParamsRed, genesis80: &[u8], max_reorg: u32, ventana: u32) -> Self {
        let ventana = if ventana > max_reorg + 12 {
            ventana
        } else {
            max_reorg + 12
        };
        let mut g = [0u8; 80];
        g.copy_from_slice(&genesis80[..80]);
        let mut a = Almacen {
            p,
            max_reorg,
            ventana,
            reorg_min: -1,
            principal: vec![g],
            indice: HashMap::new(),
            ramas: HashMap::new(),
            exigidos: BTreeMap::new(),
            anillo: Vec::new(),
        };
        a.indice.insert(hash_de(&g), 0);
        a
    }

    pub fn por_defecto(p: ParamsRed, genesis80: &[u8]) -> Self {
        Almacen::nuevo(p, genesis80, 1000, 3000)
    }

    pub fn altura(&self) -> u32 {
        self.principal.len() as u32 - 1
    }
    pub fn hash_en(&self, h: u32) -> Hash32 {
        hash_de(&self.principal[h as usize])
    }
    pub fn punta(&self) -> Hash32 {
        self.hash_en(self.altura())
    }
    pub fn bits_punta(&self) -> u32 {
        parsear_cabecera(self.principal.last().unwrap()).unwrap().bits
    }
    pub fn altura_de(&self, h: &Hash32) -> i64 {
        match self.indice.get(h) {
            Some(&v) => v as i64,
            None => -1,
        }
    }
    pub fn ramas(&self) -> usize {
        self.ramas.len()
    }
    pub fn tomar_reorg_min(&mut self) -> i64 {
        let r = self.reorg_min;
        self.reorg_min = -1;
        r
    }
    pub fn exigir_hash(&mut self, altura: u32, h: Hash32) {
        self.exigidos.insert(altura, h);
    }

    /// Localizador para getheaders: la punta, hacia atrás de uno en uno y luego a
    /// saltos que se duplican, y el génesis al final.
    pub fn localizador(&self) -> Vec<Hash32> {
        let mut v = Vec::new();
        let mut h = self.altura() as i64;
        let mut paso = 1i64;
        while h > 0 {
            v.push(self.hash_en(h as u32));
            if v.len() >= 10 {
                paso *= 2;
            }
            h -= paso;
        }
        v.push(self.hash_en(0));
        v
    }

    /// Cabeceras 1..punta, listas para el fichero.
    pub fn exportar(&self, desde: u32) -> Vec<u8> {
        let mut o = Vec::new();
        let d = if desde < 1 { 1 } else { desde };
        for k in d..=self.altura() {
            o.extend_from_slice(&self.principal[k as usize]);
        }
        o
    }

    /// Carga un fichero: cuántas cabeceras seguidas son válidas. Quien llama recorta
    /// el fichero a 80 * devuelto.
    pub fn cargar(&mut self, p: &[u8]) -> usize {
        let mut buenas = 0usize;
        let mut i = 0usize;
        while i + 80 <= p.len() {
            let r = self.anadir(&p[i..i + 80], 0xFFFF_FFFF - 7200);
            if r.estado != Estado::Extiende {
                break;
            }
            buenas += 1;
            i += 80;
        }
        buenas
    }

    pub fn anadir(&mut self, cab80: &[u8], ahora: u32) -> Resultado {
        let mut r = Resultado::nuevo();
        let mut c = [0u8; 80];
        c.copy_from_slice(&cab80[..80]);
        let h = hash_de(&c);
        if self.altura_de(&h) >= 0 || self.ramas.contains_key(&h) {
            r.estado = Estado::Duplicada;
            return r;
        }
        let cc = match parsear_cabecera(&c) {
            Ok(cc) => cc,
            Err(_) => {
                r.estado = Estado::Rechazada;
                return r;
            }
        };
        let padre = cc.prev;

        // Camino desde el padre hacia atrás por las ramas hasta la principal
        // (ordenado del más cercano a la principal al padre).
        let mut camino: Vec<Cab80> = Vec::new();
        let mut cursor = padre;
        let base: i64;
        let mut pasos = 0u32;
        loop {
            let b = self.altura_de(&cursor);
            if b >= 0 {
                base = b;
                break;
            }
            match self.ramas.get(&cursor) {
                None => {
                    r.estado = Estado::Huerfana;
                    return r;
                }
                Some(rama) => {
                    if pasos > self.max_reorg {
                        r.estado = Estado::MuyProfunda;
                        return r;
                    }
                    let cab = rama.cab;
                    camino.insert(0, cab);
                    cursor = parsear_cabecera(&cab).unwrap().prev;
                }
            }
            pasos += 1;
        }
        let fork = base as u32;
        if self.altura() - fork > self.max_reorg {
            r.estado = Estado::MuyProfunda;
            return r;
        }

        // Contexto del padre y validación.
        let h_padre = fork + camino.len() as u32;
        let pc = self.contexto(fork, &camino, h_padre, &padre);
        let e = validar_hijo(&self.p, &pc, &c, ahora, Some(&h));
        if e != ErrCabecera::Ok {
            r.estado = Estado::Rechazada;
            r.err = e;
            return r;
        }
        let altura_nueva = h_padre + 1;
        if let Some(ex) = self.exigidos.get(&altura_nueva) {
            if *ex != h {
                r.estado = Estado::Rechazada;
                r.err = ErrCabecera::Checkpoint;
                return r;
            }
        }

        if camino.is_empty() && fork == self.altura() {
            self.agregar_principal(&c, &h);
            r.estado = Estado::Extiende;
            return r;
        }

        camino.push(c);
        // ¿Más trabajo que la principal desde la bifurcación?
        let mut wp = Num256::cero();
        let mut wr = Num256::cero();
        for k in fork + 1..=self.altura() {
            wp.sumar(&trabajo_de_bits(
                parsear_cabecera(&self.principal[k as usize]).unwrap().bits,
            ));
        }
        for x in &camino {
            wr.sumar(&trabajo_de_bits(parsear_cabecera(x).unwrap().bits));
        }
        if !wr.mayor(&wp) {
            self.ramas.insert(
                h,
                Rama {
                    cab: c,
                    altura: altura_nueva,
                },
            );
            self.podar();
            r.estado = Estado::Rama;
            return r;
        }
        // Reorganización: lo que sobra de la principal pasa a ramas, la rama entra.
        r.estado = Estado::Reorg;
        r.fork = fork;
        if self.reorg_min < 0 || (fork as i64) < self.reorg_min {
            self.reorg_min = fork as i64;
        }
        r.deshechos = self.altura() - fork;
        r.nuevos = camino.len() as u32;
        while self.altura() > fork {
            let viejo = *self.principal.last().unwrap();
            let hv = self.altura();
            let hviejo = hash_de(&viejo);
            self.indice.remove(&hviejo);
            self.principal.pop();
            self.ramas.insert(
                hviejo,
                Rama {
                    cab: viejo,
                    altura: hv,
                },
            );
        }
        for x in &camino {
            let hx = hash_de(x);
            self.ramas.remove(&hx);
            self.agregar_principal(x, &hx);
        }
        self.podar();
        r
    }

    fn agregar_principal(&mut self, c: &Cab80, hc: &Hash32) {
        self.principal.push(*c);
        let h = self.altura();
        self.indice.insert(*hc, h);
        if self.anillo.len() != self.ventana as usize + 1 {
            self.anillo = vec![[0u8; 32]; self.ventana as usize + 1];
        }
        let m = self.anillo.len();
        self.anillo[h as usize % m] = *hc;
        if h > self.ventana {
            let vieja = h - self.ventana;
            let k = self.anillo[vieja as usize % m];
            self.indice.remove(&k);
        }
    }

    fn podar(&mut self) {
        if self.ramas.len() <= 4000 {
            return;
        }
        let alt = self.altura();
        let maxr = self.max_reorg;
        self.ramas.retain(|_, v| v.altura + maxr >= alt);
    }

    /// Estado del bloque de altura `h_padre`, en la rama `camino` colgada de `fork`.
    fn contexto(
        &self,
        fork: u32,
        camino: &[Cab80],
        h_padre: u32,
        hash_padre: &Hash32,
    ) -> PuntoDeControl {
        let en = |k: u32| -> &Cab80 {
            if k > fork {
                &camino[(k - fork - 1) as usize]
            } else {
                &self.principal[k as usize]
            }
        };
        let cp = parsear_cabecera(en(h_padre)).unwrap();
        let mut ultimos = Vec::new();
        let desde = if h_padre >= 10 { h_padre - 10 } else { 0 };
        for k in desde..=h_padre {
            ultimos.push(parsear_cabecera(en(k)).unwrap().tiempo);
        }
        let ini = if self.p.reajusta {
            (h_padre / self.p.intervalo) * self.p.intervalo
        } else {
            0
        };
        let t_inicio_periodo = parsear_cabecera(en(ini)).unwrap().tiempo;
        PuntoDeControl {
            altura: h_padre,
            hash: *hash_padre,
            bits: cp.bits,
            tiempo: cp.tiempo,
            ultimos,
            t_inicio_periodo,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::cadena::red_principal;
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
    fn trabajo_dificultad_1() {
        // Chainwork del génesis = 0x100010001 (4295032833).
        let w = trabajo_de_bits(0x1d00ffff);
        let mut esp = [0u8; 32];
        esp[27] = 0x01;
        esp[29] = 0x01;
        esp[31] = 0x01;
        assert_eq!(w.b, esp);
    }

    #[test]
    fn extiende_y_duplicada() {
        let mut a = Almacen::por_defecto(red_principal(), &genesis());
        assert_eq!(a.altura(), 0);
        let r = a.anadir(&bloque1(), 2_000_000_000);
        assert_eq!(r.estado, Estado::Extiende);
        assert_eq!(a.altura(), 1);
        // Reañadir el mismo → duplicada.
        assert_eq!(a.anadir(&bloque1(), 2_000_000_000).estado, Estado::Duplicada);
        // Huérfana: una cabecera cuyo prev no está.
        let mut huerf = bloque1();
        huerf[4] ^= 0xff;
        assert_eq!(a.anadir(&huerf, 2_000_000_000).estado, Estado::Huerfana);
    }

    #[test]
    fn exportar_cargar_roundtrip() {
        let mut a = Almacen::por_defecto(red_principal(), &genesis());
        a.anadir(&bloque1(), 2_000_000_000);
        let fich = a.exportar(1);
        assert_eq!(fich.len(), 80); // sólo el bloque 1
        assert_eq!(&fich[..], &bloque1()[..]);
        // Cargar en un almacén nuevo reproduce la misma punta.
        let mut b = Almacen::por_defecto(red_principal(), &genesis());
        assert_eq!(b.cargar(&fich), 1);
        assert_eq!(b.altura(), 1);
        assert_eq!(b.punta(), a.punta());
        // Un fichero con basura al final: sólo cuenta el prefijo bueno.
        let mut malo = fich.clone();
        malo.extend_from_slice(&[0u8; 80]);
        let mut d = Almacen::por_defecto(red_principal(), &genesis());
        assert_eq!(d.cargar(&malo), 1);
    }

    #[test]
    fn localizador_incluye_genesis() {
        let mut a = Almacen::por_defecto(red_principal(), &genesis());
        a.anadir(&bloque1(), 2_000_000_000);
        let loc = a.localizador();
        assert_eq!(loc[0], a.hash_en(1)); // la punta primero
        assert_eq!(*loc.last().unwrap(), a.hash_en(0)); // génesis al final
    }
}
