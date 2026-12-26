//! gpuInfo (gpu_jni.cpp): qué GPU tiene el móvil, sin medir nada. Rápido.

use ash::vk;

/// "nombre|fabricante|apiMaj.Min.Patch|driver|MiB|maxInvocaciones", o "" si no hay Vulkan.
pub fn info() -> String {
    let entry = match unsafe { ash::Entry::load() } {
        Ok(e) => e,
        Err(_) => return String::new(),
    };
    let app = vk::ApplicationInfo::default().api_version(vk::make_api_version(0, 1, 0, 0));
    let ici = vk::InstanceCreateInfo::default().application_info(&app);
    let inst = match unsafe { entry.create_instance(&ici, None) } {
        Ok(i) => i,
        Err(_) => return String::new(),
    };
    let salida = (|| {
        let pds = unsafe { inst.enumerate_physical_devices() }.unwrap_or_default();
        if pds.is_empty() {
            return String::new();
        }
        let p = unsafe { inst.get_physical_device_properties(pds[0]) };
        let fab = match p.vendor_id {
            0x13B5 => "ARM (Mali)",
            0x5143 => "Qualcomm (Adreno)",
            0x144D => "Samsung (Xclipse)",
            0x1010 => "Imagination (PowerVR)",
            0x1002 => "AMD",
            0x10DE => "NVIDIA",
            0x8086 => "Intel",
            0x10005 => "Mesa (software)",
            _ => "other",
        };
        let mp = unsafe { inst.get_physical_device_memory_properties(pds[0]) };
        let mut mb: u64 = 0;
        for i in 0..mp.memory_heap_count as usize {
            if mp.memory_heaps[i]
                .flags
                .contains(vk::MemoryHeapFlags::DEVICE_LOCAL)
            {
                mb += mp.memory_heaps[i].size >> 20;
            }
        }
        let nombre = nombre_dispositivo(&p.device_name);
        let a = p.api_version;
        format!(
            "{}|{}|{}.{}.{}|{}|{}|{}",
            nombre,
            fab,
            vk::api_version_major(a),
            vk::api_version_minor(a),
            vk::api_version_patch(a),
            p.driver_version,
            mb,
            p.limits.max_compute_work_group_invocations
        )
    })();
    unsafe { inst.destroy_instance(None) };
    salida
}

/// deviceName es un [c_char; 256] terminado en NUL.
pub(crate) fn nombre_dispositivo(raw: &[core::ffi::c_char]) -> String {
    let bytes: Vec<u8> = raw
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as u8)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}
