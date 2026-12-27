//! Núcleo de curva elíptica secp256k1 en Rust puro (sin libsecp256k1 ni k256),
//! portado a mano desde app/src/main/cpp (jac_batch.h). Base de la derivación de
//! claves, direcciones, firma y escaneo. Validado en tests de host contra vectores
//! oficiales (k·G) y, en bloques posteriores, BIP32/BIP340/BIP352.
#![allow(dead_code)] // cimiento EC; los bloques siguientes cablean cada función a JNI
pub mod field;
pub mod field5;
pub mod group;
pub mod scalar;
pub mod ecdsa;
pub mod schnorr;

/// Alias público para el parser estricto de rutas BIP32 (usado por JNI).
pub fn bip32_ruta(p: &str) -> Option<Vec<u32>> { crate::bip32::ruta_parse(p) }
