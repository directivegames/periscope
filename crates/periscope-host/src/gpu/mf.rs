//! Small helpers for COM and Media Foundation.

use std::mem::ManuallyDrop;
use std::sync::OnceLock;

use anyhow::Context;
use windows::Win32::Media::MediaFoundation::{
    ICodecAPI, IMFMediaType, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE,
    MF_MT_MAJOR_TYPE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_VERSION, MFCreateMediaType,
    MFMediaType_Video, MFSTARTUP_NOSOCKET, MFStartup, MFVideoInterlace_Progressive,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::Variant::{
    VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_BOOL, VT_UI4,
};
use windows::core::GUID;

/// The frame rate the encoder is told about. Frames come when the screen
/// changes, so this only guides its rate control.
pub const FRAME_RATE: u32 = 60;

/// Starts COM on this thread and Media Foundation for the process. Safe to
/// call more than once.
pub fn startup() -> anyhow::Result<()> {
    com_init();
    static STARTED: OnceLock<Result<(), String>> = OnceLock::new();
    STARTED
        .get_or_init(|| {
            unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }.map_err(|e| e.to_string())
        })
        .clone()
        .map_err(|err| anyhow::anyhow!("could not start Media Foundation: {err}"))
}

/// Joins this thread to the process's multithreaded COM apartment. An
/// error means the thread already has COM set up, which is fine.
pub fn com_init() {
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
}

/// A video media type with the fields every type here needs.
pub fn video_type(subtype: &GUID, width: u32, height: u32) -> anyhow::Result<IMFMediaType> {
    unsafe {
        let media_type = MFCreateMediaType()?;
        media_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        media_type.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        media_type.SetUINT64(&MF_MT_FRAME_SIZE, pack(width, height))?;
        media_type.SetUINT64(&MF_MT_FRAME_RATE, pack(FRAME_RATE, 1))?;
        media_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
        media_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        Ok(media_type)
    }
}

/// Two 32-bit values in one 64-bit attribute, as Media Foundation stores
/// sizes and ratios.
pub fn pack(high: u32, low: u32) -> u64 {
    ((high as u64) << 32) | low as u64
}

/// Sets a codec setting. Encoders differ in what they support, so a
/// setting they refuse is reported and skipped.
/// Returns whether the encoder took it.
pub fn set_codec_u32(codec: &ICodecAPI, name: &str, api: &GUID, value: u32) -> bool {
    let variant = variant(VT_UI4.0, VARIANT_0_0_0 { ulVal: value });
    match unsafe { codec.SetValue(api, &variant) } {
        Ok(()) => true,
        Err(err) => {
            eprintln!("The encoder does not take {name} = {value}: {err}");
            false
        }
    }
}

pub fn set_codec_bool(codec: &ICodecAPI, name: &str, api: &GUID, value: bool) {
    let flag = windows::Win32::Foundation::VARIANT_BOOL(if value { -1 } else { 0 });
    let variant = variant(VT_BOOL.0, VARIANT_0_0_0 { boolVal: flag });
    if let Err(err) = unsafe { codec.SetValue(api, &variant) } {
        eprintln!("The encoder does not take {name} = {value}: {err}");
    }
}

fn variant(vt: u16, value: VARIANT_0_0_0) -> VARIANT {
    VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                vt: windows::Win32::System::Variant::VARENUM(vt),
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: value,
            }),
        },
    }
}

/// Reads a string attribute, such as an encoder's friendly name.
pub fn string_attribute(
    attributes: &windows::Win32::Media::MediaFoundation::IMFAttributes,
    key: &GUID,
) -> anyhow::Result<String> {
    let mut text = windows::core::PWSTR::null();
    let mut len = 0u32;
    unsafe {
        attributes
            .GetAllocatedString(key, &mut text, &mut len)
            .context("no such attribute")?;
        let value = text.to_string().unwrap_or_default();
        windows::Win32::System::Com::CoTaskMemFree(Some(text.0 as *const _));
        Ok(value)
    }
}
