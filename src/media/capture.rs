//! ScreenCaptureKit capture, and the decision when to encode an image.
//!
//! All video work runs on one serial queue. The newest image is always kept, because
//! ScreenCaptureKit sends nothing while the screen does not change.

use super::{audio, video, Gate};
use crate::{
    display::{is_hdr, pixel_size},
    privacy,
    proto::{
        HostMsg, StreamRequest, AUDIO_OPUS, CODEC_H264, CODEC_HEVC_HDR, NOTICE_ERROR, NOTICE_INFO,
    },
};
use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained, DispatchTime};
use objc2::{
    define_class, msg_send, rc::Retained, runtime::ProtocolObject, AllocAnyThread, DefinedClass,
};
use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_graphics::{kCGColorSpaceDisplayP3_PQ, kCGColorSpaceSRGB, CGMainDisplayID};
use objc2_core_media::{CMClock, CMSampleBuffer, CMTime};
use objc2_core_video::{
    kCVImageBufferYCbCrMatrix_ITU_R_709_2, kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange,
    kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, CVPixelBuffer,
};
use objc2_foundation::{NSArray, NSError, NSObject, NSObjectProtocol};
use objc2_screen_capture_kit::*;
use std::{
    sync::{
        atomic::{AtomicU32, Ordering::Relaxed},
        Arc, Mutex, MutexGuard, Weak,
    },
    time::Duration,
};
use tokio::sync::mpsc::{error::TrySendError, Sender};

/// How often to look at a closed gate while an image waits.
const GATE_POLL: Duration = Duration::from_millis(5);
/// How often to look for a changed display, and to start again after an error.
const DISPLAY_POLL: Duration = Duration::from_secs(1);

/// When the screen stops changing, encode the last image this many times again. At a low bitrate,
/// the image after a fast movement is not sharp, and ScreenCaptureKit sends no more images.
const REFINE_COUNT: u8 = 5;
const REFINE_TIME: Duration = Duration::from_millis(150);

/// Parts of the captured width and height, in percent, for the encoder.
const SCALES: [u32; 3] = [100, 75, 50];
/// With fewer kbit/s, a smaller picture looks better. 4K needs 3 Mbps, and 1080p needs 750 kbit/s.
const PIXELS_PER_KBPS: u64 = 2765;

/// Frame numbers do not start again with a new stream, so an old `FrameAck` cannot match a new frame.
static NEXT_FRAME: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy, Debug, PartialEq)]
struct Target {
    display: u32,
    w: u16,
    h: u16,
    codec: u8,
    /// The windows of this app are not captured, because they cover the screen.
    privacy: bool,
}

pub struct Engine {
    request: StreamRequest,
    out: Sender<HostMsg>,
    gate: Arc<Gate>,
    kbps: AtomicU32,
    video_queue: DispatchRetained<DispatchQueue>,
    audio_queue: DispatchRetained<DispatchQueue>,
    state: Mutex<State>,
    /// Never lock `state` while this is locked: the encoder can wait for its callback.
    sent: Mutex<Sent>,
    audio: Mutex<Option<Audio>>,
}

#[derive(Default)]
struct State {
    /// What is captured now or starts now.
    target: Option<Target>,
    /// Changes with each start, so that callbacks of an old capture have no effect.
    generation: u32,
    capture: Option<Capture>,
    encoder: Option<video::Encoder>,
    /// Of `encoder`, one of `SCALES`.
    scale: u32,
    latest: Option<CFRetained<CVPixelBuffer>>,
    /// `latest` is not sent yet.
    waiting: bool,
    force_key: bool,
    polling: bool,
    /// How many times to encode `latest` again.
    refine: u8,
    refining: bool,
    /// An image arrived in the current refine time.
    moving: bool,
    last_time: u64,
    /// The viewer knows about the current error.
    reported: bool,
    /// Do not start again.
    stopped: bool,
}

// SAFETY: the mutex gives access to one thread at a time, and these objects have no thread affinity.
unsafe impl Send for State {}

#[derive(Default)]
struct Sent {
    config: Option<HostMsg>,
    /// A frame was lost, so the viewer cannot decode until the next keyframe.
    need_key: bool,
}

struct Audio {
    encoder: audio::Encoder,
    config_sent: bool,
}

struct Capture {
    stream: Retained<SCStream>,
    _output: Retained<Output>,
}

impl Drop for Capture {
    fn drop(&mut self) {
        // SAFETY: the stream is valid. An error only says that it stopped before.
        unsafe { self.stream.stopCaptureWithCompletionHandler(None) };
    }
}

impl Engine {
    pub fn new(request: &StreamRequest, out: Sender<HostMsg>, gate: Arc<Gate>) -> Arc<Engine> {
        Arc::new(Engine {
            request: request.clone(),
            out,
            gate,
            kbps: AtomicU32::new(request.max_kbps),
            video_queue: DispatchQueue::new("expose-desk.video", None),
            audio_queue: DispatchQueue::new("expose-desk.audio", None),
            state: Mutex::default(),
            sent: Mutex::default(),
            audio: Mutex::default(),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    pub fn start(self: &Arc<Self>) {
        self.after(Duration::ZERO, |engine| {
            if engine.request.audio {
                match audio::Encoder::new() {
                    Ok(encoder) => {
                        *engine.audio.lock().unwrap() = Some(Audio {
                            encoder,
                            config_sent: false,
                        })
                    }
                    Err(e) => engine.notice(NOTICE_ERROR, e),
                }
            }
            engine.watch();
        });
    }

    /// Releases the capture and the encoder on the queue, never in one of their own callbacks.
    pub fn stop(self: &Arc<Self>) {
        let engine = self.clone();
        self.video_queue.exec_async(move || {
            let mut state = engine.state();
            state.close();
            state.stopped = true;
        });
    }

    pub fn set_kbps(self: &Arc<Self>, kbps: u32) {
        self.kbps.store(kbps, Relaxed);
        self.after(Duration::ZERO, move |engine| {
            let mut state = engine.state();
            if let Some(encoder) = &state.encoder {
                encoder.set_kbps(kbps);
                engine.rescale(&mut state);
            }
        });
    }

    /// Changes the size of the video if the bitrate needs it. The capture continues.
    fn rescale(self: &Arc<Self>, state: &mut State) {
        let Some(target) = state.target else {
            return;
        };
        let scale = pick_scale(target, self.kbps.load(Relaxed), state.scale);
        if scale == state.scale {
            return;
        }
        // On an error, the old encoder still works.
        if let Ok(encoder) = self.encoder(target, scale) {
            // Its last frames must come before the new configuration.
            if let Some(old) = state.encoder.replace(encoder) {
                old.finish();
            }
            state.scale = scale;
            state.waiting = true;
            self.pump(state);
        }
    }

    /// Sends the newest image again.
    pub fn retry(self: &Arc<Self>, force_key: bool) {
        self.retry_after(Duration::ZERO, force_key);
    }

    fn retry_after(self: &Arc<Self>, delay: Duration, force_key: bool) {
        self.after(delay, move |engine| {
            let mut state = engine.state();
            state.waiting = true;
            state.force_key |= force_key;
            engine.pump(&mut state);
        });
    }

    fn after(self: &Arc<Self>, delay: Duration, work: impl FnOnce(&Arc<Self>) + Send + 'static) {
        let engine = Arc::downgrade(self);
        let when = DispatchTime::NOW.time(delay.as_nanos() as i64);
        let _ = self.video_queue.after(when, move || {
            if let Some(engine) = engine.upgrade() {
                work(&engine);
            }
        });
    }

    fn notice(&self, code: u8, text: String) {
        let _ = self.out.try_send(HostMsg::Notice { code, text });
    }

    // Capture

    /// Starts capture, and starts it again when the display changed or capture failed.
    fn watch(self: &Arc<Self>) {
        let mut state = self.state();
        if state.stopped {
            return;
        }
        let target = self.find_target();
        if target != state.target {
            state.close();
            state.target = target;
            if let Some(target) = target {
                self.open(state.generation, target);
            }
        }
        drop(state);
        self.after(DISPLAY_POLL, Self::watch);
    }

    /// The requested display, or the main display if it is not there.
    fn find_target(&self) -> Option<Target> {
        let main = CGMainDisplayID();
        let mut max = (self.request.max_w, self.request.max_h);
        if video::pick_codec(self.request.codecs, false) == CODEC_H264 {
            max = (max.0.min(video::H264_MAX.0), max.1.min(video::H264_MAX.1));
        }
        [self.request.display, main].into_iter().find_map(|id| {
            let display = if id == 0 { main } else { id };
            let (w, h) = fit(pixel_size(display)?, max);
            let codecs = self.request.codecs;
            let hdr = codecs & CODEC_HEVC_HDR != 0 && is_hdr(display);
            Some(Target {
                display,
                w,
                h,
                codec: video::pick_codec(codecs, hdr),
                privacy: privacy::is_on(),
            })
        })
    }

    fn open(self: &Arc<Self>, generation: u32, target: Target) {
        let engine = Arc::downgrade(self);
        let done = RcBlock::new(
            move |content: *mut SCShareableContent, error: *mut NSError| {
                let Some(engine) = engine.upgrade() else {
                    return;
                };
                // SAFETY: each pointer is null or valid during the callback.
                let result = match unsafe { content.as_ref() } {
                    Some(content) => engine.capture(content, generation, target),
                    None => Err(message(error)),
                };
                if let Err(text) = result {
                    engine.fail(generation, NOTICE_ERROR, text);
                }
            },
        );
        // SAFETY: the callback can run on any thread.
        unsafe { SCShareableContent::getShareableContentWithCompletionHandler(&done) };
    }

    fn capture(
        self: &Arc<Self>,
        content: &SCShareableContent,
        generation: u32,
        target: Target,
    ) -> Result<(), String> {
        let scale = pick_scale(target, self.kbps.load(Relaxed), SCALES[0]);
        let encoder = self.encoder(target, scale)?;
        let audio = self.audio.lock().unwrap().is_some();
        let output = Output::new(Arc::downgrade(self), generation);
        // SAFETY: all objects are valid, and the values have the types that the properties need.
        let stream = unsafe {
            let display = content
                .displays()
                .iter()
                .find(|d| d.displayID() == target.display)
                .ok_or("The display is not available")?;
            let own: Vec<_> = content
                .applications()
                .iter()
                .filter(|a| target.privacy && a.processID() == std::process::id() as i32)
                .collect();
            if target.privacy && own.is_empty() {
                return Err("macOS cannot hide the privacy screen from the viewer".into());
            }
            let filter = SCContentFilter::initWithDisplay_excludingApplications_exceptingWindows(
                SCContentFilter::alloc(),
                &display,
                &NSArray::from_retained_slice(&own),
                &NSArray::new(),
            );
            let config = SCStreamConfiguration::new();
            config.setWidth(target.w.into());
            config.setHeight(target.h.into());
            // `fit` changes the shape by less than two pixels. Fill the image, so that there is no border.
            config.setPreservesAspectRatio(false);
            // A little less than the frame time. With the exact time, small timing errors can drop
            // each second frame.
            config.setMinimumFrameInterval(CMTime::new(9, i32::from(self.fps()) * 10));
            config.setColorMatrix(kCVImageBufferYCbCrMatrix_ITU_R_709_2);
            if target.codec == CODEC_HEVC_HDR {
                // `is_hdr` checked the macOS version. "Canonical" and BT.2100 cut the highlights.
                config.setCaptureDynamicRange(SCCaptureDynamicRange::HDRLocalDisplay);
                config.setPixelFormat(kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange);
                config.setColorSpaceName(kCGColorSpaceDisplayP3_PQ);
            } else {
                config.setPixelFormat(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange);
                config.setColorSpaceName(kCGColorSpaceSRGB);
            }
            config.setShowsCursor(true);
            // One image waits in `latest`, and the encoder can hold others.
            config.setQueueDepth(5);
            config.setCapturesAudio(audio);
            config.setSampleRate(audio::RATE as isize);
            config.setChannelCount(audio::CHANNELS.into());
            config.setExcludesCurrentProcessAudio(true);
            let stream = SCStream::initWithFilter_configuration_delegate(
                SCStream::alloc(),
                &filter,
                &config,
                Some(ProtocolObject::from_ref(&*output)),
            );
            let mut outputs = vec![(SCStreamOutputType::Screen, &self.video_queue)];
            if audio {
                outputs.push((SCStreamOutputType::Audio, &self.audio_queue));
            }
            for (kind, queue) in outputs {
                stream
                    .addStreamOutput_type_sampleHandlerQueue_error(
                        ProtocolObject::from_ref(&*output),
                        kind,
                        Some(queue),
                    )
                    .map_err(|e| message(&*e))?;
            }
            stream
        };

        let mut state = self.state();
        if state.generation != generation {
            return Ok(());
        }
        state.encoder = Some(encoder);
        state.scale = scale;
        let engine = Arc::downgrade(self);
        let started = RcBlock::new(move |error: *mut NSError| {
            if let Some(engine) = engine.upgrade().filter(|_| !error.is_null()) {
                engine.fail(generation, NOTICE_ERROR, message(error));
            }
        });
        // SAFETY: the callback can run on any thread.
        unsafe { stream.startCaptureWithCompletionHandler(Some(&started)) };
        state.capture = Some(Capture {
            stream,
            _output: output,
        });
        Ok(())
    }

    /// Ends the capture. `watch` starts it again, except after a stop by the user of the Mac.
    fn fail(self: &Arc<Self>, generation: u32, code: u8, text: String) {
        self.after(Duration::ZERO, move |engine| {
            let mut state = engine.state();
            if state.generation != generation {
                return;
            }
            state.close();
            state.stopped = code == NOTICE_INFO;
            if !std::mem::replace(&mut state.reported, true) || state.stopped {
                engine.notice(code, text);
            }
        });
    }

    // Video

    fn fps(&self) -> u8 {
        self.request.fps.max(1)
    }

    fn encoder(self: &Arc<Self>, target: Target, scale: u32) -> Result<video::Encoder, String> {
        let fps = self.fps();
        let Target {
            display,
            w,
            h,
            codec,
            ..
        } = target;
        let [w, h] = [w, h].map(|v| scaled(v, scale));
        let engine = Arc::downgrade(self);
        let output = move |result| {
            let Some(engine) = engine.upgrade() else {
                return;
            };
            engine.deliver(result, |description| HostMsg::VideoConfig {
                codec,
                display,
                w,
                h,
                fps,
                description,
            });
        };
        video::Encoder::new(codec, w, h, fps, self.kbps.load(Relaxed), Arc::new(output))
    }

    fn image(self: &Arc<Self>, generation: u32, image: CFRetained<CVPixelBuffer>) {
        let mut state = self.state();
        if state.generation != generation {
            return;
        }
        state.reported = false;
        state.latest = Some(image);
        state.waiting = true;
        if self.blocked() {
            self.gate.skipped.fetch_add(1, Relaxed);
        }
        self.pump(&mut state);
        state.refine = REFINE_COUNT;
        state.moving = true;
        if !std::mem::replace(&mut state.refining, true) {
            self.after(REFINE_TIME, Self::refine);
        }
    }

    fn refine(self: &Arc<Self>) {
        let mut state = self.state();
        if !std::mem::take(&mut state.moving) {
            state.refine -= 1;
            state.waiting = true;
            self.pump(&mut state);
        }
        state.refining = state.refine > 0;
        if state.refining {
            self.after(REFINE_TIME, Self::refine);
        }
    }

    fn blocked(&self) -> bool {
        self.gate.closed.load(Relaxed) || self.out.capacity() == 0
    }

    /// Encodes the newest image if it waits and the gate is open. Looks again later if the gate is closed.
    fn pump(self: &Arc<Self>, state: &mut State) {
        let (Some(encoder), Some(image), true) = (&state.encoder, &state.latest, state.waiting)
        else {
            return;
        };
        if self.blocked() {
            if !std::mem::replace(&mut state.polling, true) {
                self.after(GATE_POLL, |engine| {
                    let mut state = engine.state();
                    state.polling = false;
                    engine.pump(&mut state);
                });
            }
            return;
        }
        // SAFETY: no conditions.
        let now = unsafe { micros(CMClock::host_time_clock().time()) };
        let time = now.max(state.last_time + 1);
        let result = encoder.encode(image, time, state.force_key);
        state.last_time = time;
        state.waiting = false;
        state.force_key = false;
        if let Err(text) = result {
            self.fail(state.generation, NOTICE_ERROR, text);
        }
    }

    /// Runs in the encoder callback, so it must not lock `state`.
    fn deliver(
        self: &Arc<Self>,
        result: Result<video::Encoded, bool>,
        config: impl FnOnce(Vec<u8>) -> HostMsg,
    ) {
        let frame = match result {
            Ok(frame) => frame,
            // The encoder is over its bit rate. Give it time.
            Err(force_key) => {
                return self.retry_after(Duration::from_secs(1) / u32::from(self.fps()), force_key)
            }
        };
        let mut sent = self.sent.lock().unwrap();
        if sent.need_key && !frame.key {
            return;
        }
        let send = |msg| !matches!(self.out.try_send(msg), Err(TrySendError::Full(_)));
        let mut ok = true;
        if let Some(config) = frame.description.map(config) {
            if sent.config.as_ref() != Some(&config) {
                ok = send(config.clone());
                sent.config = ok.then_some(config);
            }
        }
        ok = ok
            && send(HostMsg::VideoFrame {
                frame: NEXT_FRAME.fetch_add(1, Relaxed),
                time: frame.time,
                key: frame.key,
                data: frame.data,
            });
        sent.need_key = !ok;
        if !ok {
            self.retry(true);
        }
    }

    // Audio

    fn sound(&self, sample: &CMSampleBuffer) {
        let mut audio = self.audio.lock().unwrap();
        let Some(audio) = &mut *audio else {
            return;
        };
        if !audio.config_sent {
            let config = HostMsg::AudioConfig {
                codec: AUDIO_OPUS,
                rate: audio::RATE,
                channels: audio::CHANNELS,
                description: Vec::new(),
            };
            audio.config_sent = self.out.try_send(config).is_ok();
            if !audio.config_sent {
                return;
            }
        }
        // SAFETY: the sample is valid, and `list` has space for `frames` samples in each channel.
        // The copy fails if the format of the sample is not the one that `capture` asked for.
        unsafe {
            let frames = sample.num_samples() as usize;
            audio.encoder.push(
                frames,
                micros(sample.presentation_time_stamp()),
                |planes| {
                    let list = planes.as_list();
                    sample.copy_pcm_data_into_audio_buffer_list(0, frames as i32, list) == 0
                },
                |time, data| drop(self.out.try_send(HostMsg::AudioFrame { time, data })),
            );
        }
    }
}

impl State {
    fn close(&mut self) {
        self.generation += 1;
        self.target = None;
        self.capture = None;
        self.encoder = None;
        self.latest = None;
        self.waiting = false;
    }
}

struct Ivars {
    engine: Weak<Engine>,
    generation: u32,
}

define_class!(
    // SAFETY: NSObject has no rules for subclasses, and this class has no Drop.
    #[unsafe(super(NSObject))]
    #[ivars = Ivars]
    struct Output;

    unsafe impl NSObjectProtocol for Output {}

    unsafe impl SCStreamOutput for Output {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn did_output(
            &self,
            _stream: &SCStream,
            sample: &CMSampleBuffer,
            kind: SCStreamOutputType,
        ) {
            let Some(engine) = self.ivars().engine.upgrade() else {
                return;
            };
            if kind == SCStreamOutputType::Audio {
                engine.sound(sample);
            } else if let Some(image) = new_image(sample) {
                engine.image(self.ivars().generation, image);
            }
        }
    }

    unsafe impl SCStreamDelegate for Output {
        #[unsafe(method(stream:didStopWithError:))]
        fn did_stop(&self, _stream: &SCStream, error: &NSError) {
            let Some(engine) = self.ivars().engine.upgrade() else {
                return;
            };
            let (code, text) = if error.code() == SCStreamErrorCode::UserStopped.0 {
                (NOTICE_INFO, "Screen sharing was stopped on the Mac".into())
            } else {
                (NOTICE_ERROR, message(error))
            };
            engine.fail(self.ivars().generation, code, text);
        }
    }
);

impl Output {
    fn new(engine: Weak<Engine>, generation: u32) -> Retained<Output> {
        let this = Output::alloc().set_ivars(Ivars { engine, generation });
        // SAFETY: the init method of NSObject.
        unsafe { msg_send![super(this), init] }
    }
}

/// The image of a complete frame. Idle and blank frames have no new image.
fn new_image(sample: &CMSampleBuffer) -> Option<CFRetained<CVPixelBuffer>> {
    // SAFETY: ScreenCaptureKit attaches one dictionary with NSString keys, which are also CFStrings.
    unsafe {
        let attachments = sample.sample_attachments_array(false)?;
        let attachments = attachments.cast_unchecked::<CFDictionary<CFString, CFType>>();
        let key: *const SCStreamFrameInfo = SCStreamFrameInfoStatus;
        let status = attachments.get(0)?.get(&*key.cast::<CFString>())?;
        let status = status.downcast::<CFNumber>().ok()?.as_i64()?;
        (status == SCFrameStatus::Complete.0 as i64).then(|| sample.image_buffer())?
    }
}

fn message(error: *const NSError) -> String {
    // SAFETY: the pointer is null or valid during the callback that gives it.
    match unsafe { error.as_ref() } {
        Some(e) => e.localizedDescription().to_string(),
        None => "Screen capture failed".into(),
    }
}

fn micros(time: CMTime) -> u64 {
    // SAFETY: no conditions.
    (unsafe { time.seconds() } * 1e6) as u64
}

/// Even, as the size of the capture.
fn scaled(v: u16, scale: u32) -> u16 {
    ((u32::from(v) * scale / 200) as u16 * 2).max(2)
}

/// The largest of `SCALES` for this bitrate. A larger one than `now` needs a reserve, so that it does not change often.
fn pick_scale(target: Target, kbps: u32, now: u32) -> u32 {
    let pixels = u64::from(target.w) * u64::from(target.h);
    let fits = |scale: u32| {
        let reserve = if scale > now { 150 } else { 100 };
        let needed = pixels * u64::from(scale * scale) / 10_000 * reserve / 100;
        u64::from(kbps) * PIXELS_PER_KBPS >= needed
    };
    let found = SCALES.into_iter().find(|&scale| fits(scale));
    found.unwrap_or(SCALES[SCALES.len() - 1])
}

/// The largest even size with the same shape that is not larger than the display or `max`.
fn fit((w, h): (u16, u16), max: (u16, u16)) -> (u16, u16) {
    let scale = (f64::from(max.0) / f64::from(w))
        .min(f64::from(max.1) / f64::from(h))
        .min(1.0);
    let even = |v: u16| ((f64::from(v) * scale + 1e-6) as u16 / 2 * 2).max(2);
    (even(w), even(h))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::CODEC_HEVC;
    use std::time::Instant;
    use tokio::sync::mpsc::{channel, Receiver};

    #[test]
    fn fit_keeps_the_shape_and_even_sizes() {
        assert_eq!(fit((3840, 2160), (1920, 1080)), (1920, 1080));
        assert_eq!(fit((3024, 1964), (1920, 1080)), (1662, 1080));
        assert_eq!(fit((1280, 720), (3840, 2160)), (1280, 720));
        assert_eq!(fit((1511, 981), (4000, 4000)), (1510, 980));
        assert_eq!(fit((2160, 3840), (1920, 1080)), (606, 1080));
        assert_eq!(fit((5120, 2880), video::H264_MAX), (3840, 2160));
    }

    fn target(w: u16, h: u16) -> Target {
        Target {
            display: 1,
            w,
            h,
            codec: CODEC_HEVC,
            privacy: false,
        }
    }

    #[test]
    fn a_low_bitrate_gives_a_smaller_picture() {
        let uhd = target(3840, 2160);
        assert_eq!(pick_scale(uhd, 3000, 100), 100);
        assert_eq!(pick_scale(uhd, 2900, 100), 75);
        assert_eq!(pick_scale(uhd, 1600, 100), 50);
        assert_eq!(pick_scale(uhd, 300, 50), 50);
        // Up again only with a reserve.
        assert_eq!(pick_scale(uhd, 4400, 75), 75);
        assert_eq!(pick_scale(uhd, 4600, 75), 100);
        assert_eq!(pick_scale(target(1920, 1080), 800, 100), 100);
        assert_eq!((scaled(1662, 75), scaled(1080, 50)), (1246, 540));
    }

    #[test]
    fn the_size_changes_without_a_lost_frame() {
        let (engine, mut messages) = engine(32);
        show(&engine, 0);
        expect_config(&mut messages);
        expect_frame(&mut messages, true);
        show(&engine, 1);
        engine.set_kbps(40);
        expect_frame(&mut messages, false);
        let msg = next(&mut messages, 5000);
        assert!(
            matches!(msg, Some(HostMsg::VideoConfig { w: 320, h: 180, .. })),
            "{msg:?}"
        );
        expect_frame(&mut messages, true);
        show(&engine, 2);
        expect_frame(&mut messages, false);
        engine.set_kbps(4000);
        // Some frames can be from `refine`.
        while !matches!(
            next(&mut messages, 5000).expect("full size again"),
            HostMsg::VideoConfig { w: 640, .. }
        ) {}
        expect_frame(&mut messages, true);
    }

    /// An engine that gets images from the test and not from the screen.
    fn engine(size: usize) -> (Arc<Engine>, Receiver<HostMsg>) {
        let request = StreamRequest {
            display: 0,
            max_w: 640,
            max_h: 360,
            fps: 60,
            codecs: CODEC_HEVC,
            max_kbps: 4000,
            audio: false,
        };
        let (out, messages) = channel(size);
        let engine = Engine::new(&request, out, Arc::default());
        let target = target(640, 360);
        let encoder = engine.encoder(target, 100).unwrap();
        let mut state = engine.state();
        state.encoder = Some(encoder);
        state.scale = 100;
        state.target = Some(target);
        drop(state);
        (engine, messages)
    }

    fn show(engine: &Arc<Engine>, n: usize) {
        engine.image(0, video::tests::image(640, 360, n));
    }

    fn next(messages: &mut Receiver<HostMsg>, wait_ms: u64) -> Option<HostMsg> {
        let end = Instant::now() + Duration::from_millis(wait_ms);
        while Instant::now() < end {
            if let Ok(msg) = messages.try_recv() {
                return Some(msg);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        None
    }

    fn expect_config(messages: &mut Receiver<HostMsg>) {
        let msg = next(messages, 5000);
        assert!(
            matches!(msg, Some(HostMsg::VideoConfig { w: 640, h: 360, .. })),
            "{msg:?}"
        );
    }

    fn expect_frame(messages: &mut Receiver<HostMsg>, want_key: bool) {
        let msg = next(messages, 5000);
        assert!(
            matches!(msg, Some(HostMsg::VideoFrame { key, .. }) if key == want_key),
            "{msg:?}"
        );
    }

    fn expect_nothing(messages: &mut Receiver<HostMsg>) {
        assert_eq!(next(messages, 200), None);
    }

    /// The last image comes again some times, and then nothing.
    fn expect_refined(messages: &mut Receiver<HostMsg>) {
        for _ in 0..REFINE_COUNT {
            expect_frame(messages, false);
        }
        expect_nothing(messages);
    }

    #[test]
    fn sends_config_then_frames_and_a_keyframe_on_request() {
        let (engine, mut messages) = engine(8);
        show(&engine, 0);
        expect_config(&mut messages);
        expect_frame(&mut messages, true);
        show(&engine, 1);
        expect_frame(&mut messages, false);
        // The screen is static now.
        engine.retry(true);
        expect_frame(&mut messages, true);
        expect_refined(&mut messages);
    }

    #[test]
    fn sends_the_newest_image_when_the_gate_opens() {
        let (engine, mut messages) = engine(8);
        engine.gate.closed.store(true, Relaxed);
        for n in 0..3 {
            show(&engine, n);
        }
        expect_nothing(&mut messages);
        assert_eq!(engine.gate.skipped.load(Relaxed), 3);
        engine.gate.closed.store(false, Relaxed);
        expect_config(&mut messages);
        expect_frame(&mut messages, true);
        expect_refined(&mut messages);
    }

    #[test]
    fn a_lost_frame_gives_a_keyframe() {
        // There is space for the configuration, but not for the first frame.
        let (engine, mut messages) = engine(1);
        show(&engine, 0);
        std::thread::sleep(Duration::from_millis(200));
        expect_config(&mut messages);
        expect_frame(&mut messages, true);
        show(&engine, 1);
        expect_frame(&mut messages, false);
    }
}
