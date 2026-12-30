//! The Mac microphone for voice input (decision 0085): an `AudioQueue` input that asks Core Audio for 16 kHz s16le mono, which it converts to from whatever the device gives.
//!
//! Privacy: audio only goes to the sink (the upload to the Gateway); nothing is stored or logged. The log says only that a recording was pure silence,
//! which is what macOS delivers when microphone access is denied.

use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use block2::RcBlock;
use objc2::runtime::Bool;
use objc2::{class, msg_send};
use objc2_foundation::NSString;
use pinshuo_macos_logic::engine::{AudioSink, LogLevel, Microphone, Recording};

use super::log;

type AudioQueueRef = *mut c_void;

#[repr(C)]
struct StreamDescription {
    sample_rate: f64,
    format_id: u32,
    format_flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    bytes_per_frame: u32,
    channels: u32,
    bits_per_channel: u32,
    reserved: u32,
}

#[repr(C)]
struct Buffer {
    capacity: u32,
    data: *mut c_void,
    byte_size: u32,
    user_data: *mut c_void,
    packet_description_capacity: u32,
    packet_descriptions: *mut c_void,
    packet_description_count: u32,
}

type InputCallback = extern "C" fn(*mut c_void, AudioQueueRef, *mut Buffer, *const c_void, u32, *const c_void);

#[link(name = "AudioToolbox", kind = "framework")]
extern "C" {
    fn AudioQueueNewInput(
        format: *const StreamDescription,
        callback: InputCallback,
        user_data: *mut c_void,
        run_loop: *const c_void,
        run_loop_mode: *const c_void,
        flags: u32,
        queue: *mut AudioQueueRef,
    ) -> i32;
    fn AudioQueueAllocateBuffer(queue: AudioQueueRef, size: u32, buffer: *mut *mut Buffer) -> i32;
    fn AudioQueueEnqueueBuffer(queue: AudioQueueRef, buffer: *mut Buffer, count: u32, descriptions: *const c_void) -> i32;
    fn AudioQueueStart(queue: AudioQueueRef, start_time: *const c_void) -> i32;
    fn AudioQueueStop(queue: AudioQueueRef, immediate: u8) -> i32;
    fn AudioQueueDispose(queue: AudioQueueRef, immediate: u8) -> i32;
}

#[link(name = "AVFoundation", kind = "framework")]
extern "C" {
    static AVMediaTypeAudio: &'static NSString;
}

/// Whether macOS has not asked about the microphone yet; if so, asks now without waiting. Starting the queue instead would block the main thread until the
/// prompt is answered, and the click that answers it goes through this input method. An ad hoc signed build is asked again after every reinstall.
fn asking_for_permission() -> bool {
    // SAFETY: `+[AVCaptureDevice authorizationStatusForMediaType:]` returns an NSInteger; 0 is `AVAuthorizationStatusNotDetermined`.
    let status: isize = unsafe { msg_send![class!(AVCaptureDevice), authorizationStatusForMediaType: AVMediaTypeAudio] };
    if status != 0 {
        return false;
    }
    let answered = RcBlock::new(|_granted: Bool| {});
    // SAFETY: the completion handler takes a BOOL and is copied by AVFoundation, which calls it on a queue of its own.
    let _: () = unsafe { msg_send![class!(AVCaptureDevice), requestAccessForMediaType: AVMediaTypeAudio, completionHandler: &*answered] };
    true
}

const LINEAR_PCM: u32 = u32::from_be_bytes(*b"lpcm");
/// `kLinearPCMFormatFlagIsSignedInteger | kLinearPCMFormatFlagIsPacked`.
const SIGNED_PACKED: u32 = 4 | 8;
/// 40 ms per buffer.
const BUFFER_BYTES: u32 = 16_000 * 2 / 25;
const BUFFERS: usize = 4;

struct Shared {
    sink: Mutex<AudioSink>,
    heard: AtomicBool,
}

extern "C" fn on_input(user_data: *mut c_void, queue: AudioQueueRef, buffer: *mut Buffer, _: *const c_void, _: u32, _: *const c_void) {
    // SAFETY: `user_data` is the `Shared` the recording owns until the queue is disposed; `buffer` belongs to `queue` and holds `byte_size` bytes.
    unsafe {
        let shared = &*(user_data as *const Shared);
        let pcm = std::slice::from_raw_parts((*buffer).data as *const u8, (*buffer).byte_size as usize);
        if pcm.iter().any(|b| *b != 0) {
            shared.heard.store(true, Ordering::Relaxed);
        }
        if let Ok(mut sink) = shared.sink.lock() {
            sink(&pcm[..pcm.len() & !1]);
        }
        // Fails harmlessly once the queue is stopping.
        AudioQueueEnqueueBuffer(queue, buffer, 0, ptr::null());
    }
}

struct Running {
    queue: AudioQueueRef,
    shared: Box<Shared>,
}

impl Recording for Running {}

impl Drop for Running {
    fn drop(&mut self) {
        // SAFETY: a live queue; both calls are synchronous, so no callback runs after them and `shared` can be freed.
        unsafe {
            AudioQueueStop(self.queue, 1);
            AudioQueueDispose(self.queue, 1);
        }
        if !self.shared.heard.load(Ordering::Relaxed) {
            log(LogLevel::Warn, "microphone: only silence; check System Settings > Privacy & Security > Microphone");
        }
    }
}

pub struct CoreAudio;

impl Microphone for CoreAudio {
    fn start(&self, sink: AudioSink) -> Option<Box<dyn Recording>> {
        if asking_for_permission() {
            log(LogLevel::Info, "microphone: asked for permission; hold the voice key again after answering");
            return None;
        }
        let format = StreamDescription {
            sample_rate: 16_000.0,
            format_id: LINEAR_PCM,
            format_flags: SIGNED_PACKED,
            bytes_per_packet: 2,
            frames_per_packet: 1,
            bytes_per_frame: 2,
            channels: 1,
            bits_per_channel: 16,
            reserved: 0,
        };
        let shared = Box::new(Shared { sink: Mutex::new(sink), heard: AtomicBool::new(false) });
        let mut queue: AudioQueueRef = ptr::null_mut();
        // SAFETY: valid format and out pointer; `shared` lives as long as the queue (see Drop). A null run loop means the queue's own thread.
        let status = unsafe {
            AudioQueueNewInput(&format, on_input, &*shared as *const Shared as *mut c_void, ptr::null(), ptr::null(), 0, &mut queue)
        };
        if status != 0 {
            log(LogLevel::Warn, &format!("microphone: AudioQueueNewInput status {status}"));
            return None;
        }
        let running = Running { queue, shared };
        for _ in 0..BUFFERS {
            let mut buffer: *mut Buffer = ptr::null_mut();
            // SAFETY: a live queue and a valid out pointer; the buffer is freed with the queue.
            let status = unsafe {
                match AudioQueueAllocateBuffer(queue, BUFFER_BYTES, &mut buffer) {
                    0 => AudioQueueEnqueueBuffer(queue, buffer, 0, ptr::null()),
                    error => error,
                }
            };
            if status != 0 {
                log(LogLevel::Warn, &format!("microphone: buffer status {status}"));
                return None;
            }
        }
        // SAFETY: a live queue.
        let status = unsafe { AudioQueueStart(queue, ptr::null()) };
        if status != 0 {
            log(LogLevel::Warn, &format!("microphone: AudioQueueStart status {status}"));
            return None;
        }
        Some(Box::new(running))
    }
}
