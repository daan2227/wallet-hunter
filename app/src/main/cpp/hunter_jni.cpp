/* hunter_jni.cpp
 *
 * El motor nativo de Hunter se migró a Rust (librusthunter.so): la capa de
 * cartera, el motor de escaneo CPU (fuerza bruta, puzzle/raw, semilla dirigida,
 * vanity, BSGS, dispatcher EC) y, en este bloque, el KANGAROO de Pollard
 * (Gaudry-Schost con mapa de negación, tabla de puntos distinguidos con
 * persistencia y multiobjetivo). Todos esos símbolos JNI
 * `Java_com_hunter_btc_HunterEngine_*` viven ahora en
 * app/src/main/rust/rusthunter/src/.
 *
 * Lo único que queda aquí es el CONTROL de la GPU de Kangaroo
 * (setUsarGpu/gpuSaltos/gpuEstado). La aceleración por GPU (Vulkan) de kangaroo.h
 * compartía el mismo KangarooCtx que los hilos de CPU; al pasar el motor a Rust
 * ese contexto ya no vive en C++, así que la GPU queda DESCONECTADA de forma
 * temporal. Se restaura en el bloque del host GPU (portar Vulkan a Rust con ash),
 * que compartirá el KangarooCtx de Rust. Mientras tanto estas tres funciones son
 * inertes: setUsarGpu guarda un flag que nadie lee, gpuSaltos devuelve 0 y
 * gpuEstado informa "off". El resto de libhunter_jni.so (ligero_jni, minero_jni,
 * recovery_engine, gpu/gpu_jni) sigue en C++ a la espera de sus bloques.
 */
#include <jni.h>
#include <atomic>
#include <mutex>
#include <string>

/* Control de la GPU de Kangaroo (inerte hasta el bloque del host GPU). */
static std::atomic<int>        g_usar_gpu(0);
static std::atomic<long long>  g_gpu_saltos(0);
static std::mutex              g_gpu_estado_mtx;
static std::string             g_gpu_estado = "off";

extern "C" {

/* Usar o no la GPU en la próxima búsqueda de Kangaroo. */
JNIEXPORT void JNICALL
Java_com_hunter_btc_HunterEngine_setUsarGpu(JNIEnv *, jobject, jboolean v) {
    g_usar_gpu.store(v ? 1 : 0);
}

/* Saltos hechos por la GPU en esta búsqueda (ya incluidos en el total). */
JNIEXPORT jlong JNICALL
Java_com_hunter_btc_HunterEngine_gpuSaltos(JNIEnv *, jobject) {
    return (jlong)g_gpu_saltos.load();
}

/* Qué está haciendo la GPU. "off" mientras el host GPU no esté portado a Rust. */
JNIEXPORT jstring JNICALL
Java_com_hunter_btc_HunterEngine_gpuEstado(JNIEnv *env, jobject) {
    std::lock_guard<std::mutex> lk(g_gpu_estado_mtx);
    return env->NewStringUTF(g_gpu_estado.c_str());
}

} // extern "C"
