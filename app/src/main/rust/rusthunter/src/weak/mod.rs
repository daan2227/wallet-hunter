//! Audits de claves hechas con generadores NO criptográficos, portados bit a bit
//! desde las cabeceras C++ (glibc_rand.h, java_random.h, entropia_debil.h, php_mtrand.h).
//! Cada modelo tiene su `entropia(...)` pura y tests de host contra los mismos vectores
//! de referencia que el banco tools/ec-harness.
pub mod glibc;
pub mod javarand;
pub mod entdebil;
pub mod phpmt;
pub mod milksad;
