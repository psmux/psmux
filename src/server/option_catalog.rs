/// Static catalog of all supported tmux options for customize-mode.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OptionScope {
    Server,
    Session,
    Window,
    Pane,
}

impl OptionScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Server => "server",
            Self::Session => "session",
            Self::Window => "window",
            Self::Pane => "pane",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NumberKind {
    I64,
    U64,
    Usize,
    /// base-index: tmux options-table.c, 0 to INT_MAX.
    Index,
    /// pane-base-index: tmux options-table.c, 0 to USHRT_MAX.
    PaneIndex,
    RepeatTime,
    InputBufferSize,
    /// status-left-length and status-right-length.
    StatusLength,
}

impl NumberKind {
    /// Inclusive bounds of the destination type, widened so every kind fits.
    fn range(self) -> (i128, i128) {
        match self {
            Self::I64 => (i64::MIN as i128, i64::MAX as i128),
            Self::U64 => (0, u64::MAX as i128),
            Self::Usize => (0, usize::MAX as i128),
            Self::Index => (0, i32::MAX as i128),
            Self::PaneIndex => (0, u16::MAX as i128),
            Self::RepeatTime => (0, crate::server::options::REPEAT_TIME_MAX_MS as i128),
            // tmux options-table.c:437: INPUT_BUF_DEFAULT_SIZE to UINT_MAX.
            Self::InputBufferSize => (vt100::DEFAULT_INPUT_BUFFER_SIZE as i128, u32::MAX as i128),
            // tmux options-table.c:1075-1082 and :1111-1118 at 3.8: 0 to
            // SHRT_MAX.
            Self::StatusLength => (0, i16::MAX as i128),
        }
    }

    /// tmux validates a number option with strtonum and reports the errstr it
    /// hands back: "value is too small: N", "value is too large: N" or
    /// "value is invalid: X" (options.c:1295). psmux keeps its own wording for
    /// a value that is not an integer at all, because that message names the
    /// option, but a value that IS an integer and merely falls outside the
    /// destination range now gets tmux's out of range wording instead of the
    /// misleading "expected a number".
    fn validate(self, name: &str, value: &str) -> Result<(), String> {
        let Ok(parsed) = value.trim().parse::<i128>() else {
            return Err(format!(
                "invalid value '{}' for option '{}' (expected a number)",
                value, name,
            ));
        };
        let (minimum, maximum) = self.range();
        if parsed < minimum {
            return Err(format!("value is too small: {}", value));
        }
        if parsed > maximum {
            return Err(format!("value is too large: {}", value));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChoiceKind {
    Priority,
    Unvalidated,
    PaneBorderIndicators,
    /// tmux `options_table_copy_mode_line_numbers_list`: a CHOICE option, so
    /// tmux refuses anything else with `unknown value` (#706).
    CopyModeLineNumbers,
    /// tmux `options_table_pane_border_type_list`: joined, separate or
    /// separate-active.
    PaneBorderType,
    /// tmux `options_table_extended_keys_list` (options-table.c:102).
    ExtendedKeys,
    /// tmux `options_table_extended_keys_format_list` (options-table.c:105).
    ExtendedKeysFormat,
    /// tmux `options_table_remain_on_exit_list` (options-table.c:93 at 3.8).
    RemainOnExit,
    /// psmux's `sixel`: off/on/auto, see `SixelMode`.
    Sixel,
    /// tmux `options_table_status_justify_list` (options-table.c:50-52 at 3.8).
    StatusJustify,
    /// tmux `options_table_status_position_list` (options-table.c:53-55 at 3.8).
    StatusPosition,
    /// tmux `options_table_get_clipboard_list` (options-table.c:87 at 3.8).
    GetClipboard,
    /// tmux `options_table_clock_mode_style_list` (options-table.c:38-40 at 3.8).
    ClockModeStyle,
    /// tmux `options_table_window_size_list` (options-table.c:90-92 at 3.8).
    WindowSize,
}

/// The values tmux's CHOICE option `status-justify` takes.
pub const STATUS_JUSTIFY_CHOICES: &[&str] = &["left", "centre", "right", "absolute-centre"];
/// The values tmux's CHOICE option `status-position` takes.
pub const STATUS_POSITION_CHOICES: &[&str] = &["top", "bottom"];
/// The values tmux's CHOICE option `window-size` takes.
pub const WINDOW_SIZE_CHOICES: &[&str] = &["largest", "smallest", "manual", "latest"];

/// tmux's `remain-on-exit-format` default (options-table.c:1713-1718).
pub const REMAIN_ON_EXIT_FORMAT_DEFAULT: &str = concat!(
    "Pane is dead (",
    "#{?#{!=:#{pane_dead_status},},status #{pane_dead_status},}",
    "#{?#{!=:#{pane_dead_signal},},signal #{pane_dead_signal},}, ",
    "#{t:pane_dead_time})",
);

/// The values tmux's CHOICE option `extended-keys` takes.
pub const EXTENDED_KEYS_CHOICES: &[&str] = &["off", "on", "always"];
/// The values tmux's CHOICE option `extended-keys-format` takes.
pub const EXTENDED_KEYS_FORMAT_CHOICES: &[&str] = &["csi-u", "xterm"];
/// The values tmux's CHOICE option `pane-border-type` takes.
pub const PANE_BORDER_TYPE_CHOICES: &[&str] = &["joined", "separate", "separate-active"];

impl ChoiceKind {
    fn validate_value(self, value: &str) -> Result<(), String> {
        match self {
            // tmux options_from_string -> options_choice: anything else is
            // "unknown value: X" (options.c:1229).
            Self::ExtendedKeys | Self::ExtendedKeysFormat => {
                let choices = if self == Self::ExtendedKeys {
                    EXTENDED_KEYS_CHOICES
                } else {
                    EXTENDED_KEYS_FORMAT_CHOICES
                };
                if choices.contains(&value.trim()) {
                    Ok(())
                } else {
                    Err(format!("unknown value: {}", value))
                }
            }
            // options_find_choice (options.c:1239-1255 at 3.8) compares with
            // strcmp, so the value must be one of the list as it is. The value
            // is stored as given and the client matches it the same way.
            Self::StatusJustify | Self::StatusPosition | Self::ClockModeStyle | Self::WindowSize => {
                let choices = match self {
                    Self::StatusJustify => STATUS_JUSTIFY_CHOICES,
                    Self::StatusPosition => STATUS_POSITION_CHOICES,
                    Self::WindowSize => WINDOW_SIZE_CHOICES,
                    _ => crate::clock_style::CHOICES,
                };
                if choices.contains(&value) {
                    Ok(())
                } else {
                    Err(format!("unknown value: {}", value))
                }
            }
            // options_find_choice compares with strcmp, as for status-justify.
            Self::GetClipboard => {
                if crate::clipboard_read::GET_CLIPBOARD_CHOICES.contains(&value) {
                    Ok(())
                } else {
                    Err(format!("unknown value: {}", value))
                }
            }
            Self::RemainOnExit => crate::types::RemainOnExit::parse(value.trim())
                .map(|_| ())
                .ok_or_else(|| format!("unknown value: {}", value)),
            Self::Sixel => match crate::types::SixelMode::parse(value) {
                Some(_) => Ok(()),
                None => Err(format!("unknown value: {}", value)),
            },
            Self::CopyModeLineNumbers => {
                if crate::copy_line_numbers::CHOICES.contains(&value.trim()) {
                    Ok(())
                } else {
                    Err(format!(
                        "value for 'copy-mode-line-numbers' must be one of {}, got '{}'",
                        crate::copy_line_numbers::CHOICES.join(", "),
                        value,
                    ))
                }
            }
            Self::Priority if crate::platform::normalize_priority(value).is_none() => Err(format!(
                "value for 'priority' must be one of {}, got '{}'",
                crate::platform::PRIORITY_VALUES.join(", "),
                value,
            )),
            Self::PaneBorderIndicators => {
                crate::pane_border::PaneBorderIndicators::parse(value).map(|_| ())
            }
            Self::PaneBorderType => {
                if PANE_BORDER_TYPE_CHOICES.contains(&value.trim()) {
                    Ok(())
                } else {
                    Err(format!("unknown value: {}", value))
                }
            }
            Self::Priority | Self::Unvalidated => Ok(()),
        }
    }

    const fn allows_append(self) -> bool {
        match self {
            Self::Priority | Self::Unvalidated | Self::CopyModeLineNumbers
            | Self::ExtendedKeys | Self::ExtendedKeysFormat | Self::RemainOnExit | Self::Sixel
            | Self::StatusJustify | Self::StatusPosition | Self::GetClipboard | Self::ClockModeStyle
            | Self::WindowSize => true,
            Self::PaneBorderIndicators | Self::PaneBorderType => false,
        }
    }

    const fn allows_local_window_override(self) -> bool {
        match self {
            Self::Priority | Self::Unvalidated | Self::CopyModeLineNumbers
            | Self::ExtendedKeys | Self::ExtendedKeysFormat | Self::RemainOnExit | Self::Sixel
            | Self::StatusJustify | Self::StatusPosition | Self::GetClipboard | Self::ClockModeStyle
            | Self::WindowSize => true,
            // pane-border-type changes every layout walk in the process
            // (`tree::separate_borders`), so it is server wide here.
            Self::PaneBorderIndicators | Self::PaneBorderType => false,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OptionType {
    String,
    Boolean,
    Choice(ChoiceKind),
    Number(NumberKind),
    /// tmux OPTIONS_TABLE_KEY (prefix, prefix2): a key name or None.
    Key,
    /// tmux OPTIONS_TABLE_COLOUR (status-bg, status-fg): one colour, refused
    /// with `bad colour` when it is none (options.c:1332-1336 at 3.8). See
    /// [`crate::style::option_colour_name`] for the names taken.
    Colour,
    /// A tmux OPTIONS_TABLE_STRING with OPTIONS_TABLE_IS_COLOUR
    /// (cursor-colour): empty or a colour, refused with `invalid colour`
    /// (options.c:1205-1208 at 3.8), kept as written.
    ColourString,
    /// A tmux OPTIONS_TABLE_STRING with the pattern `[0-9]*x[0-9]*`
    /// (default-size, options-table.c:805-811 at 3.8): any other value is
    /// refused with `value is invalid` (options.c:1195-1198).
    Size,
}

impl OptionType {
    fn validate_value(self, name: &str, value: &str) -> Result<(), String> {
        match self {
            Self::Choice(kind) => kind.validate_value(value),
            Self::Number(kind) => kind.validate(name, value),
            // prefix2 has always taken an empty value as no key.
            Self::Key if value.is_empty() && name == "prefix2" => Ok(()),
            Self::Key => crate::config::parse_option_key(value, false).map(|_| ()),
            Self::Colour => crate::style::option_colour_name(value)
                .map(|_| ())
                .ok_or_else(|| format!("bad colour: {}", value)),
            Self::ColourString => crate::cursor_colour::validate(value),
            Self::Size if crate::resize_window::default_size_pattern_matches(value) => Ok(()),
            Self::Size => Err(format!("value is invalid: {}", value)),
            Self::String | Self::Boolean => Ok(()),
        }
    }

    // tmux takes `-a` on a colour option and sets the colour given: only the
    // string case of options_from_string appends (options.c:1303-1305 at 3.8).
    const fn allows_append(self) -> bool {
        match self {
            Self::Choice(kind) => kind.allows_append(),
            Self::String | Self::Boolean | Self::Number(_) | Self::Key | Self::Colour | Self::ColourString
            | Self::Size => true,
        }
    }

    const fn allows_local_window_override(self) -> bool {
        match self {
            Self::Choice(kind) => kind.allows_local_window_override(),
            Self::String | Self::Boolean | Self::Number(_) | Self::Key | Self::Colour | Self::ColourString
            | Self::Size => true,
        }
    }
}

pub struct OptionDef {
    pub name: &'static str,
    pub scope: OptionScope,
    pub option_type: OptionType,
    pub default: &'static str,
    pub description: &'static str,
}

impl OptionDef {
    pub fn validate_value(&self, value: &str) -> Result<(), String> {
        self.option_type.validate_value(self.name, value)
    }

    pub fn validate_append(&self) -> Result<(), String> {
        if self.option_type.allows_append() {
            Ok(())
        } else {
            Err(format!("{} does not support append", self.name))
        }
    }

    pub fn validate_local_window_override(&self) -> Result<(), String> {
        if self.option_type.allows_local_window_override() {
            Ok(())
        } else {
            Err(format!(
                "{} does not support local window overrides",
                self.name,
            ))
        }
    }

}

pub struct ValidationOnlyOptionDef {
    pub name: &'static str,
    pub option_type: OptionType,
}

impl ValidationOnlyOptionDef {
    fn validate_value(&self, value: &str) -> Result<(), String> {
        self.option_type.validate_value(self.name, value)
    }
}

use ChoiceKind::{GetClipboard, Priority, StatusJustify, StatusPosition, Unvalidated, WindowSize};
use NumberKind::{I64, Index, InputBufferSize, PaneIndex, RepeatTime, StatusLength, U64, Usize};
use OptionScope::{Pane, Server, Session, Window};
use OptionType::{Boolean, Choice, Number};

const UNVALIDATED_CHOICE: OptionType = Choice(Unvalidated);

pub static OPTION_CATALOG: &[OptionDef] = &[
    // ── Server options ──
    OptionDef { name: "escape-time", scope: Server, option_type: Number(U64), default: "10", description: "Time in ms to wait for escape sequence" },
    OptionDef { name: "focus-events", scope: Server, option_type: Boolean, default: "off", description: "Send focus events to applications" },
    OptionDef { name: "program-status", scope: Server, option_type: Boolean, default: "off", description: "Accept OSC 7501 program status reports and answer the OSC 7501 capability query (psmux extension)" },
    OptionDef { name: "bold-is-bright", scope: Server, option_type: Boolean, default: "on", description: "Rewrite crossterm's 256-indexed basic colors to standard SGR so the terminal applies bold-is-bright (issue #425); off keeps explicit 256-indexed low colors byte-accurate" },
    OptionDef { name: "history-limit", scope: Server, option_type: Number(Usize), default: "2000", description: "Maximum scrollback lines per pane" },
    OptionDef { name: "alternate-screen", scope: Server, option_type: Boolean, default: "on", description: "Honour DEC 47/1049 alt-screen mode (off = TUI output goes to scrollback, #88)" },
    OptionDef { name: "set-clipboard", scope: Server, option_type: UNVALIDATED_CHOICE, default: "external", description: "OSC 52 clipboard integration" },
    OptionDef { name: "get-clipboard", scope: Server, option_type: Choice(GetClipboard), default: "buffer", description: "What a pane's OSC 52 clipboard query is answered with (off/buffer/request/both)" },
    OptionDef { name: "default-shell", scope: Server, option_type: OptionType::String, default: "", description: "Default shell for new panes" },
    OptionDef { name: "default-terminal", scope: Server, option_type: OptionType::String, default: "xterm-256color", description: "TERM value for new panes" },
    OptionDef { name: "copy-command", scope: Server, option_type: OptionType::String, default: "", description: "External copy command (pipe selection)" },
    OptionDef { name: "codepoint-widths", scope: Server, option_type: OptionType::String, default: "", description: "Array of override widths for Unicode codepoints, e.g. U+2500-U+257F=2 (comma separated, or one element with codepoint-widths[N]; widths 0, 1 or 2)" },
    // The default array (option_array::ARRAY_OPTIONS, tmux 3.8's
    // options-table.c:553-563) as `#{terminal-features}` reads it, the
    // elements joined with a space.
    OptionDef { name: "terminal-features", scope: Server, option_type: OptionType::String, default: "xterm*:clipboard:ccolour:cstyle:focus:title screen*:title rxvt*:ignorefkeys *:progressbar", description: "Array of pattern:feature entries, kept as tmux keeps them (comma separated, or one element with terminal-features[N]); hyperlinks decides whether a client writes OSC 8 hyperlinks and progressbar whether it writes the progress indicator, and psmux takes a client's other features from the client at attach" },
    OptionDef { name: "terminal-overrides", scope: Server, option_type: OptionType::String, default: "linux*:AX@", description: "Array of pattern:cap overrides matched against the client TERM; smcup@/rmcup@ keep the attached client off the host's alternate screen (#700), Spb sets or with Spb@ removes what it writes for the progress indicator, and Hls gives or with Hls@ removes OSC 8 hyperlinks" },
    // The default array (option_array::ARRAY_OPTIONS) as `#{command-alias}`
    // reads it, the elements joined with a space.
    OptionDef { name: "command-alias", scope: Server, option_type: OptionType::String, default: "split-pane=split-window splitp=split-window server-info=show-messages -JT info=show-messages -JT choose-window=choose-tree -w choose-session=choose-tree -s", description: "Array of command aliases, each name=command; set one element with command-alias[N]" },
    // An array (option_array::ARRAY_OPTIONS, tmux 3.8's options-table.c:734-743),
    // empty by default: element N is the byte sequence of the key UserN.
    OptionDef { name: "user-keys", scope: Server, option_type: OptionType::String, default: "", description: "Array of key sequences the outer terminal sends: user-keys[N] makes its sequence the key UserN for bind-key (comma separated, or one element with user-keys[N]); matched on the VT and pipe input routes only" },
    OptionDef { name: "exit-empty", scope: Server, option_type: Boolean, default: "on", description: "Exit server when no sessions remain" },
    // psmux extension (no tmux equivalent): the console host of the panes.
    // Read when the server starts and when a standby is claimed (see
    // crate::conpty_host); `inbox` leaves everything as it always was.
    OptionDef { name: "conpty-host", scope: Server, option_type: OptionType::String, default: "inbox", description: "Console host for panes: inbox (the system conhost), auto (an installed Microsoft signed OpenConsole 1.22+ pair, e.g. VS Code's) or the absolute path of a directory holding conpty.dll and OpenConsole.exe; read at server start, refused pairs fall back to inbox (see #{conpty_host_reason})" },
    OptionDef { name: "priority", scope: Server, option_type: Choice(Priority), default: "above-normal", description: "Scheduling class for psmux's own server and client processes (normal/above-normal/high). Pane children are never raised" },
    // tmux options-table.c:402 and :411, server scope, defaults `off` and
    // `xterm`. psmux stores and reports them so a program probing
    // `show -gv extended-keys` reads the value tmux would give (#846), but
    // psmux's input path does not consult them: CSI u from the terminal is
    // always decoded (ssh_input.rs csi_key), and a modifier ConPTY cannot
    // carry in VT goes to the pane in win32 input mode, which conhost needs
    // no negotiation for (input.rs ctrl_key_win32_seq).
    OptionDef { name: "extended-keys", scope: Server, option_type: Choice(ChoiceKind::ExtendedKeys), default: "off", description: "Whether a pane may ask for extended keys (off/on/always), as in tmux: with on, a program that writes CSI > 4 ; 1 m or ; 2 m gets modified keys such as C-Space in the extended form; always puts every pane in mode 1" },
    OptionDef { name: "extended-keys-format", scope: Server, option_type: Choice(ChoiceKind::ExtendedKeysFormat), default: "xterm", description: "The format of extended keys written to a pane (csi-u/xterm): CSI k;mu or CSI 27;m;k~" },
    // tmux options-table.c:434, server scope, default INPUT_BUF_DEFAULT_SIZE.
    // tmux holds every DCS, OSC and APC string to it (input.c input_input);
    // psmux holds only a sixel DCS to it (vt100 perform.rs).
    OptionDef { name: "input-buffer-size", scope: Server, option_type: Number(InputBufferSize), default: "1048576", description: "Number of bytes a sixel image may hold before it is dropped (tmux also holds OSC and APC strings to it)" },
    // ── Session options ──
    OptionDef { name: "prefix", scope: Session, option_type: OptionType::Key, default: "C-b", description: "Primary prefix key" },
    OptionDef { name: "prefix2", scope: Session, option_type: OptionType::Key, default: "None", description: "Secondary prefix key" },
    OptionDef { name: "base-index", scope: Session, option_type: Number(Index), default: "0", description: "Starting index for windows" },
    OptionDef { name: "pane-base-index", scope: Session, option_type: Number(PaneIndex), default: "0", description: "Starting index for panes" },
    OptionDef { name: "display-time", scope: Session, option_type: Number(U64), default: "750", description: "Duration of messages in ms" },
    OptionDef { name: "display-panes-time", scope: Session, option_type: Number(U64), default: "1000", description: "Duration of pane numbers display in ms" },
    OptionDef { name: "repeat-time", scope: Session, option_type: Number(RepeatTime), default: "500", description: "Repeat timeout for prefix keys in ms" },
    OptionDef { name: "mouse", scope: Session, option_type: Boolean, default: "on", description: "Enable mouse support" },
    OptionDef { name: "scroll-enter-copy-mode", scope: Session, option_type: Boolean, default: "on", description: "Enter copy mode on mouse scroll up at shell prompt" },
    OptionDef { name: "ctrl-wheel-zoom", scope: Session, option_type: Boolean, default: "off", description: "Windows Terminal only: Ctrl+Wheel zooms the terminal font instead of scrolling the pane (psmux specific)" },
    OptionDef { name: "mouse-drag-enter-copy-mode", scope: Session, option_type: Boolean, default: "off", description: "Enter copy mode and select there on a left drag in a pane that does not track the mouse (tmux's MouseDrag1Pane -> copy-mode -M)" },
    OptionDef { name: "pwsh-mouse-selection", scope: Session, option_type: Boolean, default: "off", description: "Windows 11 PowerShell-style drag selection (pane-aware, right-click to copy, word/line multi-click)" },
    OptionDef { name: "mouse-selection", scope: Session, option_type: Boolean, default: "on", description: "Enable psmux's client-side drag-selection overlay. Set to off so apps inside a pane (opencode, etc.) can implement their own mouse selection without psmux drawing on top." },
    OptionDef { name: "mouse-selection-force", scope: Session, option_type: Boolean, default: "off", description: "Keep psmux drag selection active in mouse-aware apps; replay plain clicks while consuming drags" },
    OptionDef { name: "paste-detection", scope: Session, option_type: Boolean, default: "on", description: "Detect Ctrl+V paste from console host and send as bracketed paste (disable to let Ctrl+V reach child apps)" },
    OptionDef { name: "mode-keys", scope: Session, option_type: UNVALIDATED_CHOICE, default: "emacs", description: "Key bindings in copy mode (vi/emacs)" },
    OptionDef { name: "copy-mode-line-numbers", scope: Window, option_type: Choice(ChoiceKind::CopyModeLineNumbers), default: "off", description: "Line number mode in copy mode (off/default/absolute/relative/hybrid)" },
    OptionDef { name: "copy-mode-line-number-style", scope: Window, option_type: OptionType::String, default: "fg=brightblack", description: "Style for copy-mode line numbers" },
    OptionDef { name: "copy-mode-current-line-number-style", scope: Window, option_type: OptionType::String, default: "fg=yellow,bold", description: "Style for the current copy-mode line number" },
    OptionDef { name: "copy-mode-match-style", scope: Window, option_type: OptionType::String, default: "bg=cyan,fg=black", description: "Style of search matches in copy mode" },
    OptionDef { name: "copy-mode-current-match-style", scope: Window, option_type: OptionType::String, default: "bg=magenta,fg=black", description: "Style of the search match under the copy-mode cursor" },
    OptionDef { name: "copy-mode-mark-style", scope: Window, option_type: OptionType::String, default: "bg=red,fg=black", description: "Style of the marked line in copy mode" },
    OptionDef { name: "status", scope: Session, option_type: Boolean, default: "on", description: "Show/hide the status bar" },
    OptionDef { name: "status-position", scope: Session, option_type: Choice(StatusPosition), default: "bottom", description: "Status bar position (top/bottom)" },
    OptionDef { name: "status-interval", scope: Session, option_type: Number(U64), default: "15", description: "Status bar refresh interval in seconds" },
    OptionDef { name: "status-justify", scope: Session, option_type: Choice(StatusJustify), default: "left", description: "Window list alignment (left/centre/right/absolute-centre)" },
    OptionDef { name: "status-left", scope: Session, option_type: OptionType::String, default: "[#S] ", description: "Left side of the status bar" },
    OptionDef { name: "status-right", scope: Session, option_type: OptionType::String, default: "#{?window_bigger,[#{window_offset_x}#,#{window_offset_y}] ,}\"#{=21:pane_title}\" %H:%M %d-%b-%y", description: "Right side of the status bar" },
    OptionDef { name: "status-left-length", scope: Session, option_type: Number(StatusLength), default: "10", description: "Max width of left status section" },
    OptionDef { name: "status-right-length", scope: Session, option_type: Number(StatusLength), default: "40", description: "Max width of right status section" },
    OptionDef { name: "status-style", scope: Session, option_type: OptionType::String, default: "bg=green,fg=black", description: "Status bar style" },
    // options-table.c:1014-1028 at 3.8: COLOUR, default 8 (`default`).
    // Laid over status-style when the line is drawn (status.c:248-254).
    OptionDef { name: "status-bg", scope: Session, option_type: OptionType::Colour, default: "default", description: "Status bar background colour, laid over status-style (deprecated, use status-style)" },
    OptionDef { name: "status-fg", scope: Session, option_type: OptionType::Colour, default: "default", description: "Status bar foreground colour, laid over status-style (deprecated, use status-style)" },
    OptionDef { name: "status-left-style", scope: Session, option_type: OptionType::String, default: "default", description: "Left status section style" },
    OptionDef { name: "status-right-style", scope: Session, option_type: OptionType::String, default: "default", description: "Right status section style" },
    OptionDef { name: "message-style", scope: Session, option_type: OptionType::String, default: "bg=yellow,fg=black", description: "Command prompt / message style" },
    OptionDef { name: "message-command-style", scope: Session, option_type: OptionType::String, default: "bg=black,fg=yellow", description: "Command prompt editing style" },
    OptionDef { name: "mode-style", scope: Session, option_type: OptionType::String, default: "bg=yellow,fg=black", description: "Copy mode selection style" },
    OptionDef { name: "bell-action", scope: Session, option_type: UNVALIDATED_CHOICE, default: "any", description: "Bell handling (any/none/current/other)" },
    OptionDef { name: "visual-bell", scope: Session, option_type: Boolean, default: "off", description: "Show visual indicator on bell" },
    OptionDef { name: "activity-action", scope: Session, option_type: UNVALIDATED_CHOICE, default: "other", description: "Activity alert action" },
    OptionDef { name: "silence-action", scope: Session, option_type: UNVALIDATED_CHOICE, default: "other", description: "Silence alert action" },
    OptionDef { name: "monitor-silence", scope: Window, option_type: Number(U64), default: "0", description: "Seconds of silence before alert (0=off)" },
    // tmux defaults it to 80x24 (options-table.c:805-811); psmux has long made a
    // session without a client at 120x30, so that stays the default.
    OptionDef { name: "default-size", scope: Session, option_type: OptionType::Size, default: crate::resize_window::DEFAULT_SIZE_TEXT, description: "Size of a new session or window that no client sizes, and of every new window under window-size manual" },
    OptionDef { name: "destroy-unattached", scope: Session, option_type: Boolean, default: "off", description: "Destroy session when last client detaches" },
    OptionDef { name: "renumber-windows", scope: Session, option_type: Boolean, default: "off", description: "Renumber windows on close" },
    OptionDef { name: "set-titles", scope: Session, option_type: Boolean, default: "off", description: "Set terminal title" },
    OptionDef { name: "set-titles-string", scope: Session, option_type: OptionType::String, default: "#S:#I:#W", description: "Terminal title format string" },
    // tmux options-table.c "key-table": keys are first looked up here, and
    // the client returns to it after every key (server_client_get_key_table).
    OptionDef { name: "key-table", scope: Session, option_type: OptionType::String, default: "root", description: "Default key table" },
    OptionDef { name: "word-separators", scope: Session, option_type: OptionType::String, default: crate::grid_reader::DEFAULT_WORD_SEPARATORS, description: "Characters treated as word boundaries" },
    OptionDef { name: "allow-passthrough", scope: Session, option_type: UNVALIDATED_CHOICE, default: "off", description: "Allow passthrough escape sequences" },
    OptionDef { name: "sixel", scope: Session, option_type: Choice(ChoiceKind::Sixel), default: "auto", description: "When to draw the sixel images panes write (off/on/auto): auto draws only when the terminal's DA1 reply lists sixel, as tmux does; on always draws (issue #431)" },
    OptionDef { name: "allow-rename", scope: Session, option_type: Boolean, default: "off", description: "Allow programs to rename windows" },
    OptionDef { name: "allow-set-title", scope: Session, option_type: Boolean, default: "off", description: "Allow programs to set pane title via escape sequences" },
    // The default array (option_array::ARRAY_OPTIONS, tmux 3.8's
    // options-table.c:1210-1220) as `#{update-environment}` reads it, the
    // elements joined with a space.
    OptionDef { name: "update-environment", scope: Session, option_type: OptionType::String, default: "DISPLAY KRB5CCNAME SSH_ASKPASS SSH_AUTH_SOCK SSH_AGENT_PID SSH_CONNECTION WAYLAND_DISPLAY WINDOWID XAUTHORITY XDG_CURRENT_DESKTOP XDG_SESSION_DESKTOP XDG_SESSION_TYPE", description: "Array of variable name patterns copied from the client into the session environment on attach and at new-session; set one element with update-environment[N]" },
    OptionDef { name: "synchronize-panes", scope: Session, option_type: Boolean, default: "off", description: "Send input to all panes simultaneously" },
    // `set-option -u` restores catalog defaults, so every resettable option lives here.
    OptionDef { name: "choose-tree-preview", scope: Session, option_type: Boolean, default: "off", description: "Show a live pane preview in choose-tree" },
    // ── psmux extensions (session scope) ──
    OptionDef { name: "prediction-dimming", scope: Session, option_type: Boolean, default: "off", description: "Dim PSReadLine prediction text" },
    OptionDef { name: "allow-predictions", scope: Session, option_type: Boolean, default: "off", description: "Allow PSReadLine predictions" },
    OptionDef { name: "warm", scope: Session, option_type: Boolean, default: "on", description: "Pre-spawn warm shell for fast window creation" },
    OptionDef { name: "warm-pool-size", scope: Session, option_type: Number(Usize), default: "3", description: "How many spare shells to keep pre-spawned (0 disables, max 8)" },
    OptionDef { name: "cursor-style", scope: Session, option_type: UNVALIDATED_CHOICE, default: "default", description: "Cursor shape asked of the terminal: default (ask for none), block, underline, bar (steady), blinking-block, blinking-underline, blinking-bar" },
    OptionDef { name: "cursor-blink", scope: Session, option_type: Boolean, default: "off", description: "Add or remove the blink of the cursor-style shape, or ask for the blink alone when no shape is named" },
    OptionDef { name: "claude-code-fix-tty", scope: Session, option_type: Boolean, default: "on", description: "Fix TTY for Claude Code" },
    OptionDef { name: "claude-code-force-interactive", scope: Session, option_type: Boolean, default: "on", description: "Force interactive mode for Claude Code" },
    // ── Window options ──
    OptionDef { name: "automatic-rename", scope: Window, option_type: Boolean, default: "on", description: "Auto-rename windows based on running command" },
    OptionDef { name: "monitor-activity", scope: Window, option_type: Boolean, default: "off", description: "Monitor for activity in window" },
    // tmux options-table.c:1699-1721, window and pane scope.
    OptionDef { name: "remain-on-exit", scope: Window, option_type: Choice(ChoiceKind::RemainOnExit), default: "off", description: "Whether a pane stays after its program exits: off, on, failed (only for a nonzero status), key (until a key is typed in it) or failed-key (a failed exit, until a key is typed in it)" },
    OptionDef { name: "remain-on-exit-format", scope: Window, option_type: OptionType::String, default: REMAIN_ON_EXIT_FORMAT_DEFAULT, description: "Text written on the bottom line of a pane remain-on-exit kept" },
    // tmux options-table.c:1723, window and pane scope.
    OptionDef { name: "scroll-on-clear", scope: Window, option_type: Boolean, default: "on", description: "Whether clearing the whole screen sends what it showed to history first" },
    // tmux options-table.c:354, window and pane scope, a string that has to
    // be a colour (OPTIONS_TABLE_IS_COLOUR).
    OptionDef { name: "cursor-colour", scope: Window, option_type: OptionType::ColourString, default: "", description: "Colour of the cursor, under the one a program sets with OSC 12; empty for the terminal's own" },
    // tmux options-table.c:1330, window scope, default `24`. psmux keeps the
    // format its clock always had, `24-with-seconds`. Stored as text in
    // builtin_text_options and window_options; crate::clock_style reads it.
    OptionDef { name: "clock-mode-style", scope: Window, option_type: Choice(ChoiceKind::ClockModeStyle), default: crate::clock_style::DEFAULT_NAME, description: "Time format of the clock in clock mode (12/24/12-with-seconds/24-with-seconds)" },
    OptionDef { name: "aggressive-resize", scope: Window, option_type: Boolean, default: "off", description: "Resize window to smallest attached client" },
    // tmux types both of these OPTIONS_TABLE_STRING (options-table.c:1474) and
    // documents a percentage form ("10%"), so they cannot be validated as a
    // number without rejecting input real tmux accepts.
    OptionDef { name: "main-pane-width", scope: Window, option_type: OptionType::String, default: "80", description: "Width of the main pane in the main-vertical layout, in cells or a percentage such as 10%" },
    OptionDef { name: "main-pane-height", scope: Window, option_type: OptionType::String, default: "24", description: "Height of the main pane in the main-horizontal layout, in cells or a percentage such as 10%" },
    OptionDef { name: "window-size", scope: Window, option_type: Choice(WindowSize), default: "latest", description: "Window sizing strategy" },
    OptionDef { name: "window-status-format", scope: Window, option_type: OptionType::String, default: "#I:#W#{?window_flags,#{window_flags}, }", description: "Window status bar format" },
    OptionDef { name: "window-status-current-format", scope: Window, option_type: OptionType::String, default: "#I:#W#{?window_flags,#{window_flags}, }", description: "Active window status bar format" },
    OptionDef { name: "window-status-separator", scope: Window, option_type: OptionType::String, default: " ", description: "Separator between window entries" },
    OptionDef { name: "window-status-style", scope: Window, option_type: OptionType::String, default: "default", description: "Inactive window style" },
    OptionDef { name: "window-status-current-style", scope: Window, option_type: OptionType::String, default: "default", description: "Active window style" },
    OptionDef { name: "window-status-activity-style", scope: Window, option_type: OptionType::String, default: "reverse", description: "Window style on activity alert" },
    OptionDef { name: "window-status-bell-style", scope: Window, option_type: OptionType::String, default: "reverse", description: "Window style on bell alert" },
    OptionDef { name: "window-status-last-style", scope: Window, option_type: OptionType::String, default: "default", description: "Previously active window style" },
    OptionDef { name: "pane-border-indicators", scope: Window, option_type: Choice(ChoiceKind::PaneBorderIndicators), default: crate::pane_border::INDICATORS_DEFAULT, description: "Active pane indicator mode (off/colour/arrows/both)" },
    // ── Pane options ──
    // The default here is what `set -u` and customize-mode restore, so it has
    // to be a style that renders like a fresh server, not the word tmux prints
    // for a style nobody overrode. tmux gives the option a real default style
    // (options-table.c:1605, `fg=themelightgrey`) precisely so unset and
    // startup always agree; `fg=brightblack` is the psmux spelling of the
    // built in grey the client falls back to (client::pane_border_default_style).
    // The old literal "default" parsed to an EMPTY style, which the renderer
    // pins to the terminal default foreground, so unsetting the option left the
    // inactive border colourless while a fresh session drew it grey (#626).
    OptionDef { name: "pane-border-style", scope: Pane, option_type: OptionType::String, default: "fg=brightblack", description: "Inactive pane border style" },
    // Already agreed with AppState::default() and with the renderer fallback.
    OptionDef { name: "pane-active-border-style", scope: Pane, option_type: OptionType::String, default: "fg=green", description: "Active pane border style" },
    OptionDef { name: "pane-border-lines", scope: Pane, option_type: UNVALIDATED_CHOICE, default: "single", description: "Pane border line style (single/double/heavy/simple/number/spaces/none)" },
    OptionDef { name: "pane-border-type", scope: Window, option_type: Choice(ChoiceKind::PaneBorderType), default: "joined", description: "Pane borders: one line between adjacent panes (joined), a full box around each pane (separate), or that box around the active pane only (separate-active)" },
    // See the `set-option -u` note above (#619).
    OptionDef { name: "pane-border-hover-style", scope: Pane, option_type: OptionType::String, default: "fg=yellow", description: "Pane border style under the mouse pointer" },
];

/// Options validated on assignment but omitted from catalog listing and defaults.
pub static VALIDATION_ONLY_OPTIONS: &[ValidationOnlyOptionDef] = &[
    ValidationOnlyOptionDef { name: "message-limit", option_type: Number(I64) },
    ValidationOnlyOptionDef { name: "history-file-limit", option_type: Number(I64) },
    // #798: chosen when a server starts (server/shared). Known so `set` and
    // `show` accept it, kept out of the catalog so no listing changes.
    ValidationOnlyOptionDef { name: "server-mode", option_type: OptionType::String },
];

/// Every option name tmux's options table knows, hooks included
/// (options-table.c at tag 3.8a: the `.name` entries, the
/// OPTIONS_TABLE_*HOOK and OPTIONS_TABLE_AFTER_HOOK entries and the
/// `options_other_names` aliases), and `pane-border-type`, which tmux added
/// after 3.8a (13f9aa0d2) and psmux implements.
///
/// tmux refuses any other name that does not start with `@`: `options_match`
/// finds no table entry and cmd-set-option.c:269 and cmd-show-options.c:117
/// fail with "invalid option: NAME" (issue #846). psmux implements only part
/// of this table, but a name tmux accepts must not become an error here, or a
/// tmux.conf that works under tmux would stop working under psmux. A name
/// psmux does not implement is kept as text in `builtin_text_options`, which is what
/// it always was.
pub static TMUX_OPTION_NAMES: &[&str] = &[
    "activity-action", "after-bind-key", "after-capture-pane", "after-copy-mode",
    "after-display-message", "after-display-panes", "after-kill-pane",
    "after-list-buffers", "after-list-clients", "after-list-keys", "after-list-panes",
    "after-list-sessions", "after-list-windows", "after-load-buffer",
    "after-lock-server", "after-new-session", "after-new-window", "after-paste-buffer",
    "after-pipe-pane", "after-refresh-client", "after-rename-session",
    "after-rename-window", "after-resize-pane", "after-resize-window",
    "after-save-buffer", "after-select-layout", "after-select-pane",
    "after-select-window", "after-send-keys", "after-set-buffer",
    "after-set-environment", "after-set-hook", "after-set-option",
    "after-show-environment", "after-show-messages", "after-show-options",
    "after-split-window", "after-swap-window", "after-unbind-key", "aggressive-resize",
    "alert-activity",
    "alert-bell", "alert-silence", "allow-passthrough", "allow-rename",
    "allow-set-title", "alternate-screen", "assume-paste-time", "automatic-rename",
    "automatic-rename-format", "backspace", "base-index", "bell-action", "buffer-limit",
    "clear-on-attach", "client-active", "client-attached", "client-closed",
    "client-created",
    "client-dark-theme", "client-detached", "client-focus-in", "client-focus-out",
    "client-light-theme", "client-resized", "client-session-changed",
    "clock-mode-color", "clock-mode-colour", "clock-mode-style", "codepoint-widths",
    "command-alias", "command-error", "copy-command",
    "copy-mode-current-line-number-style", "copy-mode-current-line-style",
    "copy-mode-current-match-style", "copy-mode-line-number-style",
    "copy-mode-line-numbers", "copy-mode-mark-style", "copy-mode-match-style",
    "copy-mode-position-format", "copy-mode-position-style",
    "copy-mode-selection-style", "cursor-color", "cursor-colour", "cursor-style",
    "dark-theme-black", "dark-theme-blue", "dark-theme-cyan", "dark-theme-dark-grey",
    "dark-theme-green", "dark-theme-light-grey", "dark-theme-magenta", "dark-theme-red",
    "dark-theme-white", "dark-theme-yellow", "default-client-command",
    "default-command", "default-shell", "default-size", "default-terminal",
    "destroy-unattached", "detach-on-destroy", "display-panes-active-color",
    "display-panes-active-colour", "display-panes-border-style", "display-panes-color",
    "display-panes-colour", "display-panes-format", "display-panes-time",
    "display-time", "editor", "escape-time", "exit-empty", "exit-unattached",
    "extended-keys", "extended-keys-format", "fill-character", "focus-events",
    "focus-follows-mouse", "get-clipboard", "history-file", "history-limit",
    "initial-repeat-time", "input-buffer-size", "key-table", "light-theme-black",
    "light-theme-blue", "light-theme-cyan", "light-theme-dark-grey",
    "light-theme-green", "light-theme-light-grey", "light-theme-magenta",
    "light-theme-red", "light-theme-white", "light-theme-yellow", "lock-after-time",
    "lock-command", "main-pane-height", "main-pane-width", "marked-pane-changed",
    "menu-border-lines", "menu-border-style", "menu-selected-style", "menu-style",
    "message-command-style", "message-format", "message-limit", "message-line",
    "message-style", "mode-keys", "mode-style", "monitor-activity", "monitor-bell",
    "monitor-silence", "mouse", "other-pane-height", "other-pane-width",
    "pane-active-border-style", "pane-activity", "pane-base-index", "pane-bell",
    "pane-border-format", "pane-border-indicators", "pane-border-lines",
    "pane-border-status", "pane-border-type", "pane-border-style", "pane-colors", "pane-colours",
    "pane-command-finished", "pane-command-started", "pane-created", "pane-died",
    "pane-exited", "pane-focus-in", "pane-focus-out", "pane-mode-changed",
    "pane-mode-entered", "pane-mode-exited", "pane-moved", "pane-prompt-closed",
    "pane-prompt-opened", "pane-resized", "pane-scrollbars", "pane-scrollbars-position",
    "pane-scrollbars-style", "pane-scrollbars-timeout", "pane-set-clipboard",
    "pane-shell-prompt", "pane-status-current-style", "pane-status-style",
    "pane-title-changed", "popup-border-lines", "popup-border-style", "popup-style",
    "prefix", "prefix-timeout", "prefix2", "prompt-command-cursor-color",
    "prompt-command-cursor-colour", "prompt-command-cursor-style",
    "prompt-cursor-color", "prompt-cursor-colour", "prompt-cursor-style",
    "prompt-history-limit", "remain-on-exit", "remain-on-exit-format",
    "renumber-windows", "repeat-time", "scroll-on-clear", "session-added-to-group",
    "session-closed", "session-created", "session-removed-from-group",
    "session-renamed", "session-status-current-style", "session-status-style",
    "session-window-changed", "set-clipboard", "set-titles", "set-titles-string",
    "silence-action", "status", "status-bg", "status-fg", "status-format",
    "status-interval", "status-justify", "status-keys", "status-left",
    "status-left-length", "status-left-style", "status-position", "status-right",
    "status-right-length", "status-right-style", "status-style",
    "switch-mode-match-style", "synchronize-panes", "terminal-features",
    "terminal-overrides", "theme", "tiled-layout-max-columns", "tree-mode-border-style",
    "tree-mode-preview-format", "tree-mode-preview-style", "tree-mode-selection-style",
    "update-environment", "user-keys", "variation-selector-always-wide",
    "visual-activity", "visual-bell", "visual-silence", "window-active-style",
    "window-closed", "window-created", "window-layout-changed", "window-linked",
    "window-pane-changed", "window-pane-current-status-format",
    "window-pane-status-format", "window-renamed", "window-resized", "window-size",
    "window-status-activity-style", "window-status-bell-style",
    "window-status-current-format", "window-status-current-style",
    "window-status-format", "window-status-last-style", "window-status-separator",
    "window-status-style", "window-style", "window-unlinked", "window-unzoomed",
    "window-zoomed", "word-separators", "wrap-search", "xterm-keys",
];

/// psmux names that are neither in the catalog nor in tmux's table but that a
/// setter or the config parser handles: `dim-predictions` (an alias of
/// `prediction-dimming`), `env-shim` and `session-group`.
pub static PSMUX_EXTRA_OPTION_NAMES: &[&str] = &["dim-predictions", "env-shim", "session-group"];

/// True for a name `set-option` and `show-options` accept: a `@user` option,
/// a psmux option, or any option tmux's table knows. An array subscript
/// (`status-format[1]`, `command-alias[0]`) is judged by its base name.
/// Everything else is what tmux calls an invalid option (issue #846).
pub fn is_valid_option_name(name: &str) -> bool {
    // A subscript tmux's options_parse refuses (an empty `[]`, text after the
    // `]`, no `]`, a number too large) is no option at all, on every option,
    // `@` ones included (options.c:759-784 at tag 3.8), so `set -u`, `show`
    // and `set` all refuse `status-left[]` as they refuse
    // `terminal-overrides[]`.
    let Ok((base, _)) = crate::option_array::parse_name(name) else {
        return false;
    };
    if base.starts_with('@') {
        return true;
    }
    if base.is_empty() {
        return false;
    }
    is_known_option(base)
        || TMUX_OPTION_NAMES.contains(&base)
        || PSMUX_EXTRA_OPTION_NAMES.contains(&base)
}

/// The hooks tmux 3.8 runs on an event, each an array option like every hook
/// (`OPTIONS_TABLE_IS_ARRAY|OPTIONS_TABLE_IS_HOOK`, options-table.c:246-273
/// and the hook entries at :1927-2072 at tag 3.8). The `after-` hooks are
/// the rest of that table.
static TMUX_EVENT_HOOK_NAMES: &[&str] = &[
    "alert-activity", "alert-bell", "alert-silence", "client-active",
    "client-attached", "client-closed", "client-created", "client-dark-theme",
    "client-detached", "client-focus-in", "client-focus-out",
    "client-light-theme", "client-resized", "client-session-changed",
    "command-error", "marked-pane-changed", "pane-activity", "pane-bell",
    "pane-command-finished", "pane-command-started", "pane-created",
    "pane-died", "pane-exited", "pane-focus-in", "pane-focus-out",
    "pane-mode-changed", "pane-mode-entered", "pane-mode-exited", "pane-moved",
    "pane-prompt-closed", "pane-prompt-opened", "pane-resized",
    "pane-set-clipboard", "pane-shell-prompt", "pane-title-changed",
    "session-added-to-group", "session-closed", "session-created",
    "session-removed-from-group", "session-renamed", "session-window-changed",
    "window-closed", "window-created", "window-layout-changed",
    "window-linked", "window-pane-changed", "window-renamed", "window-resized",
    "window-unlinked", "window-unzoomed", "window-zoomed",
];

/// True when tmux keeps `base` as an array: one of the array options
/// (crate::option_array, under either spelling of pane-colours) or a hook
/// (the event hooks, and the `after-` hooks and psmux's `before-` ones).
fn is_array_option(base: &str) -> bool {
    crate::option_array::is_array_name(base).is_some()
        || TMUX_EVENT_HOOK_NAMES.contains(&base)
        || base.starts_with("after-")
        || base.starts_with("before-")
}

/// What `set-option` says to an element of an option that is no array:
/// tmux refuses `status-left[x]`, `escape-time[0]` and `@user[0]` with
/// "not an array: NAME" (cmd-set-option.c:295-298 at tag 3.8, `array_key !=
/// NULL && (*name == '@' || !options_is_array(parent))`), with every flag,
/// `-q` and `-u` included, and sets nothing. `None` for a name with no
/// element, or an element of an array. Only `set-option` refuses it:
/// `show-options` and a format read the option itself, as tmux does.
pub fn not_an_array_error(name: &str) -> Option<String> {
    let Ok((base, Some(_))) = crate::option_array::parse_name(name) else {
        return None;
    };
    if !base.starts_with('@') && is_array_option(base) {
        return None;
    }
    Some(format!("not an array: {}", name))
}

/// The option `show-options` and a format read for `name`. An element of an
/// option that is no array reads the option itself, as options_to_string
/// ignores the key of an option that is no array (options.c:720-756 at tag
/// 3.8): `show -g 'status-left[0]'` prints status-left's value under the
/// name as typed, and `#{status-left[0]}` is status-left. Any other name is
/// read as it is.
pub fn read_name(name: &str) -> &str {
    match crate::option_array::parse_name(name) {
        Ok((base, Some(_))) if not_an_array_error(name).is_some() => base,
        _ => name,
    }
}

/// Ordered names emitted by `show-options -w`, not every Window-scoped catalog entry.
pub static WINDOW_OPTION_NAMES: &[&str] = &[
    "automatic-rename",
    "monitor-activity",
    "monitor-silence",
    "remain-on-exit",
    // A window option in tmux (options-table.c:1694): `set -w -t <window>`
    // keeps it on that window, and `show -w` lists it there.
    "remain-on-exit-format",
    "scroll-on-clear",
    "cursor-colour",
    // A window option in tmux (options-table.c:1330).
    "clock-mode-style",
    "window-status-format",
    "window-status-current-format",
    "window-status-separator",
    "window-status-style",
    "window-status-current-style",
    "window-status-activity-style",
    "window-status-bell-style",
    "window-status-last-style",
    "pane-border-indicators",
    // Window and pane options in tmux (options-table.c, #1175): `set -w`
    // keeps them on that window, which is drawn with pane > window > global.
    "window-style",
    "window-active-style",
    "pane-border-style",
    "pane-active-border-style",
    "pane-border-format",
    "pane-border-lines",
    "pane-border-status",
    "pane-border-type",
    "main-pane-width",
    "main-pane-height",
    "window-size",
];

pub fn option_definition(name: &str) -> Option<&'static OptionDef> {
    OPTION_CATALOG.iter().find(|definition| definition.name == name)
}

pub fn validate_option_value(name: &str, value: &str) -> Result<(), String> {
    // #798: a running server cannot change its mode (server/shared).
    if name == crate::server::shared::OPTION {
        return crate::server::shared::set_on_running_per_session_server(value);
    }
    // An array element whose index is no index (`terminal-overrides[x]`) is no
    // option at all (options.c `options_parse`), and tmux's set fails. The
    // CLI checks here before it sends anything, so the server's own refusal
    // was never seen and the command looked as if it had worked.
    if crate::option_array::is_array_name(name).is_some() {
        crate::option_array::parse_name(name)?;
    }
    // Every element of pane-colours is a colour (#980, options.c:1332-1336).
    if crate::pane_colours::is_name(name) {
        return crate::pane_colours::validate(name, value);
    }
    if let Some(definition) = option_definition(name) {
        return definition.validate_value(value);
    }
    if let Some(definition) = VALIDATION_ONLY_OPTIONS
        .iter()
        .find(|definition| definition.name == name)
    {
        return definition.validate_value(value);
    }
    Ok(())
}

/// True for every name psmux recognises as an option: a catalog entry or a
/// validation only name. The config parser uses it to tell an option its own
/// match does not route (hand it to the runtime setter) from a genuine typo.
pub fn is_known_option(name: &str) -> bool {
    option_definition(name).is_some()
        || VALIDATION_ONLY_OPTIONS.iter().any(|definition| definition.name == name)
}

/// The value `-a` leaves on `name`: the current value with `value` after it,
/// except on a colour option, which `-a` sets to the colour given as tmux
/// does (only the string case of options_from_string appends, options.c:
/// 1303-1305 at 3.8).
pub fn appended_value(name: &str, current: &str, value: &str) -> String {
    if option_definition(name).is_some_and(|d| d.option_type == OptionType::Colour) {
        value.to_string()
    } else {
        format!("{}{}", current, value)
    }
}

pub fn validate_option_append(name: &str) -> Result<(), String> {
    option_definition(name).map_or(Ok(()), OptionDef::validate_append)
}

pub fn validate_local_window_override(name: &str, local_window: bool) -> Result<(), String> {
    if !local_window {
        return Ok(());
    }
    option_definition(name).map_or(Ok(()), OptionDef::validate_local_window_override)
}

/// Build the flattened option list for CustomizeMode using live values from AppState.
pub fn build_option_list(app: &crate::types::AppState) -> Vec<(String, String, String)> {
    use crate::server::options::get_option_value;
    OPTION_CATALOG.iter().map(|def| {
        let value = get_option_value(app, def.name);
        (def.name.to_string(), value, def.scope.as_str().to_string())
    }).collect()
}

/// Look up the default value for a given option name.
pub fn default_for(name: &str) -> Option<&'static str> {
    option_definition(name).map(|definition| definition.default)
}

/// Names of the options this catalog marks server scope, sorted.
///
/// tmux keeps a separate server option table (options-table.c,
/// OPTIONS_TABLE_SERVER) and `options_scope_from_flags` points `-s` at it, so a
/// bare `show-options -s` there prints server options only. psmux runs one
/// server per session and keeps a single option store, so `-s` cannot select a
/// different store; it selects this SLICE of the one store, which is the part a
/// caller passing `-s` is actually asking about (#618).
pub fn server_option_names() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = OPTION_CATALOG
        .iter()
        .filter(|d| d.scope == Server)
        .map(|d| d.name)
        .collect();
    names.sort_unstable();
    names
}

/// True when the catalog marks `name` server scope. `set-option -s` accepts any
/// option name (tmux does the same: for a table option `options_scope_from_name`
/// ignores `-s` entirely rather than erroring), so this only ever narrows a
/// listing, never rejects a write.
pub fn is_server_option(name: &str) -> bool {
    OPTION_CATALOG
        .iter()
        .any(|d| d.name == name && d.scope == Server)
}

#[cfg(test)]
#[path = "../../tests-rs/test_option_default_parity.rs"]
mod tests_option_default_parity;

#[cfg(test)]
#[path = "../../tests-rs/test_issue846_option_probe.rs"]
mod tests_issue846_option_probe;

#[cfg(test)]
#[path = "../../tests-rs/test_not_an_array.rs"]
mod tests_not_an_array;

#[cfg(test)]
#[path = "../../tests-rs/test_tmux_38a_option_names.rs"]
mod tests_tmux_38a_option_names;
