//! JNI del motor GPU (gpu_jni.cpp + parte GPU de minero_jni.cpp).
//! gpuInfo es independiente; el minero guarda una sola GPU abierta a la vez.

use std::sync::Mutex;

use jni::objects::{JByteArray, JLongArray, JObject};
use jni::sys::{jint, jlong, jstring};
use jni::JNIEnv;

use super::minero::GpuMin;
use crate::minero::MinResultado;

/// GpuMin tiene punteros de mapeo; sólo se toca con el Mutex cogido y desde un
/// hilo a la vez, así que es seguro compartirlo.
struct Holder(Option<GpuMin>);
unsafe impl Send for Holder {}
static MIN: Mutex<Holder> = Mutex::new(Holder(None));

fn jstr<'l>(env: &JNIEnv<'l>, s: &str) -> jstring {
    env.new_string(s)
        .map(|j| j.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

/// Qué GPU tiene el móvil. "" si no hay Vulkan.
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_gpuInfo<'local>(
    env: JNIEnv<'local>,
    _thiz: JObject<'local>,
) -> jstring {
    jstr(&env, &super::info::info())
}

/// Prepara la GPU del minero. "" si va bien; si no, el motivo.
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_gpuMinarAbrir<'local>(
    env: JNIEnv<'local>,
    _thiz: JObject<'local>,
) -> jstring {
    let mut g = MIN.lock().unwrap_or_else(|e| e.into_inner());
    if g.0.is_some() {
        return jstr(&env, "");
    }
    match GpuMin::crear() {
        Ok(m) => {
            g.0 = Some(m);
            jstr(&env, "")
        }
        Err(e) => jstr(&env, if e.is_empty() { "GPU error" } else { &e }),
    }
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_gpuMinarNombre<'local>(
    env: JNIEnv<'local>,
    _thiz: JObject<'local>,
) -> jstring {
    let g = MIN.lock().unwrap_or_else(|e| e.into_inner());
    let n = g.0.as_ref().map(|m| m.nombre.clone()).unwrap_or_default();
    jstr(&env, &n)
}

/// Como minar(), en la GPU. -1 si no está abierta o falla (y entonces se cierra).
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_gpuMinar<'local>(
    env: JNIEnv<'local>,
    _thiz: JObject<'local>,
    jcab: JByteArray<'local>,
    desde: jint,
    cuantos: jint,
    jobj: JByteArray<'local>,
    jsal: JLongArray<'local>,
) -> jlong {
    if cuantos <= 0 {
        return -1;
    }
    let clen = env.get_array_length(&jcab).unwrap_or(0);
    let olen = env.get_array_length(&jobj).unwrap_or(0);
    let slen = env.get_array_length(&jsal).unwrap_or(0);
    if clen < 80 || olen != 32 || slen < 3 {
        return -1;
    }
    let mut cbuf = [0i8; 80];
    let mut obuf = [0i8; 32];
    if env.get_byte_array_region(&jcab, 0, &mut cbuf).is_err()
        || env.get_byte_array_region(&jobj, 0, &mut obuf).is_err()
    {
        return -1;
    }
    let cab: [u8; 80] = cbuf.map(|x| x as u8);
    let o: [u8; 32] = obuf.map(|x| x as u8);
    let mut obj = [0u32; 8];
    for i in 0..8 {
        obj[i] = u32::from_be_bytes([o[4 * i], o[4 * i + 1], o[4 * i + 2], o[4 * i + 3]]);
    }
    let mut r = MinResultado {
        encontrado: -1,
        mejor_ceros: -1,
        mejor_nonce: desde as u32,
    };
    let h = {
        let mut g = MIN.lock().unwrap_or_else(|e| e.into_inner());
        match g.0.as_mut() {
            Some(m) => m.tanda(&cab, desde as u32, cuantos as u32, &obj, &mut r),
            None => return -1,
        }
    };
    if h < 0 {
        // la GPU falló: se cierra para que quien llame pueda reabrir.
        let mut g = MIN.lock().unwrap_or_else(|e| e.into_inner());
        g.0 = None;
        return -1;
    }
    let s = [r.encontrado, r.mejor_ceros as i64, r.mejor_nonce as i64];
    let _ = env.set_long_array_region(&jsal, 0, &s);
    h as jlong
}

#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_gpuMinarCerrar(
    _env: JNIEnv,
    _thiz: JObject,
) {
    let mut g = MIN.lock().unwrap_or_else(|e| e.into_inner());
    g.0 = None;
}
