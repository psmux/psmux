// Every prompt edits its text through a Prompt (crate::prompt).
//
// Every prompt takes its keys through Prompt, so that typing, the editing
// keys, `status-keys vi`, Tab, the history and a paste cannot differ from one
// prompt to the next (discussion #782, Item 10). The lower layer
// (`prompt_edit`, `prompt_insert`, the key translations) is prompt.rs's own.
// A new caller of it outside prompt.rs, which is how a prompt used to end up
// with some of the keys and not the others, fails here instead of going
// unseen.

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
    "search_history_step(",
];

/// Every `.rs` file under `src`, by its path from the crate root.
fn sources() -> Vec<(String, String)> {
    fn walk(dir: &std::path::Path, root: &std::path::Path, out: &mut Vec<(String, String)>) {
        let mut entries: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                walk(&path, root, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let name = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
                out.push((name, std::fs::read_to_string(&path).unwrap()));
            }
        }
    }
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut out = Vec::new();
    walk(&root.join("src"), root, &mut out);
    out
}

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
fn the_lower_layer_is_called_from_prompt_rs_alone() {
    let mut found = Vec::new();
    let mut own = 0;
    for (name, src) in sources() {
        let calls = calls(&src);
        if name == "src/prompt.rs" {
            own = calls.len();
            continue;
        }
        for (line, function, first) in calls {
            found.push((name.clone(), line, function, first));
        }
    }
    // Self-check: prompt.rs calls its own lower layer, so a scan that finds
    // nothing there has stopped reading the calls, and would pass while
    // guarding nothing.
    assert!(own > 0, "the scan finds no call in src/prompt.rs, and has stopped guarding anything");
    assert!(found.is_empty(), "these edit a prompt's text outside crate::prompt::Prompt: {found:?}");
}

#[test]
fn the_server_keeps_no_prompt_of_its_own() {
    // `command-prompt` with no client attached opened `Mode::CommandPrompt`,
    // and a bare `rename-window` from a key table the server runs opened
    // `Mode::RenamePrompt`: prompts no client drew and only the test only
    // `input::handle_key` edited, with the command prompt's vi mode and
    // history walk in `command_vi_normal` and `command_history_idx`.
    // `RenameSessionPrompt` and `WindowIndexPrompt` were opened by
    // `handle_key` alone. tmux refuses the first (`no current client`) and
    // has no bare `rename-window` (it needs a name).
    let types = include_str!("../src/types.rs");
    for gone in [
        "CommandPrompt { input",
        "RenamePrompt { input",
        "RenameSessionPrompt",
        "WindowIndexPrompt",
        "command_vi_normal",
        "command_history_idx",
        "pub prompt_saved",
    ] {
        assert!(!types.contains(gone), "{gone} is back");
    }
    let commands = include_str!("../src/commands.rs");
    assert!(!commands.contains("fn execute_command_prompt"), "execute_command_prompt is back");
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
fn the_command_prompt_keeps_no_text_of_its_own() {
    let src = include_str!("../src/client.rs");
    // Its text, cursor, vi mode, history walk and Tab matches were
    // `command_buf`, `command_back`, `prompt_vi_command`,
    // `command_history_idx` and `prompt_matches`, edited by hand beside the
    // shared editor.
    for gone in ["command_buf", "command_back", "prompt_vi_command", "command_history_idx", "mut prompt_matches"] {
        assert!(!src.contains(gone), "{gone} is back");
    }
    for call in ["command_prompt.key(effective_code, key.modifiers, &mut command_prompt_env!())", "command_prompt.paste(&left, &mut command_prompt_env!())"] {
        assert!(src.contains(call), "{call} is missing");
    }
}

#[test]
fn every_paste_route_offers_the_paste_to_each_prompt() {
    // The client takes a paste on three routes: Event::Paste, the paste
    // burst it collects from key records, and the clipboard read-back of a
    // Ctrl+V. A route that forgot one prompt sent the paste on to the pane
    // while that prompt was open (#290, #744).
    let src = include_str!("../src/client.rs");
    for ask in ["command_takes_paste!(&", "rename_takes_paste!(&", "chooser_takes_paste!(&"] {
        assert_eq!(src.matches(ask).count(), 3, "{ask} is not on every paste route");
    }
}

#[test]
fn the_server_s_prompts_keep_no_text_of_their_own() {
    // The copy mode search, goto line and binding prompts kept their text in
    // the mode and their cursor and history walk in `copy_prompt_back` and
    // `copy_search_history_pos`; customize mode's were `edit_buffer` and
    // `edit_back`, with its vi mode in the client (`customize_vi_command`).
    let types = include_str!("../src/types.rs");
    for gone in ["copy_prompt_back", "copy_search_history_pos", "edit_buffer", "edit_back"] {
        assert!(!types.contains(gone), "{gone} is back");
    }
    assert!(!include_str!("../src/client.rs").contains("customize_vi_command"), "customize_vi_command is back");
    // Their keys, typed text and pastes reach the prompt's Prompt.
    let input = include_str!("../src/input.rs");
    for call in ["prompt.key(code, mods, env)", "prompt.type_text(text, env)", "prompt.paste(text, env)"] {
        assert!(input.contains(call), "{call} is missing");
    }
}
