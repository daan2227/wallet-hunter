//! Minero: doble SHA-256 de una cabecera de 80 bytes probando nonces, portado de
//! minero.h (min_tanda / min_tanda_auto) y minero_jni.cpp (parte CPU).
//!
//! Se reutiliza el "midstate": la compresión de los primeros 64 bytes de la
//! cabecera (que no cambian) se hace una vez; por nonce quedan dos compresiones
//! (la segunda mitad del primer SHA-256 y el segundo SHA-256). La compresión es
//! la de la crate `sha2` (usa las instrucciones del procesador cuando las hay).
//!
//! La parte GPU (gpuMinarAbrir/Nombre/gpuMinar/gpuMinarCerrar) sigue en C++
//! porque usa el host Vulkan; se migra con el bloque del host GPU.

use jni::objects::{JByteArray, JLongArray, JObject};
use jni::sys::{jboolean, jint, jlong};
use jni::JNIEnv;

use sha2::compress256;
use sha2::digest::generic_array::GenericArray;

pub(crate) const MIN_H0: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];

pub(crate) struct MinResultado {
    pub encontrado: i64,
    pub mejor_ceros: i32,
    pub mejor_nonce: u32,
}

#[inline]
pub(crate) fn comprimir(state: &mut [u32; 8], block: &[u8; 64]) {
    let b = GenericArray::clone_from_slice(block);
    compress256(state, std::slice::from_ref(&b));
}

/// ¿hash (estado final) ≤ objetivo? objetivo: 8 palabras, la más significativa primero.
#[inline]
fn min_cumple(st: &[u32; 8], obj: &[u32; 8]) -> bool {
    for i in 0..8 {
        let v = st[7 - i].swap_bytes();
        if v < obj[i] {
            return true;
        }
        if v > obj[i] {
            return false;
        }
    }
    true
}

#[inline]
fn min_ceros(st: &[u32; 8]) -> i32 {
    let mut n = 0;
    for i in (0..8).rev() {
        let v = st[i].swap_bytes();
        if v == 0 {
            n += 32;
        } else {
            return n + v.leading_zeros() as i32;
        }
    }
    n
}

/// Prueba [cuantos] nonces desde [desde] (sin pasar de 0xffffffff).
pub(crate) fn min_tanda(cab: &[u8; 80], desde: u32, cuantos: u32, obj: &[u32; 8], r: &mut MinResultado) -> u64 {
    let mut mid = MIN_H0;
    let mut primero = [0u8; 64];
    primero.copy_from_slice(&cab[0..64]);
    comprimir(&mut mid, &primero);

    let mut b1 = [0u8; 64];
    b1[0..16].copy_from_slice(&cab[64..80]);
    b1[16] = 0x80;
    b1[62] = 0x02;
    b1[63] = 0x80; // 640 bits
    let mut b2 = [0u8; 64];
    b2[32] = 0x80;
    b2[62] = 0x01;
    b2[63] = 0x00; // 256 bits

    r.encontrado = -1;
    r.mejor_ceros = -1;
    r.mejor_nonce = desde;
    let mut hechos = 0u64;
    let mut n = desde;
    for _ in 0..cuantos {
        b1[12] = n as u8;
        b1[13] = (n >> 8) as u8;
        b1[14] = (n >> 16) as u8;
        b1[15] = (n >> 24) as u8;
        let mut s1 = mid;
        comprimir(&mut s1, &b1);
        for i in 0..8 {
            b2[4 * i] = (s1[i] >> 24) as u8;
            b2[4 * i + 1] = (s1[i] >> 16) as u8;
            b2[4 * i + 2] = (s1[i] >> 8) as u8;
            b2[4 * i + 3] = s1[i] as u8;
        }
        let mut s2 = MIN_H0;
        comprimir(&mut s2, &b2);
        hechos += 1;
        // Casi nunca hay ceros: se mira primero la palabra alta, que es lo barato.
        let alta = s2[7].swap_bytes();
        let z = if alta != 0 {
            alta.leading_zeros() as i32
        } else {
            min_ceros(&s2)
        };
        if z > r.mejor_ceros {
            r.mejor_ceros = z;
            r.mejor_nonce = n;
        }
        if alta <= obj[0] && min_cumple(&s2, obj) {
            r.encontrado = n as i64;
            break;
        }
        if n == 0xffff_ffff {
            break;
        }
        n = n.wrapping_add(1);
    }
    hechos
}

// ───────────────────────── JNI ─────────────────────────

/// [salida] recibe {nonce que cumple o -1, ceros del mejor hash, mejor nonce}.
/// Devuelve los hashes hechos.
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_minar<'local>(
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
    let h = min_tanda(&cab, desde as u32, cuantos as u32, &obj, &mut r);
    let s = [r.encontrado, r.mejor_ceros as i64, r.mejor_nonce as i64];
    let _ = env.set_long_array_region(&jsal, 0, &s);
    h as jlong
}

/// ¿Usa las instrucciones SHA-256 del procesador? La crate `sha2` las aprovecha
/// cuando están, así que se informa la detección de la característica de CPU (en
/// vez del `SHA256_HW` de compilación del C++).
#[no_mangle]
pub extern "system" fn Java_com_hunter_btc_HunterEngine_minarConHw(
    _env: JNIEnv,
    _thiz: JObject,
) -> jboolean {
    #[cfg(target_arch = "aarch64")]
    {
        if std::arch::is_aarch64_feature_detected!("sha2") {
            return 1;
        }
    }
    #[cfg(target_arch = "x86_64")]
    {
        if std::is_x86_feature_detected!("sha") {
            return 1;
        }
    }
    0
}

// ───────────────────────── tests ─────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn hx(s: &str) -> Vec<u8> {
        crate::sweep::de_hex(s).unwrap()
    }

    #[test]
    fn mina_bloque_genesis() {
        // Cabecera del bloque génesis (primeros 76 bytes; el nonce lo pone min_tanda).
        let mut cab = [0u8; 80];
        let head = hx(concat!(
            "01000000",
            "0000000000000000000000000000000000000000000000000000000000000000",
            "3ba3edfd7a7b12b27ac72c3e67768f617fc81bc3888a51323a9fb8aa4b1e5e4a",
            "29ab5f49",
            "ffff001d",
            "00000000"
        ));
        cab.copy_from_slice(&head);
        // objetivo de bits 0x1d00ffff.
        let obj = [0x0000_0000u32, 0xffff_0000, 0, 0, 0, 0, 0, 0];
        let nonce = 2_083_236_893u32;

        let mut r = MinResultado {
            encontrado: -1,
            mejor_ceros: -1,
            mejor_nonce: 0,
        };
        let hechos = min_tanda(&cab, nonce, 1, &obj, &mut r);
        assert_eq!(hechos, 1);
        assert_eq!(r.encontrado, nonce as i64);

        // Doble SHA-256 independiente: el hash mostrado = digest al revés.
        let mut full = cab;
        full[76..80].copy_from_slice(&nonce.to_le_bytes());
        let mut d = crate::hashes::sha256d(&full);
        d.reverse();
        assert_eq!(
            d.to_vec(),
            hx("000000000019d6689c085ae165831e934ff763ae46a2a6c172b3f1b60a8ce26f")
        );
    }

    #[test]
    fn no_cumple_fuera_de_rango() {
        // Un nonce que no cumple: encontrado = -1, pero sí hay "mejor".
        let mut cab = [0u8; 80];
        cab[0] = 1;
        let obj = [0u32; 8]; // objetivo imposible (todo cero)
        let mut r = MinResultado {
            encontrado: 0,
            mejor_ceros: -1,
            mejor_nonce: 0,
        };
        let hechos = min_tanda(&cab, 0, 16, &obj, &mut r);
        assert_eq!(hechos, 16);
        assert_eq!(r.encontrado, -1);
        assert!(r.mejor_ceros >= 0);
    }
}
