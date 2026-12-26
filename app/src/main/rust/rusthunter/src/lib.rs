//! Motor nativo de Hunter, portado a Rust de forma incremental desde el C++ de
//! `app/src/main/cpp`. Cada bloque portado expone sus funciones JNI aquí y se
//! BORRA del C++, de modo que cada símbolo `Java_com_hunter_btc_HunterEngine_*`
//! viva en un único `.so` (libhunter_jni.so en C++, librusthunter.so en Rust),
//! con los dos cargados a la vez durante la transición.
//!
//! Toda la lógica va en módulos puros (sin JNI) con tests de host (`cargo test`),
//! que son el equivalente del banco `tools/ec-harness` de C++: verifican bit a bit
//! contra los mismos vectores de referencia.

use jni::objects::JClass;
use jni::sys::jstring;
use jni::JNIEnv;

/// Prueba del canal Rust↔JNI↔Kotlin. Devuelve una cadena de versión.
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_rustPing(
    env: JNIEnv,
    _class: JClass,
) -> jstring {
    match env.new_string("rusthunter 0.1 ok") {
        Ok(s) => s.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}
