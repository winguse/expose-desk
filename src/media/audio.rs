//! Opus encoder from AudioToolbox. Input is 48 kHz stereo float, one slice for each channel.

use objc2_audio_toolbox::*;
use objc2_core_audio_types::*;
use std::{
    ffi::c_void,
    mem::{size_of, zeroed},
    ptr::{null_mut, NonNull},
};

pub const RATE: u32 = 48_000;
pub const CHANNELS: u8 = 2;
/// 20 ms.
const FRAME: usize = 960;
const BITRATE: u32 = 128_000;
/// Any status that is not zero tells the converter that there is no input now, and that this is not the end.
const NO_DATA: i32 = 1;

/// `AudioBufferList` with one buffer for each channel.
#[repr(C)]
pub struct Planes {
    count: u32,
    buffers: [AudioBuffer; CHANNELS as usize],
}

impl Planes {
    pub fn new(data: [*mut f32; CHANNELS as usize], frames: usize) -> Planes {
        Planes {
            count: CHANNELS.into(),
            buffers: data.map(|p| AudioBuffer {
                mNumberChannels: 1,
                mDataByteSize: (frames * size_of::<f32>()) as u32,
                mData: p.cast(),
            }),
        }
    }
    pub fn as_list(&mut self) -> NonNull<AudioBufferList> {
        NonNull::from(self).cast()
    }
}

pub struct Encoder {
    converter: AudioConverterRef,
    pcm: [Vec<f32>; CHANNELS as usize],
}

// SAFETY: a converter can move between threads if only one thread uses it at a time.
unsafe impl Send for Encoder {}

impl Encoder {
    pub fn new() -> Result<Encoder, String> {
        let input = AudioStreamBasicDescription {
            mSampleRate: RATE.into(),
            mFormatID: kAudioFormatLinearPCM,
            mFormatFlags: kAudioFormatFlagIsFloat
                | kAudioFormatFlagIsPacked
                | kAudioFormatFlagIsNonInterleaved,
            mBytesPerPacket: 4,
            mFramesPerPacket: 1,
            mBytesPerFrame: 4,
            mChannelsPerFrame: CHANNELS.into(),
            mBitsPerChannel: 32,
            mReserved: 0,
        };
        let output = AudioStreamBasicDescription {
            mFormatID: kAudioFormatOpus,
            mFormatFlags: 0,
            mBytesPerPacket: 0,
            mFramesPerPacket: FRAME as u32,
            mBytesPerFrame: 0,
            mBitsPerChannel: 0,
            ..input
        };
        let mut converter = null_mut();
        // SAFETY: all pointers are to live values of the types that the properties need.
        unsafe {
            let status = AudioConverterNew(
                NonNull::from(&input),
                NonNull::from(&output),
                NonNull::from(&mut converter),
            );
            if status != 0 {
                return Err(format!("Audio encoder failed to start ({status})"));
            }
            AudioConverterSetProperty(
                converter,
                kAudioConverterEncodeBitRate,
                size_of::<u32>() as u32,
                NonNull::from(&BITRATE).cast(),
            );
            Ok(Encoder {
                converter,
                pcm: Default::default(),
            })
        }
    }

    /// Adds `frames` samples, which `fill` writes, and gives each complete packet with its time.
    /// `time` is the time of the first new sample, in microseconds.
    pub fn push(
        &mut self,
        frames: usize,
        time: u64,
        fill: impl FnOnce(&mut Planes) -> bool,
        mut packet: impl FnMut(u64, Vec<u8>),
    ) {
        let old = self.pcm[0].len();
        let start = time.saturating_sub(micros(old));
        for p in &mut self.pcm {
            p.resize(old + frames, 0.0);
        }
        // SAFETY: each vector has `frames` samples after `old`.
        let new = self
            .pcm
            .each_mut()
            .map(|p| unsafe { p.as_mut_ptr().add(old) });
        if !fill(&mut Planes::new(new, frames)) {
            self.pcm.iter_mut().for_each(|p| p.truncate(old));
            return;
        }
        let mut used = 0;
        while old + frames - used >= FRAME {
            if let Some(data) = self.encode(used) {
                packet(start + micros(used), data);
            }
            used += FRAME;
        }
        self.pcm.iter_mut().for_each(|p| drop(p.drain(..used)));
    }

    /// Encodes one frame that starts at the sample `at`.
    fn encode(&mut self, at: usize) -> Option<Vec<u8>> {
        // An Opus packet of one 20 ms frame has at most 1275 bytes for each stream, plus the header.
        let mut data = vec![0u8; 1500];
        let mut out = AudioBufferList {
            mNumberBuffers: 1,
            mBuffers: [AudioBuffer {
                mNumberChannels: CHANNELS.into(),
                mDataByteSize: data.len() as u32,
                mData: data.as_mut_ptr().cast(),
            }],
        };
        // SAFETY: `push` checked that FRAME samples follow `at`.
        let input = self
            .pcm
            .each_mut()
            .map(|p| unsafe { p.as_mut_ptr().add(at) });
        let mut input = Some(Planes::new(input, FRAME));
        let mut packets = 1;
        // SAFETY: `provide` gets a pointer to `input`, which lives until the call returns.
        unsafe {
            let mut description: AudioStreamPacketDescription = zeroed();
            AudioConverterFillComplexBuffer(
                self.converter,
                Some(provide),
                (&raw mut input).cast(),
                NonNull::from(&mut packets),
                NonNull::from(&mut out),
                &mut description,
            );
        }
        data.truncate(out.mBuffers[0].mDataByteSize as usize);
        (packets == 1).then_some(data)
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: we own the converter.
        unsafe { AudioConverterDispose(self.converter) };
    }
}

/// Gives the converter one frame, and then `NO_DATA`.
unsafe extern "C-unwind" fn provide(
    _converter: AudioConverterRef,
    packets: NonNull<u32>,
    list: NonNull<AudioBufferList>,
    _descriptions: *mut *mut AudioStreamPacketDescription,
    user: *mut c_void,
) -> i32 {
    // SAFETY: `user` is the `input` of `encode`, and the list has one buffer for each input channel.
    unsafe {
        let Some(planes) = (*user.cast::<Option<Planes>>()).take() else {
            packets.write(0);
            return NO_DATA;
        };
        packets.write(FRAME as u32);
        list.cast::<Planes>().write(planes);
    }
    0
}

fn micros(samples: usize) -> u64 {
    samples as u64 * 1_000_000 / u64::from(RATE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_a_tone() {
        let mut encoder = Encoder::new().unwrap();
        let mut packets = Vec::new();
        for n in 0..50 {
            let fill = |planes: &mut Planes| {
                for b in &planes.buffers {
                    let to = unsafe { std::slice::from_raw_parts_mut(b.mData.cast::<f32>(), 1024) };
                    for (i, s) in to.iter_mut().enumerate() {
                        *s = ((n * 1024 + i) as f32 * 0.0576).sin() * 0.5;
                    }
                }
                true
            };
            encoder.push(1024, 5_000_000 + micros(n * 1024), fill, |t, d| {
                packets.push((t, d))
            });
        }
        assert_eq!(packets.len(), 50 * 1024 / FRAME);
        for (n, (time, data)) in packets.iter().enumerate() {
            assert!(time.abs_diff(5_000_000 + n as u64 * 20_000) <= 2);
            // The first byte: 20 ms CELT frame, stereo, one frame in the packet.
            assert_eq!(data[0] & 0b111, 0b100);
        }
        let bytes: usize = packets.iter().map(|p| p.1.len()).sum();
        assert!((5_000..25_000).contains(&bytes), "{bytes} bytes in 1 s");
    }
}
