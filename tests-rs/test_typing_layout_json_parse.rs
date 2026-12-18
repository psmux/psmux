// Keystroke echo: the client parses one layout JSON per frame, and serde's
// derive for the internally tagged `LayoutJson` buffered every node, every row
// and run of every pane, into an intermediate tree before it read the tag, and
// then parsed that tree a second time. Measured in a Hyper-V guest with
// PSMUX_PTY_TRACE, pwsh in a single pane: frame line read to parsed 0.34 ms
// median for a 12 KB frame.
//
// The hand written Deserialize reads the "type" tag first (the server's
// write_node and serde's own Serialize both put it first) and parses the rest
// of the object straight into the variant's fields. These tests hold it to
// the derive's behaviour: the same values back, defaults where fields are
// absent, a tag that is not first still accepted, and bad tags refused.

use crate::layout::LayoutJson;

const LEAF_FULL: &str = r##"{"type":"leaf","id":7,"rows":3,"cols":20,"cursor_row":1,"cursor_col":4,
"alternate_screen":true,"wants_mouse":true,"hide_cursor":true,"cursor_shape":2,
"cursor_colour":"#ff8800","cursor_blink":false,"default_colours":["#010203",null],"active":true,"copy_mode":true,
"scroll_offset":5,"view_offset":6,"sel_start_row":0,"sel_start_col":1,"sel_end_row":2,"sel_end_col":3,
"sel_mode":"rect","copy_cursor_row":1,"copy_cursor_col":2,
"content":[[{"text":"a","fg":"red","bg":"default","bold":true,"italic":false,"underline":false,"inverse":false,"dim":false,"blink":false,"hidden":false,"strikethrough":false}]],
"rows_v2":[{"runs":[{"text":"PS C:\\> ","fg":"default","bg":"default","flags":0,"width":8},
{"text":"echo \"hi\" \u00e9\u4e2d","fg":"#112233","bg":"idx:4","flags":3,"width":11,"link":"https://example.com","ul":3,"ulc":"green","ol":true}]},
{"runs":[]},{"runs":[{"text":" ","fg":"default","bg":"default","flags":0,"width":1}]}],
"title":"pwsh","copy_hl":[[0,1,2,1]],
"images":[{"id":9,"row":-1,"col":2,"pw":10,"ph":20,"cw":1,"ch":2,"erased":[[0,0,1]],"hid":[3]}],
"clock":true}"##;

const LEAF_MINIMAL: &str = r#"{"type":"leaf","id":1,"rows":24,"cols":80,"cursor_row":0,"cursor_col":0,
"active":false,"copy_mode":false,"scroll_offset":0,
"sel_start_row":null,"sel_start_col":null,"sel_end_row":null,"sel_end_col":null}"#;

fn split_of(children: &[&str]) -> String {
    format!(r#"{{"type":"split","kind":"Horizontal","sizes":[50,50],"children":[{}]}}"#, children.join(","))
}

fn reserialize(json: &str) -> String {
    let v: LayoutJson = serde_json::from_str(json).expect("parses");
    serde_json::to_string(&v).expect("serializes")
}

#[test]
fn every_leaf_field_survives_a_round_trip() {
    let once = reserialize(LEAF_FULL);
    // Compare as JSON values: the original's key order and whitespace are
    // the test's own, the values are what matter.
    let a: serde_json::Value = serde_json::from_str(LEAF_FULL).unwrap();
    let b: serde_json::Value = serde_json::from_str(&once).unwrap();
    assert_eq!(a, b);
    assert_eq!(reserialize(&once), once, "a second round trip changes nothing");
}

#[test]
fn absent_optional_fields_take_their_defaults() {
    let v: LayoutJson = serde_json::from_str(LEAF_MINIMAL).unwrap();
    match v {
        LayoutJson::Leaf {
            alternate_screen, wants_mouse, hide_cursor, cursor_shape, cursor_colour, cursor_blink,
            default_colours, view_offset, sel_mode, copy_cursor_row, content, rows_v2,
            title, copy_hl, images, clock, rows, cols, ..
        } => {
            assert_eq!((rows, cols), (24, 80));
            assert!(!alternate_screen && !wants_mouse && !hide_cursor && !clock);
            assert_eq!(cursor_shape, 0);
            assert!(cursor_colour.is_none() && cursor_blink.is_none() && default_colours.is_none() && sel_mode.is_none());
            assert!(copy_cursor_row.is_none() && title.is_none());
            assert_eq!(view_offset, 0);
            assert!(content.is_empty() && rows_v2.is_empty() && copy_hl.is_empty() && images.is_empty());
        }
        LayoutJson::Split { .. } => panic!("a leaf parsed as a split"),
    }
}

#[test]
fn a_missing_required_field_is_still_an_error() {
    let no_id = LEAF_MINIMAL.replace(r#""id":1,"#, "");
    let err = serde_json::from_str::<LayoutJson>(&no_id).err().expect("refused");
    assert!(err.to_string().contains("id"), "{err}");
}

#[test]
fn nested_splits_parse_with_their_children_in_order() {
    // Leaves as psmux writes them (every field present), so the split's
    // own round trip is compared field for field.
    let min = reserialize(LEAF_MINIMAL);
    let full = reserialize(LEAF_FULL);
    let inner = split_of(&[&min, &full]);
    let outer = split_of(&[&inner, &min]);
    let a: serde_json::Value = serde_json::from_str(&outer).unwrap();
    let b: serde_json::Value = serde_json::from_str(&reserialize(&outer)).unwrap();
    assert_eq!(a, b);
    match serde_json::from_str::<LayoutJson>(&outer).unwrap() {
        LayoutJson::Split { children, sizes, kind } => {
            assert_eq!(kind, "Horizontal");
            assert_eq!(sizes, vec![50, 50]);
            assert!(matches!(children[0], LayoutJson::Split { .. }));
            assert!(matches!(children[1], LayoutJson::Leaf { id: 1, .. }));
        }
        LayoutJson::Leaf { .. } => panic!("a split parsed as a leaf"),
    }
}

#[test]
fn a_tag_that_is_not_the_first_key_still_parses() {
    // Not what psmux writes, but JSON objects are unordered and the derive
    // accepted it, so a hand built frame or another writer keeps working.
    let moved = LEAF_FULL.replacen(r#""type":"leaf","#, "", 1).replacen(r#""clock":true}"#, r#""clock":true,"type":"leaf"}"#, 1);
    assert!(!moved.starts_with(r#"{"type""#));
    assert_eq!(reserialize(&moved), reserialize(LEAF_FULL));
    let split_moved = r#"{"kind":"Vertical","sizes":[100],"type":"split","children":[]}"#;
    assert!(matches!(serde_json::from_str::<LayoutJson>(split_moved).unwrap(), LayoutJson::Split { .. }));
}

#[test]
fn unknown_or_missing_tags_are_refused() {
    let unknown = LEAF_MINIMAL.replacen(r#""type":"leaf""#, r#""type":"pane""#, 1);
    let err = serde_json::from_str::<LayoutJson>(&unknown).err().expect("refused");
    assert!(err.to_string().contains("pane"), "{err}");
    let missing = LEAF_MINIMAL.replacen(r#""type":"leaf","#, "", 1);
    let err = serde_json::from_str::<LayoutJson>(&missing).err().expect("refused");
    assert!(err.to_string().contains("type"), "{err}");
    assert!(serde_json::from_str::<LayoutJson>("{}").is_err());
    assert!(serde_json::from_str::<LayoutJson>(r#"{"type":5}"#).is_err());
    assert!(serde_json::from_str::<LayoutJson>("[]").is_err());
}
