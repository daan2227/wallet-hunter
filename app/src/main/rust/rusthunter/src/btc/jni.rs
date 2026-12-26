//! Puente JNI del cliente ligero (ligero_jni.cpp → com.hunter.btc.LightNative).
//! Sólo mueve bytes entre Kotlin y la máquina de estados (btc::sincro); los
//! sockets, los hilos y el fichero de cabeceras están en Kotlin. Un Mutex por
//! cliente, porque Kotlin llama desde un hilo por conexión.

use std::sync::Mutex;

use jni::objects::{JByteArray, JObject, JString};
use jni::sys::{jboolean, jint, jintArray, jlong, jstring};
use jni::JNIEnv;

use super::cadena::{red_principal, ParamsRed};
use super::sincro::{Cliente, ConfigCliente, EstadoDifusion, Fase};

const GENESIS_PRINCIPAL: [u8; 80] = [
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x3b, 0xa3, 0xed, 0xfd, 0x7a, 0x7b, 0x12, 0xb2, 0x7a, 0xc7, 0x2c, 0x3e,
    0x67, 0x76, 0x8f, 0x61, 0x7f, 0xc8, 0x1b, 0xc3, 0x88, 0x8a, 0x51, 0x32, 0x3a, 0x9f, 0xb8, 0xaa,
    0x4b, 0x1e, 0x5e, 0x4a, 0x29, 0xab, 0x5f, 0x49, 0xff, 0xff, 0x00, 0x1d, 0x1d, 0xac, 0x2b, 0x7c,
];

type Lig = Mutex<Cliente>;

#[inline]
unsafe fn lock<'a>(h: jlong) -> Option<std::sync::MutexGuard<'a, Cliente>> {
    if h == 0 {
        return None;
    }
    let m = &*(h as *const Lig);
    Some(m.lock().unwrap_or_else(|e| e.into_inner()))
}

fn jstr(env: &mut JNIEnv, j: &JString) -> String {
    env.get_string(j).map(|s| s.into()).unwrap_or_default()
}

fn a_hex(p: &[u8]) -> String {
    const D: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(p.len() * 2);
    for &b in p {
        s.push(D[(b >> 4) as usize] as char);
        s.push(D[(b & 15) as usize] as char);
    }
    s
}

fn txid_visible(t: &[u8; 32]) -> String {
    let mut r = [0u8; 32];
    for i in 0..32 {
        r[i] = t[31 - i];
    }
    a_hex(&r)
}

fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.bytes() {
        if c == b'"' || c == b'\\' {
            o.push('\\');
            o.push(c as char);
        } else if c < 0x20 {
            o.push_str(&format!("\\u{:04x}", c));
        } else {
            o.push(c as char);
        }
    }
    o
}

fn scripts_de(lista: &str) -> Vec<Vec<u8>> {
    let mut v = Vec::new();
    for t in lista.split(',') {
        if t.is_empty() {
            continue;
        }
        if let Some(b) = crate::sweep::de_hex(t) {
            v.push(b);
        }
    }
    v
}

fn nombre_fase(f: Fase) -> &'static str {
    match f {
        Fase::Conectando => "conectando",
        Fase::Cabeceras => "cabeceras",
        Fase::FiltrosCab => "cabeceras_de_filtro",
        Fase::Filtros => "filtros",
        Fase::Bloques => "bloques",
        Fase::Listo => "listo",
        Fase::Error => "error",
    }
}
fn nombre_difusion(e: EstadoDifusion) -> &'static str {
    match e {
        EstadoDifusion::Desconocida => "desconocida",
        EstadoDifusion::Pendiente => "pendiente",
        EstadoDifusion::Enviada => "enviada",
        EstadoDifusion::Propagada => "propagada",
        EstadoDifusion::Confirmada => "confirmada",
        EstadoDifusion::Reemplazada => "reemplazada",
    }
}

fn bytes_a_java(env: &JNIEnv, v: &[u8]) -> jni::sys::jbyteArray {
    match env.byte_array_from_slice(v) {
        Ok(a) => a.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

// ───────────────────────── JNI ─────────────────────────

/// red 0: red principal (génesis incorporado). red 1: sólo para pruebas del
/// escritorio, con una cadena sintética de dificultad mínima y el génesis en hex.
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_LightNative_nuevo<'local>(
    mut env: JNIEnv<'local>,
    _thiz: JObject<'local>,
    red: jint,
    jgenesis: JString<'local>,
    min_pares: jint,
    desde: jint,
    nonce: jlong,
    jscripts: JString<'local>,
    solo_difusion: jboolean,
) -> jlong {
    let mut cfg = ConfigCliente::default();
    cfg.min_pares = if min_pares < 1 { 1 } else { min_pares as u32 };
    cfg.desde = if desde < 0 { 0 } else { desde as u32 };
    cfg.nonce = nonce as u64;
    cfg.solo_difusion = solo_difusion != 0;

    let (params, gen): (ParamsRed, Vec<u8>) = if red == 1 {
        let p = ParamsRed {
            limite_bits: 0x207fffff,
            intervalo: 2016,
            objetivo_s: 1209600,
            reajusta: false,
        };
        let g = match crate::sweep::de_hex(&jstr(&mut env, &jgenesis)) {
            Some(g) if g.len() == 80 => g,
            _ => return 0,
        };
        (p, g)
    } else {
        (red_principal(), GENESIS_PRINCIPAL.to_vec())
    };

    let scripts = scripts_de(&jstr(&mut env, &jscripts));
    let cli = Cliente::nuevo(cfg, params, &gen, scripts);
    let b: Box<Lig> = Box::new(Mutex::new(cli));
    Box::into_raw(b) as jlong
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_LightNative_liberar(
    _env: JNIEnv,
    _thiz: JObject,
    h: jlong,
) {
    if h != 0 {
        unsafe {
            drop(Box::from_raw(h as *mut Lig));
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_LightNative_cargar<'local>(
    env: JNIEnv<'local>,
    _thiz: JObject<'local>,
    h: jlong,
    datos: JByteArray<'local>,
) -> jint {
    let b = env.convert_byte_array(&datos).unwrap_or_default();
    match unsafe { lock(h) } {
        Some(mut c) => c.almacen_mut().cargar(&b) as jint,
        None => 0,
    }
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_LightNative_exportar<'local>(
    env: JNIEnv<'local>,
    _thiz: JObject<'local>,
    h: jlong,
    desde: jint,
) -> jni::sys::jbyteArray {
    let d = if desde < 1 { 1 } else { desde as u32 };
    match unsafe { lock(h) } {
        Some(c) => bytes_a_java(&env, &c.almacen().exportar(d)),
        None => bytes_a_java(&env, &[]),
    }
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_LightNative_reorgMin(
    _env: JNIEnv,
    _thiz: JObject,
    h: jlong,
) -> jlong {
    match unsafe { lock(h) } {
        Some(mut c) => c.almacen_mut().tomar_reorg_min() as jlong,
        None => -1,
    }
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_LightNative_altura(
    _env: JNIEnv,
    _thiz: JObject,
    h: jlong,
) -> jint {
    match unsafe { lock(h) } {
        Some(c) => c.almacen().altura() as jint,
        None => 0,
    }
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_LightNative_parNuevo(
    _env: JNIEnv,
    _thiz: JObject,
    h: jlong,
    id: jint,
    ms: jlong,
    relay: jboolean,
) {
    if let Some(mut c) = unsafe { lock(h) } {
        c.par_nuevo(id, ms as u64, relay != 0);
    }
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_LightNative_parCerrado(
    _env: JNIEnv,
    _thiz: JObject,
    h: jlong,
    id: jint,
    ms: jlong,
) {
    if let Some(mut c) = unsafe { lock(h) } {
        c.par_cerrado(id, ms as u64);
    }
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_LightNative_recibido<'local>(
    env: JNIEnv<'local>,
    _thiz: JObject<'local>,
    h: jlong,
    id: jint,
    datos: JByteArray<'local>,
    n: jint,
    ms: jlong,
) {
    if n <= 0 {
        return;
    }
    let b = env.convert_byte_array(&datos).unwrap_or_default();
    let n = n as usize;
    if n > b.len() {
        return;
    }
    if let Some(mut c) = unsafe { lock(h) } {
        c.recibido(id, &b[..n], ms as u64);
    }
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_LightNative_salida<'local>(
    env: JNIEnv<'local>,
    _thiz: JObject<'local>,
    h: jlong,
    id: jint,
) -> jni::sys::jbyteArray {
    match unsafe { lock(h) } {
        Some(mut c) => {
            let v = c.tomar_salida(id);
            bytes_a_java(&env, &v)
        }
        None => bytes_a_java(&env, &[]),
    }
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_LightNative_cierres<'local>(
    env: JNIEnv<'local>,
    _thiz: JObject<'local>,
    h: jlong,
) -> jintArray {
    let v: Vec<i32> = match unsafe { lock(h) } {
        Some(mut c) => c.tomar_cierres(),
        None => Vec::new(),
    };
    match env.new_int_array(v.len() as i32) {
        Ok(a) => {
            if !v.is_empty() {
                let _ = env.set_int_array_region(&a, 0, &v);
            }
            a.into_raw()
        }
        Err(_) => std::ptr::null_mut(),
    }
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_LightNative_tick(
    _env: JNIEnv,
    _thiz: JObject,
    h: jlong,
    ms: jlong,
) {
    if let Some(mut c) = unsafe { lock(h) } {
        c.tick(ms as u64);
    }
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_LightNative_actualizar(
    _env: JNIEnv,
    _thiz: JObject,
    h: jlong,
    ms: jlong,
) {
    if let Some(mut c) = unsafe { lock(h) } {
        c.actualizar(ms as u64);
    }
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_LightNative_reescanear<'local>(
    mut env: JNIEnv<'local>,
    _thiz: JObject<'local>,
    h: jlong,
    jscripts: JString<'local>,
    desde: jint,
    ms: jlong,
) {
    let sc = scripts_de(&jstr(&mut env, &jscripts));
    if let Some(mut c) = unsafe { lock(h) } {
        c.reescanear(sc, if desde < 0 { 0 } else { desde as u32 }, ms as u64);
    }
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_LightNative_estado<'local>(
    env: JNIEnv<'local>,
    _thiz: JObject<'local>,
    h: jlong,
) -> jstring {
    let c = match unsafe { lock(h) } {
        Some(c) => c,
        None => return env.new_string("{}").map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut()),
    };
    let mut o = String::new();
    o.push_str(&format!(
        "{{\"fase\":\"{}\",\"error\":\"{}\",\"saldo\":{},\"alturaCabeceras\":{},\"alturaProcesada\":{},\"verificado\":{},\"bloques\":{},\"paresVivos\":{},\"paresListos\":{},\"utxos\":[",
        nombre_fase(c.fase()),
        esc(c.error()),
        c.saldo(),
        c.almacen().altura(),
        c.altura_procesada(),
        if c.verificado() { "true" } else { "false" },
        c.bloques_descargados(),
        c.pares_vivos(),
        c.pares_listos(),
    ));
    let mut primero = true;
    for u in c.utxos() {
        if !primero {
            o.push(',');
        }
        primero = false;
        o.push_str(&format!(
            "{{\"txid\":\"{}\",\"vout\":{},\"valor\":{},\"altura\":{},\"coinbase\":{},\"spk\":\"{}\"}}",
            txid_visible(&u.txid),
            u.vout,
            u.valor,
            u.altura,
            if u.coinbase { "true" } else { "false" },
            a_hex(&u.spk),
        ));
    }
    o.push_str("],\"registro\":[");
    let mut primero = true;
    for r in c.registro() {
        if !primero {
            o.push(',');
        }
        primero = false;
        o.push('"');
        o.push_str(&esc(r));
        o.push('"');
    }
    o.push_str("]}");
    env.new_string(&o).map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut())
}

/// "txid" visible si va bien, o "ERR:motivo".
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_LightNative_difundir<'local>(
    mut env: JNIEnv<'local>,
    _thiz: JObject<'local>,
    h: jlong,
    jraw: JString<'local>,
    ms: jlong,
) -> jstring {
    let ret = |env: &JNIEnv<'local>, s: &str| -> jstring {
        env.new_string(s).map(|j| j.into_raw()).unwrap_or(std::ptr::null_mut())
    };
    let raw = match crate::sweep::de_hex(&jstr(&mut env, &jraw)) {
        Some(r) => r,
        None => return ret(&env, "ERR:hex inválido"),
    };
    let mut c = match unsafe { lock(h) } {
        Some(c) => c,
        None => return ret(&env, "ERR:cliente cerrado"),
    };
    match c.difundir(raw, ms as u64) {
        Ok(txid) => {
            let s = txid_visible(&txid);
            drop(c);
            ret(&env, &s)
        }
        Err(e) => {
            drop(c);
            ret(&env, &format!("ERR:{}", e))
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_LightNative_pausarDifusion(
    _env: JNIEnv,
    _thiz: JObject,
    h: jlong,
    pausa: jboolean,
    ms: jlong,
) {
    if let Some(mut c) = unsafe { lock(h) } {
        c.pausar_difusion(pausa != 0, ms as u64);
    }
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_LightNative_parListo(
    _env: JNIEnv,
    _thiz: JObject,
    h: jlong,
    id: jint,
) -> jboolean {
    match unsafe { lock(h) } {
        Some(c) if c.par_listo(id) => 1,
        _ => 0,
    }
}

/// "estado:altura". El txid llega en el orden de los exploradores.
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_LightNative_estadoDifusion<'local>(
    mut env: JNIEnv<'local>,
    _thiz: JObject<'local>,
    h: jlong,
    jtxid: JString<'local>,
) -> jstring {
    let ret = |env: &JNIEnv<'local>, s: &str| -> jstring {
        env.new_string(s).map(|j| j.into_raw()).unwrap_or(std::ptr::null_mut())
    };
    let v = match crate::sweep::de_hex(&jstr(&mut env, &jtxid)) {
        Some(v) if v.len() == 32 => v,
        _ => return ret(&env, "desconocida:0"),
    };
    let mut t = [0u8; 32];
    for i in 0..32 {
        t[i] = v[31 - i];
    }
    match unsafe { lock(h) } {
        Some(c) => {
            let s = format!(
                "{}:{}",
                nombre_difusion(c.estado_difusion(&t)),
                c.altura_difusion(&t)
            );
            drop(c);
            ret(&env, &s)
        }
        None => ret(&env, "desconocida:0"),
    }
}
