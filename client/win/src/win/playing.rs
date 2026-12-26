//! What the computer plays, through WASAPI's loopback of the default output: every program's sound mixed, before the
//! speakers, Windows converting it to 16 kHz mono 16-bit samples. It needs no permission. Loopback hands over nothing
//! while nothing plays; the time each packet was recorded at puts the silence back and forwards real QPC timestamps
//! for strict dual-stream alignment.

use crate::duplex::{Whole, RATE};
use crate::wire::{unable, Error};
use std::time::{Duration, Instant};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};

const LOOK: Duration = Duration::from_millis(10);           // how often packets are asked for
const DEFAULT: Duration = Duration::from_secs(1);           // how often the default output is looked up

fn failed<T>(what: &str, e: windows::core::Error) -> Result<T, Error> {
    unable(format!("what the computer plays: {what}: {e}"))
}

use super::mic::{AudioApartment, endpoint_id, friendly_name, now};

/// The output programs play media to (`eMultimedia`, falling back to `eConsole`), its wide id, and string id.
unsafe fn output(devices: &IMMDeviceEnumerator) -> Result<(IMMDevice, Vec<u16>, String, ERole), Error> {
    match devices.GetDefaultAudioEndpoint(eRender, eMultimedia) {
        Ok(device) => {
            let (wide, text) = endpoint_id(&device)?;
            Ok((device, wide, text, eMultimedia))
        }
        Err(_) => {
            let device = devices
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .or_else(|e| failed("no output is set up", e))?;
            let (wide, text) = endpoint_id(&device)?;
            Ok((device, wide, text, eConsole))
        }
    }
}

/// The samples as they are played until `take` answers false; ends too once another output has become the default.
pub fn stream(take: &mut dyn FnMut(&[u8]) -> bool) -> Result<(), Error> {
    stream_timed(&mut |_, piece| take(piece))
}

/// Loopback render stream forwarding real QPC start timestamps (seconds of sample 0) per chunk.
pub fn stream_timed(take: &mut dyn FnMut(Option<f64>, &[u8]) -> bool) -> Result<(), Error> {
    unsafe {
        let _com = AudioApartment::enter();
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .or_else(|e| failed("no device list", e))?;
        let (device, name, id_str, role) = output(&devices)?;
        let label = friendly_name("Render", &id_str);
        if role == eMultimedia {
            if let Ok(console_dev) = devices.GetDefaultAudioEndpoint(eRender, eConsole) {
                if let Ok((_, console_id)) = endpoint_id(&console_dev) {
                    if console_id != id_str {
                        eprintln!(
                            "[skyvox-audio] render endpoint mismatch: eMultimedia={label} vs eConsole={}; following eMultimedia",
                            friendly_name("Render", &console_id)
                        );
                    }
                }
            }
        }
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None).or_else(|e| {
            eprintln!("[skyvox-audio] loopback activate failed ({label}): {e}");
            failed("cannot open it", e)
        })?;
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 1,
            nSamplesPerSec: RATE as u32,
            nAvgBytesPerSec: (RATE * 2) as u32,
            nBlockAlign: 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK
                    | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                    | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                10_000_000,
                0,
                &format,
                None,
            )
            .or_else(|e| {
                eprintln!("[skyvox-audio] loopback initialize failed ({label}): {e}");
                failed("16 kHz is refused", e)
            })?;
        let capture: IAudioCaptureClient = client.GetService().or_else(|e| {
            eprintln!("[skyvox-audio] loopback capture service failed ({label}): {e}");
            failed("no capture", e)
        })?;
        client.Start().or_else(|e| {
            eprintln!("[skyvox-audio] loopback start failed ({label}): {e}");
            failed("cannot start", e)
        })?;
        eprintln!("[skyvox-audio] playing loopback bound: {label} ({id_str})");

        let mut whole = Whole::default();
        let mut looked = Instant::now();
        let mut warned_ts_err = false;
        let mut held = Vec::with_capacity(RATE / 10);
        loop {
            std::thread::sleep(LOOK);
            held.clear();
            let mut tail_qpc: Option<f64> = None;
            loop {
                let n = capture.GetNextPacketSize().or_else(|e| {
                    eprintln!("[skyvox-audio] loopback lost ({label}): {e}");
                    failed("lost", e)
                })?;
                if n == 0 {
                    break;
                }
                let mut data = std::ptr::null_mut();
                let (mut frames, mut flags, mut qpc_100ns) = (0u32, 0u32, 0u64);
                capture
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut qpc_100ns))
                    .or_else(|e| {
                        eprintln!("[skyvox-audio] loopback GetBuffer failed ({label}): {e}");
                        failed("lost", e)
                    })?;
                let bytes = frames as usize * 2;
                let dur = frames as f64 / RATE as f64;
                let unsure = (flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 != 0) || qpc_100ns == 0;
                let at = if unsure {
                    if !warned_ts_err {
                        warned_ts_err = true;
                        eprintln!("[skyvox-audio] loopback QPC timestamp error flag set ({label}); falling back to QueryPerformanceCounter");
                    }
                    (now() - dur).max(0.0)
                } else {
                    qpc_100ns as f64 / 1e7
                };
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    whole.append_silent(at, bytes, &mut held);
                } else {
                    let pcm = std::slice::from_raw_parts(data, bytes);
                    whole.append_timed(at, pcm, &mut held);
                }
                tail_qpc = Some(at + dur);
                let _ = capture.ReleaseBuffer(frames);
            }
            let chunk = if !held.is_empty() {
                tail_qpc.map(|tail| tail - (held.len() / 2) as f64 / RATE as f64)
            } else {
                whole.append_silence_until(now(), &mut held)
            };
            let moved = looked.elapsed() >= DEFAULT && {
                looked = Instant::now();
                match output(&devices) {
                    Ok((_, other, other_id, _)) if other != name => {
                        eprintln!(
                            "[skyvox-audio] default render output changed: {label} -> {}",
                            friendly_name("Render", &other_id)
                        );
                        true
                    }
                    Ok(_) => false,
                    Err(_) => {
                        eprintln!("[skyvox-audio] default render output disappeared ({label})");
                        true
                    }
                }
            };
            let keep = held.is_empty() || take(chunk, &held);
            if moved || !keep {
                let _ = client.Stop();
                return Ok(());
            }
        }
    }
}
