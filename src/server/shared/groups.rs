//! Session groups in the shared server (#798 stage 3): `new-session -t`.
//!
//! tmux (session.c session_group_*, cmd-new-session.c): the sessions of a
//! group share one window list. Each member keeps its own name, options,
//! current window and last window; a window made or killed in one member is
//! made or killed in all of them; killing one member leaves the others; when
//! the windows run out every member ends (server-fn.c
//! server_destroy_session_group).
//!
//! psmux keeps a session's windows in its `AppState` and a window owns its
//! ConPTY, so a window cannot sit in two `AppState`s at once. The shared
//! server therefore keeps a group's windows in ONE member, the holder, and
//! lends them to the member a request (or the loop's upkeep) runs for, the
//! way it already lends the server wide id counters and buffers. Before the
//! lend it records the window ids; after it, every other member's current
//! and last window are moved to where their windows went (`fix_position`),
//! so they stay on their own window as tmux's session_group_synchronize1
//! keeps them.
//!
//! The pure parts (membership, the position fix up, naming, the group
//! formats) are here and unit tested; the lending is in `server.rs`.

use std::cell::RefCell;

/// One group: its name and its members in the order they joined.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Group {
    pub name: String,
    pub members: Vec<usize>,
    /// The member whose `AppState` holds the windows when no request runs.
    pub holder: usize,
}

#[derive(Debug, Default)]
pub(crate) struct Groups {
    list: Vec<Group>,
}

impl Groups {
    pub fn new() -> Self {
        Groups { list: Vec::new() }
    }

    pub fn of(&self, sid: usize) -> Option<&Group> {
        self.list.iter().find(|g| g.members.contains(&sid))
    }

    pub fn by_name(&self, name: &str) -> Option<&Group> {
        self.list.iter().find(|g| g.name == name)
    }

    /// The member that holds `sid`'s windows (`sid` itself when it is in no
    /// group or holds them).
    pub fn holder_of(&self, sid: usize) -> usize {
        self.of(sid).map(|g| g.holder).unwrap_or(sid)
    }

    /// True when `sid` is a member that does not hold the windows: its own
    /// `AppState` has none outside a lend.
    pub fn is_borrower(&self, sid: usize) -> bool {
        self.holder_of(sid) != sid
    }

    /// The other members of `sid`'s group.
    pub fn others(&self, sid: usize) -> Vec<usize> {
        self.of(sid)
            .map(|g| g.members.iter().copied().filter(|m| *m != sid).collect())
            .unwrap_or_default()
    }

    /// Every member of `sid`'s group, `sid` included; `[sid]` when none.
    pub fn members(&self, sid: usize) -> Vec<usize> {
        self.of(sid).map(|g| g.members.clone()).unwrap_or_else(|| vec![sid])
    }

    /// Put `new_sid` in a group, as cmd-new-session.c does: the group of
    /// `with` (the session `-t` named), made and named after it when it has
    /// none; or, when `-t` named no session, the group called `name`, made
    /// when there is none. Returns the group's name and its holder.
    pub fn join(&mut self, with: Option<usize>, name: &str, new_sid: usize) -> (String, usize) {
        let idx = match with {
            Some(w) => match self.list.iter().position(|g| g.members.contains(&w)) {
                Some(i) => i,
                None => {
                    self.list.push(Group { name: name.to_string(), members: vec![w], holder: w });
                    self.list.len() - 1
                }
            },
            None => match self.list.iter().position(|g| g.name == name) {
                Some(i) => i,
                None => {
                    self.list.push(Group { name: name.to_string(), members: Vec::new(), holder: new_sid });
                    self.list.len() - 1
                }
            },
        };
        let g = &mut self.list[idx];
        if !g.members.contains(&new_sid) {
            g.members.push(new_sid);
        }
        (g.name.clone(), g.holder)
    }

    /// Take `sid` out of its group (session_group_remove). The group goes
    /// when it has no member left. Returns the member that must take the
    /// windows over: Some only when `sid` held them and another member is
    /// left.
    pub fn leave(&mut self, sid: usize) -> Option<usize> {
        let idx = self.list.iter().position(|g| g.members.contains(&sid))?;
        let g = &mut self.list[idx];
        g.members.retain(|m| *m != sid);
        if g.members.is_empty() {
            self.list.remove(idx);
            return None;
        }
        if g.holder == sid {
            g.holder = g.members[0];
            return Some(g.holder);
        }
        None
    }
}

/// Where a member that did not run the request now stands, after the
/// window list changed from `old_ids` to `new_ids` (window ids in order):
/// its new current position and its new last window position
/// (`crate::types::NO_LAST_WINDOW` for none). As session_group_synchronize1:
/// the current window stays when it still exists; when it went, the member
/// moves to its last window, else to the window before it (wrapping), else
/// to the first; the last window stays when it still exists and is not the
/// current one.
pub(crate) fn fix_position(old_ids: &[usize], new_ids: &[usize], active: usize, last: usize) -> (usize, usize) {
    let none = crate::types::NO_LAST_WINDOW;
    if new_ids.is_empty() {
        return (0, none);
    }
    let pos = |id: usize| new_ids.iter().position(|w| *w == id);
    let last_new = old_ids.get(last).and_then(|id| pos(*id));
    let cur_new = old_ids.get(active).and_then(|id| pos(*id));
    let (new_active, used_last) = match cur_new {
        Some(p) => (p, false),
        None => match last_new {
            Some(p) => (p, true),
            None => {
                let n = old_ids.len();
                let mut found = None;
                if n > 0 && active < n {
                    for step in 1..n {
                        let i = (active + n - step) % n;
                        if let Some(p) = pos(old_ids[i]) {
                            found = Some(p);
                            break;
                        }
                    }
                }
                (found.unwrap_or(0).min(new_ids.len() - 1), false)
            }
        },
    };
    let new_last = match last_new {
        Some(p) if !used_last && p != new_active => p,
        _ => none,
    };
    (new_active, new_last)
}

/// The name tmux gives a grouped session made without `-s`
/// (session.c session_create: `<prefix>-<id>`).
pub(crate) fn grouped_session_name(prefix: &str, id: usize) -> String {
    format!("{}-{}", prefix, id)
}

/// A `-t` value as a session spec: tmux accepts `name:` for a session.
pub(crate) fn target_spec(t: &str) -> &str {
    let t = t.trim();
    t.strip_suffix(':').unwrap_or(t)
}

/// `kill-session` asking for its whole group: tmux's getopt `aCgf:t:`
/// (cmd-kill-session.c), read over `args` (the words after the command name).
/// True for `-g` without `-a` or `-C`, which tmux checks first: `-C` only
/// clears alerts and `-a` kills every other session, whatever `-g` says.
/// Parsing stops at `--`, a bare `-` or the first operand, as getopt does.
pub(crate) fn kill_session_wants_group<S: AsRef<str>>(args: &[S]) -> bool {
    let (mut g, mut a, mut c) = (false, false, false);
    let mut i = 0;
    while i < args.len() {
        let w = args[i].as_ref();
        if w == "--" || w == "-" || !w.starts_with('-') {
            break;
        }
        for (at, f) in w[1..].char_indices() {
            match f {
                'g' => g = true,
                'a' => a = true,
                'C' => c = true,
                // A value flag takes the rest of the word or the next word.
                'f' | 't' => {
                    if at + 1 == w.len() - 1 {
                        i += 1;
                    }
                    break;
                }
                _ => {}
            }
        }
        i += 1;
    }
    g && !a && !c
}

/// The `-t` value of a `kill-session` line's words after the command name,
/// read the same way as [`kill_session_wants_group`] (None without `-t`).
pub(crate) fn kill_session_target<S: AsRef<str>>(args: &[S]) -> Option<String> {
    let mut found = None;
    let mut i = 0;
    while i < args.len() {
        let w = args[i].as_ref();
        if w == "--" || w == "-" || !w.starts_with('-') {
            break;
        }
        for (at, f) in w[1..].char_indices() {
            if matches!(f, 'f' | 't') {
                let rest = &w[1 + at + 1..];
                let value = if rest.is_empty() {
                    i += 1;
                    args.get(i).map(|v| v.as_ref().to_string())
                } else {
                    Some(rest.to_string())
                };
                if f == 't' {
                    found = value;
                }
                break;
            }
        }
        i += 1;
    }
    found
}

/// What the group formats of the session a request runs for expand to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct GroupView {
    pub size: usize,
    /// Member names in group order (session_group_list).
    pub names: Vec<String>,
    /// Attached clients over all members (session_group_attached).
    pub attached: usize,
    /// Names of members with a client, one per client
    /// (session_group_attached_list).
    pub attached_names: Vec<String>,
}

thread_local! {
    static CURRENT_VIEW: RefCell<Option<GroupView>> = const { RefCell::new(None) };
}

/// Set (or clear) the group view of the session the loop runs for.
pub(crate) fn set_current_view(view: Option<GroupView>) {
    CURRENT_VIEW.with(|v| *v.borrow_mut() = view);
}

fn escape_commas(s: &str) -> String {
    s.replace(',', "#,")
}

/// The group formats the per session format code cannot know (it sees one
/// session: `session_group_size` is 1 there and `session_group_list` the
/// group's name), put in as text before the format is expanded. A format
/// without them, or a session in no group, is returned unchanged.
pub(crate) fn substitute(fmt: &str, view: &GroupView) -> String {
    if !fmt.contains("#{session_group_") {
        return fmt.to_string();
    }
    let attached_list = escape_commas(&view.attached_names.join(","));
    let list = escape_commas(&view.names.join(","));
    fmt.replace("#{session_group_size}", &view.size.to_string())
        .replace("#{session_group_list}", &list)
        .replace("#{session_group_attached_list}", &attached_list)
        .replace("#{session_group_attached}", &view.attached.to_string())
        .replace(
            "#{session_group_many_attached}",
            if view.attached > 1 { "1" } else { "0" },
        )
}

/// `substitute` with the view of the session being served, if it is grouped.
pub(crate) fn group_fmt(fmt: &str) -> String {
    CURRENT_VIEW.with(|v| match v.borrow().as_ref() {
        Some(view) => substitute(fmt, view),
        None => fmt.to_string(),
    })
}

#[cfg(test)]
#[path = "../../../tests-rs/test_issue798_shared_session_groups.rs"]
mod tests_issue798_shared_session_groups;
