# lhalf2-probe — prueba del "recovery L[1/2,2]" vs BSGS

Prototipo **aislado** (no es parte de la app ni del APK; crate Cargo propio, sin
dependencias) para responder empíricamente: *¿el método de recuperación de
logaritmo discreto del paquete `ec-dlog-lhalf2-lean` sirve de algo a tamaño real?*

Porta fielmente a Rust la recuperación más autocontenida de ese paquete
(`prototype/part3`, "1D plane-sum / Theorem D"):

    F_1D(Z) = Σ_{j=0}^{ℓ-1} Σ_{k=0}^{ℓ-1} (j·k)·x(Z + jP + kQ)

y de la diferencia de coeficientes de polo `C1 − C0 = ℓ(ℓ−1)/2 − ℓ·(x⁻¹ mod ℓ)`
despeja el secreto `x` donde `Q = x·P`. Al lado implementa **BSGS** (O(√ℓ)) como
línea base, sobre las mismas curvas reales `E/F_p` de orden primo `ℓ`.

## Uso

    cd tools/lhalf2-probe && cargo run --release

## Qué demuestra

El doble sumatorio recorre `(j,k) ∈ [0,ℓ)²` con una suma de curva por iteración:
es **Θ(ℓ²)** operaciones EC, y es intrínseco (sin conocer `x` no se sabe qué pares
cumplen `jP+kQ=O` salvo probándolos todos). Medido:

| ℓ      | recovery (ms) | BSGS (ms) | lento×  |
|-------:|--------------:|----------:|--------:|
| 197    | 7.1           | 0.005     | 1 365   |
| 809    | 135.7         | 0.010     | 14 145  |
| 3 109  | 2 209.9       | 0.019     | 115 914 |
| 6 451  | 9 637.3       | 0.025     | 389 858 |
| 12 697 | 37 021.3      | 0.045     | 818 331 |

Exponente empírico (pendiente log-log): **recovery ≈ ℓ²·⁰**, **BSGS ≈ ℓ⁰·⁵**.

**Conclusión:** el "L[1/2,2]" de ese paquete, tal como está implementado, crece
como ℓ² — peor que la fuerza bruta (ℓ) y muchísimo peor que BSGS (√ℓ). No es
subexponencial ni aprovechable; a 256 bits (ℓ≈2²⁵⁶) serían ~2⁵¹² operaciones.
Coincide con lo que admite el propio `papers/practical_blockers_and_limits.md`.

---

# glv_kangaroo — ¿acelera el endomorfismo GLV al kangaroo en intervalo?

    cargo run --release --bin glv_kangaroo

Segunda prueba, independiente. Responde si el endomorfismo GLV (λ) de secp256k1
ayuda al kangaroo **en intervalo acotado** (lo que hace el motor para puzzles).

Sobre una curva **j=0** real (`y²=x³+b`, la familia de secp256k1, la única con el
endomorfismo barato `φ(x,y)=(βx,y)=λ·P`) de orden primo ℓ≡1 mod 3:

1. **Verifica** el endomorfismo: calcula β (mod p), λ (mod ℓ) y comprueba φ(G)=λ·G.
2. **Mide el obstáculo:** para un intervalo [0,W), `{λ·k mod ℓ}` cubre **64/64 cajas**
   de [0,ℓ) (todo el grupo), mientras que [0,W) ocupa **1/64** (un bloque contiguo).
   λ dispersa el intervalo por todo el grupo → no se puede usar para encogerlo.
3. **Mide el coste** del kangaroo vs anchura W: pendiente log-log **0.46 ≈ 0.5**
   (coste ∝ √W). De ahí el **√2** que sí da la negación (plegar [0,W) en [0,W/2));
   cada ×2 de W multiplica los pasos por √2 (ratios medidos ~1.4 por duplicación).

**Conclusión:** λ existe y es barato, pero dispersa el intervalo por todo [0,ℓ):
no sirve para encoger la búsqueda, que es de lo que vive el kangaroo. La única
simetría que reduce el coste en intervalo es la **negación (√2), que el motor ya
usa**. El √6≈2.45× del GLV es para **rho de grupo completo**, no para kangaroo en
intervalo — lo confirma el propio autor de Kangaroo (bitcointalk 5259776).
