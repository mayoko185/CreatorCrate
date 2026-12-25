//! Previews with the Windows Imaging Component.

use std::fs::File;
use std::os::windows::io::AsRawHandle;

use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatBmp, GUID_ContainerFormatGif,
    GUID_ContainerFormatJpeg, GUID_ContainerFormatPng, GUID_ContainerFormatTiff,
    GUID_ContainerFormatWebp, GUID_VendorMicrosoft, GUID_WICPixelFormat32bppBGRA,
    GUID_WICPixelFormat32bppPBGRA, IWICBitmapFrameDecode, IWICBitmapSource, IWICImagingFactory,
    WICBitmapCacheOnLoad, WICBitmapDitherTypeNone, WICBitmapEncoderNoCache,
    WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom, WICBitmapTransformFlipHorizontal,
    WICBitmapTransformFlipVertical, WICBitmapTransformOptions, WICBitmapTransformRotate0,
    WICBitmapTransformRotate90, WICBitmapTransformRotate180, WICBitmapTransformRotate270,
    WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
    IStream, STREAM_SEEK_SET,
};
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::core::{GUID, Interface, Result, w};

use super::{Format, target_size};

/// COM on the current thread, for as long as the value lives.
struct Com;

impl Com {
    fn initialize() -> Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok()?;
        Ok(Self)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

pub fn create(file: File, format: Format) -> Option<Vec<u8>> {
    // Dropped last.
    let _com = Com::initialize().ok()?;
    // SAFETY: `file` stays open until all objects are gone.
    unsafe { convert(&file, format) }.ok().flatten()
}

/// `None` if the picture is too large or isn't what it seemed to be.
unsafe fn convert(file: &File, format: Format) -> Result<Option<Vec<u8>>> {
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let decoder = factory.CreateDecoderFromFileHandle(
            file.as_raw_handle() as usize,
            &GUID_VendorMicrosoft,
            WICDecodeMetadataCacheOnDemand,
        )?;
        // Other programs can install decoders. Those for camera files also take TIFF.
        if decoder.GetContainerFormat()? != container(format) {
            return Ok(None);
        }
        let frame = decoder.GetFrame(0)?;
        let (mut width, mut height) = (0, 0);
        frame.GetSize(&mut width, &mut height)?;
        let Some((width, height)) = target_size(width, height) else {
            return Ok(None);
        };

        // Scaling needs colours instead of a palette, and with their opacity applied, or
        // invisible pixels would shine through at the edges.
        let colours = converted(&factory, &frame.cast()?, &GUID_WICPixelFormat32bppPBGRA)?;
        let scaler = factory.CreateBitmapScaler()?;
        scaler.Initialize(&colours, width, height, WICBitmapInterpolationModeFant)?;
        // Decodes everything here, once. Turning would otherwise begin again for every row.
        let small = factory.CreateBitmapFromSource(&scaler, WICBitmapCacheOnLoad)?;
        let turned = factory.CreateBitmapFlipRotator()?;
        turned.Initialize(&small, orientation(&frame, format))?;
        let picture = converted(&factory, &turned.cast()?, &GUID_WICPixelFormat32bppBGRA)?;
        encode(&factory, &picture).map(Some)
    }
}

fn container(format: Format) -> GUID {
    match format {
        Format::Png => GUID_ContainerFormatPng,
        Format::Jpeg => GUID_ContainerFormatJpeg,
        Format::Gif => GUID_ContainerFormatGif,
        Format::WebP => GUID_ContainerFormatWebp,
        Format::Bmp => GUID_ContainerFormatBmp,
        Format::Tiff => GUID_ContainerFormatTiff,
    }
}

unsafe fn converted(
    factory: &IWICImagingFactory,
    source: &IWICBitmapSource,
    format: &GUID,
) -> Result<IWICBitmapSource> {
    unsafe {
        let converter = factory.CreateFormatConverter()?;
        converter.Initialize(
            source,
            format,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )?;
        converter.cast()
    }
}

/// How the camera was held.
unsafe fn orientation(frame: &IWICBitmapFrameDecode, format: Format) -> WICBitmapTransformOptions {
    let name = match format {
        Format::Jpeg => w!("/app1/ifd/{ushort=274}"),
        Format::Tiff => w!("/ifd/{ushort=274}"),
        _ => return WICBitmapTransformRotate0,
    };
    let mut value = PROPVARIANT::default();
    let read = unsafe {
        frame
            .GetMetadataQueryReader()
            .and_then(|reader| reader.GetMetadataByName(name, &mut value))
    };
    let value = read.and_then(|()| u16::try_from(&value)).unwrap_or(1);
    let with = |turn: WICBitmapTransformOptions, flip: WICBitmapTransformOptions| {
        WICBitmapTransformOptions(turn.0 | flip.0)
    };
    match value {
        2 => WICBitmapTransformFlipHorizontal,
        3 => WICBitmapTransformRotate180,
        4 => WICBitmapTransformFlipVertical,
        5 => with(WICBitmapTransformRotate270, WICBitmapTransformFlipHorizontal),
        6 => WICBitmapTransformRotate90,
        7 => with(WICBitmapTransformRotate90, WICBitmapTransformFlipHorizontal),
        8 => WICBitmapTransformRotate270,
        _ => WICBitmapTransformRotate0,
    }
}

unsafe fn encode(factory: &IWICImagingFactory, picture: &IWICBitmapSource) -> Result<Vec<u8>> {
    unsafe {
        let stream = SHCreateMemStream(None).ok_or_else(windows::core::Error::from_thread)?;
        let encoder = factory.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        encoder.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
        let frame = frame.ok_or_else(windows::core::Error::empty)?;
        frame.Initialize(None)?;
        let (mut width, mut height) = (0, 0);
        picture.GetSize(&mut width, &mut height)?;
        frame.SetSize(width, height)?;
        frame.SetPixelFormat(&mut GUID_WICPixelFormat32bppBGRA.clone())?;
        frame.WriteSource(picture, std::ptr::null())?;
        frame.Commit()?;
        encoder.Commit()?;
        read(&stream)
    }
}

unsafe fn read(stream: &IStream) -> Result<Vec<u8>> {
    let mut content = Vec::new();
    let mut piece = [0u8; 16 * 1024];
    unsafe {
        stream.Seek(0, STREAM_SEEK_SET, None)?;
        loop {
            let mut size = 0;
            stream
                .Read(piece.as_mut_ptr().cast(), piece.len() as u32, Some(&mut size))
                .ok()?;
            if size == 0 {
                return Ok(content);
            }
            content.extend_from_slice(&piece[..size as usize]);
        }
    }
}
