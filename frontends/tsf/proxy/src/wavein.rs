//! The default microphone through waveIn: 16 kHz, 16-bit, mono (the system mixer converts from what the device records).

use std::sync::atomic::{AtomicBool, Ordering};

use pinshuo_frontend_core::voice::{AudioSink, Recording};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

use crate::audio::Worker;
use crate::log;

const BUFFERS: usize = 8;
/// 40 ms each.
const BUFFER_BYTES: usize = 1280;

struct Device {
    handle: HWAVEIN,
    event: HANDLE,
}
// SAFETY: a waveIn handle and an event may be used from any one thread; the device is moved into the capture thread and used only there.
unsafe impl Send for Device {}

fn open() -> Option<Device> {
    let format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: 1,
        nSamplesPerSec: 16_000,
        nAvgBytesPerSec: 32_000,
        nBlockAlign: 2,
        wBitsPerSample: 16,
        cbSize: 0,
    };
    unsafe {
        let event = CreateEventW(None, false, false, PCWSTR::null()).ok()?;
        let mut handle = HWAVEIN::default();
        let opened = waveInOpen(Some(&mut handle), WAVE_MAPPER, &format, Some(event.0 as usize), None, CALLBACK_EVENT);
        if opened != 0 {
            log::warn(&format!("microphone: waveInOpen failed with {opened}"));
            let _ = CloseHandle(event);
            return None;
        }
        Some(Device { handle, event })
    }
}

fn capture(device: Device, mut sink: AudioSink, stop: &AtomicBool) {
    let header_size = std::mem::size_of::<WAVEHDR>() as u32;
    let mut data = vec![[0u8; BUFFER_BYTES]; BUFFERS];
    // The driver keeps pointers to the headers and buffers until they are unprepared below; neither vector is resized.
    let mut headers: Vec<WAVEHDR> = data
        .iter_mut()
        .map(|buffer| WAVEHDR { lpData: windows::core::PSTR(buffer.as_mut_ptr()), dwBufferLength: BUFFER_BYTES as u32, ..Default::default() })
        .collect();
    unsafe {
        for header in headers.iter_mut() {
            waveInPrepareHeader(device.handle, header, header_size);
            waveInAddBuffer(device.handle, header, header_size);
        }
        waveInStart(device.handle);
        // Buffers complete in the order they were queued.
        let mut next = 0;
        let mut drain = |headers: &mut Vec<WAVEHDR>, requeue: bool, next: &mut usize| {
            for _ in 0..BUFFERS {
                let header = &mut headers[*next];
                if header.dwFlags & WHDR_DONE == 0 {
                    return;
                }
                let n = (header.dwBytesRecorded as usize).min(BUFFER_BYTES);
                if n > 0 {
                    sink(std::slice::from_raw_parts(header.lpData.0, n));
                }
                if requeue {
                    header.dwFlags &= !WHDR_DONE;
                    waveInAddBuffer(device.handle, header, header_size);
                }
                *next = (*next + 1) % BUFFERS;
            }
        };
        while !stop.load(Ordering::SeqCst) {
            WaitForSingleObject(device.event, 100);
            drain(&mut headers, true, &mut next);
        }
        // Reset returns every queued buffer with what it holds, so the last words are not cut off.
        waveInStop(device.handle);
        waveInReset(device.handle);
        drain(&mut headers, false, &mut next);
        for header in headers.iter_mut() {
            waveInUnprepareHeader(device.handle, header, header_size);
        }
        waveInClose(device.handle);
        let _ = CloseHandle(device.event);
    }
}

pub fn start(sink: AudioSink) -> Option<Box<dyn Recording>> {
    let device = open()?;
    let worker = Worker::spawn("pinshuo-microphone", move |stop| {
        let device = device;
        capture(device, sink, stop)
    })?;
    Some(Box::new(worker))
}
