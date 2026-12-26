//! Cartera HD: direcciones BIP44/49/84/86, exportación de xpub (xpub_export.h)
//! y derivación pública CKDpub (ckd_pub de hunter_jni.cpp). Todo sobre el núcleo
//! EC puro y BIP32/BIP39 ya migrados.

use crate::bip32;
use crate::bip39;
use crate::ec::{group, scalar};
use crate::encoding::{base58_decode, base58check_encode};
use crate::hashes::{hash160, hmac_sha512};
use crate::{address, hashes};

const H: u32 = 0x8000_0000;

fn hexs(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 2);
    for &x in b { s.push_str(&format!("{x:02x}")); }
    s
}

/// pub33 comprimida de una privada, o None si la clave da infinito.
fn pub33(key: &[u8; 32]) -> Option<[u8; 33]> {
    group::comprimir(&group::mul_g_be(key))
}

/// Dirección de una clave de hoja según el propósito (44/49/84/86).
fn addr_de_purpose(purpose: i32, key: &[u8; 32], testnet: bool) -> Option<String> {
    let p = pub33(key)?;
    match purpose {
        44 => Some(address::p2pkh(&hash160(&p), testnet)),
        49 => Some(address::p2sh_p2wpkh(&hash160(&p), testnet)),
        84 => Some(address::p2wpkh(&hash160(&p), testnet)),
        86 => address::p2tr_de_pub(&p, testnet),
        _ => None,
    }
}

// ── Derivación de direcciones de la frase ─────────────────────────────────────
/// JSON [{"i":n,"addr":"..."},...] de un tramo de una rama. "[]" si no vale.
pub fn derive_addresses_json(frase: &str, purpose: i32, change: i32, from: i32, count: i32, testnet: bool) -> String {
    if count <= 0 || count > 200 || from < 0 || from > 2147483647 - count || change < 0 || change > 1 {
        return "[]".into();
    }
    if !matches!(purpose, 44 | 49 | 84 | 86) || frase.is_empty() { return "[]".into(); }
    let seed = bip39::semilla_de_frase(frase);
    let cta = bip39::cuenta(frase);
    let coin = if testnet { 1 } else { 0 };
    let m = bip32::master(&seed);
    let a = bip32::derive_child(&m, H + purpose as u32);
    let b = bip32::derive_child(&a, H + coin);
    let c = bip32::derive_child(&b, H + cta);
    let branch = bip32::derive_child(&c, change as u32);
    let mut json = String::from("[");
    for i in 0..count {
        let leaf = bip32::derive_child(&branch, (from + i) as u32);
        let addr = match addr_de_purpose(purpose, &leaf.key, testnet) { Some(a) if !a.is_empty() => a, _ => continue };
        if json.len() > 1 { json.push(','); }
        json.push_str(&format!("{{\"i\":{},\"addr\":\"{}\"}}", from + i, addr));
    }
    json.push(']');
    json
}

/// JSON {clave:direccion,...} de la primera cartera (BIP44/49/84/86), como derive_wallet_json.
pub fn derive_wallet_json(frase: &str, testnet: bool) -> String {
    let seed = bip39::semilla_de_frase(frase);
    let cta = bip39::cuenta(frase);
    let coin = if testnet { 1 } else { 0 };
    let m = bip32::master(&seed);
    let mut json = String::from("{");
    let cuenta_ext = |purpose: u32| {
        let a = bip32::derive_child(&m, H + purpose);
        let b = bip32::derive_child(&a, H + coin);
        let c = bip32::derive_child(&b, H + cta);
        bip32::derive_child(&c, 0) // rama externa /0
    };
    // BIP44: p2pkh_0..2
    let e44 = cuenta_ext(44);
    for i in 0..3 {
        let leaf = bip32::derive_child(&e44, i);
        if let Some(p) = pub33(&leaf.key) {
            json.push_str(&format!("\"p2pkh_{}\":\"{}\",", i, address::p2pkh(&hash160(&p), testnet)));
        }
    }
    // BIP49: p2sh_0
    let e49 = cuenta_ext(49);
    let l49 = bip32::derive_child(&e49, 0);
    if let Some(p) = pub33(&l49.key) {
        json.push_str(&format!("\"p2sh_0\":\"{}\",", address::p2sh_p2wpkh(&hash160(&p), testnet)));
    }
    // BIP84: p2wpkh_0..1
    let e84 = cuenta_ext(84);
    for i in 0..2 {
        let leaf = bip32::derive_child(&e84, i);
        if let Some(p) = pub33(&leaf.key) {
            json.push_str(&format!("\"p2wpkh_{}\":\"{}\",", i, address::p2wpkh(&hash160(&p), testnet)));
        }
    }
    // BIP86: p2tr_0..1
    let e86 = cuenta_ext(86);
    for i in 0..2 {
        let leaf = bip32::derive_child(&e86, i);
        if let Some(p) = pub33(&leaf.key) {
            if let Some(a) = address::p2tr_de_pub(&p, testnet) {
                json.push_str(&format!("\"p2tr_{}\":\"{}\",", i, a));
            }
        }
    }
    if json.ends_with(',') { json.pop(); }
    json.push('}');
    json
}

/// pub33 de una ruta y huella del maestro: "pub33hex|fp4hex". "" si la ruta no vale.
pub fn info_de_ruta(frase: &str, path: &str) -> String {
    let seed = bip39::semilla_de_frase(frase);
    let m = bip32::master(&seed);
    let pubm = match pub33(&m.key) { Some(p) => p, None => return String::new() };
    let fp = &hash160(&pubm)[..4];
    match bip32::derive_path(&seed, path) {
        Some(key) => match pub33(&key) {
            Some(p) => format!("{}|{}", hexs(&p), hexs(fp)),
            None => String::new(),
        },
        None => String::new(),
    }
}

// ── Exportación de xpub ───────────────────────────────────────────────────────
fn xpub_version(purpose: i32, testnet: bool) -> u32 {
    match purpose {
        84 => if testnet { 0x045f1cf6 } else { 0x04b24746 }, // vpub / zpub
        49 => if testnet { 0x044a5262 } else { 0x049d7cb2 }, // upub / ypub
        _ => if testnet { 0x043587cf } else { 0x0488b21e },  // tpub / xpub
    }
}

fn serialize_xpub(key: &[u8; 32], chain: &[u8; 32], depth: u8, fp: &[u8], childnum: u32, version: u32) -> String {
    let p = match pub33(key) { Some(p) => p, None => return String::new() };
    let mut b = Vec::with_capacity(78);
    b.extend_from_slice(&version.to_be_bytes());
    b.push(depth);
    b.extend_from_slice(&fp[..4]);
    b.extend_from_slice(&childnum.to_be_bytes());
    b.extend_from_slice(chain);
    b.extend_from_slice(&p);
    base58check_encode(&b)
}

/// xpub/ypub/zpub de la cuenta m/purpose'/coin'/cuenta'. "" si el propósito no vale.
pub fn xpub_de_cuenta(frase: &str, purpose: i32, testnet: bool) -> String {
    if !matches!(purpose, 44 | 49 | 84 | 86) { return String::new(); }
    let seed = bip39::semilla_de_frase(frase);
    let cta = bip39::cuenta(frase);
    let coin = if testnet { 1 } else { 0 };
    let m = bip32::master(&seed);
    let p1 = bip32::derive_child(&m, H + purpose as u32);
    let p2 = bip32::derive_child(&p1, H + coin);
    let cuenta_nodo = bip32::derive_child(&p2, H + cta);
    let p2pub = match pub33(&p2.key) { Some(p) => p, None => return String::new() };
    let fp = &hash160(&p2pub)[..4];
    serialize_xpub(&cuenta_nodo.key, &cuenta_nodo.chain, 3, fp, H + cta, xpub_version(purpose, testnet))
}

/// "fp_maestro|xpub" del nodo de una ruta (1..10 niveles). "" si no vale.
pub fn xpub_de_ruta(frase: &str, ruta: &[u32], testnet: bool) -> String {
    if ruta.is_empty() || ruta.len() > 10 { return String::new(); }
    let seed = bip39::semilla_de_frase(frase);
    let m = bip32::master(&seed);
    let fpm = match pub33(&m.key) { Some(p) => hexs(&hash160(&p)[..4]), None => return String::new() };
    let mut nodo = bip32::Hd { key: m.key, chain: m.chain };
    let mut padre = bip32::Hd { key: m.key, chain: m.chain };
    for &i in ruta {
        padre = bip32::Hd { key: nodo.key, chain: nodo.chain };
        nodo = bip32::derive_child(&padre, i);
    }
    let ppub = match pub33(&padre.key) { Some(p) => p, None => return String::new() };
    let fp = &hash160(&ppub)[..4];
    let ver = if testnet { 0x043587cf } else { 0x0488b21e };
    let x = serialize_xpub(&nodo.key, &nodo.chain, ruta.len() as u8, fp, *ruta.last().unwrap(), ver);
    if x.is_empty() { String::new() } else { format!("{}|{}", fpm, x) }
}

// ── Derivación pública (CKDpub) desde un xpub ─────────────────────────────────
/// Hijo público no endurecido: pub_hijo = pub_padre + IL·G ; chain_hijo = IR.
pub fn ckd_pub(par33: &[u8; 33], chain: &[u8; 32], idx: u32) -> Option<([u8; 33], [u8; 32])> {
    if idx >= H { return None; } // sólo no endurecido
    let mut data = [0u8; 37];
    data[..33].copy_from_slice(par33);
    data[33..].copy_from_slice(&idx.to_be_bytes());
    let i = hmac_sha512(chain, &data);
    let mut il = [0u8; 32];
    il.copy_from_slice(&i[..32]);
    if !scalar::seckey_valida(&il) { return None; } // IL >= n: libsecp falla
    let par_pt = group::descomprimir(par33)?;
    let il_pt = group::mul_g_be(&il);
    let sum = match group::a_afin(&il_pt) {
        Some((x, y)) => group::sumar_afin(&par_pt, &x, &y),
        None => return None,
    };
    let child = group::comprimir(&sum)?;
    let mut cc = [0u8; 32];
    cc.copy_from_slice(&i[32..]);
    Some((child, cc))
}

/// Decodifica un xpub (base58check, 78 bytes): (version, chain, pub33).
fn parse_xpub(xpub: &str) -> Option<(u32, [u8; 32], [u8; 33])> {
    // base58check_encode/decode no manejan payload de 78; usamos base58_decode + checksum manual
    let raw = base58_decode(xpub)?;
    if raw.len() != 82 { return None; }
    let chk = hashes::sha256d(&raw[..78]);
    if chk[..4] != raw[78..82] { return None; }
    let version = u32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]);
    let mut chain = [0u8; 32];
    chain.copy_from_slice(&raw[13..45]);
    let mut key = [0u8; 33];
    key.copy_from_slice(&raw[45..78]);
    Some((version, chain, key))
}

/// Primeras n direcciones de recepción (/0/i) de un xpub. Líneas "i=direccion".
pub fn xpub_direcciones(xpub: &str, n: i32) -> String {
    let n = n.clamp(1, 50);
    let (version, chain, key) = match parse_xpub(xpub) { Some(v) => v, None => return String::new() };
    let (tipo, testnet) = match version {
        0x049d7cb2 => (1, false), // ypub
        0x04b24746 => (2, false), // zpub
        0x043587cf => (0, true),  // tpub
        0x044a5262 => (1, true),  // upub
        0x045f1cf6 => (2, true),  // vpub
        _ => (0, false),          // xpub
    };
    let (ext, ext_chain) = match ckd_pub(&key, &chain, 0) { Some(v) => v, None => return String::new() };
    let mut res = String::new();
    for i in 0..n {
        let (child, _) = match ckd_pub(&ext, &ext_chain, i as u32) { Some(v) => v, None => break };
        let h = hash160(&child);
        let a = match tipo {
            2 => address::p2wpkh(&h, testnet),
            1 => address::p2sh_p2wpkh(&h, testnet),
            _ => address::p2pkh(&h, testnet),
        };
        res.push_str(&format!("{}={}\n", i, a));
    }
    res
}

/// Claves públicas hijas /0/i y /1/i de un xpub (n cada rama). Líneas "c/i=pubhex".
pub fn xpub_pubkeys(xpub: &str, n: i32) -> String {
    let n = n.clamp(1, 500);
    let (_v, chain, key) = match parse_xpub(xpub) { Some(v) => v, None => return String::new() };
    let mut res = String::new();
    for c in 0..2u32 {
        let (node, nch) = match ckd_pub(&key, &chain, c) { Some(v) => v, None => continue };
        for i in 0..n {
            let (child, _) = match ckd_pub(&node, &nch, i as u32) { Some(v) => v, None => break };
            res.push_str(&format!("{}/{}={}\n", c, i, hexs(&child)));
        }
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    const MN: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

    #[test]
    fn xpubs_de_cuenta() {
        assert_eq!(xpub_de_cuenta(MN, 44, false),
            "xpub6BosfCnifzxcFwrSzQiqu2DBVTshkCXacvNsWGYJVVhhawA7d4R5WSWGFNbi8Aw6ZRc1brxMyWMzG3DSSSSoekkudhUd9yLb6qx39T9nMdj");
        assert_eq!(xpub_de_cuenta(MN, 84, false),
            "zpub6rFR7y4Q2AijBEqTUquhVz398htDFrtymD9xYYfG1m4wAcvPhXNfE3EfH1r1ADqtfSdVCToUG868RvUUkgDKf31mGDtKsAYz2oz2AGutZYs");
        assert_eq!(xpub_de_cuenta(MN, 49, false),
            "ypub6Ww3ibxVfGzLrAH1PNcjyAWenMTbbAosGNB6VvmSEgytSER9azLDWCxoJwW7Ke7icmizBMXrzBx9979FfaHxHcrArf3zbeJJJUZPf663zsP");
        assert_eq!(xpub_de_cuenta(MN, 86, false),
            "xpub6BgBgsespWvERF3LHQu6CnqdvfEvtMcQjYrcRzx53QJjSxarj2afYWcLteoGVky7D3UKDP9QyrLprQ3VCECoY49yfdDEHGCtMMj92pReUsQ");
    }

    #[test]
    fn ruta_e_info() {
        assert_eq!(xpub_de_ruta(MN, &[H + 48, H + 0, H + 0, H + 2], false),
            "73c5da0a|xpub6DkFAXWQ2dHxq2vatrt9qyA3bXYU4ToWQwCHbf5XB2mSTexcHZCeKS1VZYcPoBd5X8yVcbXFHJR9R8UCVpt82VX1VhR28mCyxUFL4r6KFrf");
        assert_eq!(info_de_ruta(MN, "m/84'/0'/0'/0/0"),
            "0330d54fd0dd420a6e5f8d3624f5f3482cae350f79d5f0753bf5beef9c2d91af3c|73c5da0a");
    }

    #[test]
    fn direcciones_84_y_xpub() {
        let json = derive_addresses_json(MN, 84, 0, 0, 2, false);
        assert!(json.contains("bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu"));
        assert!(json.contains("bc1qnjg0jd8228aq7egyzacy8cys3knf9xvrerkf9g"));
        // el zpub de la cuenta da las mismas direcciones de recepción
        let zpub = xpub_de_cuenta(MN, 84, false);
        let dirs = xpub_direcciones(&zpub, 2);
        assert!(dirs.starts_with("0=bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu\n"));
        assert!(dirs.contains("1=bc1qnjg0jd8228aq7egyzacy8cys3knf9xvrerkf9g"));
    }

    #[test]
    fn wallet_json() {
        let j = derive_wallet_json(MN, false);
        assert!(j.contains("\"p2pkh_0\":\"1LqBGSKuX5yYUonjxT5qGfpUsXKYYWeabA\""));
        assert!(j.contains("\"p2wpkh_0\":\"bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu\""));
    }
}
