// Command words are looked up the way tmux 3.8's cmd_find looks them up
// (cmd.c): an alias, an exact name, or a unique prefix of a name; several
// prefix matches are "ambiguous command: W, could be: ...". psmux's own names
// (EXTRA_ALIASES, send-paste) are matched exactly and first, and never make a
// tmux prefix ambiguous.

use super::*;

#[test]
fn tmux_aliases_resolve_to_their_names() {
    for (alias, name) in [
        ("nextl", "next-layout"),
        ("prevl", "previous-layout"),
        ("showphist", "show-prompt-history"),
        ("clearphist", "clear-prompt-history"),
        ("ls", "list-sessions"),
        ("last", "last-window"),
        ("lock", "lock-server"),
        ("display", "display-message"),
        ("new", "new-session"),
        ("send", "send-keys"),
    ] {
        assert_eq!(canonical_command_word(alias), Some(name), "{alias}");
        assert_eq!(full_command_name(alias), Some(name), "{alias}");
    }
}

#[test]
fn unique_prefixes_resolve() {
    for (word, name) in [
        ("list-session", "list-sessions"),
        ("list-w", "list-windows"),
        ("set-op", "set-option"),
        ("set-window-o", "set-window-option"),
        ("rename-w", "rename-window"),
        ("display-mes", "display-message"),
        ("if-s", "if-shell"),
        ("send-p", "send-prefix"),
        ("w", "wait-for"),
        ("h", "has-session"),
    ] {
        assert_eq!(canonical_command_word(word), Some(name), "{word}");
        assert_eq!(full_command_name(word), Some(name), "{word}");
    }
}

#[test]
fn full_names_and_psmux_names_stay() {
    for word in ["list-sessions", "next-layout", "send-paste", "new-pane", "switch-mode", "resp", "warmup", "a", "kill-ses", "send-key"] {
        assert_eq!(canonical_command_word(word), None, "{word}");
    }
    // psmux's own alias wins over tmux's ambiguity.
    assert_eq!(full_command_name("resp"), Some("respawn-pane"));
    assert_eq!(ambiguous_command_error("resp"), None);
}

#[test]
fn ambiguous_and_unknown_words_carry_tmux_errors() {
    for word in ["list", "lis", "display-m", "kill-s", "pre", "", "LS", "NEXTL", "zzz", "nextlx", "-V", "%if"] {
        assert_eq!(canonical_command_word(word), None, "{word:?}");
    }
    assert_eq!(
        command_lookup_error("list"),
        "ambiguous command: list, could be: list-buffers, list-clients, list-commands, list-keys, list-panes, list-sessions, list-windows"
    );
    assert_eq!(command_lookup_error("display-m"), "ambiguous command: display-m, could be: display-menu, display-message");
    assert_eq!(command_lookup_error("kill-s"), "ambiguous command: kill-s, could be: kill-server, kill-session");
    assert_eq!(command_lookup_error("zzz"), "unknown command: zzz");
    assert_eq!(command_lookup_error("LS"), "unknown command: LS");
    assert_eq!(ambiguous_command_error("pre").as_deref(), Some("ambiguous command: pre, could be: previous-layout, previous-window"));
    assert_eq!(ambiguous_command_error("zzz"), None);
    assert_eq!(ambiguous_command_error(""), None);
}

#[test]
fn every_tmux_alias_and_shortest_prefix_resolves_like_tmux() {
    for (name, alias, _) in crate::list_commands::COMMAND_TABLE {
        if !alias.is_empty() {
            assert_eq!(canonical_command_word(alias), Some(*name), "{alias}");
        }
        assert_eq!(canonical_command_word(name), None, "{name}");
        // The shortest prefix tmux resolves to this name, when there is one.
        for n in 1..name.len() {
            let p = &name[..n];
            if let Ok((found, _, _)) = crate::list_commands::find_command(p) {
                if found == name {
                    let psmux_own = EXTRA_ALIASES.iter().any(|(a, _)| *a == p);
                    if !psmux_own {
                        assert_eq!(canonical_command_word(p), Some(*name), "{p}");
                    }
                    break;
                }
            }
        }
    }
}

#[test]
fn normalize_command_words_rewrites_the_command_word() {
    let words: Vec<String> = ["list-w", "-tfoo"].iter().map(|s| s.to_string()).collect();
    assert_eq!(normalize_command_words(words, true), vec!["list-windows", "-t", "foo"]);
    // A word the catalog names (a tmux alias psmux's arms take) stays as
    // typed, so a line forwarded to another session's server keeps it.
    let words: Vec<String> = ["nextl"].iter().map(|s| s.to_string()).collect();
    assert_eq!(normalize_command_words(words, true), vec!["nextl"]);
    let words: Vec<String> = ["set", "-g", "@k", "v"].iter().map(|s| s.to_string()).collect();
    assert_eq!(normalize_command_words(words, true), vec!["set", "-g", "@k", "v"]);
    let words: Vec<String> = ["set-op", "-g", "@k", "v"].iter().map(|s| s.to_string()).collect();
    assert_eq!(normalize_command_words(words, true), vec!["set-option", "-g", "@k", "v"]);
    let words: Vec<String> = ["list", "-a"].iter().map(|s| s.to_string()).collect();
    assert_eq!(normalize_command_words(words, true), vec!["list", "-a"]);
}
