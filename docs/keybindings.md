# Key Bindings

Default prefix: `Ctrl+b` (same as tmux). Change with `set -g prefix C-a`.

Supported prefix keys include `C-a` through `C-z`, `C-Space`, and any printable character.

Changing the prefix with `set -g prefix <key>` also auto binds the new key to `send-prefix`, so
pressing the prefix twice always forwards one literal prefix byte to the active pane. That is how a
shell like bash or nushell still sees `Ctrl+a` as "go to start of line" when `C-a` is your prefix.

A second prefix is available with `set -g prefix2 <key>`. Both keys are checked on every keystroke,
so either one arms the prefix table.

## Case Sensitivity

Key bindings are **case-sensitive**, matching tmux behavior:

- `bind-key t` binds to lowercase `t` (just press `t`)
- `bind-key T` binds to uppercase `T` (`Shift+t`)
- `bind-key -n M-c` binds `Alt+c`, and `bind-key -n M-C` binds `Alt+Shift+c`: they are two keys,
  as in tmux, and `M-S-c` names the same key as `M-C`
- `bind-key C-a` binds `Ctrl+a`, and `bind-key C-A` binds `Ctrl+Shift+a`: two keys, as in tmux 3.5
  and later, and `C-S-a` names the same key as `C-A`. Only the short caret form folds the case:
  `^A` and `^a` both name `C-a`

### Ctrl and the case of a letter

tmux 3.8 keeps the case of the letter after `C-` (`C-A` is not `C-a`) on every route, and psmux
does the same in a config file, `source-file`, `bind-key` and `unbind-key` from the command line,
the command prompt, `set -g prefix` / `prefix2` and `list-keys`, in both server modes. On
Windows the keys you press map to them like this:

| You press | psmux reads | Fires |
|-----------|-------------|-------|
| `Ctrl+a` | `C-a` | `bind C-a`, `bind ^A`, prefix `C-a` |
| `Ctrl+a` with Caps Lock on | `C-a` | the same: Caps Lock never changes a Ctrl key |
| `Ctrl+Shift+a` | `C-A` | `bind C-A`, `bind C-S-a`, prefix `C-A` |

A terminal on Linux or macOS sends the same byte (0x01) for `Ctrl+a` and `Ctrl+Shift+a`, so in
tmux there `bind C-A` usually never fires; with extended keys on, tmux sees `Ctrl+Shift+a` as
`C-S-A` or `C-S-a`, depending on the terminal. The Windows console always reports Shift, so psmux
gives that key the `C-A` name instead of leaving it unbound.

`send-keys C-A`, `send-keys C-a` and `send-keys ^A` all write 0x01 to the pane, as in tmux.
`send-keys ^A` used to type the two characters `^` and `A`; use `send-keys -l ^A` for that text.

**Changed in this release.** psmux used to read `C-A` in a config file as `C-a`, as tmux 3.4 and
older did. A config written for that, such as `set -g prefix C-A` or `bind C-A send-prefix`,
now names `Ctrl+Shift+a`, and `list-keys` prints it as `C-A`. Write `C-a` (or `^A`) to keep the
old meaning.

This is essential for plugins like PPM (`Prefix+I`/`Prefix+U`) and psmux-sensible (`Prefix+R`).

Quotes inside a key name are removed as tmux's config parser removes them, so in a config file,
a `source-file` or at the command prompt `bind-key -n M-'!' ...` binds `M-!`, the same key as
`bind-key -n 'M-!' ...`. A quote that is the key itself is written inside the other quotes
(`bind-key -n "M-'" ...`) or with a backslash (`bind-key -n M-\" ...`).

## Key Tables

A key table is a named set of bindings. psmux consults these tables:

| Table | How keys reach it | Default contents |
|-----|--------|--------|
| `root` | Every keystroke, before the prefix is armed. Bind with `bind-key -n <key>` or `bind-key -T root <key>` | **Empty.** psmux binds nothing here by default |
| `prefix` | Keystrokes that follow the prefix key. Bind with plain `bind-key <key>` | The full default set listed below |
| `copy-mode` | Keystrokes while copy mode is active and `mode-keys` is `emacs` (the default) | Empty. Bind with `bind-key -T copy-mode <key>` |
| `copy-mode-vi` | Keystrokes while copy mode is active and `mode-keys` is `vi` | Empty. Bind with `bind-key -T copy-mode-vi <key>` |
| any custom table | Only after `switch-client -T <table>`, and only for the very next keystroke | Whatever you bind into it |

The `copy-mode` and `copy-mode-vi` tables are empty by default because the built in copy mode keymap
is hardcoded. Your bindings in those tables are checked **first**, so binding a key there overrides
the built in behavior for that key; every key you do not bind falls through to the built in map.

`switch-client -T <table>` installs a one-shot table. The next key is looked up there, and the table
is discarded whether or not the key matched. This is how multi key chords are built.

Run `list-keys` (or `Prefix + ?`) to print every binding currently in effect.

### The root table is empty on purpose

Nothing is bound without a prefix by default. In particular a bare `PageUp` is **not** a copy mode
key: it is forwarded untouched so pagers, editors and full screen apps see it. This matches tmux,
where `PPage` is bound only in the prefix table.

To get the old psmux behavior back, bind it yourself:

```tmux
bind-key -n PageUp copy-mode -u
```

One caveat with that recipe. The `scroll-enter-copy-mode` option suppresses any **root** binding
whose command starts with `copy-mode` and contains `-u`. With `set -g scroll-enter-copy-mode off`
the binding above stops firing and the key is forwarded to the pane instead. The prefix binding
`Prefix + PageUp` is unaffected by that option.

### Overlay keys never reach a key table

Overlay UI keys are handled client side and **earlier than any key table**. While a chooser, menu,
confirmation prompt, customize view, keys viewer or the command prompt is open, the overlay consumes
the keystroke. A key you bound with `bind-key` or `bind-key -n` will not fire, and the key is not
forwarded to the pane either. Close the overlay first. The per overlay keymaps are listed below.

## Prefix Keys

### Sending the Prefix

| Key | Action |
|-----|--------|
| `Prefix + Ctrl+b` | Send one literal prefix byte to the pane (`send-prefix`) |

Because the prefix key is `Ctrl+b` by default, this is simply "press the prefix twice". If you
rebind the prefix, the new key is bound to `send-prefix` for you.

### Window Management

| Key | Action |
|-----|--------|
| `Prefix + c` | Create new window |
| `Prefix + n` | Next window |
| `Prefix + p` | Previous window |
| `Prefix + l` | Last (previously active) window |
| `Prefix + w` | Interactive session/window/pane chooser (`choose-tree`) |
| `Prefix + &` | Kill current window (with confirmation) |
| `Prefix + ,` | Rename current window |
| `Prefix + '` | Prompt for a window index or name and select it (`select-window -t ':%%'`, as tmux) |
| `Prefix + .` | Prompt for an index and move the current window there (`move-window`) |
| `Prefix + 0-9` | Select window by number |

`Prefix + '` is bound to `command-prompt -T window-target -p index "select-window -t ':%%'"`, as in
tmux, so the prompt has the same editing keys and history as any other prompt.

**Gotcha: `select-window-index` is not a real command.** Before #821 `Prefix + '` was bound to
`select-window-index`, a client only name for a window index box of the client's own. A key bound
to that name still opens the prompt above, so a config that binds it keeps working, but no command
dispatcher accepts it: `psmux select-window-index` fails with "unknown command", and it cannot be
used from a config line, from a hook, or from `run-shell`.

### Pane Splitting

| Key | Action |
|-----|--------|
| `Prefix + %` | Split pane left/right (horizontal) |
| `Prefix + "` | Split pane top/bottom (vertical) |

### Pane Navigation

| Key | Action |
|-----|--------|
| `Prefix + Arrow` | Navigate between panes (Up/Down/Left/Right), wraps at edges |
| `Prefix + o` | Select next pane (rotate) |
| `Prefix + ;` | Last (previously active) pane |
| `Prefix + q` | Display pane numbers (type number to switch, auto-dismisses) |

### Pane Management

| Key | Action |
|-----|--------|
| `Prefix + x` | Kill current pane (with confirmation) |
| `Prefix + z` | Toggle pane zoom (fullscreen) |
| `Prefix + {` | Swap pane up |
| `Prefix + }` | Swap pane down |
| `Prefix + !` | Break pane out to new window |

### Pane Resize

| Key | Action |
|-----|--------|
| `Prefix + Ctrl+Arrow` | Resize pane by 1 cell |
| `Prefix + Alt+Arrow` | Resize pane by 5 cells |

### Layout

| Key | Action |
|-----|--------|
| `Prefix + Space` | Cycle to next layout |
| `Prefix + Alt+1` | Even-horizontal layout |
| `Prefix + Alt+2` | Even-vertical layout |
| `Prefix + Alt+3` | Main-horizontal layout |
| `Prefix + Alt+4` | Main-vertical layout |
| `Prefix + Alt+5` | Tiled layout |

### Session

| Key | Action |
|-----|--------|
| `Prefix + d` | Detach from session |
| `Prefix + $` | Rename session |
| `Prefix + s` | Session chooser/switcher (`choose-session`) |
| `Prefix + (` | Switch to previous session |
| `Prefix + )` | Switch to next session |

### Copy / Paste

| Key | Action |
|-----|--------|
| `Prefix + [` | Enter copy/scroll mode |
| `Prefix + PageUp` | Enter copy mode scrolled up one page (`copy-mode -u`) |
| `Prefix + ]` | Paste from buffer |
| `Prefix + =` | Interactive buffer chooser (`choose-buffer`) |
| `Prefix + #` | List paste buffers (`list-buffers`) |
| `Prefix + v` | Toggle rectangle selection in copy mode (`rectangle-toggle`) |
| `Prefix + y` | Copy the current selection (`copy-yank`) |

`Prefix + v` and `Prefix + y` mirror the copy mode keys of the same name, so the muscle memory works
whether or not you have entered copy mode through the prefix table.

### Miscellaneous

| Key | Action |
|-----|--------|
| `Prefix + :` | Command prompt (with cursor, arrow key navigation, and history) |
| `Prefix + ?` | List keybindings (help overlay) |
| `Prefix + i` | Display window/pane info |
| `Prefix + t` | Clock mode |

### Repeat Bindings

Navigation and resize bindings support **repeat mode**: after pressing the prefix key once, successive keypresses within the `repeat-time` window (default 500ms) trigger the action without needing to re-enter the prefix. This applies to arrow-based pane navigation and resize bindings by default.

## Overlay Keys

Each overlay owns its own keymap. Remember that these keys are consumed before any key table.

### Chooser Navigation (choose-tree, choose-session)

Open with `Prefix + w` (tree) or `Prefix + s` (sessions). This matches tmux's `mode-tree` behavior,
so muscle memory carries over.

| Key | Action |
|-----|--------|
| `Up` / `k` / `C-p` | Move selection up |
| `Down` / `j` / `C-n` | Move selection down |
| `Left` / `h` / `-` | choose-tree: collapse the selected row (or its parent). choose-session: move up |
| `Right` / `l` / `+` | choose-tree: expand the selected row. choose-session: move down |
| `g` / `Home` | Jump to first entry |
| `G` / `End` | Jump to last entry |
| `PageUp` / `PageDown` / `C-b` / `C-f` | Move selection by one page (the height of the list) |
| `0`..`9`, `M-a`.. | choose-tree: jump to that line and switch at once |
| `1`..`9`, `0` | choose-session: append digit to the jump buffer (Enter consumes it) |
| `Backspace` | Edit the jump buffer |
| `Enter` | Switch to the selected entry (or to the jump buffer index if non-empty). A window or pane of another session switches to that session on that window or pane |
| `f` | choose-session: open the `(filter) ` prompt on the filter there is. `Enter` sets it, `Esc`, `C-c` or `C-g` closes the prompt and keeps the filter it had |
| `c` | choose-session: clear the filter |
| `p` | Toggle live preview |
| `/`, `?` or `C-s` | Search: type at the `(search) ` prompt and press `Enter` to move to the next row it matches (choose-tree: a session or window name, or the command running in a pane; choose-session: a session name; choose-buffer: a buffer name or its content). All lower case ignores case. The prompt has the editing keys of the command prompt, with `status-keys vi` too, and `Up` / `Down` walk the search history. `Esc`, `C-c` or `C-g` closes it |
| `n` / `N` | Repeat the last search forward / backward, wrapping around the list |
| `x` | Kill the highlighted entry (session in choose-session, window in choose-tree), with confirmation |
| `Esc` | Answer a pending kill question with no; otherwise clear an active session filter; otherwise close the chooser |
| `q` / `C-g` | Close the chooser (at an open `(search) ` or `(filter) ` prompt, `q` is typed and `C-g` closes the prompt) |

In the session picker, `f` opens a `(filter) ` prompt holding the filter there
is, as tmux's tree mode does. It has the editing keys of the command prompt and
`status-keys vi`, and `Up` / `Down` walk the search history. `Enter` sets the
filter, which matches session names case-insensitively, and an empty one shows
every session again. `Esc`, `C-c` or `C-g` closes the prompt and keeps the
filter it had. `c` clears the filter, and so does `Esc` in the list; `Esc` with
no filter closes the picker. A paste goes in at the cursor, and a line end in
it is `Enter`.

`x` puts up a `y/n` question before it kills, as `Prefix + x` and
`Prefix + &` do, and as tmux's chooser does. Only `y` kills; every other key
cancels, including `Enter`, which inside a chooser is the key that activates a
row. The chooser stays open behind the question either way.

#### A command template

As in tmux, `choose-tree` (and `choose-session` / `choose-window`) takes a
command template after its flags. `Enter` (or a jump key) then runs that
template instead of switching, with `%%` (the first one) and every `%1`
replaced by the chosen row's target: `=name:` for a session, `=name:index.`
for a window and `=name:index.%id` for a pane. Without a template the chooser
switches, which is tmux's default `switch-client -Zt '%%'`.

```tmux
bind s choose-tree -Zs "display-message 'picked %%'"   # shows picked =work:
bind J choose-tree -Zw "join-pane -s '%%'"           # pull the chosen window's pane here
bind S choose-tree -Zs "set -g @last-picked '%%' ; switch-client -t '%%'"
```

An empty template (`choose-tree -s ""`) runs nothing on `Enter`.

`q` closes these choosers as it closes every tmux mode. Every other printable key not listed
above is swallowed so it cannot leak into the focused pane. The pane's cursor is hidden while a
chooser is open, as tmux hides it for every mode tree mode.

### Buffer Chooser (choose-buffer)

Open with `Prefix + =`.

| Key | Action |
|-----|--------|
| `Up` / `k` / `h` | Move selection up |
| `Down` / `j` / `l` | Move selection down |
| `g` / `Home` | Jump to first buffer |
| `G` / `End` | Jump to last buffer |
| `C-p` / `C-n` | Move selection up / down |
| `PageUp` / `PageDown` / `C-b` / `C-f` | Move selection by one page (the height of the list) |
| `1`..`9`, `0` | Append digit to the jump buffer |
| `Backspace` | Edit the jump buffer |
| `Enter` | Paste the selected buffer (or the jump buffer index if non-empty) |
| `d` / `Delete` | Delete the selected buffer and stay open |
| `Esc` / `q` / `C-g` | Close the chooser |

### Keys Viewer (list-keys)

Open with `Prefix + ?`. This overlay scrolls a rendered list, it has no selection.

| Key | Action |
|-----|--------|
| `Up` / `k` / `h` | Scroll up one line |
| `Down` / `j` / `l` | Scroll down one line |
| `PageUp` / `PageDown` | Scroll by 20 lines |
| `g` / `Home` | Jump to the top |
| `G` / `End` | Jump to the bottom |
| `Esc` / `q` | Close the viewer |

### Customize Mode (customize-mode)

An interactive options editor. Navigation keys apply while browsing. `Enter` on an option opens its
value in a prompt, and the search and the filter are prompts too.

Browsing:

| Key | Action |
|-----|--------|
| `Up` / `k` / `h` / `Ctrl+p` | Move selection up |
| `Down` / `j` / `l` / `Ctrl+n` | Move selection down |
| `PageUp` / `Ctrl+b`, `PageDown` / `Ctrl+f` | Move selection by 20 rows |
| `g` / `Home` | Jump to the first option |
| `G` / `End` | Jump to the last option |
| `1`..`9`, `0` | Append digit to the jump buffer |
| `Backspace` | Edit the jump buffer |
| `Enter` | Edit the highlighted option, or jump to the jump buffer index if non-empty |
| `d` | Reset the highlighted option to its built in default |
| `/` / `?` / `Ctrl+s` | Search: select the next option whose name holds the text |
| `n` / `N` | Repeat the search forward / backward |
| `f` | Filter: show only the options whose name holds the text |
| `c` | Clear the filter |
| `Esc` / `q` / `Ctrl+g` | Close the editor |

In a prompt (the value, the search or the filter):

| Key | Action |
|-----|--------|
| Any character, or a paste | Insert at the cursor. A line end in a paste is `Enter`, and the rest of the paste is dropped |
| `Left` / `Ctrl+b`, `Right` / `Ctrl+f` | Move by a character |
| `Alt+b` / `Ctrl+Left`, `Alt+f` / `Ctrl+Right` | Move by a word |
| `Home` / `Ctrl+a`, `End` / `Ctrl+e` | Move to the start / the end |
| `Backspace` / `Ctrl+h`, `Delete` / `Ctrl+d` | Delete the character before / at the cursor |
| `Ctrl+w` | Cut the word before the cursor |
| `Ctrl+k`, `Ctrl+u` | Delete to the end / everything |
| `Ctrl+y` | Insert what `Ctrl+w` cut, or the first line of the top paste buffer |
| `Ctrl+t` | Swap the two characters at the cursor |
| `Enter` | Set the value, search, or filter |
| `Esc` / `Ctrl+c` / `Ctrl+g` | Close the prompt and change nothing |

With `status-keys vi`, `Esc` enters the command mode the command prompt has, and `q` there closes the
prompt. The prompt is the server's, and the same prompt as every other, so the client sends it each
key as it is. In the search and the filter, `Up` / `Down` walk the search history, the one the copy
mode search walks, as in tmux. The value prompt has no history: tmux's walks the command history,
which psmux keeps in the client.

A search in lower case ignores case, and wraps around at the end of the list. The filter ignores case.

### Menu Overlay (display-menu)

| Key | Action |
|-----|--------|
| `Up` / `k` | Move selection up |
| `Down` / `j` | Move selection down |
| `Enter` | Run the highlighted item |
| Any other character | Run the item whose mnemonic key is that character |
| `Esc` / `q` | Close the menu |

Digits are mnemonics, not positions. A digit runs the item whose shortcut key is that digit, and
does nothing if no item claims it. `q` closes the menu even if an item uses `q` as its mnemonic.

### Confirmation Prompt (confirm-before)

| Key | Action |
|-----|--------|
| `y` / `Y` | Confirm and run the command |
| `n` / `N` / `Esc` | Cancel |

Every other key is ignored, so the prompt cannot be dismissed by accident.

### Text Popup Viewer

Shown by commands that display text in a popup, for example `show-messages`. A `display-popup`
running a real program is a PTY popup instead, and forwards keys to that program rather than using
this map.

| Key | Action |
|-----|--------|
| `Up` / `k` | Scroll up one line |
| `Down` / `j` | Scroll down one line |
| `PageUp` / `PageDown` | Scroll by 10 lines |
| `g` / `Home` | Jump to the top |
| `G` / `End` | Jump to the bottom |
| `Esc` / `q` | Close the popup |

### Display Panes Overlay

Shown by `Prefix + q`.

| Key | Action |
|-----|--------|
| `0`..`9` | Select the pane with that number |
| Any other key | Dismiss the overlay |

## Command Prompt

Press `Prefix + :` to open the command prompt at the bottom of the screen. You can type any
psmux/tmux command here.

| Key | Action |
|-----|--------|
| `Left` / `Right` | Move cursor within the command |
| `Home` / `Ctrl+A` | Jump to start of line |
| `End` / `Ctrl+E` | Jump to end of line |
| `Backspace` | Delete character before cursor |
| `Delete` | Delete character at cursor |
| `Ctrl+U` | Kill line (clear to start) |
| `Ctrl+K` | Kill to end of line |
| `Ctrl+W` | Delete word backward |
| `Up` / `Down` | Browse command history (older/newer) |
| `Tab` | Complete the word at the cursor, as tmux 3.8a does: the first word of the line from the command names and the `command-alias` names, any later word from those and the option and layout names. One match goes in with a space after it, several put in the start they share, and when that adds nothing they are shown underlined after the cursor until the next key |
| `Enter` | Execute the command. It goes into the history as typed, unless it is empty or repeats the newest entry, as in tmux |
| `Escape` | Cancel and close the prompt |

The command prompt remembers your history across the session. Use Up/Down arrows to recall previous
commands. Inspect it with `show-prompt-history` and wipe it with `clear-prompt-history`.

With `status-keys vi`, Escape enters vi command mode instead of closing the prompt, as in tmux.
A paste goes in at the cursor. A line end in it is `Enter`: the line runs, and what follows goes to
the next prompt of a `command-prompt -p a,b`, or else to the pane.

The rename prompts (`Prefix + ,` and `Prefix + $`) are command prompts in tmux
(`command-prompt -I'#W'`), so they have the keys above: `Tab` completes, `Up`
and `Down` walk the command history and `Enter` adds the name to it, and
`status-keys vi` works. A paste goes in at the cursor; a line end in it is
`Enter`, and what follows goes to the pane.
`Prefix + '` and `Prefix + .` keep the `-T window-target` and `-T target` of tmux 3.7c and older,
so `Tab` completes nothing at those two prompts. tmux 3.8a binds them without `-T`, and completes there.

You can run any command from the prompt that you would run from the CLI. For example:

- `:split-window -h` to split horizontally
- `:new-window -n logs` to create a named window
- `:source-file ~/.psmux.conf` to reload your config
- `:set -g status-style "bg=blue"` to change a setting live
- `:list-keys` to see all current key bindings

## Copy/Scroll Mode (Vi)

Enter copy mode with `Prefix + [`, or with `Prefix + PageUp` to start one page up.

Mouse scroll wheel also enters copy mode by default. To disable this, set `scroll-enter-copy-mode off` in your config.

Copy mode belongs to the pane it was entered in, as in tmux. Splitting, opening a window or
killing another pane leaves that pane in copy mode and starts the new or newly focused pane live;
several panes can be in copy mode at once, and `#{pane_in_mode}` answers for the pane you target.

The keys below are the built in copy mode map. Anything you bind with
`bind-key -T copy-mode-vi <key>` is checked first and wins for that key.

### Cursor Movement

| Key | Action |
|-----|--------|
| `h` / `Left` | Move cursor left |
| `j` / `Down` | Move cursor down |
| `k` / `Up` | Move cursor up |
| `l` / `Right` | Move cursor right |
| `Ctrl+p` / `Ctrl+n` | Move cursor up / down (same as `k` / `j`, emacs style, works in vi mode too) |
| `Ctrl+a` | Start of line (emacs style, works in vi mode too) |
| `Ctrl+e` | End of line, **`mode-keys emacs` only** (in vi mode `Ctrl+e` scrolls, use `$`) |

Cursor motions keep the viewport still until the cursor reaches the top or the bottom row of the
pane. Only then does the view follow, one line at a time. To move the view itself while the cursor
stays put, use the scrolling keys below.

### Word Motions

| Key | Action |
|-----|--------|
| `w` / `b` / `e` | Next word / prev word / end of word |
| `W` / `B` / `E` | WORD variants (whitespace-delimited) |
| `Alt+f` / `Alt+b` | Word forward / backward (emacs style, works in vi mode too) |

### Line Motions

| Key | Action |
|-----|--------|
| `0` / `Home` | Start of line |
| `$` / `End` | End of line |
| `^` | First non-blank character |

### Scrolling

| Key | Action |
|-----|--------|
| `Ctrl+u` / `Ctrl+d` | Half page up / down |
| `Ctrl+b` / `PageUp` | Full page up |
| `Ctrl+f` / `PageDown` | Full page down |
| `Ctrl+Up` / `Ctrl+Down` | Scroll up / down one line (cursor stays where it is) |
| `Ctrl+y` / `Ctrl+e` | Scroll up / down one line, **`mode-keys vi` only** |
| `K` / `J` | Scroll up / down one line, **`mode-keys vi` only** |
| `g` | Top of scrollback |
| `G` | Bottom (live output) |
| `z` | Centre the cursor line in the pane (scroll-middle) |
| `r` | Copy the pane's current output into copy mode once (refresh-from-pane, see below) |

A full page is the pane height minus two lines and a half page is half the pane height, the same
amounts tmux uses (`window_copy_pageup1` in `window-copy.c`). A pane two rows tall or shorter moves
one line. The view moves and the cursor stays on its row, except at the top or bottom of the
history, where the cursor is pulled along so repeated presses reach the first or last line.

Copy mode reads a copy of the pane taken when it opened, so new output cannot shift the text under
your cursor. `r` is tmux's `refresh-from-pane`: it takes that copy again once, so everything the
pane printed since becomes reachable, and it keeps the line at the top of the view where it was, the
way tmux 3.7 does (`window_copy_cmd_refresh_from_pane` in `window-copy.c`). The new lines land
below the view; `G` goes to them. Like tmux it clears the selection and stays in copy mode.
`send-keys -X refresh-now` is the same command under the name OpenBSD's current manual uses.

To follow output continuously instead, tmux after 3.7c has an automatic refresh, and psmux has it too:
`send-keys -X refresh-on`, `refresh-off` and `refresh-toggle`. While it is on, copy mode takes a
new copy whenever the pane prints. It follows the output while the cursor sits on the last row at the
live bottom, keeps your place anywhere else, and pauses while a selection is being made. To get the
newer tmux binding:

```tmux
bind-key -T copy-mode-vi r send-keys -X refresh-toggle
```

### Screen Position

| Key | Action |
|-----|--------|
| `H` | Jump to top of visible area |
| `M` | Jump to middle of visible area |
| `L` | Jump to bottom of visible area |
| `P` | Hide or show the position indicator in the top-right corner |

### Character Find

| Key | Action |
|-----|--------|
| `f{char}` / `F{char}` | Find char forward / backward |
| `t{char}` / `T{char}` | Till char forward / backward |
| `;` | Repeat the last find in the same direction |
| `,` | Repeat the last find in the opposite direction |

### Marks

| Key | Action |
|-----|--------|
| `X` | Set the mark at the cursor |
| `Alt+x` | Exchange the cursor and the mark |

`Alt+x` swaps rather than jumps, matching tmux. Pressing it twice returns you to where you started. The marked line is drawn in
`copy-mode-mark-style` (`bg=red,fg=black`) with the marked cell's colours swapped, as tmux draws it.

### Bracket / Paragraph

| Key | Action |
|-----|--------|
| `%` | Jump to matching bracket (`()`, `[]`, `{}`, `<>`) |
| `{` | Jump to previous paragraph (blank line) |
| `}` | Jump to next paragraph (blank line) |

### Shell Prompts

| Key | Action |
|-----|--------|
| `Ctrl+Alt+Up` / `Ctrl+Alt+Down` | Previous / next shell prompt, **`mode-keys emacs` only** |

These are tmux's `previous-prompt` and `next-prompt`. They need the shell to mark its prompts with
OSC 133, as in tmux: `ESC ] 133 ; A ESC \` where a prompt starts, and `ESC ] 133 ; C ESC \` where a
command's output starts, which is what `send-keys -X next-prompt -o` and `previous-prompt -o` look
for. Without the marks they do nothing. A prompt on the screen is reached without scrolling; one in
the history is brought to the top row. PowerShell's own prompt sends no marks. oh-my-posh does with
`shell_integration` turned on, or add the `A` mark to your own `prompt` function:

```powershell
function prompt {
    $e = [char]27
    "$e]133;A$e\PS $($executionContext.SessionState.Path.CurrentLocation)> "
}
```

On Windows 10 the inbox console host can hand a mark to psmux ahead of the text before it, so run
the panes on OpenConsole (`PSMUX_CONPTY_DIR`) there; see
[Prompt Marks](compatibility.md#prompt-marks-osc-133).

tmux binds no key for these in `copy-mode-vi`. To use them with `mode-keys vi`:

```tmux
bind-key -T copy-mode-vi C-M-Up send-keys -X previous-prompt
bind-key -T copy-mode-vi C-M-Down send-keys -X next-prompt
```

### Selection

| Key | Action |
|-----|--------|
| `Space` | Begin character selection at the cursor |
| `V` | Begin line selection at the cursor |
| `Ctrl+Space` | Set the selection anchor at the cursor |
| `v` / `Ctrl+v` | Toggle rectangle mode (does not start a selection) |
| `o` | Swap cursor/anchor ends |
| `Esc` | Clear the selection and stay in copy mode (`mode-keys vi`) |

**psmux follows tmux here, not vi.** In vi, `v` starts a character selection. In tmux and in psmux,
`v` is `rectangle-toggle`: it flips the selection between character mode and block mode and does not
set an anchor, so pressing `v` on its own selects nothing. Use `Space` (or `Ctrl+Space`) to start a
selection and `V` to start a line selection. Pressed before `Space`, `v` makes the selection a
rectangle from the start, as in tmux. Builds before discussion #694 began a character selection on
`v` despite this table; if you got used to that, rebind it:

```tmux
bind-key -T copy-mode-vi v send-keys -X begin-selection
```

### Yank (Copy)

| Key | Action |
|-----|--------|
| `y` / `Enter` | Copy selection and exit |
| `Alt+w` | Copy selection and exit (emacs style, works in vi mode too) |
| `D` | Copy from the cursor to end of line and exit |
| `A` | Append selection to the buffer and exit |

### Search

| Key | Action |
|-----|--------|
| `/` | Search forward |
| `?` | Search backward |
| `Ctrl+s` / `Ctrl+r` | Search forward / backward (emacs style, works in vi mode too) |
| `n` / `N` | Next / previous match |

Search covers the whole scrollback, not just the rows on screen. A match that is off screen
scrolls the view to it, parked a quarter of a screen from the bottom the way tmux does, and
`?` stops at the nearest match above the cursor.

Every match on screen is drawn in `copy-mode-match-style` (`bg=cyan,fg=black`) and the one under the
cursor in `copy-mode-current-match-style` (`bg=magenta,fg=black`), tmux's defaults. As in tmux the
highlight stays while you move with `n`, `N` and the cursor keys, and goes when a command that
changes the selection or the mark runs (`Space`, `Esc`, `V`, `v`, `X`, `z`, `%`, `^`).

### Goto Line

| Key | Action |
|-----|--------|
| `:` | Ask for a line number and move the view to it (`mode-keys vi` only) |

See [Copy Mode Goto Line Prompt](#copy-mode-goto-line-prompt) for what the number counts.

### Text Objects & Registers

| Key | Action |
|-----|--------|
| `"a` to `"z` | Named registers (set register for next yank) |
| `aw` / `iw` | Select a word / inner word |
| `aW` / `iW` | Select a WORD / inner WORD |
| `1` to `9` | Numeric prefix for motions (up to 9999) |

### Exit

| Key | Action |
|-----|--------|
| `q` / `]` | Exit copy mode |
| `Esc` | Clear the selection and stay in copy mode with `mode-keys vi`; exit with `mode-keys emacs` |
| `Ctrl+C` / `Ctrl+G` | Exit copy mode |

### Copy Mode Search Prompt

Opened by `/`, `?`, `Ctrl+s` or `Ctrl+r`. While it is open the copy mode keys are inactive.

| Key | Action |
|-----|--------|
| Any character, `Space` included | Insert at the cursor |
| `Left` / `Right` | Move the cursor |
| `Home` / `Ctrl+a` | Move to the start |
| `End` / `Ctrl+e` | Move to the end |
| `Backspace` | Delete the character before the cursor |
| `Delete` / `Ctrl+d` | Delete the character under the cursor |
| `Ctrl+u` / `Ctrl+k` / `Ctrl+w` | Clear the line / cut to the end / cut the word before the cursor |
| `Up` / `Down` | Recall earlier searches |
| `Enter` | Accept the search and jump to the match |
| `Esc` / `Ctrl+c` / `Ctrl+g` | Cancel the search |

These are the keys of tmux's prompt editor that apply here. The cursor is drawn on the status line
where it sits, and the prompt scrolls when the search term is longer than the line, so the cursor
stays on screen. `Ctrl+b` and `Ctrl+f` also move the cursor, but `Ctrl+b` is the default prefix, which
the client takes first. The goto line prompt, and a `command-prompt` a copy mode key opens, take the
same editing keys.

With `status-keys vi`, `Esc` enters vi command mode instead of closing the prompt, as in tmux, and `q`
there closes it. A paste goes in at the cursor; a line end in it is `Enter`, and what follows is copy
mode keys again.

### Copy Mode Goto Line Prompt

Opened by `:` with `mode-keys vi`, which is the key tmux binds it to in `copy-mode-vi`. While it is
open the copy mode keys are inactive.

| Key | Action |
|-----|--------|
| Any character | Insert at the cursor |
| The editing keys of the search prompt | Move and delete as there |
| `Up` / `Down` | Recall the line numbers given before |
| `Enter` | Move the view to that line |
| `Esc` / `Ctrl+c` / `Ctrl+g` | Cancel and leave the view where it was |

tmux's goto line prompt walks the command history, which psmux keeps in the client; this prompt runs
in the server and keeps a history of its own.

What the number counts follows `copy-mode-line-numbers`, so it always matches the gutter on screen:

| `copy-mode-line-numbers` | The number means |
|-----|--------|
| `absolute`, `relative`, `hybrid` | A line of the whole buffer, counting the oldest retained line as 1 |
| `off`, `default` | How many lines back from the live bottom to scroll |

A line number past the end is clamped to the end, and anything that is not a number leaves the view
alone. The same rules apply to `send-keys -X goto-line <n>`.

### Emacs Copy Mode

`set -g mode-keys emacs` does not add a separate keymap. Most emacs style keys listed above are
always active, in vi mode too. What `mode-keys emacs` changes is the meaning of the keys tmux binds
differently in its `copy-mode` and `copy-mode-vi` tables:

| Key | With `mode-keys vi` | With `mode-keys emacs` (default) |
|-----|--------|--------|
| `Ctrl+b` | Page up | Move cursor left |
| `Ctrl+f` | Page down | Move cursor right |
| `Ctrl+v` | Force rectangle selection | Page down |
| `Ctrl+e` | Scroll down one line | End of line |
| `Ctrl+y` | Scroll up one line | Nothing |
| `J` / `K` | Scroll down / up one line | Nothing |
| `g` / `G` | History top / bottom | Nothing (use `M-<` / `M->`) |

In vi mode `Ctrl+e` scrolls, so use `$` (or `End`) to reach the end of the line there. This is
tmux's split: `copy-mode` binds `Ctrl+e` to end-of-line and leaves `Ctrl+y`, `J` and `K` unbound,
while `copy-mode-vi` binds `Ctrl+e` and `J` to scroll down and `Ctrl+y` and `K` to scroll up.

tmux spells history-top/history-bottom `g` / `G` in `copy-mode-vi` only; the `copy-mode` table
uses `M-<` / `M->`. psmux used to answer a bare `g` in both tables, so a stray `g` - a prompt
letter typed into a pane that was still in copy mode, say - threw the view to the top of the
scrollback. `g` / `G` are now vi-only and `M-<` / `M->` work in both.

These keys behave the same under both settings: `Ctrl+p` / `Ctrl+n` move the cursor up / down,
`Ctrl+Up` / `Ctrl+Down` scroll one line, `Ctrl+a` goes to line start, `Alt+f` / `Alt+b` move by
word, `Alt+v` pages up, `Alt+w` copies and exits, `Ctrl+s` / `Ctrl+r` search forward / backward.

`Ctrl+p` / `Ctrl+n` are cursor motions, not scrolling, which is what tmux binds them to in its
`copy-mode` table. psmux keeps them available in vi mode as well, where tmux leaves them unbound.

When in copy mode:
- The pane border turns **yellow**
- `[copy mode]` appears in the title
- A position indicator shows in the top-right corner, which `P` hides and shows
- Mouse drag-select copies to Windows clipboard on release

`P` is tmux's `toggle-position`, bound in both copy-mode tables. The indicator comes back the next
time you enter copy mode, because the setting belongs to that visit rather than to the pane.
`copy-mode -H` opens copy mode with it already hidden.

## Mouse Bindings

When `mouse on` (default):

| Action | Behavior |
|--------|----------|
| Left-click status tab | Switch to clicked window |
| Left-click pane | Focus that pane |
| Left-click/drag border | Resize split interactively |
| Scroll up/down | Scroll pane (or enter copy mode at prompt) |
| Mouse drag in copy mode | Select text, auto-copy on release |
| Drag held on the pane's first or last row | Auto-scroll the selection through scrollback (faster once the pointer leaves the pane) |
| Right-click | Paste clipboard |

## Supported Key Names

Key names for `bind-key` and `send-keys`:

| Key | Name |
|-----|------|
| Arrow keys | `Up`, `Down`, `Left`, `Right` |
| Function keys | `F1` through `F12` |
| Special keys | `Enter`, `Tab`, `Escape`, `Space`, `Backspace` |
| Navigation | `Home`, `End`, `PageUp`, `PageDown`, `Insert`, `Delete` |
| Ctrl modifier | `C-a` through `C-z`, `C-Space`; `C-A` through `C-Z` are `Ctrl+Shift` (see [Ctrl and the case of a letter](#ctrl-and-the-case-of-a-letter)); `^a` or `^A` is `C-a` |
| Alt modifier | `M-a` through `M-z`, `M-A` through `M-Z` (`Alt+Shift`), `M-!` and other punctuation, `M-Left`, `M-Right`, etc. |
| Shift+key | Use uppercase letter: `T` for `Shift+t` |
| Shift+Enter | `S-Enter` (sends proper escape sequence) |
| Shift+Tab | `BTab` (sends `ESC [ Z`) |
| Ctrl+Backspace | `C-BSpace` (writes `0x08`, the native Windows encoding, so PSReadLine runs BackwardKillWord; `M-BSpace` writes `ESC 0x7f`). A terminal that sends a bare `0x08` for Ctrl+Backspace is seen as `C-h`, which is also what tmux reports for it |
| Non-ASCII keys | Any single Unicode character: `ы`, `é`, `ß`, with the usual modifiers (`M-ф`, `C-ы`, `S-ы`). `list-keys` prints the character as typed |
| Mouse key names | tmux's mouse names (`WheelUpPane`, `MouseDown1Pane`, `MouseDrag1Border`, `DoubleClick1Pane`, `WheelDownStatus`, and so on, with `C-`, `M-` and `S-`) are real keys: `bind`, `unbind` and `list-keys` take them. The wheel over a pane runs them (see [Mouse key bindings](#mouse-key-bindings)); the other mouse names are stored and listed but psmux's built-in mouse handling still acts on clicks, drags and the status line. `Any`, `None`, `Mouse`, `FocusIn`/`FocusOut`, `PasteStart`/`PasteEnd` are accepted so a ported tmux config loads, but psmux does not act on them |
| User keys | `User0` through `User1000`, with `C-`, `M-` and `S-`: the key sequences named by the `user-keys` option (see [User keys](configuration.md#user-keys)). One with no binding, and `send-keys User0`, send nothing to the pane |

Aliases are accepted for several of these: `Return` for `Enter`, `Esc` for `Escape`,
`BSpace` for `Backspace`, `PPage` or `PgUp` for `PageUp`, `NPage` or `PgDn` for `PageDown`,
`IC` for `Insert`, `DC` for `Delete`, `BackTab` for `BTab`.

### Mouse key bindings

A wheel notch over a pane is the tmux key `WheelUpPane` or `WheelDownPane`, with `C-`, `M-`
or `S-` when a modifier is held, and it is looked up the way tmux looks it up: in the
`copy-mode` (or `copy-mode-vi`) table while the pane is in copy mode, then in `root`.

| Situation | What happens |
|-----------|--------------|
| Nothing changed | The built-in defaults, listed by `list-keys`: root `WheelUpPane` enters copy mode and scrolls, the copy-mode `WheelUpPane` / `WheelDownPane` scroll 3 lines and leave copy mode at the bottom, and a program that asked for the mouse gets the wheel |
| `bind -n WheelUpPane ...`, `bind -T copy-mode-vi WheelDownPane ...` | Your command runs instead. `-t =`, `-t=` and `{mouse}` name the pane under the pointer, and `send-keys -M` hands the wheel to the program in it |
| `unbind -n WheelUpPane` | The key is gone, as in tmux: the wheel no longer enters copy mode, and only reaches a program that enabled mouse reporting |
| A modified wheel (`C-WheelUpPane`) with nothing bound | As in tmux: a program with mouse reporting on gets it (with the Ctrl bit), a shell prompt gets nothing, copy mode ignores it |
| `set -g ctrl-wheel-zoom on` | Ctrl+wheel in Windows Terminal zooms the font before any binding is consulted |
| The wheel over the status line | `WheelUpStatus` / `WheelDownStatus`, `previous-window` / `next-window` by default as in tmux; bind or unbind them like any key |
| The end of a drag (`MouseDragEnd1Pane` in `copy-mode` / `copy-mode-vi`) | The default copies and leaves copy mode. `unbind -T copy-mode-vi MouseDragEnd1Pane` keeps the selection in copy mode after the drag, and a binding (`send -X copy-selection-no-clear`, ...) runs instead. A drag at the shell prompt follows it too: with the default changed, the drag ends in copy mode, as in tmux |

The press and drag of the left button in a pane (`MouseDown1Pane`, `MouseDrag1Pane`), a drag
on a pane separator (`MouseDrag1Border`), a click on the status line (`MouseDown1Status`) and
the right button (`MouseDown3Pane`) follow the same rules: while a key keeps its built-in default
psmux behaves exactly as before; a binding (with or without `C-` / `M-`) runs instead; unbound,
the event goes to the program only if it asked for the mouse. A binding to tmux's own default
command for a key (`bind -n MouseDrag1Border resize-pane -M`, `bind -n MouseDown1Status
switch-client -t=`) keeps psmux's built-in behaviour.

Double and triple clicks follow tmux's click timer: a second left press within 300 ms of the
first is `SecondClick1Pane` (no default), a third within 300 ms of the second is
`TripleClick1Pane`, and when the 300 ms run out after a second press it is `DoubleClick1Pane`.
The defaults are tmux's: a double click selects the word under the pointer and a triple click the
line, enter copy mode for it, show it for 0.3 s, copy it (paste buffer and Windows clipboard) and
leave copy mode; over a program that asked for the mouse the program gets the clicks instead, and
with `pwsh-mouse-selection` on psmux's own word and line selection is used. The status line has
`SecondClick1Status`, `DoubleClick1Status` and `TripleClick1Status` with no default. The window is
300 ms as in tmux, which has no option for it (`KEYC_CLICK_TIMEOUT`).

### Right click paste in programs that track the mouse

A program that turns on mouse reporting (Claude Code, OpenCode, vim with `mouse=a`) receives the
right click itself, as in tmux, so psmux's right click paste does not happen there. To paste the
Windows clipboard on a right click everywhere, through the bracketed paste route the program
expects ([#796](https://github.com/psmux/psmux/issues/796)):

```tmux
bind -n MouseDown3Pane { refresh-client -l ; paste-buffer -p }
```

or keep the plain right click and paste on Alt+right click:

```tmux
bind -n M-MouseDown3Pane { refresh-client -l ; paste-buffer -p }
```

`refresh-client -l` stores the Windows clipboard as a new paste buffer (tmux asks the terminal for
its clipboard; psmux reads it directly, so it is there before `paste-buffer` runs), and
`paste-buffer -p` wraps it in bracketed paste markers when the program asked for them.

A binding's command list can be written as a tmux brace block, on one line or several:

```
bind -n F8 { set -g @a 1; set -g @b 2 }
bind -n F9 {
  if -F '#{pane_in_mode}' { send -X cancel } { copy-mode }
}
```

`list-keys` prints the block as its command list (`set -g @a 1 \; set -g @b 2`).

A command given as one quoted argument is read as a command string, as in tmux: its `;` separates
commands and the quotes inside it are its commands' own. The first line below binds the same list as
the block above, and the second names the window `x y`:

```
bind -n F8 'set -g @a 1; set -g @b 2'
bind r 'rename-window "x y"'
```

### Extended keys from the host terminal

A host terminal that reports modified keys in the `CSI u` form (Windows Terminal with
extended keys on, WezTerm, Kitty, xterm with `modifyOtherKeys`) is understood on both
input paths, so `Shift+Enter`, `Ctrl+Enter` and the like reach a bound key or the pane
as the key they are (#654). A `CSI u` that arrives inside a paste stays text.

Known boundary: under Git Bash's mintty the psmux client runs behind Cygwin's
pseudo console, and that conhost drops a `CSI u` it does not recognise before psmux
sees it when virtual terminal input is off. Modified keys reported that way do not
reach psmux there. This is a limitation of the host, not something psmux can recover;
Windows Terminal and WezTerm are the hosts where extended keys are verified.

A key name psmux cannot parse is never dropped silently. `psmux bind-key WheelUpPain ...` prints
`unknown key: WheelUpPain` and exits 1, like tmux; the same line in a config file is reported in
the boot summary and in `~/.psmux/config-warnings.log` (see [diagnostics.md](diagnostics.md)).

## Custom Key Bindings

```tmux
# Bind in prefix table (default)
bind-key h split-window -h
bind-key v split-window -v

# Bind in root table (no prefix needed)
bind-key -n C-h select-pane -L

# Restore the pre-issue-488 bare PageUp behavior
bind-key -n PageUp copy-mode -u

# Bind inside copy mode
bind-key -T copy-mode-vi v send-keys -X begin-selection

# Repeatable binding (stay in prefix mode)
bind-key -r H resize-pane -L 5

# Unbind a key
unbind-key C-b

# Unbind all
unbind-key -a
```

Default bindings are loaded into the `prefix` table like any other binding, so `unbind-key <key>`
really does remove a default rather than being shadowed by it.

## Confirmation Prompts (confirm-before)

By default, destructive keybindings like `Prefix + x` (kill-pane) and `Prefix + &` (kill-window) show a y/n confirmation prompt before executing. This uses the `confirm-before` wrapper, matching tmux behavior.

### Skipping Confirmation

To bind kill commands **without** confirmation, bind the command directly in your config:

```tmux
# Kill pane immediately (no y/n prompt)
bind-key x kill-pane

# Kill window immediately (no y/n prompt)
bind-key & kill-window

# Kill session on a custom key (no prompt)
bind-key X kill-session
```

### Adding Confirmation to Any Command

You can wrap any command with `confirm-before` to require y/n confirmation:

```tmux
# Confirm before killing pane (this is the default)
bind-key x confirm-before -p 'kill-pane #P? (y/n)' kill-pane

# Confirm before killing window (this is the default)
bind-key & confirm-before -p 'kill-window #W? (y/n)' kill-window

# Confirm before killing session
bind-key X confirm-before -p 'kill-session? (y/n)' kill-session

# Confirm before detaching
bind-key d confirm-before -p 'detach? (y/n)' detach-client
```

The `-p` flag sets a custom prompt string. Without it, a generic prompt is shown.
