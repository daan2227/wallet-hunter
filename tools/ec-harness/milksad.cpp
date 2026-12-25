/* Verifica milksad.h contra la implementación REAL de bx (libstdc++: mt19937 + uniform_int_distribution<uint16_t>(0,255)):
   - el byte es mt()>>24 (10 semillas, 2M cada una),
   - seed 0 / 16 bytes da la entropía de la frase "milk sad …",
   - buscar() encuentra la semilla conocida y rechaza una entropía ajena. */
#include "milksad.h"
#include <random>
#include <cstdio>
#include <cstring>
#include <atomic>
static int fallos = 0;
static void debe(bool ok, const char *q) { if (!ok) { fallos++; printf("MAL  %s\n", q); } }
int main() {
    for (uint32_t s : {0u,1u,42u,1000u,123456789u,0xFFFFFFFFu,0x80000000u,777u,2024u,1700000000u}) {
        std::mt19937 tw(s); std::uniform_int_distribution<uint16_t> d(0,255); milksad::Mt g; g.seed(s);
        bool ok = true; for (long i=0;i<2000000;i++) if ((uint8_t)d(tw) != (uint8_t)(g.next()>>24)) { ok=false; break; }
        debe(ok, "byte == bx (libstdc++)");
    }
    uint8_t ent[16]; milksad::entropia(0, ent, 16);
    uint8_t esperado[16] = {0x8c,0x97,0xb7,0xd8,0x9a,0xdb,0x8b,0xd8,0x6c,0x9f,0xa5,0x62,0x70,0x4c,0xe4,0x0e};
    debe(memcmp(ent, esperado, 16) == 0, "seed 0 / 128 bits == entropia de 'milk sad'");

    std::atomic<bool> cancel(false); std::atomic<uint64_t> hechas(0);
    debe(milksad::buscar(esperado, 16, 0, 1000, &cancel, &hechas) == 0, "buscar encuentra la semilla 0");
    uint8_t objetivo[24]; milksad::entropia(123456, objetivo, 24);
    debe(milksad::buscar(objetivo, 24, 123000, 124000, &cancel, &hechas) == 123456, "buscar encuentra una semilla concreta (24B)");
    uint8_t ajena[16]; for (int i=0;i<16;i++) ajena[i] = (uint8_t)(i*17+1);
    debe(milksad::buscar(ajena, 16, 0, 2000000, &cancel, &hechas) == -1, "una entropia ajena no aparece");

    /* ── Trust Wallet 2022 (modo 1: byte = rng()&0xFF, los 8 bits BAJOS) ──
       Fuente: commit d3c2eee de trustwallet/wallet-core (wasm/src/Random.cpp):
       std::generate_n(buf,len,[&rng]{ return rng()&0x000000ff; }) sobre std::mt19937. */
    for (uint32_t s : {0u,1u,42u,2022u,123456789u,0xDEADBEEFu}) {
        std::mt19937 tw(s); milksad::Mt g; g.seed(s);
        bool ok = true; for (long i=0;i<2000000;i++) if ((uint8_t)(tw() & 0xFF) != (uint8_t)milksad::byte_de(g, 1)) { ok=false; break; }
        debe(ok, "modo 1 byte == mt19937()&0xFF (Trust Wallet)");
    }
    /* El modo 1 NO coincide con el modo 0 para una semilla cualquiera (son bits distintos). */
    { uint8_t a0[16], a1[16]; milksad::entropia(2022, a0, 16, 0); milksad::entropia(2022, a1, 16, 1);
      debe(memcmp(a0, a1, 16) != 0, "modo 0 y modo 1 difieren"); }
    /* buscar en modo 1 encuentra una semilla concreta y la rechaza en modo 0. */
    { uint8_t obj[16]; milksad::entropia(987654, obj, 16, 1);
      debe(milksad::buscar(obj, 16, 987000, 988000, &cancel, &hechas, 1) == 987654, "buscar modo 1 encuentra la semilla");
      debe(milksad::buscar(obj, 16, 987000, 988000, &cancel, &hechas, 0) == -1, "esa entropia no sale en modo 0"); }
    /* ── Trust Wallet iOS 2018 (MINSTD_RAND0 crudo, sembrado con la hora) ──
       Fuente: rand.c de trezor-crypto (commits 2e528be variante A / 009850 variante B): random32()
       empaqueta cuatro rand() y random_buffer() saca un byte por rand(); rand() = MINSTD_RAND0. */
    for (uint32_t s : {1u,42u,1000u,1546300800u,2024u}) {
        std::minstd_rand0 ref(s); milksad::Minstd g; g.seed(s);
        bool ok = true; for (int i=0;i<10000;i++) if ((uint32_t)ref() != g.next()) { ok=false; break; }
        debe(ok, "Minstd == std::minstd_rand0 (semilla != 0)");
    }
    /* Ancla publicada (milksad test_keys): la semilla 0 da la clave todo-ceros en ambas variantes,
       que es la frase BIP39 'abandon abandon … about'. */
    { uint8_t z[16]; uint8_t cero[16] = {0};
      milksad::entropia_ios(0, z, 16, 0); debe(memcmp(z, cero, 16) == 0, "iOS semilla 0 variante A == todo-ceros");
      milksad::entropia_ios(0, z, 16, 1); debe(memcmp(z, cero, 16) == 0, "iOS semilla 0 variante B == todo-ceros"); }
    /* Las variantes A (% 0xFF) y B (& 0xFF) difieren para una hora real. */
    { uint8_t a[16], b[16]; milksad::entropia_ios(1546300800u, a, 16, 0); milksad::entropia_ios(1546300800u, b, 16, 1);
      debe(memcmp(a, b, 16) != 0, "iOS variante A y B difieren"); }
    /* Round-trip: buscar_ios encuentra una hora concreta en su variante y no la cruza. */
    { uint8_t obj[16]; milksad::entropia_ios(1546300800u, obj, 16, 0);
      debe(milksad::buscar_ios(obj, 16, 1546295000u, 1546305000u, &cancel, &hechas, 0) == 1546300800, "iOS buscar variante A encuentra la hora");
      debe(milksad::buscar_ios(obj, 16, 1546295000u, 1546305000u, &cancel, &hechas, 1) == -1, "esa entropia no sale en variante B"); }
    { uint8_t obj[16]; milksad::entropia_ios(1546300800u, obj, 16, 1);
      debe(milksad::buscar_ios(obj, 16, 1546295000u, 1546305000u, &cancel, &hechas, 1) == 1546300800, "iOS buscar variante B encuentra la hora"); }

    /* El camino rápido (seed_parcial, sólo las palabras consumidas) es byte-idéntico al de referencia. */
    { bool ok = true; uint8_t a[32], b[32];
      for (uint32_t s : {0u,1u,2u,255u,256u,424242u,123456789u,0xFFFFFFFFu,0x80000000u,1700000000u})
        for (int modo = 0; modo <= 1; modo++)
          for (int n : {16,24,32}) { milksad::entropia(s,a,n,modo); milksad::entropia_rapida(s,b,n,modo); if (memcmp(a,b,n)!=0) ok=false; }
      debe(ok, "entropia_rapida == entropia (bx + Trust Wallet)"); }

    printf(fallos ? "\nHAY FALLOS: %d\n" : "\nTodas las pruebas correctas.\n", fallos);
    return fallos ? 1 : 0;
}
