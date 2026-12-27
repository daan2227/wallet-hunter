# Bancos de prueba de escritorio (lo que queda)

El motor nativo ya está **en Rust** (`app/src/main/rust/rusthunter`). Sus bancos
son ahora `cargo test` —verifican bit a bit cada bloque contra sus vectores— y
corren en la CI sin condición (`.github/workflows/build.yml`). Los antiguos
bancos en C++ de este directorio (los `.cpp`, los `run.sh`/`arm64.sh`/`con_secp.sh`
y las cabeceras del motor que incluían) se retiraron junto con el C++.

Aquí sólo quedan validadores en **Python** y los vectores de prueba:

- **`lattice_hnp.py`** — HNP + LLL: recupera la clave de 18 de 18 firmas con
  nonces cortos. Valida el algoritmo de `Lattice.kt`. Lo lanza la CI cuando
  cambia ese código. `python3 lattice_hnp.py`.
- **`lattice_sweep.py`** — barrido exploratorio del mismo ataque (uso manual).
- **`simula_fe_mul.py`** — reproduce paso a paso el viejo `fe_mul` roto del C++
  (sumaba dos veces el word bajo: `2*3` daba `12`). Se conserva como documentación
  del fallo histórico; el `fe_mul` actual vive en Rust (`ec/field.rs`) con sus
  propios tests.
- **`datos/`** — vectores de Bitcoin Core y afines (BIP158, BIP322, BIP352,
  NIP-44), material de referencia.

## Por qué existía el banco

`fe_mul` estuvo mal desde el principio y nadie se enteró. El resultado esperado
de los modos puzzle y clave directa es *no encontrar nada*, así que un motor roto
y uno correcto que aún no ha tenido suerte se ven igual desde fuera: un contador
subiendo. Y el ensamblador a mano sólo compilaba en ARM64, donde no se probaba.
De ahí la regla que hereda el motor Rust: **todo lo que calcula se contrasta con
un vector de respuesta conocida**, no con la ausencia de hallazgos.
