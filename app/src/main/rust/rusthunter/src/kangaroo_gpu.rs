//! Kangaroo en la GPU (gpu/gpu_kangaroo.h), con Vulkan (ash).
//!
//! La GPU da los saltos (kangaroo.comp → kangaroo.spv). La CPU, entre tanda y
//! tanda, recoge los puntos distinguidos y los mete en la MISMA tabla que los
//! hilos de CPU (c.tabla), así que una colisión GPU↔CPU también resuelve; y
//! suelta de nuevo los canguros aparcados, todos de una vez y en progresión
//! (Montgomery), que cuesta una suma por canguro.
//!
//! Sólo con el mapa de negación (c.negacion), que es el motor que hay en la GPU.
//!
//! Es un submódulo de `kangaroo`, así que ve sus elementos privados (el contexto
//! Kg, la tabla, las ops escalares y kg_resolver) por `super::`.
//!
//! AVISO: sin GPU Vulkan en el entorno de compilación va SIN PROBAR EN MÓVIL.

use std::ffi::CStr;
use std::sync::atomic::Ordering;

use ash::vk;

use super::{
    kg_mul_g, kg_resolver, sc_add_n, sc_bits, sc_cmp, sc_neg_n, sc_shr, sc_sub_n, Kg, Sc,
    KG_MAX_JUMPS,
};
use crate::ec::field::{self as f, Fe};
use crate::ec::group::{self, Jp};
use crate::gpu::{spv_palabras, tipo_memoria_host, KANGAROO_SPV};

/// kx(4 u32)+dist(8)+manso(1)+obj(1) en cada registro distinguido; el salvaje
/// lleva su objetivo, así que la GPU sirve a varias pubkeys a la vez.
const GK_ST: usize = 72;
const GK_REC: usize = 14;

#[inline]
fn sc_zero() -> Sc {
    [0; 4]
}
#[inline]
fn sc_u64(v: u64) -> Sc {
    [v, 0, 0, 0]
}
#[inline]
fn es_cero(d: &Sc) -> bool {
    d[0] | d[1] | d[2] | d[3] == 0
}
#[inline]
fn normalizar(p: &Jp) -> (Fe, Fe) {
    group::a_afin(p).unwrap_or((f::ZERO, f::ZERO))
}

unsafe fn put(dst: *mut u32, v: &[u64; 4]) {
    for i in 0..4 {
        *dst.add(2 * i) = v[i] as u32;
        *dst.add(2 * i + 1) = (v[i] >> 32) as u32;
    }
}
unsafe fn get(src: *const u32) -> [u64; 4] {
    let mut v = [0u64; 4];
    for i in 0..4 {
        v[i] = (*src.add(2 * i) as u64) | ((*src.add(2 * i + 1) as u64) << 32);
    }
    v
}

pub(super) struct GpuKg {
    // entry mantiene cargada libvulkan mientras viva la instancia/el dispositivo;
    // pd se usa al crear. No se vuelven a leer, pero deben seguir vivos.
    #[allow(dead_code)]
    entry: ash::Entry,
    inst: ash::Instance,
    dev: ash::Device,
    #[allow(dead_code)]
    pd: vk::PhysicalDevice,
    q: vk::Queue,
    buf: [vk::Buffer; 4],
    mem: [vk::DeviceMemory; 4],
    map: [*mut u8; 4],
    tam: [vk::DeviceSize; 4],
    modl: vk::ShaderModule,
    dsl: vk::DescriptorSetLayout,
    pl: vk::PipelineLayout,
    pipe: vk::Pipeline,
    dp: vk::DescriptorPool,
    ds: vk::DescriptorSet,
    cp: vk::CommandPool,
    fence: vk::Fence,
    n_inv: u32,
    kpi: u32,
    total: u32,
    maxdp: u32,
    rng: u64,
    saltos: i64,
    pub nombre: String,
}

impl Drop for GpuKg {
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
            for i in 0..4 {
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

impl GpuKg {
    pub(super) fn saltos(&self) -> i64 {
        self.saltos
    }

    // ── soltar canguros (lo mismo que soltar() de kg_run con negación) ──

    /// Un valor al azar en [0, lim).
    fn azar(&mut self, lim: &Sc) -> Sc {
        let lb = sc_bits(lim);
        for _ in 0..128 {
            let mut out = [0u64; 4];
            for j in 0..4 {
                self.rng ^= self.rng << 13;
                self.rng ^= self.rng >> 7;
                self.rng ^= self.rng << 17;
                out[j] = self.rng;
            }
            let top = ((lb - 1) / 64).max(0) as usize;
            let sh = (lb - 1) % 64;
            for j in (top + 1..4).rev() {
                out[j] = 0;
            }
            if sh < 63 {
                out[top] &= (1u64 << ((sh + 1).max(0) as u32)) - 1;
            }
            if sc_cmp(&out, lim) < 0 {
                return out;
            }
        }
        sc_u64(1)
    }

    /// a / m, con m pequeño.
    fn div(a: &Sc, m: u32) -> Sc {
        let mut r = [0u64; 4];
        let mut resto: u128 = 0;
        for i in (0..4).rev() {
            let t = (resto << 64) | a[i] as u128;
            r[i] = (t / m as u128) as u64;
            resto = t % m as u128;
        }
        r
    }

    /// El punto de salida de la distancia d: d·G (manso) u objetivo+d·G (salvaje).
    /// None si sale el infinito.
    fn punto(c: &Kg, d: &Sc, manso: bool, obj: usize) -> Option<Jp> {
        if es_cero(d) {
            if manso {
                return None;
            }
            return Some(c.objetivo[obj]);
        }
        let dg = kg_mul_g(d);
        let r = if !manso {
            let (dx, dy) = normalizar(&dg);
            group::sumar_afin(&c.objetivo[obj], &dx, &dy)
        } else {
            dg
        };
        if r.es_infinito() {
            None
        } else {
            Some(r)
        }
    }

    /// Suelta un canguro kid. [obj] es el objetivo del salvaje (0 para mansos).
    fn soltar(&mut self, c: &Kg, kid: u32, manso: bool, obj: usize) {
        let d: Sc;
        let x: Fe;
        let y: Fe;
        if manso {
            d = self.azar(&c.medio);
            let dg = kg_mul_g(&d);
            let (xx, yy) = normalizar(&dg);
            x = xx;
            y = yy;
        } else {
            let mut octavo = sc_shr(&c.medio, 2);
            if sc_bits(&octavo) == 0 {
                octavo = sc_u64(2);
            }
            let dieci = sc_shr(&octavo, 1);
            let u = self.azar(&octavo);
            let mut dd = sc_sub_n(&u, &dieci);
            if es_cero(&dd) {
                dd = sc_u64(1);
            }
            let dg = kg_mul_g(&dd);
            let (dx, dy) = normalizar(&dg);
            let w2 = group::sumar_afin(&c.objetivo[obj], &dx, &dy);
            if w2.es_infinito() {
                x = c.obj_x[obj];
                y = c.obj_y[obj];
                dd = sc_zero();
            } else {
                let (xx, yy) = normalizar(&w2);
                x = xx;
                y = yy;
            }
            d = dd;
        }
        self.escribir(kid, &x, &y, &d, manso, obj);
    }

    /// Escribe el estado de un canguro en el buffer de la GPU (negación: y par,
    /// el signo en el bit 0 de las banderas; bit 1 = manso; st[70] = objetivo).
    fn escribir(&self, kid: u32, x: &Fe, y: &Fe, d: &Sc, manso: bool, obj: usize) {
        unsafe {
            let st = (self.map[0] as *mut u32).add(kid as usize * GK_ST);
            // poner a cero los GK_ST u32
            std::ptr::write_bytes(st, 0, GK_ST);
            let mut fl = if manso { 2u32 } else { 0u32 };
            let mut yy = *y;
            if yy[0] & 1 == 1 {
                yy = f::sub(&f::ZERO, &yy);
                fl |= 1;
            }
            put(st, x);
            put(st.add(8), &yy);
            put(st.add(16), d);
            *st.add(24) = fl;
            *st.add(70) = if manso { 0 } else { obj as u32 };
        }
    }

    /// Suelta n canguros del mismo tipo (y objetivo) en progresión, con una sola
    /// inversión (Montgomery). d_i = d_0 + i·D, cada punto el anterior + D·G.
    fn soltar_tipo(&mut self, c: &Kg, kids: &[u32], manso: bool, obj: usize) {
        let n = kids.len() as u32;
        if n == 0 {
            return;
        }
        let (ini, ancho) = if manso {
            (sc_zero(), c.medio)
        } else {
            let mut ancho = sc_shr(&c.medio, 2);
            if sc_bits(&ancho) == 0 {
                ancho = sc_u64(2);
            }
            let dieci = sc_shr(&ancho, 1);
            (sc_neg_n(&dieci), ancho)
        };
        let dd = Self::div(&ancho, n.max(1));
        if n < 16 || sc_bits(&dd) == 0 {
            for &kid in kids {
                self.soltar(c, kid, manso, obj);
            }
            return;
        }
        let off = self.azar(&dd);
        let mut d = sc_add_n(&ini, &off);
        let dgj = kg_mul_g(&dd);
        let (dx, dy) = normalizar(&dgj);

        let nn = n as usize;
        let mut p: Vec<Jp> = vec![Jp::infinito(); nn];
        let mut dist: Vec<Sc> = vec![[0u64; 4]; nn];
        let mut pfx: Vec<Fe> = vec![f::ZERO; nn];
        let mut ok: Vec<bool> = vec![false; nn];

        let mut punto = Self::punto(c, &d, manso, obj);
        p[0] = punto.unwrap_or_else(Jp::infinito);
        for i in 0..nn {
            if i > 0 {
                d = sc_add_n(&d, &dd);
                if let Some(prev) = punto {
                    let r = group::sumar_afin(&prev, &dx, &dy);
                    if r.es_infinito() {
                        punto = None;
                    } else {
                        punto = Some(r);
                        p[i] = r;
                    }
                }
                // Infinito: se rehace entero; si sigue, ese canguro va aparte.
                if punto.is_none() {
                    punto = Self::punto(c, &d, manso, obj);
                    if let Some(r) = punto {
                        p[i] = r;
                    }
                }
            }
            dist[i] = d;
            ok[i] = punto.is_some();
        }
        // Montgomery: pfx[i] = z_0·…·z_i de los válidos.
        let mut acc = f::ONE;
        for i in 0..nn {
            if ok[i] {
                acc = f::mul(&acc, &p[i].z);
            }
            pfx[i] = acc;
        }
        let mut inv = f::inv(&acc);
        for k in (0..nn).rev() {
            if !ok[k] {
                self.soltar(c, kids[k], manso, obj);
                continue;
            }
            let zi = if k > 0 {
                let zi = f::mul(&inv, &pfx[k - 1]);
                inv = f::mul(&inv, &p[k].z);
                zi
            } else {
                inv
            };
            let z2 = f::sqr(&zi);
            let z3 = f::mul(&z2, &zi);
            let x = f::mul(&p[k].x, &z2);
            let y = f::mul(&p[k].y, &z3);
            self.escribir(kids[k], &x, &y, &dist[k], manso, obj);
        }
    }

    /// Suelta una lista: mansos juntos; salvajes agrupados POR OBJETIVO (el kid j
    /// va al objetivo (kid/2)%n_obj, el mismo reparto que la CPU).
    fn soltar_lote(&mut self, c: &Kg, kids: &[u32], mansos: &[u8]) {
        let nobj = if c.n_obj > 0 { c.n_obj } else { 1 };
        let mut m: Vec<u32> = Vec::new();
        let mut s: Vec<Vec<u32>> = vec![Vec::new(); nobj];
        for i in 0..kids.len() {
            if mansos[i] != 0 {
                m.push(kids[i]);
            } else {
                s[(kids[i] / 2) as usize % nobj].push(kids[i]);
            }
        }
        if !m.is_empty() {
            self.soltar_tipo(c, &m, true, 0);
        }
        for (o, grupo) in s.iter().enumerate() {
            if !grupo.is_empty() {
                self.soltar_tipo(c, grupo, false, o);
            }
        }
    }

    // ── Vulkan ──

    unsafe fn buffer(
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

    /// Prepara la GPU para el contexto c (ya pasado por kg_setup). n_inv·kpi
    /// canguros. Suelta todos los canguros (puede tardar un par de segundos).
    pub(super) fn crear(
        c: &Kg,
        n_inv: u32,
        kpi: u32,
        semilla: u64,
    ) -> Result<GpuKg, String> {
        if !c.negacion {
            return Err("the GPU only runs the negation-map engine".into());
        }
        unsafe {
            let entry = ash::Entry::load().map_err(|_| "no Vulkan".to_string())?;
            let app = vk::ApplicationInfo::default().api_version(vk::make_api_version(0, 1, 0, 0));
            let ici = vk::InstanceCreateInfo::default().application_info(&app);
            let inst = entry.create_instance(&ici, None).map_err(|_| "no Vulkan")?;

            let interno = || -> Result<GpuKg, String> {
                let total = n_inv * kpi;
                let maxdp = total;
                let pds = inst
                    .enumerate_physical_devices()
                    .map_err(|_| "no Vulkan device")?;
                if pds.is_empty() {
                    return Err("no Vulkan device".into());
                }
                let pd = pds[0];
                let props = inst.get_physical_device_properties(pd);
                let nombre = crate::gpu::info::nombre_dispositivo(&props.device_name);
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

                let tam = [
                    (total as u64) * GK_ST as u64 * 4,
                    (KG_MAX_JUMPS as u64) * 24 * 4,
                    (4 + maxdp as u64 * GK_REC as u64 + total as u64) * 4,
                    (total as u64) * 8 * 4,
                ];
                let mut buf = [vk::Buffer::null(); 4];
                let mut mem = [vk::DeviceMemory::null(); 4];
                let mut map = [std::ptr::null_mut(); 4];
                for i in 0..4 {
                    let (b, m, p) = Self::buffer(&inst, &dev, pd, tam[i])?;
                    buf[i] = b;
                    mem[i] = m;
                    map[i] = p;
                }

                // Tabla de saltos: los 64 normales y los 64 de escape de kg_setup.
                let tptr = map[1] as *mut u32;
                for e in 0..KG_MAX_JUMPS {
                    put(tptr.add(e * 24), &c.jx[e]);
                    put(tptr.add(e * 24 + 8), &c.jy[e]);
                    put(tptr.add(e * 24 + 16), &c.jlen[e]);
                }
                if c.njumps != 64 || c.nesc != 64 {
                    return Err("unexpected jump table".into());
                }

                let mut g = GpuKg {
                    entry: entry.clone(),
                    inst: inst.clone(),
                    dev,
                    pd,
                    q,
                    buf,
                    mem,
                    map,
                    tam,
                    modl: vk::ShaderModule::null(),
                    dsl: vk::DescriptorSetLayout::null(),
                    pl: vk::PipelineLayout::null(),
                    pipe: vk::Pipeline::null(),
                    dp: vk::DescriptorPool::null(),
                    ds: vk::DescriptorSet::null(),
                    cp: vk::CommandPool::null(),
                    fence: vk::Fence::null(),
                    n_inv,
                    kpi,
                    total,
                    maxdp,
                    rng: if semilla != 0 {
                        semilla
                    } else {
                        0x9E3779B97F4A7C15
                    },
                    saltos: 0,
                    nombre,
                };

                // Soltar todos los canguros, en trozos, atento a que paren.
                const TROZO: u32 = 4096;
                let mut k0 = 0u32;
                while k0 < total {
                    if c.parar.load(Ordering::Relaxed) != 0
                        || c.encontrado.load(Ordering::Relaxed) != 0
                    {
                        return Err("stopped before starting".into());
                    }
                    let n = (total - k0).min(TROZO);
                    let mut kids = Vec::with_capacity(n as usize);
                    let mut mansos = Vec::with_capacity(n as usize);
                    for i in 0..n {
                        kids.push(k0 + i);
                        mansos.push(((k0 + i) & 1) as u8); // par = salvaje, impar = manso
                    }
                    g.soltar_lote(c, &kids, &mansos);
                    k0 += n;
                }
                std::ptr::write_bytes(g.map[2], 0, g.tam[2] as usize);

                // Pipeline.
                let palabras = spv_palabras(KANGAROO_SPV);
                let smci = vk::ShaderModuleCreateInfo::default().code(&palabras);
                g.modl = g.dev.create_shader_module(&smci, None).map_err(|_| "shader")?;
                let lb: Vec<vk::DescriptorSetLayoutBinding> = (0..4)
                    .map(|i| {
                        vk::DescriptorSetLayoutBinding::default()
                            .binding(i)
                            .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                            .descriptor_count(1)
                            .stage_flags(vk::ShaderStageFlags::COMPUTE)
                    })
                    .collect();
                let dli = vk::DescriptorSetLayoutCreateInfo::default().bindings(&lb);
                g.dsl = g
                    .dev
                    .create_descriptor_set_layout(&dli, None)
                    .map_err(|_| "layout")?;
                let dsls = [g.dsl];
                let pcr = [vk::PushConstantRange::default()
                    .stage_flags(vk::ShaderStageFlags::COMPUTE)
                    .offset(0)
                    .size(7 * 4)];
                let pli = vk::PipelineLayoutCreateInfo::default()
                    .set_layouts(&dsls)
                    .push_constant_ranges(&pcr);
                g.pl = g
                    .dev
                    .create_pipeline_layout(&pli, None)
                    .map_err(|_| "pipeline layout")?;
                let main = CStr::from_bytes_with_nul(b"main\0").unwrap();
                let stage = vk::PipelineShaderStageCreateInfo::default()
                    .stage(vk::ShaderStageFlags::COMPUTE)
                    .module(g.modl)
                    .name(main);
                let cpi = [vk::ComputePipelineCreateInfo::default()
                    .stage(stage)
                    .layout(g.pl)];
                g.pipe = g
                    .dev
                    .create_compute_pipelines(vk::PipelineCache::null(), &cpi, None)
                    .map_err(|_| "pipeline")?[0];
                let ps = [vk::DescriptorPoolSize::default()
                    .ty(vk::DescriptorType::STORAGE_BUFFER)
                    .descriptor_count(4)];
                let dpi = vk::DescriptorPoolCreateInfo::default()
                    .max_sets(1)
                    .pool_sizes(&ps);
                g.dp = g
                    .dev
                    .create_descriptor_pool(&dpi, None)
                    .map_err(|_| "descriptor pool")?;
                let dsa = vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(g.dp)
                    .set_layouts(&dsls);
                g.ds = g
                    .dev
                    .allocate_descriptor_sets(&dsa)
                    .map_err(|_| "descriptor set")?[0];
                let dbi: Vec<[vk::DescriptorBufferInfo; 1]> = (0..4)
                    .map(|i| {
                        [vk::DescriptorBufferInfo::default()
                            .buffer(g.buf[i])
                            .offset(0)
                            .range(g.tam[i])]
                    })
                    .collect();
                let wds: Vec<vk::WriteDescriptorSet> = (0..4)
                    .map(|i| {
                        vk::WriteDescriptorSet::default()
                            .dst_set(g.ds)
                            .dst_binding(i as u32)
                            .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                            .buffer_info(&dbi[i])
                    })
                    .collect();
                g.dev.update_descriptor_sets(&wds, &[]);
                let cpci = vk::CommandPoolCreateInfo::default()
                    .queue_family_index(fam)
                    .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);
                g.cp = g
                    .dev
                    .create_command_pool(&cpci, None)
                    .map_err(|_| "command pool")?;
                let fci = vk::FenceCreateInfo::default();
                g.fence = g.dev.create_fence(&fci, None).map_err(|_| "fence")?;
                Ok(g)
            };
            match interno() {
                Ok(g) => Ok(g),
                Err(e) => {
                    inst.destroy_instance(None);
                    Err(e)
                }
            }
        }
    }

    /// Una tanda: `pasos` saltos por canguro. Devuelve los segundos que tardó.
    pub(super) fn tanda(&mut self, c: &Kg, pasos: u32) -> f64 {
        unsafe {
            let cba = vk::CommandBufferAllocateInfo::default()
                .command_pool(self.cp)
                .level(vk::CommandBufferLevel::PRIMARY)
                .command_buffer_count(1);
            let cb = match self.dev.allocate_command_buffers(&cba) {
                Ok(v) => v[0],
                Err(_) => return 0.0,
            };
            let bi = vk::CommandBufferBeginInfo::default()
                .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
            let _ = self.dev.begin_command_buffer(cb, &bi);
            self.dev
                .cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, self.pipe);
            self.dev.cmd_bind_descriptor_sets(
                cb,
                vk::PipelineBindPoint::COMPUTE,
                self.pl,
                0,
                &[self.ds],
                &[],
            );
            let mut tope = if c.dbits < 27 {
                20u64 << c.dbits
            } else {
                0xFFFF_FFFF
            };
            if tope > 0xFFFF_FFFF {
                tope = 0xFFFF_FFFF;
            }
            let pcv: [u32; 7] = [
                self.kpi,
                pasos,
                c.dmask as u32,
                (c.dmask >> 32) as u32,
                tope as u32,
                self.maxdp,
                self.total,
            ];
            let bytes = std::slice::from_raw_parts(pcv.as_ptr() as *const u8, 7 * 4);
            self.dev.cmd_push_constants(
                cb,
                self.pl,
                vk::ShaderStageFlags::COMPUTE,
                0,
                bytes,
            );
            self.dev.cmd_dispatch(cb, (self.n_inv + 63) / 64, 1, 1);
            let _ = self.dev.end_command_buffer(cb);
            let cbs = [cb];
            let si = [vk::SubmitInfo::default().command_buffers(&cbs)];
            let _ = self.dev.reset_fences(&[self.fence]);
            let t0 = std::time::Instant::now();
            let _ = self.dev.queue_submit(self.q, &si, self.fence);
            let _ = self
                .dev
                .wait_for_fences(&[self.fence], true, 120_000_000_000);
            let seg = t0.elapsed().as_secs_f64();
            self.dev.free_command_buffers(self.cp, &cbs);

            // Recoger: distinguidos a la tabla, aparcados otra vez sueltos.
            let s = self.map[2] as *mut u32;
            let ndp = (*s.add(0)).min(self.maxdp);
            let nre = (*s.add(1)).min(self.total);
            let salt = *s.add(2) as i64;
            c.saltos.fetch_add(salt, Ordering::Relaxed);
            self.saltos += salt;
            for j in 0..ndp {
                if c.encontrado.load(Ordering::Relaxed) != 0 {
                    break;
                }
                let o = s.add(4 + j as usize * GK_REC);
                let kx = [
                    (*o.add(0) as u64) | ((*o.add(1) as u64) << 32),
                    (*o.add(2) as u64) | ((*o.add(3) as u64) << 32),
                ];
                let d = get(o.add(4));
                let manso = *o.add(12) as i32;
                let ogpu = *o.add(13) as i32; // objetivo del salvaje (0 si manso)
                let col = {
                    let mut t = c.tabla.lock().unwrap_or_else(|e| e.into_inner());
                    t.insert(&kx, &d, manso, ogpu)
                };
                if col.res {
                    let obj = if manso != 0 { col.otro_obj } else { ogpu } as usize;
                    kg_resolver(c, &d, manso != 0, &col.otro, obj);
                } else if col.mismo {
                    c.pegados.fetch_add(1, Ordering::Relaxed);
                }
            }
            // aparcados: sus kids van tras los maxdp registros distinguidos.
            let rbase = s.add(4 + self.maxdp as usize * GK_REC);
            let mut kids: Vec<u32> = Vec::with_capacity(nre as usize);
            let mut mansos: Vec<u8> = Vec::with_capacity(nre as usize);
            for j in 0..nre {
                let kid = *rbase.add(j as usize);
                if kid >= self.total {
                    continue;
                }
                let st = (self.map[0] as *const u32).add(kid as usize * GK_ST);
                kids.push(kid);
                mansos.push(if *st.add(24) & 2 != 0 { 1 } else { 0 });
            }
            self.soltar_lote(c, &kids, &mansos);
            *s.add(0) = 0;
            *s.add(1) = 0;
            *s.add(2) = 0;
            seg
        }
    }
}
