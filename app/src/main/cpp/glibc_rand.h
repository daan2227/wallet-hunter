#pragma once
/* Auditoría de claves hechas con rand() de glibc tras srand(time(...)) (NO es un CSPRNG).
 *
 * El rand()/random() por defecto de glibc es un generador de realimentación aditiva
 * (TYPE_3: 31 palabras, separación 3, 310 pasos de calentamiento). Innumerables scripts
 * rápidos hacen `srand(time(0)); for(...) buf[i]=rand()&0xFF;` para "generar" una clave.
 * Si la semilla es la hora (32 bits, a menudo una ventana de segundos), se reconstruye.
 *
 * OJO: NO es el rand() de Android (bionic usa otro algoritmo). Este modelo reproduce el
 * de GLIBC a propósito, portándolo bit a bit, porque la clave se generó en una máquina
 * Linux/glibc. Verificado contra el rand() real de glibc en tools/ec-harness/glibc.cpp.
 *
 * Modelos de bytes:
 *   0  byte bajo   out[k] = rand() & 0xFF   (lo más común)
 *   1  byte alto   out[k] = (rand() >> 23) & 0xFF   (código que evita los bits bajos) */
#include <cstdint>
#include <atomic>

namespace glibcrand {

struct Gen {
    uint32_t r[31];
    int fp, rp;
    /* Reproduce __srandom_r de glibc para TYPE_3. */
    void seed(uint32_t s) {
        if (s == 0) s = 1;                 /* glibc trata la semilla 0 como 1 */
        r[0] = s;
        for (int i = 1; i < 31; i++) {
            /* r[i] = (16807 * r[i-1]) mod 2147483647, con r[i-1] siempre positivo */
            int64_t w = (16807LL * (int32_t)r[i - 1]) % 2147483647LL;
            if (w < 0) w += 2147483647LL;
            r[i] = (uint32_t)w;
        }
        fp = 3; rp = 0;                    /* SEP_3 = 3 */
        for (int i = 0; i < 310; i++) next();   /* descarta las 310 primeras salidas */
    }
    /* Reproduce __random_r de glibc para TYPE_3: devuelve [0, 2^31). */
    inline uint32_t next() {
        r[fp] += r[rp];                    /* suma uint32 con desbordamiento */
        uint32_t res = r[fp] >> 1;         /* se descarta el bit menos aleatorio */
        if (++fp >= 31) fp = 0;
        if (++rp >= 31) rp = 0;
        return res;
    }
};

inline void entropia(uint64_t sem, uint8_t *out, int n, int modo) {
    Gen g; g.seed((uint32_t)sem);
    if (modo == 1) { for (int k = 0; k < n; k++) out[k] = (uint8_t)((g.next() >> 23) & 0xFF); }
    else           { for (int k = 0; k < n; k++) out[k] = (uint8_t)(g.next() & 0xFF); }
}

inline int64_t buscar(const uint8_t *objetivo, int n, uint64_t ini, uint64_t fin,
                      std::atomic<bool> *cancel, std::atomic<uint64_t> *hechas, int modo) {
    if (n <= 0 || n > 64) return -1;
    uint8_t buf[64];
    uint64_t lote = 0;
    for (uint64_t s = ini; s < fin; s++) {
        if ((++lote & 0x3FFF) == 0) { if (hechas) hechas->fetch_add(0x4000); if (cancel && cancel->load()) return -2; }
        entropia(s, buf, n, modo);
        bool ok = true;
        for (int k = 0; k < n; k++) if (buf[k] != objetivo[k]) { ok = false; break; }
        if (ok) { if (hechas) hechas->fetch_add(lote & 0x3FFF); return (int64_t)s; }
    }
    if (hechas) hechas->fetch_add(lote & 0x3FFF);
    return -1;
}

} // namespace glibcrand
