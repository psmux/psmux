# tmux Compatibility

psmux is the most tmux-compatible terminal multiplexer on Windows.

## Overview

| Feature | Support |
|---------|---------|
| Commands | **90+** tmux commands implemented. Run `psmux list-commands` for the live list |
| Format variables | **140+** variables with full modifier support |
| Config file | Reads `~/.tmux.conf` directly, including `%if` / `%elif` / `%else` / `%endif` conditionals |
| Key bindings | `bind-key`/`unbind-key` with key tables, case-sensitive |
| Hooks | 30 event hooks (`after-new-window`, `pane-died`, `window-linked`, etc.) with `set-hook`/`show-hooks` |
| Status bar | Full format engine with conditionals, loops, and multi-line support |
| Themes | 20+ style options, 24-bit color, text attributes |
| Layouts | 5 layouts (even-h, even-v, main-h, main-v, tiled) |
| Copy mode | 53 vim keybindings, search, registers, rectangle select |
| Targets | `session:window.pane`, `session:window_name`, `%id`, `@id` syntax |
| `if-shell` / `run-shell` | ✅ Conditional config logic |
| Paste buffers | ✅ Full buffer management |
| Control mode | ✅ `-C` / `-CC` programmatic protocol |
| Popups and menus | ✅ `display-popup`, `display-menu` |
| Interactive choosers | ✅ `choose-tree`, `choose-buffer`, `choose-client` |
| Server namespaces | ✅ `-L` for isolated instances |
| Command chaining | ✅ Sequential `;` operator |
| Nesting prevention | ✅ Blocks psmux inside psmux |
| Session environment | ✅ `set-environment` / `show-environment` |

**Your existing `.tmux.conf` works.** psmux reads it automatically. Just install and go.

## Comparison

| | psmux | Windows Terminal tabs | WSL + tmux |
|---|:---:|:---:|:---:|
| Session persist (detach/reattach) | ✅ | ❌ | ⚠️ WSL only |
| Synchronized panes | ✅ | ❌ | ✅ |
| tmux keybindings | ✅ | ❌ | ✅ |
| Reads `.tmux.conf` | ✅ | ❌ | ✅ |
| tmux theme support | ✅ | ❌ | ✅ |
| Native Windows shells | ✅ | ✅ | ❌ |
| Full mouse support | ✅ | ✅ | ⚠️ Partial |
| Zero dependencies | ✅ | ✅ | ❌ (needs WSL) |
| Scriptable (90+ commands) | ✅ | ❌ | ✅ |
| Claude Code agent teams | ✅ | ❌ | ✅ |
| CJK/IME text input | ✅ | ✅ | ✅ |
| Warm session pre-spawn | ✅ | N/A | ❌ |

## Supported Commands

For the full list of supported tmux commands and arguments, see [tmux_args_reference.md](tmux_args_reference.md).

## Recent Parity Improvements

This section covers tmux features that were recently brought to full parity.

### Case-sensitive Key Bindings

Key bindings now distinguish between lowercase and uppercase letters exactly like tmux. `bind-key T` binds to `Shift+T`, while `bind-key t` binds to lowercase `t`. This is critical for plugins like PPM (`Prefix+I` to install) and psmux-sensible (`Prefix+R` to reload).

### Ctrl+Space as Prefix

`set -g prefix C-Space` now works correctly. Previously, multi-character key names like `Space` were parsed as single character fallbacks.

### No Prefix (`set prefix None`)

`None`, in any case, is a key for `prefix` and `prefix2`, as in tmux: `set prefix None` turns the prefix off, `show -v prefix` prints `None`, and `set -u prefix` brings it back (#802). This is the first half of the usual nested session toggle:

```text
bind -T root F12 set prefix None \; set key-table off \; set status-left "OFF"
bind -T off  F12 set -u prefix \; set -u key-table \; set -u status-left
```

A value that is not a key is refused with tmux's `bad key: <value>` on every route (CLI, command prompt, config file, where it lands in `config-warnings.log`), and the option keeps its value. It used to be dropped without a word.

### Wrapped Directional Pane Navigation

Directional pane navigation (`select-pane -U/-D/-L/-R`) now wraps at layout edges, matching tmux behavior. Navigating past the rightmost pane wraps to the leftmost, and so on. Wrap is also correctly suppressed while zoomed.

### Prefix Repeat Chaining

After pressing the prefix key, successive keypresses within the `repeat-time` window (default 500ms) each trigger the bound action without needing to re-enter the prefix. This matches tmux's repeat behavior for pane navigation and resize bindings.

### Switch Client

`switch-client` is fully functional with all standard flags (`-t`, `-n`, `-p`, `-l`). Use it to programmatically switch between sessions.

### Window Name Resolution in Targets

Target syntax now resolves window names, not just indices. `send-keys -t mysession:mywindow` correctly finds the window named "mywindow" in session "mysession".

### Manual Rename Flag

`new-window -n NAME` now sets the `manual_rename` flag, preventing `automatic-rename` from overwriting the explicitly specified window name with the foreground process name.

### List Commands from Within Session

Commands like `list-panes`, `list-windows`, `list-clients`, `list-commands`, and `show-hooks` now work when run from within a psmux session (via `Prefix + :`). Output is displayed in a temporary overlay.

### Source File from Within Session

`source-file` works from within a live session via `Prefix + :`. Previously, config changes only took effect after detaching and reattaching or killing the server.

### Display Panes Overlay

`display-panes` (and `Prefix + q`) now shows pane numbers briefly and auto-dismisses after `display-panes-time` (default 1s). Type a number during the overlay to switch to that pane.

### Hook Deduplication

`set-hook -g` now replaces existing hooks on reload instead of stacking duplicates. `set-hook -gu` correctly removes hooks.

### Command Chaining with Semicolons

Multiple commands can be chained with `;` on a single line, matching tmux behavior:

```tmux
bind-key M-s split-window -h \; select-pane -L
```

From the command line, a `;` or `\;` given as its own argument separates commands the same way. The commands run in order; the first command that fails (including an unknown command) ends the list, and its error is printed with exit status 1:

```powershell
psmux select-pane -t work ';' set-option -t work @ready yes
psmux new-session -d -s dev ';' split-window -h ';' select-layout even-horizontal
```

Commands that stay on the session the first command was routed to go to its server over one connection. A command that names another session (or a `%N`, `@N` or `$N` id, whose owner the CLI looks up), and commands that work on the client or across every session (`list-sessions`, `kill-server`, `has-session`, `kill-session`, `run-shell`, `if-shell`, `switch-client`, `detach-client`), run as their own invocation, exactly as they do alone. After `new-session`, the rest of the list runs on the session it created, before the client attaches. `bind-key`, `set-hook`, `confirm-before`, `command-prompt`, `display-menu`, `start-server` and `attach-session` still take the whole line as their own arguments.

Unlike tmux, which parses the whole list before running any of it, commands before an unknown command have already run when it is reported.

### Run Shell Output

`run-shell` now displays output in the status bar, matching tmux behavior. Background mode with `-b` runs fire and forget.

### Session Server Persistence

The psmux session server now survives SSH disconnects. On reconnect, sessions are intact and `psmux attach` reattaches normally.

### Bell and Alert Support

BEL characters (`\x07`) from programs are forwarded to your host terminal for audible beep. The `bell-action` option controls when bells are forwarded and when the status bar tab gets a bell flag.

### Pane Border Labels with Truncation

`pane-border-format` labels that exceed the pane width are now truncated with ellipsis instead of overflowing or clipping mid-character.

### Pane Title Management

`select-pane -T ""` correctly clears a pane title. The default pane title is the hostname, matching tmux convention. Programs can update the pane title via OSC 0/2 escape sequences (controlled by the `allow-set-title` option). See [pane-titles.md](pane-titles.md) for details on how this interacts with PowerShell and other shells.

### `pane_current_command` and Program Titles on Windows

On Linux, tmux reads the controlling terminal's foreground process group, so a program that sets its own process title (Node's `process.title`, for instance) shows that title in `#{pane_current_command}`. Windows has no equivalent. ConPTY has no `tcgetpgrp`, `Win32_Process.Name` reports the image name, and a console process has no main window title, so a program modified title is invisible to every process enumeration API. psmux therefore reports the **executable of the pane's immediate child**, which is stable and cheap but is not a service identity (#647).

The logical name is still reachable, through a different variable. A Windows program that names itself calls `SetConsoleTitleW`, which is what `process.title` does under the hood; ConPTY turns that into an OSC title on the pane's output stream, and psmux stores it as the pane title. Turn on `allow-set-title`, which is off by default:

```powershell
psmux set-option -g allow-set-title on
psmux list-panes -t gateway -F '#{pane_id}|#{pane_current_command}|#{pane_title}'
# %1|node|openclaw-gateway
```

That is the same string tmux would put in `pane_current_command` on Linux. It is valid only while the program that set it owns the console: an interactive shell rewrites the title on every prompt, so an idle PowerShell pane reports its working directory rather than any service name.

`#{pane_start_command}` is the third piece: it records the command psmux was asked to run, so nothing the program does to itself can change it. It is empty for a pane that got the default shell, including the first pane of a plain `new-session`, so a supervisor relying on it must create its pane with an explicit command.

To identify a service, combine a controller chosen window or pane name addressed by stable id, `#{pane_start_command}`, pane liveness (`#{pane_dead}` and `#{pane_pid}`), and a health check outside psmux such as a port probe. Treat `#{pane_title}` as a further signal once `allow-set-title` is on, and `#{pane_current_command}` as a coarse filter only. See [integration.md](integration.md#identifying-the-program-running-in-a-pane) for the full recipe.

### Multi-line Status Bar

`set -g status 2` enables a multi-line status bar with `status-format[0]` and `status-format[1]` fully rendering style directives like `#[fg=red]`, `#[align=left]`, and `#[fill=blue]`. Mouse clicks are hit tested on every status row, not only the first, and `#[range=window|N]` regions on any row switch to window index `N` (#593), so a window list placed on the second line is clickable.

### Status Bar Style Directives

The following inline style directives are now rendered correctly in status-format lines:

- `#[list]` for the window list region
- `#[fill=colour]` for background fill
- `#[align=left|centre|right]` for text alignment
- `#[range=...]` for click regions: `window|N`, `session|$N`, `pane|%N`, `user|X`, `left`, `right` and `control|N`, with the `Status`, `StatusLeft`, `StatusRight`, `StatusDefault` and `ControlN` mouse keys and `#{mouse_status_range}` / `#{mouse_status_line}` as tmux has them

### Format Variable Expansion in Bindings

The `-F` flag on `bind-key` now properly expands format variables, enabling plugins like smart-splits.nvim to query pane dimensions.

### Set Environment

`set-environment` and `show-environment` follow tmux: `-g` global vs session scope, `-u`, `-r` removal markers (`-NAME`), `-h` hidden entries, `-F`, `show-environment NAME` with `unknown variable: NAME` at exit 1, and `-s` shell output. The global environment is the session server's start environment, since psmux runs one server per session. Variables are inherited by new panes at the process level (no shell commands echoed). The `new-session -e VAR=val` flag also sets session environment correctly.

### Unbind All Keys

`unbind-key -a` removes every binding in the `prefix` table, as in tmux; other tables keep theirs. Target a table with `-T`: `unbind-key -a -T root` (or `-n`), `unbind-key -a -T copy-mode`, `unbind-key -a -T copy-mode-vi`. To clear everything, run it once per table.

### Client Prefix Format Variable

The `#{client_prefix}` format variable is correctly set when the prefix key is pressed. This enables status bar indicators like:

```tmux
set -g status-right "#{?client_prefix,#[bg=red] PREFIX ,}"
```

### Window Zoomed Flag

The `#{window_zoomed_flag}` format variable is correctly maintained during zoom/unzoom operations.

### Capture Pane

`capture-pane -p` correctly outputs pane content to stdout, enabling scripts and integrations (including Claude Code agent team coordination) to read pane state.

On Windows 10 (build 19045) the inbox console host ends a full row with CR LF instead of letting it wrap, so psmux never sees a wrapped line there: `capture-pane -J` joins nothing, and copy mode takes each row as a line of its own (end-of-line, start-of-line, the word motions and `select-word`), as tmux does with rows broken that way. With `PSMUX_CONPTY_DIR` the pane runs on OpenConsole, which wraps.

### Split Window Percentage

`split-window -p <percent>` correctly creates splits at the specified percentage instead of defaulting to 50/50.

### Split Window Working Directory

`split-window -c "#{pane_current_path}"` correctly resolves the format variable and opens the new pane in the current pane's working directory.

### End of Options and Dash-leading Values

`set-option` stops parsing flags at the option name, as tmux's getopt does, so a value that begins with a dash is stored rather than eaten: `set @k -u` writes the literal `-u` instead of silently deleting `@k` (#583). `send-keys` and `set-option` both honour `--` as an end of options marker (#562, #583), so `send-keys -l -- -rf` types `-rf`.

### Direct argv Execution after `--`

`new-window`, `split-window` and `new-session` treat a multi token command after `--` as an argv and execute it directly, exactly like tmux's `execvp` (#582). A single token stays a shell command string. Scripts that used `-- program arg arg` to bypass the shell on Linux now behave the same way on Windows, with no PowerShell profile in the path and `#{pane_current_command}` reporting the program.

### Window Target Resolver

`move-window` and `swap-window` honour `-s` and resolve `+N`, `-N`, `!`, `^`, `$`, `@id`, `{last}` style symbols, indexes and window names through a single tmux parity resolver (#602), and attached clients see the new window list immediately instead of a stale one (#601).

### Title-only `select-pane`

`select-pane -T` and `select-pane -P` set the pane title or style without moving the active window or pane, matching tmux (#592). Only a direction flag or `-l` changes focus.

### Pane Input Off (`select-pane -d` / `-e`)

`select-pane -d` stops input from reaching a pane's program and `select-pane -e` lets it through again, tmux's `PANE_INPUTOFF`; `#{pane_input_off}` reports which. Neither selects the pane. While input is off, typed keys, `send-keys` in every form, `paste-buffer` and forwarded mouse events are dropped and `synchronize-panes` leaves the pane out, while copy mode, `send-keys -X` and psmux's answers to the program's terminal queries keep working. The flag survives `respawn-pane`. See [tmux_args_reference.md](tmux_args_reference.md) for the details. Earlier releases accepted both flags and ignored them.

### Bare Command Routing

A command with no `-t` reaches the session with the most recent activity, the same choice tmux's `cmd_find_best_session` makes, rather than whichever session was attached last according to a stale file (#603). A bare `attach` with nothing to attach to prints `no sessions` (#605).

### Singular Option Aliases

`show-option` and `show-window-option` are accepted alongside the plural forms (#586).

### Hexadecimal and Base64 Transport

`send-keys -H 68 69` writes single bytes to the pane, byte exact. `send-paste` takes a base64 payload at the CLI, so multi line text with quotes and semicolons is delivered as one bracketed paste and can never be misread as a second command.

On Windows 10 (build 19045) the inbox console host turns an LF inside a bracketed paste into CR before the program reads it, so `paste-buffer -p -r` hands the program CR there, where tmux keeps the LF. Without the brackets, `paste-buffer -r` keeps the LF. Through OpenConsole (`PSMUX_CONPTY_DIR`) the LF arrives inside the brackets too.

### UTF-8 and CJK Support

Multi-byte UTF-8 characters (box-drawing, emoji, CJK text) render correctly in panes. Pasting CJK text no longer crashes the session. Japanese and Korean IME input is handled with minimal latency (the paste-detection heuristic was tuned to avoid misidentifying rapid IME bursts).

On Windows 10 (build 19045) the inbox console host hands psmux some characters outside the Basic Multilingual Plane as U+FFFD when a program prints them in a long line (two of a line of 60 U+1F600, for instance), so the pane shows the replacement character for those. Through OpenConsole (`PSMUX_CONPTY_DIR`) every character arrives.

Emoji clusters take the columns tmux gives them (#749). A ZWJ sequence such as a family, an emoji with a skin tone modifier, a flag spelled with two regional indicators, and a character followed by the variation selector U+FE0F each occupy one cell two columns wide, so `U+1F468 ZWJ U+1F469 ZWJ U+1F467 ZWJ U+1F466` moves the cursor two columns, not eight. The rules are tmux's `utf8_should_combine` (utf8-combined.c) and `screen_write_combine` (screen-write.c), including tmux's 32 byte limit on one cell, and command prompts count columns with the same rule. Windows Terminal, VS Code, JetBrains, WezTerm, Alacritty, ConEmu and conhost draw these sequences as one glyph too; mintty is the known outlier and draws the parts separately.

### Background Colour Erase

What a pane's program erases or moves away is left blank in the current background colour, with no foreground, underline, reverse or link, as in tmux: a line scrolled in by a line feed (LF, `ESC D`, `ESC E`) at the bottom of the scroll region, by `ESC M` at its top, or by `ESC [ n S` and `ESC [ n T`, lines inserted or deleted with `ESC [ n L` and `ESC [ n M`, characters inserted or deleted with `ESC [ n @` and `ESC [ n P`, and the erases `ESC [ J`, `ESC [ K` and `ESC [ n X`. So `ESC [ 4 m ESC [ K` leaves no underline across the rest of the line.

One place follows the console hosts, which agree with each other, rather than tmux: when text wraps at the bottom of the scroll region, the line scrolled in takes the current background. tmux leaves that line in the default colours.

The inbox conhost does all of this itself and hands psmux the result. Through OpenConsole (`PSMUX_CONPTY_DIR`) psmux reads the sequences.

### Hyperlinks Through an Attribute Reset (OSC 8)

An OSC 8 hyperlink is not a graphic rendition, so SGR 0 (`ESC [ 0 m`, `ESC [ m`, `ESC [ 1 ; 0 m` and the like) resets the colours and attributes and leaves the link alone. Only OSC 8 itself ends the link, or a full reset (`ESC c`). tmux keeps the link the same way, and so do both console hosts: the inbox conhost even writes its own `ESC [ m` inside a link when the colour goes back to the default.

One form follows the console hosts rather than tmux 3.8: tmux ends the link at an `ESC [ m` with no parameter, which psmux keeps as it keeps `ESC [ 0 m`.

### Hyperlinks and the Terminal (OSC 8)

As in tmux, a client writes OSC 8 only to a terminal that has the `hyperlinks` feature. Elsewhere the text of the link is drawn as usual, without the link. What a program sends through [`allow-passthrough`](#allow-passthrough) is not checked. The client reports the feature at attach for every terminal except the classic Windows console and ConEmu (see the table in [scripting.md](scripting.md)), and these change it:

| Config | The client writes |
|---|---|
| The default | Links, if it reported the feature |
| `psmux -T hyperlinks attach` | Links |
| `set -as terminal-features '*:hyperlinks'` | Links |
| `set -as terminal-features '*:hyperlinks@'` | No links. A later `*:hyperlinks` does not bring them back |
| `set -as terminal-overrides '*:Hls@'` | No links, though `#{client_termfeatures}` still lists the feature |
| `set -as terminal-overrides '*:Hls=\E]8;%?%p1%l%tid=%p1%s%;;%p2%s\E\\'` | Links, with or without the feature |

The pattern is matched against the client's `TERM`. A native Windows console usually has none, which `*` matches and `xterm*` does not, although `#{client_termname}` then shows `xterm-256color`.

Three things differ from tmux:

- A terminal psmux does not recognise has the feature, where tmux needs it added by hand. A `terminal-features` list that does not name `hyperlinks` leaves it as reported.
- An option set while a client is attached counts from the next frame. tmux reads both at attach.
- The value of `Hls` only turns links on. psmux always writes `ESC]8;;URI ESC\`, with no `id`.

### Prompt Marks (OSC 133)

A shell can mark where its prompt starts (`ESC ] 133 ; A`) and where a command's output starts (`ESC ] 133 ; C`). As in tmux, the mark goes on the line the cursor is on and stays with that line into the history, and copy mode's `next-prompt` and `previous-prompt` (with `-o` for the output) move between the marked lines. `ESC ] 133 ; N` and `ESC ] 133 ; P` mark a prompt too, except `P` with `k=s`, a continuation prompt. Erasing the line (`ESC [ 2 K`, or `ESC [ K` from its first column) keeps the mark, as tmux does for a shell that redraws its prompt; a line cleared whole by `ESC [ J`, `ESC [ 1 J` or `ESC [ 2 J` loses it, unless `scroll-on-clear` moves the screen into the history first. OpenConsole and the inbox console host of Windows 11 pass the marks on in order with the text.

The marks also tell psmux about the shell's commands, as in tmux 3.8. `#{pane_last_prompt_time}` is when the last `A` or `N` came, `#{pane_command_start_time}` and `#{pane_command_end_time}` when the last `C` and `D` came, and `#{pane_command_running}` is `1` from a `C` to the next `D`. `#{pane_command_duration}` counts the seconds from the `C`, up to now while the command runs. `#{pane_command_status}` is the exit status in `ESC ] 133 ; D ; 3`: `0` when there is none, `255` for anything that is not a number from 0 to 255, and empty from a `C` to the next `D`. The times are seconds since the epoch, so `#{t:pane_command_start_time}` shows a date. These belong to the pane, so a full reset (RIS) keeps them. The hooks `pane-shell-prompt` (`A` and `N`), `pane-command-started` (`C`) and `pane-command-finished` (`D`) run with the pane the mark came from as their target, so a hook's `#{pane_id}` and `#{pane_command_status}` are that pane's even when it is not the active one. tmux also gives a hook's commands `#{hook_pane}` and the like, which psmux's hooks do not have. A pane runs at most 64 of these hooks for the marks that reach psmux before the server loop takes them, and the rest are dropped. `ESC ] 633`, which VS Code's shell integration sends, sets only `#{pane_current_command}`, as tmux reads only `133`.

On Windows 10 (build 19045) the inbox console host passes a mark on at once, but the text written before it only when it next draws, so a mark written in the same write as that text reaches psmux ahead of it and goes on the line the cursor was on before that text: a shell that prints a command's output and its next prompt in one write gets the prompt mark on the first line of that output. Through OpenConsole (`PSMUX_CONPTY_DIR`) the marks arrive in order.

### Window-scoped Options

Every window carries its own option table, so a window-scoped write reaches one window and nothing else (#648, from the #647 WIN-01 report):

```text
psmux new-session -d -s s -n zero
psmux new-window  -d -t "s:" -n one
psmux set-option -w -t "s:zero" remain-on-exit on

psmux show-options -w -v -t "s:zero" remain-on-exit     # on
psmux show-options -w -v -t "s:one"  remain-on-exit     # nothing, the window has no value of its own
psmux show-options -w -v -A -t "s:one" remain-on-exit   # off  (inherited)
psmux show-options -g -v remain-on-exit                 # off  (untouched)
```

The chain is pane, then window, then global, the way tmux resolves an option. `-wg` writes the global window table, `-w -u` removes one window's entry so it inherits again, and `-p` still outranks `-w` on the pane that has it. `show-options -w -A` marks every inherited entry with tmux's `*`:

```text
psmux show-options -w -A -t "s:zero"   # remain-on-exit on
psmux show-options -w -A -t "s:one"    # remain-on-exit* off
```

Which store a write lands in follows the option NAME, as in tmux, so `setw status-left ...` still writes the session option. For a `@name` user option the flags pick the table, see User Options below.

Before #648 psmux kept a single ordinary option store and `-w` selected the same map as `-g`. The visible symptom was a reporting one (`zero=on one=on global=on`), but the pane reaper read that one flag for every window, so ordinary panes in an untargeted window stopped closing after `exit`. `-t` also dropped the window NAME and acted on the active window; it now resolves names, indices, `@id` and tmux's symbolic window spellings on the CLI, TCP, command-prompt and config-file routes alike.

Two window options keep a dedicated field alongside the table because other code reads them directly: `automatic-rename` still reports `off` for a window born with `-n NAME` (#266) and `window-size` still drives `resize-window`. Both stay in step with the table on a write and on a `-u`. A write or `-u` of one window's `window-size` sizes the windows again at once, as a global one does, and a window under `manual` returns to its own manual size: the size it was made at, or the last `resize-window`.

### Session-scoped Options

A session option set without `-g` belongs to the session, and the global table is its parent, as in tmux (#803):

```text
psmux set -g -t pr prefix C-a      # global C-a, session C-a (inherited)
psmux set    -t pr prefix C-x      # global C-a, session C-x
psmux set -u -t pr prefix          # global C-a, session C-a again
```

`set -g` writes only the global value, even while the session holds its own, and `set -u` drops the session's value so the global shows through again; with no session value it changes nothing. `-o` without `-g` asks the session's own value, `-a` appends to the scope it names, and a boolean named with no value toggles at that scope. `show -g` prints the global values, `show -A` marks every session option the session inherits with tmux's `*`, and `show` and `show -v <name>` print the value the session uses. This is what makes the nested session toggle (see `set prefix None` above) give back the user's own prefix and `status-left` on the way out.

What "global" means: psmux runs one server per session, so the global table is global to that session's server, the same as `set-environment -g`. A `set -g` sent to one session never reaches a session in another server, and it never did.

Scope follows the option name, as in tmux: only options tmux keeps per session (`prefix`, `status-left`, `key-table`, `mouse`, and the other session options) get a session value. Server and window options keep the stores they had, and a `@user` option has a table for every scope (next section). A startup config runs before the session has a window, so a `set` line without `-g` there keeps landing in the global table, the rule an untargeted `-w` line follows; the command prompt, key bindings and a runtime `source-file` write the session's value. Two differences from tmux remain: a session that sets nothing still lists every option under `show` (tmux lists only the session's own entries there), and `show -v <name>` of a built in session option prints the inherited value where tmux prints nothing, so existing scripts keep working.

### User Options (`@name`)

A `@name` option has one table per scope, as in tmux, and the flags pick it (#1153):

| Written with | Table | tmux |
|---|---|---|
| `set -s @a` | the server's | `global_options` |
| `set -g @a` | the global session table | `global_s_options` |
| `set @a` | the session's own | `s->options` |
| `set -gw @a` | the global window table | `global_w_options` |
| `set -w @a` | the window's own | `w->options` |
| `set -p @a` | the pane's own | `wp->options` |

`-u`, `-a` and `-o` look at that one table: `set -u @a` drops the session's value and the global one shows through again, `set -a @a` appends to the session's own value, and `set -o @a` succeeds while only the global table holds `@a`.

`#{@a}` reads the server table first, then the pane, its window, the global window table, the session and the global session table.

```text
psmux set -g @a global
psmux set    @a session
psmux show -gv @a                  # global
psmux show -v  @a                  # session
psmux set -u @a
psmux show -v  @a                  # invalid option: @a
psmux show -A  @a                  # @a* global
psmux display-message -p '#{@a}'   # global
```

`show @a` prints what the named table holds and nothing it inherits, so a value written with `-g` is read with `show -gv @a`, or with `show -Av @a` from wherever it is set in the session's chain. A name the table does not hold is `invalid option: @a` at exit 1, which `-q` silences. A bare `show-options` lists the session's own user options, `-g` the global ones and `-s` the server's.

Before #1153 the server, global session and session values shared one map, so the last write replaced the other two and `show -v @a` printed whichever it was. A script that writes with `set -g` and reads without `-g` has to add it, as in tmux.

In a startup config a line without `-g` lands in the global table, as for the session options above. Each server has its own tables; under `server-mode shared` a `set -g` or `set -s` reaches every session of the server, and a session's own value stays its own.

### Value-only `show-options -v`

`-v` prints the value and nothing else in every scope, so a script can compare stdout with `on` or `off` directly (#647):

```text
psmux set-option -p -t %0 remain-on-exit on
psmux show-options -p -v -t %0 remain-on-exit    # on
psmux show-options -pv  -t %0 remain-on-exit     # on
psmux show-options -p   -t %0 remain-on-exit     # remain-on-exit on
```

A named query answers for that one option only. As in tmux, an option that is not set in the queried scope's own store prints nothing and exits 0; add `-A` to fall back to the inherited value, which is then marked with `*` when the name is printed. A bare `show-options -p` still lists the whole pane store.

### Control Characters in Names and Messages

Window and session names are sanitized when they are set, the way tmux does it in `clean_name`, so a name can never carry a raw control byte and `#{window_name}` is always safe to drop into a tab separated or newline separated record (#647):

```text
psmux rename-window "w<TAB>x"   # stored and printed as w\tx
psmux rename-window "w<ESC>y"   # stored and printed as w\033y
```

`display-message -p` encodes its result the same way tmux does: `ESC` becomes `\033`, `CR` becomes `\r`, `BEL` becomes `\a`, any other control byte becomes a three digit octal escape, and valid UTF-8 passes through untouched. A tab and a newline are deliberately left alone, so a multi line `#{...}` result still prints as multiple lines.

Two things follow tmux by not changing. `list-panes`, `list-windows` and `list-sessions` hand back the `-F` string byte for byte, so a literal tab you put in your own format stays a tab (tmux stopped visually encoding command output in 3.6). `capture-pane`, `show-buffer`, `save-buffer` and control mode are never touched, because they carry pane bytes rather than metadata.

One deliberate deviation: a backslash is never doubled. tmux stores `C:\src` as `C:\\src`, which on Windows would corrupt every path shaped window name.

### Cursor Colour (OSC 12)

A pane's cursor colour is the one its program set with `ESC ] 12 ; colour`, until `ESC ] 112` takes it back, and otherwise the `cursor-colour` option, as tmux keeps `s->ccolour` over `s->default_ccolour`. RIS and the alternate screen keep it, as in tmux. `ESC ] 12 ; ?` is answered with that colour as `ESC ] 12 ; rgb:rrrr/gggg/bbbb`, ended the way the query was, and with neither there is no reply, as in tmux. The client sends the active pane's colour to the terminal, and the terminal's own back on the way out.

Two limits:

- The inbox conhost passes on the colour a program sets but drops `ESC ] 112` and the query, so on that console host a program's colour is not taken, as it would stay after the program had gone. `cursor-colour` works there. Through OpenConsole (`PSMUX_CONPTY_DIR`) all three arrive.
- A program's colour is read as `#rrggbb`, `rgb:rr/gg/bb`, `rgb:rrrr/gggg/bbbb` or `r,g,b`, as for `ESC ] 4`. tmux also takes X11 names such as `orange` and `cmyk:` forms; psmux has no table of the names, so those are ignored.

### Default Colours (OSC 10 and OSC 11)

A pane's default foreground and background are the ones its program set with `ESC ] 10 ; colour` and `ESC ] 11 ; colour`, until `ESC ] 110` or `ESC ] 111` takes them back, as tmux keeps them in the pane's palette. RIS, a bare `ESC ] 104` and `send-keys -R` take them back too, as they clear that palette, and a respawn, `clear-history` and the alternate screen keep them. The client draws the pane's cells in the default colours with them, in tmux's order with the window styles (`tty_default_colours`):

| Pane | Its default colour |
|---|---|
| The active pane | `window-active-style`'s, then the program's, then `window-style`'s |
| Any other pane | `window-style`'s, then the program's |

So the program's colour beats `window-style` in the active pane and loses to it in the others. `ESC ] 10 ; ?` and `ESC ] 11 ; ?` are answered with the same colour as `ESC ] 10 ; rgb:rrrr/gggg/bbbb`, ended the way the query was, and with none of them with the outer terminal's colour, as before. A float's `new-pane -s` style counts as both of its window styles.

Three differences:

- The inbox conhost passes on the colours a program sets but drops a bare `ESC ] 110` and `ESC ] 111`, so on that console host a program's colours are not taken, as for the cursor colour, and a query is answered from the window styles or the outer terminal. The inbox conhost of build 26300 drops the queries too, so no reply comes there; the Windows 10 one (build 19045) passes them on when it next draws. Through OpenConsole (`PSMUX_CONPTY_DIR`) all of them arrive.
- psmux keeps `window-style` and `window-active-style` only as global options (`set -w` sets the global value and `set -p` is refused), so the replies use those, as the drawing does. tmux uses a window's or a pane's own value.
- tmux clears the colours on RIS and `ESC ] 104` but goes on drawing and answering with the old ones until the pane's style next changes, as it keeps them in a cache. psmux takes them back at once.

A program's colour is read as for the cursor colour, so X11 names are ignored.

### Light or Dark (CSI ? 996 n and mode 2031)

`ESC [ ? 996 n` asks whether the pane is dark or light, and the answer is `ESC [ ? 997 ; 1 n` for dark or `ESC [ ? 997 ; 2 n` for light. A program that writes `ESC [ ? 2031 h` is sent the same report each time the pane turns from one to the other, until it writes `ESC [ ? 2031 l`. psmux decides as tmux's `window_pane_get_theme` does:

1. The light or dark the outer terminal reported, when the client's terminal answers `ESC [ ? 996 n` itself. Windows Terminal, WezTerm and Alacritty do not, measured, so this step rarely applies on Windows.
2. The pane's default background (see [Default Colours](#default-colours-osc-10-and-osc-11)): the window styles' and the program's `ESC ] 11`.
3. The outer terminal's background, which the client reports.

A background is light when its red, green and blue add up to more than 382, as tmux's `colour_totheme` reads it. A report goes out when `window-style` or `window-active-style` gives the pane a new background, when its program sets or resets its own with `ESC ] 11` or `ESC ] 111`, and when a client reports new colours for the outer terminal, each only if the answer changed since the program was last told. Turning the mode on tells nothing until then, and an answer to `ESC [ ? 996 n` counts as told, as in tmux.

Two differences:

- tmux has no answer when nothing is known about the outer terminal, as with no client attached, and then stays silent. psmux answers from the Campbell colours, so dark, as it answers `ESC ] 10 ; ?` and `ESC ] 11 ; ?` (issue #473).
- With a `window-active-style` background, a pane that becomes active or stops being active is told. tmux marks a pane for this only for `select-pane -m`, `-M` and `-P` and for a new pane's `split-window -s`, so it does not tell, although its answer to `ESC [ ? 996 n` changes too.

### Git Revision in `psmux -V`

`psmux -V` reports the commit the binary was built from. `git` is the preferred source, and when it is unavailable the build falls back, in order, to `.cargo_vcs_info.json` (present in every crates.io tarball), to the cargo git checkout directory name (`cargo install --git` checks a revision out into a directory named after its short hash), and finally to a `PSMUX_GIT_SHA` environment variable that release tooling can set (#647):

```text
psmux 3.3.8 (4d12898 2026-09-12)          # built in a git checkout
psmux 3.3.8 (4d12898 2026-09-12, dirty)   # built from a modified tree
psmux 3.3.8 (4d12898)                     # commit known, date not
psmux 3.3.8 (unknown commit)              # no revision recorded anywhere
```

`cargo install --git` uses libgit2 and never needs the `git` binary, so a machine without git on PATH used to install happily and then report `unknown commit`. The commit date is only ever available from git, so a fallback build prints the hash without a date.

### Per Pane Colour Palette (OSC 4 and OSC 104)

Each pane keeps its own 256 entry colour palette, exactly as tmux keeps one on every `window_pane` (#685). A pane child sets an entry with OSC 4 and clears it with OSC 104, and psmux substitutes the palette's RGB for an indexed colour at render time, which is where tmux does the same substitution in `tty_check_fg`, `tty_check_bg` and `tty_check_us`:

```text
ESC]4;4;rgb:00/00/80 ESC\      index 4 becomes #000080 in THIS pane
ESC]4;4;#000080 ESC\           the # form, also accepted
ESC]4;4;rgb:0000/0000/8080 ESC\   one to four hex digits per channel
ESC]4;4;rgb:00/00/80;6;rgb:00/80/80 ESC\   several pairs in one sequence
ESC]104;4 ESC\                 put index 4 back
ESC]104 ESC\                   put every index back
ESC]4;4;? ESC\                 answered from this pane's entry, then from the host terminal
```

A query for any index from 0 to 255 is answered from the pane's entry, set by OSC 4 or by `pane-colours`, as tmux answers it from `colour_palette_get`. With no entry, the sixteen ANSI colours are answered from the host terminal, whose values the client reports, and any index from 16 to 255 from the xterm 256 colour table (the 6x6x6 cube of 0, 95, 135, 175, 215 and 255, then 24 greys from 8 in steps of 10). This is a deliberate difference: tmux asks the host terminal for those indexes (`input_add_request`), holds the pane's later replies (DA1 and the rest) until the answer comes, and gives no reply at all when no client is attached or none answers within 500 ms. Nearly every terminal, Windows Terminal included, answers with the xterm table, so the colour is the same in practice, and psmux never makes a pane wait for it, detached or nested. Each reply ends the way its query did, BEL or ST, as tmux's `input_osc_colour_reply` ends it, and so do the OSC 10 and OSC 11 replies.

This matters most for Windows console applications. A pane child on ConPTY announces its console colour table as OSC 4 and then paints with indexed SGR rather than true colour, so Far Manager's panels are `ESC[48;5;4m` against an OSC 4 that says index 4 is `#000080`. Before #685 psmux dropped the palette and re rendered the cell as a plain `ESC[44m`, which Windows Terminal painted with its own Campbell `#0037DA`. Far inside psmux now paints `#000080`, `#008080` and `#00FFFF` exactly as Far outside psmux does.

Three deliberate choices:

- **The palette is per pane and is never forwarded to the outer terminal.** Two panes with different palettes would fight over one terminal, which is precisely why tmux resolves it per pane instead.
- **A pane that never sets a palette is unchanged, byte for byte.** The substitution costs one null check per frame for such a pane, and nothing travels on the wire that did not travel before.
- **A respawn keeps the palette, RIS clears it.** tmux keeps the palette on the pane and clears it only on RIS (`ESC c`), `ESC]104` and `send-keys -R`, so a `respawn-pane` or `respawn-window` keeps it, along with the pane's history (#708). The respawn resets everything else the way tmux's `screen_reinit` does: the visible rows are cleared, the cursor goes home, the modes are reset and the alternate screen is left.

One platform limit, measured on Windows 11 build 26200: conhost swallows a **bare** `ESC]104 ESC\` on the ConPTY output path, so a pane child running under ConPTY cannot reach the clear-everything form. `ESC]104;4 ESC\` arrives normally.

### Scroll Region, Origin Mode and DECALN

A pane's scroll region and origin mode are what `#{scroll_region_upper}`, `#{scroll_region_lower}` and `#{origin_flag}` show:

| Sequence | Effect |
|---|---|
| `ESC [ top ; bottom r` (DECSTBM) | Sets the region and moves the cursor home: the top left of the screen, or of the region in origin mode. A missing or 0 bottom is the last row and a missing or 0 top the first, so `ESC [ r` and `ESC [ 0 ; 0 r` give the whole screen. A region of one line or less, or with its bottom past the screen, is ignored and the cursor stays |
| `ESC [ ? 6 h` / `l` (DECOM) | Origin mode on or off, the cursor home either way |
| `ESC [ row d` (VPA) | To `row`, counted from the top of the region in origin mode and stopping at its bottom, keeping the column |
| `ESC # 8` (DECALN) | Fills the screen with `E` in the default colours, puts the region back to the whole screen, turns origin mode off and moves the cursor to the top left. The colours for text written after it are unchanged |

Four of these follow the console hosts, which agree with each other, rather than tmux, so that psmux's screen stays where the host's is: tmux homes DECSTBM to the top left of the screen in origin mode, cuts a bottom past the screen to the last row, ignores `ESC [ 0 ; 0 r` as a one line region, and keeps origin mode across DECALN.

The inbox conhost keeps the region and origin mode to itself and hands psmux the result, so the cursor and the screen are right there, and the three formats show the whole screen and `0`. Through OpenConsole (`PSMUX_CONPTY_DIR`) psmux reads the sequences, and the formats follow the program.

### Sixel Limits Query (XTSMGRAPHICS)

`CSI ? item ; action ; value S` asks a terminal for its sixel limits. psmux answers it itself and does not ask the outer terminal, as tmux's `input_csi_dispatch_sm_graphics` does not. Which answer a pane gets follows what its programs were told by DA1:

| Pane's console host | DA1 reply | Colour registers (item 1, read, reset or maximum) | Anything else |
|---|---|---|---|
| OpenConsole (`PSMUX_CONPTY_DIR`) | psmux's, `CSI ? 1;2;4 c`, listing sixel | `CSI ? 1;0;1024 S`, as tmux | `CSI ? item;3;value S`, failure, as tmux |
| Inbox conhost | its own, not listing sixel | `CSI ? 1;3;value S`, failure | `CSI ? item;3;value S`, failure |

The inbox conhost differs from tmux on purpose: it drops a pane's sixel before psmux sees it, so reporting colour registers there would describe images nothing can draw. A query with more than three parameters gets no reply, as in tmux. psmux reads a parameter as at most 65535, where tmux reads up to `INT_MAX`.

### Cursor Style Query (DECRQSS)

`DCS $ q SP q ST` asks the terminal for the cursor style. psmux answers it as tmux's `input_handle_decrqss` does: the style the program set with DECSCUSR (`CSI n SP q`), 1 to 6, or, when it set none or set 0, the number `cursor-style` gives, 0 for `default`. `CSI ? 12 h` and `l` turn the blink of a shape on and off. RIS and `respawn-pane` keep the shape and drop the blink, and `clear-history` keeps both. Any other setting asked this way (SGR, DECSTBM and the rest) gets `DCS 0 $ r ST`, a setting the terminal does not report, as in tmux.

| Pane's console host | Cursor style | Any other setting |
|---|---|---|
| OpenConsole (`PSMUX_CONPTY_DIR`) | `DCS 1 $ r n SP q ST`, from psmux | `DCS 0 $ r ST`, from psmux |
| Inbox conhost, build 26300 | `DCS 0 $ r ST`, the host's own | the host's own answer: it reports SGR, DECSTBM and DECSCA |
| Inbox conhost, build 19045 (Windows 10) | no reply | no reply |

The inbox conhost never passes DECRQSS on, so psmux cannot answer there. The Windows 10 one does not know it either: it drops the `DCS` and the `ST` and shows the rest, `$ q SP q`, as text.

The reply differs from tmux's in one place. tmux writes `DCS 1 $ r SP q n SP q ST`, with the query's own `SP q` before the number. The VT510's DECRPSS reply carries "all the characters in the control function, except the CSI", so for `CSI 2 SP q` it is `DCS 1 $ r 2 SP q ST`, and a program that reads it that way, psmux's own client among them, reads tmux's form as an empty number, so as 0. psmux writes the standard form, with the same number tmux picks. `cursor-style` is one value for the whole server in psmux, so a pane's own `set -p cursor-style` is refused rather than answered.

### Mode Query (DECRQM)

`CSI ? n $ p` asks the terminal whether private mode `n` is set, and `CSI n $ p` the same for an ANSI mode. psmux answers as tmux does, `CSI ? n ; v $ y` with `v` 1 for set, 2 for reset, 4 for permanently reset and 0 for a mode it does not know, and answers each query with the mode as it stood where the query was, so a mode set, asked about and reset in one write is answered as set.

| Mode | Answer |
|---|---|
| 1, 6, 7, 25, 47, 1000, 1002, 1003, 1005, 1006, 1047, 1049, 2004 | 1 or 2 |
| 3 (DECCOLM) | 4, as in tmux |
| 12 (cursor blink) | the blink of the shape the program set with DECSCUSR, or of `CSI ? 12 h` and `l`; with neither, the blink of `cursor-style` (1 for the `blinking-` styles) |
| 1004 (focus reporting) | whether the program turned it on (see below) |
| 2026 (synchronized output) | 1 while an update is open, else 2. psmux reads it once for each read of the pane's output, so this one is answered as it stands at the end of the read |
| 2031 (theme updates) | 1 or 2 (see [Light or Dark](#light-or-dark-csi--996-n-and-mode-2031)) |
| ANSI 4 (IRM) | 1 or 2 |

The console host under a pane turns focus reporting on for itself, in the same output as the program's: beside its `CSI ? 9001 h` when the pane starts and after RIS, and with OpenConsole right after the program turns the mode off. psmux does not count a `CSI ? 1004 h` written there, so the answer is the program's. A program that writes `CSI ? 9001 h` itself right after its `CSI ? 1004 h`, with no other `CSI ? ...` between, is taken for the host.

The inbox conhost of build 26300 answers DECRQM itself and never passes it on, so there psmux answers only on OpenConsole (`PSMUX_CONPTY_DIR`). The Windows 10 one (build 19045) passes the query on, and psmux answers it, but that host keeps some mode changes to itself. psmux's answer there is right for 7, 1004, 2004, 2031 and IRM, whose changes reach psmux in order, and wrong for 1, 6, 12, 25, 1000 and 1049, measured: the host keeps their changes to itself, or, for 25, mixes them with its own. It also passes the query on only when it next draws, so a program that writes nothing after the query gets the answer only then.

### Tab Stops (HTS, TBC, CBT, HPA)

Each pane keeps a table of tab stops, every 8 columns to begin with, which `#{pane_tabs}` lists, as tmux keeps `s->tabs`:

| Sequence | Effect |
|---|---|
| `HT` (tab) | To the next stop, or the last column when there is none. Nothing from the last column |
| `ESC H` (HTS) | A stop at the cursor, unless it waits past the last column |
| `ESC [ g` or `ESC [ 0 g` (TBC) | Clears the stop at the cursor. `ESC [ 3 g` clears them all, and any other value nothing |
| `ESC [ n Z` (CBT) | Back `n` stops (0 counts as 1), or to column 0 |
| ``ESC [ n ` `` (HPA) | To column `n`, the same as `ESC [ n G` |

The normal and the alternate screen share the table. A change of width, RIS, `send-keys -R` and a respawn put the default back, and a change of height alone keeps it.

The inbox conhost keeps a table of its own and hands psmux plain cursor moves instead of these sequences, so the cursor lands where it should there too, but `#{pane_tabs}` stays at the default. Through OpenConsole (`PSMUX_CONPTY_DIR`) psmux reads them, and the table follows the program.

### Progress Indicator (OSC 9;4)

A pane sets the progress indicator with `ESC]9;4;state;value ESC\`. Each pane keeps its own, `#{pane_pb_state}` (`hidden`, `normal`, `error`, `indeterminate` or `paused`) and `#{pane_pb_progress}` read it, and the client writes the active pane's to the host terminal when it changes. The fields are read as tmux's `input_osc_9` reads them:

```
ESC]9;4;1;50 ESC\              state and value
ESC]9;4;3 ESC\                 state only (a trailing ; is the same), the value stays
ESC]9;4;3;70 ESC\              indeterminate never takes a value, the value stays
```

The state is one digit, 0 hidden, 1 normal, 2 error, 3 indeterminate, 4 paused. The value is at most 100. Anything else leaves the indicator as it was. The client always writes both fields, so `ESC]9;4;3 ESC\` after a value of 50 reaches the host terminal as `ESC]9;4;3;50 ESC\`, as it does from tmux. RIS leaves the indicator alone, copy mode does not stop it, a dead pane keeps it, and a respawn clears it. A pane that never set one reads as `hidden` and `0`, so switching to it writes `ESC]9;4;0;0 ESC\`. A detach writes nothing, as in tmux, so the host terminal keeps showing what it last got.

What the client writes is the `Spb` capability, which the `progressbar` feature of `terminal-features` gives it:

| Config | The client writes |
|---|---|
| The default | `ESC]9;4;state;value ESC\` |
| `set -as terminal-features '*:progressbar@'` | Nothing. A later `*:progressbar` does not bring it back |
| `set -g terminal-features 'xterm*:title'` | Nothing, since that list no longer has the feature |
| `set -as terminal-overrides '*:Spb@'` | Nothing, though `#{client_termfeatures}` still lists the feature |
| `set -as terminal-overrides '*:Spb=\E]9;4;%p1%d;%p2%d\a'` | The same ending in BEL, with or without the feature |

Three things differ from tmux:

- `terminal-features` holds one more element, `*:progressbar`. tmux turns the feature on for the terminals it identifies, which do not include Windows Terminal, so there it has to be added by hand. psmux does not ask the terminal which one it is, so it starts on for all of them.
- An option set while a client is attached counts from the next write. tmux reads both at attach.
- `Spb` is expanded for `%p1`, `%p2`, `%d` and `%%`. A value with any other terminfo operator writes nothing, and so does a value that does not use `%p2`, which is also what tmux does for that one.

### Clipboard Read (OSC 52 ; ?)

A pane program asks for the clipboard with `ESC ] 52 ; c ; ? ESC \`. As in tmux, the query is read only with `set-clipboard on`; with `external`, the default, or `off`, it gets no reply, so nothing a program prints can read back what you copied unless you turn this on. With `on`, psmux answers as the `get-clipboard` server option says, as tmux's `input_osc_52_reply` does:

| `get-clipboard` | The reply |
|---|---|
| `off` | none |
| `buffer` (the default) | the newest automatic paste buffer, none without one; a named buffer (`set-buffer -b`) is not read |
| `request` | the Windows clipboard's text, as `refresh-client -l` reads it, where tmux asks the terminal of the most recently used client; none with no client attached, as in tmux |
| `both` | the same, kept as a new paste buffer too |

The reply is `ESC ] 52 ; selection ; base64 data`, ended the way the query was, and names the first selection character tmux knows (`cpqs01234567`) that the query gave, or none. A clipboard write earlier in the same output is read back on `set-clipboard on`, where it makes a buffer. When another window holds the Windows clipboard open, `request` and `both` wait for it for up to a second, as a paste does, and the pane's other replies wait behind it, while other panes go on; past that the query gets no reply. tmux waits up to 5 seconds for its terminal's answer. `request` and `both` let any pane program read what you copied, so leave them off unless you want that.

One difference:

- **Not through the inbox conhost of Windows 11.** It drops the query before psmux sees it (builds 26200 and 26300), so a pane there gets no reply whatever the options. The Windows 10 one (build 19045) passes it on when it next draws, and OpenConsole (`PSMUX_CONPTY_DIR`) passes it on.

## Behavioral Differences from tmux

A few commands intentionally behave differently from upstream tmux. These are deliberate choices, not bugs.

### `allow-passthrough`

A program that sees `TMUX` set may wrap a sequence meant for the outer terminal in a tmux passthrough, `ESC P tmux; ... ESC \`, with every inner ESC doubled. Claude Code does this for its OSC 52 copy, after writing the same copy unwrapped.

- **`off` (the default) matches tmux.** The whole passthrough is dropped and nothing inside it is acted on, as in tmux (`input_dcs_dispatch`, input.c:2672). A wrapped OSC 52 does not copy, a wrapped title or clear screen does not apply. An unwrapped OSC 52 still copies under the `set-clipboard` rules.
- **`on` and `all` forward the unescaped body raw to attached terminals.** `on` forwards from visible panes in the active window (respecting zoom), `all` from any pane of the session. The pane screen never interprets the body. Delivery is consume-once and survives frame coalescing; raw writes invalidate the client screen cache. A pane's own unwrapped notification OSCs (OSC 9, 99, 777, 9001) are never forwarded, as in tmux: wrap them in a passthrough. See [design/allow-passthrough-forwarding.md](design/allow-passthrough-forwarding.md) for bounds.
- psmux keeps the option per server, not per window or pane as tmux does, and a change with `set -g allow-passthrough` applies to panes that already exist.
- The inbox Windows console host can consume ST-terminated wrappers or unwrap their contents before psmux receives them. BEL-terminated OSC wrappers can arrive with their closing `ESC \` missing (#1026). psmux ends such a passthrough at the program's next escape sequence, or at text that follows the wrapped sequence's BEL, so the output after it is never swallowed. A passthrough still open after 5 seconds is ended at the next output, as tmux's parser returns to ground after 5 seconds.
- The Windows 10 inbox console host (build 19045) unwraps every passthrough itself: it drops `ESC P` and the closing `ESC \`, prints `tmux;` as text, hands psmux an inner sequence that ends with BEL (or a CSI) ahead of the text, and drops one that ends with `ESC \`. psmux never sees the wrapper there, so `off` cannot drop it, and a wrapped OSC 52 that ends with BEL copies under the `set-clipboard` rules as an unwrapped one does. With `PSMUX_CONPTY_DIR` (OpenConsole) the wrapper reaches psmux as the program wrote it.
- Control mode clients (`-CC`) get the wrapped sequence unwrapped in `%output` whatever the option says (#1026), since a control client is the outer terminal.

### `kill-server` with Multiple Sockets

In upstream tmux, each `-L <name>` socket is a fully separate server, and `kill-server` only ever affects the socket it was invoked on. psmux matches that: **a bare `kill-server` ends the default namespace and leaves every `-L` namespace running**, and `-L <name> kill-server` ends that one namespace only.

```text
psmux kill-server            # ends the DEFAULT namespace only; -L namespaces keep running
psmux -L work kill-server    # ends the "work" namespace only
psmux kill-server -a         # psmux extension: ends EVERY namespace in the data dir
```

`-a` (long form `--all`) is the psmux-only "stop everything" switch, for when you have lost track of background servers and want a clean slate. tmux has no equivalent, because on Unix each socket is a separate process tree you can see in `ps`.

Exit codes follow tmux: when there is nothing to kill in the scope, `kill-server` prints `no server running on <socket>` and exits 1, so `psmux kill-server || true` behaves the way scripts written against tmux expect. `-a` is a sweep rather than a request to one server, so it exits 0 even when it finds nothing.

**Changed after psmux 3.3.8 (#649).** Up to that release a bare `kill-server` tore down every socket at once, which meant one command in one shell could end somebody else's `-L` sessions in the same data dir. If you relied on that, use `kill-server -a`.

An attached client's `kill-server` (typed at the command prompt, or bound to a key) follows the same rule: it ends every server on the client's own socket, which is what tmux's single-process server does implicitly.

### Background Processes When a Pane Exits

On Unix, tmux leans on the kernel: closing a pane's terminal sends SIGHUP to its foreground process group, and anything deliberately detached (`nohup`, daemons, most GUI apps) survives. Windows has no SIGHUP and no pty process groups, so psmux walks the pane's process tree instead. By default, when a pane's shell exits on its own, psmux terminates the background children that shell left behind; without the sweep they leak invisibly along with a `conhost.exe` each, which in bulk can exhaust the desktop heap.

To get tmux-style survival for intentionally backgrounded processes, opt out with the `@kill-descendants` user option:

```tmux
set -g @kill-descendants off
```

Explicit `kill-pane`, `kill-window`, `kill-session` and `kill-server` always terminate the pane's full process tree regardless of this option. If the server crashes, every pane's tree ends with it, as tmux's panes get SIGHUP; only a program started with `Start-Process` from the Store pwsh runs outside that tree and survives. See the Background Processes section in [configuration.md](configuration.md) for details.

### `default-size`: 120x30, not 80x24

`default-size` sizes what no client sizes, as in tmux: a session made with `new-session -d`, a new window when no client is attached, and every new window while `window-size` is `manual`. `new-session -x` and `-y` replace its width or height and become that session's own `default-size`.

tmux defaults it to `80x24`. psmux defaults it to `120x30`, the size a session without a client has always had in psmux, so scripts that start a detached session keep the size they had. `-x` or `-y` alone takes the other part from `default-size`, so `new-session -d -x 90` makes 90x30 where tmux makes 90x24. Put `set -g default-size 80x24` in the config for the tmux size.

### `default-terminal`: keep `xterm-256color` on Windows

On Unix the program in a tmux pane talks to tmux's own terminal emulator, so `tmux-256color` describes it accurately. On Windows every pane program talks to the Windows console (conhost, or OpenConsole with `PSMUX_CONPTY_DIR`), and psmux sees what the console renders. The terminal the program really writes to is therefore the console, which behaves like an xterm.

`tmux-256color` and `screen-256color` also cause a real problem with Neovim on Windows (#806). Their terminfo moves the cursor down one row with a bare line feed (`cud1=^J`). On its way to the Windows console that line feed becomes CR LF (Neovim's source blames libuv's implicit conversion), so the cursor lands in column 0 and the next write goes to the wrong place: in a vertical split the top row shows the right window's text at the left edge. Neovim already replaces `cud1` with `CSI B` on Windows, but only for xterm type terminals (`patch_terminfo_bugs` in `src/nvim/tui/tui.c`, neovim #10558). It reproduces the same way in a bare ConPTY with no psmux at all.

Keep the default `set -g default-terminal "xterm-256color"`. On Windows it loses nothing, and truecolor still works through `terminal-overrides`.

## Format Variables

psmux supports 140+ format variables with full modifier support, including:

- Session/window/pane variables (`#S`, `#W`, `#P`, `#{pane_current_path}`, etc.)
- Style and color modifiers
- Conditional expressions (`#{?condition,true,false}`)
- Comparison operators (`#{==:a,b}`, `#{!=:a,b}`, `#{<:a,b}`)
- Logical operators (`#{||:a,b}`, `#{&&:a,b}`)
- Regex substitution (`#{s/pat/rep/:var}`)
- String operations: basename (`#{b:}`), dirname (`#{d:}`), lowercase (`#{l:}`), shell quote (`#{q:}`)
- Truncation and padding (`#{=N:var}`, `#{pN:var}`)
- Loop iteration over windows (`#{W:fmt}`), panes (`#{P:fmt}`), and sessions (`#{S:fmt}`)

## Named Paste Buffers

psmux supports named paste buffers, matching tmux behavior:

```powershell
# Set a named buffer
psmux set-buffer -b mybuf "hello world"

# Show a named buffer
psmux show-buffer -b mybuf

# Delete a named buffer
psmux delete-buffer -b mybuf

# Paste from a named buffer
psmux paste-buffer -b mybuf
```

Named buffers are separate from the default (anonymous) buffer stack. They persist for the lifetime of the session and can be used for inter-pane data exchange in scripts and automation workflows.

## Developer Integration: Using psmux as a tmux Drop-in on Windows

psmux implements the same CLI protocol as tmux. Any tool, library, or script that drives tmux via
subprocess commands will work on psmux with minimal or zero changes:

- The command syntax, flags, and output formats are the same, and psmux installs a `tmux.exe` alias
  so scripts that call `tmux` by name find it on the PATH without any code change.
- Stable IDs use the same scheme: `$N` for a session, `@N` for a window, `%N` for a pane. They are
  monotonically increasing and never reused during a server's lifetime.
- Control mode (`-C` / `-CC`) uses the same wire protocol, with `%begin`/`%end` framing and async
  notifications.
- libtmux works against psmux, with one Windows encoding caveat.

The one thing that is genuinely different on Windows is text encoding. psmux emits UTF-8, but the
default Windows console code page is often cp1252, so a Python caller that does not pass
`encoding="utf-8"` will garble non-ASCII output. Set `PYTHONUTF8=1` or pass the encoding explicitly.
This is what causes libtmux to return empty session lists on Windows.

The full developer guide lives in [integration.md](integration.md), which covers subprocess examples
in Python, PowerShell, Node.js, Go, and Rust, libtmux setup and its encoding fix, the cross-platform
project pattern, targeting syntax, psmux extension commands such as `dump-state`, environment
variable propagation, hooks, `wait-for` synchronization, and troubleshooting. Start there rather than
here for anything integration related.

For control mode specifically, see [control-mode.md](control-mode.md), and for the iTerm2 tmux
gateway see [iterm2-control-mode.md](iterm2-control-mode.md).
