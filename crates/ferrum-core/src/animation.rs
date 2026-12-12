//! Animation API (Level 1, Phase 6): skeletons, clips, blending,
//! state machines and skin-matrix computation in pure math.
//!
//! This module is the evaluable core of skeletal animation: clip sampling
//! (with slerp via `ferrum_math::Transform::lerp`), pose blending, world
//! pose propagation through the bone hierarchy, and bind-pose-relative
//! skin matrices. GPU skinning consumes these matrices; advanced IK /
//! motion matching belong to Level 2 extensions built on this API.

use ferrum_math::{Mat4, Transform, Vec3};

#[derive(Debug)]
pub enum AnimError {
    EmptyTrack,
    UnsortedKeyframes,
    InvalidBone { index: usize },
    InvalidParent { index: usize },
    InvalidState { index: usize },
    ZeroDuration,
}

impl std::fmt::Display for AnimError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyTrack => write!(f, "animation track has no keyframes"),
            Self::UnsortedKeyframes => write!(f, "keyframes must be sorted by time"),
            Self::InvalidBone { index } => write!(f, "invalid bone index {index}"),
            Self::InvalidParent { index } => {
                write!(
                    f,
                    "bone parent index {index} must reference an earlier bone"
                )
            }
            Self::InvalidState { index } => write!(f, "invalid state index {index}"),
            Self::ZeroDuration => write!(f, "animation clip duration must be > 0"),
        }
    }
}

impl std::error::Error for AnimError {}

/// One bone of a skeleton. Parents must precede children (validated).
#[derive(Debug, Clone, PartialEq)]
pub struct Bone {
    pub name: String,
    pub parent: Option<usize>,
    pub rest_local: Transform,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Skeleton {
    pub bones: Vec<Bone>,
}

impl Skeleton {
    pub fn new(bones: Vec<Bone>) -> Result<Self, AnimError> {
        for (i, bone) in bones.iter().enumerate() {
            if let Some(parent) = bone.parent {
                if parent >= i {
                    return Err(AnimError::InvalidParent { index: parent });
                }
            }
        }
        Ok(Self { bones })
    }

    pub fn len(&self) -> usize {
        self.bones.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bones.is_empty()
    }

    pub fn rest_locals(&self) -> Vec<Transform> {
        self.bones.iter().map(|b| b.rest_local).collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Keyframe {
    pub time: f32,
    pub translation: Vec3,
    pub rotation: ferrum_math::Quat,
    pub scale: Vec3,
}

impl Keyframe {
    pub fn new(time: f32, transform: Transform) -> Self {
        Self {
            time,
            translation: transform.translation,
            rotation: transform.rotation,
            scale: transform.scale,
        }
    }

    pub fn to_transform(&self) -> Transform {
        Transform {
            translation: self.translation,
            rotation: self.rotation,
            scale: self.scale,
        }
    }
}

/// Animation track for one bone.
#[derive(Debug, Clone, PartialEq)]
pub struct Track {
    pub bone: usize,
    pub keyframes: Vec<Keyframe>,
}

impl Track {
    pub fn new(bone: usize, keyframes: Vec<Keyframe>) -> Result<Self, AnimError> {
        if keyframes.is_empty() {
            return Err(AnimError::EmptyTrack);
        }
        if keyframes.windows(2).any(|w| w[1].time < w[0].time) {
            return Err(AnimError::UnsortedKeyframes);
        }
        Ok(Self { bone, keyframes })
    }

    fn sample(&self, t: f32) -> Transform {
        let keys = &self.keyframes;
        if t <= keys[0].time {
            return keys[0].to_transform();
        }
        let last = keys.len() - 1;
        if t >= keys[last].time {
            return keys[last].to_transform();
        }
        let mut i = 0;
        while i < last && keys[i + 1].time < t {
            i += 1;
        }
        let (a, b) = (&keys[i], &keys[i + 1]);
        let span = (b.time - a.time).max(1e-9);
        let alpha = ((t - a.time) / span).clamp(0.0, 1.0);
        a.to_transform().lerp(&b.to_transform(), alpha)
    }
}

/// Animated clip: named tracks over a duration in seconds.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimationClip {
    pub name: String,
    pub duration: f32,
    pub tracks: Vec<Track>,
}

impl AnimationClip {
    pub fn new(
        name: impl Into<String>,
        duration: f32,
        tracks: Vec<Track>,
    ) -> Result<Self, AnimError> {
        if duration <= 0.0 {
            return Err(AnimError::ZeroDuration);
        }
        Ok(Self {
            name: name.into(),
            duration,
            tracks,
        })
    }
}

/// Sample a clip at `time`, returning per-bone local poses
/// (rest pose for untracked bones). Looping wraps time into [0, duration).
pub fn sample_clip(
    skeleton: &Skeleton,
    clip: &AnimationClip,
    time: f32,
    looping: bool,
) -> Result<Vec<Transform>, AnimError> {
    let t = if looping {
        time.rem_euclid(clip.duration)
    } else {
        time.clamp(0.0, clip.duration)
    };
    let mut poses = skeleton.rest_locals();
    for track in &clip.tracks {
        if track.bone >= skeleton.bones.len() {
            return Err(AnimError::InvalidBone { index: track.bone });
        }
        poses[track.bone] = track.sample(t);
    }
    Ok(poses)
}

/// Blend two pose sets (same length expected; truncates to the shorter).
pub fn blend_poses(a: &[Transform], b: &[Transform], t: f32) -> Vec<Transform> {
    a.iter()
        .zip(b.iter())
        .map(|(x, y)| x.lerp(y, t.clamp(0.0, 1.0)))
        .collect()
}

/// Propagate local poses into world poses through the bone hierarchy.
pub fn compute_world_poses(skeleton: &Skeleton, local: &[Transform]) -> Vec<Transform> {
    let mut world: Vec<Transform> = Vec::with_capacity(skeleton.bones.len());
    for (i, bone) in skeleton.bones.iter().enumerate() {
        let own = local.get(i).copied().unwrap_or(bone.rest_local);
        let world_pose = match bone.parent {
            Some(parent) => world[parent].compose(&own),
            None => own,
        };
        world.push(world_pose);
    }
    world
}

/// Skin matrices: `world_pose * inverse(rest_world_pose)` per bone.
pub fn compute_skin_matrices(skeleton: &Skeleton, local: &[Transform]) -> Vec<Mat4> {
    let world = compute_world_poses(skeleton, local);
    let rest_world = compute_world_poses(skeleton, &skeleton.rest_locals());
    world
        .iter()
        .zip(rest_world.iter())
        .map(|(w, r)| w.matrix() * r.inverse_matrix())
        .collect()
}

/// Trigger-driven animation state machine (states are clip indices by
/// convention of the caller; transitions keyed by trigger name).
#[derive(Debug, Clone, PartialEq)]
pub struct StateTransition {
    pub from: usize,
    pub to: usize,
    pub trigger: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AnimationStateMachine {
    pub states: Vec<String>,
    pub transitions: Vec<StateTransition>,
    pub current: usize,
}

impl AnimationStateMachine {
    pub fn new(
        states: Vec<String>,
        transitions: Vec<StateTransition>,
        initial: usize,
    ) -> Result<Self, AnimError> {
        if initial >= states.len() {
            return Err(AnimError::InvalidState { index: initial });
        }
        for tr in &transitions {
            if tr.from >= states.len() {
                return Err(AnimError::InvalidState { index: tr.from });
            }
            if tr.to >= states.len() {
                return Err(AnimError::InvalidState { index: tr.to });
            }
        }
        Ok(Self {
            states,
            transitions,
            current: initial,
        })
    }

    /// Fire a trigger; returns true if a transition happened.
    pub fn fire(&mut self, trigger: &str) -> bool {
        if let Some(tr) = self
            .transitions
            .iter()
            .find(|t| t.from == self.current && t.trigger == trigger)
        {
            self.current = tr.to;
            true
        } else {
            false
        }
    }

    pub fn current_name(&self) -> &str {
        &self.states[self.current]
    }
}

// ---------------------------------------------------------------------------
// IK: analytic two-bone + FABRIK chains (position space, then pose write-back)
// ---------------------------------------------------------------------------

/// Analytic two-bone IK in world space. `root`, segment lengths `l1`
/// (root→mid) and `l2` (mid→end), desired `target` and a `pole` point
/// (any point off the root→target line defining the elbow plane/side).
/// Unreachable targets are clamped to the maximum reach along the
/// root→target direction. Returns `(mid, end)` world positions.
pub fn two_bone_ik(root: Vec3, l1: f32, l2: f32, target: Vec3, pole: Vec3) -> (Vec3, Vec3) {
    let to_target = target - root;
    let dist_raw = to_target.length();
    let max_reach = (l1 + l2) * 0.999_999;
    let min_reach = (l1 - l2).abs() * 0.999_999 + 1e-6;
    let dir = if dist_raw > 1e-8 {
        to_target / dist_raw
    } else {
        Vec3::Y
    };
    let d = dist_raw.clamp(min_reach, max_reach.max(min_reach));
    let effective_target = root + dir * d;
    // Elbow plane direction: component of (pole-root) perpendicular to dir.
    let pole_vec = pole - root;
    let perp_raw = pole_vec - dir * pole_vec.dot(dir);
    let perp = if perp_raw.length_squared() > 1e-12 {
        perp_raw.normalize()
    } else {
        // Degenerate pole (collinear): any perpendicular works.
        let arbitrary = if dir.y.abs() > 0.9 { Vec3::X } else { Vec3::Y };
        dir.cross(arbitrary).normalize()
    };
    let a = ((l1 * l1 - l2 * l2 + d * d) / (2.0 * d)).clamp(-l1, l1);
    let h = (l1 * l1 - a * a).max(0.0).sqrt();
    let mid = root + dir * a + perp * h;
    (mid, effective_target)
}

/// FABRIK iteration over joint world positions. Segment lengths are
/// taken from the initial positions and preserved; the first joint is
/// pinned to `root` after every backward→forward sweep. Returns true
/// when the end effector ends within `tolerance` of `target`.
pub fn fabrik(
    positions: &mut [Vec3],
    root: Vec3,
    target: Vec3,
    iterations: usize,
    tolerance: f32,
) -> bool {
    if positions.len() < 2 {
        return false;
    }
    let lengths: Vec<f32> = positions
        .windows(2)
        .map(|w| (w[1] - w[0]).length())
        .collect();
    for _ in 0..iterations.max(1) {
        // Backward reaching: end pinned at target, walk to the root.
        let last = positions.len() - 1;
        positions[last] = target;
        for i in (0..last).rev() {
            let dir = positions[i] - positions[i + 1];
            let len = dir.length();
            if len > 1e-8 {
                positions[i] = positions[i + 1] + dir / len * lengths[i];
            }
        }
        // Forward reaching: root pinned, walk to the end.
        positions[0] = root;
        for i in 1..positions.len() {
            let dir = positions[i] - positions[i - 1];
            let len = dir.length();
            if len > 1e-8 {
                positions[i] = positions[i - 1] + dir / len * lengths[i - 1];
            }
        }
        if (positions[last] - target).length() <= tolerance {
            return true;
        }
    }
    (positions[positions.len() - 1] - target).length() <= tolerance
}

/// Write desired world positions back into local pose translations for
/// the given bones (rotations/scales untouched). Works top-down: each
/// bone's local translation is solved against its parent's *current*
/// world matrix, so it is exact for any hierarchy whose bone order
/// respects parents-before-children (validated by [`Skeleton::new`]).
pub fn apply_world_positions(
    skeleton: &Skeleton,
    locals: &mut [Transform],
    bone_indices: &[usize],
    positions: &[Vec3],
) {
    for (k, &bone_idx) in bone_indices.iter().enumerate() {
        let Some(&desired) = positions.get(k) else {
            break;
        };
        // Parent world matrix first (immutable borrow of locals ends
        // before the mutable write below).
        let parent_matrix = match skeleton.bones.get(bone_idx).and_then(|b| b.parent) {
            Some(parent) => {
                let world = compute_world_poses(skeleton, locals);
                world
                    .get(parent)
                    .map(|w| w.matrix())
                    .unwrap_or(Mat4::IDENTITY)
            }
            None => Mat4::IDENTITY,
        };
        if let Some(local) = locals.get_mut(bone_idx) {
            local.translation = parent_matrix.inverse().transform_point3(desired);
        }
    }
}

/// Solve FABRIK directly on a skeleton pose chain: extracts the chain's
/// world positions, iterates FABRIK with the first bone pinned at its
/// current world position, and writes the result back into `locals`.
pub fn solve_chain_fabrik(
    skeleton: &Skeleton,
    locals: &mut [Transform],
    chain: &[usize],
    target: Vec3,
    iterations: usize,
    tolerance: f32,
) -> bool {
    if chain.len() < 2 {
        return false;
    }
    let world = compute_world_poses(skeleton, locals);
    let mut positions: Vec<Vec3> = chain
        .iter()
        .map(|&i| world.get(i).map(|w| w.translation).unwrap_or(Vec3::ZERO))
        .collect();
    let Some(&root) = positions.first() else {
        return false;
    };
    let reached = fabrik(&mut positions, root, target, iterations, tolerance);
    apply_world_positions(skeleton, locals, chain, &positions);
    reached
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_math::{EulerRot, Quat};

    fn two_bone_skeleton() -> Skeleton {
        Skeleton::new(vec![
            Bone {
                name: "root".into(),
                parent: None,
                rest_local: Transform::from_translation(Vec3::new(1.0, 0.0, 0.0)),
            },
            Bone {
                name: "tip".into(),
                parent: Some(0),
                rest_local: Transform::from_translation(Vec3::new(2.0, 0.0, 0.0)),
            },
        ])
        .unwrap()
    }

    #[test]
    fn sampling_interpolates_and_loops() {
        let skel = two_bone_skeleton();
        let clip = AnimationClip::new(
            "walk",
            1.0,
            vec![
                Track::new(
                    1,
                    vec![
                        Keyframe::new(0.0, Transform::IDENTITY),
                        Keyframe::new(
                            1.0,
                            Transform::from_trs(
                                Vec3::new(10.0, 0.0, 0.0),
                                Quat::from_euler(
                                    EulerRot::YXZ,
                                    std::f32::consts::FRAC_PI_2,
                                    0.0,
                                    0.0,
                                ),
                                Vec3::ONE,
                            ),
                        ),
                    ],
                )
                .unwrap(),
            ],
        )
        .unwrap();
        let mid = sample_clip(&skel, &clip, 0.5, false).unwrap();
        assert!((mid[1].translation.x - 5.0).abs() < 1e-4);
        // Полпути поворота вокруг Y — 45°, проверяем поворотом вектора.
        let rotated = mid[1].rotation * Vec3::X;
        assert!(rotated.x > 0.7 && rotated.z < -0.7, "rotated={rotated:?}");
        // Зацикливание: 1.25 -> 0.25.
        let wrapped = sample_clip(&skel, &clip, 1.25, true).unwrap();
        assert!((wrapped[1].translation.x - 2.5).abs() < 1e-4);
        // Без зацикливания время клампится к концу.
        let end = sample_clip(&skel, &clip, 5.0, false).unwrap();
        assert!((end[1].translation.x - 10.0).abs() < 1e-4);
        // Нетрекаемая кость остаётся в rest-позе.
        assert_eq!(mid[0], skel.bones[0].rest_local);
    }

    #[test]
    fn world_poses_and_skin_matrices() {
        let skel = two_bone_skeleton();
        let rest = skel.rest_locals();
        let world = compute_world_poses(&skel, &rest);
        assert_eq!(world[1].translation, Vec3::new(3.0, 0.0, 0.0));
        // В rest-позе skin-матрицы — единицы.
        for m in compute_skin_matrices(&skel, &rest) {
            let ident = Mat4::IDENTITY;
            for i in 0..16 {
                assert!((m.to_cols_array()[i] - ident.to_cols_array()[i]).abs() < 1e-5);
            }
        }
        // Сдвиг корня на +5 по x сдвигает и tip в skin-пространстве.
        let mut moved = rest.clone();
        moved[0].translation.x += 5.0;
        let skins = compute_skin_matrices(&skel, &moved);
        let origin = skins[1].transform_point3(Vec3::ZERO);
        assert!((origin.x - 5.0).abs() < 1e-4, "origin={origin:?}");
    }

    #[test]
    fn blend_and_state_machine() {
        let a = vec![Transform::IDENTITY];
        let b = vec![Transform::from_translation(Vec3::new(4.0, 0.0, 0.0))];
        let mid = blend_poses(&a, &b, 0.25);
        assert!((mid[0].translation.x - 1.0).abs() < 1e-6);

        let mut sm = AnimationStateMachine::new(
            vec!["idle".into(), "run".into(), "jump".into()],
            vec![
                StateTransition {
                    from: 0,
                    to: 1,
                    trigger: "move".into(),
                },
                StateTransition {
                    from: 1,
                    to: 2,
                    trigger: "jump".into(),
                },
                StateTransition {
                    from: 2,
                    to: 0,
                    trigger: "land".into(),
                },
            ],
            0,
        )
        .unwrap();
        assert_eq!(sm.current_name(), "idle");
        assert!(!sm.fire("jump"));
        assert!(sm.fire("move"));
        assert_eq!(sm.current_name(), "run");
        assert!(sm.fire("jump"));
        assert!(sm.fire("land"));
        assert_eq!(sm.current_name(), "idle");
        assert!(AnimationStateMachine::new(vec!["x".into()], vec![], 5).is_err());
    }

    #[test]
    fn two_bone_ik_reaches_target_and_clamps() {
        let (mid, end) = two_bone_ik(
            Vec3::ZERO,
            1.0,
            1.0,
            Vec3::new(1.0, 1.0, 0.0),
            Vec3::new(0.0, 10.0, 0.0),
        );
        assert!(
            (end - Vec3::new(1.0, 1.0, 0.0)).length() < 1e-4,
            "end={end:?}"
        );
        assert!((mid.length() - 1.0).abs() < 1e-4, "l1 broken: {mid:?}");
        assert!(((end - mid).length() - 1.0).abs() < 1e-4, "l2 broken");
        assert!(mid.y > 0.5, "elbow should bend toward pole: {mid:?}");

        let (_, clamped_end) = two_bone_ik(
            Vec3::ZERO,
            1.0,
            1.0,
            Vec3::new(10.0, 0.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
        );
        assert!((clamped_end.x - 2.0).abs() < 1e-3, "{clamped_end:?}");
    }

    #[test]
    fn fabrik_preserves_lengths_and_pins_root() {
        let mut positions = vec![Vec3::ZERO, Vec3::X, Vec3::new(2.0, 0.0, 0.0)];
        let reached = fabrik(
            &mut positions,
            Vec3::ZERO,
            Vec3::new(0.0, 1.0, 0.0),
            32,
            1e-3,
        );
        assert!(reached, "positions={positions:?}");
        assert_eq!(positions[0], Vec3::ZERO);
        for w in positions.windows(2) {
            assert!(((w[1] - w[0]).length() - 1.0).abs() < 1e-4);
        }
        // Unreachable target: does not report success.
        let mut positions = vec![Vec3::ZERO, Vec3::X];
        assert!(!fabrik(
            &mut positions,
            Vec3::ZERO,
            Vec3::new(5.0, 0.0, 0.0),
            8,
            1e-3
        ));
    }

    #[test]
    fn fabrik_on_skeleton_chain_writes_back_pose() {
        let skel = Skeleton::new(vec![
            Bone {
                name: "root".into(),
                parent: None,
                rest_local: Transform::IDENTITY,
            },
            Bone {
                name: "mid".into(),
                parent: Some(0),
                rest_local: Transform::from_translation(Vec3::X),
            },
            Bone {
                name: "tip".into(),
                parent: Some(1),
                rest_local: Transform::from_translation(Vec3::X),
            },
        ])
        .unwrap();
        let mut locals = skel.rest_locals();
        let reached = solve_chain_fabrik(
            &skel,
            &mut locals,
            &[0, 1, 2],
            Vec3::new(0.0, 1.0, 0.0),
            32,
            1e-3,
        );
        assert!(reached);
        let world = compute_world_poses(&skel, &locals);
        assert_eq!(world[0].translation, Vec3::ZERO);
        assert!(
            (world[2].translation - Vec3::new(0.0, 1.0, 0.0)).length() < 1e-3,
            "tip={:?}",
            world[2].translation
        );
        assert!((world[1].translation.length() - 1.0).abs() < 1e-3);
    }

    #[test]
    fn validation_rejects_bad_inputs() {
        assert!(
            Skeleton::new(vec![Bone {
                name: "x".into(),
                parent: Some(0),
                rest_local: Transform::IDENTITY,
            }])
            .is_err()
        );
        assert!(Track::new(0, vec![]).is_err());
        assert!(
            Track::new(
                0,
                vec![
                    Keyframe::new(1.0, Transform::IDENTITY),
                    Keyframe::new(0.0, Transform::IDENTITY),
                ],
            )
            .is_err()
        );
        assert!(AnimationClip::new("c", 0.0, vec![]).is_err());
    }
}
