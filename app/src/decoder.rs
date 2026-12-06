//! H.264 decoding with the Media Foundation decoder built into Windows.
//!
//! No FFmpeg and no extra codec: Windows ships the Microsoft H.264 decoder MFT.
//! It is fed Annex-B packets and gives NV12 frames.

use droiddeck_core::yuv::{Matrix, Nv12};
use std::mem::ManuallyDrop;
use windows::core::{Interface, Result};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};

struct OutFormat {
    width: usize,
    height: usize,
    stride: usize,
    matrix: Matrix,
}

pub struct Decoder {
    mft: IMFTransform,
    out: Option<OutFormat>,
    /// Size of the picture inside the (16-aligned) decoded frame.
    display: (u32, u32),
}

fn frame_size(t: &IMFMediaType) -> Option<(u32, u32)> {
    let v = unsafe { t.GetUINT64(&MF_MT_FRAME_SIZE) }.ok()?;
    Some(((v >> 32) as u32, v as u32))
}

impl Decoder {
    /// A decoder for a stream of `width`×`height`. Call on the thread that decodes.
    pub fn new(width: u32, height: u32) -> Result<Self> {
        unsafe {
            // S_FALSE (already initialized) is fine.
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET)?;
            let mft: IMFTransform = CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)?;
            // Without this the decoder holds back several frames.
            if let Ok(a) = mft.GetAttributes() {
                let _ = a.SetUINT32(&MF_LOW_LATENCY, 1);
            }
            let t = MFCreateMediaType()?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            t.SetUINT64(&MF_MT_FRAME_SIZE, ((width as u64) << 32) | height as u64)?;
            t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            mft.SetInputType(0, &t, 0)?;
            let mut d = Self { mft, out: None, display: (width, height) };
            d.choose_output()?;
            d.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            d.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(d)
        }
    }

    /// The stream changed size (rotation); frames are cropped to this.
    pub fn set_display(&mut self, width: u32, height: u32) {
        self.display = (width, height);
    }

    fn choose_output(&mut self) -> Result<()> {
        unsafe {
            let mut i = 0;
            loop {
                let t = self.mft.GetOutputAvailableType(0, i)?;
                if t.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_NV12 {
                    self.mft.SetOutputType(0, &t, 0)?;
                    break;
                }
                i += 1;
            }
            let t = self.mft.GetOutputCurrentType(0)?;
            let (w, h) = frame_size(&t).unwrap_or(self.display);
            let stride = t.GetUINT32(&MF_MT_DEFAULT_STRIDE).map(|s| s as i32).unwrap_or(w as i32);
            let matrix = match t.GetUINT32(&MF_MT_YUV_MATRIX) {
                Ok(m) if m == MFVideoTransferMatrix_BT709.0 as u32 => Matrix::Bt709,
                _ => Matrix::Bt601,
            };
            self.out = Some(OutFormat {
                width: w as usize,
                height: h as usize,
                stride: stride.unsigned_abs().max(w) as usize,
                matrix,
            });
            Ok(())
        }
    }

    /// Decode one packet; `on_frame` gets every picture it completes.
    pub fn decode(&mut self, data: &[u8], pts_us: u64, on_frame: &mut dyn FnMut(&Nv12, Matrix)) -> Result<()> {
        unsafe {
            let buf = MFCreateMemoryBuffer(data.len() as u32)?;
            let mut p = std::ptr::null_mut();
            buf.Lock(&mut p, None, None)?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
            buf.Unlock()?;
            buf.SetCurrentLength(data.len() as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buf)?;
            sample.SetSampleTime(pts_us as i64 * 10)?;
            for _ in 0..3 {
                match self.mft.ProcessInput(0, &sample, 0) {
                    Ok(()) => return self.drain(on_frame),
                    Err(e) if e.code() == MF_E_NOTACCEPTING => self.drain(on_frame)?,
                    Err(e) => return Err(e),
                }
            }
            Ok(())
        }
    }

    fn drain(&mut self, on_frame: &mut dyn FnMut(&Nv12, Matrix)) -> Result<()> {
        unsafe {
            loop {
                let info = self.mft.GetOutputStreamInfo(0)?;
                let provides = MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32;
                let sample = if info.dwFlags & provides != 0 {
                    None
                } else {
                    let s = MFCreateSample()?;
                    s.AddBuffer(&MFCreateMemoryBuffer(info.cbSize)?)?;
                    Some(s)
                };
                let mut out = [MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: ManuallyDrop::new(sample),
                    dwStatus: 0,
                    pEvents: ManuallyDrop::new(None),
                }];
                let mut status = 0u32;
                let r = self.mft.ProcessOutput(0, &mut out, &mut status);
                let sample = ManuallyDrop::take(&mut out[0].pSample);
                drop(ManuallyDrop::take(&mut out[0].pEvents));
                match r {
                    Ok(()) => {
                        if let Some(s) = sample {
                            self.emit(&s, on_frame)?;
                        }
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => self.choose_output()?,
                    Err(e) => return Err(e),
                }
            }
        }
    }

    fn emit(&self, s: &IMFSample, on_frame: &mut dyn FnMut(&Nv12, Matrix)) -> Result<()> {
        let Some(f) = &self.out else { return Ok(()) };
        unsafe {
            let buf = s.ConvertToContiguousBuffer()?;
            // A 2D buffer knows its real pitch; prefer it.
            let pitch = buf.cast::<IMF2DBuffer>().ok().and_then(|b2| {
                let mut p = std::ptr::null_mut();
                let mut pitch = 0i32;
                b2.Lock2D(&mut p, &mut pitch).ok()?;
                let _ = b2.Unlock2D();
                (pitch > 0).then_some(pitch as usize)
            });
            let stride = pitch.unwrap_or(f.stride);
            let mut p = std::ptr::null_mut();
            let mut len = 0u32;
            buf.Lock(&mut p, None, Some(&mut len))?;
            let bytes = std::slice::from_raw_parts(p, len as usize);
            let y_len = stride * f.height;
            let uv_len = stride * f.height.div_ceil(2);
            if bytes.len() >= y_len + uv_len - (stride - f.width) {
                let width = (self.display.0 as usize).min(f.width);
                let height = (self.display.1 as usize).min(f.height);
                let frame = Nv12 {
                    y: &bytes[..y_len],
                    uv: &bytes[y_len..],
                    y_stride: stride,
                    uv_stride: stride,
                    width,
                    height,
                };
                on_frame(&frame, f.matrix);
            }
            buf.Unlock()?;
            Ok(())
        }
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = MFShutdown();
        }
    }
}
