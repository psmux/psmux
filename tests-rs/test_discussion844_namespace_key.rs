// Discussion #844: the registry key of a `-L` namespace. `<key>__<session>`
// must read one way only, and every ordinary name must be its own key.
use super::*;
use std::collections::HashMap;

/// Every string of up to `len` characters over the ones the encoding treats
/// specially, plus an ordinary one.
fn names(len: usize) -> Vec<String> {
    let mut all = vec![];
    let mut last = vec![String::new()];
    for _ in 0..len {
        last = last
            .iter()
            .flat_map(|s| ['_', '~', 'u', 'U', 't', 'a'].map(|c| format!("{s}{c}")))
            .collect();
        all.extend(last.iter().cloned());
    }
    all
}

#[test]
fn ordinary_names_are_their_own_key() {
    for name in ["work", "a_b", "_a", "my-ns.1", "foo~1", "~", "a~", "sock-0123456789abcdef", "with space", "é_ü", "100%"] {
        assert_eq!(namespace_key(name), name);
        assert_eq!(namespace_label(name), name);
    }
}

#[test]
fn colliding_names_get_a_key_of_their_own() {
    assert_eq!(namespace_key("xa__xb"), "xa~u_xb");
    assert_eq!(namespace_key("a_"), "a~u");
    assert_eq!(namespace_key("_"), "~u");
    assert_eq!(namespace_key("a~u"), "a~tu");
    assert_ne!(session_name_base(Some(&namespace_key("xa__xb")), "xc"), session_name_base(Some("xa"), "xb__xc"));
    assert_ne!(session_name_base(Some(&namespace_key("a_")), "b"), session_name_base(Some("a"), "_b"));
}

#[test]
fn a_key_never_blurs_the_separator_and_reads_back() {
    // Lower case: two keys that differ only in case are one file on Windows.
    let mut seen: HashMap<String, String> = HashMap::new();
    for name in names(6) {
        let key = namespace_key(&name);
        assert!(!key.contains("__") && !key.ends_with('_'), "{name} -> {key}");
        assert_eq!(namespace_label(&key), name);
        if let Some(other) = seen.insert(key.to_lowercase(), name.clone()) {
            assert_eq!(other.to_lowercase(), name.to_lowercase(), "both have the key {key}");
        }
        for session in ["b", "_b", "__b", "b__c", "__warm__"] {
            let base = session_name_base(Some(&key), session);
            assert_eq!(base.split_once("__"), Some((key.as_str(), session)));
        }
    }
}

#[test]
fn socket_paths_carry_the_name_the_user_gave() {
    let key = namespace_key("xa__xb");
    assert_eq!(crate::socket_path::socket_path_for(Some(&key), "C:/d", None), "C:/d/xa__xb");
    let tmux = crate::socket_path::tmux_env_path_for(Some(&key), 7, None);
    assert_eq!(tmux, "/tmp/psmux-7/xa__xb");
    assert_eq!(crate::socket_path::namespace_for_socket_path(&tmux, "C:/d"), Ok(Some(key)));
}
