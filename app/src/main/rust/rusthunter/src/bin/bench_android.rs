//! Binario de medición para el teléfono (ARM). Mide EL MISMO código del motor
//! (ec::field 4×64, ec::field5 5×52, ec::group) que entra en librusthunter.so,
//! pero como ejecutable que se empuja por adb y corre en el dispositivo.
//!
//! Compilar (desde app/src/main/rust/rusthunter):
//!     cargo ndk -t arm64-v8a build --release --bin bench_android --features bench
//! El binario queda en target/aarch64-linux-android/release/bench_android.
//!
//! Ejecutar en el teléfono (con depuración USB y adb):
//!     adb push bench_android /data/local/tmp/
//!     adb shell chmod 755 /data/local/tmp/bench_android
//!     adb shell /data/local/tmp/bench_android
//!
//! No necesita root ni la app instalada. Las cifras (ns/op de field::mul vs
//! field5::mul5) deciden si el cuerpo 5×52 vale la pena EN ARM.

fn main() {
    println!("bench_android — medición del núcleo EC en el dispositivo (ARM)");
    rusthunter::bench::run();
}
