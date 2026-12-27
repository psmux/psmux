// Which prompts still edit their text without a Prompt (crate::prompt).
//
// Every prompt is to take its keys through Prompt, so that typing, the
// editing keys, `status-keys vi`, Tab, the history and a paste cannot differ
// from one prompt to the next (discussion #782, Item 10). The lower layer
// (`prompt_edit`, `prompt_insert`, the key translations) is still public
// because the prompts below have not moved yet. This test lists them, so a
// new caller of the lower layer, which is how a prompt used to end up with
// some of the keys and not the others, fails here instead of going unseen.

/// The lower layer: a call of one of these edits a prompt's text, or
/// translates its keys, outside a Prompt.
const LOWER_LAYER: &[&str] = &[
    "prompt_edit(",
    "prompt_edit_completing(",
    "prompt_insert(",
    "prompt_paste_line(",
    "vi_prompt_key(",
    "command_prompt_key(",
    "command_prompt_key_completing(",
];

/// The state the client's remaining callers hand to the lower layer: the
/// command prompt's, and the customize-mode prompt's vi mode (the prompt
/// itself is the server's).
const CLIENT_STATE_NOT_MOVED: &[&str] = &[
    "&mut command_buf",
    "command_buf",
    "&mut prompt_vi_command",
    "&mut customize_vi_command",
];

/// The first argument of every call of a lower layer function in `src`, by
/// line number. Definitions (`fn name(`) are not calls.
fn calls(src: &str) -> Vec<(usize, &'static str, String)> {
    let mut found = Vec::new();
    for name in LOWER_LAYER {
        let mut from = 0;
        while let Some(at) = src[from..].find(name) {
            let start = from + at;
            from = start + name.len();
            // A longer name that ends with this one is another function.
            let before = src[..start].chars().next_back();
            if before.is_some_and(|c| c.is_alphanumeric() || c == '_') {
                continue;
            }
            if src[..start].ends_with("fn ") {
                continue;
            }
            let args = src[from..].trim_start();
            let first = args.split([',', ')']).next().unwrap_or("").trim().to_string();
            let line = src[..start].matches('\n').count() + 1;
            found.push((line, *name, first));
        }
    }
    found
}

#[test]
fn the_client_s_prompts_but_the_command_prompt_go_through_prompt() {
    let src = include_str!("../src/client.rs");
    let found = calls(src);
    // Self-check: the command prompt still calls the lower layer, so a scan
    // that finds nothing has stopped reading the calls, and would pass while
    // guarding nothing.
    assert!(
        found.len() >= 4,
        "the scan found only {} calls of the lower layer in client.rs: it no \
         longer finds them, and this test has stopped guarding anything",
        found.len()
    );
    let strays: Vec<_> = found
        .into_iter()
        .filter(|(_, _, first)| !CLIENT_STATE_NOT_MOVED.contains(&first.as_str()))
        .collect();
    assert!(
        strays.is_empty(),
        "these edit a prompt's text outside crate::prompt::Prompt: {strays:?}"
    );
}

#[test]
fn the_rename_overlay_and_the_session_filter_keep_no_text_of_their_own() {
    let src = include_str!("../src/client.rs");
    // The rename overlay's text and cursor were `rename_buf` and
    // `rename_back`, and the session filter was typed into `session_filter`
    // with push and pop, beside the shared editor rather than through it.
    for gone in ["rename_buf", "rename_back", "session_filter.push", "session_filter.pop", "session_filter_active"] {
        assert!(!src.contains(gone), "{gone} is back");
    }
    // Their keys and pastes reach a Prompt.
    for call in ["rename_prompt.key(", "rename_prompt.paste(", "prompt.key(key.code, key.modifiers, &mut chooser_prompt_env!())", "prompt.paste($data, &mut chooser_prompt_env!())"] {
        assert!(src.contains(call), "{call} is missing");
    }
}

#[test]
fn the_lower_layer_has_no_caller_outside_the_prompts_not_moved_yet() {
    // The server's prompts (copy mode, customize mode) have not moved either:
    // these are the files that still call the lower layer.
    let files = [
        ("src/client.rs", include_str!("../src/client.rs")),
        ("src/input.rs", include_str!("../src/input.rs")),
        ("src/copy_prompt.rs", include_str!("../src/copy_prompt.rs")),
        ("src/customize.rs", include_str!("../src/customize.rs")),
        ("src/copy_mode.rs", include_str!("../src/copy_mode.rs")),
        ("src/server/mod.rs", include_str!("../src/server/mod.rs")),
        ("src/server/connection.rs", include_str!("../src/server/connection.rs")),
        ("src/server/shared/dispatch.rs", include_str!("../src/server/shared/dispatch.rs")),
        ("src/popup.rs", include_str!("../src/popup.rs")),
        ("src/prompt_complete.rs", include_str!("../src/prompt_complete.rs")),
    ];
    let callers: Vec<&str> = files
        .iter()
        .filter(|(_, src)| !calls(src).is_empty())
        .map(|(name, _)| *name)
        .collect();
    assert_eq!(callers, ["src/client.rs", "src/input.rs", "src/copy_prompt.rs", "src/customize.rs"]);
}
