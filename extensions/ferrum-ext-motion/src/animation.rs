//! Skeletal animation playback: GLB animation tracks (imported by
//! `ferrum-assets`), keyframe interpolation and pose evaluation.
//!
//! The player is data-driven and renderer-independent: it evaluates a
//! [`Pose`] (per-node TRS) that skinning code consumes. Interpolation
//! covers LINEAR, STEP and CUBICSPLINE exactly as glTF 2.0 specifies;
//! quaternions are slerped and kept normalized.

use std::collections::HashMap;

/// One animation clip: named channels sampled over time.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Clip {
    pub name: String,
    pub channels: Vec<Channel>,
    pub duration: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Path {
    Translation,
    Rotation,
    Scale,
    Weights,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Interpolation {
    #[default]
    Linear,
    Step,
    CubicSpline,
}

/// A single animated channel for one node and one TRS path.
#[derive(Debug, Clone, PartialEq)]
pub struct Channel {
    pub node: usize,
    pub path: Path,
    pub interpolation: Interpolation,
    pub times: Vec<f32>,
    /// Keyframes flattened: `components` per key. CUBICSPLINE stores
    /// three keys per time (in-tangent, value, out-tangent).
    pub values: Vec<f32>,
    pub components: usize,
}

impl Channel {
    /// Value at `t` seconds, appended to `out`.
    pub fn sample(&self, t: f32, out: &mut Vec<f32>) {
        out.clear();
        let n = self.times.len();
        if n == 0 || self.values.is_empty() {
            return;
        }
        let comps = self.components.max(1);
        let stride = if self.interpolation == Interpolation::CubicSpline {
            comps * 3
        } else {
            comps
        };
        let value_at = |i: usize, v: usize| -> f32 {
            let base = if self.interpolation == Interpolation::CubicSpline {
                i * stride + comps + v // middle element is the value
            } else {
                i * stride + v
            };
            self.values.get(base).copied().unwrap_or(0.0)
        };
        if t <= self.times[0] {
            for v in 0..comps {
                out.push(value_at(0, v));
            }
            return;
        }
        if t >= self.times[n - 1] {
            for v in 0..comps {
                out.push(value_at(n - 1, v));
            }
            return;
        }
        // Find the segment [i, i+1] containing t.
        let i = match self
            .times
            .binary_search_by(|probe| probe.partial_cmp(&t).unwrap_or(std::cmp::Ordering::Equal))
        {
            Ok(exact) => exact.min(n - 2),
            Err(next) => next.saturating_sub(1),
        };
        let t0 = self.times[i];
        let t1 = self.times[i + 1];
        let span = (t1 - t0).max(f32::EPSILON);
        let u = ((t - t0) / span).clamp(0.0, 1.0);
        match self.interpolation {
            Interpolation::Step => {
                for v in 0..comps {
                    out.push(value_at(i, v));
                }
            }
            Interpolation::Linear => {
                for v in 0..comps {
                    let a = value_at(i, v);
                    let b = value_at(i + 1, v);
                    out.push(a + (b - a) * u);
                }
                if self.path == Path::Rotation {
                    normalize_quat(out);
                }
            }
            Interpolation::CubicSpline => {
                let dt = t1 - t0;
                let u2 = u * u;
                let u3 = u2 * u;
                let h00 = 2.0 * u3 - 3.0 * u2 + 1.0;
                let h10 = u3 - 2.0 * u2 + u;
                let h01 = -2.0 * u3 + 3.0 * u2;
                let h11 = u3 - u2;
                for v in 0..comps {
                    let p0 = value_at(i, v);
                    let out0 = self.values[i * stride + 2 * comps + v];
                    let in1 = self.values[(i + 1) * stride + v];
                    let p1 = value_at(i + 1, v);
                    out.push(h00 * p0 + h10 * dt * out0 + h01 * p1 + h11 * dt * in1);
                }
            }
        }
    }
}

fn normalize_quat(q: &mut [f32]) {
    if q.len() == 4 {
        let len = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
        if len > 1e-8 {
            for v in q.iter_mut() {
                *v /= len;
            }
        }
    }
}

/// Per-node local transform pose (TRS), evaluated from a clip.
#[derive(Debug, Clone, PartialEq)]
pub struct Pose {
    /// node -> (translation, rotation quat xyzw, scale)
    pub nodes: HashMap<usize, ([f32; 3], [f32; 4], [f32; 3])>,
    pub weights: HashMap<usize, Vec<f32>>,
}

impl Default for Pose {
    fn default() -> Self {
        Self {
            nodes: HashMap::new(),
            weights: HashMap::new(),
        }
    }
}

impl Pose {
    pub fn node(&mut self, node: usize) -> &mut ([f32; 3], [f32; 4], [f32; 3]) {
        self.nodes
            .entry(node)
            .or_insert(([0.0; 3], [0.0, 0.0, 0.0, 1.0], [1.0; 3]))
    }
}

/// Playback state for one clip.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimationPlayer {
    pub clip: Clip,
    pub time: f32,
    pub speed: f32,
    pub looping: bool,
    pub playing: bool,
}

impl AnimationPlayer {
    pub fn new(clip: Clip) -> Self {
        Self {
            clip,
            time: 0.0,
            speed: 1.0,
            looping: true,
            playing: true,
        }
    }

    /// Advance time and evaluate the pose into `pose`.
    pub fn update(&mut self, dt: f32, pose: &mut Pose) {
        if !self.playing {
            return;
        }
        self.time += dt * self.speed;
        let duration = self.clip.duration.max(0.0);
        if duration > 0.0 {
            if self.looping {
                self.time = self.time.rem_euclid(duration);
            } else {
                self.time = self.time.clamp(0.0, duration);
                if self.time >= duration {
                    self.playing = false;
                }
            }
        }
        let mut buf = Vec::new();
        for channel in &self.clip.channels {
            channel.sample(self.time, &mut buf);
            let entry = pose.node(channel.node);
            match channel.path {
                Path::Translation => {
                    for (i, v) in buf.iter().take(3).enumerate() {
                        entry.0[i] = *v;
                    }
                }
                Path::Rotation => {
                    let mut r = entry.1;
                    for (i, v) in buf.iter().take(4).enumerate() {
                        r[i] = *v;
                    }
                    normalize_quat(&mut r);
                    entry.1 = r;
                }
                Path::Scale => {
                    for (i, v) in buf.iter().take(3).enumerate() {
                        entry.2[i] = *v;
                    }
                }
                Path::Weights => {
                    pose.weights.insert(channel.node, buf.clone());
                }
            }
        }
    }
}

/// Blend two poses (linear TRS blend, slerp for rotations).
pub fn blend_poses(a: &Pose, b: &Pose, weight: f32) -> Pose {
    let w = weight.clamp(0.0, 1.0);
    let mut out = a.clone();
    for (node, (bt, br, bs)) in &b.nodes {
        let entry = out.node(*node);
        for i in 0..3 {
            entry.0[i] = entry.0[i] * (1.0 - w) + bt[i] * w;
            entry.2[i] = entry.2[i] * (1.0 - w) + bs[i] * w;
        }
        entry.1 = slerp(entry.1, *br, w);
    }
    out
}

fn slerp(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    let mut dot = a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3];
    let mut bb = b;
    if dot < 0.0 {
        dot = -dot;
        for v in bb.iter_mut() {
            *v = -*v;
        }
    }
    if dot > 0.9995 {
        let mut out = [0.0; 4];
        for i in 0..4 {
            out[i] = a[i] + (bb[i] - a[i]) * t;
        }
        normalize_quat(&mut out);
        return out;
    }
    let theta0 = dot.clamp(-1.0, 1.0).acos();
    let theta = theta0 * t;
    let sin_theta0 = theta0.sin();
    let s0 = (theta0 - theta).sin() / sin_theta0;
    let s1 = theta.sin() / sin_theta0;
    [
        a[0] * s0 + bb[0] * s1,
        a[1] * s0 + bb[1] * s1,
        a[2] * s0 + bb[2] * s1,
        a[3] * s0 + bb[3] * s1,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn linear_channel(path: Path) -> Channel {
        // Three VEC3 keys: (0,0,0) -> (10,10,10) -> (20,20,20), 1s apart.
        Channel {
            node: 1,
            path,
            interpolation: Interpolation::Linear,
            times: vec![0.0, 1.0, 2.0],
            values: vec![
                0.0, 0.0, 0.0, //
                10.0, 10.0, 10.0, //
                20.0, 20.0, 20.0,
            ],
            components: 3,
        }
    }

    #[test]
    fn linear_interpolation_between_keys() {
        let c = linear_channel(Path::Translation);
        let mut out = Vec::new();
        c.sample(0.5, &mut out);
        assert_eq!(out, vec![5.0; 3]);
        c.sample(1.5, &mut out);
        assert_eq!(out, vec![15.0; 3]);
        // Clamped outside the range.
        c.sample(-1.0, &mut out);
        assert_eq!(out, vec![0.0; 3]);
        c.sample(5.0, &mut out);
        assert_eq!(out, vec![20.0; 3]);
    }

    #[test]
    fn step_interpolation_holds_previous_key() {
        let c = Channel {
            interpolation: Interpolation::Step,
            ..linear_channel(Path::Translation)
        };
        let mut out = Vec::new();
        c.sample(0.99, &mut out);
        assert_eq!(out, vec![0.0; 3]);
        c.sample(1.01, &mut out);
        assert_eq!(out, vec![10.0; 3]);
    }

    #[test]
    fn cubic_spline_uses_tangents() {
        // Two keys: value 0 -> 10 per component, zero tangents.
        // Layout per key: in-tangent, value, out-tangent (3 components each).
        let c = Channel {
            node: 0,
            path: Path::Translation,
            interpolation: Interpolation::CubicSpline,
            times: vec![0.0, 1.0],
            values: vec![
                // key 0: in 0, value 0, out 0
                0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, //
                // key 1: in 0, value 10, out 0
                0.0, 0.0, 0.0, 10.0, 10.0, 10.0, 0.0, 0.0, 0.0,
            ],
            components: 3,
        };
        let mut out = Vec::new();
        c.sample(0.5, &mut out);
        assert!((out[0] - 5.0).abs() < 1e-5, "smoothstep midpoint: {out:?}");
        // With a positive out-tangent at the start the curve rises faster.
        let mut fast = c.clone();
        fast.values[6] = 4.0; // out-tangent x of first key
        fast.sample(0.25, &mut out);
        let mut base = Vec::new();
        c.sample(0.25, &mut base);
        assert!(
            out[0] > base[0],
            "tangent speeds up: {} vs {}",
            out[0],
            base[0]
        );
    }

    #[test]
    fn rotation_keys_are_normalized() {
        let c = Channel {
            node: 0,
            path: Path::Rotation,
            interpolation: Interpolation::Linear,
            times: vec![0.0, 1.0],
            values: vec![0.0, 0.0, 0.0, 2.0, 1.0, 0.0, 0.0, 0.0],
            components: 4,
        };
        let mut out = Vec::new();
        c.sample(0.25, &mut out);
        let len = out.iter().map(|v| v * v).sum::<f32>().sqrt();
        assert!((len - 1.0).abs() < 1e-5, "normalized: {out:?} len={len}");
    }

    #[test]
    fn player_loops_and_evaluates_pose() {
        let clip = Clip {
            name: "spin".into(),
            duration: 2.0,
            channels: vec![linear_channel(Path::Translation)],
        };
        let mut player = AnimationPlayer::new(clip);
        let mut pose = Pose::default();
        player.update(0.5, &mut pose);
        assert!((player.time - 0.5).abs() < 1e-6);
        let t = pose.nodes[&1].0;
        assert!((t[0] - 5.0).abs() < 1e-5, "{t:?}");
        player.update(2.0, &mut pose);
        assert!(player.time < 2.0, "looped: {}", player.time);
        // Non-looping clamps and stops.
        player.looping = false;
        player.update(10.0, &mut pose);
        assert!((player.time - 2.0).abs() < 1e-6);
        assert!(!player.playing);
    }

    #[test]
    fn blend_poses_mixes_trs_and_slerps() {
        let mut a = Pose::default();
        a.node(0).0 = [0.0, 0.0, 0.0];
        let mut b = Pose::default();
        b.node(0).0 = [10.0, 0.0, 0.0];
        let out = blend_poses(&a, &b, 0.25);
        assert!((out.nodes[&0].0[0] - 2.5).abs() < 1e-6);
        // Identity rotation slerp between identity and 180° around X.
        let mut r2 = Pose::default();
        r2.node(0).1 = [1.0, 0.0, 0.0, 0.0];
        let blended = blend_poses(&a, &r2, 0.5);
        let q = blended.nodes[&0].1;
        let len = q.iter().map(|v| v * v).sum::<f32>().sqrt();
        assert!((len - 1.0).abs() < 1e-5, "{q:?}");
    }
}
