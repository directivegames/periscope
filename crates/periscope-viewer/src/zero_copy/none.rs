//! Where pictures cannot stay on the GPU yet: they always go through memory.

/// Nothing to publish here.
#[derive(Debug, Default)]
pub struct Target;

/// Never made here.
pub enum GpuPicture {}

impl GpuPicture {
    pub fn size(&self) -> (u32, u32) {
        match *self {}
    }
}

/// Never made here.
pub enum Importer {}

impl Importer {
    pub fn new(
        _adapter: &wgpu::Adapter,
        _device: &wgpu::Device,
        _target: std::sync::Arc<Target>,
    ) -> Option<Self> {
        None
    }

    pub fn show(
        &mut self,
        picture: &GpuPicture,
        _layout: &wgpu::BindGroupLayout,
        _sampler: &wgpu::Sampler,
    ) -> anyhow::Result<wgpu::BindGroup> {
        match *picture {}
    }

    pub fn hide(&mut self) {
        match *self {}
    }

    pub fn before_submit(&mut self, _queue: &wgpu::Queue) {
        match *self {}
    }
}

/// The backends to try first.
pub fn backends() -> wgpu::Backends {
    wgpu::Backends::all()
}

/// The features shared pictures need.
pub fn features(_adapter: &wgpu::Adapter) -> wgpu::Features {
    wgpu::Features::empty()
}
