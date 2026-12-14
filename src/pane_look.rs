//! The client's half of pane scoped drawing options (#1175, the server's half
//! is crate::pane_style).
//!
//! A frame carries `pane_looks` only for tiled panes of the shown window that
//! have a `window-style`, `window-active-style`, `pane-border-style` or
//! `pane-active-border-style` of their own or from their window, already
//! expanded for the pane. The renderer reads them here by pane id:
//!
//! * the pane's content is drawn with its own pair of content styles, as
//!   tmux's `tty_style_changed` caches them per pane (tty.c);
//! * its border label is drawn with its own border style;
//! * a separator cell is drawn with the style of the pane that owns it. tmux
//!   gives a border cell to the active pane when the cell touches it, so it
//!   takes the active pane's `pane-active-border-style`; any other cell takes
//!   the `pane-border-style` of a pane it touches (window-border.c
//!   `window_pane_get_border_style`). With `pane-border-indicators colour` and
//!   two panes, each half of the separator belongs to the pane on that side.
//!
//! An ordinary frame has none, and then nothing here runs: the table is empty
//! and every lookup returns at once.

use std::cell::RefCell;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;

use crate::client::WindowContentStyles;
use crate::layout::LayoutJson;
use crate::pane_border::PaneBorderIndicators;

/// One entry of a frame's `pane_looks`, as the server writes it.
#[derive(serde::Deserialize, Clone, Debug, Default, PartialEq)]
pub(crate) struct PaneLookWire {
    pub id: usize,
    /// `window-style`.
    #[serde(default)]
    pub s: Option<String>,
    /// `window-active-style`.
    #[serde(default, rename = "as")]
    pub active: Option<String>,
    /// `pane-border-style`.
    #[serde(default)]
    pub b: Option<String>,
    /// `pane-active-border-style`.
    #[serde(default)]
    pub ab: Option<String>,
}

/// A [`PaneLookWire`] parsed for drawing.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct PaneLook {
    pub id: usize,
    /// `window-style` and its `dim=N`.
    pub style: Option<(Style, u8)>,
    /// `window-active-style` and its `dim=N`.
    pub active_style: Option<(Style, u8)>,
    pub border: Option<Style>,
    pub active_border: Option<Style>,
}

impl PaneLook {
    pub(crate) fn parse(wire: &PaneLookWire) -> Self {
        let content = |raw: &Option<String>| {
            raw.as_deref().map(|raw| {
                let style = if raw.is_empty() { Style::default() } else { crate::style::parse_tmux_style(raw) };
                (style, crate::style::parse_style_dim(raw))
            })
        };
        Self {
            id: wire.id,
            style: content(&wire.s),
            active_style: content(&wire.active),
            border: wire.b.as_deref().map(|raw| {
                crate::client::parse_pane_border_colors(Some(raw), crate::client::pane_border_default_style(false))
            }),
            active_border: wire.ab.as_deref().map(|raw| {
                crate::client::parse_pane_border_colors(Some(raw), crate::client::pane_border_default_style(true))
            }),
        }
    }

    /// The content styles this pane draws with. `base` is what every other
    /// tiled pane gets; with a floating pane focused no tiled pane is active,
    /// so the active pair is the inactive one (`for_tiled_panes`).
    pub(crate) fn content_styles(&self, base: WindowContentStyles, float_focused: bool) -> WindowContentStyles {
        if self.style.is_none() && self.active_style.is_none() {
            return base;
        }
        let (inactive, inactive_dim) = match self.style {
            Some((style, dim)) => (Some(style), dim),
            None => (base.inactive, base.inactive_dim),
        };
        let (active, active_dim) = if float_focused {
            (inactive, inactive_dim)
        } else {
            match self.active_style {
                Some((style, dim)) => (Some(style), dim),
                None => (base.active, base.active_dim),
            }
        };
        WindowContentStyles { inactive, active, inactive_dim, active_dim }
    }

    fn has_border(&self) -> bool {
        self.border.is_some() || self.active_border.is_some()
    }
}

#[derive(Default)]
struct Frame {
    looks: Vec<PaneLook>,
    float_focused: bool,
}

thread_local! {
    /// The current frame's looks. Thread local for the same reason as
    /// FRAME_HYPERLINKS: the client renders on one thread, and the recursive
    /// `render_layout_json` needs no extra parameter.
    static FRAME: RefCell<Frame> = RefCell::new(Frame::default());
}

/// Install the looks of the frame about to be drawn.
pub(crate) fn set_frame(wire: &[PaneLookWire], float_focused: bool) {
    FRAME.with(|frame| {
        let mut frame = frame.borrow_mut();
        frame.looks.clear();
        frame.looks.extend(wire.iter().map(PaneLook::parse));
        frame.float_focused = float_focused;
    });
}

/// The look of pane `id` in the current frame, if it has one.
pub(crate) fn look(id: usize) -> Option<PaneLook> {
    FRAME.with(|frame| frame.borrow().looks.iter().find(|look| look.id == id).copied())
}

/// The content styles pane `id` draws with.
pub(crate) fn content_styles(id: usize, base: WindowContentStyles) -> WindowContentStyles {
    FRAME.with(|frame| {
        let frame = frame.borrow();
        match frame.looks.iter().find(|look| look.id == id) {
            Some(look) => look.content_styles(base, frame.float_focused),
            None => base,
        }
    })
}

/// The style pane `id`'s border label is drawn with.
pub(crate) fn label_style(id: usize, active: bool, border: Style, active_border: Style) -> Style {
    match look(id) {
        Some(look) if active => look.active_border.unwrap_or(active_border),
        Some(look) => look.border.unwrap_or(border),
        None if active => active_border,
        None => border,
    }
}

/// Every tiled leaf of `node` drawn in `area`: (pane id, rect, active).
pub(crate) fn leaf_rects(node: &LayoutJson, area: Rect, zoomed: bool, out: &mut Vec<(usize, Rect, bool)>) {
    match node {
        LayoutJson::Leaf { id, active, .. } => out.push((*id, area, *active)),
        LayoutJson::Split { kind, sizes, children } => {
            let sizes: Vec<u16> = if sizes.len() == children.len() {
                sizes.clone()
            } else {
                vec![(100 / children.len().max(1)) as u16; children.len()]
            };
            if zoomed {
                if let Some(i) = sizes.iter().position(|&s| s != 0) {
                    if let Some(child) = children.get(i) {
                        leaf_rects(child, area, zoomed, out);
                    }
                }
                return;
            }
            let rects = crate::tree::split_with_gaps(kind == "Horizontal", &sizes, area);
            for (child, rect) in children.iter().zip(rects) {
                leaf_rects(child, rect, zoomed, out);
            }
        }
    }
}

/// Which leaves a separator cell at (x, y) touches, in layout order.
fn touching(leaves: &[(usize, Rect, bool)], x: u16, y: u16) -> impl Iterator<Item = &(usize, Rect, bool)> {
    leaves.iter().filter(move |(_, r, _)| {
        let right = r.x.saturating_add(r.width);
        let bottom = r.y.saturating_add(r.height);
        let side = (x == right || x.checked_add(1) == Some(r.x)) && y >= r.y && y < bottom;
        let edge = (y == bottom || y.checked_add(1) == Some(r.y)) && x >= r.x && x < right;
        side || edge
    })
}

/// Give each separator cell next to a pane with a border style of its own
/// that style, by the owner rule in the module comment. `vertical` and
/// `horizontal` are the separator glyphs; junctions are left as they are.
#[allow(clippy::too_many_arguments)]
pub(crate) fn recolor_borders(
    buf: &mut Buffer,
    root: &LayoutJson,
    area: Rect,
    zoomed: bool,
    vertical: char,
    horizontal: char,
    indicators: PaneBorderIndicators,
    float_focused: bool,
) {
    let looks: Vec<PaneLook> = FRAME.with(|frame| {
        frame.borrow().looks.iter().filter(|look| look.has_border()).copied().collect()
    });
    if looks.is_empty() || zoomed {
        return;
    }
    let mut leaves = Vec::new();
    leaf_rects(root, area, zoomed, &mut leaves);
    let halves = leaves.len() == 2 && indicators.uses_colour();
    let highlight = indicators.highlights_active() && !float_focused;
    let width = buf.area.width as usize;
    for (_, rect, _) in leaves.iter().filter(|(id, _, _)| looks.iter().any(|l| l.id == *id)) {
        // The cells around this pane: its right and left columns, its bottom
        // and top rows.
        let right = rect.x.saturating_add(rect.width);
        let bottom = rect.y.saturating_add(rect.height);
        let mut cells: Vec<(u16, u16, bool)> = Vec::new();
        for y in rect.y..bottom {
            cells.push((right, y, true));
            if let Some(left) = rect.x.checked_sub(1) {
                cells.push((left, y, true));
            }
        }
        for x in rect.x..right {
            cells.push((x, bottom, false));
            if let Some(top) = rect.y.checked_sub(1) {
                cells.push((x, top, false));
            }
        }
        for (x, y, is_vertical) in cells {
            if x < buf.area.x || y < buf.area.y || x >= buf.area.x + buf.area.width || y >= buf.area.y + buf.area.height {
                continue;
            }
            let idx = (y - buf.area.y) as usize * width + (x - buf.area.x) as usize;
            let Some(cell) = buf.content.get(idx) else { continue };
            let glyph = if is_vertical { vertical } else { horizontal };
            let mut utf8 = [0u8; 4];
            if cell.symbol() != glyph.encode_utf8(&mut utf8) {
                continue;
            }
            let owners: Vec<&(usize, Rect, bool)> = touching(&leaves, x, y).collect();
            let owner = if halves {
                // Each half of the one separator belongs to the pane beside it.
                let mid = if is_vertical { area.y + area.height / 2 } else { area.x + area.width / 2 };
                let first = if is_vertical { y < mid } else { x < mid };
                owners.iter().copied().min_by_key(|(_, r, _)| if is_vertical { r.x } else { r.y })
                    .filter(|_| first)
                    .or_else(|| owners.iter().copied().max_by_key(|(_, r, _)| if is_vertical { r.x } else { r.y }))
            } else if highlight {
                owners.iter().copied().find(|(_, _, active)| *active)
                    .or_else(|| owners.iter().copied().find(|(id, _, _)| looks.iter().any(|l| l.id == *id && l.border.is_some())))
            } else {
                owners.iter().copied().find(|(id, _, _)| looks.iter().any(|l| l.id == *id && l.border.is_some()))
            };
            let Some(&(owner_id, _, owner_active)) = owner else { continue };
            let Some(look) = looks.iter().find(|l| l.id == owner_id) else { continue };
            let style = if owner_active && (highlight || halves) { look.active_border } else { look.border };
            if let Some(style) = style {
                buf.content[idx].set_style(style);
            }
        }
    }
}

#[cfg(test)]
#[path = "../tests-rs/test_issue1175_pane_look.rs"]
mod tests;
