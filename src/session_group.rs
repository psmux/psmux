//! `new-session -t TARGET` in the per session mode: the group the new session
//! joins, and the mark the target session gets when it joins with it.
//!
//! psmux's `session-group` is a name only (docs/configuration.md, Session
//! Groups): sessions do not share windows as tmux's grouped sessions do. The
//! name follows what tmux's `cmd_new_session_exec` decides
//! (cmd-new-session.c:142-160 and :313-325 at tag 3.8):
//!
//! - a target session already in a group: the new session joins that group;
//! - a target session in no group: a group named after the target, which the
//!   target joins too (`session_group_new(groupwith->name)` and
//!   `session_group_add(sg, groupwith)`);
//! - no such session: the group of that name (`-t` is `CMD_FIND_CANFAIL`,
//!   cmd-new-session.c:48, and `session_group_find(group)` or
//!   `session_group_new(group)`).
//!
//! The shared server keeps its own groups (`crate::server::shared::groups`)
//! and does not come here.

/// What `new-session -t` decides.
#[derive(Debug, PartialEq, Eq)]
pub struct Join {
    /// The group the new session joins.
    pub group: String,
    /// The registry base of the target session when it is in no group yet:
    /// it joins `group` along with the new session.
    pub mark: Option<String>,
}

/// The target session's state, as `decide` reads it.
#[derive(Debug, PartialEq, Eq)]
pub enum TargetState {
    /// No live session of that name.
    Missing,
    /// A live session, with its `session-group` (None when it has none).
    Live(Option<String>),
}

/// The session name a `-t` names: `=name` is tmux's exact match, and
/// `name:` or `name:1.0` still name the session `name`.
pub fn target_session_name(target: &str) -> String {
    crate::cli::parse_target(target)
        .session
        .unwrap_or_else(|| target.to_string())
}

/// The decision itself, with the target's state already read.
pub fn decide(target: &str, base: &str, state: TargetState) -> Join {
    match state {
        TargetState::Live(Some(group)) => Join { group, mark: None },
        TargetState::Live(None) => Join {
            group: target_session_name(target),
            mark: Some(base.to_string()),
        },
        TargetState::Missing => Join { group: target.to_string(), mark: None },
    }
}

/// The address and key of the live server behind `base`.
fn live_server(base: &str) -> Option<(String, String)> {
    let port = std::fs::read_to_string(crate::paths::port_file(base)).ok()?;
    let port: u16 = port.trim().parse().ok()?;
    let addr = format!("127.0.0.1:{}", port);
    let key = crate::session::read_session_key(base).ok()?;
    if key.is_empty() {
        return None;
    }
    Some((addr, key))
}

/// The `session-group` a `show-options -v session-group` reply carries.
fn group_from_reply(reply: &str) -> Option<String> {
    let value = reply
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && *line != "OK")?;
    if value.starts_with("ERROR") || value.starts_with("psmux:") || value == "none" {
        return None;
    }
    Some(value.to_string())
}

/// Read the target's state and decide. `own` is the calling server's base and
/// group when the caller is a server: a target that is the caller itself is
/// read from there, as a server's loop thread cannot answer its own query.
pub fn resolve(ns: Option<&str>, target: &str, own: Option<(&str, Option<&str>)>) -> Join {
    let name = target_session_name(target);
    let base = crate::session::namespaced_session_base(ns, &name);
    let state = match own {
        Some((own_base, own_group)) if own_base == base => {
            TargetState::Live(own_group.map(str::to_string))
        }
        _ => match live_server(&base) {
            Some((addr, key)) => match crate::session::send_auth_cmd_response(
                &addr,
                &key,
                b"show-options -v session-group\n",
            ) {
                Ok(reply) => TargetState::Live(group_from_reply(&reply)),
                Err(_) => TargetState::Missing,
            },
            None => TargetState::Missing,
        },
    };
    decide(target, &base, state)
}

/// Put the target session (by its registry base) in `group`.
pub fn mark(base: &str, group: &str) {
    if let Some((addr, key)) = live_server(base) {
        let line = format!("set-option session-group {}\n", crate::util::quote_arg(group));
        let _ = crate::session::send_auth_cmd_response(&addr, &key, line.as_bytes());
    }
}

#[cfg(test)]
#[path = "../tests-rs/test_session_group_join.rs"]
mod tests;
