//! Unified input system (Level 1, Phase 5).
//!
//! Platform/winit events are fed into [`InputState`] by the game's window
//! loop (`on_key_event`, `on_mouse_button`, `on_cursor_moved`, `on_touch`);
//! gameplay code queries semantic [`ActionId`]s instead of raw keys.
//! Bindings can be global or scoped to an input **context** (stack:
//! topmost context wins, global context 0 is the fallback), which enables
//! UI/menu vs gameplay remapping without touching game logic.
//!
//! Gamepad *device* events are not provided by winit 0.30; a platform
//! layer (gilrs/XInput/winit-gamepad…) fills [`GamepadSnapshot`]s —
//! directly via [`InputState::apply_gamepad`] or through the
//! [`RawGamepadSource`] adapter trait — and this crate owns the part
//! that must be identical everywhere: button→action mapping, deadzone
//! scaling, analogue action values and digital crossing edges.

use std::collections::{HashMap, HashSet};

pub use winit::event::MouseButton;
use winit::event::TouchPhase;
pub use winit::keyboard::KeyCode;

/// Semantic gameplay action identifier (games define their own constants).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ActionId(pub u32);

/// Global (fallback) input context id.
pub const GLOBAL_CONTEXT: u32 = 0;

/// Standard gamepad button bits for [`GamepadSnapshot::buttons`].
pub const PAD_A: u16 = 1 << 0;
pub const PAD_B: u16 = 1 << 1;
pub const PAD_X: u16 = 1 << 2;
pub const PAD_Y: u16 = 1 << 3;
pub const PAD_LB: u16 = 1 << 4;
pub const PAD_RB: u16 = 1 << 5;
pub const PAD_START: u16 = 1 << 6;
pub const PAD_BACK: u16 = 1 << 7;
pub const PAD_LEFT: u16 = 1 << 8;
pub const PAD_RIGHT: u16 = 1 << 9;
pub const PAD_UP: u16 = 1 << 10;
pub const PAD_DOWN: u16 = 1 << 11;

/// One raw gamepad poll: 8 analogue axes ([-1, 1] convention; triggers
/// use [0, 1] in the same slots — the platform layer decides) and a
/// button bitmask using the `PAD_*` constants above.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct GamepadSnapshot {
    pub axes: [f32; 8],
    pub buttons: u16,
}

impl GamepadSnapshot {
    pub fn button(&self, bit: u16) -> bool {
        self.buttons & bit != 0
    }

    pub fn axis(&self, index: usize) -> f32 {
        self.axes.get(index).copied().unwrap_or(0.0)
    }
}

/// Platform-layer gamepad provider (gilrs, XInput, browser Gamepad API,
/// …). Implementations poll hardware and hand snapshots to this crate;
/// the engine never opens devices itself.
pub trait RawGamepadSource {
    fn poll_gamepads(&mut self) -> Vec<GamepadSnapshot>;
}

/// Binding of one analogue axis to a negative/positive action pair.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GamepadAxisBinding {
    pub axis: usize,
    pub negative: Option<ActionId>,
    pub positive: Option<ActionId>,
    pub invert: bool,
}

/// Key/button → action bindings, global and per-context.
#[derive(Debug, Default)]
pub struct InputMap {
    keys: HashMap<KeyCode, ActionId>,
    context_keys: HashMap<u32, HashMap<KeyCode, ActionId>>,
    buttons: HashMap<MouseButton, ActionId>,
    context_buttons: HashMap<u32, HashMap<MouseButton, ActionId>>,
    pad_buttons: HashMap<u16, ActionId>,
    pad_axes: Vec<GamepadAxisBinding>,
}

impl InputMap {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn bind_key(mut self, key: KeyCode, action: ActionId) -> Self {
        self.keys.insert(key, action);
        self
    }

    pub fn bind_key_in_context(mut self, context: u32, key: KeyCode, action: ActionId) -> Self {
        self.context_keys
            .entry(context)
            .or_default()
            .insert(key, action);
        self
    }

    pub fn bind_mouse(mut self, button: MouseButton, action: ActionId) -> Self {
        self.buttons.insert(button, action);
        self
    }

    pub fn bind_mouse_in_context(
        mut self,
        context: u32,
        button: MouseButton,
        action: ActionId,
    ) -> Self {
        self.context_buttons
            .entry(context)
            .or_default()
            .insert(button, action);
        self
    }

    /// Bind a gamepad button bit (`PAD_*`) to an action.
    pub fn bind_gamepad_button(mut self, bit: u16, action: ActionId) -> Self {
        self.pad_buttons.insert(bit, action);
        self
    }

    /// Bind one analogue axis: `negative` action gets the magnitude
    /// below zero, `positive` above zero. Digital down-edges fire past
    /// ±0.5; [`InputState::analog_axis`] returns the scaled magnitude.
    pub fn bind_gamepad_axis(mut self, binding: GamepadAxisBinding) -> Self {
        self.pad_axes.push(binding);
        self
    }

    fn resolve_key(&self, stack: &[u32], key: KeyCode) -> Option<ActionId> {
        for ctx in stack.iter().rev() {
            if let Some(action) = self.context_keys.get(ctx).and_then(|m| m.get(&key)) {
                return Some(*action);
            }
        }
        self.keys.get(&key).copied()
    }

    fn resolve_button(&self, stack: &[u32], button: MouseButton) -> Option<ActionId> {
        for ctx in stack.iter().rev() {
            if let Some(action) = self.context_buttons.get(ctx).and_then(|m| m.get(&button)) {
                return Some(*action);
            }
        }
        self.buttons.get(&button).copied()
    }
}

/// Per-frame input state fed from platform events.
pub struct InputState {
    map: InputMap,
    contexts: Vec<u32>,
    pressed_keys: HashSet<KeyCode>,
    just_pressed_keys: HashSet<KeyCode>,
    just_released_keys: HashSet<KeyCode>,
    pressed_buttons: HashSet<MouseButton>,
    just_pressed_buttons: HashSet<MouseButton>,
    just_released_buttons: HashSet<MouseButton>,
    down: HashSet<ActionId>,
    just_pressed: HashSet<ActionId>,
    just_released: HashSet<ActionId>,
    mouse_position: (f32, f32),
    mouse_seen: bool,
    mouse_delta: (f32, f32),
    /// Wheel scroll accumulated since the last frame boundary.
    mouse_wheel: (f32, f32),
    touches: HashMap<u64, (f32, f32)>,
    analog: HashMap<ActionId, f32>,
}

impl InputState {
    pub fn new(map: InputMap) -> Self {
        Self {
            map,
            contexts: vec![GLOBAL_CONTEXT],
            pressed_keys: HashSet::new(),
            just_pressed_keys: HashSet::new(),
            just_released_keys: HashSet::new(),
            pressed_buttons: HashSet::new(),
            just_pressed_buttons: HashSet::new(),
            just_released_buttons: HashSet::new(),
            down: HashSet::new(),
            just_pressed: HashSet::new(),
            just_released: HashSet::new(),
            mouse_position: (0.0, 0.0),
            mouse_seen: false,
            mouse_delta: (0.0, 0.0),
            mouse_wheel: (0.0, 0.0),
            touches: HashMap::new(),
            analog: HashMap::new(),
        }
    }

    pub fn with_bindings(map: InputMap) -> Self {
        Self::new(map)
    }

    pub fn contexts(&self) -> &[u32] {
        &self.contexts
    }

    pub fn active_context(&self) -> u32 {
        *self.contexts.last().unwrap_or(&GLOBAL_CONTEXT)
    }

    pub fn push_context(&mut self, context: u32) {
        if !self.contexts.contains(&context) {
            self.contexts.push(context);
        }
    }

    /// Pop the top context (never below the global one).
    pub fn pop_context(&mut self) -> Option<u32> {
        if self.contexts.len() <= 1 {
            return None;
        }
        self.contexts.pop()
    }

    /// Start a new frame: clear just-pressed/released edges, mouse delta
    /// and wheel accumulation.
    pub fn begin_frame(&mut self) {
        self.just_pressed.clear();
        self.just_released.clear();
        self.just_pressed_keys.clear();
        self.just_released_keys.clear();
        self.just_pressed_buttons.clear();
        self.just_released_buttons.clear();
        self.mouse_delta = (0.0, 0.0);
        self.mouse_wheel = (0.0, 0.0);
    }

    /// Single edge bookkeeping shared by keyboard, mouse and gamepad.
    fn set_action_down(&mut self, action: ActionId, down: bool) {
        if down {
            if self.down.insert(action) {
                self.just_pressed.insert(action);
            }
        } else if self.down.remove(&action) {
            self.just_released.insert(action);
        }
    }

    pub fn on_key_event(&mut self, code: KeyCode, pressed: bool) {
        if pressed {
            if self.pressed_keys.insert(code) {
                self.just_pressed_keys.insert(code);
            }
        } else if self.pressed_keys.remove(&code) {
            self.just_released_keys.insert(code);
        }
        if let Some(action) = self.map.resolve_key(&self.contexts, code) {
            self.set_action_down(action, pressed);
        }
    }

    pub fn on_mouse_button(&mut self, button: MouseButton, pressed: bool) {
        if pressed {
            if self.pressed_buttons.insert(button) {
                self.just_pressed_buttons.insert(button);
            }
        } else if self.pressed_buttons.remove(&button) {
            self.just_released_buttons.insert(button);
        }
        if let Some(action) = self.map.resolve_button(&self.contexts, button) {
            self.set_action_down(action, pressed);
        }
    }

    /// Apply one gamepad poll: bound buttons become digital actions,
    /// bound axes become analogue action values (deadzone-scaled,
    /// sign-split) with digital edges past ±0.5. Gamepad bindings are
    /// context-independent (contexts scope keyboard/mouse only).
    pub fn apply_gamepad(&mut self, pad: &GamepadSnapshot, deadzone: f32) {
        // Snapshot bindings first: iterating self.map while mutating
        // self's action state would be a double borrow.
        let pad_buttons: Vec<(u16, ActionId)> =
            self.map.pad_buttons.iter().map(|(b, a)| (*b, *a)).collect();
        let pad_axes = self.map.pad_axes.clone();
        for (bit, action) in &pad_buttons {
            self.set_action_down(*action, pad.button(*bit));
        }
        for binding in &pad_axes {
            let raw = pad.axis(binding.axis);
            let value = apply_deadzone(if binding.invert { -raw } else { raw }, deadzone, 1.0);
            if let Some(neg) = binding.negative {
                self.analog
                    .insert(neg, if value < 0.0 { -value } else { 0.0 });
                self.set_action_down(neg, value < -0.5);
            }
            if let Some(pos) = binding.positive {
                self.analog
                    .insert(pos, if value > 0.0 { value } else { 0.0 });
                self.set_action_down(pos, value > 0.5);
            }
        }
    }

    /// Poll a [`RawGamepadSource`] and apply its first pad (additional
    /// pads are returned for multi-local games to apply themselves
    /// through per-player maps/states).
    pub fn poll_gamepad_source(
        &mut self,
        source: &mut dyn RawGamepadSource,
        deadzone: f32,
    ) -> Vec<GamepadSnapshot> {
        let pads = source.poll_gamepads();
        if let Some(first) = pads.first() {
            self.apply_gamepad(first, deadzone);
        }
        pads
    }

    /// Analogue magnitude [0, 1-ish] of an axis-bound action from the
    /// most recent [`InputState::apply_gamepad`] (0 when unbound/idle).
    pub fn analog_axis(&self, action: ActionId) -> f32 {
        self.analog.get(&action).copied().unwrap_or(0.0)
    }

    pub fn on_cursor_moved(&mut self, x: f32, y: f32) {
        if self.mouse_seen {
            self.mouse_delta.0 += x - self.mouse_position.0;
            self.mouse_delta.1 += y - self.mouse_position.1;
        }
        self.mouse_position = (x, y);
        self.mouse_seen = true;
    }

    /// Wheel/trackpad scroll event (accumulated until the next
    /// [`InputState::begin_frame`]).
    pub fn on_mouse_wheel(&mut self, dx: f32, dy: f32) {
        self.mouse_wheel.0 += dx;
        self.mouse_wheel.1 += dy;
    }

    /// Window lost focus (alt-tab, another window): drop every held key
    /// and button so nothing stays "stuck down" while the window is not
    /// receiving events. Touches remain tracked; actions that were held
    /// get a release edge so games can react.
    pub fn on_focus_lost(&mut self) {
        let keys: Vec<KeyCode> = self.pressed_keys.drain().collect();
        for code in keys {
            self.just_released_keys.insert(code);
            if let Some(action) = self.map.resolve_key(&self.contexts, code) {
                self.set_action_down(action, false);
            }
        }
        let buttons: Vec<MouseButton> = self.pressed_buttons.drain().collect();
        for button in buttons {
            self.just_released_buttons.insert(button);
            if let Some(action) = self.map.resolve_button(&self.contexts, button) {
                self.set_action_down(action, false);
            }
        }
    }

    pub fn on_touch(&mut self, id: u64, phase: TouchPhase, x: f32, y: f32) {
        match phase {
            TouchPhase::Started | TouchPhase::Moved => {
                self.touches.insert(id, (x, y));
            }
            TouchPhase::Ended | TouchPhase::Cancelled => {
                self.touches.remove(&id);
            }
        }
    }

    pub fn is_down(&self, action: ActionId) -> bool {
        self.down.contains(&action)
    }

    pub fn just_pressed(&self, action: ActionId) -> bool {
        self.just_pressed.contains(&action)
    }

    pub fn just_released(&self, action: ActionId) -> bool {
        self.just_released.contains(&action)
    }

    pub fn key_down(&self, code: KeyCode) -> bool {
        self.pressed_keys.contains(&code)
    }

    /// Key edge this frame: pressed now but not in the previous frame.
    /// Works without an action binding (used by UI navigation).
    pub fn key_just_pressed(&self, code: KeyCode) -> bool {
        self.just_pressed_keys.contains(&code)
    }

    pub fn key_just_released(&self, code: KeyCode) -> bool {
        self.just_released_keys.contains(&code)
    }

    pub fn mouse_down(&self, button: MouseButton) -> bool {
        self.pressed_buttons.contains(&button)
    }

    /// Mouse button edge this frame (click).
    pub fn mouse_just_pressed(&self, button: MouseButton) -> bool {
        self.just_pressed_buttons.contains(&button)
    }

    pub fn mouse_just_released(&self, button: MouseButton) -> bool {
        self.just_released_buttons.contains(&button)
    }

    pub fn mouse_position(&self) -> (f32, f32) {
        self.mouse_position
    }

    pub fn mouse_delta(&self) -> (f32, f32) {
        self.mouse_delta
    }

    /// Wheel scroll accumulated this frame: `(horizontal, vertical)`,
    /// positive y usually means scrolling up.
    pub fn mouse_wheel(&self) -> (f32, f32) {
        self.mouse_wheel
    }

    pub fn touch_count(&self) -> usize {
        self.touches.len()
    }

    pub fn touch_position(&self, id: u64) -> Option<(f32, f32)> {
        self.touches.get(&id).copied()
    }

    /// Digital axis from a positive/negative action pair (-1, 0 or 1).
    pub fn axis(&self, negative: ActionId, positive: ActionId) -> f32 {
        self.is_down(positive) as i32 as f32 - self.is_down(negative) as i32 as f32
    }
}

/// Apply deadzone + sensitivity scaling to an analogue axis value.
/// Values at/below `deadzone` become 0; beyond it they rescale to
/// [0, 1] and multiply by `sensitivity`, preserving sign.
pub fn apply_deadzone(value: f32, deadzone: f32, sensitivity: f32) -> f32 {
    let deadzone = deadzone.clamp(0.0, 0.999);
    let mag = value.abs();
    if mag <= deadzone {
        return 0.0;
    }
    let scaled = ((mag - deadzone) / (1.0 - deadzone)).clamp(0.0, 1.0) * sensitivity;
    scaled.copysign(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MOVE_UP: ActionId = ActionId(1);
    const JUMP: ActionId = ActionId(2);
    const FIRE: ActionId = ActionId(3);

    fn setup() -> InputState {
        let map = InputMap::new()
            .bind_key(KeyCode::KeyW, MOVE_UP)
            .bind_key_in_context(7, KeyCode::KeyW, JUMP)
            .bind_mouse(MouseButton::Left, FIRE);
        InputState::new(map)
    }

    #[test]
    fn key_press_edges_and_axis() {
        let mut input = setup();
        assert!(!input.is_down(MOVE_UP));
        input.on_key_event(KeyCode::KeyW, true);
        assert!(input.is_down(MOVE_UP));
        assert!(input.just_pressed(MOVE_UP));
        assert!(!input.just_released(MOVE_UP));
        input.on_key_event(KeyCode::KeyW, true); // автоповтор не даёт новый edge
        assert!(input.just_pressed(MOVE_UP));
        input.begin_frame();
        assert!(!input.just_pressed(MOVE_UP));
        assert!(input.is_down(MOVE_UP));
        assert_eq!(input.axis(MOVE_UP, JUMP), -1.0);
        input.on_key_event(KeyCode::KeyW, false);
        assert!(!input.is_down(MOVE_UP));
        assert!(input.just_released(MOVE_UP));
        assert!(!input.key_down(KeyCode::KeyW));
    }

    #[test]
    fn context_overrides_global_binding() {
        let mut input = setup();
        input.push_context(7);
        assert_eq!(input.active_context(), 7);
        input.on_key_event(KeyCode::KeyW, true);
        assert!(input.is_down(JUMP));
        assert!(!input.is_down(MOVE_UP));
        input.on_key_event(KeyCode::KeyW, false);
        assert_eq!(input.pop_context(), Some(7));
        input.on_key_event(KeyCode::KeyW, true);
        assert!(input.is_down(MOVE_UP));
        assert_eq!(input.pop_context(), None, "global context нельзя снять");
    }

    #[test]
    fn mouse_and_touch_tracking() {
        let mut input = setup();
        input.on_cursor_moved(10.0, 20.0);
        assert_eq!(input.mouse_delta(), (0.0, 0.0)); // первое появление — без дельты
        input.on_cursor_moved(13.0, 17.0);
        assert_eq!(input.mouse_delta(), (3.0, -3.0));
        assert_eq!(input.mouse_position(), (13.0, 17.0));
        input.on_mouse_button(MouseButton::Left, true);
        assert!(input.is_down(FIRE));
        input.on_touch(1, TouchPhase::Started, 100.0, 200.0);
        input.on_touch(2, TouchPhase::Started, 300.0, 400.0);
        assert_eq!(input.touch_count(), 2);
        input.on_touch(1, TouchPhase::Ended, 100.0, 200.0);
        assert_eq!(input.touch_count(), 1);
        assert_eq!(input.touch_position(2), Some((300.0, 400.0)));
        input.begin_frame();
        assert_eq!(input.mouse_delta(), (0.0, 0.0));
    }

    #[test]
    fn gamepad_buttons_axes_and_deadzone() {
        const STRAFE_LEFT: ActionId = ActionId(10);
        const STRAFE_RIGHT: ActionId = ActionId(11);
        let map = InputMap::new()
            .bind_gamepad_button(PAD_A, JUMP)
            .bind_gamepad_axis(GamepadAxisBinding {
                axis: 0,
                negative: Some(STRAFE_LEFT),
                positive: Some(STRAFE_RIGHT),
                invert: false,
            });
        let mut input = InputState::new(map);

        // Inside deadzone: nothing (button A is outside it and still works).
        let pad = GamepadSnapshot {
            axes: [0.1, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            buttons: PAD_A,
        };
        input.apply_gamepad(&pad, 0.2);
        assert!(input.is_down(JUMP));
        assert!(input.just_pressed(JUMP));
        assert_eq!(input.analog_axis(STRAFE_RIGHT), 0.0);
        assert!(!input.is_down(STRAFE_RIGHT));

        // Deflected right: analogue value scaled, digital edge past 0.5.
        input.begin_frame();
        let pad = GamepadSnapshot {
            axes: [0.8, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            buttons: 0,
        };
        input.apply_gamepad(&pad, 0.2);
        assert!((input.analog_axis(STRAFE_RIGHT) - 0.75).abs() < 1e-6);
        assert!(input.is_down(STRAFE_RIGHT));
        assert!(input.just_pressed(STRAFE_RIGHT));
        assert!(input.just_released(JUMP), "A released -> edge");

        // Deflected left (inverted stick on the same axis slot):
        // previous positive returns to zero, negative takes over.
        input.begin_frame();
        let pad = GamepadSnapshot {
            axes: [-1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            buttons: 0,
        };
        input.apply_gamepad(&pad, 0.2);
        assert_eq!(input.analog_axis(STRAFE_RIGHT), 0.0);
        assert_eq!(input.analog_axis(STRAFE_LEFT), 1.0);
        assert!(input.is_down(STRAFE_LEFT));
        assert!(input.just_released(STRAFE_RIGHT));
    }

    #[test]
    fn raw_gamepad_source_adapter_applies_first_pad() {
        struct FakeSource;
        impl RawGamepadSource for FakeSource {
            fn poll_gamepads(&mut self) -> Vec<GamepadSnapshot> {
                vec![GamepadSnapshot {
                    axes: [0.0; 8],
                    buttons: PAD_B,
                }]
            }
        }
        let map = InputMap::new().bind_gamepad_button(PAD_B, FIRE);
        let mut input = InputState::new(map);
        let pads = input.poll_gamepad_source(&mut FakeSource, 0.15);
        assert_eq!(pads.len(), 1);
        assert!(input.is_down(FIRE));
    }

    #[test]
    fn wheel_accumulates_and_clears_per_frame() {
        let mut input = setup();
        input.on_mouse_wheel(0.0, 1.0);
        input.on_mouse_wheel(0.0, 1.0);
        input.on_mouse_wheel(-0.5, 0.0);
        assert_eq!(input.mouse_wheel(), (-0.5, 2.0));
        input.begin_frame();
        assert_eq!(input.mouse_wheel(), (0.0, 0.0));
    }

    #[test]
    fn focus_lost_releases_held_input() {
        let mut input = setup();
        input.on_key_event(KeyCode::KeyW, true);
        input.on_mouse_button(MouseButton::Left, true);
        assert!(input.is_down(MOVE_UP));
        assert!(input.is_down(FIRE));
        input.begin_frame();
        input.on_focus_lost();
        assert!(!input.is_down(MOVE_UP), "held key must be released");
        assert!(!input.is_down(FIRE), "held button must be released");
        assert!(input.just_released(MOVE_UP), "games see a release edge");
        assert!(input.just_released(FIRE));
        assert!(!input.key_down(KeyCode::KeyW));
        assert!(!input.mouse_down(MouseButton::Left));
        // Events arriving afterwards work normally again.
        input.on_key_event(KeyCode::KeyW, true);
        assert!(input.is_down(MOVE_UP));
    }

    #[test]
    fn deadzone_scales_and_clamps() {
        assert_eq!(apply_deadzone(0.1, 0.2, 1.0), 0.0);
        assert!((apply_deadzone(0.6, 0.2, 1.0) - 0.5).abs() < 1e-6);
        assert!((apply_deadzone(-1.0, 0.2, 2.0) + 2.0).abs() < 1e-6);
        assert_eq!(apply_deadzone(0.0, 0.0, 1.5), 0.0);
    }
}
