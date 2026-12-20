// Copy mode `next-prompt` and `previous-prompt` [-o], which move between the
// lines a shell marked with OSC 133 (tmux 3.4 and later).
//
// tmux puts the marks on its grid lines in `input_osc_133` (input.c:3266-3337
// at tag 3.8) and walks them in `window_copy_cursor_prompt`
// (window-copy.c:6861-6907). The emacs copy-mode table binds C-M-Up and
// C-M-Down to them (key-bindings.c:643-644); the vi table binds neither.
//
// The expected numbers come from tmux 3.8 in WSL (`tmux -L d4 -f /dev/null`,
// 80x24, status off) running the same output as `prompt_output` below: two
// plain lines, eight commands of five output lines each and a ninth prompt,
// which leaves 27 lines of history. Before this change psmux knew neither
// command and did nothing for either.
//
// No psmux server and no session: the tests call the server's command
// function on a pane tree. Registered from src/server/mod.rs.

use super::*;

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::types::Node;

const ROWS: u16 = 24;
const COLS: u16 = 80;

/// What a shell with OSC 133 marks prints: `A` before each prompt and `C`
/// before each command's output, `D` after it.
fn prompt_output() -> String {
    let mut s = String::from("pre1\r\npre2\r\n");
    for i in 1..=8 {
        s.push_str(&format!("\x1b]133;A\x1b\\PS{i}> \x1b]133;B\x1b\\cmd{i}\r\n\x1b]133;C\x1b\\"));
        for k in 1..=5 {
            s.push_str(&format!("out{i}-{k}\r\n"));
        }
        s.push_str("\x1b]133;D;0\x1b\\");
    }
    s.push_str("\x1b]133;A\x1b\\PS9> \x1b]133;B\x1b\\");
    s
}

fn make_pane(output: &str) -> crate::types::Pane {
    let (master, writer) = crate::util::stub_pane_pty(portable_pty::PtySize {
        rows: ROWS,
        cols: COLS,
        pixel_width: 0,
        pixel_height: 0,
    });
    let term = Arc::new(Mutex::new(vt100::Parser::new(ROWS, COLS, 2000)));
    term.lock().unwrap().process(output.as_bytes());
    let epoch = Instant::now() - Duration::from_secs(2);
    crate::types::Pane {
        master,
        writer,
        child: crate::util::StubChild::exited(),
        term,
        last_rows: ROWS,
        last_cols: COLS,
        id: 0,
        title: "pane0".to_string(),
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
        scroll_fg_cache: None,
        mouse_proto_owner: None,
        wheel_auth: None,
        cursor_shape: Arc::new(AtomicU8::new(0)),
        bell_pending: Arc::new(AtomicBool::new(false)),
        cpr_pending: Arc::new(AtomicBool::new(false)),
        color_query_pending: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        copy_state: None, live_term: None,
        pane_style: None,
        pane_options: Default::default(),
        squelch_until: None,
        output_ring: Arc::new(Mutex::new(std::collections::VecDeque::new())),
        spawned_at: None,
        start_command: String::new(),
        cwd_hint: None,
    }
}

/// One pane holding `output`, in copy mode with the cursor where the shell's
/// cursor is, which is where tmux puts it on entry.
fn app_with(output: &str, mode_keys: &str) -> AppState {
    let mut app = AppState::new("copyprompt".to_string());
    app.window_base_index = 0;
    app.pane_base_index = 0;
    app.mode_keys = mode_keys.to_string();
    let pane = make_pane(output);
    let cursor = {
        let parser = pane.term.lock().unwrap();
        parser.screen().cursor_position()
    };
    app.windows.push(crate::types::Window {
        root: Node::Leaf(pane),
        active_path: vec![],
        name: "w".to_string(),
        id: 0,
        area: ratatui::layout::Rect::new(0, 0, COLS, ROWS),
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
    });
    app.active_idx = 0;
    app.mode = Mode::CopyMode;
    app.copy_scroll_offset = 0;
    app.copy_pos = Some(cursor);
    app
}

fn app(mode_keys: &str) -> AppState {
    app_with(&prompt_output(), mode_keys)
}

/// `copy_cursor_y`, `scroll_position` and `copy_cursor_line`, the three
/// values the tmux measurement printed.
fn here(app: &AppState) -> (u16, u16, usize, String) {
    let (r, c) = app.copy_pos.expect("copy_pos");
    let win = &app.windows[app.active_idx];
    let p = crate::tree::active_pane(&win.root, &win.active_path).expect("pane");
    let parser = p.term.lock().unwrap();
    let screen = parser.screen();
    let mut text = String::new();
    for col in 0..COLS {
        let t = screen.cell(r, col).map(|cell| cell.contents()).unwrap_or_default();
        text.push_str(if t.is_empty() { " " } else { t });
    }
    assert_eq!(app.copy_scroll_offset, screen.scrollback(), "the copy offset follows the view");
    (r, c, screen.scrollback(), text.trim_end().to_string())
}

fn x(app: &mut AppState, cmd: &str) {
    assert_eq!(run_send_keys_x(app, cmd, 1), Ok(()), "{cmd}");
}

#[test]
fn the_prompts_are_reached_as_in_tmux() {
    let mut a = app("emacs");
    assert_eq!(here(&a), (23, 5, 0, "PS9>".to_string()), "entry");
    // On the screen: the view stays and the cursor goes to the first column.
    for (y, line) in [(17, "PS8> cmd8"), (11, "PS7> cmd7"), (5, "PS6> cmd6")] {
        x(&mut a, "previous-prompt");
        assert_eq!(here(&a), (y, 0, 0, line.to_string()));
    }
    // In the history: the line comes to the top row.
    for (sp, line) in [(1, "PS5> cmd5"), (7, "PS4> cmd4"), (13, "PS3> cmd3"), (19, "PS2> cmd2"), (25, "PS1> cmd1")] {
        x(&mut a, "previous-prompt");
        assert_eq!(here(&a), (0, 0, sp, line.to_string()));
    }
    // Nothing above the first prompt: nothing moves.
    x(&mut a, "previous-prompt");
    assert_eq!(here(&a), (0, 0, 25, "PS1> cmd1".to_string()));
    x(&mut a, "next-prompt");
    assert_eq!(here(&a), (0, 0, 19, "PS2> cmd2".to_string()));
}

#[test]
fn dash_o_goes_to_the_output_lines() {
    let mut a = app("emacs");
    for _ in 0..7 {
        x(&mut a, "previous-prompt");
    }
    assert_eq!(here(&a), (0, 0, 19, "PS2> cmd2".to_string()));
    x(&mut a, "next-prompt -o");
    assert_eq!(here(&a), (0, 0, 18, "out2-1".to_string()));
    x(&mut a, "previous-prompt -o");
    assert_eq!(here(&a), (0, 0, 24, "out1-1".to_string()));
    x(&mut a, "history-bottom");
    x(&mut a, "previous-prompt -o");
    assert_eq!(here(&a), (18, 0, 0, "out8-1".to_string()), "out8-1 is on the screen");
}

#[test]
fn next_prompt_at_the_last_prompt_does_nothing() {
    let mut a = app("emacs");
    let before = here(&a);
    x(&mut a, "next-prompt");
    assert_eq!(here(&a), before);
    x(&mut a, "next-prompt -o");
    assert_eq!(here(&a), before);
}

#[test]
fn without_marks_nothing_moves() {
    let plain: String = (1..=60).map(|i| format!("line{i}\r\n")).collect();
    let mut a = app_with(&plain, "emacs");
    let before = here(&a);
    for cmd in ["previous-prompt", "previous-prompt -o", "next-prompt", "next-prompt -o"] {
        x(&mut a, cmd);
        assert_eq!(here(&a), before, "{cmd}");
    }
}

#[test]
fn an_argument_other_than_dash_o_is_refused() {
    // tmux's table takes the flag `o` and no argument (window-copy.c:3569).
    let mut a = app("emacs");
    let before = here(&a);
    for cmd in ["previous-prompt -x", "previous-prompt 2", "previous-prompt -o 2"] {
        x(&mut a, cmd);
        assert_eq!(here(&a), before, "{cmd}");
    }
}

#[test]
fn a_selection_follows_the_cursor() {
    let mut a = app("emacs");
    x(&mut a, "begin-selection");
    let anchor = a.copy_anchor;
    assert!(anchor.is_some());
    x(&mut a, "previous-prompt");
    assert_eq!(a.copy_anchor, anchor, "the anchor stays where the selection began");
    assert_eq!(a.copy_pos, Some((17, 0)));
}

#[test]
fn ctrl_alt_up_and_down_are_the_emacs_keys() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let ca = KeyModifiers::CONTROL | KeyModifiers::ALT;
    let mut a = app("emacs");
    crate::input::handle_key(&mut a, KeyEvent::new(KeyCode::Up, ca)).unwrap();
    assert_eq!(here(&a), (17, 0, 0, "PS8> cmd8".to_string()));
    crate::input::handle_key(&mut a, KeyEvent::new(KeyCode::Up, ca)).unwrap();
    assert_eq!(here(&a), (11, 0, 0, "PS7> cmd7".to_string()));
    crate::input::handle_key(&mut a, KeyEvent::new(KeyCode::Down, ca)).unwrap();
    assert_eq!(here(&a), (17, 0, 0, "PS8> cmd8".to_string()));
}

#[test]
fn ctrl_alt_up_does_nothing_in_the_vi_table() {
    // tmux binds no C-M-Up in copy-mode-vi. It used to scroll here, taken as
    // C-Up.
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let ca = KeyModifiers::CONTROL | KeyModifiers::ALT;
    let mut a = app("vi");
    let before = here(&a);
    crate::input::handle_key(&mut a, KeyEvent::new(KeyCode::Up, ca)).unwrap();
    assert_eq!(here(&a), before);
    // C-Up still scrolls.
    crate::input::handle_key(&mut a, KeyEvent::new(KeyCode::Up, KeyModifiers::CONTROL)).unwrap();
    assert_eq!(here(&a).2, 1);
}

#[test]
fn send_keys_c_m_up_takes_the_same_route() {
    // `send-keys C-M-Up` names the key, which reaches copy mode through
    // send_key_to_active, not handle_key; send-keys lowercases it.
    let mut a = app("emacs");
    for name in ["c-m-up", "m-c-up"] {
        crate::input::send_key_to_active(&mut a, name).unwrap();
    }
    assert_eq!(here(&a), (11, 0, 0, "PS7> cmd7".to_string()));
    crate::input::send_key_to_active(&mut a, "c-m-down").unwrap();
    assert_eq!(here(&a), (17, 0, 0, "PS8> cmd8".to_string()));
    let mut v = app("vi");
    let before = here(&v);
    crate::input::send_key_to_active(&mut v, "c-m-up").unwrap();
    assert_eq!(here(&v), before);
}

#[test]
fn an_unbound_c_m_up_does_nothing() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut a = app("emacs");
    crate::config::parse_config_line(&mut a, "unbind-key -T copy-mode C-M-Up");
    let before = here(&a);
    crate::input::handle_key(&mut a, KeyEvent::new(KeyCode::Up, KeyModifiers::CONTROL | KeyModifiers::ALT)).unwrap();
    assert_eq!(here(&a), before);
    crate::input::send_key_to_active(&mut a, "c-m-up").unwrap();
    assert_eq!(here(&a), before);
}

#[test]
fn a_binding_keeps_dash_o() {
    // tmux's flags end at the command name, so `-o` after it is the copy
    // command's own; a dash token there used to be dropped as a send-keys flag.
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut a = app("emacs");
    // The binding is queued to the server loop's SendKeysX arm.
    let (tx, rx) = std::sync::mpsc::channel();
    a.control_tx = Some(tx);
    crate::config::parse_config_line(&mut a, "bind-key -T copy-mode F2 send-keys -X previous-prompt -o");
    crate::input::handle_key(&mut a, KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE)).unwrap();
    let cmd = match rx.try_recv() {
        Ok(crate::types::CtrlReq::SendKeysX(cmd)) => cmd,
        _ => panic!("the binding queued no SendKeysX"),
    };
    assert_eq!(cmd, "previous-prompt -o");
    x(&mut a, &cmd);
    assert_eq!(here(&a), (18, 0, 0, "out8-1".to_string()));
}

#[test]
fn only_the_prompt_commands_keep_a_flag_after_the_name() {
    assert!(copy_command_flag_kept("next-prompt", "-o"));
    assert!(copy_command_flag_kept("previous-prompt", "-o"));
    assert!(!copy_command_flag_kept("next-prompt", "-x"));
    assert!(!copy_command_flag_kept("copy-selection-and-cancel", "-o"));
    assert!(!copy_command_flag_kept("copy-selection-and-cancel", "-t"));
}

#[test]
fn list_keys_shows_the_emacs_bindings_only() {
    let a = app("emacs");
    let entries = crate::config::list_keys_entries(&a);
    let find = |table: &str, key: &str| {
        entries
            .iter()
            .find(|(t, k, _, _)| t == table && k == key)
            .map(|(_, _, c, _)| c.clone())
    };
    assert_eq!(find("copy-mode", "C-M-Up").as_deref(), Some("send-keys -X previous-prompt"));
    assert_eq!(find("copy-mode", "C-M-Down").as_deref(), Some("send-keys -X next-prompt"));
    assert_eq!(find("copy-mode-vi", "C-M-Up"), None);
    assert_eq!(find("copy-mode-vi", "C-M-Down"), None);
}

#[test]
fn the_search_highlight_goes() {
    // WINDOW_COPY_CMD_CLEAR_ALWAYS (window-copy.c:3569-3580).
    let mut a = app("emacs");
    a.copy_search_marks = true;
    x(&mut a, "previous-prompt");
    assert!(!a.copy_search_marks);
}

#[test]
fn copy_mode_reads_the_marks_from_its_snapshot() {
    // Copy mode works on a copy of the pane taken on entry; the marks travel
    // with the rows.
    let mut a = app("emacs");
    {
        let win = &mut a.windows[0];
        if let Node::Leaf(p) = &mut win.root {
            p.enter_copy_snapshot();
        }
    }
    x(&mut a, "previous-prompt");
    assert_eq!(here(&a), (17, 0, 0, "PS8> cmd8".to_string()));
}
