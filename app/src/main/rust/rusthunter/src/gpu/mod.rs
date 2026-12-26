//! Motor GPU con Vulkan (ash): gpuInfo, el minero y el kangaroo.
//!
//! Porta el host de C++ (gpu/gpu_jni.cpp, gpu/minero_gpu.h, gpu/gpu_kangaroo.h).
//! Los shaders GLSL/SPIR-V no cambian: se incrustan desde .spv (ver minero.spv /
//! kangaroo.spv, generados de los cabeceros *_spv.h del C++).
//!
//! ash sólo son enlaces a Vulkan y un cargador dinámico de libvulkan; no compila
//! C. `Entry::load()` carga libvulkan.so del móvil en tiempo de ejecución.
//!
//! AVISO: este bloque no se puede probar aquí (no hay GPU Vulkan en el entorno de
//! compilación). Se valida que compila, enlaza y que el SPIR-V es coherente; el
//! camino real sobre hardware va SIN PROBAR EN MÓVIL.
#![allow(dead_code)]

use ash::vk;

pub mod info;
pub mod minero;
pub mod kangaroo;
pub mod jni;

/// Un valor del SPIR-V incrustado como palabras de 32 bits (alineado).
pub(crate) fn spv_palabras(bytes: &'static [u8]) -> Vec<u32> {
    let mut v = Vec::with_capacity(bytes.len() / 4);
    let mut i = 0;
    while i + 4 <= bytes.len() {
        v.push(u32::from_le_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]));
        i += 4;
    }
    v
}

pub(crate) const MINERO_SPV: &[u8] = include_bytes!("minero.spv");
pub(crate) const KANGAROO_SPV: &[u8] = include_bytes!("kangaroo.spv");

/// Índice del primer tipo de memoria visible y coherente para la CPU que valga
/// para `bits`. Igual que el bucle de gm_buffer/gk_buffer del C++.
pub(crate) fn tipo_memoria_host(
    mp: &vk::PhysicalDeviceMemoryProperties,
    bits: u32,
) -> Option<u32> {
    let want = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
    for t in 0..mp.memory_type_count {
        if (bits & (1 << t)) != 0
            && mp.memory_types[t as usize].property_flags.contains(want)
        {
            return Some(t);
        }
    }
    None
}
