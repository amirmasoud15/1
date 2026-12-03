//! Vulkan 1.0 subset (stage 17).
//!
//! The loader-level object graph is modelled in full — instance, physical
//! device, device, queues, memory, buffers, images, views, shader modules,
//! descriptor sets, pipelines, render passes, framebuffers, command pools and
//! command buffers, semaphores/fences and the Win32 surface + swapchain
//! extension. Command buffers really record, `vkQueueSubmit` really replays
//! them, and graphics pipelines execute their SPIR-V through `crate::spirv`,
//! so a Vulkan triangle produces pixels rather than a success code.
//!
//! Handles are guest pointers to allocator-owned objects; the loader keeps a
//! side table keyed by the handle value. Thunk ids are `VK_TH_BASE + index`
//! into `EXPORTS`, which is also what `vkGetInstanceProcAddr` resolves against.
//!
//! Honest limits: one physical device with one graphics queue family, no
//! sparse resources, no multi-sampling resolve, no compute pipelines, no
//! secondary command buffers, no timeline semaphores, and device memory is
//! host memory (so `vkMapMemory` is a direct pointer). See docs/PLAN.fa.md
//! stage 29.

use crate::cpu::Cpu;
use crate::ddraw::{present_surface, Surface};
use crate::dxbc::TexBind;
use crate::gdi::{galloc, read_px, write_px, MASK_ARGB};
use crate::spirv::{Spv, SpvBindings, SpvInputs, SpvVm, BI_FRAG_COORD, BI_POSITION,
                   BI_GLOBAL_INVOCATION_ID, BI_WORKGROUP_ID, BI_LOCAL_INVOCATION_ID,
                   BI_NUM_WORKGROUPS, BI_LOCAL_INVOCATION_INDEX};

pub const VK_TH_BASE: u32 = 500;

pub const VK_SUCCESS: u64 = 0;
pub const VK_NOT_READY: u64 = 1;
pub const VK_TIMEOUT: u64 = 2;
pub const VK_INCOMPLETE: u64 = 5;
pub const VK_ERROR_OUT_OF_HOST_MEMORY: u64 = 0xFFFF_FFFF_FFFF_FFFE; // -2
pub const VK_ERROR_INITIALIZATION_FAILED: u64 = 0xFFFF_FFFF_FFFF_FFFD; // -3
pub const VK_ERROR_FEATURE_NOT_PRESENT: u64 = 0xFFFF_FFFF_FFFF_FFF8; // -8
pub const VK_ERROR_EXTENSION_NOT_PRESENT: u64 = 0xFFFF_FFFF_FFFF_FFF9; // -7
pub const VK_SUBOPTIMAL_KHR: u64 = 1_000_001_003;

/// Exported entry points, in thunk-index order.
pub const EXPORTS: &[&str] = &[
    "vkCreateInstance", "vkDestroyInstance", "vkEnumeratePhysicalDevices",
    "vkGetPhysicalDeviceProperties", "vkGetPhysicalDeviceFeatures",
    "vkGetPhysicalDeviceMemoryProperties", "vkGetPhysicalDeviceQueueFamilyProperties",
    "vkGetPhysicalDeviceFormatProperties", "vkGetPhysicalDeviceSurfaceSupportKHR",
    "vkGetPhysicalDeviceSurfaceCapabilitiesKHR", "vkGetPhysicalDeviceSurfaceFormatsKHR",
    "vkGetPhysicalDeviceSurfacePresentModesKHR", "vkCreateDevice", "vkDestroyDevice",
    "vkGetDeviceQueue", "vkQueueSubmit", "vkQueueWaitIdle", "vkDeviceWaitIdle",
    "vkAllocateMemory", "vkFreeMemory", "vkMapMemory", "vkUnmapMemory",
    "vkCreateBuffer", "vkDestroyBuffer", "vkGetBufferMemoryRequirements", "vkBindBufferMemory",
    "vkCreateImage", "vkDestroyImage", "vkGetImageMemoryRequirements", "vkBindImageMemory",
    "vkCreateImageView", "vkDestroyImageView", "vkCreateShaderModule", "vkDestroyShaderModule",
    "vkCreatePipelineLayout", "vkDestroyPipelineLayout", "vkCreateRenderPass", "vkDestroyRenderPass",
    "vkCreateFramebuffer", "vkDestroyFramebuffer", "vkCreateGraphicsPipelines", "vkDestroyPipeline",
    "vkCreateCommandPool", "vkDestroyCommandPool", "vkAllocateCommandBuffers", "vkFreeCommandBuffers",
    "vkBeginCommandBuffer", "vkEndCommandBuffer", "vkResetCommandBuffer",
    "vkCmdBeginRenderPass", "vkCmdEndRenderPass", "vkCmdBindPipeline",
    "vkCmdBindVertexBuffers", "vkCmdBindIndexBuffer", "vkCmdBindDescriptorSets",
    "vkCmdSetViewport", "vkCmdSetScissor", "vkCmdDraw", "vkCmdDrawIndexed",
    "vkCmdClearColorImage", "vkCmdCopyBufferToImage", "vkCmdPipelineBarrier",
    "vkCreateSemaphore", "vkDestroySemaphore", "vkCreateFence", "vkDestroyFence",
    "vkWaitForFences", "vkResetFences", "vkCreateDescriptorSetLayout", "vkDestroyDescriptorSetLayout",
    "vkCreateDescriptorPool", "vkDestroyDescriptorPool", "vkAllocateDescriptorSets",
    "vkUpdateDescriptorSets", "vkCreateSampler", "vkDestroySampler",
    "vkCreateWin32SurfaceKHR", "vkDestroySurfaceKHR", "vkCreateSwapchainKHR", "vkDestroySwapchainKHR",
    "vkGetSwapchainImagesKHR", "vkAcquireNextImageKHR", "vkQueuePresentKHR",
    "vkGetInstanceProcAddr", "vkGetDeviceProcAddr",
    "vkEnumerateInstanceExtensionProperties", "vkEnumerateInstanceLayerProperties",
    "vkEnumerateDeviceExtensionProperties", "vkCmdPushConstants",
    "vkFlushMappedMemoryRanges", "vkInvalidateMappedMemoryRanges",
    "vkCreateComputePipelines", "vkCmdDispatch", "vkCmdDispatchIndirect",
];

const NARGS: &[u64] = &[
    3,2,3,2,2,2,3,3,4,3,4,4,4,2,4,4,1,1,4,3,6,2,4,3,3,4,4,3,3,4,4,3,4,3,4,3,4,3,4,3,6,3,
    4,3,3,4,2,1,2,3,1,3,5,4,8,4,4,5,6,6,6,9,4,3,4,3,5,3,4,3,4,3,3,5,4,3,4,3,4,3,4,6,2,
    2,2,3,2,4,6,3,3,
    6,4,4,
];

/// Stack arguments the entry point cleans up (x86 stdcall). Vulkan exports are
/// plain functions — the command buffer / device / instance is parameter 0,
/// not an extra `this` — so this is exactly the declared parameter count.
pub fn nargs(index: u32) -> u64 { NARGS.get(index as usize).copied().unwrap_or(0) }

pub fn index_of(name: &str) -> Option<u32> {
    for (i, &n) in EXPORTS.iter().enumerate() { if n == name { return Some(i as u32); } }
    None
}

// Vulkan entry points are plain functions (no COM `this`), so parameter 0
// is argument 0 — unlike the Direct3D/DXGI COM methods.
fn ca(cpu: &Cpu, n: usize) -> u64 { crate::win32::arg(cpu, n as u64) }
fn fb(x: u32) -> f32 { f32::from_bits(x) }
fn tb(x: f32) -> u32 { x.to_bits() }
fn ptrsz(cpu: &Cpu) -> u64 { if cpu.mode == 32 { 4 } else { 8 } }
fn rdptr(cpu: &Cpu, a: u64) -> u64 { if cpu.mode == 32 { cpu.mem.r32(a) as u64 } else { cpu.mem.r64(a) } }
fn wrptr(cpu: &mut Cpu, a: u64, v: u64) { if a == 0 { return; } if cpu.mode == 32 { cpu.mem.w32(a, v as u32); } else { cpu.mem.w64(a, v); } }
/// Struct field offset: x64 vs x86 layout.
fn o(cpu: &Cpu, x64: u64, x86: u64) -> u64 { if cpu.mode == 32 { x86 } else { x64 } }

// ---------------------------------------------------------------------------
// objects
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct VkImage {
    pub surf: Surface,
    pub fmt: u32,
    pub memory: u64,
    pub layout: u32,
    pub own_surface: bool,
}

#[derive(Clone)]
pub struct VkPipeline {
    pub vs: Option<Spv>,
    pub fs: Option<Spv>,
    pub cs: Option<Spv>,
    pub layout: u64,
    pub render_pass: u64,
    pub topology: u32,
    /// (binding, stride, per-instance)
    pub bindings: Vec<(u32, u32, u32)>,
    /// (location, binding, format, offset)
    pub attrs: Vec<(u32, u32, u32, u32)>,
    pub cull: u32,
    pub front_ccw: bool,
    pub depth_test: bool,
    pub depth_write: bool,
    pub blend: bool,
}

#[derive(Clone)]
pub enum VkCmd {
    BeginRenderPass { fb: u64, clears: Vec<[f32; 4]>, load_op: u32 },
    EndRenderPass,
    BindPipeline(u64),
    BindVertexBuffers { first: u32, buffers: Vec<u64>, offsets: Vec<u64> },
    BindIndexBuffer { buffer: u64, offset: u64, index_type: u32 },
    BindDescriptorSets { first: u32, sets: Vec<u64> },
    PushConstants { offset: u32, data: Vec<u32> },
    SetViewport { v: [f32; 6] },
    SetScissor { r: [i32; 4] },
    Draw { vc: u32, ic: u32, fv: u32, fi: u32 },
    DrawIndexed { ic: u32, inst: u32, fi: u32, vo: i32, fii: u32 },
    Dispatch { x: u32, y: u32, z: u32 },
    DispatchIndirect { buffer: u64, offset: u64 },
    ClearColorImage { image: u64, color: [f32; 4] },
    CopyBufferToImage { src: u64, dst: u64, w: u32, h: u32, off: u64, row_len: u32 },
    Barrier,
}

#[derive(Clone)]
pub enum VkObj {
    Instance,
    PhysicalDevice,
    Device,
    Queue { family: u32 },
    Surface { hwnd: u64 },
    Swapchain { surface: u64, images: Vec<u64>, cur: u32, fmt: u32, presents: u64, mode: u32 },
    Image(VkImage),
    ImageView { image: u64 },
    Buffer { size: u64, usage: u32, memory: u64, offset: u64 },
    Memory { addr: u64, size: u64 },
    ShaderModule { code: Vec<u32> },
    PipelineLayout { push_size: u32 },
    Pipeline(VkPipeline),
    RenderPass { load_op: u32, fmt: u32 },
    Framebuffer { views: Vec<u64>, w: u32, h: u32, rp: u64 },
    CommandPool,
    CommandBuffer { cmds: Vec<VkCmd>, recording: bool },
    Semaphore,
    Fence { signaled: bool },
    DescriptorSetLayout,
    DescriptorPool,
    DescriptorSet { buffers: Vec<(u32, u64, u64)>, images: Vec<(u32, u64, u64)> },
    Sampler { filter: u32, addr: u32 },
}

pub struct VkState {
    pub objs: std::collections::HashMap<u64, VkObj>,
    pub next: u64,
    pub ready: bool,
    pub draws: u64,
    pub pixels: u64,
    pub submits: u64,
    pub presents: u64,
    pub dispatches: u64,
}

impl VkState {
    pub fn new() -> VkState {
        VkState { objs: std::collections::HashMap::new(), next: 0x0B00_0000,
                  ready: false, draws: 0, pixels: 0, submits: 0, presents: 0, dispatches: 0 }
    }
}

pub fn register_thunks(cpu: &mut Cpu) {
    if cpu.vk.ready { return; }
    for i in 0..EXPORTS.len() as u32 {
        let id = VK_TH_BASE + i;
        cpu.thunks.insert(crate::win32::THUNK_BASE + id as u64 * crate::win32::THUNK_STRIDE, id);
        cpu.thunks.insert(crate::win32::THUNK_BASE32 + id as u64 * crate::win32::THUNK_STRIDE, id);
    }
    cpu.vk.ready = true;
}

fn alloc_handle(cpu: &mut Cpu, obj: VkObj) -> u64 {
    register_thunks(cpu);
    let ps = ptrsz(cpu);
    let h = galloc(cpu, ps * 4);
    // a loader dispatch table pointer lives at the start of dispatchable
    // handles; point it at the object itself so loaders can chain safely
    wrptr(cpu, h, h);
    cpu.vk.next += 16;
    cpu.vk.objs.insert(h, obj);
    h
}

/// Public allocator for integration tests that build Vulkan objects directly
/// (the in-module tests use `alloc_handle`). Registers thunks like the internal
/// path so handles behave identically.
pub fn alloc_handle_pub(cpu: &mut Cpu, obj: VkObj) -> u64 { alloc_handle(cpu, obj) }

fn obj(cpu: &Cpu, h: u64) -> Option<VkObj> { cpu.vk.objs.get(&h).cloned() }

fn buffer_addr(cpu: &Cpu, buf: u64, extra: u64) -> u64 {
    match obj(cpu, buf) {
        Some(VkObj::Buffer { memory, offset, .. }) => {
            match obj(cpu, memory) {
                Some(VkObj::Memory { addr, .. }) => addr + offset + extra,
                None => 0,
            }
        }
        _ => 0,
    }
}

// ---------------------------------------------------------------------------
// dispatch
// ---------------------------------------------------------------------------

pub fn dispatch(cpu: &mut Cpu, index: u32) -> u64 {
    match index {
        0 => { // vkCreateInstance
            let ci = ca(cpu, 0); let out = ca(cpu, 2);
            let h = alloc_handle(cpu, VkObj::Instance);
            if ci != 0 {
                let n = cpu.mem.r32(ci + o(cpu, 48, 24));
                let arr = rdptr(cpu, ci + o(cpu, 56, 28));
                for i in 0..n.min(32) {
                    let np = rdptr(cpu, arr + (i as u64) * ptrsz(cpu));
                    let name = cstr(cpu, np);
                    if !name.starts_with("VK_KHR_surface") && !name.starts_with("VK_KHR_win32_surface")
                        && !name.starts_with("VK_EXT_debug") {
                        crate::win32::log_unimplemented(cpu, "vulkan", &format!("instance extension {name}"));
                    }
                }
            }
            wrptr(cpu, out, h);
            VK_SUCCESS
        }
        1 => { let h = ca(cpu, 0); cpu.vk.objs.remove(&h); VK_SUCCESS }
        2 => { // vkEnumeratePhysicalDevices(instance, count, devices)
            let cp = ca(cpu, 1); let arr = ca(cpu, 2);
            let have = if cp != 0 { cpu.mem.r32(cp) } else { 0 };
            if cp != 0 { cpu.mem.w32(cp, 1); }
            if arr == 0 { return VK_SUCCESS; }
            if have == 0 { return VK_INCOMPLETE; }
            let pd = alloc_handle(cpu, VkObj::PhysicalDevice);
            wrptr(cpu, arr, pd);
            VK_SUCCESS
        }
        3 => { physical_properties(cpu, ca(cpu, 1)); VK_SUCCESS }
        4 => { // vkGetPhysicalDeviceFeatures: report a conservative core set
            let p = ca(cpu, 1);
            if p != 0 {
                for i in 0..55u64 { cpu.mem.w32(p + i * 4, 0); }
                cpu.mem.w32(p, 1);          // robustBufferAccess
                cpu.mem.w32(p + 4, 1);      // fullDrawIndexUint32
                cpu.mem.w32(p + 8, 1);      // imageCubeArray
                cpu.mem.w32(p + 12, 1);     // independentBlend
                cpu.mem.w32(p + 16, 1);     // geometryShader (accepted, not run)
                cpu.mem.w32(p + 28, 1);     // samplerAnisotropy
                cpu.mem.w32(p + 108, 1);    // shaderFloat64 off; keep honest below
                cpu.mem.w32(p + 108, 0);
            }
            VK_SUCCESS
        }
        5 => { memory_properties(cpu, ca(cpu, 1)); VK_SUCCESS }
        6 => { // vkGetPhysicalDeviceQueueFamilyProperties
            let cp = ca(cpu, 1); let arr = ca(cpu, 2);
            let have = if cp != 0 { cpu.mem.r32(cp) } else { 0 };
            if cp != 0 { cpu.mem.w32(cp, 1); }
            if arr == 0 { return VK_SUCCESS; }
            if have == 0 { return VK_INCOMPLETE; }
            cpu.mem.w32(arr, 0xF);       // GRAPHICS|COMPUTE|TRANSFER|SPARSE
            cpu.mem.w32(arr + 4, 1);     // queueCount
            cpu.mem.w32(arr + 8, 64);    // timestampValidBits
            cpu.mem.w32(arr + 12, 1); cpu.mem.w32(arr + 16, 1); cpu.mem.w32(arr + 20, 1);
            VK_SUCCESS
        }
        7 => { // vkGetPhysicalDeviceFormatProperties
            let p = ca(cpu, 2);
            if p != 0 {
                cpu.mem.w32(p, 0x1FFFF); cpu.mem.w32(p + 4, 0x1FFFF); cpu.mem.w32(p + 8, 0x1FFFF);
            }
            VK_SUCCESS
        }
        8 => { let p = ca(cpu, 3); if p != 0 { cpu.mem.w32(p, 1); } VK_SUCCESS }
        9 => { surface_capabilities(cpu, ca(cpu, 2)); VK_SUCCESS }
        10 => { // vkGetPhysicalDeviceSurfaceFormatsKHR
            let cp = ca(cpu, 2); let arr = ca(cpu, 3);
            let have = if cp != 0 { cpu.mem.r32(cp) } else { 0 };
            if cp != 0 { cpu.mem.w32(cp, 2); }
            if arr == 0 { return VK_SUCCESS; }
            if have == 0 { return VK_INCOMPLETE; }
            cpu.mem.w32(arr, 44); cpu.mem.w32(arr + 4, 0);      // B8G8R8A8_UNORM
            if have >= 2 { cpu.mem.w32(arr + 8, 50); cpu.mem.w32(arr + 12, 0); }
            VK_SUCCESS
        }
        11 => { // vkGetPhysicalDeviceSurfacePresentModesKHR
            let cp = ca(cpu, 2); let arr = ca(cpu, 3);
            let have = if cp != 0 { cpu.mem.r32(cp) } else { 0 };
            if cp != 0 { cpu.mem.w32(cp, 2); }
            if arr == 0 { return VK_SUCCESS; }
            if have == 0 { return VK_INCOMPLETE; }
            cpu.mem.w32(arr, 2); // FIFO
            if have >= 2 { cpu.mem.w32(arr + 4, 0); } // IMMEDIATE
            VK_SUCCESS
        }
        12 => { // vkCreateDevice
            let out = ca(cpu, 3);
            let h = alloc_handle(cpu, VkObj::Device);
            wrptr(cpu, out, h);
            VK_SUCCESS
        }
        13 => { let h = ca(cpu, 0); cpu.vk.objs.remove(&h); VK_SUCCESS }
        14 => { // vkGetDeviceQueue(device, family, index, out)
            let fam = ca(cpu, 1) as u32;
            let q = alloc_handle(cpu, VkObj::Queue { family: fam });
            wrptr(cpu, ca(cpu, 3), q);
            VK_SUCCESS
        }
        15 => queue_submit(cpu, ca(cpu, 0), ca(cpu, 1) as u32, ca(cpu, 2), ca(cpu, 3)),
        16 | 17 => VK_SUCCESS,
        18 => { // vkAllocateMemory(device, info, allocator, out)
            let info = ca(cpu, 1);
            let size = if info != 0 { cpu.mem.r64(info + o(cpu, 16, 8)) } else { 4096 };
            let size = size.max(16).min(256 * 1024 * 1024);
            let addr = galloc(cpu, size);
            let h = alloc_handle(cpu, VkObj::Memory { addr, size });
            wrptr(cpu, ca(cpu, 3), h);
            VK_SUCCESS
        }
        19 => { let h = ca(cpu, 1); cpu.vk.objs.remove(&h); VK_SUCCESS }
        20 => { // vkMapMemory(device, memory, offset, size, flags, ppData)
            let h = ca(cpu, 1); let off = ca(cpu, 2);
            match obj(cpu, h) {
                Some(VkObj::Memory { addr, .. }) => { wrptr(cpu, ca(cpu, 5), addr + off); VK_SUCCESS }
                None => VK_ERROR_INITIALIZATION_FAILED,
            }
        }
        21 => VK_SUCCESS,
        22 => { // vkCreateBuffer
            let ci = ca(cpu, 1);
            let size = if ci != 0 { cpu.mem.r64(ci + o(cpu, 24, 16)) } else { 256 };
            let usage = if ci != 0 { cpu.mem.r32(ci + o(cpu, 32, 24)) } else { 0 };
            let h = alloc_handle(cpu, VkObj::Buffer { size, usage, memory: 0, offset: 0 });
            wrptr(cpu, ca(cpu, 3), h);
            VK_SUCCESS
        }
        23 => { let h = ca(cpu, 1); cpu.vk.objs.remove(&h); VK_SUCCESS }
        24 | 28 => { // vkGet{Buffer,Image}MemoryRequirements
            let h = ca(cpu, 1); let p = ca(cpu, 2);
            let size = match obj(cpu, h) {
                Some(VkObj::Buffer { size, .. }) => size,
                Some(VkObj::Image(im)) => (im.surf.pitch as u64) * (im.surf.h as u64),
                _ => 256,
            };
            if p != 0 {
                cpu.mem.w64(p, size);
                cpu.mem.w64(p + 8, 16);
                cpu.mem.w32(p + 16, 0x1F);
            }
            VK_SUCCESS
        }
        25 => { // vkBindBufferMemory
            let b = ca(cpu, 1); let m = ca(cpu, 2); let off = ca(cpu, 3);
            if let Some(VkObj::Buffer { size, usage, .. }) = obj(cpu, b) {
                cpu.vk.objs.insert(b, VkObj::Buffer { size, usage, memory: m, offset: off });
            }
            VK_SUCCESS
        }
        26 => { // vkCreateImage
            let ci = ca(cpu, 1);
            let w = if ci != 0 { cpu.mem.r32(ci + o(cpu, 28, 20)) } else { 1 };
            let h = if ci != 0 { cpu.mem.r32(ci + o(cpu, 32, 24)) } else { 1 };
            let fmt = if ci != 0 { cpu.mem.r32(ci + o(cpu, 24, 16)) } else { 44 };
            let im = make_image(cpu, w, h, fmt, true);
            let hnd = alloc_handle(cpu, VkObj::Image(im));
            wrptr(cpu, ca(cpu, 3), hnd);
            VK_SUCCESS
        }
        27 => { let h = ca(cpu, 1); cpu.vk.objs.remove(&h); VK_SUCCESS }
        29 => { // vkBindImageMemory
            let i = ca(cpu, 1); let m = ca(cpu, 2);
            if let Some(VkObj::Image(mut im)) = obj(cpu, i) {
                im.memory = m;
                // alias the image onto the bound device memory so writes to
                // either are visible to the other, as a real driver would
                if let Some(VkObj::Memory { addr, size }) = obj(cpu, m) {
                    let need = (im.surf.pitch as u64) * (im.surf.h as u64);
                    if size >= need { im.surf.addr = addr; im.own_surface = false; }
                }
                cpu.vk.objs.insert(i, VkObj::Image(im));
            }
            VK_SUCCESS
        }
        30 => { // vkCreateImageView
            let ci = ca(cpu, 1);
            let image = if ci != 0 { rdptr(cpu, ci + o(cpu, 24, 12)) } else { 0 };
            let h = alloc_handle(cpu, VkObj::ImageView { image });
            wrptr(cpu, ca(cpu, 3), h);
            VK_SUCCESS
        }
        31 => { let h = ca(cpu, 1); cpu.vk.objs.remove(&h); VK_SUCCESS }
        32 => { // vkCreateShaderModule
            let ci = ca(cpu, 1);
            let size = if ci != 0 { cpu.mem.r64(ci + o(cpu, 24, 12)) as usize } else { 0 };
            let code_ptr = if ci != 0 { rdptr(cpu, ci + o(cpu, 32, 16)) } else { 0 };
            let mut code = Vec::new();
            if code_ptr != 0 && size >= 20 && size <= 16 * 1024 * 1024 {
                let bytes = cpu.mem.read(code_ptr, size);
                for i in 0..bytes.len() / 4 {
                    code.push(u32::from_le_bytes([bytes[i * 4], bytes[i * 4 + 1], bytes[i * 4 + 2], bytes[i * 4 + 3]]));
                }
            }
            if Spv::parse(&code).is_none() { return VK_ERROR_INITIALIZATION_FAILED; }
            let h = alloc_handle(cpu, VkObj::ShaderModule { code });
            wrptr(cpu, ca(cpu, 3), h);
            VK_SUCCESS
        }
        33 => { let h = ca(cpu, 1); cpu.vk.objs.remove(&h); VK_SUCCESS }
        34 => { // vkCreatePipelineLayout
            let ci = ca(cpu, 1);
            let mut push_size = 0u32;
            if ci != 0 {
                let n = cpu.mem.r32(ci + o(cpu, 32, 20));
                let arr = rdptr(cpu, ci + o(cpu, 40, 24));
                for i in 0..n.min(8) {
                    // VkPushConstantRange { stageFlags, offset, size }
                    let sz = cpu.mem.r32(arr + (i as u64) * 12 + 8);
                    let off = cpu.mem.r32(arr + (i as u64) * 12 + 4);
                    if off + sz > push_size { push_size = off + sz; }
                }
            }
            let h = alloc_handle(cpu, VkObj::PipelineLayout { push_size });
            wrptr(cpu, ca(cpu, 3), h);
            VK_SUCCESS
        }
        35 => { let h = ca(cpu, 1); cpu.vk.objs.remove(&h); VK_SUCCESS }
        36 => { // vkCreateRenderPass
            let ci = ca(cpu, 1);
            let mut load_op = 0u32; let mut fmt = 44u32;
            if ci != 0 {
                let n = cpu.mem.r32(ci + o(cpu, 20, 12));
                let arr = rdptr(cpu, ci + o(cpu, 24, 16));
                if n > 0 && arr != 0 {
                    fmt = cpu.mem.r32(arr + 4);
                    load_op = cpu.mem.r32(arr + 12);
                }
            }
            let h = alloc_handle(cpu, VkObj::RenderPass { load_op, fmt });
            wrptr(cpu, ca(cpu, 3), h);
            VK_SUCCESS
        }
        37 => { let h = ca(cpu, 1); cpu.vk.objs.remove(&h); VK_SUCCESS }
        38 => { // vkCreateFramebuffer
            let ci = ca(cpu, 1);
            let mut views = Vec::new();
            let mut w = 1; let mut h = 1; let mut rp = 0;
            if ci != 0 {
                rp = rdptr(cpu, ci + o(cpu, 24, 12));
                let n = cpu.mem.r32(ci + o(cpu, 32, 16));
                let arr = rdptr(cpu, ci + o(cpu, 40, 20));
                w = cpu.mem.r32(ci + o(cpu, 48, 24));
                h = cpu.mem.r32(ci + o(cpu, 52, 28));
                for i in 0..n.min(8) { views.push(rdptr(cpu, arr + (i as u64) * ptrsz(cpu))); }
            }
            let hnd = alloc_handle(cpu, VkObj::Framebuffer { views, w, h, rp });
            wrptr(cpu, ca(cpu, 3), hnd);
            VK_SUCCESS
        }
        39 => { let h = ca(cpu, 1); cpu.vk.objs.remove(&h); VK_SUCCESS }
        40 => create_graphics_pipelines(cpu),
        41 => { let h = ca(cpu, 1); cpu.vk.objs.remove(&h); VK_SUCCESS }
        42 => { let h = alloc_handle(cpu, VkObj::CommandPool); wrptr(cpu, ca(cpu, 3), h); VK_SUCCESS }
        43 => { let h = ca(cpu, 1); cpu.vk.objs.remove(&h); VK_SUCCESS }
        44 => { // vkAllocateCommandBuffers
            let ai = ca(cpu, 1); let arr = ca(cpu, 2);
            let n = if ai != 0 { cpu.mem.r32(ai + o(cpu, 28, 16)) } else { 1 };
            for i in 0..n.min(256) {
                let h = alloc_handle(cpu, VkObj::CommandBuffer { cmds: Vec::new(), recording: false });
                wrptr(cpu, arr + (i as u64) * ptrsz(cpu), h);
            }
            VK_SUCCESS
        }
        45 => { // vkFreeCommandBuffers
            let n = ca(cpu, 2); let arr = ca(cpu, 3);
            for i in 0..n.min(256) { let h = rdptr(cpu, arr + (i as u64) * ptrsz(cpu)); cpu.vk.objs.remove(&h); }
            VK_SUCCESS
        }
        46 => { // vkBeginCommandBuffer
            let h = ca(cpu, 0);
            cpu.vk.objs.insert(h, VkObj::CommandBuffer { cmds: Vec::new(), recording: true });
            VK_SUCCESS
        }
        47 => { // vkEndCommandBuffer
            let h = ca(cpu, 0);
            if let Some(VkObj::CommandBuffer { cmds, .. }) = obj(cpu, h) {
                cpu.vk.objs.insert(h, VkObj::CommandBuffer { cmds, recording: false });
            }
            VK_SUCCESS
        }
        48 => { let h = ca(cpu, 0);
            cpu.vk.objs.insert(h, VkObj::CommandBuffer { cmds: Vec::new(), recording: false }); VK_SUCCESS }
        49 => { // vkCmdBeginRenderPass
            let h = ca(cpu, 0); let bi = ca(cpu, 1);
            let mut fbh = 0; let mut clears = Vec::new(); let mut load_op = 0;
            if bi != 0 {
                let rp = rdptr(cpu, bi + o(cpu, 16, 8));
                fbh = rdptr(cpu, bi + o(cpu, 24, 12));
                let n = cpu.mem.r32(bi + o(cpu, 48, 32));
                let arr = rdptr(cpu, bi + o(cpu, 56, 36));
                if let Some(VkObj::RenderPass { load_op: lo, .. }) = obj(cpu, rp) { load_op = lo; }
                for i in 0..n.min(8) {
                    let b = arr + (i as u64) * 16;
                    clears.push([fb(cpu.mem.r32(b)), fb(cpu.mem.r32(b + 4)),
                                 fb(cpu.mem.r32(b + 8)), fb(cpu.mem.r32(b + 12))]);
                }
            }
            push_cmd(cpu, h, VkCmd::BeginRenderPass { fb: fbh, clears, load_op });
            VK_SUCCESS
        }
        50 => { push_cmd(cpu, ca(cpu, 0), VkCmd::EndRenderPass); VK_SUCCESS }
        51 => { push_cmd(cpu, ca(cpu, 0), VkCmd::BindPipeline(ca(cpu, 2))); VK_SUCCESS }
        52 => { // vkCmdBindVertexBuffers
            let h = ca(cpu, 0); let first = ca(cpu, 1) as u32; let n = ca(cpu, 2) as u32;
            let arr = ca(cpu, 3); let offs = ca(cpu, 4);
            let mut buffers = Vec::new(); let mut offsets = Vec::new();
            for i in 0..n.min(8) {
                buffers.push(rdptr(cpu, arr + (i as u64) * ptrsz(cpu)));
                offsets.push(if offs != 0 { cpu.mem.r64(offs + (i as u64) * 8) } else { 0 });
            }
            push_cmd(cpu, h, VkCmd::BindVertexBuffers { first, buffers, offsets });
            VK_SUCCESS
        }
        53 => { push_cmd(cpu, ca(cpu, 0), VkCmd::BindIndexBuffer {
                    buffer: ca(cpu, 1), offset: ca(cpu, 2), index_type: ca(cpu, 3) as u32 }); VK_SUCCESS }
        54 => { // vkCmdBindDescriptorSets
            let h = ca(cpu, 0); let first = ca(cpu, 3) as u32; let n = ca(cpu, 4) as u32;
            let arr = ca(cpu, 5);
            let mut sets = Vec::new();
            for i in 0..n.min(8) { sets.push(rdptr(cpu, arr + (i as u64) * ptrsz(cpu))); }
            push_cmd(cpu, h, VkCmd::BindDescriptorSets { first, sets });
            VK_SUCCESS
        }
        55 => { // vkCmdSetViewport
            let h = ca(cpu, 0); let n = ca(cpu, 2) as u32; let arr = ca(cpu, 3);
            if n > 0 && arr != 0 {
                let mut v = [0f32; 6];
                for k in 0..6 { v[k] = fb(cpu.mem.r32(arr + (k as u64) * 4)); }
                push_cmd(cpu, h, VkCmd::SetViewport { v });
            }
            VK_SUCCESS
        }
        56 => { // vkCmdSetScissor
            let h = ca(cpu, 0); let n = ca(cpu, 2) as u32; let arr = ca(cpu, 3);
            if n > 0 && arr != 0 {
                let r = [cpu.mem.r32(arr) as i32, cpu.mem.r32(arr + 4) as i32,
                         cpu.mem.r32(arr + 8) as i32, cpu.mem.r32(arr + 12) as i32];
                push_cmd(cpu, h, VkCmd::SetScissor { r });
            }
            VK_SUCCESS
        }
        57 => { push_cmd(cpu, ca(cpu, 0), VkCmd::Draw {
                    vc: ca(cpu, 1) as u32, ic: ca(cpu, 2) as u32,
                    fv: ca(cpu, 3) as u32, fi: ca(cpu, 4) as u32 }); VK_SUCCESS }
        58 => { push_cmd(cpu, ca(cpu, 0), VkCmd::DrawIndexed {
                    ic: ca(cpu, 1) as u32, inst: ca(cpu, 2) as u32, fi: ca(cpu, 3) as u32,
                    vo: ca(cpu, 4) as i32, fii: ca(cpu, 5) as u32 }); VK_SUCCESS }
        59 => { // vkCmdClearColorImage
            let h = ca(cpu, 0); let image = ca(cpu, 1); let cp = ca(cpu, 3);
            let color = if cp != 0 { [fb(cpu.mem.r32(cp)), fb(cpu.mem.r32(cp + 4)),
                                      fb(cpu.mem.r32(cp + 8)), fb(cpu.mem.r32(cp + 12))] } else { [0.0; 4] };
            push_cmd(cpu, h, VkCmd::ClearColorImage { image, color });
            VK_SUCCESS
        }
        60 => { // vkCmdCopyBufferToImage
            let h = ca(cpu, 0); let src = ca(cpu, 1); let dst = ca(cpu, 2);
            let n = ca(cpu, 4) as u32; let arr = ca(cpu, 5);
            if n > 0 && arr != 0 {
                let off = cpu.mem.r64(arr);
                let row_len = cpu.mem.r32(arr + 8);
                let w = cpu.mem.r32(arr + 44);
                let hh = cpu.mem.r32(arr + 48);
                push_cmd(cpu, h, VkCmd::CopyBufferToImage { src, dst, w, h: hh, off, row_len });
            }
            VK_SUCCESS
        }
        61 => { push_cmd(cpu, ca(cpu, 0), VkCmd::Barrier); VK_SUCCESS }
        62 => { let h = alloc_handle(cpu, VkObj::Semaphore); wrptr(cpu, ca(cpu, 3), h); VK_SUCCESS }
        63 => { let h = ca(cpu, 1); cpu.vk.objs.remove(&h); VK_SUCCESS }
        64 => { let h = alloc_handle(cpu, VkObj::Fence { signaled: false }); wrptr(cpu, ca(cpu, 3), h); VK_SUCCESS }
        65 => { let h = ca(cpu, 1); cpu.vk.objs.remove(&h); VK_SUCCESS }
        66 => { // vkWaitForFences: everything completes synchronously
            let n = ca(cpu, 1); let arr = ca(cpu, 2);
            for i in 0..n.min(64) {
                let h = rdptr(cpu, arr + (i as u64) * ptrsz(cpu));
                cpu.vk.objs.insert(h, VkObj::Fence { signaled: true });
            }
            VK_SUCCESS
        }
        67 => { let n = ca(cpu, 1); let arr = ca(cpu, 2);
            for i in 0..n.min(64) {
                let h = rdptr(cpu, arr + (i as u64) * ptrsz(cpu));
                cpu.vk.objs.insert(h, VkObj::Fence { signaled: false });
            }
            VK_SUCCESS }
        68 => { let h = alloc_handle(cpu, VkObj::DescriptorSetLayout); wrptr(cpu, ca(cpu, 3), h); VK_SUCCESS }
        69 => { let h = ca(cpu, 1); cpu.vk.objs.remove(&h); VK_SUCCESS }
        70 => { let h = alloc_handle(cpu, VkObj::DescriptorPool); wrptr(cpu, ca(cpu, 3), h); VK_SUCCESS }
        71 => { let h = ca(cpu, 1); cpu.vk.objs.remove(&h); VK_SUCCESS }
        72 => { // vkAllocateDescriptorSets
            let ai = ca(cpu, 1); let arr = ca(cpu, 2);
            let n = if ai != 0 { cpu.mem.r32(ai + o(cpu, 24, 12)) } else { 1 };
            for i in 0..n.min(256) {
                let h = alloc_handle(cpu, VkObj::DescriptorSet { buffers: Vec::new(), images: Vec::new() });
                wrptr(cpu, arr + (i as u64) * ptrsz(cpu), h);
            }
            VK_SUCCESS
        }
        73 => update_descriptor_sets(cpu),
        74 => { // vkCreateSampler
            let ci = ca(cpu, 1);
            let filter = if ci != 0 { cpu.mem.r32(ci + o(cpu, 24, 16)) } else { 0 };
            let addr = if ci != 0 { cpu.mem.r32(ci + o(cpu, 32, 20)) } else { 0 };
            let h = alloc_handle(cpu, VkObj::Sampler { filter, addr });
            wrptr(cpu, ca(cpu, 3), h);
            VK_SUCCESS
        }
        75 => { let h = ca(cpu, 1); cpu.vk.objs.remove(&h); VK_SUCCESS }
        76 => { // vkCreateWin32SurfaceKHR
            let ci = ca(cpu, 1);
            let hwnd = if ci != 0 { rdptr(cpu, ci + o(cpu, 32, 16)) } else { 0 };
            let h = alloc_handle(cpu, VkObj::Surface { hwnd });
            wrptr(cpu, ca(cpu, 3), h);
            VK_SUCCESS
        }
        77 => { let h = ca(cpu, 1); cpu.vk.objs.remove(&h); VK_SUCCESS }
        78 => create_swapchain(cpu),
        79 => { let h = ca(cpu, 1); cpu.vk.objs.remove(&h); VK_SUCCESS }
        80 => { // vkGetSwapchainImagesKHR
            let s = ca(cpu, 1); let cp = ca(cpu, 2); let arr = ca(cpu, 3);
            if let Some(VkObj::Swapchain { images, .. }) = obj(cpu, s) {
                let have = if cp != 0 { cpu.mem.r32(cp) } else { 0 };
                if cp != 0 { cpu.mem.w32(cp, images.len() as u32); }
                if arr == 0 { return VK_SUCCESS; }
                for i in 0..(have as usize).min(images.len()) { wrptr(cpu, arr + (i as u64) * ptrsz(cpu), images[i]); }
                if (have as usize) < images.len() { return VK_INCOMPLETE; }
                return VK_SUCCESS;
            }
            VK_ERROR_INITIALIZATION_FAILED
        }
        81 => { // vkAcquireNextImageKHR
            let s = ca(cpu, 1); let ip = ca(cpu, 5);
            let idx = match obj(cpu, s) { Some(VkObj::Swapchain { cur, .. }) => cur, None => 0 };
            if ip != 0 { cpu.mem.w32(ip, idx); }
            VK_SUCCESS
        }
        82 => queue_present(cpu),
        83 | 84 => { // vkGet{Instance,Device}ProcAddr
            let np = ca(cpu, 1);
            let name = cstr(cpu, np);
            match index_of(&name) {
                Some(i) => {
                    register_thunks(cpu);
                    let id = VK_TH_BASE + i;
                    let base = if cpu.mode == 32 { crate::win32::THUNK_BASE32 } else { crate::win32::THUNK_BASE };
                    base + id as u64 * crate::win32::THUNK_STRIDE
                }
                None => 0,
            }
        }
        85 => { // vkEnumerateInstanceExtensionProperties
            let cp = ca(cpu, 1); let arr = ca(cpu, 2);
            let exts = ["VK_KHR_surface", "VK_KHR_win32_surface"];
            let have = if cp != 0 { cpu.mem.r32(cp) } else { 0 };
            if cp != 0 { cpu.mem.w32(cp, exts.len() as u32); }
            if arr == 0 { return VK_SUCCESS; }
            for i in 0..(have as usize).min(exts.len()) {
                let p = arr + (i as u64) * 260;
                for k in 0..256 { cpu.mem.w8(p + k as u64, 0); }
                for (k, ch) in exts[i].bytes().enumerate() { cpu.mem.w8(p + k as u64, ch); }
                cpu.mem.w32(p + 256, 25);
            }
            if (have as usize) < exts.len() { return VK_INCOMPLETE; }
            VK_SUCCESS
        }
        86 => { let cp = ca(cpu, 0); if cp != 0 { cpu.mem.w32(cp, 0); } VK_SUCCESS }
        87 => { // vkEnumerateDeviceExtensionProperties
            let cp = ca(cpu, 2); let arr = ca(cpu, 3);
            let exts = ["VK_KHR_swapchain"];
            let have = if cp != 0 { cpu.mem.r32(cp) } else { 0 };
            if cp != 0 { cpu.mem.w32(cp, exts.len() as u32); }
            if arr == 0 { return VK_SUCCESS; }
            for i in 0..(have as usize).min(exts.len()) {
                let p = arr + (i as u64) * 260;
                for k in 0..256 { cpu.mem.w8(p + k as u64, 0); }
                for (k, ch) in exts[i].bytes().enumerate() { cpu.mem.w8(p + k as u64, ch); }
                cpu.mem.w32(p + 256, 68);
            }
            if (have as usize) < exts.len() { return VK_INCOMPLETE; }
            VK_SUCCESS
        }
        88 => { // vkCmdPushConstants
            let h = ca(cpu, 0); let off = ca(cpu, 3) as u32; let size = ca(cpu, 4) as u32;
            let src = ca(cpu, 5);
            let mut data = Vec::new();
            for i in 0..(size / 4).min(64) { data.push(cpu.mem.r32(src + (i as u64) * 4)); }
            push_cmd(cpu, h, VkCmd::PushConstants { offset: off, data });
            VK_SUCCESS
        }
        89 | 90 => VK_SUCCESS,
        91 => create_compute_pipelines(cpu),
        92 => { // vkCmdDispatch(commandBuffer, x, y, z)
            push_cmd(cpu, ca(cpu, 0), VkCmd::Dispatch {
                x: ca(cpu, 1) as u32, y: ca(cpu, 2) as u32, z: ca(cpu, 3) as u32 });
            VK_SUCCESS
        }
        93 => { // vkCmdDispatchIndirect(commandBuffer, buffer, offset)
            push_cmd(cpu, ca(cpu, 0), VkCmd::DispatchIndirect { buffer: ca(cpu, 1), offset: ca(cpu, 2) });
            VK_SUCCESS
        }
        _ => VK_SUCCESS,
    }
}

fn cstr(cpu: &Cpu, p: u64) -> String {
    if p == 0 { return String::new(); }
    let mut v = Vec::new();
    for k in 0..256u64 { let c = cpu.mem.r8(p + k); if c == 0 { break; } v.push(c); }
    String::from_utf8_lossy(&v).into_owned()
}

fn push_cmd(cpu: &mut Cpu, h: u64, cmd: VkCmd) {
    if let Some(VkObj::CommandBuffer { mut cmds, recording }) = obj(cpu, h) {
        cmds.push(cmd);
        cpu.vk.objs.insert(h, VkObj::CommandBuffer { cmds, recording });
    }
}

fn make_image(cpu: &mut Cpu, w: u32, h: u32, fmt: u32, own: bool) -> VkImage {
    let w = w.max(1).min(8192); let h = h.max(1).min(8192);
    let (bpp, masks) = match fmt {
        37 | 41 | 43 => (32, (0xFF, 0xFF00, 0xFF0000, 0xFF000000)), // R8G8B8A8
        44 | 45 | 50 => (32, MASK_ARGB),                            // B8G8R8A8
        64 => (16, (0xF800, 0x07E0, 0x001F, 0)),                    // R5G6B5
        126 | 124 => (32, MASK_ARGB),                               // D32/D24S8
        _ => (32, MASK_ARGB),
    };
    let pitch = (w * bpp / 8 + 3) & !3;
    let addr = galloc(cpu, (pitch as u64) * (h as u64));
    VkImage {
        surf: Surface { w, h, bpp, pitch, addr, masks, caps: 0, caps2: 0, palette: 0, palette_obj: 0,
                        ck_src: 0, ck_dst: 0, has_ck_src: false, has_ck_dst: false,
                        attached: Vec::new(), locked: false, is_primary: false },
        fmt, memory: 0, layout: 0, own_surface: own,
    }
}

fn physical_properties(cpu: &mut Cpu, p: u64) {
    if p == 0 { return; }
    for i in 0..256u64 { cpu.mem.w32(p + i * 4, 0); }
    cpu.mem.w32(p, (1 << 22) | (0 << 12));  // apiVersion 1.0
    cpu.mem.w32(p + 4, 1);                  // driverVersion
    cpu.mem.w32(p + 8, 0x1414);             // vendorID
    cpu.mem.w32(p + 12, 1);                 // deviceID
    cpu.mem.w32(p + 16, 4);                 // VK_PHYSICAL_DEVICE_TYPE_CPU
    let name = b"Simorgh Software Device";
    for (i, &c) in name.iter().enumerate() { cpu.mem.w8(p + 20 + i as u64, c); }
    // VkPhysicalDeviceLimits starts at 292; publish the limits we honour
    let l = p + 292;
    cpu.mem.w32(l, 8192);        // maxImageDimension1D
    cpu.mem.w32(l + 4, 8192);    // maxImageDimension2D
    cpu.mem.w32(l + 8, 1024);    // maxImageDimension3D
    cpu.mem.w32(l + 16, 1);      // maxImageArrayLayers
    cpu.mem.w32(l + 24, 65536);  // maxUniformBufferRange
    cpu.mem.w32(l + 32, 65536);  // maxStorageBufferRange
    cpu.mem.w32(l + 36, 128);    // maxPushConstantsSize
    cpu.mem.w32(l + 96, 1);      // maxViewports
    cpu.mem.w32(l + 100, 8192);  // maxViewportDimensions[0]
    cpu.mem.w32(l + 104, 8192);
    cpu.mem.w32(l + 176, 8);     // maxColorAttachments
    cpu.mem.w32(l + 296, 1);     // nonCoherentAtomSize
}

fn memory_properties(cpu: &mut Cpu, p: u64) {
    if p == 0 { return; }
    for i in 0..130u64 { cpu.mem.w32(p + i * 4, 0); }
    cpu.mem.w32(p, 1);                       // memoryTypeCount
    cpu.mem.w32(p + 4, 0xF);                 // DEVICE_LOCAL|HOST_VISIBLE|HOST_COHERENT|HOST_CACHED
    cpu.mem.w32(p + 8, 0);                   // heapIndex
    cpu.mem.w32(p + 260, 1);                 // memoryHeapCount
    cpu.mem.w64(p + 264, 512 * 1024 * 1024);
    cpu.mem.w32(p + 272, 1);                 // DEVICE_LOCAL
}

fn surface_capabilities(cpu: &mut Cpu, p: u64) {
    if p == 0 { return; }
    let w = cpu.gfx.mode_w; let h = cpu.gfx.mode_h;
    cpu.mem.w32(p, 2); cpu.mem.w32(p + 4, 2);
    cpu.mem.w32(p + 8, w); cpu.mem.w32(p + 12, h);
    cpu.mem.w32(p + 16, 1); cpu.mem.w32(p + 20, 1);
    cpu.mem.w32(p + 24, 8192); cpu.mem.w32(p + 28, 8192);
    cpu.mem.w32(p + 32, 1);
    cpu.mem.w32(p + 36, 1); cpu.mem.w32(p + 40, 1);
    cpu.mem.w32(p + 44, 1); cpu.mem.w32(p + 48, 0x1FF);
}

fn create_swapchain(cpu: &mut Cpu) -> u64 {
    let ci = ca(cpu, 1); let out = ca(cpu, 3);
    let (surface, count, fmt, w, h, mode) = if ci != 0 {
        (rdptr(cpu, ci + o(cpu, 24, 12)), cpu.mem.r32(ci + o(cpu, 32, 16)),
         cpu.mem.r32(ci + o(cpu, 36, 20)), cpu.mem.r32(ci + o(cpu, 44, 28)),
         cpu.mem.r32(ci + o(cpu, 48, 32)), cpu.mem.r32(ci + o(cpu, 88, 64)))
    } else { (0, 2, 44, cpu.gfx.mode_w, cpu.gfx.mode_h, 2) };
    let count = if count == 0 { 2 } else { count.min(8) };
    let mut images = Vec::new();
    for _ in 0..count {
        let im = make_image(cpu, w, h, fmt, true);
        images.push(alloc_handle(cpu, VkObj::Image(im)));
    }
    let s = alloc_handle(cpu, VkObj::Swapchain { surface, images, cur: 0, fmt, presents: 0, mode });
    wrptr(cpu, out, s);
    VK_SUCCESS
}

fn create_graphics_pipelines(cpu: &mut Cpu) -> u64 {
    let count = ca(cpu, 2) as u32;
    let infos = ca(cpu, 3);
    let out = ca(cpu, 5);
    let stride = o(cpu, 144, 76);
    for i in 0..count.min(16) {
        let ci = infos + (i as u64) * stride;
        let nstage = cpu.mem.r32(ci + o(cpu, 20, 12));
        let stages = rdptr(cpu, ci + o(cpu, 24, 16));
        let vis = rdptr(cpu, ci + o(cpu, 32, 20));
        let ias = rdptr(cpu, ci + o(cpu, 40, 24));
        let rs = rdptr(cpu, ci + o(cpu, 64, 36));
        let dss = rdptr(cpu, ci + o(cpu, 80, 44));
        let cbs = rdptr(cpu, ci + o(cpu, 88, 48));
        let layout = rdptr(cpu, ci + o(cpu, 104, 56));
        let rp = rdptr(cpu, ci + o(cpu, 112, 60));
        let mut vs = None; let mut fs = None;
        let sstride = o(cpu, 48, 28);
        for k in 0..nstage.min(6) {
            let st = stages + (k as u64) * sstride;
            let stage = cpu.mem.r32(st + o(cpu, 20, 12));
            let module = rdptr(cpu, st + o(cpu, 24, 16));
            if let Some(VkObj::ShaderModule { code }) = obj(cpu, module) {
                let prog = Spv::parse(&code);
                if stage & 1 != 0 { vs = prog; }
                else if stage & 0x10 != 0 { fs = prog; }
            }
        }
        let mut bindings = Vec::new(); let mut attrs = Vec::new();
        if vis != 0 {
            let nb = cpu.mem.r32(vis + o(cpu, 20, 12));
            let ab = rdptr(cpu, vis + o(cpu, 24, 16));
            for k in 0..nb.min(16) {
                let p = ab + (k as u64) * 12;
                bindings.push((cpu.mem.r32(p), cpu.mem.r32(p + 4), cpu.mem.r32(p + 8)));
            }
            let na = cpu.mem.r32(vis + o(cpu, 32, 20));
            let aa = rdptr(cpu, vis + o(cpu, 40, 24));
            for k in 0..na.min(16) {
                let p = aa + (k as u64) * 16;
                attrs.push((cpu.mem.r32(p), cpu.mem.r32(p + 4), cpu.mem.r32(p + 8), cpu.mem.r32(p + 12)));
            }
        }
        let topology = if ias != 0 { cpu.mem.r32(ias + o(cpu, 20, 12)) } else { 3 };
        let (cull, front_ccw) = if rs != 0 {
            (cpu.mem.r32(rs + o(cpu, 32, 24)), cpu.mem.r32(rs + o(cpu, 36, 28)) == 1)
        } else { (0, false) };
        let (depth_test, depth_write) = if dss != 0 {
            (cpu.mem.r32(dss + o(cpu, 16, 8)) != 0, cpu.mem.r32(dss + o(cpu, 20, 12)) != 0)
        } else { (false, false) };
        let blend = if cbs != 0 {
            let na = cpu.mem.r32(cbs + o(cpu, 32, 20));
            let aa = rdptr(cpu, cbs + o(cpu, 40, 24));
            na > 0 && aa != 0 && cpu.mem.r32(aa + o(cpu, 16, 8)) != 0
        } else { false };
        let p = VkPipeline { vs, fs, cs: None, layout, render_pass: rp, topology, bindings, attrs,
                             cull, front_ccw, depth_test, depth_write, blend };
        let h = alloc_handle(cpu, VkObj::Pipeline(p));
        wrptr(cpu, out + (i as u64) * ptrsz(cpu), h);
    }
    VK_SUCCESS
}

/// vkCreateComputePipelines. VkComputePipelineCreateInfo carries a single
/// shader stage (VK_SHADER_STAGE_COMPUTE_BIT = 0x20) and a pipeline layout.
fn create_compute_pipelines(cpu: &mut Cpu) -> u64 {
    let count = ca(cpu, 2) as u32;
    let infos = ca(cpu, 3);
    let out = ca(cpu, 5);
    let stride = o(cpu, 96, 52);
    let sstride = o(cpu, 48, 28);
    for i in 0..count.min(16) {
        let ci = infos + (i as u64) * stride;
        let st = ci + o(cpu, 24, 12);
        let layout = rdptr(cpu, ci + o(cpu, 72, 40));
        let stage = cpu.mem.r32(st + o(cpu, 20, 12));
        let module = rdptr(cpu, st + o(cpu, 24, 16));
        let mut cs = None;
        if stage & 0x20 != 0 {
            if let Some(VkObj::ShaderModule { code }) = obj(cpu, module) {
                cs = Spv::parse(&code);
            }
        }
        let p = VkPipeline { vs: None, fs: None, cs, layout, render_pass: 0, topology: 0,
                             bindings: Vec::new(), attrs: Vec::new(), cull: 0, front_ccw: false,
                             depth_test: false, depth_write: false, blend: false };
        let h = alloc_handle(cpu, VkObj::Pipeline(p));
        wrptr(cpu, out + (i as u64) * ptrsz(cpu), h);
    }
    VK_SUCCESS
}

fn update_descriptor_sets(cpu: &mut Cpu) -> u64 {
    let n = ca(cpu, 1) as u32; let writes = ca(cpu, 2);
    let stride = o(cpu, 64, 40);
    for i in 0..n.min(64) {
        let w = writes + (i as u64) * stride;
        let set = rdptr(cpu, w + o(cpu, 16, 8));
        let binding = cpu.mem.r32(w + o(cpu, 24, 12));
        let count = cpu.mem.r32(w + o(cpu, 32, 20));
        let ty = cpu.mem.r32(w + o(cpu, 36, 24));
        let imgs = rdptr(cpu, w + o(cpu, 40, 28));
        let bufs = rdptr(cpu, w + o(cpu, 48, 32));
        let mut st = match obj(cpu, set) {
            Some(VkObj::DescriptorSet { buffers, images }) => (buffers, images),
            _ => continue,
        };
        for k in 0..count.min(16) {
            // 6 = UNIFORM_BUFFER, 7 = STORAGE_BUFFER, 8/9 = uniform/storage texel
            if ty == 6 || ty == 7 {
                let p = bufs + (k as u64) * 24;
                let buf = rdptr(cpu, p);
                let off = cpu.mem.r64(p + 8);
                let range = cpu.mem.r64(p + 16);
                let addr = buffer_addr(cpu, buf, off);
                st.0.push((binding + k, addr, range));
            } else if ty == 1 { // COMBINED_IMAGE_SAMPLER
                let p = imgs + (k as u64) * o(cpu, 24, 12);
                let sampler = rdptr(cpu, p);
                let view = rdptr(cpu, p + ptrsz(cpu));
                st.1.push((binding + k, view, sampler));
            } else if ty == 2 || ty == 3 { // SAMPLED_IMAGE / STORAGE_IMAGE
                let p = imgs + (k as u64) * o(cpu, 24, 12);
                let view = rdptr(cpu, p + ptrsz(cpu));
                st.1.push((binding + k, view, 0));
            }
        }
        cpu.vk.objs.insert(set, VkObj::DescriptorSet { buffers: st.0, images: st.1 });
    }
    VK_SUCCESS
}

// ---------------------------------------------------------------------------
// command replay
// ---------------------------------------------------------------------------

struct DrawState {
    pipeline: u64,
    vb: Vec<(u64, u64)>,
    ib: u64,
    ib_off: u64,
    ib_type: u32,
    sets: Vec<u64>,
    push: Vec<u32>,
    viewport: [f32; 6],
    scissor: Option<[i32; 4]>,
    target: Option<Surface>,
    zbuf: Vec<f32>,
}

fn queue_submit(cpu: &mut Cpu, _queue: u64, n: u32, submits: u64, fence: u64) -> u64 {
    let stride = o(cpu, 72, 36);
    for i in 0..n.min(64) {
        let si = submits + (i as u64) * stride;
        let ncb = cpu.mem.r32(si + o(cpu, 40, 20));
        let cbs = rdptr(cpu, si + o(cpu, 48, 24));
        for k in 0..ncb.min(64) {
            let cb = rdptr(cpu, cbs + (k as u64) * ptrsz(cpu));
            if let Some(VkObj::CommandBuffer { cmds, .. }) = obj(cpu, cb) {
                replay(cpu, &cmds);
            }
        }
    }
    cpu.vk.submits += 1;
    if fence != 0 { cpu.vk.objs.insert(fence, VkObj::Fence { signaled: true }); }
    VK_SUCCESS
}

fn queue_present(cpu: &mut Cpu) -> u64 {
    let pi = ca(cpu, 1);
    if pi == 0 { return VK_ERROR_INITIALIZATION_FAILED; }
    let n = cpu.mem.r32(pi + o(cpu, 32, 16));
    let swaps = rdptr(cpu, pi + o(cpu, 40, 20));
    let indices = rdptr(cpu, pi + o(cpu, 48, 24));
    for i in 0..n.min(8) {
        let s = rdptr(cpu, swaps + (i as u64) * ptrsz(cpu));
        let idx = if indices != 0 { cpu.mem.r32(indices + (i as u64) * 4) } else { 0 };
        if let Some(VkObj::Swapchain { images, cur, presents, surface, fmt, mode, .. }) = obj(cpu, s) {
            let img = images.get(idx as usize).copied().unwrap_or(0);
            // register the image surface so the shared display path can blit it
            if let Some(VkObj::Image(im)) = obj(cpu, img) {
                cpu.gfx.surfaces.insert(img, im.surf.clone());
                present_surface(cpu, img);
            }
            let next = if images.is_empty() { 0 } else { (cur + 1) % images.len() as u32 };
            cpu.vk.objs.insert(s, VkObj::Swapchain { surface, images, cur: next, fmt,
                                                     presents: presents + 1, mode });
        }
    }
    cpu.vk.presents += 1;
    VK_SUCCESS
}

fn replay(cpu: &mut Cpu, cmds: &[VkCmd]) {
    let mut st = DrawState {
        pipeline: 0, vb: Vec::new(), ib: 0, ib_off: 0, ib_type: 0,
        sets: Vec::new(), push: Vec::new(), viewport: [0.0, 0.0, 0.0, 0.0, 0.0, 1.0],
        scissor: None, target: None, zbuf: Vec::new(),
    };
    for cmd in cmds {
        match cmd {
            VkCmd::BeginRenderPass { fb, clears, load_op } => {
                if let Some(VkObj::Framebuffer { views, w, h, .. }) = obj(cpu, *fb) {
                    if let Some(&v) = views.first() {
                        if let Some(VkObj::ImageView { image }) = obj(cpu, v) {
                            if let Some(VkObj::Image(im)) = obj(cpu, image) {
                                st.target = Some(im.surf.clone());
                                st.zbuf = vec![1.0; (w as usize) * (h as usize)];
                                if st.viewport[2] == 0.0 {
                                    st.viewport = [0.0, 0.0, w as f32, h as f32, 0.0, 1.0];
                                }
                                // VK_ATTACHMENT_LOAD_OP_CLEAR == 1
                                if *load_op == 1 {
                                    let c = clears.first().copied().unwrap_or([0.0; 4]);
                                    clear_surface(cpu, &im.surf, c);
                                }
                            }
                        }
                    }
                }
            }
            VkCmd::EndRenderPass => { st.target = None; }
            VkCmd::BindPipeline(p) => { st.pipeline = *p; }
            VkCmd::BindVertexBuffers { first, buffers, offsets } => {
                for (i, &b) in buffers.iter().enumerate() {
                    let idx = (*first as usize) + i;
                    while st.vb.len() <= idx { st.vb.push((0, 0)); }
                    st.vb[idx] = (b, offsets.get(i).copied().unwrap_or(0));
                }
            }
            VkCmd::BindIndexBuffer { buffer, offset, index_type } => {
                st.ib = *buffer; st.ib_off = *offset; st.ib_type = *index_type;
            }
            VkCmd::BindDescriptorSets { first, sets } => {
                for (i, &s) in sets.iter().enumerate() {
                    let idx = (*first as usize) + i;
                    while st.sets.len() <= idx { st.sets.push(0); }
                    st.sets[idx] = s;
                }
            }
            VkCmd::PushConstants { offset, data } => {
                let start = (*offset / 4) as usize;
                while st.push.len() < start + data.len() { st.push.push(0); }
                for (i, &v) in data.iter().enumerate() { st.push[start + i] = v; }
            }
            VkCmd::SetViewport { v } => { st.viewport = *v; }
            VkCmd::SetScissor { r } => { st.scissor = Some(*r); }
            VkCmd::ClearColorImage { image, color } => {
                if let Some(VkObj::Image(im)) = obj(cpu, *image) { clear_surface(cpu, &im.surf, *color); }
            }
            VkCmd::CopyBufferToImage { src, dst, w, h, off, row_len } => {
                copy_buffer_to_image(cpu, *src, *dst, *w, *h, *off, *row_len);
            }
            VkCmd::Barrier => {}
            VkCmd::Draw { vc, ic, fv, fi } => {
                vk_draw(cpu, &mut st, *vc, *fv, 0, *ic, *fi, false);
            }
            VkCmd::DrawIndexed { ic, inst, fi, vo, fii } => {
                vk_draw(cpu, &mut st, *ic, *fi, *vo, *inst, *fii, true);
            }
            VkCmd::Dispatch { x, y, z } => { vk_dispatch(cpu, &st, *x, *y, *z); }
            VkCmd::DispatchIndirect { buffer, offset } => {
                let a = buffer_addr(cpu, *buffer, *offset);
                if a != 0 {
                    let (x, y, z) = (cpu.mem.r32(a), cpu.mem.r32(a + 4), cpu.mem.r32(a + 8));
                    vk_dispatch(cpu, &st, x, y, z);
                }
            }
        }
    }
}

/// Run a compute pipeline over `gx*gy*gz` workgroups. Like the D3D11 path,
/// invocations execute sequentially to completion and each one's buffered
/// storage-buffer stores are flushed before the next starts, which makes
/// atomics and cross-invocation reads coherent without a barrier scheduler.
fn vk_dispatch(cpu: &mut Cpu, st: &DrawState, gx: u32, gy: u32, gz: u32) {
    let pipe = match obj(cpu, st.pipeline) { Some(VkObj::Pipeline(p)) => p, None => return };
    let cs = match &pipe.cs { Some(c) => c.clone(), None => return };
    let (gx, gy, gz) = (gx.max(1), gy.max(1), gz.max(1));
    let gs = cs.local_size;
    let groups = (gx as u64) * (gy as u64) * (gz as u64);
    let per_group = (gs[0] as u64) * (gs[1] as u64) * (gs[2] as u64);
    if per_group > 1024 || groups > 65536 || groups * per_group > 1_000_000 { return; }

    let push_addr = if !st.push.is_empty() {
        let a = galloc(cpu, (st.push.len() as u64) * 4 + 16);
        for (i, &v) in st.push.iter().enumerate() { cpu.mem.w32(a + (i as u64) * 4, v); }
        a
    } else { 0 };
    let (mut buffers, images) = gather_bindings(cpu, st, push_addr);
    if push_addr != 0 { buffers.push(((0u32, 0u32), push_addr)); }
    let bd = SpvBindings { buffers: &buffers, images: &images, push: push_addr };

    for z in 0..gz {
        for y in 0..gy {
            for x in 0..gx {
                for tz in 0..gs[2] {
                    for ty in 0..gs[1] {
                        for tx in 0..gs[0] {
                            let gid = [x * gs[0] + tx, y * gs[1] + ty, z * gs[2] + tz];
                            let lid = [tx, ty, tz];
                            let lidx = (tz * gs[1] + ty) * gs[0] + tx;
                            let inp = SpvInputs {
                                loc: Vec::new(),
                                builtin: vec![
                                    (BI_GLOBAL_INVOCATION_ID, [gid[0], gid[1], gid[2], 0]),
                                    (BI_WORKGROUP_ID, [x, y, z, 0]),
                                    (BI_LOCAL_INVOCATION_ID, [lid[0], lid[1], lid[2], 0]),
                                    (BI_NUM_WORKGROUPS, [gx, gy, gz, 0]),
                                    (BI_LOCAL_INVOCATION_INDEX, [lidx, 0, 0, 0]),
                                ],
                                vertex_id: 0, instance_id: 0,
                            };
                            let mut vm = SpvVm::new(cpu, &cs, &bd, &inp);
                            vm.compute = true;
                            vm.run(&bd);
                            let writes = std::mem::replace(&mut vm.writes, Vec::new());
                            drop(vm);
                            for &(a, v) in &writes { cpu.mem.w32(a, v); }
                        }
                    }
                }
            }
        }
    }
    cpu.vk.dispatches += 1;
}

fn clear_surface(cpu: &mut Cpu, s: &Surface, c: [f32; 4]) {
    let cl = |x: f32| -> u32 { if x < 0.0 { 0 } else if x > 255.0 { 255 } else { x as u32 } };
    let argb = (cl(c[3] * 255.0) << 24) | (cl(c[0] * 255.0) << 16) | (cl(c[1] * 255.0) << 8) | cl(c[2] * 255.0);
    for y in 0..s.h {
        for x in 0..s.w {
            write_px(&mut cpu.mem, s.addr, s.pitch, x, y, s.bpp, s.masks, argb);
        }
    }
}

fn copy_buffer_to_image(cpu: &mut Cpu, src: u64, dst: u64, w: u32, h: u32, off: u64, row_len: u32) {
    let base = buffer_addr(cpu, src, off);
    if base == 0 { return; }
    let im = match obj(cpu, dst) { Some(VkObj::Image(im)) => im, None => return };
    let s = &im.surf;
    let stride = if row_len == 0 { w } else { row_len };
    let bpp = s.bpp / 8;
    for y in 0..h.min(s.h) {
        for x in 0..w.min(s.w) {
            let a = base + ((y * stride + x) * bpp) as u64;
            let raw = match bpp { 4 => cpu.mem.r32(a), 2 => cpu.mem.r16(a) as u32, _ => cpu.mem.r8(a) as u32 };
            // Vulkan R8G8B8A8 sources arrive R,G,B,A; convert to 0xAARRGGBB
            let argb = if im.fmt == 37 || im.fmt == 41 || im.fmt == 43 {
                ((raw & 0xFF00_0000)) | ((raw & 0xFF) << 16) | (raw & 0xFF00) | ((raw >> 16) & 0xFF)
            } else { raw };
            write_px(&mut cpu.mem, s.addr, s.pitch, x, y, s.bpp, s.masks, argb);
        }
    }
}

/// Collect descriptor bindings visible to the current pipeline.
fn gather_bindings(cpu: &Cpu, st: &DrawState, push_addr: u64) -> (Vec<((u32, u32), u64)>, Vec<((u32, u32), Option<TexBind>)>) {
    let mut buffers = Vec::new();
    let mut images = Vec::new();
    for (si, &set) in st.sets.iter().enumerate() {
        if set == 0 { continue; }
        if let Some(VkObj::DescriptorSet { buffers: bs, images: ims }) = obj(cpu, set) {
            for (b, addr, _range) in bs { buffers.push(((si as u32, b), addr)); }
            for (b, view, sampler) in ims {
                let mut tb = None;
                if let Some(VkObj::ImageView { image }) = obj(cpu, view) {
                    if let Some(VkObj::Image(im)) = obj(cpu, image) {
                        let (filter, addr_mode) = match obj(cpu, sampler) {
                            Some(VkObj::Sampler { filter, addr }) => (if filter == 1 { 2 } else { 0 }, addr + 1),
                            None => (0, 1),
                        };
                        tb = Some(TexBind { surf: im.surf.clone(), filter, addr_u: addr_mode,
                                            addr_v: addr_mode, max_lod: 0.0 });
                    }
                }
                images.push(((si as u32, b), tb));
            }
        }
    }
    let _ = push_addr;
    buffers
        .sort_by_key(|&(k, _)| k);
    (buffers, images)
}

fn vk_draw(cpu: &mut Cpu, st: &mut DrawState, count: u32, first: u32, vertex_offset: i32,
           instances: u32, first_instance: u32, indexed: bool) {
    let target = match &st.target { Some(t) => t.clone(), None => return };
    let pipe = match obj(cpu, st.pipeline) { Some(VkObj::Pipeline(p)) => p, None => return };
    let vs = match &pipe.vs { Some(v) => v.clone(), None => return };
    if count == 0 || count > 1_000_000 { return; }

    // push constants live in a scratch guest buffer so access chains can read them
    let push_addr = if !st.push.is_empty() {
        let a = galloc(cpu, (st.push.len() as u64) * 4 + 16);
        for (i, &v) in st.push.iter().enumerate() { cpu.mem.w32(a + (i as u64) * 4, v); }
        a
    } else { 0 };
    let (mut buffers, images) = gather_bindings(cpu, st, push_addr);
    if push_addr != 0 {
        // push constants are modelled as set 0 / binding 0 when the shader
        // declares a push-constant block
        buffers.push(((0u32, 0u32), push_addr));
    }
    let bd = SpvBindings { buffers: &buffers, images: &images, push: push_addr };

    // index list
    let mut idx: Vec<u32> = Vec::new();
    if indexed {
        let base = buffer_addr(cpu, st.ib, st.ib_off);
        if base == 0 { return; }
        let wide = st.ib_type == 1; // VK_INDEX_TYPE_UINT32
        let isz: u64 = if wide { 4 } else { 2 };
        for i in 0..count {
            let a = base + ((first + i) as u64) * isz;
            let raw = if wide { cpu.mem.r32(a) } else { cpu.mem.r16(a) as u32 };
            idx.push((raw as i32 + vertex_offset).max(0) as u32);
        }
    } else {
        for i in 0..count { idx.push(first + i); }
    }
    let mut tris: Vec<[usize; 3]> = Vec::new();
    match pipe.topology {
        4 => { for i in 0..idx.len().saturating_sub(2) {
                  if i % 2 == 0 { tris.push([i, i + 1, i + 2]); } else { tris.push([i + 1, i, i + 2]); } } }
        0 => { for i in 0..idx.len() { tris.push([i, i, i]); } }
        1 | 2 => { for i in 0..idx.len().saturating_sub(1) { tris.push([i, i + 1, i + 1]); } }
        _ => { let mut i = 0; while i + 2 < idx.len() { tris.push([i, i + 1, i + 2]); i += 3; } }
    }
    if tris.is_empty() { return; }

    let vp = st.viewport;
    let mut cache: Vec<Option<([f32; 4], Vec<(u32, [f32; 4])>)>> = vec![None; idx.len()];
    for inst in 0..instances.max(1).min(1024) {
        let instance = first_instance + inst;
        for t in &tris {
            for &k in t {
                if cache[k].is_some() { continue; }
                let mut locs: Vec<(u32, [u32; 4])> = Vec::new();
                for &(loc, binding, fmt, off) in &pipe.attrs {
                    let bi = binding as usize;
                    if bi >= st.vb.len() { continue; }
                    let (buf, boff) = st.vb[bi];
                    let stride = pipe.bindings.iter().find(|x| x.0 == binding).map(|x| x.1).unwrap_or(0);
                    if stride == 0 { continue; }
                    let per_inst = pipe.bindings.iter().find(|x| x.0 == binding).map(|x| x.2).unwrap_or(0) == 1;
                    let vi = if per_inst { instance } else { idx[k] };
                    let a = buffer_addr(cpu, buf, boff + (vi as u64) * (stride as u64) + off as u64);
                    if a == 0 { continue; }
                    locs.push((loc, crate::d3d11::read_attrib(cpu, a, vk_to_dxgi_format(fmt))));
                }
                let inp = SpvInputs { loc: locs, builtin: Vec::new(), vertex_id: idx[k], instance_id: instance };
                let mut vm = SpvVm::new(cpu, &vs, &bd, &inp);
                vm.run(&bd);
                let o = vm.outputs();
                let pos = o.position.unwrap_or([0.0, 0.0, 0.0, 1.0]);
                let attrs: Vec<(u32, [f32; 4])> = o.loc.iter().map(|&(l, ref w)| {
                    let mut a = [0f32; 4];
                    for j in 0..4 { a[j] = fb(w.get(j).copied().unwrap_or(0)); }
                    (l, a)
                }).collect();
                cache[k] = Some((pos, attrs));
            }
            let (p0, a0) = cache[t[0]].as_ref().unwrap();
            let (p1, a1) = cache[t[1]].as_ref().unwrap();
            let (p2, a2) = cache[t[2]].as_ref().unwrap();
            raster(cpu, st, &target, &pipe, &bd, vp, (*p0, a0), (*p1, a1), (*p2, a2));
        }
        if instances > 1 { for e in cache.iter_mut() { *e = None; } }
    }
    cpu.vk.draws += 1;
}

/// Vulkan and DXGI share most numeric format values for the ones we decode.
fn vk_to_dxgi_format(f: u32) -> u32 {
    match f {
        100 => 2,   // R32G32B32A32_SFLOAT
        101 => 3,   // UINT
        102 => 4,   // SINT
        103 => 6,   // R32G32B32_SFLOAT
        106 => 16,  // R32G32_SFLOAT
        109 => 41,  // R32_SFLOAT
        110 => 42,  // R32_UINT
        97 => 28,   // R8G8B8A8_UNORM
        98 => 30,   // R8G8B8A8_UINT
        91 => 49,   // R8G8_UNORM
        107 => 34,  // R16G16_SFLOAT
        105 => 10,  // R16G16B16A16_SFLOAT
        83 => 56,   // R16_UNORM
        78 => 54,   // R16_SFLOAT
        _ => f,
    }
}

fn raster(cpu: &mut Cpu, st: &mut DrawState, target: &Surface, pipe: &VkPipeline,
          bd: &SpvBindings, vp: [f32; 6],
          v0: ([f32; 4], &Vec<(u32, [f32; 4])>),
          v1: ([f32; 4], &Vec<(u32, [f32; 4])>),
          v2: ([f32; 4], &Vec<(u32, [f32; 4])>)) {
    let (p0, a0) = v0; let (p1, a1) = v1; let (p2, a2) = v2;
    if p0[3] <= 0.0 || p1[3] <= 0.0 || p2[3] <= 0.0 { return; }
    // Vulkan NDC: +Y is down, depth already in [0,1]
    let scr = |p: [f32; 4]| -> (f32, f32, f32, f32) {
        let w = if p[3].abs() < 1e-12 { 1e-12 } else { p[3] };
        (vp[0] + (p[0] / w * 0.5 + 0.5) * vp[2],
         vp[1] + (p[1] / w * 0.5 + 0.5) * vp[3],
         vp[4] + (p[2] / w) * (vp[5] - vp[4]), w)
    };
    let s0 = scr(p0); let s1 = scr(p1); let s2 = scr(p2);
    let area = (s1.0 - s0.0) * (s2.1 - s0.1) - (s2.0 - s0.0) * (s1.1 - s0.1);
    if area.abs() < 1e-9 { return; }
    // with +Y down, a clockwise Vulkan front face has positive area
    let front = if pipe.front_ccw { area < 0.0 } else { area > 0.0 };
    if pipe.cull & 1 != 0 && front { return; }
    if pipe.cull & 2 != 0 && !front { return; }
    let minx = s0.0.min(s1.0).min(s2.0).floor().max(0.0) as i32;
    let maxx = s0.0.max(s1.0).max(s2.0).ceil().min(target.w as f32) as i32;
    let miny = s0.1.min(s1.1).min(s2.1).floor().max(0.0) as i32;
    let maxy = s0.1.max(s1.1).max(s2.1).ceil().min(target.h as f32) as i32;
    let (sx0, sx1, sy0, sy1) = match st.scissor {
        Some(r) => (minx.max(r[0]), maxx.min(r[0] + r[2]), miny.max(r[1]), maxy.min(r[1] + r[3])),
        None => (minx, maxx, miny, maxy),
    };
    if sx0 >= sx1 || sy0 >= sy1 { return; }
    let inv = 1.0 / area;
    let iw0 = 1.0 / s0.3; let iw1 = 1.0 / s1.3; let iw2 = 1.0 / s2.3;
    for py in sy0..sy1 {
        for px in sx0..sx1 {
            let fx = px as f32 + 0.5; let fy = py as f32 + 0.5;
            let w0 = ((s1.0 - fx) * (s2.1 - fy) - (s2.0 - fx) * (s1.1 - fy)) * inv;
            let w1 = ((s2.0 - fx) * (s0.1 - fy) - (s0.0 - fx) * (s2.1 - fy)) * inv;
            let w2 = 1.0 - w0 - w1;
            if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 { continue; }
            let z = w0 * s0.2 + w1 * s1.2 + w2 * s2.2;
            if z < 0.0 || z > 1.0 { continue; }
            let di = (py as usize) * (target.w as usize) + px as usize;
            if di >= st.zbuf.len() { continue; }
            if pipe.depth_test && z > st.zbuf[di] { continue; }
            let pw = w0 * iw0 + w1 * iw1 + w2 * iw2;
            let ipw = if pw.abs() < 1e-20 { 0.0 } else { 1.0 / pw };
            let l0 = w0 * iw0 * ipw; let l1 = w1 * iw1 * ipw; let l2 = w2 * iw2 * ipw;
            let mut color = [1.0f32, 1.0, 1.0, 1.0];
            if let Some(fs) = &pipe.fs {
                let mut locs: Vec<(u32, [u32; 4])> = Vec::new();
                for (loc, av) in a0 {
                    let b = a1.iter().find(|x| x.0 == *loc).map(|x| x.1).unwrap_or(*av);
                    let c = a2.iter().find(|x| x.0 == *loc).map(|x| x.1).unwrap_or(*av);
                    let mut v = [0u32; 4];
                    for k in 0..4 { v[k] = tb(l0 * av[k] + l1 * b[k] + l2 * c[k]); }
                    locs.push((*loc, v));
                }
                let inp = SpvInputs {
                    loc: locs,
                    builtin: vec![(BI_FRAG_COORD, [tb(fx), tb(fy), tb(z), tb(ipw)])],
                    vertex_id: 0, instance_id: 0,
                };
                let mut vm = SpvVm::new(cpu, fs, bd, &inp);
                vm.run(bd);
                let o = vm.outputs();
                if o.killed { continue; }
                if let Some(&(_, ref w)) = o.loc.iter().find(|x| x.0 == 0) {
                    for k in 0..4 { color[k] = fb(w.get(k).copied().unwrap_or(0)); }
                }
            } else if let Some((_, av)) = a0.first() {
                color = *av;
            }
            if pipe.depth_write { st.zbuf[di] = z; }
            let cl = |x: f32| -> u32 { if x < 0.0 { 0 } else if x > 255.0 { 255 } else { x as u32 } };
            let mut argb = (cl(color[3] * 255.0) << 24) | (cl(color[0] * 255.0) << 16)
                         | (cl(color[1] * 255.0) << 8) | cl(color[2] * 255.0);
            if pipe.blend {
                let dst = read_px(&cpu.mem, target.addr, target.pitch, px as u32, py as u32,
                                  target.bpp, target.masks, target.palette);
                let sa = color[3];
                for sh in [16u32, 8, 0] {
                    let dc = ((dst >> sh) & 0xFF) as f32;
                    let sc = ((argb >> sh) & 0xFF) as f32;
                    let v = (sc * sa + dc * (1.0 - sa)).max(0.0).min(255.0) as u32;
                    argb = (argb & !(0xFFu32 << sh)) | (v << sh);
                }
            }
            write_px(&mut cpu.mem, target.addr, target.pitch, px as u32, py as u32,
                     target.bpp, target.masks, argb);
            cpu.vk.pixels += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::GuestMemory;

    #[test]
    fn vulkan_export_table_consistent() {
        assert_eq!(EXPORTS.len(), NARGS.len());
        assert_eq!(index_of("vkCreateInstance"), Some(0));
        assert_eq!(index_of("vkQueuePresentKHR"), Some(82));
        assert_eq!(index_of("vkCmdDraw"), Some(57));
        assert_eq!(index_of("vkNoSuchFunction"), None);
        assert_eq!(nargs(57), 5); // vkCmdDraw(cb, vc, ic, fv, fi)
        assert_eq!(nargs(0), 3);  // vkCreateInstance(ci, alloc, out)
    }

    #[test]
    fn vulkan_stdcall_cleanup_matches_signature() {
        // A Vulkan export is a plain function: the instance/device/command
        // buffer is parameter 0, so the x86 callee pops exactly the declared
        // parameter count — one less than a COM method of the same arity.
        for i in 0..EXPORTS.len() as u32 {
            assert_eq!(crate::win32::stdcall_nargs(VK_TH_BASE + i), NARGS[i as usize]);
        }
        assert_eq!(crate::win32::stdcall_nargs(VK_TH_BASE + 20), 6); // vkMapMemory
        assert_eq!(crate::win32::stdcall_nargs(VK_TH_BASE + 54), 8); // vkCmdBindDescriptorSets
        assert_eq!(crate::win32::stdcall_nargs(VK_TH_BASE + 82), 2); // vkQueuePresentKHR
    }

    #[test]
    fn vulkan_instance_device_queue_chain() {
        let mut c = Cpu::new(GuestMemory::new());
        let inst = alloc_handle(&mut c, VkObj::Instance);
        let pd = alloc_handle(&mut c, VkObj::PhysicalDevice);
        let dev = alloc_handle(&mut c, VkObj::Device);
        let q = alloc_handle(&mut c, VkObj::Queue { family: 0 });
        assert!(inst != pd && pd != dev && dev != q);
        assert!(c.vk.ready);
        // every exported thunk is registered in both bitnesses
        for i in 0..EXPORTS.len() as u32 {
            let id = VK_TH_BASE + i;
            assert!(c.thunks.contains_key(&(crate::win32::THUNK_BASE + id as u64 * crate::win32::THUNK_STRIDE)));
            assert!(c.thunks.contains_key(&(crate::win32::THUNK_BASE32 + id as u64 * crate::win32::THUNK_STRIDE)));
        }
        let props = galloc(&mut c, 1024);
        physical_properties(&mut c, props);
        assert_eq!(c.mem.r32(props + 8), 0x1414);
        assert_eq!(c.mem.r8(props + 20), b'S');
        assert_eq!(c.mem.r32(props + 292 + 4), 8192);
    }

    #[test]
    fn vulkan_memory_buffer_map_and_bind() {
        let mut c = Cpu::new(GuestMemory::new());
        let addr = galloc(&mut c, 4096);
        let mem = alloc_handle(&mut c, VkObj::Memory { addr, size: 4096 });
        let buf = alloc_handle(&mut c, VkObj::Buffer { size: 256, usage: 0x80, memory: mem, offset: 64 });
        assert_eq!(buffer_addr(&c, buf, 16), addr + 80);
        c.mem.w32(addr + 80, 0xDEAD_BEEF);
        assert_eq!(c.mem.r32(buffer_addr(&c, buf, 16)), 0xDEAD_BEEF);
        let reqs = galloc(&mut c, 32);
        if let Some(VkObj::Buffer { size, .. }) = obj(&c, buf) {
            c.mem.w64(reqs, size); c.mem.w64(reqs + 8, 16); c.mem.w32(reqs + 16, 0x1F);
        }
        assert_eq!(c.mem.r64(reqs), 256);
    }

    #[test]
    fn vulkan_command_buffer_records_and_clears() {
        let mut c = Cpu::new(GuestMemory::new());
        let im = make_image(&mut c, 16, 12, 44, true);
        let img = alloc_handle(&mut c, VkObj::Image(im));
        let view = alloc_handle(&mut c, VkObj::ImageView { image: img });
        let rp = alloc_handle(&mut c, VkObj::RenderPass { load_op: 1, fmt: 44 });
        let fb = alloc_handle(&mut c, VkObj::Framebuffer { views: vec![view], w: 16, h: 12, rp });
        let cb = alloc_handle(&mut c, VkObj::CommandBuffer { cmds: Vec::new(), recording: true });
        push_cmd(&mut c, cb, VkCmd::BeginRenderPass { fb, clears: vec![[0.0, 0.0, 1.0, 1.0]], load_op: 1 });
        push_cmd(&mut c, cb, VkCmd::SetViewport { v: [0.0, 0.0, 16.0, 12.0, 0.0, 1.0] });
        push_cmd(&mut c, cb, VkCmd::EndRenderPass);
        let cmds = match obj(&c, cb) { Some(VkObj::CommandBuffer { cmds, .. }) => cmds, None => panic!("cb") };
        assert_eq!(cmds.len(), 3);
        replay(&mut c, &cmds);
        let s = match obj(&c, img) { Some(VkObj::Image(im)) => im.surf, None => panic!("img") };
        let px = read_px(&c.mem, s.addr, s.pitch, 8, 6, s.bpp, s.masks, 0);
        assert_eq!(px & 0xFF, 255);        // blue clear
        assert_eq!((px >> 16) & 0xFF, 0);  // no red
    }

    #[test]
    fn vulkan_copy_buffer_to_image() {
        let mut c = Cpu::new(GuestMemory::new());
        let addr = galloc(&mut c, 4096);
        let mem = alloc_handle(&mut c, VkObj::Memory { addr, size: 4096 });
        let buf = alloc_handle(&mut c, VkObj::Buffer { size: 1024, usage: 1, memory: mem, offset: 0 });
        // 4x2 R8G8B8A8 image: red, green, blue, white
        let px = [0xFF00_00FFu32, 0xFF00_FF00, 0xFFFF_0000, 0xFFFF_FFFF];
        for y in 0..2u32 { for x in 0..4u32 { c.mem.w32(addr + ((y * 4 + x) as u64) * 4, px[x as usize]); } }
        let im = make_image(&mut c, 4, 2, 37, true);
        let img = alloc_handle(&mut c, VkObj::Image(im));
        copy_buffer_to_image(&mut c, buf, img, 4, 2, 0, 0);
        let s = match obj(&c, img) { Some(VkObj::Image(im)) => im.surf, None => panic!() };
        let p0 = read_px(&c.mem, s.addr, s.pitch, 0, 0, s.bpp, s.masks, 0);
        let p2 = read_px(&c.mem, s.addr, s.pitch, 2, 1, s.bpp, s.masks, 0);
        assert_eq!(p0 & 0x00FF_FFFF, 0x00FF_0000); // red
        assert_eq!(p2 & 0x00FF_FFFF, 0x0000_00FF); // blue
    }

    // ---- stage 18: compute ----

    fn spv_module(ins: &[(u32, Vec<u32>)]) -> Vec<u32> {
        let mut v = vec![0x0723_0203u32, 0x0001_0000, 0, 64, 0];
        for (op, w) in ins {
            v.push(((w.len() as u32 + 1) << 16) | op);
            v.extend_from_slice(w);
        }
        v
    }

    /// data[gid.x] = gid.x * 3 ; atomicAdd(data[16], 1)
    fn compute_spv() -> Vec<u32> {
        use crate::spirv::*;
        spv_module(&[
            (SPV_CAPABILITY, vec![1]),
            (SPV_MEMORYMODEL, vec![0, 1]),
            (SPV_ENTRYPOINT, vec![5, 1, 0x6E69616D, 15]),
            (SPV_EXECUTIONMODE, vec![1, 17, 4, 1, 1]),
            (SPV_DECORATE, vec![15, 11, BI_GLOBAL_INVOCATION_ID]),
            (SPV_DECORATE, vec![16, 34, 0]),
            (SPV_DECORATE, vec![16, 33, 0]),
            (SPV_DECORATE, vec![8, 2]),
            (SPV_DECORATE, vec![7, 6, 4]),
            (SPV_MEMBERDECORATE, vec![8, 0, 35, 0]),
            (SPV_TYPEVOID, vec![2]),
            (SPV_TYPEFUNCTION, vec![3, 2]),
            (SPV_TYPEINT, vec![4, 32, 0]),
            (SPV_TYPEVECTOR, vec![5, 4, 3]),
            (SPV_TYPEPOINTER, vec![6, 1, 5]),
            (SPV_TYPERUNTIMEARRAY, vec![7, 4]),
            (SPV_TYPESTRUCT, vec![8, 7]),
            (SPV_TYPEPOINTER, vec![9, 12, 8]),
            (SPV_TYPEPOINTER, vec![10, 12, 4]),
            (SPV_CONSTANT, vec![4, 11, 0]),
            (SPV_CONSTANT, vec![4, 12, 1]),
            (SPV_CONSTANT, vec![4, 13, 3]),
            (SPV_CONSTANT, vec![4, 14, 16]),
            (SPV_VARIABLE, vec![6, 15, 1]),
            (SPV_VARIABLE, vec![9, 16, 12]),
            (SPV_FUNCTION, vec![2, 1, 0, 3]),
            (SPV_LABEL, vec![20]),
            (SPV_LOAD, vec![5, 21, 15]),
            (SPV_COMPOSITEEXTRACT, vec![4, 22, 21, 0]),
            (SPV_IMUL, vec![4, 23, 22, 13]),
            (SPV_ACCESSCHAIN, vec![10, 24, 16, 11, 22]),
            (SPV_STORE, vec![24, 23]),
            (SPV_ACCESSCHAIN, vec![10, 25, 16, 11, 14]),
            (SPV_ATOMICIADD, vec![4, 26, 25, 12, 11, 12]),
            (SPV_RETURN, vec![]),
            (SPV_FUNCTIONEND, vec![]),
        ])
    }

    #[test]
    fn vulkan_compute_dispatch_through_abi() {
        use crate::cpu::{RCX, RDX, RSP};
        const R8: usize = 8; const R9: usize = 9;
        let mut c = Cpu::new(GuestMemory::new());
        c.mode = 64;
        c.mem.map(0x10_0000, 0x40_000);
        c.mem.map(crate::STACK_TOP - 0x1000, 0x1000);
        c.r[RSP] = crate::STACK_TOP - 0x100;
        crate::win32::register_builtins(&mut c);
        let mut heap = 0x10_0000u64;
        let mut alloc = |n: u64| -> u64 { let a = heap; heap += (n + 15) & !15; a };

        fn call(c: &mut Cpu, name: &str, a: &[u64]) -> u64 {
            let regs = [RCX, RDX, R8, R9];
            for (i, &v) in a.iter().enumerate() {
                if i < 4 { c.r[regs[i]] = v; }
                else { c.mem.w64(c.r[RSP] + 40 + ((i - 4) as u64) * 8, v); }
            }
            let idx = index_of(name).unwrap_or(9999);
            dispatch(c, idx)
        }

        let dev = alloc_handle(&mut c, VkObj::Device);
        let q = alloc_handle(&mut c, VkObj::Queue { family: 0 });

        // shader module through the ABI
        let code = compute_spv();
        let code_p = alloc(code.len() as u64 * 4);
        for (i, &w) in code.iter().enumerate() { c.mem.w32(code_p + (i as u64) * 4, w); }
        let sm_ci = alloc(48);
        c.mem.w32(sm_ci, 16);                       // sType
        c.mem.w64(sm_ci + 24, code.len() as u64 * 4); // codeSize (repo layout)
        c.mem.w64(sm_ci + 32, code_p);              // pCode (repo layout)
        let sm_p = alloc(8);
        assert_eq!(call(&mut c, "vkCreateShaderModule", &[dev, sm_ci, 0, sm_p]), 0);
        let sm = c.mem.r64(sm_p);

        // compute pipeline through the ABI
        let layout = alloc_handle(&mut c, VkObj::PipelineLayout { push_size: 0 });
        let ci = alloc(96);
        c.mem.w32(ci + 24 + 20, 0x20);   // stage = COMPUTE
        c.mem.w64(ci + 24 + 24, sm);     // module
        c.mem.w64(ci + 72, layout);
        let pipe_p = alloc(8);
        assert_eq!(call(&mut c, "vkCreateComputePipelines", &[dev, 0, 1, ci, 0, pipe_p]), 0);
        let pipe = c.mem.r64(pipe_p);
        assert!(pipe != 0);

        // storage buffer backed by guest memory
        let data = alloc(256);
        let mem = alloc_handle(&mut c, VkObj::Memory { addr: data, size: 256 });
        let buf = alloc_handle(&mut c, VkObj::Buffer { size: 256, usage: 0x20, memory: mem, offset: 0 });
        let set = alloc_handle(&mut c, VkObj::DescriptorSet { buffers: Vec::new(), images: Vec::new() });
        let bi = alloc(24);
        c.mem.w64(bi, buf); c.mem.w64(bi + 8, 0); c.mem.w64(bi + 16, 256);
        let wr = alloc(64);
        c.mem.w64(wr + 16, set);
        c.mem.w32(wr + 24, 0);          // binding
        c.mem.w32(wr + 32, 1);          // count
        c.mem.w32(wr + 36, 7);          // STORAGE_BUFFER
        c.mem.w64(wr + 48, bi);
        assert_eq!(call(&mut c, "vkUpdateDescriptorSets", &[dev, 1, wr, 0, 0]), 0);

        // record: bind pipeline + set, dispatch 2 groups, end
        let cb = alloc_handle(&mut c, VkObj::CommandBuffer { cmds: Vec::new(), recording: false });
        assert_eq!(call(&mut c, "vkBeginCommandBuffer", &[cb, 0]), 0);
        assert_eq!(call(&mut c, "vkCmdBindPipeline", &[cb, 1, pipe]), 0);
        let sets_p = alloc(8); c.mem.w64(sets_p, set);
        assert_eq!(call(&mut c, "vkCmdBindDescriptorSets", &[cb, 1, layout, 0, 1, sets_p, 0, 0]), 0);
        assert_eq!(call(&mut c, "vkCmdDispatch", &[cb, 2, 1, 1]), 0);
        assert_eq!(call(&mut c, "vkEndCommandBuffer", &[cb, 0]), 0);

        // submit
        let cbs_p = alloc(8); c.mem.w64(cbs_p, cb);
        let si = alloc(72);
        c.mem.w32(si + 40, 1);
        c.mem.w64(si + 48, cbs_p);
        assert_eq!(call(&mut c, "vkQueueSubmit", &[q, 1, si, 0]), 0);

        for i in 0..8u32 {
            assert_eq!(c.mem.r32(data + (i as u64) * 4), i * 3);
        }
        assert_eq!(c.mem.r32(data + 16 * 4), 8); // eight atomic adds
        assert_eq!(c.vk.dispatches, 1);
    }
}
