//! Unified input system (Level 1, Phase 5).
//!
//! Platform/winit events are fed into [`InputState`] by the game's window
//! loop (`on_key_event`, `on_mouse_button`, `on_cursor_moved`, `on_touch`);
//! gameplay code queries semantic [`ActionId`]s instead of raw keys.
//! Bindings can be global or scoped to an input **context** (stack:
//! topmost context wins, global context 0 is the fallback), which enables
//! UI/menu vs gameplay remapping without touching game logic.
//!
//! Gamepad *device* events are not provided by winit 0.30; pad axes are
//! fed through the same deadzone/axis helpers by whatever platform layer
//! the game uses (`apply_deadzone`, `InputState::axis` for digital pairs).

use std::collections::{HashMap, HashSet};

use winit::event::{MouseButton, TouchPhase};
use winit::keyboard::KeyCode;

/// Semantic gameplay action identifier (games define their own constants).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ActionId(pub u32);

/// Global (fallback) input context id.
pub const GLOBAL_CONTEXT: u32 = 0;

/// Key/button → action bindings, global and per-context.
#[derive(Debug, Default)]
pub struct InputMap {
    keys: HashMap<KeyCode, ActionId>,
    context_keys: HashMap<u32, HashMap<KeyCode, ActionId>>,
    buttons: HashMap<MouseButton, ActionId>,
    context_buttons: HashMap<u32, HashMap<MouseButton, ActionId>>,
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
    pressed_buttons: HashSet<MouseButton>,
    down: HashSet<ActionId>,
    just_pressed: HashSet<ActionId>,
    just_released: HashSet<ActionId>,
    mouse_position: (f32, f32),
    mouse_seen: bool,
    mouse_delta: (f32, f32),
    touches: HashMap<u64, (f32, f32)>,
}

impl InputState {
    pub fn new(map: InputMap) -> Self {
        Self {
            map,
            contexts: vec![GLOBAL_CONTEXT],
            pressed_keys: HashSet::new(),
            pressed_buttons: HashSet::new(),
            down: HashSet::new(),
            just_pressed: HashSet::new(),
            just_released: HashSet::new(),
            mouse_position: (0.0, 0.0),
            mouse_seen: false,
            mouse_delta: (0.0, 0.0),
            touches: HashMap::new(),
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

    /// Start a new frame: clear just-pressed/released edges and mouse delta.
    pub fn begin_frame(&mut self) {
        self.just_pressed.clear();
        self.just_released.clear();
        self.mouse_delta = (0.0, 0.0);
    }

    pub fn on_key_event(&mut self, code: KeyCode, pressed: bool) {
        if pressed {
            self.pressed_keys.insert(code);
        } else {
            self.pressed_keys.remove(&code);
        }
        let Some(action) = self.map.resolve_key(&self.contexts, code) else {
            return;
        };
        if pressed {
            if self.down.insert(action) {
                self.just_pressed.insert(action);
            }
        } else if self.down.remove(&action) {
            self.just_released.insert(action);
        }
    }

    pub fn on_mouse_button(&mut self, button: MouseButton, pressed: bool) {
        if pressed {
            self.pressed_buttons.insert(button);
        } else {
            self.pressed_buttons.remove(&button);
        }
        let Some(action) = self.map.resolve_button(&self.contexts, button) else {
            return;
        };
        if pressed {
            if self.down.insert(action) {
                self.just_pressed.insert(action);
            }
        } else if self.down.remove(&action) {
            self.just_released.insert(action);
        }
    }

    pub fn on_cursor_moved(&mut self, x: f32, y: f32) {
        if self.mouse_seen {
            self.mouse_delta.0 += x - self.mouse_position.0;
            self.mouse_delta.1 += y - self.mouse_position.1;
        }
        self.mouse_position = (x, y);
        self.mouse_seen = true;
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

    pub fn mouse_position(&self) -> (f32, f32) {
        self.mouse_position
    }

    pub fn mouse_delta(&self) -> (f32, f32) {
        self.mouse_delta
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
    fn deadzone_scales_and_clamps() {
        assert_eq!(apply_deadzone(0.1, 0.2, 1.0), 0.0);
        assert!((apply_deadzone(0.6, 0.2, 1.0) - 0.5).abs() < 1e-6);
        assert!((apply_deadzone(-1.0, 0.2, 2.0) + 2.0).abs() < 1e-6);
        assert_eq!(apply_deadzone(0.0, 0.0, 1.5), 0.0);
    }
}
