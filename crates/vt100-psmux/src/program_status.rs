//! OSC 7501 records. Updates are validated before the store is touched.

/// A state reported by a program.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProgramState {
    /// At rest.
    Idle,
    /// Running.
    Working,
    /// Waiting for user input.
    Blocked,
    /// Finished successfully.
    Done,
    /// Failed and stopped.
    Error,
}

impl ProgramState {
    /// Protocol spelling of this state.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Working => "working",
            Self::Blocked => "blocked",
            Self::Done => "done",
            Self::Error => "error",
        }
    }
}

/// Why a blocked program needs the user.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProgramKind {
    /// Approval.
    Permission,
    /// An answer.
    Question,
    /// Credentials.
    Auth,
}

impl ProgramKind {
    /// Protocol spelling of this kind.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Permission => "permission",
            Self::Question => "question",
            Self::Auth => "auth",
        }
    }
}

/// One application's last report for an id. Text is literal, untrusted UTF-8.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProgramStatus {
    /// Empty for the root record.
    pub id: String,
    /// Application-reported state.
    pub state: ProgramState,
    /// Present only for blocked records.
    pub kind: Option<ProgramKind>,
    /// Present only for working or blocked records; None is indeterminate.
    pub progress: Option<u8>,
    /// Explicit app; inheritance is resolved by the store.
    pub app: Option<String>,
    /// Literal label, never markup.
    pub title: Option<String>,
    /// Literal message, never markup.
    pub msg: Option<String>,
}

/// A stored report with psmux's acknowledgement and selection metadata.
#[derive(Clone, Debug)]
pub struct ProgramRecord {
    /// The application report; acknowledgement never rewrites its state.
    pub status: ProgramStatus,
    /// Whether this result has been acknowledged.
    pub seen: bool,
    changed: std::time::Instant,
}

impl ProgramRecord {
    /// Shared ordering for record, pane and window selection.
    /// Idle and acknowledged results share the lowest priority.
    pub fn rank(&self) -> (u8, std::time::Instant) {
        let priority = match self.status.state {
            ProgramState::Blocked => 4,
            ProgramState::Error if !self.seen => 3,
            ProgramState::Done if !self.seen => 2,
            ProgramState::Working => 1,
            _ => 0,
        };
        (priority, self.changed)
    }
}

/// The live terminal's records, including shared acknowledgement state.
#[derive(Clone, Debug, Default)]
pub struct ProgramStatuses {
    records: Vec<ProgramRecord>,
    generation: u64,
}

impl ProgramStatuses {
    /// Maximum live records, including the root.
    pub const CAPACITY: usize = 64;

    /// The terminal's live records.
    pub fn records(&self) -> impl Iterator<Item = &ProgramStatus> {
        self.records.iter().map(|r| &r.status)
    }

    /// Find the root or a child by id.
    pub fn get(&self, id: &str) -> Option<&ProgramStatus> {
        self.records.iter().find(|r| r.status.id == id).map(|r| &r.status)
    }

    /// Changes to records or acknowledgement; ordinary output does not advance it.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Whether the current result has been acknowledged.
    pub fn seen(&self, id: &str) -> bool {
        self.records.iter().any(|r| r.status.id == id && r.seen)
    }

    /// Resolve explicit app from the record or its nearest existing ancestor.
    pub fn inherited_app(&self, id: &str) -> Option<&str> {
        let mut ancestor = id;
        loop {
            if let Some(app) = self.get(ancestor).and_then(|r| r.app.as_deref()) {
                return Some(app);
            }
            if ancestor.is_empty() { return None; }
            ancestor = ancestor.rsplit_once('/').map_or("", |(parent, _)| parent);
        }
    }

    /// Select across all records, including working, idle and seen results.
    /// Rank is shared with window selection; id makes equal-time ties stable
    /// even when an identical retransmission changes eviction order.
    pub fn summary(&self) -> Option<&ProgramRecord> {
        self.records.iter().max_by(|a, b| (a.rank(), &a.status.id).cmp(&(b.rank(), &b.status.id)))
    }

    /// Mark every current completion/error seen without changing reported state.
    pub fn acknowledge(&mut self) {
        let mut changed = false;
        for record in &mut self.records {
            if matches!(record.status.state, ProgramState::Done | ProgramState::Error) && !record.seen {
                record.seen = true;
                changed = true;
            }
        }
        if changed { self.generation = self.generation.wrapping_add(1); }
    }

    /// Prompt start or attached-process exit expires idle, working and blocked.
    pub fn expire(&mut self) {
        self.retain(|r| matches!(r.state, ProgramState::Done | ProgramState::Error));
    }

    pub(crate) fn clear(&mut self) {
        self.retain(|_| false);
    }

    fn retain(&mut self, keep: impl Fn(&ProgramStatus) -> bool) {
        let before = self.records.len();
        self.records.retain(|r| keep(&r.status));
        if self.records.len() != before { self.generation = self.generation.wrapping_add(1); }
    }

    pub(crate) fn report(&mut self, body: &[u8]) {
        let Some((status, clear)) = parse(body) else { return; };
        if clear {
            self.retain(|r| !(status.id.is_empty() || r.id == status.id ||
                r.id.strip_prefix(&status.id).is_some_and(|rest| rest.starts_with('/'))));
            return;
        }
        let previous = self.records.iter().position(|r| r.status.id == status.id)
            .map(|index| self.records.remove(index));
        let (seen, changed) = if let Some(previous) = previous.filter(|r| r.status == status) {
            (previous.seen, previous.changed)
        } else {
            self.generation = self.generation.wrapping_add(1);
            (false, std::time::Instant::now())
        };
        if self.records.len() == Self::CAPACITY { self.records.remove(0); }
        self.records.push(ProgramRecord { status, seen, changed });
    }
}

fn identifier(value: &str) -> bool {
    !value.is_empty() && value.len() <= 32 && value.bytes().all(|b|
        b.is_ascii_alphanumeric() || b"_.+-".contains(&b))
}

fn text(value: &str, encoded_limit: usize, decoded_limit: usize) -> Option<String> {
    if value.len() > encoded_limit { return None; }
    let body = value.trim_end_matches('=');
    let padding = value.len() - body.len();
    let remainder = body.len() % 4;
    if remainder == 1 || padding > 2 ||
        (padding != 0 && (value.len() % 4 != 0 || padding != (4 - remainder) % 4)) {
        return None;
    }
    let mut output = Vec::with_capacity(body.len() * 3 / 4);
    let mut bits = 0u32;
    let mut count = 0;
    for b in body.bytes() {
        let digit = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        bits = (bits << 6) | u32::from(digit);
        count += 6;
        if count >= 8 {
            count -= 8;
            output.push(((bits >> count) & 255) as u8);
            bits &= (1 << count) - 1;
        }
    }
    if bits != 0 || output.len() > decoded_limit { return None; }
    let output = String::from_utf8(output).ok()?;
    if output.chars().any(char::is_control) { return None; }
    Some(output)
}

fn trimmed_field(bytes: &[u8]) -> &[u8] {
    if let Ok(text) = std::str::from_utf8(bytes) { return text.trim().as_bytes(); }
    let start = bytes.iter().position(|b| !b.is_ascii_whitespace()).unwrap_or(bytes.len());
    let end = bytes.iter().rposition(|b| !b.is_ascii_whitespace()).map_or(start, |i| i + 1);
    &bytes[start..end]
}

fn parse(body: &[u8]) -> Option<(ProgramStatus, bool)> {
    let mut state = None;
    let mut id = None;
    let mut kind = None;
    let mut progress = None;
    let mut app = None;
    let mut title = None;
    let mut msg = None;
    // Check even overwritten values before committing the final report.
    for pair in body.split(|b| *b == b':') {
        let Some(eq) = pair.iter().position(|b| *b == b'=') else { continue; };
        let key = trimmed_field(&pair[..eq]);
        let value = trimmed_field(&pair[eq + 1..]);
        if key.len() > 16 { return None; }
        match key {
            b"msg" if value.len() > 2732 => return None,
            b"title" if value.len() > 256 => return None,
            b"app" if value.len() > 32 => return None,
            b"id" if value.len() > 128 || value.split(|b| *b == b'/').count() > 8 ||
                value.split(|b| *b == b'/').any(|segment| segment.len() > 32) => return None,
            _ => {}
        }
        let Ok(key) = std::str::from_utf8(key) else { continue; };
        let Ok(value) = std::str::from_utf8(value) else {
            if key == "id" { id = Some("/"); }
            continue;
        };
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_lowercase()) ||
            !value.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.,+/=-".contains(&b)) {
            // Preserve an invalid id until a later id overrides it; never address the root.
            if key == "id" { id = Some("/"); }
            continue;
        }
        match key {
            "state" => state = Some(value),
            "id" => id = Some(value),
            "kind" => kind = match value {
                "permission" => Some(ProgramKind::Permission),
                "question" => Some(ProgramKind::Question),
                "auth" => Some(ProgramKind::Auth),
                _ => None,
            },
            "progress" => progress = value.parse::<u8>().ok().filter(|v| *v <= 100),
            "app" => app = identifier(value).then(|| value.to_owned()),
            "title" => title = Some(text(value, 256, 192)?),
            "msg" => msg = Some(text(value, 2732, 2048)?),
            _ => {}
        }
    }
    if let Some(id) = id {
        if id.split('/').count() > 8 || !id.split('/').all(identifier) { return None; }
    }
    let id = id.unwrap_or("");
    let clear = state == Some("clear");
    let state = match state? {
        "idle" | "clear" => ProgramState::Idle,
        "working" => ProgramState::Working,
        "blocked" => ProgramState::Blocked,
        "done" => ProgramState::Done,
        "error" => ProgramState::Error,
        _ => return None,
    };
    if state != ProgramState::Blocked { kind = None; }
    if !matches!(state, ProgramState::Working | ProgramState::Blocked) { progress = None; }
    Some((ProgramStatus { id: id.to_owned(), state, kind, progress, app, title, msg }, clear))
}

/// Queries emitted by the existing parser, in terminal stream order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TerminalQuery {
    /// OSC 7501 detection.
    ProgramStatus,
    /// Primary device attributes.
    Da1,
    /// Secondary device attributes.
    Da2,
    /// Device status.
    DsrStatus,
    /// Private mode status (`CSI ? Ps $ p`).
    DecrqmPrivate {
        /// The mode asked about, 1 or more.
        mode: u16,
        /// The mode as the parser met the query, as tmux answers it
        /// (`INPUT_CSI_QUERY_PRIVATE`, input.c:1651-1722 at tag 3.8): 1 set,
        /// 2 reset, 4 permanently reset, 0 not known. `None` when the host
        /// holds the answer: 2026, whose updates the host gates, and 12 when
        /// the program set neither a cursor shape nor a blink, which the host
        /// answers from its `cursor-style` option.
        value: Option<u8>,
    },
    /// ANSI mode status (`CSI Ps $ p`).
    DecrqmAnsi {
        /// The mode asked about, 1 or more.
        mode: u16,
        /// The mode as the parser met the query: 1 set, 2 reset, 0 not known
        /// (`INPUT_CSI_QUERY`, input.c:1638-1650 at tag 3.8).
        value: u8,
    },
    /// XTWINOPS pixel size report request (`CSI 14 t`, `15`, `16`).
    WindowReport(u16),
    /// XTVERSION (`CSI > q`, `CSI > 0 q`).
    Xtversion,
    /// Light or dark colour scheme (`CSI ? 996 n`).
    ColourScheme {
        /// The pane's own background when the query was met
        /// (`Screen::default_background`), which tmux's
        /// `window_pane_get_theme` falls back to when no outer terminal
        /// reported its light or dark (window.c:2795 at tag 3.8). `None`
        /// leaves it to the outer terminal's background.
        background: Option<(u8, u8, u8)>,
    },
    /// XTSMGRAPHICS (`CSI ? item ; action ; value S`). A missing parameter is
    /// 0 and one holding a colon -1, as tmux's `input_get` reads them.
    GraphicsAttribute {
        /// 1 is the colour registers, 2 the sixel geometry, 3 the `ReGIS` geometry.
        item: i32,
        /// 1 reads, 2 resets, 3 sets, 4 reads the maximum.
        action: i32,
        /// The value for a set.
        value: i32,
    },
    /// Default foreground colour (`OSC 10 ; ?`).
    ForegroundColour {
        /// The pane's own colour when the query was met, its styles' and the
        /// program's (`Screen::default_foreground`). `None` leaves the reply
        /// to the outer terminal's colour, as tmux's `window_pane_get_fg`
        /// does (window.c:2758 at tag 3.8).
        colour: Option<(u8, u8, u8)>,
        /// The query ended in BEL, not ST. See [`TerminalQuery::PaletteColour`].
        bel: bool,
    },
    /// Default background colour (`OSC 11 ; ?`).
    BackgroundColour {
        /// As [`TerminalQuery::ForegroundColour`]'s.
        colour: Option<(u8, u8, u8)>,
        /// The query ended in BEL, not ST. See [`TerminalQuery::PaletteColour`].
        bel: bool,
    },
    /// Cursor colour (`OSC 12 ; ?`).
    CursorColour {
        /// The colour when the query was met: the program's, then the
        /// `cursor-colour` default. `None` gets no reply, as in tmux
        /// (`input_osc_12`, input.c:3164 at tag 3.8).
        colour: Option<(u8, u8, u8)>,
        /// The query ended in BEL, not ST. See [`TerminalQuery::PaletteColour`].
        bel: bool,
    },
    /// DECRQSS for the cursor style (`DCS $ q SP q ST`).
    CursorStyle {
        /// The style the program set with DECSCUSR as the parser met the
        /// query, 1 to 6, or 0 when it set none or set 0, which the host
        /// answers with its `cursor-style` option (`input_handle_decrqss`,
        /// input.c:2571-2602 at tag 3.8).
        style: u8,
    },
    /// Any other DECRQSS (`DCS $ q Pt ST`), a setting tmux does not report.
    UnknownSetting,
    /// A palette colour (an `index ; ?` pair of an `OSC 4`), any index.
    PaletteColour {
        /// The palette index asked for, 0 to 255.
        index: u8,
        /// The pane's own entry for it when the query was met, set by an
        /// earlier `OSC 4` or by `pane-colours`, so the reply is the colour at
        /// that point of the stream, as tmux's `input_osc_4` answers it.
        own: Option<(u8, u8, u8)>,
        /// The query ended in BEL, not ST. tmux ends the reply the same way
        /// (`input_osc_colour_reply` takes `ictx->input_end`, input.c at tag
        /// 3.8).
        bel: bool,
    },
    /// The clipboard (`OSC 52 ; selection ; ?`), answered from the paste
    /// buffers or the system clipboard as the host's options say
    /// (`input_osc_52_reply`, input.c:3341 at tag 3.8).
    Clipboard {
        /// The selection the reply names: the first of `cpqs01234567` the
        /// query gave, or 0 for none.
        selection: u8,
        /// The query ended in BEL, not ST. See [`TerminalQuery::PaletteColour`].
        bel: bool,
    },
}

/// The fixed capability reply contains no application-controlled text.
pub const PROGRAM_STATUS_REPLY: &str = "\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\";
