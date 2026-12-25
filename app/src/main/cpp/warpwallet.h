#pragma once
/* WarpWallet (brainwallet reforzado, keybase.io/warp).
 *
 * Un brainwallet normal usa SHA-256(frase) como clave: si la frase es previsible, la clave
 * es débil. WarpWallet endurece eso combinando dos funciones caras sobre la frase + una sal
 * (recomendada: tu email), de modo que aguanta si aguanta la más fuerte de las dos:
 *
 *   s1 = scrypt(frase||0x01, sal||0x01, N=2^18, r=8, p=1, 32 bytes)
 *   s2 = PBKDF2-HMAC-SHA256(frase||0x02, sal||0x02, c=2^16, 32 bytes)
 *   clave privada = s1 XOR s2
 *
 * Sirve para auditar TU propia WarpWallet: a partir de tu frase+sal se reconstruye la clave
 * y se mira si da tu dirección. Verificado contra el scrypt/pbkdf2 nativos de Node (RFC 7914 /
 * RFC 8018) en tools/ec-harness/warp.cpp. OJO: scrypt N=2^18 usa ~256 MB; en un móvil con poca
 * RAM puede fallar (devuelve false) y la auditoría lo informa. */
#include <string>
#include <cstdint>
#include <openssl/evp.h>
#include <openssl/crypto.h>

namespace warpwallet {

/* Deriva la clave privada WarpWallet de (frase, sal) en out[32]. false si scrypt/pbkdf2 fallan
 * (p.ej. sin memoria para scrypt). */
inline bool clave(const std::string &frase, const std::string &sal, uint8_t out[32]) {
    std::string p1 = frase; p1.push_back('\x01'); std::string s1 = sal; s1.push_back('\x01');
    std::string p2 = frase; p2.push_back('\x02'); std::string s2 = sal; s2.push_back('\x02');
    uint8_t a[32], b[32];
    uint64_t maxmem = (uint64_t)512 * 1024 * 1024;   /* N=2^18,r=8 necesita ~256 MB */
    if (EVP_PBE_scrypt(p1.data(), p1.size(), (const unsigned char*)s1.data(), s1.size(),
                       1u << 18, 8, 1, maxmem, a, 32) != 1) return false;
    if (PKCS5_PBKDF2_HMAC(p2.data(), (int)p2.size(), (const unsigned char*)s2.data(), (int)s2.size(),
                          1 << 16, EVP_sha256(), 32, b) != 1) { OPENSSL_cleanse(a, 32); return false; }
    for (int i = 0; i < 32; i++) out[i] = a[i] ^ b[i];
    OPENSSL_cleanse(a, 32); OPENSSL_cleanse(b, 32);
    return true;
}

} // namespace warpwallet
