//! BIP38: clave privada cifrada con contraseña. Modo no-EC (0x42) y EC-multiply
//! (0x43), portado de hunter_jni.cpp. scrypt estándar (RustCrypto) + AES-256-ECB
//! (crate aes, Rust puro), compatible con las "6P..." de otras carteras.

use crate::address;
use crate::ec::{group, scalar};
use crate::encoding::{base58_decode, base58check_encode};
use crate::hashes::{hash160, sha256d};
use aes::cipher::generic_array::GenericArray;
use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit};
use aes::Aes256;
use scrypt::{scrypt, Params};

fn hexs(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 2);
    for &x in b { s.push_str(&format!("{x:02x}")); }
    s
}

fn scrypt_n(pass: &[u8], salt: &[u8], log_n: u8, r: u32, p: u32, out: &mut [u8]) -> bool {
    match Params::new(log_n, r, p, out.len()) {
        Ok(params) => scrypt(pass, salt, &params, out).is_ok(),
        Err(_) => false,
    }
}

fn aes_enc(key: &[u8], block: &[u8; 16]) -> [u8; 16] {
    let c = Aes256::new(GenericArray::from_slice(key));
    let mut b = GenericArray::clone_from_slice(block);
    c.encrypt_block(&mut b);
    b.into()
}

fn aes_dec(key: &[u8], block: &[u8; 16]) -> [u8; 16] {
    let c = Aes256::new(GenericArray::from_slice(key));
    let mut b = GenericArray::clone_from_slice(block);
    c.decrypt_block(&mut b);
    b.into()
}

/// Primeros 4 bytes de sha256d de la dirección P2PKH (mainnet) de la clave.
fn addrhash(priv32: &[u8; 32], comp: bool) -> Option<[u8; 4]> {
    let pt = group::mul_g_be(priv32);
    let ser = if comp { group::comprimir(&pt)?.to_vec() } else { group::sin_comprimir(&pt)?.to_vec() };
    let addr = address::p2pkh(&hash160(&ser), false);
    let a = sha256d(addr.as_bytes());
    Some([a[0], a[1], a[2], a[3]])
}

/// Cifra una clave privada (bytes) con contraseña (bytes). None si algo falla.
pub fn cifrar(priv32: &[u8; 32], pass: &[u8], comp: bool) -> Option<String> {
    if !scalar::seckey_valida(priv32) { return None; }
    let ah = addrhash(priv32, comp)?;
    let mut dk = [0u8; 64];
    if !scrypt_n(pass, &ah, 14, 8, 8, &mut dk) { return None; }
    let (mut x1, mut x2) = ([0u8; 16], [0u8; 16]);
    for i in 0..16 { x1[i] = priv32[i] ^ dk[i]; x2[i] = priv32[16 + i] ^ dk[16 + i]; }
    let key = &dk[32..64];
    let e1 = aes_enc(key, &x1);
    let e2 = aes_enc(key, &x2);
    let mut rec = Vec::with_capacity(39);
    rec.push(0x01);
    rec.push(0x42);
    rec.push(0xC0 | if comp { 0x20 } else { 0 });
    rec.extend_from_slice(&ah);
    rec.extend_from_slice(&e1);
    rec.extend_from_slice(&e2);
    Some(base58check_encode(&rec))
}

/// Descifra una clave BIP38 ("6P...") con una contraseña (bytes). Devuelve
/// "privhex|comp" (comp 1/0) o None.
pub fn descifrar(clave: &str, pass: &[u8]) -> Option<String> {
    let raw = base58_decode(clave)?;
    if raw.len() != 43 { return None; } // 39 + 4 checksum
    let chk = sha256d(&raw[..39]);
    if chk[..4] != raw[39..43] || raw[0] != 0x01 { return None; }

    if raw[1] == 0x42 {
        // No-EC
        let comp = raw[2] & 0x20 != 0;
        let ah = &raw[3..7];
        let mut dk = [0u8; 64];
        if !scrypt_n(pass, ah, 14, 8, 8, &mut dk) { return None; }
        let key = &dk[32..64];
        let (mut e1, mut e2) = ([0u8; 16], [0u8; 16]);
        e1.copy_from_slice(&raw[7..23]);
        e2.copy_from_slice(&raw[23..39]);
        let d1 = aes_dec(key, &e1);
        let d2 = aes_dec(key, &e2);
        let mut priv32 = [0u8; 32];
        for i in 0..16 { priv32[i] = d1[i] ^ dk[i]; priv32[16 + i] = d2[i] ^ dk[16 + i]; }
        if !scalar::seckey_valida(&priv32) { return None; }
        if addrhash(&priv32, comp)? != ah[..4] { return None; }
        return Some(format!("{}|{}", hexs(&priv32), if comp { 1 } else { 0 }));
    }

    if raw[1] == 0x43 {
        // EC-multiply
        let flag = raw[2];
        let comp = flag & 0x20 != 0;
        let has_lot = flag & 0x04 != 0;
        let ah = &raw[3..7];
        let owner = &raw[7..15];
        let enc1a = &raw[15..23];
        let enc2arr = &raw[23..39];
        let mut passfactor = [0u8; 32];
        if has_lot {
            let mut prefactor = [0u8; 32];
            if !scrypt_n(pass, &owner[..4], 14, 8, 8, &mut prefactor) { return None; }
            let mut buf = [0u8; 40];
            buf[..32].copy_from_slice(&prefactor);
            buf[32..].copy_from_slice(owner);
            passfactor = sha256d(&buf);
        } else if !scrypt_n(pass, owner, 14, 8, 8, &mut passfactor) {
            return None;
        }
        if !scalar::seckey_valida(&passfactor) { return None; }
        let passpoint = group::comprimir(&group::mul_g_be(&passfactor))?;
        let mut salt = [0u8; 12];
        salt[..4].copy_from_slice(ah);
        salt[4..].copy_from_slice(owner);
        let mut dk = [0u8; 64];
        if !scrypt_n(&passpoint, &salt, 10, 1, 1, &mut dk) { return None; }
        let key = &dk[32..64];
        let mut e2 = [0u8; 16];
        e2.copy_from_slice(enc2arr);
        let mut d2 = aes_dec(key, &e2);
        for i in 0..16 { d2[i] ^= dk[16 + i]; }
        let mut enc1full = [0u8; 16];
        enc1full[..8].copy_from_slice(enc1a);
        enc1full[8..].copy_from_slice(&d2[..8]);
        let mut d1 = aes_dec(key, &enc1full);
        for i in 0..16 { d1[i] ^= dk[i]; }
        let mut seedb = [0u8; 24];
        seedb[..16].copy_from_slice(&d1);
        seedb[16..].copy_from_slice(&d2[8..16]);
        let factorb = sha256d(&seedb);
        // priv = passfactor * factorb mod n
        let priv_fe = scalar::mul_mod(&scalar::de_be32(&passfactor), &scalar::de_be32(&factorb));
        let priv32 = scalar::a_be32(&priv_fe);
        if !scalar::seckey_valida(&priv32) { return None; }
        if addrhash(&priv32, comp)? != ah[..4] { return None; }
        return Some(format!("{}|{}", hexs(&priv32), if comp { 1 } else { 0 }));
    }
    None
}

/// Paso 1 EC-multiply: código intermedio "passphrase..." de la contraseña.
/// lot<0 = sin lote/secuencia. None si algo falla.
pub fn intermediate(pass: &[u8], lot: i32, seq: i32) -> Option<String> {
    let use_lot = lot >= 0;
    if use_lot && (lot > 1048575 || seq < 0 || seq > 4095) { return None; }
    let mut owner = [0u8; 8];
    let mut passfactor = [0u8; 32];
    if !use_lot {
        let mut salt = [0u8; 8];
        getrandom::getrandom(&mut salt).ok()?;
        owner = salt;
        if !scrypt_n(pass, &salt, 14, 8, 8, &mut passfactor) { return None; }
    } else {
        let mut salt = [0u8; 4];
        getrandom::getrandom(&mut salt).ok()?;
        let ls = (lot as u32) * 4096 + seq as u32;
        owner[..4].copy_from_slice(&salt);
        owner[4] = ((ls >> 24) & 0xff) as u8;
        owner[5] = ((ls >> 16) & 0xff) as u8;
        owner[6] = ((ls >> 8) & 0xff) as u8;
        owner[7] = (ls & 0xff) as u8;
        let mut prefactor = [0u8; 32];
        if !scrypt_n(pass, &salt, 14, 8, 8, &mut prefactor) { return None; }
        let mut buf = [0u8; 40];
        buf[..32].copy_from_slice(&prefactor);
        buf[32..].copy_from_slice(&owner);
        passfactor = sha256d(&buf);
    }
    if !scalar::seckey_valida(&passfactor) { return None; }
    let passpoint = group::comprimir(&group::mul_g_be(&passfactor))?;
    let mut rec = vec![0x2C, 0xE9, 0xB3, 0xE1, 0xFF, 0x39, 0xE2, if use_lot { 0x51 } else { 0x53 }];
    rec.extend_from_slice(&owner);
    rec.extend_from_slice(&passpoint);
    Some(base58check_encode(&rec))
}

/// Paso 2 EC-multiply: de un código intermedio, genera una "6P..." nueva y su
/// dirección (sin la contraseña). Devuelve "6P...|direccion" o None.
pub fn generar_cifrada(inter: &str, comp: bool) -> Option<String> {
    let raw = base58_decode(inter)?;
    if raw.len() != 53 { return None; } // 49 + 4
    let chk = sha256d(&raw[..49]);
    if chk[..4] != raw[49..53] { return None; }
    let magic = [0x2C, 0xE9, 0xB3, 0xE1, 0xFF, 0x39, 0xE2];
    if raw[..7] != magic || !(raw[7] == 0x51 || raw[7] == 0x53) { return None; }
    let has_lot = raw[7] == 0x51;
    let owner = &raw[8..16];
    let mut passpoint = [0u8; 33];
    passpoint.copy_from_slice(&raw[16..49]);
    let pp_pt = group::descomprimir(&passpoint)?;
    // seedb aleatorio; factorb = sha256d(seedb); gen = factorb * passpoint
    let mut seedb = [0u8; 24];
    let mut gen = None;
    for _ in 0..8 {
        getrandom::getrandom(&mut seedb).ok()?;
        let factorb = sha256d(&seedb);
        if scalar::seckey_valida(&factorb) {
            let g = group::mul_afin_be(&factorb, &pp_pt);
            if !g.es_infinito() { gen = Some(g); break; }
        }
    }
    let gen = gen?;
    let pubser = if comp { group::comprimir(&gen)?.to_vec() } else { group::sin_comprimir(&gen)?.to_vec() };
    let address = address::p2pkh(&hash160(&pubser), false);
    let ah32 = sha256d(address.as_bytes());
    let ah = &ah32[..4];
    let mut salt = [0u8; 12];
    salt[..4].copy_from_slice(ah);
    salt[4..].copy_from_slice(owner);
    let mut dk = [0u8; 64];
    if !scrypt_n(&passpoint, &salt, 10, 1, 1, &mut dk) { return None; }
    let key = &dk[32..64];
    let mut block1 = [0u8; 16];
    for i in 0..16 { block1[i] = seedb[i] ^ dk[i]; }
    let enc1 = aes_enc(key, &block1);
    let mut block2 = [0u8; 16];
    for i in 0..8 { block2[i] = enc1[8 + i] ^ dk[16 + i]; }
    for i in 0..8 { block2[8 + i] = seedb[16 + i] ^ dk[24 + i]; }
    let enc2 = aes_enc(key, &block2);
    let mut out39 = Vec::with_capacity(39);
    out39.push(0x01);
    out39.push(0x43);
    out39.push((if comp { 0x20 } else { 0 }) | (if has_lot { 0x04 } else { 0 }));
    out39.extend_from_slice(ah);
    out39.extend_from_slice(owner);
    out39.extend_from_slice(&enc1[..8]);
    out39.extend_from_slice(&enc2);
    Some(format!("{}|{}", base58check_encode(&out39), address))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn hx(s: &str) -> [u8; 32] { let mut b = [0u8; 32]; for i in 0..32 { b[i] = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).unwrap(); } b }
    const PRIV: &str = "cbf4b9f70470856bb4f40f80b87edb90865997ffee6df315ab166d713af433a5";

    #[test]
    fn vector_no_ec() {
        // Vectores oficiales BIP38, passphrase "TestingOneTwoThree".
        let p = hx(PRIV);
        assert_eq!(cifrar(&p, b"TestingOneTwoThree", false).unwrap(),
            "6PRVWUbkzzsbcVac2qwfssoUJAN1Xhrg6bNk8J7Nzm5H7kxEbn2Nh2ZoGg");
        assert_eq!(cifrar(&p, b"TestingOneTwoThree", true).unwrap(),
            "6PYNKZ1EAgYgmQfmNVamxyXVWHzK5s6DGhwP4J5o44cvXdoY7sRzhtpUeo");
        assert_eq!(descifrar("6PRVWUbkzzsbcVac2qwfssoUJAN1Xhrg6bNk8J7Nzm5H7kxEbn2Nh2ZoGg", b"TestingOneTwoThree").unwrap(),
            format!("{PRIV}|0"));
        assert_eq!(descifrar("6PYNKZ1EAgYgmQfmNVamxyXVWHzK5s6DGhwP4J5o44cvXdoY7sRzhtpUeo", b"TestingOneTwoThree").unwrap(),
            format!("{PRIV}|1"));
        assert!(descifrar("6PRVWUbkzzsbcVac2qwfssoUJAN1Xhrg6bNk8J7Nzm5H7kxEbn2Nh2ZoGg", b"wrong").is_none());
    }

    #[test]
    fn ronda_ec_multiply() {
        // intermediate -> generar_cifrada -> descifrar recupera una clave válida.
        let inter = intermediate(b"correctpassword", -1, 0).unwrap();
        let salida = generar_cifrada(&inter, true).unwrap();
        let (six, addr) = salida.split_once('|').unwrap();
        let descifrado = descifrar(six, b"correctpassword").unwrap();
        let (phex, comp) = descifrado.split_once('|').unwrap();
        assert_eq!(comp, "1");
        // la clave recuperada reproduce la dirección que dio generar_cifrada
        let priv32 = hx(phex);
        let p33 = group::comprimir(&group::mul_g_be(&priv32)).unwrap();
        assert_eq!(address::p2pkh(&hash160(&p33), false), addr);
        // contraseña equivocada no descifra
        assert!(descifrar(six, b"nope").is_none());
    }
}
