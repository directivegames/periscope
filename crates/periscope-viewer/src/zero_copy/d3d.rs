//! Shared pictures from the D3D11 decoder to wgpu on D3D12.
//!
//! The decoder keeps three NV12 textures it shares with the window by NT
//! handle, and two shared fences:
//!
//! - after copying a picture into a texture, the decoder signals `ready`,
//!   and the window's queue waits on that value before drawing it;
//! - after each draw of a texture, the window's queue signals `release`,
//!   and the decoder waits on that value before writing the texture again.
//!
//! Both waits happen on the GPU. The decoder never writes the texture the
//! window is showing, nor the one waiting to be shown, so three are enough.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::Context;
use wgpu::hal::api::Dx12;
use windows::Win32::Foundation::{CloseHandle, GENERIC_ALL, HANDLE, LUID};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_FENCE_FLAG_SHARED, D3D11_RESOURCE_MISC_SHARED,
    D3D11_RESOURCE_MISC_SHARED_NTHANDLE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Device,
    ID3D11Device5, ID3D11DeviceContext4, ID3D11Fence, ID3D11Texture2D,
};
use windows::Win32::Graphics::Direct3D12::{ID3D12Device, ID3D12Fence, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    DXGI_SHARED_RESOURCE_READ, DXGI_SHARED_RESOURCE_WRITE, IDXGIDevice, IDXGIResource1,
};
use windows::core::{Interface, PCWSTR};

/// Textures in turn: one shown, one waiting to be shown, one being written.
const SLOTS: usize = 3;

/// No texture is being shown.
const NONE: usize = usize::MAX;

/// The GPU the window draws with, once it can take shared pictures.
#[derive(Debug, Default)]
pub struct Target {
    luid: Mutex<Option<(u32, i32)>>,
    /// Sharing failed on the window's side: pictures go through memory.
    failed: AtomicBool,
}

impl Target {
    fn publish(&self, luid: LUID) {
        *self.luid.lock().unwrap() = Some((luid.LowPart, luid.HighPart));
    }

    fn luid(&self) -> Option<(u32, i32)> {
        *self.luid.lock().unwrap()
    }

    fn fail(&self) {
        self.failed.store(true, Ordering::Relaxed);
    }

    fn failed(&self) -> bool {
        self.failed.load(Ordering::Relaxed)
    }
}

/// What both sides know of one set of shared textures, for one size.
struct Shared {
    /// Tells sets apart, so the window opens each set once.
    id: u64,
    width: u32,
    height: u32,
    /// NT handles: the textures, then the `ready` and `release` fences.
    textures: [usize; SLOTS],
    ready: usize,
    release: usize,
    /// For each texture, the `release` value of the last draw that used it.
    released_at: [AtomicU64; SLOTS],
    /// The texture the window shows, or `NONE`.
    showing: AtomicUsize,
}

impl Drop for Shared {
    fn drop(&mut self) {
        for handle in self.textures.iter().chain([&self.ready, &self.release]) {
            // SAFETY: each handle was made for this set and is closed once.
            unsafe {
                let _ = CloseHandle(HANDLE(*handle as *mut _));
            }
        }
    }
}

/// A picture in a shared texture.
pub struct GpuPicture {
    shared: Arc<Shared>,
    slot: usize,
    /// The `ready` value that says the picture is in the texture.
    ready: u64,
}

impl GpuPicture {
    pub fn size(&self) -> (u32, u32) {
        (self.shared.width, self.shared.height)
    }
}

/// The decoder's side: copies pictures into the shared textures.
pub struct Exporter {
    target: Arc<Target>,
    device: ID3D11Device5,
    context: ID3D11DeviceContext4,
    luid: (u32, i32),
    set: Option<Set>,
    /// Sharing is off for good, after an error or for another GPU.
    off: bool,
    next_id: u64,
}

/// The decoder's own objects for one [`Shared`].
struct Set {
    shared: Arc<Shared>,
    textures: [ID3D11Texture2D; SLOTS],
    ready: ID3D11Fence,
    release: ID3D11Fence,
    ready_value: u64,
    /// The texture written last, which may still wait to be shown.
    last: usize,
}

impl Exporter {
    /// `None` if this D3D11 device cannot share fences.
    pub fn new(device: &ID3D11Device, target: Arc<Target>) -> Option<Self> {
        let device5: ID3D11Device5 = device.cast().ok()?;
        // SAFETY: plain COM calls on a live device.
        let context = unsafe { device5.GetImmediateContext() }.ok()?;
        let context: ID3D11DeviceContext4 = context.cast().ok()?;
        let luid = unsafe {
            device
                .cast::<IDXGIDevice>()
                .ok()?
                .GetAdapter()
                .ok()?
                .GetDesc()
                .ok()?
        }
        .AdapterLuid;
        Some(Self {
            target,
            device: device5,
            context,
            luid: (luid.LowPart, luid.HighPart),
            set: None,
            off: false,
            next_id: 0,
        })
    }

    /// Copies the part of `texture`'s subresource `index` at `(x, y)` of
    /// `size` into a shared texture. `None` means the window cannot take it
    /// now: read the picture to memory instead.
    pub fn export(
        &mut self,
        texture: &ID3D11Texture2D,
        index: u32,
        (x, y): (u32, u32),
        (width, height): (u32, u32),
    ) -> Option<GpuPicture> {
        if self.off || self.target.failed() {
            return None;
        }
        let luid = self.target.luid()?;
        if luid != self.luid {
            say!("Video: the window draws on another GPU, so pictures go through memory.");
            self.off = true;
            return None;
        }
        match self.copy(texture, index, (x, y), (width, height)) {
            Ok(picture) => Some(picture),
            Err(err) => {
                warn!("Video: pictures go through memory, as sharing them failed: {err:#}");
                self.off = true;
                None
            }
        }
    }

    fn copy(
        &mut self,
        texture: &ID3D11Texture2D,
        index: u32,
        (x, y): (u32, u32),
        (width, height): (u32, u32),
    ) -> anyhow::Result<GpuPicture> {
        if self
            .set
            .as_ref()
            .is_none_or(|s| (s.shared.width, s.shared.height) != (width, height))
        {
            if self.set.is_none() {
                say!("Video: decoded pictures stay on the GPU.");
            }
            self.next_id += 1;
            self.set = Some(self.make_set(self.next_id, width, height)?);
        }
        let set = self.set.as_mut().expect("made above");
        let showing = set.shared.showing.load(Ordering::Acquire);
        let slot = (1..=SLOTS)
            .map(|step| (set.last + step) % SLOTS)
            .find(|&slot| slot != showing && slot != set.last)
            .expect("three textures leave one free");
        let released_at = set.shared.released_at[slot].load(Ordering::Acquire);
        let area = D3D11_BOX {
            left: x,
            top: y,
            front: 0,
            right: x + width,
            bottom: y + height,
            back: 1,
        };
        set.ready_value += 1;
        // SAFETY: the textures and fences belong to this device, and the
        // box lies inside the decoder's texture (the caller checks).
        unsafe {
            // The window may still be drawing this texture.
            self.context
                .Wait(&set.release, released_at)
                .context("could not wait for the window")?;
            self.context.CopySubresourceRegion(
                &set.textures[slot],
                0,
                0,
                0,
                0,
                texture,
                index,
                Some(&area),
            );
            self.context
                .Signal(&set.ready, set.ready_value)
                .context("could not signal the window")?;
            // Send it to the GPU now: the window's queue waits for it.
            self.context.Flush();
        }
        set.last = slot;
        Ok(GpuPicture {
            shared: set.shared.clone(),
            slot,
            ready: set.ready_value,
        })
    }

    fn make_set(&self, id: u64, width: u32, height: u32) -> anyhow::Result<Set> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: (D3D11_RESOURCE_MISC_SHARED.0 | D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0)
                as u32,
        };
        let access = (DXGI_SHARED_RESOURCE_READ | DXGI_SHARED_RESOURCE_WRITE).0;
        let mut textures = Vec::with_capacity(SLOTS);
        let mut handles = [0usize; SLOTS];
        for handle in &mut handles {
            let mut texture = None;
            // SAFETY: plain COM calls with a valid description.
            unsafe {
                self.device
                    .CreateTexture2D(&desc, None, Some(&mut texture))
                    .context("could not make a shared texture")?;
                let texture: ID3D11Texture2D = texture.context("no shared texture")?;
                *handle = texture
                    .cast::<IDXGIResource1>()?
                    .CreateSharedHandle(None, access, PCWSTR::null())
                    .context("could not share a texture")?
                    .0 as usize;
                textures.push(texture);
            }
        }
        let fence = || -> anyhow::Result<(ID3D11Fence, usize)> {
            let mut fence: Option<ID3D11Fence> = None;
            // SAFETY: plain COM calls.
            unsafe {
                self.device
                    .CreateFence(0, D3D11_FENCE_FLAG_SHARED, &mut fence)
                    .context("could not make a shared fence")?;
                let fence = fence.context("no shared fence")?;
                let handle = fence
                    .CreateSharedHandle(None, GENERIC_ALL.0, PCWSTR::null())
                    .context("could not share a fence")?;
                Ok((fence, handle.0 as usize))
            }
        };
        let (ready, ready_handle) = fence()?;
        let (release, release_handle) = fence()?;
        Ok(Set {
            shared: Arc::new(Shared {
                id,
                width,
                height,
                textures: handles,
                ready: ready_handle,
                release: release_handle,
                released_at: Default::default(),
                showing: AtomicUsize::new(NONE),
            }),
            textures: textures
                .try_into()
                .map_err(|_| anyhow::anyhow!("textures"))?,
            ready,
            release,
            ready_value: 0,
            last: 0,
        })
    }
}

/// The window's side: opens the shared textures in wgpu and draws them.
pub struct Importer {
    target: Arc<Target>,
    device: wgpu::Device,
    d3d12: ID3D12Device,
    opened: Option<Opened>,
    /// The texture drawn, and the `ready` value to wait for before the
    /// next submit, if not waited for yet.
    slot: Option<usize>,
    wait_for: Option<u64>,
    release_value: u64,
}

/// One [`Shared`] set, opened in wgpu.
struct Opened {
    shared: Arc<Shared>,
    bind_groups: Vec<wgpu::BindGroup>,
    ready: ID3D12Fence,
    release: ID3D12Fence,
}

impl Importer {
    /// `None` unless wgpu draws with D3D12 and takes NV12 textures. Tells
    /// the decoder through `target` which GPU that is.
    pub fn new(
        _adapter: &wgpu::Adapter,
        device: &wgpu::Device,
        target: Arc<Target>,
    ) -> Option<Self> {
        if !device
            .features()
            .contains(wgpu::Features::TEXTURE_FORMAT_NV12)
        {
            return None;
        }
        // SAFETY: only the raw device is kept, not the guard.
        let d3d12 = unsafe { device.as_hal::<Dx12>() }?.raw_device().clone();
        // SAFETY: a plain COM call on a live device.
        target.publish(unsafe { d3d12.GetAdapterLuid() });
        Some(Self {
            target,
            device: device.clone(),
            d3d12,
            opened: None,
            slot: None,
            wait_for: None,
            release_value: 0,
        })
    }

    /// The bind group that draws `picture`, for the screen's pipeline.
    pub fn show(
        &mut self,
        picture: &GpuPicture,
        layout: &wgpu::BindGroupLayout,
        sampler: &wgpu::Sampler,
    ) -> anyhow::Result<wgpu::BindGroup> {
        if self
            .opened
            .as_ref()
            .is_none_or(|o| o.shared.id != picture.shared.id)
        {
            match self.open(&picture.shared, layout, sampler) {
                Ok(opened) => self.opened = Some(opened),
                Err(err) => {
                    self.target.fail();
                    self.opened = None;
                    return Err(err);
                }
            }
        }
        let opened = self.opened.as_ref().expect("opened above");
        opened.shared.showing.store(picture.slot, Ordering::Release);
        self.slot = Some(picture.slot);
        self.wait_for = Some(picture.ready);
        Ok(opened.bind_groups[picture.slot].clone())
    }

    /// The screen shows a picture from memory now.
    pub fn hide(&mut self) {
        if let Some(opened) = &self.opened {
            opened.shared.showing.store(NONE, Ordering::Release);
        }
        self.slot = None;
        self.wait_for = None;
    }

    /// Call before each submit that draws a shared picture: the queue
    /// waits until the picture is there, and says when it is done with it.
    pub fn before_submit(&mut self, queue: &wgpu::Queue) {
        let (Some(opened), Some(slot)) = (&self.opened, self.slot) else {
            return;
        };
        // SAFETY: the fences are staged for the next submit and kept alive
        // by the queue until then.
        let Some(queue) = (unsafe { queue.as_hal::<Dx12>() }) else {
            return;
        };
        if let Some(value) = self.wait_for.take() {
            queue.add_wait_fence(opened.ready.clone(), value);
        }
        self.release_value += 1;
        queue.add_signal_fence(opened.release.clone(), self.release_value);
        opened.shared.released_at[slot].store(self.release_value, Ordering::Release);
    }

    fn open(
        &self,
        shared: &Arc<Shared>,
        layout: &wgpu::BindGroupLayout,
        sampler: &wgpu::Sampler,
    ) -> anyhow::Result<Opened> {
        let size = wgpu::Extent3d {
            width: shared.width,
            height: shared.height,
            depth_or_array_layers: 1,
        };
        let desc = wgpu::TextureDescriptor {
            label: Some("shared picture"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::NV12,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
            texture_binding_view_dimension: None,
        };
        let mut bind_groups = Vec::with_capacity(SLOTS);
        for &handle in &shared.textures {
            let mut resource: Option<ID3D12Resource> = None;
            // SAFETY: the handle is a live NV12 texture of this size, made on
            // this GPU; wgpu holds the opened resource from here on. It is
            // shader-readable from its common state, and its contents count
            // as written so wgpu does not clear it.
            let texture = unsafe {
                self.d3d12
                    .OpenSharedHandle(HANDLE(handle as *mut _), &mut resource)
                    .context("could not open a shared texture")?;
                let raw = wgpu::hal::dx12::Device::texture_from_raw(
                    resource.context("no shared texture")?,
                    desc.format,
                    desc.dimension,
                    size,
                    1,
                    1,
                    None,
                );
                self.device.create_texture_from_hal::<Dx12>(
                    raw,
                    &desc,
                    wgpu::TextureUses::RESOURCE,
                    true,
                )
            };
            let plane = |aspect, format| {
                texture.create_view(&wgpu::TextureViewDescriptor {
                    format: Some(format),
                    aspect,
                    ..Default::default()
                })
            };
            let luma = plane(wgpu::TextureAspect::Plane0, wgpu::TextureFormat::R8Unorm);
            let chroma = plane(wgpu::TextureAspect::Plane1, wgpu::TextureFormat::Rg8Unorm);
            bind_groups.push(self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("shared picture"),
                layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&luma),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&chroma),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::Sampler(sampler),
                    },
                ],
            }));
        }
        let fence = |handle: usize| -> anyhow::Result<ID3D12Fence> {
            let mut fence: Option<ID3D12Fence> = None;
            // SAFETY: the handle is a live shared fence made on this GPU.
            unsafe {
                self.d3d12
                    .OpenSharedHandle(HANDLE(handle as *mut _), &mut fence)
                    .context("could not open a shared fence")?;
            }
            fence.context("no shared fence")
        };
        Ok(Opened {
            shared: shared.clone(),
            bind_groups,
            ready: fence(shared.ready)?,
            release: fence(shared.release)?,
        })
    }
}

/// D3D12 first: only it can open the decoder's textures.
pub fn backends() -> wgpu::Backends {
    wgpu::Backends::DX12
}

/// NV12 textures, where the adapter has them.
pub fn features(adapter: &wgpu::Adapter) -> wgpu::Features {
    adapter.features() & wgpu::Features::TEXTURE_FORMAT_NV12
}
