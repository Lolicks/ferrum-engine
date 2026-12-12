//! OS output-device backend via `cpal` (feature `device`).
//!
//! [`DeviceAudioBackend`] opens the default output device at its
//! native format/rate and streams mixed stereo frames to it through a
//! bounded internal queue (drop-oldest, counted). The mixer produces
//! frames at the caller's nominal rate; the device runs at its own
//! native rate — matching them (resampling) is the platform/game
//! layer's job, exactly like the other backends here. Games that need
//! rate conversion use `WavSinkBackend`/`RingBufferBackend` patterns
//! or resample before `play`.
//!
//! Construct with [`DeviceAudioBackend::new_default`]; construction
//! fails cleanly (no panic) on machines without an output device —
//! headless/CI builds should fall back to `NullAudioBackend`.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use crate::AudioBackend;

struct SharedQueue {
    /// Interleaved stereo f32 frames waiting for the device callback.
    frames: VecDeque<[f32; 2]>,
    capacity_frames: usize,
    dropped_frames: u64,
}

impl SharedQueue {
    fn push_stereo(&mut self, left: f32, right: f32) {
        if self.frames.len() >= self.capacity_frames {
            self.frames.pop_front();
            self.dropped_frames += 1;
        }
        self.frames.push_back([left, right]);
    }

    fn pop_stereo(&mut self) -> [f32; 2] {
        self.frames.pop_front().unwrap_or([0.0, 0.0])
    }
}

fn build_stream<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    queue: Arc<Mutex<SharedQueue>>,
) -> Result<cpal::Stream, String>
where
    T: cpal::Sample + cpal::SizedSample,
    f32: cpal::FromSample<f32>,
    T: cpal::FromSample<f32>,
{
    let channels = config.channels as usize;
    let stream = device
        .build_output_stream(
            config,
            move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
                let mut guard = queue.lock().unwrap();
                for frame in data.chunks_mut(channels.max(1)) {
                    let [left, right] = guard.pop_stereo();
                    for (idx, sample) in frame.iter_mut().enumerate() {
                        let value = match idx {
                            0 => left,
                            1 => right,
                            _ => 0.0,
                        };
                        *sample = T::from_sample(value);
                    }
                }
            },
            |err| eprintln!("ferrum audio device error: {err}"),
            None,
        )
        .map_err(|e| e.to_string())?;
    Ok(stream)
}

/// `cpal::Stream` is not `Send` on WASAPI (COM thread affinity in its
/// PhantomData), but this backend only ever creates, starts and drops
/// the stream on the owning thread; the audio callback itself touches
/// only the `Arc<Mutex<..>>` queue. That makes the wrapper sound to
/// move between threads the same way `AudioEngine` is moved in games.
struct SendStream(cpal::Stream);
// SAFETY: see above — all stream operations happen on the thread that
// constructed/drops the backend in the intended usage; the callback is
// internally synchronized through the shared queue.
unsafe impl Send for SendStream {}

/// Live OS-device backend. Holds the `cpal` stream (started on
/// construction); dropping it stops playback.
pub struct DeviceAudioBackend {
    #[allow(dead_code)]
    stream: SendStream,
    queue: Arc<Mutex<SharedQueue>>,
    device_rate: u32,
    device_channels: u16,
    device_name: String,
}

impl DeviceAudioBackend {
    /// Open the default output device at its native configuration and
    /// start streaming. `queue_capacity_frames` bounds latency/drop
    /// behaviour (oldest frames dropped + counted when full).
    pub fn new_default(queue_capacity_frames: usize) -> Result<Self, String> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| "no default output device".to_string())?;
        let device_name = device
            .name()
            .unwrap_or_else(|_| "unknown output device".to_string());
        let supported = device
            .default_output_config()
            .map_err(|e| format!("default output config: {e}"))?;
        let device_rate = supported.sample_rate().0;
        let device_channels = supported.channels();
        let sample_format = supported.sample_format();
        let config: cpal::StreamConfig = supported.into();
        let queue = Arc::new(Mutex::new(SharedQueue {
            frames: VecDeque::new(),
            capacity_frames: queue_capacity_frames.max(1),
            dropped_frames: 0,
        }));
        let stream = match sample_format {
            cpal::SampleFormat::F32 => {
                build_stream::<f32>(&device, &config, Arc::clone(&queue))?
            }
            cpal::SampleFormat::I16 => {
                build_stream::<i16>(&device, &config, Arc::clone(&queue))?
            }
            cpal::SampleFormat::U16 => {
                build_stream::<u16>(&device, &config, Arc::clone(&queue))?
            }
            other => {
                return Err(format!(
                    "unsupported device sample format {other:?} (f32/i16/u16 supported)"
                ))
            }
        };
        stream.play().map_err(|e| format!("starting stream: {e}"))?;
        Ok(Self {
            stream: SendStream(stream),
            queue,
            device_rate,
            device_channels,
            device_name,
        })
    }

    /// Names of all output devices the host can see (diagnostics /
    /// settings screens). Empty on device-less machines.
    pub fn list_output_devices() -> Vec<String> {
        let host = cpal::default_host();
        match host.output_devices() {
            Ok(devices) => devices
                .filter_map(|d| d.name().ok())
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    pub fn device_name(&self) -> &str {
        &self.device_name
    }

    /// Native device sample rate — the rate `play` frames should be
    /// produced at for glitch-free playback.
    pub fn device_sample_rate(&self) -> u32 {
        self.device_rate
    }

    pub fn device_channels(&self) -> u16 {
        self.device_channels
    }

    pub fn buffered_frames(&self) -> usize {
        self.queue.lock().unwrap().frames.len()
    }

    pub fn dropped_frames(&self) -> u64 {
        self.queue.lock().unwrap().dropped_frames
    }
}

impl AudioBackend for DeviceAudioBackend {
    fn play(&mut self, stereo_interleaved: &[f32]) {
        let mut guard = self.queue.lock().unwrap();
        for frame in stereo_interleaved.chunks_exact(2) {
            guard.push_stereo(frame[0], frame[1]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_backend_constructs_or_reports_no_device() {
        let devices = DeviceAudioBackend::list_output_devices();
        eprintln!("output devices visible to cpal: {devices:?}");
        match DeviceAudioBackend::new_default(4800) {
            Ok(mut backend) => {
                assert!(backend.device_sample_rate() > 0);
                assert!(backend.device_channels() >= 1);
                backend.play(&[0.0, 0.0, 0.25, -0.25]);
                eprintln!(
                    "device backend live: {} {}Hz x{}ch",
                    backend.device_name(),
                    backend.device_sample_rate(),
                    backend.device_channels()
                );
            }
            Err(reason) => {
                // Headless/VM/CI machines without sound hardware are
                // an expected, cleanly-reported outcome — not a failure
                // of the backend contract.
                eprintln!("no usable output device (expected headless): {reason}");
            }
        }
    }
}
