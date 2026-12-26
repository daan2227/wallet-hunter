//! Cliente ligero Bitcoin (BIP157/158), portado fielmente de los headers C++ de
//! `app/src/main/cpp` (bloques_btc.h, cabecera_btc.h, tx_btc.h, gcs_bip158.h,
//! cadena_btc.h, almacen_btc.h, p2p_btc.h, sincro_btc.h) y del puente
//! ligero_jni.cpp. Sin sockets: una máquina de estados que recibe bytes de cada
//! par y devuelve bytes para enviarle; Kotlin (LightClient.kt) pone los sockets,
//! los hilos y el fichero de cabeceras.
//!
//! La persistencia (almacen: cargar/exportar) es byte-compatible con el C++ para
//! que Kotlin reanude las cabeceras ya guardadas.
//!
//! Se porta por submódulos; mientras no esté cableado el JNI (LightNative) parte
//! del código queda sin usar, de ahí el allow(dead_code) durante el porte.
#![allow(dead_code)]

pub mod lector;
pub mod cabecera;
pub mod tx;
pub mod gcs;
pub mod cadena;
pub mod almacen;
pub mod p2p;
pub mod sincro;
pub mod jni;

/// Error de parseo/protocolo (equivale a los std::runtime_error/ErrP2P del C++).
pub type R<T> = Result<T, String>;
