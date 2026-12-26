//! Minero en la GPU (minero_gpu.h + minero_gpu_params.h → minero.comp/minero.spv).
//! Dos buffers visibles por la CPU (parámetros y resultado). Cada tanda se
//! prepara, se lanza y se espera; quien llama ajusta el tamaño a ~0,1 s.

use std::ffi::CStr;

use ash::vk;

use super::{spv_palabras, tipo_memoria_host, MINERO_SPV};
use crate::minero::{comprimir, min_tanda, MinResultado, MIN_H0};

const GM_ITER: u32 = 32; // nonces por invocación
const GM_LOCAL: u32 = 64; // invocaciones por grupo (local_size_x del shader)
const MIN_GPU_CAND: usize = 256;

#[repr(C)]
struct MinGpuParams {
    mid: [u32; 8],
    cola: [u32; 4],
    obj: [u32; 8],
    base: u32,
    limite: u32,
    iter: u32,
    relleno: u32,
}
#[repr(C)]
struct MinGpuRes {
    min_cand: u32,
    mejor_z: u32,
    mejor_n: u32,
    n: u32,
    cand: [u32; MIN_GPU_CAND],
}

fn params(p: &mut MinGpuParams, cab: &[u8; 80], desde: u32, cuantos: u32, obj: &[u32; 8]) {
    let mut mid = MIN_H0;
    let mut primero = [0u8; 64];
    primero.copy_from_slice(&cab[0..64]);
    comprimir(&mut mid, &primero); // una vez por tanda: la de software basta
    p.mid = mid;
    for i in 0..3 {
        p.cola[i] = u32::from_be_bytes([
            cab[64 + 4 * i],
            cab[65 + 4 * i],
            cab[66 + 4 * i],
            cab[67 + 4 * i],
        ]);
    }
    p.cola[3] = 0;
    p.obj = *obj;
    p.base = desde;
    p.limite = cuantos;
    p.iter = GM_ITER;
    p.relleno = 0;
}

fn res_iniciar(r: &mut MinGpuRes) {
    r.min_cand = 0xffff_ffff;
    r.mejor_z = 0;
    r.mejor_n = 0;
    r.n = 0;
}

/// Comprueba los candidatos de la GPU con el hash entero (en orden) y, si hay
/// premio, cuenta los hashes hasta él; si no, todos. Igual que min_gpu_leer.
fn leer(
    r: &MinGpuRes,
    cab: &[u8; 80],
    desde: u32,
    cuantos: u32,
    obj: &[u32; 8],
    mr: &mut MinResultado,
) -> u64 {
    mr.mejor_ceros = r.mejor_z as i32;
    mr.mejor_nonce = desde.wrapping_add(r.mejor_n);
    mr.encontrado = -1;
    let mut c = [0u32; MIN_GPU_CAND + 1];
    let mut n = (if (r.n as usize) < MIN_GPU_CAND {
        r.n as usize
    } else {
        MIN_GPU_CAND
    }) as usize;
    c[..n].copy_from_slice(&r.cand[..n]);
    if r.min_cand < cuantos {
        c[n] = r.min_cand;
        n += 1;
    }
    // ordenar c[0..n] por inserción
    for i in 1..n {
        let v = c[i];
        let mut j = i;
        while j > 0 && c[j - 1] > v {
            c[j] = c[j - 1];
            j -= 1;
        }
        c[j] = v;
    }
    for i in 0..n {
        if c[i] >= cuantos || (i > 0 && c[i] == c[i - 1]) {
            continue;
        }
        let mut t = MinResultado {
            encontrado: -1,
            mejor_ceros: -1,
            mejor_nonce: 0,
        };
        min_tanda(cab, desde.wrapping_add(c[i]), 1, obj, &mut t);
        if t.mejor_ceros > mr.mejor_ceros
            || (t.mejor_ceros == mr.mejor_ceros && mr.mejor_ceros >= 32)
        {
            mr.mejor_ceros = t.mejor_ceros;
            mr.mejor_nonce = t.mejor_nonce;
        }
        if t.encontrado >= 0 {
            mr.encontrado = t.encontrado;
            return c[i] as u64 + 1;
        }
    }
    cuantos as u64
}

pub struct GpuMin {
    entry: ash::Entry,
    inst: ash::Instance,
    dev: ash::Device,
    pd: vk::PhysicalDevice,
    q: vk::Queue,
    buf: [vk::Buffer; 2],
    mem: [vk::DeviceMemory; 2],
    map: [*mut u8; 2],
    modl: vk::ShaderModule,
    dsl: vk::DescriptorSetLayout,
    pl: vk::PipelineLayout,
    pipe: vk::Pipeline,
    dp: vk::DescriptorPool,
    ds: vk::DescriptorSet,
    cp: vk::CommandPool,
    cb: vk::CommandBuffer,
    fence: vk::Fence,
    pub nombre: String,
}

impl Drop for GpuMin {
    fn drop(&mut self) {
        unsafe {
            let _ = self.dev.device_wait_idle();
            if self.fence != vk::Fence::null() {
                self.dev.destroy_fence(self.fence, None);
            }
            if self.cp != vk::CommandPool::null() {
                self.dev.destroy_command_pool(self.cp, None);
            }
            if self.dp != vk::DescriptorPool::null() {
                self.dev.destroy_descriptor_pool(self.dp, None);
            }
            if self.pipe != vk::Pipeline::null() {
                self.dev.destroy_pipeline(self.pipe, None);
            }
            if self.pl != vk::PipelineLayout::null() {
                self.dev.destroy_pipeline_layout(self.pl, None);
            }
            if self.dsl != vk::DescriptorSetLayout::null() {
                self.dev.destroy_descriptor_set_layout(self.dsl, None);
            }
            if self.modl != vk::ShaderModule::null() {
                self.dev.destroy_shader_module(self.modl, None);
            }
            for i in 0..2 {
                if !self.map[i].is_null() {
                    self.dev.unmap_memory(self.mem[i]);
                }
                if self.buf[i] != vk::Buffer::null() {
                    self.dev.destroy_buffer(self.buf[i], None);
                }
                if self.mem[i] != vk::DeviceMemory::null() {
                    self.dev.free_memory(self.mem[i], None);
                }
            }
            self.dev.destroy_device(None);
            self.inst.destroy_instance(None);
        }
    }
}

unsafe fn crear_buffer(
    inst: &ash::Instance,
    dev: &ash::Device,
    pd: vk::PhysicalDevice,
    bytes: vk::DeviceSize,
) -> Result<(vk::Buffer, vk::DeviceMemory, *mut u8), String> {
    let bci = vk::BufferCreateInfo::default()
        .size(bytes)
        .usage(vk::BufferUsageFlags::STORAGE_BUFFER)
        .sharing_mode(vk::SharingMode::EXCLUSIVE);
    let buf = dev.create_buffer(&bci, None).map_err(|_| "buffer")?;
    let mr = dev.get_buffer_memory_requirements(buf);
    let mp = inst.get_physical_device_memory_properties(pd);
    let t = tipo_memoria_host(&mp, mr.memory_type_bits).ok_or("no host-visible memory")?;
    let mai = vk::MemoryAllocateInfo::default()
        .allocation_size(mr.size)
        .memory_type_index(t);
    let mem = dev.allocate_memory(&mai, None).map_err(|_| "memory")?;
    dev.bind_buffer_memory(buf, mem, 0).map_err(|_| "bind")?;
    let ptr = dev
        .map_memory(mem, 0, bytes, vk::MemoryMapFlags::empty())
        .map_err(|_| "map")? as *mut u8;
    Ok((buf, mem, ptr))
}

impl GpuMin {
    pub fn crear() -> Result<GpuMin, String> {
        unsafe {
            let entry = ash::Entry::load().map_err(|_| "no Vulkan".to_string())?;
            let app = vk::ApplicationInfo::default().api_version(vk::make_api_version(0, 1, 0, 0));
            let ici = vk::InstanceCreateInfo::default().application_info(&app);
            let inst = entry.create_instance(&ici, None).map_err(|_| "no Vulkan")?;

            let crear_interno = || -> Result<GpuMin, String> {
                let pds = inst
                    .enumerate_physical_devices()
                    .map_err(|_| "no Vulkan device")?;
                if pds.is_empty() {
                    return Err("no Vulkan device".into());
                }
                let pd = pds[0];
                let props = inst.get_physical_device_properties(pd);
                let nombre = super::info::nombre_dispositivo(&props.device_name);
                let qf = inst.get_physical_device_queue_family_properties(pd);
                let fam = qf
                    .iter()
                    .position(|q| q.queue_flags.contains(vk::QueueFlags::COMPUTE))
                    .ok_or("no compute queue")? as u32;
                let prio = [1.0f32];
                let qci = [vk::DeviceQueueCreateInfo::default()
                    .queue_family_index(fam)
                    .queue_priorities(&prio)];
                let dci = vk::DeviceCreateInfo::default().queue_create_infos(&qci);
                let dev = inst.create_device(pd, &dci, None).map_err(|_| "device")?;
                let q = dev.get_device_queue(fam, 0);

                let (b0, m0, p0) =
                    crear_buffer(&inst, &dev, pd, std::mem::size_of::<MinGpuParams>() as u64)?;
                let (b1, m1, p1) =
                    crear_buffer(&inst, &dev, pd, std::mem::size_of::<MinGpuRes>() as u64)?;

                let palabras = spv_palabras(MINERO_SPV);
                let smci = vk::ShaderModuleCreateInfo::default().code(&palabras);
                let modl = dev.create_shader_module(&smci, None).map_err(|_| "shader")?;

                let lb: Vec<vk::DescriptorSetLayoutBinding> = (0..2)
                    .map(|i| {
                        vk::DescriptorSetLayoutBinding::default()
                            .binding(i)
                            .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                            .descriptor_count(1)
                            .stage_flags(vk::ShaderStageFlags::COMPUTE)
                    })
                    .collect();
                let dli = vk::DescriptorSetLayoutCreateInfo::default().bindings(&lb);
                let dsl = dev
                    .create_descriptor_set_layout(&dli, None)
                    .map_err(|_| "layout")?;
                let dsls = [dsl];
                let pli = vk::PipelineLayoutCreateInfo::default().set_layouts(&dsls);
                let pl = dev
                    .create_pipeline_layout(&pli, None)
                    .map_err(|_| "pipeline layout")?;

                let main = CStr::from_bytes_with_nul(b"main\0").unwrap();
                let stage = vk::PipelineShaderStageCreateInfo::default()
                    .stage(vk::ShaderStageFlags::COMPUTE)
                    .module(modl)
                    .name(main);
                let cpi = [vk::ComputePipelineCreateInfo::default()
                    .stage(stage)
                    .layout(pl)];
                let pipe = dev
                    .create_compute_pipelines(vk::PipelineCache::null(), &cpi, None)
                    .map_err(|_| "pipeline")?[0];

                let ps = [vk::DescriptorPoolSize::default()
                    .ty(vk::DescriptorType::STORAGE_BUFFER)
                    .descriptor_count(2)];
                let dpi = vk::DescriptorPoolCreateInfo::default()
                    .max_sets(1)
                    .pool_sizes(&ps);
                let dp = dev
                    .create_descriptor_pool(&dpi, None)
                    .map_err(|_| "descriptor pool")?;
                let dsa = vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(dp)
                    .set_layouts(&dsls);
                let ds = dev
                    .allocate_descriptor_sets(&dsa)
                    .map_err(|_| "descriptor set")?[0];
                let dbi0 = [vk::DescriptorBufferInfo::default()
                    .buffer(b0)
                    .offset(0)
                    .range(std::mem::size_of::<MinGpuParams>() as u64)];
                let dbi1 = [vk::DescriptorBufferInfo::default()
                    .buffer(b1)
                    .offset(0)
                    .range(std::mem::size_of::<MinGpuRes>() as u64)];
                let wds = [
                    vk::WriteDescriptorSet::default()
                        .dst_set(ds)
                        .dst_binding(0)
                        .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                        .buffer_info(&dbi0),
                    vk::WriteDescriptorSet::default()
                        .dst_set(ds)
                        .dst_binding(1)
                        .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                        .buffer_info(&dbi1),
                ];
                dev.update_descriptor_sets(&wds, &[]);

                let cpci = vk::CommandPoolCreateInfo::default()
                    .queue_family_index(fam)
                    .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);
                let cp = dev
                    .create_command_pool(&cpci, None)
                    .map_err(|_| "command pool")?;
                let cba = vk::CommandBufferAllocateInfo::default()
                    .command_pool(cp)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(1);
                let cb = dev
                    .allocate_command_buffers(&cba)
                    .map_err(|_| "command buffer")?[0];
                let fci = vk::FenceCreateInfo::default();
                let fence = dev.create_fence(&fci, None).map_err(|_| "fence")?;

                Ok(GpuMin {
                    entry: entry.clone(),
                    inst: inst.clone(),
                    dev,
                    pd,
                    q,
                    buf: [b0, b1],
                    mem: [m0, m1],
                    map: [p0, p1],
                    modl,
                    dsl,
                    pl,
                    pipe,
                    dp,
                    ds,
                    cp,
                    cb,
                    fence,
                    nombre,
                })
            };
            match crear_interno() {
                Ok(g) => Ok(g),
                Err(e) => {
                    inst.destroy_instance(None);
                    Err(e)
                }
            }
        }
    }

    /// Una tanda de [cuantos] nonces desde [desde]. -1 si la GPU falla.
    pub fn tanda(
        &mut self,
        cab: &[u8; 80],
        desde: u32,
        mut cuantos: u32,
        obj: &[u32; 8],
        mr: &mut MinResultado,
    ) -> i64 {
        if cuantos == 0 {
            return 0;
        }
        let resto = 0x1_0000_0000u64 - desde as u64;
        if cuantos as u64 > resto {
            cuantos = resto as u32;
        }
        unsafe {
            let p = &mut *(self.map[0] as *mut MinGpuParams);
            params(p, cab, desde, cuantos, obj);
            let r = &mut *(self.map[1] as *mut MinGpuRes);
            res_iniciar(r);
            let grupos = ((cuantos as u64 + (GM_ITER * GM_LOCAL) as u64 - 1)
                / (GM_ITER * GM_LOCAL) as u64) as u32;

            if self
                .dev
                .reset_command_buffer(self.cb, vk::CommandBufferResetFlags::empty())
                .is_err()
            {
                return -1;
            }
            let bi = vk::CommandBufferBeginInfo::default()
                .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
            if self.dev.begin_command_buffer(self.cb, &bi).is_err() {
                return -1;
            }
            self.dev
                .cmd_bind_pipeline(self.cb, vk::PipelineBindPoint::COMPUTE, self.pipe);
            self.dev.cmd_bind_descriptor_sets(
                self.cb,
                vk::PipelineBindPoint::COMPUTE,
                self.pl,
                0,
                &[self.ds],
                &[],
            );
            self.dev.cmd_dispatch(self.cb, grupos, 1, 1);
            let mb = [vk::MemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::SHADER_WRITE)
                .dst_access_mask(vk::AccessFlags::HOST_READ)];
            self.dev.cmd_pipeline_barrier(
                self.cb,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::PipelineStageFlags::HOST,
                vk::DependencyFlags::empty(),
                &mb,
                &[],
                &[],
            );
            if self.dev.end_command_buffer(self.cb).is_err() {
                return -1;
            }
            let cbs = [self.cb];
            let si = [vk::SubmitInfo::default().command_buffers(&cbs)];
            if self.dev.reset_fences(&[self.fence]).is_err() {
                return -1;
            }
            if self.dev.queue_submit(self.q, &si, self.fence).is_err() {
                return -1;
            }
            if self
                .dev
                .wait_for_fences(&[self.fence], true, 10_000_000_000)
                .is_err()
            {
                return -1;
            }
            let r = &*(self.map[1] as *const MinGpuRes);
            leer(r, cab, desde, cuantos, obj, mr) as i64
        }
    }
}
