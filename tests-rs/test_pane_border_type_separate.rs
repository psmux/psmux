// Feature: pane-border-type separate — every tiled pane gets its own box.
//
// tmux (layout.c `layout_apply_borders`) takes each pane's left and top row
// for its box, and also the right and bottom row on the window edge. psmux
// lays the cells out over the window less its last column and row
// (`tree::tiled_area`), so a pane's box is its cell grown by one to the right
// and bottom (`tree::separate_box`) and its content is the cell less its first
// column and row (`tree::cell_content`).
//
// The render tests draw through the real client function into a headless
// TestBackend, as test_pane_border_lines_render.rs does. The border type is
// per thread under cfg(test), so these tests do not move other tests' panes.

use crate::layout::LayoutJson;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};

fn leaf(id: usize, active: bool) -> LayoutJson {
    LayoutJson::Leaf {
        id,
        rows: 10,
        cols: 20,
        cursor_row: 0,
        cursor_col: 0,
        alternate_screen: false,
        wants_mouse: false,
        hide_cursor: false,
        cursor_shape: 0,
        active,
        copy_mode: false,
        scroll_offset: 0,
        view_offset: 0,
        sel_start_row: None,
        sel_start_col: None,
        sel_end_row: None,
        sel_end_col: None,
        sel_mode: None,
        copy_cursor_row: None,
        copy_cursor_col: None,
        content: Vec::new(),
        rows_v2: Vec::new(),
        title: None, clock: false, copy_hl: Vec::new(), images: vec![],
        cursor_colour: None, cursor_blink: None, default_colours: None,
        border_label: None,
    }
}

fn split(kind: &str, children: Vec<LayoutJson>) -> LayoutJson {
    LayoutJson::Split { kind: kind.to_string(), sizes: vec![50; children.len()], children }
}

/// One pane on the left, two stacked on the right, the bottom right active:
/// the layout of the tmux reference capture in the comment below.
fn three_panes() -> LayoutJson {
    split("Horizontal", vec![
        leaf(0, false),
        split("Vertical", vec![leaf(1, false), leaf(2, true)]),
    ])
}

const INACTIVE: Color = Color::DarkGray;
const ACTIVE: Color = Color::Cyan;

/// Render `layout` the way the attached client does and return the buffer.
fn render(layout: &LayoutJson, border_type: &str, lines: &str, w: u16, h: u16) -> ratatui::buffer::Buffer {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    crate::tree::set_border_type(border_type);
    let backend = TestBackend::new(w, h);
    let mut term = Terminal::new(backend).unwrap();
    let bchars = crate::border_lines::border_chars(lines);
    term.draw(|f| {
        let area = crate::tree::tiled_area(Rect::new(0, 0, w, h));
        let active_rect = crate::client::compute_active_rect_json(layout, area);
        crate::client::render_layout_json(
            f, layout, area,
            false,
            Style::default().fg(INACTIVE),
            Style::default().fg(ACTIVE),
            false, Color::Reset,
            active_rect,
            "", false, "off", "",
            layout.count_leaves(),
            bchars,
            None,
            crate::client::WindowContentStyles::default(),
            crate::pane_border::PaneBorderIndicators::Colour,
        );
        let borders = crate::client::border_geometry_from_layout(layout, area, f.buffer_mut().area, false);
        crate::rendering::fix_border_intersections(f.buffer_mut(), bchars, &borders);
    }).unwrap();
    term.backend().buffer().clone()
}

fn row(buf: &ratatui::buffer::Buffer, y: u16) -> String {
    (0..buf.area.width).map(|x| buf[(x, y)].symbol().to_string()).collect()
}

fn box_row(left: &str, fill: &str, right: &str, inner: usize) -> String {
    format!("{left}{}{right}", fill.repeat(inner))
}

/// tmux next-3.9 with `pane-border-type separate` and `pane-border-lines
/// rounded`, 60x16, the same three panes:
///
/// ```text
/// ╭─────────────────────────────╮╭───────────────────────────╮
/// │                             ││                           │
/// │                             │╰───────────────────────────╯
/// │                             │╭───────────────────────────╮
/// ╰─────────────────────────────╯╰───────────────────────────╯
/// ```
///
/// psmux cuts the 59 columns left after the edge border evenly (tmux puts the
/// extra column in the left pane), so the boxes are 30 wide each here.
#[test]
fn separate_rounded_boxes_every_pane() {
    let buf = render(&three_panes(), "separate", "rounded", 60, 16);
    let both = |l: &str, f: &str, r: &str, l2: &str, f2: &str, r2: &str| {
        box_row(l, f, r, 28) + &box_row(l2, f2, r2, 28)
    };
    assert_eq!(row(&buf, 0), both("╭", "─", "╮", "╭", "─", "╮"));
    assert_eq!(row(&buf, 3), both("│", " ", "│", "│", " ", "│"));
    assert_eq!(row(&buf, 7), both("│", " ", "│", "╰", "─", "╯"));
    assert_eq!(row(&buf, 8), both("│", " ", "│", "╭", "─", "╮"));
    assert_eq!(row(&buf, 15), both("╰", "─", "╯", "╰", "─", "╯"));
    // No joined-border junctions anywhere.
    for y in 0..16 {
        let r = row(&buf, y);
        assert!(!r.contains(['├', '┤', '┬', '┴', '┼']), "row {y} has a junction: {r}");
    }
}

#[test]
fn each_box_takes_its_own_panes_style() {
    let buf = render(&three_panes(), "separate", "rounded", 60, 16);
    // Left pane: inactive on all four sides, including the column it shares
    // with nothing (29) and the window's bottom row.
    for (x, y) in [(0, 0), (29, 0), (0, 15), (29, 15), (0, 5), (29, 5)] {
        assert_eq!(buf[(x, y)].fg, INACTIVE, "left box at {x},{y}");
    }
    // Bottom right pane is active: its whole box is in the active colour,
    // and the top right box right above it stays inactive.
    for (x, y) in [(30, 8), (59, 8), (30, 15), (59, 15), (45, 8), (30, 12)] {
        assert_eq!(buf[(x, y)].fg, ACTIVE, "active box at {x},{y}");
    }
    for (x, y) in [(30, 7), (59, 7), (45, 7)] {
        assert_eq!(buf[(x, y)].fg, INACTIVE, "top right box at {x},{y}");
    }
}

#[test]
fn separate_active_boxes_only_the_active_pane() {
    let buf = render(&three_panes(), "separate-active", "rounded", 60, 16);
    let corners: usize = (0..16).map(|y| row(&buf, y).matches('╭').count()).sum();
    assert_eq!(corners, 1, "only the active pane is boxed");
    assert_eq!(buf[(30, 8)].symbol(), "╭");
    // The layout is still the separate one: the left pane's box column is blank.
    assert_eq!(buf[(0, 3)].symbol(), " ");
}

#[test]
fn joined_is_unchanged() {
    let buf = render(&three_panes(), "joined", "rounded", 60, 16);
    // One shared column (59 columns after it, split 29 | 30) and a tee where
    // the right split's row meets it; no corners: rounded only rounds boxes.
    assert_eq!(buf[(29, 0)].symbol(), "│");
    assert_eq!(buf[(29, 7)].symbol(), "├");
    assert_eq!(buf[(0, 0)].symbol(), " ");
    let corners: usize = (0..16).map(|y| row(&buf, y).matches('╭').count()).sum();
    assert_eq!(corners, 0);
}

#[test]
fn single_lines_use_square_corners() {
    let buf = render(&leaf(0, true), "separate", "single", 20, 6);
    assert_eq!(row(&buf, 0), box_row("┌", "─", "┐", 18));
    assert_eq!(row(&buf, 5), box_row("└", "─", "┘", 18));
}

#[test]
fn geometry_matches_tmux_for_one_pane() {
    crate::tree::set_border_type("separate");
    // tmux: a lone pane in a 60x16 window is 58x14 at 1,1.
    let cell = crate::tree::tiled_area(Rect::new(0, 0, 60, 16));
    assert_eq!(cell, Rect::new(0, 0, 59, 15));
    assert_eq!(crate::tree::cell_content(cell), Rect::new(1, 1, 58, 14));
    assert_eq!(crate::tree::separate_box(cell), Rect::new(0, 0, 60, 16));
    // The pseudoconsole gets the content size, and a pane-border-status
    // label sits on the box instead of taking a row.
    assert_eq!(crate::tree::pane_inner_size(cell, 1), (14, 58));
    assert_eq!(crate::client::pane_content_inner(cell, "top", "#P"), Rect::new(1, 1, 58, 14));
}

#[test]
fn joined_geometry_is_unchanged() {
    crate::tree::set_border_type("joined");
    let area = Rect::new(0, 0, 60, 16);
    assert_eq!(crate::tree::tiled_area(area), area);
    assert_eq!(crate::tree::cell_content(area), area);
    assert_eq!(crate::tree::pane_inner_size(area, 1), (15, 60));
    assert_eq!(crate::client::pane_content_inner(area, "top", "#P"), Rect::new(0, 1, 60, 15));
}

#[test]
fn option_takes_only_tmux_choices() {
    let def = crate::server::option_catalog::option_definition("pane-border-type")
        .expect("pane-border-type is in the catalog");
    assert_eq!(def.default, "joined");
    for v in ["joined", "separate", "separate-active"] {
        assert!(def.validate_value(v).is_ok(), "{v}");
    }
    assert!(def.validate_value("boxed").is_err());
}
