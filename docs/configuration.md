# Configuration

psmux reads its config on startup from the **first file found** (in order):

1. `~/.psmux.conf`
2. `~/.psmuxrc`
3. `~/.tmux.conf`
4. `~/.config/psmux/psmux.conf`

Config syntax is **tmux-compatible**. Most `.tmux.conf` lines work as-is.

You can also specify a custom config file path with the `-f` flag:

```powershell
# Use a specific config file instead of default search
psmux -f ~/.config/psmux/custom.conf

# Use an empty config (no settings loaded)
psmux -f NUL
```

This sets the `PSMUX_CONFIG_FILE` environment variable internally, which the server checks before searching the default locations.

### Commands in the config file

The config file may hold any command, not only options and bindings, and its lines run in order, as
`source-file` runs a file (see [Reloading Configuration at Runtime](#reloading-configuration-at-runtime)).
The options and bindings before the file's first command apply before the session's first window is
made. From that command on, the lines run one after another once the window exists: a `run-shell`
without `-b` holds the lines after it until the shell command ends, as in tmux, and a `run-shell` that
calls back into psmux is answered while it runs.

Each psmux session is a server of its own, and each loads the config when it starts. That makes three
differences from tmux, which runs the config once, before any session exists:

- A command that acts on a session, such as `split-window`, `rename-window` or `send-keys`, acts on
  the session that is starting. tmux has no session at that point and fails it.
- A `new-session` in the config makes that session, detached. Of the config's commands, the session
  it makes runs only `run-shell` and the buffer commands (`set-buffer`, `load-buffer`,
  `delete-buffer`): in tmux it would share one server with the session that ran the config, and with
  it the buffers and whatever the shell commands set. Its options and bindings apply as in any
  session. Every session that starts runs the line, so with `new-session -d -s work` the sessions
  after the first report `duplicate session: work`.
- An option set after the first command, such as `default-shell`, applies to the windows and panes
  made after it, not to the session's first pane. Put options that the first pane needs before the
  first command.

`psmux new-session -d` returns once the session exists, which may be before the config's commands have
run. A command that fails is reported in `config-warnings.log` and on the status line, at its file and
line.

## Basic Config Example

Create `~/.psmux.conf`:

```tmux
# Change prefix key to Ctrl+a
set -g prefix C-a

# Enable mouse
set -g mouse on

# Window numbering base (default is 0)
set -g base-index 1

# Customize status bar
set -g status-left "[#S] "
set -g status-right "%H:%M %d-%b-%y"
set -g status-style "bg=green,fg=black"

# Cursor shape. Leave both out, as most configs do, and psmux asks for no
# shape, so the cursor you had before starting it is the cursor you keep.
set -g cursor-style bar
set -g cursor-blink on

# Scrollback history
set -g history-limit 5000

# Prediction dimming (disable for apps like Neovim)
set -g prediction-dimming off

# Key bindings
bind-key -T prefix h split-window -h
bind-key -T prefix v split-window -v
```

## Choosing a Shell

psmux launches **PowerShell 7 (pwsh)** by default, whatever shell you typed `psmux` into.
Like tmux, it does not look at the launching shell; it looks at the environment. If the
`SHELL` environment variable names a shell psmux can start (an absolute path to an
`.exe`, `.cmd`, `.bat` or `.com` that exists, or a bare name such as `powershell` that
resolves on `PATH`), that shell becomes the initial `default-shell`, exactly as tmux seeds
`default-shell` from `$SHELL`. A `SHELL` that is not a Windows path, does not exist, or
points at psmux itself is ignored and the usual walk (`pwsh`, then `powershell`, then
`cmd`) applies. One consequence worth knowing: a login Git Bash (the Windows Terminal
Git Bash profile runs `bash.exe -i -l`) hands Windows children
`SHELL=C:\Program Files\Git\usr\bin\bash.exe`, so `psmux` typed into that tab opens bash
panes, just as tmux would. Setting `default-shell` in your config overrides both. You can
change this:

```tmux
# Use cmd.exe
set -g default-shell cmd

# Use PowerShell 5 (Windows built-in)
set -g default-shell powershell

# Use PowerShell 7 (explicit path)
set -g default-shell "C:/Program Files/PowerShell/7/pwsh.exe"

# Use Git Bash
set -g default-shell "C:/Program Files/Git/bin/bash.exe"

# Use Nushell
set -g default-shell nu

# Use Windows Subsystem for Linux (via wsl.exe)
set -g default-shell wsl
```

**Behaviour change:** a command string given to `split-window`, `new-window`,
`respawn-pane` or `display-popup` now runs through `default-shell` when it is set, as in tmux. A binding written
in PowerShell syntax needs `default-shell pwsh` or an explicit `pwsh -Command`. With
`default-shell` unset nothing changes. See
[multi-shell.md](multi-shell.md#behaviour-change-commands-run-through-default-shell).

You can also launch a window with a specific command without changing the default:

```powershell
psmux new-window -- cmd /K echo hello
psmux new-session -s py -- python
psmux split-window -- "C:/Program Files/Git/bin/bash.exe"
```

## Quoting Option Values

A quoted option value is stored exactly as written, including runs of spaces
and any leading or trailing space. This is the same in a config file as it is
on the command line:

```bash
# Both of these store the twelve spaces
set -g status-right "left            right"
```

```bash
psmux set -g status-right "left            right"
```

Details worth knowing:

- Quotes are only stripped when they wrap the whole value. `a"b"c` stores
  `a"b"c` literally.
- Inside double quotes, `\"` and `\\` are unescaped. Inside single quotes
  nothing is unescaped, so `'a\b'` stores `a\b`.
- An unquoted value is taken as written but with trailing whitespace removed.
- A trailing `# comment` is stripped, unless the `#` is inside quotes or
  escaped, so `"#{session_name}"` and `"#[fg=red]"` are safe.
- `#{p<n>:}` still pads at render time and remains useful for padding that
  should follow the rendered width rather than a fixed number of spaces.
- Flags are only parsed before the option name. `set -g @k -u` stores the
  value `-u` rather than unsetting `@k`, and a value that starts with a dash
  can also be written after `--`, the tmux end of options marker:
  `psmux set-option -g -- status-left "-> "`.
- `show-option` and `show-window-option` are accepted as singular spellings of
  `show-options` and `show-window-options`, as they are in tmux.

## All Set Options

As in tmux, a name that is neither in this table, nor in tmux's own options table, nor a `@user` option is refused: `set-option` and `show-options` fail with `invalid option: NAME`, and `-q` makes that a silent success that sets nothing. In a config file it is reported as `unknown option 'NAME'` and skipped. A tmux option psmux does not implement (`visual-silence`, `lock-command` and so on) is accepted and read back as text. Use `set-environment`, not `set-option`, for environment variables.

| Option | Type | Default | Description |
|--------|------|---------|-------------|
| `prefix` | Key | `C-b` | Prefix key. The case of a Ctrl letter counts as in tmux 3.8: `C-a` is `Ctrl+a`, `C-A` is `Ctrl+Shift+a`, `^A` is `C-a` (see [Ctrl and the case of a letter](keybindings.md#ctrl-and-the-case-of-a-letter)) |
| `prefix2` | Key | `none` | Secondary prefix key (optional) |
| `base-index` | Int | `0` | First window number |
| `pane-base-index` | Int | `0` | First pane number |
| `escape-time` | Int | `10` | Escape delay (ms), tmux 3.5+ default |
| `repeat-time` | Int | `500` | How long a key bound with `bind-key -r` keeps repeating without the prefix, in ms. Range `0` to `2000000`; `0` disables repeat |
| `history-limit` | Int | `2000` | Scrollback lines per pane |
| `priority` | Str | `above-normal` | Scheduling class for psmux's own processes: `normal`, `above-normal`, `high`. Pane shells and the programs you run are never raised. See [Process Priority](#process-priority) |
| `display-time` | Int | `750` | Message display time (ms) |
| `display-panes-time` | Int | `1000` | Pane overlay time (ms) |
| `status-interval` | Int | `15` | Status refresh (seconds) |
| `mouse` | Bool | `on` | Mouse support |
| `mouse-selection` | Bool | `on` | psmux's client-side drag selection. Set `off` to let in-pane TUI apps (opencode, nvim, etc.) handle their own mouse selection without psmux drawing on top |
| `mouse-selection-force` | Bool | `off` | Keep psmux drag selection active in apps that request mouse tracking. Plain clicks are replayed to the app; drags are copied by psmux |
| `scroll-enter-copy-mode` | Bool | `on` | Enter copy mode on mouse scroll (set `off` to disable) |
| `ctrl-wheel-zoom` | Bool | `off` | Windows Terminal only: Ctrl+Wheel zooms the terminal font one step per notch instead of scrolling the pane. psmux has mouse reporting on, so Windows Terminal forwards Ctrl+Wheel to it; with this on, psmux sends Windows Terminal its default zoom keys (Ctrl+Numpad Plus / Minus) back. Does nothing over SSH, in other terminals, or when `experimental.scrollToZoom` is `false` in that terminal's settings |
| `mouse-drag-enter-copy-mode` | Bool | `off` | Enter copy mode and select there on a left-button drag in a pane that does not track the mouse (tmux's `MouseDragStart` → `copy-mode -M`) instead of the psmux client-side selection overlay |
| `pwsh-mouse-selection` | Bool | `off` | tmux-like release-copy selection with word/line multi-click and pane-clipped extraction |
| `paste-detection` | Bool | `on` | Reassemble a terminal's Ctrl+V paste into one bracketed paste. A Ctrl+V the terminal does not paste on reaches bindings and the pane as C-v either way (set `off` to forward every key as typed) |
| `choose-tree-preview` | Bool | `off` | Open `choose-session` / `choose-tree` pickers with the live preview pane already visible (saves pressing `p`). See [preview.md](preview.md) |
| `bold-is-bright` | Bool | `on` | Restore standard SGR codes for the 16 basic colors so the outer terminal renders `bold` as bright (matches a bare shell). Set `off` to keep explicit 256-indexed low colors byte-accurate. See [Bold Is Bright](#bold-is-bright-color-rendering) |
| `status` | Bool/Int | `on` | Show status bar (number = line count) |
| `status-position` | Str | `bottom` | `top` or `bottom`; any other value is refused with `unknown value`, as in tmux |
| `status-justify` | Str | `left` | `left`, `centre`, `right` or `absolute-centre`; any other value, `center` too, is refused with `unknown value`, as in tmux |
| `status-left-length` | Int | `10` | Max width of status-left, 0 to 32767 |
| `status-right-length` | Int | `40` | Max width of status-right, 0 to 32767 |
| `focus-events` | Bool | `off` | Pass focus events to apps |
| `sixel` | Choice | `auto` | When to draw the sixel images programs in a pane write (`off`/`on`/`auto`). They reach psmux only through a console host that passes sixel on, which the inbox `conhost.exe` does not: point `PSMUX_CONPTY_DIR` at an OpenConsole, see [The Console Host Seam](diagnostics.md#the-console-host-seam). With `auto` the client draws them only when the outer terminal's DA1 reply lists sixel (4), as Windows Terminal's does, which is what tmux does. `on` draws them whatever the terminal said, for a terminal that sends no reply, and `off` never draws them |
| `input-buffer-size` | Int | `1048576` | Bytes a sixel image's DCS may hold before it is dropped, as in tmux. Range `1048576` to `4294967295`. tmux also holds OSC and APC strings to it; psmux holds only sixel |
| `program-status` | Bool | `off` | psmux extension. Accept OSC 7501 program status reports and answer its capability query. Off, OSC 7501 is ignored and the query draws no reply. See [program-status.md](program-status.md) |
| `alternate-screen` | Bool | `on` | Honour the DEC 47 / 1049 alternate screen. Set `off` so full screen program output lands in the scrollback instead of being discarded on exit. See [Alternate Screen](#alternate-screen) |
| `mode-keys` | Str | `emacs` | `vi` or `emacs` |
| `status-keys` | Str | | Editing style at the command prompt, the prompts of `customize-mode` and the search prompt of the choosers. Only the literal `vi` is checked; any other value (including unset) keeps emacs style editing |
| `copy-mode-line-numbers` | Str | `off` | Line number gutter in copy mode: `off`, `default`, `absolute`, `relative`, `hybrid`. See [Copy Mode Line Numbers](#copy-mode-line-numbers) |
| `wrap-search` | Bool | `on` | Wrap copy-mode searches around the ends of the scrollback. Set `off` to stop at the first or last match |
| `renumber-windows` | Bool | `off` | Auto-renumber windows on close |
| `automatic-rename` | Bool | `on` | Rename windows from foreground process |
| `monitor-activity` | Bool | `off` | Flag windows with new output |
| `monitor-silence` | Int | `0` | Seconds before silence flag (0=off) |
| `visual-activity` | Bool | `off` | Visual indicator for activity |
| `synchronize-panes` | Bool | `off` | Send input to all panes |
| `remain-on-exit` | Choice | `off` | Whether a pane stays after its program exits, as in tmux: `off`, `on`, `failed` (only when it exited with a nonzero status), `key` (until a key is typed in it in a client; `send-keys` does not close it) or `failed-key` (tmux 3.8: a clean exit closes it, a failed one stays until a key is typed in it). `split-window -k` sets `key` on the new pane |
| `remain-on-exit-format` | Str | `Pane is dead (status N, time)` | Text written on the bottom line of a pane `remain-on-exit` kept, a format expanded for that pane (`#{pane_dead_status}`, `#{t:pane_dead_time}`). Empty writes nothing. Window and pane scope; `split-window -m text` sets it on the new pane |
| `scroll-on-clear` | Bool | `on` | Whether clearing the whole screen sends what it showed to history first, as in tmux: `ESC[2J`, `ESC[H ESC[J`, RIS (`ESC c`) and `send-keys -R`, not in the alternate screen. PSReadLine's Ctrl+L is an `ESC[2J`, so what it clears stays in copy mode. `cls`, `Clear-Host` and `clear` also clear the history, so they leave nothing. Window and pane scope. On the inbox console host `ESC[H ESC[J` reaches psmux as a redraw of the screen, which cannot be told apart from one after a resize, so that form keeps nothing there. A program that writes `ESC[2J` instead keeps its screen on both console hosts |
| `cursor-colour` | Str | empty | Colour of the cursor: a colour name, `colourN` or `#rrggbb`, or empty for the terminal's own. A program's `ESC ] 12` wins over it until `ESC ] 112`. Window and pane scope. tmux also takes the spelling `cursor-color`; psmux does not. See [Cursor](#cursor) |
| `@kill-descendants` | Bool | `on` | Terminate a self-exited pane shell's background children (psmux extension) |
| `@mouse-force` | Bool | `off` | Pane scoped only (`set-option -p -t %N @mouse-force on`). Forward the wheel into this pane even though its application registered for the mouse through neither channel psmux can see. psmux normally forwards only to a pane that asked, either by sending a mouse DECSET or by holding `ENABLE_MOUSE_INPUT` on its console, and it keeps that authorization for as long as the process that earned it is alive, so a `node` child entering raw mode can no longer take it away. Some applications never register through either channel on Windows: conhost can swallow their DECSET before psmux parses it, and libuv raw mode leaves their console without the mouse bit. Set this for that pane. Leave it off for panes running programs that do not read the mouse, which receive the report as literal keystrokes (psmux extension) |
| `aggressive-resize` | Bool | `off` | Resize to smallest client |
| `window-size` | Choice | `latest` | `largest`, `smallest`, `manual`, `latest`; any other value is refused. `manual` keeps each window at its own manual size, the size it was made at or the last `resize-window`, and makes new windows at `default-size` |
| `default-size` | Str | `120x30` | `WIDTHxHEIGHT` of a session made with `new-session -d`, of a new window when no client is attached, and of every new window under `window-size manual`. `new-session -x`/`-y` replace its parts and become that session's own value. tmux defaults it to `80x24` |
| `destroy-unattached` | Bool | `off` | Exit server when no clients attached |
| `exit-empty` | Bool | `on` | Exit server when all windows closed |
| `set-titles` | Bool | `off` | Update terminal title |
| `set-titles-string` | Str | | Terminal title format |
| `default-shell` | Str | `$SHELL` if usable, else `pwsh` | Shell to launch (then `powershell`, then `cmd`) |
| `default-command` | Str | | Alias for default-shell |
| `conpty-host` | Str | `inbox` | Server option, psmux extension. The console host behind every pane: `inbox` (the conhost in Windows, unchanged behaviour), `auto` (a Microsoft signed OpenConsole 1.22 or newer you already have, such as the one inside VS Code; pwsh echoes a keystroke in about 3 ms instead of 17 ms) or the absolute path of a folder holding `conpty.dll` and `OpenConsole.exe`. Read when the server starts; anything that fails the checks falls back to `inbox` and `#{conpty_host_reason}` says why. See [Choosing the console host](diagnostics.md#choosing-the-console-host-conpty-host) |
| `word-separators` | Str | ASCII punctuation except `_` | Characters that split words in copy mode, besides whitespace. The default is every printable ASCII character that is neither a letter nor a digit, minus the underscore, as in tmux |
| `activity-action` | Str | `other` | Action on window activity: `any`, `none`, `current`, `other` |
| `silence-action` | Str | `other` | Action on window silence: `any`, `none`, `current`, `other` |
| `bell-action` | Str | `any` | Bell action: controls audible bell forwarding and status bar flag (`any`, `none`, `current`, `other`) |
| `visual-bell` | Bool | `off` | Visual bell indicator |
| `allow-passthrough` | Str | `off` | Allow terminal passthrough sequences (`on`/`off`/`all`) |
| `extended-keys` | Choice | `off` | Whether a pane may ask for extended keys, as in tmux (`off`/`on`/`always`). Extended keys from the terminal are always decoded. With `on`, a program that writes `CSI > 4 ; 1 m` or `CSI > 4 ; 2 m` (Neovim does) gets modified keys such as `C-Space` in the extended form; `always` puts every pane in mode 1. `#{pane_key_mode}` shows `VT10x`, `Ext 1` or `Ext 2`. A pane that reads console records keeps win32 input mode records |
| `extended-keys-format` | Choice | `xterm` | The format of extended keys written to a pane: `xterm` is `CSI 27;m;k~`, `csi-u` is `CSI k;mu` |
| `allow-rename` | Bool | `off` | Allow programs to rename the window: the pane's title (OSC 0/2, what `SetConsoleTitle` sends) becomes the window name |
| `allow-set-title` | Bool | `off` | Allow programs to set pane title via OSC 0/2 and APC escape sequences (see [pane-titles.md](pane-titles.md)) |
| `allow-predictions` | Bool | `off` | Preserve PSReadLine prediction settings (see below) |
| `default-terminal` | Str | | Terminal type string (sets `TERM` env var in panes) |
| `update-environment` | Str | *(tmux 3.8 defaults)* | Array of glob patterns, split on space and `,` or one element with `update-environment[N]`; at new-session and on every attach each matching variable of the client's environment is copied into the session environment, and a pattern nothing matches is recorded as a `-NAME` removal (tmux environ_update; see [Updating the environment on attach](#updating-the-environment-on-attach)) |
| `warm` | Bool | `on` | Pre-spawn shells for instant window/pane creation (see [warm-sessions.md](warm-sessions.md)) |
| `copy-command` | Str | | Shell command for clipboard pipe |
| `codepoint-widths` | Str | | Array of overrides for how many columns Unicode codepoints occupy, comma separated or one element with `codepoint-widths[N]` (see [Codepoint widths](#codepoint-widths)) |
| `terminal-features` | Str | *(tmux 3.8 defaults)* | Array of `pattern:feature:feature` entries, comma separated or one element with `terminal-features[N]`, starting as tmux's `xterm*:clipboard:ccolour:cstyle:focus:title`, `screen*:title` and `rxvt*:ignorefkeys`, then `*:progressbar`, which is psmux's own. Two features are read: `hyperlinks`, for whether a client writes OSC 8 hyperlinks (`*:hyperlinks@` stops them, see [Hyperlinks and the Terminal](compatibility.md#hyperlinks-and-the-terminal-osc-8)), and `progressbar`, for whether it writes the progress indicator (`*:progressbar@` stops it, see [Progress Indicator](compatibility.md#progress-indicator-osc-94)). psmux keeps the rest for `set`, `show` and `#{terminal-features}` so a tmux config carries over, and takes a client's other features from the client itself at attach |
| `user-keys` | Str | | Array of key sequences the outer terminal sends, comma separated or one element with `user-keys[N]`; the sequence of element N is the key `UserN` for `bind-key`. Read where psmux parses VT input itself, which the console input route does not (see [User keys](#user-keys)) |
| `terminal-overrides` | Str | `linux*:AX@` | Array of `pattern:cap:cap` entries matched against the client's `TERM`. `smcup@` and `rmcup@` keep the attached client off the host terminal's alternate screen, `Spb` changes or removes what it writes for the progress indicator, and `Hls` gives or removes OSC 8 hyperlinks (see [Terminal overrides](#terminal-overrides)) |
| `set-clipboard` | Str | `external` | Clipboard interaction (`on`/`off`/`external`). A copy mode yank reaches the Windows clipboard on every value, with OSC 52 to the outer terminal unless `off`. An application's own OSC 52 creates a paste buffer only on `on`, as in tmux; on `external` psmux still forwards it to the outer terminal and the Windows clipboard, where tmux ignores it; `off` ignores it |
| `get-clipboard` | Str | `buffer` | What a pane program's clipboard query (`OSC 52 ; ?`) is answered with: `off` nothing, `buffer` the newest automatic paste buffer, `request` the Windows clipboard, `both` the Windows clipboard kept as a buffer too. `request` and `both` need a client attached. Read only with `set-clipboard on`, as in tmux: no reply on `external` (the default) or `off`, nor on the inbox conhost of Windows 11, which drops the query. See [Clipboard Read](compatibility.md#clipboard-read-osc-52--) |
| `main-pane-width` | String | `80` | Main pane width in the main-vertical layout, in cells or a percentage such as `30%` |
| `main-pane-height` | String | `24` | Main pane height in the main-horizontal layout, in cells or a percentage such as `30%` |
| `session-group` | Str | | Name of the session group this session joins. `none` or an empty value clears it. See [Session Groups](#session-groups) |
| `command-alias` | Array | | Define your own command alias as `alias=expansion`, one per element (`command-alias[N]`). See [Command Aliases](#command-aliases) |

### Style Options

| Option | Type | Default | Description |
|--------|------|---------|-------------|
| `status-left` | Str | `[#S] ` | Left status bar content |
| `status-right` | Str | `#{?window_bigger,[#{window_offset_x}#,#{window_offset_y}] ,}"#{=21:pane_title}" %H:%M %d-%b-%y` | Right status bar content. This is **not** empty by default: out of the box it renders the pane title followed by the time and date |
| `status-style` | Str | `bg=green,fg=black` | Status bar style |
| `status-left-style` | Str | | Left status style |
| `status-right-style` | Str | | Right status style |
| `status-bg` | Colour | `default` | Background colour of the status line, laid over `status-style` when the line is drawn (deprecated in tmux, use `status-style`). `default` and `terminal` leave `status-style`'s colour. `status-style` itself is not changed, so `set -u status-bg` takes it off again. It takes `#rrggbb`, `colour0` to `colour255`, `default`, `terminal`, the eight colour names and their `bright` forms, or their numbers `0` to `7` and `90` to `97`, and `show-options` prints the colour in that form (`1` as `red`). tmux also takes the X11 colour names and its theme colours, which psmux does not draw, so they are refused with `bad colour` |
| `status-fg` | Colour | `default` | Foreground colour of the status line, laid over `status-style` the same way |
| `message-style` | Str | `bg=yellow,fg=black` | Message style |
| `message-command-style` | Str | `bg=black,fg=yellow` | Command prompt style |
| `mode-style` | Str | `bg=yellow,fg=black` | Copy-mode highlight |
| `pane-border-style` | Str | | Inactive border style |
| `pane-active-border-style` | Str | `fg=green` | Active border style |
| `pane-border-hover-style` | Str | `fg=yellow` | Border style while the mouse hovers a draggable pane border |
| `pane-border-indicators` | Str | `colour` | How the active pane is marked on its borders: `off` (no cue), `colour`, `arrows`, `both`. See [Pane Border Indicators](#pane-border-indicators) |
| `pane-border-lines` | Str | `single` | Border glyph set: `single`, `rounded`, `double`, `heavy`, `simple`, `number`, `spaces`, `none`. See [Pane Border Lines](#pane-border-lines) |
| `pane-border-type` | Str | `joined` | `joined` (one line between neighbours), `separate` (a box around every pane), `separate-active` (the same layout, only the active pane boxed). Server wide in psmux. See [Pane Border Type](#pane-border-type) |
| `pane-border-format` | Str | | Pane border format string (e.g. `#{pane_index}: #{pane_title}`) |
| `pane-border-status` | Str | | Pane border status position (`top`/`bottom`/`off`) |
| `copy-mode-line-number-style` | Str | `fg=brightblack` | Style of the copy-mode line number gutter |
| `copy-mode-current-line-number-style` | Str | `fg=yellow,bold` | Style of the line number on the copy-mode cursor row |
| `copy-mode-match-style` | Str | `bg=cyan,fg=black` | Style of search matches in copy mode |
| `copy-mode-current-match-style` | Str | `bg=magenta,fg=black` | Style of the search match under the copy-mode cursor |
| `copy-mode-mark-style` | Str | `bg=red,fg=black` | Style of the line marked with `X` (set-mark); the marked cell has its colours swapped |
| `window-style` | Str | | Style applied to the contents of panes that are not the active pane (tmux `options-table.c` wording), and the fallback for the active pane; fills only cells whose colour is the terminal default. Also accepts `dim=N` (0 to 100 percent) |
| `window-active-style` | Str | | Style applied to the contents of the active pane; each of `fg` and `bg` falls back to `window-style` when this option does not name it. Explicit application colours always win. Also accepts `dim=N` |
| `popup-border-style` | Str | `fg=yellow` | Border style of `display-popup` overlays. `display-popup -S` overrides its colours for one popup |
| `popup-border-lines` | Str | `single` | Popup border glyph set: `single`, `double`, `heavy`, `simple`, `rounded`, `padded`, `none`. `display-popup -b` overrides it for one popup, `-B` draws no border |
| `popup-style` | Str | | Colours of the popup content area: cells the program leaves at the terminal default take them. `display-popup -s` overrides its colours for one popup |
| `clock-mode-colour` | Str | | Colour of the `clock-mode` digits |
| `clock-mode-style` | Choice | `24-with-seconds` | Time format of the `clock-mode` clock: `12`, `24`, `12-with-seconds` or `24-with-seconds`, as in tmux. `set -w` sets it for one window. tmux's default is `24`; psmux keeps the seconds its clock always showed |
| `window-status-format` | Str | `#I:#W#{?window_flags,#{window_flags}, }` | Inactive tab format. See [program-attention opt-in](program-status.md#opt-in-to-attention-indicators) |
| `window-status-current-format` | Str | `#I:#W#{?window_flags,#{window_flags}, }` | Active tab format. |
| `window-status-separator` | Str | `" "` | Tab separator |
| `window-status-style` | Str | | Inactive tab style |
| `window-status-current-style` | Str | | Active tab style |
| `window-status-activity-style` | Str | `reverse` | Activity tab style |
| `window-status-bell-style` | Str | `reverse` | Bell tab style |
| `window-status-last-style` | Str | | Last-active tab style |

### Multi-line Status Bar (`status-format[]`)

psmux supports a multi-line status bar using the `status-format[]` array. Set the `status` option to a number to control how many lines the status bar displays:

```tmux
# Enable a 2-line status bar
set -g status 2

# Configure each line (0-indexed)
set -g status-format[0] "#[align=left]#S #[align=right]%H:%M"
set -g status-format[1] "#[align=left]#{W:#[range=window|#{window_index}]#I:#W #[norange],#[range=window|#{window_index}]#I:#W* #[norange]}"
```

The first line (`status-format[0]`) replaces the default status bar content. Additional lines stack below (or above, depending on `status-position`).

`status-format` is an array option, as in tmux: each line is an element with its own index. `set -gu status-format[1]` removes one line and leaves the others where they are, `set -ga status-format "..."` adds a line at the lowest free index, `set -ga status-format[0] "..."` appends text to line 0, and a value without an index replaces every line, split on spaces and `,` (so write each line with its own `status-format[N]` when it holds either). `show -g status-format` prints one `status-format[N] value` line per element and `#{status-format[1]}` reads one. Only the lines below `status` are drawn; a missing one is a blank line, or the default layout on line 0. The default is empty, where tmux ships three formats: psmux draws its own status-left, window list and status-right while `status-format[0]` is empty, and `set -gu status-format` goes back to that.

**Clickable ranges.** In a custom `status-format[N]` line, click targets come from `#[range=...]`/`#[norange]` markers and nothing else, with tmux's range types: `range=window|N` (a window index), `range=session|$N` and `range=pane|%N` (a session or pane id) and `range=user|X` run the `MouseDown1Status` key (and `MouseUp1Status`, `DoubleClick1Status`, `WheelUpStatus` and so on) with that window, session or pane as `-t =`; `range=left` and `range=right` run the `StatusLeft` and `StatusRight` keys; `range=control|N` (0 to 9) runs `ControlN`; a click outside every range runs `StatusDefault`. In the binding, `#{mouse_status_range}` names the range (or holds a user range's `X`, at most 15 bytes) and `#{mouse_status_line}`, `#{mouse_x}` and `#{mouse_y}` say where the click was, so one binding can tell user ranges apart. Control ranges make buttons with a key each:

```tmux
set -g status-format[0] '#[range=control|1] + #[norange] #[range=control|2] x #[norange]'
bind -n MouseDown1Control1 new-window
bind -n MouseDown1Control2 kill-window
```

psmux's own status layout (no `status-format[0]`) has tmux's default ranges: status-left is `left`, each window tab is its `window`, status-right is `right`. On that line, and on any `status-format` line written without range markers, a `StatusLeft`, `StatusRight` or `StatusDefault` key that is not bound falls back to the `Status` key, so a config that uses no ranges keeps every click and wheel it had (tmux runs nothing there). A line with ranges follows tmux exactly: a click or wheel outside every range is `StatusDefault` and does nothing unless bound.

**Window tabs.** Tab click targets in a custom line come from `#[range=window|N]`/`#[norange]` markers and nothing else: a window list written without them renders correctly but cannot be clicked, exactly as in tmux (tmux's shipped default `status-format[0]` carries these markers, which is why its window list is clickable out of the box). `N` is the window index itself, so `#[range=window|#{window_index}]` is the correct idiom at any `base-index`. Inside `#{W:inactive,current}` the comma separates the two loop arguments, so any other comma must be escaped as `#,` and combined styles are easier written as `#[fg=green]#[bold]` than `#[fg=green,bold]`. Ranges are honored on every status line, and clicks are hit-tested on every status row.

### Pane Border Labels

Show pane information on the border between panes:

```tmux
# Enable pane border labels at the top of each pane
set -g pane-border-status top

# Customize what the label shows
set -g pane-border-format " #{pane_index}: #{pane_title} [#{pane_current_command}] "

# Disable pane border labels
set -g pane-border-status off
```

Use `select-pane -T "title"` to set a pane title that appears in the border label. Clear a title with `select-pane -T ""`. The default pane title is the hostname, matching tmux convention.

> **Note:** PowerShell 7 automatically sets the pane title to the current working directory on every prompt via OSC escape sequences. If you see a file path in your pane border labels instead of the hostname, see [pane-titles.md](pane-titles.md) for details and options to control this.

### Pane Border Lines

`pane-border-lines` picks the glyph set psmux draws pane borders with. After the borders are drawn, psmux runs a junction pass that upgrades straight runs into proper corner and tee glyphs, so `double` and `heavy` borders join cleanly instead of showing mismatched crossings.

```tmux
# Default: thin single lines
set -g pane-border-lines single

# Double lines
set -g pane-border-lines double

# Thick lines
set -g pane-border-lines heavy

# ASCII only, for fonts without box drawing glyphs
set -g pane-border-lines simple

# Blank borders (the gap stays, the glyphs do not)
set -g pane-border-lines spaces

# No border glyphs at all
set -g pane-border-lines none
```

`number` is accepted for tmux compatibility and renders the same as `single`. Any unrecognised value also falls back to `single`. `rounded` is `single` with round corners, which only show on boxes drawn by `pane-border-type separate`.

### Pane Border Type

`pane-border-type separate` gives every pane its own box instead of one line shared with its neighbour, as in tmux 3.9:

```tmux
set -g pane-border-type separate
set -g pane-border-lines rounded
```

```text
╭────────────────────────────╮╭────────────────────────────╮
│~ >                         ││~ >                         │
│                            │╰────────────────────────────╯
│                            │╭────────────────────────────╮
│                            ││~ >                         │
╰────────────────────────────╯╰────────────────────────────╯
```

Each box is drawn in the active border style when its pane is the active one, and in `pane-border-style` otherwise. Pane contents sit inside the box, so `#{pane_left}`, `#{pane_width}` and the other geometry formats report the content, like tmux; a `pane-border-status` label is written on the box's top or bottom edge and takes no row. A zoomed pane keeps its box. `separate-active` keeps the same layout but draws only the active pane's box.

Unlike tmux, where it is a window option, psmux applies `pane-border-type` to every window of the server. Changing it resizes the panes at once.

### Pane Border Indicators

`pane-border-indicators` controls how the focused pane is marked on its borders.

| Value | What the borders next to the active pane look like |
| --- | --- |
| `off` | No active-pane cue at all. Every separator keeps `pane-border-style`, and no arrows are drawn. |
| `colour` (default) | A two-pane divider is split between `pane-border-style` and `pane-active-border-style`. With more than two panes the separators adjacent to the active pane use `pane-active-border-style`. |
| `arrows` | The separators adjacent to the active pane use `pane-active-border-style`, plus inward-pointing markers on those separators and on the focused floating pane's border. No colour split. |
| `both` | The `colour` split plus the `arrows` markers. |

`pane-active-border-style` therefore applies in every mode except `off`, which is
a genuine no-cue mode. When a floating pane owns focus, the tiled active cues are
suppressed so the highlight follows the pane that actually has focus.

```tmux
set -g pane-border-indicators arrows
```

`pane-border-indicators` is a global/default setting; per-window values are
unsupported.

### Copy Mode Line Numbers

Copy mode can draw a line number gutter down the left edge. It is off by default:

```tmux
# Absolute line numbers counted from the top of the scrollback
set -g copy-mode-line-numbers absolute

# Distance from the cursor row, vi style
set -g copy-mode-line-numbers relative

# Cursor row shows its absolute number, every other row shows the relative distance
set -g copy-mode-line-numbers hybrid

# Distance from the current scroll offset
set -g copy-mode-line-numbers default

# Turn the gutter off again
set -g copy-mode-line-numbers off
```

The gutter has two independent styles:

```tmux
# Every line number except the cursor row
set -g copy-mode-line-number-style "fg=brightblack"

# The line number on the cursor row
set -g copy-mode-current-line-number-style "fg=yellow,bold"
```

The gutter does not move what the mouse points at: a click or a drag in copy
mode selects the cell under the pointer whichever mode is set.

### Cursor

**With neither option set, which is how most configurations run, psmux asks
the terminal for no cursor shape at all, so the cursor you had before starting
psmux is the cursor you see inside it, blinking or steady as you had it.** A
program running in a pane can still ask for its own shape, exactly as it would
outside psmux, and psmux passes that through. This is what tmux does as well:
its `cursor-style` defaults to `default`, and it sends a shape only once
something has asked for one.

When psmux does change the cursor, it puts it back on the way out, shape and
blinking both, rather than resetting the terminal to its own default. It asks
the terminal at attach what it is drawing (DECRQSS for the shape, DECRQM for
DEC private mode 12) and writes that back when the session ends. A terminal
that will not answer gets the plain reset instead, which is where tmux stops.
A program in a pane can ask psmux the same question, and it answers with the
shape the program set, else with `cursor-style` (see Cursor Style Query in
`compatibility.md`).

`cursor-style` is the shape psmux asks for when you do want it to pick:

```tmux
# Steady shapes
set -g cursor-style block
set -g cursor-style underline
set -g cursor-style bar

# The same three, blinking. tmux spells them this way and carries no separate
# blink option, so a configuration written for tmux works unchanged
set -g cursor-style blinking-block
set -g cursor-style blinking-underline
set -g cursor-style blinking-bar

# Back to asking for nothing
set -g cursor-style default
```

`cursor-blink` adds or removes the blink of whichever shape is named, so it is
another way to spell the same six:

```tmux
# A blinking bar, two ways
set -g cursor-style blinking-bar
set -g cursor-style bar
set -g cursor-blink on

# A steady bar, two ways
set -g cursor-style bar
set -g cursor-style blinking-bar
set -g cursor-blink off
```

Set, `cursor-blink` decides; left alone, the shape's own name decides.

It can also be set on its own, with no `cursor-style` at all:

```tmux
# Blink the cursor the terminal already draws, whatever shape that is
set -g cursor-blink on
```

A shape is asked for with DECSCUSR, which says whether it blinks, so there is
nothing more to send for it. Without a shape there is no such code, and the
blink goes out as DEC private mode 12 instead, which asks for the blink alone.
Either way it is sent only because you asked: leave both options out and
nothing is sent at all.

A program in the active pane can turn the blink on and off itself with
`CSI ? 12 h` and `CSI ? 12 l`, and that blink wins over both options, as in
tmux: with a shape, from the program or from `cursor-style`, psmux sends that
shape's blinking or steady code, and with none it sends mode 12. A program
that never uses mode 12 leaves the blink to the options. DECSCUSR 0 hands it
back to them. A full reset (RIS) does too, except that a shape the program
set stays, steady.

That last form is the one terminals differ on. Windows Terminal acts on mode
12; WezTerm 20240203 records it, and reports it back when asked, but goes on
drawing the cursor it was drawing. Both of them act on the blink a DECSCUSR
code carries, so naming a shape is the form that works everywhere:
`set -g cursor-style blinking-bar`, or `bar` with `cursor-blink on`.

`cursor-colour` is the colour, as in tmux a window and pane option, empty by
default for the terminal's own:

```tmux
set -g cursor-colour colour208
set -w cursor-colour "#ff8800"
set -gu cursor-colour
```

A program in the pane can set the colour too, with `ESC ] 12 ; colour`, and
that wins until it resets it with `ESC ] 112`. psmux sends the active pane's
colour to the terminal as tmux does, `ESC ] 12 ; rgb:rr/gg/bb BEL`, and
`ESC ] 112 BEL` for the terminal's own, and puts the terminal's own back on the
way out. A palette colour goes out as its xterm value, so `blue` is `#000080`.

### Popup and Window Styling

`display-popup` overlays and the pane contents themselves can be styled separately from the borders around them:

```tmux
# Popup border colour and glyph set
set -g popup-border-style "fg=cyan"
set -g popup-border-lines rounded

# Background and foreground for every pane's contents
set -g window-style "fg=colour247,bg=colour236"

# ... and a brighter pair for the active pane, so focus is obvious
set -g window-active-style "fg=colour250,bg=black"

# Colour of the clock-mode digits (Prefix + t)
set -g clock-mode-colour cyan
```

### How the two window styles combine

`window-active-style` does not replace `window-style` for the active pane, it
layers on top of it one attribute at a time, matching tmux `tty.c`
`tty_default_colours`. The active pane takes `fg` from `window-active-style`
only when that option actually names an `fg`, and the same holds separately for
`bg`. Anything it leaves unnamed comes from `window-style`.

Four consequences worth knowing:

* `set -g window-style "bg=colour52"` on its own tints **every** pane, the
  active one included. You do not need to repeat the colour in
  `window-active-style`.
* Mixing works. With `window-style "bg=blue"` and
  `window-active-style "fg=red"`, the active pane is red on blue while the
  other panes keep the terminal foreground on blue.
* `bg=default` (tmux colour 8) names no colour, so
  `window-active-style "bg=default"` reads as "inherit `window-style`", not as
  "use the terminal background".
* A program's own default colours (`OSC 10` and `OSC 11`) sit between the
  two in the active pane, over `window-style` and under
  `window-active-style`, and under `window-style` in the other panes. See
  [Default Colours](compatibility.md#default-colours-osc-10-and-osc-11).

Both options also accept a `dim=N` percentage, where `N` runs from 0 to 100, as
newer tmux does. It scales the pane's colours toward black by that percentage
and applies to application colours too, not only to the ones the window style
supplies. Unlike `fg` and `bg`, `dim` does not fall back: the active pane uses
the `dim` from `window-active-style`, other panes use the one from
`window-style`.

```tmux
# Every pane sits on a dark red ground, the active pane simply undimmed
set -g window-style "bg=colour52,dim=40"
set -g window-active-style "bg=colour52"
```

`popup-border-lines` accepts the tmux set: `single` (the default), `double`, `heavy`, `simple` (`+`, `-` and `|`), `rounded`, `padded` (blank cells) and `none`. With `none`, or `display-popup -B`, the popup has no frame and its command gets the whole `-w` by `-h` area. As in tmux, only the colours of `popup-border-style` and `popup-style` are used, a popup has no title unless `display-popup -T` gives one, and the `-S` and `-s` flags of `display-popup` win over the options for that popup.

### Bell

When a program inside a pane emits BEL (`\x07`), psmux forwards the bell character to your host terminal so you hear the audible beep. The `bell-action` option controls when this happens and when the status bar tab gets a bell flag (`!`):

```tmux
# Forward bell from any window (default)
set -g bell-action any

# Forward bell only from the active window
set -g bell-action current

# Forward bell only from non-active windows
set -g bell-action other

# Mute bell completely (no sound, no status bar flag)
set -g bell-action none
```

The `window-status-bell-style` option controls how the tab looks when flagged:

```tmux
set -g window-status-bell-style "fg=red,bold"
```

PowerShell example to test:

```powershell
# These should all produce an audible beep inside psmux:
Write-Host "`a"
[Console]::Beep()
[char]7
```

### Mouse Configuration

Mouse support is enabled by default. You can customize how the mouse interacts with psmux:

```tmux
# Disable mouse entirely (no click, scroll, or drag)
set -g mouse off

# Disable entering copy mode on mouse scroll
set -g scroll-enter-copy-mode off

# Enable tmux-like release-copy selection with pane clipping
# Double-click selects a word, triple-click selects a line
set -g pwsh-mouse-selection on
```

When `pwsh-mouse-selection` is `on`, releasing a left-drag copies the selected text immediately and clears the transient highlight. Right-click copy and `Ctrl+Shift+C` still work as explicit copy actions.

When `scroll-enter-copy-mode` is `off`, scrolling in a pane does not enter copy mode and instead passes scroll events directly to the running application. A drag selection made over such a scrolled-back view still converts to a copy-mode selection when it reaches the pane's top or bottom row, and keeps auto-scrolling in that direction, so text taller than the window can be selected in one gesture (see [features.md](features.md)).

#### Disabling psmux's drag selection (`mouse-selection`)

Some TUI applications render their own internal layouts (multiple columns, sidebars, panels) inside a single psmux pane. Examples include `opencode`, `lazygit`, `nvim` with split windows, and similar dashboards.

psmux's own client-side drag selection does not know about those internal layouts, so a left-click drag inside such an app draws a selection rectangle that crosses the app's internal columns instead of respecting them.

If you would rather have the application handle mouse selection itself, disable psmux's drag selection:

```tmux
# Let the app inside the pane handle its own mouse selection.
# psmux will no longer render its drag-selection rectangle.
set -g mouse-selection off
```

What still works when `mouse-selection` is `off`:

- Click on a pane to focus it
- Click on a window tab in the status bar to switch to it
- Mouse wheel scrolling and scroll-into-copy-mode
- Pane border drag-to-resize
- Mouse events being forwarded to applications that request mouse tracking (DECSET 1000/1002/1003), so `opencode`, `htop`, `nvim`, `claude`, etc. continue to receive their clicks and drags

What changes when `mouse-selection` is `off`:

- psmux no longer draws its own selection rectangle on left-click drag
- Right-click clipboard copy via psmux's selection is no longer triggered (selection never starts)
- The `pwsh-mouse-selection` word/line multi-click and release-copy behavior is suppressed too while `mouse-selection off` is in effect

To restore the default behaviour:

```tmux
set -g mouse-selection on
```

You can also toggle this at runtime without restarting:

```
psmux set-option -g mouse-selection off
psmux set-option -g mouse-selection on
```

This option is independent of `mouse` (which controls whether mouse events are received at all) and `pwsh-mouse-selection` (which only affects the style of the drag selection when it is active).

### Paste Detection (Ctrl+V Passthrough)

On Windows, a terminal that pastes on Ctrl+V (Windows Terminal does by default) takes the key itself and hands psmux the clipboard as a burst of character events. psmux detects this pattern and reassembles it into a single bracketed paste for child applications. This is the `paste-detection` option and it is enabled by default.

If the terminal does **not** paste on Ctrl+V (for example Windows Terminal with its `ctrl+v` paste action removed), the key reaches psmux as an ordinary key and is treated like one, as in tmux: a binding such as `bind -n C-v split-window -h` runs and pastes nothing, and with no binding the pane receives C-v, so **neovim** and **vim** get visual block mode. psmux waits a moment after the press to tell this apart from a terminal that delivers the press and then the pasted characters.

If the terminal itself pastes on Ctrl+V, the key never reaches psmux or the application, and only the terminal's own setting can change that. To stop psmux from reassembling character bursts into bracketed pastes:

```tmux
# Forward every key as typed, with no paste reassembly
set -g paste-detection off
```

You can paste using:

* **Ctrl+Shift+V** (Windows Terminal default paste shortcut)
* **Right click** (paste in most terminals)
* **Prefix + ]** (psmux paste from buffer)
* **`psmux send-keys C-v`** from another terminal

### Live Preview in Choosers

`choose-session` (prefix + s) and `choose-tree` (prefix + w) include a live preview pane that mirrors the selected session or window in real time. By default it is hidden and you press `p` to toggle it. To make it visible by default:

```tmux
# Open all choosers with the preview pane already visible
set -g choose-tree-preview on
```

You can still press `p` inside the chooser to hide it for the current session. The setting is read once when the chooser opens, so changes to the option take effect immediately on the next open. See [preview.md](preview.md) for the full feature documentation.

### Bold Is Bright (color rendering)

Many terminals, including Windows Terminal, render bold text in one of the 16 basic ANSI colors as the brighter variant of that color. This is the common "bold is bright" behavior, and a bare shell gets it because it emits the standard SGR codes (`ESC[32m` for green, brightened by `ESC[1m`).

psmux renders its screen through ratatui and crossterm, and crossterm serializes all 16 basic colors as the 256-indexed form (`ESC[38;5;N`) instead of the standard `30`-`37` codes. Windows Terminal only applies "bold is bright" to the standard codes, not the 256-indexed form, so colored bold text like PowerShell's `$PSStyle` output looked muted with a heavier font ([#425](https://github.com/psmux/psmux/issues/425)). psmux rewrites those basic-color sequences back to the standard codes so bold renders bright, exactly matching a bare shell. This is on by default.

```tmux
# Default: basic colors get "bold is bright" (matches a bare shell)
set -g bold-is-bright on

# Opt out: pass crossterm output through untouched
set -g bold-is-bright off
```

There is one tradeoff. crossterm collapses a basic color (`ESC[32m`) and an explicit 256-indexed low color (`ESC[38;5;2m`) into the identical bytes, so the rewrite cannot tell them apart and brightens both. If a program you use deliberately emits the 256-indexed colors 0 through 15 and you need them to stay exactly as sent, set `bold-is-bright off`. With it off, both basic and explicit 256-indexed low colors are byte-accurate, and you give up "bold is bright" on the basic colors. This is the inherent limitation of crossterm's lossy encoding; real tmux does not have it because it never collapses the two forms.

The option applies from config, at runtime, and reports through `show-options` and `#{bold-is-bright}`:

```powershell
psmux set-option -g bold-is-bright off
psmux show-options -g bold-is-bright
psmux display-message -p '#{bold-is-bright}'
```

### Alternate Screen

Full screen programs (`nvim`, `less`, `htop`) switch the terminal to the alternate screen with DEC private mode 47 or 1049, draw over it, and switch back on exit. That is why your scrollback is untouched after you quit them. psmux honours this by default.

Setting `alternate-screen off` makes psmux ignore the switch, so everything those programs draw goes into the normal buffer and stays in the scrollback after they exit:

```tmux
# Default: full screen apps get their own screen and leave no trace
set -g alternate-screen on

# Keep full screen output in the scrollback instead
set -g alternate-screen off
```

The flag lives in each pane's terminal parser, and psmux patches live panes and the warm pane when you change it, so the new value applies immediately without restarting anything.

On Windows 10 (builds before 22000) the inbox `conhost.exe` keeps the switch to itself: it never passes DEC private mode 1049 on to psmux, it draws the program's alternate screen as an ordinary repaint, and it repaints the normal screen over it when the program leaves. psmux never sees the alternate screen there, so `#{alternate_on}` stays 0 and `alternate-screen off` has nothing to ignore: what the program drew does not stay in the scrollback either way. A console host that passes the switch on, an OpenConsole through `PSMUX_CONPTY_DIR`, behaves as on Windows 11 (see [The Console Host Seam](diagnostics.md#the-console-host-seam)).

### Session Groups

A session group is a name shared by several sessions. psmux exposes the membership through format variables so a status bar or a script can tell grouped sessions apart:

```tmux
# Join this session to the "work" group
set -g session-group work

# Leave the group again
set -g session-group none
```

The group can also be named when the server is spawned:

```powershell
psmux server -g work
```

`new-session -t` makes the new session join a group, decided as tmux decides it (cmd-new-session.c): when the target session is in a group, the new session joins that group; when it is in none, the group is named after the target and the target joins it too; when no session has that name, the new session joins the group of that name. The sessions of a group do not share windows as tmux's grouped sessions do.

```powershell
psmux new-session -d -s a
psmux new-session -d -s b -t a   # a and b are both in the group "a"
```

Grouped state is readable from any format string:

```powershell
psmux display-message -p '#{session_group} #{session_grouped} #{session_group_size}'
```

### Command Aliases

`command-alias` defines your own short name for a command. As in tmux it is an array option, one alias per element:

```tmux
# "dev" now means "split-window -h"
set -s command-alias[100] 'dev=split-window -h'

bind-key D dev
```

The words after an alias go on the end of its command, so `dev -d` runs `split-window -h -d`. The command is parsed like any other command line, so quotes and `;` work: `set -s command-alias[101] 'two=split-window ; select-layout tiled'`. An alias is expanded once; an alias named inside another alias's command is not expanded again.

An alias resolves from the command line (`psmux dev`), a key binding, the command prompt, a hook, `source-file`, `run-shell` and control mode.

- `set -s command-alias 'dev=...'` without an index replaces the whole array, as in tmux: the value is split on `,` and the pieces become elements 0, 1 and so on. Two plain `set` lines therefore keep only the second; give each alias an index, or add it with `-a`.
- `-a` without an index adds an element at the lowest free index. `-a` on `command-alias[N]` adds text to the end of that element.
- `-u command-alias[N]` removes one element and the others keep their indexes; `-u command-alias` puts the default array back, as tmux does for a global option. `set -s command-alias ''` empties it.
- `show -s command-alias` lists them as `command-alias[N] value`, and `#{command-alias}` is every element joined with a space.
- An element can be keyed by a name instead of a number, as in tmux 3.8: `set -s command-alias[dev] 'dev=split-window -h'` keeps your alias apart from the numbered defaults. A key of digits only is a number (`[007]` is `[7]`). `show` lists the numbered elements first, then the named ones in byte order, and `-a` without an index still takes the lowest free number. Every array option takes a name the same way (`terminal-overrides[mine]`); a named `status-format` element draws no line, as the status lines are read by number.
- Only the array options and the hooks have elements. On any other option, `@` options included, `set` refuses an index with `not an array: status-left[0]` (with `-q` too) and sets nothing, as tmux does, while `show -g 'status-left[0]'` and `#{status-left[0]}` read the option itself. An index tmux cannot read (`status-left[]`, `status-left[0]x`) is an invalid option on every option.

> **Note:** the command line asks the server for an alias only when the name is not a psmux command, so an alias named after a real command (`ls`) works from a key binding or the prompt but not as `psmux ls`. A server starts with tmux's default aliases as elements 0 to 5: `split-pane=split-window`, `splitp=split-window`, `server-info=show-messages -JT`, `info=show-messages -JT`, `choose-window=choose-tree -w` and `choose-session=choose-tree -s`. A plain `set` replaces them along with the rest, so add your own aliases at an index of their own or with `-a`; `set -su command-alias` puts the defaults back.

### Command Chaining

psmux supports tmux-style command chaining with the `;` operator. Multiple commands on a single line are executed sequentially:

```tmux
# Split and move focus in one binding
bind-key M-s split-window -h \; select-pane -L

# Create a development layout
bind-key D split-window -v -p 30 \; split-window -h \; select-pane -t 0
```

Each command ends at a newline or a `;`, in a config file as at the command prompt, so `set -g @a on ; set -g @b on` sets both. A `;` inside quotes, inside a `{ }` block or after a `#` that starts a comment is not a separator. Write `\;` where the semicolon has to stay inside a command's arguments, which is how a key binding holds a list of commands, as above. A plain `;` ends the `bind-key` itself: `bind-key x split-window ; select-pane -L` binds `split-window` and runs `select-pane -L` at once, as in tmux.

### Case-Sensitive Key Bindings

psmux distinguishes between lowercase and uppercase letters in key bindings, matching tmux behavior:

```tmux
# These are two different bindings:
bind-key t clock-mode           # Prefix + t (lowercase)
bind-key T choose-tree          # Prefix + Shift+T (uppercase)

# Uppercase bindings for plugin managers
bind-key I run-shell '~/.psmux/plugins/ppm/scripts/install_plugins.ps1'
bind-key U run-shell '~/.psmux/plugins/ppm/scripts/update_plugins.ps1'
```

### Ctrl+Space as Prefix

Multi-character key names like `Space`, `Enter`, `Tab`, and `Escape` are fully supported in prefix configuration:

```tmux
set -g prefix C-Space
unbind-key C-b
bind-key C-Space send-prefix
```

### psmux Extensions (Windows-specific)

| Option | Type | Default | Description |
|--------|------|---------|-------------|
| `prediction-dimming` | Bool | `off` | Dim predictive/speculative text |
| `cursor-style` | Str | `default` | The cursor shape psmux asks the terminal for. `block`, `underline` and `bar` are steady; `blinking-block`, `blinking-underline` and `blinking-bar` blink; `default` asks for no shape at all. See [Cursor](#cursor) |
| `cursor-blink` | Bool | `off` | Adds or removes the blink of the shape above: `on` makes a steady shape blink, `off` stops a blinking one. Set on its own, with no shape named, it asks the terminal for the blink alone and leaves the shape as it was. See [Cursor](#cursor) |
| `env-shim` | Bool | `on` | Inject Unix-compatible `env` function in PowerShell panes |
| `claude-code-fix-tty` | Bool | `on` | Patch Node.js process.stdout.isTTY for Claude Code |
| `claude-code-force-interactive` | Bool | `on` | Set CLAUDE_CODE_FORCE_INTERACTIVE=1 in panes |
| `@heal-crashed-panes` | Bool | `off` | Respawn a pane whose shell exits within a short grace window of being spawned, instead of closing the window. Only needed where PowerShell's non-PSReadLine fallback reader dies on its first ConPTY read |

`bold-is-bright` and `paste-detection` are psmux extensions too, but they are defined once in
[All Set Options](#all-set-options) rather than repeated here. Their behaviour is explained in
[Bold Is Bright](#bold-is-bright-color-rendering) and
[Paste Detection](#paste-detection-ctrlv-passthrough).

### Process Priority

Windows gives its foreground scheduling boost to whichever process owns the foreground window. The
psmux server owns no window at all, and the attach client draws inside a console window that the
terminal host owns, so neither of them ever receives that boost. On an idle or lightly loaded
machine this costs nothing. On a heavily oversubscribed one it means your keystrokes queue behind
every compute job on the box, and typing starts to lag.

`priority` sets the scheduling class of psmux's **own** processes, and nothing else:

```tmux
# Default: a small boost, enough to stay ahead of background compute
set -g priority above-normal

# Turn the boost off entirely
set -g priority normal

# For a machine you deliberately oversubscribe. Use sparingly
set -g priority high
```

Any other value is refused: `set -g priority realtime` exits nonzero with a message and leaves the
class where it was. Realtime is not offered at all, because a process at that class outranks most of
the kernel's own threads.

**What it applies to, exactly:**

| | |
|---|---|
| The server process | Immediately, the moment the option is set, and again at every server startup |
| The attach client | At client startup, from `PSMUX_PRIORITY` or from a `priority` line in your config file |
| A warm standby server | At its own startup, so a session that claims one gets the configured class |
| Pane shells and your programs | **Never.** A Windows child created with no explicit class flag gets `NORMAL_PRIORITY_CLASS` regardless of its parent, so nothing you run inside a pane is raised |

Two things it does not do. A `set -g priority` issued in one session does not reach a warm standby
that is already parked in the pool, and it does not retroactively change a client that is already
attached; both pick the value up the next time they start. And an already running client keeps its
class for its whole life, so use `PSMUX_PRIORITY` or a config file line if you want every client to
agree.

`PSMUX_PRIORITY` overrides the option, for both processes. That ordering is deliberate: it is the
escape hatch that lets you climb out of a configured value from the shell you start psmux in,
without editing a file. `show-options -g priority` always reports what the process is **actually**
running at, so if the environment won you will see the environment's value there.

```powershell
# This shell only
$env:PSMUX_PRIORITY = "normal"
psmux
```

Setting the class can be refused by a restricted token or by a job object that caps it. psmux treats
that as nothing to report: it carries on at whatever class it already had rather than failing to
start.

For reference, tmux has no equivalent option. It never sets a scheduling priority anywhere in its
source, because the Linux scheduler already favours a process that spends its life blocked on a
read. This is a Windows specific extension rather than a parity feature.

### Style Value Grammar

Every `*-style` option and every inline `#[...]` block in a format string uses the same comma separated grammar:

```tmux
set -g status-style "fg=white,bg=colour236,bold"
set -g status-left "#[fg=green,bold]#S#[default] "
```

**Colours.** `default` and `terminal` (both mean the terminal's own default), `black`, `red`, `green`, `yellow`, `blue`, `magenta`, `cyan`, `white`, the bright variants (`brightblack` through `brightwhite`, also spelled `bright-black`), `colour0` to `colour255` (the American spelling `color0` works too), `#RRGGBB`, `idx:N`, and `rgb:R,G,B`.

**Attributes.** `bold`, `dim`, `italics` (also `italic`), `underscore` (also `underline`), `double-underscore`, `curly-underscore`, `dotted-underscore`, `dashed-underscore`, `blink`, `reverse`, `hidden`, `strikethrough`.

**Underscore colour.** `us=colour` sets the colour of the underline on its own, separate from `fg=`:

```tmux
set -g message-style "curly-underscore,us=red"
```

The styled underscores and `us=` need a terminal that understands the SGR 4 subparameter forms (`4:2` through `4:5`) and SGR 58. Windows Terminal, WezTerm and kitty all do; a terminal that does not falls back to a plain underline.

**Negations.** Each attribute has a matching keyword that removes it again: `nobold`, `nodim`, `noitalics`, `nounderscore` (also `nounderline`, and it clears the styled underscores too), `noblink`, `noreverse`, `nohidden`, `nostrikethrough`. These matter inside a format string, where a later `#[...]` block builds on the style already in effect rather than starting from nothing:

```tmux
# Bold for the session name, then drop bold only, keeping the colour
set -g status-left "#[fg=cyan,bold]#S#[nobold] #{pane_current_command}"
```

**Reset.** `default` or `none` returns to the base style of whatever is being drawn.

**Style stack.** `push-default` saves the style in effect, and `pop-default` restores the most recently saved one. Use them to make a temporary change without having to spell out how to undo it:

```tmux
# Save the bar style, highlight the window list, then restore exactly what was there
set -g status-left "#[push-default]#[fg=black,bg=yellow] #S #[pop-default] ready"
```

A `pop-default` with nothing on the stack falls back to the base style, so an unbalanced format degrades instead of breaking.

`fill`, `align=...`, `list=...`, `nolist`, `range=...` and `norange` are accepted for tmux compatibility and are handled by the status bar layout code rather than by the style parser.

## Configuration File Conditionals

Config files support tmux's `%if` directives, so one file can serve several machines. Conditions are ordinary format strings, which means anything you can write inside `#{...}` can drive a branch. A condition is true when it expands to something that is neither empty nor `0`.

```tmux
# A hidden variable. Later config lines can reference it as $THEME or ${THEME},
# and format strings (including %if conditions) can read it as #{THEME}.
%hidden THEME=dark
%hidden ACCENT=cyan

%if "#{==:#{THEME},dark}"
  set -g status-style "bg=colour236,fg=colour250"
  set -g pane-active-border-style "fg=$ACCENT"
%elif "#{==:#{THEME},light}"
  set -g status-style "bg=colour253,fg=black"
  set -g pane-active-border-style "fg=blue"
%else
  set -g status-style "bg=green,fg=black"
%endif

# Conditions can read your own user options, and blocks nest
set -g @work-machine yes

%if "#{==:#{@work-machine},yes}"
  set -g status-right "#{@work-machine} %H:%M"
  %if "#{mouse}"
    set -g pwsh-mouse-selection on
  %endif
%endif
```

The directives:

| Directive | Effect |
|---|---|
| `%if <condition>` | Open a block. Lines inside it run only when the condition is true |
| `%elif <condition>` | Try another condition, but only if no earlier branch in this block matched |
| `%else` | Run when no earlier branch matched |
| `%endif` | Close the innermost block |
| `%hidden NAME=value` | Define `NAME` for the rest of the config, and for panes spawned from this session |

Notes:

- Blocks nest. An inner `%if` inside a branch that was skipped is skipped as a whole, so you never get a partly applied inner block.
- The condition may be quoted with single or double quotes; the quotes are stripped before it is expanded.
- Only the first matching branch runs. Once one has, later `%elif` and `%else` branches are skipped.
- `%hidden` assignments inside a skipped branch are not applied.
- The two ways to read a `%hidden` variable are not interchangeable. `$NAME` and `${NAME}` are substituted only on ordinary config lines, so they do **not** work inside a `%if` condition. Use the format form `#{NAME}` there, which resolves through the same session environment.
- `%hidden` writes a hidden entry into the global environment, as tmux does: it is usable as `$NAME` and `#{NAME}`, it is listed only by `show-environment -gh`, and it is never passed to new panes.

## Accepted but Not Functional

These options parse cleanly, survive `show-options`, and do absolutely nothing. They exist so that an
imported `.tmux.conf` loads without errors. They are listed here so you do not spend time debugging a
setting that was never wired up.

| Option | Status |
|---|---|
| `lock-after-time` | Accepted and stored. Session locking is not implemented, so the timer never runs. `lock-client`, `lock-server` and `lock-session` exist as commands but nothing locks on a timer |
| `lock-command` | Accepted and stored. Never read, for the same reason |

Setting any of these produces no warning, because the values are stored verbatim in the user options
map instead of being validated against a known option. For most of them `show-options` will read the
value back to you unchanged, and that is the trap: a value that round-trips is not evidence that it
took effect.

## Environment Variables

Most of psmux is configured with options, not environment variables. The variables below exist either
because the setting has to be known before a config file is read, or because it is a per shell escape
hatch you want for one invocation rather than forever.

### Startup and session selection

| Variable | Effect |
|---|---|
| `PSMUX_CONFIG_FILE` | Replaces the config file search entirely. Set for you by `psmux -f <file>`. A leading `~` is expanded |
| `PSMUX_DATA_DIR` | Absolute path of the directory that holds the server registry (`.port`, `.key`, `.sid`, `.pid` files), logs and other runtime state, instead of `~\.psmux`. Two data directories are fully independent: each has its own single server guard, so both can hold a session of the same name, including the `__warm__` standby. Must be absolute and non empty |
| `PSMUX_DEFAULT_SESSION` | Session name used when nothing else determines one |
| `PSMUX_CLAUDE_COMPAT` | `0` (or `off`, `false`, `no`) stops psmux answering `/bin/sh` to Claude Code's own `show-options -gv default-shell` check, so its teammates run in process again. Default on; see [Claude Code](claude-code.md#the-default-shell-check-claude-code-21346-and-later) |
| `PSMUX_SESSION_NAME` | Target session for a bare `psmux` or a control mode invocation. psmux also sets this itself when it spawns |
| `PSMUX_TARGET_SESSION` | Session that CLI commands address when you give no `-t`. Exported into panes, which is how a command run inside a pane knows where it is |
| `PSMUX_TARGET_FULL` | The full `session:window.pane` target string for CLI commands. Set by the global `-t` parse |
| `PSMUX_ALLOW_NESTING` | Set to `1` to permit running psmux inside a psmux pane. Without it the nesting guard refuses, because a nested client would fight the outer one for the console |
| `PSMUX_REMOTE_ATTACH` | Marks the invocation as a remote attach, which skips the bare invocation session bootstrap |
| `PSMUX_ACTIVE` | Set to `1` on a client process to mark that it owns the console. This is what the nesting guard reads |
| `PSMUX_SWITCH_TO` | Handshake variable carrying the session name across a `switch-client` |
| `PSMUX_CLIENT_LAST_SESSION` | Handshake variable set by `switch-client` with the session the client is leaving, so `switch-client -l` returns to a session this client actually visited |
| `PSMUX_SESSION_DISPLAY_NAME` | The session name as you typed it, kept alongside the on disk `<namespace>__<session>` spelling that `-L` produces, so error messages show the name you used |
| `PSMUX_NO_WARM` | Set to `1` to disable warm pane and warm server pre-spawning. Equivalent to `set -g warm off`. See [warm-sessions.md](warm-sessions.md) |
| `PSMUX_PRIORITY` | Scheduling class for the psmux server and client processes: `normal`, `above-normal` or `high`. Overrides the `priority` option, so it is the per shell way out of a configured value. An unrecognised value is reported and ignored. See [Process Priority](#process-priority) |

### Appearance and rendering

| Variable | Effect |
|---|---|
| `PSMUX_CURSOR_STYLE` | Cursor shape: `bar`, `block`, `underline`, or `default`. Normally set for you by `set -g cursor-style` |
| `PSMUX_CURSOR_BLINK` | Cursor blink. `1`, `on` or `true` enables it, anything else disables it, and leaving it unset is not the same as `0`: see `cursor-blink` above. Normally set for you by `set -g cursor-blink` |
| `PSMUX_DIM_PREDICTIONS` | Dim PSReadLine prediction text for this shell only. The option form is `prediction-dimming` |
| `PSMUX_HOST_COLORS` | Supplies the host terminal's palette so psmux can answer OSC 4, 10 and 11 colour queries. psmux normally queries the host itself; set this when the host misreports or when the query cannot run |
| `PSMUX_XTVERSION_NAME` | The terminal name psmux reports when a pane asks XTVERSION (`ESC [ > q`). Defaults to `tmux`, matching the identity a pane already sees in `$TMUX` and in the first line of `psmux -V`. Set it to `psmux` to be announced under psmux's own name |

### Windows and transport escape hatches

| Variable | Effect |
|---|---|
| `PSMUX_NO_PASSTHROUGH` | Set to `1` to disable the experimental ConPTY passthrough flag on Windows build 22621 and newer. Use this if pane creation fails with `ERROR_INVALID_PARAMETER` |
| `PSMUX_CONPTY_DIR` | Point at a directory holding a `conpty.dll` and the `OpenConsole.exe` beside it, and every pane is hosted by that console host instead of the inbox `conhost.exe`. psmux ships neither file and loads nothing unless you name the directory. A directory that does not exist, or a DLL that will not load, falls back to the system ConPTY with a logged reason. This is an escape hatch for a host whose inbox console has a defect you cannot otherwise get around, and it has costs of its own: see the console host seam in `docs/diagnostics.md` for the measurements. The host is chosen once per server, so a new session takes the value from the shell that creates it: a standby server started with a different value is not claimed, and the session starts cold instead |
| `PSMUX_PIPE_VT` | Forces pipe mode VT handling for Cygwin and MSYS style PTYs. `1` forces it on, `0` forces it off. Left unset, psmux detects the pipe itself |
| `PSMUX_BARE_ENV` | Spawn panes with a bare environment instead of inheriting yours. Useful when a broken inherited variable stops shells from starting |
| `PSMUX_FORCE_MOUSE` | Overrides the ConPTY mouse safety gate. On Windows builds below 22523 psmux refuses to enable mouse reporting, because on Windows 10 era conhost the first click could fast fail the console host and take the pane down with it. Some later builds under that threshold, Windows Server 2022 (20348) among them, handle mouse perfectly well but still need psmux to write the enable sequence itself. Set to `1` there to get the mouse back. Set to `0` to force it off on a newer build whose console host misbehaves. Accepts `1`, `on`, `true`, `yes` and their negatives. If your session dies the moment you click, unset it |
| `PSMUX_FORCE_WHEEL` | Set to `1` to forward the wheel into every pane on this server regardless of whether its application registered for the mouse. This is the server wide last resort; prefer the pane scoped `set-option -p -t %N @mouse-force on`, which is the scope the decision belongs at. psmux normally forwards only to a pane that asked, and it now keeps that authorization for as long as the process that earned it is alive, so a `node` child entering raw mode no longer takes it away. Reach for this only when an application registers through neither channel psmux can see and the wheel is dead in the pane from its first instant. Leave it unset if you run programs that do not read the mouse: they receive the report as literal keystrokes, which is what the gate exists to prevent. Accepts `1`, `on`, `true`, `yes`; anything else keeps the gate |

### Set inside panes by psmux

These are exported into every pane, so scripts can detect that they are running under psmux and where:

| Variable | Effect |
|---|---|
| `TMUX` | Socket path and server info, for tmux compatibility. This is what most tools check |
| `TMUX_PANE` | Current pane id (`%0`, `%1`, and so on) |
| `PSMUX_SESSION` | Current session name |
| `PSMUX_POPUP` | Set to `1` on the child of a `display-popup`, so the nesting guard does not mistake it for a pane and a popup can run `psmux` commands |

Setting a variable for one shell, or for good:

```powershell
# This shell only
$env:PSMUX_NO_WARM = "1"
psmux

# Every future shell
setx PSMUX_NO_WARM 1
```

> **Note:** psmux also has a set of `PSMUX_*_DEBUG` logging variables. They are documented in
> [diagnostics.md](diagnostics.md) rather than here, because they are for reporting a problem rather
> than for configuring psmux.

## Managing Environment Variables

Use `set-environment` to set env vars that are inherited by newly created panes:

```powershell
# Set a global env var (inherited by all new panes)
psmux set-environment -g EDITOR vim

# Set a session-scoped env var
psmux set-environment MY_VAR value

# Unset an env var
psmux set-environment -gu MY_VAR

# Keep a variable OUT of new panes, even one the server inherited
psmux set-environment -r MY_VAR

# Show the session environment, the global one, or one variable
psmux show-environment
psmux show-environment -g
psmux show-environment MY_VAR      # MY_VAR=value, -MY_VAR, or "unknown variable: MY_VAR" (exit 1)
psmux show-environment -s          # shell syntax: NAME="value"; export NAME;
```

As in tmux there are two scopes. The global environment (`-g`) is the server's start environment (the environment of the shell that started the session) plus anything set with `-g`; the session environment holds what was set without `-g`, and `new-session -e`. A new pane gets the global environment with the session one laid over it, without names removed by `-r` or marked hidden with `-h`. Because psmux runs one server per session, "global" means global to that session's server, so `set-environment -g` affects the session it is sent to rather than every session.

Environment variables set this way are injected at the process level when new panes spawn, so they are completely invisible (no commands echoed in the shell).

## PSReadLine Predictions (Intellisense / Autocompletion)

By default, psmux disables PSReadLine inline predictions (the grayed-out autocompletion/intellisense suggestions that appear as you type) to avoid additional unexpected bugs caused by the interaction between predictions and ConPTY. This means `PredictionSource` defaults to `None` inside psmux, even if your profile sets it to `HistoryAndPlugin` ([#150](https://github.com/psmux/psmux/issues/150)).

If enough people test predictions and the community supports enabling them by default, this will be changed in a future release.

To preserve your prediction/autocompletion settings, enable `allow-predictions`:

```tmux
set -g allow-predictions on
```

With this enabled:
- If your profile sets `PredictionSource`, psmux respects your choice
- If your profile does not set it, psmux restores the system default (typically `HistoryAndPlugin`)

## Prediction Dimming

Prediction dimming is off by default. If you want psmux to dim predictive/speculative text (e.g. shell autosuggestions), you can enable it in `~/.psmux.conf`:

```tmux
set -g prediction-dimming on
```

You can also enable it for the current shell only:

```powershell
$env:PSMUX_DIM_PREDICTIONS = "1"
psmux
```

To make it persistent for new shells:

```powershell
setx PSMUX_DIM_PREDICTIONS 1
```

## Reloading Configuration at Runtime

You can reload your config file without restarting psmux. From the command prompt (`Prefix + :`), run:

```tmux
source-file ~/.psmux.conf
```

Or from outside psmux:

```powershell
psmux source-file ~/.psmux.conf
```

This re-executes every line in the config file, applying any changes to options, key bindings, hooks, and styles immediately.

### What source-file does to key bindings

Like tmux, `source-file` only runs the file's commands: bindings made before it stay. A `bind` typed at
the CLI survives, and files sourced one after another (a plugin manager's, for example) all keep
their bindings.

The file's commands run in order, each once the one before it has finished, as tmux runs them: a
`split-window` after a `new-window` splits the new window. The options and bindings before the file's
first command apply at once; everything from that command on waits its turn. `psmux source-file`
returns once the commands have run and prints what they print. Every problem in the file is an
error, as in tmux: a command that fails, a nested file that cannot be read, an unknown option or a
bad value. `source-file` prints each on stderr and exits 1, and the rest of the file still runs.
With `-q`, a file that does not exist is skipped without a word.

`source-file` takes one or more paths, as tmux does, and reads them in the order given:
`source-file ~/.psmux.conf ~/.psmux.local.conf`. Quote a path that has a space in it. A path that
cannot be read is reported and the others are still read. An older line that names one file with
spaces and no quotes, such as `source-file C:\Users\Ann Lee\x.conf`, still reads that file.

A file may source other files, and a path may be a glob. A nested file's commands run where its
`source-file` line stands, before the rest of the outer file, down to 50 levels as in tmux (deeper
is `too many nested files`). A file that would source a file already being sourced, itself or one
further out, is an error. When the `source-file` line always runs, `source-file` refuses the whole
file before any of its lines take effect; one in a key binding, a `%if` block or an `if-shell` block
is checked only if and when it runs, so a reload key such as `bind r { source-file ~/.tmux.conf }` is
fine. tmux has no such check and runs a self-sourcing file until the nesting limit.

One deliberate difference from tmux: sourcing the config file the server **started with** (the `-f`
file or `PSMUX_CONFIG_FILE`, otherwise the first of `~/.psmux.conf`, `~/.psmuxrc`, `~/.tmux.conf`,
`~/.config/psmux/psmux.conf` that existed) is a reload, and it starts from the default bindings. The
reason is [#195](https://github.com/psmux/psmux/issues/195): a config that stops saying `unbind-key -a`
gets the default bindings back when it is reloaded. tmux keeps them unbound until the server restarts.
The comparison ignores case and slash direction, so `source-file ~/.PSMUX.conf` is the same reload.
Because the reload starts from the defaults, bindings made outside the config (at the CLI, or by a
file the config does not source) are dropped by it; re-source those files from the config if you want
them to survive a reload.

## Window and Pane Numbering

By default, windows and panes are numbered starting from 0. You can change the starting index for both:

```tmux
# Start window numbering at 1
set -g base-index 1

# Start pane numbering at 1
set -g pane-base-index 1
```

The `pane-base-index` setting affects:

- **Display Panes overlay** (`Prefix + q`): The numbers shown on each pane start from your configured base index
- **Pane targets**: When referencing panes by number (e.g. `select-pane -t 1`), numbering follows your base index
- **Format variables**: `#{pane_index}` reflects the base index setting
- **Status bar and border labels**: Pane numbers in format strings use the configured base

A common setup for both windows and panes to start at 1:

```tmux
set -g base-index 1
set -g pane-base-index 1
```

## Display Panes Overlay

Press `Prefix + q` to show numbered overlays on each pane. While the overlay is visible, press any displayed number key to jump to that pane. The overlay auto-dismisses after `display-panes-time` milliseconds (default: 1000ms).

```tmux
# Show pane numbers for 3 seconds
set -g display-panes-time 3000
```

The numbers shown respect your `pane-base-index` setting. For example, with `pane-base-index 1`, three panes show as 1, 2, 3 instead of 0, 1, 2.

You can also trigger this overlay from the command line:

```powershell
psmux display-panes
```

## Split Window Options

When splitting panes, you can control the size and starting directory of the new pane:

```tmux
# Split vertically, new pane takes 30% of the space
split-window -v -p 30

# Split horizontally, new pane takes 70% of the space
split-window -h -p 70

# Split and start in a specific directory
split-window -v -c "C:\Projects\myapp"

# Split and start in the current pane's directory
split-window -h -c "#{pane_current_path}"

# Split and run a specific command
split-window -v -- python
```

These flags also work when creating new windows:

```tmux
# New window with a specific name
new-window -n "logs"

# New window in a specific directory
new-window -c "C:\Projects"

# New window running a specific command with a name
new-window -n "build" -- cargo build --watch
```

When you set a window name with `-n`, the `automatic-rename` flag is turned off for that window so psmux does not overwrite your chosen name with the foreground process name. To re-enable automatic renaming for that window:

```tmux
set-option -w automatic-rename on
```

## Detach and Exit Policies

Control what happens when clients disconnect or all windows close:

```tmux
# Exit the server when no clients are attached (default: off)
set -g destroy-unattached on

# Exit the server when the last window/session closes (default: on)
set -g exit-empty on
```

With `destroy-unattached on`, the server process terminates as soon as the last client detaches. This is useful for single-use sessions.

With `exit-empty off`, an empty server stays alive. The tmux idiom for holding a private server before it has a session works as it does in tmux:

```powershell
psmux -S $sock start-server ';' set-option -g exit-empty off
psmux -S $sock display-message -p "#{socket_path}`t#{pid}"   # answers before any session exists
psmux -S $sock new-session -d -s work                        # lands in that same server process
```

psmux keeps one process per session, so its empty server is the namespace's standby server, made visible while it is unclaimed with `exit-empty off`. The first `new-session` in that namespace becomes that process, whatever flags it carries (`-f` is ignored, as tmux ignores it for a running server). With `exit-empty on` (the default), a plain `start-server` leaves nothing to query, as in tmux, where the server exits at once. Unlike tmux, killing the last session of a namespace still ends that session's process even with `exit-empty off`. The shared server (`PSMUX_SERVER_MODE`) also exits when its last session ends, whatever `exit-empty` says, for now (#897).

## Dead Panes and Respawn

When a process inside a pane exits, the pane normally closes. To keep the pane visible after its process exits:

```tmux
set -g remain-on-exit on
```

A pane with a dead process shows its last output and can be respawned:

```powershell
# Restart the default shell in the pane
psmux respawn-pane

# Kill any remaining process and restart
psmux respawn-pane -k

# Respawn in a different directory
psmux respawn-pane -c "C:\Projects"

# Respawn with a specific command
psmux respawn-pane -- python app.py

# Give the new process extra environment (repeatable, this process only)
psmux respawn-pane -k -e AGENT_ID=bob -e ROLE=review -- claude
```

This is useful for monitoring: if a long-running process crashes, you can see its final output and restart it without losing the pane layout.

A respawn behaves like tmux's: the pane keeps its id and its scrollback history, so the new process starts below everything its predecessor printed (`capture-pane -S -` and copy mode still reach it). The rows that were on screen when the old process died are cleared rather than moved into history, the cursor goes back to the top left, copy mode is left, and a process that died on the alternate screen leaves the pane on the normal one. Use `clear-history` after the respawn when you want a clean slate.

### Background Processes and `@kill-descendants`

On Unix, tmux relies on the kernel's SIGHUP delivery when a pane's terminal closes, so a process that was deliberately detached (for example with `nohup`) survives its pane. Windows has no SIGHUP and no pty process groups, so psmux instead walks the pane's process tree. By default, when a pane's shell exits on its own, psmux terminates any child processes the shell left behind (for example something launched with `Start-Process`), because otherwise those processes and their `conhost.exe` hosts accumulate invisibly and can exhaust the desktop heap.

If you intentionally launch background processes from a pane and want them to outlive the shell, opt out (psmux extension):

```tmux
# Let background children survive when their pane's shell exits on its own
set -g @kill-descendants off
```

Notes:

- This only affects panes whose shell exits on its own. Explicit `kill-pane`, `kill-window`, `kill-session` and `kill-server` always terminate the pane's full process tree.
- It works the same whatever the pane's shell is (Windows PowerShell, or pwsh from the Store or an MSI). Up to psmux 3.4.0 it only worked from the Store pwsh: from any other shell the background children were ended anyway.
- When the server itself goes away without a clean shutdown (it crashes, or is ended with Task Manager), psmux cannot run any code, so each pane's process tree ends with it, like a tmux server's panes getting SIGHUP. A program a pane started with `Start-Process` is part of that tree from Windows PowerShell and from an MSI pwsh, whatever `@kill-descendants` says. From the Store pwsh it is not: Windows starts it outside the pane's process tree, so it keeps running. A program that has to outlive a crashed server should be started detached on purpose, for example as a scheduled task or a service.
- With `remain-on-exit on` the pane is kept instead of pruned, so no sweep happens either way until the pane is actually closed.
- Recognized off values: `off`, `0`, `false`, `no`. Anything else, including unset, keeps the sweep enabled.

## Session Environment Variables

You can set environment variables at the session or global level that get inherited by all new panes:

```powershell
# Set a global env var (all new panes in all sessions inherit this)
psmux set-environment -g EDITOR vim

# Set a session-scoped env var
psmux set-environment MY_VAR value

# Unset a global env var
psmux set-environment -gu MY_VAR

# View all environment variables
psmux show-environment
psmux show-environment -g
```

You can also pass environment variables when creating a new session:

```powershell
# Create a session with custom environment
psmux new-session -s work -e "PROJECT=myapp" -e "ENV=production"
```

### Updating the environment on attach

`update-environment` names the variables psmux copies from a client into the
session environment, at new-session from the client that creates the session
and on every attach from the client that attaches. Each element is a glob
pattern; every variable of the client that matches is copied, and a pattern
that matches nothing records a removal, so new panes do not get a stale value.

The default is tmux 3.8's list without `MSYSTEM`:

```text
DISPLAY KRB5CCNAME SSH_ASKPASS SSH_AUTH_SOCK SSH_AGENT_PID SSH_CONNECTION
WAYLAND_DISPLAY WINDOWID XAUTHORITY XDG_CURRENT_DESKTOP XDG_SESSION_DESKTOP
XDG_SESSION_TYPE
```

`MSYSTEM` is left out on purpose. Git Bash and MSYS2 set it, and psmux clients
attach from mixed shells, so copying it would take `MINGW64` away from an MSYS2
bash pane when you attach from PowerShell, or put it into PowerShell panes when
you attach from Git Bash. Add it back with `set -ga update-environment MSYSTEM`
if you want tmux's list.

It is an array option, as in tmux, and each pattern is an element with its own
index, `update-environment[N]`:

```tmux
set -g update-environment "DISPLAY SSH_AUTH_SOCK"   # replaces the whole array: [0] [1]
set -ga update-environment "MY_TOKEN"               # adds at the lowest free index: [2]
set -g update-environment[10] "PROJECT_*"           # sets one element
set -gu update-environment[0]                       # removes one; the others keep their index
set -gu update-environment                          # back to the default
```

A value is split on space and `,`. The elements are used in index order.
`show-options -g update-environment` prints one `update-environment[N] pattern`
line per element, `-v` the patterns alone, and `#{update-environment}` joins
them with a space.

It is a session option. Without `-g`, `set` writes the session's own array,
which starts empty as tmux's does: `set -a update-environment MY_TOKEN` with
nothing set before gives the session `[0] MY_TOKEN` alone, and the global
patterns are no longer used for it. `set -u update-environment` drops the
session's array, and the global one applies again.

## Status Bar Time Updates

The status bar supports time format variables that update in real time:

```tmux
# Show current time in the status bar (updates every second)
set -g status-right "%H:%M:%S %d-%b-%y"

# Common time format variables:
#   %H   Hour (24-hour, 00-23)
#   %I   Hour (12-hour, 01-12)
#   %M   Minute (00-59)
#   %S   Second (00-59)
#   %p   AM/PM
#   %r   Full time in 12-hour format (e.g. 02:30:45 PM)
#   %R   Hour:Minute in 24-hour format (e.g. 14:30)
#   %d   Day of month (01-31)
#   %b   Abbreviated month name (Jan, Feb, ...)
#   %Y   Full year (2025)
#   %a   Abbreviated weekday (Mon, Tue, ...)
```

Time variables refresh based on the `status-interval` option (default: 15 seconds). For second-level precision, reduce the interval:

```tmux
# Update status bar every second (for live clock)
set -g status-interval 1
```

## PSReadLine ListView

psmux supports PSReadLine's ListView prediction style, which shows a dropdown list of suggestions:

```powershell
# In your PowerShell profile ($PROFILE)
Set-PSReadLineOption -PredictionSource HistoryAndPlugin
Set-PSReadLineOption -PredictionViewStyle ListView
```

For this to work inside psmux, enable `allow-predictions` in your psmux config:

```tmux
set -g allow-predictions on
```

Without `allow-predictions on`, psmux resets PSReadLine's prediction settings during initialization, which disables ListView mode.

## Codepoint widths

Some characters have no single correct display width. Unicode marks a large
group, including box drawing characters, many symbols, and the characters
`tig` draws its commit graph with, as **East Asian Ambiguous**: one column in a
Western context, two in a CJK one.

psmux resolves ambiguous characters to **one** column, which is what tmux does.
If your terminal draws them as two, the two of you disagree about where every
following cell on the line begins, and characters can be left painted on screen
after the text around them is erased.

`codepoint-widths` lets you settle the disagreement. It is a server option, so
it is written with `set -s`, and it takes a comma separated list of overrides:

```tmux
# One codepoint, written in hex
set -s codepoint-widths "U+2502=2"

# A range, inclusive at both ends (note the U+ on BOTH sides)
set -s codepoint-widths "U+2500-U+257F=2"

# A literal character works too
set -s codepoint-widths "|=2"

# Several entries at once
set -s codepoint-widths "U+2500-U+257F=2,U+25CF=2"
```

The width must be `0`, `1` or `2`. An entry that is malformed, out of range, or
names a codepoint that does not exist is ignored, and the remaining entries
still apply.

An override tells psmux how many columns your terminal draws a character in;
it does not change how the terminal draws it. Set a width your terminal does
not use, and psmux and the terminal disagree about where the rest of the line
begins.

On Windows 10 (build 19045) the inbox console host that runs a pane lays the
text out by its own widths first and ends each row it fills with CR LF, so
there an override moves the cells but not the row breaks: 15 `U+4E2D`, two
columns to that host, still break after 10 with `U+4E2D=1`. With
`PSMUX_CONPTY_DIR` the pane runs on OpenConsole, which passes the text on as
written.

It is an array option, as in tmux, and each entry is an element with its own
index, `codepoint-widths[N]`:

```tmux
set -s codepoint-widths "U+2500-U+257F=2"   # replaces the whole array: [0]
set -sa codepoint-widths "U+25CF=2"         # adds at the lowest free index: [1]
set -s codepoint-widths[5] "U+2603=2"       # sets one element
set -su codepoint-widths[0]                 # removes one; the others keep their index
set -su codepoint-widths                    # back to the default (no overrides)
```

The elements are applied in index order, so when two of them name the same
codepoint, the one with the higher index wins. A value is split on `,`, and
psmux trims the spaces around each entry, so `"U+2502=2, U+25CF=2"` keeps both
(tmux keeps the space, and its second entry then sets nothing).

A change takes effect immediately, for text drawn after it. Text already on
screen keeps the width it was drawn with, so redraw the pane or restart the
program to see an override applied to content that is already there.

Read the current value back with:

```powershell
psmux show-options -s codepoint-widths
```

It prints one `codepoint-widths[N] entry` line per element, `-v` prints the
entries alone, one a line, and `#{codepoint-widths}` joins them with a space.

If you are unsure whether your terminal treats a character as one column or
two, print a row of them and see where it wraps: in an 80 column window, 80 of
them filling exactly one line means one column each, and wrapping after 40
means two.

## User keys

`user-keys` gives a name to a key sequence psmux does not know. Element N of
the array is the sequence, and that sequence arriving from the terminal is the
key `UserN` (`User0` to `User1000`), which binds like any other key. This is
the example from the tmux manual:

```tmux
set -s user-keys[0] "\e[5;30012~"
bind User0 resize-pane -L 3
```

A terminal that sends `ESC[5;30012~` for some key (a custom key mapping in
WezTerm, for example) then resizes the pane on `prefix` and that key.

It is a server option, so it is written with `set -s`, and it takes the same
forms as the other array options:

```tmux
set -s user-keys "\e[99~,\eOz"     # replaces the whole array: [0] [1]
set -sa user-keys "\e[98~"         # adds at the lowest free index: [2]
set -s user-keys[10] "\e[97~"      # sets one element
set -su user-keys[0]               # removes one; the others keep their index
set -su user-keys                  # back to the default (no user keys)
```

In a config file, `source-file`, the command prompt or a bound command, the
value reads tmux's escapes the way tmux's own parser does: unquoted and inside
double quotes, `\e` and the octal `\033` are ESC, and `\uXXXX`, `\t`, `\r`,
`\n` and the others mean what they mean in tmux; inside single quotes a
backslash is literal, so `'\e'` stays the two characters. Other options keep a
backslash as written, so Windows paths survive; this one turns the escapes into
the bytes the terminal sends. An argument given on the shell's command line is
taken as it is, as tmux takes it, so from PowerShell write the ESC itself:

```powershell
psmux set -s 'user-keys[0]' "`e[5;30012~"
```

When two elements hold the same sequence, the higher index wins, as in tmux,
and a user key wins over a key psmux knows, so an element can take over a
sequence such as `\e[5;2~` (Shift+PageUp). Only elements numbered 0 to 1000
are read; a named element (`user-keys[mine]`) and an empty one are no key.
A sequence is text, so a byte that is not UTF-8, such as `\377`, cannot be
matched: on the VT route the console host turns every such byte into U+FFFD
before psmux reads it, and the pipe route drops them. An element holding one
is left out, where tmux matches the byte itself.

A `UserN` with no binding sends nothing to the pane, and `send-keys User0`
sends nothing either, both as in tmux. `C-`, `M-` and `S-` work as for other
keys (`bind -n M-User2 ...` for a terminal that sends ESC before the
sequence). `list-keys` prints `User1000` in full, where tmux 3.8 cuts it to
`User100`.

psmux keeps the mouse keys and the user keys as characters near the end of
Supplementary Private Use Area-B, U+10E000 to U+10F068 (the user keys from
U+10EC80). No common icon font draws there: the Nerd Fonts icons are in the
BMP private use area and at U+F0001 to U+F1AF0, and Apple's SF Symbols take
U+100000 to U+1022CF. A character from that range that you type or paste runs
the binding of the key it stands for.

`show-options -s user-keys` prints one `user-keys[N] value` line per element,
with ESC written as `\033`, a backslash doubled, and quoted as tmux quotes it
(`user-keys[0] "\033[5;30012~"`); `-v` prints the bytes as they are.

**The input route matters.** psmux reads user keys where it parses the
terminal's VT input itself: WezTerm, Alacritty, JetBrains terminals, an SSH
session, a pipe such as `ssh -T`, and any host where `PSMUX_VT_INPUT=1` is set
before psmux starts. Windows Terminal and a plain console window take the
console input route instead, and there the console host parses VT input
before psmux reads it. Measured with conhost and OpenConsole, `ESC[5;30012~`
arrives as PageUp with Shift and Alt held, and a sequence the console host
does not know, such as `ESC[99~`, does not arrive at all. So on that route a
user key never comes in, and a binding to it does not run.

To use user keys in Windows Terminal, set `PSMUX_VT_INPUT=1` before psmux
starts (in your PowerShell profile, or in the profile's `environment`
setting) and give the key a `sendInput` action in the `actions` list of
Windows Terminal's `settings.json`:

```json
{ "command": { "action": "sendInput", "input": "\u001b[5;30012~" }, "keys": "ctrl+alt+shift+9" }
```

With VT input on, the console host hands the client the bytes of a
`sendInput` as they were written, and ordinary keys as VT sequences (Up as
`ESC[A`, F1 as `ESC O P`). The cost is the keys plain VT has no form for.
Measured in Windows Terminal 1.24:

| Key | Arrives as | psmux reads |
|-----|------------|-------------|
| Ctrl+Enter | `0x0a` | `C-j`, so with a `C-j` prefix Ctrl+Enter is the prefix |
| Ctrl+Backspace | `0x08` | `C-h` |
| Ctrl+/ | `0x1f` | `C-_` |

Typing, Backspace, function keys, Shift+Tab, Ctrl+Space, Alt+Enter,
Ctrl+Left, completion, the mouse, pasting and IME input came through as on
the console route. To keep the three keys apart, have Windows Terminal send
them in the CSI u form, which psmux reads on the VT route:

| Key | `sendInput` input | psmux reads |
|-----|-------------------|-------------|
| Ctrl+Enter | `\u001b[13;5u` | `C-Enter` |
| Ctrl+Backspace | `\u001b[127;5u` | `C-BSpace` |
| Ctrl+/ | `\u001b[47;5u` | `C-/` |
| Shift+Enter | `\u001b[13;2u` | `S-Enter` |

If you do not use user keys, leave Windows Terminal on the console route,
where every key keeps its modifiers without any of this.

## Terminal overrides

`terminal-overrides` is the tmux option for adjusting what psmux assumes about
the terminal a client is attached from. psmux has no terminfo database: the
client writes VT sequences directly. So of all the capabilities tmux knows,
psmux honours the four that change what the client sends on its own account:

| Capability | Effect |
|---|---|
| `smcup` | Entering the host terminal's alternate screen (`ESC[?1049h`) when a client attaches |
| `rmcup` | Leaving it again (`ESC[?1049l`) when the client detaches or exits |
| `Spb` | The progress indicator of the active pane, see [Progress Indicator](compatibility.md#progress-indicator-osc-94) |
| `Hls` | OSC 8 hyperlinks, see [Hyperlinks and the Terminal](compatibility.md#hyperlinks-and-the-terminal-osc-8) |

Every other capability is accepted, kept, shown by `show-options`, and ignored.

The common use is keeping the client on the host terminal's main screen, for
example an SSH client on a phone where the alternate screen cannot be scrolled:

```tmux
set -ga terminal-overrides ',*:smcup@:rmcup@'
```

With that set the client never sends `ESC[?1049h` or `ESC[?1049l`. Like tmux,
it clears the screen when it starts drawing and again when it detaches, so the
prompt comes back on a clean screen. psmux redraws the screen in place, so
pane output does not pile up in the host terminal's scrollback; use copy mode
for a pane's history.

How entries are read, the same way tmux reads them:

- It is an array option, as in tmux. Each element is `pattern:cap:cap...` and
  has its own index, `terminal-overrides[N]`. `set -g` replaces the whole
  array (split on `,`, spaces kept), `set -ga` adds each element at the lowest
  free index (a leading comma is optional), `set -g terminal-overrides[N]`
  sets one element, `set -gu terminal-overrides[N]` removes one, and
  `set -gu terminal-overrides` puts tmux's default `linux*:AX@` back. psmux
  ignores `AX`, so the default changes nothing here.
- The pattern is matched against the `TERM` of the attaching client with
  shell style wildcards (`*`, `?`, `[...]`). Elements are applied in order, so
  a later element wins over an earlier one.
- `cap@` removes a capability, `cap=value` sets it, and `::` is a literal colon
  inside a field. A capability set to an empty value counts as removed.
- Native Windows consoles usually have no `TERM` at all. An unset `TERM` is
  matched as the empty string, which is what tmux's own client sends, so `*`
  applies to it and a pattern such as `xterm*` does not.

The option is read by the server, from the config file or from a `set` at
runtime, and each client decides when it attaches. A change made while a
client is attached applies from the next attach, except `Spb`, which applies
from the next time the indicator changes, and `Hls`, which applies from the
next frame.

Read it back with:

```powershell
psmux show-options -g terminal-overrides
# terminal-overrides[0] linux*:AX@
# terminal-overrides[1] *:smcup@:rmcup@
```
