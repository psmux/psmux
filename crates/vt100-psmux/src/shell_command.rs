//! What a shell tells about its commands with OSC 133, kept for the pane as
//! tmux keeps it on the `window_pane` (`last_prompt_time`, `cmd_start_time`,
//! `cmd_end_time`, `cmd_status` and `PANE_CMDRUNNING`, tmux.h at tag 3.8) and
//! sets it in `input_osc_133` (input.c:3266-3337). The formats
//! `#{pane_command_*}` and `#{pane_last_prompt_time}` read it, and each change
//! is an event for the hooks `pane-shell-prompt`, `pane-command-started` and
//! `pane-command-finished`.
//!
//! It belongs to the pane, not to the screen: tmux keeps it through RIS and
//! `respawn-pane`, which reset only the screen, and so does [`crate::Screen`].

/// Events a pane may hold between two reads by the server.
///
/// A program that writes more marks than this before the server takes them
/// loses the rest; each event runs a hook's commands, so a file of marks
/// printed at once would otherwise run them without bound.
pub const MAX_SHELL_EVENTS: usize = 64;

/// A change OSC 133 made, for the hook of the same name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellEvent {
    /// `A` or `N`: `pane-shell-prompt`.
    Prompt,
    /// `C`: `pane-command-started`.
    CommandStarted,
    /// `D`: `pane-command-finished`.
    CommandFinished,
}

impl ShellEvent {
    /// The hook this event runs.
    #[must_use]
    pub fn hook(self) -> &'static str {
        match self {
            Self::Prompt => "pane-shell-prompt",
            Self::CommandStarted => "pane-command-started",
            Self::CommandFinished => "pane-command-finished",
        }
    }
}

/// The pane's last prompt and its current or last command. Times are seconds
/// since the Unix epoch, as tmux's `time(NULL)`; `None` is tmux's 0.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ShellCommand {
    /// When the last prompt began (`A` or `N`).
    pub last_prompt_time: Option<i64>,
    /// When the current or last command began (`C`).
    pub start_time: Option<i64>,
    /// When the last command ended (`D`); cleared by the next `C`.
    pub end_time: Option<i64>,
    /// Between a `C` and the next `D`.
    pub running: bool,
    /// The exit status the last `D` gave, cleared by the next `C`, tmux's -1.
    pub status: Option<u8>,
}

impl ShellCommand {
    /// Apply an OSC 133 sequence at time `now`. `kind` is the text before the
    /// first `;` and `rest` the parts after it, as the parser splits them.
    /// Only the first character of `kind` counts, as tmux switches on `*p`.
    /// Returns the event it makes, if any: `P`, `B` and `I` make none.
    pub(crate) fn apply(&mut self, kind: &[u8], rest: &[&[u8]], now: i64) -> Option<ShellEvent> {
        match kind.first()? {
            b'A' | b'N' => {
                self.last_prompt_time = Some(now);
                Some(ShellEvent::Prompt)
            }
            b'C' => {
                self.start_time = Some(now);
                self.end_time = None;
                self.running = true;
                self.status = None;
                Some(ShellEvent::CommandStarted)
            }
            b'D' => {
                self.end_time = Some(now);
                self.running = false;
                self.status = Some(exit_status(kind, rest));
                Some(ShellEvent::CommandFinished)
            }
            _ => None,
        }
    }

    /// Seconds the current command has run, or the last one ran, at `now`,
    /// as `format_cb_pane_command_duration` counts them (format.c:2400-2415):
    /// up to `now` while it runs, else to its end, never below 0. `None`
    /// before the first `C`.
    #[must_use]
    pub fn duration(&self, now: i64) -> Option<i64> {
        let start = self.start_time?;
        let end = if self.running { now } else { self.end_time.unwrap_or(start) };
        Some(end.max(start) - start)
    }
}

/// The exit status in `D ; status`, as `input_osc_133_exit_status` reads it
/// (input.c:3195-3222 at tag 3.8): 0 without one (no `;`, or nothing, a `;`
/// or a `key=value` parameter after it), the number when it is 0 to 255, and
/// 255 for anything else. `strtonum` allows spaces and a sign before the
/// number.
fn exit_status(kind: &[u8], rest: &[&[u8]]) -> u8 {
    if kind.len() != 1 {
        return 0;
    }
    let Some(field) = rest.first() else { return 0 };
    if field.is_empty() || field.contains(&b'=') {
        return 0;
    }
    std::str::from_utf8(field)
        .ok()
        .map(|s| s.trim_start_matches(|c: char| c.is_ascii_whitespace()))
        .and_then(|s| s.parse::<i64>().ok())
        .and_then(|n| u8::try_from(n).ok())
        .unwrap_or(255)
}

/// The time now, in seconds since the Unix epoch.
pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}
