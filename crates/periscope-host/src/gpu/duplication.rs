//! The screen as a D3D11 texture, from DXGI Desktop Duplication.

use std::time::{Duration, Instant};

use anyhow::Context;
use windows::Win32::Foundation::{E_ACCESSDENIED, HMODULE, LUID};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread,
    ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_NOT_FOUND, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_FRAME_INFO, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication,
    IDXGIResource,
};
use windows::core::Interface;

/// How long making the duplication again may fail before the screen
/// counts as gone.
const GIVE_UP: Duration = Duration::from_secs(10);

pub struct Duplication {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    output: IDXGIOutput1,
    adapter_name: String,
    adapter_luid: LUID,
    screen_size: (u32, u32),
    /// `None` after the desktop switched (a UAC prompt, the lock screen),
    /// until it can be made again.
    duplication: Option<IDXGIOutputDuplication>,
    /// While `duplication` is `None`: since when making it again has failed
    /// for a reason other than the secure desktop.
    failing_since: Option<Instant>,
    /// Whether a failure to make it again was logged since it was lost.
    logged: bool,
    /// The newest screen image, in our own texture so it outlives
    /// `ReleaseFrame` and can be encoded again as a keyframe.
    image: Option<ID3D11Texture2D>,
    image_size: (u32, u32),
    /// Goes up each time `image` is a new texture, so views of the old one
    /// are made again.
    generation: u64,
    /// A texture the CPU can read, for [`read`](Self::read), and its size.
    staging: Option<(ID3D11Texture2D, (u32, u32))>,
}

impl Duplication {
    /// Duplicates the screen the OS calls `name`, on the GPU that drives it.
    /// `video`: the device must also convert and encode video. Software
    /// capture leaves it off, so it works on GPUs without video support,
    /// such as the basic display driver of a virtual machine.
    pub fn open(name: &str, video: bool) -> anyhow::Result<Self> {
        let (adapter, output) = find_output(name)?;
        let adapter_desc = unsafe { adapter.GetDesc1()? };
        let adapter_name = String::from_utf16_lossy(&adapter_desc.Description)
            .trim_end_matches('\0')
            .to_string();
        let output_desc = unsafe { output.GetDesc()? };
        let rect = output_desc.DesktopCoordinates;
        let screen_size = (
            (rect.right - rect.left) as u32,
            (rect.bottom - rect.top) as u32,
        );

        let mut device = None;
        let mut context = None;
        unsafe {
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                if video {
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT
                } else {
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT
                },
                Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        }
        .with_context(|| {
            if video {
                format!("could not open {adapter_name} for video")
            } else {
                format!("could not open {adapter_name}")
            }
        })?;
        let device: ID3D11Device = device.context("no D3D11 device")?;
        let context = context.context("no D3D11 context")?;
        // Media Foundation uses the device from its own threads.
        unsafe {
            let _ = device
                .cast::<ID3D11Multithread>()?
                .SetMultithreadProtected(true);
        }
        let output: IDXGIOutput1 = output.cast()?;
        // The lock screen can only be duplicated from its own desktop.
        crate::desktop::follow_input();
        let duplication = unsafe { output.DuplicateOutput(&device) }
            .context("could not start desktop duplication")?;

        Ok(Self {
            device,
            context,
            output,
            adapter_name,
            adapter_luid: adapter_desc.AdapterLuid,
            screen_size,
            duplication: Some(duplication),
            failing_since: None,
            logged: false,
            image: None,
            image_size: (0, 0),
            generation: 0,
            staging: None,
        })
    }

    pub fn device(&self) -> &ID3D11Device {
        &self.device
    }

    pub fn adapter_name(&self) -> &str {
        &self.adapter_name
    }

    pub fn adapter_luid(&self) -> LUID {
        self.adapter_luid
    }

    pub fn screen_size(&self) -> (u32, u32) {
        self.screen_size
    }

    pub fn image(&self) -> Option<&ID3D11Texture2D> {
        self.image.as_ref()
    }

    pub fn image_size(&self) -> (u32, u32) {
        self.image_size
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Waits up to `wait` for the screen to change. Returns whether
    /// [`image`](Self::image) has a new picture. Mouse moves alone do not
    /// count: the cursor is not in the image.
    pub fn next(&mut self, wait: Duration) -> anyhow::Result<bool> {
        let Some(duplication) = self.duplication.clone() else {
            // The desktop switched. As SYSTEM, follow it, to the lock
            // screen or a UAC prompt too. Otherwise the secure desktop
            // cannot be duplicated: try again until the normal one is back.
            crate::desktop::follow_input();
            match unsafe { self.output.DuplicateOutput(&self.device) } {
                Ok(duplication) => {
                    println!("Got the screen image back");
                    self.duplication = Some(duplication);
                    self.failing_since = None;
                    self.logged = false;
                }
                // The secure desktop, which only SYSTEM can reach. It goes
                // when the person at the screen is done, so keep waiting.
                Err(err) if err.code() == E_ACCESSDENIED => {
                    self.failing_since = None;
                    self.log_once("Waiting for the lock screen or UAC prompt to go: only the service can show it");
                    std::thread::sleep(wait);
                }
                Err(err) => {
                    let since = *self.failing_since.get_or_insert_with(Instant::now);
                    self.log_once(&format!(
                        "Could not get the screen image back, trying again: {err}"
                    ));
                    if since.elapsed() >= GIVE_UP {
                        return Err(err).context("could not get the screen image back");
                    }
                    std::thread::sleep(wait);
                }
            }
            return Ok(false);
        };

        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        let wait_ms = wait.as_millis().min(u32::MAX as u128) as u32;
        match unsafe { duplication.AcquireNextFrame(wait_ms, &mut info, &mut resource) } {
            Ok(()) => {}
            Err(err) if err.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(false),
            Err(err) if err.code() == DXGI_ERROR_ACCESS_LOST => {
                // The desktop switched or the display mode changed.
                println!("Lost the screen image: the desktop or display mode changed");
                self.duplication = None;
                return Ok(false);
            }
            Err(err) => return Err(err).context("could not get the next screen image"),
        }
        let copied = self.copy_image(&info, resource);
        unsafe {
            let _ = duplication.ReleaseFrame();
        }
        copied
    }

    /// Logs why the screen image is not back, once each time it is lost.
    fn log_once(&mut self, message: &str) {
        if !self.logged {
            println!("{message}");
            self.logged = true;
        }
    }

    /// Copies the newest image into `pixels` as BGRA, rows packed tight.
    /// Returns its size, or `None` if there is no image yet. For the
    /// software path, which encodes on the CPU.
    pub fn read(&mut self, pixels: &mut Vec<u8>) -> anyhow::Result<Option<(u32, u32)>> {
        let Some(image) = &self.image else {
            return Ok(None);
        };
        let (width, height) = self.image_size;
        if self
            .staging
            .as_ref()
            .is_none_or(|(_, size)| *size != self.image_size)
        {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { image.GetDesc(&mut desc) };
            let desc = D3D11_TEXTURE2D_DESC {
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
                ..desc
            };
            let mut staging = None;
            unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut staging)) }
                .context("could not make a texture to read the screen image")?;
            self.staging = Some((staging.context("no staging texture")?, self.image_size));
        }
        let (staging, _) = self.staging.as_ref().expect("made above");
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            self.context.CopyResource(staging, image);
            self.context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .context("could not read the screen image")?;
        }
        // Desktop duplication always gives B8G8R8A8.
        let row = width as usize * 4;
        pixels.clear();
        pixels.reserve(row * height as usize);
        for y in 0..height as usize {
            // Safe: the mapped texture has `height` rows `RowPitch` apart,
            // each at least `row` bytes long.
            let line = unsafe {
                std::slice::from_raw_parts(
                    (mapped.pData as *const u8).add(y * mapped.RowPitch as usize),
                    row,
                )
            };
            pixels.extend_from_slice(line);
        }
        unsafe { self.context.Unmap(staging, 0) };
        Ok(Some((width, height)))
    }

    fn copy_image(
        &mut self,
        info: &DXGI_OUTDUPL_FRAME_INFO,
        resource: Option<IDXGIResource>,
    ) -> anyhow::Result<bool> {
        if info.LastPresentTime == 0 {
            return Ok(false);
        }
        let texture: ID3D11Texture2D = resource.context("no screen image")?.cast()?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc) };
        if self.image.is_none() || self.image_size != (desc.Width, desc.Height) {
            let own = D3D11_TEXTURE2D_DESC {
                MipLevels: 1,
                ArraySize: 1,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
                ..desc
            };
            let mut image = None;
            unsafe { self.device.CreateTexture2D(&own, None, Some(&mut image)) }
                .context("could not make a texture for the screen image")?;
            self.image = image;
            self.image_size = (desc.Width, desc.Height);
            self.generation += 1;
        }
        let image = self.image.as_ref().expect("made above");
        unsafe { self.context.CopyResource(image, &texture) };
        Ok(true)
    }
}

/// The screen the OS calls `name`, and the GPU it is connected to.
fn find_output(
    name: &str,
) -> anyhow::Result<(IDXGIAdapter1, windows::Win32::Graphics::Dxgi::IDXGIOutput)> {
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.context("could not start DXGI")?;
    for a in 0.. {
        let adapter = match unsafe { factory.EnumAdapters1(a) } {
            Ok(adapter) => adapter,
            Err(err) if err.code() == DXGI_ERROR_NOT_FOUND => break,
            Err(err) => return Err(err.into()),
        };
        for o in 0.. {
            let output = match unsafe { adapter.EnumOutputs(o) } {
                Ok(output) => output,
                Err(err) if err.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(err) => return Err(err.into()),
            };
            let desc = unsafe { output.GetDesc()? };
            let device = String::from_utf16_lossy(&desc.DeviceName);
            if desc.AttachedToDesktop.as_bool() && device.trim_end_matches('\0') == name {
                return Ok((adapter, output));
            }
        }
    }
    anyhow::bail!("no GPU drives screen {name}")
}
