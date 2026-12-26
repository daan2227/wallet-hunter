//! Transacciones y bloques (tx_btc.h): txid (con o sin testigo), raíz de Merkle
//! con detección de mutación (CVE-2012-2459) y lectura/validación del bloque.

use super::cabecera::dsha;
use super::lector::Lector;
use super::R;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct EntradaTx {
    pub txid: [u8; 32],
    pub vout: u32,
}
pub struct SalidaTx {
    pub valor: u64,
    pub spk: Vec<u8>,
}
pub struct TxBloque {
    pub txid: [u8; 32], // orden interno
    pub entradas: Vec<EntradaTx>,
    pub salidas: Vec<SalidaTx>,
    pub coinbase: bool,
}

/// Raíz de Merkle (orden interno). `mutada` se pone si algún nivel tiene dos
/// hashes contiguos iguales en una posición par.
pub fn raiz_merkle(mut nivel: Vec<[u8; 32]>) -> ([u8; 32], bool) {
    let mut mutada = false;
    if nivel.is_empty() {
        return ([0u8; 32], false);
    }
    while nivel.len() > 1 {
        let mut i = 0;
        while i + 1 < nivel.len() {
            if nivel[i] == nivel[i + 1] {
                mutada = true;
            }
            i += 2;
        }
        if nivel.len() & 1 == 1 {
            nivel.push(*nivel.last().unwrap());
        }
        let mut sig = Vec::with_capacity(nivel.len() / 2);
        let mut j = 0;
        while j < nivel.len() {
            let mut b = [0u8; 64];
            b[..32].copy_from_slice(&nivel[j]);
            b[32..].copy_from_slice(&nivel[j + 1]);
            sig.push(dsha(&b));
            j += 2;
        }
        nivel = sig;
    }
    (nivel[0], mutada)
}

/// Lee una transacción (con o sin testigo) y calcula su txid.
pub fn leer_una_tx(r: &mut Lector) -> R<TxBloque> {
    let mut entradas = Vec::new();
    let mut salidas = Vec::new();
    let ini = r.pos;
    r.u32()?; // versión
    if r.pos + 2 <= r.n() && r.p[r.pos] == 0x00 && r.p[r.pos + 1] == 0x01 {
        r.pos += 2;
    }
    let segwit = r.pos - ini == 6;
    let ini_vin = r.pos;
    let nin = r.varint()?;
    if nin == 0 {
        return Err("transacción sin entradas".into());
    }
    if nin > (r.n() - r.pos) as u64 {
        return Err("demasiadas entradas".into());
    }
    for _ in 0..nin {
        r.need(36)?;
        let mut txid = [0u8; 32];
        txid.copy_from_slice(&r.p[r.pos..r.pos + 32]);
        r.pos += 32;
        let vout = r.u32()?;
        let l = r.varint()?;
        r.saltar(l)?; // scriptSig
        r.u32()?; // secuencia
        entradas.push(EntradaTx { txid, vout });
    }
    let nout = r.varint()?;
    if nout > (r.n() - r.pos) as u64 {
        return Err("demasiadas salidas".into());
    }
    for _ in 0..nout {
        let valor = r.u64()?;
        let l = r.varint()?;
        let spk = r.bytes(l)?;
        salidas.push(SalidaTx { valor, spk });
    }
    let fin_vout = r.pos;
    if segwit {
        for _ in 0..nin {
            let items = r.varint()?;
            if items > (r.n() - r.pos) as u64 {
                return Err("testigo imposible".into());
            }
            for _ in 0..items {
                let l = r.varint()?;
                r.saltar(l)?;
            }
        }
    }
    r.need(4)?;
    let lock = r.pos;
    r.pos += 4;
    // txid: versión + entradas/salidas + locktime, sin marcador ni testigo.
    let mut sin = Vec::with_capacity(4 + (fin_vout - ini_vin) + 4);
    sin.extend_from_slice(&r.p[ini..ini + 4]);
    sin.extend_from_slice(&r.p[ini_vin..fin_vout]);
    sin.extend_from_slice(&r.p[lock..lock + 4]);
    let txid = dsha(&sin);
    let coinbase =
        entradas.len() == 1 && entradas[0].txid == [0u8; 32] && entradas[0].vout == 0xffff_ffff;
    Ok(TxBloque {
        txid,
        entradas,
        salidas,
        coinbase,
    })
}

/// Una transacción suelta, entera: sin bytes de más.
pub fn leer_tx(raw: &[u8]) -> R<TxBloque> {
    let mut r = Lector::new(raw);
    let t = leer_una_tx(&mut r)?;
    if r.pos != r.n() {
        return Err("bytes sobrantes tras la transacción".into());
    }
    Ok(t)
}

/// Lee las transacciones de un bloque. Error si está mal formado, si no tiene
/// exactamente una coinbase al principio, o si sobran bytes.
pub fn leer_bloque(bloque: &[u8]) -> R<Vec<TxBloque>> {
    if bloque.len() < 81 {
        return Err("bloque corto".into());
    }
    let mut r = Lector::new(bloque);
    r.saltar(80)?;
    let ntx = r.varint()?;
    if ntx == 0 || ntx > ((bloque.len() - 81) / 10 + 1) as u64 {
        return Err("número de transacciones imposible".into());
    }
    let mut txs = Vec::new();
    for _ in 0..ntx {
        txs.push(leer_una_tx(&mut r)?);
    }
    if r.pos != r.n() {
        return Err("bytes sobrantes tras el bloque".into());
    }
    if !txs[0].coinbase {
        return Err("la primera transacción no es coinbase".into());
    }
    for t in &txs[1..] {
        if t.coinbase {
            return Err("coinbase repetida".into());
        }
    }
    Ok(txs)
}

/// ¿La raíz de Merkle de las transacciones es la de la cabecera? Y no mutada.
pub fn merkle_valido(bloque: &[u8], txs: &[TxBloque]) -> bool {
    let hs: Vec<[u8; 32]> = txs.iter().map(|t| t.txid).collect();
    let (raiz, mutada) = raiz_merkle(hs);
    !mutada && bloque.len() >= 68 && raiz[..] == bloque[36..68]
}

#[cfg(test)]
mod tests {
    use super::super::lector::scripts_de_salida;
    use super::*;
    fn hx(s: &str) -> Vec<u8> {
        crate::sweep::de_hex(s).unwrap()
    }

    // Bloque génesis completo (cabecera + la coinbase).
    fn genesis_block() -> Vec<u8> {
        hx(concat!(
            "0100000000000000000000000000000000000000000000000000000000000000",
            "000000003ba3edfd7a7b12b27ac72c3e67768f617fc81bc3888a51323a9fb8aa",
            "4b1e5e4a29ab5f49ffff001d1dac2b7c01010000000100000000000000000000",
            "00000000000000000000000000000000000000000000ffffffff4d04ffff001d",
            "0104455468652054696d65732030332f4a616e2f32303039204368616e63656c",
            "6c6f72206f6e206272696e6b206f66207365636f6e64206261696c6f75742066",
            "6f722062616e6b73ffffffff0100f2052a01000000434104678afdb0fe554827",
            "1967f1a67130b7105cd6a828e03909a67962e0ea1f61deb649f6bc3f4cef38c4",
            "f35504e51ec112de5c384df7ba0b8d578a4c702b6bf11d5fac00000000"
        ))
    }

    #[test]
    fn genesis_bloque_y_merkle() {
        let b = genesis_block();
        let txs = leer_bloque(&b).unwrap();
        assert_eq!(txs.len(), 1);
        assert!(txs[0].coinbase);
        assert_eq!(txs[0].entradas.len(), 1);
        assert_eq!(txs[0].entradas[0].vout, 0xffff_ffff);
        assert_eq!(txs[0].salidas.len(), 1);
        assert_eq!(txs[0].salidas[0].valor, 5_000_000_000);
        assert_eq!(txs[0].salidas[0].spk[0], 0x41);
        // El txid de la coinbase (orden interno) es la raíz de Merkle de la cabecera.
        assert_eq!(
            txs[0].txid.to_vec(),
            hx("3ba3edfd7a7b12b27ac72c3e67768f617fc81bc3888a51323a9fb8aa4b1e5e4a")
        );
        assert!(merkle_valido(&b, &txs));
        // Mutar el nonce de la cabecera no afecta a Merkle; mutar la raíz sí.
        let mut malo = b.clone();
        malo[36] ^= 1;
        assert!(!merkle_valido(&malo, &txs));
    }

    #[test]
    fn scripts_de_salida_genesis() {
        let b = genesis_block();
        let spks = scripts_de_salida(&b).unwrap();
        assert_eq!(spks.len(), 1);
        assert_eq!(spks[0].len(), 67);
        assert_eq!(spks[0][0], 0x41);
    }

    #[test]
    fn merkle_dos_hojas() {
        let a = [1u8; 32];
        let b = [2u8; 32];
        let (_r, mut_ab) = raiz_merkle(vec![a, b]);
        assert!(!mut_ab);
        // Dos hojas iguales en par 0 → mutada.
        let (_r2, mut_aa) = raiz_merkle(vec![a, a]);
        assert!(mut_aa);
    }
}
