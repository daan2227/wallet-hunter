//! Cliente ligero (sincro_btc.h): máquina de estados BIP157/158 sin sockets.
//! Recibe bytes de cada par y devuelve bytes para enviarle; valida cabeceras,
//! cruza cabeceras de filtro entre pares, resuelve disputas bajando el bloque,
//! aplica UTXOs y sigue la difusión de transacciones propias.
//!
//! A diferencia del C++ (que guarda referencias Par& vivas mientras muta el
//! cliente), aquí los manejadores operan por id para respetar el préstamo de Rust.

use std::collections::{BTreeMap, HashMap, HashSet};

use super::almacen::{Almacen, Estado};
use super::cabecera::dsha;
use super::cadena::ParamsRed;
use super::gcs;
use super::p2p::*;
use super::tx::{leer_bloque, leer_tx, EntradaTx};
use super::{cabecera, lector};

type H = [u8; 32];

#[derive(Clone)]
pub struct Utxo {
    pub txid: H,
    pub vout: u32,
    pub valor: u64,
    pub spk: Vec<u8>,
    pub altura: u32,
    pub coinbase: bool,
}

#[derive(PartialEq, Eq, Clone, Copy)]
pub enum Fase {
    Conectando,
    Cabeceras,
    FiltrosCab,
    Filtros,
    Bloques,
    Listo,
    Error,
}

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub enum EstadoDifusion {
    Desconocida,
    Pendiente,
    Enviada,
    Propagada,
    Confirmada,
    Reemplazada,
}

pub struct ConfigCliente {
    pub magic: u32,
    pub min_pares: u32,
    pub desde: u32,
    pub nonce: u64,
    pub agente: String,
    pub lote_filtros: u32,
    pub timeout_ms: u64,
    pub timeout_saludo_ms: u64,
    pub solo_difusion: bool,
}
impl Default for ConfigCliente {
    fn default() -> Self {
        ConfigCliente {
            magic: MAGIC_PRINCIPAL,
            min_pares: 2,
            desde: 0,
            nonce: 0,
            agente: "/WalletHunter:1/".into(),
            lote_filtros: 1000,
            timeout_ms: 30000,
            timeout_saludo_ms: 60000,
            solo_difusion: false,
        }
    }
}

const E_HEADERS: i32 = 1;
const E_CFH: i32 = 2;
const E_CF: i32 = 4;
const E_BLK: i32 = 8;
const E_DCF: i32 = 16;
const E_DBLK: i32 = 32;

struct Par {
    id: i32,
    fl: Flujo,
    v_rx: bool,
    ack_rx: bool,
    listo: bool,
    muerto: bool,
    v: Version,
    t_alta: u64,
    t_pend: u64,
    esperando: i32,
    hdr_fin: bool,
    inesperados: u32,
    relay: bool,
    pings: u32,
    cf_descartar: u32,
    cfh_ok: bool,
    cfh: CfHeaders,
}
impl Par {
    fn nuevo(id: i32, magic: u32) -> Self {
        Par {
            id,
            fl: Flujo::new(magic),
            v_rx: false,
            ack_rx: false,
            listo: false,
            muerto: false,
            v: Version::default(),
            t_alta: 0,
            t_pend: 0,
            esperando: 0,
            hdr_fin: false,
            inesperados: 0,
            relay: false,
            pings: 0,
            cf_descartar: 0,
            cfh_ok: false,
            cfh: CfHeaders::default(),
        }
    }
}

struct Efecto {
    anadidos: Vec<Utxo>,
    gastados: Vec<Utxo>,
}

struct Difusion {
    raw: Vec<u8>,
    txid: H,
    entradas: Vec<EntradaTx>,
    estado: EstadoDifusion,
    altura: u32,
    ofrecida: HashSet<i32>,
    servida: HashSet<i32>,
}

#[derive(Default)]
struct Disputa {
    activa: bool,
    h: u32,
    pares: Vec<i32>,
    proveedor_bloque: i32,
    filtros: HashMap<i32, Vec<u8>>,
    bloque: Vec<u8>,
    bloque_ok: bool,
    declarado: HashMap<i32, H>,
}

type ClaveUtxo = (H, u32);

pub struct Cliente {
    cfg: ConfigCliente,
    alm: Almacen,
    pares: BTreeMap<i32, Par>,
    salida: BTreeMap<i32, Vec<u8>>,
    cerrar: Vec<i32>,
    fase: Fase,
    error: String,
    registro: Vec<String>,
    scripts: Vec<Vec<u8>>,
    set_scripts: HashSet<Vec<u8>>,
    desde: u32,
    sig_cfh: u32,
    sig_cf: u32,
    rollback_a: i64,
    fh: Vec<H>,
    fhash: Vec<H>,
    utxos: BTreeMap<ClaveUtxo, Utxo>,
    efectos: BTreeMap<u32, Efecto>,
    filtros_pend: BTreeMap<u32, Vec<u8>>,
    pendientes: Vec<u32>,
    descargados: usize,
    lote_cfh: bool,
    cfh_b0: u32,
    cfh_b1: u32,
    cfh_pares: Vec<i32>,
    lote_cf: bool,
    cf_b0: u32,
    cf_b1: u32,
    cf_n: u32,
    cf_driver: i32,
    blk_driver: i32,
    blk_en_vuelo: bool,
    disp: Disputa,
    difusiones: BTreeMap<H, Difusion>,
    pausa_difusion: bool,
    desfases: Vec<i64>,
    lotes_cfh: usize,
    lotes_cfh_varios: usize,
}

#[inline]
fn trans(ahora: u64, desde: u64) -> u64 {
    if ahora > desde {
        ahora - desde
    } else {
        0
    }
}
#[inline]
fn clave_utxo(t: &H, v: u32) -> ClaveUtxo {
    (*t, v)
}
fn clave_filtro(h: &H) -> (u64, u64) {
    (
        u64::from_le_bytes(h[0..8].try_into().unwrap()),
        u64::from_le_bytes(h[8..16].try_into().unwrap()),
    )
}
fn hash_filtro(f: &[u8]) -> H {
    dsha(f)
}
fn siguiente_fh(hash: &H, previa: &H) -> H {
    let mut b = [0u8; 64];
    b[..32].copy_from_slice(hash);
    b[32..].copy_from_slice(previa);
    dsha(&b)
}

impl Cliente {
    pub fn nuevo(cfg: ConfigCliente, params: ParamsRed, genesis80: &[u8], scripts: Vec<Vec<u8>>) -> Self {
        let magic = cfg.magic;
        let desde0 = cfg.desde;
        let mut c = Cliente {
            cfg,
            alm: Almacen::por_defecto(params, genesis80),
            pares: BTreeMap::new(),
            salida: BTreeMap::new(),
            cerrar: Vec::new(),
            fase: Fase::Conectando,
            error: String::new(),
            registro: Vec::new(),
            scripts: Vec::new(),
            set_scripts: HashSet::new(),
            desde: 0,
            sig_cfh: 0,
            sig_cf: 0,
            rollback_a: -1,
            fh: Vec::new(),
            fhash: Vec::new(),
            utxos: BTreeMap::new(),
            efectos: BTreeMap::new(),
            filtros_pend: BTreeMap::new(),
            pendientes: Vec::new(),
            descargados: 0,
            lote_cfh: false,
            cfh_b0: 0,
            cfh_b1: 0,
            cfh_pares: Vec::new(),
            lote_cf: false,
            cf_b0: 0,
            cf_b1: 0,
            cf_n: 0,
            cf_driver: -1,
            blk_driver: -1,
            blk_en_vuelo: false,
            disp: Disputa::default(),
            difusiones: BTreeMap::new(),
            pausa_difusion: false,
            desfases: Vec::new(),
            lotes_cfh: 0,
            lotes_cfh_varios: 0,
        };
        let _ = magic;
        c.fijar_scripts(&scripts);
        c.reiniciar_escaneo(desde0);
        c
    }

    pub fn almacen(&self) -> &Almacen {
        &self.alm
    }
    pub fn almacen_mut(&mut self) -> &mut Almacen {
        &mut self.alm
    }

    // ---- conexiones ----
    pub fn par_nuevo(&mut self, id: i32, ahora_ms: u64, relay: bool) {
        let magic = self.cfg.magic;
        let p = self.pares.entry(id).or_insert_with(|| Par::nuevo(id, magic));
        p.t_alta = ahora_ms;
        p.relay = relay;
        let v = Version {
            version: VERSION_PROTOCOLO as i32,
            servicios: 0,
            tiempo: (ahora_ms / 1000) as i64,
            nonce: self.cfg.nonce,
            agente: self.cfg.agente.clone(),
            altura: self.alm.altura() as i32,
            relay,
        };
        self.enviar(id, "version", crear_version(&v));
    }
    pub fn par_cerrado(&mut self, id: i32, ahora_ms: u64) {
        if let Some(p) = self.pares.get_mut(&id) {
            p.muerto = true;
        } else {
            return;
        }
        self.reevaluar(id);
        self.avanzar(ahora_ms);
    }
    pub fn recibido(&mut self, id: i32, datos: &[u8], ahora_ms: u64) {
        if !self.pares.get(&id).map_or(false, |p| !p.muerto) {
            return;
        }
        let alim = self.pares.get_mut(&id).unwrap().fl.alimentar(datos);
        if let Err(e) = alim {
            self.banear(id, &format!("mensaje inválido: {}", e));
            self.avanzar(ahora_ms);
            return;
        }
        loop {
            if self.pares.get(&id).map_or(true, |p| p.muerto) {
                break;
            }
            let m = match self.pares.get_mut(&id).unwrap().fl.siguiente() {
                Some(m) => m,
                None => break,
            };
            if let Err(e) = self.tratar(id, &m, ahora_ms) {
                self.banear(id, &format!("mensaje inválido: {}", e));
                break;
            }
        }
        self.avanzar(ahora_ms);
    }
    pub fn tick(&mut self, ahora_ms: u64) {
        let ids: Vec<i32> = self.pares.keys().copied().collect();
        for id in ids {
            let (muerto, listo, esperando, t_alta, t_pend);
            {
                let p = self.pares.get_mut(&id).unwrap();
                if p.muerto {
                    continue;
                }
                p.pings = 0;
                muerto = p.muerto;
                listo = p.listo;
                esperando = p.esperando;
                t_alta = p.t_alta;
                t_pend = p.t_pend;
            }
            let _ = muerto;
            if !listo && trans(ahora_ms, t_alta) > self.cfg.timeout_saludo_ms {
                self.banear(id, "no completó el saludo");
            } else if esperando != 0 && trans(ahora_ms, t_pend) > self.cfg.timeout_ms {
                self.banear(id, "sin respuesta");
            }
        }
        self.avanzar(ahora_ms);
    }
    pub fn tomar_salida(&mut self, id: i32) -> Vec<u8> {
        self.salida.remove(&id).unwrap_or_default()
    }
    pub fn tomar_cierres(&mut self) -> Vec<i32> {
        std::mem::take(&mut self.cerrar)
    }

    // ---- control ----
    pub fn actualizar(&mut self, ahora_ms: u64) {
        if self.fase == Fase::Listo || self.fase == Fase::Conectando {
            self.fase = Fase::Conectando;
            self.avanzar(ahora_ms);
        }
    }
    pub fn reescanear(&mut self, scripts: Vec<Vec<u8>>, desde: u32, ahora_ms: u64) {
        self.abortar_lote_cf();
        self.fijar_scripts(&scripts);
        self.reiniciar_escaneo(desde);
        self.fase = Fase::Conectando;
        self.error.clear();
        let limpiar = !(E_CFH | E_CF | E_BLK | E_DCF | E_DBLK);
        for p in self.pares.values_mut() {
            p.esperando &= limpiar;
        }
        self.lote_cfh = false;
        self.blk_en_vuelo = false;
        self.cf_driver = -1;
        self.disp.activa = false;
        self.avanzar(ahora_ms);
    }

    // ---- difusión ----
    pub fn difundir(&mut self, raw: Vec<u8>, ahora_ms: u64) -> Result<H, String> {
        if raw.len() > 400000 {
            return Err("transacción demasiado grande".into());
        }
        let t = leer_tx(&raw)?;
        if t.coinbase {
            return Err("no se difunde una coinbase".into());
        }
        let k = t.txid;
        if !self.difusiones.contains_key(&k) {
            self.difusiones.insert(
                k,
                Difusion {
                    raw,
                    txid: t.txid,
                    entradas: t.entradas,
                    estado: EstadoDifusion::Pendiente,
                    altura: 0,
                    ofrecida: HashSet::new(),
                    servida: HashSet::new(),
                },
            );
        }
        self.ofrecer_difusiones(ahora_ms);
        Ok(t.txid)
    }
    pub fn pausar_difusion(&mut self, pausa: bool, ahora_ms: u64) {
        self.pausa_difusion = pausa;
        if !pausa {
            self.ofrecer_difusiones(ahora_ms);
        }
    }
    pub fn par_listo(&self, id: i32) -> bool {
        self.pares.get(&id).map_or(false, |p| p.listo && !p.muerto)
    }
    pub fn estado_difusion(&self, txid: &H) -> EstadoDifusion {
        self.difusiones
            .get(txid)
            .map_or(EstadoDifusion::Desconocida, |d| d.estado)
    }
    pub fn altura_difusion(&self, txid: &H) -> u32 {
        self.difusiones.get(txid).map_or(0, |d| d.altura)
    }

    // ---- resultado ----
    pub fn fase(&self) -> Fase {
        self.fase
    }
    pub fn error(&self) -> &str {
        &self.error
    }
    pub fn registro(&self) -> &[String] {
        &self.registro
    }
    pub fn utxos(&self) -> Vec<Utxo> {
        self.utxos.values().cloned().collect()
    }
    pub fn saldo(&self) -> u64 {
        self.utxos.values().map(|u| u.valor).sum()
    }
    pub fn altura_procesada(&self) -> u32 {
        if self.sig_cf == 0 {
            0
        } else {
            self.sig_cf - 1
        }
    }
    pub fn verificado(&self) -> bool {
        self.cfg.min_pares >= 2 && self.lotes_cfh > 0 && self.lotes_cfh_varios == self.lotes_cfh
    }
    pub fn bloques_descargados(&self) -> usize {
        self.descargados
    }
    pub fn pares_vivos(&self) -> usize {
        self.pares.values().filter(|p| !p.muerto).count()
    }
    pub fn pares_listos(&self) -> usize {
        self.listos().len()
    }

    // ---- internos ----
    fn fijar_scripts(&mut self, s: &[Vec<u8>]) {
        self.scripts.clear();
        self.set_scripts.clear();
        for x in s {
            if !x.is_empty() && self.set_scripts.insert(x.clone()) {
                self.scripts.push(x.clone());
            }
        }
    }
    fn reiniciar_escaneo(&mut self, desde: u32) {
        self.desde = desde;
        self.sig_cfh = desde;
        self.sig_cf = desde;
        self.rollback_a = -1;
        self.fh = vec![[0u8; 32]];
        self.fhash.clear();
        self.utxos.clear();
        self.efectos.clear();
        self.filtros_pend.clear();
        self.pendientes.clear();
        self.descargados = 0;
    }
    fn enviar(&mut self, id: i32, cmd: &str, pl: Vec<u8>) {
        if let Ok(b) = serializar(self.cfg.magic, cmd, &pl) {
            self.salida.entry(id).or_default().extend_from_slice(&b);
        }
    }
    fn log(&mut self, s: String) {
        self.registro.push(s);
        if self.registro.len() > 200 {
            self.registro.remove(0);
        }
    }
    fn banear(&mut self, id: i32, motivo: &str) {
        {
            let p = match self.pares.get_mut(&id) {
                Some(p) if !p.muerto => p,
                _ => return,
            };
            p.muerto = true;
        }
        self.cerrar.push(id);
        self.log(format!("par {} expulsado: {}", id, motivo));
        self.reevaluar(id);
    }
    fn abortar_lote_cf(&mut self) {
        if !self.lote_cf {
            return;
        }
        self.lote_cf = false;
        let (b0, b1, cfn, drv) = (self.cf_b0, self.cf_b1, self.cf_n, self.cf_driver);
        self.pendientes.retain(|&h| !(h >= b0 && h <= b1));
        let claves: Vec<u32> = self
            .filtros_pend
            .range(b0..=b1)
            .map(|(k, _)| *k)
            .collect();
        for k in claves {
            self.filtros_pend.remove(&k);
        }
        if let Some(d) = self.pares.get_mut(&drv) {
            if !d.muerto {
                d.cf_descartar += b1 - (b0 + cfn) + 1;
                d.esperando &= !E_CF;
            }
        }
    }
    fn reevaluar(&mut self, id: i32) {
        if self.lote_cfh && self.cfh_pares.contains(&id) {
            self.lote_cfh = false;
            let ps = self.cfh_pares.clone();
            for j in ps {
                if let Some(p) = self.pares.get_mut(&j) {
                    p.esperando &= !E_CFH;
                }
            }
        }
        if self.lote_cf && self.cf_driver == id {
            self.abortar_lote_cf();
        }
        if self.blk_en_vuelo && self.blk_driver == id {
            self.blk_en_vuelo = false;
        }
        if self.disp.activa {
            let es = id == self.disp.proveedor_bloque || self.disp.pares.contains(&id);
            if es {
                self.disp.activa = false;
                self.lote_cfh = false;
                let m = !(E_DCF | E_DBLK);
                for p in self.pares.values_mut() {
                    p.esperando &= m;
                }
            }
        }
    }
    fn listos(&self) -> Vec<i32> {
        self.pares
            .values()
            .filter(|p| p.listo && !p.muerto)
            .map(|p| p.id)
            .collect()
    }
    fn marcar(&mut self, id: i32, e: i32, ahora_ms: u64) {
        if let Some(p) = self.pares.get_mut(&id) {
            p.esperando |= e;
            p.t_pend = ahora_ms;
        }
    }
    fn inesperado(&mut self, id: i32, que: &str) {
        let pasa = {
            let p = self.pares.get_mut(&id).unwrap();
            p.inesperados += 1;
            p.inesperados > 20
        };
        if pasa {
            self.banear(id, &format!("demasiados mensajes no pedidos ({})", que));
        }
    }

    // ---- mensajes ----
    fn tratar(&mut self, id: i32, m: &Mensaje, ahora_ms: u64) -> Result<(), String> {
        let cmd = m.cmd.as_str();
        if cmd == "version" {
            if self.pares.get(&id).unwrap().v_rx {
                self.banear(id, "version repetida");
                return Ok(());
            }
            let v = leer_version(&m.payload)?;
            self.desfases
                .push(v.tiempo - (ahora_ms / 1000) as i64);
            let nonce = v.nonce;
            let solo = self.cfg.solo_difusion;
            let version = v.version;
            let motivo = par_inservible(&v);
            {
                let p = self.pares.get_mut(&id).unwrap();
                p.v = v;
                p.v_rx = true;
            }
            if nonce == self.cfg.nonce && self.cfg.nonce != 0 {
                self.banear(id, "conexión con nosotros mismos");
                return Ok(());
            }
            if solo {
                if version < 70001 {
                    self.banear(id, "versión de protocolo antigua");
                    return Ok(());
                }
            } else if let Some(mtv) = motivo {
                self.banear(id, mtv);
                return Ok(());
            }
            self.enviar(id, "verack", vec![]);
            if self.pares.get(&id).unwrap().ack_rx {
                self.pares.get_mut(&id).unwrap().listo = true;
            }
            return Ok(());
        }
        if cmd == "verack" {
            let p = self.pares.get_mut(&id).unwrap();
            if !p.v_rx || p.ack_rx {
                self.banear(id, "verack fuera de orden");
                return Ok(());
            }
            p.ack_rx = true;
            p.listo = true;
            return Ok(());
        }
        if !self.pares.get(&id).unwrap().listo {
            const NEGOCIACION: [&str; 9] = [
                "wtxidrelay",
                "sendaddrv2",
                "sendtxrcncl",
                "sendheaders",
                "sendcmpct",
                "feefilter",
                "addr",
                "addrv2",
                "getaddr",
            ];
            if !self.pares.get(&id).unwrap().v_rx {
                self.banear(id, "mensaje antes de su version");
                return Ok(());
            }
            if cmd == "ping" {
                let pasa = {
                    let p = self.pares.get_mut(&id).unwrap();
                    p.pings += 1;
                    p.pings > 100
                };
                if pasa {
                    self.banear(id, "demasiados ping");
                    return Ok(());
                }
                let n = leer_nonce(&m.payload)?;
                self.enviar(id, "pong", crear_nonce(n));
                return Ok(());
            }
            if NEGOCIACION.contains(&cmd) {
                return Ok(());
            }
            self.banear(id, "mensaje antes de terminar el saludo");
            return Ok(());
        }
        if cmd == "ping" {
            let pasa = {
                let p = self.pares.get_mut(&id).unwrap();
                p.pings += 1;
                p.pings > 100
            };
            if pasa {
                self.banear(id, "demasiados ping");
                return Ok(());
            }
            let n = leer_nonce(&m.payload)?;
            self.enviar(id, "pong", crear_nonce(n));
            return Ok(());
        }
        match cmd {
            "headers" => self.en_headers(id, m, ahora_ms),
            "cfheaders" => self.en_cfheaders(id, m, ahora_ms),
            "cfilter" => self.en_cfilter(id, m, ahora_ms),
            "block" => self.en_bloque(id, m, ahora_ms),
            "getdata" => self.en_getdata(id, m),
            "inv" => self.en_inv(id, m),
            _ => Ok(()),
        }
    }

    // ---- difusión ----
    fn ofrecer_difusiones(&mut self, _ahora_ms: u64) {
        if self.pausa_difusion {
            return;
        }
        let mut envios: Vec<(i32, Vec<u8>)> = Vec::new();
        for d in self.difusiones.values_mut() {
            if d.estado != EstadoDifusion::Pendiente && d.estado != EstadoDifusion::Enviada {
                continue;
            }
            let mut vivas = d
                .ofrecida
                .iter()
                .filter(|id| self.pares.get(id).map_or(false, |p| !p.muerto))
                .count();
            for (pid, p) in self.pares.iter() {
                if vivas >= 8 {
                    break;
                }
                if !p.listo || p.muerto || p.relay || d.ofrecida.contains(pid) {
                    continue;
                }
                if let Ok(inv) = crear_inv(&[Inv {
                    tipo: INV_TX,
                    hash: d.txid,
                }]) {
                    envios.push((*pid, inv));
                }
                d.ofrecida.insert(*pid);
                vivas += 1;
            }
        }
        for (id, inv) in envios {
            self.enviar(id, "inv", inv);
        }
    }
    fn en_getdata(&mut self, id: i32, m: &Mensaje) -> Result<(), String> {
        let invs = leer_inv(&m.payload)?;
        for iv in invs {
            if (iv.tipo & !INV_FLAG_TESTIGO) != INV_TX || (iv.tipo & INV_FLAG_TESTIGO) == 0 {
                continue;
            }
            let (raw, ofrecida_tiene, era_pendiente) = match self.difusiones.get(&iv.hash) {
                Some(d) => (
                    d.raw.clone(),
                    d.ofrecida.contains(&id),
                    d.estado == EstadoDifusion::Pendiente,
                ),
                None => continue,
            };
            if !ofrecida_tiene {
                continue;
            }
            self.enviar(id, "tx", raw);
            if let Some(d) = self.difusiones.get_mut(&iv.hash) {
                d.servida.insert(id);
                if era_pendiente {
                    d.estado = EstadoDifusion::Enviada;
                }
            }
        }
        Ok(())
    }
    fn en_inv(&mut self, id: i32, m: &Mensaje) -> Result<(), String> {
        let v = leer_inv(&m.payload)?;
        if !self.pares.get(&id).unwrap().relay {
            return Ok(());
        }
        for iv in v {
            if (iv.tipo & !INV_FLAG_TESTIGO) != INV_TX {
                continue;
            }
            if let Some(d) = self.difusiones.get_mut(&iv.hash) {
                if d.ofrecida.contains(&id) {
                    continue;
                }
                if d.estado == EstadoDifusion::Pendiente || d.estado == EstadoDifusion::Enviada {
                    d.estado = EstadoDifusion::Propagada;
                }
            }
        }
        Ok(())
    }

    // ---- cabeceras ----
    fn hora_ajustada(&self, ahora_ms: u64) -> u32 {
        let mut desfase = 0i64;
        if !self.desfases.is_empty() {
            let mut d = self.desfases.clone();
            d.sort_unstable();
            desfase = d[d.len() / 2].clamp(-4200, 4200);
        }
        let t = (ahora_ms / 1000) as i64 + desfase;
        if t < 0 {
            0
        } else if t > 0xFFFF_FFFF {
            0xFFFF_FFFF
        } else {
            t as u32
        }
    }
    fn pedir_headers(&mut self, id: i32, ahora_ms: u64) {
        let cero = [0u8; 32];
        let loc = self.alm.localizador();
        if let Ok(pl) = crear_getheaders(&loc, &cero) {
            self.enviar(id, "getheaders", pl);
        }
        self.marcar(id, E_HEADERS, ahora_ms);
        if let Some(p) = self.pares.get_mut(&id) {
            p.hdr_fin = false;
        }
    }
    fn en_headers(&mut self, id: i32, m: &Mensaje, ahora_ms: u64) -> Result<(), String> {
        if self.pares.get(&id).unwrap().esperando & E_HEADERS == 0 {
            self.inesperado(id, "headers");
            return Ok(());
        }
        self.pares.get_mut(&id).unwrap().esperando &= !E_HEADERS;
        let hs = leer_headers(&m.payload)?;
        let ahora = self.hora_ajustada(ahora_ms);
        let mut progreso = false;
        for h in &hs {
            let r = self.alm.anadir(h, ahora);
            match r.estado {
                Estado::Extiende | Estado::Rama => progreso = true,
                Estado::Reorg => {
                    progreso = true;
                    if self.rollback_a < 0 || (r.fork as i64) < self.rollback_a {
                        self.rollback_a = r.fork as i64;
                    }
                    self.log(format!(
                        "reorganización: bifurcación en {}, {} bloques deshechos",
                        r.fork, r.deshechos
                    ));
                }
                Estado::Duplicada => {}
                Estado::Huerfana => {
                    self.banear(id, "cabeceras que no enlazan");
                    return Ok(());
                }
                Estado::MuyProfunda => {
                    self.banear(id, "bifurcación demasiado profunda");
                    return Ok(());
                }
                Estado::Rechazada => {
                    self.banear(id, "cabecera inválida");
                    return Ok(());
                }
            }
        }
        if hs.len() >= MAX_CABECERAS as usize {
            if !progreso {
                self.banear(id, "repite cabeceras ya conocidas");
                return Ok(());
            }
            self.pedir_headers(id, ahora_ms);
        } else {
            self.pares.get_mut(&id).unwrap().hdr_fin = true;
        }
        Ok(())
    }

    fn deshacer(&mut self, fork: u32) {
        while let Some((&k, _)) = self.efectos.iter().next_back() {
            if k <= fork {
                break;
            }
            let e = self.efectos.remove(&k).unwrap();
            for u in &e.anadidos {
                self.utxos.remove(&clave_utxo(&u.txid, u.vout));
            }
            for u in &e.gastados {
                self.utxos.insert(clave_utxo(&u.txid, u.vout), u.clone());
            }
        }
        for d in self.difusiones.values_mut() {
            if (d.estado == EstadoDifusion::Confirmada || d.estado == EstadoDifusion::Reemplazada)
                && d.altura > fork
            {
                d.estado = if d.servida.is_empty() {
                    EstadoDifusion::Pendiente
                } else {
                    EstadoDifusion::Enviada
                };
                d.altura = 0;
            }
        }
        let nuevo_fh = if fork + 1 >= self.desde {
            (fork + 1 - self.desde) as usize
        } else {
            0
        };
        if self.fh.len() > nuevo_fh + 1 {
            self.fh.truncate(nuevo_fh + 1);
        }
        if self.fhash.len() > nuevo_fh {
            self.fhash.truncate(nuevo_fh);
        }
        let claves: Vec<u32> = self
            .filtros_pend
            .range((fork + 1)..)
            .map(|(k, _)| *k)
            .collect();
        for k in claves {
            self.filtros_pend.remove(&k);
        }
        self.pendientes.retain(|&h| h <= fork);
        if self.sig_cfh > fork + 1 {
            self.sig_cfh = (fork + 1).max(self.desde);
        }
        if self.sig_cf > fork + 1 {
            self.sig_cf = (fork + 1).max(self.desde);
        }
        self.abortar_lote_cf();
        self.lote_cfh = false;
        self.blk_en_vuelo = false;
        self.disp.activa = false;
        let m = !(E_CFH | E_CF | E_BLK | E_DCF | E_DBLK);
        for p in self.pares.values_mut() {
            p.esperando &= m;
        }
    }

    // ---- cabeceras de filtro ----
    fn en_cfheaders(&mut self, id: i32, m: &Mensaje, _ahora_ms: u64) -> Result<(), String> {
        if self.pares.get(&id).unwrap().esperando & E_CFH == 0 || !self.lote_cfh {
            self.inesperado(id, "cfheaders");
            return Ok(());
        }
        self.pares.get_mut(&id).unwrap().esperando &= !E_CFH;
        let c = leer_cfheaders(&m.payload)?;
        let esperado_parar = self.alm.hash_en(self.cfh_b1);
        if c.tipo != 0
            || c.parar != esperado_parar
            || c.hashes.len() != (self.cfh_b1 - self.cfh_b0 + 1) as usize
        {
            self.banear(id, "cfheaders que no corresponde a lo pedido");
            return Ok(());
        }
        if self.cfh_b0 > self.desde && c.previa != self.fh[(self.cfh_b0 - self.desde) as usize] {
            self.banear(id, "cfheaders no encadena con lo anterior");
            return Ok(());
        }
        if self.cfh_b0 == 0 && c.previa != [0u8; 32] {
            self.banear(id, "la cabecera previa al génesis no es cero");
            return Ok(());
        }
        {
            let p = self.pares.get_mut(&id).unwrap();
            p.cfh = c;
            p.cfh_ok = true;
        }
        self.evaluar_lote_cfh();
        Ok(())
    }

    fn evaluar_lote_cfh(&mut self) {
        let ids = self.cfh_pares.clone();
        for id in &ids {
            if !self.pares.get(id).map_or(false, |p| p.cfh_ok) {
                return;
            }
        }
        // Clonar las cfheaders de cada par (una vez por lote de 2000).
        let cfhs: Vec<CfHeaders> = ids
            .iter()
            .map(|id| self.pares.get(id).unwrap().cfh.clone())
            .collect();
        let n = cfhs[0].hashes.len();
        let mut ancla_igual = true;
        for k in 1..cfhs.len() {
            if cfhs[k].previa != cfhs[0].previa {
                ancla_igual = false;
            }
        }
        let mut primera: i64 = -1;
        for i in 0..n {
            if primera >= 0 {
                break;
            }
            for k in 1..cfhs.len() {
                if cfhs[k].hashes[i] != cfhs[0].hashes[i] {
                    primera = i as i64;
                    break;
                }
            }
        }
        if !ancla_igual {
            for id in &ids {
                self.banear(*id, "cabecera de filtro de partida distinta");
            }
            self.lote_cfh = false;
            return;
        }
        if primera >= 0 {
            self.abrir_disputa(self.cfh_b0 + primera as u32, &ids, &cfhs);
            return;
        }
        // Todos de acuerdo: se fijan.
        if self.cfh_b0 == self.desde {
            self.fh[0] = cfhs[0].previa;
        }
        for i in 0..n {
            self.fhash.push(cfhs[0].hashes[i]);
            let prev = *self.fh.last().unwrap();
            self.fh.push(siguiente_fh(&cfhs[0].hashes[i], &prev));
        }
        self.lotes_cfh += 1;
        if cfhs.len() >= 2 {
            self.lotes_cfh_varios += 1;
        }
        self.sig_cfh = self.cfh_b1 + 1;
        self.lote_cfh = false;
        for id in &ids {
            if let Some(p) = self.pares.get_mut(id) {
                p.cfh_ok = false;
                p.cfh = CfHeaders::default();
            }
        }
    }

    fn fallar(&mut self, motivo: &str) {
        self.error = motivo.to_string();
        self.fase = Fase::Error;
        self.log(format!("ERROR: {}", motivo));
    }

    // ---- disputa ----
    fn abrir_disputa(&mut self, h: u32, ids: &[i32], cfhs: &[CfHeaders]) {
        self.disp = Disputa::default();
        self.disp.activa = true;
        self.disp.h = h;
        self.log(format!("disputa de filtros en la altura {}", h));
        let ahora = self.pares.get(&ids[0]).map_or(0, |p| p.t_pend);
        let bh = self.alm.hash_en(h);
        for (idx, id) in ids.iter().enumerate() {
            self.disp.pares.push(*id);
            self.disp
                .declarado
                .insert(*id, cfhs[idx].hashes[(h - self.cfh_b0) as usize]);
            let q = PideFiltros {
                tipo: 0,
                inicio: h,
                parar: bh,
            };
            self.enviar(*id, "getcfilters", crear_getcf(&q));
            self.marcar(*id, E_DCF, ahora);
        }
        self.disp.proveedor_bloque = ids[0];
        if let Ok(inv) = crear_inv(&[Inv {
            tipo: INV_BLOQUE | INV_FLAG_TESTIGO,
            hash: bh,
        }]) {
            self.enviar(ids[0], "getdata", inv);
        }
        self.marcar(ids[0], E_DBLK, ahora);
    }
    fn resolver_disputa(&mut self) {
        if !self.disp.bloque_ok || self.disp.filtros.len() != self.disp.pares.len() {
            return;
        }
        let bloque = self.disp.bloque.clone();
        let spks = match lector::scripts_de_salida(&bloque) {
            Ok(s) => s,
            Err(_) => Vec::new(),
        };
        let bh = self.alm.hash_en(self.disp.h);
        let (k0, k1) = clave_filtro(&bh);
        let mut buenos = Vec::new();
        let mut malos = Vec::new();
        let pares = self.disp.pares.clone();
        for id in &pares {
            let f = self.disp.filtros.get(id).unwrap().clone();
            let declarado = self.disp.declarado.get(id).copied().unwrap_or([0u8; 32]);
            let mut bien = hash_filtro(&f) == declarado;
            if bien {
                match gcs::decodificar(&f, k0, k1) {
                    Ok(cj) => {
                        for s in &spks {
                            if !cj.tiene(s) {
                                bien = false;
                                break;
                            }
                        }
                    }
                    Err(_) => bien = false,
                }
            }
            if bien {
                buenos.push(*id);
            } else {
                malos.push(*id);
            }
        }
        self.disp.activa = false;
        self.lote_cfh = false;
        {
            let m = !(E_CFH | E_DCF | E_DBLK);
            for p in self.pares.values_mut() {
                p.esperando &= m;
                p.cfh_ok = false;
            }
        }
        if buenos.is_empty() || malos.is_empty() {
            self.log(
                if buenos.is_empty() {
                    "disputa de filtros: ninguno es coherente con el bloque"
                } else {
                    "disputa de filtros: los dos son coherentes, no se puede decidir"
                }
                .to_string(),
            );
            for id in &pares {
                self.banear(*id, "filtros en disputa sin resolver");
            }
            return;
        }
        for id in &malos {
            self.banear(*id, "filtro que omite salidas del bloque");
        }
    }

    fn paso_cfheaders(&mut self, ahora_ms: u64) {
        let t = self.alm.altura();
        if self.sig_cfh > t {
            self.fase = Fase::Filtros;
            return;
        }
        let l = self.listos();
        if (l.len() as u32) < self.cfg.min_pares {
            self.fase = Fase::Conectando;
            return;
        }
        if self.lote_cfh || self.disp.activa {
            return;
        }
        self.cfh_b0 = self.sig_cfh;
        self.cfh_b1 = t.min(self.cfh_b0 + 1999);
        let cuantos = (if self.cfg.min_pares != 0 {
            self.cfg.min_pares as usize
        } else {
            1
        })
        .min(l.len());
        self.cfh_pares = l[..cuantos].to_vec();
        let q = PideFiltros {
            tipo: 0,
            inicio: self.cfh_b0,
            parar: self.alm.hash_en(self.cfh_b1),
        };
        let ids = self.cfh_pares.clone();
        for id in ids {
            if let Some(p) = self.pares.get_mut(&id) {
                p.cfh_ok = false;
            }
            self.enviar(id, "getcfheaders", crear_getcf(&q));
            self.marcar(id, E_CFH, ahora_ms);
        }
        self.lote_cfh = true;
    }

    // ---- filtros ----
    fn paso_filtros(&mut self, ahora_ms: u64) {
        if self.sig_cf >= self.sig_cfh {
            self.fase = Fase::Bloques;
            return;
        }
        let l = self.listos();
        if l.is_empty() {
            self.fase = Fase::Conectando;
            return;
        }
        if self.lote_cf {
            return;
        }
        let drv = l[0];
        self.cf_b0 = self.sig_cf;
        self.cf_b1 = (self.sig_cfh - 1).min(self.cf_b0 + self.cfg.lote_filtros - 1);
        self.cf_n = 0;
        self.cf_driver = drv;
        let q = PideFiltros {
            tipo: 0,
            inicio: self.cf_b0,
            parar: self.alm.hash_en(self.cf_b1),
        };
        self.enviar(drv, "getcfilters", crear_getcf(&q));
        self.marcar(drv, E_CF, ahora_ms);
        self.lote_cf = true;
    }
    fn en_cfilter(&mut self, id: i32, m: &Mensaje, ahora_ms: u64) -> Result<(), String> {
        let c = leer_cfilter(&m.payload)?;
        let esperando = self.pares.get(&id).unwrap().esperando;
        if self.disp.activa && (esperando & E_DCF) != 0 {
            if c.tipo != 0 || c.bloque != self.alm.hash_en(self.disp.h) {
                self.banear(id, "cfilter que no corresponde a lo pedido");
                return Ok(());
            }
            self.pares.get_mut(&id).unwrap().esperando &= !E_DCF;
            self.disp.filtros.insert(id, c.filtro);
            self.resolver_disputa();
            return Ok(());
        }
        let cf_descartar = self.pares.get(&id).unwrap().cf_descartar;
        if cf_descartar > 0
            && ((esperando & E_CF) == 0
                || !self.lote_cf
                || self.cf_driver != id
                || c.bloque != self.alm.hash_en(self.cf_b0 + self.cf_n))
        {
            self.pares.get_mut(&id).unwrap().cf_descartar -= 1;
            return Ok(());
        }
        if (esperando & E_CF) == 0 || !self.lote_cf || self.cf_driver != id {
            self.inesperado(id, "cfilter");
            return Ok(());
        }
        let h = self.cf_b0 + self.cf_n;
        if c.tipo != 0 || c.bloque != self.alm.hash_en(h) {
            self.banear(id, "cfilter fuera de orden");
            return Ok(());
        }
        if hash_filtro(&c.filtro) != self.fhash[(h - self.desde) as usize] {
            self.banear(id, "filtro que no da el hash acordado");
            return Ok(());
        }
        self.pares.get_mut(&id).unwrap().t_pend = ahora_ms;
        let (k0, k1) = clave_filtro(&c.bloque);
        let coincide = match gcs::decodificar(&c.filtro, k0, k1) {
            Ok(cj) => self.scripts.iter().any(|s| cj.tiene(s)),
            Err(_) => {
                self.banear(id, "filtro mal formado");
                return Ok(());
            }
        };
        if coincide && !self.pendientes.contains(&h) {
            self.pendientes.push(h);
            self.filtros_pend.insert(h, c.filtro);
        }
        self.cf_n += 1;
        if h == self.cf_b1 {
            self.sig_cf = self.cf_b1 + 1;
            self.lote_cf = false;
            self.pares.get_mut(&id).unwrap().esperando &= !E_CF;
        }
        Ok(())
    }

    // ---- bloques ----
    fn paso_bloques(&mut self, ahora_ms: u64) {
        if self.sig_cf < self.sig_cfh {
            self.fase = Fase::Filtros;
            return;
        }
        if self.pendientes.is_empty() {
            self.fase = Fase::Listo;
            return;
        }
        if self.blk_en_vuelo {
            return;
        }
        let l = self.listos();
        if l.is_empty() {
            self.fase = Fase::Conectando;
            return;
        }
        let drv = l[0];
        let h = self.pendientes[0];
        if let Ok(inv) = crear_inv(&[Inv {
            tipo: INV_BLOQUE | INV_FLAG_TESTIGO,
            hash: self.alm.hash_en(h),
        }]) {
            self.enviar(drv, "getdata", inv);
        }
        self.marcar(drv, E_BLK, ahora_ms);
        self.blk_driver = drv;
        self.blk_en_vuelo = true;
    }
    fn en_bloque(&mut self, id: i32, m: &Mensaje, _ahora_ms: u64) -> Result<(), String> {
        let esperando = self.pares.get(&id).unwrap().esperando;
        let de_disputa = self.disp.activa && (esperando & E_DBLK) != 0;
        let normal = self.blk_en_vuelo && (esperando & E_BLK) != 0 && self.blk_driver == id;
        if !de_disputa && !normal {
            self.inesperado(id, "block");
            return Ok(());
        }
        let h = if de_disputa {
            self.disp.h
        } else {
            self.pendientes[0]
        };
        if m.payload.len() < 80 {
            self.banear(id, "bloque corto");
            return Ok(());
        }
        let recibido = cabecera::hash_cabecera(&m.payload);
        if recibido != self.alm.hash_en(h) {
            self.banear(id, "bloque que no es el pedido");
            return Ok(());
        }
        let txs = match leer_bloque(&m.payload) {
            Ok(t) => t,
            Err(e) => {
                self.banear(id, &format!("bloque mal formado: {}", e));
                return Ok(());
            }
        };
        if !super::tx::merkle_valido(&m.payload, &txs) {
            self.banear(id, "raíz de Merkle del bloque no coincide");
            return Ok(());
        }
        if de_disputa {
            self.pares.get_mut(&id).unwrap().esperando &= !E_DBLK;
            self.disp.bloque = m.payload.clone();
            self.disp.bloque_ok = true;
            self.resolver_disputa();
            return Ok(());
        }
        self.pares.get_mut(&id).unwrap().esperando &= !E_BLK;
        self.blk_en_vuelo = false;
        // El filtro tiene que contener todas las salidas del bloque.
        {
            let f = match self.filtros_pend.get(&h) {
                Some(f) => f.clone(),
                None => {
                    self.fallar(&format!("falta el filtro del bloque {}", h));
                    return Ok(());
                }
            };
            let (k0, k1) = clave_filtro(&self.alm.hash_en(h));
            match gcs::decodificar(&f, k0, k1) {
                Ok(cj) => {
                    let spks = lector::scripts_de_salida(&m.payload).unwrap_or_default();
                    for s in &spks {
                        if !cj.tiene(s) {
                            self.fallar(&format!(
                                "el filtro acordado no contiene todas las salidas del bloque {}",
                                h
                            ));
                            return Ok(());
                        }
                    }
                }
                Err(_) => {
                    self.fallar(&format!("filtro acordado ilegible en el bloque {}", h));
                    return Ok(());
                }
            }
        }
        self.aplicar(h, &txs);
        self.descargados += 1;
        self.filtros_pend.remove(&h);
        if !self.pendientes.is_empty() {
            self.pendientes.remove(0);
        }
        Ok(())
    }
    fn aplicar(&mut self, h: u32, txs: &[super::tx::TxBloque]) {
        let mut e = Efecto {
            anadidos: Vec::new(),
            gastados: Vec::new(),
        };
        for tx in txs {
            if let Some(d) = self.difusiones.get_mut(&tx.txid) {
                d.estado = EstadoDifusion::Confirmada;
                d.altura = h;
            }
            for d in self.difusiones.values_mut() {
                if d.estado == EstadoDifusion::Confirmada
                    || d.estado == EstadoDifusion::Reemplazada
                    || d.txid == tx.txid
                {
                    continue;
                }
                let mut reemplaza = false;
                for i1 in &d.entradas {
                    for i2 in &tx.entradas {
                        if i1.txid == i2.txid && i1.vout == i2.vout {
                            reemplaza = true;
                        }
                    }
                }
                if reemplaza {
                    d.estado = EstadoDifusion::Reemplazada;
                    d.altura = h;
                }
            }
            for inp in &tx.entradas {
                let k = clave_utxo(&inp.txid, inp.vout);
                if let Some(u) = self.utxos.remove(&k) {
                    if let Some(pos) = e
                        .anadidos
                        .iter()
                        .position(|a| a.txid == u.txid && a.vout == u.vout)
                    {
                        e.anadidos.remove(pos);
                    } else {
                        e.gastados.push(u);
                    }
                }
            }
            for (k, out) in tx.salidas.iter().enumerate() {
                if !self.set_scripts.contains(&out.spk) {
                    continue;
                }
                let u = Utxo {
                    txid: tx.txid,
                    vout: k as u32,
                    valor: out.valor,
                    spk: out.spk.clone(),
                    altura: h,
                    coinbase: tx.coinbase,
                };
                self.utxos.insert(clave_utxo(&u.txid, u.vout), u.clone());
                e.anadidos.push(u);
            }
        }
        self.efectos.insert(h, e);
    }

    // ---- bucle principal ----
    fn avanzar(&mut self, ahora_ms: u64) {
        if self.cfg.solo_difusion {
            self.ofrecer_difusiones(ahora_ms);
            return;
        }
        let mut vueltas = 0;
        while vueltas < 20 && self.fase != Fase::Error {
            vueltas += 1;
            let antes = self.fase;
            match self.fase {
                Fase::Conectando => {
                    if self.listos().len() as u32 >= self.cfg.min_pares.max(1) {
                        let ids: Vec<i32> = self
                            .pares
                            .values()
                            .filter(|p| p.listo && !p.muerto && (p.esperando & E_HEADERS) == 0)
                            .map(|p| p.id)
                            .collect();
                        for id in ids {
                            self.pedir_headers(id, ahora_ms);
                        }
                        self.fase = Fase::Cabeceras;
                    }
                }
                Fase::Cabeceras => {
                    let mut vivos = 0u32;
                    let mut todos = true;
                    for p in self.pares.values() {
                        if p.listo && !p.muerto {
                            vivos += 1;
                            if !p.hdr_fin {
                                todos = false;
                            }
                        }
                    }
                    if vivos < self.cfg.min_pares.max(1) {
                        self.fase = Fase::Conectando;
                    } else {
                        let ids: Vec<i32> = self
                            .pares
                            .values()
                            .filter(|p| {
                                p.listo && !p.muerto && !p.hdr_fin && (p.esperando & E_HEADERS) == 0
                            })
                            .map(|p| p.id)
                            .collect();
                        for id in ids {
                            self.pedir_headers(id, ahora_ms);
                        }
                        if todos {
                            if self.rollback_a >= 0 {
                                self.deshacer(self.rollback_a as u32);
                                self.rollback_a = -1;
                            }
                            self.fase = Fase::FiltrosCab;
                        }
                    }
                }
                Fase::FiltrosCab => self.paso_cfheaders(ahora_ms),
                Fase::Filtros => self.paso_filtros(ahora_ms),
                Fase::Bloques => self.paso_bloques(ahora_ms),
                Fase::Listo | Fase::Error => {}
            }
            if self.fase == antes {
                break;
            }
        }
        if self.fase != Fase::Error {
            self.ofrecer_difusiones(ahora_ms);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::btc::cadena::red_principal;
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
    fn bloque1_hdr() -> [u8; 80] {
        let v = hx(concat!(
            "010000006fe28c0ab6f1b372c1a6a246ae63f74f931e8365e15a089c68d61900",
            "00000000982051fd1e4ba744bbbe680e1fee14677ba1a3c3540bf7b1cdb606e8",
            "57233e0e61bc6649ffff001d01e36299"
        ));
        let mut h = [0u8; 80];
        h.copy_from_slice(&v);
        h
    }

    fn version_peer() -> Vec<u8> {
        let v = Version {
            version: 70016,
            servicios: NODE_NETWORK | NODE_WITNESS | NODE_COMPACT_FILTERS,
            tiempo: 1_700_000_000,
            nonce: 0xdead_beef,
            agente: "/peer/".into(),
            altura: 1,
            relay: false,
        };
        crear_version(&v)
    }

    #[test]
    fn handshake_y_cabeceras() {
        let mut cfg = ConfigCliente::default();
        cfg.min_pares = 1; // un solo par para la prueba
        let mut c = Cliente::nuevo(cfg, red_principal(), &genesis(), vec![]);
        let ahora: u64 = 1_700_000_000_000; // epoch ms realista
        c.par_nuevo(1, ahora, false);
        // El cliente ha mandado su version.
        let sal = c.tomar_salida(1);
        assert!(!sal.is_empty());
        let mut f = Flujo::new(MAGIC_PRINCIPAL);
        f.alimentar(&sal).unwrap();
        assert_eq!(f.siguiente().unwrap().cmd, "version");

        // El par responde version + verack.
        let mut flujo_al_cliente = Vec::new();
        flujo_al_cliente.extend_from_slice(&serializar(MAGIC_PRINCIPAL, "version", &version_peer()).unwrap());
        flujo_al_cliente.extend_from_slice(&serializar(MAGIC_PRINCIPAL, "verack", &[]).unwrap());
        c.recibido(1, &flujo_al_cliente, ahora + 100);
        assert!(c.par_listo(1));

        // El cliente, ya listo, pide cabeceras (getheaders en la salida).
        let sal2 = c.tomar_salida(1);
        let mut g = Flujo::new(MAGIC_PRINCIPAL);
        g.alimentar(&sal2).unwrap();
        let mut vio_getheaders = false;
        while let Some(m) = g.siguiente() {
            if m.cmd == "getheaders" {
                vio_getheaders = true;
            }
        }
        assert!(vio_getheaders);

        // El par envía el bloque 1 en un mensaje headers.
        let hdrs = crear_headers(&[bloque1_hdr()]);
        c.recibido(1, &serializar(MAGIC_PRINCIPAL, "headers", &hdrs).unwrap(), ahora + 200);
        assert_eq!(c.almacen().altura(), 1);
    }

    #[test]
    fn difundir_ofrece_inv() {
        // Transacción mínima no coinbase (1 entrada con prevout no nulo, 1 salida).
        let tx = hx(concat!(
            "01000000", // versión
            "01",       // 1 entrada
            "0101010101010101010101010101010101010101010101010101010101010101", // prevout txid (no nulo)
            "00000000", // vout 0
            "00",       // scriptSig vacío
            "ffffffff", // secuencia
            "01",       // 1 salida
            "0100000000000000", // valor 1
            "0151",     // script len 1 = OP_TRUE
            "00000000"  // locktime
        ));
        let mut cfg = ConfigCliente::default();
        cfg.min_pares = 1;
        let mut c = Cliente::nuevo(cfg, red_principal(), &genesis(), vec![]);
        c.par_nuevo(1, 1000, false);
        let _ = c.tomar_salida(1);
        let mut flujo = Vec::new();
        flujo.extend_from_slice(&serializar(MAGIC_PRINCIPAL, "version", &version_peer()).unwrap());
        flujo.extend_from_slice(&serializar(MAGIC_PRINCIPAL, "verack", &[]).unwrap());
        c.recibido(1, &flujo, 1100);
        let _ = c.tomar_salida(1);

        let txid = c.difundir(tx, 1200).unwrap();
        assert_eq!(c.estado_difusion(&txid), EstadoDifusion::Pendiente);
        // Se ofreció por inv al par (no relay).
        let sal = c.tomar_salida(1);
        let mut g = Flujo::new(MAGIC_PRINCIPAL);
        g.alimentar(&sal).unwrap();
        let mut vio_inv = false;
        while let Some(m) = g.siguiente() {
            if m.cmd == "inv" {
                vio_inv = true;
            }
        }
        assert!(vio_inv);
    }
}
