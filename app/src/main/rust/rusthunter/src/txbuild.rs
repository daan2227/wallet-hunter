//! Construcción y firma de transacciones Bitcoin, portado de build_and_sign_tx
//! (hunter_jni.cpp). Soporta LEGACY (P2PKH), P2SH-P2WPKH, P2WPKH y P2TR, con
//! sighash legacy / BIP143 / BIP341 y firma ECDSA (RFC6979) o Schnorr (BIP340).

use crate::address::{self, CHARSET};
use crate::ec::{ecdsa, group, schnorr};
use crate::encoding::{base58_decode, wif_decode};
use crate::hashes::{hash160, sha256, sha256d, tagged_hash};
use crate::{bip32, bip39};

const TX_SEQUENCE: u32 = 0xFFFF_FFFD;
const MAX_SAT: i64 = 2_100_000_000_000_000;

fn u32le(v: u32) -> [u8; 4] { v.to_le_bytes() }
fn u64le(v: u64) -> [u8; 8] { v.to_le_bytes() }
fn varint(v: u64) -> Vec<u8> {
    if v < 0xfd { vec![v as u8] }
    else if v <= 0xffff { vec![0xfd, (v & 0xff) as u8, (v >> 8) as u8] }
    else if v <= 0xffff_ffff { let mut o = vec![0xfe]; o.extend_from_slice(&(v as u32).to_le_bytes()); o }
    else { let mut o = vec![0xff]; o.extend_from_slice(&v.to_le_bytes()); o }
}
fn rev(b: &[u8]) -> Vec<u8> { let mut v = b.to_vec(); v.reverse(); v }
fn hexs(b: &[u8]) -> String { let mut s = String::with_capacity(b.len() * 2); for &x in b { s.push_str(&format!("{x:02x}")); } s }
fn de_hex(s: &str) -> Option<Vec<u8>> { crate::sweep::de_hex(s) }

// ── JSON mínimo (idéntico a json_find_key/json_str/json_int) ──────────────────
fn json_find_key(j: &str, key: &str) -> Option<usize> {
    let b = j.as_bytes();
    let k: Vec<u8> = { let mut v = vec![b'"']; v.extend_from_slice(key.as_bytes()); v.push(b'"'); v };
    let mut depth = 0i32;
    let mut instr = false;
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if instr {
            if c == b'\\' { i += 2; continue; }
            if c == b'"' { instr = false; }
            i += 1;
            continue;
        }
        if c == b'"' {
            if depth == 1 && b[i..].starts_with(&k[..]) {
                let mut p = i + k.len();
                while p < b.len() && (b[p] == b' ' || b[p] == b'\t') { p += 1; }
                if p < b.len() && b[p] == b':' {
                    p += 1;
                    while p < b.len() && (b[p] == b' ' || b[p] == b'\t') { p += 1; }
                    return Some(p);
                }
            }
            instr = true;
            i += 1;
            continue;
        }
        if c == b'{' || c == b'[' { depth += 1; }
        else if c == b'}' || c == b']' { depth -= 1; }
        i += 1;
    }
    None
}
fn json_str(j: &str, key: &str) -> String {
    let b = j.as_bytes();
    let p = match json_find_key(j, key) { Some(p) if p < b.len() && b[p] == b'"' => p + 1, _ => return String::new() };
    let mut out = Vec::new();
    let mut p = p;
    while p < b.len() && b[p] != b'"' {
        if b[p] == b'\\' && p + 1 < b.len() { out.push(b[p + 1]); p += 2; } else { out.push(b[p]); p += 1; }
    }
    String::from_utf8_lossy(&out).into_owned()
}
fn json_int(j: &str, key: &str) -> i64 {
    let b = j.as_bytes();
    let mut p = match json_find_key(j, key) { Some(p) => p, None => return 0 };
    let mut neg = false;
    if p < b.len() && (b[p] == b'-' || b[p] == b'+') { neg = b[p] == b'-'; p += 1; }
    let mut v: i64 = 0;
    while p < b.len() && b[p].is_ascii_digit() { v = v.wrapping_mul(10).wrapping_add((b[p] - b'0') as i64); p += 1; }
    if neg { -v } else { v }
}

// ── Dirección de destino -> scriptPubKey (addr_decode.h) ──────────────────────
fn b58check25(a: &str) -> Option<[u8; 25]> {
    let n = a.len();
    if n < 26 || n > 35 { return None; }
    let raw = base58_decode(a)?;
    if raw.len() > 25 { return None; }
    let mut r = [0u8; 25];
    r[25 - raw.len()..].copy_from_slice(&raw);
    let unos = a.bytes().take_while(|&c| c == b'1').count();
    let ceros = r.iter().take_while(|&&c| c == 0).count();
    if unos != ceros { return None; }
    let h = sha256d(&r[..21]);
    if h[..4] != r[21..25] { return None; }
    Some(r)
}
fn segwit_decode(a: &str, red: i32) -> Option<(u8, Vec<u8>)> {
    let n = a.len();
    if n < 14 || n > 90 { return None; }
    let (mut has_u, mut has_l) = (false, false);
    for c in a.bytes() {
        if c < 33 || c > 126 { return None; }
        if c.is_ascii_uppercase() { has_u = true; }
        if c.is_ascii_lowercase() { has_l = true; }
    }
    if has_u && has_l { return None; }
    let s = a.to_ascii_lowercase();
    let sb = s.as_bytes();
    let sep = sb.iter().rposition(|&c| c == b'1')?;
    let hl = sep;
    let es_test = match &s[..hl] { "bc" => 0, "tb" => 1, _ => return None };
    if red >= 0 && red != es_test { return None; }
    let dl = n - hl - 1;
    if dl < 7 { return None; }
    let mut v: Vec<u8> = Vec::new();
    for &c in &sb[..hl] { v.push(c >> 5); }
    v.push(0);
    for &c in &sb[..hl] { v.push(c & 31); }
    let dstart = v.len();
    for i in 0..dl {
        let c = sb[sep + 1 + i];
        let p = CHARSET.iter().position(|&x| x == c)? as u8;
        v.push(p);
    }
    let pm = address::polymod(&v);
    let ver = v[dstart];
    if ver > 16 { return None; }
    if (ver == 0 && pm != 1) || (ver != 0 && pm != 0x2bc830a3) { return None; }
    let d = &v[dstart + 1..v.len() - 6];
    let mut prog = Vec::new();
    let mut acc = 0u32;
    let mut bits = 0i32;
    for &x in d {
        acc = (acc << 5) | x as u32;
        bits += 5;
        while bits >= 8 { bits -= 8; prog.push(((acc >> bits) & 0xff) as u8); }
    }
    if bits >= 5 || (acc << (8 - bits)) & 0xff != 0 { return None; }
    let o = prog.len();
    if o < 2 || o > 40 { return None; }
    if ver == 0 && o != 20 && o != 32 { return None; }
    if ver == 1 && o != 32 { return None; }
    Some((ver, prog))
}
fn addr_to_spk(a: &str, red: i32) -> Option<Vec<u8>> {
    if a.is_empty() { return None; }
    if let Some((ver, prog)) = segwit_decode(a, red) {
        let mut spk = vec![if ver == 0 { 0x00 } else { 0x50 + ver }, prog.len() as u8];
        spk.extend_from_slice(&prog);
        return Some(spk);
    }
    let r = b58check25(a)?;
    let vb = r[0];
    let main = vb == 0x00 || vb == 0x05;
    let test = vb == 0x6f || vb == 0xc4;
    if !(main || test) { return None; }
    if red == 0 && !main { return None; }
    if red == 1 && !test { return None; }
    let mut spk = Vec::new();
    if vb == 0x00 || vb == 0x6f {
        spk.extend_from_slice(&[0x76, 0xa9, 0x14]);
        spk.extend_from_slice(&r[1..21]);
        spk.extend_from_slice(&[0x88, 0xac]);
    } else {
        spk.extend_from_slice(&[0xa9, 0x14]);
        spk.extend_from_slice(&r[1..21]);
        spk.push(0x87);
    }
    Some(spk)
}
fn op_return_spk(hexdata: &str) -> Option<Vec<u8>> {
    if hexdata.is_empty() || hexdata.len() % 2 != 0 || hexdata.len() / 2 > 80 { return None; }
    let b = de_hex(hexdata)?;
    let mut s = vec![0x6a];
    if b.len() <= 75 { s.push(b.len() as u8); } else { s.push(0x4c); s.push(b.len() as u8); }
    s.extend_from_slice(&b);
    Some(s)
}

#[derive(PartialEq, Clone, Copy)]
enum Sp { Legacy, P2shP2wpkh, P2wpkh, P2tr }

fn pub33_de(key: &[u8; 32]) -> Option<[u8; 33]> { group::comprimir(&group::mul_g_be(key)) }
fn h160_de_pub(pub_ser: &[u8]) -> [u8; 20] { hash160(pub_ser) }

/// spk de cambio para una clave derivada, según el tipo de gasto.
fn spk_de_clave(key: &[u8; 32], stype: Sp) -> Option<Vec<u8>> {
    match stype {
        Sp::P2tr => {
            let p = pub33_de(key)?;
            let mut x = [0u8; 32];
            x.copy_from_slice(&p[1..33]);
            let tw = address::taproot_salida_xonly(&x)?;
            let mut s = vec![0x51, 0x20];
            s.extend_from_slice(&tw);
            Some(s)
        }
        Sp::P2wpkh => {
            let h = h160_de_pub(&pub33_de(key)?);
            let mut s = vec![0x00, 0x14];
            s.extend_from_slice(&h);
            Some(s)
        }
        Sp::P2shP2wpkh => {
            let h = h160_de_pub(&pub33_de(key)?);
            let mut rd = vec![0x00, 0x14];
            rd.extend_from_slice(&h);
            let rh = hash160(&rd);
            let mut s = vec![0xa9, 0x14];
            s.extend_from_slice(&rh);
            s.push(0x87);
            Some(s)
        }
        Sp::Legacy => {
            let h = h160_de_pub(&pub33_de(key)?);
            let mut s = vec![0x76, 0xa9, 0x14];
            s.extend_from_slice(&h);
            s.extend_from_slice(&[0x88, 0xac]);
            Some(s)
        }
    }
}

struct Utxo { txid: String, vout: u32, amount: i64 }
struct Salida { spk: Vec<u8>, valor: i64 }

/// Construye y firma la transacción descrita en el JSON. Hex o "ERROR:...".
pub fn build_and_sign_tx(req: &str) -> String {
    let path = json_str(req, "path");
    let mnemonic = json_str(req, "mnemonic");
    let lt = json_int(req, "locktime");
    let locktime: u32 = if lt > 0 && lt < 500_000_000 { lt as u32 } else { 0 };

    let ruta_tipo: String = path.chars().map(|c| if c == 'h' || c == 'H' { '\'' } else { c }).collect();
    let empieza = |p: &str| ruta_tipo.starts_with(p);
    let mut stype = if empieza("m/86'/") { Sp::P2tr }
        else if empieza("m/84'/") { Sp::P2wpkh }
        else if empieza("m/49'/") { Sp::P2shP2wpkh }
        else { Sp::Legacy };
    let red_testnet = json_int(req, "testnet") == 1;

    // Clave: de WIF o de seed+ruta
    let wif = json_str(req, "wif");
    let key: [u8; 32];
    let mut wif_comp = true;
    let mut seed = [0u8; 64];
    if !wif.is_empty() {
        match wif_decode(&wif, red_testnet) {
            Some((k, c)) if crate::ec::scalar::seckey_valida(&k) => { key = k; wif_comp = c; }
            _ => return "ERROR:bad_wif".into(),
        }
        stype = match json_str(req, "wif_tipo").as_str() {
            "p2wpkh" => Sp::P2wpkh,
            "p2sh" => Sp::P2shP2wpkh,
            "p2tr" => Sp::P2tr,
            _ => Sp::Legacy,
        };
        if stype != Sp::Legacy && !wif_comp { return "ERROR:segwit_needs_compressed_wif".into(); }
    } else {
        seed = bip39::semilla_de_frase(&mnemonic);
        let p = if path.is_empty() { "m/44'/0'/0'/0/0" } else { &path };
        match bip32::derive_path(&seed, p) {
            Some(k) if crate::ec::scalar::seckey_valida(&k) => key = k,
            _ => return "ERROR:bad_path".into(),
        }
    }
    let is_segwit = matches!(stype, Sp::P2wpkh | Sp::P2shP2wpkh);

    let pub33 = match pub33_de(&key) { Some(p) => p, None => return "ERROR:bad_path".into() };
    let mut h160 = hash160(&pub33);
    // pública que se usa (sin comprimir si la WIF lo es)
    let (pub_uso, pub_uso_len): (Vec<u8>, usize) = if !wif.is_empty() && !wif_comp {
        let full = match group::sin_comprimir(&group::mul_g_be(&key)) { Some(p) => p, None => return "ERROR:bad_wif".into() };
        h160 = hash160(&full);
        (full.to_vec(), 65)
    } else {
        (pub33.to_vec(), 33)
    };

    // redeemScript BIP49 y su hash
    let mut redeem = vec![0x00, 0x14];
    redeem.extend_from_slice(&h160);
    let redeem_h160 = hash160(&redeem);

    // Taproot: clave de salida ajustada
    let mut tr_xonly = [0u8; 32];
    if stype == Sp::P2tr {
        let mut x = [0u8; 32];
        x.copy_from_slice(&pub33[1..33]);
        match address::taproot_salida_xonly(&x) { Some(t) => tr_xonly = t, None => return "ERROR:taproot_key".into() }
    }

    // scriptPubKey de la entrada que se gasta
    let spk_me: Vec<u8> = match stype {
        Sp::P2tr => { let mut s = vec![0x51, 0x20]; s.extend_from_slice(&tr_xonly); s }
        Sp::P2wpkh => { let mut s = vec![0x00, 0x14]; s.extend_from_slice(&h160); s }
        Sp::P2shP2wpkh => { let mut s = vec![0xa9, 0x14]; s.extend_from_slice(&redeem_h160); s.push(0x87); s }
        Sp::Legacy => { let mut s = vec![0x76, 0xa9, 0x14]; s.extend_from_slice(&h160); s.extend_from_slice(&[0x88, 0xac]); s }
    };

    // UTXOs
    let mut utxos: Vec<Utxo> = Vec::new();
    if let Some(ap) = json_find_key(req, "utxos") {
        let rb = req.as_bytes();
        if ap < rb.len() && rb[ap] == b'[' {
            let mut p = ap + 1;
            while p < rb.len() && rb[p] != b']' {
                let ob = match req[p..].find('{') { Some(x) => p + x, None => break };
                let cb = match req[ob..].find('}') { Some(x) => ob + x, None => break };
                let u = &req[ob..=cb];
                utxos.push(Utxo { txid: json_str(u, "txid"), vout: json_int(u, "vout") as u32, amount: json_int(u, "amount") });
                p = cb + 1;
            }
        }
    }

    // Salidas
    let mut salidas: Vec<Salida> = Vec::new();
    let to_addr = json_str(req, "to");
    let send_sat = json_int(req, "amount");
    if let Some(op) = json_find_key(req, "outputs") {
        let rb = req.as_bytes();
        if op < rb.len() && rb[op] == b'[' {
            let mut p = op + 1;
            while p < rb.len() && rb[p] != b']' {
                let ob = match req[p..].find('{') { Some(x) => p + x, None => break };
                let cb = match req[ob..].find('}') { Some(x) => ob + x, None => break };
                let o = &req[ob..=cb];
                let dato = json_str(o, "data");
                let sa = if !dato.is_empty() {
                    match op_return_spk(&dato) { Some(s) => Salida { spk: s, valor: 0 }, None => return "ERROR:bad_to_address".into() }
                } else {
                    match addr_to_spk(&json_str(o, "to"), if red_testnet { 1 } else { 0 }) {
                        Some(s) => Salida { spk: s, valor: json_int(o, "amount") },
                        None => return "ERROR:bad_to_address".into(),
                    }
                };
                if sa.valor < 0 { return "ERROR:invalid_params".into(); }
                salidas.push(sa);
                p = cb + 1;
            }
        }
    } else if !to_addr.is_empty() {
        match addr_to_spk(&to_addr, if red_testnet { 1 } else { 0 }) {
            Some(s) => salidas.push(Salida { spk: s, valor: send_sat }),
            None => return "ERROR:bad_to_address".into(),
        }
    }

    let fee_sat = json_int(req, "fee");
    if fee_sat < 0 || fee_sat > MAX_SAT { return "ERROR:invalid_params".into(); }
    let mut send_total: i64 = 0;
    for sa in &salidas {
        let es_datos = !sa.spk.is_empty() && sa.spk[0] == 0x6a;
        if sa.valor < 0 || (sa.valor == 0 && !es_datos) || sa.valor > MAX_SAT { return "ERROR:invalid_params".into(); }
        send_total += sa.valor;
        if send_total > MAX_SAT { return "ERROR:invalid_params".into(); }
    }
    if utxos.is_empty() || salidas.is_empty() || send_total <= 0 { return "ERROR:invalid_params".into(); }
    let mut total_in: i64 = 0;
    for u in &utxos {
        if u.amount < 0 || u.amount > MAX_SAT || u.txid.len() != 64 { return "ERROR:invalid_params".into(); }
        total_in += u.amount;
        if total_in > MAX_SAT { return "ERROR:invalid_params".into(); }
    }
    let change = total_in - send_total - fee_sat;
    if change < 0 { return "ERROR:insufficient_funds".into(); }
    let mut dust = json_int(req, "dust");
    if dust <= 0 { dust = 546; }
    let has_change = change > dust;

    // Dirección de cambio
    let mut spk_change = spk_me.clone();
    let change_path = if wif.is_empty() { json_str(req, "change_path") } else { String::new() };
    if has_change && !change_path.is_empty() {
        match bip32::derive_path(&seed, &change_path) {
            Some(ch) => { if let Some(s) = spk_de_clave(&ch, stype) { spk_change = s; } }
            None => return "ERROR:bad_change_path".into(),
        }
    }

    // outputs serializados
    let mut outs = Vec::new();
    for sa in &salidas {
        outs.extend_from_slice(&u64le(sa.valor as u64));
        outs.extend_from_slice(&varint(sa.spk.len() as u64));
        outs.extend_from_slice(&sa.spk);
    }
    if has_change {
        outs.extend_from_slice(&u64le(change as u64));
        outs.extend_from_slice(&varint(spk_change.len() as u64));
        outs.extend_from_slice(&spk_change);
    }
    let n_outs = salidas.len() + if has_change { 1 } else { 0 };

    // Sin firmar (PSBT base)
    if json_int(req, "unsigned") == 1 {
        let mut u = Vec::new();
        u.extend_from_slice(&u32le(1));
        u.extend_from_slice(&varint(utxos.len() as u64));
        for ut in &utxos {
            u.extend_from_slice(&rev(&de_hex(&ut.txid).unwrap_or_default()));
            u.extend_from_slice(&u32le(ut.vout));
            u.push(0x00);
            u.extend_from_slice(&u32le(TX_SEQUENCE));
        }
        u.extend_from_slice(&varint(n_outs as u64));
        u.extend_from_slice(&outs);
        u.extend_from_slice(&u32le(locktime));
        return hexs(&u);
    }

    // ── P2TR (BIP341, keypath, SIGHASH_DEFAULT) ──
    if stype == Sp::P2tr {
        let mut prevouts = Vec::new();
        let mut amounts = Vec::new();
        let mut spks = Vec::new();
        let mut seqs = Vec::new();
        for u in &utxos {
            prevouts.extend_from_slice(&rev(&de_hex(&u.txid).unwrap_or_default()));
            prevouts.extend_from_slice(&u32le(u.vout));
            amounts.extend_from_slice(&u64le(u.amount as u64));
            spks.extend_from_slice(&varint(spk_me.len() as u64));
            spks.extend_from_slice(&spk_me);
            seqs.extend_from_slice(&u32le(TX_SEQUENCE));
        }
        let (shp, sha, shs, shq, sho) = (sha256(&prevouts), sha256(&amounts), sha256(&spks), sha256(&seqs), sha256(&outs));
        let mut sigs: Vec<Vec<u8>> = Vec::new();
        for ii in 0..utxos.len() {
            let mut m = Vec::new();
            m.push(0x00); // epoch
            m.push(0x00); // hash_type
            m.extend_from_slice(&u32le(1));
            m.extend_from_slice(&u32le(locktime));
            m.extend_from_slice(&shp); m.extend_from_slice(&sha); m.extend_from_slice(&shs); m.extend_from_slice(&shq);
            m.extend_from_slice(&sho);
            m.push(0x00); // spend_type
            m.extend_from_slice(&u32le(ii as u32));
            let sighash = tagged_hash(b"TapSighash", &m);
            let (sig, _) = match schnorr::sign_taproot_keypath(&key, &sighash) { Some(v) => v, None => return "ERROR:schnorr_sign".into() };
            sigs.push(sig.to_vec());
        }
        let mut tx = Vec::new();
        tx.extend_from_slice(&u32le(1));
        tx.push(0x00); tx.push(0x01);
        tx.extend_from_slice(&varint(utxos.len() as u64));
        for u in &utxos {
            tx.extend_from_slice(&rev(&de_hex(&u.txid).unwrap_or_default()));
            tx.extend_from_slice(&u32le(u.vout));
            tx.push(0x00);
            tx.extend_from_slice(&u32le(TX_SEQUENCE));
        }
        tx.extend_from_slice(&varint(n_outs as u64));
        tx.extend_from_slice(&outs);
        for s in &sigs {
            tx.push(0x01);
            tx.extend_from_slice(&varint(s.len() as u64));
            tx.extend_from_slice(s);
        }
        tx.extend_from_slice(&u32le(locktime));
        return hexs(&tx);
    }

    // ── SegWit (BIP143): P2WPKH y P2SH-P2WPKH ──
    if is_segwit {
        let mut all_prevouts = Vec::new();
        let mut all_seq = Vec::new();
        for u in &utxos {
            all_prevouts.extend_from_slice(&rev(&de_hex(&u.txid).unwrap_or_default()));
            all_prevouts.extend_from_slice(&u32le(u.vout));
        }
        for _ in 0..utxos.len() { all_seq.extend_from_slice(&u32le(TX_SEQUENCE)); }
        let h_prevouts = sha256d(&all_prevouts);
        let h_sequence = sha256d(&all_seq);
        let h_outputs = sha256d(&outs);
        let mut sigs: Vec<Vec<u8>> = Vec::new();
        for ii in 0..utxos.len() {
            let mut sc = vec![0x76, 0xa9, 0x14];
            sc.extend_from_slice(&h160);
            sc.extend_from_slice(&[0x88, 0xac]);
            let mut pre = Vec::new();
            pre.extend_from_slice(&u32le(1));
            pre.extend_from_slice(&h_prevouts);
            pre.extend_from_slice(&h_sequence);
            pre.extend_from_slice(&rev(&de_hex(&utxos[ii].txid).unwrap_or_default()));
            pre.extend_from_slice(&u32le(utxos[ii].vout));
            pre.extend_from_slice(&varint(sc.len() as u64));
            pre.extend_from_slice(&sc);
            pre.extend_from_slice(&u64le(utxos[ii].amount as u64));
            pre.extend_from_slice(&u32le(TX_SEQUENCE));
            pre.extend_from_slice(&h_outputs);
            pre.extend_from_slice(&u32le(locktime));
            pre.extend_from_slice(&u32le(1)); // SIGHASH_ALL
            let hash = sha256d(&pre);
            let (r, s, _) = match ecdsa::sign(&key, &hash) { Some(v) => v, None => return "ERROR:sign".into() };
            let mut sig = ecdsa::der(&r, &s);
            sig.push(0x01);
            sigs.push(sig);
        }
        let mut tx = Vec::new();
        tx.extend_from_slice(&u32le(1));
        tx.push(0x00); tx.push(0x01);
        tx.extend_from_slice(&varint(utxos.len() as u64));
        let mut ssig: Vec<u8> = Vec::new();
        if stype == Sp::P2shP2wpkh { ssig.push(redeem.len() as u8); ssig.extend_from_slice(&redeem); }
        for u in &utxos {
            tx.extend_from_slice(&rev(&de_hex(&u.txid).unwrap_or_default()));
            tx.extend_from_slice(&u32le(u.vout));
            tx.extend_from_slice(&varint(ssig.len() as u64));
            tx.extend_from_slice(&ssig);
            tx.extend_from_slice(&u32le(TX_SEQUENCE));
        }
        tx.extend_from_slice(&varint(n_outs as u64));
        tx.extend_from_slice(&outs);
        for s in &sigs {
            tx.push(0x02);
            tx.extend_from_slice(&varint(s.len() as u64));
            tx.extend_from_slice(s);
            tx.push(33);
            tx.extend_from_slice(&pub33);
        }
        tx.extend_from_slice(&u32le(locktime));
        return hexs(&tx);
    }

    // ── Legacy P2PKH ──
    let mut sigs: Vec<Vec<u8>> = Vec::new();
    for ii in 0..utxos.len() {
        let mut pre = Vec::new();
        pre.extend_from_slice(&u32le(1));
        pre.extend_from_slice(&varint(utxos.len() as u64));
        for (j, u) in utxos.iter().enumerate() {
            pre.extend_from_slice(&rev(&de_hex(&u.txid).unwrap_or_default()));
            pre.extend_from_slice(&u32le(u.vout));
            if j == ii { pre.extend_from_slice(&varint(spk_me.len() as u64)); pre.extend_from_slice(&spk_me); }
            else { pre.push(0x00); }
            pre.extend_from_slice(&u32le(TX_SEQUENCE));
        }
        pre.extend_from_slice(&varint(n_outs as u64));
        pre.extend_from_slice(&outs);
        pre.extend_from_slice(&u32le(locktime));
        pre.extend_from_slice(&u32le(1));
        let hash = sha256d(&pre);
        let (r, s, _) = match ecdsa::sign(&key, &hash) { Some(v) => v, None => return "ERROR:sign".into() };
        let mut der = ecdsa::der(&r, &s);
        der.push(0x01);
        let mut ss = Vec::new();
        ss.push((der.len()) as u8);
        ss.extend_from_slice(&der);
        ss.push(pub_uso_len as u8);
        ss.extend_from_slice(&pub_uso);
        sigs.push(ss);
    }
    let mut tx = Vec::new();
    tx.extend_from_slice(&u32le(1));
    tx.extend_from_slice(&varint(utxos.len() as u64));
    for (i, u) in utxos.iter().enumerate() {
        tx.extend_from_slice(&rev(&de_hex(&u.txid).unwrap_or_default()));
        tx.extend_from_slice(&u32le(u.vout));
        tx.extend_from_slice(&varint(sigs[i].len() as u64));
        tx.extend_from_slice(&sigs[i]);
        tx.extend_from_slice(&u32le(TX_SEQUENCE));
    }
    tx.extend_from_slice(&varint(n_outs as u64));
    tx.extend_from_slice(&outs);
    tx.extend_from_slice(&u32le(locktime));
    hexs(&tx)
}

#[cfg(test)]
mod tests {
    use super::build_and_sign_tx;

    #[test]
    fn tx_p2wpkh() {
        let req = r#"{"mnemonic":"abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about","to":"bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu","amount":50000,"fee":1000,"utxos":[{"txid":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","vout":0,"amount":100000}],"testnet":0,"dust":546,"locktime":0,"path":"m/84'/0'/0'/0/0","change_path":"m/84'/0'/0'/1/0"}"#;
        assert_eq!(build_and_sign_tx(req), "01000000000101aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0000000000fdffffff0250c3000000000000160014c0cebcd6c3d3ca8c75dc5ec62ebe55330ef910e268bf0000000000001600143e34985dca6fddc9fb369940e4c7d8e2873f529c0247304402200c28bf712a217ccd6b15c72b658d365d181de93b699c78155725970f28ef5708022064e095ccace542516989542ba817f7b217d1fd793a3f14f0ea6b29d100d0bdb301210330d54fd0dd420a6e5f8d3624f5f3482cae350f79d5f0753bf5beef9c2d91af3c00000000");
    }

    #[test]
    fn tx_unsigned() {
        let req = r#"{"mnemonic":"abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about","to":"bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu","amount":50000,"fee":1000,"utxos":[{"txid":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","vout":0,"amount":100000}],"testnet":0,"dust":546,"locktime":0,"path":"m/84'/0'/0'/0/0","change_path":"m/84'/0'/0'/1/0","unsigned":1}"#;
        assert_eq!(build_and_sign_tx(req), "0100000001aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0000000000fdffffff0250c3000000000000160014c0cebcd6c3d3ca8c75dc5ec62ebe55330ef910e268bf0000000000001600143e34985dca6fddc9fb369940e4c7d8e2873f529c00000000");
    }

    #[test]
    fn tx_p2tr() {
        let req = r#"{"mnemonic":"abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about","to":"bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu","amount":50000,"fee":1000,"utxos":[{"txid":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","vout":0,"amount":100000}],"testnet":0,"dust":546,"locktime":0,"path":"m/86'/0'/0'/0/0","change_path":"m/86'/0'/0'/1/0"}"#;
        assert_eq!(build_and_sign_tx(req), "01000000000101aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0000000000fdffffff0250c3000000000000160014c0cebcd6c3d3ca8c75dc5ec62ebe55330ef910e268bf000000000000225120882d74e5d0572d5a816cef0041a96b6c1de832f6f9676d9605c44d5e9a97d3dc0140cc53c0646fb43fc5a85a36928f61866013b282939d8161272c2e52af8b352006dae9b29621e3f4fbe2ca3237623ecbd5c9cf7013fb7f0fa755bfb93aa48d87e200000000");
    }

    #[test]
    fn tx_legacy() {
        let req = r#"{"mnemonic":"abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about","to":"bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu","amount":50000,"fee":1000,"utxos":[{"txid":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","vout":0,"amount":100000}],"testnet":0,"dust":546,"locktime":0,"path":"m/44'/0'/0'/0/0","change_path":"m/44'/0'/0'/1/0"}"#;
        assert_eq!(build_and_sign_tx(req), "0100000001aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa000000006b483045022100afd9783876d3b2aafa0a006f57e22b91dcd4ff8178204c8ad183e4cb473f9d960220301b8791ef615bbb6cc8ad5230b79bbbd90fe100174798a1c37f42ba4819b642012103aaeb52dd7494c361049de67cc680e83ebcbbbdbeb13637d92cd845f70308af5efdffffff0250c3000000000000160014c0cebcd6c3d3ca8c75dc5ec62ebe55330ef910e268bf0000000000001976a914bae93c8e7fb682422d24780b1a12a550eff428f288ac00000000");
    }

    #[test]
    fn tx_p2sh() {
        let req = r#"{"mnemonic":"abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about","to":"bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu","amount":50000,"fee":1000,"utxos":[{"txid":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","vout":0,"amount":100000}],"testnet":0,"dust":546,"locktime":0,"path":"m/49'/0'/0'/0/0","change_path":"m/49'/0'/0'/1/0"}"#;
        assert_eq!(build_and_sign_tx(req), "01000000000101aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0000000017160014f990679acafe25c27615373b40bf22446d24ff44fdffffff0250c3000000000000160014c0cebcd6c3d3ca8c75dc5ec62ebe55330ef910e268bf00000000000017a9141cc1e09a63d1ae795a7130e099b28a0b1d8e4fae8702483045022100d660e2313d1186fc1c8615cf528e8ae14b98da697b09151cdf462492a2fef94b02205bc4d82bbad68a86efdfd9b7452b137bf9cd736c42572f6ec1cd53ca6bf45fd00121039b3b694b8fc5b5e07fb069c783cac754f5d38c3e08bed1960e31fdb1dda35c2400000000");
    }

}

