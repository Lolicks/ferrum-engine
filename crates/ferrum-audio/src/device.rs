//! OS output-device backend via `cpal` (feature `device`).
//!
//! [`DeviceAudioBackend`] opens the default output device at its
//! native format/rate and streams mixed stereo frames to it through a
//! bounded lock-free SPSC ring (the real-time callback never locks;
//! when full, new frames are dropped and counted). The mixer produces
//! frames at the caller's nominal rate; the device runs at its own
//! native rate — matching them (resampling) is the platform/game
//! layer's job, exactly like the other backends here. Games that need
//! rate conversion use `WavSinkBackend`/`RingBufferBackend` patterns
//! or resample before `play`.
//!
//! Construct with [`DeviceAudioBackend::new_default`]; construction
//! fails cleanly (no panic) on machines without an output device —
//! headless/CI builds should fall back to `NullAudioBackend`.

use std::cell::UnsafeCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use crate::AudioBackend;

/// Lock-free single-producer/single-consumer ring of stereo frames.
///
/// Producer is `AudioBackend::play` (exclusive `&mut` at the API
/// level, so at most one thread pushes); consumer is the cpal output
/// callback (one thread, must never block). Monotonic head/tail
/// counters address slots by `counter & mask` (capacity is a power of
/// two); when the ring is full the *newest* frame is dropped and
/// counted — overwriting an unconsumed slot would break the SPSC
/// invariant and is never done.
struct StereoRing {
    slots: Box<[UnsafeCell<[f32; 2]>]>,
    mask: usize,
    head: AtomicUsize,
    tail: AtomicUsize,
    dropped: AtomicU64,
}

// SAFETY: SPSC protocol above. The producer writes slot `head & mask`
// only while `head - tail < capacity` (that slot is free: its last
// consumer read is ordered before it by the Acquire load of `tail`),
// then publishes with a Release store to `head`. The consumer reads
// slot `tail & mask` only while `tail < head` (Acquire load of `head`
// makes the producer's slot write visible), then releases the slot
// with a Release store to `tail`. No thread touches a slot outside
// its ownership window; counters wrap safely because the in-flight
// difference is bounded by capacity.
unsafe impl Send for StereoRing {}
// SAFETY: same protocol — shared `&StereoRing` is exactly the SPSC
// sharing pattern (one producer thread via `&mut` play, one callback
// consumer thread); all shared state is atomic or slot-guarded above.
unsafe impl Sync for StereoRing {}

impl StereoRing {
    fn new(capacity_frames: usize) -> Self {
        let capacity = capacity_frames.max(1).next_power_of_two();
        let slots = (0..capacity)
            .map(|_| UnsafeCell::new([0.0, 0.0]))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            mask: capacity - 1,
            slots,
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            dropped: AtomicU64::new(0),
        }
    }

    fn push(&self, frame: [f32; 2]) {
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        if head.wrapping_sub(tail) >= self.slots.len() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        // SAFETY: slot is free per the protocol above.
        unsafe {
            *self.slots[head & self.mask].get() = frame;
        }
        self.head.store(head.wrapping_add(1), Ordering::Release);
    }

    fn pop(&self) -> [f32; 2] {
        let tail = self.tail.load(Ordering::Relaxed);
        let head = self.head.load(Ordering::Acquire);
        if tail == head {
            return [0.0, 0.0];
        }
        // SAFETY: slot holds a published frame per the protocol above.
        let frame = unsafe { *self.slots[tail & self.mask].get() };
        self.tail.store(tail.wrapping_add(1), Ordering::Release);
        frame
    }

    fn len(&self) -> usize {
        let head = self.head.load(Ordering::Acquire);
        let tail = self.tail.load(Ordering::Acquire);
        head.wrapping_sub(tail)
    }

    fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

fn build_stream<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    queue: Arc<StereoRing>,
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
                // Real-time callback: lock-free pop only, never blocks.
                for frame in data.chunks_mut(channels.max(1)) {
                    let [left, right] = queue.pop();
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
/// PhantomData). Contract of this wrapper: the stream is created,
/// started (`play`) and dropped on the thread that owns the backend;
/// the audio callback thread only ever touches the lock-free
/// [`StereoRing`] (via the cloned `Arc` inside cpal), never the stream
/// object itself. Moving the backend between threads to *drive* it
/// (push frames via `&mut play`) is therefore no different from moving
/// any other engine object; dropping it on a different thread than
/// the creating one is outside the contract.
struct SendStream(cpal::Stream);
// SAFETY: per the contract above — stream operations stay on the
// owning thread; cross-thread state is only the SPSC ring and the
// callback's own captured config values.
unsafe impl Send for SendStream {}

/// Live OS-device backend. Holds the `cpal` stream (started on
/// construction); dropping it stops playback.
pub struct DeviceAudioBackend {
    #[allow(dead_code)]
    stream: SendStream,
    queue: Arc<StereoRing>,
    device_rate: u32,
    device_channels: u16,
    device_name: String,
}

impl DeviceAudioBackend {
    /// Open the default output device at its native configuration and
    /// start streaming. `queue_capacity_frames` bounds latency/drop
    /// behaviour (rounded up to a power of two; newest frames dropped
    /// + counted when full).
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
        let queue = Arc::new(StereoRing::new(queue_capacity_frames));
        let stream = match sample_format {
            cpal::SampleFormat::F32 => build_stream::<f32>(&device, &config, Arc::clone(&queue))?,
            cpal::SampleFormat::I16 => build_stream::<i16>(&device, &config, Arc::clone(&queue))?,
            cpal::SampleFormat::U16 => build_stream::<u16>(&device, &config, Arc::clone(&queue))?,
            other => {
                return Err(format!(
                    "unsupported device sample format {other:?} (f32/i16/u16 supported)"
                ));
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
            Ok(devices) => devices.filter_map(|d| d.name().ok()).collect(),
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
        self.queue.len()
    }

    pub fn dropped_frames(&self) -> u64 {
        self.queue.dropped()
    }
}

impl AudioBackend for DeviceAudioBackend {
    fn play(&mut self, stereo_interleaved: &[f32]) {
        for frame in stereo_interleaved.chunks_exact(2) {
            self.queue.push([frame[0], frame[1]]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stereo_ring_preserves_order_and_drops_newest_when_full() {
        let ring = StereoRing::new(4);
        for i in 0..4 {
            ring.push([i as f32, -(i as f32)]);
        }
        assert_eq!(ring.len(), 4);
        ring.push([99.0, 99.0]); // full: newest dropped, counted
        assert_eq!(ring.dropped(), 1);
        assert_eq!(ring.len(), 4);
        for i in 0..4 {
            assert_eq!(ring.pop(), [i as f32, -(i as f32)]);
        }
        assert_eq!(ring.pop(), [0.0, 0.0], "empty ring pops silence");
        assert_eq!(ring.len(), 0);
        // Slot wrap-around over several cycles keeps values intact.
        for cycle in 0..3 {
            for i in 0..4 {
                ring.push([(cycle * 10 + i) as f32, 0.5]);
            }
            for i in 0..4 {
                assert_eq!(ring.pop(), [(cycle * 10 + i) as f32, 0.5]);
            }
        }
        assert_eq!(ring.dropped(), 1);
    }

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
