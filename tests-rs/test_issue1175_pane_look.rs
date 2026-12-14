// #1175: the client draws a pane with its own window-style /
// window-active-style and its border with its own pane-border-style /
// pane-active-border-style (crate::pane_look), as tmux does from
// wp->options (tty.c tty_style_changed, window-border.c).

use super::*;

use crate::layout::LayoutJson;
use ratatui::backend::TestBackend;
use ratatui::style::Color;
use ratatui::Terminal;

fn leaf(id: usize, active: bool, cols: u16) -> serde_json::Value {
    serde_json::json!({
        "type": "leaf", "id": id, "rows": 5, "cols": cols, "cursor_row": 0, "cursor_col": 0,
        "active": active, "copy_mode": false, "scroll_offset": 0,
        "sel_start_row": null, "sel_start_col": null, "sel_end_row": null, "sel_end_col": null,
    })
}

/// %1 | %2 side by side in 21x5, %2 active; or three panes when `three`.
fn layout(three: bool) -> LayoutJson {
    let children = if three {
        vec![leaf(1, false, 6), leaf(2, true, 6), leaf(3, false, 7)]
    } else {
        vec![leaf(1, false, 10), leaf(2, true, 10)]
    };
    let sizes: Vec<u16> = if three { vec![33, 33, 34] } else { vec![50, 50] };
    serde_json::from_value(serde_json::json!({
        "type": "split", "kind": "Horizontal", "sizes": sizes, "children": children,
    }))
    .unwrap()
}

fn draw(root: &LayoutJson, indicators: PaneBorderIndicators) -> ratatui::buffer::Buffer {
    let backend = TestBackend::new(21, 5);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| {
            let area = Rect::new(0, 0, 21, 5);
            let active_rect = crate::client::compute_active_rect_json(root, area);
            let bchars = crate::border_lines::border_chars("single");
            crate::client::render_layout_json(
                frame, root, area, false,
                Style::default().fg(Color::DarkGray),
                Style::default().fg(Color::Green),
                false, Color::Reset, active_rect, "", false, "off", "",
                if matches!(root, LayoutJson::Split { children, .. } if children.len() == 3) { 3 } else { 2 },
                bchars, None, WindowContentStyles::default(), indicators,
            );
            let bc = bchars.unwrap();
            recolor_borders(frame.buffer_mut(), root, area, false, bc.vertical, bc.horizontal, indicators, false);
        })
        .unwrap();
    terminal.backend().buffer().clone()
}

fn wire(json: serde_json::Value) -> Vec<PaneLookWire> {
    serde_json::from_value(json).unwrap()
}

#[test]
fn the_wire_form_reads_every_field() {
    let w = wire(serde_json::json!([{"id": 3, "s": "bg=red", "as": "bg=blue", "b": "fg=red", "ab": "fg=blue"}]));
    assert_eq!(w[0], PaneLookWire {
        id: 3,
        s: Some("bg=red".into()),
        active: Some("bg=blue".into()),
        b: Some("fg=red".into()),
        ab: Some("fg=blue".into()),
    });
}

#[test]
fn a_pane_draws_its_content_with_its_own_window_style() {
    set_frame(&wire(serde_json::json!([{"id": 1, "s": "bg=red"}, {"id": 2, "as": "bg=blue"}])), false);
    let buf = draw(&layout(false), PaneBorderIndicators::Colour);
    // %1 occupies columns 0..10, %2 columns 11..21.
    assert_eq!(buf[(3, 2)].bg, Color::Red, "%1 own window-style");
    assert_eq!(buf[(15, 2)].bg, Color::Blue, "%2 (active) own window-active-style");
    // With no looks the same frame draws no background.
    set_frame(&[], false);
    let buf = draw(&layout(false), PaneBorderIndicators::Colour);
    assert_eq!(buf[(3, 2)].bg, Color::Reset);
    assert_eq!(buf[(15, 2)].bg, Color::Reset);
}

#[test]
fn a_panes_own_active_style_goes_over_its_own_style_only_while_active() {
    let base = WindowContentStyles::default();
    let look = PaneLook::parse(&PaneLookWire { id: 1, s: Some("bg=red".into()), active: None, b: None, ab: None });
    let styles = look.content_styles(base, false);
    assert_eq!(styles.for_pane(false).and_then(|s| s.bg), Some(Color::Red));
    // Active with no window-active-style anywhere: its own window-style shows.
    assert_eq!(styles.for_pane(true).and_then(|s| s.bg), Some(Color::Red));
    // A focused float: no tiled pane is active, the inactive pair is used.
    let look = PaneLook::parse(&PaneLookWire { id: 1, s: Some("bg=red".into()), active: Some("bg=blue".into()), b: None, ab: None });
    assert_eq!(look.content_styles(base, true).for_pane(true).and_then(|s| s.bg), Some(Color::Red));
    assert_eq!(look.content_styles(base, false).for_pane(true).and_then(|s| s.bg), Some(Color::Blue));
}

#[test]
fn two_panes_in_colour_mode_each_own_their_half_of_the_separator() {
    set_frame(&wire(serde_json::json!([{"id": 1, "b": "fg=magenta"}, {"id": 2, "ab": "fg=cyan"}])), false);
    let buf = draw(&layout(false), PaneBorderIndicators::Colour);
    // The separator is column 10; rows 0..2 are %1's half, 2..5 %2's.
    assert_eq!(buf[(10, 0)].fg, Color::Magenta, "inactive %1 half: its own pane-border-style");
    assert_eq!(buf[(10, 4)].fg, Color::Cyan, "active %2 half: its own pane-active-border-style");
    set_frame(&[], false);
    let buf = draw(&layout(false), PaneBorderIndicators::Colour);
    assert_eq!(buf[(10, 0)].fg, Color::DarkGray);
    assert_eq!(buf[(10, 4)].fg, Color::Green);
}

#[test]
fn a_cell_touching_the_active_pane_is_the_active_panes() {
    // %1 | %2 (active) | %3. The separator between %1 and %2 touches the
    // active pane, so %1's own pane-border-style does not take it; the one
    // between %2 and %3 is %2's too. %3's own style shows nowhere, and the
    // active pane's own active style shows on both.
    set_frame(&wire(serde_json::json!([{"id": 1, "b": "fg=magenta"}, {"id": 2, "ab": "fg=cyan"}, {"id": 3, "b": "fg=yellow"}])), false);
    let root = layout(true);
    let buf = draw(&root, PaneBorderIndicators::Arrows);
    let mut seps = Vec::new();
    for x in 0..21u16 {
        if buf[(x, 2)].symbol() == "\u{2502}" {
            seps.push(x);
        }
    }
    assert_eq!(seps.len(), 2, "two separators: {:?}", seps);
    for x in seps {
        assert_eq!(buf[(x, 2)].fg, Color::Cyan, "separator at {}", x);
    }
}

#[test]
fn a_cell_touching_no_active_pane_takes_a_touching_panes_own_style() {
    // %2 is no longer active in this layout: %1 active, %2 and %3 not. The
    // %2|%3 separator touches no active pane, so it is %2's (first in
    // layout order with a style of its own).
    let root: LayoutJson = serde_json::from_value(serde_json::json!({
        "type": "split", "kind": "Horizontal", "sizes": [33, 33, 34],
        "children": [leaf(1, true, 6), leaf(2, false, 6), leaf(3, false, 7)],
    })).unwrap();
    set_frame(&wire(serde_json::json!([{"id": 2, "b": "fg=magenta"}])), false);
    let buf = draw(&root, PaneBorderIndicators::Arrows);
    let seps: Vec<u16> = (0..21u16).filter(|&x| buf[(x, 2)].symbol() == "\u{2502}").collect();
    assert_eq!(seps.len(), 2);
    assert_eq!(buf[(seps[0], 2)].fg, Color::Green, "%1|%2 touches the active %1");
    assert_eq!(buf[(seps[1], 2)].fg, Color::Magenta, "%2|%3: %2's own pane-border-style");
}

#[test]
fn the_label_takes_its_panes_own_border_style() {
    set_frame(&wire(serde_json::json!([{"id": 1, "b": "fg=magenta"}, {"id": 2, "ab": "fg=cyan"}])), false);
    let border = Style::default().fg(Color::DarkGray);
    let active = Style::default().fg(Color::Green);
    assert_eq!(label_style(1, false, border, active).fg, Some(Color::Magenta));
    assert_eq!(label_style(2, true, border, active).fg, Some(Color::Cyan));
    assert_eq!(label_style(3, true, border, active).fg, Some(Color::Green));
    set_frame(&[], false);
    assert_eq!(label_style(1, false, border, active).fg, Some(Color::DarkGray));
}
