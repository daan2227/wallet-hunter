package com.hunter.btc

/**
 * Las cuentas de barrer una clave P2PKH (Tools → Sweep). Pura: BarridoTest.
 *
 * La firma de una entrada heredada NO compromete el importe de la moneda: con un importe falso la firma vale
 * igual y la diferencia se va en comisión. Por eso el importe no se toma de la lista de un servidor, sino de la
 * transacción anterior entera, que se comprueba con su propio hash (el txid): mentir exigiría romper SHA-256.
 */
object Barrido {
    /** vB de una entrada P2PKH con clave comprimida. */
    private const val VB_ENTRADA = 148L

    /** El importe de la salida [vout] de [rawHex], o null si esa transacción no es [txid] o no paga a [spk]. */
    fun importe(rawHex: String, txid: String, vout: Int, spk: ByteArray): Long? = try {
        val tx = Psbt.parseTx(Descriptor.bytes(rawHex.trim()))
        val o = tx.outs.getOrNull(vout)
        if (o == null || !Psbt.txidHex(tx).equals(txid, ignoreCase = true) || !o.spk.contentEquals(spk) || o.value <= 0) null
        else o.value
    } catch (e: Exception) { null }

    /** La comisión de gastar [entradas] monedas en una sola salida a [destino]. */
    fun comision(entradas: Int, destino: String, tasa: Long): Long =
        (VB_ENTRADA * entradas + CoinSelector.outputVBytes(destino) + 11) * tasa
}
