// Issue #1151: `display-message -p` turned control bytes into C style and
// octal escapes (`\v`, `\033`, `\037`, `\177`) while `list-panes -F` printed
// the same bytes raw. tmux 3.6 and later print both verbatim (5fd45b38 "Do
// not strvis output to terminal from commands."), so psmux now writes the
// display-message result as it is.
//
// MEASURED on master 05764f18 in a clean Windows 11 VM (stdout bytes):
//
//   display-message -p "A<0x1f>B" : 41 5c 30 33 37 42 0a   (A\037B)
//   list-panes -F      "A<0x1f>B" : 41 1f 42 0a
//
// The one shot CLI decides whether a display-message reply is a server error
// (#865) and treats a reply that is exactly the template as output. That
// comparison followed the old encoding; with raw output it has to compare
// against the template as written, or a template holding a control byte that
// reads like a server error would exit 1.

use super::display_reply_error;

#[test]
fn a_reply_equal_to_a_template_with_control_bytes_is_output() {
    let template = "ERROR: can't find a\u{1f}b";
    assert_eq!(display_reply_error("ERROR: can't find a\u{1f}b\n", template, false), None);
    assert_eq!(display_reply_error("ERROR: can't find a\u{1b}b\n", "ERROR: can't find a\u{1b}b", true), None);
}

#[test]
fn the_old_encoded_form_of_such_a_template_is_no_longer_its_echo() {
    // A reply carrying the 3.4 style escape is not the template echoed back,
    // so it is judged on its own: still a server error line.
    let template = "ERROR: can't find a\u{1f}b";
    assert!(display_reply_error("ERROR: can't find a\037b\n", template, false).is_some());
}
