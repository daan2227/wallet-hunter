#pragma once
/*
 * Escaneo de semillas de RNG débil DIRIGIDO POR DIRECCIÓN (Milk Sad / Trust Wallet),
 * en C++ para barrer a la velocidad del motor. Para cada semilla de 32 bits:
 *   entropía (MT19937; byte alto = bx/Milk Sad, byte bajo = Trust) -> frase BIP39
 *   -> semilla BIP39 (PBKDF2) -> derivación BIP32 -> hash160 -> ¿coincide con la tuya?
 *
 * Reutiliza piezas ya probadas: milksad::entropia, mnemonic_to_seed, bip_derive_chain,
 * bip32_pub33, hash160_inline. Cubre P2PKH (m/44'/0'/0'/0/i) y P2WPKH (m/84'/0'/0'/0/i),
 * que son los tipos de la época de bx. No ataca a nadie: audita TU propia dirección.
 */
#include <cstdint>
#include <cstring>
#include <string>
#include <vector>
#include <atomic>
#include <thread>
#include <mutex>
#include <algorithm>
#include <openssl/sha.h>
#include "milksad.h"
#include "mnemonic.h"
#include "bip32.h"
#include "sha256_ripemd160.h"

namespace semdir {

static const char *SD_WORDS[] = {
#include "bip39_words.h"
};

struct Objetivo { int purpose; uint8_t h160[20]; };   /* purpose 44 = P2PKH, 84 = P2WPKH */

/* Frase BIP39 a partir de [n] bytes de entropía (checksum SHA-256). */
inline std::string mnemonico(const uint8_t *ent, int n) {
    uint8_t cs[32]; SHA256(ent, n, cs);
    int csbits = n * 8 / 32, total = n * 8 + csbits;
    std::string out;
    for (int w = 0; w < total; w += 11) {
        int idx = 0;
        for (int b = 0; b < 11; b++) { int i = w + b;
            int bit = (i < n * 8) ? (ent[i/8] >> (7 - i%8)) & 1 : (cs[(i-n*8)/8] >> (7 - (i-n*8)%8)) & 1;
            idx = (idx << 1) | bit; }
        if (!out.empty()) out += ' ';
        out += SD_WORDS[idx];
    }
    return out;
}

struct Estado {
    std::atomic<bool> cancel{false};
    std::atomic<uint64_t> hechas{0};
    uint64_t total = 0;
    std::atomic<bool> hallado{false};
    int64_t seed = -1; std::string frase; int purpose = 0; int indice = 0;
    std::mutex mtx;
};

/* Un hilo barre [ini,fin). [depth] índices de recepción por rama. */
inline void worker(Estado *e, const std::vector<Objetivo> *objs, int nBytes, int modo, int depth,
                   const std::vector<uint32_t> *purposes, uint64_t ini, uint64_t fin) {
    uint8_t ent[32], seed[64], pub[33], h[20];
    for (uint64_t s = ini; s < fin && !e->cancel.load() && !e->hallado.load(); s++) {
        milksad::entropia((uint32_t)s, ent, nBytes, modo);
        std::string frase = mnemonico(ent, nBytes);
        if (!mnemonic_to_seed(frase, "", seed)) { e->hechas.fetch_add(1); continue; }
        for (uint32_t purpose : *purposes) {
            Bip32Node chain; if (!bip_derive_chain(seed, purpose, chain)) continue;
            for (int i = 0; i < depth; i++) {
                uint8_t priv[32]; if (!bip_derive_from_chain(chain, (uint32_t)i, priv)) continue;
                if (!bip32_pub33(priv, pub)) continue;
                hash160_inline(pub, h);
                for (const auto &o : *objs) {
                    if (o.purpose == (int)purpose && memcmp(o.h160, h, 20) == 0) {
                        std::lock_guard<std::mutex> lk(e->mtx);
                        if (!e->hallado.exchange(true)) { e->seed = (int64_t)s; e->frase = frase; e->purpose = (int)purpose; e->indice = i; }
                        return;
                    }
                }
            }
        }
        e->hechas.fetch_add(1);
    }
}

/* Barrido completo con [hilos]. Devuelve true si encontró; rellena [e]. */
inline bool buscar(Estado *e, const std::vector<Objetivo> &objs, int nBytes, int modo, int depth,
                   uint64_t ini, uint64_t fin, int hilos) {
    if (objs.empty() || fin <= ini) return false;
    if (!(nBytes == 16 || nBytes == 20 || nBytes == 24 || nBytes == 28 || nBytes == 32)) return false;
    std::vector<uint32_t> purposes;
    for (int p : {44, 84}) if (std::any_of(objs.begin(), objs.end(), [&](const Objetivo &o){ return o.purpose == p; })) purposes.push_back((uint32_t)p);
    if (purposes.empty()) return false;
    e->total = fin - ini;
    hilos = hilos < 1 ? 1 : (hilos > 64 ? 64 : hilos);
    uint64_t span = (fin - ini + hilos - 1) / hilos;
    std::vector<std::thread> ths;
    for (int t = 0; t < hilos; t++) {
        uint64_t a = ini + (uint64_t)t * span, b = a + span; if (b > fin) b = fin; if (a >= b) break;
        ths.emplace_back(worker, e, &objs, nBytes, modo, depth, &purposes, a, b);
    }
    for (auto &t : ths) t.join();
    return e->hallado.load();
}

} // namespace semdir
