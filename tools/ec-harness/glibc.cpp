/* Verifica glibc_rand.h contra el rand()/random() REAL de glibc (este binario se compila con
   glibc, así que srand()/rand() del sistema ES la referencia): el byte bajo (modo 0) y el byte
   alto (modo 1) de rand() para muchas semillas y tamaños, y que buscar() encuentra la semilla. */
#include "glibc_rand.h"
#include <cstdio>
#include <cstring>
#include <cstdlib>
#include <atomic>
#include <initializer_list>
#include <cstdint>
static int fallos = 0;
static void debe(bool ok, const char *q) { if (!ok) { fallos++; printf("MAL  %s\n", q); } }

int main() {
    /* byte a byte contra el rand() real de glibc, modos 0 (bajo) y 1 (alto) */
    for (unsigned s : {0u,1u,2u,42u,1337u,123456789u,0xFFFFFFFFu,0x80000000u,1700000000u,7u}) {
        for (int modo = 0; modo <= 1; modo++) {
            uint8_t mio[32];
            glibcrand::entropia(s, mio, 32, modo);
            srand(s);
            bool ok = true;
            for (int k = 0; k < 32; k++) {
                int rv = rand();
                uint8_t ref = (modo == 1) ? (uint8_t)((rv >> 23) & 0xFF) : (uint8_t)(rv & 0xFF);
                if (ref != mio[k]) { ok = false; break; }
            }
            debe(ok, "entropia == rand() real de glibc");
        }
    }
    /* salida larga: el generador sigue en fase con glibc mucho más allá del calentamiento */
    { glibcrand::Gen g; g.seed(12345u); srand(12345u);
      bool ok = true; for (long i = 0; i < 2000000; i++) if ((uint32_t)rand() != g.next()) { ok = false; break; }
      debe(ok, "next()==rand() durante 2M salidas"); }
    /* los dos modos difieren para una semilla cualquiera */
    { uint8_t a0[16], a1[16]; glibcrand::entropia(2024, a0, 16, 0); glibcrand::entropia(2024, a1, 16, 1);
      debe(memcmp(a0, a1, 16) != 0, "modo 0 (byte bajo) y modo 1 (byte alto) difieren"); }
    /* buscar encuentra una semilla concreta (ventana de segundos) y rechaza una ajena */
    std::atomic<bool> cancel(false); std::atomic<uint64_t> hechas(0);
    uint8_t obj[16]; glibcrand::entropia(1699999777u, obj, 16, 0);
    debe(glibcrand::buscar(obj, 16, 1699999000u, 1700000000u, &cancel, &hechas, 0) == (int64_t)1699999777u, "buscar encuentra la semilla (modo 0)");
    uint8_t obj1[32]; glibcrand::entropia(424242u, obj1, 32, 1);
    debe(glibcrand::buscar(obj1, 32, 420000u, 430000u, &cancel, &hechas, 1) == (int64_t)424242u, "buscar encuentra la semilla (modo 1)");
    uint8_t ajena[16]; for (int i=0;i<16;i++) ajena[i] = (uint8_t)(i*53+9);
    debe(glibcrand::buscar(ajena, 16, 0, 3000000, &cancel, &hechas, 0) == -1, "una entropia ajena no aparece");

    printf(fallos ? "\nHAY FALLOS: %d\n" : "\nTODO CORRECTO\n", fallos);
    return fallos ? 1 : 0;
}
