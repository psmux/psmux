use crate::term::BufWrite as _;

/// Parse an OSC 7 URI into a filesystem path.
/// Accepts `file://hostname/path`, `file:///path`, or a bare `/path`.
/// Percent-decodes the path component.
fn parse_osc7_uri(raw: &str) -> String {
    let stripped = if let Some(rest) = raw.strip_prefix("file://") {
        // Skip hostname: everything up to the next '/'
        if let Some(slash) = rest.find('/') {
            &rest[slash..]
        } else {
            rest
        }
    } else {
        raw
    };
    percent_decode(stripped)
}

/// Minimal percent-decoding for OSC 7 paths (e.g. `%20` → ` `).
fn percent_decode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (
                hex_val(bytes[i + 1]),
                hex_val(bytes[i + 2]),
            ) {
                out.push(char::from(hi << 4 | lo));
                i += 3;
                continue;
            }
        }
        out.push(char::from(bytes[i]));
        i += 1;
    }
    out
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

const MODE_APPLICATION_KEYPAD: u8 = 0b0000_0001;
const MODE_APPLICATION_CURSOR: u8 = 0b0000_0010;
const MODE_HIDE_CURSOR: u8 = 0b0000_0100;
const MODE_ALTERNATE_SCREEN: u8 = 0b0000_1000;
const MODE_BRACKETED_PASTE: u8 = 0b0001_0000;
/// DECAWM reset (`CSI ? 7 l`): no wrap at the right margin. A bit for the
/// mode that is not the default, so a new screen and RIS wrap, as tmux's
/// MODE_WRAP is on from the start (screen-write.c:430 at tag 3.8).
const MODE_NO_AUTOWRAP: u8 = 0b0010_0000;
/// IRM (`CSI 4 h`): a printed character moves the rest of the line right.
const MODE_INSERT: u8 = 0b0100_0000;
/// `CSI ? 2031 h`: tell the program when the pane turns light or dark, tmux's
/// `MODE_THEME_UPDATES` (input.c:2084-2090 at tag 3.8). See
/// [`Screen::theme_updates`].
const MODE_THEME_UPDATES: u8 = 0b1000_0000;

/// tmux keeps at most ten saved titles (screen.c:298 at tag 3.8).
const TITLE_STACK_MAX: usize = 10;

/// The xterm mouse handling mode currently in use.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Default)]
pub enum MouseProtocolMode {
    /// Mouse handling is disabled.
    #[default]
    None,

    /// Mouse button events should be reported on button press. Also known as
    /// X10 mouse mode.
    Press,

    /// Mouse button events should be reported on button press and release.
    /// Also known as VT200 mouse mode.
    PressRelease,

    // Highlight,
    /// Mouse button events should be reported on button press and release, as
    /// well as when the mouse moves between cells while a button is held
    /// down.
    ButtonMotion,

    /// Mouse button events should be reported on button press and release,
    /// and mouse motion events should be reported when the mouse moves
    /// between cells regardless of whether a button is held down or not.
    AnyMotion,
    // DecLocator,
}

/// The encoding to use for the enabled [`MouseProtocolMode`].
#[derive(Copy, Clone, Debug, Eq, PartialEq, Default)]
pub enum MouseProtocolEncoding {
    /// Default single-printable-byte encoding.
    #[default]
    Default,

    /// UTF-8-based encoding.
    Utf8,

    /// SGR-like encoding.
    Sgr,
    // Urxvt,
}

/// Represents the overall terminal state.
#[derive(Clone, Debug)]
pub struct Screen {
    grid: crate::grid::Grid,
    alternate_grid: crate::grid::Grid,

    attrs: crate::attrs::Attrs,
    /// DECSC slot for the MAIN screen. Also the slot DECSET 1049 saves into on
    /// the way into the alternate screen, and restores from on the way out.
    saved_attrs: crate::attrs::Attrs,
    /// DECSC slot for the ALTERNATE screen (issue #502). Each screen owns its
    /// own saved cell, matching tmux (DECSC/DECRC use `ictx->old_cell` in
    /// input.c, entirely separate from the alternate screen's
    /// `s->saved_cell`). Sharing one slot let a full screen app that saved the
    /// cursor while its colorscheme was active poison the main screen: on exit
    /// DECSET 1049 restored the app's colors instead of the shell's, and every
    /// line printed afterwards inherited them.
    alternate_saved_attrs: crate::attrs::Attrs,
    /// The character sets G0 and G1 hold and the one in use (the line drawing
    /// set, `crate::charset`). DECSC saves them with the cursor and DECRC puts
    /// them back, one slot per screen as for the attributes, as tmux's
    /// `input_save_state` copies the whole cell, sets included (input.c:
    /// 849-871 at tag 3.8).
    charsets: crate::charset::Charsets,
    saved_charsets: crate::charset::Charsets,
    alternate_saved_charsets: crate::charset::Charsets,
    /// Where the cursor was on the main screen when the alternate screen was
    /// entered, `None` while it is not in use (tmux's `saved_cx`/`saved_cy`,
    /// set by screen_alternate_on and reset by screen_alternate_off).
    alternate_saved_cursor: Option<(u16, u16)>,
    /// Whether DECSET 1049 has saved the cursor that DECRST 1049 puts back,
    /// tmux's `saved_cx != UINT_MAX`: set by 1049 on the way in and kept
    /// after it (`screen_alternate_on` and `screen_alternate_off`, screen.c:707
    /// and 746 at tag 3.8). 47 saves none. tmux keeps it through RIS too,
    /// which only `screen_reinit` (screen.c:124) would reset; RIS here starts
    /// the screen again and forgets it, as it forgets the DECSC slot it
    /// lives in.
    cursor_saved_by_1049: bool,

    modes: u8,
    mouse_protocol_mode: MouseProtocolMode,
    mouse_protocol_encoding: MouseProtocolEncoding,

    /// Which of DECSET 1005 and 1006 the application currently has ON, kept
    /// apart from `mouse_protocol_encoding` because they are two independent
    /// switches and the encoding is only one answer.  tmux stores them as two
    /// bits of the pane's screen mode (`MODE_MOUSE_UTF8` 0x100 and
    /// `MODE_MOUSE_SGR` 0x200, tmux.h:683) and reports each on its own through
    /// `#{mouse_utf8_flag}` / `#{mouse_sgr_flag}` (format.c:2015, 1991), so an
    /// application that turned both on has both flags set.  Issue #662.
    mouse_encoding_flags: u8,

    /// Window title set by the application via OSC 0 or OSC 2.
    osc_title: String,
    /// Titles saved by `CSI 22 ; 0 t`, the newest last, at most
    /// `TITLE_STACK_MAX` (tmux's `screen_push_title`, screen.c:292-314 at tag
    /// 3.8, drops the oldest beyond ten).
    title_stack: Vec<String>,
    /// `CSI 23 ; 0 t` restored a title saved before the program set any, so
    /// the pane's title goes back to its first one (the host name, as tmux's
    /// `window_pane_create` gives it, window.c:1479-1480). An empty `osc_title`
    /// alone means "no title set" to psmux, so the server needs to hear of it
    /// once: [`take_title_reset`](Self::take_title_reset).
    title_reset: bool,

    /// Path announced by the shell via OSC 7 (`\e]7;file://host/path\a`).
    /// Used as a fallback for CWD when PEB walking fails (SSH, WSL).
    osc7_path: Option<String>,

    /// Progress indicator state set via OSC 9;4 (Windows Terminal progress).
    /// Format: `Some((state, value))` where state ∈ {0=hide,1=default,2=error,
    /// 3=indeterminate,4=warning} and value ∈ 0..=100. `None` until first set;
    /// stays `Some` after that so a clear (state=0) is also forwarded.
    osc94_progress: Option<(u8, u8)>,
    program_status: crate::ProgramStatuses,
    program_status_enabled: bool,
    capture_queries: bool,
    pending_queries: Vec<crate::TerminalQuery>,

    /// Pending OSC 52 clipboard payload emitted by the child process inside
    /// this pane.  Format: `Some((selector_bytes, base64_payload))`.  The
    /// selector is the raw selector field from the OSC (e.g. `b"c"`,
    /// `b"p"`, etc., or empty) and `base64_payload` is the still-encoded
    /// data string.  Consumed once via [`Screen::take_clipboard`]; the
    /// psmux server drains this and stages it onto `App.clipboard_osc52`
    /// so the client re-emits OSC 52 on its own stdout to reach the host
    /// terminal (Windows Terminal, etc.).
    osc52_clipboard: Option<(Vec<u8>, Vec<u8>)>,
    pub(crate) host_events: crate::host_events::Events,

    /// OSC 8 hyperlink store.  URIs are interned here; a cell's `Attrs.link`
    /// is the index into this Vec plus 1 (0 = no link), mirroring tmux's
    /// per-screen hyperlink table.  Grows for the life of the screen, which is
    /// fine: real workloads use a bounded set of distinct URIs.
    hyperlinks: Vec<String>,

    /// Sixel images captured from the pane's DCS stream, a side-channel
    /// mirroring `hyperlinks`/`osc94_progress`.  Each carries its own re-emit
    /// blob plus an absolute-line anchor so it survives scrolling; images are
    /// pruned once their anchor falls off retained scrollback (or on the wrong
    /// grid).  See [`crate::image`].
    sixel_images: Vec<crate::image::SixelImage>,

    /// Currently-running command as announced by the shell via shell-integration
    /// OSC sequences (issue #299). `None` when the shell is idle (at the prompt)
    /// or hasn't emitted any command-identity sequence. `Some(<cmd>)` when:
    ///
    ///   * OSC 133;C;cmdline_url=<...> (kitty fish)     — URL-decoded
    ///   * OSC 1337;SetUserVar=WEZTERM_PROG=<b64> (WezTerm) — base64-decoded
    ///   * OSC 633;E;<cmd>[;<nonce>]   (VS Code script) — command segment only
    ///
    /// Cleared on OSC 133;A / 633;A (prompt start) and OSC 133;D / 633;D
    /// (command done). Bare OSC 133;C (no recognized param) leaves the value
    /// alone so a prior SetUserVar/633;E can "latch" via the subsequent C marker.
    osc_shell_command: Option<String>,

    /// The pane's last prompt and command from OSC 133, which RIS keeps (see
    /// [`crate::shell_command`]).
    shell: crate::ShellCommand,
    /// The OSC 133 events not yet taken by [`Screen::take_shell_events`], at
    /// most [`crate::MAX_SHELL_EVENTS`]. RIS keeps them.
    shell_events: Vec<crate::ShellEvent>,

    /// Per pane colour palette set by OSC 4 and emptied by OSC 104 / RIS
    /// (issue #685).  `None` until the first entry is set, so a pane that
    /// never touches its palette costs one pointer and renders byte for byte
    /// as it did before.  tmux keeps the same thing on the pane
    /// (`tmux.h:1379`) and allocates it lazily too (`colour.c:1280`).
    palette: Option<Box<crate::palette::ColourPalette>>,

    /// The pane's default palette from the `pane-colours` option (issue
    /// #980), tmux's `p->default_palette` (`colour.c:1293`), with the OSC 4
    /// entries laid over it.  `None` while no table that reaches the pane
    /// holds an element from 0 to 255, which is every pane of a user who never
    /// sets the option: then nothing below reads more than this one pointer.
    pane_colours: Option<Box<PaneColours>>,

    /// Bumped on every change to `palette` or `pane_colours`.  The pane reader thread compares
    /// it to the value it last published so it can mirror the low sixteen
    /// entries for the OSC 4 query responder without locking on every batch.
    palette_generation: u64,

    /// Set to `true` when the screen is cleared (CSI 2J) while
    /// `squelch_clear_pending` is active.  The layout serialiser
    /// checks this flag to know that `cls` has finished.
    pub(crate) squelch_cleared: bool,

    /// Set by the server before injecting `cd; cls`.  When true,
    /// the next CSI 2J (erase display mode 2) sets `squelch_cleared`.
    pub(crate) squelch_clear_pending: bool,

    /// Incremented each time the parser encounters a standalone BEL (0x07)
    /// that is NOT an OSC/DCS/APC string terminator.  Use `take_audible_bell()`
    /// to consume the counter.
    pub(crate) audible_bell_count: u32,

    /// Controls how alternate-screen exits interact with main-grid
    /// scrollback.  Default `true` = legacy behaviour: alt-screen
    /// content is ephemeral, vanishes on exit (matches xterm/tmux
    /// default).  When set `false`, the visible rows of the alt grid
    /// are copied into main-grid scrollback at the moment of exit,
    /// so a user running `capture-pane -S` or copy-mode page-up
    /// after a TUI session sees what was on screen when the app left.
    ///
    /// We keep the option name `alternate-screen` to match tmux, but
    /// the Windows implementation differs: ConPTY emits its own
    /// "clear + restore" sequences around 1049 toggles regardless of
    /// whether we honour the toggle, so simply dropping 1049 (the
    /// tmux approach) does not preserve content on this platform.
    /// Copy-on-exit is the equivalent end-user behaviour.
    pub(crate) allow_alternate_screen: bool,

    /// The `scroll-on-clear` option: a clear of the whole screen sends what
    /// the screen showed to history first. On by default, as in tmux
    /// (options-table.c:1723 at tag 3.8). It belongs to the pane, so a reset
    /// keeps it.
    scroll_on_clear: bool,

    /// The cursor colour: the program's (`OSC 12`), and the default the
    /// pane's `cursor-colour` option gives (tmux's `s->ccolour` and
    /// `s->default_ccolour`, screen.c:91-92 at tag 3.8). Both survive RIS and
    /// a respawn, since `screen_reinit` touches neither.
    cursor_colour: CursorColour,

    /// The default foreground and background: the program's (`OSC 10` and
    /// `OSC 11`, tmux's `wp->palette.fg` and `.bg`), and the colours the
    /// pane's styles put over and under them. RIS, a bare `OSC 104` and
    /// `send-keys -R` drop the program's, as `colour_palette_clear` does
    /// (colour.c:1227 at tag 3.8); a respawn keeps them.
    default_colours: DefaultColours,

    /// The light or dark the program was last told, tmux's `wp->last_theme`:
    /// `Some(true)` dark. See [`Screen::last_theme`].
    last_theme: Option<bool>,
    /// Something the pane's light or dark depends on moved, tmux's
    /// `PANE_THEMECHANGED`. See [`Screen::take_theme_changed`].
    theme_changed: bool,

    /// The cursor style the program set. See [`Screen::cursor_style`].
    cursor_style: CursorStyle,

    /// True once the output stream asked its terminal for win32 input mode
    /// (`CSI ?9001h`).  On a psmux pane that request comes from the pane's
    /// console host itself, as the very first bytes it writes (`ESC[?9001h
    /// ESC[?1004h` on build 26200), and it is the host's way of saying it can
    /// parse `ESC [ Vk ; Sc ; Uc ; Kd ; Cs ; Rc _` key records written into its
    /// input.  A host that predates win32 input mode (the Windows 10 19041
    /// inbox conhost, OpenConsole 1.0) never sends it.  Issue #845.
    ///
    /// Sticky: `CSI ?9001l` does not clear it, because a program in the pane
    /// that turns the mode off again on exit says nothing about the host, and
    /// RIS keeps it because a reset of the screen is not a new host.
    win32_input_requested: bool,

    /// tmux's `MODE_KEYS_EXTENDED` / `MODE_KEYS_EXTENDED_2` (tmux.h), the
    /// extended key reporting mode this pane's application asked for:
    /// 0 is the standard (VT10x) mode, 1 is xterm modifyOtherKeys=1 and 2
    /// is modifyOtherKeys=2.  Set by `CSI > 4 ; n m` and cleared by
    /// `CSI > 4 n`, both filtered through the `extended-keys` server option
    /// exactly as tmux's input.c does (INPUT_CSI_MODSET / INPUT_CSI_MODOFF),
    /// and reset by RIS.  Issue #860.
    extended_keys_mode: u8,
    /// Focus reporting (`CSI ? 1004 h`) as the program in the pane set it,
    /// tmux's `MODE_FOCUSON`. See [`Screen::focus_reporting`].
    focus_reporting: bool,
    /// The previous private mode CSI, for [`Screen::focus_reporting`].
    focus_sequence: FocusSequence,
    /// The tab stops, one per column, as tmux's `s->tabs`. Both screens share
    /// them, as tmux keeps one table for the normal and the alternate screen,
    /// and a change of width puts back the default (screen.c:373 at tag 3.8).
    /// Last, so the fields read for every printed character keep their place.
    tabs: Vec<bool>,
    /// Whether HTS or TBC changed `tabs` since it was last the default, so HT
    /// can keep to the arithmetic of every eighth column until then.
    tabs_changed: bool,
}

/// The `extended-keys` server option as a number, tmux's
/// `options_table_extended_keys_list` order: 0 off, 1 on, 2 always.  One per
/// process because tmux reads it from `global_options` while it parses pane
/// output; psmux stores it here so the parser can do the same.
static EXTENDED_KEYS_OPTION: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Record the `extended-keys` server option (0 off, 1 on, 2 always) for every
/// pane parser in this process.  See [`Screen::extended_keys_mode`].
pub fn set_extended_keys_option(value: u8) {
    EXTENDED_KEYS_OPTION.store(value.min(2), std::sync::atomic::Ordering::Relaxed);
}

/// The `extended-keys` server option last given to
/// [`set_extended_keys_option`].
#[must_use]
pub fn extended_keys_option() -> u8 {
    EXTENDED_KEYS_OPTION.load(std::sync::atomic::Ordering::Relaxed)
}

/// The mode a fresh or reset screen starts in: tmux's `screen_reinit` and
/// `screen_write_reset` put a screen into mode 1 when `extended-keys` is
/// `always`, and into the standard mode otherwise.
fn initial_extended_keys_mode() -> u8 {
    if extended_keys_option() == 2 { 1 } else { 0 }
}

/// The extended key mode after `CSI > resource ; level m` arrives in a pane
/// whose mode is `current`, with the `extended-keys` option at `ek` (0 off,
/// 1 on, 2 always).  tmux input.c INPUT_CSI_MODSET: only resource 4 counts,
/// nothing changes while the option is off, level 2 is mode 2, and level 1
/// (or any level under `always`) is mode 1.  Pure, so the state machine is
/// pinned by unit tests whatever the process option holds.
#[must_use]
pub fn xtmodkeys_set_mode(current: u8, ek: u8, resource: u16, level: u16) -> u8 {
    if resource != 4 || ek == 0 {
        return current;
    }
    if level == 2 {
        2
    } else if level == 1 || ek == 2 {
        1
    } else {
        0
    }
}

/// The extended key mode after `CSI > resource n`.  tmux input.c
/// INPUT_CSI_MODOFF: resource 4 clears the mode, then `always` puts mode 1
/// back.
#[must_use]
pub fn xtmodkeys_off_mode(current: u8, ek: u8, resource: u16) -> u8 {
    if resource != 4 {
        return current;
    }
    if ek == 2 { 1 } else { 0 }
}

/// See [`Screen::cursor_colour`].
#[derive(Clone, Copy, Debug)]
struct CursorColour {
    /// Set by `OSC 12`, cleared by `OSC 112`.
    program: Option<(u8, u8, u8)>,
    /// From the `cursor-colour` option.
    default: Option<(u8, u8, u8)>,
    /// See [`Screen::set_program_cursor_colour_enabled`].
    program_enabled: bool,
}

impl CursorColour {
    const fn new() -> Self {
        Self { program: None, default: None, program_enabled: true }
    }
}

/// What a pane's styles give one of its default colours, over and under the
/// colour the program set.
///
/// tmux's `tty_default_colours` (tty.c:3164 at tag
/// 3.8) draws the active pane with `window-active-style`, then the program's
/// colour, then `window-style`, and any other pane with `window-style`, then
/// the program's colour; the query is answered the same way
/// (`window_pane_get_bg`, window.c:2699).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StyleColour {
    /// Wins over the program's colour.
    pub over: Option<(u8, u8, u8)>,
    /// Used when neither `over` nor the program gives one.
    pub under: Option<(u8, u8, u8)>,
}

/// One default colour. See [`Screen::default_foreground`].
#[derive(Clone, Copy, Debug, Default)]
struct DefaultColour {
    program: Option<(u8, u8, u8)>,
    style: StyleColour,
}

impl DefaultColour {
    fn get(self) -> Option<(u8, u8, u8)> {
        self.style.over.or(self.program).or(self.style.under)
    }
}

/// See [`Screen::default_foreground`].
#[derive(Clone, Copy, Debug)]
struct DefaultColours {
    fg: DefaultColour,
    bg: DefaultColour,
    /// See [`Screen::set_program_default_colours_enabled`].
    program_enabled: bool,
}

impl DefaultColours {
    const fn new() -> Self {
        let none = DefaultColour { program: None, style: StyleColour { over: None, under: None } };
        Self { fg: none, bg: none, program_enabled: true }
    }

    /// These with the program's colours dropped.
    fn without_program(mut self) -> Self {
        self.fg.program = None;
        self.bg.program = None;
        self
    }
}

/// The cursor's shape and blink, tmux's `s->cstyle` and the
/// `MODE_CURSOR_BLINKING` bit of `s->mode` (`screen_set_cursor_style`,
/// screen.c:221-252 at tag 3.8).
#[derive(Clone, Copy, Debug, Default)]
struct CursorStyle {
    /// 0 is none, tmux's `SCREEN_CURSOR_DEFAULT`, then 1 a block, 2 an
    /// underline and 3 a bar.
    shape: u8,
    /// Set by DECSCUSR 1, 3 and 5 and by `CSI ? 12 h`, cleared by DECSCUSR 2,
    /// 4 and 6, by `CSI ? 12 l` and by a reset of the modes.
    blinking: bool,
    /// tmux's `MODE_CURSOR_BLINKING_SET`: `CSI ? 12 h` or `CSI ? 12 l` set
    /// the blink, until DECSCUSR 0 or a reset of the modes (input.c:1880-1883,
    /// :1949-1951 and :2046-2048 at tag 3.8). With no shape either, the blink
    /// is the `cursor-style` option's.
    blinking_set: bool,
}

/// What the previous private mode CSI (`CSI ? ...`) was, as far as telling
/// the console host's own `CSI ? 1004 h` from a program's goes. See
/// [`Screen::focus_reporting`].
#[derive(Clone, Copy, Debug, Default)]
pub(crate) enum FocusSequence {
    #[default]
    Other,
    /// `CSI ? 9001 h`.
    Win32Input,
    /// A `CSI ? ... l` that turned 1004 off.
    FocusOff,
    /// A `CSI ? 1004 h` taken as a program's, with the mode as it was before.
    FocusOn { before: bool },
}

/// A pane's `pane-colours` default palette and the palette it draws with:
/// the defaults with the OSC 4 entries laid over them, kept up to date as
/// either changes so that drawing reads one table, as it did before #980.
#[derive(Clone, Debug)]
struct PaneColours {
    defaults: crate::palette::ColourPalette,
    merged: crate::palette::ColourPalette,
}

impl PaneColours {
    fn new(
        defaults: crate::palette::ColourPalette,
        osc4: Option<&crate::palette::ColourPalette>,
    ) -> Self {
        let mut merged = defaults.clone();
        if let Some(osc4) = osc4 {
            for idx in 0..=255u8 {
                if let Some(own) = osc4.entry(idx) {
                    merged.set_colour(idx, Some(own));
                }
            }
        }
        Self { defaults, merged }
    }

    /// One OSC 4 entry changed: it wins where set, the default shows through
    /// where it was unset.
    fn overlay(&mut self, idx: u8, rgb: Option<(u8, u8, u8)>) {
        let colour = rgb
            .map(|(r, g, b)| crate::attrs::Color::Rgb(r, g, b))
            .or_else(|| self.defaults.entry(idx));
        self.merged.set_colour(idx, colour);
    }
}

impl Screen {
    pub(crate) fn new(
        size: crate::grid::Size,
        scrollback_len: usize,
    ) -> Self {
        let mut grid = crate::grid::Grid::new(size, scrollback_len);
        grid.allocate_rows();
        Self {
            grid,
            alternate_grid: crate::grid::Grid::new(size, 0),
            tabs: default_tabs(size.cols),
            tabs_changed: false,

            attrs: crate::attrs::Attrs::default(),
            saved_attrs: crate::attrs::Attrs::default(),
            alternate_saved_attrs: crate::attrs::Attrs::default(),
            charsets: crate::charset::Charsets::default(),
            saved_charsets: crate::charset::Charsets::default(),
            alternate_saved_charsets: crate::charset::Charsets::default(),
            alternate_saved_cursor: None,
            cursor_saved_by_1049: false,

            modes: 0,
            mouse_protocol_mode: MouseProtocolMode::default(),
            mouse_protocol_encoding: MouseProtocolEncoding::default(),
            mouse_encoding_flags: 0,
            osc_title: String::new(),
            title_stack: Vec::new(),
            title_reset: false,
            osc7_path: None,
            osc94_progress: None,
            program_status: crate::ProgramStatuses::default(),
            program_status_enabled: false,
            capture_queries: false,
            pending_queries: Vec::new(),
            osc52_clipboard: None,
            host_events: Default::default(),
            hyperlinks: Vec::new(),
            sixel_images: Vec::new(),
            osc_shell_command: None,
            shell: crate::ShellCommand::default(),
            shell_events: Vec::new(),
            palette: None,
            pane_colours: None,
            palette_generation: 0,
            squelch_cleared: false,
            squelch_clear_pending: false,
            audible_bell_count: 0,
            allow_alternate_screen: true,
            scroll_on_clear: true,
            cursor_colour: CursorColour::new(),
            default_colours: DefaultColours::new(),
            last_theme: None,
            theme_changed: false,
            cursor_style: CursorStyle::default(),
            win32_input_requested: false,
            extended_keys_mode: initial_extended_keys_mode(),
            focus_reporting: false,
            focus_sequence: FocusSequence::Other,
        }
    }

    /// Resizes the terminal. Rows a shorter main screen has no room for move to
    /// the scrollback.
    pub fn set_size(&mut self, rows: u16, cols: u16) {
        // tmux puts the default stops back when the width changes, and
        // keeps them for a change of height alone (screen_resize, screen.c:371
        // to :374 at tag 3.8).
        if cols != self.grid.size().cols {
            self.tabs = default_tabs(cols);
            self.tabs_changed = false;
        }
        self.grid.set_size(crate::grid::Size { rows, cols }, true);
        self.alternate_grid
            .set_size(crate::grid::Size { rows, cols }, false);
    }

    /// Returns the current size of the terminal.
    ///
    /// The return value will be (rows, cols).
    #[must_use]
    pub fn size(&self) -> (u16, u16) {
        let size = self.grid().size();
        (size.rows, size.cols)
    }

    /// Scrolls to the given position in the scrollback.
    ///
    /// This position indicates the offset from the top of the screen, and
    /// should be `0` to put the normal screen in view.
    ///
    /// This affects the return values of methods called on the screen: for
    /// instance, `screen.cell(0, 0)` will return the top left corner of the
    /// screen after taking the scrollback offset into account.
    ///
    /// The value given will be clamped to the actual size of the scrollback.
    pub fn set_scrollback(&mut self, rows: usize) {
        self.grid_mut().set_scrollback(rows);
    }

    /// Returns the number of rows currently held in main-grid
    /// scrollback (the actual retained count, not the configured
    /// maximum).  Always reads the main grid, even while alt-screen
    /// is active — `#{history_size}` and capture-pane-S are about
    /// "what can the user scroll back to", and that lives on the
    /// main grid regardless of which grid is currently rendering.
    #[must_use]
    pub fn scrollback_filled(&self) -> usize {
        self.grid.scrollback_filled()
    }

    /// Returns the number of rows held in the scrollback of the grid that
    /// is in use, the one `cell` and `set_scrollback` work on: none while
    /// the alternate grid is up, since it keeps no scrollback.  A reader
    /// that walks lines by moving the scrollback offset needs this count,
    /// not `scrollback_filled`, or it reads rows the offset cannot reach.
    #[must_use]
    pub fn active_scrollback_filled(&self) -> usize {
        self.grid().scrollback_filled()
    }

    /// Returns roughly how many bytes the main grid's scrollback holds: the
    /// cells the history rows actually store, plus per-row bookkeeping.  Since
    /// a row is compacted to its used width when it becomes history (issue
    /// #641), this tracks the text retained rather than the pane's width.
    /// Reported as tmux's `#{history_bytes}`.
    #[must_use]
    pub fn history_bytes(&self) -> usize {
        self.grid.history_bytes()
    }

    /// `clear-history`: free the main grid's history and nothing else, as
    /// tmux's `grid_clear_history(wp->base.grid)` does (cmd-capture-pane.c and
    /// grid.c at tag 3.8).  The visible rows, the cursor, the scroll region,
    /// the modes and the alternate screen all stay.  The history is the main
    /// grid's even while the alternate screen is up, as it is in tmux, where
    /// entering the alternate screen sets only the visible lines aside
    /// (screen.c `screen_alternate_on`).  A main grid image whose rows were all
    /// in the freed history goes with them.
    pub fn clear_history(&mut self) {
        self.grid.clear_scrollback();
        let first_line = self.grid.first_line();
        self.sixel_images.retain(|img| {
            img.on_alt || img.anchor_line + u64::from(img.cell_height) > first_line
        });
    }

    /// `clear-history -H`: forget every hyperlink, as tmux's
    /// `screen_reset_hyperlinks` does (screen.c, `hyperlinks_reset` in
    /// hyperlinks.c at tag 3.8).  Cells keep their ids, which no longer
    /// resolve.  An id is never handed out again (tmux's `next_inner` keeps
    /// counting), so a URI that is set again later gets a new id and does not
    /// bring the old cells' links back.
    pub fn reset_hyperlinks(&mut self) {
        for uri in &mut self.hyperlinks {
            *uri = String::new();
        }
    }

    /// Reset the screen for a new process while KEEPING the main grid's
    /// history, the way tmux's `screen_reinit` (screen.c) does when
    /// `respawn-pane` / `respawn-window` reuse a pane (spawn.c, psmux issue
    /// #708).
    ///
    /// Exactly what tmux resets goes: the visible rows are cleared WITHOUT
    /// being pushed into history (`grid_clear_lines(hsize, sy)`), the cursor
    /// goes home, the scroll region, saved cursor, modes (cursor keys, keypad,
    /// mouse, bracketed paste, ...), attributes, title and progress are reset,
    /// and the alternate screen is left.  The history above the visible rows
    /// survives, still under the grid's own limit, and so does the hyperlink
    /// table those history cells point into, plus the `alternate-screen`
    /// option, which belongs to the pane rather than to the process.
    ///
    /// The OSC 4 palette survives as well: tmux keeps it on the
    /// `window_pane` and clears it only on RIS, OSC 104 and `send-keys -R`
    /// (input.c, cmd-send-keys.c), never on a respawn. So does the shell's
    /// last prompt and command from OSC 133, which tmux keeps on the
    /// `window_pane` too.
    pub fn reinit_keep_history(&mut self) {
        let size = self.grid.size();
        let scrollback_len = self.grid.scrollback_len();
        let history = self.grid.take_scrollback();
        let hyperlinks = std::mem::take(&mut self.hyperlinks);
        let palette = self.palette.take();
        let pane_colours = self.pane_colours.take();
        let palette_generation = self.palette_generation;
        let allow_alternate_screen = self.allow_alternate_screen;
        let scroll_on_clear = self.scroll_on_clear;
        let cursor_colour = self.cursor_colour;
        let default_colours = self.default_colours;
        let cursor_shape = self.cursor_style.shape;
        let mut program_status = std::mem::take(&mut self.program_status);
        program_status.clear();
        let program_status_enabled = self.program_status_enabled;
        let shell = self.shell;
        let shell_events = std::mem::take(&mut self.shell_events);
        *self = Self::new(size, scrollback_len);
        self.shell = shell;
        self.shell_events = shell_events;
        self.default_colours = default_colours;
        // The modes go, the cursor's blink with them, but not its shape
        // (screen.c:117 at tag 3.8).
        self.cursor_style.shape = cursor_shape;
        self.program_status = program_status;
        self.program_status_enabled = program_status_enabled;
        self.grid.put_scrollback(history);
        self.hyperlinks = hyperlinks;
        self.palette = palette;
        self.pane_colours = pane_colours;
        self.palette_generation = palette_generation;
        self.allow_alternate_screen = allow_alternate_screen;
        self.scroll_on_clear = scroll_on_clear;
        self.cursor_colour = cursor_colour;
    }

    /// The cursor colour the terminal is to draw: the program's, then the
    /// `cursor-colour` default, `None` for the terminal's own.
    #[must_use]
    pub fn cursor_colour(&self) -> Option<(u8, u8, u8)> {
        self.cursor_colour.program.or(self.cursor_colour.default)
    }

    /// The colour the program set with `OSC 12`, `None` when it set none or
    /// reset it with `OSC 112`.
    #[must_use]
    pub fn program_cursor_colour(&self) -> Option<(u8, u8, u8)> {
        self.cursor_colour.program
    }

    /// Set the default the `cursor-colour` option gives. Returns whether the
    /// colour to draw changed.
    pub fn set_default_cursor_colour(&mut self, colour: Option<(u8, u8, u8)>) -> bool {
        let before = self.cursor_colour();
        self.cursor_colour.default = colour;
        before != self.cursor_colour()
    }

    /// Whether `OSC 12` and `OSC 112` from the program are taken. On by
    /// default. A host that passes on the colour a program sets but drops the
    /// reset, as the inbox Windows console host does, turns it off, so that a
    /// colour never outlives the program that set it.
    pub fn set_program_cursor_colour_enabled(&mut self, enabled: bool) {
        self.cursor_colour.program_enabled = enabled;
        if !enabled {
            self.cursor_colour.program = None;
        }
    }

    /// Set or reset the program's cursor colour, unless that is turned off.
    pub(crate) fn set_program_cursor_colour(&mut self, colour: Option<(u8, u8, u8)>) {
        if self.cursor_colour.program_enabled {
            self.cursor_colour.program = colour;
        }
    }

    /// The pane's default foreground as tmux answers `OSC 10 ; ?` with it:
    /// the styles' colour over the program's, the program's, then the
    /// styles' colour under it (see [`StyleColour`]). `None` leaves it to the
    /// outer terminal's.
    #[must_use]
    pub fn default_foreground(&self) -> Option<(u8, u8, u8)> {
        self.default_colours.fg.get()
    }

    /// The pane's default background, as [`Screen::default_foreground`].
    #[must_use]
    pub fn default_background(&self) -> Option<(u8, u8, u8)> {
        self.default_colours.bg.get()
    }

    /// The foreground and background the program set with `OSC 10` and
    /// `OSC 11`, `None` for one it set none of or reset.
    #[must_use]
    pub fn program_default_colours(&self) -> (Option<(u8, u8, u8)>, Option<(u8, u8, u8)>) {
        (self.default_colours.fg.program, self.default_colours.bg.program)
    }

    /// Set what the pane's styles give its foreground and background.
    pub fn set_style_colours(&mut self, fg: StyleColour, bg: StyleColour) {
        self.default_colours.fg.style = fg;
        if self.default_colours.bg.style != bg {
            self.default_colours.bg.style = bg;
            self.theme_changed = true;
        }
    }

    /// Whether `OSC 10`, `OSC 11`, `OSC 110` and `OSC 111` from the program
    /// are taken, as [`Screen::set_program_cursor_colour_enabled`] is for the
    /// cursor colour.
    pub fn set_program_default_colours_enabled(&mut self, enabled: bool) {
        self.default_colours.program_enabled = enabled;
        if !enabled {
            self.theme_changed |= self.default_colours.bg.program.is_some();
            self.default_colours = self.default_colours.without_program();
        }
    }

    /// Set or reset the program's foreground, unless that is turned off.
    pub(crate) fn set_program_foreground(&mut self, colour: Option<(u8, u8, u8)>) {
        if self.default_colours.program_enabled {
            self.default_colours.fg.program = colour;
        }
    }

    /// Set or reset the program's background, unless that is turned off.
    pub(crate) fn set_program_background(&mut self, colour: Option<(u8, u8, u8)>) {
        if self.default_colours.program_enabled {
            self.default_colours.bg.program = colour;
            // tmux marks the pane for `OSC 11` and `OSC 111` alike
            // (input.c:3141 and 3157 at tag 3.8).
            self.theme_changed = true;
        }
    }

    /// Whether the program asked to be told when the pane turns light or
    /// dark (`CSI ? 2031 h`). psmux tells it with `CSI ? 997 ; 1 n` (dark) or
    /// `CSI ? 997 ; 2 n` (light), as tmux's `window_pane_send_theme_update`
    /// does (window.c:2838-2868 at tag 3.8).
    #[must_use]
    pub fn theme_updates(&self) -> bool {
        self.mode(MODE_THEME_UPDATES)
    }

    /// The light or dark the program was last told, `Some(true)` for dark,
    /// or `None` since `CSI ? 2031 h` turned the reports on. tmux takes the
    /// pane's light or dark at that point without sending it
    /// (input.c:2084-2090 at tag 3.8); psmux, which knows the outer
    /// terminal's colours only outside the parser, takes it on its next look
    /// at the pane.
    #[must_use]
    pub fn last_theme(&self) -> Option<bool> {
        self.last_theme
    }

    /// Record what the program was told, by a report or a `CSI ? 996 n`
    /// reply (tmux's `input_report_current_theme`, input.c:3723-3745 at tag
    /// 3.8, sets `last_theme` too).
    pub fn set_last_theme(&mut self, dark: bool) {
        self.last_theme = Some(dark);
    }

    /// Whether `CSI ? 2031 h`, the program's background (`OSC 11`,
    /// `OSC 111`) or the styles' background moved since the last call, tmux's
    /// `PANE_THEMECHANGED`. Clears the mark.
    pub fn take_theme_changed(&mut self) -> bool {
        std::mem::take(&mut self.theme_changed)
    }

    /// The cursor style the program set with DECSCUSR, numbered as DECSCUSR
    /// numbers it: 1 to 6, or 0 when it set no shape, or set 0. The blink
    /// that `CSI ? 12 h` and `CSI ? 12 l` set counts only with a shape, as in
    /// tmux's `input_handle_decrqss` (input.c:2571-2590 at tag 3.8).
    #[must_use]
    pub fn cursor_style(&self) -> u8 {
        match self.cursor_style.shape {
            0 => 0,
            shape => shape * 2 - u8::from(self.cursor_style.blinking),
        }
    }

    /// Whether the cursor blinks, tmux's `MODE_CURSOR_BLINKING`: the blink of
    /// the last DECSCUSR shape, or what `CSI ? 12 h` and `CSI ? 12 l` set
    /// since. A reset of the modes clears it.
    #[must_use]
    pub fn cursor_blinking(&self) -> bool {
        self.cursor_style.blinking
    }

    /// The blink `CSI ? 12 h` or `CSI ? 12 l` set, `None` when neither has
    /// since the last DECSCUSR 0 or reset of the modes (tmux's
    /// `MODE_CURSOR_BLINKING_SET`). With no shape, tmux draws the cursor with
    /// this blink, and with the `cursor-style` option's when there is none
    /// (`tty_update_cursor`, tty.c:812-822 at tag 3.8).
    #[must_use]
    pub fn cursor_blink_set(&self) -> Option<bool> {
        self.cursor_style.blinking_set.then_some(self.cursor_style.blinking)
    }

    /// DECSCUSR, `CSI Ps SP q`, as tmux's `screen_set_cursor_style`
    /// (screen.c:221-252 at tag 3.8): 0 drops the shape and leaves the blink,
    /// and a style past 6 changes nothing.
    pub(crate) fn decscusr(&mut self, style: u16) {
        if let Ok(style @ 1..=6) = u8::try_from(style) {
            self.cursor_style.shape = (style + 1) / 2;
            self.cursor_style.blinking = style % 2 == 1;
        } else if style == 0 {
            self.cursor_style.shape = 0;
            self.cursor_style.blinking_set = false;
        }
    }

    /// The `scroll-on-clear` option. See the field.
    #[must_use]
    pub fn scroll_on_clear(&self) -> bool {
        self.scroll_on_clear
    }

    /// Set the `scroll-on-clear` option. See the field.
    pub fn set_scroll_on_clear(&mut self, on: bool) {
        self.scroll_on_clear = on;
    }

    /// Updates the maximum scrollback buffer size for the main grid.  Rows
    /// in excess of the new limit are trimmed from the oldest end.  The
    /// alternate grid is intentionally left at zero scrollback (apps like
    /// vim use the alternate screen and do not retain history).
    pub fn set_scrollback_len(&mut self, new_len: usize) {
        self.grid_mut().set_scrollback_len(new_len);
    }

    /// Copy-mode freeze (psmux issue #494): while set, the main grid's
    /// visible region stays anchored to its current content — new rows
    /// entering scrollback bump the scrollback offset instead of shifting
    /// the view, matching tmux's frozen copy-mode screen.  Always targets
    /// the main grid (the alternate grid has no scrollback to anchor to).
    pub fn set_frozen(&mut self, frozen: bool) {
        self.grid.set_frozen(frozen);
    }

    /// Whether the copy-mode freeze anchor is currently set on the main grid.
    #[must_use]
    pub fn frozen(&self) -> bool {
        self.grid.frozen()
    }

    /// Returns the configured maximum size of the scrollback buffer.
    #[must_use]
    pub fn scrollback_len(&self) -> usize {
        self.grid().scrollback_len()
    }

    /// Whether DEC private modes 47/1049 (alternate screen) are honoured.
    #[must_use]
    pub fn allow_alternate_screen(&self) -> bool {
        self.allow_alternate_screen
    }

    /// Toggle whether alt-screen content is preserved into main-grid
    /// scrollback when the alt screen exits.  See the field comment.
    /// If we are currently inside alt mode at the moment of toggling
    /// off, also flush what's visible into scrollback right now —
    /// otherwise a user who flipped the option on while a TUI is
    /// already running would lose the current frame.
    pub fn set_allow_alternate_screen(&mut self, allowed: bool) {
        let was = self.allow_alternate_screen;
        self.allow_alternate_screen = allowed;
        if !allowed && was && self.mode(MODE_ALTERNATE_SCREEN) {
            self.copy_alt_visible_to_main_scrollback();
        }
    }

    /// Returns the current position in the scrollback.
    ///
    /// This position indicates the offset from the top of the screen, and is
    /// `0` when the normal screen is in view.
    #[must_use]
    pub fn scrollback(&self) -> usize {
        self.grid().scrollback()
    }

    /// Returns the text contents of the terminal.
    ///
    /// This will not include any formatting information, and will be in plain
    /// text format.
    #[must_use]
    pub fn contents(&self) -> String {
        let mut contents = String::new();
        self.write_contents(&mut contents);
        contents
    }

    fn write_contents(&self, contents: &mut String) {
        self.grid().write_contents(contents);
    }

    /// Returns the text contents of the terminal by row, restricted to the
    /// given subset of columns.
    ///
    /// This will not include any formatting information, and will be in plain
    /// text format.
    ///
    /// Newlines will not be included.
    pub fn rows(
        &self,
        start: u16,
        width: u16,
    ) -> impl Iterator<Item = String> + '_ {
        self.grid().visible_rows().map(move |row| {
            let mut contents = String::new();
            row.write_contents(&mut contents, start, width, false);
            contents
        })
    }

    /// Returns the text contents of the terminal logically between two cells.
    /// This will include the remainder of the starting row after `start_col`,
    /// followed by the entire contents of the rows between `start_row` and
    /// `end_row`, followed by the beginning of the `end_row` up until
    /// `end_col`. This is useful for things like determining the contents of
    /// a clipboard selection.
    #[must_use]
    pub fn contents_between(
        &self,
        start_row: u16,
        start_col: u16,
        end_row: u16,
        end_col: u16,
    ) -> String {
        match start_row.cmp(&end_row) {
            std::cmp::Ordering::Less => {
                let (_, cols) = self.size();
                let mut contents = String::new();
                for (i, row) in self
                    .grid()
                    .visible_rows()
                    .enumerate()
                    .skip(usize::from(start_row))
                    .take(usize::from(end_row) - usize::from(start_row) + 1)
                {
                    if i == usize::from(start_row) {
                        row.write_contents(
                            &mut contents,
                            start_col,
                            cols - start_col,
                            false,
                        );
                        if !row.wrapped() {
                            contents.push('\n');
                        }
                    } else if i == usize::from(end_row) {
                        row.write_contents(&mut contents, 0, end_col, false);
                    } else {
                        row.write_contents(&mut contents, 0, cols, false);
                        if !row.wrapped() {
                            contents.push('\n');
                        }
                    }
                }
                contents
            }
            std::cmp::Ordering::Equal => {
                if start_col < end_col {
                    self.rows(start_col, end_col - start_col)
                        .nth(usize::from(start_row))
                        .unwrap_or_default()
                } else {
                    String::new()
                }
            }
            std::cmp::Ordering::Greater => String::new(),
        }
    }

    /// Return escape codes sufficient to reproduce the entire contents of the
    /// current terminal state. This is a convenience wrapper around
    /// [`contents_formatted`](Self::contents_formatted) and
    /// [`input_mode_formatted`](Self::input_mode_formatted).
    #[must_use]
    pub fn state_formatted(&self) -> Vec<u8> {
        let mut contents = vec![];
        self.write_contents_formatted(&mut contents);
        self.write_input_mode_formatted(&mut contents);
        contents
    }

    /// Return escape codes sufficient to turn the terminal state of the
    /// screen `prev` into the current terminal state. This is a convenience
    /// wrapper around [`contents_diff`](Self::contents_diff) and
    /// [`input_mode_diff`](Self::input_mode_diff).
    #[must_use]
    pub fn state_diff(&self, prev: &Self) -> Vec<u8> {
        let mut contents = vec![];
        self.write_contents_diff(&mut contents, prev);
        self.write_input_mode_diff(&mut contents, prev);
        contents
    }

    /// Returns the formatted visible contents of the terminal.
    ///
    /// Formatting information will be included inline as terminal escape
    /// codes. The result will be suitable for feeding directly to a raw
    /// terminal parser, and will result in the same visual output.
    #[must_use]
    pub fn contents_formatted(&self) -> Vec<u8> {
        let mut contents = vec![];
        self.write_contents_formatted(&mut contents);
        contents
    }

    fn write_contents_formatted(&self, contents: &mut Vec<u8>) {
        crate::term::HideCursor::new(self.hide_cursor()).write_buf(contents);
        let prev_attrs = self.grid().write_contents_formatted(contents);
        self.attrs.write_escape_code_diff(contents, &prev_attrs);
    }

    /// Returns the formatted visible contents of the terminal by row,
    /// restricted to the given subset of columns.
    ///
    /// Formatting information will be included inline as terminal escape
    /// codes. The result will be suitable for feeding directly to a raw
    /// terminal parser, and will result in the same visual output.
    ///
    /// You are responsible for positioning the cursor before printing each
    /// row, and the final cursor position after displaying each row is
    /// unspecified.
    // the unwraps in this method shouldn't be reachable
    #[allow(clippy::missing_panics_doc)]
    pub fn rows_formatted(
        &self,
        start: u16,
        width: u16,
    ) -> impl Iterator<Item = Vec<u8>> + '_ {
        let mut wrapping = false;
        self.grid().visible_rows().enumerate().map(move |(i, row)| {
            // number of rows in a grid is stored in a u16 (see Size), so
            // visible_rows can never return enough rows to overflow here
            let i = i.try_into().unwrap();
            let mut contents = vec![];
            row.write_contents_formatted(
                &mut contents,
                start,
                width,
                i,
                wrapping,
                None,
                None,
            );
            if start == 0 && width == self.grid.size().cols {
                wrapping = row.wrapped();
            }
            contents
        })
    }

    /// Returns a terminal byte stream sufficient to turn the visible contents
    /// of the screen described by `prev` into the visible contents of the
    /// screen described by `self`.
    ///
    /// The result of rendering `prev.contents_formatted()` followed by
    /// `self.contents_diff(prev)` should be equivalent to the result of
    /// rendering `self.contents_formatted()`. This is primarily useful when
    /// you already have a terminal parser whose state is described by `prev`,
    /// since the diff will likely require less memory and cause less
    /// flickering than redrawing the entire screen contents.
    #[must_use]
    pub fn contents_diff(&self, prev: &Self) -> Vec<u8> {
        let mut contents = vec![];
        self.write_contents_diff(&mut contents, prev);
        contents
    }

    fn write_contents_diff(&self, contents: &mut Vec<u8>, prev: &Self) {
        if self.hide_cursor() != prev.hide_cursor() {
            crate::term::HideCursor::new(self.hide_cursor())
                .write_buf(contents);
        }
        let prev_attrs = self.grid().write_contents_diff(
            contents,
            prev.grid(),
            prev.attrs,
        );
        self.attrs.write_escape_code_diff(contents, &prev_attrs);
    }

    /// Returns a sequence of terminal byte streams sufficient to turn the
    /// visible contents of the subset of each row from `prev` (as described
    /// by `start` and `width`) into the visible contents of the corresponding
    /// row subset in `self`.
    ///
    /// You are responsible for positioning the cursor before printing each
    /// row, and the final cursor position after displaying each row is
    /// unspecified.
    // the unwraps in this method shouldn't be reachable
    #[allow(clippy::missing_panics_doc)]
    pub fn rows_diff<'a>(
        &'a self,
        prev: &'a Self,
        start: u16,
        width: u16,
    ) -> impl Iterator<Item = Vec<u8>> + 'a {
        self.grid()
            .visible_rows()
            .zip(prev.grid().visible_rows())
            .enumerate()
            .map(move |(i, (row, prev_row))| {
                // number of rows in a grid is stored in a u16 (see Size), so
                // visible_rows can never return enough rows to overflow here
                let i = i.try_into().unwrap();
                let mut contents = vec![];
                row.write_contents_diff(
                    &mut contents,
                    prev_row,
                    start,
                    width,
                    i,
                    false,
                    false,
                    crate::grid::Pos { row: i, col: start },
                    crate::attrs::Attrs::default(),
                );
                contents
            })
    }

    /// Returns terminal escape sequences sufficient to set the current
    /// terminal's input modes.
    ///
    /// Supported modes are:
    /// * application keypad
    /// * application cursor
    /// * bracketed paste
    /// * xterm mouse support
    #[must_use]
    pub fn input_mode_formatted(&self) -> Vec<u8> {
        let mut contents = vec![];
        self.write_input_mode_formatted(&mut contents);
        contents
    }

    fn write_input_mode_formatted(&self, contents: &mut Vec<u8>) {
        crate::term::ApplicationKeypad::new(
            self.mode(MODE_APPLICATION_KEYPAD),
        )
        .write_buf(contents);
        crate::term::ApplicationCursor::new(
            self.mode(MODE_APPLICATION_CURSOR),
        )
        .write_buf(contents);
        crate::term::BracketedPaste::new(self.mode(MODE_BRACKETED_PASTE))
            .write_buf(contents);
        crate::term::MouseProtocolMode::new(
            self.mouse_protocol_mode,
            MouseProtocolMode::None,
        )
        .write_buf(contents);
        crate::term::MouseProtocolEncoding::new(
            self.mouse_protocol_encoding,
            MouseProtocolEncoding::Default,
        )
        .write_buf(contents);
    }

    /// Returns terminal escape sequences sufficient to change the previous
    /// terminal's input modes to the input modes enabled in the current
    /// terminal.
    #[must_use]
    pub fn input_mode_diff(&self, prev: &Self) -> Vec<u8> {
        let mut contents = vec![];
        self.write_input_mode_diff(&mut contents, prev);
        contents
    }

    fn write_input_mode_diff(&self, contents: &mut Vec<u8>, prev: &Self) {
        if self.mode(MODE_APPLICATION_KEYPAD)
            != prev.mode(MODE_APPLICATION_KEYPAD)
        {
            crate::term::ApplicationKeypad::new(
                self.mode(MODE_APPLICATION_KEYPAD),
            )
            .write_buf(contents);
        }
        if self.mode(MODE_APPLICATION_CURSOR)
            != prev.mode(MODE_APPLICATION_CURSOR)
        {
            crate::term::ApplicationCursor::new(
                self.mode(MODE_APPLICATION_CURSOR),
            )
            .write_buf(contents);
        }
        if self.mode(MODE_BRACKETED_PASTE) != prev.mode(MODE_BRACKETED_PASTE)
        {
            crate::term::BracketedPaste::new(self.mode(MODE_BRACKETED_PASTE))
                .write_buf(contents);
        }
        crate::term::MouseProtocolMode::new(
            self.mouse_protocol_mode,
            prev.mouse_protocol_mode,
        )
        .write_buf(contents);
        crate::term::MouseProtocolEncoding::new(
            self.mouse_protocol_encoding,
            prev.mouse_protocol_encoding,
        )
        .write_buf(contents);
    }

    /// Returns terminal escape sequences sufficient to set the current
    /// terminal's drawing attributes.
    ///
    /// Supported drawing attributes are:
    /// * fgcolor
    /// * bgcolor
    /// * bold
    /// * dim
    /// * italic
    /// * underline
    /// * inverse
    ///
    /// This is not typically necessary, since
    /// [`contents_formatted`](Self::contents_formatted) will leave
    /// the current active drawing attributes in the correct state, but this
    /// can be useful in the case of drawing additional things on top of a
    /// terminal output, since you will need to restore the terminal state
    /// without the terminal contents necessarily being the same.
    #[must_use]
    pub fn attributes_formatted(&self) -> Vec<u8> {
        let mut contents = vec![];
        self.write_attributes_formatted(&mut contents);
        contents
    }

    fn write_attributes_formatted(&self, contents: &mut Vec<u8>) {
        crate::term::ClearAttrs.write_buf(contents);
        self.attrs.write_escape_code_diff(
            contents,
            &crate::attrs::Attrs::default(),
        );
    }

    /// Returns the current cursor position of the terminal.
    ///
    /// The return value will be (row, col).
    #[must_use]
    pub fn cursor_position(&self) -> (u16, u16) {
        let pos = self.grid().pos();
        (pos.row, pos.col)
    }

    /// Returns terminal escape sequences sufficient to set the current
    /// cursor state of the terminal.
    ///
    /// This is not typically necessary, since
    /// [`contents_formatted`](Self::contents_formatted) will leave
    /// the cursor in the correct state, but this can be useful in the case of
    /// drawing additional things on top of a terminal output, since you will
    /// need to restore the terminal state without the terminal contents
    /// necessarily being the same.
    ///
    /// Note that the bytes returned by this function may alter the active
    /// drawing attributes, because it may require redrawing existing cells in
    /// order to position the cursor correctly (for instance, in the case
    /// where the cursor is past the end of a row). Therefore, you should
    /// ensure to reset the active drawing attributes if necessary after
    /// processing this data, for instance by using
    /// [`attributes_formatted`](Self::attributes_formatted).
    #[must_use]
    pub fn cursor_state_formatted(&self) -> Vec<u8> {
        let mut contents = vec![];
        self.write_cursor_state_formatted(&mut contents);
        contents
    }

    fn write_cursor_state_formatted(&self, contents: &mut Vec<u8>) {
        crate::term::HideCursor::new(self.hide_cursor()).write_buf(contents);
        self.grid()
            .write_cursor_position_formatted(contents, None, None);

        // we don't just call write_attributes_formatted here, because that
        // would still be confusing - consider the case where the user sets
        // their own unrelated drawing attributes (on a different parser
        // instance) and then calls cursor_state_formatted. just documenting
        // it and letting the user handle it on their own is more
        // straightforward.
    }

    /// Returns the [`Cell`](crate::Cell) object at the given location in the
    /// terminal, if it exists.
    #[must_use]
    pub fn cell(&self, row: u16, col: u16) -> Option<&crate::Cell> {
        self.grid().visible_cell(crate::grid::Pos { row, col })
    }

    /// Returns whether the text in row `row` should wrap to the next line.
    #[must_use]
    pub fn row_wrapped(&self, row: u16) -> bool {
        self.grid()
            .visible_row(row)
            .is_some_and(crate::row::Row::wrapped)
    }

    /// Returns whether the alternate screen is currently in use.
    ///
    /// Gated on `allow_alternate_screen` (#88): when the option is off,
    /// `enter_alternate_grid`/`exit_alternate_grid` still use the alt grid
    /// internally as scratch space so `exit_alternate_grid` can flush its
    /// visible rows into the main grid's scrollback (see that function),
    /// so `MODE_ALTERNATE_SCREEN` still gets set for that bookkeeping.
    /// But from the caller's point of view `alternate-screen off` means
    /// psmux deliberately does not honour/expose DEC 1049 at all, so every
    /// consumer of this flag (`#{alternate_on}`, mouse-forwarding-to-child,
    /// zoom/dim decisions) should see "not in alt screen" the whole time,
    /// matching the option's documented contract instead of leaking the
    /// internal scratch-buffer implementation detail.
    #[must_use]
    pub fn alternate_screen(&self) -> bool {
        self.allow_alternate_screen && self.mode(MODE_ALTERNATE_SCREEN)
    }

    /// Returns whether the terminal should be in application keypad mode.
    #[must_use]
    pub fn application_keypad(&self) -> bool {
        self.mode(MODE_APPLICATION_KEYPAD)
    }

    /// Returns whether the terminal should be in application cursor mode.
    #[must_use]
    pub fn application_cursor(&self) -> bool {
        self.mode(MODE_APPLICATION_CURSOR)
    }

    /// Returns whether the terminal should be in hide cursor mode.
    #[must_use]
    pub fn hide_cursor(&self) -> bool {
        self.mode(MODE_HIDE_CURSOR)
    }

    /// Returns whether the terminal should be in bracketed paste mode.
    #[must_use]
    pub fn bracketed_paste(&self) -> bool {
        self.mode(MODE_BRACKETED_PASTE)
    }

    /// Whether autowrap (DECAWM, `CSI ? 7 h`) is on; it is from the start.
    #[must_use]
    pub fn autowrap(&self) -> bool {
        !self.mode(MODE_NO_AUTOWRAP)
    }

    /// Whether insert mode (IRM, `CSI 4 h`) is on.
    #[must_use]
    pub fn insert_mode(&self) -> bool {
        self.mode(MODE_INSERT)
    }

    /// Whether the output stream has asked for win32 input mode
    /// (`CSI ?9001h`) at any point.  See the field for why it is sticky.
    #[must_use]
    pub fn win32_input_requested(&self) -> bool {
        self.win32_input_requested
    }

    /// The extended key reporting mode of this pane: 0 standard (VT10x), 1
    /// for xterm modifyOtherKeys=1, 2 for modifyOtherKeys=2.  tmux's
    /// `#{pane_key_mode}` shows it as `VT10x`, `Ext 1` and `Ext 2`.
    #[must_use]
    pub fn extended_keys_mode(&self) -> u8 {
        self.extended_keys_mode
    }

    /// Set [`Self::extended_keys_mode`], 0 to 2.
    pub fn set_extended_keys_mode(&mut self, mode: u8) {
        self.extended_keys_mode = mode.min(2);
    }

    /// `CSI > n ; m m` (xterm XTMODKEYS), tmux input.c INPUT_CSI_MODSET:
    /// only resource 4 (modifyOtherKeys) counts, the request is ignored
    /// while `extended-keys` is off, level 2 selects mode 2, and level 1 (or
    /// any level under `always`) selects mode 1.
    pub(crate) fn xtmodkeys_set(&mut self, resource: u16, level: u16) {
        self.extended_keys_mode =
            xtmodkeys_set_mode(self.extended_keys_mode, extended_keys_option(), resource, level);
    }

    /// `CSI > n n` (xterm disable modifiers), tmux input.c INPUT_CSI_MODOFF:
    /// resource 4 drops back to the standard mode, or to mode 1 under
    /// `extended-keys always`.
    pub(crate) fn xtmodkeys_off(&mut self, resource: u16) {
        self.extended_keys_mode =
            xtmodkeys_off_mode(self.extended_keys_mode, extended_keys_option(), resource);
    }

    /// Returns the currently active [`MouseProtocolMode`].
    #[must_use]
    pub fn mouse_protocol_mode(&self) -> MouseProtocolMode {
        self.mouse_protocol_mode
    }

    /// Returns the currently active [`MouseProtocolEncoding`].
    #[must_use]
    pub fn mouse_protocol_encoding(&self) -> MouseProtocolEncoding {
        self.mouse_protocol_encoding
    }

    /// Is the application asking for mouse tracking at all?  tmux's
    /// `#{mouse_any_flag}`, `wp->base.mode & ALL_MOUSE_MODES` where
    /// `ALL_MOUSE_MODES` is `MODE_MOUSE_STANDARD|MODE_MOUSE_BUTTON|
    /// MODE_MOUSE_ALL` (format.c:1952, tmux.h:698).  The reporting ENCODING
    /// (1005/1006) is deliberately not part of it: an encoding on its own
    /// reports nothing.
    #[must_use]
    pub fn mouse_any_flag(&self) -> bool {
        self.mouse_protocol_mode != MouseProtocolMode::None
    }

    /// DECSET 1000, tmux's `#{mouse_standard_flag}` / `MODE_MOUSE_STANDARD`
    /// (format.c:2003).  X10 tracking (DECSET 9) counts here too: tmux does
    /// not implement 9 at all, this parser does, and it is the same
    /// press-only report `1000` extends.
    #[must_use]
    pub fn mouse_standard_flag(&self) -> bool {
        matches!(
            self.mouse_protocol_mode,
            MouseProtocolMode::Press | MouseProtocolMode::PressRelease
        )
    }

    /// DECSET 1002, tmux's `#{mouse_button_flag}` / `MODE_MOUSE_BUTTON`
    /// (format.c:1964): motion reported while a button is held.
    #[must_use]
    pub fn mouse_button_flag(&self) -> bool {
        self.mouse_protocol_mode == MouseProtocolMode::ButtonMotion
    }

    /// DECSET 1003, tmux's `#{mouse_all_flag}` / `MODE_MOUSE_ALL`
    /// (format.c:1940): motion reported with no button held.
    #[must_use]
    pub fn mouse_all_flag(&self) -> bool {
        self.mouse_protocol_mode == MouseProtocolMode::AnyMotion
    }

    /// DECSET 1005, tmux's `#{mouse_utf8_flag}` / `MODE_MOUSE_UTF8`
    /// (format.c:2015).
    #[must_use]
    pub fn mouse_utf8_flag(&self) -> bool {
        self.mouse_encoding_flags & Self::ENCODING_UTF8 != 0
    }

    /// DECSET 1006, tmux's `#{mouse_sgr_flag}` / `MODE_MOUSE_SGR`
    /// (format.c:1991).
    #[must_use]
    pub fn mouse_sgr_flag(&self) -> bool {
        self.mouse_encoding_flags & Self::ENCODING_SGR != 0
    }

    /// Returns the window title set via OSC 0 or OSC 2.
    #[must_use]
    pub fn title(&self) -> &str {
        &self.osc_title
    }

    /// Store a window title set via OSC 0 or OSC 2.
    pub fn set_title(&mut self, raw: &[u8]) {
        if let Ok(s) = std::str::from_utf8(raw) {
            self.osc_title = s.to_string();
        }
    }

    /// `CSI 22 ; 0 t` / `CSI 22 ; 2 t`: save the title (input.c:2187-2196
    /// at tag 3.8). At most ten are kept, and the oldest goes first.
    pub(crate) fn push_title(&mut self) {
        if self.title_stack.len() >= TITLE_STACK_MAX {
            self.title_stack.remove(0);
        }
        self.title_stack.push(self.osc_title.clone());
    }

    /// `CSI 23 ; 0 t` / `CSI 23 ; 2 t`: restore the newest saved title, or
    /// nothing when none is saved (input.c:2198-2209, screen.c:321-337).
    pub(crate) fn pop_title(&mut self) {
        if let Some(title) = self.title_stack.pop() {
            self.title_reset = title.is_empty();
            self.osc_title = title;
        }
    }

    /// True once after `CSI 23 ; 0 t` restored a title saved before any was
    /// set: the pane's title is to go back to its first one. Taking it
    /// clears it.
    pub fn take_title_reset(&mut self) -> bool {
        std::mem::take(&mut self.title_reset)
    }

    /// Returns the path announced by the shell via OSC 7, if any.
    #[must_use]
    pub fn path(&self) -> Option<&str> {
        self.osc7_path.as_deref()
    }

    /// Store a path announced via OSC 7.
    /// The raw URI is parsed: `file://host/path` → `/path`.
    pub fn set_path(&mut self, raw: &[u8]) {
        if let Ok(s) = std::str::from_utf8(raw) {
            let path = parse_osc7_uri(s);
            if !path.is_empty() {
                self.osc7_path = Some(path);
            }
        }
    }

    /// Store a path announced via ConEmu's `OSC 9 ; 9 ; <cwd>` (issue #615).
    ///
    /// Unlike OSC 7 this payload is a plain filesystem path, not a URL, so it
    /// must NOT be percent-decoded: `%` is a legal Windows filename character
    /// and `C:\tmp\100%20` is a directory name, not an escape.  ConEmu wraps
    /// the value in double quotes and Windows Terminal does not, so both are
    /// accepted.  Shares the OSC 7 slot: both answer the same question, and
    /// the most recent announcement wins.
    pub fn set_path_literal(&mut self, raw: &[u8]) {
        if let Ok(s) = std::str::from_utf8(raw) {
            let path = s.trim().trim_matches('"');
            if !path.is_empty() {
                self.osc7_path = Some(path.to_string());
            }
        }
    }

    /// Live OSC 7501 records, independent of the active terminal grid.
    pub fn program_status(&self) -> &crate::ProgramStatuses {
        &self.program_status
    }

    /// Mutable records for acknowledgement and attached-process exit cleanup.
    pub fn program_status_mut(&mut self) -> &mut crate::ProgramStatuses {
        &mut self.program_status
    }

    /// Whether OSC 7501 is accepted. Off, the default, reports are not stored
    /// and the capability query draws no reply: the sequence is handled as an
    /// unknown OSC, exactly as before OSC 7501 support. Turning it off
    /// withdraws every stored record.
    pub fn set_program_status_enabled(&mut self, enabled: bool) {
        if self.program_status_enabled == enabled { return; }
        self.program_status_enabled = enabled;
        if !enabled { self.program_status.clear(); }
    }

    /// See [`Screen::set_program_status_enabled`].
    pub fn program_status_enabled(&self) -> bool {
        self.program_status_enabled
    }

    /// Enable ordered query capture. The host must drain queries after processing.
    pub fn capture_queries(&mut self, enabled: bool) {
        self.capture_queries = enabled;
        if !enabled { self.pending_queries.clear(); }
    }

    /// Drain queries in parser dispatch order. Snapshots do not capture queries.
    pub fn take_queries(&mut self) -> Vec<crate::TerminalQuery> {
        std::mem::take(&mut self.pending_queries)
    }

    /// A DECRQM with the mode's value as it stands here, in the stream, where
    /// tmux answers it (`INPUT_CSI_QUERY`, input.c:1638-1650, and
    /// `INPUT_CSI_QUERY_PRIVATE`, input.c:1651-1722 at tag 3.8). Any other
    /// query is returned as it is.
    ///
    /// `CSI ? 996 n` takes the pane's own background as it stands here, for
    /// the reply tmux makes at this point (`input_report_current_theme`,
    /// input.c:3723 at tag 3.8).
    ///
    /// Kept out of line: the parser calls it for every query from
    /// `csi_dispatch`, and inlined there it cost about 7% on a stream of
    /// cursor moves and erases, which asks nothing.
    #[cold]
    #[inline(never)]
    pub(crate) fn decrqm(&self, query: crate::TerminalQuery) -> crate::TerminalQuery {
        let onoff = |on: bool| if on { 1 } else { 2 };
        match query {
            crate::TerminalQuery::DecrqmPrivate { mode, .. } => {
                let value = match mode {
                    1 => Some(onoff(self.application_cursor())),
                    3 => Some(4),
                    6 => Some(onoff(self.origin_mode())),
                    7 => Some(onoff(self.autowrap())),
                    12 => (self.cursor_style.shape != 0 || self.cursor_style.blinking_set)
                        .then(|| onoff(self.cursor_style.blinking)),
                    25 => Some(onoff(!self.hide_cursor())),
                    47 | 1047 | 1049 => Some(onoff(self.alternate_screen())),
                    1000 => Some(onoff(self.mouse_standard_flag())),
                    1002 => Some(onoff(self.mouse_button_flag())),
                    1003 => Some(onoff(self.mouse_all_flag())),
                    1004 => Some(onoff(self.focus_reporting)),
                    1005 => Some(onoff(self.mouse_utf8_flag())),
                    1006 => Some(onoff(self.mouse_sgr_flag())),
                    2004 => Some(onoff(self.bracketed_paste())),
                    2026 => None,
                    2031 => Some(onoff(self.theme_updates())),
                    _ => Some(0),
                };
                crate::TerminalQuery::DecrqmPrivate { mode, value }
            }
            crate::TerminalQuery::DecrqmAnsi { mode, .. } => crate::TerminalQuery::DecrqmAnsi {
                mode,
                value: if mode == 4 { onoff(self.insert_mode()) } else { 0 },
            },
            crate::TerminalQuery::ColourScheme { .. } => crate::TerminalQuery::ColourScheme {
                background: self.default_background(),
            },
            other => other,
        }
    }

    /// Queries past [`crate::MAX_PENDING_QUERIES`] before the host drains them
    /// are not captured, so pane output cannot make the host build and send
    /// replies without bound.
    pub(crate) fn query(&mut self, query: crate::TerminalQuery) {
        if self.capture_queries && self.pending_queries.len() < crate::MAX_PENDING_QUERIES {
            self.pending_queries.push(query);
        }
    }

    /// Returns the most recent OSC 9;4 progress indicator state, if any.
    /// `Some((state, value))` once an OSC 9;4 has been received, even when
    /// state==0 (hide); `None` when none has ever been received. Consumers
    /// (psmux server) forward this to the host terminal so tools like
    /// GitHub Copilot CLI keep working inside a pane.
    #[must_use]
    pub fn progress(&self) -> Option<(u8, u8)> {
        self.osc94_progress
    }

    /// Store an OSC 9;4 progress indicator, as tmux's
    /// `screen_set_progress_bar` (screen.c:344 at tag 3.8) does: the state
    /// always changes, and the value only when one is given and the state is
    /// not indeterminate (3). State is clamped to 0..=4 and value to 0..=100.
    pub fn set_progress(&mut self, state: u8, value: Option<u8>) {
        let s = state.min(4);
        let last = self.osc94_progress.map_or(0, |(_, v)| v);
        let v = match value {
            Some(v) if s != 3 => v.min(100),
            _ => last,
        };
        self.osc94_progress = Some((s, v));
    }

    /// Records a sixel image at the current cursor position and returns its
    /// assigned id.  The image is tagged with the active grid (`on_alt`), its
    /// absolute-line anchor and current column, then pruned against the active
    /// grid.  Mirrors the `set_progress` side-channel; called by the parser
    /// from `unhook` once a full sixel DCS has been reconstructed.
    ///
    /// An image under it on the same grid is marked as written over in each
    /// cell where the new one sets every pixel the older one sets there (see
    /// [`crate::image::SixelImage::cell_masks`]), and an image with no cell
    /// left is dropped: the pane's console host shows only the new image
    /// there.  A program that draws frames in one place, as chafa plays a
    /// GIF, left every frame stacked under the last until the cap of 64; from
    /// then on each frame evicted the oldest, and the client drew the 63 left
    /// again.
    pub fn add_image(&mut self, mut img: crate::image::SixelImage) -> u64 {
        let id = crate::image::next_image_id();
        img.id = id;
        img.on_alt = self.mode(MODE_ALTERNATE_SCREEN);
        img.anchor_line = self.grid().absolute_line_of_cursor();
        img.anchor_col = self.grid().pos().col;
        if !img.cell_masks.is_empty() {
            img.hid = self.hide_images_under(&img);
        }
        self.sixel_images.push(img);
        self.prune_images();
        id
    }

    /// The cursor row and the margins a sixel starting there is laid out in,
    /// as `(row, top, bottom)` screen rows.  A cursor below the scroll region
    /// is not confined by it.
    pub(crate) fn sixel_text_area(&self) -> (u16, u16, u16) {
        let grid = self.grid();
        let row = grid.pos().row;
        let (top, bottom) = grid.scroll_margins();
        if row > bottom {
            (row, 0, grid.size().rows - 1)
        } else {
            (row, top, bottom)
        }
    }

    /// Ends a sixel the way the pane's console host does: `scroll` line feeds
    /// at the bottom margin to make room, then the text cursor goes to `row`,
    /// back in the column the image started in. The lines scrolled in take
    /// the current background, as tmux's do (screen-write.c:3120 at tag 3.8).
    pub(crate) fn finish_sixel(&mut self, scroll: u16, row: u16, col: u16) {
        let (_, _, bottom) = self.sixel_text_area();
        let fill = self.attrs.erased();
        let grid = self.grid_mut();
        if scroll > 0 {
            grid.row_set(bottom);
            grid.row_inc_scroll(scroll, fill);
        }
        grid.row_set(row);
        grid.col_set(col);
    }

    /// Returns the sixel images currently retained on this screen (both grids).
    /// Consumers filter by the active grid via `on_alt` as needed.
    #[must_use]
    pub fn images(&self) -> &[crate::image::SixelImage] {
        &self.sixel_images
    }

    /// Absolute logical line shown at viewport row 0 (scrollback offset 0) of
    /// the currently-active grid.  Equals `first_line + retained_scrollback_rows`.
    /// The server converts a sixel image's absolute `anchor_line` into a
    /// viewport-relative draw row with this value (subtracting the current
    /// scrollback offset); see [`crate::image`] and the sixel design.
    #[must_use]
    pub fn drawing_top_line(&self) -> u64 {
        let g = self.grid();
        g.first_line().saturating_add(
            u64::try_from(g.scrollback_filled()).unwrap_or(u64::MAX),
        )
    }

    /// Prunes images owned by the currently-active grid whose anchor has
    /// scrolled off retained scrollback (`anchor_line + cell_height <=
    /// first_line`), then caps the active grid to 64 images (evicting the lowest
    /// `anchor_line` first).  Runs after every `add_image`.
    ///
    /// Deviation from the sixel design (section 2): the design's prune retains
    /// ONLY images whose `on_alt` matches the active grid, which would drop a
    /// main-grid image the instant an alt-screen image is added.  That breaks
    /// the "main-grid image survives an alt session" contract, so we leave
    /// inactive-grid images untouched here.  Their scroll-off is judged against
    /// their own grid's `first_line`, and they are removed wholesale by
    /// `exit_alternate_grid` (alt images) or `drop_current_grid_images`.
    fn prune_images(&mut self) {
        let on_alt = self.mode(MODE_ALTERNATE_SCREEN);
        let first_line = self.grid().first_line();
        self.sixel_images.retain(|img| {
            img.on_alt != on_alt
                || img.anchor_line + u64::from(img.cell_height) > first_line
        });
        // Cap the ACTIVE grid at 64, evicting the oldest (lowest anchor_line)
        // first; inactive-grid images do not count against this cap.
        const MAX_IMAGES: usize = 64;
        loop {
            let active = self
                .sixel_images
                .iter()
                .filter(|img| img.on_alt == on_alt)
                .count();
            if active <= MAX_IMAGES {
                break;
            }
            if let Some((idx, _)) = self
                .sixel_images
                .iter()
                .enumerate()
                .filter(|(_, img)| img.on_alt == on_alt)
                .min_by_key(|(_, img)| img.anchor_line)
            {
                self.sixel_images.remove(idx);
            } else {
                break;
            }
        }
    }

    /// Marks the cells of the images on `new`'s grid that `new` hides: those
    /// where `new` sets every pixel the older image sets.  Both images start
    /// at a cell's top left corner, so their cell masks line up.  An older
    /// image with no mask is taken to set every pixel it reaches.
    fn hide_images_under(&mut self, new: &crate::image::SixelImage) -> Vec<u64> {
        let (cell_px_w, cell_px_h) = crate::image::DEFAULT_CELL_PX;
        // How far into its cell `cell` an image `px` pixels wide or tall reaches.
        let reach = |px: u32, cell: u16, cell_px: u32| px.saturating_sub(u32::from(cell) * cell_px).min(cell_px);
        // The mask of a whole cell, worked out once: an older image with no
        // mask is compared cell by cell with every image drawn over it.
        let full = crate::image::cell_mask_reaching(cell_px_w, cell_px_h);
        let mut any_all = false;
        for img in self.sixel_images.iter_mut().filter(|img| img.on_alt == new.on_alt) {
            let top = img.anchor_line.max(new.anchor_line);
            let bottom = (img.anchor_line + u64::from(img.cell_height))
                .min(new.anchor_line + u64::from(new.cell_height));
            let left = img.anchor_col.max(new.anchor_col);
            let right = img.anchor_col.saturating_add(img.cell_width)
                .min(new.anchor_col.saturating_add(new.cell_width));
            for line in top..bottom {
                let row_of = |anchor: u64| u16::try_from(line - anchor).unwrap_or(u16::MAX);
                let (nr, or) = (row_of(new.anchor_line), row_of(img.anchor_line));
                for col in left..right {
                    let (nc, oc) = (col - new.anchor_col, col - img.anchor_col);
                    let cell = |r: u16, c: u16, w: u16| usize::from(r) * usize::from(w) + usize::from(c);
                    let Some(new_mask) = new.cell_masks.get(cell(nr, nc, new.cell_width)) else {
                        continue;
                    };
                    // An older image with no mask sets a pixel in each of its
                    // cells, which a cell the new image leaves empty cannot hide.
                    if img.is_erased(or, oc) || (img.cell_masks.is_empty() && *new_mask == [0; 4]) {
                        continue;
                    }
                    let old_mask = img.cell_masks.get(cell(or, oc, img.cell_width)).copied().unwrap_or_else(|| {
                        let (w, h) = (reach(img.px_width, oc, cell_px_w), reach(img.px_height, or, cell_px_h));
                        if (w, h) == (cell_px_w, cell_px_h) {
                            full
                        } else {
                            crate::image::cell_mask_reaching(w, h)
                        }
                    });
                    if old_mask.iter().zip(new_mask).all(|(o, n)| o & !n == 0) {
                        img.erase_cells(or, oc, oc + 1);
                    }
                }
            }
            any_all |= img.is_all_erased();
        }
        let mut hid = Vec::new();
        if any_all {
            self.sixel_images.retain(|img| {
                let gone = img.is_all_erased();
                if gone && img.on_alt == new.on_alt {
                    hid.push(img.id);
                }
                !gone
            });
        }
        hid
    }

    /// Drops every image owned by the currently-active grid.  Used by CSI 2J /
    /// 3J, which clear the visible screen (and, for 3J, scrollback) and so
    /// invalidate any anchored image on that grid.
    fn drop_current_grid_images(&mut self) {
        let on_alt = self.mode(MODE_ALTERNATE_SCREEN);
        self.sixel_images.retain(|img| img.on_alt != on_alt);
    }

    /// Text or an erase was written over columns `col0..col1` of the `lines`
    /// absolute lines from `line`: mark those cells of the current grid's
    /// images as written over (see [`crate::image::SixelImage::erase_cells`]),
    /// and drop an image with no cell left.
    fn erase_image_cells(&mut self, line: u64, lines: u64, col0: u16, col1: u16) {
        if self.sixel_images.is_empty() || lines == 0 || col0 >= col1 {
            return;
        }
        let on_alt = self.mode(MODE_ALTERNATE_SCREEN);
        let end = line.saturating_add(lines);
        let mut any_all = false;
        for img in self.sixel_images.iter_mut().filter(|img| img.on_alt == on_alt) {
            let top = img.anchor_line;
            let bottom = top + u64::from(img.cell_height);
            let left = img.anchor_col;
            let right = left.saturating_add(img.cell_width);
            if end <= top || line >= bottom || col1 <= left || col0 >= right {
                continue;
            }
            let (c0, c1) = (col0.max(left) - left, col1.min(right) - left);
            for abs in line.max(top)..end.min(bottom) {
                img.erase_cells(u16::try_from(abs - top).unwrap_or(u16::MAX), c0, c1);
            }
            any_all |= img.is_all_erased();
        }
        if any_all {
            self.sixel_images.retain(|img| !img.is_all_erased());
        }
    }

    /// Drain exact notifications and enabled tmux passthrough bodies, once, in order.
    pub fn take_host_events(&mut self) -> Vec<crate::HostEvent> {
        self.host_events.take()
    }

    /// Queue an unescaped passthrough body as the parser does for an enabled
    /// `DCS tmux;`. Public so server tests can queue one without flipping
    /// the process wide `allow-passthrough` flag under parallel tests.
    #[doc(hidden)]
    pub fn push_host_passthrough(&mut self, bytes: Vec<u8>) {
        self.host_events.push(bytes, true);
    }

    /// Store an OSC 52 clipboard copy request emitted by the child.
    /// `selector` is the raw selector field (e.g. `b"c"`), `data` is the
    /// base64-encoded payload exactly as received.  Later writes overwrite
    /// earlier ones until [`Screen::take_clipboard`] consumes the slot.
    pub fn set_clipboard(&mut self, selector: &[u8], data: &[u8]) {
        self.osc52_clipboard = Some((selector.to_vec(), data.to_vec()));
    }

    /// Returns and clears any pending OSC 52 clipboard payload.  Consume-once:
    /// after a successful drain this returns `None` until the next OSC 52
    /// arrives.  Used by the psmux server to forward child-emitted clipboard
    /// requests onto `App.clipboard_osc52`, which the client re-emits as an
    /// OSC 52 sequence on its own stdout so the host terminal (Windows
    /// Terminal, etc.) can perform the actual copy.
    pub fn take_clipboard(&mut self) -> Option<(Vec<u8>, Vec<u8>)> {
        self.osc52_clipboard.take()
    }

    // ---- OSC 4 / OSC 104 per pane colour palette (issue #685) ----

    /// This pane's palette, or `None` when no OSC 4 has ever been accepted.
    ///
    /// Serialisers take this once per pane per frame and hand it to
    /// [`resolve_colour`](Self::resolve_colour), so a pane without a palette
    /// pays a single null check for the whole frame.
    #[must_use]
    pub fn colour_palette(&self) -> Option<&crate::palette::ColourPalette> {
        match &self.pane_colours {
            Some(colours) => Some(&colours.merged),
            None => self.palette.as_deref(),
        }
    }

    /// The RGB override for one index, if set.  tmux's `colour_palette_get`
    /// (`colour.c:1251`).
    #[must_use]
    pub fn palette_entry(&self, idx: u8) -> Option<(u8, u8, u8)> {
        let own = self.palette.as_ref().and_then(|p| p.get(idx));
        match &self.pane_colours {
            // colour_palette_get (colour.c:1251-1268): the OSC 4 entry, then
            // the pane-colours default.
            Some(colours) => own.or_else(|| colours.defaults.get(idx)),
            None => own,
        }
    }

    /// Set or unset one palette entry.  Returns `true` when the stored value
    /// changed, mirroring `colour_palette_set` (`colour.c:1272`), whose return
    /// is what makes tmux schedule a full redraw.
    pub fn set_palette_entry(
        &mut self,
        idx: u8,
        rgb: Option<(u8, u8, u8)>,
    ) -> bool {
        if rgb.is_none() && self.palette.is_none() {
            // Nothing allocated, nothing to unset: tmux returns 0 here too
            // rather than allocating 256 slots for a reset.
            return false;
        }
        let palette = self
            .palette
            .get_or_insert_with(|| Box::new(crate::palette::ColourPalette::default()));
        if palette.set(idx, rgb) {
            self.palette_generation = self.palette_generation.wrapping_add(1);
            if let Some(colours) = self.pane_colours.as_mut() {
                colours.overlay(idx, rgb);
            }
            true
        } else {
            false
        }
    }

    /// Drop the whole palette (`colour_palette_clear`, `colour.c:1227`),
    /// which holds the program's default colours too. Returns `true` when an
    /// entry was dropped.
    pub fn clear_palette(&mut self) -> bool {
        self.default_colours = self.default_colours.without_program();
        let dropped = self.palette.take().is_some_and(|p| !p.is_empty());
        if dropped {
            self.palette_generation = self.palette_generation.wrapping_add(1);
            if let Some(colours) = self.pane_colours.as_mut() {
                colours.merged = colours.defaults.clone();
            }
        }
        dropped
    }

    /// Install the pane's `pane-colours` default palette (issue #980), or
    /// drop it with `None`.  tmux rebuilds it whenever the option changes or
    /// the pane is created or moved (options.c:1411-1414, window.c:1333,
    /// cmd-join-pane.c:508); psmux's server calls this at the same moments.
    /// Returns `true` when it changed.
    pub fn set_pane_colours(
        &mut self,
        defaults: Option<crate::palette::ColourPalette>,
    ) -> bool {
        let defaults = defaults.filter(|d| !d.is_empty());
        if self.pane_colours.as_ref().map(|c| &c.defaults) == defaults.as_ref() {
            return false;
        }
        self.pane_colours = defaults
            .map(|d| Box::new(PaneColours::new(d, self.palette.as_deref())));
        self.palette_generation = self.palette_generation.wrapping_add(1);
        true
    }

    /// The pane-colours default palette as installed, if any.
    #[must_use]
    pub fn pane_colours(&self) -> Option<&crate::palette::ColourPalette> {
        self.pane_colours.as_ref().map(|c| &c.defaults)
    }

    /// A counter bumped on every accepted palette change.  The pane reader
    /// thread uses it to notice that the mirror it keeps for the OSC 4 query
    /// responder is stale, without walking 256 entries per output batch.
    #[must_use]
    pub fn palette_generation(&self) -> u64 {
        self.palette_generation
    }

    /// Replace an indexed colour with this pane's palette RGB.  This is the
    /// substitution tmux performs in `tty_check_fg` / `tty_check_bg` /
    /// `tty_check_us` (`tty.c:2822`, `2892`, `2945`) just before the cell
    /// reaches the terminal.  A pane with no palette returns `c` untouched.
    #[inline]
    #[must_use]
    pub fn resolve_colour(&self, c: crate::attrs::Color) -> crate::attrs::Color {
        match self.colour_palette() {
            Some(p) => p.resolve(c),
            None => c,
        }
    }

    /// Begin an OSC 8 hyperlink: intern `uri` and set it as the current pen's
    /// link so cells written afterwards carry it.  `_id_params` is the OSC 8
    /// id field (e.g. `id=foo`); we key on the URI, which is sufficient for
    /// rendering.  An empty `uri` clears the current link.
    pub fn set_hyperlink(&mut self, _id_params: &[u8], uri: &[u8]) {
        if uri.is_empty() {
            self.attrs.link = 0;
            return;
        }
        let uri = String::from_utf8_lossy(uri);
        let id = if let Some(pos) =
            self.hyperlinks.iter().position(|u| u == uri.as_ref())
        {
            pos + 1
        } else {
            self.hyperlinks.push(uri.into_owned());
            self.hyperlinks.len()
        };
        self.attrs.link = id as u32;
    }

    /// Clear the current pen hyperlink (OSC 8 with an empty URI).
    pub fn clear_hyperlink(&mut self) {
        self.attrs.link = 0;
    }

    /// Resolve a hyperlink id (as stored in `Attrs.link`) to its URI.
    #[must_use]
    pub fn hyperlink_uri(&self, id: u32) -> Option<&str> {
        if id == 0 {
            return None;
        }
        // An empty entry is one `reset_hyperlinks` freed.
        self.hyperlinks
            .get((id - 1) as usize)
            .map(String::as_str)
            .filter(|uri| !uri.is_empty())
    }

    /// Peek at the pending OSC 52 clipboard payload without consuming it.
    /// Returns `None` if no copy request is currently staged.
    #[must_use]
    pub fn clipboard(&self) -> Option<(&[u8], &[u8])> {
        self.osc52_clipboard
            .as_ref()
            .map(|(s, d)| (s.as_slice(), d.as_slice()))
    }

    /// Returns the most recently captured shell-integration command identity,
    /// if any, or `None` when the shell is idle. See the
    /// [`Screen::osc_shell_command`] field doc for the OSC sources and clearing
    /// rules.
    ///
    /// This is the authoritative signal for #{pane_current_command} when
    /// shell integration is enabled; consumers fall back to a process-tree
    /// heuristic when this returns `None`.
    #[must_use]
    pub fn shell_command(&self) -> Option<&str> {
        self.osc_shell_command.as_deref()
    }

    /// Set the shell-integration command. Pass `Some(cmd)` to mark a command as
    /// starting, `None` to clear. See the [`Screen::osc_shell_command`] field
    /// doc for which OSC sequences drive each.
    pub(crate) fn set_shell_command(&mut self, cmd: Option<String>) {
        self.osc_shell_command = cmd;
    }

    /// OSC 133, the shell's marks, put on the cursor's line as tmux's
    /// `input_osc_133` does (input.c:3266-3337 at tag 3.8). Only the first
    /// character of the kind counts, as tmux switches on `*p`: `A` and `N`
    /// start a prompt, so does `P` unless it carries `k=s` (a continuation
    /// prompt; tmux looks for the first `;k=s` and wants `;` or the end
    /// after it), and `C` starts a command's output. tmux also
    /// keeps the columns and the `B`, `I` and `D` lines, which nothing here
    /// reads. The pane's prompt and command change too, with the event for
    /// the hooks ([`crate::ShellCommand`]).
    pub(crate) fn shell_mark(&mut self, kind: &[u8], rest: &[&[u8]]) {
        if let Some(event) = self.shell.apply(kind, rest, crate::shell_command::now()) {
            if self.shell_events.len() < crate::MAX_SHELL_EVENTS {
                self.shell_events.push(event);
            }
        }
        let marks = match kind.first() {
            Some(b'A' | b'N') => crate::row::PROMPT_START,
            Some(b'P') => {
                let second = rest
                    .iter()
                    .find(|p| p.starts_with(b"k=s"))
                    .is_some_and(|p| *p == b"k=s");
                if second {
                    return;
                }
                crate::row::PROMPT_START
            }
            Some(b'C') => crate::row::OUTPUT_START,
            _ => return,
        };
        self.grid_mut().mark_cursor_row(marks);
    }

    /// The nearest line after `line` (`down`) or before it where a shell
    /// prompt starts, or with `output` where a command's output starts, for
    /// copy mode's `next-prompt` and `previous-prompt` (`window_copy_cursor_prompt`,
    /// window-copy.c:6861-6907 at tag 3.8). Lines are counted from the oldest
    /// one in the history of the grid in use, the numbering
    /// [`Screen::active_scrollback_filled`] goes with. `None` when there is
    /// no such line, in which case tmux does nothing.
    #[must_use]
    pub fn prompt_line(&self, line: usize, down: bool, output: bool) -> Option<usize> {
        let marks = if output {
            crate::row::OUTPUT_START
        } else {
            crate::row::PROMPT_START
        };
        self.grid().marked_line(line, down, marks)
    }

    /// Returns `true` if a screen clear (CSI 2J) was detected while
    /// squelch was pending, signalling that `cls`/`clear` finished.
    /// Calling this does NOT clear the flag; use [`take_squelch_cleared`]
    /// for a consume-style check.
    #[must_use]
    pub fn squelch_cleared(&self) -> bool {
        self.squelch_cleared
    }

    /// Returns `true` and resets the flag if screen clear was detected.
    pub fn take_squelch_cleared(&mut self) -> bool {
        let v = self.squelch_cleared;
        self.squelch_cleared = false;
        v
    }

    /// Returns `true` if one or more audible bells (standalone BEL, not OSC
    /// terminators) were received since the last call.  Resets the counter.
    pub fn take_audible_bell(&mut self) -> bool {
        let v = self.audible_bell_count;
        self.audible_bell_count = 0;
        v > 0
    }

    /// The pane's last prompt and its current or last command, from OSC 133.
    #[must_use]
    pub fn shell_state(&self) -> crate::ShellCommand {
        self.shell
    }

    /// Take the OSC 133 events since the last call, oldest first.
    pub fn take_shell_events(&mut self) -> Vec<crate::ShellEvent> {
        std::mem::take(&mut self.shell_events)
    }

    /// Arm the squelch detector: the next CSI 2J or CSI 3J will
    /// set `squelch_cleared` to `true`.
    pub fn set_squelch_clear_pending(&mut self, v: bool) {
        self.squelch_clear_pending = v;
    }

    /// True while the squelch detector is armed and no CSI 2J/3J has arrived
    /// since.  Read only: unlike [`take_squelch_cleared`], asking does not
    /// disturb the layout serialiser's signal.  The server arms it just before
    /// injecting `cd <dir>; cls`, so once it reads false again the injected
    /// `cd` has run.
    #[must_use]
    pub fn squelch_clear_armed(&self) -> bool {
        self.squelch_clear_pending
    }

    /// Internal: fire the squelch signal if armed.
    fn check_squelch_signal(&mut self) {
        if self.squelch_clear_pending {
            self.squelch_cleared = true;
            self.squelch_clear_pending = false;
        }
    }

    /// Returns the currently active foreground color.
    #[must_use]
    pub fn fgcolor(&self) -> crate::Color {
        self.attrs.fgcolor
    }

    /// Returns the currently active background color.
    #[must_use]
    pub fn bgcolor(&self) -> crate::Color {
        self.attrs.bgcolor
    }

    /// Returns whether newly drawn text should be rendered with the bold text
    /// attribute.
    #[must_use]
    pub fn bold(&self) -> bool {
        self.attrs.bold()
    }

    /// Returns whether newly drawn text should be rendered with the dim text
    /// attribute.
    #[must_use]
    pub fn dim(&self) -> bool {
        self.attrs.dim()
    }

    /// Returns whether newly drawn text should be rendered with the italic
    /// text attribute.
    #[must_use]
    pub fn italic(&self) -> bool {
        self.attrs.italic()
    }

    /// Returns whether newly drawn text should be rendered with the
    /// underlined text attribute.
    #[must_use]
    pub fn underline(&self) -> bool {
        self.attrs.underline()
    }

    /// Returns the extended underline style of the current drawing attributes.
    #[must_use]
    pub fn underline_style(&self) -> crate::attrs::UnderlineStyle {
        self.attrs.underline_style()
    }

    /// Returns the underline colour of the current drawing attributes.
    #[must_use]
    pub fn ulcolor(&self) -> crate::Color {
        self.attrs.ulcolor()
    }

    /// Returns whether newly drawn text should be rendered with the inverse
    /// text attribute.
    #[must_use]
    pub fn inverse(&self) -> bool {
        self.attrs.inverse()
    }

    pub(crate) fn grid(&self) -> &crate::grid::Grid {
        if self.mode(MODE_ALTERNATE_SCREEN) {
            &self.alternate_grid
        } else {
            &self.grid
        }
    }

    fn grid_mut(&mut self) -> &mut crate::grid::Grid {
        if self.mode(MODE_ALTERNATE_SCREEN) {
            &mut self.alternate_grid
        } else {
            &mut self.grid
        }
    }

    fn enter_alternate_grid(&mut self) {
        let entering = !self.mode(MODE_ALTERNATE_SCREEN);
        if entering {
            let pos = self.grid.pos();
            self.alternate_saved_cursor = Some((pos.col, pos.row));
        }
        self.grid_mut().set_scrollback(0);
        self.set_mode(MODE_ALTERNATE_SCREEN);
        self.alternate_grid.allocate_rows();
        if entering {
            // tmux has one cursor for both screens, so it stays where it was
            // (screen_alternate_on, screen.c at tag 3.8), and both console
            // hosts keep it too. The alternate grid keeps a cursor of its
            // own, which would otherwise start at 0,0 or where the last
            // alternate session left it (#1032 follow up).
            let pos = self.grid.pos();
            self.alternate_grid.set_pos_absolute(pos);
        }
        // Start the alternate screen's DECSC slot clean so a value left by a
        // previous alternate-screen session cannot surface in this one.
        self.alternate_saved_attrs = crate::attrs::Attrs::default();
        self.alternate_saved_charsets = crate::charset::Charsets::default();
    }

    fn exit_alternate_grid(&mut self) {
        // Issue #88: when the user has opted in via `alternate-screen
        // off`, append the alt grid's currently-visible rows to the
        // main grid's scrollback BEFORE flipping the mode.  Done in
        // this order so the rows are read off the alt grid (which is
        // still selected by `grid()` while MODE_ALTERNATE_SCREEN is
        // set) and pushed into the main grid's buffer.  A no-op when
        // the option is left at the default `on`.
        if !self.allow_alternate_screen {
            self.copy_alt_visible_to_main_scrollback();
        }
        // Alt-screen images are ephemeral: drop them on exit, leaving any
        // main-grid images (on_alt == false) intact.
        self.sixel_images.retain(|img| !img.on_alt);
        self.clear_mode(MODE_ALTERNATE_SCREEN);
        self.alternate_saved_cursor = None;
    }

    /// The main screen cursor `(col, row)` saved when the alternate screen
    /// was entered, `None` when the alternate screen is not in use.
    #[must_use]
    pub fn alternate_saved_cursor(&self) -> Option<(u16, u16)> {
        if self.alternate_screen() {
            self.alternate_saved_cursor
        } else {
            None
        }
    }

    /// While the alternate screen is in use, show the main screen it covers
    /// (tmux's saved grid) instead. Meant for a snapshot, never the live
    /// screen: the alternate screen stays allocated and comes back on the
    /// next write.
    pub(crate) fn show_saved_normal_grid(&mut self) {
        self.clear_mode(MODE_ALTERNATE_SCREEN);
        self.alternate_saved_cursor = None;
    }

    /// Append every non-blank visible row of the alt grid to the
    /// main grid's scrollback.  Trailing blank rows are skipped so a
    /// TUI that didn't fill the screen does not leave a tail of empty
    /// lines in scrollback.  Cheap: O(rows × cols) per exit, with the
    /// usual scrollback eviction rules applied by main grid's append.
    fn copy_alt_visible_to_main_scrollback(&mut self) {
        // Snapshot the alt grid's visible rows; we will hand them to
        // the main grid afterwards.
        let alt_rows: Vec<crate::row::Row> = self
            .alternate_grid
            .drawing_rows()
            .cloned()
            .collect();

        // Trim trailing blank rows — they're just empty lines beneath
        // the TUI's last drawn row and would clutter scrollback.
        let last_nonblank = alt_rows
            .iter()
            .rposition(|r| !r.is_blank())
            .map(|i| i + 1)
            .unwrap_or(0);

        for row in alt_rows.into_iter().take(last_nonblank) {
            self.grid.push_row_to_scrollback(row);
        }
    }

    fn save_cursor(&mut self) {
        self.grid_mut().save_cursor();
        // The cursor POSITION already lives in the per-grid slot that
        // `grid_mut()` selects; route the attributes to the matching slot so
        // the two screens cannot overwrite each other (issue #502).
        if self.mode(MODE_ALTERNATE_SCREEN) {
            self.alternate_saved_attrs = self.attrs;
            self.alternate_saved_charsets = self.charsets;
        } else {
            self.saved_attrs = self.attrs;
            self.saved_charsets = self.charsets;
        }
    }

    fn restore_cursor(&mut self) {
        self.grid_mut().restore_cursor();
        (self.attrs, self.charsets) = if self.mode(MODE_ALTERNATE_SCREEN) {
            (self.alternate_saved_attrs, self.alternate_saved_charsets)
        } else {
            (self.saved_attrs, self.saved_charsets)
        };
    }

    /// `ESC ( 0` / `ESC ( B` into G0 (`g1` false), `ESC ) 0` / `ESC ) B`
    /// into G1.
    pub(crate) fn designate_charset(&mut self, g1: bool, line_drawing: bool) {
        self.charsets.designate(g1, line_drawing);
    }

    /// SO (`shifted`) chooses G1, SI chooses G0.
    pub(crate) fn shift_charset(&mut self, shifted: bool) {
        self.charsets.shift(shifted);
    }

    /// The character a printed `c` stands for in the set in use.
    #[inline]
    pub(crate) fn charset_map(&self, c: char) -> char {
        self.charsets.map(c)
    }

    fn set_mode(&mut self, mode: u8) {
        self.modes |= mode;
    }

    fn clear_mode(&mut self, mode: u8) {
        self.modes &= !mode;
    }

    fn mode(&self, mode: u8) -> bool {
        self.modes & mode != 0
    }

    fn set_mouse_mode(&mut self, mode: MouseProtocolMode) {
        self.mouse_protocol_mode = mode;
    }

    /// DECRST for a mouse tracking mode.  tmux turns the whole family off for
    /// any of `1000`, `1001`, `1002` and `1003`
    /// (`screen_write_mode_clear(sctx, ALL_MOUSE_MODES)`, input.c:1959), and
    /// so does xterm: the three modes are one setting with three spellings,
    /// so an application that enabled `1003` and disables with a bare
    /// `ESC[?1000l` really is asking for the mouse to go quiet.  Matching only
    /// the exact mode left such a pane reporting tracking that nobody wanted,
    /// and `#{mouse_all_flag}` would have said so (#662).
    fn clear_mouse_mode(&mut self, _mode: MouseProtocolMode) {
        self.mouse_protocol_mode = MouseProtocolMode::default();
    }

    fn set_mouse_encoding(&mut self, encoding: MouseProtocolEncoding) {
        self.mouse_encoding_flags |= Self::encoding_bit(encoding);
        self.mouse_protocol_encoding = encoding;
    }

    fn clear_mouse_encoding(&mut self, encoding: MouseProtocolEncoding) {
        self.mouse_encoding_flags &= !Self::encoding_bit(encoding);
        if self.mouse_protocol_encoding == encoding {
            // Fall back to whichever of the two is still on rather than
            // straight to the default: `1005h 1006h 1006l` leaves UTF-8
            // reporting enabled, because `1005` was never withdrawn.
            self.mouse_protocol_encoding =
                if self.mouse_encoding_flags & Self::ENCODING_SGR != 0 {
                    MouseProtocolEncoding::Sgr
                } else if self.mouse_encoding_flags & Self::ENCODING_UTF8 != 0 {
                    MouseProtocolEncoding::Utf8
                } else {
                    MouseProtocolEncoding::default()
                };
        }
    }

    const ENCODING_UTF8: u8 = 0b01;
    const ENCODING_SGR: u8 = 0b10;

    fn encoding_bit(encoding: MouseProtocolEncoding) -> u8 {
        match encoding {
            MouseProtocolEncoding::Utf8 => Self::ENCODING_UTF8,
            MouseProtocolEncoding::Sgr => Self::ENCODING_SGR,
            MouseProtocolEncoding::Default => 0,
        }
    }
}

impl Screen {
    /// Fold `c` into the cell before the cursor when tmux would, and say
    /// whether `c` has been dealt with (#749). The decision is
    /// `crate::width::join`, tmux's `screen_write_combine`, which
    /// `screen_write_cell` calls before anything else; so it runs ahead of the
    /// wrap decision here too, and a character combining onto the last column
    /// never wraps.
    ///
    /// Measured one character at a time, each wide member of an emoji cluster
    /// took its own two columns, so a family of four spent eight where the
    /// child process had counted two, and everything after it drifted right.
    fn combine(&mut self, c: char, width: u16) -> bool {
        // The cell to combine with is the one the cursor follows: one column
        // back, or two when that column is the continuation of a wide cell.
        // It must really start there, so a cursor parked in the middle of a
        // wide glyph combines with nothing.
        let pos = self.grid().pos();
        let mut base = None;
        if pos.col > 0 {
            let mut base_col = pos.col - 1;
            let mut last = self.grid().drawing_cell(crate::grid::Pos {
                row: pos.row,
                col: base_col,
            });
            if pos.col != 1 && last.is_some_and(crate::Cell::is_wide_continuation) {
                base_col = pos.col - 2;
                last = self.grid().drawing_cell(crate::grid::Pos {
                    row: pos.row,
                    col: base_col,
                });
            }
            if let Some(last) = last {
                let last_width = if last.is_wide() { 2 } else { 1 };
                if pos.col - base_col == last_width && !last.is_wide_continuation() {
                    base = Some((base_col, last, usize::from(last_width)));
                }
            }
        }

        let decision = crate::width::join(
            base.map(|(_, cell, w)| (cell.contents(), w)),
            c,
            usize::from(width),
        );
        let base_col = base.map(|(col, _, _)| col);
        match (decision, base_col) {
            (crate::width::Join::Discard, _) => true,
            (crate::width::Join::NewCell, _) | (_, None) => false,
            (crate::width::Join::Combine { widen }, Some(base_col)) => {
                let appended = self
                    .grid_mut()
                    .drawing_cell_mut(crate::grid::Pos {
                        row: pos.row,
                        col: base_col,
                    })
                    .is_some_and(|cell| cell.append(c));
                if !appended {
                    // Only the cluster table refusing a new entry gets here;
                    // tmux then writes the character on its own, which for a
                    // zero width one shows nothing.
                    return width == 0;
                }
                // Force the width to 2 for modifiers and the variation
                // selector, but only from 1: a cell already two wide is left
                // alone, so `📛 VS16` stays two columns rather than four.
                if widen {
                    self.promote_cell_to_wide(pos.row, base_col, self.attrs);
                }
                true
            }
        }
    }

    /// Widen the narrow cell at (`row`, `col`) into a two column cell, taking
    /// the following cell as its continuation and advancing the cursor over
    /// it. The cursor is expected to be sitting on that following cell, which
    /// is the case for every caller (a zero-width char never moves it).
    fn promote_cell_to_wide(
        &mut self,
        row: u16,
        col: u16,
        attrs: crate::attrs::Attrs,
    ) {
        let cont = crate::grid::Pos { row, col: col + 1 };
        if cont.col >= self.grid().size().cols {
            // The base sits in the last column, so there is nowhere to put the
            // continuation. Leave the cell narrow rather than wrapping a
            // half-drawn glyph onto the next row.
            return;
        }

        // If the cell we are taking over is itself the base of a wide glyph,
        // that glyph's own continuation is about to be orphaned, so clear it.
        let clobbers_wide = self
            .grid()
            .drawing_cell(cont)
            .is_some_and(crate::Cell::is_wide);
        if clobbers_wide {
            if let Some(orphan) = self.grid_mut().drawing_cell_mut(
                crate::grid::Pos {
                    row,
                    col: cont.col + 1,
                },
            ) {
                orphan.clear(attrs);
                orphan.set_wide_continuation(false);
            }
        }

        if let Some(base) = self
            .grid_mut()
            .drawing_cell_mut(crate::grid::Pos { row, col })
        {
            base.set_wide(true);
        } else {
            return;
        }
        if let Some(cell) = self.grid_mut().drawing_cell_mut(cont) {
            cell.clear(crate::attrs::Attrs::default());
            cell.set_wide_continuation(true);
        }
        self.grid_mut().col_inc(1);
    }

    pub(crate) fn text(&mut self, c: char) {
        let pos = self.grid().pos();
        let size = self.grid().size();
        let attrs = self.attrs;

        let width = crate::width::char_width(c);
        if width.is_none() && (u32::from(c)) < 256 {
            // don't even try to draw control characters
            return;
        }
        let width: u16 = width
            .unwrap_or(1)
            .try_into()
            // width() can only return 0, 1, or 2
            .unwrap();

        if self.combine(c, width) {
            return;
        }

        // A glyph wider than the whole row can never be represented: there is
        // nowhere to put its continuation, and `size.cols - width` underflows
        // just below (#534, reachable once a pane is shrunk to one column).
        // tmux drops the glyph in this situation, showing nothing for a CJK
        // character in a one column pane, so do the same.
        if width > size.cols {
            return;
        }

        // Autowrap off and insert mode are rare, so one test of the mode
        // bits keeps them off the path of every other printed character.
        let autowrap = if self.modes & (MODE_NO_AUTOWRAP | MODE_INSERT) == 0 {
            true
        } else {
            match self.text_modes(width) {
                Some(autowrap) => autowrap,
                None => return,
            }
        };

        // it doesn't make any sense to wrap if the last column in a row
        // didn't already have contents. don't try to handle the case where a
        // character wraps because there was only one column left in the
        // previous row - literally everything handles this case differently,
        // and this is tmux behavior (and also the simplest). i'm open to
        // reconsidering this behavior, but only with a really good reason
        // (xterm handles this by introducing the concept of triple width
        // cells, which i really don't want to do).
        let mut wrap = false;
        if autowrap && pos.col > size.cols - width {
            let last_cell = self
                .grid()
                .drawing_cell(crate::grid::Pos {
                    row: pos.row,
                    col: size.cols - 1,
                })
                // pos.row is valid, since it comes directly from
                // self.grid().pos() which we assume to always have a valid
                // row value. size.cols - 1 is also always a valid column.
                .unwrap();
            if last_cell.has_contents() || last_cell.is_wide_continuation() {
                wrap = true;
            }
        }
        let fill = self.attrs.erased();
        self.grid_mut().col_wrap(width, wrap, fill);
        let pos = self.grid().pos();
        // The hot path for every printed character: skip the image check
        // entirely when the pane holds no image.
        if !self.sixel_images.is_empty() {
            let line = self.grid().absolute_line_of_cursor();
            self.erase_image_cells(line, 1, pos.col, pos.col + width);
        }

        // After a resize, cells may be in inconsistent states (e.g.
        // a wide char at the last column without its continuation).
        // Use safe accessors to avoid panics on out-of-bounds.
        if let Some(cell_ref) = self.grid().drawing_cell(pos) {
            if cell_ref.is_wide_continuation() {
                if let Some(prev_cell) = self
                    .grid_mut()
                    .drawing_cell_mut(crate::grid::Pos {
                        row: pos.row,
                        col: pos.col - 1,
                    })
                {
                    prev_cell.clear(attrs);
                }
            }
        }

        let is_wide_at_pos = self
            .grid()
            .drawing_cell(pos)
            .map_or(false, |c| c.is_wide());
        if is_wide_at_pos {
            if let Some(next_cell) = self
                .grid_mut()
                .drawing_cell_mut(crate::grid::Pos {
                    row: pos.row,
                    col: pos.col + 1,
                })
            {
                next_cell.set(' ', attrs);
            }
        }

        if let Some(cell) = self
            .grid_mut()
            .drawing_cell_mut(pos)
        {
            cell.set(c, attrs);
        } else {
            return;
        }
        self.grid_mut().col_inc(1);
        if width > 1 {
            let pos = self.grid().pos();
            let is_wide_here = self
                .grid()
                .drawing_cell(pos)
                .map_or(false, |c| c.is_wide());
            if is_wide_here {
                let next_next_pos = crate::grid::Pos {
                    row: pos.row,
                    col: pos.col + 1,
                };
                if let Some(next_next_cell) = self
                    .grid_mut()
                    .drawing_cell_mut(next_next_pos)
                {
                    next_next_cell.clear(attrs);
                    if next_next_pos.col == size.cols - 1 {
                        if let Some(row) = self.grid_mut()
                            .drawing_row_mut(pos.row)
                        {
                            row.wrap(false);
                        }
                    }
                }
            }
            if let Some(next_cell) = self
                .grid_mut()
                .drawing_cell_mut(pos)
            {
                next_cell.clear(crate::attrs::Attrs::default());
                next_cell.set_wide_continuation(true);
            }
            self.grid_mut().col_inc(1);
        }
        // With no wrap the cursor stays on the last column, so the next
        // character replaces it (screen-write.c:2790-2794 at tag 3.8).
        if !autowrap {
            self.text_stay_on_last_column();
        }
    }

    /// The part of `text` for autowrap off or insert mode, before the
    /// character is placed. `None` drops the character; otherwise whether
    /// autowrap is on.
    #[cold]
    #[inline(never)]
    fn text_modes(&mut self, width: u16) -> Option<bool> {
        let pos = self.grid().pos();
        let size = self.grid().size();
        let autowrap = !self.mode(MODE_NO_AUTOWRAP);
        // With autowrap off, a wide character that does not fit before the
        // right margin is dropped (screen-write.c:2695-2698 at tag 3.8).
        if !autowrap && width > 1 && pos.col != size.cols && pos.col > size.cols - width {
            return None;
        }
        // Insert mode makes room for the character at the cursor before the
        // wrap is decided, as tmux does (screen-write.c:2701-2704); what
        // moves past the right margin is lost.
        if self.mode(MODE_INSERT) {
            self.grid_mut().insert_cells(width, crate::attrs::Attrs::default());
        }
        // No wrap: the character replaces the last one that fits
        // (screen-write.c:2707 wraps only with MODE_WRAP).
        if !autowrap && pos.col > size.cols - width {
            self.grid_mut().col_set(size.cols - width);
        }
        Some(autowrap)
    }

    #[cold]
    #[inline(never)]
    fn text_stay_on_last_column(&mut self) {
        let cols = self.grid().size().cols;
        if self.grid().pos().col > cols - 1 {
            self.grid_mut().col_set(cols - 1);
        }
    }

    // control codes

    pub(crate) fn bs(&mut self) {
        self.grid_mut().col_dec(1);
    }

    /// HT: to the next tab stop, or the last column when there is none, and
    /// nowhere from the last column (input.c:1331-1350 at tag 3.8).
    pub(crate) fn tab(&mut self) {
        let last = self.grid().size().cols.saturating_sub(1);
        let mut col = self.grid().pos().col;
        if col >= last {
            return;
        }
        if self.tabs_changed {
            loop {
                col += 1;
                if col >= last || self.is_tab_stop(col) {
                    break;
                }
            }
        } else {
            // The default table, every eighth column, without reading it.
            col = (col - col % 8 + 8).min(last);
        }
        self.grid_mut().col_set(col);
    }

    /// The tab stops, the columns `#{pane_tabs}` lists.
    pub fn tab_stops(&self) -> impl Iterator<Item = u16> + '_ {
        (0u16..)
            .zip(self.tabs.iter())
            .filter(|&(_, &set)| set)
            .map(|(col, _)| col)
    }

    fn is_tab_stop(&self, col: u16) -> bool {
        self.tabs.get(usize::from(col)).copied().unwrap_or(false)
    }

    // ESC H: a tab stop at the cursor, unless it waits past the last column
    // (input.c:1420-1423).
    pub(crate) fn hts(&mut self) {
        let col = usize::from(self.grid().pos().col);
        if let Some(stop) = self.tabs.get_mut(col) {
            *stop = true;
            self.tabs_changed = true;
        }
    }

    // CSI Ps g: 0 clears the stop at the cursor, 3 every stop, and any other
    // value nothing (input.c:1854-1868).
    pub(crate) fn tbc(&mut self, mode: u16) {
        match mode {
            0 => {
                let col = usize::from(self.grid().pos().col);
                if let Some(stop) = self.tabs.get_mut(col) {
                    *stop = false;
                    self.tabs_changed = true;
                }
            }
            3 => {
                self.tabs.fill(false);
                self.tabs_changed = true;
            }
            _ => {}
        }
    }

    // CSI Ps Z: back to the previous tab stop, `count` times, or to column 0,
    // from the last column when the cursor waits past it (input.c:1491-1505).
    pub(crate) fn cbt(&mut self, count: u16) {
        let last = self.grid().size().cols.saturating_sub(1);
        let mut col = self.grid().pos().col.min(last);
        let mut count = count;
        while col > 0 && count > 0 {
            count -= 1;
            loop {
                col -= 1;
                if col == 0 || self.is_tab_stop(col) {
                    break;
                }
            }
        }
        self.grid_mut().col_set(col);
    }

    pub(crate) fn lf(&mut self) {
        let fill = self.attrs.erased();
        self.grid_mut().row_inc_scroll(1, fill);
    }

    pub(crate) fn vt(&mut self) {
        self.lf();
    }

    pub(crate) fn ff(&mut self) {
        self.lf();
    }

    pub(crate) fn cr(&mut self) {
        self.grid_mut().col_set(0);
    }

    // escape codes

    // ESC 7
    pub(crate) fn decsc(&mut self) {
        self.save_cursor();
    }

    // ESC 8
    pub(crate) fn decrc(&mut self) {
        self.restore_cursor();
    }

    // ESC =
    pub(crate) fn deckpam(&mut self) {
        self.set_mode(MODE_APPLICATION_KEYPAD);
    }

    // ESC >
    pub(crate) fn deckpnm(&mut self) {
        self.clear_mode(MODE_APPLICATION_KEYPAD);
    }

    // ESC D: down a line, scrolling at the bottom margin, as a line feed
    // does (tmux's INPUT_ESC_IND, input.c:1413-1415 in tmux 3.8).  chafa
    // makes room for an image with a run of these and then moves back up, so
    // with IND ignored its image and the cursor after it sat higher than the
    // pane's console host had them, over the line it was started from.
    pub(crate) fn ind(&mut self) {
        self.lf();
    }

    // ESC E: a carriage return and a line feed (INPUT_ESC_NEL,
    // input.c:1416-1418).
    pub(crate) fn nel(&mut self) {
        self.cr();
        self.lf();
    }

    // ESC M
    pub(crate) fn ri(&mut self) {
        let fill = self.attrs.erased();
        self.grid_mut().row_dec_scroll(1, fill);
    }

    // ESC c
    pub(crate) fn ris(&mut self) {
        let mut statuses = std::mem::take(&mut self.program_status);
        statuses.clear();
        let queries = std::mem::take(&mut self.pending_queries);
        let capture = self.capture_queries;
        let program_status_enabled = self.program_status_enabled;
        let win32_input_requested = self.win32_input_requested;
        // The title and the saved titles stay, as in tmux, whose RIS and
        // `send-keys -R` go through screen_write_reset, which touches neither
        // (input.c:1407-1411 at tag 3.8; `screen_free_titles` is only in
        // `screen_reinit`). An OSC 2 and an RIS in one burst used to lose the
        // title, before the server had copied it to the pane.
        let osc_title = std::mem::take(&mut self.osc_title);
        // The shell's prompt and command belong to the pane in tmux
        // (`window_pane`), which RIS does not touch.
        let shell = self.shell;
        let shell_events = std::mem::take(&mut self.shell_events);
        let title_stack = std::mem::take(&mut self.title_stack);
        let title_reset = self.title_reset;
        // So does the progress indicator: only `screen_reinit` resets it
        // (screen.c:139 at tag 3.8).
        let progress = self.osc94_progress;
        // RIS drops the OSC 4 entries only; the pane-colours defaults belong
        // to the pane's options, not to the program (input.c:1407 clears
        // `p->palette` and leaves `p->default_palette`).
        let pane_colours = self.pane_colours.take().map(|c| c.defaults);
        // The history stays, and with `scroll-on-clear` the screen joins it,
        // as tmux's RIS and `send-keys -R` go through screen_write_clearscreen
        // (screen-write.c:435). In the alternate screen tmux stays there and
        // keeps the normal screen. Both console hosts leave it and blank the
        // normal screen, so this does too, which is the reason the normal
        // screen's rows go to history rather than being lost. The hyperlink
        // table stays because history cells point into it.
        let scroll_on_clear = self.scroll_on_clear;
        let cursor_colour = self.cursor_colour;
        // The program's default colours go, as tmux's RIS clears the palette
        // they live in (input.c:1408); the styles' stay.
        let default_colours = self.default_colours.without_program();
        // The cursor keeps its shape and loses its blink, which is a mode
        // (`screen_write_reset`, screen-write.c:430 at tag 3.8).
        let cursor_shape = self.cursor_style.shape;
        if scroll_on_clear {
            self.grid
                .erase_all_into_history(crate::attrs::Attrs::default());
        }
        let scrollback = self.grid.scrollback();
        let frozen = self.grid.frozen();
        let history = self.grid.take_scrollback();
        let hyperlinks = std::mem::take(&mut self.hyperlinks);
        *self = Self::new(self.grid.size(), self.grid.scrollback_len());
        self.grid.put_scrollback(history);
        self.grid.set_scrollback(scrollback);
        self.grid.set_frozen(frozen);
        self.hyperlinks = hyperlinks;
        self.scroll_on_clear = scroll_on_clear;
        self.cursor_colour = cursor_colour;
        self.default_colours = default_colours;
        self.cursor_style.shape = cursor_shape;
        if let Some(defaults) = pane_colours {
            self.pane_colours = Some(Box::new(PaneColours::new(defaults, None)));
        }
        self.program_status = statuses;
        self.pending_queries = queries;
        self.capture_queries = capture;
        self.program_status_enabled = program_status_enabled;
        self.win32_input_requested = win32_input_requested;
        self.osc_title = osc_title;
        self.title_stack = title_stack;
        self.title_reset = title_reset;
        self.osc94_progress = progress;
        self.shell = shell;
        self.shell_events = shell_events;
    }

    // csi codes

    // CSI @
    pub(crate) fn ich(&mut self, count: u16) {
        let fill = self.attrs.erased();
        self.grid_mut().insert_cells(count, fill);
    }

    // CSI A
    pub(crate) fn cuu(&mut self, offset: u16) {
        self.grid_mut().row_dec_clamp(offset);
    }

    // CSI B
    pub(crate) fn cud(&mut self, offset: u16) {
        self.grid_mut().row_inc_clamp(offset);
    }

    // CSI C
    pub(crate) fn cuf(&mut self, offset: u16) {
        self.grid_mut().col_inc_clamp(offset);
    }

    // CSI D
    pub(crate) fn cub(&mut self, offset: u16) {
        self.grid_mut().col_dec(offset);
    }

    // CSI E
    pub(crate) fn cnl(&mut self, offset: u16) {
        self.grid_mut().col_set(0);
        self.grid_mut().row_inc_clamp(offset);
    }

    // CSI F
    pub(crate) fn cpl(&mut self, offset: u16) {
        self.grid_mut().col_set(0);
        self.grid_mut().row_dec_clamp(offset);
    }

    // CSI G
    pub(crate) fn cha(&mut self, col: u16) {
        self.grid_mut().col_set(col - 1);
    }

    // CSI H
    pub(crate) fn cup(&mut self, (row, col): (u16, u16)) {
        self.grid_mut().set_pos(crate::grid::Pos {
            row: row - 1,
            col: col - 1,
        });
    }

    // CSI J
    //
    // `CSI 2 J`, and `CSI 0 J` from the top left corner, are the two forms
    // that clear the whole screen, and tmux sends the screen to history for
    // both when `scroll-on-clear` is on and the alternate screen is not in use
    // (screen-write.c:1941 and 2093 at tag 3.8).
    pub(crate) fn ed(
        &mut self,
        mode: u16,
        unhandled: impl FnMut(&mut Self),
    ) {
        let into_history =
            self.scroll_on_clear && !self.mode(MODE_ALTERNATE_SCREEN);
        self.erase_in_display(mode, into_history, unhandled);
    }

    fn erase_in_display(
        &mut self,
        mode: u16,
        into_history: bool,
        mut unhandled: impl FnMut(&mut Self),
    ) {
        let attrs = self.attrs.erased();
        let pos = self.grid().pos();
        let size = self.grid().size();
        let line = self.grid().absolute_line_of_cursor();
        let top = line - u64::from(pos.row);
        match mode {
            0 => {
                // The images first: their lines are counted from where the
                // rows are now, and a row keeps its line as it goes to history.
                self.erase_image_cells(line, 1, pos.col, size.cols);
                self.erase_image_cells(line + 1, u64::from(size.rows - 1 - pos.row), 0, size.cols);
                if into_history && pos.row == 0 && pos.col == 0 {
                    self.grid_mut().erase_all_into_history(attrs);
                } else {
                    self.grid_mut().erase_all_forward(attrs);
                }
            }
            1 => {
                self.grid_mut().erase_all_backward(attrs);
                self.erase_image_cells(top, u64::from(pos.row), 0, size.cols);
                self.erase_image_cells(line, 1, 0, pos.col + 1);
            }
            2 => {
                if into_history {
                    self.grid_mut().erase_all_into_history(attrs);
                } else {
                    self.grid_mut().erase_all(attrs);
                }
                self.drop_current_grid_images();
                self.check_squelch_signal();
            }
            3 => {
                self.grid_mut().clear_scrollback();
                self.drop_current_grid_images();
                self.check_squelch_signal();
            }
            _ => unhandled(self),
        }
    }

    // CSI ? J
    //
    // Selective erase, not a clear of the screen, so nothing goes to history.
    // tmux has no such sequence (input.c:314 lists `J` with no prefix only).
    pub(crate) fn decsed(
        &mut self,
        mode: u16,
        unhandled: impl FnMut(&mut Self),
    ) {
        self.erase_in_display(mode, false, unhandled);
    }

    // CSI K
    pub(crate) fn el(
        &mut self,
        mode: u16,
        mut unhandled: impl FnMut(&mut Self),
    ) {
        let attrs = self.attrs.erased();
        let pos = self.grid().pos();
        let cols = self.grid().size().cols;
        let line = self.grid().absolute_line_of_cursor();
        match mode {
            0 => {
                self.grid_mut().erase_row_forward(attrs);
                self.erase_image_cells(line, 1, pos.col, cols);
            }
            1 => {
                self.grid_mut().erase_row_backward(attrs);
                self.erase_image_cells(line, 1, 0, pos.col + 1);
            }
            2 => {
                self.grid_mut().erase_row(attrs);
                self.erase_image_cells(line, 1, 0, cols);
            }
            _ => unhandled(self),
        }
    }

    // CSI ? K
    pub(crate) fn decsel(
        &mut self,
        mode: u16,
        unhandled: impl FnMut(&mut Self),
    ) {
        self.el(mode, unhandled);
    }

    // CSI L
    pub(crate) fn il(&mut self, count: u16) {
        let fill = self.attrs.erased();
        self.grid_mut().insert_lines(count, fill);
    }

    // CSI M
    pub(crate) fn dl(&mut self, count: u16) {
        let fill = self.attrs.erased();
        self.grid_mut().delete_lines(count, fill);
    }

    // CSI P
    pub(crate) fn dch(&mut self, count: u16) {
        let fill = self.attrs.erased();
        self.grid_mut().delete_cells(count, fill);
    }

    // CSI S
    pub(crate) fn su(&mut self, count: u16) {
        let fill = self.attrs.erased();
        self.grid_mut().scroll_up(count, fill);
    }

    // CSI T
    pub(crate) fn sd(&mut self, count: u16) {
        let fill = self.attrs.erased();
        self.grid_mut().scroll_down(count, fill);
    }

    // CSI X
    pub(crate) fn ech(&mut self, count: u16) {
        let attrs = self.attrs.erased();
        let pos = self.grid().pos();
        let line = self.grid().absolute_line_of_cursor();
        self.grid_mut().erase_cells(count, attrs);
        self.erase_image_cells(line, 1, pos.col, pos.col.saturating_add(count));
    }

    // CSI d, counted from the top of the scroll region in origin mode
    // (input.c:1870 at tag 3.8).
    pub(crate) fn vpa(&mut self, row: u16) {
        self.grid_mut().row_set_in_origin(row - 1);
    }

    // ESC # 8
    pub(crate) fn decaln(&mut self) {
        self.grid_mut().alignment_pattern();
        // tmux drops the images with them (screen-write.c:1327).
        self.drop_current_grid_images();
    }

    /// The scroll region of the screen in use, its top and bottom rows
    /// counted from 0 (format.c:2834 and :2843 at tag 3.8).
    #[must_use]
    pub fn scroll_region(&self) -> (u16, u16) {
        self.grid().scroll_region()
    }

    /// Whether origin mode (DECOM) is on, as `#{origin_flag}` shows it.
    #[must_use]
    pub fn origin_mode(&self) -> bool {
        self.grid().origin_mode()
    }

    /// Whether the program in the pane turned focus reporting on
    /// (`CSI ? 1004 h`), tmux's `MODE_FOCUSON` (input.c:1698-1700 at tag 3.8).
    ///
    /// The console host turns the mode on too, for focus events of its own,
    /// and its `CSI ? 1004 h` comes in the same output as the program's. Both
    /// hosts write it beside a `CSI ? 9001 h`, when a pane starts and after
    /// an RIS: the inbox conhost as `CSI ? 9001 h CSI ? 1004 h`, `OpenConsole`
    /// 1.25 as `CSI ? 1004 h CSI ? 9001 h`. `OpenConsole`, which passes the
    /// program's own on, also turns it back on right after the program turns
    /// it off, before anything else, a `CSI ? 1004 ; 1000 l` included. So a
    /// lone `CSI ? 1004 h` beside a lone `CSI ? 9001 h`, or right after a
    /// `CSI ? ... l` that turned 1004 off, is the host's and does not count.
    /// "Beside" and "right after" count only private mode CSIs, the one
    /// kind the hosts write there, so that no other CSI pays for the check.
    /// The inbox conhost of build 26300 passes neither the program's 1004 nor
    /// a DECRQM on; the Windows 10 one (build 19045) passes both.
    #[must_use]
    pub fn focus_reporting(&self) -> bool {
        self.focus_reporting
    }

    /// The DEC private modes that are on, by number, in the order of tmux's
    /// `format_cb_pane_private_modes` (format.c:2156-2206 at tag 3.8), for
    /// `#{pane_private_modes}`. The blink, 12, counts only when the program
    /// turned it on with `CSI ? 12 h`, not when it came with a DECSCUSR shape,
    /// as there. 2026 is left out, as the synchronized update is kept outside
    /// the parser. X10 tracking is 9, which tmux does not implement and so
    /// never lists, while `mouse_standard_flag` counts it with 1000.
    #[must_use]
    pub fn private_modes(&self) -> Vec<u16> {
        [
            (1, self.application_cursor()),
            (6, self.origin_mode()),
            (7, self.autowrap()),
            (9, self.mouse_protocol_mode == MouseProtocolMode::Press),
            (12, self.cursor_style.blinking_set && self.cursor_style.blinking),
            (25, !self.hide_cursor()),
            (1000, self.mouse_protocol_mode == MouseProtocolMode::PressRelease),
            (1002, self.mouse_button_flag()),
            (1003, self.mouse_all_flag()),
            (1004, self.focus_reporting()),
            (1005, self.mouse_utf8_flag()),
            (1006, self.mouse_sgr_flag()),
            (2004, self.bracketed_paste()),
            (2031, self.theme_updates()),
        ]
        .into_iter()
        .filter_map(|(mode, on)| on.then_some(mode))
        .collect()
    }

    /// The previous private mode CSI, for [`Screen::focus_reporting`],
    /// which a private mode CSI replaces. It is nearly always `Other`, which
    /// needs no write.
    #[inline]
    pub(crate) fn take_focus_sequence(&mut self) -> FocusSequence {
        match self.focus_sequence {
            FocusSequence::Other => FocusSequence::Other,
            previous => {
                self.focus_sequence = FocusSequence::Other;
                previous
            }
        }
    }

    // CSI ? h
    pub(crate) fn decset(
        &mut self,
        params: &vte::Params,
        previous: FocusSequence,
        mut unhandled: impl FnMut(&mut Self),
    ) {
        let lone = params.len() == 1;
        for param in params {
            match param {
                [1] => self.set_mode(MODE_APPLICATION_CURSOR),
                [6] => self.grid_mut().set_origin_mode(true),
                // DECAWM (input.c:2043 at tag 3.8).
                [7] => self.clear_mode(MODE_NO_AUTOWRAP),
                [9] => self.set_mouse_mode(MouseProtocolMode::Press),
                // The cursor blinks (input.c:2046-2048 at tag 3.8).
                [12] => {
                    self.cursor_style.blinking = true;
                    self.cursor_style.blinking_set = true;
                }
                [25] => self.clear_mode(MODE_HIDE_CURSOR),
                // tmux clears the alternate screen for 47 as for 1049
                // (screen_alternate_on), and keeps the cursor for both.
                [47] => {
                    if !self.mode(MODE_ALTERNATE_SCREEN) {
                        self.alternate_grid.clear();
                    }
                    self.enter_alternate_grid();
                }
                [1000] => {
                    self.set_mouse_mode(MouseProtocolMode::PressRelease);
                }
                [1002] => {
                    self.set_mouse_mode(MouseProtocolMode::ButtonMotion);
                }
                [1003] => self.set_mouse_mode(MouseProtocolMode::AnyMotion),
                [1005] => {
                    self.set_mouse_encoding(MouseProtocolEncoding::Utf8);
                }
                [1006] => {
                    self.set_mouse_encoding(MouseProtocolEncoding::Sgr);
                }
                // On the alternate screen tmux does nothing for 1049: no
                // save, no clear (screen_alternate_on, screen.c:700 at tag
                // 3.8).
                [1049] => {
                    if !self.mode(MODE_ALTERNATE_SCREEN) {
                        self.decsc();
                        self.cursor_saved_by_1049 = true;
                        self.alternate_grid.clear();
                        self.enter_alternate_grid();
                    }
                }
                [1004] => {
                    let host = lone && matches!(previous, FocusSequence::Win32Input | FocusSequence::FocusOff);
                    if !host {
                        if lone {
                            self.focus_sequence = FocusSequence::FocusOn { before: self.focus_reporting };
                        }
                        self.focus_reporting = true;
                    }
                }
                [2004] => self.set_mode(MODE_BRACKETED_PASTE),
                [2031] => {
                    self.set_mode(MODE_THEME_UPDATES);
                    self.last_theme = None;
                    self.theme_changed = true;
                }
                [9001] => {
                    self.win32_input_requested = true;
                    if lone {
                        // The `CSI ? 1004 h` just before it was the host's.
                        if let FocusSequence::FocusOn { before } = previous {
                            self.focus_reporting = before;
                        }
                        self.focus_sequence = FocusSequence::Win32Input;
                    }
                }
                _ => unhandled(self),
            }
        }
    }

    // CSI ? l
    pub(crate) fn decrst(
        &mut self,
        params: &vte::Params,
        mut unhandled: impl FnMut(&mut Self),
    ) {
        for param in params {
            match param {
                [1] => self.clear_mode(MODE_APPLICATION_CURSOR),
                [6] => self.grid_mut().set_origin_mode(false),
                // DECAWM (input.c:1946 at tag 3.8).
                [7] => self.set_mode(MODE_NO_AUTOWRAP),
                [9] => self.clear_mouse_mode(MouseProtocolMode::Press),
                // input.c:1949-1951 at tag 3.8.
                [12] => {
                    self.cursor_style.blinking = false;
                    self.cursor_style.blinking_set = true;
                }
                [25] => self.set_mode(MODE_HIDE_CURSOR),
                // 47 saves no cursor, so the cursor stays where the
                // alternate screen left it (screen_alternate_off with cursor
                // 0 at tag 3.8), as in both console hosts. 1049 below puts
                // back the one it saved.
                [47] => {
                    let carried = self
                        .mode(MODE_ALTERNATE_SCREEN)
                        .then(|| self.alternate_grid.pos());
                    self.exit_alternate_grid();
                    if let Some(pos) = carried {
                        self.grid.set_pos_absolute(pos);
                    }
                }
                [1000] => {
                    self.clear_mouse_mode(MouseProtocolMode::PressRelease);
                }
                [1002] => {
                    self.clear_mouse_mode(MouseProtocolMode::ButtonMotion);
                }
                [1003] => {
                    self.clear_mouse_mode(MouseProtocolMode::AnyMotion);
                }
                [1005] => {
                    self.clear_mouse_encoding(MouseProtocolEncoding::Utf8);
                }
                [1006] => {
                    self.clear_mouse_encoding(MouseProtocolEncoding::Sgr);
                }
                // The cursor comes back only if 1049 saved one
                // (screen_alternate_off, screen.c:746 at tag 3.8); after 47
                // it stays where the alternate screen left it, as for 47.
                [1049] => {
                    let carried = self
                        .mode(MODE_ALTERNATE_SCREEN)
                        .then(|| self.alternate_grid.pos());
                    self.exit_alternate_grid();
                    if self.cursor_saved_by_1049 {
                        self.decrc();
                    } else if let Some(pos) = carried {
                        self.grid.set_pos_absolute(pos);
                    }
                }
                [1004] => {
                    self.focus_reporting = false;
                    self.focus_sequence = FocusSequence::FocusOff;
                }
                [2004] => self.clear_mode(MODE_BRACKETED_PASTE),
                [2031] => self.clear_mode(MODE_THEME_UPDATES),
                _ => unhandled(self),
            }
        }
    }

    // CSI h: of the ANSI modes only IRM, insert mode (input.c:2007 at tag
    // 3.8); tmux's other one, 34, is a cursor style psmux does not keep.
    // `dectcem_25` reads mode 25 as DECTCEM, as the Windows 10 inbox conhost
    // writes it (perform's `CONHOST_WIN10`).
    pub(crate) fn sm(
        &mut self,
        params: &vte::Params,
        dectcem_25: bool,
        mut unhandled: impl FnMut(&mut Self),
    ) {
        for param in params {
            match param {
                [4] => self.set_mode(MODE_INSERT),
                [25] if dectcem_25 => self.clear_mode(MODE_HIDE_CURSOR),
                _ => unhandled(self),
            }
        }
    }

    // CSI l (input.c:1910 at tag 3.8).
    pub(crate) fn rm(
        &mut self,
        params: &vte::Params,
        dectcem_25: bool,
        mut unhandled: impl FnMut(&mut Self),
    ) {
        for param in params {
            match param {
                [4] => self.clear_mode(MODE_INSERT),
                [25] if dectcem_25 => self.set_mode(MODE_HIDE_CURSOR),
                _ => unhandled(self),
            }
        }
    }

    // CSI m
    pub(crate) fn sgr(
        &mut self,
        params: &vte::Params,
        mut unhandled: impl FnMut(&mut Self),
    ) {
        // XXX really i want to just be able to pass in a default Params
        // instance with a 0 in it, but vte doesn't allow creating new Params
        // instances
        //
        // vte hands a bare `CSI m` over as `0` too, so it keeps the OSC 8
        // link as `CSI 0 m` does. tmux 3.8 takes a shortcut for no
        // parameters (input.c:2387-2390) that 9e14c1f8 left as it was, and
        // drops the link there; both console hosts keep it.
        if params.is_empty() {
            self.attrs.reset_rendition();
            return;
        }

        let mut iter = params.iter();

        macro_rules! next_param {
            () => {
                match iter.next() {
                    Some(n) => n,
                    _ => return,
                }
            };
        }

        macro_rules! to_u8 {
            ($n:expr) => {
                if let Some(n) = u16_to_u8($n) {
                    n
                } else {
                    return;
                }
            };
        }

        macro_rules! next_param_u8 {
            () => {
                if let &[n] = next_param!() {
                    to_u8!(n)
                } else {
                    return;
                }
            };
        }

        loop {
            match next_param!() {
                [0] => self.attrs.reset_rendition(),
                [1] => self.attrs.set_bold(),
                [2] => self.attrs.set_dim(),
                [3] => self.attrs.set_italic(true),
                [4] => self.attrs.set_underline(true),
                // SGR 4 with a subparameter: `4:0` .. `4:5` select the
                // extended underline styles (tmux input.c
                // input_csi_dispatch_sgr_colon, cases 0..5).  Windows ConPTY
                // forwards these verbatim, so dropping them here is what made
                // undercurl invisible inside a pane.
                [4, n] => self
                    .attrs
                    .set_underline_style(
                        crate::attrs::UnderlineStyle::from_sgr_subparam(*n),
                    ),
                // Legacy double underline.  ConPTY rewrites `4:2` to `21`, so
                // this arm is the one that actually fires for double
                // underlines coming out of a pane on Windows (tmux input.c
                // case 21).
                [21] => self
                    .attrs
                    .set_underline_style(crate::attrs::UnderlineStyle::Double),
                [5] | [6] => self.attrs.set_blink(true),
                [7] => self.attrs.set_inverse(true),
                [8] => self.attrs.set_hidden(true),
                [9] => self.attrs.set_strikethrough(true),
                [22] => self.attrs.set_normal_intensity(),
                [23] => self.attrs.set_italic(false),
                [24] => self.attrs.set_underline(false),
                [25] => self.attrs.set_blink(false),
                [27] => self.attrs.set_inverse(false),
                [28] => self.attrs.set_hidden(false),
                [29] => self.attrs.set_strikethrough(false),
                // Overline (tmux input.c:2497-2501 at tag 3.8).
                [53] => self.attrs.set_overline(true),
                [55] => self.attrs.set_overline(false),
                [n] if (30..=37).contains(n) => {
                    self.attrs.fgcolor = crate::Color::Idx(to_u8!(*n) - 30);
                }
                [38, 2, r, g, b] => {
                    self.attrs.fgcolor =
                        crate::Color::Rgb(to_u8!(*r), to_u8!(*g), to_u8!(*b));
                }
                [38, 2, _cs, r, g, b] => {
                    self.attrs.fgcolor =
                        crate::Color::Rgb(to_u8!(*r), to_u8!(*g), to_u8!(*b));
                }
                [38, 5, i] => {
                    self.attrs.fgcolor = crate::Color::Idx(to_u8!(*i));
                }
                [38] => match next_param!() {
                    [2] => {
                        let r = next_param_u8!();
                        let g = next_param_u8!();
                        let b = next_param_u8!();
                        self.attrs.fgcolor = crate::Color::Rgb(r, g, b);
                    }
                    [5] => {
                        self.attrs.fgcolor =
                            crate::Color::Idx(next_param_u8!());
                    }
                    _ => {
                        unhandled(self);
                        return;
                    }
                },
                [39] => {
                    self.attrs.fgcolor = crate::Color::Default;
                }
                [n] if (40..=47).contains(n) => {
                    self.attrs.bgcolor = crate::Color::Idx(to_u8!(*n) - 40);
                }
                [48, 2, r, g, b] => {
                    self.attrs.bgcolor =
                        crate::Color::Rgb(to_u8!(*r), to_u8!(*g), to_u8!(*b));
                }
                [48, 2, _cs, r, g, b] => {
                    self.attrs.bgcolor =
                        crate::Color::Rgb(to_u8!(*r), to_u8!(*g), to_u8!(*b));
                }
                [48, 5, i] => {
                    self.attrs.bgcolor = crate::Color::Idx(to_u8!(*i));
                }
                [48] => match next_param!() {
                    [2] => {
                        let r = next_param_u8!();
                        let g = next_param_u8!();
                        let b = next_param_u8!();
                        self.attrs.bgcolor = crate::Color::Rgb(r, g, b);
                    }
                    [5] => {
                        self.attrs.bgcolor =
                            crate::Color::Idx(next_param_u8!());
                    }
                    _ => {
                        unhandled(self);
                        return;
                    }
                },
                [49] => {
                    self.attrs.bgcolor = crate::Color::Default;
                }
                // SGR 58: underline colour.  Both the semicolon form
                // (`58;2;r;g;b`) and the colon forms (`58:2::r:g:b`,
                // `58:5:n`) are accepted, exactly as tmux does in
                // input_csi_dispatch_sgr_colon / _sgr (p[0] == 58).
                [58, 2, r, g, b] => {
                    self.attrs.set_ulcolor(crate::Color::Rgb(
                        to_u8!(*r),
                        to_u8!(*g),
                        to_u8!(*b),
                    ));
                }
                // `58:2::r:g:b` carries an empty colour-space id, which vte
                // reports as a leading zero subparameter.
                [58, 2, _cs, r, g, b] => {
                    self.attrs.set_ulcolor(crate::Color::Rgb(
                        to_u8!(*r),
                        to_u8!(*g),
                        to_u8!(*b),
                    ));
                }
                [58, 5, i] => {
                    self.attrs.set_ulcolor(crate::Color::Idx(to_u8!(*i)));
                }
                [58] => match next_param!() {
                    [2] => {
                        let r = next_param_u8!();
                        let g = next_param_u8!();
                        let b = next_param_u8!();
                        self.attrs
                            .set_ulcolor(crate::Color::Rgb(r, g, b));
                    }
                    [5] => {
                        self.attrs
                            .set_ulcolor(crate::Color::Idx(next_param_u8!()));
                    }
                    _ => {
                        unhandled(self);
                        return;
                    }
                },
                [59] => {
                    self.attrs.set_ulcolor(crate::Color::Default);
                }
                [n] if (90..=97).contains(n) => {
                    self.attrs.fgcolor = crate::Color::Idx(to_u8!(*n) - 82);
                }
                [n] if (100..=107).contains(n) => {
                    self.attrs.bgcolor = crate::Color::Idx(to_u8!(*n) - 92);
                }
                _ => unhandled(self),
            }
        }
    }

    // CSI r
    pub(crate) fn decstbm(&mut self, (top, bottom): (u16, u16)) {
        self.grid_mut().set_scroll_region(top - 1, bottom - 1);
    }
}

/// Every eighth column from column 8, as tmux's `screen_reset_tabs` sets them
/// (screen.c:190-202 at tag 3.8).
fn default_tabs(cols: u16) -> Vec<bool> {
    (0..cols).map(|col| col != 0 && col % 8 == 0).collect()
}

fn u16_to_u8(i: u16) -> Option<u8> {
    if i > u16::from(u8::MAX) {
        None
    } else {
        // safe because we just ensured that the value fits in a u8
        Some(i.try_into().unwrap())
    }
}

#[cfg(test)]
#[path = "../../../tests-rs/test_vt100_screen.rs"]
mod tests;

#[cfg(test)]
#[path = "../../../tests-rs/test_issue155_sgr_attrs.rs"]
mod test_issue155_sgr_attrs;

#[cfg(test)]
#[path = "../../../tests-rs/test_issue361_osc8_hyperlink.rs"]
mod test_issue361_osc8_hyperlink;

#[cfg(test)]
#[path = "../../../tests-rs/test_issue431_sixel_storage.rs"]
mod test_issue431_sixel_storage;

#[cfg(test)]
#[path = "../../../tests-rs/test_sixel_erased_cells.rs"]
mod test_sixel_erased_cells;

#[cfg(test)]
#[path = "../../../tests-rs/test_sixel_hidden_images.rs"]
mod test_sixel_hidden_images;

#[cfg(test)]
#[path = "../../../tests-rs/test_esc_ind_nel.rs"]
mod test_esc_ind_nel;

#[cfg(test)]
#[path = "../../../tests-rs/test_issue935_sixel_mask_bounds.rs"]
mod test_issue935_sixel_mask_bounds;

