//! Audio engine (Level 1, Phase 5): clips, a software mixer and a backend
//! trait. Device playback itself is delegated to an [`AudioBackend`]
//! implementation supplied by the platform layer ([`NullAudioBackend`] is
//! the headless/CI backend included here); the mixer is fully functional
//! and testable without audio hardware: sources are downmixed to a stereo
//! buffer with volume/pitch/group gains and distance attenuation.
//!
//! Backends shipped here: [`NullAudioBackend`] (tests/CI),
//! [`WavSinkBackend`] (offline mixdown to a PCM16 WAV file),
//! [`RingBufferBackend`] (bounded queue a real device thread drains) and,
//! behind the opt-in `device` feature, `device::DeviceAudioBackend`
//! streaming to the real OS output device via `cpal` (WASAPI on
//! Windows). Device hotplug events remain a platform-layer concern
//! behind the same [`AudioBackend`] trait.

use std::collections::{HashMap, VecDeque};

use ferrum_core::math::Vec3;

/// Decoded audio clip as mono-compatible float samples (interleaved).
#[derive(Debug, Clone, PartialEq)]
pub struct AudioClip {
    pub sample_rate: u32,
    pub channels: u16,
    pub samples: Vec<f32>,
}

impl AudioClip {
    pub fn from_pcm16(samples: &[i16], channels: u16, sample_rate: u32) -> Self {
        Self {
            sample_rate,
            channels,
            samples: samples.iter().map(|&s| s as f32 / 32768.0).collect(),
        }
    }

    pub fn from_assets(clip: &ferrum_assets::AudioClipData) -> Self {
        Self::from_pcm16(&clip.samples, clip.channels, clip.sample_rate)
    }

    /// Concatenate clips with identical sample rate/channels (the
    /// building block for streaming decode: feed chunks as they
    /// arrive from `ferrum-assets` streaming loads). Returns None on
    /// empty input or format mismatch — never silently resamples.
    pub fn concat(clips: &[AudioClip]) -> Option<Self> {
        let first = clips.first()?;
        if clips
            .iter()
            .any(|c| c.sample_rate != first.sample_rate || c.channels != first.channels)
        {
            return None;
        }
        let mut samples = Vec::with_capacity(clips.iter().map(|c| c.samples.len()).sum());
        for clip in clips {
            samples.extend_from_slice(&clip.samples);
        }
        Some(Self {
            sample_rate: first.sample_rate,
            channels: first.channels,
            samples,
        })
    }

    /// Number of sample frames (per channel).
    pub fn frames(&self) -> usize {
        if self.channels == 0 {
            0
        } else {
            self.samples.len() / self.channels as usize
        }
    }

    pub fn duration_secs(&self) -> f64 {
        if self.sample_rate == 0 {
            0.0
        } else {
            self.frames() as f64 / self.sample_rate as f64
        }
    }

    fn frame_mono(&self, frame: usize) -> f32 {
        let ch = self.channels.max(1) as usize;
        let start = frame * ch;
        let mut sum = 0.0f32;
        for c in 0..ch {
            sum += self.samples.get(start + c).copied().unwrap_or(0.0);
        }
        sum / ch as f32
    }
}

/// Mixer group identifier (e.g. music/SFX/UI buses).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GroupId(pub u32);

/// One playing (or paused) sound source inside the mixer.
#[derive(Debug, Clone)]
pub struct AudioSource {
    clip: AudioClip,
    /// Fractional read cursor in frames.
    cursor: f32,
    pub volume: f32,
    pub pitch: f32,
    pub looping: bool,
    pub playing: bool,
    /// World position for distance attenuation (None = non-spatial).
    pub position: Option<Vec3>,
    pub group: GroupId,
    /// Streaming queue: clips queued here play back-to-back after the
    /// current clip ends (games enqueue chunks as streaming loads land).
    queue: VecDeque<AudioClip>,
}

impl AudioSource {
    pub fn new(clip: AudioClip) -> Self {
        Self {
            clip,
            cursor: 0.0,
            volume: 1.0,
            pitch: 1.0,
            looping: false,
            playing: true,
            position: None,
            group: GroupId(0),
            queue: VecDeque::new(),
        }
    }

    /// Enqueue a clip to play after the current one (and any already
    /// queued), gapless at the source's own sample position. Queued
    /// clips should share sample rate with the source clip; mixing
    /// rates plays them back-to-back at frame granularity (no resample).
    pub fn queue_next(&mut self, clip: AudioClip) {
        self.queue.push_back(clip);
    }

    pub fn queued_count(&self) -> usize {
        self.queue.len()
    }

    pub fn clip(&self) -> &AudioClip {
        &self.clip
    }

    pub fn set_volume(&mut self, volume: f32) {
        self.volume = volume.max(0.0);
    }

    pub fn set_pitch(&mut self, pitch: f32) {
        self.pitch = pitch.max(0.01);
    }

    pub fn play(&mut self) {
        self.playing = true;
    }

    pub fn pause(&mut self) {
        self.playing = false;
    }

    pub fn stop(&mut self) {
        self.playing = false;
        self.cursor = 0.0;
    }

    pub fn is_at_end(&self) -> bool {
        self.cursor >= self.clip.frames() as f32
    }

    fn sample_at_cursor(&mut self) -> f32 {
        // Streaming queue: roll into the next queued clip seamlessly
        // (empty queued clips are skipped).
        while self.cursor >= self.clip.frames() as f32 {
            match self.queue.pop_front() {
                Some(next) => {
                    self.clip = next;
                    self.cursor = 0.0;
                    if self.clip.frames() > 0 {
                        break;
                    }
                }
                None => break,
            }
        }
        let frames = self.clip.frames();
        if frames == 0 {
            return 0.0;
        }
        if self.cursor >= frames as f32 {
            if self.looping {
                self.cursor %= frames as f32;
            } else {
                self.playing = false;
                return 0.0;
            }
        }
        let i = self.cursor.floor() as usize;
        let frac = self.cursor - i as f32;
        let a = self.clip.frame_mono(i);
        let b = if i + 1 < frames {
            self.clip.frame_mono(i + 1)
        } else if self.looping {
            self.clip.frame_mono(0)
        } else {
            a
        };
        a + (b - a) * frac
    }
}

/// Listener pose (position-only in this MVP; orientation/HRTF is Phase 10+).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AudioListener {
    pub position: Vec3,
}

impl Default for AudioListener {
    fn default() -> Self {
        Self {
            position: Vec3::ZERO,
        }
    }
}

impl AudioListener {
    pub fn new(position: Vec3) -> Self {
        Self { position }
    }
}

/// Software stereo mixer.
#[derive(Debug, Default)]
pub struct Mixer {
    sources: Vec<AudioSource>,
    master_volume: f32,
    group_gains: HashMap<GroupId, f32>,
}

impl Mixer {
    pub fn new() -> Self {
        Self {
            sources: Vec::new(),
            master_volume: 1.0,
            group_gains: HashMap::new(),
        }
    }

    pub fn add_source(&mut self, source: AudioSource) -> usize {
        self.sources.push(source);
        self.sources.len() - 1
    }

    pub fn source(&self, idx: usize) -> Option<&AudioSource> {
        self.sources.get(idx)
    }

    pub fn source_mut(&mut self, idx: usize) -> Option<&mut AudioSource> {
        self.sources.get_mut(idx)
    }

    pub fn set_master_volume(&mut self, volume: f32) {
        self.master_volume = volume.max(0.0);
    }

    pub fn master_volume(&self) -> f32 {
        self.master_volume
    }

    pub fn set_group_volume(&mut self, group: GroupId, volume: f32) {
        self.group_gains.insert(group, volume.max(0.0));
    }

    fn group_gain(&self, group: GroupId) -> f32 {
        self.group_gains.get(&group).copied().unwrap_or(1.0)
    }

    /// Mix `out.len()/2` stereo frames into `out` (interleaved L/R),
    /// advancing every playing source by pitch per output frame.
    /// Output is overwritten, not accumulated into.
    pub fn mix(&mut self, out: &mut [f32], listener: &AudioListener) {
        debug_assert!(out.len() % 2 == 0, "stereo output must be even-length");
        for sample in out.iter_mut() {
            *sample = 0.0;
        }
        let out_frames = out.len() / 2;
        // Гейны групп снимаем заранее: цикл ниже мутабельно заимствует sources.
        let gains: Vec<f32> = self
            .sources
            .iter()
            .map(|s| self.group_gain(s.group))
            .collect();
        for frame in 0..out_frames {
            let mut acc = 0.0f32;
            for (src_idx, src) in self.sources.iter_mut().enumerate() {
                if !src.playing {
                    continue;
                }
                let sample = src.sample_at_cursor();
                src.cursor += src.pitch;
                if src.cursor >= src.clip.frames() as f32 && !src.looping && src.queue.is_empty() {
                    src.playing = false;
                }
                let attenuation = match src.position {
                    Some(pos) => {
                        let dist = (pos - listener.position).length();
                        1.0 / (1.0 + dist)
                    }
                    None => 1.0,
                };
                acc += sample * src.volume * attenuation * gains[src_idx];
            }
            let mixed = (acc * self.master_volume).clamp(-1.0, 1.0);
            out[frame * 2] = mixed;
            out[frame * 2 + 1] = mixed;
        }
    }
}

/// Device backend trait: receives mixed stereo frames per update.
pub trait AudioBackend: Send {
    fn play(&mut self, stereo_interleaved: &[f32]);
}

/// Headless backend for tests/CI: remembers the last mixed buffer.
#[derive(Debug, Default)]
pub struct NullAudioBackend {
    last: Vec<f32>,
    play_calls: u64,
}

impl NullAudioBackend {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn last_buffer(&self) -> &[f32] {
        &self.last
    }

    pub fn play_calls(&self) -> u64 {
        self.play_calls
    }
}

impl AudioBackend for NullAudioBackend {
    fn play(&mut self, stereo_interleaved: &[f32]) {
        self.last.clear();
        self.last.extend_from_slice(stereo_interleaved);
        self.play_calls += 1;
    }
}

/// Offline mixdown backend: accumulates every mixed buffer and writes
/// it as a standard PCM16 stereo WAV (parseable by
/// `ferrum-assets::parse_wav`). Useful for CI mix verification,
/// offline rendering of cutscenes, and "record what the game hears".
#[derive(Debug)]
pub struct WavSinkBackend {
    sample_rate: u32,
    samples: Vec<f32>,
}

impl WavSinkBackend {
    pub fn new(sample_rate: u32) -> Self {
        Self {
            sample_rate,
            samples: Vec::new(),
        }
    }

    /// Stereo frames accumulated so far.
    pub fn frames(&self) -> usize {
        self.samples.len() / 2
    }

    pub fn samples(&self) -> &[f32] {
        &self.samples
    }

    fn to_wav_bytes(&self) -> Vec<u8> {
        let data_bytes = (self.samples.len() * 2) as u32;
        let mut out = Vec::with_capacity(44 + data_bytes as usize);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes()); // PCM
        out.extend_from_slice(&2u16.to_le_bytes()); // stereo
        out.extend_from_slice(&self.sample_rate.to_le_bytes());
        out.extend_from_slice(&(self.sample_rate * 4).to_le_bytes());
        out.extend_from_slice(&4u16.to_le_bytes()); // block align
        out.extend_from_slice(&16u16.to_le_bytes()); // bits
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_bytes.to_le_bytes());
        for s in &self.samples {
            let v = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
            out.extend_from_slice(&v.to_le_bytes());
        }
        out
    }

    /// Write the accumulated mixdown to `path`; returns frames written.
    pub fn write_wav_file(&self, path: &std::path::Path) -> std::io::Result<usize> {
        std::fs::write(path, self.to_wav_bytes())?;
        Ok(self.frames())
    }
}

impl AudioBackend for WavSinkBackend {
    fn play(&mut self, stereo_interleaved: &[f32]) {
        self.samples.extend_from_slice(stereo_interleaved);
    }
}

/// Bounded device-style ring buffer: [`AudioBackend::play`] appends,
/// a device thread drains with [`RingBufferBackend::take`]. When the
/// producer overruns, oldest frames are dropped (counted in
/// `dropped_frames`) — the standard low-latency-headroom policy; a
/// blocking/drop-newest policy belongs to the platform backend.
#[derive(Debug)]
pub struct RingBufferBackend {
    buffer: VecDeque<f32>,
    capacity_frames: usize,
    dropped_frames: u64,
}

impl RingBufferBackend {
    pub fn new(capacity_frames: usize) -> Self {
        Self {
            buffer: VecDeque::new(),
            capacity_frames: capacity_frames.max(1),
            dropped_frames: 0,
        }
    }

    pub fn buffered_frames(&self) -> usize {
        self.buffer.len() / 2
    }

    pub fn dropped_frames(&self) -> u64 {
        self.dropped_frames
    }

    /// Drain up to `frames` stereo frames (zero-padded lookahead is the
    /// device thread's job; this returns exactly what was buffered).
    pub fn take(&mut self, frames: usize) -> Vec<f32> {
        let n = (frames * 2).min(self.buffer.len());
        self.buffer.drain(..n).collect()
    }
}

impl AudioBackend for RingBufferBackend {
    fn play(&mut self, stereo_interleaved: &[f32]) {
        self.buffer.extend(stereo_interleaved.iter().copied());
        let cap_samples = self.capacity_frames * 2;
        while self.buffer.len() > cap_samples {
            let _ = self.buffer.pop_front();
            let _ = self.buffer.pop_front();
            self.dropped_frames += 1;
        }
    }
}

#[cfg(feature = "device")]
pub mod device;

/// Convenience engine: mixer + backend + listener.
pub struct AudioEngine<B: AudioBackend> {
    mixer: Mixer,
    backend: B,
    listener: AudioListener,
}

impl<B: AudioBackend> AudioEngine<B> {
    pub fn new(backend: B) -> Self {
        Self {
            mixer: Mixer::new(),
            backend,
            listener: AudioListener::default(),
        }
    }

    pub fn mixer(&self) -> &Mixer {
        &self.mixer
    }

    pub fn mixer_mut(&mut self) -> &mut Mixer {
        &mut self.mixer
    }

    pub fn backend(&self) -> &B {
        &self.backend
    }

    pub fn set_listener(&mut self, listener: AudioListener) {
        self.listener = listener;
    }

    /// Mix `frames` stereo frames and hand them to the backend.
    pub fn update(&mut self, frames: usize) {
        let mut buf = vec![0.0f32; frames * 2];
        self.mixer.mix(&mut buf, &self.listener);
        self.backend.play(&buf);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone_clip() -> AudioClip {
        AudioClip::from_pcm16(&[16384, 16384, 16384, 16384], 1, 8000)
    }

    #[test]
    fn clip_conversion_from_assets() {
        let assets_clip = ferrum_assets::AudioClipData {
            sample_rate: 8000,
            channels: 1,
            samples: vec![32767, -32767],
        };
        let clip = AudioClip::from_assets(&assets_clip);
        assert!((clip.samples[0] - 0.99997).abs() < 1e-4);
        assert!((clip.samples[1] + 0.99997).abs() < 1e-4);
        assert_eq!(clip.frames(), 2);
    }

    #[test]
    fn mixer_sums_sources_clamps_and_respects_groups() {
        let mut mixer = Mixer::new();
        mixer.add_source(AudioSource::new(tone_clip()));
        let mut second = AudioSource::new(tone_clip());
        second.group = GroupId(1);
        mixer.add_source(second);
        mixer.set_group_volume(GroupId(1), 0.0); // вторая группа заглушена

        let listener = AudioListener::default();
        let mut out = vec![0.0f32; 4];
        mixer.mix(&mut out, &listener);
        // Только первая группа: 0.5 на обоих каналах.
        assert!(out.iter().all(|s| (*s - 0.5).abs() < 1e-6), "{out:?}");

        // Мастер-громкость 3x — кламп на 1.0.
        let mut mixer2 = Mixer::new();
        mixer2.set_master_volume(3.0);
        mixer2.add_source(AudioSource::new(tone_clip()));
        mixer2.add_source(AudioSource::new(tone_clip()));
        let mut out2 = vec![0.0f32; 2];
        mixer2.mix(&mut out2, &listener);
        assert!(out2.iter().all(|s| *s == 1.0));
    }

    #[test]
    fn pitch_advances_cursor_and_looping_wraps() {
        let listener = AudioListener::default();
        // Pitch 2x: 4 кадра источника заканчиваются за 2 выходных кадра.
        let mut mixer = Mixer::new();
        let mut src = AudioSource::new(tone_clip());
        src.set_pitch(2.0);
        let idx = mixer.add_source(src);
        let mut out = vec![0.0f32; 8];
        mixer.mix(&mut out, &listener);
        assert!(
            out[0].abs() > 0.4 && out[2].abs() > 0.4,
            "первые два кадра звучат"
        );
        assert!(
            out[4..].iter().all(|s| *s == 0.0),
            "источник закончился: {out:?}"
        );
        assert!(!mixer.source(idx).unwrap().playing);

        // Looping: те же 4 кадра источника звучат все 8 выходных.
        let mut mixer = Mixer::new();
        let mut src = AudioSource::new(tone_clip());
        src.looping = true;
        mixer.add_source(src);
        let mut out = vec![0.0f32; 16];
        mixer.mix(&mut out, &listener);
        assert!(
            out.iter().all(|s| *s != 0.0),
            "loop должен звучать всё время"
        );
    }

    #[test]
    fn spatial_attenuation_reduces_far_sources() {
        let listener = AudioListener::default();
        let near = {
            let mut m = Mixer::new();
            let mut s = AudioSource::new(tone_clip());
            s.position = Some(Vec3::new(1.0, 0.0, 0.0));
            m.add_source(s);
            let mut out = vec![0.0f32; 2];
            m.mix(&mut out, &listener);
            out[0]
        };
        let far = {
            let mut m = Mixer::new();
            let mut s = AudioSource::new(tone_clip());
            s.position = Some(Vec3::new(9.0, 0.0, 0.0));
            m.add_source(s);
            let mut out = vec![0.0f32; 2];
            m.mix(&mut out, &listener);
            out[0]
        };
        assert!(near > far && far > 0.0, "near={near} far={far}");
    }

    #[test]
    fn queued_clip_plays_after_current_and_concat_joins() {
        let loud = AudioClip::from_pcm16(&[16384, 16384], 1, 8000); // 0.5
        let quiet = AudioClip::from_pcm16(&[-16384, -16384], 1, 8000); // -0.5
        let mut mixer = Mixer::new();
        let mut src = AudioSource::new(loud);
        src.queue_next(quiet);
        assert_eq!(src.queued_count(), 1);
        let idx = mixer.add_source(src);
        let listener = AudioListener::default();
        let mut out = vec![0.0f32; 8]; // 4 stereo frames: 2 loud + 2 quiet
        mixer.mix(&mut out, &listener);
        assert!((out[0] - 0.5).abs() < 1e-6, "{out:?}");
        assert!(
            (out[4] + 0.5).abs() < 1e-6,
            "второй клип из очереди: {out:?}"
        );
        assert_eq!(mixer.source(idx).unwrap().queued_count(), 0);

        let joined = AudioClip::concat(&[
            AudioClip::from_pcm16(&[100, 200], 1, 8000),
            AudioClip::from_pcm16(&[300], 1, 8000),
        ])
        .unwrap();
        assert_eq!(joined.frames(), 3);
        assert!(
            AudioClip::concat(&[
                AudioClip::from_pcm16(&[1], 1, 8000),
                AudioClip::from_pcm16(&[1], 2, 44100),
            ])
            .is_none()
        );
        assert!(AudioClip::concat(&[]).is_none());
    }

    #[test]
    fn wav_sink_writes_parseable_pcm16() {
        let mut engine = AudioEngine::new(WavSinkBackend::new(8000));
        engine.mixer_mut().add_source(AudioSource::new(tone_clip()));
        engine.update(2); // 2 stereo frames of ~0.5
        assert_eq!(engine.backend().frames(), 2);
        let path = std::env::temp_dir().join(format!("ferrum_wav_sink_{}.wav", std::process::id()));
        let written = engine.backend().write_wav_file(&path).unwrap();
        assert_eq!(written, 2);
        let bytes = std::fs::read(&path).unwrap();
        let parsed = ferrum_assets::parse_wav(&bytes).unwrap();
        assert_eq!(parsed.sample_rate, 8000);
        assert_eq!(parsed.channels, 2);
        assert_eq!(parsed.samples.len(), 4);
        // 0.5 float -> ~16383 PCM16 (round trip tolerance).
        assert!(
            parsed
                .samples
                .iter()
                .all(|s| (*s as i32 - 16384).abs() <= 1)
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn ring_buffer_drops_oldest_and_drains_fifo() {
        let mut backend = RingBufferBackend::new(2);
        backend.play(&[1.0, 1.0, 2.0, 2.0]); // fills capacity (2 frames)
        backend.play(&[3.0, 3.0]); // overrun: oldest frame (1.0) dropped
        assert_eq!(backend.buffered_frames(), 2);
        assert_eq!(backend.dropped_frames(), 1);
        let drained = backend.take(2);
        assert_eq!(drained, vec![2.0, 2.0, 3.0, 3.0]);
        assert_eq!(backend.buffered_frames(), 0);
        assert!(backend.take(4).is_empty());
    }

    #[test]
    fn engine_updates_null_backend() {
        let mut engine = AudioEngine::new(NullAudioBackend::new());
        engine.mixer_mut().add_source(AudioSource::new(tone_clip()));
        engine.update(2);
        assert_eq!(engine.backend().play_calls(), 1);
        assert_eq!(engine.backend().last_buffer().len(), 4);
        assert!(engine.backend().last_buffer().iter().all(|s| *s != 0.0));
    }
}
