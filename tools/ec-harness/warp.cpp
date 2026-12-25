/* Verifica warpwallet.h contra el scrypt/pbkdf2 NATIVOS de Node (crypto.scryptSync N=2^18,r=8,p=1
   y crypto.pbkdf2Sync c=2^16 sha256, XOR), que son RFC 7914 / RFC 8018 estándar. Los vectores de
   abajo se generaron con Node v22 (ver tools/ec-harness/warp_ref.mjs en el historial). */
#include "warpwallet.h"
#include <cstdio>
#include <cstring>
#include <cstdint>
static int fallos = 0;
static void debe(bool ok, const char *q) { if (!ok) { fallos++; printf("MAL  %s\n", q); } }
static void de_hex(const char *h, uint8_t *o, int n) { for (int i=0;i<n;i++){ unsigned v; sscanf(h+2*i,"%2x",&v); o[i]=(uint8_t)v; } }

struct V { const char *frase; const char *sal; const char *hex; };
static const V vs[] = {
    {"testpassword", "testsalt", "41659e61d31d6e0f09c21c550e959360154f95c15182d81530a9cb517734ca3d"},
    {"ER8FT+HFjk0",  "7DpniYifN6c", "6f2552e159f2a1e1e26c2262da459818fd56c81c363fcc70b94c423def42e59f"},
    {"correct horse battery staple", "", "c90807930d5d909c37fea68600aff8f0cc284ff4ad006414711040e228599d46"},
    {"", "", "9d3e1dd8abeab7a4c13798f3d455990f594c60f8a0d1933a43767954dd62e25c"},
};

int main() {
    for (const V &v : vs) {
        uint8_t out[32], esperado[32];
        de_hex(v.hex, esperado, 32);
        bool ok = warpwallet::clave(v.frase, v.sal, out);
        debe(ok, "warpwallet::clave no falla");
        if (ok) debe(memcmp(out, esperado, 32) == 0, "warpwallet == Node (scrypt XOR pbkdf2)");
    }
    /* la sal cambia la clave */
    { uint8_t x[32], y[32]; warpwallet::clave("pass", "a", x); warpwallet::clave("pass", "b", y);
      debe(memcmp(x, y, 32) != 0, "una sal distinta da una clave distinta"); }
    printf(fallos ? "\nHAY FALLOS: %d\n" : "\nTODO CORRECTO\n", fallos);
    return fallos ? 1 : 0;
}
