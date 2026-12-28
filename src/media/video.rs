//! VideoToolbox encoder. Produces length-prefixed NAL units and the `avcC` or `hvcC` description.

use crate::proto::{CODEC_H264, CODEC_HEVC, CODEC_HEVC_HDR};
use block2::RcBlock;
use objc2_core_foundation::{
    CFArray, CFBoolean, CFData, CFDictionary, CFNumber, CFRetained, CFString, CFType,
};
use objc2_core_media::*;
use objc2_core_video::{
    kCVImageBufferColorPrimariesKey, kCVImageBufferColorPrimaries_ITU_R_709_2,
    kCVImageBufferTransferFunctionKey, kCVImageBufferTransferFunction_sRGB, CVAttachmentMode,
    CVPixelBuffer,
};
use objc2_video_toolbox::*;
use std::{
    ptr::{null_mut, NonNull},
    sync::Arc,
};

#[derive(Debug)]
pub struct Encoded {
    pub key: bool,
    /// Microseconds, as given to `encode`.
    pub time: u64,
    pub data: Vec<u8>,
    /// `avcC` or `hvcC`. Set on keyframes.
    pub description: Option<Vec<u8>>,
}

/// `Err` means that the encoder dropped the frame. It holds the `force_key` value of that frame.
pub type Output = Arc<dyn Fn(Result<Encoded, bool>) + Send + Sync>;

pub struct Encoder {
    session: CFRetained<VTCompressionSession>,
    output: Output,
    hdr: bool,
}

// SAFETY: VTCompressionSession can be used from any thread, and `output` is Send and Sync.
unsafe impl Send for Encoder {}

/// The low latency H.264 encoder drops every frame of 4096x2304. 3840x2304 works.
pub const H264_MAX: (u16, u16) = (3840, 2304);

/// The best codec in the `codecs` bits. `hdr`: the display can show HDR.
pub fn pick_codec(codecs: u8, hdr: bool) -> u8 {
    if hdr && codecs & CODEC_HEVC_HDR != 0 {
        CODEC_HEVC_HDR
    } else if codecs & CODEC_HEVC != 0 {
        CODEC_HEVC
    } else {
        CODEC_H264
    }
}

impl Encoder {
    /// If the images have a different size, VideoToolbox scales them.
    pub fn new(
        codec: u8,
        w: u16,
        h: u16,
        fps: u8,
        kbps: u32,
        output: Output,
    ) -> Result<Encoder, String> {
        let hdr = codec == CODEC_HEVC_HDR;
        let hevc = hdr || codec == CODEC_HEVC;
        let mut session = null_mut();
        // SAFETY: `session` is a valid out pointer, and a success status means that we own the result.
        // The keys are framework constants with the value types that their documentation gives.
        unsafe {
            let yes: &CFType = CFBoolean::new(true).as_ref();
            // Only for H.264. On an M4 Max it made 4K HEVC two times slower (19 ms, not 9 ms) and dropped frames.
            let spec = CFDictionary::from_slices(
                &[kVTVideoEncoderSpecification_EnableLowLatencyRateControl],
                &[yes],
            );
            let status = VTCompressionSession::create(
                None,
                w.into(),
                h.into(),
                if hevc {
                    kCMVideoCodecType_HEVC
                } else {
                    kCMVideoCodecType_H264
                },
                (!hevc).then(|| spec.as_opaque()),
                None,
                None,
                None,
                null_mut(),
                NonNull::from(&mut session),
            );
            let session = match NonNull::new(session) {
                Some(s) if status == 0 => CFRetained::from_raw(s),
                _ => return Err(format!("Video encoder failed to start ({status})")),
            };
            let encoder = Encoder {
                session,
                output,
                hdr,
            };
            let no: &CFType = CFBoolean::new(false).as_ref();
            encoder.set(kVTCompressionPropertyKey_RealTime, yes);
            encoder.set(kVTCompressionPropertyKey_AllowFrameReordering, no);
            encoder.set(
                kVTCompressionPropertyKey_ProfileLevel,
                if hdr {
                    kVTProfileLevel_HEVC_Main10_AutoLevel
                } else if hevc {
                    kVTProfileLevel_HEVC_Main_AutoLevel
                } else {
                    kVTProfileLevel_H264_High_AutoLevel
                },
            );
            encoder.set(
                kVTCompressionPropertyKey_ExpectedFrameRate,
                &CFNumber::new_i32(fps.into()),
            );
            // Keyframes come on request. This interval is only a limit.
            encoder.set(
                kVTCompressionPropertyKey_MaxKeyFrameInterval,
                &CFNumber::new_i32(i32::from(fps) * 600),
            );
            encoder.set(
                kVTCompressionPropertyKey_ColorPrimaries,
                kCMFormatDescriptionColorPrimaries_ITU_R_709_2,
            );
            encoder.set(
                kVTCompressionPropertyKey_TransferFunction,
                // Not true for HDR. It stops the tone mapping of the browser: see `CODEC_HEVC_HDR`.
                if hdr {
                    kCMFormatDescriptionTransferFunction_sRGB
                } else {
                    kCMFormatDescriptionTransferFunction_ITU_R_709_2
                },
            );
            encoder.set(
                kVTCompressionPropertyKey_YCbCrMatrix,
                kCMFormatDescriptionYCbCrMatrix_ITU_R_709_2,
            );
            encoder.set_kbps(kbps);
            Ok(encoder)
        }
    }

    /// Ignores the status: an encoder that does not have a property still works.
    fn set(&self, key: &CFString, value: &CFType) {
        // SAFETY: the callers pass the value type that belongs to the key.
        unsafe { VTSessionSetProperty(&self.session, key, Some(value)) };
    }

    pub fn set_kbps(&self, kbps: u32) {
        let bits = i64::from(kbps.max(100)) * 1000;
        // SAFETY: framework constants.
        let (average, limits) = unsafe {
            (
                kVTCompressionPropertyKey_AverageBitRate,
                kVTCompressionPropertyKey_DataRateLimits,
            )
        };
        self.set(average, &CFNumber::new_i64(bits));
        // At most 1.5 times the average, in bytes, in each second.
        let limit = CFArray::from_retained_objects(&[
            CFNumber::new_i64(bits * 3 / 16),
            CFNumber::new_i64(1),
        ]);
        self.set(limits, limit.as_opaque());
    }

    pub fn encode(&self, image: &CVPixelBuffer, time: u64, force_key: bool) -> Result<(), String> {
        if self.hdr {
            // The same tags as the output. If they are different, the encoder converts the colours.
            // SAFETY: framework constants, with the value types that belong to the keys.
            unsafe {
                for (key, value) in [
                    (
                        kCVImageBufferColorPrimariesKey,
                        kCVImageBufferColorPrimaries_ITU_R_709_2,
                    ),
                    (
                        kCVImageBufferTransferFunctionKey,
                        kCVImageBufferTransferFunction_sRGB,
                    ),
                ] {
                    image.set_attachment(key, value, CVAttachmentMode::ShouldPropagate);
                }
            }
        }
        let output = self.output.clone();
        let done = RcBlock::new(move |status, _flags, sample: *mut CMSampleBuffer| {
            // SAFETY: the sample is null or valid during the callback.
            let encoded = unsafe { sample.as_ref() }
                .filter(|_| status == 0)
                .and_then(|s| read_sample(s, time));
            output(encoded.ok_or(force_key));
        });
        // SAFETY: framework constants, and VideoToolbox copies the block and retains the image.
        let status = unsafe {
            let yes: &CFType = CFBoolean::new(force_key).as_ref();
            let options =
                CFDictionary::from_slices(&[kVTEncodeFrameOptionKey_ForceKeyFrame], &[yes]);
            self.session.encode_frame_with_output_handler(
                image,
                CMTime::new(time as i64, 1_000_000),
                kCMTimeInvalid,
                Some(options.as_opaque()),
                null_mut(),
                RcBlock::as_ptr(&done),
            )
        };
        if status == 0 {
            Ok(())
        } else {
            Err(format!("Video encoder failed ({status})"))
        }
    }

    /// Waits for the output of all frames.
    pub fn finish(&self) {
        // SAFETY: the session is valid.
        unsafe { self.session.complete_frames(kCMTimeInvalid) };
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: the session is valid, and nobody uses it after this.
        unsafe { self.session.invalidate() };
    }
}

fn read_sample(sample: &CMSampleBuffer, time: u64) -> Option<Encoded> {
    // SAFETY: the types of the attachments and extensions are fixed by CoreMedia.
    unsafe {
        let block = sample.data_buffer()?;
        let mut data = vec![0u8; block.data_length()];
        let to = NonNull::new(data.as_mut_ptr())?.cast();
        if block.copy_data_bytes(0, data.len(), to) != 0 {
            return None;
        }
        let not_sync = sample.sample_attachments_array(false).is_some_and(|a| {
            let a = a.cast_unchecked::<CFDictionary<CFString, CFType>>();
            a.get(0)
                .and_then(|d| d.get(kCMSampleAttachmentKey_NotSync))
                .and_then(|v| v.downcast::<CFBoolean>().ok())
                .is_some_and(|v| v.as_bool())
        });
        let description = if not_sync {
            None
        } else {
            Some(description(&*sample.format_description()?)?)
        };
        Some(Encoded {
            key: !not_sync,
            time,
            data,
            description,
        })
    }
}

fn description(format: &CMFormatDescription) -> Option<Vec<u8>> {
    // SAFETY: this extension is a dictionary from atom name to CFData.
    unsafe {
        let atoms = format
            .extension(kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms)?
            .downcast::<CFDictionary>()
            .ok()?;
        let atoms = atoms.cast_unchecked::<CFString, CFType>();
        ["avcC", "hvcC"]
            .iter()
            .find_map(|name| atoms.get(&CFString::from_static_str(name)))?
            .downcast::<CFData>()
            .ok()
            .map(|d| d.to_vec())
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use objc2_core_video::*;
    use std::sync::Mutex;

    /// An NV12 image with moving bars.
    pub fn image(w: u16, h: u16, n: usize) -> CFRetained<CVPixelBuffer> {
        let mut out = null_mut();
        unsafe {
            let empty = CFDictionary::<CFString, CFType>::empty();
            let attributes = CFDictionary::from_slices(
                &[kCVPixelBufferIOSurfacePropertiesKey],
                &[empty.as_opaque()],
            );
            let status = CVPixelBufferCreate(
                None,
                w.into(),
                h.into(),
                kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
                Some(attributes.as_opaque()),
                NonNull::from(&mut out),
            );
            assert_eq!(status, 0);
            let image = CFRetained::from_raw(NonNull::new(out).unwrap());
            let flags = CVPixelBufferLockFlags(0);
            CVPixelBufferLockBaseAddress(&image, flags);
            for plane in 0..2 {
                let stride = CVPixelBufferGetBytesPerRowOfPlane(&image, plane);
                let len = stride * CVPixelBufferGetHeightOfPlane(&image, plane);
                let base = CVPixelBufferGetBaseAddressOfPlane(&image, plane).cast::<u8>();
                for (i, b) in std::slice::from_raw_parts_mut(base, len)
                    .iter_mut()
                    .enumerate()
                {
                    let (x, y) = (i % stride, i / stride);
                    *b = if plane == 0 {
                        16 + ((x + n * 8) / 16 * 37 + y / 16 * 11) as u8 % 200
                    } else {
                        128
                    };
                }
            }
            CVPixelBufferUnlockBaseAddress(&image, flags);
            image
        }
    }

    fn encode(codec: u8, w: u16, h: u16, keys: [bool; 6]) -> Vec<Encoded> {
        let frames = Arc::new(Mutex::new(Vec::new()));
        let to = frames.clone();
        let encoder = Encoder::new(
            codec,
            w,
            h,
            60,
            8000,
            Arc::new(move |r| to.lock().unwrap().push(r.expect("dropped"))),
        )
        .unwrap();
        for (n, key) in keys.into_iter().enumerate() {
            encoder
                .encode(&image(w, h, n), 1_000_000 + n as u64 * 16_667, key)
                .unwrap();
        }
        encoder.finish();
        let frames = std::mem::take(&mut *frames.lock().unwrap());
        frames
    }

    fn check(codec: u8) {
        let frames = encode(codec, 640, 360, [false, false, false, true, false, false]);
        let keys: Vec<bool> = frames.iter().map(|f| f.key).collect();
        assert_eq!(keys, [true, false, false, true, false, false]);
        for (n, f) in frames.iter().enumerate() {
            assert_eq!(f.time, 1_000_000 + n as u64 * 16_667);
            assert_eq!(f.description.is_some(), f.key);
            // The NAL lengths must fill the data exactly.
            let mut rest = &f.data[..];
            while let Some((len, tail)) = rest.split_first_chunk::<4>() {
                rest = &tail[u32::from_be_bytes(*len) as usize..];
            }
            assert!(rest.is_empty());
        }
        let d = frames[0].description.as_ref().unwrap();
        assert_eq!(d[0], 1);
        if codec != CODEC_H264 {
            let profile = if codec == CODEC_HEVC { 1 } else { 2 };
            assert_eq!(d[1] & 0x1f, profile, "Main or Main 10 profile");
            assert_eq!(d[21] & 3, 3, "4-byte lengths");
        } else {
            assert_eq!(d[1], 100, "High profile");
            assert_eq!(d[4] & 3, 3, "4-byte lengths");
        }
    }

    #[test]
    fn encodes_h264() {
        check(CODEC_H264);
    }

    #[test]
    fn encodes_hevc() {
        check(CODEC_HEVC);
    }

    #[test]
    fn encodes_hdr() {
        check(CODEC_HEVC_HDR);
    }

    #[test]
    fn hdr_falls_back() {
        assert_eq!(pick_codec(7, true), CODEC_HEVC_HDR);
        assert_eq!(pick_codec(7, false), CODEC_HEVC);
        assert_eq!(pick_codec(3, true), CODEC_HEVC);
        assert_eq!(pick_codec(4, false), CODEC_H264);
        assert_eq!(pick_codec(0, true), CODEC_H264);
    }

    /// The encoder must not wait for the next frame, because a static screen has none.
    #[test]
    fn gives_each_frame_without_the_next_one() {
        for codec in [CODEC_H264, CODEC_HEVC] {
            let (tx, rx) = std::sync::mpsc::channel();
            let output = move |r: Result<Encoded, bool>| tx.send(r.ok().unwrap().time).unwrap();
            let encoder = Encoder::new(codec, 1280, 720, 60, 8000, Arc::new(output)).unwrap();
            for time in 1..4 {
                encoder
                    .encode(&image(1280, 720, 0), time * 16_667, false)
                    .unwrap();
                let got = rx.recv_timeout(std::time::Duration::from_secs(5));
                assert_eq!(got, Ok(time * 16_667));
            }
        }
    }
}
