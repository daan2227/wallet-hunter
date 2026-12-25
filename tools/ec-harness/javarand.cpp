/* Verifica java_random.h contra el java.util.Random REAL (vectores generados con la JDK:
   new Random(seed).nextBytes(byte[n]) para el modo 0, y nextInt(256) por byte para el modo 1),
   y que buscar() encuentra una semilla conocida y rechaza una entropía ajena. */
#include "java_random.h"
#include <cstdio>
#include <cstring>
#include <atomic>
#include <cstdint>
static int fallos = 0;
static void debe(bool ok, const char *q) { if (!ok) { fallos++; printf("MAL  %s\n", q); } }

struct Vec { uint64_t seed; int n; int modo; const char *hex; };
/* Autoridad: salida del java.util.Random real (OpenJDK). seed n modo hex */
static const Vec V[] = {
 {0,16,0,"60b420bb3851d9d47acb933dbe70399b"}, {0,16,1,"bbd43d9ba34f8c1d98c85540629cfcfb"},
 {0,24,0,"60b420bb3851d9d47acb933dbe70399bf6c92da33af01d4f"}, {0,24,1,"bbd43d9ba34f8c1d98c85540629cfcfbe105f02d4650205e"},
 {0,32,0,"60b420bb3851d9d47acb933dbe70399bf6c92da33af01d4fb770e98c0325f41d"}, {0,32,1,"bbd43d9ba34f8c1d98c85540629cfcfbe105f02d4650205e25b405008b02f690"},
 {1,16,0,"73d51abbd89cb8196f0efb6892f94d68"}, {1,16,1,"bb196868350955a8f7b50127f628f08d"},
 {1,32,0,"73d51abbd89cb8196f0efb6892f94d68fccc2c35f0b84609e5f12c55dd85aba8"}, {1,32,1,"bb196868350955a8f7b50127f628f08df2e9ef7c65e958284b5e81dd1d8ac595"},
 {2,16,0,"39722cbbf8b91a4b9045c5e6175f1001"}, {2,16,1,"bb4be6017fdafc08dbecfc733a8513d7"},
 {2,32,0,"39722cbbf8b91a4b9045c5e6175f1001eac32f7fcd5eccda5c6e62fc4e638508"}, {2,32,1,"bb4be6017fdafc08dbecfc733a8513d7be3ff38d071cb1c9da600e4668f25a85"},
 {42,16,0,"359d41baf78afe0de1bbe7ae28c0450c"}, {42,16,1,"ba0dae0c4ff146b5aa17e7735e6146b0"},
 {42,24,0,"359d41baf78afe0de1bbe7ae28c0450ce43c084f4bbb2bf1"}, {42,24,1,"ba0dae0c4ff146b5aa17e7735e6146b076c3c8ffeb266f70"},
 {42,32,0,"359d41baf78afe0de1bbe7ae28c0450ce43c084f4bbb2bf1839dee466d852cb5"}, {42,32,1,"ba0dae0c4ff146b5aa17e7735e6146b076c3c8ffeb266f70bfee62cc2d269856"},
 {1337,16,0,"8a28f1a8b8938a2c1f3572b04c48d5df"}, {1337,16,1,"a82cb0dfe2f7e6cf2ca4f1eb250551fc"},
 {1337,32,0,"8a28f1a8b8938a2c1f3572b04c48d5df52281ee211ad73f77f9704e67929ffcf"}, {1337,32,1,"a82cb0dfe2f7e6cf2ca4f1eb250551fcd01aa3e232ed7eeb141e3c6bf15329be"},
 {123456789,16,0,"ab66fea901b568c3c7cafa74b0223f41"}, {123456789,16,1,"a9c374416337e46cbf6e5c7d79047c7a"},
 {123456789,32,0,"ab66fea901b568c3c7cafa74b0223f41a43bf86324df72379a01b2e48fe9ec6c"}, {123456789,32,1,"a9c374416337e46cbf6e5c7d79047c7a1d1e3fa24680906831f27e98db44ab7b"},
 {1700000000000ULL,16,0,"83a93e1389fd89b85dba6376fd46e266"}, {1700000000000ULL,16,1,"13b87666192f8e324f446ecfdd828b33"},
 {1700000000000ULL,32,0,"83a93e1389fd89b85dba6376fd46e266caa07619b1478b2fffd5508e0caf1e32"}, {1700000000000ULL,32,1,"13b87666192f8e324f446ecfdd828b33f372d748cb5f7a4d5fded43b1d99a8ea"},
 {0xFFFFFFFFULL,16,0,"b36c882bc3220ae31720eb769eff06a2"}, {0xFFFFFFFFULL,16,1,"2be376a2ecd1f33c412e5341666ceec9"},
 {0xFFFFFFFFULL,32,0,"b36c882bc3220ae31720eb769eff06a2695e1dec4cbb80d19ab3d2f30cc5a23c"}, {0xFFFFFFFFULL,32,1,"2be376a2ecd1f33c412e5341666ceec9a90082b5c1e433bb8e3478af626c1c93"},
};

static void de_hex(const char *h, uint8_t *out, int n) {
    for (int i = 0; i < n; i++) { unsigned v; sscanf(h + 2*i, "%2x", &v); out[i] = (uint8_t)v; }
}

int main() {
    for (const Vec &v : V) {
        uint8_t esperado[32], got[32];
        de_hex(v.hex, esperado, v.n);
        javarand::entropia(v.seed, got, v.n, v.modo);
        debe(memcmp(got, esperado, v.n) == 0, "entropia == java.util.Random real");
    }
    /* los dos modos difieren para una semilla cualquiera (bits distintos) */
    { uint8_t a0[16], a1[16]; javarand::entropia(42, a0, 16, 0); javarand::entropia(42, a1, 16, 1);
      debe(memcmp(a0, a1, 16) != 0, "modo 0 (nextBytes) y modo 1 (nextInt256) difieren"); }
    /* buscar encuentra una semilla concreta en una ventana y rechaza una entropía ajena */
    std::atomic<bool> cancel(false); std::atomic<uint64_t> hechas(0);
    uint8_t obj[16]; javarand::entropia(1700000012345ULL, obj, 16, 0);
    debe(javarand::buscar(obj, 16, 1700000000000ULL, 1700000050000ULL, &cancel, &hechas, 0) == (int64_t)1700000012345ULL, "buscar encuentra la semilla (modo 0)");
    uint8_t obj1[24]; javarand::entropia(777777ULL, obj1, 24, 1);
    debe(javarand::buscar(obj1, 24, 700000ULL, 800000ULL, &cancel, &hechas, 1) == (int64_t)777777ULL, "buscar encuentra la semilla (modo 1)");
    uint8_t ajena[16]; for (int i=0;i<16;i++) ajena[i] = (uint8_t)(i*31+7);
    debe(javarand::buscar(ajena, 16, 0, 2000000, &cancel, &hechas, 0) == -1, "una entropia ajena no aparece");

    printf(fallos ? "\nHAY FALLOS: %d\n" : "\nTODO CORRECTO\n", fallos);
    return fallos ? 1 : 0;
}
