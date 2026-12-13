//! Immediate-mode UI (Level 1): flex layout, widgets, focus navigation,
//! keyboard/gamepad/mouse input, skins and nine-slice panels.
//!
//! The UI is backend-agnostic: it produces [`UiDrawCommand`]s (rects,
//! text runs, images) that the renderer uploads and draws. Layout follows
//! the flexbox model (row/column, gap, padding, grow, alignment) so the
//! same widget tree adapts to any window size or safe-area inset.

use ferrum_input::{InputState, KeyCode};
use ferrum_text::{Align, FontFamily, TextFormat, TextLayout, layout_text};

// ---------------------------------------------------------------------------
// Geometry
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub fn right(&self) -> f32 {
        self.x + self.width
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.height
    }

    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.right() && py >= self.y && py <= self.bottom()
    }

    pub fn inset(&self, by: Edges) -> Rect {
        Rect {
            x: self.x + by.left,
            y: self.y + by.top,
            width: (self.width - by.left - by.right).max(0.0),
            height: (self.height - by.top - by.bottom).max(0.0),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Edges {
    pub left: f32,
    pub right: f32,
    pub top: f32,
    pub bottom: f32,
}

impl Edges {
    pub fn all(v: f32) -> Self {
        Self {
            left: v,
            right: v,
            top: v,
            bottom: v,
        }
    }

    pub fn symmetric(h: f32, v: f32) -> Self {
        Self {
            left: h,
            right: h,
            top: v,
            bottom: v,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FlexDirection {
    #[default]
    Row,
    Column,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AlignItems {
    #[default]
    Start,
    Center,
    End,
    Stretch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum JustifyContent {
    #[default]
    Start,
    Center,
    End,
    SpaceBetween,
}

// ---------------------------------------------------------------------------
// Layout tree
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct LayoutStyle {
    pub direction: FlexDirection,
    pub padding: Edges,
    pub gap: f32,
    /// Fixed size; `None` sizes to content (or stretches in a parent).
    pub width: Option<f32>,
    pub height: Option<f32>,
    /// Share of leftover main-axis space (flex-grow).
    pub grow: f32,
    pub align_items: AlignItems,
    pub justify_content: JustifyContent,
}

#[derive(Debug, Clone)]
pub struct LayoutNode {
    pub style: LayoutStyle,
    pub children: Vec<LayoutNode>,
    /// Measured content size before flex distribution.
    pub content_size: (f32, f32),
}

/// Nesting cap for layout/drawing: widget trees are data, and both
/// passes are recursive.
pub const MAX_UI_DEPTH: usize = 64;

impl LayoutNode {
    pub fn new(style: LayoutStyle) -> Self {
        Self {
            style,
            children: Vec::new(),
            content_size: (0.0, 0.0),
        }
    }

    pub fn with_content_size(mut self, w: f32, h: f32) -> Self {
        self.content_size = (w, h);
        self
    }

    pub fn child(mut self, child: LayoutNode) -> Self {
        self.children.push(child);
        self
    }

    /// Compute the absolute rectangle of every node under `bounds`.
    /// Returns nodes in depth-first order with their resolved rects.
    /// Nesting is capped at [`MAX_UI_DEPTH`] (deeper subtrees are skipped).
    pub fn layout(&self, bounds: Rect) -> Vec<(usize, Rect)> {
        let mut out = Vec::new();
        self.layout_into(bounds, &mut out, 0);
        out
    }

    fn layout_into(&self, bounds: Rect, out: &mut Vec<(usize, Rect)>, depth: usize) {
        if depth > MAX_UI_DEPTH {
            return;
        }
        let my_index = out.len();
        let inner = bounds.inset(self.style.padding);
        let is_row = self.style.direction == FlexDirection::Row;
        let n = self.children.len() as f32;
        let gap_total = self.style.gap * (n - 1.0).max(0.0);

        // Intrinsic sizes along the main/cross axes.
        let child_main: Vec<f32> = self
            .children
            .iter()
            .map(|c| {
                let fixed = if is_row {
                    c.style.width
                } else {
                    c.style.height
                };
                fixed.unwrap_or(if is_row {
                    c.content_size.0
                } else {
                    c.content_size.1
                })
            })
            .collect();
        let fixed_total: f32 = self
            .children
            .iter()
            .zip(&child_main)
            .filter(|(c, _)| c.style.grow <= 0.0)
            .map(|(_, s)| *s)
            .sum();
        let grow_total: f32 = self.children.iter().map(|c| c.style.grow).sum();
        let main_avail = if is_row { inner.width } else { inner.height };
        let leftover = (main_avail - fixed_total - gap_total).max(0.0);
        let free = if grow_total > 0.0 { 0.0 } else { leftover };

        // Justify offset for the non-growing case.
        let used = fixed_total + gap_total + if grow_total > 0.0 { leftover } else { 0.0 };
        let spare = (main_avail - used).max(0.0);
        let (mut cursor, extra_gap) = match self.style.justify_content {
            JustifyContent::Start => (if is_row { inner.x } else { inner.y }, 0.0),
            JustifyContent::Center => (if is_row { inner.x } else { inner.y } + spare / 2.0, 0.0),
            JustifyContent::End => (if is_row { inner.x } else { inner.y } + spare, 0.0),
            JustifyContent::SpaceBetween => (
                if is_row { inner.x } else { inner.y },
                if n > 1.0 { spare / (n - 1.0) } else { 0.0 },
            ),
        };
        let _ = free;

        out.push((my_index, bounds));
        for (i, child) in self.children.iter().enumerate() {
            let main_size = if child.style.grow > 0.0 {
                child_main[i] + leftover * (child.style.grow / grow_total.max(1.0))
            } else {
                child_main[i]
            };
            let cross_avail = if is_row { inner.height } else { inner.width };
            let cross_fixed = if is_row {
                child.style.height
            } else {
                child.style.width
            };
            let cross_size = cross_fixed.unwrap_or_else(|| {
                let intrinsic = if is_row {
                    child.content_size.1
                } else {
                    child.content_size.0
                };
                match self.style.align_items {
                    AlignItems::Stretch => cross_avail.max(intrinsic),
                    _ => intrinsic,
                }
            });
            let cross_pos = if is_row { inner.y } else { inner.x };
            let cross_offset = match self.style.align_items {
                AlignItems::Start | AlignItems::Stretch => 0.0,
                AlignItems::Center => ((cross_avail - cross_size) / 2.0).max(0.0),
                AlignItems::End => (cross_avail - cross_size).max(0.0),
            };
            let rect = if is_row {
                Rect::new(cursor, cross_pos + cross_offset, main_size, cross_size)
            } else {
                Rect::new(cross_pos + cross_offset, cursor, cross_size, main_size)
            };
            cursor += main_size + self.style.gap + extra_gap;
            child.layout_into(rect, out, depth + 1);
        }
    }
}

// ---------------------------------------------------------------------------
// Widgets and draw commands
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Color(pub f32, pub f32, pub f32, pub f32);

impl Color {
    pub const TRANSPARENT: Self = Self(0.0, 0.0, 0.0, 0.0);
    pub const WHITE: Self = Self(1.0, 1.0, 1.0, 1.0);
    pub const BLACK: Self = Self(0.0, 0.0, 0.0, 1.0);

    pub fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, 1.0)
    }

    pub fn with_alpha(self, a: f32) -> Self {
        Self(self.0, self.1, self.2, a)
    }
}

/// Nine-slice sprite: corners keep their size, edges and center stretch.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NineSlice {
    pub border: Edges,
    pub texture: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub enum UiDrawCommand {
    /// Solid or textured rect (texture 0 = solid color fill).
    Rect {
        rect: Rect,
        color: Color,
        texture: u32,
    },
    /// Nine-slice panel.
    NineSlice {
        rect: Rect,
        slice: NineSlice,
        tint: Color,
    },
    /// Shaped text run.
    Text {
        layout: TextLayout,
        origin: (f32, f32),
        color: Color,
    },
    /// Image (texture id, uv rect).
    Image {
        rect: Rect,
        texture: u32,
        uv: Rect,
        tint: Color,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct UiStyle {
    pub background: Color,
    pub foreground: Color,
    pub accent: Color,
    pub text: Color,
    pub corner_radius: f32,
    pub font_size: f32,
    pub padding: Edges,
}

impl Default for UiStyle {
    fn default() -> Self {
        Self {
            background: Color::rgb(28, 28, 32),
            foreground: Color::rgb(48, 48, 56),
            accent: Color::rgb(80, 140, 255),
            text: Color::WHITE,
            corner_radius: 4.0,
            font_size: 16.0,
            padding: Edges::all(8.0),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Widget {
    Label { text: String },
    Button { text: String, enabled: bool },
    Checkbox { label: String, checked: bool },
    Slider { value: f32, min: f32, max: f32 },
    Progress { value: f32 },
    Panel { children: Vec<Widget> },
    Image { texture: u32, uv: Rect },
    Spacer { size: f32 },
}

impl Widget {
    /// Interaction result of a widget during one frame.
    pub fn is_focusable(&self) -> bool {
        matches!(
            self,
            Widget::Button { enabled: true, .. } | Widget::Checkbox { .. } | Widget::Slider { .. }
        )
    }

    fn content_size(&self, style: &UiStyle) -> (f32, f32) {
        let text_w = |s: &str| s.chars().count() as f32 * style.font_size * 0.55;
        match self {
            Widget::Label { text } => (text_w(text), style.font_size * 1.2),
            Widget::Button { text, .. } => (text_w(text) + 24.0, style.font_size + 16.0),
            Widget::Checkbox { label, .. } => {
                (style.font_size + 8.0 + text_w(label), style.font_size + 8.0)
            }
            Widget::Slider { .. } | Widget::Progress { .. } => (160.0, 20.0),
            Widget::Panel { .. } => (0.0, 0.0),
            Widget::Image { .. } => (64.0, 64.0),
            Widget::Spacer { size } => (*size, *size),
        }
    }
}

// ---------------------------------------------------------------------------
// UI context
// ---------------------------------------------------------------------------

/// Focus navigation results for the frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct UiEvents {
    pub activated: Option<usize>,
    pub toggled: Option<usize>,
    pub focus_changed: bool,
    pub scroll_delta: i32,
}

#[derive(Debug, Default)]
pub struct UiContext {
    pub focus: usize,
    pub hover: Option<usize>,
    focusable: Vec<usize>,
    pub events: UiEvents,
    pub scroll_offset: f32,
    pub style: UiStyle,
}

impl UiContext {
    pub fn new() -> Self {
        Self::default()
    }

    /// Process input edges for focus navigation (Tab/Shift-Tab, arrows,
    /// gamepad d-pad/left stick, Enter/Space activation) and pointer
    /// hover/clicks over the resolved widget rects.
    pub fn begin_frame(&mut self, input: &InputState, widget_rects: &[Rect], focusable: &[usize]) {
        self.events = UiEvents::default();
        self.focusable = focusable.to_vec();
        if self.focusable.is_empty() {
            // No focus targets, but scrolling still works (e.g. read-only
            // lists / text panels).
            self.apply_scroll(input);
            return;
        }
        let pos = self
            .focusable
            .iter()
            .position(|&w| w == self.focus)
            .unwrap_or(0);
        let mut next = pos;
        let forward = key_edge(input, KeyCode::Tab);
        let backward = key_edge(input, KeyCode::Tab); // reversed below by shift check
        let shift = input.key_down(KeyCode::ShiftLeft) || input.key_down(KeyCode::ShiftRight);
        let down = key_edge(input, KeyCode::ArrowDown) || key_edge(input, KeyCode::ArrowRight);
        let up = key_edge(input, KeyCode::ArrowUp) || key_edge(input, KeyCode::ArrowLeft);
        if down || (forward && !shift) {
            next = (pos + 1) % self.focusable.len();
        } else if up || (backward && shift) {
            next = (pos + self.focusable.len() - 1) % self.focusable.len();
        }
        let activate = key_edge(input, KeyCode::Enter)
            || key_edge(input, KeyCode::Space)
            || key_edge(input, KeyCode::NumpadEnter);
        if next != pos {
            self.focus = self.focusable[next];
            self.events.focus_changed = true;
        }
        let (mx, my) = input.mouse_position();
        self.hover = widget_rects
            .iter()
            .enumerate()
            .position(|(i, r)| focusable.contains(&i) && r.contains(mx, my));
        if let Some(h) = self.hover {
            if input.mouse_just_pressed(ferrum_input::MouseButton::Left) {
                self.focus = h;
                self.events.activated = Some(h);
            }
        }
        if activate {
            self.events.activated = Some(self.focus);
        }
        self.apply_scroll(input);
    }

    /// Scroll: mouse wheel (positive y = up) or PageDown/PageUp as one
    /// notch each; the offset never goes below zero.
    fn apply_scroll(&mut self, input: &InputState) {
        let (_, wheel_y) = input.mouse_wheel();
        let wheel_notch = if wheel_y > 0.0 {
            -1
        } else if wheel_y < 0.0 {
            1
        } else {
            0
        };
        let page = if key_edge(input, KeyCode::PageDown) {
            1
        } else if key_edge(input, KeyCode::PageUp) {
            -1
        } else {
            0
        };
        let notch = if wheel_notch != 0 { wheel_notch } else { page };
        if notch != 0 {
            self.events.scroll_delta = notch;
            self.scroll_offset = (self.scroll_offset + notch as f32 * 40.0).max(0.0);
        }
    }

    /// Build draw commands for a widget tree inside `bounds`.
    pub fn build(
        &mut self,
        widgets: &[Widget],
        bounds: Rect,
        fonts: &FontFamily,
    ) -> Vec<UiDrawCommand> {
        let mut commands = Vec::new();
        let mut nodes = Vec::new();
        let mut flat = Vec::new();
        for (i, w) in widgets.iter().enumerate() {
            flat.push(i);
            let (cw, ch) = w.content_size(&self.style);
            nodes.push(
                LayoutNode::new(LayoutStyle {
                    direction: FlexDirection::Column,
                    padding: self.style.padding,
                    gap: 4.0,
                    align_items: AlignItems::Stretch,
                    ..LayoutStyle::default()
                })
                .with_content_size(cw, ch),
            );
        }
        let root = LayoutNode {
            style: LayoutStyle {
                direction: FlexDirection::Column,
                gap: 4.0,
                ..LayoutStyle::default()
            },
            children: nodes,
            content_size: (bounds.width, bounds.height),
        };
        let resolved = root.layout(bounds);
        // resolved[0] is the root; children follow depth-first.
        for (order, (_, rect)) in resolved.iter().enumerate().skip(1) {
            let idx = flat[order - 1];
            let widget = &widgets[idx];
            let hovered = self.hover == Some(idx);
            let focused = self.focus == idx;
            self.draw_widget(widget, *rect, hovered, focused, fonts, &mut commands);
        }
        commands
    }

    #[allow(clippy::too_many_arguments)] // widget + geometry + style state
    fn draw_widget(
        &self,
        widget: &Widget,
        rect: Rect,
        hovered: bool,
        focused: bool,
        fonts: &FontFamily,
        out: &mut Vec<UiDrawCommand>,
    ) {
        self.draw_widget_at(widget, rect, hovered, focused, fonts, out, 0);
    }

    #[allow(clippy::too_many_arguments)] // recursive form of draw_widget
    fn draw_widget_at(
        &self,
        widget: &Widget,
        rect: Rect,
        hovered: bool,
        focused: bool,
        fonts: &FontFamily,
        out: &mut Vec<UiDrawCommand>,
        depth: usize,
    ) {
        if depth > MAX_UI_DEPTH {
            return;
        }
        let s = &self.style;
        let text_format = TextFormat {
            size: s.font_size,
            align: Align::Left,
            ..TextFormat::default()
        };
        match widget {
            Widget::Label { text } => {
                let layout = layout_text(fonts, text, &text_format);
                out.push(UiDrawCommand::Text {
                    layout,
                    origin: (rect.x, rect.y),
                    color: s.text,
                });
            }
            Widget::Button { text, enabled } => {
                let bg = if !enabled {
                    s.foreground.with_alpha(0.4)
                } else if focused {
                    s.accent
                } else if hovered {
                    s.accent.with_alpha(0.7)
                } else {
                    s.foreground
                };
                out.push(UiDrawCommand::Rect {
                    rect,
                    color: bg,
                    texture: 0,
                });
                let layout = layout_text(fonts, text, &text_format);
                let ox = rect.x + (rect.width - layout.width) / 2.0;
                let oy = rect.y + (rect.height - layout.height) / 2.0;
                out.push(UiDrawCommand::Text {
                    layout,
                    origin: (ox, oy),
                    color: if *enabled {
                        s.text
                    } else {
                        s.text.with_alpha(0.4)
                    },
                });
            }
            Widget::Checkbox { label, checked } => {
                let box_rect = Rect::new(rect.x, rect.y, s.font_size, s.font_size);
                out.push(UiDrawCommand::Rect {
                    rect: box_rect,
                    color: if focused { s.accent } else { s.foreground },
                    texture: 0,
                });
                if *checked {
                    let inner = box_rect.inset(Edges::all(4.0));
                    out.push(UiDrawCommand::Rect {
                        rect: inner,
                        color: s.accent,
                        texture: 0,
                    });
                }
                let layout = layout_text(fonts, label, &text_format);
                out.push(UiDrawCommand::Text {
                    layout,
                    origin: (box_rect.right() + 8.0, rect.y),
                    color: s.text,
                });
            }
            Widget::Slider { value, min, max } => {
                let track = Rect::new(rect.x, rect.y + rect.height / 2.0 - 2.0, rect.width, 4.0);
                out.push(UiDrawCommand::Rect {
                    rect: track,
                    color: s.foreground,
                    texture: 0,
                });
                let t = ((value - min) / (max - min).max(f32::EPSILON)).clamp(0.0, 1.0);
                let filled = Rect::new(track.x, track.y, track.width * t, track.height);
                out.push(UiDrawCommand::Rect {
                    rect: filled,
                    color: if focused {
                        s.accent
                    } else {
                        s.accent.with_alpha(0.7)
                    },
                    texture: 0,
                });
                let knob = Rect::new(
                    track.x + track.width * t - 6.0,
                    rect.y + rect.height / 2.0 - 6.0,
                    12.0,
                    12.0,
                );
                out.push(UiDrawCommand::Rect {
                    rect: knob,
                    color: s.text,
                    texture: 0,
                });
            }
            Widget::Progress { value } => {
                let bg = Rect::new(rect.x, rect.y + rect.height / 2.0 - 4.0, rect.width, 8.0);
                out.push(UiDrawCommand::Rect {
                    rect: bg,
                    color: s.foreground,
                    texture: 0,
                });
                let fill = Rect::new(bg.x, bg.y, bg.width * value.clamp(0.0, 1.0), bg.height);
                out.push(UiDrawCommand::Rect {
                    rect: fill,
                    color: s.accent,
                    texture: 0,
                });
            }
            Widget::Panel { children } => {
                out.push(UiDrawCommand::Rect {
                    rect,
                    color: s.background,
                    texture: 0,
                });
                let mut y = rect.y + s.padding.top;
                for child in children {
                    let (cw, ch) = child.content_size(s);
                    let child_rect = Rect::new(
                        rect.x + s.padding.left,
                        y,
                        (rect.width - s.padding.left - s.padding.right).max(cw),
                        ch,
                    );
                    self.draw_widget_at(child, child_rect, false, false, fonts, out, depth + 1);
                    y += ch + 4.0;
                }
            }
            Widget::Image { texture, uv } => {
                out.push(UiDrawCommand::Image {
                    rect,
                    texture: *texture,
                    uv: *uv,
                    tint: s.text,
                });
            }
            Widget::Spacer { .. } => {}
        }
    }
}

fn key_edge(input: &InputState, key: KeyCode) -> bool {
    input.key_just_pressed(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style_row() -> LayoutStyle {
        LayoutStyle {
            direction: FlexDirection::Row,
            gap: 10.0,
            padding: Edges::all(5.0),
            ..LayoutStyle::default()
        }
    }

    #[test]
    fn flex_row_places_children_with_gap_and_padding() {
        let root = LayoutNode::new(style_row())
            .child(LayoutNode::new(LayoutStyle {
                width: Some(30.0),
                height: Some(20.0),
                ..LayoutStyle::default()
            }))
            .child(LayoutNode::new(LayoutStyle {
                width: Some(50.0),
                height: Some(20.0),
                ..LayoutStyle::default()
            }));
        let rects = root.layout(Rect::new(0.0, 0.0, 200.0, 100.0));
        assert_eq!(rects[0].1, Rect::new(0.0, 0.0, 200.0, 100.0));
        let first = rects[1].1;
        let second = rects[2].1;
        assert_eq!(first.x, 5.0);
        assert_eq!(second.x, 5.0 + 30.0 + 10.0);
        assert_eq!(first.width, 30.0);
        assert_eq!(first.height, 20.0);
    }

    #[test]
    fn flex_grow_shares_leftover_space() {
        let root = LayoutNode::new(style_row())
            .child(LayoutNode::new(LayoutStyle {
                grow: 1.0,
                height: Some(10.0),
                ..LayoutStyle::default()
            }))
            .child(LayoutNode::new(LayoutStyle {
                grow: 3.0,
                height: Some(10.0),
                ..LayoutStyle::default()
            }));
        let rects = root.layout(Rect::new(0.0, 0.0, 210.0, 50.0));
        // Inner width 200, gap 10 -> leftover 190 split 1:3.
        let a = rects[1].1.width;
        let b = rects[2].1.width;
        assert!((a - 47.5).abs() < 0.01, "a={a}");
        assert!((b - 142.5).abs() < 0.01, "b={b}");
        assert!((a + b + 10.0 - 200.0).abs() < 0.01);
    }

    #[test]
    fn center_and_space_between_alignment() {
        let root = LayoutNode::new(LayoutStyle {
            justify_content: JustifyContent::SpaceBetween,
            ..style_row()
        })
        .child(LayoutNode::new(LayoutStyle {
            width: Some(10.0),
            height: Some(10.0),
            ..LayoutStyle::default()
        }))
        .child(LayoutNode::new(LayoutStyle {
            width: Some(10.0),
            height: Some(10.0),
            ..LayoutStyle::default()
        }));
        let rects = root.layout(Rect::new(0.0, 0.0, 200.0, 50.0));
        assert_eq!(rects[1].1.x, 5.0);
        // Last child ends at the right inner edge.
        assert!((rects[2].1.right() - 195.0).abs() < 0.01);

        let centered = LayoutNode::new(LayoutStyle {
            justify_content: JustifyContent::Center,
            ..style_row()
        })
        .child(LayoutNode::new(LayoutStyle {
            width: Some(20.0),
            height: Some(10.0),
            ..LayoutStyle::default()
        }));
        let rects = centered.layout(Rect::new(0.0, 0.0, 200.0, 50.0));
        // Inner width 190, child 20 -> offset (190-20)/2 = 85 + padding 5.
        assert!((rects[1].1.x - 90.0).abs() < 0.01);
    }

    #[test]
    fn column_direction_and_align_center() {
        let root = LayoutNode::new(LayoutStyle {
            direction: FlexDirection::Column,
            align_items: AlignItems::Center,
            gap: 4.0,
            ..LayoutStyle::default()
        })
        .child(LayoutNode::new(LayoutStyle {
            width: Some(20.0),
            height: Some(10.0),
            ..LayoutStyle::default()
        }))
        .child(LayoutNode::new(LayoutStyle {
            width: Some(20.0),
            height: Some(10.0),
            ..LayoutStyle::default()
        }));
        let rects = root.layout(Rect::new(0.0, 0.0, 100.0, 100.0));
        assert_eq!(rects[1].1.y, 0.0);
        assert_eq!(rects[2].1.y, 14.0);
        // Centered horizontally: (100-20)/2.
        assert!((rects[1].1.x - 40.0).abs() < 0.01);
    }

    fn test_font() -> FontFamily {
        // Tiny synthetic font is overkill: reuse Arial from the text
        // crate's fixture when present, else an empty family still lays
        // out widgets (text runs are empty but commands are emitted).
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../ferrum-text/tests/fixtures/arial.ttf.b64"
        );
        match std::fs::read_to_string(path) {
            Ok(b64) => {
                let table: Vec<i8> = (0..128)
                    .map(|c| match c as u8 {
                        b'A'..=b'Z' => (c as u8 - b'A') as i8,
                        b'a'..=b'z' => (c as u8 - b'a' + 26) as i8,
                        b'0'..=b'9' => (c as u8 - b'0' + 52) as i8,
                        b'+' => 62,
                        b'/' => 63,
                        _ => -1,
                    })
                    .collect();
                let mut out = Vec::new();
                let (mut acc, mut bits) = (0u32, 0);
                for &c in b64.as_bytes() {
                    if c == b'=' {
                        break;
                    }
                    let v = table[c as usize];
                    if v < 0 {
                        continue;
                    }
                    acc = (acc << 6) | v as u32;
                    bits += 6;
                    if bits >= 8 {
                        bits -= 8;
                        out.push((acc >> bits) as u8);
                    }
                }
                let mut family = FontFamily::new("Arial");
                if let Ok(face) = ferrum_text::FontFace::from_bytes(out, 0) {
                    family.add_face(face);
                }
                family
            }
            Err(_) => FontFamily::new("none"),
        }
    }

    #[test]
    fn build_emits_widget_draw_commands() {
        let fonts = test_font();
        let mut ctx = UiContext::new();
        let widgets = vec![
            Widget::Label {
                text: "Score".into(),
            },
            Widget::Button {
                text: "Play".into(),
                enabled: true,
            },
            Widget::Checkbox {
                label: "Sound".into(),
                checked: true,
            },
            Widget::Slider {
                value: 0.5,
                min: 0.0,
                max: 1.0,
            },
            Widget::Progress { value: 0.25 },
        ];
        let cmds = ctx.build(&widgets, Rect::new(0.0, 0.0, 320.0, 480.0), &fonts);
        let rects = cmds
            .iter()
            .filter(|c| matches!(c, UiDrawCommand::Rect { .. }))
            .count();
        let texts = cmds
            .iter()
            .filter(|c| matches!(c, UiDrawCommand::Text { .. }))
            .count();
        assert!(rects >= 4, "rect commands: {rects}");
        assert_eq!(texts, 3, "label + button + checkbox texts");
        // Widgets stack vertically.
        let button_rect = cmds
            .iter()
            .find_map(|c| match c {
                UiDrawCommand::Rect { rect, .. } if rect.width > 40.0 => Some(*rect),
                _ => None,
            })
            .expect("button rect");
        assert!(button_rect.y > 0.0, "button is below the label");
    }

    #[test]
    fn focus_navigation_and_activation() {
        let mut ctx = UiContext::new();
        let rects = vec![
            Rect::new(0.0, 0.0, 100.0, 20.0),
            Rect::new(0.0, 30.0, 100.0, 20.0),
            Rect::new(0.0, 60.0, 100.0, 20.0),
        ];
        let focusable = [0, 1, 2];
        let mut input = InputState::new(ferrum_input::InputMap::new());
        ctx.begin_frame(&input, &rects, &focusable);
        assert_eq!(ctx.focus, 0);
        input.on_key_event(KeyCode::Tab, true);
        ctx.begin_frame(&input, &rects, &focusable);
        assert_eq!(ctx.focus, 1);
        assert!(ctx.events.focus_changed);
        input.begin_frame();
        input.on_key_event(KeyCode::ArrowDown, true);
        ctx.begin_frame(&input, &rects, &focusable);
        assert_eq!(ctx.focus, 2);
        // A key edge requires a release first: holding does not re-fire.
        input.begin_frame();
        input.on_key_event(KeyCode::ArrowDown, false);
        input.on_key_event(KeyCode::ArrowDown, true);
        ctx.begin_frame(&input, &rects, &focusable);
        assert_eq!(ctx.focus, 0, "wraps around");
        input.begin_frame();
        input.on_key_event(KeyCode::ArrowDown, false);
        input.on_key_event(KeyCode::Enter, true);
        ctx.begin_frame(&input, &rects, &focusable);
        assert_eq!(ctx.events.activated, Some(0));
        // Hover then click activates that widget.
        input.begin_frame();
        input.on_key_event(KeyCode::Enter, false);
        input.on_cursor_moved(50.0, 40.0);
        input.on_mouse_button(ferrum_input::MouseButton::Left, true);
        ctx.begin_frame(&input, &rects, &focusable);
        assert_eq!(ctx.events.activated, Some(1));
        assert_eq!(ctx.hover, Some(1));
    }

    #[test]
    fn mouse_wheel_scrolls_and_clamps() {
        let mut ctx = UiContext::new();
        let rects = [Rect::new(0.0, 0.0, 100.0, 20.0)];
        let focusable = [0];
        let mut input = InputState::new(ferrum_input::InputMap::new());
        input.on_mouse_wheel(0.0, -1.0); // wheel down
        ctx.begin_frame(&input, &rects, &focusable);
        assert_eq!(ctx.events.scroll_delta, 1);
        assert_eq!(ctx.scroll_offset, 40.0);
        input.begin_frame();
        input.on_mouse_wheel(0.0, 1.0); // wheel up
        ctx.begin_frame(&input, &rects, &focusable);
        assert_eq!(ctx.events.scroll_delta, -1);
        assert_eq!(ctx.scroll_offset, 0.0);
        input.begin_frame();
        input.on_mouse_wheel(0.0, 1.0); // up again: clamps at zero
        ctx.begin_frame(&input, &rects, &focusable);
        assert_eq!(ctx.scroll_offset, 0.0);
    }

    #[test]
    fn deeply_nested_panels_do_not_overflow() {
        let mut ctx = UiContext::new();
        let mut widget = Widget::Label {
            text: "leaf".into(),
        };
        for _ in 0..500 {
            widget = Widget::Panel {
                children: vec![widget],
            };
        }
        let fonts = FontFamily::new("none");
        let commands = ctx.build(
            &[widget],
            Rect::new(0.0, 0.0, 320.0, 240.0),
            &fonts,
        );
        // The tree is capped, not crashed.
        assert!(commands.len() <= MAX_UI_DEPTH + 2, "{}", commands.len());
    }

    #[test]
    fn wheel_scrolls_without_focusable_widgets() {
        let mut ctx = UiContext::new();
        let mut input = InputState::new(ferrum_input::InputMap::new());
        input.on_mouse_wheel(0.0, -1.0);
        ctx.begin_frame(&input, &[], &[]);
        assert_eq!(ctx.events.scroll_delta, 1);
        assert_eq!(ctx.scroll_offset, 40.0);
    }

    #[test]
    fn disabled_button_is_not_focusable() {
        assert!(
            !Widget::Button {
                text: "x".into(),
                enabled: false
            }
            .is_focusable()
        );
        assert!(
            Widget::Button {
                text: "x".into(),
                enabled: true
            }
            .is_focusable()
        );
        assert!(!Widget::Label { text: "x".into() }.is_focusable());
    }

    #[test]
    fn rect_math_and_edges() {
        let r = Rect::new(10.0, 20.0, 100.0, 50.0);
        assert!(r.contains(10.0, 20.0));
        assert!(r.contains(110.0, 70.0));
        assert!(!r.contains(111.0, 70.0));
        let inner = r.inset(Edges::symmetric(5.0, 2.0));
        assert_eq!(inner, Rect::new(15.0, 22.0, 90.0, 46.0));
    }
}
