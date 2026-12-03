// Issue #1142: `select-layout` with a layout string applies its cells as
// written, as tmux layout_parse (layout-custom.c) does: a window's own
// #{window_layout} applied again leaves it as it was, and a string that does
// not fit the window is trimmed or refused the way tmux trims or refuses it,
// with every pane kept. The expected layouts here are what tmux 3.4 printed
// for the same commands.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::*;
use crate::control::{layout_checksum, window_layout_string, window_visible_layout_string};
use crate::types::{AppState, LayoutKind, Node};
use ratatui::layout::Rect;

fn make_pane(id: usize) -> crate::types::Pane {
    let (rows, cols) = (10, 10);
    let (master, writer) = crate::util::stub_pane_pty(portable_pty::PtySize { rows, cols, pixel_width: 0, pixel_height: 0 });
    let child = crate::util::StubChild::exited();
    let term = Arc::new(Mutex::new(vt100::Parser::new(rows, cols, 0)));
    let epoch = Instant::now() - Duration::from_secs(2);
    crate::types::Pane {
        master,
        writer,
        child,
        term,
        last_rows: rows,
        last_cols: cols,
        id,
        title: format!("pane{id}"),
        title_locked: false,
        child_pid: None,
        data_version: Arc::new(AtomicU64::new(0)),
        last_title_check: epoch,
        last_infer_title: epoch,
        dead: false,
        dead_info: None,
        last_text_input: None,
        last_special_key: None,
        vt_bridge_cache: None,
        vti_mode_cache: None,
        mouse_input_cache: None, win32_input_latched: false, input_off: false,
        scroll_fg_cache: None, mouse_proto_owner: None, wheel_auth: None,
        cursor_shape: Arc::new(AtomicU8::new(0)),
        bell_pending: Arc::new(AtomicBool::new(false)),
        cpr_pending: Arc::new(AtomicBool::new(false)),
        color_query_pending: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        copy_state: None, live_term: None,
        pane_style: None, pane_options: Default::default(),
        squelch_until: None,
        output_ring: Arc::new(Mutex::new(std::collections::VecDeque::new())),
        spawned_at: None,
        start_command: String::new(),
        cwd_hint: None,
    }
}

/// One window of `w`x`h` holding `root`, its first pane active.
fn app_with(root: Node, w: u16, h: u16) -> AppState {
    let mut app = AppState::new("i1142".to_string());
    let area = Rect::new(0, 0, w, h);
    app.last_window_area = area;
    app.client_area = area;
    let active_path = crate::tree::first_leaf_path(&root);
    let win = crate::types::Window {
        root,
        active_path,
        name: "w".to_string(),
        id: 1,
        area,
        window_size: None,
        window_options: Default::default(),
        activity_flag: false,
        bell_flag: false,
        silence_flag: false,
        last_output_time: Instant::now(),
        last_seen_version: 0,
        manual_rename: false,
        layout_index: 0,
        pane_mru: vec![],
        zoom_saved: None,
        linked_from: None,
        floating: Vec::new(),
        floating_focus: None,
    };
    app.windows.push(win);
    app.window_indices.push(0);
    app.active_idx = 0;
    app
}

/// `n` panes, ids 1..=n, side by side in equal weights (as `split -h` left
/// them on master before the string is applied).
fn app_with_panes(n: usize, w: u16, h: u16) -> AppState {
    let root = if n == 1 {
        Node::Leaf(make_pane(1))
    } else {
        Node::Split {
            kind: LayoutKind::Horizontal,
            sizes: vec![10; n],
            children: (1..=n).map(|id| Node::Leaf(make_pane(id))).collect(),
        }
    };
    app_with(root, w, h)
}

fn csum(body: &str) -> String {
    format!("{:04x},{}", layout_checksum(body), body)
}

fn layout_of(app: &AppState) -> String {
    window_layout_string(&app.windows[0], app.windows[0].area)
}

fn pane_ids(app: &AppState) -> Vec<usize> {
    crate::tree::collect_pane_ids(&app.windows[0].root)
}

/// The reporter's exact case: 120x40, two panes 59/60. Every string tmux
/// printed comes back as written, the two pane ids aside.
#[test]
fn issue_string_applies_as_written() {
    let mut app = app_with_panes(2, 120, 40);
    apply_layout(&mut app, "0117,120x40,0,0{59x40,0,0,2,60x40,60,0,3}").expect("applies");
    assert_eq!(layout_of(&app), csum("120x40,0,0{59x40,0,0,1,60x40,60,0,2}"));
    // and the window's own string is an identity
    let own = layout_of(&app);
    apply_layout(&mut app, &own).expect("applies");
    assert_eq!(layout_of(&app), own);
    assert_eq!(window_visible_layout_string(&app.windows[0], app.windows[0].area), own);
}

/// Small deterministic generator, so a failure names its seed.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 { self.next() % n }
}

/// A random tree of panes that fits `w`x`h` with psmux's cell minimums
/// (MIN_PTY_COLS columns, one row), in random weights.
fn gen_tree(rng: &mut Rng, w: u16, h: u16, depth: u32, next_id: &mut usize) -> Node {
    let min_w = crate::pane::MIN_PTY_COLS;
    let leaf = |next_id: &mut usize| { *next_id += 1; Node::Leaf(make_pane(*next_id)) };
    if depth == 0 || rng.below(4) == 0 {
        return leaf(next_id);
    }
    let horizontal = rng.below(2) == 0;
    let (along, min) = if horizontal { (w, min_w) } else { (h, 1) };
    // n children need n*min cells plus n-1 borders; weights at least `min`
    // apart keep every child at its minimum after rounding.
    let max_n = ((along + 1) / (min + 1)).min(4) as u64;
    if max_n < 2 {
        return leaf(next_id);
    }
    let n = 2 + rng.below(max_n - 1) as usize;
    let avail = along - (n as u16 - 1);
    // Random cell sizes that add up to `avail`, each at least `min`.
    let mut cells = vec![min; n];
    let mut spare = avail - min * n as u16;
    while spare > 0 {
        let i = rng.below(n as u64) as usize;
        let step = 1 + rng.below(spare as u64) as u16;
        cells[i] += step;
        spare -= step;
    }
    let children = cells.iter().map(|&c| {
        let (cw, ch) = if horizontal { (c, h) } else { (w, c) };
        gen_tree(rng, cw, ch, depth - 1, next_id)
    }).collect();
    Node::Split {
        kind: if horizontal { LayoutKind::Horizontal } else { LayoutKind::Vertical },
        sizes: cells,
        children,
    }
}

/// Property: for many generated trees at odd and even window sizes, the
/// window's own #{window_layout} applied with select-layout is an identity,
/// its checksum is the body's, the visible layout matches it, and the
/// active pane stays where it was.
#[test]
fn own_layout_string_round_trips_for_generated_trees() {
    let sizes: [(u16, u16); 8] = [(120, 40), (121, 41), (80, 24), (81, 25), (200, 50), (59, 17), (300, 90), (33, 9)];
    let mut checked = 0;
    for seed in 1..=400u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let (w, h) = sizes[(seed as usize) % sizes.len()];
        let mut next_id = 0;
        let root = gen_tree(&mut rng, w, h, 4, &mut next_id);
        if next_id < 2 { continue; }
        let mut app = app_with(root, w, h);
        // a pane in the middle is the active one
        let mid = 1 + next_id / 2;
        app.windows[0].active_path = crate::tree::find_path_by_id(&app.windows[0].root, mid).unwrap();
        let before = layout_of(&app);
        let (sum, body) = before.split_once(',').unwrap();
        assert_eq!(u16::from_str_radix(sum, 16).unwrap(), layout_checksum(body), "seed {seed}: checksum of {before}");
        let ids_before = pane_ids(&app);
        apply_layout(&mut app, &before).unwrap_or_else(|e| panic!("seed {seed}: {before} refused: {e}"));
        let after = layout_of(&app);
        assert_eq!(after, before, "seed {seed} at {w}x{h}");
        assert_eq!(window_visible_layout_string(&app.windows[0], app.windows[0].area), before, "seed {seed}");
        assert_eq!(pane_ids(&app), ids_before, "seed {seed}");
        assert_eq!(
            crate::tree::get_active_pane_id(&app.windows[0].root, &app.windows[0].active_path),
            Some(mid),
            "seed {seed}: the active pane moved"
        );
        // and once more, from the string applied
        apply_layout(&mut app, &after).unwrap();
        assert_eq!(layout_of(&app), before, "seed {seed}: second pass");
        checked += 1;
    }
    assert!(checked > 300, "only {checked} trees had two panes or more");
}

/// Strings tmux 3.4 itself printed for split-window shapes (pane ids
/// renumbered to psmux's 1..n in the same order) apply unchanged.
#[test]
fn tmux_printed_strings_apply_unchanged() {
    let cases: [(&str, usize, u16, u16); 7] = [
        ("120x40,0,0{60x40,0,0,1,59x40,61,0,2}", 2, 120, 40),
        ("120x40,0,0[120x20,0,0,1,120x19,0,21,2]", 2, 120, 40),
        ("121x41,0,0{60x41,0,0,1,60x41,61,0,2}", 2, 121, 41),
        ("80x24,0,0{20x24,0,0,1,19x24,21,0,2,39x24,41,0,3}", 3, 80, 24),
        ("80x24,0,0[80x6,0,0,1,80x5,0,7,2,80x11,0,13,3]", 3, 80, 24),
        ("101x37,0,0{50x37,0,0[50x18,0,0{25x18,0,0,1,24x18,26,0,2},50x18,0,19,3],50x37,51,0,4}", 4, 101, 37),
        ("200x50,0,0{100x50,0,0[100x12,0,0{50x12,0,0,1,49x12,51,0,2},100x12,0,13,3,100x24,0,26,4],99x50,101,0,5}", 5, 200, 50),
    ];
    for (body, n, w, h) in cases {
        let mut app = app_with_panes(n, w, h);
        let s = csum(body);
        apply_layout(&mut app, &s).unwrap_or_else(|e| panic!("{s}: {e}"));
        assert_eq!(layout_of(&app), s);
    }
}

/// More cells than panes: the bottom right cell goes and the cell before it
/// takes its space, until there is one cell per pane (tmux 3.4 results).
#[test]
fn extra_cells_are_trimmed_from_the_bottom_right() {
    let cases: [(usize, &str, &str); 5] = [
        (2, "120x40,0,0{39x40,0,0,1,39x40,40,0,2,40x40,80,0,3}", "120x40,0,0{39x40,0,0,1,80x40,40,0,2}"),
        (2, "120x40,0,0[120x10,0,0,1,120x29,0,11{20x29,0,11,2,99x29,21,11,3}]", "120x40,0,0[120x10,0,0,1,120x29,0,11,2]"),
        (2, "120x40,0,0{60x40,0,0[60x20,0,0,1,60x19,0,21,2],59x40,61,0,3}", "120x40,0,0[120x20,0,0,1,120x19,0,21,2]"),
        (3, "120x40,0,0{30x40,0,0,1,59x40,31,0{29x40,31,0,2,29x40,61,0,3},29x40,91,0,4}", "120x40,0,0{30x40,0,0,1,89x40,31,0{44x40,31,0,2,44x40,76,0,3}}"),
        (2, "120x40,0,0{30x40,0,0,1,59x40,31,0{29x40,31,0,2,29x40,61,0,3},29x40,91,0,4}", "120x40,0,0{30x40,0,0,1,89x40,31,0,2}"),
    ];
    for (n, given, want) in cases {
        let mut app = app_with_panes(n, 120, 40);
        apply_layout(&mut app, &csum(given)).unwrap_or_else(|e| panic!("{given}: {e}"));
        assert_eq!(layout_of(&app), csum(want), "{given} on {n} panes");
        assert_eq!(pane_ids(&app), (1..=n).collect::<Vec<_>>(), "{given}: a pane was lost");
    }
    // one pane takes any string down to its one cell
    let mut app = app_with_panes(1, 120, 40);
    apply_layout(&mut app, &csum("120x40,0,0{59x40,0,0,2,60x40,60,0,3}")).unwrap();
    assert_eq!(pane_ids(&app), vec![1]);
}

/// Strings tmux refuses are refused with tmux's words, and the window keeps
/// its layout and every pane.
#[test]
fn refused_strings_leave_the_window_alone() {
    let good = "120x40,0,0{59x40,0,0,2,60x40,60,0,3}";
    let cases: Vec<(usize, String, String)> = vec![
        (2, format!("0000,{good}"), "invalid layout".to_string()),
        (2, format!("{}x", csum(good)), "invalid layout".to_string()),
        (2, good.to_string(), "invalid layout".to_string()),
        (2, csum("120x40,0,0{59x40,0,0,1,60x30,60,0,2}"), "size mismatch after applying layout".to_string()),
        (3, csum(good), "have 3 panes but need 2".to_string()),
        (2, "foo".to_string(), "invalid layout".to_string()),
        (2, "main".to_string(), "invalid layout".to_string()),
    ];
    for (n, layout, cause) in cases {
        let mut app = app_with_panes(n, 120, 40);
        let before = layout_of(&app);
        let err = apply_layout(&mut app, &layout).expect_err(&layout);
        assert_eq!(err, format!("{cause}: {layout}"));
        assert_eq!(layout_of(&app), before, "{layout} changed the window");
        assert_eq!(pane_ids(&app), (1..=n).collect::<Vec<_>>(), "{layout}: a pane was lost");
    }
}

/// A preset's unique start names it, as tmux layout_set_lookup does.
#[test]
fn preset_names_take_a_unique_start() {
    assert_eq!(layout_set_lookup("ti"), Some("tiled"));
    assert_eq!(layout_set_lookup("even-h"), Some("even-horizontal"));
    assert_eq!(layout_set_lookup("main-v"), Some("main-vertical"));
    assert_eq!(layout_set_lookup("Even-Vertical"), Some("even-vertical"));
    assert_eq!(layout_set_lookup("main"), None);
    assert_eq!(layout_set_lookup("e"), None);
    assert_eq!(layout_set_lookup(""), None);
    let mut app = app_with_panes(2, 120, 40);
    apply_layout(&mut app, "even-v").unwrap();
    // tmux 3.4 even-vertical for two panes in 40 rows
    assert_eq!(layout_of(&app), csum("120x40,0,0[120x19,0,0,1,120x20,0,20,2]"));
}

/// A top cell an older tmux wrote a size off is taken from its children,
/// and a string for another window size is fitted to this one.
#[test]
fn top_cell_and_other_sizes_are_fitted() {
    let mut app = app_with_panes(2, 120, 40);
    apply_layout(&mut app, &csum("120x40,0,0{59x40,0,0,2,50x40,60,0,3}")).expect("tmux takes it");
    let mut app = app_with_panes(2, 120, 40);
    apply_layout(&mut app, &csum("100x30,0,0{30x30,0,0,2,69x30,31,0,3}")).expect("tmux takes it");
    assert_eq!(pane_ids(&app), vec![1, 2]);
}
