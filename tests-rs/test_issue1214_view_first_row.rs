// #1214: where a view smaller than the pane starts, and where the cursor is in
// it. The numbers are tmux 3.4's for a 59 row pane on a 29 row client.
use super::*;
use crate::layout::RowRunsJson;

fn rows(n: usize, used: usize) -> Vec<RowRunsJson> {
    let text = |i: usize| if i < used { format!("L{i}") } else { String::new() };
    (0..n)
        .map(|i| {
            let run = serde_json::json!({"text": text(i), "fg": "default", "bg": "default", "flags": 0, "width": 3});
            serde_json::from_value(serde_json::json!({ "runs": [run] })).unwrap()
        })
        .collect()
}

fn cursor(rows_v2: &[RowRunsJson], row: u16, hidden: bool) -> ActiveCursor<'_> {
    ActiveCursor { hidden, copy_mode: false, row, col: 4, rows_v2 }
}

#[test]
fn the_view_follows_the_cursor_as_in_tmux() {
    let full = rows(59, 59);
    for (row, first) in [(53, 30), (30, 30), (28, 0), (3, 0), (0, 0)] {
        assert_eq!(view_first_row(&full, 29, Some(row)), first, "cursor on {row}");
        assert_eq!(cursor(&full, row, false).in_view(120, 29), (4, row - first), "cursor on {row}");
    }
    // Neither within the first screen nor the last one.
    assert_eq!(view_first_row(&full, 10, Some(30)), 21);
    assert_eq!(cursor(&full, 30, false).in_view(120, 10), (4, 9));
}

#[test]
fn a_pane_that_fits_is_not_moved() {
    let full = rows(29, 29);
    assert_eq!(view_first_row(&full, 29, Some(3)), 0);
    assert_eq!(view_first_row(&full, 40, None), 0);
    assert_eq!(cursor(&full, 23, false).in_view(120, 29), (4, 23));
}

#[test]
fn a_hidden_cursor_does_not_move_the_view() {
    let full = rows(59, 59);
    assert_eq!(cursor(&full, 53, true).in_view(120, 29), (4, 23));
    assert_eq!(cursor(&full, 3, true).in_view(120, 29), (4, 0));
}

#[test]
fn blank_rows_at_the_end_are_left_out_unless_the_cursor_is_there() {
    let half = rows(59, 40);
    // Row 40, the blank one after the text, stays for a prompt's cursor.
    assert_eq!(view_first_row(&half, 29, None), 12);
    assert_eq!(view_first_row(&half, 29, Some(40)), 12);
    assert_eq!(view_first_row(&half, 29, Some(50)), 22);
    assert_eq!(cursor(&half, 50, false).in_view(120, 29), (4, 28));
}

#[test]
fn the_rows_drawn_are_the_ones_from_the_first() {
    let full = rows(59, 59);
    let shown = downscale_rows_v2(&full, 30, 29);
    assert_eq!((shown.len(), shown[0].runs[0].text.as_str()), (29, "L30"));
    assert!(downscale_rows_v2(&[], 0, 29).is_empty());
    assert!(downscale_rows_v2(&full, 0, 0).is_empty());
}
