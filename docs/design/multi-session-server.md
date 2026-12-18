# Design: a shared multi session server (issue #798)

Status: stage 1, steps 1 and 2 implemented, step 3 item 1 in part (sub step
1a, see section 11). Step 1 is the switch (`PSMUX_SERVER_MODE`
and `server-mode`); step 2 is a minimal shared server behind it (one process per
namespace holding its sessions, see "Step 2 (implemented)" below). Everything else
here is still a proposal.

> **Owner ruling, 2026-10-17. This overrides anything below that disagrees with it.**
>
> 1. The shared server is a **switch**, not a structural change. It is turned on with
>    `PSMUX_SERVER_MODE=shared` (or `set -s server-mode shared`) and turned off by
>    unsetting it. With the switch off, psmux runs exactly the code it runs today.
> 2. **Everything** for the shared server lives behind that switch. No PR may change
>    the code path a default (per session) build runs, not even as a "zero behaviour
>    change" refactor. Stage 0 as first written (refactors of the shared code paths)
>    is withdrawn; the stage 0a id allocator (PR #838, 13064512) was merged and then
>    reverted for this reason.
> 3. There is **no planned default flip**. Stage 4 is withdrawn. One server per session
>    stays the default; the shared mode stays opt in for as long as the owner decides.
> 4. Multiple servers stay possible: each `-L` namespace is its own server, and in
>    shared mode each one hosts many sessions, like tmux. Every number below was
measured on master `98392248` (psmux 3.4.0, Windows 11 26200) with a private
`PSMUX_DATA_DIR` and a unique `-L` namespace, or counted with `grep` over `src/`,
`crates/`, `tests/` and `tests-rs/` at that commit. Where something could not be
measured it says so, in the last section.

## 1. The question

Today psmux runs one server process per session. tmux runs one server per socket
(`-L name` or `-S path`) and that server holds every session on the socket. Issue
#798 asks whether psmux will move to the tmux model. The owner's answer is yes, with
three conditions:

1. Multiple servers must still be possible: each `-L` namespace is one server, and
   each server hosts many sessions, exactly like tmux.
2. It ships as an opt in switch, step by step, and today's one server per session
   model stays the default. Turning the switch off must always give back exactly
   today's behaviour (see the owner ruling at the top).
3. Every step must be shippable, reversible and tested on its own, because a bug in
   the process model is the kind that takes weeks to find on a project with 3.7k stars.

A contributor (tanaeakihiko) also asked whether cross session `move-window` and
`link-window` could be done inside the current architecture first. Section 4 answers
that with measurements.

## 2. Goals and non goals

Goals

* `-L ns` names one server; `new-session` in a namespace that already has a shared
  server adds a session to it instead of starting a process.
* Window ids `@N` and pane ids `%N` unique across a server, as in tmux, so a bare
  `%N` or `@N` is never ambiguous.
* Server, session, window and pane option scopes with tmux's inheritance chain
  (`set -g` reaches every session that does not override it).
* Server wide paste buffers, key tables, global environment and global hooks.
* Cross session `move-window`, `join-pane`, `swap-pane`, `link-window`, real session
  groups, and `switch-client`/`choose-tree` without a client reconnect.
* A panic while serving one session must not end the others.
* Older clients, scripts and plugins keep working against a shared server without
  being changed.

Non goals

* Changing the default. The shared mode is opt in only (owner ruling).
* Changing the code that a default (per session) build runs.
* A Unix socket, or any change to the TCP plus key file transport.
* Moving a live ConPTY between processes (section 4.3 explains why).
* Merging namespaces. `-L a` and `-L b` stay separate processes forever, which is
  also the user's escape hatch for isolation.

## 3. Inventory: everything that assumes one server is one session

### 3.1 How the state is shaped today

* `AppState` (`src/types.rs:1477` to `2039`) is one struct with **225 public fields**.
  It mixes server state (key tables, paste buffers, control clients, the warm pane
  pool, `socket_name`), session state (`session_name`, `session_id`, `active_idx`,
  `last_window_idx`, hooks, environment, user options, 54 session scoped options as
  flat fields) and per client UI state (copy mode cursor, prompt, drag state).
* `run_server` (`src/server/mod.rs:2088` to `8990`) is a single **6,900 line
  function**. It keeps **43 locals** before its main loop, about 25 of which are per
  session render caches and timers (`state_dirty`, `cached_dump_state`,
  `cached_windows_json`, `last_client_activity`, `echo_pending_until`, ...).
* `CtrlReq` (`src/types.rs:3200` to `4034`) has about **232 variants**, matched at
  **761** sites. None of them says which session it is for, because the process is
  the session.
* `app.windows` alone is touched at **653** sites in `src/`; the session level fields
  (`windows`, `active_idx`, `session_name`, `user_options`, `environment`, `hooks`,
  `next_win_id`, `next_pane_id`) at **1,009** sites in `src/` and **1,058** in
  `tests-rs/` (82 files touch `app.windows`/`app.active_idx` directly, 148 build an
  `AppState`).

### 3.2 Call site inventory

| Area | What assumes one session per process | Count |
|---|---|---|
| Registry files | `<ns>__<session>.port/.key/.pid/.sid` written and read through `port_file`/`key_file`/`pid_file`/`sid_file` helpers | 232 hits in 14 files; 10 sites enumerate `*.port` in the data dir (`main.rs` ls, 3 in `client.rs` pickers, 6 in `session.rs`) |
| `port_file_base()` | "this server's one registry name" | 57 |
| Warm standby | `__warm__` server claimed and renamed into a session | 61 hits in 11 files; `warm` in 916 lines of 25 files; `app.warm_pane` at 87 sites |
| CLI routing | `PSMUX_TARGET_SESSION` repointed by the CLI to pick a server | 18 `set_var` sites; `resolve_routing_target` 6 |
| `$TMUX` | `path,port,0`; the third field is always `0`, and `session_base_owning_tmux_port` maps a port back to a session (`session.rs:3092`). With several sessions on one port it returns whichever `.port` file `read_dir` yields first | `set_tmux_env` 7 sites |
| Unqualified ids | `cli_resolve_unqualified_id` (`main.rs:330`) asks every server for `%N`/`@N` and **refuses as ambiguous** when two sessions both own it (#627) | 6 sites |
| Session ids | `allocate_session_id` uses a data dir counter file plus a lock file; already unique across servers | 12 `.session_id` sites |
| Window and pane ids | `next_win_id`/`next_pane_id` per `AppState` | 44 sites in 6 files |
| Cross session refusals | `foreign_session_in_spec` + `cross_session_refusal` for move-window, link-window, swap-pane, new-window | 6 + 4 sites |
| Join pane proxy | `proxy_pane.rs`, `cross_session.rs`, `cross_session_server.rs` | 893 lines, 38 hits in 8 files |
| switch-client | Server sends a `SWITCH <session>` directive and the client reconnects to the other server (`server/mod.rs:7168`, `7286`; `client.rs:4169`) | 4 sites |
| Session end | `std::process::exit` from `KillSession`, 4 `destroy-unattached` paths, `exit-empty`, `kill-server` x3, warm orphan | 106 `process::exit` hits in 5 files; in `server/` 9 real calls plus 3 calls of `shutdown_this_server` |
| kill-server (#649) | `kill_server_targets` builds one target per `.port` file, no dedupe by port or pid | 76 hits in 14 files |
| Session groups | `session_group` is a label only | 17 hits in 5 files |
| exit-empty, destroy-unattached | session teardown is process exit | 22 hits |
| Attached clients | `attached_clients`, `client_registry`, `control_clients` | 21, 37, 39 |
| Control mode | `%sessions-changed` is emitted only when a control client attaches (`control.rs:222`), never when another session is created or killed, because the server cannot see other sessions | 8 hits |
| Hooks | `app.hooks`, one map per process | 45 |
| Options | `user_options` one map per process (`types.rs:1822`, doc comment: "psmux's one `user_options` map"); catalog has 13 server, 54 session, 23 window, 4 pane options, all stored as flat `AppState` fields with no global layer | 79 + 8 |
| Environment | `app.environment` / `env_scopes` | 43 |
| Buffers and key tables | per process (tmux: server wide) | 100 and 33 |
| Process statics | 107 `static` items in `src/`. Server wide wake flags (`PTY_DATA_READY`, `WAKE_TX`, `CPR_DATA_PENDING`) are fine in one process; pane keyed tables (`PIPE_WRITERS`, `DEVICE_REPLIES`, `PANE_PALETTES`) are keyed by pane id and **need server unique pane ids**; client tables (`FRAME_PUSH_SLOTS`, `DIRECTIVE_CHANNELS`, `PERSISTENT_STREAMS`) are broadcast by `send_directive_to_all_clients` (6 sites) and **must become session scoped**; `SERVER_NAMESPACE` is fine |
| Panic handling | the panic hook (`server/mod.rs:2101`) deletes this session's registry files; only 9 `catch_unwind` hits in 2 files, none around request dispatch | 9 |
| Blocking in the loop | 14 `thread::sleep` and 5 blocking `output()`/`wait()`/`recv()` calls inside the main loop body. Today they stall one session; in a shared server they stall all of them | 19 |

### 3.3 Runtime probes (two detached sessions `A` and `B` in one namespace)

| Probe | Result today | tmux 3.4 |
|---|---|---|
| `list-panes -a -F '#{session_id} #{window_id} #{pane_id}'` | `A $0 @1 %1`, `A $0 @2 %2`, `B $1 @1 %1`: **window and pane ids collide** | ids unique per server |
| `set -g @x fromA` then `show -gv @x` in B | `invalid option: @x` | `fromA` |
| `set -g status-left AAA` in A, read in B | B still `[#S] ` | `AAA` |
| `setenv -g FOO bar` in A, `showenv -g FOO` in B | `unknown variable: FOO` | `FOO=bar` |
| `set-buffer hello` in A, `list-buffers` in B | empty | `buffer0` |
| `new-session -d -t A -s G` | G gets its own new window `@1` with a different shell, `session_grouped=0`, a new window in A never appears in G | G shares A's windows |

Process cost of the model, 7 sessions plus the standby: 8 server processes, each
15.7 to 18.2 MB working set, 4.0 to 7.4 MB private, 21 to 38 threads, about 240
handles. `ls` across 7 servers took 33 ms and `list-panes -a` 27 ms.

Creation latency in the same namespace (6 samples each):

| Operation | Median | Range |
|---|---|---|
| first `new-session -d`, cold | 379 ms | one sample |
| `new-session -d` claiming the warm standby | 362 ms | 356 to 364 |
| `new-window` | 16 ms | 15 to 25 |
| `split-window` | 19 ms | 18 to 26 |

A second session costs about 20 times a new window. Inside a shared server a new
session would be a session object plus one pooled pane, so it should approach the
new-window number. That is a projection, not a measurement.

### 3.4 Consumers outside `src/`

* **Claude Code teammate backend** (`docs/claude-code.md`): `new-session -d -s
  <team> -- cat`, then `split-window`, `send-keys`, `respawn-pane`, `set-option -p`
  all against bare `%N`. In a shared server `%N` must be unique server wide or these
  commands hit the wrong pane. Pinned by `tests/test_issue580_teammate_backend.ps1`.
* **psmux-resurrect** talks only through the CLI (`list-sessions`, `has-session`,
  `new-session -P -F '#{pane_id}'`, `split-window -t`). `restore.ps1:185` already
  carries a workaround: "with a second session alive [bare `%id` targets] can land on
  the wrong server". Server unique ids remove the reason for it.
* **psmux-continuum** uses `session-created` and `client-attached` hooks. In a
  shared server `session-created` fires inside the same process for every new
  session, which is tmux's behaviour; today each process fires it once for itself.
* **Periodic work and hook affinity** (raised by MattKotsenas). psmux-continuum runs
  its own save loop. Driving it from the status refresh instead, the way
  tmux-continuum does with a `#()` job in `status-right`, would today run the save
  once per SERVER, so N times per interval in a namespace with N sessions, although
  one save already covers every session. tmux does not deduplicate this by hook
  scope either: a `#()` job is cached per client (`format_job_get`, format.c:396 to
  403, `ft->client->jobs`), so two attached clients run it twice, and
  tmux-continuum stays correct only because the script itself checks a last save
  timestamp (`@continuum-save-last-timestamp`) and returns early. The rules for
  psmux:
  * In shared mode a server or session event (`session-created`,
    `session-closed`) fires once in the one server, for that session; a status
    `#()` job runs once per attached client, as in tmux.
  * Work that covers the whole namespace must be idempotent per interval no matter
    how often it is triggered: the plugin keeps a namespace wide timestamp (a
    server option `@continuum-save-last-timestamp`, which is shared in shared mode,
    or a file in the data dir in today's mode) and returns early, exactly like
    tmux-continuum.
  * Stage 1 adds a test: two sessions in one shared namespace with a status driven
    save fire it once per interval, and with one server per session the timestamp
    check still keeps it to one save.
* No plugin in `psmux-plugins` reads `.port` or `.key` files directly (grep over
  `*.ps1`, `*.psm1`, `*.conf`).

### 3.5 Test suite assumptions

* 930 `tests/*.ps1` suites. 532 read `.port` files, 410 read `.key` files, 65 name
  `__warm__` or `server -s`, 142 find psmux processes through `Get-Process` or
  `Win32_Process`, 93 kill psmux by name, 869 run `new-session`, 379 `kill-server`.
* 31 suites hard code `%0`..`%9` or `@N` literals.
* `tests-rs/`: 389 files, 5,345 `#[test]`; 148 construct `AppState` directly.

The registry compatibility rule in section 6.6 exists so the 532 and 410 suites need
no edit: in shared mode every session still has its own `.port` and `.key`.

## 4. Can cross session move-window or link-window work today?

### 4.1 What exists: the join-pane proxy

`join-pane -s S:0.0 -t T:1` across sessions extracts the pane in S, keeps the real
ConPTY and child in S's process, and gives T a `ProxyMasterPty` that tunnels input
and output over a loopback TCP connection (`src/proxy_pane.rs`,
`src/cross_session_server.rs`). Output reaches the tunnel as a tee in `PIPE_WRITERS`.

### 4.2 Measured cost and failure modes

Keystroke to screen latency, `tests/keylat.cs` against an attached client, pane
running `tests/echo_load_child.cs`, oracle `cell:0,0`, 80 keystrokes per cell:

| Pane | Median | p90 | p99 | Max | Missing |
|---|---|---|---|---|---|
| native pane in T | 1.90 ms | 2.35 ms | 2.63 ms | 2.69 ms | 0 |
| pane joined from S (proxied) | 2.01 ms | 2.42 ms | 2.91 ms | 3.54 ms | 0 |

The tunnel costs about 0.1 ms at the median and 0.3 ms at p99. The `join-pane` call
itself took 21 to 24 ms. **Latency is not the problem. Ownership is.**

Failure modes, each reproduced:

1. **Moving the last pane of a session kills it.** With S holding one pane, `join-pane
   -s S:0.0 -t T:0` exits 0, S's server process exits (its window list is empty),
   and the real shell dies with it (source server and moved shell both gone two
   seconds later). T keeps a pane reporting `pane_dead=0` and `pane_current_command
   =shell` whose keystrokes go nowhere: in the latency harness 65 of 65 keystrokes
   timed out. `S.pid` and `S.sid` are left behind in the data dir. tmux moves the
   pane and destroys the empty session.
2. **Killing the source kills a pane the user sees in another session.** With S
   kept alive by a second window, `kill-session -t S` ended the moved shell; T's
   pane again stayed `pane_dead=0`, no `pane-exited` fired.
3. **Pane identity changes.** S's `%1` became `%3` in T. tmux keeps `%1`.

Status: failure modes 1 and 2 are fixed in place (see `tests/test_joinpane_proxy_ownership.ps1`):
the source server now stays up as a host for a forwarded pane after its own session
ends (registry files removed, name released, not listed), exits once the pane is over,
and a proxy whose host is gone reads as an exited child, so the target fires
`pane-exited` / `pane-died` and honours `remain-on-exit`. The same fix found that the
proxy pane took "highest id in the tree plus one" as its id, which a later split
could hand out again (`%1 %3 %3 %2 %4` measured); it now takes the allocator's next
id. Failure mode 3 stays as documented: pane ids are per server today, so a moved
pane gets an id of its new server until ids are server or namespace unique (stage 0a
and 0g).
4. **Two processes own one pane.** Resize travels over a separate control connection,
   `pane_pid` names a process whose parent is another server, and `kill-server` in
   one namespace has to find the owner by scanning.

### 4.3 Can the ConPTY itself be handed to the other process?

Measured with a probe (`CreatePseudoConsole` from kernel32, then `GetHandleInformation`
and `DuplicateHandle`):

* `HPCON` is **not** a kernel handle. Both calls fail with `ERROR_INVALID_HANDLE` (6).
  It is a pointer into the creating process's heap.
* That heap block holds three real handles (signal pipe, pty reference device,
  conhost process). All three, and the input and output pipe ends, can be duplicated.

So a transfer would mean duplicating five or six handles into the target and
rebuilding the undocumented `PseudoConsole` struct there so `ResizePseudoConsole`
and `ClosePseudoConsole` work. That depends on a kernel32 implementation detail that
Microsoft can change in any update, and the child process stays parented to the
original server. It is not a foundation for a feature users rely on.

### 4.4 Answer to tanaeakihiko

`move-window` across sessions could be built today as "proxy every pane of the
window", and it would be fast (about 0.1 ms per keystroke). It would also inherit
all four failure modes above for every pane of the window, and `link-window` cannot
be built that way at all: one window shown in two sessions needs one layout, one size
negotiation and one input arbiter, and today those live in two processes.

Recommendation: do not extend the proxy. Fix its two data loss bugs in place (refuse
or correctly hand over the last pane, and mark a proxied pane dead with `pane-exited`
when its tunnel closes), and implement `move-window`/`link-window` as in process
moves in the shared server (stages 2 and 3). In a shared server a cross session move
is a `Vec` move under one lock, with no tunnel at all.

## 5. How tmux does it

Read from `server.c`, `session.c`, `window.c`, `server-fn.c`, `cmd-find.c`,
`options.c` and `environ.c` in the local tmux checkout (`2848a125`).

* **Sessions.** A global red black tree `sessions`; `session_create` takes ids from a
  process global `next_session_id` and inserts the session (`session.c:111`). A
  session owns `windows`, a tree of **winlinks**, not windows.
* **Windows and panes are server objects.** `window.c` keeps the global `windows`
  tree and `all_window_panes`, with `next_window_id` and `next_window_pane_id` as
  file statics. That is why `@N` and `%N` are unique per server.
* **Winlinks.** A winlink is `(session, index, window)`. `server_link_window`
  (`server-fn.c:288`) adds a second winlink to the same window, refusing when both
  sessions are in the same group. `window_add_ref`/`window_remove_ref` count
  references; the window is destroyed when the last winlink goes. `move-window` is
  link then unlink. Session groups are sessions whose winlink sets are kept identical
  by `session_group_synchronize_to`.
* **Options.** Three global tables (`global_options` server, `global_s_options`,
  `global_w_options`, `tmux.c:36`). Each session gets `options_create(global_s_options)`
  (`cmd-new-session.c:273`), each window `options_create(global_w_options)`
  (`window.c:430`), each pane `options_create(w->options)` (`window.c:1308`). Lookup
  walks the parent chain. Hooks are options, so they follow the same chain.
* **Environment.** `global_environ` plus one `environ` per session; a child gets the
  merge. `TMUX` is `socket_path,server_pid,session_id` (`environ.c:282`) and
  `TMUX_PANE` is `%id` (`spawn.c:394`).
* **Targets.** `cmd_find_target` starts from the client's current state, or from the
  pane whose tty matches the client, or `TMUX_PANE` (`cmd-find.c:80`). A bare `%N`
  is looked up in the server wide pane tree, so it can never be ambiguous.
* **Exit.** `server_loop` (`server.c:266`) exits when `exit-empty` is on and no
  session remains (or when `exit-unattached` is on and no client is attached), after
  flushing clients and waiting for jobs.
* **Paste buffers and key tables** are file statics (`paste.c:35`,
  `key-bindings.c:109`): server wide.
* **Failure isolation.** None: tmux is one process, and `fatal()` ends every session
  on the socket. psmux must do better than that (section 8) because a Rust panic in
  one handler is recoverable and the user base is used to per session isolation.

## 6. The staged plan

Every stage is a separate release train item, ships behind a switch where it changes
behaviour, has its own test gate, and can be reverted without touching the stages
before it.

### Stage 0: withdrawn (owner ruling, 2026-10-17)

The items below were written as refactors of the code every build runs. Under the
owner ruling they may not land that way. Where the shared server needs any of them
(an id allocator, a session id on requests, per session loop state, option layering,
an exit funnel), it gets its own version inside the shared mode code, entered only
when the switch is on. The list stays here as a record of what the shared mode has to
provide, not as a plan for the default path. Each item, when built, is its own PR.

* **0a. Server owned id allocator.** Move `next_win_id`, `next_pane_id` and the
  forward id counter out of `AppState` into a `ServerIds` struct owned by the server
  and lent to the session. With one session per process the ids handed out are the
  same sequence as today. (First PR, section 11.)
* **0b. Session envelope on requests.** Connection threads attach a `SessionId` to
  every `CtrlReq` they send (always the one session). The main loop looks up `&mut
  AppState` by id. No variant changes shape; this is a wrapper at the channel.
* **0c. Per session loop state.** Move the ~25 per session locals of `run_server`
  into a `SessionLoop` struct stored beside the session.
* **0d. Option layering, internal only.** Introduce an option table with a parent
  link (server, global session, session; global window, window; pane). Today's flat
  fields become views that read through the chain. In a one session server the global
  and session tables are both present, so `set -g` and `set` keep their current
  observable results; parity suites against tmux decide where today's behaviour is
  already a bug.
* **0e. Process static audit.** Classify all 107 statics as server wide, pane keyed
  or client keyed, and move client keyed broadcasts behind a session filter that, with
  one session, is "all clients".
* **0f. Exit funnel.** Route the 9 `process::exit` calls and 3 `shutdown_this_server` calls in `server/` through one
  `end_session(app, why)` that, with one session, ends the process exactly as today.

Gate: full sweep green, perf gates unchanged, `cargo check`, targeted `tests-rs`.

### Stage 0g (optional, opt in): namespace unique ids in today's model

`PSMUX_NS_UNIQUE_IDS=1` makes each server lease blocks of window and pane ids from a
namespace counter file (the same lock file scheme `allocate_session_id` already uses,
one lock per block of 64, not per pane). This fixes the #627 ambiguity refusal and the
resurrect workaround without a shared server, and gives shared mode's id rules a
release of field testing early. Ids stop being dense; tmux scripts do not depend on
density, but 31 of our suites hard code literals and must be checked under the flag.

### Stage 1: opt in shared mode

Switch: environment variable `PSMUX_SERVER_MODE=shared` read by the CLI when it is
about to start a server, plus `set -s server-mode shared` in the config for the next
server start. The default stays `per-session`. A namespace is in shared mode only if
its server was started in shared mode; the mode is written to a namespace marker
(`<ns>.server`) so CLIs without the variable still route correctly.

#### Step 1 (implemented): the switch itself

The switch exists and nothing behind it is built yet. The contract:

* **Where it is read.** Only where a server is about to be started or the warm
  standby is about to be claimed: CLI `new-session` / `new` (which also covers the
  `attach` bootstrap from a config `new-session`, and the one shot `new-session -d`
  a server forwards to the CLI for `if-shell` and TCP), CLI `start-server` /
  `start` / `warmup`, the bare `psmux` and `-C` / `-CC` start (only when no live
  session is being attached to), `new-session` run inside a server (hook, key
  binding, command prompt: `execute_command_string` in `commands.rs`), the TCP
  `new-session` spawn route in `connection.rs`, and the top of the internal
  `psmux server` process, which every server process passes through however it was
  spawned (including the warm standby refill). Nothing else reads it: `ls`,
  `attach`, `kill-session`, `kill-server` and every other command behave as before
  whatever its value.
* **Values.** `PSMUX_SERVER_MODE` is `per-session` (the default) or `shared`.
  Unset, empty or only whitespace is unset. Case and surrounding spaces are
  ignored. If the variable is unset, the user's config file is scanned the way
  the CLI already peeks at `warm` and `priority` before a server exists: a top
  level `set` / `set-option` line (any flags) naming `server-mode`, last one wins,
  `set -u server-mode` means the default. Lines inside `if-shell` or a sourced
  file are not seen. Otherwise `per-session`. The environment outranks the config,
  as `PSMUX_PRIORITY` outranks `priority`.
* **Unknown values.** Any other value is an error, never a fallback, at exit 1
  with no server started or claimed:
  `psmux: PSMUX_SERVER_MODE: unknown value 'bogus' (expected per-session or shared)`
  and, from the config,
  `psmux: server-mode: unknown value 'x' in <file> (expected per-session or shared)`.
  This is stricter than `PSMUX_PRIORITY` (which warns and ignores) on purpose: a
  typo must never quietly run the other process model.
* **`shared` in step 1.** It is handed to `src/server/shared/mod.rs`, the only
  entry for the mode, which prints
  `psmux: shared server mode is not available in this build yet (step 1 of #798); ...`
  and exits 1. A start a running server makes on the user's behalf (hook, binding,
  prompt, TCP) shows the same text as a status message or an `ERROR:` reply and
  creates nothing. It never falls back to per session.
* **The warm pool.** The gate runs before the warm claim on every route, so a
  `shared` request is never served by the per session `__warm__` standby, and the
  standby is left parked and untouched (the E2E checks the process list before and
  after). If the switch says `shared` when a per session server tries to refill its
  standby, the new standby process refuses at its own entry, so no per session
  standby is created while the switch says shared. The shared server will not use
  the `__warm__` standby at all; it will keep spare panes in its own process.
* **`server-mode` as an option.** Known to `set` and `show` (a validation only name,
  so `show -s`, `show -g` and the customize list are byte for byte unchanged), and
  `#{server-mode}` expands. `show -s server-mode` answers the mode the server
  actually runs in, so on every server today `server-mode per-session`, whatever
  the asking shell's variable says. The mode is fixed when a server starts: `set -s
  server-mode per-session` on a per session server is a silent no op (so a config
  that names it, and a later `source-file` of that config, do not warn), and
  `shared` or an unknown value is refused at exit 1 (`server-mode cannot change on
  a running server`). tmux has no such option; it is psmux only.
* **Proof the default path is untouched.**
  `tests/test_issue798_server_mode_switch.ps1` runs one scenario (two
  `new-session`, `new-window`, `ls`, `list-windows`, `display-message`,
  `kill-session`, the registry file names, the server processes per session, the
  warm standby) with the variable unset, `per-session` and empty, and requires
  one identical signature, equal to a master build's when `PSMUX_BASELINE_EXE` is
  given. `tests-rs/test_issue798_server_mode_switch.rs` covers the parser.

#### Step 2 (implemented): a minimal shared server

`shared` now runs one server process per namespace that holds every session of
the namespace. Everything is in `src/server/shared/`; **no line of code a default
build runs was changed** (the step 1 gates already live in `shared/mod.rs`, and
only their `shared` branches changed). `tests/test_issue798_shared_server.ps1`
Part 0 checks that per commit.

**Shape.** Not run_server on a thread per session: run_server is written for a
process that is one session (it exits the process on kill-session, pushes frames
to every client of the process, sets the process environment and directory for
its session, owns the one wake channel), and making it reentrant would change the
default path. The shared server has its own loop (`server.rs`) and calls the per
session building blocks unchanged:

* `cli.rs`: the CLI side, entered from `gate_server_start`. `new-session` reads the
  namespace marker, starts the server if there is none (`psmux server
  --shared-server [-L ns]`, entered through `gate_server_process`), sends the
  request to the server's control listener, and without `-d` attaches by running
  the ordinary `attach-session -t <name>`. `start-server` starts the server.
  `-C`/`-CC` is refused (deferred).
* `server.rs`: the process. Each session is a full `AppState` with its own
  loopback listener; each accepted connection goes to the existing
  `connection::handle_connection` with that session's channel; one forwarding
  thread per session tags requests with the session and hands them to the one
  loop thread. Before a request the loop *enters* the session: it lends the
  server wide id counters to the session (`ids.rs`), and points what a pane child
  inherits (PSMUX_TARGET_SESSION, the job environment's `$TMUX`, the working
  directory) at that session. Every request runs inside `catch_unwind`; a panic
  ends that one session (files, clients, panes) and the others keep running.
* `dispatch.rs`, `frame.rs`: copies of run_server's arms for the requests step 2
  serves, each naming its source line at 0145958f, and the frame builder. A
  frame is pushed only to the session's own attached clients (through their
  directive channel; `types::push_frame` would reach every client of the
  process).
* `router.rs`, `reply.rs`: before a one shot connection reaches the protocol
  handler, its opening (`AUTH`, optional `TARGET`, command line) is peeked; a
  command the shared server does not run is answered by the ONE reply helper as
  `ERROR: unknown command: <name>`, byte for byte the per session server's
  unknown command reply (owner instruction on #865: the future error flag change
  only touches `reply.rs`).

**Registry layout (settles #844 for shared mode).** Session files keep today's
names and contents, per session: `<base>.port` (the session's own listener),
`<base>.key` (its own key), `<base>.sid`, `<base>.pid` (the shared server's pid,
the same for all its sessions), with `<base>` = `<ns>__<session>` or `<session>`.
Because each session keeps its own port, `ls`, `attach`, `has-session`,
`kill-session`, `kill-server` (the first of its per `.port` targets ends the
process), `$TMUX` and older CLIs work unchanged, and `$TMUX` never needs a port
tie break. New: one namespace marker per shared server in a directory of its own,
`<data>/shared/default.server` or `<data>/shared/L-<ns>.server` (the `L-` prefix
keeps `-L default` apart from the default namespace), holding `mode`, `pid`,
`creation` (so a recycled pid is never taken for the server) and the `port`/`key`
of the server's control listener. A server writes the data dir's reaper ownership
marker only once a `.port` names it, so the orphan reaper cannot take it during
start up, and removes it before its last `.port`.

**What step 2 serves.** new-session (`-d -s -n -c -x -y -e -P -F -A`, a shell
command or `--` argv), new-window, split-window, kill-pane, kill-window,
select-window, select-pane, next/previous/last-window, last-pane, rename-window,
send-keys, capture-pane, display-message, list-windows, list-panes, ls,
has-session, kill-session, kill-server, set/show-options, set/show-environment,
set-hook/show-hooks, bind/unbind-key, list-keys, switch-client (`-t <session>`,
`-n`, `-p`, `-l`, `-T`: the attached client follows today's `SWITCH` directive to
the other session's own listener; a window or pane in another session is refused
as deferred), and a real attached client (dump-state, keys, paste, resize, focus,
detach). Ids `@N`/`%N` are unique and
dense across the server. Scoping as in tmux: `set -g`, `set -s`, `setw -g`,
`setenv -g`, `set-hook -g` and key bindings are server wide (tried directly on
each session's own handler, not through its listener, and on sessions created
later by replay; that delivery is not routed or propagated again); session
options stay in their session. `show -s server-mode` answers `shared`.
kill-session ends one session; the server exits when its last session ends
(tmux with `exit-empty`). The per session `__warm__` standby is never claimed and
the shared server keeps no spare panes, so the first pane of every session is a
cold spawn. Pane shells inherit the server's environment as the launching shell
had it: the switch is never planted in it.

**Deferred to step 3 and later.** Control mode (`-C`/`-CC`); `switch-client` to a
window or pane of another session, `choose-tree` and the session chooser;
`rename-session`;
cross session move-window/join-pane/swap-pane/link-window and session groups
(`new-session -t` is refused; control mode and `new-session -t` from the CLI
came later, see section 11, step 3 item 2);
run-shell, if-shell, source-file, buffers, popups, menus and the rest of the
command set (refused with the unknown command reply); `update-environment` from a
later session's client (panes inherit the server's start environment); warm
spares inside the process; and per session status-interval hooks. A command run
from inside the loop (a hook, the config) that targets ANOTHER session of the
same server goes over TCP to that session's listener, which this same loop
serves, so it waits for its reply timeout; the server wide writes are delivered
from connection threads for exactly that reason. A hook's `set` of a user
option of a different session is different in some conditions. The known
differences below give these conditions. The config's options and bindings
are read for each session, but its commands, run-shell and plugin scripts run
once per server, in its first session, as tmux runs its config once (rounds
27: sharedfix1 for the commands and plugins, r27-shB for run-shell).

**Known differences from the per session model that are visible.** A single
unsupported command answers `ERROR: unknown command: <name>`; whether the CLI then
exits 1 depends on that command's CLI path, exactly as for any `ERROR` reply
today. A crash that `catch_unwind` cannot catch (stack overflow, abort, a native
fault) ends every session of the namespace (section 8).

A line on a connection for one command to the `listener` of session A can name
session B, for example `server-info -t B:` or `info -t $1`. The `listener` then
sends the line to B before the alias changes it to `show-messages`, and the
summary shows B. The same target with `show-messages` or `showmsgs` shows A.

The `uptime` line shows the time since the `created_at` value of the session.
Each session in the `shared` mode uses the value from its `AppState`. Two
sessions can show the same `uptime`. All sessions of the `shared` server show
the same `pid`.

A hook's `new-session` makes its session after the hook, in the same loop cycle
or in the next cycle. Thus a subsequent command of the same hook cannot find the new session.
The session is always made as with `-d`, and the client stays in its session.
When the start is correct, no message shows, as in `tmux` without `-P`. The
`per-session` mode shows `created session 'NAME'`.

When the start is not correct, the error shows on the status line of the hook's
session at the next frame of that session. With no `-c` or a relative `-c`, the
start directory of the hook's session must be an absolute directory that is on
the disk. If it is not, the start gives an error, but the `per-session` mode
makes the session.

A hook of A can set a user option of a different session B, or remove it with
`-u`. The command then operates on the state of B in the loop, after the
request of A. This occurs only when the command agrees with all of these
conditions, after psmux changes the target `B`, `B*` or `=B` to `B:`:

- The command is `set` or `set-option`, with no flags other than `-t`, `-q`
  and `-u`.
- The command has one `-t`, and its target names only the session, for
  example `B` or `B:`.
- The option name starts with `@`, has one or more ASCII letters, numbers,
  `_` or `-` after it, and is not `@plugin`.
- The command has no value with `-u`, and one value without `-u`.
- No word has a space, a quote, `;`, `\` or `#`, and the value does not start
  with `-`.
- The words have one space between them.

Two such commands for B in one hook keep their sequence, thus
`set -t B: @x 1 \; set -t B: @x 2` gives `2` on B. If B stops before the loop
gets to the command, the command does not operate.

The loop operates these commands at four points of each cycle. The part of the
cycle between two such points is an interval. An interval is one request, the
`upkeep` of all the sessions, or all the session starts in the queue of the
hooks. When a command for B goes to the control port of B, each subsequent
command for B in the interval also goes to the port. This occurs also when the
command agrees with the conditions.

Thus the two commands of `set -t B: @x "a b" \; set -t B: @x c` go to the
port, as before. An interval can hold more than one hook. If a hook sends a
command for B to the port, a `set` for B in a subsequent hook of the interval
also goes there.

The errors of other commands for a different session show where they showed
before. For example, the hook `kill-window -t B:9 \; set -t B: @x 1` shows
`can't find window: 9` on the status line of B, and the `set` also sets `@x`
on B. In `tmux`, the error stops the remaining commands of the group
(`cmd-queue.c`).

Other commands for a different session keep the previous path through the
control port of that session. These include `new-window`, `split-window`,
`send-keys`, each server wide write, and each other `set`. Such a command can
operate after a subsequent command of the same hook.

A command for B on the port can come from one interval, and a `set` for B in
the loop from a subsequent interval. These two commands can operate in the
opposite sequence. This also applies to a server wide write and to a command
from a thread other than the loop. This can change the result when they write
or read the same option.

This also applies to a hook of B that the command on the port starts. For
example, the hook of one request sends
`new-window -t B:`, the `after-new-window` hook of B sets `@x`, and the hook of
the next request sends `set -t B: @x c`. The `set` can operate before the hook
of B, and then B keeps the value from the hook of B.

**Measured** (`tests/perf_issue798_shared_vs_per_session.ps1`, 5 rounds of three
`new-session -d` in a fresh namespace, Windows 11 26200, metrics JSON in
`~/.psmux-test-data/metrics/`):

| | per session | shared |
|---|---|---|
| first `new-session -d` (starts the server) | p50 232 ms | p50 93 ms |
| second and third `new-session -d` | p50 237 ms | p50 35 ms |
| server processes for 3 sessions | 3, plus the `__warm__` standby | 1 |
| server working set / private bytes | 48.1 MB / 12.7 MB, plus 15.1 MB standby | 9.9 MB / 3.3 MB |

Pane shells are separate processes in both modes and are not counted. The
shared server's later sessions are close to the cost of `new-window`, which is
what section 3.3 projected.

**Tests.** `tests/test_issue798_shared_server.ps1` (end to end, 102 checks),
`tests/test_issue798_server_mode_switch.ps1` (step 1's default path proof,
unchanged Part 1, against a master build), `tests-rs/test_issue798_shared_server.rs`
(allocator, router, reply helper, marker) and
`tests-rs/test_issue798_shared_server_requests.rs` (a panicking request ends only
its session and keeps the ids; each request runs with its own session entered).

What the later steps add in shared mode (the original stage 1 list):

* `new-session` in a namespace with a live shared server sends `new-session` to it.
  The server creates an `AppState` (session) with a spare pane from its in process
  pool. No standby process is involved for the second and later sessions.
* Registry: the server writes the same four files per session as today. `.port` and
  `.pid` are identical across its sessions, `.key` is **per session**, `.sid` is the
  session id. The server maps the key used in `AUTH` to the session. An old CLI, a
  plugin or a test that reads `S.port` and `S.key` reaches session S with no protocol
  change.
* `$TMUX` third field carries the session id (tmux parity), and
  `session_base_owning_tmux_port` uses it to break the port tie.
* Window and pane ids unique per server (stage 0a allocator, shared).
* `kill-session` ends one session; the process exits when the last session ends and
  `exit-empty` is on. Today it also exits with `exit-empty off` (#897 D): an empty
  shared server has no `.port` file for `kill-server` to find and would be exposed
  to the orphan reaper, so honouring the option waits for both of those (step 3).
  `kill-server` ends the shared server once:
  `kill_server_targets` dedupes by `(port, pid)`.
* Frames, directives and `DETACH` go only to the clients of the affected session.
* `%sessions-changed` is sent to every control client on create and destroy.
* `set -g`, `setenv -g`, buffers, key tables and global hooks become server wide,
  which is what tmux users expect and what section 3.3 shows is missing.
* Still refused in stage 1, with the current messages: cross session move-window,
  link-window, swap-pane; session groups keep today's behaviour.
* Mixed namespaces: a namespace can hold a shared server and older per session
  servers at the same time (left over from before the switch). Everything that
  enumerates `.port` files already handles many servers, so `ls`, `has-session`,
  `attach` and pickers see both kinds.

Gate: section 7 in full, twice (both modes), plus the shared mode only suites.

### Stage 2: cross session moves in shared mode

* `move-window -s A:2 -t B:` moves the `Window` between two `AppState`s in one
  process. Ids are kept.
* `join-pane`, `swap-pane`, `break-pane` between sessions of one shared server become
  in process tree moves (done in round 23, section 11 step 3 item 5). (Their forms inside one session, and move-window and
  swap-window inside one session, are served since round 22, see section 11.) The proxy remains only for moves between different servers
  (different namespaces, or a mixed namespace), and only after its stage 0 bug fixes.
* Parity suites: tmux 3.4 transcripts of each command and its error strings.

### Stage 3: shared windows, groups, and in process switching

* Window storage moves to a server slab keyed by window id; a session holds winlinks
  `(index, window id)` with reference counts, as in tmux. This is the largest
  refactor (653 `app.windows` sites) and lands only after stage 2 has shipped.
* `link-window` and `unlink-window` with tmux semantics; `window_linked_sessions`
  becomes a real count.
* Session groups (`new-session -t`) share winlinks. A first slice without the
  slab is in (section 11, step 3 item 2): the group's windows live in one
  member and are lent to the member a request runs for.
* `switch-client -t`, `-n`, `-p`, `-l` and `choose-tree` switch sessions inside the
  server; the `SWITCH` reconnect remains for targets on other servers.

### Stage 4: withdrawn (owner ruling, 2026-10-17)

There is no planned default flip. The text below is kept only as a record of the old
plan. If the owner ever reconsiders, these were the minimum conditions:

* Three consecutive releases with shared mode available, and the full sweep green in
  both modes on every release candidate.
* No open P1 or data loss issue that reproduces only in shared mode.
* Perf gates (section 9) green in shared mode on the reference machines.
* The owner signs off.

Then `server-mode` defaults to `shared`, and `PSMUX_SERVER_MODE=per-session` stays
supported for at least two more releases.

## 7. Test strategy

* **Both modes, full sweep.** `tests/run_all_tests.ps1` gains a `-ServerMode
  shared|per-session` switch that exports `PSMUX_SERVER_MODE` for every suite. CI
  runs both. The registry compatibility rule is what lets the 532 suites that read
  `.port` run unchanged.
* **Known mode dependent suites.** The 65 that name `__warm__` or `server -s` and the
  142 that count psmux processes assume one process per session. Each gets an explicit
  expectation per mode rather than a skip; a suite that silently passes in the wrong
  mode is worse than a failing one. The 93 that kill psmux by name must not run in
  parallel with anything (already a known hazard).
* **New shared mode suites.**
  * isolation: two sessions, `set -g`, `set`, `setenv -g`, buffers, bind, hooks, each
    checked from the other session against tmux's answers;
  * ids: 50 sessions x 4 windows x 3 panes, all `%N` and `@N` unique, `TMUX_PANE`
    resolves to the right session from inside each pane;
  * teardown: kill-session, exit-empty, destroy-unattached, kill-server, crash of one
    session (section 8) with the others still answering and typing;
  * registry: old CLI binary (3.4.0) against a shared server for `ls`, `attach`,
    `send-keys`, `kill-session`;
  * churn: 500 create/kill cycles, then zero leaked panes, conhosts, threads, handles;
  * plugins: resurrect save and restore, continuum, teammate backend (#580).
* **Parity vs tmux 3.4 in WSL.** One script drives the same command list through
  `tmux -L x` in WSL and `psmux -L x` and diffs the outputs: id formats, option
  inheritance, `list-sessions -F`, `move-window`, `link-window`, group behaviour,
  error strings. Extends the existing parity suites (19 `*parity*`/`tmux_*` files).
* **Unit tests.** `tests-rs` tests construct `AppState` directly (148 files); stage 0
  keeps that constructor working and adds a `ServerState` builder for multi session
  cases. Unit tests must not start servers (AGENTS.md).

## 8. Failure isolation

The risk the owner named. Today a crash ends one session; in tmux it ends all of
them. Shared mode must sit in between, and say honestly where it cannot.

* **Dispatch boundary.** Every request for a session runs inside
  `catch_unwind(AssertUnwindSafe(..))` together with that session's timer tick. A
  caught panic quarantines **that** session: append to `crash.log` with the session
  name and backtrace, kill its panes, remove its registry files, send its clients a
  `DETACH` with a reason, emit `%session-closed` / `%sessions-changed`. The other
  sessions keep running. Release profile keeps `panic = unwind` (it does today; there
  is no `panic` key in `Cargo.toml`).
* **Panic hook.** Today it deletes the registry files of the process's session. In
  shared mode it must only log; cleanup belongs to the quarantine path, otherwise a
  caught panic would unpublish every session.
* **Poisoned locks.** Pane parser mutexes are shared with reader threads. After a
  caught panic every `lock()` on that session's panes uses `into_inner` and the
  session is torn down anyway, so poisoned state is never read by another session.
* **What cannot be caught.** Stack overflow, out of memory, a panic during unwind,
  `abort`, and native faults in ConPTY or the console APIs end the process and every
  session in it. That is tmux's blast radius and is the residual risk of the mode.
  Mitigations: shared mode stays opt in; users who want isolation keep using one
  namespace per session, which stays a first class configuration; crash reports
  include the session that was being served.
* **Head of line blocking.** 19 blocking calls in the loop body (section 3.2) stall
  one session today and all sessions in shared mode. Stage 1 must move them off the
  loop (worker thread plus reply channel) and add a loop watchdog that logs any
  iteration over 200 ms with the request that caused it.
* **Per session state.** No session may hold a reference into another session's
  state except through ids resolved at use time; stage 3's window slab is the one
  place sessions share objects, and it is reference counted.

## 9. Performance gates

Existing gates, run in both modes, must not regress against per session mode on the
same machine and build:

| Gate | Suite | Baseline measured for this document |
|---|---|---|
| keystroke to screen | `tests/test_keystroke_latency_gate.ps1` | echo child median 1.90 ms, p99 2.63 ms |
| startup to prompt | `tests/bench_startup_latency.ps1`, `tests/probe_attach_latency.ps1` | not rerun here |
| new-session / new-window / split | `tests/test_creation_latency_gate.ps1` | 362 / 16 / 19 ms medians |
| burst typing | `tests/test_burst_typing_benchmark.ps1` | not rerun here |
| idle CPU, memory | perf metrics envelope (`perf_metrics_common.ps1`) | 15.7 to 18.2 MB working set per session server today |

Shared mode specific gates:

* keystroke latency in session A while session B runs a flood of output (like `yes`):
  A's p99 within 1 ms of A alone. This is the cost of sharing one loop and one
  `PTY_DATA_READY` wake, and the number most likely to regress.
* frame build cost scales with the attached session only, not with the total number
  of sessions in the server.
* `ls` and `list-panes -a` with 20 sessions: one connection, not 20.

## 10. Migration and compatibility

* **Registry format** unchanged in shape (section 6, stage 1). New: the namespace
  marker `<ns>.server` holding `mode`, `port`, `pid:creation_time`. Older psmux
  versions ignore it.
* **Older clients against a shared server** work because each session keeps its own
  `.key`, and the wire protocol is unchanged. The one behavioural difference an old
  client can see is server wide `set -g`, which is the tmux behaviour.
* **Newer CLI against older per session servers** keeps today's code paths; mode is
  per server, not per CLI.
* **Plugins** use the CLI only; the resurrect `%id` workaround becomes unnecessary
  but stays harmless.
* **Claude Code teammates** rely on bare `%N`; server unique ids make that safe in
  shared mode, and `TMUX_PANE` keeps pointing at the right pane.
* **Rollback.** Unset `PSMUX_SERVER_MODE` (or `set -s server-mode per-session`) and
  restart the namespace; nothing on disk needs converting.

## 11. The first contributor sized PR

**Superseded by the owner ruling.** The PR described below (stage 0a) was merged as
#838 and reverted, because it changed code every build runs. The first PR now is the
switch itself: read `PSMUX_SERVER_MODE` / `server-mode` where a server is about to be
started, with `per-session` (the default) taking exactly today's path, unchanged, and
`shared` entering new code of its own. A test must prove that with the switch unset
the default path is untouched (same ids, same files, same processes as master).

That switch PR is now done (stage 1, step 1 above). The hunks it adds to code a
default build runs, and nothing else:

1. `src/main.rs`: one gate call each at the top of `new-session`, `start-server`
   and the internal `server` entry, and one before the bare / `-CC` warm claim
   (only when no live session is being attached).
2. `src/commands.rs` and `src/server/connection.rs`: one gate each before the in
   server `new-session` claims the warm standby or spawns a server; on refusal it
   reports like the existing `duplicate session` branch beside it.
3. `src/server/option_catalog.rs`: `server-mode` as a validation only name, and a
   one line hand off in `validate_option_value` for that name.
4. `src/server/options.rs`: the `server-mode` arm in `get_option_value` (answers
   `per-session`) and in `apply_set_option` (no op for the running mode).
5. `src/server/mod.rs`: `mod shared;`.

With the switch unset each gate reads one environment variable and the config file
and returns; every other line of the default path is the old code.

Step 2, the minimal shared server inside `src/server/shared/`, is done too (see
"Step 2 (implemented)" in section 6), again with no hunk outside
`src/server/shared/` but the tests and this document.

Step 3, the next one, each item its own PR and still entirely behind the switch:

1. In process routing between the sessions of one shared server, so nothing run
   from inside the loop (a hook, a binding, the config, switch-client with a
   window or pane) has to reach a sibling session over TCP, which today waits on
   the loop serving it. With it: `new-session` from a hook, binding or prompt,
   `switch-client -t s:w.p`, `choose-tree` and the session chooser.

   **Sub step 1a (implemented).** Measured before it on master (shared mode,
   two sessions A and B, `tests/test_issue798_shared_routing.ps1`): nothing
   hung or stalled (the loop answered within 30 to 90 ms each time); every
   entry point failed instead, mostly silently. A hook's `new-window -t B:`
   or `rename-window -t B:0` did nothing (the line reached A's own listener,
   whose handler answered `can't find session: B`); a one shot line naming B
   on A's listener got that error, and `kill-session -t D` there did nothing
   at exit 0; `switch-client -t B:SW.1` was refused (`a window or pane of
   another session is not supported`), `-t %N` / `-t @N` of B said `can't find
   pane` / `can't find window`; `new-session` from a binding or the prompt was
   refused on the status line. The session chooser already worked (the
   client routes it itself). What it does now, all in `src/server/shared/`:

   * `route.rs` (pure) decides which session a line belongs to: an explicit
     `sess:...` or `$N` for any command whose target must be in its own
     session, a bare session name only for the session target commands
     (kill-session, has-session, list-windows, set/show-environment), by
     tmux's lookup order (`$N`, exact name, unique prefix, `=` exact only).
     Never moved: switch-client, detach and the other client commands,
     new-session, set-buffer, and the move/link/join/swap/break commands.
   * A one shot line naming a sibling runs on the sibling's own protocol
     handler with the sibling's request channel (`serve_session_connection`),
     exactly as if it had been sent to the sibling's listener. That covers
     a hook's commands that the in server route forwards to the session's
     listener (new-window, split-window, rename-window, send-keys, ...).
   * `switch-client` to a window or pane of a sibling (`s:w.p`, or a server
     wide `%N` / `@N` the session does not hold) is done by the loop
     (`switch_across`): resolved in the destination with no side effect,
     selected there by the destination's own copied arm (its hooks fire
     there), then the client switches as for a session target. A target
     that does not resolve is the error, and nothing changes anywhere.
   * A hook's `set` of a user option of a different session can operate on
     that session in the loop (`set -t B: @x 1`). The known differences give
     the conditions. Most other commands of a hook for a different session go
     to the control port of that session.
   * `new-session` from a binding or the prompt: the protocol handler runs it
     on a connection thread and starts `psmux server -s NAME ...` as a per
     session server would; inside the shared server `check_server_start`
     lets it, and that process (`gate_server_process`, `cli::forward_server_start`)
     hands the session to the live shared server over its control listener,
     so the handler's wait for the session's files is served by the loop.
     Without `-d` the client then switches to it.

   Still not routed, measured, each needs code outside `src/server/shared/`
   or a design decision:

   * Lines an attached client sends on its persistent connection (a key
     binding's or the prompt's `new-window -t B:`, `send-keys -t B:...`):
     the connection goes straight to the per session handler. Routing them
     means passing every attached client's bytes through the shared code
     (one more loopback hop per frame, and `#{client_pid}` and the read
     only check would have to be carried over), or a narrow hook in
     `connection.rs`.
   * `new-session` from a hook: the call in `commands.rs`
     (`queue_loop_start`) puts the start in a queue of the loop. The loop
     makes the session after the hook, in the same loop cycle or in the next
     cycle. Thus the loop
     thread does not wait for a session that it must make, and the start is
     not stopped.
   * The config: on the shared server its command lines do not run at all,
     not even for their own session (`config.rs` keeps no startup source
     job for the shared server, and the shared loop runs none), so there is
     nothing to route yet. That belongs with source-file in item 3 (source-file
     itself is served since round 21; the startup config's commands are not).

   Also in this sub step: a one shot `copy-mode` was refused by the router
   although the dispatcher had its arms, so `copy-mode -t =a:` left
   `pane_in_mode` at 0 at exit 0; it is served now.

   Measured (`tests/perf_issue798_shared_ops.ps1`, 24 runs each, one session
   alive, cmd.exe panes, CLI wall time; metrics JSON in
   `~/.psmux-test-data/metrics/`). The shared column is the same on the build
   before this sub step (p50 33 / 20 / 25 / 37 ms), so routing costs nothing
   measurable; the shared one shot path's extra 7 ms on new-window and
   split-window predates it (the gated relay of #897 B is the likely place).

   | p50 / p90 ms | per session | shared |
   |---|---|---|
   | `new-session -d` | 116 / 120 | 33 / 35 |
   | `new-window -d` | 13 / 14 | 21 / 22 |
   | `split-window -d` | 17 / 19 | 23 / 25 |
   | `send-keys` echo seen by `capture-pane` | 44 / 47 | 36 / 39 |
2. Control mode (`-C`/`-CC`) on the shared server, with `%sessions-changed` to
   every control client on create and destroy (section 6, stage 1 list).

   **Sub step 2a (implemented, round 20): session groups and control mode
   clients.** Moved up for a real workload on #798 (an agent dashboard whose
   desktop and phone views each look at a different window of one session,
   through grouped sessions and a `-CC` client). Measured before it on master
   (shared mode, `-L` namespace): `new-session -d -t a -s b` and
   `new-session -d -t a` exited 1 with `session groups are not supported by
   the shared server yet`; `ls -F '#{session_grouped} #{session_group_size}'`
   said `0 0`; `psmux -CC attach -t a` got the opening `%begin/%end` and then
   `%exit` with no reply to its command (the router refused the `CONTROL`
   opening); `-CC new-session` exited 1 with `control mode (-C/-CC) is not
   supported by the shared server yet`.

   tmux parity (session.c `session_group_*`, cmd-new-session.c,
   server-fn.c, format.c, read from the tmux source):

   | | tmux | shared mode now |
   |---|---|---|
   | `new-session -t A` | joins A's group, made and named after A when A has none | same |
   | `-t` naming no session | joins, or starts, the group of that name (the new session spawns its own window) | same |
   | name without `-s` | `<group>-<session id>` | same |
   | invalid group name | `invalid session group name: X` | same (empty, `:` or `.`) |
   | window list | shared: one set of winlinks per member, synchronized | shared: one `Vec<Window>`, lent |
   | window ids, panes | the same in every member | same |
   | current window, last window | per member | per member, kept by window id |
   | new-window / kill-window in one member | in every member | same |
   | member whose current window is killed | its last window, else the previous one, else the next | same (`groups::fix_position`) |
   | session name, options, hooks, environment | per member | per member (each an `AppState`) |
   | kill-session of one member | the others keep every window | same |
   | the windows run out | every member ends (`server_destroy_session_group`) | same |
   | a group of one | kept until its last member ends | same |
   | `ls` | `(group NAME)` after the date | same |
   | `session_grouped`, `session_group` | 1, the name | same |
   | `session_group_size`, `_list`, `_attached`, `_attached_list`, `_many_attached` | over the members | same, in `ls -F`, `display -p` and the other format requests |
   | `kill-session -g` | kills the whole group | same (round 21) |
   | window size with two clients of different sizes | over every session that has the window | the latest resize wins (as `window-size latest`) |

   How, all in `src/server/shared/`: `groups.rs` (pure: membership, the
   position fix up, naming, the group formats) and `server.rs`. A window owns
   its ConPTY, so it cannot sit in two `AppState`s; the group's windows stay in
   one member, the holder, and `run_in` lends them to the member a request,
   the loop's upkeep or a hook's line runs for (as the server already lends
   its id counters and buffers), then gives them back and moves every other
   member's current and last window to where their windows went. The per pane
   passes (colours, device replies, the data ready work) run once, for the
   holder. A member that ends gives the windows to the next member first;
   when they run out, every member ends. The per session format code cannot
   see the group (it answers `session_group_size` 1), so the format requests
   of a grouped session have the group values put in as text first
   (`groups::group_fmt`).

   Control mode: the router hands a `CONTROL`, `CONTROL_QUIET` or
   `CONTROL_NOECHO` opening to the per session handler, the control requests
   (`ControlRegister`, `ControlDeregister`, subscribe, pause and continue,
   `ControlClientResize`) have copied arms, and the loop's
   `flush_control_output` (a copy of `control::flush_pane_output` for many
   sessions) drains each pane's ring once per pass and sends its `%output`
   to the control clients of every session that shows the pane. A control
   client of a session that ends gets `%exit`. `psmux -CC new-session [-t
   ...]` makes the session and then runs `psmux -CC attach -t NAME`.

   Tests: `tests/test_issue798_shared_session_groups.ps1` (59 checks: CLI,
   TCP, two `-CC` clients on two members switching windows independently,
   `%output` and `%window-add` fanned out to both, an attached TUI client per
   member in a conhost window, kill-session of the holder, a group of one,
   groups by name, the group ending) and
   `tests-rs/test_issue798_shared_session_groups.rs` (13 unit tests).

   Measured (`tests/perf_issue798_shared_ops.ps1`, 16 runs, master build and
   this build interleaved twice, on a host busy with other work, so every
   number is higher than the table in item 1): shared mode p50 for
   `new-session -d` 64 and 95 ms on master against 71 and 91 ms now,
   `new-window -d` 62 / 47 against 47 / 62, `split-window -d` 63 / 48 against
   47 / 63, `send-keys` echo 92 / 74 against 86 / 66. No difference shows
   above the noise; an ungrouped session pays one map lookup per request.

   **Sub step 2b (implemented, round 21): groups from inside, and
   `kill-session -g`.** Measured on master first (shared mode,
   `tests/test_issue798_shared_group_inside.ps1`, 13 of 27 checks failed):
   a binding's or the prompt's `new-session -d -t A -s G1` exited quietly
   and made G1 in NO group (one `cmd` window of its own, `session_group`
   empty), because the protocol handler takes `-t` off the arguments before
   its arm runs, so the `SetSessionGroup` branch was never reached; a hook's
   `new-session -t` was made ungrouped the same way by the in server arm
   (commands.rs), which skipped the `-t`; and `kill-session -g` ended only the
   target, from the CLI, a binding and a hook alike (every route sends a bare
   `kill-session`).

   Now, still only under the switch:

   * `new-session -t` on a connection thread (a binding or the prompt) is
     made through the server's control listener exactly as the CLI's is
     (`create_grouped_session`), and without `-d` the client switches to it;
     on the loop thread (a hook) it is queued for the loop with its group
     (`queue_grouped_start`), as a hook's ungrouped start already was.
   * `kill-session -g` (tmux `aCgf:t:`, cmd-kill-session.c): the route that
     ends the session marks it, by name; when the loop ends that session it
     also ends every other member of its group (`end_group_members`). `-a`
     and `-C` win over `-g`, as in tmux. A session in no group ends alone. A
     mark nobody used (the kill was refused) lapses after 5 s. The CLI sends
     `kill-session -g` instead of `kill-session` only when `-g` is given AND
     the switch says shared.

   The hooks this needs outside `src/server/shared/`, each returning at its
   first check in a per session server (`IN_SHARED_SERVER` is false there):
   the new-session and kill-session arms of `commands.rs` and of
   `connection.rs`, and in `main.rs` the CLI's kill-session line (the same
   bytes as master unless `-g` is given under the switch). The commit audit
   in `tests/test_issue798_shared_server.ps1` lists them.

   Tests: `tests/test_issue798_shared_group_inside.ps1` (27 checks: binding,
   prompt with and without `-d`, hook, group sizes, `-g` on an ungrouped
   session, from a binding, the CLI and a hook, a plain kill-session of a
   member, the default mode) and `tests-rs/test_issue798_shared_group_inside.rs`
   (8 unit tests: the getopt reading of `-g`/`-a`/`-C`/`-t`, the marks, the
   CLI line in every mode, nothing taken outside the shared server).

   Still not done for groups and control mode:

   * A one shot `new-session` line sent to a session's listener (not the
     CLI, which works) is still `unknown command` in shared mode.
   * `%sessions-changed` to the control clients of the OTHER sessions on
     create and destroy; `%subscription-changed` (the subscriptions are
     stored, but the loop does not check them yet). Left for a later round:
     they need the loop to walk every session's control clients on each
     create and destroy, and a subscription check pass, which is more than a
     small step.
   * Window size over every member's clients (tmux), instead of the latest
     resize. Left for a later round: it touches the resize path every
     attached client takes, so it wants its own measured step.
   * `link-window`, and windows shared between sessions that are not grouped,
     still wait for the slab (stage 3 above).
3. The rest of the command set, each a copied arm with its test. Done so far
   (copied arms, `tests-rs/test_shared_dropped_requests.rs` and
   `tests/test_shared_dropped_requests.ps1`): select-layout, next-layout,
   previous-layout, rotate-window, swap-pane (directional, `{position}` and
   `-s`/`-t` within the session), select-pane by index, `select-pane -P`,
   paste-buffer, set-buffer, list-buffers, delete-buffer, save-buffer,
   load-buffer, clear-history and respawn-pane, from an attached client and as
   one shot commands. Buffers are server wide, as in tmux (#925): the server
   keeps one set and lends it to a session for each request, as it lends the
   id counters (`src/server/shared/buffers.rs`). A `show-messages`, `showmsgs`,
   `server-info` or `info` line on a connection for one command shows the
   summary of the session. The `dispatch.rs` file had the arm, but `router.rs`
   stopped the line.

   Second batch (round 16), again copied arms only: respawn-window,
   resize-window, find-window, list-clients (`-F`, `-f` too) and
   refresh-client, from an attached client and as one shot commands. Measured
   on master first (shared mode): find-window, respawn-window, list-clients
   and refresh-client answered `unknown command`, and `resize-window -x 90 -y
   20` exited 0 while the window stayed 120x30. list-clients lists the
   clients of the session it runs in, as a per session server does; the CLI
   already asks each session for a bare `list-clients`, so the output is the
   same as the default mode's. A one shot `refresh-client -C/-B/-A/-f` stays
   the handler's own `not a control client` error, as in the default mode.
   show-window-options was never refused as a one shot command (the handler
   sends `ShowWindowOptionsFor`, which step 2 already served); only the old
   `ShowWindowOptions` request, which nothing sends any more, still has a name
   in `refused.rs`.

   Several namespaces side by side (`tests/test_issue798_multi_namespace_shared.ps1`):
   two `-L` namespaces in shared mode with the same session names, next to a
   namespace in the default mode, in one data directory. Each shared namespace
   has one process and its own marker, every session its own port, key and
   files, names never resolve across namespaces, send-keys, capture-pane,
   attach, switch-client, kill-session and kill-server stay inside their
   namespace, and the default namespace keeps one server per session. Nothing
   needed fixing.

   Many servers, each with many sessions (round 21,
   `tests/test_issue798_multi_server_multi_session.ps1`, 59 checks, all
   passing on master and on this round's build): three shared `-L`
   namespaces whose first sessions start at the same moment (twelve
   concurrent `new-session`, four per namespace) get exactly one server each
   with all four sessions; a namespace switched by its config file
   (`set -s server-mode shared`) runs its own single server beside them; two
   `-S` paths in shared mode are two more servers; names never cross between
   any of the six (`has-session`, `attach -t`, `switch-client -t`), send-keys
   and capture-pane reach only their own server, a command typed inside a
   pane answers from that pane's server and `switch-client` there moves only
   that namespace's client, `kill-session` and `kill-server -L x` / `-S p`
   leave every other server, its sessions, files and attached clients
   intact, a killed namespace restarts with a fresh shared server, and the
   default namespace gains no process and no file. Nothing needed fixing.
   Seen on the way, the same in the default mode, so not a shared mode bug
   and left alone: `psmux ls` typed inside a `-L` pane does not find its
   namespace (display-message there does).

   source-file (round 21, `src/server/shared/source.rs`). Measured on master
   first (shared mode, `-L` namespace): `source-file f` from the CLI, `-t B`,
   `if-shell ... "source-file f"` and a line on a session's listener all
   answered `unknown command: source-file`; a binding or the prompt put `not
   supported in shared server mode yet: source-file` on the status line. Only
   the startup config's own `source-file` lines worked (the config parse reads
   them in place). Now the shared server runs a sourced file exactly as a per
   session server does (the copied SourceFile, SourceReplay and SourceJobDone
   arms: the lines before the first command in place, the rest in file order
   by a source job), plus what many sessions need:
   * tmux keeps one copy of the global options, hooks, environment and key
     tables. Every server wide write the parse applies in place (`set -g`,
     `setw -g`, `set-hook -g`, `setenv -g`, `bind`, `unbind`, in the file, in
     a nested file, in an `if-shell` branch, before or after the first
     command) is noted on the loop thread (`shared::note_config_line`, the one
     hunk outside `src/server/shared`: a call in `config::parse_config_line`
     that returns at its first check outside the shared server), sent to every
     other session and kept for sessions made later, before the source goes on
     or answers its client. A session option (`set` without `-g`) stays in the
     sourcing session, as in tmux.
   * The source job's commands reach the session's listener with a
     `SOURCE-JOB` / `CURRENT-FILE` header; `router::parse_opening` reads those
     as header lines, so each command is checked and routed like any other
     line (a refused command in a file is that line's `unknown command`
     error, and the rest of the file still runs). Their `CtrlReq::InFile`
     wrapper, which the shared loop dropped, is unwrapped as run_server does.
   * Every route: the CLI (`-t`, `-q`, `-n`, globs, nesting, a file that
     sources itself, a bad line's error and exit code, all worded as the
     default mode), a line on a listener, `if-shell`, a command list, a hook,
     a key binding, the prompt and a `-CC` client
     (`tests/test_issue798_shared_source_file.ps1`).
   Not the same yet: sourcing the startup config again (`bind r source-file
   ~/.psmux.conf`) resets the key tables to the defaults in the sourcing
   session only, as a per session server does for itself; the other sessions
   get the file's bindings but keep any binding the file no longer makes.
   And the startup config's commands (not its options and bindings) still do
   not run in shared mode: tmux runs them once per server, the default mode
   once per session, so it needs a decision first.

   Also in round 21, found by the command sweep
   (`tests/test_issue798_shared_command_sweep.ps1`: every command name of the
   default mode's `list-commands`, bare, from the CLI and as a line on a
   session's listener, in both modes): resize-pane, display-panes,
   clock-mode, send-prefix, command-prompt, choose-tree, choose-client and
   the `has` alias had copied arms but were refused as lines (a script, a
   hook, a sourced file); they are served now, and list-commands got its
   copied arm. Each answers as in the default mode and leaves the same state.

   Moves inside one session (round 22, `src/server/shared/moves.rs`,
   `tests/test_issue798_shared_inside_moves.ps1`). Measured on master first
   (shared mode, `-L` namespace): break-pane, join-pane, move-pane,
   swap-window and move-window answered `unknown command: NAME` from the CLI
   and as a line on a session's listener, and a binding or the prompt put `not
   supported in shared server mode yet: NAME` on the status line;
   `rename-session` from the CLI exited 0 and renamed nothing (its line was
   refused, and the CLI does not read the reply), and from a hook it renamed
   the session in memory only, so `ls`, `has-session` and `attach` kept the
   old name. Now:
   * break-pane, join-pane, move-pane, swap-window and move-window run with
     the default mode's arms (copied into `dispatch.rs`) and every flag the
     default mode reads (`-a -b -d -P -F -n -s -t`, `-h -v -l`, `-k -r`), with
     the same replies, errors and hooks (after-break-pane, after-join-pane,
     after-swap-window), from the CLI, a line on a listener, a hook, a key
     binding, the prompt (prefix ! too) and a `-CC` client. A grouped
     session's move shows in every member.
   * One whose `-s` or `-t` names ANOTHER session of the server (an explicit
     session part: `B:1`, `=B:`, `$2:0`) is stage 2 and keeps the error it had:
     `unknown command: NAME` on a line (`moves::cross_session_in_line`,
     checked where the router checks a line, aliases applied), the status line
     message for an attached client (`moves::cross_session_name`), and the
     CLI's own `cross-session join-pane failed` for join-pane.
   * rename-session is the registry rename of the default mode (copied arm):
     the `.port`, `.key`, `.sid`, `.pid` and `.act` files move, a duplicate is
     `duplicate session: NAME` and renames nothing, after-rename-session fires
     and a `-CC` client of the session gets `%session-renamed`. What the loop
     keeps per session follows it (`server::follow_rename`): the single name
     guard (so the old name can be made again at once) and the session's peer
     entry (name, base, and the job identity its connections hand their jobs).
     `rename-session -t B NAME` sent to A's listener renames B, as in tmux
     (`route.rs` reads its `-t` as a session). A grouped session keeps its
     group's name, as in tmux: after `rename-session -t A A5` the group is
     still `A`, `#{session_group_list}` shows `A5`, and `new-session -t A`
     joins the group by its name. The hook route in `commands.rs` (the one
     hunk outside `src/server/shared`, inside its `in_shared_server_process()`
     branch) sends the rename to the listener instead of renaming in memory.
   Seen on the way, the same in the default mode, so left alone: a `-CC`
   client's `move-window` is `unknown command` (the control handler has no
   move-window arm in either mode).

   Round 22 (`tests/test_issue798_shared_menus_shell.ps1`). Measured on master
   first (shared mode): run-shell, if-shell, wait-for, pipe-pane, display-menu,
   display-popup, choose-buffer and customize-mode as a line on a session's
   listener all answered `unknown command: <name>`, and so did the CLI's
   pipe-pane and display-popup. They are served now, as the default mode
   serves them (copied arms, and the popup close and pipe-pane pumps of
   run_server's loop in `upkeep`), plus what many sessions need:
   * run-shell's job runs as the session it was sent to: `#{session_name}`,
     its environment, and a `psmux` it runs reaches that session (the job
     identity `serve_session_connection` already set). From a line, a
     binding, the prompt, a hook and a `-CC` client.
   * if-shell on a listener: the router reads its branches (flags, `-t`,
     `{ }` blocks, aliases, a branch's own if-shell) and refuses the line
     when either branch names a command the shared server does not run, so
     the branch the protocol handler runs in place cannot skip the check.
   * wait-for: one channel table for the server (`shared::wait_for`), as tmux
     keeps one per server, never shared with another namespace's server.
     Not the same as tmux yet, in both modes: `wait-for ch` does not block
     (run_server registers no waiter, and the CLI reads the reply with a 3 s
     bound), so there is nothing for `-S` to wake. Making it block needs the
     CLI and the protocol handler, outside `src/server/shared`, and the same
     change in the default mode: an owner decision.
   * a menu item naming a command the shared server does not run puts the
     refusal on the status line instead of running it in place; a menu
     item's server wide writes (`set -g`, `bind`) reach every session.
   * a customize-mode edit or reset is a global write: every other session
     gets it, and sessions made later (`set -g`, `set -s` for a server option).
   * choose-buffer lists the server's one set of buffers.
   Seen on the way, the same in the default mode, so left alone: pipe-pane is
   not a control mode (`-CC`) command, and `#{pane_pipe}` is always 0.
   Open, measured on master too: a server wide write that the protocol
   handler runs in place for an attached client (`set -g` from a key binding
   or the prompt) reaches only that client's session; a line, the CLI, a
   sourced file and now a menu item reach every session. An if-shell line on
   a listener whose chosen branch is such a write is in the same class (its
   branch is not known before the condition runs). One fix for the class
   (the shared dispatch spreading a global SetOption, SetHook, BindKey and
   SetEnvironment request it serves) is the next step.

   Still refused. A one shot command gets `unknown command`; an attached client's
   binding, prompt or menu puts `not supported in shared server mode yet: <name>`
   on that session's status line instead of doing nothing (`refused.rs`):
   link-window, unlink-window, lock-client, suspend-client,
   `refresh-client -f` from an attached client, the prompt
   history commands. The
   `router.rs` file also stops the internal request `__config-warnings`. An
   attached client sees the name `show-messages` in the status line message for
   this request. The requests the server sends itself (finished config jobs, cross session
   forwarding, control mode bookkeeping) are dropped silently, as before.
   `tests-rs/test_issue798_shared_source_file.rs` keeps this list equal to
   what the router refuses.
   Round 27: psmux's own `run-command` (a line run the way a binding runs
   it) is served; a command the shared server refuses stays refused inside
   it. A CLI command list after `new-session`
   (`psmux new-session -d -s x \; split-window -t x`) runs on the new session
   before the client attaches, as in the default mode; the shared CLI used to
   read the list as the first pane's command.
   Round 26: detach-client is served. `-s S` runs in S (the line is routed
   there, `route.rs`) and detaches S's clients only; `-t C` detaches client C
   whichever session holds it; `-a` detaches every client of the server but
   the sender and the `-t` client (`server::detach_across` runs it on every
   other session first), and a bare `-a` from the CLI keeps the most
   recently active client, as tmux's cmd_find_client does. The CLI sends
   `-s` as `-s` in shared mode (the default mode keeps sending `-a` to the
   session's own server). `list-clients -t S` lists S's clients and a bare
   `list-clients` every client of the server, already so on master.
   `set-hook -ga` adds one entry and the hook fires once per event (checked,
   no change). Test: `tests/test_issue798_shared_detach_clients.ps1`.
4. Spare panes inside the shared process, so a new session's first pane is not a
   cold spawn.
5. Stage 2 of the plan (round 23, `src/server/shared/across.rs`): move-window,
   swap-window, join-pane, move-pane, swap-pane and break-pane between two
   sessions of one shared server are in process moves. The loop takes the
   source window out of the source session, lends it to the destination
   session at a free index past its windows, and runs the request there
   through the destination's own copied arm with the source rewritten to the
   lent window's `@id` or the pane's `%id`, so flags, errors, hooks, `-P`
   formats and selection are those of the command inside one session. Then it
   settles: a move-window that succeeded leaves the window in the
   destination; a swap-window that succeeded sends the swapped window to the
   source's index; anything else sends the lent window back where it was,
   unless its last pane was taken. Window and pane ids and the pane processes
   do not change. A session whose last window goes ends (tmux
   server_destroy_session_group); `window-linked` fires in the destination,
   `window-unlinked` in the source; control clients of both get
   `%window-add` / `%window-close` from the window list diff (a lend is not
   announced). Between two members of one group a pane command runs inside
   the group; move-window and swap-window are tmux's "sessions are grouped"
   refusals. A hook's, binding's, menu's or the prompt's move whose `-t`
   names another session runs from its own session with its source spelled
   out (tmux reads a missing `-s` as the current window or pane of the
   session the command runs from). join-pane, move-pane and break-pane lines
   are routed to the session their `-t` names; the CLI's join-pane sends the
   line to the server instead of building a proxy pane when one live shared
   server holds both sessions (`shared::cli_join_in_process`, the only hunk
   outside `src/server/shared`, inert without a shared marker). The members
   of a group now also share one set of window numbers (`run_in` copies the
   numbers of the member that ran a request to the others); master gave K
   `0 1 2` and K2 `0 5 8` after a new-window and a move-window in K2.
   Tests: `tests-rs/test_issue798_shared_cross_moves.rs`,
   `tests/test_issue798_cross_session_moves.ps1`.

   Still not done: link-window and unlink-window (one window shown by two
   sessions that are not grouped) need the window in two `AppState`s at once,
   which is stage 3's window slab; a session of another namespace is another
   server and stays unreachable, as in tmux.
6. Round 24, what a moved pane carries (`across.rs`, `server.rs`, `mod.rs`):
   * A psmux command typed in a pane that moved to another session, with no
     `-t`, goes to the session that holds the pane now. The CLI took the
     session from `$TMUX` (the port of the session the pane started in);
     tmux takes the current pane from `TMUX_PANE` (cmd-find.c). In a pane of
     a namespace's live shared server (the `$TMUX` pid is the marker's) the
     CLI asks the server's control listener `pane-session N` and goes to the
     session that answers (`shared::cli_pane_session`, called from main.rs;
     it returns the CLI's own answer unchanged without a live shared marker,
     so a per session server's panes route as before). When the pane's
     first session has ended it no longer falls to the newest session.
     The window and pane a command with no `-t` acts on are still the
     session's current ones, in both modes (tmux would take the pane named
     by TMUX_PANE; the default mode differs from tmux the same way).
   * `pipe-pane` and a parked clock mode are kept per session
     (`pipe_panes`, `clock_panes`); they now go with the pane
     (`carry_pane_state`), so `pipe-pane -t %N` from the new session closes
     the pipe and a pipe outlives the session the pane left. A focused pane's
     copy or clock mode is parked on the pane before its window is taken
     (`park_if_current`) and settled after, so it goes with the pane and does
     not stay behind on the next pane of the source session.
   * `-CC` clients hear `%unlinked-window-add`, `%unlinked-window-close` and
     `%unlinked-window-renamed` for windows of the other sessions of the
     server (control-notify.c), from a diff of the server's windows after
     each loop pass; nothing is walked while no session has a control
     client. A window that moves between two other sessions is still not
     one of theirs and is not announced. `%window-renamed` for a session's
     own window is now sent in shared mode too (copied from run_server).
     The three new `ControlNotification` variants are built only here.
   Tests: `tests-rs/test_issue798_moved_pane_state.rs`,
   `tests/test_issue798_moved_pane_state.ps1`.
7. Not done, design only: link-window and unlink-window between two
   sessions (stage 3). See "link-window, the plan" below.
8. Round 27 (r27-shB), lines on a session's listener:
   * `new-session` is served there. The startup config's job, a sourced
     file, an if-shell branch and a script's TCP line send it there; the
     router refused it, so a config's `new-session -d -s cfg` was
     `unknown command: new-session` in config-warnings.log and made
     nothing (tmux makes the session, cmd-new-session.c). The protocol
     handler's arm runs it as in the default mode: a detached one shot
     runs the CLI's `new-session` in the namespace, which reaches this
     server's control listener; any other start hands the session over
     through `forward_server_start`.
   * `link-window` and `unlink-window` within one session run the default
     mode's arms (copied into `dispatch`: a linked window is a new window
     marked `linked_from`). A link whose `-s` or `-t` names another session
     is still refused (`moves::cross_session_name`); item 7 stands.
   * A held EMPTY server was still missing here; item 9 adds it.
9. Round 28 (r28-shared), a held EMPTY server (#897 D). tmux keeps a
   server with no session while `exit-empty` is off and runs a client's
   whole command list before server_loop looks at `exit-empty` (server.c,
   client.c); measured with tmux 3.4: `start-server \; set -g exit-empty
   off` then `display -p '#{pid}'`, `show -g`, `ls` (nothing, rc 0),
   `list-keys` and `new-session` work, while `new-window`, `split-window`,
   `list-windows`, `send-keys`, `kill-session`, `has-session`,
   `capture-pane` and `list-panes` fail with `no current target`; killing
   every session with exit-empty off leaves the server (same pid); `set -g
   exit-empty on` on the empty server ends it.
   Of the two ways in above, the first one: a hidden held session inside
   the shared server (`server.rs`, `HELD_SID`), because the default CLI
   already routes an untargeted command to a namespace's held standby
   (`<ns>____warm__.port` plus `.held`, #734), so no line outside
   `src/server/shared` changes. The held session is an `AppState` named
   `__warm__` with no window, session id `usize::MAX` (it takes no id from
   the data dir counter), its own listener and registry files.
   * `start-server` (shared `cli.rs`): `hold` on the control listener makes
     the held session when the server has none, and keeps it whatever
     exit-empty says until `release` (or 60 s); the queued commands run one
     per invocation with the same global flags, those before the list's
     `new-session` addressed to the held session (`PSMUX_ROUTE_WARM`, as
     the default mode does), and the list stops at its first error.
   * The loop: a real session replaces the held one: `.held` goes at once,
     and the held session ends once it has had no request for 2 s and the
     real session has stood 2 s, so a line already sent to it (an if-shell
     branch `new-session -d -P ... ; display -p CREATED`) runs to its end.
     With no real session the held one stays while its `exit-empty` is off
     (`.held` written), and the server ends 250 ms after it goes on with
     no list holding it (the reply to that `set` and the CLI's
     `session-info` barrier still go out); the last session ending with
     exit-empty off makes a held session (the server's exit-empty is the
     one that session had).
   * On the held listener only `router::HELD_SERVES` runs (display, show,
     set, environment, hooks, keys, ls, list-clients, kill-server,
     new-session, source-file, if-shell, run-shell, wait-for, buffers,
     show-messages, session-info, `list-windows -a`, `list-panes -a`); any
     other command, also inside an alias or an if-shell branch, answers
     `no current target`; a control client answers `no sessions`, and a
     client that reads `OK` first (an attach, or a script's raw TCP one
     shot) is served line by line, so the attach's lines are refused and a
     served command runs. Its formats are sessionless (`#{session_name}`
     empty), as the default mode's held standby; `#{socket_path}` is put in
     before expansion (a windowless state resolves few server variables),
     and the sessionless flag is cleared after every request.
   * Not changed: the config's kept commands and plugins still run with the
     first real session (the held session parses the config as a standby
     does); a namespace that also has a per session standby (mixed modes)
     cannot hold (`duplicate session`); a command after `new-session` in a
     line sent to the held server runs there (sessionless), where tmux runs
     it on the new session. The CLI's own reply handling (default path,
     both modes) gives these differences on the empty server: `list-windows`
     and `list-panes` print the `no current target` reply at rc 0,
     `send-keys` reads no reply (rc 0), `kill-session` waits 5 s for the
     session's files and fails with its own message.
   Tests: `tests/test_issue798_shared_empty_server.ps1` (three namespaces
   with three sessions each, both modes), `tests-rs/
   test_issue798_shared_held_empty_server.rs`,
   `tests-rs/test_issue798_shared_start_server_list.rs`;
   test_issue734_start_server_query, test_issue1147 (part 5, the warm
   claim, still needs the shared warm pool), test_issue734_ifshell_format
   part A, test_issue734_side_findings and test_issue734_followup_queue
   run in shared mode now without a holder session.

### link-window, the plan (round 24, not implemented)

What it needs. One `Window` (its pane tree, ConPTYs, layout, options, name)
shown by two or more sessions that are not grouped, each with its own index,
current and last window, and `window_linked_sessions` counting them. Today a
`Window` value lives in exactly one `AppState.windows`; 653 sites index that
Vec, and the per session state that refers to a window (active_idx,
last_window_idx, window_indices, pane MRU, zoom, marked pane, control
snapshots) assumes it owns it.

Why not copy or lend. A copy forks the panes (two parsers for one ConPTY).
The lend used for moves holds a window in one session at a time; a linked
window must be drawable and addressable from both at once (both clients
attached), so a lend would flip every frame.

Risk. High: this is the only stage that changes how a window is stored.
A mistake shows up as a pane drawn in the wrong session, a window killed in
both when unlinked from one, or a dangling id after kill-session. All of it
must stay behind the switch: the per session server keeps its own
`AppState.windows` Vec untouched.

How it stays behind the switch. Only the shared server uses the new storage.
The shared module already copies the arms it runs (dispatch.rs), so the slab
lives in `src/server/shared/` and the copied arms read windows through it;
`run_server` and every default path keep the Vec. The router refuses
link-window until the last step lands, as now.

Proposed small steps, each its own PR with FAIL on master, PASS on the
branch and the mode switch signature equal to master's:
1. A server window table in the shared loop (`BTreeMap<window id, Window>`)
   with the sessions still holding their windows; it only mirrors names and
   ids (read only), checked against the sessions after every pass in debug
   builds. No behaviour change.
2. Winlinks: a session of the shared server keeps `(index, window id)` and
   `run_in` builds the session's `app.windows` from the table before a
   request and gives them back after, the way a group lend does now. Moves
   (round 23) become relinks in the table. Behaviour unchanged; the existing
   shared suites are the gate.
3. link-window inside one shared server: a second winlink to the same id;
   `window_linked`, `window_linked_sessions` and `#{window_linked_sessions_list}`
   real; `%window-add` / `%unlinked-window-add` from the diff already in place.
   Frames: a client of either session draws the same window.
4. unlink-window (`-k` kills when it was the last link, tmux's
   "window only linked to one session" refusal otherwise), kill-window of a
   linked window (closes it everywhere), kill-session (drops its links only).
5. Hooks and notifications: window-linked / window-unlinked with tmux's
   order, `%window-close` per session, size: the smallest of the clients
   showing it (tmux `window-size`).
Each step leaves the default build byte for byte as it was.

The original stage 0a text, for the record:

**Stage 0a: a server owned id allocator, no behaviour change.**

* Add `ServerIds { next_window: usize, next_pane: usize, next_forward: u64 }` with
  `alloc_window()`, `alloc_pane()`, `alloc_forward()`.
* Replace the 44 `next_win_id`/`next_pane_id` sites in 6 files and the
  `next_forward_id` use in `cross_session_server.rs` with calls on it. In this PR it
  still lives inside `AppState` (one field, `ids: ServerIds`) so nothing else moves.
* `healed_pane_ids` and the warm claim paths that renumber panes must call the same
  allocator.
* Tests: a `tests-rs` unit test that a fresh `AppState` hands out `@1`/`%1` first
  exactly as today, and that 1,000 interleaved window and pane allocations never
  repeat; the existing id related suites (`test_issue627_unqualified_targets.rs`,
  the #580 teammate suite) unchanged and green.
* Size: about 60 changed lines plus tests, no wire or file format change, trivially
  revertible.

It is the smallest step that every later stage needs, and the step 0g and stage 1
switch on top of.

## 12. Top risks

1. **Head of line blocking and shared wakes.** One slow request or one noisy pane
   degrades every session in the server. Mitigation: section 8 watchdog, worker
   threads, the cross session latency gate in section 9.
2. **Uncatchable crashes widen the blast radius** from one session to the namespace.
   Mitigation: opt in, catch_unwind quarantine, one namespace per session remains
   supported.
3. **Option and scope semantics change** (`set -g` becomes server wide; 54 session
   options move from flat fields to a chain). Visible to every config. Mitigation:
   stage 0d with parity diffs before anything is exposed.
4. **Routing ambiguity during the transition**: `$TMUX` port to session mapping,
   mixed namespaces, `kill-server` targets without dedupe, 18 `PSMUX_TARGET_SESSION`
   rewrite sites. Mitigation: session id in `$TMUX`, `(port, pid)` dedupe, mixed
   namespace suites.
5. **Teardown and leaks**: 12 exit paths become "end one session" paths, each of which
   used to rely on process exit to clean up threads, pipes, conhosts and statics keyed
   by pane id. Mitigation: the exit funnel (0f) and the churn suite.

## 13. What I could not determine

* Whether rebuilding an `HPCON` from duplicated handles in another process actually
  works end to end (resize, close, child exit). Only the handle facts in 4.3 were
  measured; the rebuild was not attempted.
* tmux 3.4 in WSL was not run for this document; the tmux column in 3.3 comes from
  reading the source, not from a transcript.
* Real new-session latency in a shared server (only projected from new-window).
* The cross session latency under load (section 9 gate) has no baseline yet, because
  no shared server exists to measure.
* Startup to prompt and burst typing gates were not rerun for this document.
* How many third party scripts outside `psmux-plugins` read registry files directly.
* Whether the `next_session_id` counter should stay data dir wide (today) or become
  per server (tmux); both satisfy uniqueness, the visible difference is the numbering.
* The keystroke runs were one machine, one build, 80 samples per cell; the 0.1 ms
  proxy delta is within run to run noise of the gate.
