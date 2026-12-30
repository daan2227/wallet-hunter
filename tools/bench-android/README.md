# bench_android — medir el núcleo EC en el teléfono (ARM)

Mide **el mismo código** del motor (`ec::field` 4×64, `ec::field5` 5×52, `ec::group`)
que entra en `librusthunter.so`, pero como ejecutable que corre en el dispositivo.
Sirve para decidir con números reales (no en x86) si el cuerpo **5×52 vale la pena
en ARM**, que es donde corre el motor.

El código vive en la propia crate del motor (`app/src/main/rust/rusthunter`):
`src/bin/bench_android.rs` + `bench::run()`, tras el feature `bench`. El build
normal del APK (sin el feature) lo ignora: **el `.so` que se envía no cambia**.

## Compilar (ARM)

Desde `app/src/main/rust/rusthunter`:

    export ANDROID_NDK_HOME=/opt/android-sdk/ndk/27.0.12077973   # o el NDK que tengas
    cargo ndk -t arm64-v8a build --release --bin bench_android --features bench

Sale en `target/aarch64-linux-android/release/bench_android` (ELF aarch64 PIE).

## Ejecutar en el teléfono

Con depuración USB activada y `adb` en el PC (no hace falta root ni instalar la app):

    adb push bench_android /data/local/tmp/
    adb shell chmod 755 /data/local/tmp/bench_android
    adb shell /data/local/tmp/bench_android

## Qué leer

La cifra clave es **ns/op de `field::mul` frente a `field5::mul5`** (y `sqr`/`sqr5`):

- si `mul5` es más rápido que `mul` en ARM → el 5×52 vale la pena y toca cablearlo
  al grupo (con validación diferencial, que ya existe).
- si no → confirmamos que tampoco gana en ARM y lo dejamos dormido definitivamente.

`group::mul_g_be` da el coste de una derivación de clave pública completa, útil como
referencia de rendimiento del dispositivo.

> Nota: para cifras estables, deja el teléfono enchufado y repite un par de veces
> (el gobernador de CPU y el estado térmico afectan). Compara ratios, no absolutos.
