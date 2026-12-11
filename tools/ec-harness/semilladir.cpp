/* Verifica el escaneo dirigido por dirección (semilla_dirigida.h):
 *  - la frase de la semilla 0 (bx, 16 bytes) es la canónica "milk sad ...";
 *  - buscar() encuentra la semilla 0 dada su propia dirección P2WPKH y P2PKH. */
#include <cstdio>
#include <cstring>
#include "../../app/src/main/cpp/semilla_dirigida.h"
#include "../../app/src/main/cpp/addr_encode.h"

static int fallos = 0;
static void chk(const char *q, bool ok){ printf("  %-42s %s\n", q, ok?"OK":"FALLA"); if(!ok) fallos++; }

int main(){
    using namespace semdir;
    // 1) frase canónica de Milk Sad
    uint8_t ent[16]; milksad::entropia(0, ent, 16, 0);
    std::string fr = mnemonico(ent, 16);
    chk("seed0 mnemonic = milk sad ...",
        fr == "milk sad wage cup reward umbrella raven visa give list decorate broccoli");

    // 2) deriva la dirección P2WPKH y P2PKH de la semilla 0
    uint8_t seed[64]; mnemonic_to_seed(fr, "", seed);
    uint8_t pub[33], h84[20], h44[20];
    Bip32Node c84, c44; bip_derive_chain(seed, 84, c84); bip_derive_chain(seed, 44, c44);
    uint8_t pr[32];
    bip_derive_from_chain(c84, 0, pr); bip32_pub33(pr, pub); hash160_inline(pub, h84);
    bip_derive_from_chain(c44, 0, pr); bip32_pub33(pr, pub); hash160_inline(pub, h44);
    char a84[128]={0}, a44[128]={0}; h160_to_bech32(h84,a84,false); h160_to_addr(h44,a44,false);
    printf("  seed0 bc1q = %s\n", a84);
    printf("  seed0 1... = %s\n", a44);

    // 3) buscar() encuentra la semilla 0 por su dirección P2WPKH
    std::vector<Objetivo> objs = {{84, {0}}};
    memcpy(objs[0].h160, h84, 20);
    Estado e; bool ok = buscar(&e, objs, 16, 0, 2, 0, 50, 2);
    chk("buscar P2WPKH halla seed 0", ok && e.seed == 0 && e.purpose == 84);

    // 4) y por su dirección P2PKH
    std::vector<Objetivo> o2 = {{44, {0}}}; memcpy(o2[0].h160, h44, 20);
    Estado e2; bool ok2 = buscar(&e2, o2, 16, 0, 2, 0, 50, 2);
    chk("buscar P2PKH halla seed 0", ok2 && e2.seed == 0 && e2.purpose == 44);

    // 5) dirección ajena en el rango → no la encuentra
    std::vector<Objetivo> o3 = {{84, {0}}};  // h160 todo-ceros, improbable
    Estado e3; bool ok3 = buscar(&e3, o3, 16, 0, 2, 0, 50, 2);
    chk("no halla una direccion que no esta", !ok3);

    printf(fallos==0 ? "TODO CORRECTO\n" : "HAY FALLOS\n");
    return fallos==0 ? 0 : 1;
}
