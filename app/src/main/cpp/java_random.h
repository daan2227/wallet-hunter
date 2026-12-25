#pragma once
/* Auditoría de claves hechas con java.util.Random (NO es un CSPRNG).
 *
 * java.util.Random es un LCG de 48 bits (la especificación de la JDK, idéntica en
 * todas las plataformas). Muchas apps Android/Java antiguas o hechas a mano sembraban
 * con System.currentTimeMillis() o un entero pequeño y sacaban la entropía/semilla de
 * ahí. Si la semilla es adivinable (una ventana de tiempo), la clave se reconstruye.
 *
 * Modelos de bytes cubiertos:
 *   0  nextBytes(byte[])  la forma canónica de rellenar bytes en Java: por cada int de
 *                         next(32) se sacan 4 bytes en little-endian.
 *   1  nextInt(256)       un next(31)>>23 por byte (256 es potencia de 2, sin rechazo).
 *
 * Sin estado global ni JNI: puro, para probar en el escritorio
 * (tools/ec-harness/javarand.cpp, verificado contra el java.util.Random real) y que el
 * motor solo lo envuelva. La comparación es contra la entropía OBJETIVO del usuario. */
#include <cstdint>
#include <atomic>

namespace javarand {

static const uint64_t MASK = (1ULL << 48) - 1;
static const uint64_t MULT = 0x5DEECE66DULL;
static const uint64_t ADDV = 0xBULL;

struct R {
    uint64_t s;
    inline void seed(uint64_t init) { s = (init ^ MULT) & MASK; }
    inline uint32_t next(int bits) { s = (s * MULT + ADDV) & MASK; return (uint32_t)(s >> (48 - bits)); }
};

/* La entropía que da el modelo para la semilla [sem] (sembrando new Random(sem)). */
inline void entropia(uint64_t sem, uint8_t *out, int n, int modo) {
    R r; r.seed(sem);
    if (modo == 1) {
        for (int k = 0; k < n; k++) out[k] = (uint8_t)(r.next(31) >> 23);   /* nextInt(256) */
        return;
    }
    /* modo 0: nextBytes(byte[n]) exactamente como la JDK */
    int i = 0;
    while (i < n) {
        uint32_t rnd = r.next(32);
        int m = n - i; if (m > 4) m = 4;
        for (; m-- > 0; rnd >>= 8) out[i++] = (uint8_t)rnd;
    }
}

/* Busca en [ini,fin) una semilla cuyo modelo reproduzca el objetivo. sem (>=0), -1 si
 * no aparece, -2 si se canceló. */
inline int64_t buscar(const uint8_t *objetivo, int n, uint64_t ini, uint64_t fin,
                      std::atomic<bool> *cancel, std::atomic<uint64_t> *hechas, int modo) {
    if (n <= 0 || n > 64) return -1;
    uint8_t buf[64];
    uint64_t lote = 0;
    for (uint64_t s = ini; s < fin; s++) {
        if ((++lote & 0x3FFFF) == 0) { if (hechas) hechas->fetch_add(0x40000); if (cancel && cancel->load()) return -2; }
        entropia(s, buf, n, modo);
        bool ok = true;
        for (int k = 0; k < n; k++) if (buf[k] != objetivo[k]) { ok = false; break; }
        if (ok) { if (hechas) hechas->fetch_add(lote & 0x3FFFF); return (int64_t)s; }
    }
    if (hechas) hechas->fetch_add(lote & 0x3FFFF);
    return -1;
}

} // namespace javarand
