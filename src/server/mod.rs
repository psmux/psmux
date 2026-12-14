pub(crate) mod helpers;
pub(crate) mod options;
pub(crate) mod option_catalog;
pub(crate) mod connection;
pub(crate) mod temp_target;
pub(crate) mod source_job;
// #798: the shared server's only entry, behind PSMUX_SERVER_MODE.
pub(crate) mod shared;
pub(crate) mod wait_for;

use std::io::{self, Write};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};
use std::env;
use std::net::TcpListener;

use portable_pty::native_pty_system;
use ratatui::prelude::Rect;

#[cfg(test)]
use crate::types::LayoutKind;
use crate::types::{AppState, CtrlReq, Mode, FocusDir, PipePaneState,
    Node, Action, Bind};
use crate::platform::install_console_ctrl_handler;
use crate::pane::{create_window, create_window_with_env, create_window_raw, kill_active_pane, kill_pane_by_id};
use crate::tree::{self, active_pane, active_pane_mut, resize_all_panes, kill_all_children,
    find_window_index_by_id, focus_pane_by_id, focus_pane_by_index, get_active_pane_id,
    path_exists};

use helpers::{collect_pane_paths_server, serialize_bindings_json, json_escape_string,
    list_windows_json_with_tabs, combined_data_version};
use options::{get_option_value, render_window_options, apply_set_option};

use crate::input::{send_text_to_active, send_bytes_to_active, send_key_to_active, send_paste_to_active, move_focus, move_focus_preserving_zoom, find_best_pane_in_direction, find_wrap_target};
use crate::copy_mode::{enter_copy_mode, exit_copy_mode, move_copy_cursor, current_prompt_pos,
    yank_selection, scroll_copy_up, scroll_copy_down, switch_with_copy_save,
    capture_active_pane_text, capture_active_pane_range, capture_active_pane_styled};
use crate::layout::{dump_layout_json, dump_layout_json_fast, apply_layout, cycle_layout,
    cycle_layout_reverse};
use crate::window_ops::{toggle_zoom, remote_mouse_down, remote_mouse_drag, remote_mouse_up,
    remote_mouse_button, remote_mouse_motion, remote_scroll_up, remote_scroll_down,
    swap_pane, swap_pane_with_path, unzoom_if_zoomed, resize_pane_vertical,
    resize_pane_horizontal, resize_pane_absolute, rotate_panes, respawn_active_pane,
    copy_drag_begin, handle_split_set_sizes, handle_split_resize_done};
use crate::config::{load_config, parse_key_string, format_key_binding, normalize_key_for_binding};
use crate::commands::{parse_command_to_action, parse_menu_definition, execute_command_string};
use crate::util::{list_windows_json, list_tree_json, list_windows_tmux};
use crate::control;
use crate::format::{expand_format, format_list_windows, format_list_panes, set_buffer_idx_override, set_named_buffer_override};
use crate::help;

/// Poll only ready stdout and retry a full pane queue without reading ahead.
/// Child exit alone is not EOF: its pipe may still hold the final input bytes.
fn service_pipe_panes(app: &mut AppState) {
    let mut pipes = std::mem::take(&mut app.pipe_panes);
    pipes.retain_mut(|pipe| {
        if let Some(input) = pipe.input.as_mut() {
            let pane = tree::find_pane_mut_by_id_global(app, pipe.pane_id);
            let result = match pane.filter(|pane| !pane.dead) {
                Some(pane) => crate::pipe_pane::pump_input(
                    input, &mut pipe.pending, &mut *pane.writer, crate::pipe_pane::ready,
                ),
                None => Err(io::ErrorKind::BrokenPipe.into()),
            };
            let stop_source = result.is_err() && pipe.output.is_none();
            match result {
                Ok(true) => {}
                result => {
                    pipe.input = None;
                    pipe.pending = None;
                    if let Err(e) = result {
                        if e.kind() != io::ErrorKind::BrokenPipe {
                            app.status_message = Some((format!("pipe-pane: input: {}", e), Instant::now(), None));
                        }
                    }
                }
            }
            if stop_source { return false; }
        }
        // Reader EOF closes a direction, not the command. The output reader
        // owes its raw tail, and the child may still have work after stdout EOF.
        if pipe.input.is_some() { return true; }
        match pipe.process.as_mut() {
            Some(child) => matches!(child.try_wait(), Ok(None)),
            None => pipe.output.as_ref().and_then(|w| w.upgrade()).is_some(),
        }
    });
    app.pipe_panes = pipes;
}

/// The `-L` namespace this server process belongs to (`None` = default), set
/// once at startup. The connection threads, which have no `AppState`, need it
/// so a command they run on the server's behalf stays in its namespace.
pub(crate) static SERVER_NAMESPACE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();

/// [`SERVER_NAMESPACE`], `None` before startup has set it.
pub(crate) fn server_namespace() -> Option<String> {
    SERVER_NAMESPACE.get().cloned().flatten()
}

/// Keep a standby's `.held` marker in step with its state (issue #734).
///
/// tmux's `start-server` followed by `set -g exit-empty off` leaves a live
/// server with no session (server.c `server_loop`: with exit-empty off the
/// loop never ends for want of sessions). psmux's nearest equivalent is the
/// namespace's `__warm__` standby, which is invisible to routing on purpose.
/// While a standby is unclaimed with exit-empty off it publishes this marker,
/// and routing then answers from it as the namespace's empty server. Turning
/// exit-empty back on, being claimed, or shutting down withdraws it.
pub(crate) fn sync_held_marker(app: &AppState) {
    if app.is_warm_server() {
        crate::session::set_held_marker(&app.port_file_base(), !app.exit_empty);
    }
}

/// End this server process: tell control clients, drop the registry entry,
/// detach the clients and kill the pane children. Never returns.
///
/// One body for both kill-server routes — the one-shot CLI request and an
/// attached client's namespace-wide kill (which fans out to its peers first,
/// then lands here) — so the shutdown sequence cannot drift between them.
fn shutdown_this_server(app: &mut AppState, session_guard: &mut Option<crate::platform::SessionMutex>) -> ! {
    crate::warm_trace!(
        "shutdown: pooled spares={} inflight={} pending={:?}",
        app.warm_pane.len(),
        app.warm_pane.inflight,
        crate::warm_pane_sync::inflight::pending()
    );
    app.pipe_panes.clear();
    // Children FIRST, before anything that costs time (#686).
    //
    // This used to notify the control clients (80ms drain), remove the
    // registry files, send DETACH and sleep 50ms, and only then kill the pane
    // children and the pool. That ordering assumed the process would live long
    // enough to finish, and it does not: the caller of a kill-server treats EOF
    // on its request socket as "the server is gone" and force-kills the pid
    // 50ms later, so everything after the first sleep was routinely never run.
    // The measurement was six orphan pwsh over ten rounds of "new-session, six
    // new-window, kill-server", each still holding a conhost. Registry files go
    // first because they are two unlink calls and they stop a client
    // reconnecting to a server that is dying; the kills follow immediately; the
    // client-facing courtesies come after, since a client that is about to be
    // detached does not care whether its panes died a millisecond earlier.
    //
    // The ownership marker goes before the `.port`. Every psmux invocation
    // reaps a server this data dir claims that no `.port` names
    // (session::reap_orphaned_servers), and from here until the exit below,
    // which can wait seconds for spares inside CreateProcessW, that is exactly
    // this server: any psmux command run meanwhile, from any namespace,
    // terminated it halfway and orphaned those spares (#686 follow up).
    let _ = std::fs::remove_file(crate::paths::server_marker_file(std::process::id()));
    let regpath = crate::paths::port_file(&app.port_file_base());
    let keypath = crate::paths::key_file(&app.port_file_base());
    let _ = std::fs::remove_file(&regpath);
    let _ = std::fs::remove_file(&keypath);
    let _ = std::fs::remove_file(crate::paths::held_file(app.port_file_base()));
    release_session_name(session_guard);
    // Kill all child processes using a single process snapshot
    tree::kill_all_children_batch(&mut app.windows);
    // ...and the panes this server hosts for other sessions (join-pane).
    crate::cross_session_server::kill_all_forwarded(app);
    // Kill warm pane's child (process::exit skips Drop)
    app.warm_pane.kill_all();
    // ...and the spares whose spawn is still in flight, which the pool
    // cannot see because they have not reached AppState yet.
    crate::warm_pane_sync::reap_inflight_spares();
    // Notify control clients that the server is going away, matching tmux's
    // "%exit" wire notification before close. Flushes through the writer
    // thread so iTerm2 sees a proper EOF-with-reason instead of a raw TCP RST.
    if !app.control_clients.is_empty() {
        control::emit_notification(
            app,
            crate::types::ControlNotification::Exit {
                reason: Some("server exited".to_string()),
            },
        );
        // Brief drain window so writer threads can flush %exit + ST before the
        // process exits.
        std::thread::sleep(std::time::Duration::from_millis(80));
    }
    // Nobody attached: nothing to flush, so no wait.
    if crate::types::send_directive_to_all_clients("DETACH") > 0 {
        crate::types::wait_client_writers_gone(crate::types::DETACH_FLUSH_BUDGET);
    }
    crate::types::shutdown_persistent_streams();
    // A last sweep: a spare whose CreateProcessW returned while the reap above
    // was already past it registers its pid on the way out and kills its own
    // child, but a spawner that is slower than that leaves one more pid here.
    crate::warm_pane_sync::reap_inflight_spares();
    // TerminateProcess is synchronous on Windows — processes are already dead.
    // Minimal delay for OS handle cleanup.
    std::thread::sleep(std::time::Duration::from_millis(10));
    // Let one-shot replies already answered finish their close first.
    crate::server::connection::wait_one_shot_replies(crate::server::connection::ONE_SHOT_EXIT_BUDGET);
    std::process::exit(0);
}

/// True when `path` sits on a mapped network drive (`DRIVE_REMOTE`): its
/// CreateFile can stall like a UNC path when the host is unreachable, so the
/// direct file sink refuses it and points the user at a shell sink (which
/// runs as a child process and stalls only itself). `GetDriveTypeW` reads
/// the local mount table and does not touch the network.
#[cfg(windows)]
fn file_sink_drive_is_remote(path: &str) -> bool {
    // Judge `\\?\Z:\...` like `Z:\...`.
    let p = path.strip_prefix("\\\\?\\").unwrap_or(path);
    let bytes = p.as_bytes();
    if bytes.len() < 2 || bytes[1] != b':' || !bytes[0].is_ascii_alphabetic() {
        return false; // relative or non-drive path: resolved locally
    }
    let root: [u16; 4] = [bytes[0] as u16, b':' as u16, b'\\' as u16, 0];
    // winbase.h GetDriveTypeW return value (windows-sys 0.61 does not
    // re-export the DRIVE_* constants).
    const DRIVE_REMOTE: u32 = 4;
    unsafe {
        windows_sys::Win32::Storage::FileSystem::GetDriveTypeW(root.as_ptr()) == DRIVE_REMOTE
    }
}

#[cfg(not(windows))]
fn file_sink_drive_is_remote(_path: &str) -> bool {
    false
}

/// Build a JSON fragment with overlay state (popup, menu, confirm, display_panes).
/// Delegates popup-specific serialization to the popup module.
/// The win32 input mode sequence for Ctrl (+ Shift) + `c`, but only when the
/// pane `send_text_to_active` would reach reads `INPUT_RECORD`s and the key is
/// one whose VT encoding drops the modifier (issue #623).
///
/// `None` means "send the legacy tmux byte", which is what every shell and
/// every VT reading pane still gets.
#[cfg(windows)]
fn ctrl_key_record_seq_for_active(app: &mut AppState, c: char, shift: bool) -> Option<String> {
    let seq = crate::input::ctrl_key_win32_seq(c, shift)?;
    // Issue #845: a host that never asked for win32 input mode cannot parse
    // the record, so the key falls back to tmux's byte.
    if crate::input::active_pane_host_parses_win32_input(app)
        && crate::input::active_pane_is_record_reader(app)
    {
        Some(seq)
    } else {
        None
    }
}

fn serialize_overlay_json(app: &AppState) -> String {
    use crate::server::helpers::json_escape_string;

    // Popup overlay handles PopupMode, MenuMode, ConfirmMode, PaneChooser, and default
    let mut out = crate::popup::serialize_popup_overlay(app);

    // Include status_message for display-message without -p (#110).
    //
    // tmux(1) display-message: "a delay of zero waits for a key press."
    // So `-d 0` should keep the message visible until any key is pressed;
    // the SendKey / SendText handlers clear status_message, which dismisses
    // it naturally. Treat display_time == 0 as "sticky until keypress" by
    // skipping the time-based expiry check.
    if let Some((ref msg, since, per_msg_duration)) = app.status_message {
        let elapsed = since.elapsed().as_millis() as u64;
        let display_time = per_msg_duration.unwrap_or(app.display_time_ms);
        if display_time == 0 || elapsed < display_time {
            out.push_str(",\"status_message\":\"");
            out.push_str(&json_escape_string(msg));
            out.push('"');
            // A copy-mode prompt is a status message here, because copy mode
            // lives in the server and the command prompt lives in the client
            // (crate::input). tmux has no such split: its copy-mode search and
            // goto line prompts ARE command prompts (key-bindings.c:514, :515
            // and :530), so status.c draws their cursor like any other
            // prompt's. The client cannot draw one without knowing where it
            // sits, so the offset rides along with the text, and only for a
            // message that IS the prompt: a display-message has no cursor.
            if crate::copy_mode::copy_prompt_text(&app.mode).as_deref() == Some(msg.as_str()) {
                if let Some((label, at)) =
                    crate::copy_mode::copy_prompt_cursor(&app.mode, app.copy_prompt_back)
                {
                    // The label goes too: only the input scrolls when the
                    // prompt outgrows the line, as in tmux (status.c:922 to
                    // :948), so the client has to know where it ends.
                    out.push_str(",\"status_label\":");
                    out.push_str(&label.to_string());
                    out.push_str(",\"status_cursor\":");
                    out.push_str(&at.to_string());
                }
            }
        }
    }
    // A command line `command-prompt` waiting for its client (#789 follow up).
    // It stays in every frame until the client reports it closed; the client
    // opens each id once.
    if let Some(req) = app.prompt_request.as_ref() {
        if let Ok(json) = serde_json::to_string(req) {
            out.push_str(",\"prompt_request\":");
            out.push_str(&json);
        }
    }
    out
}

/// Build the top-level `image_blobs` JSON object for a dump-state frame.
///
/// Returns `{"<id>":"<base64 of SixelImage.raw>", ...}` for every sixel image
/// currently visible in the active window (per `helpers::visible_image_blobs`)
/// whose id is NOT yet in `app.shipped_image_ids`, and records each emitted id
/// so subsequent frames ship only the tiny per-leaf descriptor.  When every
/// visible id has already shipped this returns `"{}"`, keeping steady-state
/// frames small and NC-dedup effective (sixel design section 3b / M4).  Called
/// at BOTH dump-state build sites (design risk 7), and by the shared
/// server's `shared::frame::build_frame`.
pub(crate) fn build_image_blobs_json(app: &mut AppState) -> String {
    use base64::Engine as _;
    let visible = helpers::visible_image_blobs(app);
    let mut json = String::from("{");
    let mut first = true;
    for (id, raw) in visible {
        if app.shipped_image_ids.contains(&id) {
            continue;
        }
        if !first {
            json.push(',');
        }
        first = false;
        let b64 = base64::engine::general_purpose::STANDARD.encode(&raw);
        // ids are decimal digits and the standard base64 alphabet
        // (A-Za-z0-9+/=) needs no JSON escaping, so embed both verbatim.
        let _ = std::fmt::Write::write_fmt(&mut json, format_args!("\"{}\":\"{}\"", id, b64));
        app.shipped_image_ids.insert(id);
    }
    json.push('}');
    if app.shipped_image_ids.len() > SHIPPED_IMAGE_IDS_PRUNE_AT {
        let live = helpers::all_image_ids(app);
        app.shipped_image_ids.retain(|id| live.contains(id));
    }
    json
}

/// How many shipped ids the session keeps before it forgets the ones no pane
/// holds any more.  Ids are never reused, so an id that is gone never needs
/// its blob again; pruning only past this keeps the frame path free of the
/// walk over every window's panes.
const SHIPPED_IMAGE_IDS_PRUNE_AT: usize = 1024;

/// The longest the standby waits after the boot hold for the pool to have its
/// spares. It is only needed by the NEXT `new-session`.
const STANDBY_OWED_MAX: Duration = Duration::from_millis(2000);

/// How many ready spares the owed standby spawn waits for (capped by the
/// pool's own target). Two, and deliberately not `WARM_POOL_SIZE_DEFAULT`:
/// that default was two when this wait was measured, and tying the two
/// together would make a deeper default hold the standby until three or four
/// spares are up (usually the full STANDBY_OWED_MAX), so the shipped default
/// would behave differently from the same depth set by `PSMUX_WARM_POOL_SIZE`.
const STANDBY_OWED_READY: usize = 2;

/// Put every pane that exists now under the boot hold. A window or split
/// created while the hold is on is a shell somebody is waiting on, so the hold
/// keeps the pool and the standby back until it has started too.
fn boot_hold_watch_panes(app: &mut AppState) {
    let Some(mut hold) = app.boot_hold.take() else { return };
    let now = Instant::now();
    for w in app.windows.iter() {
        crate::tree::for_each_pane(&w.root, &mut |p| {
            if !hold.watching(p.id) && hold.watch(p.id, p.data_version.clone(), p.term.clone(), now) {
                crate::startup_trace::mark_detail("srv.boot.watch", &format!("pane={}", p.id));
                crate::warm_trace!("pool: boot hold watching pane={}", p.id);
            }
        });
    }
    app.boot_hold = Some(hold);
}

/// Start the source job for the commands the startup config kept
/// (config::load_config), as a runtime `source-file` starts its own (issue
/// #842). The job sends each command to this server and replays each config
/// line on the loop, so it starts only once the server has its window and
/// the loop is about to run. Its warnings join `config_warnings` when it ends;
/// the client has read those of the parse already, so the status line shows
/// the job's own only. A session a config file's `new-session` made runs only
/// some of the commands (config::made_session_runs).
fn start_startup_config_job(app: &mut AppState) {
    let lines = std::mem::take(&mut app.startup_source_lines);
    if lines.is_empty() {
        return;
    }
    let kind = if app.config_made_session {
        source_job::SourceJobKind::MadeSessionStartup
    } else {
        source_job::SourceJobKind::Startup
    };
    if let (Some(port), Some(tx)) = (app.control_port, app.control_tx.clone()) {
        if source_job::spawn_source_job(port, app.session_key.clone(), tx, lines, Vec::new(), Vec::new(), None, kind) {
            app.source_jobs_running += 1;
        }
    }
}

/// Start the plugin `.ps1` scripts the config queued (a `set -g @plugin`
/// whose entry script config.rs could not apply as config lines), each with
/// this server as its target. They get a job's environment, `TMUX` and psmux
/// on PATH, as a run-shell does: without `TMUX` their `psmux` calls went to
/// the most recent session, not to this one. Nothing waits for them here: the
/// server answers the calls they make back into psmux, and the startup drain
/// in run_server waits on the children it gets back.
fn spawn_plugin_scripts(app: &mut AppState) -> Vec<std::process::Child> {
    let scripts = std::mem::take(&mut app.pending_plugin_scripts);
    let target_session = app.port_file_base();
    let mut children = Vec::new();
    for ps1 in &scripts {
        // Resolve shell: pwsh (PS7) preferred, fall back to powershell.exe (Windows PS)
        let shell = if which::which("pwsh").is_ok() { "pwsh" } else { "powershell" };
        let mut cmd = std::process::Command::new(shell);
        cmd.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", ps1]);
        if !target_session.is_empty() {
            cmd.env("PSMUX_TARGET_SESSION", &target_session);
        }
        #[cfg(windows)]
        crate::commands::ensure_psmux_on_path(&mut cmd);
        crate::commands::apply_job_env(&mut cmd);
        cmd.stdin(std::process::Stdio::null());
        cmd.stdout(std::process::Stdio::null());
        cmd.stderr(std::process::Stdio::null());
        { use crate::platform::HideWindowCommandExt; cmd.hide_window(); }
        if let Ok(child) = cmd.spawn() {
            children.push(child);
        }
    }
    children
}

/// What a pane is spawned with, of the options a config file can change:
/// default-shell, allow-predictions, the two Claude Code options and
/// env-shim, in that order.
type SpawnInputs = (String, bool, bool, bool, bool);

/// Adopt the claiming client's environment, then reload the config over
/// a reset of what it derives (key tables, hooks): what a claim does so the
/// standby becomes what a cold spawn from that client would be. Returns the
/// spawn inputs the standby booted with, whether the environment changed and
/// whether PATH did. Run by the claim, or earlier by `claim-prepare` (#1147).
fn claim_adopt_env_and_load_config(app: &mut AppState, env_bytes: Option<&[u8]>, env_file: Option<&str>) -> (SpawnInputs, bool, bool) {
    let mut env_adopted = false;
    let mut path_changed = false;
    let env_plan = match (env_bytes, env_file) {
        // The block came inline (`-E`): the file the client also
        // wrote for older standbys is not opened at all.
        (Some(bytes), _) => Some(crate::client_env::adopt_from_bytes(bytes)),
        (None, Some(envf)) => Some(crate::client_env::adopt_from_file(envf)),
        (None, None) => None,
    };
    if let Some(plan) = env_plan {
        env_adopted = !plan.is_empty();
        path_changed = plan.touches("PATH");
        warm_debug(&format!(
            "CLAIM: env adopt set={} removed={}",
            plan.set.len(),
            plan.remove.len()
        ));
    }
    // Update env so run-shell/hooks from this server target the new name
    env::set_var("PSMUX_TARGET_SESSION", app.port_file_base());
    // Job children (run-shell, if-shell, #(), popups) get $TMUX (#804).
    crate::commands::publish_job_env(app.control_port, app.socket_name.as_deref());
    // Re-load user config so the claimed session reflects the
    // current config file.  The warm server loaded config at
    // its own startup, but the user may have changed their
    // config since then (or the warm server was spawned by a
    // different session with a different PSMUX_CONFIG_FILE).
    // Clear config-derived state first so the reload is authoritative:
    // hooks removed from the config drop out, and `set-hook -a`
    // append hooks don't stack a second copy onto the warm server's.
    app.key_tables.clear();
    app.hooks.clear();
    app.defaults_suppressed = false;
    crate::config::populate_default_bindings(app);
    // What this standby booted with: the shell, and the
    // options its init script and environment were made from.
    // Its window 0 pane and every spare in its pool are already
    // running with them.
    let spawn_at_boot = pool_spawn_inputs(app);
    load_config(app);
    (spawn_at_boot, env_adopted, path_changed)
}

/// The claim's environment and config step: [`claim_adopt_env_and_load_config`],
/// unless `claim-prepare` already did it for a `start-server` command list
/// (#1147). Then reloading would wipe what that list set (bind-key, set-hook,
/// `set -g` of an option the config also sets) before its `new-session`, so
/// only the session's new name is published to job children.
fn claim_config_step(app: &mut AppState, env_bytes: Option<&[u8]>, env_file: Option<&str>) -> (SpawnInputs, bool, bool) {
    match app.claim_prepared.take() {
        Some(prepared) => {
            warm_debug("CLAIM: prepared by claim-prepare; config not reloaded");
            if let Some(f) = env_file {
                // The client still wrote it for an older standby.
                let _ = std::fs::remove_file(f);
            }
            env::set_var("PSMUX_TARGET_SESSION", app.port_file_base());
            crate::commands::publish_job_env(app.control_port, app.socket_name.as_deref());
            prepared
        }
        None => claim_adopt_env_and_load_config(app, env_bytes, env_file),
    }
}

/// What a spare shell in the pool was spawned with, of the options a config
/// file can change: warm_pane_sync::for_option_change respawns the pool for
/// each of them.
fn pool_spawn_inputs(app: &AppState) -> SpawnInputs {
    (
        app.default_shell.clone(),
        app.allow_predictions,
        app.claude_code_fix_tty,
        app.claude_code_force_interactive,
        app.env_shim,
    )
}

/// What a claim of a standby respawns once it has loaded the config again.
#[derive(Debug, PartialEq, Eq)]
struct ClaimRespawn {
    /// Window 0, before the reply: the config changed what it was spawned
    /// with.
    window0: bool,
    /// Window 0, after the reply: only PATH changed (#773).
    window0_after_reply: bool,
    /// The spare pool, after the reply, and why.
    pool: Option<&'static str>,
}

/// A standby spawned its window 0 pane and its pool with the config as it was
/// when it booted (`at_boot`); the claim loaded the config again (`now`).
/// tmux has no standby: a new session's first window runs with the config as
/// it is, so whatever changed what a pane is spawned with respawns both
/// (#1127). Comparing default-shell alone left env-shim, allow-predictions
/// and the Claude Code options of the old config in the claimed session.
fn claim_respawn(at_boot: &SpawnInputs, now: &SpawnInputs, env_adopted: bool, path_changed: bool) -> ClaimRespawn {
    let spawn_changed = at_boot != now;
    ClaimRespawn {
        window0: spawn_changed,
        window0_after_reply: path_changed && !spawn_changed,
        pool: if spawn_changed {
            Some("claim: spawn options changed since the standby booted")
        } else if env_adopted {
            Some("claim: client environment adopted")
        } else {
            None
        },
    }
}

/// Respawn the spare pool when a sourced file (a runtime `source-file`, or a
/// line its job or the startup config's job replays) changed what a spare is
/// spawned with. `set` from the CLI goes through for_option_change; a file's
/// `set` did not, so after `set -g default-shell` in a sourced file the next
/// new-window still opened the old shell from the pool.
fn reconcile_pool_after_source(
    app: &mut AppState,
    pty_system: &dyn portable_pty::PtySystem,
    before: &SpawnInputs,
) {
    if pool_spawn_inputs(app) != *before {
        crate::warm_pane_sync::apply(
            app,
            pty_system,
            crate::warm_pane_sync::WarmPaneSync::Respawn("sourced file changed a spawn option"),
        );
    }
}

fn should_spawn_warm_server(app: &AppState) -> bool {
    app.warm_enabled && app.session_name != "__warm__" && !app.destroy_unattached
}

fn ensure_session_registry_files(app: &AppState) {
    let Some(port) = app.control_port else { return; };
    let dir = crate::paths::psmux_dir();
    // An unclaimed standby never rebuilds a deleted data directory: nothing is
    // waiting for it there, and its watchdog ends it on the next tick.
    if app.is_warm_server() && !std::path::Path::new(&dir).is_dir() {
        return;
    }
    let _ = std::fs::create_dir_all(&dir);

    let base = app.port_file_base();
    // A file left by a session spelled differently would keep its spelling
    // under the writes below, and case-exact routing would then miss this
    // session (issue #774).
    crate::session::heal_registry_spelling(&base);
    let port_path = crate::paths::port_file(&base);
    let key_path = crate::paths::key_file(&base);
    let sid_path = crate::paths::sid_file(&base);
    let port_value = port.to_string();
    let sid_value = app.session_id.to_string();

    // Write the .key (and .sid) BEFORE the .port file: the .port file is the
    // readiness beacon clients poll for, so every credential they will read
    // next must already be on disk when it appears. Writing .port first opened
    // a window where a cold-start attach read an empty .key and failed AUTH
    // with "psmux: auth failed" (issue #496).
    if std::fs::read_to_string(&key_path)
        .map(|s| s.trim() != app.session_key)
        .unwrap_or(true)
    {
        let _ = std::fs::write(&key_path, &app.session_key);
    }

    if std::fs::read_to_string(&sid_path)
        .map(|s| s.trim() != sid_value)
        .unwrap_or(true)
    {
        let _ = std::fs::write(&sid_path, &sid_value);
    }

    // Record this server's OS process ID (issue #448). Written together with
    // port/key/sid so a live server is never listening without a PID anchor, and
    // re-ensured periodically so the entry self-heals after rename/claim. This is
    // what lets startup reap live-but-orphaned duplicate servers by identity.
    //
    // The body is `pid:creation_filetime`: the creation time lets kill-server's
    // force-kill fallback confirm identity (exact match) before terminating, so a
    // recycled pid is never killed. Readers tolerate a bare pid too.
    let pid_path = crate::paths::pid_file(&base);
    let self_pid = std::process::id();
    let pid_value = crate::session::format_pid_file_contents(
        self_pid,
        crate::platform::process_kill::process_creation_time(self_pid).unwrap_or(0),
    );
    if std::fs::read_to_string(&pid_path)
        .map(|s| s.trim() != pid_value)
        .unwrap_or(true)
    {
        let _ = std::fs::write(&pid_path, &pid_value);
    }

    crate::startup_trace::mark("srv.reg.pid");

    // Establish the namespace's stable identity (issue #509) before the .port
    // beacon, so a client that sees a ready server can immediately query
    // `#{server_instance}` and get a value. Minted by the namespace's first
    // server and left alone by every later one; re-ensured here so it self-heals
    // if the file is lost while the namespace is still up.
    let _ = crate::session::ensure_namespace_instance(app.socket_name.as_deref(), self_pid);
    crate::startup_trace::mark("srv.reg.instance");

    // Claim this process for this data dir (issue #510). Keyed by PID and kept
    // outside the per-session registry on purpose: the `.pid` entry above is
    // removed with its session, but the reaper still needs to recognise a
    // server as its own AFTER that happens - a spawn-race duplicate, or a
    // registry wipe, is exactly the case it must clean up. Re-ensured here so
    // the claim self-heals if the file is deleted underneath a live server.
    crate::session::write_server_marker(self_pid);
    crate::startup_trace::mark("srv.reg.marker");

    // .port goes LAST: it is the readiness beacon (see comment above).
    if std::fs::read_to_string(&port_path)
        .map(|s| s.trim() != port_value)
        .unwrap_or(true)
    {
        let _ = std::fs::write(&port_path, &port_value);
    }
}

/// Automatic rename / allow-rename: resolve window names from each pane's
/// foreground process or title. Returns whether any window name changed.
///
/// Run AFTER a dump-state has been answered, not before: the foreground
/// process lookup walks the process table (9 to 11 ms), and on the first
/// dump of a freshly attached client (a pane that has just printed is always
/// due) it sat between the client's request and its first frame, measured as
/// 14.5 ms of a 100 ms warm launch to prompt.
fn auto_rename_windows(app: &mut AppState) -> bool {
    let mut changed = false;
    // Out of `app` for the loop, which borrows the windows (#1162).
    let mut named_from_child = std::mem::take(&mut app.auto_named_from_child);
    {
        let in_copy = app.mode.in_copy();
        let global_auto_rename = app.automatic_rename;
        let allow_rename = app.allow_rename;
        // #648: automatic-rename is a WINDOW option, so each
        // window decides for itself whether the rename loop
        // touches it. Resolved per window inside the loop from
        // the window's own table, so this tick allocates nothing.
        let any_auto_rename = global_auto_rename
            || app.windows.iter().any(|w| {
                crate::server::options::win_flag(w, "automatic-rename", global_auto_rename)
            });
        if (any_auto_rename || allow_rename) && !in_copy {
            for win in app.windows.iter_mut() {
                if win.manual_rename { continue; }
                let auto_rename =
                    crate::server::options::win_flag(win, "automatic-rename", global_auto_rename);
                if !auto_rename && !allow_rename { continue; }
                // #1162: unseen output counts too (see window_name_check_due_for).
                let due = crate::tree::active_pane(&win.root, &win.active_path)
                    .is_some_and(|p| helpers::window_name_check_due_for(win, p.last_title_check));
                if let Some(p) = crate::tree::active_pane_mut(&mut win.root, &win.active_path) {
                    if p.dead { continue; }
                    // tmux names.c:66: no output since the last
                    // check means nothing to rename, so the
                    // process table walk is skipped. Without this
                    // the #658 idle floor made every attached
                    // client cost one walk per window per second.
                    if !due { continue; }
                    let now = std::time::Instant::now();
                    p.last_title_check = now;
                    // #1162: the process table this lookup reads may predate
                    // the output that made the check due (the render path
                    // serves the old table and refreshes behind it). Date
                    // the check by that table, so a check made on a stale
                    // table stays owed and runs again once the refresh has
                    // landed, at most every 100 ms.
                    let table_at = crate::platform::process_info::process_table_stamp();
                    if p.child_pid.is_none() {
                        p.child_pid = crate::platform::mouse_inject::get_child_pid(&*p.child);
                    }
                    let new_name = if auto_rename {
                        // automatic-rename: use foreground process name
                        if let Some(pid) = p.child_pid {
                            let found = crate::platform::process_info::get_foreground_process_name(pid);
                            p.last_title_check = helpers::name_check_dated_by_table(now, table_at);
                            // No child: keep the name (#229) unless it came from a
                            // child that has now exited (#1162).
                            match helpers::auto_rename_answer(
                                &mut named_from_child, p.id, found,
                                || crate::platform::process_info::get_process_name(pid),
                            ) {
                                Some(name) => name,
                                None => continue,
                            }
                        } else if allow_rename && !p.title.is_empty() {
                            p.title.clone()
                        } else {
                            continue;
                        }
                    } else if allow_rename {
                        // allow-rename only: use OSC title from child
                        if let Ok(parser) = p.term.lock() {
                            let title = parser.screen().title();
                            if !title.is_empty() {
                                title.to_string()
                            } else {
                                continue;
                            }
                        } else {
                            continue;
                        }
                    } else {
                        continue;
                    };
                    // #647 (WIN-03): an inferred name comes from a
                    // process or path and must be sanitized the same
                    // way an explicit rename is (tmux names.c:169).
                    let new_name = crate::util::clean_name(&new_name);
                    if !new_name.is_empty() && win.name != new_name {
                        win.name = new_name;
                        changed = true;
                    }
                }
            }
        }
    }
    app.auto_named_from_child = named_from_child;
    changed
}

/// Diagnostic-only logging for warm-server lifecycle races. Gated behind
/// PSMUX_WARM_DEBUG=1 so it is a no-op in normal operation and tests. Writes to
/// %TEMP%\psmux_warm_debug.log (never inside the repo).
fn warm_debug(msg: &str) {
    if std::env::var("PSMUX_WARM_DEBUG").map(|v| v == "1").unwrap_or(false) {
        let tmp = env::var("TEMP")
            .or_else(|_| env::var("TMP"))
            .unwrap_or_else(|_| ".".to_string());
        let path = format!("{}\\psmux_warm_debug.log", tmp);
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
            let _ = std::io::Write::write_all(
                &mut f,
                format!("[{} pid={}] {}\n", ts, std::process::id(), msg).as_bytes(),
            );
        }
    }
}

/// #817: the standby's console host choice and the claiming client's, when
/// they differ.  `None` (claim may go ahead) when they agree, when the client
/// sent no readable environment, or when the standby is HELD (#734): a held
/// standby is the server `start-server` made, and a session must land in it
/// whatever the client's environment says, just as tmux never re-picks a
/// running server's terminal.
#[cfg(windows)]
fn conpty_host_mismatch(
    app: &AppState,
    client_env_file: Option<&str>,
    client_env_bytes: Option<&[u8]>,
) -> Option<(Option<std::ffi::OsString>, Option<std::ffi::OsString>)> {
    let want = match client_env_bytes {
        Some(b) => crate::client_env::client_conpty_dir_in_block(b)?,
        None => crate::client_env::client_conpty_dir(client_env_file?)?,
    };
    let have = portable_pty::win::conpty_requested_dir().map(|p| p.into_os_string());
    if crate::client_env::same_conpty_dir(have.as_deref(), want.as_deref()) {
        return None;
    }
    if std::path::Path::new(&crate::paths::held_file(app.port_file_base())).is_file() {
        return None;
    }
    Some((have, want))
}

#[cfg(not(windows))]
fn conpty_host_mismatch(
    _app: &AppState,
    _client_env_file: Option<&str>,
    _client_env_bytes: Option<&[u8]>,
) -> Option<(Option<std::ffi::OsString>, Option<std::ffi::OsString>)> {
    None
}

/// Check if the active pane is currently squelched (hiding injected cd+cls).
/// Uses the non-consuming `squelch_cleared()` so the layout serialiser can
/// still properly consume the sentinel via `take_squelch_cleared()`.
fn is_active_pane_squelched(app: &AppState) -> bool {
    if app.windows.is_empty() { return false; }
    let win = &app.windows[app.active_idx];
    if let Some(p) = active_pane(&win.root, &win.active_path) {
        if let Some(deadline) = p.squelch_until {
            let sentinel = p.term.lock()
                .map(|parser| parser.screen().squelch_cleared())
                .unwrap_or(false);
            !sentinel && Instant::now() < deadline
        } else { false }
    } else { false }
}

/// RAII guard for the warm-spawn lock file. Removing the file on drop lets a
/// later warm spawn proceed.
struct WarmSpawnLock(std::path::PathBuf);
impl Drop for WarmSpawnLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// How long a warm-spawn lock whose holder cannot be identified is respected.
/// Only reachable for a lock written by a build that recorded no usable holder,
/// or one whose body cannot be read: an identifiable holder is settled by
/// liveness instead, which is both faster and exact.
const WARM_SPAWN_LOCK_MAX_AGE: Duration = Duration::from_secs(20);

/// Is `path` older than `max`? Unreadable metadata counts as "not old", so an
/// unknown lock is respected rather than stolen.
fn lock_older_than(path: &std::path::Path, max: Duration) -> bool {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| std::time::SystemTime::now().duration_since(t).ok())
        .map(|age| age > max)
        .unwrap_or(false)
}

/// May this warm-spawn lock be taken from whoever wrote it?
///
/// The lock names its holder, so the question "is a spawn really in progress"
/// has an exact answer: is that process still there. A spawn takes
/// milliseconds, so a lock whose holder is gone was left behind by a process
/// that died mid spawn, and respecting it only keeps the standby missing.
///
/// Judging that by the file's AGE alone was issue #677. A lock naming a pid
/// that does not exist blocked the spawn for the full window, and because
/// nothing retried afterwards the standby then stayed missing until the user
/// happened to create another session: measured with a lock naming a dead pid,
/// no standby appeared in 12 s, none after a further 25 s of waiting, and one
/// appeared instantly on the next creation once the age rule finally allowed it.
fn warm_spawn_lock_is_abandoned(path: &std::path::Path) -> bool {
    let Ok(body) = std::fs::read_to_string(path) else {
        return lock_older_than(path, WARM_SPAWN_LOCK_MAX_AGE);
    };
    let Some((pid, creation)) = crate::session::parse_pid_file_contents(&body) else {
        return lock_older_than(path, WARM_SPAWN_LOCK_MAX_AGE);
    };
    if !crate::platform::process_is_alive(pid) {
        return true;
    }
    // The pid is live, but a pid is reused: only the recorded creation time
    // settles that it is the SAME process. A mismatch means the holder is gone
    // and something unrelated now owns that number.
    if let Some(expected) = creation {
        if !crate::session::confirms_identity(
            crate::platform::process_kill::process_creation_time(pid),
            expected,
        ) {
            return true;
        }
    }
    // A live, confirmed holder is spawning right now. Respect it, but not for
    // ever: a holder wedged mid spawn must not hold the standby hostage.
    lock_older_than(path, WARM_SPAWN_LOCK_MAX_AGE)
}

/// Acquire the warm-spawn lock guarding the check->spawn window in
/// `spawn_warm_server`. Returns `Some(guard)` when this caller owns the lock and
/// may proceed to spawn, or `None` when another spawn is already in progress (in
/// which case the caller must NOT spawn). A lock left behind by a holder that is
/// no longer running is stolen at once; see `warm_spawn_lock_is_abandoned`.
fn acquire_warm_spawn_lock(lock_path: &str) -> Option<WarmSpawnLock> {
    use std::io::Write as _;
    let path = std::path::PathBuf::from(lock_path);
    for _ in 0..2 {
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut f) => {
                // Record the holder the way the session registry records a
                // server, so the next caller can ask whether it is still alive
                // rather than wait out a timeout for a process that has gone.
                let pid = std::process::id();
                let creation =
                    crate::platform::process_kill::process_creation_time(pid).unwrap_or(0);
                let _ = write!(f, "{}", crate::session::format_pid_file_contents(pid, creation));
                return Some(WarmSpawnLock(path));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if warm_spawn_lock_is_abandoned(&path) {
                    let _ = std::fs::remove_file(&path);
                    continue;
                }
                return None;
            }
            Err(_) => return None,
        }
    }
    None
}

/// The registry base name of the standby for this server's namespace.
///
/// One function so the spawner and the health check below cannot disagree
/// about which files describe the standby.
fn warm_base_name(app: &AppState) -> String {
    match app.socket_name {
        Some(ref sn) => format!("{}____warm__", sn),
        None => "__warm__".to_string(),
    }
}

/// How often a running server checks that a standby still exists.
const WARM_STANDBY_CHECK_INTERVAL: Duration = Duration::from_secs(10);

/// Put a standby back if there is not one.
///
/// `spawn_warm_server` was only ever called from two places, a server starting
/// up and a claim being answered, and nothing retried. So a standby that died
/// (killed, crashed, taken with a machine that slept) stayed dead until the
/// user happened to create another session, and `new-session` silently went
/// back to paying a cold spawn every time. Measured for issue #677: with a
/// live server sitting beside it, no standby came back in 90 s.
///
/// Cheap in the case that matters, which is the one where nothing is wrong:
/// the standby's pid anchor is one small file read, and only a reading of
/// "gone" pays for the spawn path. That path does its own checks before
/// spawning anything, so calling it on a false alarm costs a lock file and a
/// probe rather than a second standby.
fn ensure_warm_standby(app: &AppState) {
    if !should_spawn_warm_server(app) {
        return;
    }
    // Some(true) is a live standby and the end of it. Some(false) is
    // definitively dead. None means there is no anchor to read, which is what
    // a standby that was never started looks like too, so both fall through to
    // the spawner rather than being assumed healthy.
    if crate::session::registry_pid_anchor_alive(&warm_base_name(app)) == Some(true) {
        return;
    }
    warm_debug("periodic check: no live standby -- respawning");
    spawn_warm_server(app);
}

/// The server that spawned this standby, as `(pid, creation FILETIME)`, from
/// the `--spawner` argument. Unset for a standby started by `psmux
/// start-server` (a CLI process that exits at once) and for every non standby.
static WARM_SPAWNER: std::sync::OnceLock<(u32, u64)> = std::sync::OnceLock::new();

/// Record the spawner named by `--spawner pid:creation`. Called once, from the
/// `server` argument parser, before `run_server`.
pub fn set_warm_spawner(spec: &str) {
    if let Some((pid, Some(creation))) = crate::session::parse_pid_file_contents(spec) {
        if pid != 0 && creation != 0 {
            let _ = WARM_SPAWNER.set((pid, creation));
        }
    }
}

fn warm_spawner() -> Option<(u32, u64)> {
    WARM_SPAWNER.get().copied()
}

/// How often an unclaimed standby asks whether it has been orphaned.
const WARM_ORPHAN_CHECK_INTERVAL: Duration = Duration::from_millis(250);

/// How long an unclaimed standby outlives the last server of its namespace.
///
/// Closing the last session and opening psmux again a little later is the
/// most common way to start it, and the standby is what makes that start warm
/// (about 100 ms against about 500 ms cold). So an emptied namespace keeps its
/// standby this long, then the standby ends: it never holds its shells forever.
/// `PSMUX_WARM_EMPTY_GRACE_MS` overrides it (tests use a few seconds).
const WARM_EMPTY_GRACE_DEFAULT: Duration = Duration::from_secs(15 * 60);

fn warm_empty_grace() -> Duration {
    static GRACE: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();
    *GRACE.get_or_init(|| {
        std::env::var("PSMUX_WARM_EMPTY_GRACE_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(Duration::from_millis)
            .unwrap_or(WARM_EMPTY_GRACE_DEFAULT)
    })
}

/// When this standby first saw its namespace empty, while it still is.
static WARM_EMPTY_SINCE: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);

/// When the registry was last read for a live peer, once the grace is over.
static WARM_EMPTY_LAST_WALK: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);

/// Whether this unclaimed standby must end, and why. See
/// `session::warm_standby_verdict` for the rule and why it closes the
/// kill-server race; this only gathers the facts.
fn check_warm_standby_orphaned(app: &AppState) -> crate::session::WarmStandbyVerdict {
    let dir = crate::paths::psmux_dir();
    let dir_path = std::path::Path::new(&dir);
    let spawner = warm_spawner();
    let mut facts = crate::session::WarmStandbyFacts {
        own_creation: crate::platform::process_kill::process_creation_time(std::process::id()),
        spawner_creation: spawner.map(|(_, c)| c),
        // Creation time alone is not liveness (an exited process whose object
        // is still held open answers GetProcessTimes), hence both checks.
        spawner_alive: spawner
            .map(|(pid, c)| {
                crate::platform::process_is_alive(pid)
                    && crate::platform::process_kill::process_creation_time(pid) == Some(c)
            })
            .unwrap_or(false),
        kill_marker: crate::session::read_kill_marker(dir_path, app.socket_name.as_deref()),
        data_dir_present: dir_path.is_dir(),
        live_peer: None,
        held: app.is_held_standby(),
    };
    // A kill or a deleted data dir ends the standby at once, as before.
    let base = crate::session::warm_standby_verdict(&facts);
    let mut since = WARM_EMPTY_SINCE.lock().unwrap_or_else(|e| e.into_inner());
    if base != crate::session::WarmStandbyVerdict::Keep {
        *since = None;
        return base;
    }
    // Only a standby whose spawner is gone (and is not the held empty server)
    // can be in an emptied namespace. Everything else is master's check.
    if facts.spawner_creation.is_none() || facts.spawner_alive || facts.held {
        *since = None;
        return base;
    }
    // The grace runs on this process's own clock, and the registry is NOT
    // read while it runs: this check sits on the server thread that also
    // answers claim-session, so a walk every tick slowed the warm claim the
    // grace exists to keep (about 35 ms at p50). It is read once the grace is
    // over, and then at most once a second: a live peer starts the grace
    // again, none ends the standby.
    let now = Instant::now();
    let first = *since.get_or_insert(now);
    if !crate::session::warm_empty_grace_over(first, now, warm_empty_grace()) {
        return crate::session::WarmStandbyVerdict::Keep;
    }
    let mut last = WARM_EMPTY_LAST_WALK.lock().unwrap_or_else(|e| e.into_inner());
    if last.is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(1)) {
        return crate::session::WarmStandbyVerdict::Keep;
    }
    *last = Some(now);
    facts.live_peer = Some(crate::session::namespace_has_live_peer(
        dir_path,
        app.socket_name.as_deref(),
        std::process::id(),
        |pid| {
            if crate::platform::process_is_alive(pid) {
                crate::platform::process_kill::process_creation_time(pid)
            } else {
                None
            }
        },
    ));
    let verdict = crate::session::warm_standby_verdict_with_peers(&facts);
    if verdict != crate::session::WarmStandbyVerdict::NamespaceEmpty {
        // A server of the namespace is running again: a new grace for the
        // next time it empties.
        *since = Some(now);
        return crate::session::WarmStandbyVerdict::Keep;
    }
    verdict
}

/// Spawn a standby "warm server" process that pre-loads config + shell.
/// When `psmux new-session` is run later, the CLI claims this warm server
/// via `claim-session` instead of cold-spawning, making session creation
/// nearly instant.  The warm server uses session name `__warm__`.
fn spawn_warm_server(app: &AppState) {
    // destroy-unattached means the user expects the session to be torn down
    // when the last client leaves; keeping a hidden warm server alive breaks
    // that expectation and makes exit-empty appear ineffective.
    if !should_spawn_warm_server(app) {
        return;
    }
    // Skip if a warm server already exists
    let warm_base = warm_base_name(app);
    let warm_port_path = crate::paths::port_file(&warm_base);
    warm_debug(&format!("spawn_warm_server entry base={} port_exists={}", warm_base, std::path::Path::new(&warm_port_path).exists()));
    // Serialize the check->spawn window: without this, two callers can both see
    // "no warm" (a freshly-spawned warm hasn't written its port yet) and each
    // spawn one, orphaning all but the last. This is the primary process-leak source.
    let warm_lock_path = crate::paths::spawnlock_file(&warm_base);
    let spawn_lock = match acquire_warm_spawn_lock(&warm_lock_path) {
        Some(g) => g,
        None => { warm_debug("another warm spawn in progress -- skipping"); return; }
    };
    if std::path::Path::new(&warm_port_path).exists() {
        // Check if it's actually a live, unclaimed warm server.
        // TCP reachability alone is not sufficient: OS ephemeral-port reuse or
        // duplicated-warm churn can leave __warm__.port pointing at a real
        // claimed session.  That server answers TCP connects but is NOT warm,
        // so returning early here means warm never re-establishes and every
        // subsequent open stays cold (~1-5s) until the pointer is manually removed.
        let mut is_genuine_warm = false;
        if let Ok(port_str) = std::fs::read_to_string(&warm_port_path) {
            if let Ok(port) = port_str.trim().parse::<u16>() {
                let addr = format!("127.0.0.1:{}", port);
                if std::net::TcpStream::connect_timeout(
                    &addr.parse().unwrap(),
                    Duration::from_millis(100),
                ).is_ok() {
                    // TCP is up — verify the session name via AUTH.
                    let warm_key_path = crate::paths::key_file(&warm_base);
                    if let Ok(key) = std::fs::read_to_string(&warm_key_path) {
                        let key = key.trim().to_string();
                        if !key.is_empty() {
                            // Ask the server what its session name is.
                            // `session-info` answers `NAME: N windows ...`
                            // from the server's own state. Not a format: a
                            // held standby (#734) expands `#{session_name}`
                            // empty, as tmux does with no session.
                            // Timeout is capped at 500ms inside send_auth_cmd_response.
                            match crate::session::send_auth_cmd_response(
                                &addr, &key,
                                b"session-info\n",
                            ).map(|r| r.split(": ").next().unwrap_or("").trim().to_string()) {
                                Ok(resp) if resp == "__warm__" => {
                                    warm_debug("early-return: existing warm verified alive");
                                    is_genuine_warm = true;
                                }
                                Ok(resp) => {
                                    warm_debug(&format!(
                                        "warm port reachable but session='{}' (not __warm__) — treating as stale",
                                        resp.trim()
                                    ));
                                }
                                Err(_) => {
                                    warm_debug("warm port reachable but auth/query failed — treating as stale");
                                }
                            }
                        }
                    }
                }
            }
        }
        if is_genuine_warm {
            return;
        }
        // Stale or wrong-server port file — remove it (and matching key/sid files)
        warm_debug("removing STALE warm port/key/sid (unreachable or not a warm server)");
        let _ = std::fs::remove_file(&warm_port_path);
        let warm_key_path = crate::paths::key_file(&warm_base);
        let _ = std::fs::remove_file(&warm_key_path);
        let warm_sid_path = crate::paths::sid_file(&warm_base);
        let _ = std::fs::remove_file(&warm_sid_path);
    }
    warm_debug("SPAWNING new warm server");
    let exe = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("psmux"));
    let mut args: Vec<String> = vec!["server".into(), "-s".into(), "__warm__".into()];
    if let Some(ref sn) = app.socket_name {
        args.push("-L".into());
        args.push(sn.clone());
    }
    // Pass current terminal dimensions so the warm server's first window
    // and warm pane are spawned at the right size.
    let area = app.client_area;
    if area.width > 1 && area.height > 1 {
        args.push("-x".into());
        args.push(area.width.to_string());
        args.push("-y".into());
        args.push(area.height.to_string());
    }
    // Tell the standby who spawned it, so that a kill-server which ends this
    // server before the standby has registered still reaches the standby
    // (`check_warm_standby_orphaned`).
    let self_pid = std::process::id();
    if let Some(creation) = crate::platform::process_kill::process_creation_time(self_pid) {
        args.push("--spawner".into());
        args.push(crate::session::format_pid_file_contents(self_pid, creation));
    }
    #[cfg(windows)]
    {
        let spawned = crate::platform::spawn_server_hidden(&exe, &args);
        warm_debug(&format!("spawned warm server pid={:?}", spawned.as_ref().ok()));
        // Hold the spawn lock until the new warm server registers its port, so a
        // concurrent caller observes the genuine warm instead of racing another
        // spawn. Done off-thread to avoid blocking the caller.
        let port_path = warm_port_path.clone();
        std::thread::spawn(move || {
            let _lock = spawn_lock; // released on drop
            for _ in 0..30 {
                std::thread::sleep(Duration::from_millis(100));
                if std::path::Path::new(&port_path).exists() {
                    std::thread::sleep(Duration::from_millis(150));
                    break;
                }
            }
        });
    }
    #[cfg(not(windows))]
    {
        let mut cmd = std::process::Command::new(&exe);
        for a in &args { cmd.arg(a); }
        cmd.stdin(std::process::Stdio::null());
        cmd.stdout(std::process::Stdio::null());
        cmd.stderr(std::process::Stdio::null());
        let _ = cmd.spawn();
        drop(spawn_lock);
    }
}

/// Parse a popup dimension spec: "80" (absolute) or "95%" (percentage of term_dim).
fn parse_popup_dim(spec: &str, term_dim: u16, default: u16) -> u16 {
    if let Some(pct_str) = spec.strip_suffix('%') {
        if let Ok(pct) = pct_str.parse::<u16>() {
            let pct = pct.min(100);
            (term_dim as u32 * pct as u32 / 100) as u16
        } else {
            default
        }
    } else {
        spec.parse().unwrap_or(default)
    }
}

/// Process a single CtrlReq during the post-config plugin drain loop.
/// Handles the subset of requests that plugin scripts send (set, show, bind,
/// source-file) and silently drops others.
fn drain_plugin_req(
    app: &mut AppState,
    req: CtrlReq,
) {
    // #803: a `-g` write to an option the session overrides lands on the
    // global it shadows (see the main request loop).
    let Some(req) = crate::server::options::divert_shadowed_global_request(app, req) else { return };
    match req {
        CtrlReq::SetOption(option, value) => {
            if apply_set_option(app, &option, &value, false).is_ok() {
                app.user_set_options.insert(option.clone());
                // pane-border-status changes the effective content height (#288)
                if option == "pane-border-status" {
                    resize_all_panes(app);
                }
                if option == "window-size" && crate::resize_window::refresh_dynamic_window_sizes(app) {
                    resize_all_panes(app);
                }
            }
        }
        CtrlReq::SetOptionQuiet(option, value, quiet) => {
            if apply_set_option(app, &option, &value, quiet).is_ok() {
                app.user_set_options.insert(option.clone());
                if option == "pane-border-status" {
                    resize_all_panes(app);
                }
                if option == "window-size" && crate::resize_window::refresh_dynamic_window_sizes(app) {
                    resize_all_panes(app);
                }
            }
        }
        CtrlReq::SetOptionAppend(option, value) => {
            if option.starts_with('@') {
                let existing = app.global_session_user_options.get(&option).cloned().unwrap_or_default();
                app.global_session_user_options.insert(option, format!("{}{}", existing, value));
            } else {
                match option.as_str() {
                    // An ARRAY option appends an ITEM, not characters: tmux's
                    // `-a` on an array adds an element rather than
                    // string-concatenating onto the last one.
                    name if crate::command_alias::is_alias_option(name) => {
                        let _ = crate::command_alias::write(&app.command_aliases).set(name, &value, true);
                    }
                    name if crate::server::options::is_stored_array_option(name) => {
                        let _ = crate::server::options::set_array_option(app, name, &value, true);
                    }
                    "status-left" => app.status_left.push_str(&value),
                    "status-right" => app.status_right.push_str(&value),
                    "status-style" => app.status_style.push_str(&value),
                    // A colour is set, not appended to (options.c:1303-1305).
                    "status-bg" | "status-fg" => {
                        let _ = apply_set_option(app, &option, &value, true);
                    }
                    "window-style" | "window-active-style" => {
                        app.builtin_text_options
                            .entry(option.clone())
                            .or_default()
                            .push_str(&value);
                        app.user_set_options.insert(option);
                    }
                    _ => {}
                }
            }
        }
        CtrlReq::SetOptionUnset(option) => {
            // The same shared restore the main request loop and the config
            // parser use: the catalog default for a table option, removal for
            // a `@user` option, and the explicit-set mark erased either way so
            // a following `set -o` applies (#619). This arm used to touch only
            // the mark and leave the VALUE exactly where the user had put it.
            crate::server::options::reset_option_to_default(app, &option);
        }
        CtrlReq::SetOptionToggle(option) => {
            // `set -g <bool-option>` with no value flips it (#535). The client
            // cannot compute the new value itself: only the server knows the
            // current one, so the toggle has to happen here.
            if crate::server::options::toggle_option(app, &option) {
                app.user_set_options.insert(option.clone());
            }
        }
        CtrlReq::SetOptionOnlyIfUnset(option, value, resp) => {
            // Only set if the option hasn't been explicitly set by user/config.
            // For @-prefixed user options, check if the key exists.
            // For built-in options, check the user_set_options tracker.
            let already_set = if option.starts_with('@') {
                app.global_session_user_options.contains_key(&option)
            } else {
                app.user_set_options.contains(&option)
            };
            if already_set {
                // `already set: <name>`, tmux's cmd-set-option.c refusal, sent
                // back so the CLI can exit 1 with it (#619 follow up).
                if let Some(r) = resp {
                    let _ = r.send(format!("ERROR: already set: {}", option));
                }
            } else {
                if apply_set_option(app, &option, &value, false).is_ok() {
                    app.user_set_options.insert(option.clone());
                    if let Some(r) = resp {
                        let _ = r.send(String::new());
                    }
                }
            }
        }
        CtrlReq::ShowOptionValue(resp, name) => {
            let val = get_option_value(app, &name);
            let _ = resp.send(val);
        }
        CtrlReq::ShowArrayOption(resp, name, values_only, global, mark_inherited) => {
            let _ = resp.send(crate::server::options::array_option_show_lines_scoped(app, &name, values_only, global, mark_inherited));
        }
        CtrlReq::ShowPaneColours { resp, option, scope, target, inherited, values_only } => {
            let _ = resp.send(crate::pane_colours::show(app, scope, &target, &option, inherited, values_only));
        }
        CtrlReq::ShowWindowOptionValue(resp, name, target) => {
            let val = crate::server::options::window_option_value_for_target(app, &name, &target);
            let _ = resp.send(val);
        }
        CtrlReq::UserOptionLookup(resp, name, target, table) => {
            let _ = resp.send(crate::server::options::lookup_user_option(app, &name, &target, table));
        }
        CtrlReq::SetWindowOption { target, option, value, unset, append, only_if_unset, quiet, resp } => {
            let reply = crate::server::options::apply_set_window_option(
                app, &target, &option, &value, unset, append, only_if_unset, quiet,
            );
            let _ = resp.send(reply);
        }
        CtrlReq::SetSessionOption { option, value, unset, append, only_if_unset, quiet, resp } => {
            let reply = crate::server::options::apply_set_session_option(
                app, &option, &value, unset, append, only_if_unset, quiet,
            );
            let _ = resp.send(reply);
        }
        CtrlReq::SetUserOption { scope, option, value, unset, append, only_if_unset, quiet, resp } => {
            let reply = crate::server::options::apply_set_user_option(
                app, scope, &option, &value, unset, append, only_if_unset, quiet,
            );
            let _ = resp.send(reply);
        }
        CtrlReq::UserOptionListing(resp, table, values_only) => {
            let _ = resp.send(crate::server::options::render_user_option_listing(app, table, values_only));
        }
        CtrlReq::SessionOptionQuery(resp, name, global) => {
            let _ = resp.send(crate::server::options::session_option_query(app, &name, global));
        }
        CtrlReq::ScopeSessionListing(resp, text, global, mark_inherited) => {
            let _ = resp.send(crate::server::options::scope_session_listing(app, &text, global, mark_inherited));
        }
        CtrlReq::ShowOptions(resp) => {
            // Minimal: just send empty to unblock the caller
            let _ = resp.send(String::new());
        }
        CtrlReq::ShowWindowOptions(resp) => {
            let _ = resp.send(render_window_options(app));
        }
        CtrlReq::ShowWindowOptionsFor(resp, target, listing) => {
            let index = crate::server::options::resolve_option_target_window(app, &target).ok();
            let _ = resp.send(crate::server::options::render_window_options_for(
                app, index, listing,
            ));
        }
        CtrlReq::BindKey(table_name, key, command, repeat, note) => {
            if let Some(kc) = parse_key_string(&key) {
                let kc = normalize_key_for_binding(kc);
                let sub_cmds = crate::config::bind_commands(&app.command_aliases, &command);
                let action = if sub_cmds.len() > 1 {
                    Some(Action::CommandChain(sub_cmds))
                } else {
                    sub_cmds.first().and_then(|c| parse_command_to_action(c))
                };
                if let Some(act) = action {
                    let table = app.key_tables.entry(table_name).or_default();
                    table.retain(|b| b.key != kc);
                    table.push(Bind { key: kc, action: act, repeat, note });
                }
            }
        }
        CtrlReq::SourceFile(path, done) => {
            // Same rule as the run_server arm: only the startup config is a
            // reload that starts from the defaults.
            if crate::config::is_startup_config(app, &path) {
                app.defaults_suppressed = false;
                app.key_tables.clear();
                crate::config::populate_default_bindings(app);
            }
            // The file's commands run on the startup job once the window
            // exists; the plugin hears of the file's warnings now.
            let errors = crate::config::source_during_startup(app, &path);
            if let Some(done) = done {
                let _ = done.send(crate::types::SourceOutcome { output: String::new(), errors });
            }
            // A runtime source-file can record warnings (e.g. an unreadable
            // path); flush them like the startup load does or they never
            // reach config-warnings.log and the attach-time summary.
            write_config_warnings_log(&app.config_warnings);
            // source-file may change pane-border-status (#288)
            resize_all_panes(app);
        }
        CtrlReq::UnbindAll => {
            // `unbind-key -a` with no table: the prefix table (tmux).
            crate::config::unbind_all_in_table(app, "prefix");
            app.defaults_suppressed = true;
        }
        CtrlReq::UnbindAllInTable(table) => {
            crate::config::unbind_all_in_table(app, &table);
        }
        CtrlReq::UnbindKey(key, table, resp) => {
            let result = helpers::unbind_key_request(app, &key, table);
            if let Some(resp) = resp {
                let _ = resp.send(result);
            }
        }
        // Ignore other request types during plugin drain
        _ => {}
    }
}

/// Append a server's report to a fixed name file in the data directory, headed
/// by which server wrote it.
///
/// `crash.log` and `server-startup.log` are one name for every server sharing
/// the data directory, and both used `std::fs::write`, which truncates: two
/// servers panicking or failing to start left one report between them, and
/// nothing said whose it was. Appending with a header is the same answer #684
/// took for `input_debug.log` (`720cbe4`), and for the same reason: a name per
/// server would put one file per session in the directory with nothing to ever
/// delete them, since a crash report is wanted precisely when the `.port` that
/// drives every sweep is already gone.
fn append_data_dir_report(filename: &str, base: &str, body: &str) {
    let Some(dir) = crate::paths::psmux_dir_opt() else { return };
    let _ = std::fs::create_dir_all(&dir);
    let path = format!("{}\\{}", dir, filename);
    append_report_at(&path, base, body, DATA_DIR_REPORT_CAP_BYTES);
}

/// What starts every report in an appended data directory log. The reader
/// keys on it, so the two must not drift apart.
const REPORT_HEADER: &str = "\n=== session ";

/// Size at which an appended report log is rotated to `<name>.1`.
///
/// These files are always on, unlike the opt in debug logs whose per process
/// line cap keeps them small (#684, `input_debug.log`), so a machine that keeps
/// failing to start a server would otherwise grow them for ever. A startup
/// report is about 1.2 KB and a crash report with its backtrace a few tens of
/// KB, so 512 KB holds hundreds of the first and dozens of the second, and with
/// the one rotated copy the pair never exceeds about 1 MB.
const DATA_DIR_REPORT_CAP_BYTES: u64 = 512 * 1024;

/// Path injectable core of [`append_data_dir_report`].
///
/// The whole report, header and body, goes out in ONE append write. Two
/// writes (header, then body) let two servers failing at the same moment
/// interleave as header A, header B, body A, body B, and the reader, which
/// trusts the header above a body, would then hand A's error to B's client.
pub(crate) fn append_report_at(path: &str, base: &str, body: &str, cap: u64) {
    use std::io::Write as _;
    if std::fs::metadata(path).map(|m| m.len() >= cap).unwrap_or(false) {
        // Replaces any older `.1`. Two servers rotating at the same instant can
        // at worst rotate twice and lose the older copy, never this report.
        let _ = std::fs::rename(path, format!("{}.1", path));
    }
    let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) else {
        return;
    };
    let when = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let report = format!(
        "{}{} pid {} at epoch {} ===\n{}\n",
        REPORT_HEADER,
        base,
        std::process::id(),
        when,
        body
    );
    let _ = f.write_all(report.as_bytes());
    let _ = f.flush();
}

/// Persist a server-startup failure to `~/.psmux/server-startup.log`.
///
/// The detached server has no visible stderr — when the initial pane spawn
/// fails (e.g. the `CreateProcessW err 87` from psmux issue #167) the user
/// sees only "psmux flashed black and returned to prompt".  This file lets
/// the user (or our docs) point them at concrete evidence:
///
///   - the actual error message (locale-specific GetLastError text),
///   - the build/version of psmux that produced it,
///   - the size of the inherited environment block (a likely culprit on
///     Microsoft-account profiles where OneDrive + WindowsApps inflate
///     the env to near the 32 KB Windows limit),
///   - the path psmux tried to spawn.
///
/// Best-effort: any error writing the log is swallowed (we are already
/// reporting the original failure up the call chain).
///
/// Windows-only: the log exists to explain detached-server spawn failures
/// (ConPTY `CreateProcessW` errors); the diagnostic it collects
/// (`encode_wide` environment sizes) is meaningless elsewhere.
#[cfg(windows)]
pub(crate) fn write_startup_error_log(err: &dyn std::fmt::Display, base: &str) {
    use std::os::windows::ffi::OsStrExt;
    let mut env_count = 0usize;
    let mut env_chars = 0usize;
    let mut env_largest = ("".to_string(), 0usize);
    for (k, v) in std::env::vars_os() {
        env_count += 1;
        let kl = k.encode_wide().count();
        let vl = v.encode_wide().count();
        env_chars += kl + 1 + vl + 1;
        let total = kl + vl + 1;
        if total > env_largest.1 {
            env_largest = (k.to_string_lossy().into_owned(), total);
        }
    }

    let cwd = std::env::current_dir().ok();
    let userprofile = std::env::var("USERPROFILE").ok();
    let onedrive_present = std::env::var("OneDrive").is_ok();
    let comspec = std::env::var("ComSpec").ok();

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let body = format!(
        "psmux server startup error\n\
         ==========================\n\
         psmux version : {version}\n\
         git commit    : {commit}\n\
         when (epoch s): {now}\n\
         os.family     : windows\n\
         \n\
         error:\n\
           {err}\n\
         \n\
         spawn context:\n\
           CWD                 : {cwd:?}\n\
           USERPROFILE         : {up:?}\n\
           ComSpec             : {cs:?}\n\
           OneDrive present    : {od}\n\
           env vars (count)    : {ec}\n\
           env block size (wch): {eb} (Windows hard limit: 32767)\n\
           largest env entry   : {key} ({sz} chars)\n\
         \n\
         workarounds to try (in order):\n\
           1. PSMUX_NO_PASSTHROUGH=1   (skip ConPTY passthrough mode)\n\
           2. PSMUX_BARE_ENV=1         (spawn with minimal env block)\n\
           3. switch to a local Windows account (Microsoft account\n\
              profiles often inherit a bloated environment)\n\
           4. open an issue at https://github.com/psmux/psmux/issues/167\n\
              and attach this file\n",
        version = env!("CARGO_PKG_VERSION"),
        commit = format!(
            "{}{} ({})",
            env!("PSMUX_GIT_HASH"),
            if env!("PSMUX_GIT_DIRTY") == "true" { "-dirty" } else { "" },
            env!("PSMUX_GIT_DATE"),
        ),
        now = now,
        err = err,
        cwd = cwd,
        up = userprofile,
        cs = comspec,
        od = onedrive_present,
        ec = env_count,
        eb = env_chars,
        key = env_largest.0,
        sz = env_largest.1,
    );
    append_data_dir_report("server-startup.log", base, &body);
}

/// Absolute path to `~/.psmux/server-startup.log`, or None if no home dir.
pub(crate) fn startup_error_log_path() -> Option<String> {
    Some(format!("{}\\server-startup.log", crate::paths::psmux_dir_opt()?))
}

/// Read the real failure reason out of a *fresh* `server-startup.log`.
///
/// Issue #370: when the initial pane spawn fails (e.g. a `default-shell`
/// pointing at a non-existent path), the detached server records the concrete
/// error here and exits, but the client the user is actually looking at only
/// printed a generic "failed to create session". This lets the client echo the
/// real cause to the terminal instead of leaving it buried in a log file.
///
/// `since_epoch` is the wall-clock second the current startup attempt began;
/// logs whose `when (epoch s)` predate it are stale (from an earlier run or an
/// adopted warm server) and are ignored. Returns `(error_text, log_path)`.
///
/// `base` is the port file base (`ns__name` under `-L`) of the server this
/// client started, the same string that server writes into its report header.
/// Only that server's report is surfaced: the file is shared by every server in
/// the data directory, and with two failing at nearly the same moment the LAST
/// report is as likely to be the other one's (measured: 20 of 40 clients
/// printed the other server's error when only the last report was read).
pub(crate) fn read_fresh_startup_error(since_epoch: u64, base: &str) -> Option<(String, String)> {
    let path = startup_error_log_path()?;
    read_fresh_startup_error_for_at(&path, since_epoch, Some(base))
}

/// Path-injectable core of [`read_fresh_startup_error`] — kept separate so unit
/// tests can exercise the freshness/parsing logic against a temp file without
/// mutating the process-global USERPROFILE/HOME env (which would race the
/// issue-167 log tests sharing this binary). Reads the last report, whoever
/// wrote it.
fn read_fresh_startup_error_at(path: &str, since_epoch: u64) -> Option<(String, String)> {
    read_fresh_startup_error_for_at(path, since_epoch, None)
}

/// The reader, with the server it is asking about as a parameter.
///
/// `Some(base)`: the last report whose header names `base`; a file that has
/// headed reports but none for `base` yields nothing, because every report in
/// it belongs to some other server. `None`: the last report of any server.
/// A file with no header at all is one an older psmux wrote by truncating, and
/// is read whole either way.
pub(crate) fn read_fresh_startup_error_for_at(
    path: &str,
    since_epoch: u64,
    base: Option<&str>,
) -> Option<(String, String)> {
    let whole = std::fs::read_to_string(path).ok()?;
    let content = if !whole.contains(REPORT_HEADER) {
        whole.as_str()
    } else {
        let at = match base {
            Some(b) => whole.rfind(&format!("{}{} pid ", REPORT_HEADER, b))?,
            None => whole.rfind(REPORT_HEADER)?,
        };
        // Up to the next report's header, so its body cannot be read as ours.
        let rest = &whole[at..];
        match rest[REPORT_HEADER.len()..].find(REPORT_HEADER) {
            Some(end) => &rest[..REPORT_HEADER.len() + end],
            None => rest,
        }
    };

    // Freshness gate: only surface a log written during this attempt.
    let when = content
        .lines()
        .find_map(|l| l.trim().strip_prefix("when (epoch s):"))
        .and_then(|v| v.trim().parse::<u64>().ok())?;
    // Allow 2s of slack so clock granularity / pre-spawn timing never hides a
    // genuinely-current failure.
    if when + 2 < since_epoch {
        return None;
    }

    // Extract the indented error block: the lines after the "error:" marker up
    // to the next blank line.
    let mut lines = content.lines();
    let mut err_lines: Vec<String> = Vec::new();
    while let Some(l) = lines.next() {
        if l.trim() == "error:" {
            for body_line in lines.by_ref() {
                if body_line.trim().is_empty() {
                    break;
                }
                err_lines.push(body_line.trim().to_string());
            }
            break;
        }
    }
    if err_lines.is_empty() {
        return None;
    }
    Some((err_lines.join(" "), path.to_string()))
}

/// Make the window at `internal_idx` the active one, the way tmux's
/// `session_select` does: remember the last window, clear the new window's
/// activity, bell and silence alerts (`server-client.c`
/// `s->curw->flags &= ~WINLINK_ALERTFLAGS`) and resize its panes.
///
/// Returns true when the active window actually moved. Three request arms and
/// `SelectPaneTarget` shared one copy of this body; they now share one
/// function, so a change to what "focusing a window" means cannot land in
/// three places out of four.
pub(crate) fn focus_window_at(app: &mut AppState, internal_idx: usize) -> bool {
    if internal_idx >= app.windows.len() || internal_idx == app.active_idx {
        return false;
    }
    crate::copy_mode::switch_with_copy_save(app, |app| {
        app.last_window_idx = app.active_idx;
        app.active_idx = internal_idx;
    });
    if let Some(win) = app.windows.get_mut(internal_idx) {
        win.activity_flag = false;
        win.bell_flag = false;
        win.silence_flag = false;
    }
    crate::tree::resize_all_panes(app);
    true
}

/// One `new-window`, tmux cmd-new-window.c then spawn.c spawn_window, shared
/// by the plain and the `-P` request so both place the window the same way.
///
/// Returns the Vec position of the window `-P` describes (None when `-S`
/// selected an existing window, which tmux does not print), or tmux's error.
/// Before this, the server ignored `-t`, `-a`, `-b`, `-k` and `-S` and always
/// appended at the highest index plus one.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_new_window(
    app: &mut AppState,
    pty_system: &dyn portable_pty::PtySystem,
    cmd: Option<&str>,
    name: Option<&str>,
    detached: bool,
    start_dir: Option<&str>,
    title: Option<String>,
    empty: bool,
    env_sets: &[(String, String)],
    placement: &crate::types::NewWindowPlacement,
    notify_events: &mut Vec<&'static str>,
) -> Result<Option<usize>, String> {
    let name = name.map(crate::util::clean_name);
    let plan = app.plan_new_window(placement, name.as_deref(), detached)?;
    let (index, kill_pos) = match plan {
        crate::types::NewWindowPlan::SelectExisting(sel) => {
            if let Some(p) = sel { focus_window_at(app, p); }
            return Ok(None);
        }
        crate::types::NewWindowPlan::Create { index, kill_pos } => (index, kill_pos),
    };
    let prev_active_id = app.windows.get(app.active_idx).map(|w| w.id);
    let prev_last_id = app.windows.get(app.last_window_idx).map(|w| w.id);
    // -k on an index in use: the occupant goes first (spawn.c), and when it
    // was the current window the new one takes its place as current even
    // with -d (spawn.c clears SPAWN_DETACHED when s->curw is removed).
    let mut replaced_current = false;
    if let Some(kp) = kill_pos {
        replaced_current = kp == app.active_idx;
        let mut win = app.windows.remove(kp);
        crate::tree::kill_all_children(&mut win.root);
        app.on_window_removed(kp);
        notify_events.push("window-unlinked");
    }
    let resolve = |app: &AppState, id: Option<usize>| id.and_then(|id| app.windows.iter().position(|w| w.id == id));
    if let Some(p) = resolve(app, prev_active_id) { app.active_idx = p; }
    if let Some(p) = resolve(app, prev_last_id) { app.last_window_idx = p; }
    if let Err(e) = create_window_with_env(pty_system, app, cmd, start_dir, empty, env_sets) {
        return Err(format!("create window failed: {}", e));
    }
    let new_pos = app.windows.len() - 1;
    let new_id = app.windows[new_pos].id;
    if let Some(n) = name {
        app.windows[new_pos].name = n;
        app.windows[new_pos].manual_rename = true;
    }
    // -T: set the new pane's title at creation (tmux new-window -T).
    if let Some(t) = title {
        let win = &mut app.windows[new_pos];
        if let Some(p) = crate::tree::active_pane_mut(&mut win.root, &win.active_path) {
            p.title_locked = !t.is_empty();
            p.title = t;
        }
    }
    // The window was appended at the highest index plus one; give it the
    // index the target asked for (free by now: in use was refused or killed).
    if let Some(i) = index {
        app.move_window_to_index(new_pos, i)?;
    }
    let new_pos = app.windows.iter().position(|w| w.id == new_id).unwrap_or(new_pos);
    if detached && !replaced_current {
        if let Some(p) = resolve(app, prev_active_id) { app.active_idx = p; }
    } else {
        app.active_idx = new_pos;
        if !replaced_current {
            if let Some(p) = resolve(app, prev_active_id) { app.last_window_idx = p; }
        }
    }
    Ok(Some(new_pos))
}

/// The pane path a `select-pane -l` / `last-pane` would switch to, or None
/// when tmux would answer `no last pane`.
///
/// tmux's cmd-select-pane.c:165-177, verbatim in shape:
///
/// ```c
/// lastwp = TAILQ_FIRST(&w->last_panes);
/// if (lastwp == NULL && window_count_panes(w, 1) == 2) {
///     lastwp = TAILQ_PREV(w->active, window_panes, entry);
///     if (lastwp == NULL) lastwp = TAILQ_NEXT(w->active, entry);
/// }
/// if (lastwp == NULL) { cmdq_error(item, "no last pane"); return (CMD_RETURN_ERROR); }
/// ```
///
/// So: the remembered pane, else the sibling of a two pane window that was
/// never switched inside, else nothing at all. psmux had the first rule, an
/// index-flipping guess in place of the second, and no diagnostic for the
/// third (issue #693 item 5).
pub(crate) fn last_pane_path(app: &AppState) -> Option<Vec<usize>> {
    let win = app.windows.get(app.active_idx)?;
    if !app.last_pane_path.is_empty()
        && app.last_pane_path != win.active_path
        && path_exists(&win.root, &app.last_pane_path)
    {
        return Some(app.last_pane_path.clone());
    }
    let paths = crate::tree::pane_paths(&win.root);
    if paths.len() == 2 {
        return paths.into_iter().find(|p| *p != win.active_path);
    }
    None
}

/// `select-pane -d` (`off` true) / `select-pane -e` (`off` false): set or clear
/// [`crate::types::Pane::input_off`], tmux's `PANE_INPUTOFF`.
///
/// The pane is the one `target` names, resolved the way every other `-t` is
/// (`temp_target::resolve_temp_target`), or the active pane without one; a
/// target naming only a window means that window's active pane, its focused
/// floating pane when it has one (tmux makes that `w->active`).  With `last`
/// it is that window's last pane instead, tmux's `select-pane -l -d/-e`, and
/// `no last pane` when there is none (cmd-select-pane.c:165-177).
///
/// Nothing else changes: not the active window or pane, not zoom, not
/// `last_pane_path`, not the MRU.  That is why this resolves the pane itself
/// rather than running under a temporary focus: the temporary focus moves the
/// TARGET window's active pane, and only the real active window's is restored.
///
/// A `%N` naming a floating pane is found here first: `list-panes` shows a
/// floating pane's id like any other, but `resolve_temp_target` searches only
/// the tiled tree, so it would refuse the pane.  The client routes skip their
/// own validation of a `%N` for this command for the same reason.
pub(crate) fn set_pane_input_off(
    app: &mut AppState,
    target: Option<&crate::types::TempTarget>,
    off: bool,
    last: bool,
) -> Result<(), String> {
    // A pane id is unique across the session, so any window part is moot.
    if let Some(pid) = target.filter(|t| t.pane_is_id && !last).and_then(|t| t.pane) {
        if let Some(fp) = app.windows.iter_mut()
            .flat_map(|w| w.floating.iter_mut())
            .find(|fp| fp.id == pid)
        {
            fp.pane.input_off = off;
            return Ok(());
        }
    }
    let resolved = match target {
        Some(t) => temp_target::resolve_temp_target(app, t)?,
        None => crate::types::TempTarget::default(),
    };
    let win_idx = match (resolved.win, resolved.pane) {
        (Some(wid), _) => app.windows.iter().position(|w| w.id == wid),
        (None, Some(pid)) => tree::find_pane_by_id_global(app, pid).map(|(wi, _)| wi),
        (None, None) => Some(app.active_idx),
    }
    .filter(|&i| i < app.windows.len())
    .ok_or_else(|| "can't find window".to_string())?;

    let pane = if last {
        // `last_pane_path` answers for the active window, which is the only
        // one psmux remembers a last pane for; any other window has just
        // tmux's two-pane fallback.
        let path = if win_idx == app.active_idx {
            last_pane_path(app)
        } else {
            let win = &app.windows[win_idx];
            let paths = crate::tree::pane_paths(&win.root);
            if paths.len() == 2 { paths.into_iter().find(|p| *p != win.active_path) } else { None }
        }
        .ok_or_else(|| "no last pane".to_string())?;
        active_pane_mut(&mut app.windows[win_idx].root, &path)
    } else if let Some(pid) = resolved.pane {
        tree::find_pane_mut_by_id_global(app, pid)
    } else {
        let win = &mut app.windows[win_idx];
        match win.floating_focus.filter(|fi| *fi < win.floating.len()) {
            Some(fi) => Some(&mut win.floating[fi].pane),
            None => active_pane_mut(&mut win.root, &win.active_path),
        }
    };
    match pane {
        Some(p) => {
            p.input_off = off;
            Ok(())
        }
        None => Err("can't find pane".to_string()),
    }
}

/// `respawn-pane` on the active window's floating pane `fi`: tmux's rules
/// (refused while the process lives unless -k), a new process in the same
/// pane id, size and place.
pub(crate) fn respawn_floating_pane(
    app: &mut AppState,
    fi: usize,
    workdir: Option<&str>,
    kill: bool,
    command: Option<&str>,
    empty: bool,
) -> io::Result<()> {
    let idx = app.active_idx;
    let tiled = crate::tree::pane_paths(&app.windows[idx].root).len();
    let (inner_h, inner_w, id, dead) = {
        let fp = &app.windows[idx].floating[fi];
        (fp.h.saturating_sub(2).max(1), fp.w.saturating_sub(2).max(1), fp.id, fp.pane.dead)
    };
    if !dead && !kill {
        return Err(io::Error::new(io::ErrorKind::Other, format!(
            "pane {}:{}.{} still active",
            app.session_name, app.win_display_index(idx), tiled + fi
        )));
    }
    let removals = app.env_scopes.child_removals(&app.environment);
    let new_pane = if empty {
        crate::popup::create_empty_pane(inner_h, inner_w, id)
    } else {
        crate::popup::create_popup_pane(
            command.unwrap_or(""),
            workdir,
            inner_h,
            inner_w,
            id,
            &app.session_name,
            &app.environment,
            &removals,
            app.host_colors.as_ref(),
            &crate::format::expand_format(&app.default_shell, &app),
        )
    };
    let Some(new_pane) = new_pane else {
        return Err(io::Error::new(io::ErrorKind::Other, "could not start the new process"));
    };
    let fp = &mut app.windows[idx].floating[fi];
    let mut old = std::mem::replace(&mut fp.pane, new_pane);
    if !fp.title.is_empty() {
        fp.pane.title = fp.title.clone();
        fp.pane.title_locked = true;
    }
    let _ = old.child.kill();
    Ok(())
}

/// Record the pane focus notifications a change of active pane owes.
///
/// tmux moves the active pane through `window_set_active_pane`, which calls
/// `window_pane_update_focus` on the old pane and then on the new one
/// (window.c:735-739); those fire `pane-focus-out` and `pane-focus-in`
/// (window.c:700, window.c:706). Both are gated on the `focus-events` option,
/// the same gate psmux already puts on the escape sequences it forwards for a
/// client's terminal focus, so a session with `focus-events off` stays silent.
///
/// Before issue #691 these two hooks only ever fired for the CLIENT's terminal
/// gaining or losing focus, so moving between panes, which is what their names
/// describe, fired nothing at all.
pub(crate) fn note_pane_focus_change(app: &AppState, events: &mut Vec<&'static str>) {
    if !app.focus_events {
        return;
    }
    events.push("pane-focus-out");
    events.push("pane-focus-in");
}

/// The (window id, pane id) the session is focused on, which is what tmux
/// compares when it decides whether a `select-pane` changed anything
/// (cmd-select-pane.c:269, `if (wp == w->active) return`).
/// Whether a request waits behind a paste that is still reading a busy
/// clipboard.  Everything a client or a command asks for does, so nothing
/// overtakes the paste; only frame requests and the loop's own wake go on.
pub(crate) fn holds_behind_paste(req: &CtrlReq) -> bool {
    !matches!(req,
        CtrlReq::DumpState(..)
        | CtrlReq::DumpLayout(_)
        | CtrlReq::WindowDump(..)
        | CtrlReq::PtyWake)
}

pub(crate) fn active_pane_identity(app: &AppState) -> (usize, usize) {
    match app.windows.get(app.active_idx) {
        Some(win) => (
            win.id,
            crate::tree::get_active_pane_id(&win.root, &win.active_path).unwrap_or(usize::MAX),
        ),
        None => (usize::MAX, usize::MAX),
    }
}

/// Absolute path to `~/.psmux/config-warnings.log`, or None if no home dir.
pub(crate) fn config_warnings_log_path() -> Option<String> {
    Some(format!("{}\\config-warnings.log", crate::paths::psmux_dir_opt()?))
}

/// Persist non-fatal config parse warnings so the attaching client can echo
/// them to the user's terminal (issue #370 follow-up). The detached server has
/// no visible stderr, so an unknown option / malformed value / unknown command
/// would otherwise be silently dropped. A leading `when (epoch s)` line lets
/// the client ignore a stale file from an earlier run. Writing an empty list
/// removes any prior log so resolved configs don't keep re-reporting.
pub(crate) fn write_config_warnings_log(warnings: &[String]) {
    let Some(path) = config_warnings_log_path() else { return };
    if warnings.is_empty() {
        let _ = std::fs::remove_file(&path);
        return;
    }
    if let Some(parent) = std::path::Path::new(&path).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut body = format!("when (epoch s): {}\n", now);
    for w in warnings {
        body.push_str(w);
        body.push('\n');
    }
    let _ = std::fs::write(&path, body);
}

/// First line of the reply to the internal `__config-warnings` request (#706).
const CONFIG_WARNINGS_REPLY_HEADER: &str = "psmux-config-warnings";

/// Frame the warnings this server recorded for the client that started it: a
/// header carrying the count, then one warning per line.
///
/// `config-warnings.log` is one file for every server sharing the data
/// directory, so another server that loads or sources a config at the same
/// moment overwrites it, and a client reading it back can print that server's
/// warnings or lose its own. This reply comes from the server the client
/// started, over that server's own port, so it can only carry that server's
/// warnings. The log is still written, as the record a user can look at.
pub(crate) fn config_warnings_reply(warnings: &[String]) -> String {
    let mut out = format!("{} {}\n", CONFIG_WARNINGS_REPLY_HEADER, warnings.len());
    for w in warnings {
        // One warning per line: a newline inside one would split it and throw
        // the count off.
        out.push_str(&w.replace(['\r', '\n'], " "));
        out.push('\n');
    }
    out
}

/// Parse `config_warnings_reply`. None when the reply is not one, which is
/// what a server built before the request existed sends (it ignores the
/// unknown command and closes the connection), so the caller can read the log
/// the way it used to.
pub(crate) fn parse_config_warnings_reply(reply: &str) -> Option<Vec<String>> {
    let mut lines = reply.lines();
    let n: usize = lines
        .next()?
        .trim()
        .strip_prefix(CONFIG_WARNINGS_REPLY_HEADER)?
        .trim()
        .parse()
        .ok()?;
    let warnings: Vec<String> = lines.take(n).map(|l| l.to_string()).collect();
    if warnings.len() != n {
        return None;
    }
    Some(warnings)
}

/// Read fresh config warnings written during the current startup attempt.
/// `since_epoch` is when the attempt began; a log older than that (minus 2s of
/// clock slack) is stale and ignored. Returns the warning lines.
pub(crate) fn read_fresh_config_warnings(since_epoch: u64) -> Vec<String> {
    let Some(path) = config_warnings_log_path() else { return Vec::new() };
    let Ok(content) = std::fs::read_to_string(&path) else { return Vec::new() };
    let mut lines = content.lines();
    let when = lines
        .next()
        .and_then(|l| l.trim().strip_prefix("when (epoch s):").map(|v| v.trim().to_string()))
        .and_then(|v| v.parse::<u64>().ok());
    match when {
        Some(w) if w + 2 >= since_epoch => lines.map(|l| l.to_string()).filter(|l| !l.is_empty()).collect(),
        _ => Vec::new(),
    }
}

/// Move the single-server-per-name guard (issue #2) onto `new_base` after this
/// server's session was renamed or a warm server was claimed (issue #505).
///
/// The guard is a named mutex keyed on the session's port-file base, and that
/// base changes with the session name. Leaving it on the startup name breaks
/// both directions:
///
/// * the OLD name stays locked for the process's whole life, so a later server
///   spawned under it exits as a "duplicate" and never writes a `.port` file —
///   the caller reports `failed to create session '<old name>'`. The default
///   session name is `0`, which is exactly what a bare `new-session` auto-picks,
///   so renaming the first session broke plain `new-session` outright.
/// * the NEW name is left unguarded, silently disabling duplicate-server
///   protection for every renamed (and every warm-claimed) session.
///
/// Release before acquiring so renaming a session onto a name it already holds
/// cannot block on itself. A refused acquire is not fatal: the rename has
/// already happened, so we simply run unguarded rather than abandon the session.
/// Warm servers are guarded too: a namespace holds exactly one `__warm__`
/// server, and releasing that name here is precisely what lets the replacement
/// warm spawned after a claim acquire it (issue #459).
/// Remove the window at Vec position `pos`, killing its children. The last
/// window's children are killed in place (the empty-session reaper then ends
/// the server), matching the historical kill-window behavior. `active_idx`
/// shifts down when a window before it is removed so focus stays on the same
/// window; it only moves when the active window itself was the target.
fn kill_window_at(app: &mut AppState, pos: usize) {
    if pos >= app.windows.len() { return; }
    if app.windows.len() > 1 {
        crate::copy_mode::remove_keeping_modes(app, |app| {
            let mut win = app.windows.remove(pos);
            kill_all_children(&mut win.root);
            app.on_window_removed(pos);
            if app.active_idx > pos { app.active_idx -= 1; }
            if app.active_idx >= app.windows.len() { app.active_idx = app.windows.len() - 1; }
        });
    } else {
        // Last window: kill all children; reaper will detect empty session and exit
        kill_all_children(&mut app.windows[0].root);
    }
}

/// Apply one move-window request. The move itself lives on `AppState` so the
/// CLI, the command prompt and this path cannot drift; the only extra the
/// server can do is `-k`, which kills the window occupying the destination
/// index (PTY teardown is server-only).
fn move_window_request(
    app: &mut AppState,
    src: Option<&str>,
    dst: Option<&str>,
    detach: bool,
    kill: bool,
    renumber: bool,
    after: bool,
    before: bool,
) -> Result<(), String> {
    // A window in another session lives in another server: refuse it rather
    // than move this session's window of the same number.
    for spec in [src, dst].into_iter().flatten() {
        if let Some(s) = crate::commands::foreign_session_in_spec(app, spec) {
            return Err(crate::commands::cross_session_refusal("move-window", &s));
        }
    }
    // -a/-b make room by shuffling, so they never collide and never need -k.
    if kill && !renumber && !after && !before {
        if let Some(occupant) = app.move_window_kill_target(src, dst) {
            kill_window_at(app, occupant);
        }
    }
    app.move_window(src, dst, detach, renumber, after, before)
}

/// Give up this server's claim on its session name the moment it stops
/// advertising it. Every teardown deletes the `.port` first, so `has-session`
/// already says the session is gone, but the process then spends up to seconds
/// killing pane shells and spares before it exits, and the named mutex used to
/// be held for all of that. A `new-session` of the same name in that window
/// (a hook running `kill-session -t D` and the next command making D again)
/// started a server that found the mutex owned, took itself for a duplicate and
/// exited, so the client said "failed to create session". tmux frees the name
/// as soon as the session is destroyed; so does this.
fn release_session_name(guard: &mut Option<crate::platform::SessionMutex>) {
    *guard = None; // drop releases and closes the mutex
}

/// The end of a session with `destroy-unattached on` after a detach arm
/// removed its last client (tmux server_check_unattached): stop advertising
/// it, let the DETACH the clients were just told reach the wire, kill the
/// panes and exit.
fn destroy_unattached_exit(app: &mut AppState, session_guard: &mut Option<crate::platform::SessionMutex>) -> ! {
    if !app.forwarded_panes.is_empty() { crate::cross_session_server::become_forward_host(app, session_guard.take()); }
    let regpath = crate::paths::port_file(&app.port_file_base());
    let keypath = crate::paths::key_file(&app.port_file_base());
    let _ = std::fs::remove_file(&regpath);
    let _ = std::fs::remove_file(&keypath);
    crate::session::remove_session_id_file(&app.port_file_base());
    release_session_name(session_guard);
    crate::types::wait_client_writers_gone(crate::types::DETACH_FLUSH_BUDGET);
    crate::types::shutdown_persistent_streams();
    tree::kill_all_children_batch(&mut app.windows);
    app.warm_pane.kill_all();
    // ...and the spares whose spawn is still in flight, which the pool
    // cannot see because they have not reached AppState yet (#686).
    crate::warm_pane_sync::reap_inflight_spares();
    std::thread::sleep(std::time::Duration::from_millis(10));
    app.pipe_panes.clear();
    // Let one-shot replies already answered finish their close first.
    crate::server::connection::wait_one_shot_replies(crate::server::connection::ONE_SHOT_EXIT_BUDGET);
    std::process::exit(0);
}

/// The client a detach `-t` names: by name the way tmux's cmd_find_client
/// matches it (#724), or `/dev/pts/N` for a client still listed under its
/// connection id N.
pub(crate) fn resolve_detach_target(app: &AppState, tty: &str) -> Option<u64> {
    crate::format::find_client_by_name(app, tty).or_else(|| {
        tty.strip_prefix("/dev/pts/")
            .and_then(|n| n.parse::<u64>().ok())
            .filter(|cid| app.client_registry.contains_key(cid))
    })
}

/// The clients `detach-client -a` detaches: every client but the sender
/// `except_cid` and the client `-t` names (cmd-detach-client.c: `loop != tc`).
pub(crate) fn detach_others_targets(app: &AppState, except_cid: u64, except_tty: Option<&str>) -> Vec<(u64, String)> {
    let keep = except_tty.and_then(|t| resolve_detach_target(app, t));
    let mut v: Vec<(u64, String)> = app.client_registry.iter()
        .filter(|(cid, _)| **cid != except_cid && Some(**cid) != keep)
        .map(|(cid, ci)| (*cid, ci.tty_name.clone()))
        .collect();
    v.sort();
    v
}

fn rekey_session_guard(guard: &mut Option<crate::platform::SessionMutex>, new_base: &str) {
    *guard = None; // drop releases + closes the old name's mutex
    *guard = crate::platform::acquire_session_mutex(new_base);
    if guard.is_none() {
        warm_debug(&format!("session guard: '{}' already owned by a live server — running unguarded", new_base));
    }
}

/// Everything the "NC" decision is allowed to look at. See [`nc_allowed`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct NcInputs {
    /// Persistent connection: it already holds the previous frame. A one-shot
    /// connection has nothing to compare against and always needs full state.
    pub allow_nc: bool,
    /// Pane content changed (pty output, key echo, mouse, copy mode).
    pub state_dirty: bool,
    /// Metadata changed (active window, window names, layout, options).
    pub meta_dirty: bool,
    /// A bell is waiting to be forwarded; it rides on a real frame.
    pub bell_forward: bool,
    /// The active pane is inside a squelch window, so its content is moving.
    pub has_squelch: bool,
    /// The server has a cached frame to say "same as that one" about.
    pub have_cached_frame: bool,
    /// The cached frame's data version still describes the live state.
    pub version_matches: bool,
    /// This client has been sent at least one full frame, so "NC" is meaningful
    /// to it.
    pub seen_full_frame: bool,
}

/// Whether a `dump-state` may be answered with the two byte "NC" marker
/// instead of a full frame.
///
/// "NC" is a claim about the world: nothing has changed since the frame you
/// already have. Every input below is one way that claim can be false.
///
/// `meta_dirty` used to be missing from this list (#658), and it is the half
/// that covers a WINDOW SWITCH. `FocusWindowCmd`, `NextWindow` and
/// `PrevWindow` set only `meta_dirty`, never `state_dirty`, and
/// `version_matches` cannot stand in for it: `combined_data_version` sums the
/// data counters of the panes in the ACTIVE window, so two windows whose panes
/// are equally idle produce the same number. The server therefore answered "NC"
/// to the very dump-state that was meant to carry the new window. Measured on
/// e70323c with one persistent connection sending `select-window` and
/// `dump-state` back to back so both landed in one request batch: 5 switches,
/// 5 "NC" replies, 5 times out of 5.
///
/// It was invisible on screen because the bottom of loop push repaired it
/// milliseconds later - `meta_dirty` survives the `continue` that follows an
/// "NC" - but a reply that says nothing changed when something did is a lie the
/// client cannot check, and the client's only other way of finding out is the
/// once a second floor in `client::should_request_dump`.
pub(crate) fn nc_allowed(i: NcInputs) -> bool {
    i.allow_nc
        && !i.state_dirty
        && !i.meta_dirty
        && !i.bell_forward
        && !i.has_squelch
        && i.have_cached_frame
        && i.version_matches
        && i.seen_full_frame
}

/// Apply a `new-session -n NAME` window name to the session's initial window.
///
/// Setting `manual_rename = true` alongside the name is the whole point
/// (issue #266): it is what implicitly turns `automatic-rename` off for that
/// window, so the rename walk never renames it after its shell. tmux does both
/// in cmd-new-session.c, before the session is linked and visible.
///
/// Both paths that can produce a session call this: the cold spawn, where it
/// runs before the server loop starts, and the warm claim, where it runs inside
/// the claim before its OK (#674). They used to differ: the claim wire carried
/// no name at all and the CLI followed the claim with a separate
/// `rename-window` whose result it discarded, so a claimed session was briefly
/// visible under the standby's pool name, and when that second request did not
/// land the window kept the pool name with `manual_rename` false and the next
/// rename walk named it after the shell. One function, called on both paths, is
/// what keeps them from drifting apart again.
///
/// Returns whether a name was applied, so a caller that has to decide something
/// else (the claim logs it) does not re-derive it.
pub(crate) fn apply_initial_window_name(app: &mut AppState, window_name: Option<&str>) -> bool {
    match window_name {
        Some(raw) => {
            let n = crate::util::clean_name(raw);
            match app.windows.last_mut() {
                Some(w) => {
                    w.name = n;
                    w.manual_rename = true;
                    true
                }
                None => false,
            }
        }
        None => false,
    }
}

/// Copy-mode commands that take the `send-keys -N` repeat count, the ones
/// whose tmux implementation loops over `wme->prefix` (window-copy.c). Every
/// other command runs once whatever the count, as in tmux.
fn send_keys_x_takes_count(name: &str) -> bool {
    matches!(name,
        "cursor-up" | "cursor-down" | "cursor-left" | "cursor-right"
        | "halfpage-up" | "halfpage-down" | "page-up" | "page-down"
        | "scroll-up" | "scroll-down"
        | "next-word" | "next-word-end" | "previous-word"
        | "next-space" | "next-space-end" | "previous-space"
        | "next-paragraph" | "previous-paragraph" | "next-matching-bracket"
        | "jump-again" | "jump-reverse"
        | "search-again" | "search-reverse"
        | "other-end")
}

/// `send-keys -X [-N count] <command>`, tmux cmd-send-keys.c: refused with
/// "not in a mode" unless the pane is in copy mode (tmux never enters a mode
/// for -X), then the command runs, repeated `count` times when it is one
/// that takes a repeat count. A command that leaves copy mode ends the
/// repeat.
pub(crate) fn run_send_keys_x(app: &mut AppState, cmd: &str, count: usize) -> Result<(), String> {
    if !app.mode.in_copy() {
        return Err("not in a mode".to_string());
    }
    let name = cmd.split_whitespace().next().unwrap_or("");
    let count = count.max(1);
    if matches!(name, "jump-forward" | "jump-backward" | "jump-to-forward" | "jump-to-backward") {
        // The jump waits for its character; the count rides along the way a
        // typed `3f` does, and the find-char handler consumes it (#413).
        app.copy_count = Some(count);
    }
    let reps = if send_keys_x_takes_count(name) { count } else { 1 };
    for _ in 0..reps {
        if !app.mode.in_copy() { break; }
        run_copy_mode_command_by_name(app, cmd);
    }
    Ok(())
}

/// The copy-line family: (whole line, pipe, cancel) for `copy-line`,
/// `copy-end-of-line`, their `copy-pipe-` and `-and-cancel` spellings.
fn copy_line_verb(cmd: &str) -> Option<(bool, bool, bool)> {
    match cmd.split_whitespace().next().unwrap_or("") {
        "copy-line" => Some((true, false, false)),
        "copy-line-and-cancel" => Some((true, false, true)),
        "copy-pipe-line" => Some((true, true, false)),
        "copy-pipe-line-and-cancel" => Some((true, true, true)),
        "copy-end-of-line" => Some((false, false, false)),
        "copy-end-of-line-and-cancel" => Some((false, false, true)),
        "copy-pipe-end-of-line" => Some((false, true, false)),
        "copy-pipe-end-of-line-and-cancel" => Some((false, true, true)),
        _ => None,
    }
}

/// Hand copied text to a copy-pipe command's stdin (nothing when the
/// command is empty).
fn pipe_copy_text(pipe_cmd: &str, text: &str) {
    if pipe_cmd.is_empty() {
        return;
    }
    let mut copy_pipe_cmd = std::process::Command::new(if cfg!(windows) { "pwsh" } else { "sh" });
    copy_pipe_cmd.args(if cfg!(windows) { vec!["-NoProfile", "-Command", pipe_cmd] } else { vec!["-c", pipe_cmd] })
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    { use crate::platform::HideWindowCommandExt; copy_pipe_cmd.hide_window(); }
    if let Ok(mut child) = copy_pipe_cmd.spawn() {
        if let Some(mut stdin) = child.stdin.take() {
            use std::io::Write;
            let _ = stdin.write_all(text.as_bytes());
        }
        let _ = child.wait();
    }
}
/// tmux window_copy_clear_selection, as the copy commands that keep copy mode
/// open call it: the selection goes, the search highlights stay (unlike
/// `send -X clear-selection`, which clears both).
fn copy_selection_done(app: &mut AppState) {
    app.copy_anchor = None;
    if app.copy_selection_mode == crate::types::SelectionMode::Line {
        app.copy_selection_mode = crate::types::SelectionMode::Char;
    }
    app.copy_needs_redraw = true;
}

/// Run one copy-mode command by name (the `send-keys -X` vocabulary). This is
/// the primary mechanism used by tmux-yank and other plugins.
fn run_copy_mode_command_by_name(app: &mut AppState, cmd: &str) {
    match cmd {
        "cancel" => {
            // Use the canonical exit: it also clears the
            // pane-local `copy_state`.  Hand-rolling the exit
            // here left that behind, and the next focus change
            // (`select-pane`, which every mouse click sends)
            // restored it through `switch_with_copy_save`, so a
            // plain click after an external `send-keys -X
            // cancel` silently re-entered copy mode.
            crate::copy_mode::exit_copy_mode(app);
            if let Some(cmds) = app.hooks.get("pane-mode-changed") { let cmds = cmds.clone(); crate::commands::run_hook_commands(app, &cmds); }
        }
        "begin-selection" => { crate::copy_mode::begin_selection(app); }
        "select-line" => { crate::copy_mode::select_line(app); }
        "rectangle-toggle" => {
            crate::copy_mode::toggle_rectangle(app);
        }
        "copy-selection" => {
            // tmux window_copy_cmd_copy_selection: copy, then clear the
            // selection and stay in copy mode (the -no-clear variant keeps it).
            let _ = yank_selection(app);
            if let Some(cmds) = app.hooks.get("pane-set-clipboard") { let cmds = cmds.clone(); crate::commands::run_hook_commands(app, &cmds); }
            copy_selection_done(app);
        }
        "copy-selection-and-cancel" => {
            let _ = yank_selection(app);
            if let Some(cmds) = app.hooks.get("pane-set-clipboard") { let cmds = cmds.clone(); crate::commands::run_hook_commands(app, &cmds); }
            crate::copy_mode::exit_copy_mode(app);
            if let Some(cmds) = app.hooks.get("pane-mode-changed") { let cmds = cmds.clone(); crate::commands::run_hook_commands(app, &cmds); }
        }
        "copy-selection-no-clear" => {
            let _ = yank_selection(app);
            if let Some(cmds) = app.hooks.get("pane-set-clipboard") { let cmds = cmds.clone(); crate::commands::run_hook_commands(app, &cmds); }
        }
        s if s == "copy-pipe" || s.starts_with("copy-pipe ")
            || s.starts_with("copy-pipe-and-cancel") || s.starts_with("copy-pipe-no-clear") => {
            // copy-pipe[-and-cancel|-no-clear] [command]: yank + pipe to the
            // command. tmux window-copy.c: copy-pipe clears the selection and
            // stays, -no-clear keeps it, -and-cancel leaves copy mode.
            let _ = yank_selection(app);
            if let Some(cmds) = app.hooks.get("pane-set-clipboard") { let cmds = cmds.clone(); crate::commands::run_hook_commands(app, &cmds); }
            let cancel = s.starts_with("copy-pipe-and-cancel");
            let no_clear = s.starts_with("copy-pipe-no-clear");
            // The verb is matched whole: `copy-pipe-no-clear` used to leave
            // `-no-clear` behind as the pipe command.
            let pipe_cmd = cmd.strip_prefix("copy-pipe-and-cancel")
                .or_else(|| cmd.strip_prefix("copy-pipe-no-clear"))
                .or_else(|| cmd.strip_prefix("copy-pipe"))
                .unwrap_or("")
                .trim();
            if !cancel && !no_clear {
                copy_selection_done(app);
            }
            if let Some(text) = app.paste_top().map(str::to_string) {
                pipe_copy_text(pipe_cmd, &text);
            }
            if cancel {
                crate::copy_mode::exit_copy_mode(app);
                if let Some(cmds) = app.hooks.get("pane-mode-changed") { let cmds = cmds.clone(); crate::commands::run_hook_commands(app, &cmds); }
            }
        }
        "cursor-up" => { move_copy_cursor(app, 0, -1); }
        "cursor-down" => { move_copy_cursor(app, 0, 1); }
        "cursor-left" => { move_copy_cursor(app, -1, 0); }
        "cursor-right" => { move_copy_cursor(app, 1, 0); }
        "start-of-line" => { crate::copy_mode::move_to_line_start(app); }
        "end-of-line" => { crate::copy_mode::move_to_line_end(app); }
        "back-to-indentation" => { crate::copy_mode::move_to_first_nonblank(app); }
        "next-word" => { crate::copy_mode::move_word_forward(app); }
        "previous-word" => { crate::copy_mode::move_word_backward(app); }
        "next-word-end" => { crate::copy_mode::move_word_end(app); }
        "next-space" => { crate::copy_mode::move_word_forward_big(app); }
        "previous-space" => { crate::copy_mode::move_word_backward_big(app); }
        "next-space-end" => { crate::copy_mode::move_word_end_big(app); }
        "top-line" => { crate::copy_mode::move_to_screen_top(app); }
        "middle-line" => { crate::copy_mode::move_to_screen_middle(app); }
        "bottom-line" => { crate::copy_mode::move_to_screen_bottom(app); }
        "history-top" => { crate::copy_mode::scroll_to_top(app); }
        "history-bottom" => { crate::copy_mode::scroll_to_bottom(app); }
        "halfpage-up" => { crate::copy_mode::page_scroll(app, true, true); }
        "halfpage-down" => { crate::copy_mode::page_scroll(app, false, true); }
        "page-up" => { crate::copy_mode::page_scroll(app, true, false); }
        "page-down" => { crate::copy_mode::page_scroll(app, false, false); }
        "scroll-up" => { scroll_copy_up(app, 1); }
        "scroll-down" => { scroll_copy_down(app, 1); }
        "scroll-middle" => { crate::copy_mode::scroll_middle(app); }
        // tmux takes an optional search term argument on all
        // four verbs (cmd-queue "send-keys -X search-backward
        // foo"). Without the argument the interactive prompt
        // opens, exactly as pressing `/` or `?` does.
        s if s == "search-forward" || s == "search-backward"
            || s == "search-forward-incremental"
            || s == "search-backward-incremental"
            || s.starts_with("search-forward ")
            || s.starts_with("search-backward ")
            || s.starts_with("search-forward-incremental ")
            || s.starts_with("search-backward-incremental ") =>
        {
            let fwd = s.starts_with("search-forward");
            let term = match s.find(' ') {
                Some(i) => s[i + 1..].trim().to_string(),
                None => String::new(),
            };
            if term.is_empty() {
                app.mode = Mode::CopySearch { input: String::new(), forward: fwd };
                app.prompt_saved = None;
                let prompt = if fwd { "(search down) " } else { "(search up) " };
                app.status_message = Some((prompt.to_string(), std::time::Instant::now(), Some(0)));
            } else {
                app.copy_search_query = term.clone();
                app.copy_search_forward = fwd;
                crate::copy_mode::search_copy_mode(app, &term, fwd);
                app.mode = Mode::CopyMode;
            }
        }
        "search-again" => { crate::copy_mode::search_next(app); }
        "search-reverse" => { crate::copy_mode::search_prev(app); }
        // The -and-cancel spellings are tmux's names for what the built-in `D`
        // key does (key-bindings.c binds D to copy-pipe-end-of-line-and-cancel),
        // so the name `list-keys` shows for `D` is one this table runs.
        // tmux window_copy_do_copy_end_of_line / window_copy_do_copy_line:
        // copy (and pipe, for the copy-pipe-* spellings, to the optional
        // command), then leave copy mode for the -and-cancel forms only; the
        // others clear the selection and keep the cursor where it was.
        s if copy_line_verb(s).is_some() => {
            let (whole_line, pipe, cancel) = copy_line_verb(s).unwrap();
            let _ = if whole_line { crate::copy_mode::copy_line(app) } else { crate::copy_mode::copy_end_of_line(app) };
            if let Some(cmds) = app.hooks.get("pane-set-clipboard") { let cmds = cmds.clone(); crate::commands::run_hook_commands(app, &cmds); }
            if pipe {
                let pipe_cmd = s.split_once(char::is_whitespace).map(|(_, a)| a.trim()).unwrap_or("");
                if let Some(text) = app.paste_top().map(str::to_string) {
                    pipe_copy_text(pipe_cmd, &text);
                }
            }
            if cancel {
                crate::copy_mode::exit_copy_mode(app);
                if let Some(cmds) = app.hooks.get("pane-mode-changed") { let cmds = cmds.clone(); crate::commands::run_hook_commands(app, &cmds); }
            } else {
                copy_selection_done(app);
            }
        }
        "select-word" => { crate::copy_mode::select_word(app); }
        "other-end" => {
            if let (Some(a), Some(p)) = (app.copy_anchor, app.copy_pos) {
                app.copy_anchor = Some(p);
                app.copy_anchor_scroll_offset = app.copy_scroll_offset;
                app.copy_pos = Some(a);
                app.copy_needs_redraw = true;
            }
        }
        "clear-selection" => { crate::copy_mode::clear_selection(app); }
        "append-selection" => {
            // Append to existing buffer instead of replacing
            // tmux adds the selection to the top buffer, which keeps its
            // name (window_copy_append_selection).
            let prev = app.paste_buffers.first().map(|b| b.name.clone());
            let _ = yank_selection(app);
            app.paste_append_new_top_to(prev);
            if let Some(cmds) = app.hooks.get("pane-set-clipboard") { let cmds = cmds.clone(); crate::commands::run_hook_commands(app, &cmds); }
            // tmux window_copy_cmd_append_selection: clear and stay.
            copy_selection_done(app);
        }
        "append-selection-and-cancel" => {
            // tmux adds the selection to the top buffer, which keeps its
            // name (window_copy_append_selection).
            let prev = app.paste_buffers.first().map(|b| b.name.clone());
            let _ = yank_selection(app);
            app.paste_append_new_top_to(prev);
            if let Some(cmds) = app.hooks.get("pane-set-clipboard") { let cmds = cmds.clone(); crate::commands::run_hook_commands(app, &cmds); }
            // The canonical exit: it clears the selection and the pane's
            // saved copy state too.
            crate::copy_mode::exit_copy_mode(app);
            if let Some(cmds) = app.hooks.get("pane-mode-changed") { let cmds = cmds.clone(); crate::commands::run_hook_commands(app, &cmds); }
        }
        s if s.starts_with("goto-line") => {
            // goto-line <N>: move the view to line N, which is what
            // window_copy_goto_line does (window-copy.c:4579).
            // This used to write N into the copy cursor's SCREEN row and leave
            // the scroll offset alone, so a line in the scrollback could not be
            // reached at all and a number past the pane height was clamped away.
            let arg = s.strip_prefix("goto-line").unwrap_or("");
            crate::copy_mode::run_goto_line(app, arg);
        }
        // With the character as an argument the jump happens at once, which is
        // how tmux's own `f` binding delivers it: `command-prompt -1p'(jump
        // forward)' { send -X jump-forward -- '%%' }` (key-bindings.c:693).
        s if s.starts_with("jump-forward ") || s.starts_with("jump-backward ")
            || s.starts_with("jump-to-forward ") || s.starts_with("jump-to-backward ") =>
        {
            let (verb, arg) = s.split_once(' ').unwrap_or((s, ""));
            let n = app.copy_count.take().unwrap_or(1);
            if let Some(ch) = arg.chars().next() {
                for _ in 0..n {
                    match verb {
                        "jump-forward" => crate::copy_mode::find_char_forward(app, ch),
                        "jump-backward" => crate::copy_mode::find_char_backward(app, ch),
                        "jump-to-forward" => crate::copy_mode::find_char_to_forward(app, ch),
                        _ => crate::copy_mode::find_char_to_backward(app, ch),
                    }
                }
            }
        }
        "jump-forward" => { app.copy_find_char_pending = Some(0); }
        "jump-backward" => { app.copy_find_char_pending = Some(1); }
        "jump-to-forward" => { app.copy_find_char_pending = Some(2); }
        "jump-to-backward" => { app.copy_find_char_pending = Some(3); }
        "jump-again" => { crate::copy_mode::jump_again(app); }
        "jump-reverse" => { crate::copy_mode::jump_reverse(app); }
        "set-mark" => { crate::copy_mode::set_mark(app); }
        "jump-to-mark" => { crate::copy_mode::jump_to_mark(app); }
        // tmux 3.4 to 3.7c bind `r` to the one shot refresh-from-pane;
        // OpenBSD-current names it refresh-now. tmux after 3.7c adds an
        // automatic refresh behind refresh-on/off/toggle (discussion #694).
        "refresh-from-pane" | "refresh-now" => { crate::copy_mode::refresh_from_pane(app); }
        "refresh-toggle" => { crate::copy_mode::toggle_refresh(app); }
        "refresh-on" => { crate::copy_mode::refresh_on(app); }
        "refresh-off" => { crate::copy_mode::refresh_off(app); }
        "toggle-position" => { crate::copy_mode::toggle_position(app); }
        "scroll-exit-on" => { crate::copy_mode::set_scroll_exit(app, Some(true)); }
        "scroll-exit-off" => { crate::copy_mode::set_scroll_exit(app, Some(false)); }
        "scroll-exit-toggle" => { crate::copy_mode::set_scroll_exit(app, None); }
        "next-paragraph" => {
            crate::copy_mode::move_next_paragraph(app);
        }
        "previous-paragraph" => {
            crate::copy_mode::move_prev_paragraph(app);
        }
        "next-matching-bracket" => {
            crate::copy_mode::move_matching_bracket(app);
        }
        "stop-selection" => {
            // Keep cursor position but stop extending selection
            app.copy_anchor = None;
        }
        _ => {} // ignore unknown copy-mode commands
    }
}

/// The `prefix` and `prefix2` values of the client state JSON, escaped for a
/// JSON string. The frame is assembled with `format!`, so a prefix whose name
/// holds a `\` (`C-\`, issue #1118) has to be escaped here, or it ends the
/// string early and the client cannot parse a single frame (blank screen,
/// prefix never recognised).
pub(crate) fn prefix_json_strings(
    prefix: &Option<(crossterm::event::KeyCode, crossterm::event::KeyModifiers)>,
    prefix2: Option<&(crossterm::event::KeyCode, crossterm::event::KeyModifiers)>,
) -> (String, String) {
    (
        json_escape_string(&crate::config::format_option_key(prefix)),
        json_escape_string(&prefix2.map(format_key_binding).unwrap_or_default()),
    )
}

pub fn run_server(session_name: String, socket_name: Option<String>, initial_command: Option<String>, raw_command: Option<Vec<String>>, start_dir: Option<String>, window_name: Option<String>, init_size: (Option<u16>, Option<u16>), group_target: Option<String>, env_vars: Vec<(String, String)>) -> io::Result<()> {
    crate::startup_trace::mark("srv.entry");
    // From here on this process is the server: a console injection must leave
    // it detached rather than move it into its parent's console, which for a
    // cold start is the console of the client that spawned it (issue #761).
    // Set here and not in the `server` argument dispatch so every way into the
    // server loop gets it.
    #[cfg(windows)]
    crate::platform::mouse_inject::SERVER_PROCESS
        .store(true, std::sync::atomic::Ordering::Relaxed);
    // The inbox conhost sends a buffer cell that holds a C0 control as that
    // bare byte and counts it as one column; every pane parser of this server
    // reads it that way, or the next relative move lands a column short
    // (issue #972). A supplied OpenConsole (PSMUX_CONPTY_DIR) forwards the
    // application's own bytes, where a tab is a tab, so it keeps plain VT.
    #[cfg(windows)]
    vt100::set_conhost_c0_cells_default(!crate::input::pane_host_is_supplied());
    // The inbox conhost of Windows 10 also keeps a C1 control as a cell and
    // writes `CSI 25 l` / `h` for its cursor; the newer hosts do neither.
    #[cfg(windows)]
    vt100::set_conhost_win10_default(
        !crate::input::pane_host_is_supplied()
            && crate::ssh_input::windows_build_number().is_some_and(|b| b < 22000),
    );
    // Write crash info to a log file when stderr is unavailable (detached server)
    // and clean up port/key files so stale entries do not linger (issue #204).
    let panic_session_name = session_name.clone();
    let panic_socket_name = socket_name.clone();
    std::panic::set_hook(Box::new(move |info| {
        // Remove port/key files to prevent stale entries after a panic
        let base = if let Some(ref sn) = panic_socket_name {
            format!("{}__{}", sn, panic_session_name)
        } else {
            panic_session_name.clone()
        };
        let bt = std::backtrace::Backtrace::force_capture();
        append_data_dir_report(
            "crash.log",
            &base,
            &format!("{info}\n\nBacktrace:\n{bt}"),
        );
        let _ = std::fs::remove_file(crate::paths::port_file(&base));
        let _ = std::fs::remove_file(crate::paths::key_file(&base));
        let _ = std::fs::remove_file(crate::paths::sid_file(&base));
        let _ = std::fs::remove_file(crate::paths::pid_file(&base));
        let _ = std::fs::remove_file(crate::paths::activity_file(&base));
    }));
    // A pane's Ctrl+C belongs to the pane, not to whatever launched psmux: drop
    // an inherited "ignore Ctrl+C" bit before a single pane shell, warm spare or
    // child server is spawned from this process (issue #668).
    crate::platform::clear_inherited_ctrl_c_ignore();
    // Install console control handler to prevent termination on client detach
    install_console_ctrl_handler();

    let pty_system = native_pty_system();

    // A session a config file's `new-session` made runs only some of its own
    // config's commands (AppState::config_made_session). The mark is taken
    // out of the environment before anything copies it: a pane, a warm
    // spare or a server started from here must not carry it.
    let config_made_session = env::var_os(crate::config::CONFIG_SESSION_ENV).is_some();
    env::remove_var(crate::config::CONFIG_SESSION_ENV);

    let mut app = AppState::new(session_name);
    app.config_made_session = config_made_session;
    crate::startup_trace::mark("srv.appstate");
    // Adopt the palette the last attached client reported in this data root, so
    // the spares this server is about to pre spawn are born holding it.
    //
    // Without this, the first `host-colors` report of every session disagrees
    // with the pool and retires all of it (#473 follow up: a spare must not hand
    // a pane a palette the server has disowned, and a child's environment cannot
    // be rewritten). That lands precisely at attach time, so the user's first
    // split pays a whole shell startup: measured 18 ms median without the report
    // against 335 ms with it, worst case 807 ms.
    //
    // Only a guess, and deliberately a weak one: an explicit PSMUX_HOST_COLORS
    // override (already read by `AppState::new`) wins, and a guess that turns out
    // wrong is corrected by the real report, which retires the spares exactly as
    // it does today. It is right whenever the user's terminal has not changed
    // colours since the last session, which is nearly always.
    if app.host_colors.is_none() {
        if let Ok(spec) = std::fs::read_to_string(crate::paths::host_colors_file()) {
            let hc = crate::types::HostColors::from_spec(spec.trim());
            if hc.has_any() || hc.dark.is_some() {
                app.host_colors = Some(hc);
                crate::types::set_shared_host_colors(app.host_colors.clone());
            }
        }
    }
    // Claim a scheduling class before anything else runs (#608). A windowless
    // server never receives the foreground boost Windows reserves for the
    // process owning the active window, so on an oversubscribed box its reader
    // and writer threads queue behind every compute job on the machine and
    // typing lags. load_config below re-applies this from the `priority`
    // option if the user set one; PSMUX_PRIORITY outranks both.
    app.priority = crate::platform::resolve_priority(None, true);
    crate::platform::set_process_priority(&app.priority);
    crate::startup_trace::mark("srv.priority");
    // Preinitialize the async #(command) format-job channel (see the
    // format_job_rx doc in types.rs).
    {
        let (fjtx, fjrx) = std::sync::mpsc::channel();
        app.format_job_tx = Some(fjtx);
        app.format_job_rx = Some(fjrx);
    }
    app.socket_name = socket_name;
    let _ = SERVER_NAMESPACE.set(app.socket_name.clone());
    // Pin the `-S` path (#730) now, from the environment this server was
    // started with, before a warm claim or set-environment can touch it.
    let _ = crate::socket_path::server_recorded_path(app.socket_name.as_deref());
    app.session_group = group_target;
    // The session id belongs to a server, so it is allocated here rather than in
    // `AppState::new`: the counter lives in the data directory, and building a
    // state object is not a reason to write to it. This is the first point where
    // `socket_name` above is known, and it is still before the first read of
    // `session_id`, which is the `.sid` write in `ensure_session_registry_files`.
    app.session_id = crate::session::allocate_session_id();
    // Server starts detached with a reasonable default window size
    app.attached_clients = 0;

    // ── P0: single-server-per-name guard (issue #2) ─────────────────────────
    // Hold a named mutex keyed on this session's base name for the server's whole
    // life. If another LIVE server already owns the name, we are a duplicate from
    // a cold-spawn race (has-session false-negatived under load, or two
    // `new-session -s X` raced) — exit cleanly so the winner stays the single
    // source of truth. Two servers on one name desync the .port/.key files and
    // wedge the session ("appears lost"). Warm (standby) servers are guarded on
    // the same terms: `__warm__.port` is a single file, so a namespace can only
    // ever publish one warm server, and an unguarded warm name let every failed
    // or slow registration strand another live process (issue #459). Fail-open:
    // any FFI hiccup yields a live guard, never a blocked legitimate start.
    // Re-keyed on every rename/claim, see rekey_session_guard (issue #505).
    let mut session_guard = {
        let base = app.port_file_base();
        {
            match crate::platform::acquire_session_mutex(&base) {
                Some(g) => Some(g),
                None => {
                    warm_debug(&format!("server STARTUP: session '{}' already owned by a live server — exiting duplicate", base));
                    return Ok(()); // do NOT touch the winner's .port/.key/.sid
                }
            }
        }
    };

    crate::startup_trace::mark("srv.mutex");

    // Bind the control listener BEFORE loading config so that run-shell
    // commands spawned by load_config can connect back to the server.
    let (tx, rx) = mpsc::channel::<CtrlReq>();
    app.control_rx = Some(rx);
    // Keep a sender in AppState so loop-resident code can queue follow-up work
    // (see the field's doc comment — copy-mode key tables need this).
    app.control_tx = Some(tx.clone());
    // And one for threads that hold no AppState: the pane parsers wake this
    // loop through it the moment they publish new screen state.
    crate::types::set_wake_sender(tx.clone());
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let port = listener.local_addr()?.port();
    app.control_port = Some(port);
    crate::startup_trace::mark("srv.listen");
    warm_debug(&format!("server STARTUP: session='{}' bound port={}", app.session_name, port));

    // Expose the server identity via env var so that child processes spawned
    // by run-shell (from hooks, keybindings, etc.) can find this server when
    // they call `psmux set -g ...` or other CLI commands. Set before the first
    // pane below is spawned, which inherits it.
    env::set_var("PSMUX_TARGET_SESSION", app.port_file_base());
    // Job children (run-shell, if-shell, #(), popups) get $TMUX (#804).
    crate::commands::publish_job_env(app.control_port, app.socket_name.as_deref());
    // Apply initial dimensions BEFORE the first pane spawn so it gets the
    // correct terminal size.
    // A part not given comes from psmux's default here; the config may set
    // `default-size`, and the size is settled once it has run (below).
    if init_size.0.is_some() || init_size.1.is_some() {
        let (w, h) = crate::resize_window::new_session_size(
            crate::resize_window::DEFAULT_SIZE_TEXT, init_size.0, init_size.1);
        let area = ratatui::layout::Rect { x: 0, y: 0, width: w, height: h };
        app.client_area = area;
        app.last_window_area = area;
    }
    // Apply -e environment variables BEFORE pane spawn so the first pane
    // inherits them via apply_user_environment().
    crate::util::merge_session_env_into_app(&mut app, &env_vars);

    // ── The first window's process starts NOW, on its own thread ─────────────
    // Everything it needs (port, session name, size, -e environment) is known
    // at this point. Until 2026-10-22 it waited for the session registry (six
    // small files, ~22 ms with realtime AV scanning) and, for a command, for
    // the config as well, and then ran CreateProcessW into the pseudoconsole
    // (~95 ms, the console handshake) on this thread. Started here it overlaps
    // all of that; the shell's own boot is the long pole of a cold launch and
    // every millisecond it starts sooner is a millisecond off launch to
    // prompt. The config can still change what the pane should have been: the
    // default shell goes through the warm pane reconciliation as it always
    // did, and a command pane is only adopted when `boot_params_match` says a
    // spawn now would be identical, otherwise it is killed and the window is
    // created as before.
    let boot_params = if start_dir.is_some() || app.session_group.is_some() {
        None
    } else if let Some(ref raw) = raw_command {
        Some(crate::pane::boot_spawn_params(&mut app, crate::pane::BootCommand::Raw(raw.clone())))
    } else if let Some(ref cmd) = initial_command {
        Some(crate::pane::boot_spawn_params(&mut app, crate::pane::BootCommand::Command(cmd.clone())))
    } else {
        // The pool's snapshot, but this is the session's first window, not a
        // spare: speculative only while this server is an unclaimed standby.
        crate::pane::warm_spawn_params(&mut app).map(|mut p| {
            p.speculative = crate::platform::shell_is_speculative(false, app.is_warm_server());
            p
        })
    };
    let boot_spawn = boot_params.map(|p| {
        thread::spawn(move || {
            let pty = native_pty_system();
            let r = crate::pane::spawn_warm_pane_from(&*pty, &p);
            crate::startup_trace::mark("srv.boot.spawned");
            (p, r)
        })
    });

    // Write port and key files IMMEDIATELY after binding, BEFORE loading
    // config or creating windows.  run-shell scripts (e.g. PPM) need the
    // port file to discover the server, and the client polls for it to know
    // the server is ready.
    let dir = crate::paths::psmux_dir();
    // A standby spawned by a server was spawned into a data directory that
    // existed; if it is gone now somebody deleted it, and recreating it would
    // resurrect a namespace that was removed on purpose. The standby's
    // watchdog ends it instead (`check_warm_standby_orphaned`).
    if !(app.is_warm_server() && warm_spawner().is_some()) {
        let _ = std::fs::create_dir_all(&dir);
    }

    // Generate a random session key for security
    let session_key: String = {
        use std::collections::hash_map::RandomState;
        use std::hash::{BuildHasher, Hasher};
        let s = RandomState::new();
        let mut h = s.build_hasher();
        h.write_u64(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos() as u64);
        h.write_u64(std::process::id() as u64);
        format!("{:016x}", h.finish())
    };

    app.session_key = session_key.clone();

    // Write the key file up front (user-only visibility on Windows comes from
    // the profile directory ACLs). This MUST happen before
    // ensure_session_registry_files writes the .port readiness beacon: a
    // truncate+rewrite of the .key after .port is visible gave attaching
    // clients a window to read an EMPTY key and fail with "psmux: auth
    // failed" on cold start (issue #496). ensure_session_registry_files sees
    // the matching content below and never rewrites it.
    {
        let keypath = crate::paths::key_file(&app.port_file_base());
        let _ = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&keypath)
            .map(|mut f| std::io::Write::write_all(&mut f, session_key.as_bytes()));
    }
    crate::startup_trace::mark("srv.keyfile");

    // TEST-ONLY fault injection — compiled out of release builds entirely
    // (gated on debug_assertions); inert in debug unless the env var is set.
    // Delays the .port file write (which happens inside
    // ensure_session_registry_files below) while the server is otherwise
    // healthy, to deterministically reproduce a SLOW server startup under load.
    // The client's readiness gate must wait for the eventually-reachable server
    // rather than give up and orphan it. See tests/test_new_session_no_orphan.ps1.
    #[cfg(debug_assertions)]
    {
        if let Ok(ms) = env::var("PSMUX_TEST_PORTFILE_DELAY_MS") {
            if let Ok(ms) = ms.parse::<u64>() {
                thread::sleep(Duration::from_millis(ms));
            }
        }
    }

    ensure_session_registry_files(&app);

    // TEST-ONLY fault injection — compiled out of release builds entirely.
    // Simulates the server dying AFTER writing its .port file but WITHOUT the
    // panic hook running (a hard exit / kill that leaves a stale .port behind).
    // The client's readiness gate must detect the dead server PID and fail fast
    // instead of blocking until the 15s deadline. See tests/test_new_session_hang.ps1.
    #[cfg(debug_assertions)]
    {
        if env::var("PSMUX_TEST_DIE_AFTER_PORTFILE").is_ok() {
            std::process::exit(3);
        }
    }

    crate::startup_trace::mark("srv.bound");
    let regpath = crate::paths::port_file(&app.port_file_base());
    let keypath = crate::paths::key_file(&app.port_file_base());

    // NOTE: the .key file is written BEFORE ensure_session_registry_files
    // above — never recreate/truncate it here, after the .port beacon is
    // already visible to attaching clients (issue #496).

    // Start accept thread BEFORE load_config so that run-shell commands
    // (e.g. PPM plugin manager) spawned during config parsing can connect
    // to the server.  Without this, run-shell scripts fail silently because
    // there is no TCP listener accepting connections yet.
    // The connection threads read the same alias table the main loop writes,
    // so an alias set by the config, a CLI `set` or a sourced file is seen
    // at once on every route.
    let shared_aliases = app.command_aliases.clone();

    thread::spawn(move || {
        for conn in listener.incoming() {
            if let Ok(stream) = conn {
                // Accepted control sockets must NOT be inheritable: the server
                // spawns children with bInheritHandles=TRUE (pane shells via
                // ConPTY, pipe-pane sinks, run-shell), and a long-lived child
                // that inherits a client's socket pins the connection open, so
                // the client waiting for close-as-end-of-response times out.
                // Concretely: `pipe-pane -o "<sink>" \; <cmd>` answered fine
                // but exited 1 with "no response from server (timed out)"
                // because the freshly spawned sink held a dup of the socket.
                #[cfg(windows)]
                unsafe {
                    use std::os::windows::io::AsRawSocket;
                    #[link(name = "kernel32")]
                    extern "system" {
                        fn SetHandleInformation(h: *mut core::ffi::c_void, mask: u32, flags: u32) -> i32;
                    }
                    const HANDLE_FLAG_INHERIT: u32 = 0x0000_0001;
                    SetHandleInformation(stream.as_raw_socket() as *mut core::ffi::c_void, HANDLE_FLAG_INHERIT, 0);
                }
                let tx = tx.clone();
                let session_key_clone = session_key.clone();
                let aliases = shared_aliases.clone();
                thread::spawn(move || {
                    connection::handle_connection(stream, tx, &session_key_clone, aliases);
                }); // end per-connection thread
            }
        }
    });

    // Load config AFTER the TCP listener is bound, port/key files are written,
    // and the accept thread is running.  This ensures that run-shell commands
    // in the config (e.g. `run '~/.psmux/plugins/ppm/ppm.ps1'`) can connect
    // back to the server to apply settings.

    crate::startup_trace::mark("srv.prewarm");
    crate::config::populate_default_bindings(&mut app);
    load_config(&mut app);
    // update-environment at new-session (tmux cmd-new-session.c environ_update
    // from the creating client, #775): this server's start environment IS that
    // client's. Entries from `-e` and the config keep their values.
    {
        let patterns = app.update_environment.values();
        crate::environ::seed_session_from_start_env(&mut app.environment, &mut app.env_scopes, &patterns);
    }
    // The session's size, now that the config may have set `default-size`:
    // the global value with -x/-y in place, as tmux's new-session takes it
    // (cmd-new-session.c:249-280). A standby keeps the size it was started
    // at until a claim sizes it.
    if !app.is_warm_server() {
        crate::resize_window::size_new_session(&mut app, init_size.0, init_size.1);
    }
    crate::startup_trace::mark("srv.config");
    // Surface any non-fatal config parse warnings to the attaching client
    // (issue #370 follow-up) instead of silently dropping them.
    write_config_warnings_log(&app.config_warnings);
    crate::startup_trace::mark_detail("srv.cfgwarn", &format!("n={}", app.config_warnings.len()));
    // Config may set pane-border-status which changes content height (#288)
    resize_all_panes(&mut app);

    // Execute queued plugin .ps1 scripts (e.g. theme plugins that use
    // PowerShell variables and call back to psmux via CLI).  We spawn
    // them async and then drain the CtrlReq channel in a mini-loop so
    // show-options / set requests from the scripts are handled before
    // the main UI starts.
    //
    // A warm standby runs none: a `TMUX` that names a standby is never
    // followed (session.rs session_base_owning_tmux_port), so their calls
    // would set up some other session, and the claim reloads the config and
    // starts them for the session it becomes.
    if app.is_warm_server() {
        app.pending_plugin_scripts.clear();
    } else if !app.pending_plugin_scripts.is_empty() {
        let mut children = spawn_plugin_scripts(&mut app);

        // Drain CtrlReq messages until all scripts finish (max 5s).
        if !children.is_empty() {
            let deadline = Instant::now() + Duration::from_secs(5);
            // Temporarily take rx out of app to avoid borrow conflict
            if let Some(rx) = app.control_rx.take() {
                loop {
                    let all_done = children.iter_mut().all(|c| {
                        matches!(c.try_wait(), Ok(Some(_)))
                    });
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if all_done || remaining.is_zero() {
                        while let Ok(req) = rx.try_recv() {
                            drain_plugin_req(&mut app, req);
                        }
                        break;
                    }
                    match rx.recv_timeout(Duration::from_millis(50).min(remaining)) {
                        Ok(req) => drain_plugin_req(&mut app, req),
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(_) => break,
                    }
                }
                app.control_rx = Some(rx);
            }
        }
        // A file one of them sourced can declare a plugin of its own. Its
        // script starts now and the loop answers its calls.
        drop(spawn_plugin_scripts(&mut app));
    }

    // Reconcile the early warm pane (born with all defaults, before
    // load_config ran) with whatever the config actually established.
    // The decision lives in warm_pane_sync::for_post_config; this site
    // just stages the early pane into `app.warm_pane` so the policy
    // module can act on it uniformly.
    //
    // The first pane started above lands here. A default shell is staged in
    // the pool exactly as the early warm pane always was, and create_window's
    // fast path transplants it. A command pane is adopted directly when the
    // config left its spawn inputs alone, otherwise it is retired and the
    // window below is created from scratch with what the config set.
    // `conpty-host` (crate::conpty_host): choose the panes' console host now
    // that the config and its plugins have run. The default, `inbox`,
    // returns false at once without probing anything. When the host did
    // change, the first pane above was opened on the inbox host before the
    // config was read, so it is retired below and the window is created on
    // the chosen host.
    let conpty_host_changed = crate::conpty_host::apply(&crate::conpty_host::setting_of(&app));
    if conpty_host_changed {
        warm_debug(&format!("conpty-host: {} ({})", crate::conpty_host::host_name(), crate::conpty_host::host_reason()));
    }
    let mut boot_command_pane: Option<(crate::types::WarmPane, crate::pane::BootCommand)> = None;
    if let Some(h) = boot_spawn {
        if let Ok((p, r)) = h.join() {
            crate::warm_pane_sync::inflight::release(p.pane_id);
            match r {
                Ok(mut wp) if conpty_host_changed => {
                    if let Some(pid) = wp.child_pid {
                        crate::platform::process_kill::kill_pid_tree(pid);
                    }
                    let _ = wp.child.kill();
                    if app.next_pane_id == p.pane_id + 1 {
                        app.next_pane_id = p.pane_id;
                    }
                }
                Ok(wp) if p.boot == crate::pane::BootCommand::DefaultShell => {
                    app.warm_pane.push(wp);
                    let sync = crate::warm_pane_sync::for_post_config(&app);
                    crate::warm_trace!("pool: post-config early pane={} spawned env_shim={} config env_shim={} -> {}", p.pane_id, p.env_shim, app.env_shim, match &sync {
                        crate::warm_pane_sync::WarmPaneSync::Respawn(r) | crate::warm_pane_sync::WarmPaneSync::RespawnKeepInflight(r) => r,
                        crate::warm_pane_sync::WarmPaneSync::Patch(_) => "patch",
                        crate::warm_pane_sync::WarmPaneSync::Noop => "noop",
                    });
                    crate::warm_pane_sync::apply(&mut app, &*pty_system, sync);
                }
                Ok(mut wp) => {
                    if crate::pane::boot_params_match(&p, &app) {
                        boot_command_pane = Some((wp, p.boot.clone()));
                    } else {
                        if let Some(pid) = wp.child_pid {
                            crate::platform::process_kill::kill_pid_tree(pid);
                        }
                        let _ = wp.child.kill();
                        // Nothing else took an id since: hand the first window
                        // the id it would have had.
                        if app.next_pane_id == p.pane_id + 1 {
                            app.next_pane_id = p.pane_id;
                        }
                    }
                }
                Err(_) => {
                    if app.next_pane_id == p.pane_id + 1 {
                        app.next_pane_id = p.pane_id;
                    }
                }
            }
        }
    }
    // `set -g warm off` in the config zeroes the pool. Belt and braces: the
    // option handler already does this, but a server that reached here with
    // warm disabled must not have the loop refill behind its back.
    if !app.warm_enabled {
        app.warm_pane.target = 0;
    }


    // TEST-ONLY fault injection — compiled out of release builds entirely.
    // Widens the new-session readiness race deterministically: the .port file
    // and accept thread are already up (the client's connect check passes), but
    // the initial window does not yet exist and the main request loop is not yet
    // answering. A large value (e.g. 60000) also simulates a server that is
    // ALIVE but whose create_window hangs forever, exercising the client's
    // bounded 15s deadline (it must return ~15s, never block indefinitely).
    // See tests/test_new_session_readiness.ps1 and tests/test_new_session_hang.ps1.
    #[cfg(debug_assertions)]
    {
        if let Ok(ms) = env::var("PSMUX_TEST_WINDOW_DELAY_MS") {
            if let Ok(ms) = ms.parse::<u64>() {
                thread::sleep(Duration::from_millis(ms));
            }
        }
    }

    // Create initial window — if a warm pane was pre-spawned above,
    // create_window's fast path transplants it instantly.
    //
    // Set the server's working directory to the session start directory (the
    // -c dir if given, otherwise the launch dir) and DO NOT restore it
    // afterwards. This server process hosts exactly one session, so its cwd is
    // that session's start directory for the rest of its life. Every later
    // new-window / split / warm-pane replenish without an explicit -c then
    // inherits it — which is what makes an attached client's new-window/split
    // open in the session start directory, while preserving the warm-pane fast
    // path (warm panes are replenished in this same directory).
    // A -c directory that does not exist falls back to home, as new-window,
    // split-window and tmux do (#1152); changing into it used to fail
    // quietly and leave the session in the caller's folder.
    if let Some(dir) = start_dir.as_deref().and_then(crate::util::session_start_dir) {
        env::set_current_dir(dir).ok();
    }
    let create_result = if let Some((wp, boot)) = boot_command_pane.take() {
        crate::pane::adopt_boot_pane(&mut app, wp, &boot);
        Ok(())
    } else if let Some(ref raw_args) = raw_command {
        create_window_raw(&*pty_system, &mut app, raw_args)
    } else {
        create_window(&*pty_system, &mut app, initial_command.as_deref(), None, false)
    };
    crate::startup_trace::mark("srv.window");
    if let Err(e) = create_result {
        // Issue #167: when the server fails to spawn its initial pane the
        // detached process exits silently — the user sees only "flashes
        // black and returns to prompt" with no visible error.  Persist the
        // failure to a log file the user can find with their next breath
        // ("look in ~/.psmux/server-startup.log") instead of asking them
        // to rerun `psmux server` interactively to see the error.
        #[cfg(windows)]
        write_startup_error_log(&e, &app.port_file_base());
        // Clean up port and key files so stale entries are not left
        // behind when the pane command fails to spawn (issue #204).
        let _ = std::fs::remove_file(&regpath);
        let _ = std::fs::remove_file(&keypath);
        crate::session::remove_session_id_file(&app.port_file_base());
        // Kill warm pane if one was pre-spawned
        app.warm_pane.kill_all();
        // ...and the spares whose spawn is still in flight, which the pool
        // cannot see because they have not reached AppState yet. Without this,
        // a teardown during a surge left the shells born a few milliseconds
        // later parented to a dead psmux, idle at a prompt forever (#686).
        crate::warm_pane_sync::reap_inflight_spares();
        return Err(e);
    }
    // Resize panes now that the initial window exists and config is loaded.
    // pane-border-status needs 1 row per pane for the border label (#288).
    resize_all_panes(&mut app);
    // Apply window name if specified via -n.  Setting `manual_rename = true`
    // is critical (issue #266) — it implicitly disables automatic-rename for
    // the initial window of a `new-session -n NAME`, matching tmux semantics
    // and the two later `-n` paths in this file (lines ~789, ~812).
    apply_initial_window_name(&mut app, window_name.as_deref());
    // The pool is filled by the background spawner from the server loop
    // below; nothing is spawned on this path any more, so `new-session`
    // returns without waiting on a spare shell it does not itself need.
    // Fire client-attached and session-created hooks once at startup so plugins
    // populate initial data (e.g. CPU/battery) even for detached sessions
    // (tppanel previews). Skip the warm server: firing here would double-fire
    // every client/session hook (e.g. a duplicate continuum auto-save loop). A
    // claimed warm server gets them once it becomes real (see CtrlReq::ClaimSession).
    if !app.is_warm_server() {
        crate::commands::fire_hooks(&mut app, "client-attached");
        crate::commands::fire_hooks(&mut app, "session-created");
    }
    // Hold the background shell spawns (pool refill, warm standby) until the
    // first pane's shell, and any created during the hold, has started:
    // booting beside it is what made a cold launch bimodal. See
    // `types::BootHold` for the measurement.
    if app.warm_enabled {
        app.boot_hold = Some(crate::types::BootHold::new(Instant::now()));
        boot_hold_watch_panes(&mut app);
    }
    // The first window took the early spare through the claim path. That is
    // the server starting, not a user creating a window, so it must not make
    // the user's first `new-window` look like the second claim of a burst.
    app.warm_pane.forget_claims();
    // Spawn a warm server for the NEXT new-session when the current session
    // is allowed to keep background state alive (owed to the hold release
    // when there is a hold).
    if should_spawn_warm_server(&app) {
        match app.boot_hold.as_mut() {
            Some(h) => h.standby_owed = true,
            None => spawn_warm_server(&app),
        }
    }
    // The startup config's commands run now that the window exists and the
    // loop below will answer them.
    start_startup_config_job(&mut app);
    crate::startup_trace::mark("srv.loop");
    let mut state_dirty = true;
    let mut cached_dump_state = String::new();
    let mut cached_data_version: u64 = 0;
    // Issue #7 batch D: the "NC" (no-change) fast path below is a *global*
    // cache shared by every connection. A brand-new persistent connection
    // (e.g. a monitoring/test TCP client) that dials in *after* a real
    // attached TUI client has already gone idle would otherwise receive
    // "NC" as its very first-ever dump-state response — meaningless to a
    // client with no prior frame to diff against, and since nothing then
    // changes, no further response ever gets pushed, so the connection
    // stalls until the writer thread's 5s timeout kills it. Track which
    // client_ids have already been served at least one full frame; only
    // those may receive the "NC" shortcut. Cleared on ClientDetach so this
    // does not grow unbounded across client reconnects.
    let mut dump_state_seen_full: std::collections::HashSet<u64> = std::collections::HashSet::new();
    // Cached metadata JSON — windows/tree/prefix change only on structural
    // mutations, so we rebuild them lazily via `meta_dirty`.
    let mut meta_dirty = true;
    let mut cached_windows_json = String::new();
    let mut cached_program_status_version = 0u64;
    let mut cached_tree_json = String::new();
    let mut cached_prefix_str = String::new();
    let mut cached_prefix2_str = String::new();
    let mut cached_base_index: usize = 0;
    let mut cached_pred_dim: bool = false;
    let mut cached_status_style = String::new();
    let mut cached_bindings_json = String::from("[]");
    // Reusable buffer for building the combined JSON envelope.
    let mut combined_buf = String::with_capacity(32768);


    // Track when we recently sent keystrokes to the PTY.  While waiting
    // for the echo to appear we use a much shorter recv_timeout (1ms vs 5ms)
    // so that dump-state requests are served with minimal delay.  This is
    // critical for nested-shell latency (e.g. WSL inside pwsh) where the
    // echo path goes through ConPTY → pwsh → WSL → echo → ConPTY and can
    // take 10-30ms.  Without this, each "no-change" polling cycle costs up
    // to 5ms, adding cumulative latency visible as heavy input lag.
    let mut echo_pending_until: Option<Instant> = None;

    // Track when any client last requested a dump or sent input.
    // Used to ramp down the server loop frequency when truly idle.
    let mut last_client_activity = Instant::now();

    let mut last_registry_check = Instant::now();
    // Staggered off the registry tick so the two file passes do not land on the
    // same iteration.
    let mut last_warm_standby_check = Instant::now();
    let mut last_warm_orphan_check = Instant::now();

    // #559: alert detection (activity/bell/monitor-silence) used to run only
    // inside DumpState handling and the server-push path, both of which need a
    // client. A detached session therefore never evaluated monitor-silence and
    // the silence flag could not fire (tmux fires alerts regardless of
    // attachment). This timestamp gates a client-independent check to 1 Hz.
    let mut last_alert_check = Instant::now();

    // Throttle reap_children: only check for exited processes every 250ms.
    // With hundreds of windows, calling try_wait() on every process each
    // loop iteration wastes CPU.  Exited processes are still reaped promptly
    // (250ms is imperceptible to users).
    let mut last_reap = Instant::now();

    // The real focus (active window index, active pane id) while a
    // CtrlReq::Targeted request runs with its target focused; Some only
    // inside that one request's iteration (see server::temp_target).
    let mut temp_focus_restore: Option<temp_target::SavedFocus> = None;
    // Requests that arrived while a paste was waiting for a clipboard another
    // window holds open (commands::PendingClipboardPaste).  tmux pastes in
    // order, so keys typed after prefix + ] wait here and run, in order, once
    // the paste lands or gives up.
    let mut held_behind_paste: Vec<CtrlReq> = Vec::new();
    // The file #{current_file} named before a CtrlReq::InFile request set
    // it; Some only inside that one request's iteration.
    let mut current_file_restore: Option<String> = None;

    // ── Background spare shell spawner ──────────────────────────────────────
    //
    // Spawning a spare is a CreateProcess plus a ConPTY allocation: tens of
    // milliseconds when the machine is quiet, far more when it is not. Doing it
    // on the server loop stalls every other client, which is why it used to be
    // deferred until 20ms had passed with no client activity. That deferral is
    // exactly what made a burst of creations slow: during a burst there IS no
    // quiet gap, so the pool stayed empty until the burst was over.
    //
    // The spawn now happens on its own thread and the finished spare is posted
    // back here, so the loop can ask for a refill the instant a spare is
    // claimed without paying anything for it. One thread per pending spawn,
    // bounded by the pool target (at most WARM_POOL_SIZE_MAX), so this cannot
    // become a thread bomb.
    // `None` means the spawn failed: the reservation must still be released or
    // the pool would believe a spare is forever on its way and never refill.
    let (warm_done_tx, warm_done_rx) = std::sync::mpsc::channel::<Option<crate::types::WarmPane>>();
    app.warm_refill_tx = Some(warm_done_tx);
    // The receiver lives on `app` too, so a claim that finds the pool empty can
    // wait for a spare already being spawned instead of starting another shell
    // (see `pane::await_inflight_spare`). The loop borrows it back each tick.
    app.warm_refill_rx = Some(warm_done_rx);
    let mut last_warm_trim = Instant::now();
    // #661: the pool's depth over time, not just at claim time. A claim line
    // says what one creation found; only a periodic sample says whether the
    // pool was drained the whole time or fell over in the last 40 ms. Written
    // only under `PSMUX_WARM_TRACE`, four times a second.
    let mut last_warm_depth_sample = Instant::now();
    // A frame this iteration owed to the next one: see `pty_batch_pending`.
    // While it is set the loop does not sleep before producing that frame, so
    // handing the push to the next iteration costs an iteration and not a
    // millisecond of keystroke-to-screen latency.
    let mut push_deferred = false;
    // A dump-state was answered this iteration: resolve window names once the
    // reply is out (see auto_rename_windows).
    let mut auto_rename_owed = false;
    // The standby spawn the boot hold owes, and since when (see the release).
    let mut standby_owed_at: Option<Instant> = None;
    loop {
        service_pipe_panes(&mut app);
        // pane-colours (#980): push each pane's default palette into its
        // screen when it changed. One boolean test until the option is set.
        if crate::pane_colours::reconcile(&mut app) {
            state_dirty = true;
        }
        // scroll-on-clear: the same, and nothing to redraw.
        crate::scroll_on_clear::reconcile(&mut app);
        // cursor-colour: the same; a new colour to draw goes out with a frame.
        if crate::cursor_colour::reconcile(&mut app) {
            state_dirty = true;
        }
        // window-style and window-active-style, for the OSC 10 and OSC 11
        // replies: two compares and a look at the floats until a style names
        // a colour.
        crate::style_colours::reconcile(&mut app);
        // A pane's OSC 52 query: answer it and deliver its batch. One atomic
        // load while nothing waits.
        crate::clipboard_read::serve(&mut app, |_, _| true);
        // Set when this iteration marked the state dirty only because a pty
        // batch is still PENDING in `PTY_DATA_READY`. See the request arm and
        // the end of iteration push.
        let mut pty_batch_pending = false;
        // Land any spares the background spawner finished since the last tick.
        // `pane::land_spare` holds the rules (release the reservation, refuse a
        // stale palette) because a claim that waits for an in flight spare has
        // to apply exactly the same ones.
        if let Some(rx) = app.warm_refill_rx.take() {
            while let Ok(slot) = rx.try_recv() {
                crate::pane::land_spare(&mut app, slot);
            }
            app.warm_refill_rx = Some(rx);
        }
        // Promote spares whose shell has finished starting. This is what makes
        // the pool's depth mean something: a spare lands ~25ms after it is
        // asked for but is not worth transplanting for another ~400ms, and
        // handing out the difference is indistinguishable from a cold spawn.
        {
            let now = Instant::now();
            let flipped = app.warm_pane.refresh_all(now);
            if flipped > 0 && crate::warm_trace::enabled() {
                for wp in app.warm_pane.iter_mut() {
                    if wp.ready && !wp.trace_settled {
                        wp.trace_settled = true;
                        crate::warm_trace::log(&format!(
                            "pool: spare pane={} READY {:.1}ms after spawn via={} dv={} last=\"{}\"",
                            wp.pane_id,
                            wp.spawned_at.elapsed().as_micros() as f64 / 1000.0,
                            if wp.ready_via_backstop { "BACKSTOP" } else { "quiet" },
                            wp.last_dv,
                            wp.trace_last_line()
                        ));
                    }
                }
            }
        }
        // Refill immediately on any deficit, including one created by a claim
        // that happened microseconds ago, and widen the batch while the pool is
        // surging. Claims schedule their own refill too (see
        // `pane::schedule_warm_refill`); this tick covers deficits that come
        // from elsewhere, such as a reaped corpse or a resize.
        //
        // Except while a shell somebody is waiting on is still booting
        // (`types::BootHold`). On release the pool trickles (one spare at a
        // time until one is ready or somebody claims), and the owed standby
        // goes out last, once the pool has its spares or STANDBY_OWED_MAX
        // has passed: every one of them would otherwise boot beside the shell
        // the user's next creation is about to wait on.
        if app.boot_hold.is_some() {
            boot_hold_watch_panes(&mut app);
        }
        let held = match app.boot_hold.as_mut() {
            Some(h) => !h.released(Instant::now()),
            None => false,
        };
        if !held {
            if let Some(h) = app.boot_hold.take() {
                crate::startup_trace::mark("srv.boot.release");
                crate::warm_trace!("pool: boot hold released, standby owed={}", h.standby_owed);
                app.pool_trickle = true;
                if h.standby_owed && should_spawn_warm_server(&app) {
                    standby_owed_at = Some(Instant::now());
                }
            }
            crate::pane::schedule_warm_refill(&mut app);
            if let Some(t) = standby_owed_at {
                let want = app.warm_pane.effective_target(false).min(STANDBY_OWED_READY);
                if app.warm_pane.ready_len() >= want || t.elapsed() >= STANDBY_OWED_MAX {
                    standby_owed_at = None;
                    crate::warm_trace!("pool: owed standby spawn now (ready={})", app.warm_pane.ready_len());
                    if should_spawn_warm_server(&app) {
                        spawn_warm_server(&app);
                    }
                }
            }
        }
        // Give back the spares a finished surge was holding. Checked a few
        // times a second rather than every tick: it walks the pool and kills
        // processes, and nothing here is urgent.
        if last_warm_trim.elapsed() >= Duration::from_millis(500) {
            last_warm_trim = Instant::now();
            let trimmed = app.warm_pane.trim_surplus();
            if trimmed > 0 {
                crate::warm_trace!(
                    "pool: surge over, trimmed {} surplus spare(s) back to target={}",
                    trimmed, app.warm_pane.target
                );
            }
        }
        // #661: depth trajectory. See `last_warm_depth_sample`.
        if crate::warm_trace::enabled()
            && last_warm_depth_sample.elapsed() >= Duration::from_millis(250)
        {
            last_warm_depth_sample = Instant::now();
            let standby = app.is_warm_server();
            crate::warm_trace!(
                "pool: sample depth={} ready={} inflight={} target={} eff={} surging={}",
                app.warm_pane.len(),
                app.warm_pane.ready_len(),
                app.warm_pane.inflight,
                app.warm_pane.target,
                app.warm_pane.effective_target(standby),
                app.warm_pane.is_surging()
            );
        }
        if last_registry_check.elapsed() >= Duration::from_secs(5) {
            last_registry_check = Instant::now();
            ensure_session_registry_files(&app);
        }
        // A standby that died used to stay dead until the next session was
        // created, which quietly turned every `new-session` back into a cold
        // spawn (#677).
        if last_warm_standby_check.elapsed() >= WARM_STANDBY_CHECK_INTERVAL {
            last_warm_standby_check = Instant::now();
            ensure_warm_standby(&app);
        }
        // An unclaimed standby that a kill-server missed (it registered after
        // the kill had enumerated the namespace) or whose data directory was
        // deleted ends itself. Checked on this thread so a claim, which is
        // handled here too, can never be undone halfway by the watchdog.
        if app.is_warm_server() && last_warm_orphan_check.elapsed() >= WARM_ORPHAN_CHECK_INTERVAL {
            last_warm_orphan_check = Instant::now();
            let mut verdict = check_warm_standby_orphaned(&app);
            // An empty namespace is not a kill: a `new-session` may be
            // claiming this standby right now (it renames our .port first,
            // then sends claim-session). Take the .port by the same rename;
            // whoever renames it first wins, so a claim in flight keeps the
            // standby and a standby that is leaving can never be claimed.
            if verdict == crate::session::WarmStandbyVerdict::NamespaceEmpty {
                let port_path = crate::paths::port_file(&app.port_file_base());
                let retiring = format!("{}.retiring.{}", port_path, std::process::id());
                if std::fs::rename(&port_path, &retiring).is_ok() {
                    let _ = std::fs::remove_file(&retiring);
                } else {
                    verdict = crate::session::WarmStandbyVerdict::Keep;
                }
            }
            if verdict != crate::session::WarmStandbyVerdict::Keep {
                warm_debug(&format!("standby orphaned ({:?}) -- exiting", verdict));
                crate::session::remove_session_registry_files(std::path::Path::new(
                    &crate::paths::port_file(&app.port_file_base()),
                ));
                shutdown_this_server(&mut app, &mut session_guard);
            }
        }

        // Adaptive timeout: ramps from 1ms (active typing/echo) through
        // 5ms (client recently active) up to 50ms (fully idle).  This
        // dramatically reduces CPU usage when the session is idle while
        // keeping responsiveness high during interaction.
        let data_ready = crate::types::PTY_DATA_READY.swap(false, std::sync::atomic::Ordering::AcqRel);
        helpers::drain_host_events(&mut app);
        if data_ready {
            state_dirty = true;
            // #548 follow-up: attribute any newly-enabled mouse protocol to
            // the process that was foreground when it appeared (shell =
            // PSReadLine's spurious tracking, non-shell = a genuine mouse
            // consumer).  Runs on the data tick because a DECSET transition
            // can only happen when pane output was just parsed; the process
            // walk in update_mouse_proto_owner only fires on transitions.
            for win in &mut app.windows {
                crate::tree::for_each_pane_mut(&mut win.root, &mut |pane| {
                    crate::window_ops::update_mouse_proto_owner(pane);
                });
                for fp in win.floating.iter_mut() {
                    crate::window_ops::update_mouse_proto_owner(&mut fp.pane);
                }
            }
            // Answer any ESC[6n queries — pwsh re-issues this after lock/unlock.
            if crate::types::CPR_DATA_PENDING.swap(false, std::sync::atomic::Ordering::AcqRel) {
                for win in &mut app.windows {
                    helpers::drain_cpr_pending(&mut win.root);
                }
                // Also answer CPR queries for the warm pane — it is not in
                // any window yet, but pwsh / PSReadLine blocks on the ESC[6n
                // response during shell startup.  Without this, the warm
                // pane's shell never finishes loading.
                // Every spare in the pool needs this, not just the first: a
                // spare whose ESC[6n goes unanswered never finishes starting
                // its shell, which would defeat the entire point of holding
                // more than one of them.
                for wp in app.warm_pane.iter_mut() {
                    if wp.cpr_pending.swap(false, std::sync::atomic::Ordering::AcqRel) {
                        let (r, c) = wp.term.lock()
                            .map(|g| g.screen().cursor_position())
                            .unwrap_or((0, 0));
                        let response = format!("\x1b[{};{}R", r + 1, c + 1);
                        use std::io::Write as _;
                        let _ = wp.writer.write_all(response.as_bytes());
                        let _ = wp.writer.flush();
                    }
                }
                // Also answer CPR queries for an active popup PTY pane. Like the
                // warm pane it is not in any window tree, but an interactive popup
                // shell (PSReadLine / fzf) blocks on the ESC[6n response and would
                // otherwise render blank forever (#351).
                if let Mode::PopupMode { popup_pane: Some(ref mut pane), .. } = app.mode {
                    if pane.cpr_pending.swap(false, std::sync::atomic::Ordering::AcqRel) {
                        let (r, c) = pane.term.lock()
                            .map(|g| g.screen().cursor_position())
                            .unwrap_or((0, 0));
                        let response = format!("\x1b[{};{}R", r + 1, c + 1);
                        use std::io::Write as _;
                        let _ = pane.writer.write_all(response.as_bytes());
                        let _ = pane.writer.flush();
                    }
                }
                // Answer CPR for the active window's floating panes too — same
                // reason as popups: an interactive float shell blocks on ESC[6n.
                if let Some(win) = app.windows.get_mut(app.active_idx) {
                    for fp in win.floating.iter_mut() {
                        if fp.pane.cpr_pending.swap(false, std::sync::atomic::Ordering::AcqRel) {
                            let (r, c) = fp.pane.term.lock()
                                .map(|g| g.screen().cursor_position())
                                .unwrap_or((0, 0));
                            let response = format!("\x1b[{};{}R", r + 1, c + 1);
                            use std::io::Write as _;
                            let _ = fp.pane.writer.write_all(response.as_bytes());
                            let _ = fp.pane.writer.flush();
                        }
                    }
                }
            }
            // Issue #473: answer terminal color queries (OSC 4/10/11, CSI ?996n)
            // detected in pane output, so pane applications can discover the
            // terminal palette.  Colors come from the attached client's report
            // of its host terminal, else the Campbell defaults.
            if crate::types::COLOR_QUERY_PENDING.swap(false, std::sync::atomic::Ordering::AcqRel) {
                let colors = app.host_colors.clone()
                    .unwrap_or_else(crate::types::HostColors::campbell);
                for win in &mut app.windows {
                    helpers::drain_color_queries(&mut win.root, &colors);
                    for fp in win.floating.iter_mut() {
                        let bits = fp.pane.color_query_pending.swap(0, std::sync::atomic::Ordering::AcqRel);
                        if bits != 0 {
                            let own = crate::types::pane_palette(fp.pane.id);
                            helpers::answer_color_queries_for_pane(bits, &mut *fp.pane.writer, fp.pane.child_pid, &colors, own);
                        }
                    }
                }
                if let Mode::PopupMode { popup_pane: Some(ref mut pane), .. } = app.mode {
                    let bits = pane.color_query_pending.swap(0, std::sync::atomic::Ordering::AcqRel);
                    if bits != 0 {
                        let own = crate::types::pane_palette(pane.id);
                        helpers::answer_color_queries_for_pane(bits, &mut *pane.writer, pane.child_pid, &colors, own);
                    }
                }
            }
        }
        // Pane output for the control clients as %output. Every pass, not
        // only on a pass that saw new data: a pane reader waiting on a full
        // ring, or output held back while the clients were behind, must
        // not wait for the pane to print again (#875).
        crate::control::flush_pane_output(&mut app);
        // Issue #597: write the DA1/DA2/DSR/DECRQM answers the parser threads
        // composed.  Deliberately outside the `data_ready` arm above: a warm
        // spare that is still starting up is exactly the pane whose console
        // host is blocked on its own `ESC[c`, and it must not have to wait for
        // some other pane to produce output before it gets an answer.
        if crate::types::DEVICE_REPLY_PENDING.swap(false, std::sync::atomic::Ordering::AcqRel) {
            use std::io::Write as _;
            for win in &mut app.windows {
                helpers::drain_device_replies(&mut win.root);
                for fp in win.floating.iter_mut() {
                    if let Some(b) = crate::types::take_device_replies(fp.pane.id) {
                        let _ = fp.pane.writer.write_all(&b);
                        let _ = fp.pane.writer.flush();
                    }
                }
            }
            // The warm spares are not in any window tree yet, and they are the
            // panes this matters most for: the whole point of the pool is that
            // a spare has already reached a prompt when it is claimed.
            for wp in app.warm_pane.iter_mut() {
                if let Some(b) = crate::types::take_device_replies(wp.pane_id) {
                    let _ = wp.writer.write_all(&b);
                    let _ = wp.writer.flush();
                }
            }
            if let Mode::PopupMode { popup_pane: Some(ref mut pane), .. } = app.mode {
                if let Some(b) = crate::types::take_device_replies(pane.id) {
                    let _ = pane.writer.write_all(&b);
                    let _ = pane.writer.flush();
                }
            }
            // A warm spare is built on a worker thread and only joins
            // `app.warm_pane` when this loop takes it off the refill channel,
            // so its host's `ESC[c` can arrive while the pane is reachable from
            // nowhere.  Keep the gate up until the reply finds its owner, or
            // ages out.
            crate::types::rearm_device_replies();
        }
        // When a popup PTY or a floating pane is active, always push frames so
        // interactive content (fzf, shell prompts) updates in real-time.
        if matches!(app.mode, Mode::PopupMode { .. })
            || app.windows.get(app.active_idx).map_or(false, |w| !w.floating.is_empty())
        {
            state_dirty = true;
        }
        let echo_active = echo_pending_until.map_or(false, |t| t.elapsed().as_millis() < 50);
        let idle_secs = last_client_activity.elapsed().as_secs();
        // Hold the 1ms timer period only while someone is watching. Every
        // timeout below, and the pane parser's coalescing tick, otherwise
        // rounds up to Windows' default 15.6ms per-process tick: the 1ms and
        // 5ms cases silently become 15.6ms, which is where 31ms of the old
        // keystroke to screen latency came from. Released as soon as the last
        // client detaches so a background server does not keep the box on a
        // high resolution timer. See src/timer_res.rs.
        crate::timer_res::set_high(crate::types::has_frame_receivers());
        let timeout_ms: u64 = if push_deferred {
            0      // A frame is owed from the previous iteration: build it now.
        } else if echo_active || data_ready {
            1      // Active echo/data: 1ms for maximum responsiveness
        } else if idle_secs < 2 {
            5      // Recently active: 5ms (200 Hz)
        } else if crate::types::has_frame_receivers() {
            16     // Push clients attached: 16ms (~60 Hz) so PTY data
                   // is detected and pushed within one vsync period.
        } else {
            50     // No clients: 50ms (20 Hz) — saves CPU
        };
        // #559: run alert detection on a 1s cadence independent of clients so
        // monitor-silence/monitor-activity/bell flags fire in detached
        // sessions too (scripts read them via list-windows #{window_flags}).
        // tmux's click timer (DoubleClick1Pane after the double click
        // window) and the built-in multi click finish.
        if (app.click_state.is_some() || app.click_finish_at.is_some())
            && crate::window_ops::click_timer_tick(&mut app)
        {
            state_dirty = true;
            meta_dirty = true;
        }
        if last_alert_check.elapsed() >= Duration::from_secs(1) {
            last_alert_check = Instant::now();
            let alerts = helpers::check_window_activity(&mut app);
            // A changed flag changes the tabs, which come from the cached
            // window list, so rebuild it and push the frame.
            if alerts.flags_changed {
                meta_dirty = true;
            }
            for event in &alerts.hooks {
                crate::commands::fire_hooks(&mut app, event);
            }
        }
        // A name check skipped by the throttle is owed now (#1162).
        if !auto_rename_owed && helpers::window_name_check_pending(&app) {
            auto_rename_owed = true;
        }
        // A paste waiting for a busy clipboard: finish it once the read is
        // done or overdue, then release what was held behind it.
        let released: Vec<CtrlReq> = if app.clipboard_paste_pending.is_some() {
            if crate::commands::poll_pending_clipboard_paste(&mut app) {
                state_dirty = true;
                std::mem::take(&mut held_behind_paste)
            } else {
                Vec::new()
            }
        } else {
            std::mem::take(&mut held_behind_paste)
        };
        let timeout_ms = if app.clipboard_paste_pending.is_some() { timeout_ms.min(5) } else { timeout_ms };
        if let Some(rx) = app.control_rx.as_ref() {
            let first = if released.is_empty() {
                rx.recv_timeout(Duration::from_millis(timeout_ms)).ok()
            } else {
                rx.try_recv().ok()
            };
            if first.is_some() || !released.is_empty() {
                let mut pending = released;
                pending.extend(first);
                // Drain any additional queued messages without blocking
                while let Ok(r) = rx.try_recv() {
                    pending.push(r);
                }
                // A PtyWake is the loop's own plumbing, not a client talking,
                // so it must not restamp the activity clock: doing so would
                // pin an unattended but chatty session at the 5ms cadence
                // forever instead of letting it ramp down.
                if pending.iter().any(|r| !matches!(r, CtrlReq::PtyWake)) {
                    last_client_activity = Instant::now();
                }
                if pending.iter().any(|r| matches!(r, CtrlReq::PtyWake)) {
                    crate::types::clear_wake_pending();
                }
                // Also check if fresh PTY output arrived while we were
                // waiting – mark state dirty so DumpState produces a full
                // frame instead of "NC".
                //
                // PEEK, do not consume. The per data work at the top of the
                // loop (`if data_ready`: mouse protocol attribution for the
                // #548 wheel gate, the CPR drain, host colour capture) only
                // runs when the swap at the top of the loop sees the flag.
                // This arm used to swap it to false as well, and since
                // CtrlReq::PtyWake now arrives on practically every pty
                // publish while a client is attached, that swap consumed the
                // flag on almost every batch and the data block was skipped:
                // a child enabling mouse reporting was never attributed, so
                // the wheel gate saw no mouse consumer and forwarded nothing
                // (test_issue570_wheel_coordinates 29/0 -> 9/20 on the first
                // sweep after the wake landed), and a CPR was answered one
                // iteration late. Leaving the flag set costs one extra loop
                // iteration, which is exactly the work that was owed.
                if crate::types::PTY_DATA_READY.load(std::sync::atomic::Ordering::Acquire) {
                    state_dirty = true;
                    // ...and the frame that carries it belongs to the NEXT
                    // iteration, not this one. The flag is still set, so the
                    // swap at the top of the next iteration sets `state_dirty`
                    // again and pushes. Pushing here as well sent the same
                    // screen twice per pty batch, and the client paid a JSON
                    // parse and a full repaint for each copy. Measured at a
                    // pwsh prompt over 40 keystrokes, counting `pty_trace`
                    // marks: 6.75 frames per key and 9.2 client repaints with
                    // the double push, 3.45 and 3.5 without it. See the push at
                    // the end of the iteration.
                    pty_batch_pending = true;
                }
                // Process key/command inputs BEFORE dump-state requests.
                // This ensures ConPTY receives keystrokes before we serialize
                // the screen, reducing stale-frame responses.
                pending.sort_by_key(|r| match r {
                    CtrlReq::DumpState(..) => 1,
                    CtrlReq::DumpLayout(_) => 1,
                    CtrlReq::WindowDump(..) => 1,
                    _ => 0,
                });
                for req in pending {
                    // A -t target applies to the one request that carries it
                    // and to nothing else.  Any focus a previous request left
                    // switched (one whose arm skipped the restore at the end
                    // of its iteration) is put back before this one runs.
                    temp_target::restore_temp_focus(&mut app, &mut temp_focus_restore);
                    crate::config::restore_current_config_file(&mut current_file_restore);
                    // Behind a paste still waiting for the clipboard, input and
                    // commands queue up in order; frames are still served.
                    if app.clipboard_paste_pending.is_some() && holds_behind_paste(&req) {
                        held_behind_paste.push(req);
                        continue;
                    }
                    // A source job's command runs with its file as
                    // #{current_file} (source_job::CURRENT_FILE_PREFIX).
                    let req = match req {
                        CtrlReq::InFile(file, inner) => {
                            current_file_restore = Some(crate::config::swap_current_config_file(&file));
                            *inner
                        }
                        other => other,
                    };
                    // #828: does this request name a window or pane of its
                    // own?  A send-keys that does is input for that pane,
                    // never for an overlay the client has open.
                    let names_pane = matches!(&req, CtrlReq::Targeted(t, _)
                        if t.win.is_some() || t.win_name.is_some() || t.pane.is_some());
                    let req = match req {
                        CtrlReq::Targeted(target, inner) => {
                            match temp_target::apply_temp_target(&mut app, &mut temp_focus_restore, &target) {
                                Ok(()) => *inner,
                                Err(msg) => {
                                    // The target went away after the command
                                    // was validated: the request does not run
                                    // at all, it never falls back to the
                                    // active pane.  Its reply channels drop
                                    // with it, so a waiting caller returns.
                                    app.status_message = Some((msg, Instant::now(), None));
                                    state_dirty = true;
                                    continue;
                                }
                            }
                        }
                        other => other,
                    };
                    // #803: a `-g` write to an option this session overrides
                    // goes to the global it shadows, not to the value in use.
                    let Some(req) = crate::server::options::divert_shadowed_global_request(&mut app, req) else {
                        meta_dirty = true;
                        state_dirty = true;
                        continue;
                    };
                    let mutates_state = !req.is_read_only_query() && !matches!(&req,
                        CtrlReq::DumpState(..)
                        | CtrlReq::SendText(_)
                        | CtrlReq::SendKey(_)
                        | CtrlReq::SendPaste(_)
                        | CtrlReq::WindowDump(..)
                        | CtrlReq::WindowLayout(..)
                        | CtrlReq::PtyWake
                        | CtrlReq::ClientActivity(_)
                    );
                    let mut hook_event: Option<&str> = None;
                    // Notification hooks (issue #691). `hook_event` is the ONE
                    // `after-<command>` a request may fire, the #690 rule; the
                    // notifications tmux fires from `events_fire_*` are a
                    // different thing and several can belong to one request
                    // (a `select-pane` fires pane-focus-out on the old pane and
                    // pane-focus-in on the new one, window.c:706, and then its
                    // own after hook). They run in order, before `hook_event`,
                    // the way tmux's immediate events run before the command
                    // queue reaches the inserted hook.
                    let mut notify_events: Vec<&str> = Vec::new();
                    // Track active_idx changes for debugging window-switch issues
                    let _prev_active_idx = app.active_idx;
                    let _req_tag: &str = match &req {
                        CtrlReq::NextWindow => "NextWindow",
                        CtrlReq::PrevWindow => "PrevWindow",
                        CtrlReq::SelectWindow(_) => "SelectWindow",
                        CtrlReq::FocusWindow(_) => "FocusWindow",
                        CtrlReq::FocusWindowById(_) => "FocusWindowById",
                        CtrlReq::FocusWindowByName(_) => "FocusWindowByName",
                        CtrlReq::ValidateTarget { .. } => "ValidateTarget",
                        CtrlReq::FocusWindowCmd(_) => "FocusWindowCmd",
                        CtrlReq::LastWindow { .. } => "LastWindow",
                        CtrlReq::MouseDown(..) => "MouseDown",
                        CtrlReq::MouseDownRight(..) => "MouseDownRight",
                        CtrlReq::MouseDownMiddle(..) => "MouseDownMiddle",
                        CtrlReq::FocusPane(_) => "FocusPane",
                        CtrlReq::NewWindow(..) => "NewWindow",
                        CtrlReq::KillWindow => "KillWindow",
                        CtrlReq::KillPane => "KillPane",
                        CtrlReq::KillPaneById(_) => "KillPaneById",
                        CtrlReq::BreakPaneReq { .. } => "BreakPane",
                        CtrlReq::JoinPane { .. } => "JoinPane",
                        CtrlReq::PaneForwardExtract(..) => "PaneForwardExtract",
                        CtrlReq::PaneForwardInject { .. } => "PaneForwardInject",
                        CtrlReq::PaneForwardResize(..) => "PaneForwardResize",
                        CtrlReq::PaneForwardStatus(..) => "PaneForwardStatus",
                        CtrlReq::PaneForwardKill(..) => "PaneForwardKill",
                        CtrlReq::MoveWindow { .. } => "MoveWindow",
                        CtrlReq::SwapWindow { .. } => "SwapWindow",
                        _ => "",
                    };
                    // A held standby answers as a server with no session
                    // (#734): its formats must not show `__warm__` or the
                    // spare window it keeps for the next new-session.
                    crate::format::set_sessionless(app.is_held_standby());
                    match req {
                CtrlReq::NewWindow(cmd, name, detached, start_dir, title, empty, env_sets, placement, outcome) => {
                    if let Some(cmds) = app.hooks.get("before-new-window") { let cmds = cmds.clone(); crate::commands::run_hook_commands(&mut app, &cmds); }
                    // Expand format variables like #{pane_current_path} (#111)
                    let start_dir = start_dir.map(|d| expand_format(&d, &app)).filter(|d| !d.is_empty());
                    // Issue #630: do NOT chdir the server process into the start
                    // directory. CreatePseudoConsole() spawns the pane's conhost.exe
                    // from THIS process, so the host inherits the server's Win32
                    // current directory and then holds an open handle on it for the
                    // pane's entire life. That blocks deletion of the directory with
                    // Win32 error 32 ("used by another process") long after the pane's
                    // shell has cd'd away, and no `cd` can ever move the host.
                    //
                    // The start directory reaches the pane's SHELL explicitly instead,
                    // which is the only process that should hold it: a cold spawn gets
                    // it as lpCurrentDirectory through CommandBuilder::cwd() (see
                    // pane.rs, usable_start_dir), and a warm transplant gets it through
                    // pane::silent_rehome(). A shell releases the directory as soon as
                    // it cd's elsewhere, which is the tmux behaviour.
                    let result = run_new_window(
                        &mut app, &*pty_system, cmd.as_deref(), name.as_deref(), detached,
                        start_dir.as_deref(), title, empty, &env_sets, &placement, &mut notify_events);
                    crate::resize_window::refresh_dynamic_window_sizes(&mut app);
                    match result {
                        Ok(created) => {
                            // Replenish warm pane pool for next new-window
                            // Warm-pane replenish is deferred OFF the command path — it
                            // runs at the loop top during an idle gap (Tier 3), so a burst
                            // of window-creates never chains blocking spawns that stall
                            // other clients' commands.
                            resize_all_panes(&mut app); meta_dirty = true; state_dirty = true;
                            if created.is_some() { notify_events.push("window-linked"); hook_event = Some("after-new-window"); }
                            if let Some(tx) = outcome { let _ = tx.send(Ok(())); }
                        }
                        Err(msg) => {
                            // An attached client (command prompt, key binding) has
                            // no reply stream: show it like move-window does.
                            app.status_message = Some((msg.clone(), Instant::now(), None));
                            resize_all_panes(&mut app); meta_dirty = true; state_dirty = true;
                            if let Some(tx) = outcome { let _ = tx.send(Err(msg)); }
                        }
                    }
                }
                CtrlReq::NewWindowPrint(cmd, name, detached, start_dir, format_str, resp, title, empty, env_sets, placement) => {
                    if let Some(cmds) = app.hooks.get("before-new-window") { let cmds = cmds.clone(); crate::commands::run_hook_commands(&mut app, &cmds); }
                    let start_dir = start_dir.map(|d| expand_format(&d, &app)).filter(|d| !d.is_empty());
                    // No server chdir here: the pane's start directory is handed to the
                    // shell alone, never to the ConPTY host. See the #630 note on
                    // CtrlReq::NewWindow above.
                    let result = run_new_window(
                        &mut app, &*pty_system, cmd.as_deref(), name.as_deref(), detached,
                        start_dir.as_deref(), title, empty, &env_sets, &placement, &mut notify_events);
                    crate::resize_window::refresh_dynamic_window_sizes(&mut app);
                    match result {
                        Ok(created) => {
                            // Use full format engine for -P output (tmux compatible).
                            // `-S` selecting an existing window prints nothing (tmux
                            // returns before the print).
                            let pane_info = match created {
                                Some(pos) => {
                                    let fmt = format_str.as_deref().unwrap_or("#{session_name}:#{window_index}");
                                    crate::format::expand_format_for_window(fmt, &app, pos)
                                }
                                None => String::new(),
                            };
                            let _ = resp.send(pane_info);
                            resize_all_panes(&mut app); meta_dirty = true; state_dirty = true;
                            if created.is_some() { notify_events.push("window-linked"); hook_event = Some("after-new-window"); }
                        }
                        Err(msg) => {
                            app.status_message = Some((msg.clone(), Instant::now(), None));
                            resize_all_panes(&mut app); meta_dirty = true; state_dirty = true;
                            let _ = resp.send(format!("ERROR: {}", msg));
                        }
                    }
                }
                CtrlReq::SplitWindow(k, cmd, detached, start_dir, split_size, resp, title, env_sets, zoom_after_split) => {
                    if let Some(cmds) = app.hooks.get("before-split-window") { let cmds = cmds.clone(); crate::commands::run_hook_commands(&mut app, &cmds); }
                    // tmux: split-window without -Z permanently unzooms (#82)
                    unzoom_if_zoomed(&mut app);
                    // tmux: split-window INSIDE a floating pane creates ANOTHER
                    // floating pane (offset from it), not a tiled split.
                    let float_src = {
                        let win = &app.windows[app.active_idx];
                        win.floating_focus.and_then(|fi| win.floating.get(fi)).map(|fp| (fp.x, fp.y, fp.w, fp.h, fp.border.clone()))
                    };
                    if let Some((sx, sy, sw, sh, sborder)) = float_src {
                        // Floating panes are overlays, so tiled-window zoom does
                        // not apply to splits created from a floating pane.
                        let win_w = app.last_window_area.width.max(10);
                        let win_h = app.last_window_area.height.max(10);
                        let nx = (sx + 2).min(win_w.saturating_sub(sw));
                        let ny = (sy + 2).min(win_h.saturating_sub(sh));
                        let inner_h = sh.saturating_sub(2).max(1);
                        let inner_w = sw.saturating_sub(2).max(1);
                        let cmdstr = cmd.clone().unwrap_or_default();
                        let sd = start_dir.clone().map(|d| expand_format(&d, &app)).filter(|d| !d.is_empty());
                        let pane_id = app.next_pane_id;
                        if let Some(mut pane) = crate::popup::create_popup_pane(&cmdstr, sd.as_deref(), inner_h, inner_w, pane_id, &app.session_name, &app.environment, &app.env_scopes.child_removals(&app.environment), app.host_colors.as_ref(), &expand_format(&app.default_shell, &app)) {
                            app.next_pane_id += 1;
                            let t = title.clone().unwrap_or_default();
                            if !t.is_empty() { pane.title = t.clone(); pane.title_locked = true; }
                            let win = &mut app.windows[app.active_idx];
                            win.floating.push(crate::types::FloatingPane { pane, x: nx, y: ny, w: sw, h: sh, border: sborder, id: pane_id, title: t, position: None, styles: Default::default() });
                            if !detached { win.floating_focus = Some(win.floating.len() - 1); }
                            state_dirty = true;
                        }
                        let _ = resp.send(String::new());
                    } else {
                    let start_dir = start_dir.map(|d| expand_format(&d, &app)).filter(|d| !d.is_empty());
                    // No server chdir here: the pane's start directory is handed to the
                    // shell alone, never to the ConPTY host. See the #630 note on
                    // CtrlReq::NewWindow above.
                    let prev_pane_id = crate::tree::get_active_pane_id(&app.windows[app.active_idx].root, &app.windows[app.active_idx].active_path);
                    let keep = split_size.keep.clone();
                    let split_succeeded = match crate::pane::split_active_placed(&mut app, k, cmd.as_deref(), Some(&*pty_system), start_dir.as_deref(), &env_sets, split_size) {
                        Err(e) => {
                            let msg = format!("split-window: {e}");
                            app.status_message = Some((msg.clone(), std::time::Instant::now(), None));
                            let _ = resp.send(format!("psmux: {msg}"));
                            false
                        }
                        Ok(()) => {
                            let _ = resp.send(String::new());
                            true
                        }
                    };
                    // `-l` is applied by the split itself, in cells (tmux
                    // layout_split_sizes); it used to be rewritten here as a
                    // percentage of the WINDOW after a 50/50 split.
                    // -k / -m: the new pane stays until a key is typed in it.
                    if split_succeeded {
                        crate::pane::apply_split_keep(&mut app, &keep);
                    }
                    // -T: the just-created pane is currently active in this
                    // window, so set its title before any detached revert.
                    // A refused split made no pane, so the title stays off the
                    // pane that was active (#1000).
                    if let Some(t) = title.filter(|_| split_succeeded) {
                        let win = &mut app.windows[app.active_idx];
                        if let Some(p) = active_pane_mut(&mut win.root, &win.active_path) {
                            p.title_locked = !t.is_empty();
                            p.title = t;
                        }
                    }
                    if detached {
                        // Capture new pane ID before reverting focus
                        let new_pane_id = crate::tree::get_active_pane_id(
                            &app.windows[app.active_idx].root,
                            &app.windows[app.active_idx].active_path,
                        );
                        // Revert focus to the previously active pane, found
                        // by id: with -b it is no longer child 0, and a split
                        // into a same-kind parent did not nest it at all.
                        let win = &mut app.windows[app.active_idx];
                        if let Some(p) = prev_pane_id.and_then(|id| crate::tree::find_path_by_id(&win.root, id)) {
                            win.active_path = p;
                        }
                        // Detached splits never focus the new pane — remove
                        // from MRU entirely so directional nav tie-breaks by
                        // pane_index among equally-unvisited candidates (#70).
                        if let Some(nid) = new_pane_id {
                            let win = &mut app.windows[app.active_idx];
                            win.pane_mru.retain(|&id| id != nid);
                        }
                    } else {
                        // Non-detached: new pane keeps focus.
                        // Cancel temp_focus_restore so -t doesn't revert (#112).
                        // The temporary focus just became permanent.
                        temp_focus_restore = None;
                        app.temp_focus_saved_active = None;
                    }
                    if zoom_after_split && split_succeeded {
                        // Give every pane its new cell BEFORE zooming: a zoom
                        // skips the hidden panes, so the pane just split stayed
                        // at its old height (tmux layout_fix_panes runs first).
                        resize_all_panes(&mut app);
                        toggle_zoom(&mut app);
                    }
                    // Replenish warm pane for the next new-window/split
                    // Warm-pane replenish is deferred OFF the command path — it
                    // runs at the loop top during an idle gap (Tier 3), so a burst
                    // of window-creates never chains blocking spawns that stall
                    // other clients' commands.
                    resize_all_panes(&mut app); meta_dirty = true;
                    // tmux runs a command's after- hook only when it succeeded.
                    if split_succeeded { hook_event = Some("after-split-window"); }
                    }
                }
                CtrlReq::SplitWindowPrint(k, cmd, detached, start_dir, split_size, format_str, resp, title, env_sets, zoom_after_split) => {
                    if let Some(cmds) = app.hooks.get("before-split-window") { let cmds = cmds.clone(); crate::commands::run_hook_commands(&mut app, &cmds); }
                    unzoom_if_zoomed(&mut app);
                    let start_dir = start_dir.map(|d| expand_format(&d, &app)).filter(|d| !d.is_empty());
                    // No server chdir here: the pane's start directory is handed to the
                    // shell alone, never to the ConPTY host. See the #630 note on
                    // CtrlReq::NewWindow above.
                    let prev_pane_id = crate::tree::get_active_pane_id(&app.windows[app.active_idx].root, &app.windows[app.active_idx].active_path);
                    let keep = split_size.keep.clone();
                    // A refused split answers with its error, as without -P
                    // (#1000): it used to print the format for the pane that
                    // was active, an existing one, and exit 0, so a caller
                    // sent its keys into another program's pane.
                    let mut refused: Option<String> = None;
                    let split_succeeded = match crate::pane::split_active_placed(&mut app, k, cmd.as_deref(), Some(&*pty_system), start_dir.as_deref(), &env_sets, split_size) {
                        Err(e) => {
                            let msg = format!("split-window: {e}");
                            app.status_message = Some((msg.clone(), std::time::Instant::now(), None));
                            refused = Some(format!("psmux: {msg}"));
                            false
                        }
                        Ok(()) => true,
                    };
                    // -k / -m: the new pane stays until a key is typed in it.
                    if split_succeeded {
                        crate::pane::apply_split_keep(&mut app, &keep);
                    }
                    // -T: set the new (currently active) pane's title.
                    if let Some(t) = title.filter(|_| split_succeeded) {
                        let win = &mut app.windows[app.active_idx];
                        if let Some(p) = active_pane_mut(&mut win.root, &win.active_path) {
                            p.title_locked = !t.is_empty();
                            p.title = t;
                        }
                    }
                    // Use full format engine for -P output (tmux compatible)
                    let fmt = format_str.as_deref().unwrap_or("#{session_name}:#{window_index}.#{pane_index}");
                    let pane_info = crate::format::expand_format_for_window(fmt, &app, app.active_idx);
                    if detached {
                        // Capture new pane ID before reverting focus
                        let new_pane_id = crate::tree::get_active_pane_id(
                            &app.windows[app.active_idx].root,
                            &app.windows[app.active_idx].active_path,
                        );
                        let win = &mut app.windows[app.active_idx];
                        if let Some(p) = prev_pane_id.and_then(|id| crate::tree::find_path_by_id(&win.root, id)) {
                            win.active_path = p;
                        }
                        // Detached splits: remove from MRU (#70 pane_index tie-break)
                        if let Some(nid) = new_pane_id {
                            let win = &mut app.windows[app.active_idx];
                            win.pane_mru.retain(|&id| id != nid);
                        }
                    } else {
                        temp_focus_restore = None;
                        app.temp_focus_saved_active = None;
                    }
                    if zoom_after_split && split_succeeded {
                        // Give every pane its new cell BEFORE zooming: a zoom
                        // skips the hidden panes, so the pane just split stayed
                        // at its old height (tmux layout_fix_panes runs first).
                        resize_all_panes(&mut app);
                        toggle_zoom(&mut app);
                    }
                    let _ = resp.send(refused.unwrap_or(pane_info));
                    // Replenish warm pane
                    // Warm-pane replenish is deferred OFF the command path — it
                    // runs at the loop top during an idle gap (Tier 3), so a burst
                    // of window-creates never chains blocking spawns that stall
                    // other clients' commands.
                    resize_all_panes(&mut app); meta_dirty = true;
                    // tmux runs a command's after- hook only when it succeeded.
                    if split_succeeded { hook_event = Some("after-split-window"); }
                }
                CtrlReq::KillPane => {
                    if let Some(cmds) = app.hooks.get("before-kill-pane") { let cmds = cmds.clone(); crate::commands::run_hook_commands(&mut app, &cmds); }
                    // A focused floating pane is closed by kill-pane instead of a
                    // tiled pane. The child is dropped with the FloatingPane.
                    let closed_float = {
                        let win = &mut app.windows[app.active_idx];
                        if let Some(fi) = win.floating_focus {
                            if fi < win.floating.len() {
                                let mut fp = win.floating.remove(fi);
                                let _ = fp.pane.child.kill();
                                win.floating_focus = if win.floating.is_empty() { None } else { Some(win.floating.len() - 1) };
                                true
                            } else { false }
                        } else { false }
                    };
                    if closed_float {
                        state_dirty = true;
                    } else {
                        let win = &app.windows[app.active_idx];
                        let win_id = win.id;
                        let killed_active = crate::tree::get_active_pane_id(&win.root, &win.active_path)
                            .map_or(false, |pid| temp_target::is_real_active_pane(&app, &temp_focus_restore, app.active_idx, pid));
                        unzoom_if_zoomed(&mut app); let _ = kill_active_pane(&mut app); resize_all_panes(&mut app); meta_dirty = true; hook_event = Some("after-kill-pane");
                        control::emit_pane_closed(&app, win_id, killed_active);
                    }
                }
                CtrlReq::KillPaneById(pid) => {
                    if let Some(cmds) = app.hooks.get("before-kill-pane") { let cmds = cmds.clone(); crate::commands::run_hook_commands(&mut app, &cmds); }
                    // A floating %id closes that float, as `kill-pane` does
                    // for the focused one. kill_pane_by_id walks the tiled
                    // tree only, so `kill-pane -t <float>` used to do nothing
                    // at exit 0 (issue #793 follow up).
                    if let Some((wi, fi)) = crate::tree::find_floating_by_id(&app, pid) {
                        let win = &mut app.windows[wi];
                        let focused_id = win.floating_focus.and_then(|f| win.floating.get(f)).map(|fp| fp.id);
                        let mut fp = win.floating.remove(fi);
                        let _ = fp.pane.child.kill();
                        win.floating_focus = match focused_id {
                            Some(id) if id != pid => win.floating.iter().position(|f| f.id == id),
                            Some(_) if !win.floating.is_empty() => Some(win.floating.len() - 1),
                            _ => None,
                        };
                        state_dirty = true;
                    } else {
                        let win = app.windows.iter()
                            .position(|w| crate::tree::find_path_by_id(&w.root, pid).is_some())
                            .map(|wi| (app.windows[wi].id, temp_target::is_real_active_pane(&app, &temp_focus_restore, wi, pid)));
                        unzoom_if_zoomed(&mut app); let _ = kill_pane_by_id(&mut app, pid); resize_all_panes(&mut app); meta_dirty = true; hook_event = Some("after-kill-pane");
                        if let Some((win_id, killed_active)) = win { control::emit_pane_closed(&app, win_id, killed_active); }
                    }
                }
                CtrlReq::KillPanesExcept { pane, filter } => {
                    if let Some(cmds) = app.hooks.get("before-kill-pane") { let cmds = cmds.clone(); crate::commands::run_hook_commands(&mut app, &cmds); }
                    // tmux cmd_kill_pane_all (#964): the target stays, every
                    // other pane of its window goes. No id is the active pane,
                    // or the focused float.
                    let target = match pane {
                        Some(pid) => crate::tree::find_floating_by_id(&app, pid).map(|(wi, _)| (wi, pid))
                            .or_else(|| app.windows.iter().position(|w| crate::tree::find_path_by_id(&w.root, pid).is_some()).map(|wi| (wi, pid))),
                        None => {
                            let win = &app.windows[app.active_idx];
                            win.floating_focus.and_then(|f| win.floating.get(f)).map(|fp| fp.id)
                                .or_else(|| crate::tree::get_active_pane_id(&win.root, &win.active_path))
                                .map(|pid| (app.active_idx, pid))
                        }
                    };
                    if let Some((wi, keep)) = target {
                        let win_id = app.windows[wi].id;
                        let keep_tiled = crate::tree::find_path_by_id(&app.windows[wi].root, keep).is_some();
                        // -f spares the panes it expands false for (cmd_kill_pane_filter).
                        let spare = crate::pane::kill_pane_filter_spares(&app, wi, keep, filter.as_deref());
                        let real_active = |id: usize| temp_target::is_real_active_pane(&app, &temp_focus_restore, wi, id);
                        let killed_active = keep_tiled && !real_active(keep) && !spare.iter().any(|&id| real_active(id));
                        // An unzoom alone changes the window flags too.
                        let unzoomed = app.windows[wi].zoom_saved.is_some();
                        let killed = crate::pane::kill_panes_except_sparing(&mut app, wi, keep, &spare);
                        if killed > 0 || unzoomed {
                            resize_all_panes(&mut app); meta_dirty = true; state_dirty = true;
                            control::emit_panes_closed(&app, win_id, killed_active, killed + unzoomed as usize);
                        }
                    }
                    // CMD_AFTERHOOK runs whether or not a pane went.
                    hook_event = Some("after-kill-pane");
                }
                CtrlReq::CapturePane(resp, pane_id, preserve_trailing) => {
                    // Note: do NOT gate on is_active_pane_squelched here.
                    // Returning empty during the cd+cls squelch window makes
                    // iTerm2's initial attach paint a blank screen, since
                    // capture-pane is only requested once on attach.  Return
                    // current parser screen content; it's just cell text and
                    // any stale frame is harmless (subsequent %output rewrites).
                    if let Some(text) = capture_active_pane_text(&mut app, pane_id, preserve_trailing)? { let _ = resp.send(text); } else { let _ = resp.send(String::new()); }
                }
                CtrlReq::CapturePaneStyled(resp, s, e, pane_id, preserve_trailing) => {
                    if let Some(text) = capture_active_pane_styled(&mut app, s, e, pane_id, preserve_trailing)? { let _ = resp.send(text); } else { let _ = resp.send(String::new()); }
                }
                CtrlReq::CapturePaneRange(resp, s, e, pane_id, preserve_trailing) => {
                    if let Some(text) = capture_active_pane_range(&mut app, s, e, pane_id, preserve_trailing)? { let _ = resp.send(text); } else { let _ = resp.send(String::new()); }
                }
                CtrlReq::CapturePaneSaved { resp, start, end, pane_id, styled, opts } => {
                    // A read that fails answers empty: a ? here would end the server.
                    let text = if styled {
                        crate::copy_mode::capture_pane_styled_from(&mut app, start, end, pane_id, opts, true).unwrap_or(None)
                    } else if start.is_some() || end.is_some() {
                        crate::copy_mode::capture_pane_range_from(&mut app, start, end, pane_id, opts, true).unwrap_or(None)
                    } else {
                        crate::copy_mode::capture_pane_text_from(&mut app, pane_id, opts, true).unwrap_or(None)
                    };
                    let _ = resp.send(text);
                }
                CtrlReq::FocusWindow(wid) => {
                    // wid is a display index (same as tmux window number), convert to internal array index
                    if let Some(internal_idx) = app.win_pos(wid) {
                        focus_window_at(&mut app, internal_idx);
                    }
                    meta_dirty = true;
                    hook_event = Some("after-select-window");
                }
                CtrlReq::FocusWindowByName(ref name) => {
                    if let Some(internal_idx) = app.windows.iter().position(|w| w.name == *name) {
                        focus_window_at(&mut app, internal_idx);
                    }
                    meta_dirty = true;
                    hook_event = Some("after-select-window");
                }
                CtrlReq::FocusWindowById(id) => {
                    if let Some(internal_idx) = app.windows.iter().position(|w| w.id == id) {
                        focus_window_at(&mut app, internal_idx);
                    }
                    meta_dirty = true;
                    hook_event = Some("after-select-window");
                }
                // One request for the whole `-t` of a `select-pane` (#691).
                CtrlReq::SelectPaneTarget { win, win_is_id, ref win_name, pane, pane_is_id, fire_hook } => {
                    let before = active_pane_identity(&app);
                    let internal_idx = if let Some(w) = win {
                        if win_is_id {
                            app.windows.iter().position(|x| x.id == w)
                        } else {
                            app.win_pos(w)
                        }
                    } else if let Some(name) = win_name.as_deref() {
                        app.windows.iter().position(|x| x.name == name)
                    } else {
                        None
                    };
                    // tmux's cmd-select-pane.c sets the active pane INSIDE the
                    // target window (`window_set_active_pane(w, wp, 1)`, :274,
                    // where `w` is `target->wl->window`) and never calls
                    // `session_select`, so the session's current window does
                    // not move. psmux used to focus the window first, which is
                    // why `select-pane -t s:1.0` switched the user's window
                    // (issue #693 item 3).
                    //
                    // A bare `%id` names its own window (CMD_FIND_PANE), so it
                    // reaches another window the same way an explicit
                    // `sess:N.M` does and must leave the current window alone
                    // just as much.
                    let target_window = match internal_idx {
                        Some(i) => Some(i),
                        None => match (pane, pane_is_id) {
                            (Some(p), true) => crate::tree::find_window_pos_of_pane_id(&app, p),
                            _ => None,
                        },
                    };
                    let other_window = target_window.filter(|i| *i != app.active_idx);
                    if let Some(i) = other_window {
                        let moved = match (pane, pane_is_id) {
                            (Some(p), true) => crate::tree::set_window_active_pane_by_id(&mut app, i, p),
                            (Some(p), false) => p.checked_sub(app.pane_base_index_of(i))
                                .is_some_and(|pos| crate::tree::set_window_active_pane_by_index(&mut app, i, pos)),
                            // `select-pane -t <window>` with no pane part names
                            // that window's already active pane, so nothing
                            // moves anywhere (tmux: `wp == w->active`, :269).
                            (None, _) => false,
                        };
                        meta_dirty = true;
                        if moved {
                            // The active pane of ANOTHER window changed, which
                            // `active_pane_identity` (the current window's) can
                            // never see, so the hook is decided here.
                            note_pane_focus_change(&app, &mut notify_events);
                            if fire_hook {
                                hook_event = Some("after-select-pane");
                            }
                        }
                    } else {
                    if let Some(p) = pane {
                        let old_path = app.windows[app.active_idx].active_path.clone();
                        if pane_is_id {
                            switch_with_copy_save(&mut app, |app| { focus_pane_by_id(app, p); });
                            // A floating pane comes to the front (cmd-select-pane.c:282,
                            // window_redraw_active_switch).
                            crate::tree::raise_floating_by_id(&mut app, p);
                        } else if let Some(pos) = p.checked_sub(app.pane_base_index_of(app.active_idx)) {
                            switch_with_copy_save(&mut app, |app| { focus_pane_by_index(app, pos); });
                        }
                        if app.windows[app.active_idx].active_path != old_path {
                            // tmux pushes the pane we came from onto
                            // `w->last_panes` inside `window_set_active_pane(w,
                            // wp, 1)` (window.c), so a `-t` select IS what
                            // makes a later `select-pane -l` work.  psmux only
                            // recorded it for the directional forms, so two
                            // `-t` selects in a row left `-l` with nothing to
                            // go back to (#693 item 5).
                            app.last_pane_path = old_path;
                            unzoom_if_zoomed(&mut app);
                        }
                        let win = &mut app.windows[app.active_idx];
                        if let Some(pid) = crate::tree::get_active_pane_id(&win.root, &win.active_path) {
                            crate::tree::touch_mru(&mut win.pane_mru, pid);
                        }
                    }
                    meta_dirty = true;
                    // cmd-select-pane.c:269 returns before the hook when the
                    // target pane is already the active one.
                    if active_pane_identity(&app) != before {
                        note_pane_focus_change(&app, &mut notify_events);
                        if fire_hook {
                            hook_event = Some("after-select-pane");
                        }
                    }
                    }
                }
                CtrlReq::FocusPane(pid) => {
                    let old_path = app.windows[app.active_idx].active_path.clone();
                    switch_with_copy_save(&mut app, |app| { focus_pane_by_id(app, pid); });
                    if app.windows[app.active_idx].active_path != old_path { unzoom_if_zoomed(&mut app); }
                    meta_dirty = true;
                }
                CtrlReq::FocusPaneByIndex(idx) => {
                    let old_path = app.windows[app.active_idx].active_path.clone();
                    if let Some(pos) = idx.checked_sub(app.pane_base_index_of(app.active_idx)) {
                        switch_with_copy_save(&mut app, |app| { focus_pane_by_index(app, pos); });
                    }
                    if app.windows[app.active_idx].active_path != old_path { unzoom_if_zoomed(&mut app); }
                    // Update MRU so directional navigation remembers this focus change
                    let win = &mut app.windows[app.active_idx];
                    if let Some(pid) = crate::tree::get_active_pane_id(&win.root, &win.active_path) {
                        crate::tree::touch_mru(&mut win.pane_mru, pid);
                    }
                    meta_dirty = true;
                }
                // ── -t target validation ─────────────────────────────────
                // Read only: resolve the target and answer, change nothing.
                // An unresolvable target is an error with zero side effects
                // (issue #545), never a silent fallback to the active window.
                // The resolved form (stable ids) is what the command's own
                // requests then carry in CtrlReq::Targeted.
                CtrlReq::ResolveTarget { kind, spec, resp } => {
                    let result = crate::commands::resolve_in_server_target(&app, kind, &spec);
                    if let Err(ref msg) = result {
                        // The status bar, as for ValidateTarget below.
                        app.status_message = Some((helpers::status_line_error(msg), Instant::now(), None));
                        state_dirty = true;
                    }
                    let _ = resp.send(result);
                }
                CtrlReq::ValidateTarget { target, resp } => {
                    match temp_target::resolve_temp_target(&app, &target) {
                        Ok(resolved) => { let _ = resp.send(Ok(resolved)); }
                        Err(msg) => {
                            // Surface in the status bar for attached clients,
                            // same convention as join-pane (#437) and
                            // kill-window (8edd1cb). The Err reply makes the
                            // connection thread skip the command.
                            app.status_message = Some((helpers::status_line_error(&msg), Instant::now(), None));
                            state_dirty = true;
                            let _ = resp.send(Err(msg));
                        }
                    }
                }
                // Unwrapped at the top of this loop; TargetedSender never
                // nests one inside another.
                CtrlReq::Targeted(..) | CtrlReq::InFile(..) => {}
                CtrlReq::SessionInfo(resp) => {
                    let num_attached = app.client_registry.len();
                    let attached = if num_attached > 0 { " (attached)" } else { "" };
                    let group = if let Some(ref g) = app.session_group {
                        format!(" (group {})", g)
                    } else {
                        String::new()
                    };
                    let windows = app.windows.len();
                    let created = crate::strftime::format("%a %b %e %H:%M:%S %Y", &app.created_at).unwrap_or_default();
                    let line = format!("{}: {} windows (created {}){}{}\n", app.session_name, windows, created, group, attached);
                    let _ = resp.send(line);
                }
                CtrlReq::SessionInfoFormat(resp, fmt) => {
                    let line = crate::format::format_list_sessions(&app, &fmt);
                    let _ = resp.send(format!("{}\n", line));
                }
                CtrlReq::ExpandFormat(fmt, resp) => {
                    // Synchronous by design: the caller is a connection thread
                    // that is about to run the expanded string, and it has
                    // already decided the round trip is worth it (it only sends
                    // this when the command actually contains a `#`).
                    // Untimed, like tmux's format_expand: every sender is a
                    // shell command or a set-option -F value, where `%` is
                    // not strftime (issue #734 follow up).
                    let _ = resp.send(crate::format::expand_format_untimed(&fmt, &app));
                }
                CtrlReq::ExpandFormatNoTarget(fmt, resp) => {
                    // Untimed, as tmux's format_single_from_target is.
                    let text = crate::format::with_sessionless(true, || crate::format::expand_format_untimed(&fmt, &app));
                    let _ = resp.send(text);
                }
                CtrlReq::ClientAttach(cid, pid, features) => {
                    crate::types::invalidate_delivered_frames();
                    // Registration and the attached counter are one idempotent
                    // operation. A duplicate attach for the same connection
                    // must not leave the session permanently ghost-attached.
                    if app.register_client_with_pid(cid, false, pid) {
                        if let Some(features) = features {
                            app.client_registry.get_mut(&cid).unwrap().termfeatures = features;
                        }
                        // A client that attaches here has just changed the
                        // session it is looking at, which is exactly when tmux
                        // fires it: server-client.c:448
                        // `server_client_set_session` calls
                        // `server_client_fire_session_changed(c, old)` at :472
                        // for every set, attach and switch-client alike, and
                        // that fires client-session-changed at :415. psmux runs
                        // one server per session, so the session a client
                        // switches TO is this server and the attach is the
                        // switch (issue #691).
                        notify_events.push("client-session-changed");
                        hook_event = Some("client-attached");
                        // Sixel M4 resync: a newly attached (or re-attaching) client
                        // has an empty per-connection blob cache, so re-ship every
                        // currently-visible blob.  Clearing the shipped set makes the
                        // next dump-state frame re-emit all visible `image_blobs`;
                        // force a rebuild so that frame is actually produced.
                        app.shipped_image_ids.clear();
                        state_dirty = true;
                        // update-environment from the ATTACHING client's
                        // environment (tmux cmd-attach-session.c environ_update
                        // from c->environ, #775), sent as `client-environ` just
                        // before the attach. This used to read the server's own
                        // environment, so it never changed anything, and it
                        // dropped a missing name instead of recording -NAME.
                        if let Some(src) = app.env_scopes.pending_client_environ.take() {
                            app.client_registry.get_mut(&cid).unwrap().term = crate::terminal_overrides::environ_term(&src);
                            let patterns = app.update_environment.values();
                            crate::environ::update_environment(&mut app.environment, &mut app.env_scopes, &patterns, &src, false);
                        }
                    }
                }
                CtrlReq::ClientDetach(cid) => {
                    // Issue #7 batch D: forget this client_id's dump-state
                    // "has seen a full frame" bookkeeping so a future
                    // reconnect (new TCP connection, same or different
                    // client_id namespace) never wrongly inherits it.
                    dump_state_seen_full.remove(&cid);
                    // Route through the idempotent reaper so a duplicate detach
                    // for one `cid` (e.g. reader-EOF and writer-teardown both
                    // observing the same dead connection) cannot over-decrement
                    // `attached_clients` or re-run the destroy-unattached path.
                    // Side effects run only on a real reap.
                    if app.reap_client(cid) {
                        // Recompute dynamic windows from the remaining clients.
                        if crate::resize_window::refresh_dynamic_window_sizes(&mut app) {
                            resize_all_panes(&mut app);
                        }
                        hook_event = Some("client-detached");
                        if app.attached_clients == 0 && app.destroy_unattached {
                            if !app.forwarded_panes.is_empty() { crate::cross_session_server::become_forward_host(&mut app, session_guard.take()); }
                            let regpath = crate::paths::port_file(&app.port_file_base());
                            let keypath = crate::paths::key_file(&app.port_file_base());
                            let _ = std::fs::remove_file(&regpath);
                            let _ = std::fs::remove_file(&keypath);
                            crate::session::remove_session_id_file(&app.port_file_base());
                            release_session_name(&mut session_guard);
                            crate::types::shutdown_persistent_streams();
                            tree::kill_all_children_batch(&mut app.windows);
                            app.warm_pane.kill_all();
                            // ...and the spares whose spawn is still in flight, which the pool
                            // cannot see because they have not reached AppState yet. Without this,
                            // a teardown during a surge left the shells born a few milliseconds
                            // later parented to a dead psmux, idle at a prompt forever (#686).
                            crate::warm_pane_sync::reap_inflight_spares();
                            std::thread::sleep(std::time::Duration::from_millis(10));
                            app.pipe_panes.clear();
                            // Let one-shot replies already answered finish their close first.
                            crate::server::connection::wait_one_shot_replies(crate::server::connection::ONE_SHOT_EXIT_BUDGET);
                            std::process::exit(0);
                        }
                    }
                }
                CtrlReq::DumpLayout(resp) => {
                    let json = dump_layout_json(&mut app)?;
                    let _ = resp.send(json);
                }
                CtrlReq::DumpState(resp, allow_nc, dump_client_id) => {
                    state_dirty |= helpers::refresh_program_status_tabs(&app, &mut cached_program_status_version, &mut cached_windows_json)?;
                    // ── Activity / bell / silence detection ──
                    let alerts = helpers::check_window_activity(&mut app);
                    if alerts.flags_changed {
                        meta_dirty = true;
                    }
                    for event in &alerts.hooks {
                        if let Some(cmds) = app.hooks.get(*event) { let cmds = cmds.clone(); crate::commands::run_hook_commands(&mut app, &cmds); }
                    }

                    // ── Propagate OSC 0/2 titles to pane.title ──
                    if helpers::propagate_osc_titles(&mut app) {
                        state_dirty = true;
                    }

                    // Window names are resolved after this request is answered
                    // (auto_rename_windows, end of the iteration).
                    auto_rename_owed = true;
                    // Every pane in copy mode must be showing a snapshot of its
                    // own screen (tmux's copy-mode grid) and no other pane may
                    // still hold one.  Cheap, idempotent, and the place where
                    // every frame passes through.
                    crate::copy_mode::sync_copy_snapshot(&mut app);
                    // `refresh-on` / `refresh-toggle`: rebuild the snapshot when
                    // the pane printed (tmux runs it on a 50 ms timer).
                    if crate::copy_mode::tick_auto_refresh(&mut app) {
                        state_dirty = true;
                    }
                    // Fast-path: nothing changed at all → 2-byte "NC" marker
                    // instead of cloning 50-100KB of JSON.
                    // Only allowed for persistent connections that already have
                    // the previous frame; one-shot connections always need full state.
                    //
                    // The decision itself lives in `nc_allowed`, with the #658
                    // history of why `meta_dirty` belongs in it.
                    let has_squelch = app.windows.get(app.active_idx)
                        .and_then(|w| crate::tree::active_pane(&w.root, &w.active_path))
                        .map_or(false, |p| p.squelch_until.is_some());
                    if nc_allowed(NcInputs {
                        allow_nc,
                        state_dirty,
                        meta_dirty,
                        bell_forward: app.bell_forward,
                        has_squelch,
                        have_cached_frame: !cached_dump_state.is_empty(),
                        version_matches: cached_data_version == combined_data_version(&app),
                        seen_full_frame: dump_state_seen_full.contains(&dump_client_id),
                    }) {
                        let _ = resp.send("NC".to_string());
                        continue;
                    }
                    // Rebuild metadata cache if structural changes happened.
                    if meta_dirty {
                        cached_windows_json = list_windows_json_with_tabs(&app)?;
                        cached_tree_json = list_tree_json(&app)?;
                        (cached_prefix_str, cached_prefix2_str) = prefix_json_strings(&app.prefix_key, app.prefix2_key.as_ref());
                        cached_base_index = app.window_base_index;
                        cached_pred_dim = app.prediction_dimming;
                        cached_status_style = app.status_style.clone();
                        cached_bindings_json = serialize_bindings_json(&app);
                        meta_dirty = false;
                    }
                    let _t_layout = std::time::Instant::now();
                    let layout_json = dump_layout_json_fast(&mut app)?;
                    let _layout_ms = _t_layout.elapsed().as_micros();
                    combined_buf.clear();
                    // #372: style options must be format-expanded too, so a
                    // #{@var} colour reference resolves before the client's
                    // colour parser sees it (otherwise status-style falls back
                    // to bright green). wsf/wscf stay raw: they are per-window
                    // formats the client expands with each window's own context.
                    // #() in these periodic status/style formats expands ASYNC so
                    // a slow shell helper never blocks the server loop. The guard
                    // now lives inside expand_status_formats, so one-shot
                    // expansions elsewhere (display-message -p) still run
                    // synchronously (see format.rs) without anything to remember
                    // here.
                    let sf = helpers::expand_status_formats(&app, &cached_status_style);
                    let ss_escaped = json_escape_string(&sf.status_style);
                    let sl_expanded = json_escape_string(&sf.status_left);
                    let sr_expanded = json_escape_string(&sf.status_right);
                    let pbs_escaped = json_escape_string(&sf.pane_border_style);
                    let pabs_escaped = json_escape_string(&sf.pane_active_border_style);
                    let pbhs_escaped = json_escape_string(&sf.pane_border_hover_style);
                    let wsf_escaped = json_escape_string(&app.window_status_format);
                    let wscf_escaped = json_escape_string(&app.window_status_current_format);
                    let wss_escaped = json_escape_string(&sf.window_status_separator);
                    let ws_style_escaped = json_escape_string(&sf.window_status_style);
                    let wsc_style_escaped = json_escape_string(&sf.window_status_current_style);
                    let mode_style_escaped = json_escape_string(&sf.mode_style);
                    // #372: message-style was never sent to the client (it
                    // hard-coded bg=yellow,fg=black). Send it, format-expanded.
                    let message_style_escaped = json_escape_string(&sf.message_style);
                    let message_command_style_escaped = json_escape_string(&sf.message_command_style);
                    let status_position_escaped = json_escape_string(&app.status_position);
                    let status_justify_escaped = json_escape_string(&app.status_justify);
                    let status_format_json = &sf.status_format_json;
                    let cursor_style_code = crate::rendering::configured_cursor_code();
                    // The blink on its own, for a `cursor-style` that names no
                    // shape. A shape carries its blink in the code above.
                    let cursor_blink_mode = match crate::rendering::blink_only_mode() {
                        Some(true) => "true",
                        Some(false) => "false",
                        None => "null",
                    };
                    let _ = std::fmt::Write::write_fmt(&mut combined_buf, format_args!(
                        "{{\"layout\":{},\"windows\":{},\"prefix\":\"{}\",\"prefix2\":\"{}\",\"tree\":{},\"base_index\":{},\"pane_base_index\":{},\"prediction_dimming\":{},\"status_style\":\"{}\",\"status_left\":\"{}\",\"status_right\":\"{}\",\"pane_border_style\":\"{}\",\"pane_active_border_style\":\"{}\",\"pane_border_hover_style\":\"{}\",\"wsf\":\"{}\",\"wscf\":\"{}\",\"wss\":\"{}\",\"ws_style\":\"{}\",\"wsc_style\":\"{}\",\"clock_mode\":{},\"bindings\":{},\"status_left_length\":{},\"status_right_length\":{},\"status_lines\":{},\"status_format\":{},\"mode_style\":\"{}\",\"message_style\":\"{}\",\"message_command_style\":\"{}\",\"status_position\":\"{}\",\"status_justify\":\"{}\",\"cursor_style_code\":{},\"cursor_blink_mode\":{},\"status_visible\":{},\"repeat_time\":{},\"escape_time\":{},\"zoomed\":{},\"mouse_all\":{},\"defaults_suppressed\":{},\"pwsh_mouse_selection\":{},\"mouse_selection\":{},\"mouse_selection_force\":{},\"paste_detection\":{},\"choose_tree_preview\":{},\"scroll_enter_copy_mode\":{},\"mouse_drag_enter_copy_mode\":{},\"ctrl_wheel_zoom\":{},\"drag_end_default\":{},\"mouse_overrides\":{},\"bold_is_bright\":{},\"sixel\":{},\"sixel_mode\":\"{}\"}}",
                        layout_json, cached_windows_json, cached_prefix_str, cached_prefix2_str, cached_tree_json, cached_base_index, app.pane_base_index_of(app.active_idx), cached_pred_dim, ss_escaped, sl_expanded, sr_expanded, pbs_escaped, pabs_escaped, pbhs_escaped, wsf_escaped, wscf_escaped, wss_escaped, ws_style_escaped, wsc_style_escaped,
                        matches!(app.mode, Mode::ClockMode), cached_bindings_json,
                        app.status_left_length, app.status_right_length, app.status_lines, status_format_json,
                        mode_style_escaped, message_style_escaped, message_command_style_escaped, status_position_escaped, status_justify_escaped,
                        cursor_style_code, cursor_blink_mode, app.status_visible, app.repeat_time_ms, app.escape_time_ms,
                        app.windows.get(app.active_idx).map_or(false, |w| w.zoom_saved.is_some()),
                        crate::window_ops::window_wants_all_motion(app.windows.get(app.active_idx)),
                        app.defaults_suppressed,
                        app.pwsh_mouse_selection,
                        app.mouse_selection,
                        app.mouse_selection_force,
                        app.paste_detection,
                        app.choose_tree_preview,
                        app.scroll_enter_copy_mode,
                        app.mouse_drag_enter_copy_mode,
                        app.ctrl_wheel_zoom,
                        crate::mouse_keys::drag_end_is_default(&app),
                        crate::mouse_keys::client_overrides(&app),
                        app.bold_is_bright,
                        app.sixel != crate::types::SixelMode::Off,
                        app.sixel.as_str(),
                    ));
                    // #633 follow up: a malformed buffer here used to be a quiet
                    // no op; never let it end the server. Skipping the append
                    // degrades to the client's own defaults for these fields.
                    if let Err(e) = helpers::append_client_render_options_json(
                        &mut combined_buf,
                        &sf.client_render_options,
                    ) {
                        if crate::debug_log::server_log_enabled() {
                            crate::debug_log::server_log(
                                "render",
                                &format!("client render options omitted: {e}"),
                            );
                        }
                    }
                    // Issue #7 batch D: dump-state's JSON never identified which
                    // session it belonged to (no consumer could tell two
                    // sessions' dump-state responses apart without a separate
                    // display-message round trip). Append it alongside the
                    // other one-off top-level fields. The push path below does
                    // the same through the same helper.
                    helpers::append_session_name_json(&app.session_name, &mut combined_buf);
                    helpers::append_key_table_json(app.current_key_table.as_deref(), &mut combined_buf); helpers::append_default_key_table_json(helpers::default_key_table(&app), &mut combined_buf);
                    // Inject overlay state (popup, menu, confirm, display_panes)
                    {
                        // Inject clock_colour if set
                        if let Some(cc) = app.builtin_text_options.get("clock-mode-colour") {
                            if combined_buf.ends_with('}') {
                                combined_buf.pop();
                                combined_buf.push_str(",\"clock_colour\":\"");
                                combined_buf.push_str(&json_escape_string(cc));
                                combined_buf.push_str("\"}");
                            }
                        }
                        // clock-mode-style, the active window's or the global one.
                        crate::clock_style::append_frame_json(&app, &mut combined_buf);
                        crate::pane_style::append_frame_json(&app, &mut combined_buf);
                        // Inject pane-border-status and pane-border-format
                        if let Some(pbs) = app.builtin_text_options.get("pane-border-status") {
                            if combined_buf.ends_with('}') {
                                combined_buf.pop();
                                combined_buf.push_str(",\"pane_border_status\":\"");
                                combined_buf.push_str(&json_escape_string(pbs));
                                combined_buf.push('"');
                                if let Some(pbf) = app.builtin_text_options.get("pane-border-format") {
                                    combined_buf.push_str(",\"pane_border_format\":\"");
                                    combined_buf.push_str(&json_escape_string(pbf));
                                    combined_buf.push('"');
                                }
                                combined_buf.push('}');
                            }
                        }
                        // Inject pane-border-lines independently — it may be set
                        // without pane-border-status.
                        if let Some(pbl) = app.builtin_text_options.get("pane-border-lines") {
                            if combined_buf.ends_with('}') {
                                combined_buf.pop();
                                combined_buf.push_str(",\"pane_border_lines\":\"");
                                combined_buf.push_str(&json_escape_string(pbl));
                                combined_buf.push('"');
                                combined_buf.push('}');
                            }
                        }
                        helpers::append_copy_ln_json(&app, &mut combined_buf);
                        helpers::append_floats_json(&app, &mut combined_buf);
                        // set-titles: when on, ship the expanded set-titles-string
                        // so the client emits OSC 0 to its host terminal.
                        // Expanded under the async guard in
                        // expand_status_formats; it used to be expanded here,
                        // outside it.
                        if let Some(title) = sf.host_title.as_deref() {
                            if combined_buf.ends_with('}') {
                                combined_buf.pop();
                                combined_buf.push_str(",\"host_title\":\"");
                                combined_buf.push_str(&json_escape_string(title));
                                combined_buf.push_str("\"}");
                            }
                        }
                        // Issue #269: forward OSC 9;4 progress from the active
                        // pane so the client emits the same sequence to the
                        // host terminal (Windows Terminal taskbar/tab progress).
                        if combined_buf.ends_with('}') {
                            if let Some((s, v)) = helpers::active_pane_progress(&app) {
                                combined_buf.pop();
                                combined_buf.push_str(",\"host_progress\":\"");
                                combined_buf.push_str(&format!("{};{}", s, v));
                                combined_buf.push_str("\"}");
                            }
                        }
                        let overlay_json = serialize_overlay_json(&app);
                        if !overlay_json.is_empty() && combined_buf.ends_with('}') {
                            combined_buf.pop();
                            combined_buf.push_str(&overlay_json);
                            combined_buf.push('}');
                        }
                    }
                    cached_dump_state.clear();
                    cached_dump_state.push_str(&combined_buf);
                    // Ingest OSC 52 from pane child processes (e.g. Claude
                    // Code's `/copy`): paste buffer add plus staging for the
                    // dump-state injection below, which re-emits it as OSC 52
                    // on the client's stdout to the host terminal.  Gated by
                    // `set-clipboard` inside the helper.
                    crate::server::helpers::drain_osc52(&mut app);
                    // Inject the one-shot clipboard data (OSC 52) and bell for
                    // the client.  Only the *response* includes them; the
                    // cached copy does not, so subsequent NC frames won't
                    // re-trigger them on the client. They go last in the
                    // frame, where a frame that supersedes this one unread
                    // picks them up (frame_oneshot::supersede).
                    crate::frame_oneshot::append(&mut combined_buf, &helpers::take_frame_oneshots(&mut app));
                    cached_data_version = combined_data_version(&app);
                    state_dirty = false;
                    // Timing log: dump-state build time
                    if std::env::var("PSMUX_LATENCY_LOG").unwrap_or_default() == "1" {
                        let total_us = _t_layout.elapsed().as_micros();
                        use std::io::Write as _;
                        static SRV_LOG: std::sync::OnceLock<std::sync::Mutex<std::fs::File>> = std::sync::OnceLock::new();
                        let log = SRV_LOG.get_or_init(|| {
                            let base = std::env::var("USERPROFILE")
                                .map(std::path::PathBuf::from)
                                .unwrap_or_else(|_| std::env::temp_dir());
                            let p = base.join("psmux_server_latency.log");
                            std::sync::Mutex::new(std::fs::File::create(p).expect("create latency log"))
                        });
                        if let Ok(mut f) = log.lock() {
                            let _ = writeln!(f, "[SRV] dump: layout={}us total={}us json_len={}", _layout_ms, total_us, combined_buf.len());
                        }
                    }
                    // Push the newly-built frame to ALL persistent clients so
                    // that other attached sessions see the update immediately,
                    // even if they are idle and not polling dump-state.
                    // Without this, the DumpState handler clears state_dirty,
                    // and the bottom-of-loop push section never fires for frames
                    // already served to the requesting client.
                    // Push combined_buf (not cached_dump_state) so one-shot
                    // fields like bell and clipboard reach all clients.
                    // The cached copy omits them for NC dedup safety.
                    crate::pty_trace::mark_plain("s", combined_buf.len());
                    crate::types::push_frame_answered(&mut combined_buf, Some(dump_client_id));
                    let _ = resp.send(combined_buf.clone());
                    dump_state_seen_full.insert(dump_client_id);
                }
                CtrlReq::SendText(s) => {
                    // A copy-mode prompt is drawn by the client from the
                    // status message, so a key that only edits that prompt
                    // changes no pane cell: the frame diff is empty and
                    // nothing would be pushed until the client's once a
                    // second dump-state poll. Moving the cursor inside the
                    // prompt is exactly that case, so the push is owed
                    // whenever a prompt was open before the key or is open
                    // after it, which also covers the one that opens or
                    // closes it.
                    let prompt_before = crate::copy_mode::copy_prompt_text(&app.mode).is_some();
                    let mode_before = !matches!(app.mode, Mode::Passthrough);
                    crate::server::helpers::clear_status_message_on_key(&mut app);
                    crate::input::stamp_interactive_text(&mut app);
                    // Typing into a direct-scrolled pane shows its live screen
                    // again, before the key can be taken by a mode it opens.
                    if crate::input::snap_interactive_to_live(&mut app) {
                        state_dirty = true;
                    }
                    // remain-on-exit key: a typed key closes a dead pane and goes
                    // nowhere else (server-client.c:1411-1428).
                    if crate::server::helpers::close_dead_key_pane(&mut app) {
                        state_dirty = true;
                    } else {
                        send_text_to_active(&mut app, &s)?;
                    }
                    // A key taken by a mode (copy mode, a prompt, a chooser, the prefix) has no pane echo to bring its frame, and not every such key asks for one (other-end did not); an unchanged frame is not pushed (#232), so asking costs nothing.
                    if prompt_before || mode_before || !matches!(app.mode, Mode::Passthrough) || crate::copy_mode::copy_prompt_text(&app.mode).is_some() {
                        state_dirty = true;
                    }
                    echo_pending_until = Some(Instant::now());
                }
                CtrlReq::ClientActivity(cid) => {
                    // `#{client_activity}` is the last input from THIS client
                    // (tmux c->activity_time), not its last resize (#724).
                    if let Some(info) = app.client_registry.get_mut(&cid) {
                        info.last_activity = Instant::now();
                    }
                    // Typing, clicking, scrolling: this client is the one in
                    // use, so `window-size latest` must size the window for
                    // it.  The resize only runs when the geometry changes.
                    if crate::resize_window::note_client_activity(&mut app, cid) {
                        resize_all_panes(&mut app);
                        state_dirty = true;
                        meta_dirty = true;
                    }
                }
                CtrlReq::PtyWake => { /* the wake itself is the whole point; the
                    PTY_DATA_READY swap above already set state_dirty. */ }
                CtrlReq::SendKey(k) => {
                    // Same as SendText above: a prompt edit owes a frame even
                    // though no cell changed.
                    let prompt_before = crate::copy_mode::copy_prompt_text(&app.mode).is_some();
                    let mode_before = !matches!(app.mode, Mode::Passthrough);
                    crate::pty_trace::mark("g", 0, k.as_bytes());
                    crate::server::helpers::clear_status_message_on_key(&mut app);
                    crate::input::stamp_interactive_key(&mut app, &k);
                    if crate::input::snap_interactive_to_live(&mut app) {
                        state_dirty = true;
                    }
                    // remain-on-exit key: a typed key closes a dead pane and goes
                    // nowhere else (server-client.c:1411-1428).
                    if crate::server::helpers::close_dead_key_pane(&mut app) {
                        state_dirty = true;
                    } else {
                        send_key_to_active(&mut app, &k)?;
                    }
                    // A key taken by a mode (copy mode, a prompt, a chooser, the prefix) has no pane echo to bring its frame, and not every such key asks for one (other-end did not); an unchanged frame is not pushed (#232), so asking costs nothing.
                    if prompt_before || mode_before || !matches!(app.mode, Mode::Passthrough) || crate::copy_mode::copy_prompt_text(&app.mode).is_some() {
                        state_dirty = true;
                    }
                    echo_pending_until = Some(Instant::now());
                }
                CtrlReq::SendPaste(s) => {
                    let mode_before = !matches!(app.mode, Mode::Passthrough);
                    if crate::input::snap_interactive_to_live(&mut app) {
                        state_dirty = true;
                    }
                    send_paste_to_active(&mut app, &s)?;
                    // A paste a mode takes (a prompt, copy mode) has no pane
                    // echo to bring its frame, like a key (see SendKey).
                    if mode_before || !matches!(app.mode, Mode::Passthrough) {
                        state_dirty = true;
                    }
                    echo_pending_until = Some(Instant::now());
                }
                CtrlReq::PasteBuffer(pb, resp) => {
                    // No `?` here on purpose: a write that fails because the
                    // target pane died a moment ago is a routine failure of one
                    // command, and `run_server` returning would take every
                    // window and pane in the session with it.  It goes back to
                    // the caller as the command's error instead.
                    let reply = match crate::commands::run_paste_buffer(&mut app, &pb) {
                        Ok(err) => err,
                        Err(e) => Some(format!("paste-buffer: {}", e)),
                    };
                    let _ = resp.send(reply);
                    echo_pending_until = Some(Instant::now());
                }
                CtrlReq::ZoomPane => {
                    toggle_zoom(&mut app);
                    // tmux window_zoom makes the zoomed pane its window's
                    // active pane (window_set_active_pane), so a `-t` zoom of
                    // another pane keeps that pane active once the request's
                    // temporary focus is put back; otherwise the window showed
                    // the zoomed pane while another one was active (#824).
                    let win = &mut app.windows[app.active_idx];
                    if win.zoom_saved.is_some() {
                        if let Some(pid) = get_active_pane_id(&win.root, &win.active_path) {
                            crate::tree::touch_mru(&mut win.pane_mru, pid);
                            if let Some(saved) = temp_focus_restore.as_mut() {
                                if saved.active_idx == app.active_idx {
                                    saved.pane_id = pid;
                                }
                            }
                        }
                    }
                    state_dirty = true; meta_dirty = true; hook_event = Some("after-resize-pane");
                }
                // tmux: the prefix forces a switch to the prefix table, which
                // drops any `switch-client -T` latch (issue #640).
                CtrlReq::PrefixBegin => { app.client_prefix_active = true; app.current_key_table = None; state_dirty = true; }
                CtrlReq::PrefixEnd => { app.client_prefix_active = false; state_dirty = true; }
                CtrlReq::CopyEnter => { enter_copy_mode(&mut app); hook_event = Some("pane-mode-changed"); }
                CtrlReq::CopyModeCmd(flags) => {
                    match crate::copy_mode::run_copy_mode_command(&mut app, flags) {
                        crate::copy_mode::CopyModeOutcome::ModeChanged => {
                            state_dirty = true;
                            hook_event = Some("pane-mode-changed");
                        }
                        crate::copy_mode::CopyModeOutcome::Nothing => {}
                        crate::copy_mode::CopyModeOutcome::ForwardPageUp => {
                            // scroll-enter-copy-mode is off: forward PageUp to the
                            // active pane so apps like less/vim/WSL receive it (#284).
                            send_text_to_active(&mut app, "\x1b[5~")?;
                            echo_pending_until = Some(Instant::now());
                        }
                    }
                }
                CtrlReq::ClockMode => { app.mode = Mode::ClockMode; state_dirty = true; hook_event = Some("pane-mode-changed"); }
                CtrlReq::CopyMove(dx, dy) => { move_copy_cursor(&mut app, dx, dy); }
                CtrlReq::CopyAnchor => { if let Some((r,c)) = current_prompt_pos(&mut app) { app.copy_anchor = Some((r,c)); app.copy_anchor_scroll_offset = app.copy_scroll_offset; app.copy_pos = Some((r,c)); } }
                CtrlReq::CopyYank => {
                    let _ = yank_selection(&mut app);
                    if let Some(cmds) = app.hooks.get("pane-set-clipboard") { let cmds = cmds.clone(); crate::commands::run_hook_commands(&mut app, &cmds); }
                    exit_copy_mode(&mut app);
                    hook_event = Some("pane-mode-changed");
                }
                CtrlReq::CopyRectToggle => {
                    crate::copy_mode::toggle_rectangle(&mut app);
                }
                CtrlReq::ClientSize(cid, w, h) => { 
                    crate::types::invalidate_delivered_frames();
                    app.client_sizes.insert(cid, (w, h));
                    app.latest_client_id = Some(cid);
                    app.latest_size_client_id = Some(cid);
                    app.client_area = Rect::new(0, 0, w, h);
                    // Update registry with new size and activity timestamp
                    if let Some(info) = app.client_registry.get_mut(&cid) {
                        info.width = w;
                        info.height = h;
                        info.last_activity = std::time::Instant::now();
                    }
                    crate::resize_window::refresh_dynamic_window_sizes(&mut app);
                    resize_all_panes(&mut app);
                    // Reconcile warm pane dimensions through the central
                    // policy module so resize uses the same code path as
                    // every other warm-pane invalidation (#271).
                    let sync = crate::warm_pane_sync::for_resize(
                        &app,
                        app.client_area.height,
                        app.client_area.width,
                    );
                    crate::warm_pane_sync::apply(&mut app, &*pty_system, sync);
                    hook_event = Some("client-resized");
                }
                CtrlReq::HostColors(spec) => {
                    // Issue #473: a client reported its host terminal's colors.
                    // Keep the most recent report — the newest attached client
                    // is what the user is actually looking at.
                    let hc = crate::types::HostColors::from_spec(&spec);
                    if hc.has_any() || hc.dark.is_some() {
                        let changed = app.host_colors.as_ref() != Some(&hc);
                        app.host_colors = Some(hc);
                        // Issue #556: pane reader threads answer color queries
                        // synchronously; publish the update where they can see it.
                        crate::types::set_shared_host_colors(app.host_colors.clone());
                        // The palette is also planted on every pane child as
                        // PSMUX_HOST_COLORS at spawn time, so the spares already
                        // sitting in the warm pool are now holding the wrong one
                        // (usually none at all: this report is how the server
                        // learns its colours in the first place). A child's
                        // environment cannot be rewritten from outside, so the
                        // only honest answer is to retire them.
                        if changed {
                            let sync = crate::warm_pane_sync::for_host_colors_change(&app);
                            crate::warm_pane_sync::apply(&mut app, &*pty_system, sync);
                            // Remember it for the next server in this data root,
                            // so its spares are born with this palette and this
                            // retirement does not happen again. See
                            // `paths::host_colors_file`.
                            if let Some(ref hc) = app.host_colors {
                                let _ = std::fs::write(
                                    crate::paths::host_colors_file(),
                                    hc.to_spec(),
                                );
                            }
                        }
                    }
                }
                CtrlReq::FocusPaneCmd(pid) => {
                    let old_path = app.windows[app.active_idx].active_path.clone();
                    switch_with_copy_save(&mut app, |app| { focus_pane_by_id(app, pid); });
                    if app.windows[app.active_idx].active_path != old_path { unzoom_if_zoomed(&mut app); }
                    meta_dirty = true;
                }
                CtrlReq::FocusWindowCmd(wid) => { switch_with_copy_save(&mut app, |app| { if let Some(idx) = find_window_index_by_id(app, wid) { app.active_idx = idx; } }); resize_all_panes(&mut app); meta_dirty = true; }
                CtrlReq::MouseDown(cid,x,y) => { if app.mouse_enabled { let previous = crate::program_status::focused_identity(&app); app.latest_client_id = Some(cid); remote_mouse_down(&mut app, x, y); if crate::program_status::focused_identity(&app) != previous { crate::program_status::acknowledge_focused(&app); } state_dirty = true; meta_dirty = true; echo_pending_until = Some(Instant::now()); } }
                CtrlReq::MouseDownRight(cid,x,y) => { if app.mouse_enabled { app.latest_client_id = Some(cid); remote_mouse_button(&mut app, x, y, 2, true); state_dirty = true; echo_pending_until = Some(Instant::now()); } }
                CtrlReq::MouseDownMiddle(cid,x,y) => { if app.mouse_enabled { app.latest_client_id = Some(cid); remote_mouse_button(&mut app, x, y, 1, true); state_dirty = true; echo_pending_until = Some(Instant::now()); } }
                CtrlReq::MouseDrag(cid,x,y) => { if app.mouse_enabled { app.latest_client_id = Some(cid); remote_mouse_drag(&mut app, x, y); state_dirty = true; echo_pending_until = Some(Instant::now()); } }
                CtrlReq::MouseUp(cid,x,y) => { if app.mouse_enabled { app.latest_client_id = Some(cid); remote_mouse_up(&mut app, x, y); state_dirty = true; echo_pending_until = Some(Instant::now()); } }
                CtrlReq::MouseUpRight(cid,x,y) => { if app.mouse_enabled { app.latest_client_id = Some(cid); remote_mouse_button(&mut app, x, y, 2, false); state_dirty = true; echo_pending_until = Some(Instant::now()); } }
                CtrlReq::MouseUpMiddle(cid,x,y) => { if app.mouse_enabled { app.latest_client_id = Some(cid); remote_mouse_button(&mut app, x, y, 1, false); state_dirty = true; echo_pending_until = Some(Instant::now()); } }
                // #604: a bare pointer move only earns a redraw if it actually
                // reached a pane.  Nothing the server renders depends on the
                // pointer position (border hover highlighting is drawn by the
                // client from its own pointer state), so marking the whole
                // state dirty here pushed a full frame and repainted the entire
                // screen for every pointer sample.  This is the same rule as
                // the PaneMouse arm below, for pointer samples that land
                // outside every pane.
                CtrlReq::MouseMove(cid,x,y) => { if app.mouse_enabled { app.latest_client_id = Some(cid); if remote_mouse_motion(&mut app, x, y) { state_dirty = true; echo_pending_until = Some(Instant::now()); } } }
                CtrlReq::ScrollUp(cid, x, y) => { if app.mouse_enabled { app.latest_client_id = Some(cid); remote_scroll_up(&mut app, x, y); state_dirty = true; echo_pending_until = Some(Instant::now()); } }
                CtrlReq::ScrollDown(cid, x, y) => { if app.mouse_enabled { app.latest_client_id = Some(cid); remote_scroll_down(&mut app, x, y); state_dirty = true; echo_pending_until = Some(Instant::now()); } }
                // #604: `pane-mouse <id> 35 ...` is a bare pointer move.  When
                // the pane never asked for any-event tracking it changes
                // nothing, so it must not push a frame and repaint the client.
                // Measured on this tree with PSMUX_CLIENT_DEBUG=1: sweeping the
                // pointer 60 times across a pane running nvim drove 24 full
                // client redraws, against 0 while idle.  With this gate and the
                // client-side one in client.rs it is 1, the same as idle.
                CtrlReq::PaneMouse(cid, pane_id, button, col, row, press, replay) => { if app.mouse_enabled { app.latest_client_id = Some(cid); let inert = crate::window_ops::pane_mouse_is_inert_motion(&app, pane_id, button); let clock_closed = crate::window_ops::handle_client_pane_mouse(&mut app, pane_id, button, col, row, press, replay); hook_event = if clock_closed { Some("pane-mode-changed") } else { hook_event }; if !inert { state_dirty = true; meta_dirty = true; echo_pending_until = Some(Instant::now()); } } }
                CtrlReq::CopyDragBegin(cid, pane_id, a_col, a_row, c_col, c_row, rect_sel) => { if app.mouse_enabled { app.latest_client_id = Some(cid); copy_drag_begin(&mut app, pane_id, a_col, a_row, c_col, c_row, rect_sel); state_dirty = true; meta_dirty = true; echo_pending_until = Some(Instant::now()); } }
                CtrlReq::StatusWheel(cid, up, mods) => { if app.mouse_enabled { app.latest_client_id = Some(cid); crate::window_ops::handle_status_wheel(&mut app, up, mods); state_dirty = true; meta_dirty = true; } }
                CtrlReq::MouseKey(cid, name, target, col, row, btn) => { if app.mouse_enabled { app.latest_client_id = Some(cid); crate::window_ops::handle_mouse_key(&mut app, &name, &target, col, row, btn); state_dirty = true; meta_dirty = true; } }
                CtrlReq::StatusMouse(cid, ev) => { if app.mouse_enabled { app.latest_client_id = Some(cid); crate::window_ops::handle_status_mouse(&mut app, &ev); state_dirty = true; meta_dirty = true; } }
                CtrlReq::MouseForward(cid, pane_id, btn, col, row, press) => { if app.mouse_enabled { app.latest_client_id = Some(cid); crate::window_ops::forward_mouse_to_pane(&mut app, pane_id, btn, press, Some((col, row))); state_dirty = true; } }
                CtrlReq::SendMouse(cid) => { if app.mouse_enabled { app.latest_client_id = Some(cid); crate::window_ops::send_mouse_event(&mut app); state_dirty = true; meta_dirty = true; } }
                CtrlReq::PaneScroll(cid, pane_id, up, at, mods) => { if app.mouse_enabled { app.latest_client_id = Some(cid); let clock_closed = crate::window_ops::handle_pane_wheel(&mut app, pane_id, up, at, mods); hook_event = if clock_closed { Some("pane-mode-changed") } else { hook_event }; state_dirty = true; meta_dirty = true; echo_pending_until = Some(Instant::now()); } }
                CtrlReq::PaneHWheel(cid, pane_id, right, at, mods) => { if app.mouse_enabled { app.latest_client_id = Some(cid); let clock_closed = crate::window_ops::handle_pane_hwheel(&mut app, pane_id, right, at, mods); hook_event = if clock_closed { Some("pane-mode-changed") } else { hook_event }; state_dirty = true; meta_dirty = true; } }
                CtrlReq::SplitSetSizes(cid, path, sizes) => { if app.mouse_enabled { app.latest_client_id = Some(cid); handle_split_set_sizes(&mut app, &path, &sizes); state_dirty = true; meta_dirty = true; echo_pending_until = Some(Instant::now()); } }
                CtrlReq::SplitResizeDone(cid) => { if app.mouse_enabled { app.latest_client_id = Some(cid); handle_split_resize_done(&mut app); state_dirty = true; meta_dirty = true; } }
                CtrlReq::NextWindow => {
                    if let Some(cmds) = app.hooks.get("before-select-window") { let cmds = cmds.clone(); crate::commands::run_hook_commands(&mut app, &cmds); }
                    if !app.windows.is_empty() { switch_with_copy_save(&mut app, |app| { app.last_window_idx = app.active_idx; app.active_idx = (app.active_idx + 1) % app.windows.len(); }); resize_all_panes(&mut app); } meta_dirty = true; hook_event = Some("after-select-window");
                }
                CtrlReq::PrevWindow => {
                    if let Some(cmds) = app.hooks.get("before-select-window") { let cmds = cmds.clone(); crate::commands::run_hook_commands(&mut app, &cmds); }
                    if !app.windows.is_empty() { switch_with_copy_save(&mut app, |app| { app.last_window_idx = app.active_idx; app.active_idx = (app.active_idx + app.windows.len() - 1) % app.windows.len(); }); resize_all_panes(&mut app); } meta_dirty = true; hook_event = Some("after-select-window");
                }
                CtrlReq::RenameWindow(name) => {
                    if let Some(cmds) = app.hooks.get("before-rename-window") { let cmds = cmds.clone(); crate::commands::run_hook_commands(&mut app, &cmds); }
                    // tmux parity (#552): the argument is a format, expanded
                    // against the target window (cmd-rename-window.c runs it
                    // through format_single_from_target). The temporary -t
                    // focus has already made the target the active window
                    // here, so #{window_name} etc. resolve against it —
                    // enabling idioms like `rename-window '#{b:pane_current_path}'`.
                    let name = expand_format(&name, &app);
                    let name = crate::util::clean_name(&name);
                    let win = &mut app.windows[app.active_idx]; win.name = name; win.manual_rename = true; meta_dirty = true; hook_event = Some("after-rename-window");
                }
                CtrlReq::ListWindows(resp) => { if helpers::propagate_osc_titles(&mut app) { state_dirty = true; } let json = list_windows_json(&app)?; let _ = resp.send(json); }
                CtrlReq::ListWindowsTmux(resp) => { if helpers::propagate_osc_titles(&mut app) { state_dirty = true; } let text = list_windows_tmux(&app); let _ = resp.send(text); }
                CtrlReq::ListWindowsFormat(resp, fmt) => { if helpers::propagate_osc_titles(&mut app) { state_dirty = true; } let text = format_list_windows(&app, &fmt); let _ = resp.send(text); }
                CtrlReq::ListTree(fmt, resp) => {
                    let json = match fmt.as_deref() {
                        Some(fmt) => crate::util::list_tree_rows_json(&app, fmt)?,
                        None => list_tree_json(&app)?,
                    };
                    let _ = resp.send(json);
                }
                CtrlReq::WindowLayout(wid, resp) => {
                    let json = crate::util::window_layout_json(&app, wid)
                        .unwrap_or_else(|_| "{}".to_string());
                    let _ = resp.send(json);
                }
                CtrlReq::WindowDump(wid, format, resp) => {
                    let result = if format == crate::types::WindowDumpFormat::Layout {
                        crate::layout::dump_window_layout_json(&mut app, wid)
                    } else {
                        crate::layout::dump_window_layout(&mut app, wid)
                            .and_then(|layout| {
                                let border_lines =
                                    options::get_option_value(&app, "pane-border-lines");
                                let border_indicators =
                                    crate::pane_border::PaneBorderIndicators::parse(
                                        &options::get_option_value(
                                            &app,
                                            "pane-border-indicators",
                                        ),
                                    )
                                    .map_err(std::io::Error::other)?;
                                let window_index = app.windows
                                    .iter()
                                    .position(|window| window.id == wid)
                                    .ok_or_else(|| std::io::Error::other("window not found"))?;
                                let _async_fmt = crate::format::AsyncFormatGuard::new();
                                let pane_border_style = if app.pane_border_style.is_empty() {
                                    String::new()
                                } else {
                                    crate::format::expand_format_for_window(
                                        &app.pane_border_style,
                                        &app,
                                        window_index,
                                    )
                                };
                                let pane_active_border_style =
                                    if app.pane_active_border_style.is_empty() {
                                        String::new()
                                    } else {
                                        crate::format::expand_format_for_window(
                                            &app.pane_active_border_style,
                                            &app,
                                            window_index,
                                        )
                                    };
                                let floating_pane_focused =
                                    app.windows[window_index].floating_focus.is_some();
                                serde_json::to_string(&crate::types::PreviewWindowState {
                                    layout,
                                    border_lines,
                                    border_indicators,
                                    pane_border_style: Some(pane_border_style),
                                    pane_active_border_style: Some(pane_active_border_style),
                                    floating_pane_focused,
                                })
                                .map_err(std::io::Error::other)
                            })
                    };
                    let json = result.unwrap_or_else(|_| "{}".to_string());
                    let _ = resp.send(json);
                }
                CtrlReq::ToggleSync => { app.sync_input = !app.sync_input; }
                CtrlReq::SetPaneTitle(title) => {
                    let win = &mut app.windows[app.active_idx];
                    if let Some(p) = active_pane_mut(&mut win.root, &win.active_path) {
                        p.title_locked = !title.is_empty();
                        p.title = title;
                    }
                    meta_dirty = true;
                }
                CtrlReq::SetPaneStyle(style) => {
                    // tmux's `-P` sets the pane's window-style and
                    // window-active-style, which the pane is drawn with (#1175).
                    app.pane_style_local = true;
                    let win = &mut app.windows[app.active_idx];
                    if let Some(p) = active_pane_mut(&mut win.root, &win.active_path) {
                        crate::pane_style::select_pane_style(p, &style);
                    }
                    meta_dirty = true;
                }
                CtrlReq::SetPaneAttrs { title, style } => {
                    // select-pane -T/-P (#592): runs under a temporary -t
                    // focus, so "active pane" here is the target. Both
                    // attributes apply in this single request; the temp
                    // focus restores right after it.
                    app.pane_style_local |= style.is_some();
                    let win = &mut app.windows[app.active_idx];
                    if let Some(p) = active_pane_mut(&mut win.root, &win.active_path) {
                        if let Some(t) = title {
                            p.title_locked = !t.is_empty();
                            p.title = t;
                        }
                        if let Some(s) = style {
                            crate::pane_style::select_pane_style(p, &s);
                        }
                    }
                    meta_dirty = true;
                }
                CtrlReq::SendBytes(bytes) => {
                    send_bytes_to_active(&mut app, &bytes)?;
                }
                CtrlReq::SendKeys(keys, literal) => {
                    // #828: tmux's send-keys hands its keys to the target
                    // pane (`window_pane_key`, window.c), and a popup, menu
                    // or confirm prompt belongs to a client, which only that
                    // client's own keystrokes reach (server_client_handle_key).
                    // So a send-keys aimed at a window or pane goes past the
                    // overlay to the pane, and the overlay stays open.  An
                    // untargeted or session-only send-keys still drives the
                    // overlay, as psmux scripts have long relied on (closing
                    // a popup with `send-keys Escape`).
                    let overlay = if names_pane && matches!(app.mode,
                        Mode::PopupMode { .. } | Mode::MenuMode { .. } | Mode::ConfirmMode { .. })
                    {
                        Some(std::mem::replace(&mut app.mode, Mode::Passthrough))
                    } else {
                        None
                    };
                    let in_copy = app.mode.in_copy();
                    if in_copy {
                        // In copy/search mode — route through mode-aware handlers
                        if literal {
                            send_text_to_active(&mut app, &keys.join(""))?;
                        } else {
                            // #490: `keys` holds the send-keys arguments as
                            // separate tokens. Match each WHOLE token as a
                            // named key or send it verbatim — never split a
                            // token on whitespace, which destroyed spacing
                            // inside quoted arguments.
                            let parts: Vec<&str> = keys.iter().map(|s| s.as_str()).collect();
                            for key in parts.iter() {
                                // A user key (UserN, crate::user_keys) sends nothing to the pane
                                // (input-keys.c:676).
                                if crate::user_keys::parse(key).is_some() { continue; }
                                let key_upper = key.to_uppercase();
                                let normalized = match key_upper.as_str() {
                                    "ENTER" => "enter",
                                    "TAB" => "tab",
                                    "BTAB" | "BACKTAB" => "btab",
                                    "ESCAPE" | "ESC" => "esc",
                                    "SPACE" => "space",
                                    "BSPACE" | "BACKSPACE" => "backspace",
                                    "UP" => "up",
                                    "DOWN" => "down",
                                    "RIGHT" => "right",
                                    "LEFT" => "left",
                                    "HOME" => "home",
                                    "END" => "end",
                                    "PAGEUP" | "PPAGE" => "pageup",
                                    "PAGEDOWN" | "NPAGE" => "pagedown",
                                    "DELETE" | "DC" => "delete",
                                    "INSERT" | "IC" => "insert",
                                    _ => "",
                                };
                                if !normalized.is_empty() {
                                    send_key_to_active(&mut app, normalized)?;
                                } else if key_upper.starts_with("C-") || key_upper.starts_with("M-") || (key_upper.starts_with("F") && key_upper.len() >= 2 && key_upper[1..].chars().all(|c| c.is_ascii_digit())) {
                                    send_key_to_active(&mut app, &key.to_lowercase())?;
                                } else {
                                    // Plain text char — route through send_text_to_active (handles copy mode chars)
                                    send_text_to_active(&mut app, key)?;
                                }
                            }
                        }
                    } else if literal {
                        send_text_to_active(&mut app, &keys.join(""))?;
                    } else {
                        // #490: `keys` holds the send-keys arguments as
                        // separate tokens. A token either matches a named key
                        // in its entirety or is typed verbatim with its
                        // whitespace intact; a single separator space is
                        // still inserted between adjacent PLAIN tokens for
                        // backward compatibility with multi word scripts
                        // (strict tmux would concatenate them).
                        let parts: Vec<&str> = keys.iter().map(|s| s.as_str()).collect();
                        for (i, key) in parts.iter().enumerate() {
                            // A user key (UserN, crate::user_keys) sends nothing to the pane
                            // (input-keys.c:676), as tmux's send-keys User0 does.
                            if crate::user_keys::parse(key).is_some() { continue; }
                            let key_upper = key.to_uppercase();
                            let _is_special = matches!(key_upper.as_str(), 
                                "ENTER" | "TAB" | "BTAB" | "BACKTAB" | "ESCAPE" | "ESC" | "SPACE" | "BSPACE" | "BACKSPACE" |
                                "UP" | "DOWN" | "RIGHT" | "LEFT" | "HOME" | "END" |
                                "PAGEUP" | "PPAGE" | "PAGEDOWN" | "NPAGE" | "DELETE" | "DC" | "INSERT" | "IC" |
                                "F1" | "F2" | "F3" | "F4" | "F5" | "F6" | "F7" | "F8" | "F9" | "F10" | "F11" | "F12"
                            ) || key_upper.starts_with("C-") || key_upper.starts_with("M-") || key_upper.starts_with("S-");

                            // Named Enter shares the interactive pane transport. Keep
                            // overlays on their existing mode-aware path and -l literal.
                            if matches!(app.mode, Mode::Passthrough)
                                && crate::input::enter_key_modifiers(key).is_some()
                            {
                                send_key_to_active(&mut app, key)?;
                                continue;
                            }

                            // Issue #860: a pane in an extended key mode gets
                            // tmux's extended form of a modified key
                            // (input-keys.c input_key) instead of the legacy
                            // byte or record the arms below write.
                            if key_upper.starts_with("C-") || key_upper.starts_with("M-") || key_upper.starts_with("S-")
                                || key_upper == "BTAB" || key_upper == "BACKTAB"
                            {
                                if let Some(bytes) = crate::input::active_extended_named_key_bytes(&mut app, key) {
                                    send_text_to_active(&mut app, &String::from_utf8_lossy(&bytes))?;
                                    continue;
                                }
                            }

                            // Issue #1095: on a host without win32 input mode a
                            // record reader gets the keys whose legacy byte
                            // that host turns into another key as their record.
                            #[cfg(windows)]
                            if matches!(app.mode, Mode::Passthrough)
                                && crate::input::write_key_record_to_active(&mut app, key)
                            {
                                continue;
                            }

                            // tmux reads modifiers in any order and case
                            // (key-string.c key_string_get_modifiers); the arms
                            // below match fixed prefixes, so a modified
                            // character key is respelled first: `M-C-a` wrote
                            // ESC C, `C-S-a` Ctrl+S, `M-Space` ESC S.
                            let canon = crate::input::canonical_modified_char_name(key);
                            let key: &str = canon.as_deref().unwrap_or(key);
                            let key_upper = key.to_uppercase();

                            match key_upper.as_str() {
                                // tmux input_key_vt10x: the meta prefix, then
                                // Space (0x20) or, with Ctrl, NUL
                                // (standard_map).  Escape takes the meta prefix
                                // too (#766).  Checked before the generic C-M-
                                // and M- arms, which would read the `S` or `E`.
                                "M-SPACE" => send_text_to_active(&mut app, "\x1b ")?,
                                "C-M-SPACE" => send_text_to_active(&mut app, "\x1b\x00")?,
                                "M-ESCAPE" => send_text_to_active(&mut app, "\x1b\x1b")?,
                                "ENTER" => send_text_to_active(&mut app, "\r")?,
                                "TAB" => send_text_to_active(&mut app, "\t")?,
                                "BTAB" | "BACKTAB" => send_text_to_active(&mut app, "\x1b[Z")?,
                                "ESCAPE" | "ESC" => send_text_to_active(&mut app, "\x1b")?,
                                "SPACE" => send_text_to_active(&mut app, " ")?,
                                "BSPACE" | "BACKSPACE" => send_text_to_active(&mut app, "\x7f")?,
                                // DECCKM app-cursor mode: SS3, not CSI (see crate::input::csi_cursor_to_ss3).
                                "UP" => send_key_to_active(&mut app, "up")?,
                                "DOWN" => send_key_to_active(&mut app, "down")?,
                                "RIGHT" => send_key_to_active(&mut app, "right")?,
                                "LEFT" => send_key_to_active(&mut app, "left")?,
                                "HOME" => send_key_to_active(&mut app, "home")?,
                                "END" => send_key_to_active(&mut app, "end")?,
                                "PAGEUP" | "PPAGE" => send_text_to_active(&mut app, "\x1b[5~")?,
                                "PAGEDOWN" | "NPAGE" => send_text_to_active(&mut app, "\x1b[6~")?,
                                "DELETE" | "DC" => send_text_to_active(&mut app, "\x1b[3~")?,
                                "INSERT" | "IC" => send_text_to_active(&mut app, "\x1b[2~")?,
                                "F1" => send_text_to_active(&mut app, "\x1bOP")?,
                                "F2" => send_text_to_active(&mut app, "\x1bOQ")?,
                                "F3" => send_text_to_active(&mut app, "\x1bOR")?,
                                "F4" => send_text_to_active(&mut app, "\x1bOS")?,
                                "F5" => send_text_to_active(&mut app, "\x1b[15~")?,
                                "F6" => send_text_to_active(&mut app, "\x1b[17~")?,
                                "F7" => send_text_to_active(&mut app, "\x1b[18~")?,
                                "F8" => send_text_to_active(&mut app, "\x1b[19~")?,
                                "F9" => send_text_to_active(&mut app, "\x1b[20~")?,
                                "F10" => send_text_to_active(&mut app, "\x1b[21~")?,
                                "F11" => send_text_to_active(&mut app, "\x1b[23~")?,
                                "F12" => send_text_to_active(&mut app, "\x1b[24~")?,
                                // Modifier + special key combos (C-Left, S-Right, C-M-Up, etc.)
                                // must be checked BEFORE the generic C-x / M-x single-char handlers.
                                s if crate::input::parse_modified_special_key(s).is_some() => {
                                    let seq = crate::input::parse_modified_special_key(s).unwrap();
                                    send_text_to_active(&mut app, &seq)?;
                                }
                                s if s.starts_with("C-M-") || s.starts_with("C-m-") => {
                                    if let Some(c) = key.chars().nth(4) {
                                        if let Some(ctrl) = crate::input::ctrl_char_send_keys_byte(c) {
                                            send_text_to_active(&mut app, &format!("\x1b{}", ctrl as char))?;
                                        }
                                    }
                                }
                                // Ctrl+Shift+<punctuation/digit> that collapses to a single
                                // C0 byte, e.g. Ctrl+/ delivered by ConPTY terminals
                                // (Alacritty, WezTerm) as "C-S--" (VK_OEM_MINUS + Ctrl +
                                // Shift).  It must reach the child as 0x1f (^_), matching
                                // Ctrl+_ and tmux, so neovim's Ctrl+/ comment toggle fires
                                // (issue #394).  This MUST precede the generic C- arm below,
                                // whose nth(2) extraction would otherwise read the 'S' and
                                // mis-send Ctrl+S.
                                s if (s.starts_with("C-S-") || s.starts_with("C-s-"))
                                    && s.chars().count() == 5
                                    && s.chars().nth(4).map_or(false, |c| !c.is_ascii_alphabetic()) =>
                                {
                                    if let Some(c) = s.chars().nth(4) {
                                        // Issue #623: Ctrl+Shift+<digit> (Far's folder
                                        // shortcuts) has no VT encoding either.
                                        #[cfg(windows)]
                                        let handled = match ctrl_key_record_seq_for_active(&mut app, c, true) {
                                            Some(seq) => {
                                                send_text_to_active(&mut app, &seq)?;
                                                crate::input::mark_win32_input_latched(&mut app);
                                                true
                                            }
                                            None => false,
                                        };
                                        #[cfg(not(windows))]
                                        let handled = false;
                                        if !handled {
                                            if let Some(ctrl) = crate::input::ctrl_char_send_keys_byte(c) {
                                                send_text_to_active(&mut app, &String::from(ctrl as char))?;
                                            }
                                        }
                                    }
                                }
                                // Ctrl+Space by name: a space cannot survive as the
                                // third character of "C-x" on a whitespace split
                                // command line, and the generic C- arm below would read
                                // the 'S' of "C-Space" and send Ctrl+S.  tmux byte: NUL.
                                // This match is on `key_upper`, so the only spelling
                                // that can ever arrive is "C-SPACE"; the mixed case
                                // forms alone never matched and `send-keys C-Space`
                                // wrote 0x13, an XOFF (issue #860).
                                "C-SPACE" => {
                                    #[cfg(windows)]
                                    let handled = match ctrl_key_record_seq_for_active(&mut app, ' ', false) {
                                        Some(seq) => {
                                            send_text_to_active(&mut app, &seq)?;
                                            crate::input::mark_win32_input_latched(&mut app);
                                            true
                                        }
                                        None => false,
                                    };
                                    #[cfg(not(windows))]
                                    let handled = false;
                                    if !handled {
                                        send_text_to_active(&mut app, "\x00")?;
                                    }
                                }
                                s if s.starts_with("C-") => {
                                    if let Some(c) = s.chars().nth(2) {
                                        let Some(ctrl) = crate::input::ctrl_char_send_keys_byte(c) else { continue };
                                        // On Windows with Win32 input mode, write the key as
                                        // a Win32 input mode escape sequence so ConPTY generates
                                        // a proper KEY_EVENT with VK + LEFT_CTRL_PRESSED (#305).
                                        #[cfg(windows)]
                                        {
                                            if c.is_ascii_alphabetic() {
                                                // Keep Ctrl+C on the legacy interrupt path:
                                                // raw 0x03 + the interrupt router. The router
                                                // runs BEFORE the byte: when it decides "raw
                                                // 0x03 only" it may strip PROCESSED_INPUT from
                                                // the pane console so conhost delivers the byte
                                                // as input instead of converting it into a
                                                // console-wide CTRL_C_EVENT that aborts a
                                                // booting WSL launch (#579).
                                                if ctrl == 0x03 {
                                                    // Issue #1156: in plain pane input the router may hand
                                                    // back a press that waits for conhost's own CTRL_C_EVENT
                                                    // from the byte (it holds the console lock meanwhile, so
                                                    // only that mode, where writing the byte takes no lock).
                                                    let verify = matches!(app.mode, Mode::Passthrough);
                                                    let mut press = None;
                                                    if let Some(win) = app.windows.get_mut(app.active_idx) {
                                                        // The console signal bypasses the pane
                                                        // writer, so it needs the input-off gate
                                                        // send_text_to_active applies to the byte.
                                                        if let Some(p) = active_pane_mut(&mut win.root, &win.active_path).filter(|p| p.accepts_input()) {
                                                            if p.child_pid.is_none() {
                                                                p.child_pid = crate::platform::mouse_inject::get_child_pid(&*p.child);
                                                            }
                                                            if let Some(pid) = p.child_pid {
                                                                let pr = crate::platform::mouse_inject::send_ctrl_c_event(pid, false);
                                                                if verify { press = Some(pr); }
                                                            }
                                                        }
                                                    }
                                                    send_text_to_active(&mut app, &String::from(ctrl as char))?;
                                                    if let Some(press) = press { press.byte_written(); }
                                                } else if !crate::input::active_pane_host_parses_win32_input(&mut app) {
                                                    // Issue #845: this pane's console host
                                                    // predates win32 input mode (it never
                                                    // asked for ?9001h) and would drop or
                                                    // print the record, so the key goes as
                                                    // tmux's control byte.
                                                    send_text_to_active(&mut app, &String::from(ctrl as char))?;
                                                } else {
                                                    let seq = crate::input::ctrl_letter_win32_seq(c)
                                                        .unwrap_or_else(|| String::from(ctrl as char));
                                                    send_text_to_active(&mut app, &seq)?;
                                                    // Writing this LATCHES the receiving ConPTY into
                                                    // win32 input mode for good: conhost stops
                                                    // dispatching a dangling ESC as the Escape key,
                                                    // so every later bare 0x1b would vanish (#588).
                                                    // Remember it, so a lone Escape is written in
                                                    // win32 form too from here on.
                                                    crate::input::mark_win32_input_latched(&mut app);
                                                }
                                            } else if let Some(seq) =
                                                ctrl_key_record_seq_for_active(&mut app, c, false)
                                            {
                                                // Issue #623: Ctrl+<digit> has no VT
                                                // encoding at all, so a record reading
                                                // pane (Far Manager) was handed the
                                                // bare digit and could not tell it from
                                                // an unmodified keypress.
                                                send_text_to_active(&mut app, &seq)?;
                                                crate::input::mark_win32_input_latched(&mut app);
                                            } else {
                                                send_text_to_active(&mut app, &String::from(ctrl as char))?;
                                            }
                                        }
                                        #[cfg(not(windows))]
                                        send_text_to_active(&mut app, &String::from(ctrl as char))?;
                                    }
                                }
                                s if s.starts_with("M-") => {
                                    if let Some(c) = key.chars().nth(2) {
                                        send_text_to_active(&mut app, &format!("\x1b{}", c))?;
                                    }
                                }
                                _ => {
                                    // Plain token: typed VERBATIM (#490 — the
                                    // token's own whitespace is untouched).
                                    // Keep the historical single separator
                                    // space between two adjacent plain tokens
                                    // so existing multi word scripts like
                                    // `send-keys echo hi Enter` keep working.
                                    send_text_to_active(&mut app, key)?;
                                    if i + 1 < parts.len() {
                                        let next_upper = parts[i + 1].to_uppercase();
                                        let next_is_special = (matches!(app.mode, Mode::Passthrough)
                                            && crate::input::enter_key_modifiers(parts[i + 1]).is_some())
                                            || matches!(next_upper.as_str(),
                                            "ENTER" | "TAB" | "BTAB" | "BACKTAB" | "ESCAPE" | "ESC" | "SPACE" | "BSPACE" | "BACKSPACE" |
                                            "UP" | "DOWN" | "RIGHT" | "LEFT" | "HOME" | "END" |
                                            "PAGEUP" | "PPAGE" | "PAGEDOWN" | "NPAGE" | "DELETE" | "DC" | "INSERT" | "IC" |
                                            "F1" | "F2" | "F3" | "F4" | "F5" | "F6" | "F7" | "F8" | "F9" | "F10" | "F11" | "F12"
                                        ) || next_upper.starts_with("C-") || next_upper.starts_with("M-") || next_upper.starts_with("S-");
                                        if !next_is_special {
                                            send_text_to_active(&mut app, " ")?;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    echo_pending_until = Some(Instant::now());
                    if let Some(m) = overlay {
                        app.mode = m;
                    }
                }
                CtrlReq::SendKeysX(cmd) => {
                    // A copy-mode key binding's `send-keys -X` (queued by
                    // input::run_copy_mode_binding, so the pane is in copy mode).
                    let _ = run_send_keys_x(&mut app, &cmd, 1);
                }
                CtrlReq::SendKeysXRun { cmd, count, resp } => {
                    let outcome = run_send_keys_x(&mut app, &cmd, count);
                    if let Some(resp) = resp { let _ = resp.send(outcome); }
                }
                CtrlReq::SetPaneInputOff { target, off, last, resp } => {
                    // select-pane -d / -e.  No hook: tmux returns from
                    // cmd-select-pane.c right after flipping the flag, before
                    // the activation that fires `after-select-pane`.
                    let outcome = set_pane_input_off(&mut app, target.as_ref(), off, last);
                    match resp {
                        Some(r) => { let _ = r.send(outcome); }
                        None => {
                            if let Err(e) = outcome {
                                app.status_message = Some((e, Instant::now(), None));
                            }
                        }
                    }
                    // `#{pane_input_off}` may be on the status line.
                    meta_dirty = true;
                    state_dirty = true;
                }
                CtrlReq::SelectPane(dir, keep_zoom) => {
                    if let Some(cmds) = app.hooks.get("before-select-pane") { let cmds = cmds.clone(); crate::commands::run_hook_commands(&mut app, &cmds); }
                    let _pane_before = active_pane_identity(&app);
                    // Auto-unzoom when navigating to another pane (tmux behavior).
                    // For directional nav: unzoom first so compute_rects uses
                    // real geometry, then re-zoom only if focus didn't change.
                    // For other cases: only unzoom if focus actually changes.
                    // (fixes #46)
                    match dir.as_str() {
                        "U" | "D" | "L" | "R" => {
                            let focus_dir = match dir.as_str() {
                                "U" => FocusDir::Up, "D" => FocusDir::Down,
                                "L" => FocusDir::Left, _ => FocusDir::Right,
                            };
                            if keep_zoom {
                                let old_path = app.windows[app.active_idx].active_path.clone();
                                switch_with_copy_save(&mut app, |app| {
                                    move_focus_preserving_zoom(app, focus_dir);
                                });
                                if app.windows[app.active_idx].active_path != old_path {
                                    app.last_pane_path = old_path;
                                }
                            } else {
                                let was_zoomed = unzoom_if_zoomed(&mut app);
                                if was_zoomed {
                                // Zoom-aware: check direct neighbor or wrap target (tmux parity: unzoom+wrap).
                                let win = &app.windows[app.active_idx];
                                let mut rects: Vec<(Vec<usize>, ratatui::layout::Rect)> = Vec::new();
                                crate::tree::compute_rects(&win.root, app.last_window_area, &mut rects);
                                let active_idx = rects.iter().position(|(path, _)| *path == win.active_path);
                                let has_target = 
                                    if let Some(ai) = active_idx {
                                        let (_, arect) = &rects[ai];
                                        find_best_pane_in_direction(&rects, ai, arect, focus_dir, &[], &[])
                                            .or_else(|| find_wrap_target(&rects, ai, arect, focus_dir, &[], &[]))
                                            .is_some()
                                    } else { false };
                                    if has_target {
                                        let old_path = app.windows[app.active_idx].active_path.clone();
                                        switch_with_copy_save(&mut app, |app| {
                                            move_focus(app, focus_dir);
                                        });
                                        app.last_pane_path = old_path;
                                    } else {
                                        // No reachable pane (single-pane window) — re-zoom
                                        toggle_zoom(&mut app);
                                    }
                                } else {
                                    let old_path = app.windows[app.active_idx].active_path.clone();
                                    switch_with_copy_save(&mut app, |app| {
                                        move_focus(app, focus_dir);
                                    });
                                    if app.windows[app.active_idx].active_path != old_path {
                                        app.last_pane_path = old_path;
                                    }
                                }
                            }
                        }
                        "last" => {
                            // select-pane -l: switch to last active pane.  The
                            // target (and the `no last pane` refusal) is
                            // decided in one place, `last_pane_path`, which is
                            // tmux's cmd-select-pane.c:165-177; the request
                            // that carries the diagnostic to the caller is
                            // `CtrlReq::LastPane` (#693 item 5).
                            let old_path = app.windows[app.active_idx].active_path.clone();
                            let target = last_pane_path(&app);
                            switch_with_copy_save(&mut app, |app| {
                                if let Some(t) = target {
                                    let win = &mut app.windows[app.active_idx];
                                    let tmp = win.active_path.clone();
                                    win.active_path = t;
                                    app.last_pane_path = tmp;
                                }
                            });
                            if app.windows[app.active_idx].active_path != old_path {
                                // Update MRU for the newly focused pane
                                let win = &mut app.windows[app.active_idx];
                                if let Some(pid) = get_active_pane_id(&win.root, &win.active_path) {
                                    crate::tree::touch_mru(&mut win.pane_mru, pid);
                                }
                                unzoom_if_zoomed(&mut app);
                            }
                        }
                        "mark" => {
                            // select-pane -m: mark the current pane
                            let win = &app.windows[app.active_idx];
                            if let Some(pid) = get_active_pane_id(&win.root, &win.active_path) {
                                app.marked_pane = Some((app.active_idx, pid));
                            }
                        }
                        "next" => {
                            // select-pane next: cycle to next pane (like Prefix+o / tmux -t :.+)
                            let old_path = app.windows[app.active_idx].active_path.clone();
                            switch_with_copy_save(&mut app, |app| {
                                let win = &app.windows[app.active_idx];
                                let mut pane_paths = Vec::new();
                                let mut path = Vec::new();
                                collect_pane_paths_server(&win.root, &mut path, &mut pane_paths);
                                if let Some(cur) = pane_paths.iter().position(|p| *p == win.active_path) {
                                    let next = (cur + 1) % pane_paths.len();
                                    let new_path = pane_paths[next].clone();
                                    let win = &mut app.windows[app.active_idx];
                                    app.last_pane_path = win.active_path.clone();
                                    win.active_path = new_path;
                                }
                            });
                            if app.windows[app.active_idx].active_path != old_path {
                                let win = &mut app.windows[app.active_idx];
                                if let Some(pid) = get_active_pane_id(&win.root, &win.active_path) {
                                    crate::tree::touch_mru(&mut win.pane_mru, pid);
                                }
                                unzoom_if_zoomed(&mut app);
                            }
                        }
                        "prev" => {
                            // select-pane prev: cycle to previous pane (tmux -t :.-)
                            let old_path = app.windows[app.active_idx].active_path.clone();
                            switch_with_copy_save(&mut app, |app| {
                                let win = &app.windows[app.active_idx];
                                let mut pane_paths = Vec::new();
                                let mut path = Vec::new();
                                collect_pane_paths_server(&win.root, &mut path, &mut pane_paths);
                                if let Some(cur) = pane_paths.iter().position(|p| *p == win.active_path) {
                                    let prev = (cur + pane_paths.len() - 1) % pane_paths.len();
                                    let new_path = pane_paths[prev].clone();
                                    let win = &mut app.windows[app.active_idx];
                                    app.last_pane_path = win.active_path.clone();
                                    win.active_path = new_path;
                                }
                            });
                            if app.windows[app.active_idx].active_path != old_path {
                                let win = &mut app.windows[app.active_idx];
                                if let Some(pid) = get_active_pane_id(&win.root, &win.active_path) {
                                    crate::tree::touch_mru(&mut win.pane_mru, pid);
                                }
                                unzoom_if_zoomed(&mut app);
                            }
                        }
                        "unmark" => {
                            // select-pane -M: clear the marked pane
                            app.marked_pane = None;
                        }
                        _ => {}
                    }
                    meta_dirty = true;
                    // tmux fires `after-select-pane` from the activation at
                    // cmd-select-pane.c:276, which line :269 skips when the
                    // pane did not move; `-m` and `-M` return earlier still
                    // (cmd-select-pane.c:100) and never reach it, and neither
                    // do `-e` and `-d` (:180), which are not this request at
                    // all but `CtrlReq::SetPaneInputOff`.
                    if active_pane_identity(&app) != _pane_before {
                        note_pane_focus_change(&app, &mut notify_events);
                        hook_event = Some("after-select-pane");
                    }
                }
                CtrlReq::SelectWindow(idx) => {
                    if let Some(cmds) = app.hooks.get("before-select-window") { let cmds = cmds.clone(); crate::commands::run_hook_commands(&mut app, &cmds); }
                    if let Some(internal_idx) = app.win_pos(idx) {
                        if internal_idx != app.active_idx {
                            switch_with_copy_save(&mut app, |app| {
                                app.last_window_idx = app.active_idx;
                                app.active_idx = internal_idx;
                            });
                            // Clear activity/bell/silence flags on the newly
                            // focused window.  This request is now the only one
                            // a `select-window -t <index>` sends (#690), so the
                            // clearing FocusWindow used to do has to happen
                            // here or a selected window would keep its alert.
                            if let Some(win) = app.windows.get_mut(internal_idx) {
                                win.activity_flag = false;
                                win.bell_flag = false;
                                win.silence_flag = false;
                            }
                            resize_all_panes(&mut app);
                        }
                    }
                    meta_dirty = true;
                    hook_event = Some("after-select-window");
                }
                CtrlReq::ListPanes(resp) => {
                    if helpers::propagate_osc_titles(&mut app) { state_dirty = true; }
                    let mut output = String::new();
                    let win = &app.windows[app.active_idx];
                    fn collect_panes(node: &Node, panes: &mut Vec<(usize, u16, u16, vt100::MouseProtocolMode, vt100::MouseProtocolEncoding, bool, usize, usize)>) {
                        match node {
                            Node::Leaf(p) => {
                                let (mode, enc, alt, hist_rows, hist_bytes) = match p.term.lock() {
                                    Ok(term) => {
                                        let screen = term.screen();
                                        (screen.mouse_protocol_mode(), screen.mouse_protocol_encoding(), screen.alternate_screen(), screen.scrollback_filled(), screen.history_bytes())
                                    }
                                    Err(_) => {
                                        // Mutex poisoned — reader thread panicked.  Use safe defaults.
                                        (vt100::MouseProtocolMode::None, vt100::MouseProtocolEncoding::Default, false, 0, 0)
                                    }
                                };
                                panes.push((p.id, p.last_cols, p.last_rows, mode, enc, alt, hist_rows, hist_bytes));
                            }
                            Node::Split { children, .. } => {
                                for c in children { collect_panes(c, panes); }
                            }
                        }
                    }
                    let mut panes = Vec::new();
                    collect_panes(&win.root, &mut panes);
                    // A focused floating pane is the active pane (tmux makes it
                    // w->active), so the tiled pane behind it is not (#767).
                    let focused_float = win.floating_focus.filter(|fi| *fi < win.floating.len());
                    let active_pane_id = match focused_float {
                        Some(fi) => Some(win.floating[fi].id),
                        None => crate::tree::get_active_pane_id(&win.root, &win.active_path),
                    };
                    let tiled_count = panes.len();
                    for (pos, (id, cols, rows, _mode, _enc, _alt, hist_rows, hist_bytes)) in panes.iter().enumerate() {
                        let idx = pos + app.pane_base_index_of(app.active_idx);
                        let active_marker = if active_pane_id == Some(*id) { " (active)" } else { "" };
                        // The rows retained and the bytes they cost, like tmux.
                        // Both used to be faked (the limit, and a literal 0),
                        // which hid the scrollback growth behind issue #641.
                        output.push_str(&format!("{}: [{}x{}] [history {}/{}, {} bytes] %{}{}\n", idx, cols, rows, hist_rows, app.history_limit, hist_bytes, id, active_marker));
                    }
                    // Floating panes follow the tiled ones, in tmux's own
                    // default line: cmd-list-panes.c adds
                    // `#{?pane_floating_flag, #{pane_x},#{pane_y},#{pane_z}}`
                    // inside the size brackets (#767). They were not listed.
                    let nfloat = win.floating.len();
                    for (fi, fp) in win.floating.iter().enumerate() {
                        let idx = tiled_count + fi + app.pane_base_index_of(app.active_idx);
                        let (hist_rows, hist_bytes) = match fp.pane.term.lock() {
                            Ok(term) => (term.screen().scrollback_filled(), term.screen().history_bytes()),
                            Err(_) => (0, 0),
                        };
                        let (ox, oy) = if fp.border == "none" { (fp.x, fp.y) } else { (fp.x + 1, fp.y + 1) };
                        let px = win.area.x + ox;
                        let py = win.area.y + oy;
                        let pz = nfloat - 1 - fi;
                        let active_marker = if active_pane_id == Some(fp.id) { " (active)" } else { "" };
                        output.push_str(&format!("{}: [{}x{} {},{},{}] [history {}/{}, {} bytes] %{}{}\n",
                            idx, fp.pane.last_cols, fp.pane.last_rows, px, py, pz,
                            hist_rows, app.history_limit, hist_bytes, fp.id, active_marker));
                    }
                    let _ = resp.send(output);
                }
                CtrlReq::ListPanesFormat(resp, fmt) => {
                    if helpers::propagate_osc_titles(&mut app) { state_dirty = true; }
                    let text = format_list_panes(&app, &fmt, app.active_idx);
                    let _ = resp.send(text);
                }
                CtrlReq::ListAllPanes(resp) => {
                    let mut output = String::new();
                    fn collect_all_panes(node: &Node, panes: &mut Vec<(usize, u16, u16)>) {
                        match node {
                            Node::Leaf(p) => { panes.push((p.id, p.last_cols, p.last_rows)); }
                            Node::Split { children, .. } => { for c in children { collect_all_panes(c, panes); } }
                        }
                    }
                    for (wi, win) in app.windows.iter().enumerate() {
                        let mut panes = Vec::new();
                        collect_all_panes(&win.root, &mut panes);
                        // Floating panes are panes of the window too (#767).
                        panes.extend(win.floating.iter().map(|fp| (fp.id, fp.pane.last_cols, fp.pane.last_rows)));
                        for (id, cols, rows) in panes {
                            output.push_str(&format!("{}:{}: %{} [{}x{}]\n", app.session_name, app.win_display_index(wi), id, cols, rows));
                        }
                    }
                    let _ = resp.send(output);
                }
                CtrlReq::ListAllPanesFormat(resp, fmt) => {
                    let mut lines = Vec::new();
                    for wi in 0..app.windows.len() {
                        lines.push(format_list_panes(&app, &fmt, wi));
                    }
                    let _ = resp.send(lines.join("\n"));
                }
                CtrlReq::KillWindow => {
                    let active = app.active_idx;
                    kill_window_at(&mut app, active);
                    // Killing a window changes the active window and the window
                    // list, so resize the now-active window's panes and force a
                    // status-bar/window-list rebuild + push to attached clients.
                    // Without meta_dirty the cached window tabs stay stale and
                    // without state_dirty the no-change fast path skips the frame,
                    // leaving the bottom bar showing the killed window until the
                    // next input (issue #359). Mirrors every other structural
                    // mutation (new-window, kill-pane, select-window) and tmux's
                    // server_kill_window -> server_redraw_session_group.
                    resize_all_panes(&mut app);
                    meta_dirty = true;
                    state_dirty = true;
                    // A killed window leaves the session's window list, which
                    // is what tmux calls unlinking: session.c:349
                    // `session_detach` fires window-unlinked before it removes
                    // the winlink (issue #691).
                    notify_events.push("window-unlinked");
                    hook_event = Some("window-closed");
                }
                CtrlReq::KillWindowTarget { win, win_is_id, name, all, resp } => {
                    // Resolve the target here, on live state. An unresolvable
                    // target must be an error, never a fallback to the active
                    // window: the old temp-focus-then-kill dance silently
                    // no-opped the focus on a bad name/index/@id and then
                    // killed whatever was focused (session death when it was
                    // the last window). tmux: "can't find window: X", kills
                    // nothing, exit 1.
                    let resolved = if let Some(w) = win {
                        if win_is_id {
                            app.windows.iter().position(|x| x.id == w)
                        } else {
                            app.win_pos(w)
                        }
                    } else if let Some(ref n) = name {
                        app.windows.iter().position(|x| x.name == *n)
                    } else {
                        Some(app.active_idx)
                    };
                    match resolved {
                        Some(pos) if all => {
                            // tmux cmd_kill_window_all: every window but the
                            // target goes, and a lone window is left alone.
                            let killed = crate::commands::kill_windows_except(&mut app, pos);
                            if killed > 0 {
                                resize_all_panes(&mut app);
                                meta_dirty = true;
                                state_dirty = true;
                                for _ in 0..killed { notify_events.push("window-unlinked"); }
                                hook_event = Some("window-closed");
                            }
                            let _ = resp.send(Ok(()));
                        }
                        Some(pos) => {
                            kill_window_at(&mut app, pos);
                            resize_all_panes(&mut app);
                            meta_dirty = true;
                            state_dirty = true;
                            notify_events.push("window-unlinked");
                            hook_event = Some("window-closed");
                            let _ = resp.send(Ok(()));
                        }
                        None => {
                            let spec = if let Some(w) = win {
                                if win_is_id { format!("@{}", w) } else { w.to_string() }
                            } else {
                                name.clone().unwrap_or_default()
                            };
                            let msg = format!("can't find window: {}", spec);
                            // Surface in the status bar for attached clients,
                            // same convention as join-pane (#437).
                            app.status_message = Some((msg.clone(), Instant::now(), None));
                            state_dirty = true;
                            let _ = resp.send(Err(msg));
                        }
                    }
                }
                CtrlReq::KillSession => {
                    // Fire session-closed hook before cleanup
                    if let Some(cmds) = app.hooks.get("session-closed") { let cmds = cmds.clone(); crate::commands::run_hook_commands(&mut app, &cmds); }
                    // A pane joined into another session belongs to that
                    // session now (tmux): end this session, keep hosting it.
                    if !app.forwarded_panes.is_empty() {
                        crate::cross_session_server::become_forward_host(&mut app, session_guard.take());
                    }
                    // Remove port/key/sid files FIRST so clients see the session
                    // as gone immediately, then kill processes.
                    let regpath = crate::paths::port_file(&app.port_file_base());
                    let keypath = crate::paths::key_file(&app.port_file_base());
                    let _ = std::fs::remove_file(&regpath);
                    let _ = std::fs::remove_file(&keypath);
                    crate::session::remove_session_id_file(&app.port_file_base());
                    release_session_name(&mut session_guard);
                    // A control client of a destroyed session gets a bare
                    // `%exit` (tmux server_destroy_session sets CLIENT_EXIT,
                    // MSG_EXIT carries no message: client.c:416-421), not a
                    // dropped connection read as `server exited unexpectedly`
                    // (#825). The DETACH wait below gives the writers time to
                    // send it.
                    if !app.control_clients.is_empty() {
                        control::emit_notification(
                            &app,
                            crate::types::ControlNotification::Exit { reason: None },
                        );
                    }
                    // The wait is for writer threads to flush DETACH and
                    // `%exit`; with no client to flush to it was 50 ms of
                    // nothing on every scripted kill-session.
                    let told = crate::types::send_directive_to_all_clients("DETACH");
                    if !app.control_clients.is_empty() {
                        std::thread::sleep(Duration::from_millis(80));
                    } else if told > 0 {
                        crate::types::wait_client_writers_gone(crate::types::DETACH_FLUSH_BUDGET);
                    }
                    crate::types::shutdown_persistent_streams();
                    // Kill all child processes using a single process snapshot
                    tree::kill_all_children_batch(&mut app.windows);
                    // Kill warm pane's child (process::exit skips Drop)
                    app.warm_pane.kill_all();
                    // ...and the spares whose spawn is still in flight, which the pool
                    // cannot see because they have not reached AppState yet. Without this,
                    // a teardown during a surge left the shells born a few milliseconds
                    // later parented to a dead psmux, idle at a prompt forever (#686).
                    crate::warm_pane_sync::reap_inflight_spares();
                    // TerminateProcess is synchronous on Windows — processes
                    // are already dead.  Minimal delay for OS handle cleanup.
                    std::thread::sleep(std::time::Duration::from_millis(10));
                    app.pipe_panes.clear();
                    // Let one-shot replies already answered finish their close first.
                    crate::server::connection::wait_one_shot_replies(crate::server::connection::ONE_SHOT_EXIT_BUDGET);
                    std::process::exit(0);
                }
                CtrlReq::HasSession(resp) => {
                    let _ = resp.send(true);
                }
                CtrlReq::RenameSession(name) if crate::session::reserved_session_name_error(
                    app.socket_name.as_deref(), &name,
                ).is_some() => {
                    // Discussion #844: the new name would read back as a
                    // session of another namespace. Nothing is renamed.
                    let msg = crate::session::reserved_session_name_error(app.socket_name.as_deref(), &name).unwrap_or_default();
                    app.status_message = Some((msg, std::time::Instant::now(), None));
                    state_dirty = true;
                }
                // The base the session gets is always the prefixed name: a new
                // name `ns__x` under -L ns lands at `ns__ns__x` (discussion
                // #844), so that is what must be free.
                CtrlReq::RenameSession(name) if crate::session::rename_blocker(
                    &app.port_file_base(),
                    &crate::session::session_name_base(app.socket_name.as_deref(), &name),
                ).is_some() => {
                    // tmux: `duplicate session: NAME`, and nothing is renamed.
                    // Writing our files over a live session's orphaned it
                    // (issue #774 covers the case-only spelling of this).
                    app.status_message = Some((format!("duplicate session: {}", name), std::time::Instant::now(), None));
                    state_dirty = true;
                }
                CtrlReq::RenameSession(name) => {
                    if let Some(cmds) = app.hooks.get("before-rename-session") { let cmds = cmds.clone(); crate::commands::run_hook_commands(&mut app, &cmds); }
                    let old_path = crate::paths::port_file(&app.port_file_base());
                    let old_keypath = crate::paths::key_file(&app.port_file_base());
                    // Compute new port file base with socket_name prefix
                    let new_base = if let Some(ref sn) = app.socket_name {
                        format!("{}__{}" , sn, name)
                    } else {
                        name.clone()
                    };
                    let new_path = crate::paths::port_file(&new_base);
                    let new_keypath = crate::paths::key_file(&new_base);
                    if let Some(port) = app.control_port {
                        let _ = std::fs::remove_file(&old_path);
                        // Write this server's OWN in-memory key, NOT a copy of the
                        // old .key file. Under warm-server replenish churn the
                        // __warm__.key file may have been overwritten by a LATER warm
                        // server, so copying it would give the renamed/claimed session
                        // a key that does not match this server (seen as "Invalid
                        // session key" on a later command). app.session_key is correct.
                        let _ = std::fs::remove_file(&old_keypath);
                        let _ = std::fs::write(&new_keypath, &app.session_key);
                        // The activity stamp follows the session across the rename
                        // (issue #603); it must move BEFORE remove_session_id_file
                        // drops the old base's stamp with its .sid/.pid.
                        crate::session::carry_session_activity_file(&app.port_file_base(), &new_base);
                        // Rename .sid file to match new session name
                        crate::session::remove_session_id_file(&app.port_file_base());
                        crate::session::write_session_id_file(&new_base, app.session_id);
                        // Re-anchor the PID sentinel to the new base (issue #448):
                        // remove_session_id_file above dropped the old .pid.
                        crate::session::write_session_pid_file(&new_base, std::process::id());
                        // The new .port file goes LAST: it is the readiness beacon an
                        // attaching client polls for, so the .key/.sid/.pid it will
                        // read next must already exist when it appears (issue #496).
                        // Entries left under another spelling take this one (#774).
                        crate::session::heal_registry_spelling(&new_base);
                        let _ = std::fs::write(&new_path, port.to_string());
                    }
                    app.session_name = name;
                    // Move the single-server-per-name guard onto the new name, or the
                    // old name stays locked forever and blocks re-creating it (#505).
                    rekey_session_guard(&mut session_guard, &app.port_file_base());
                    // Update env so run-shell/hooks from this server target the new name
                    env::set_var("PSMUX_TARGET_SESSION", app.port_file_base());
                    // The name travels in every frame (`session_name`), and
                    // nothing else a rename touches moves combined_data_version,
                    // so without this an idle client was answered "NC" forever
                    // and its status line kept the old name (#759). Same as
                    // RenameWindow, which tmux redraws with server_status_*.
                    meta_dirty = true;
                    hook_event = Some("after-rename-session");
                }
                CtrlReq::ClaimSession(name, client_cwd, client_priority, client_env_file, client_window_name, client_env_bytes, claim_size, resp) => {
                    // Guard against clobbering an already-claimed session. Under
                    // rapid `new-session`, a stale __warm__.port (or OS ephemeral
                    // port reuse) can route a claim to a server that has ALREADY
                    // been claimed — its session_name is no longer "__warm__".
                    // Renaming it again would rename the live session away and
                    // destroy it (observed as rapid new-session intermittently
                    // losing 1-4 of N sessions ~2s after creation). Refuse the
                    // claim so the CLI falls back to a cold-spawn, which is the
                    // reliable path. Only a genuine warm server may be claimed.
                    if app.session_name != "__warm__" {
                        warm_debug(&format!("CLAIM REFUSED: this server is '{}' (port={:?}), requested name='{}'", app.session_name, app.control_port, name));
                        let _ = resp.send("ERR: not a warm server (already claimed)\n".to_string());
                    } else if let Some((have, want)) = conpty_host_mismatch(&app, client_env_file.as_deref(), client_env_bytes.as_deref()) {
                        // #817: this standby picked its console host (inbox
                        // conhost, or the OpenConsole that PSMUX_CONPTY_DIR
                        // names) from its OWN environment when it opened its
                        // first pane, and that choice is fixed for the life
                        // of the process: window 0, the spare pool and every
                        // later pane would ignore the client's value. A cold
                        // spawn chooses from the client's environment, so
                        // refuse, and go away so the server the client cold
                        // spawns replaces this standby with one that matches.
                        warm_debug(&format!(
                            "CLAIM REFUSED: PSMUX_CONPTY_DIR differs (standby {:?}, client {:?}); exiting",
                            have, want
                        ));
                        let _ = resp.send("ERR: warm server uses another console host (PSMUX_CONPTY_DIR)\n".to_string());
                        shutdown_this_server(&mut app, &mut session_guard);
                    } else {
                    warm_debug(&format!("CLAIM ACCEPT: __warm__ (port={:?}) -> '{}'", app.control_port, name));
                    // The `new-session -n NAME` window name is applied FIRST,
                    // before the beacon files below and long before the OK
                    // (#674). The standby's window is still carrying the pool
                    // name at this instant, and every observer, whether a client
                    // polling for the .port file, the rename walk, a status
                    // redraw, reaches this server through the same control
                    // channel this arm is running on, so naming the window
                    // here means the session is never observable under any
                    // name but the one that was asked for. It also removes the
                    // failure the issue was filed for: the name no longer
                    // depends on a second request landing afterwards.
                    if apply_initial_window_name(&mut app, client_window_name.as_deref()) {
                        warm_debug(&format!("CLAIM: window name -> '{}' (automatic-rename off)", app.windows.last().map(|w| w.name.as_str()).unwrap_or("")));
                    }
                    // Same as RenameSession but with a synchronous response
                    // so the CLI knows the rename completed before attaching.
                    let old_path = crate::paths::port_file(&app.port_file_base());
                    let old_keypath = crate::paths::key_file(&app.port_file_base());
                    // A held standby (#734) stops being the namespace's empty
                    // server the moment it becomes a session.
                    crate::session::set_held_marker(&app.port_file_base(), false);
                    let new_base = if let Some(ref sn) = app.socket_name {
                        format!("{}__{}" , sn, name)
                    } else {
                        name.clone()
                    };
                    let new_path = crate::paths::port_file(&new_base);
                    let new_keypath = crate::paths::key_file(&new_base);
                    if let Some(port) = app.control_port {
                        let _ = std::fs::remove_file(&old_path);
                        // Write this server's OWN in-memory key, NOT a copy of the
                        // old .key file. Under warm-server replenish churn the
                        // __warm__.key file may have been overwritten by a LATER warm
                        // server, so copying it would give the renamed/claimed session
                        // a key that does not match this server (seen as "Invalid
                        // session key" on a later command). app.session_key is correct.
                        let _ = std::fs::remove_file(&old_keypath);
                        let _ = std::fs::write(&new_keypath, &app.session_key);
                        // The activity stamp follows the session across the rename
                        // (issue #603); it must move BEFORE remove_session_id_file
                        // drops the old base's stamp with its .sid/.pid.
                        crate::session::carry_session_activity_file(&app.port_file_base(), &new_base);
                        // Rename .sid file to match new session name
                        crate::session::remove_session_id_file(&app.port_file_base());
                        crate::session::write_session_id_file(&new_base, app.session_id);
                        // Re-anchor the PID sentinel to the new base (issue #448):
                        // remove_session_id_file above dropped the old .pid.
                        crate::session::write_session_pid_file(&new_base, std::process::id());
                        // The new .port file goes LAST: it is the readiness beacon an
                        // attaching client polls for, so the .key/.sid/.pid it will
                        // read next must already exist when it appears (issue #496).
                        // Entries left under another spelling take this one (#774).
                        crate::session::heal_registry_spelling(&new_base);
                        let _ = std::fs::write(&new_path, port.to_string());
                    }
                    app.session_name = name;
                    // The standby's window was booted below normal as nobody
                    // was using it (`platform::shell_priority_class`); it is
                    // the user's pane now, at the class a cold spawn gives.
                    for win in &mut app.windows {
                        crate::tree::for_each_pane_mut(&mut win.root, &mut |pane| {
                            if let Some(pid) = pane.child_pid {
                                crate::platform::foreground_shell_tree(pid);
                            }
                        });
                    }
                    // It has a session now, so formats run from here on see it.
                    crate::format::set_sessionless(false);
                    // Move the guard from `__warm__` onto the claimed name (#505).
                    // Releasing the warm name is what frees it for the replacement
                    // warm spawned further below (issue #459).
                    rekey_session_guard(&mut session_guard, &app.port_file_base());
                    // Warm server's created_at is the warm process start time, not the
                    // user's session-creation time — reset on claim or list-sessions /
                    // session_created / uptime would report the warm pool's age.
                    app.created_at = crate::strftime::now();
                    // Same reason for the status-interval phase: the warm server skips
                    // the timer (see should_run_status_interval_timer), so its last-fire
                    // stamp is the warm start time — reset it so a claimed session fires
                    // one interval after creation, not immediately.
                    app.last_status_interval_fire = std::time::Instant::now();
                    // Update env so run-shell/hooks from this server target the new name
                    env::set_var("PSMUX_TARGET_SESSION", app.port_file_base());
                    // Honour the client's working directory: the warm server
                    // was spawned from a previous session whose CWD may differ
                    // from where the user ran `psmux` now.  Update the
                    // server's CWD (for future pane spawns) and silently
                    // inject `cd` into the active pane so the shell starts
                    // in the right directory.  A clear screen command is
                    // chained after cd so the user never sees the injected
                    // command or its echo.
                    // A -c directory that does not exist lands in home, the
                    // same as the cold path and new-window (#1152).
                    let claim_dir = client_cwd
                        .as_deref()
                        .and_then(crate::util::session_start_dir)
                        .map(|d| d.to_string_lossy().into_owned());
                    if let Some(ref cwd) = claim_dir {
                        let cwd_path = std::path::Path::new(cwd);
                        if cwd_path.is_dir() {
                            let server_cwd_differs = env::current_dir()
                                .map(|cur| cur != cwd_path)
                                .unwrap_or(true);
                            if server_cwd_differs {
                                env::set_current_dir(cwd_path).ok();
                                // Silently re-home the warm server's active pane
                                // to the client's CWD (invisible cd + clear), so
                                // the shell it pre-spawned adopts the right dir.
                                // The snippet is written in the dialect of that
                                // shell, not of the host OS (#600).
                                let syntax = crate::pane::rehome_syntax_for_shell(&app.default_shell);
                                if let Some(win) = app.windows.last_mut() {
                                    if let Some(p) = active_pane_mut(&mut win.root, &win.active_path) {
                                        crate::pane::silent_rehome(p, cwd, syntax);
                                    }
                                }
                            }
                        }
                    }
                    // Adopt the claiming client's environment (#659).
                    //
                    // This standby was spawned by whatever needed a server
                    // first - an earlier session's server, a shell that
                    // predates the psmux install, psmux reached through WSL
                    // interop - and a claim used to change nothing but the
                    // name.  Everything this server spawns from here on
                    // (run-shell children, hooks, plugin scripts, panes)
                    // inherits its process environment, so a standby born with
                    // a PATH that has no psmux directory made every shipped
                    // plugin fail with "the term 'psmux' is not recognized"
                    // for the whole life of the session.
                    //
                    // The cold path has no such problem: `spawn_server_hidden`
                    // passes a null lpEnvironment, so a cold spawned server IS
                    // the client's environment.  Adopting it here is what makes
                    // the warm pool an optimisation rather than a behaviour
                    // change.  It runs BEFORE the config reload below so
                    // config-derived variables (PSMUX_CURSOR_STYLE, anything
                    // `set-environment` plants) win over the client's, and
                    // before PSMUX_TARGET_SESSION is re-asserted just below.
                    // A standby that `claim-prepare` readied for a start-server
                    // command list (#1147) did this step then, before the list
                    // ran: doing it again would wipe what the list set.
                    let (spawn_at_boot, env_adopted, path_changed) =
                        claim_config_step(&mut app, client_env_bytes.as_deref(), client_env_file.as_deref());
                    // Re-seed update-environment from the adopted (claiming
                    // client's) environment, replacing the standby's seed (#775).
                    {
                        let patterns = app.update_environment.values();
                        crate::environ::seed_session_from_start_env(&mut app.environment, &mut app.env_scopes, &patterns);
                    }
                    // Surface config warnings to the claiming client (#370 follow-up).
                    write_config_warnings_log(&app.config_warnings);
                    crate::startup_trace::mark_detail("srv.cfgwarn", &format!("n={}", app.config_warnings.len()));
                    // A standby parses the config at ITS boot, which is when
                    // the previous session's server spawned it. If default-shell
                    // changed on disk since (a user editing
                    // psmux.conf between two sessions; test_issue99 does it
                    // three times in a row), the reload above fixes the option
                    // but the pane the session opens with, and the spares
                    // new-window will hand out, still run the OLD shell: the
                    // suite's Git bash session came up on WSL bash, twice over.
                    // tmux has no standby; a new session runs the current
                    // default-shell, so respawn both. The pool half is what
                    // warm_pane_sync::for_post_config does for a cold server;
                    // the window 0 pane is the one thing that module never
                    // touches, hence respawn_active_pane here, with -k, which
                    // on a standby is a pane nobody has typed into. The same
                    // holds for env-shim, allow-predictions and the Claude Code
                    // options, which the pane also took at its spawn.
                    let spawn_now = pool_spawn_inputs(&app);
                    let mut respawn = claim_respawn(&spawn_at_boot, &spawn_now, env_adopted, path_changed);
                    // `conpty-host` as the config now says. A standby chose its
                    // console host at its own boot; if the reloaded config
                    // picks another (or `auto` now finds a newer pair), window
                    // 0 and the spares are on the old host: respawn them like
                    // any other changed spawn input. Unset, this is a no op.
                    if crate::conpty_host::apply(&crate::conpty_host::setting_of(&app)) {
                        warm_debug(&format!("CLAIM: conpty-host -> {} ({})", crate::conpty_host::host_name(), crate::conpty_host::host_reason()));
                        respawn.window0 = true;
                        respawn.window0_after_reply = false;
                        if respawn.pool.is_none() {
                            respawn.pool = Some("conpty-host changed");
                        }
                    }
                    if respawn.window0 {
                        warm_debug(&format!(
                            "CLAIM: spawn options changed since standby boot ({:?} -> {:?}); respawning window 0 and the pool",
                            spawn_at_boot, spawn_now
                        ));
                        if let Err(e) = respawn_active_pane(&mut app, Some(&*pty_system), None, true, None, false, &[]) {
                            warm_debug(&format!("CLAIM: window 0 respawn failed: {}", e));
                        }
                    }
                    // `new-session -x W -y H` on a held claim (#1149), or a
                    // `new-session -d`: no client sizes this session, so it
                    // takes the global `default-size` with -x/-y in place, the
                    // way a cold spawn does (cmd-new-session.c:249-280), and
                    // window 0 is resized to it. An attached claim is sized by
                    // the client that attaches.
                    let (claim_w, claim_h, claim_detached) = claim_size;
                    if claim_w.is_some() || claim_h.is_some() || claim_detached {
                        let (w, h) = crate::resize_window::size_new_session(&mut app, claim_w, claim_h);
                        warm_debug(&format!("CLAIM: size -> {}x{}", w, h));
                    }
                    // Config may set pane-border-status (#288)
                    resize_all_panes(&mut app);
                    // Adopt the claiming client's scheduling class (#608).
                    //
                    // MUST be after load_config above, not before: that reload
                    // re-applies the `priority` option out of the config file
                    // and would clobber anything set earlier in this arm.
                    //
                    // This is what makes the documented escape hatch work on
                    // the path most users actually take. A warm standby set its
                    // class at its OWN startup, from the environment of
                    // whichever server generation spawned it, which predates
                    // the user's shell entirely. Claiming it used to leave that
                    // stale class in place, so `PSMUX_PRIORITY=normal psmux`
                    // silently kept the above-normal default whenever a standby
                    // happened to be waiting, and cold spawned correctly
                    // whenever one did not. The value arrives already resolved
                    // by the client under the documented precedence (env, then
                    // option, then default), so applying it here simply
                    // finishes that resolution on the right process.
                    if let Some(ref want) = client_priority {
                        if crate::platform::normalize_priority(want).is_some() {
                            app.priority = crate::platform::resolve_priority(Some(want), false);
                            crate::platform::set_process_priority(&app.priority);
                            warm_debug(&format!("CLAIM: priority -> {}", app.priority));
                        }
                    }
                    // Fire client-attached/session-created for the now-real session:
                    // the startup path skips these while warm, so this is where a
                    // claimed session gets them - exactly once - starting plugins
                    // like continuum's auto-save and auto-restore.
                    crate::commands::fire_hooks(&mut app, "client-attached");
                    crate::commands::fire_hooks(&mut app, "session-created");
                    // Fire client-session-changed hook (warm server claimed by new session)
                    if let Some(cmds) = app.hooks.get("client-session-changed") { let cmds = cmds.clone(); crate::commands::run_hook_commands(&mut app, &cmds); }
                    meta_dirty = true;
                    state_dirty = true;
                    let _ = resp.send("OK\n".to_string());
                    // A claim that changed PATH (#773) respawns window 0 too.
                    // Panes inherit the server's PATH (no registry rebuild any
                    // more), so the standby's window 0 shell carries the PATH
                    // of whoever spawned the standby, and a launcher that put a
                    // dev build or a portable tool first would land in a shell
                    // that cannot see it. A claim from the same shell leaves
                    // PATH untouched (measured: plan set=0 removed=0), so the
                    // common path pays nothing. When it does run, the claim
                    // costs about a cold start (measured 360 to 630 ms against
                    // 50 to 70 ms, cold new-session -d 505 to 527 ms): the
                    // client's next request waits for this arm, and the shell
                    // CreateProcessW contends with the replacement standby and
                    // the pool refill. Placed after the reply with the pool
                    // refill; no other request runs in between.
                    if respawn.window0_after_reply {
                        warm_debug("CLAIM: PATH changed by the claim; respawning window 0");
                        let respawn_dir = claim_dir
                            .as_deref()
                            .filter(|c| std::path::Path::new(c).is_dir());
                        if let Err(e) = respawn_active_pane(&mut app, Some(&*pty_system), respawn_dir, true, None, false, &[]) {
                            warm_debug(&format!("CLAIM: window 0 respawn failed: {}", e));
                        }
                    }
                    // Spawn a replacement warm server for the NEXT new-session
                    spawn_warm_server(&app);
                    // The spare shells in the pane pool were spawned before the
                    // environment above changed, and a process's environment
                    // block cannot be edited from outside, so every spare is
                    // now carrying the standby's old environment.  Respawn them
                    // (#659) - same reasoning as the host-colors and resize
                    // triggers in warm_pane_sync.  This is AFTER the claim
                    // response on purpose: the client is already unblocked, so
                    // the refill costs the user nothing.
                    if let Some(reason) = respawn.pool {
                        crate::warm_pane_sync::apply(
                            &mut app,
                            &*pty_system,
                            crate::warm_pane_sync::WarmPaneSync::Respawn(reason),
                        );
                    }
                    // The config the claim loaded runs its commands now, on
                    // the session's window, after the reply: the claim's
                    // client waits only 500 ms for it. Its plugin scripts
                    // start first, as a cold start runs them before its job,
                    // but nothing waits for them.
                    drop(spawn_plugin_scripts(&mut app));
                    start_startup_config_job(&mut app);
                    hook_event = Some("after-rename-session");
                    }
                }
                CtrlReq::ClaimPrepare(env_bytes, resp) => {
                    // `start-server` with a command list (#1147): tmux loads
                    // the config when its server starts and runs the list on
                    // that server after it. A claim reloads the config over a
                    // reset of key tables and hooks, which wiped everything the
                    // list added before its `new-session`. Do that step now,
                    // once, before the list runs; the claim then skips it. A
                    // standby already prepared is a running server whose
                    // config is loaded: preparing it again would be a reload.
                    if app.session_name != "__warm__" {
                        let _ = resp.send("ERR: not a warm server
".to_string());
                    } else {
                        if app.claim_prepared.is_none() {
                            let prepared = claim_adopt_env_and_load_config(&mut app, env_bytes.as_deref(), None);
                            write_config_warnings_log(&app.config_warnings);
                            warm_debug(&format!("CLAIM-PREPARE: config loaded, spawn inputs {:?}", prepared.0));
                            app.claim_prepared = Some(prepared);
                            meta_dirty = true;
                            state_dirty = true;
                        }
                        let _ = resp.send("OK
".to_string());
                    }
                }
                CtrlReq::SwapPane(dir) => {
                    // tmux: swap-pane without -Z permanently unzooms (#82)
                    unzoom_if_zoomed(&mut app);
                    let swapped = match dir.as_str() {
                        "U" => swap_pane(&mut app, FocusDir::Up),
                        "D" => swap_pane(&mut app, FocusDir::Down),
                        "L" => swap_pane(&mut app, FocusDir::Left),
                        "R" => swap_pane(&mut app, FocusDir::Right),
                        _ => swap_pane(&mut app, FocusDir::Down),
                    };
                    if swapped {
                        meta_dirty = true;
                        hook_event = Some("after-swap-pane");
                    }
                }
                CtrlReq::SwapPaneSrcDst { src, dst, detach, resp } => {
                    // swap-pane [-s <src>] -t <dst>: swap two panes named by raw
                    // target specs, either of which may live in another window
                    // (#442, #689).
                    // tmux: swap-pane without -Z permanently unzooms (#82)
                    unzoom_if_zoomed(&mut app);
                    match crate::window_ops::swap_pane_by_spec(&mut app, src.as_deref(), &dst, detach) {
                        Ok(swapped) => {
                            if swapped {
                                meta_dirty = true;
                                hook_event = Some("after-swap-pane");
                            }
                            let _ = resp.send(Ok(()));
                        }
                        Err(e) => {
                            app.status_message = Some((format!("swap-pane: {}", e), std::time::Instant::now(), None));
                            meta_dirty = true;
                            let _ = resp.send(Err(e));
                        }
                    }
                }
                CtrlReq::SwapPanePosition(token) => {
                    // tmux: swap-pane without -Z permanently unzooms (#82)
                    unzoom_if_zoomed(&mut app);
                    if let Some(path) = crate::window_ops::pane_path_at_position(&app, &token) {
                        if swap_pane_with_path(&mut app, path) {
                            meta_dirty = true;
                            hook_event = Some("after-swap-pane");
                        }
                    } else {
                        app.status_message = Some((format!("swap-pane: can't find pane: {}", token), std::time::Instant::now(), None));
                    }
                }
                CtrlReq::ResizePane(dir, amount) => {
                    // A focused floating pane resizes itself (and its PTY) instead
                    // of the tiled layout.
                    let mut handled_float = false;
                    {
                        let win_w = app.last_window_area.width.max(10);
                        let win_h = app.last_window_area.height.max(10);
                        let win = &mut app.windows[app.active_idx];
                        if let Some(fi) = win.floating_focus {
                            if let Some(fp) = win.floating.get_mut(fi) {
                                let d = amount as i16;
                                match dir.as_str() {
                                    "L" => fp.w = (fp.w as i16 - d).max(3) as u16,
                                    "R" => fp.w = (fp.w as i16 + d).max(3) as u16,
                                    "U" => fp.h = (fp.h as i16 - d).max(3) as u16,
                                    "D" => fp.h = (fp.h as i16 + d).max(3) as u16,
                                    _ => {}
                                }
                                fp.w = fp.w.min(win_w);
                                fp.h = fp.h.min(win_h);
                                let (nx, ny) = crate::floating::clamp_into(fp.x, fp.y, fp.w, fp.h, win_w, win_h);
                                fp.x = nx; fp.y = ny;
                                let inner_h = fp.h.saturating_sub(2).max(1);
                                let inner_w = fp.w.saturating_sub(2).max(1);
                                if fp.pane.last_rows != inner_h || fp.pane.last_cols != inner_w {
                                    let _ = fp.pane.master.resize(portable_pty::PtySize { rows: inner_h, cols: inner_w, pixel_width: 0, pixel_height: 0 });
                                    if let Ok(mut parser) = fp.pane.term.lock() { parser.screen_mut().set_size(inner_h, inner_w); }
                                    fp.pane.last_rows = inner_h;
                                    fp.pane.last_cols = inner_w;
                                }
                                handled_float = true;
                            }
                        }
                    }
                    if handled_float {
                        state_dirty = true;
                    } else {
                        unzoom_if_zoomed(&mut app);
                        match dir.as_str() {
                            "U" | "D" => { resize_pane_vertical(&mut app, if dir == "U" { -(amount as i16) } else { amount as i16 }); }
                            "L" | "R" => { resize_pane_horizontal(&mut app, if dir == "L" { -(amount as i16) } else { amount as i16 }); }
                            _ => {}
                        }
                        resize_all_panes(&mut app); meta_dirty = true;
                        hook_event = Some("after-resize-pane");
                    }
                }
                CtrlReq::SetBuffer(content) => {
                    app.paste_add(content);
                }
                CtrlReq::SetNamedBuffer(name, content) => {
                    app.paste_set(&name, content);
                }
                CtrlReq::AppendNamedBuffer(name, content) => {
                    // set-buffer -a -b: the old data and then the new, under
                    // the same name (cmd-set-buffer.c:113 to :121).
                    let data = format!("{}{}", app.paste_get(&name).unwrap_or(""), content);
                    app.paste_set(&name, data);
                }
                CtrlReq::ListBuffers(resp) => {
                    let _ = resp.send(app.paste_listing(false));
                }
                CtrlReq::ListBuffersFormat(resp, fmt) => {
                    let mut output = Vec::new();
                    for (i, _buf) in app.paste_buffers.iter().enumerate() {
                        set_buffer_idx_override(Some(i));
                        output.push(expand_format(&fmt, &app));
                        set_buffer_idx_override(None);
                    }
                    // Named buffers with format: use name override
                    let mut names: Vec<String> = app.named_buffers.keys().cloned().collect();
                    names.sort();
                    for name in &names {
                        set_named_buffer_override(Some(name.clone()));
                        output.push(expand_format(&fmt, &app));
                        set_named_buffer_override(None);
                    }
                    let _ = resp.send(output.join("\n"));
                }
                CtrlReq::ShowBuffer(resp) => {
                    let content = app.paste_top().unwrap_or_default().to_string();
                    let _ = resp.send(content);
                }
                CtrlReq::ShowNamedBuffer(resp, name) => {
                    let _ = resp.send(app.paste_get(&name).map(str::to_string));
                }
                CtrlReq::DeleteBuffer => {
                    // By name, so paste_delete announces it.
                    if let Some(name) = app.paste_buffers.first().map(|b| b.name.clone()) {
                        app.paste_delete(&name);
                    }
                }
                CtrlReq::DeleteBufferAt(idx) => {
                    if let Some(name) = app.paste_buffers.get(idx).map(|b| b.name.clone()) {
                        app.paste_delete(&name);
                    }
                }
                CtrlReq::SetBufferCmd(set, resp) => {
                    let _ = resp.send(crate::commands::run_set_buffer_args(&mut app, &set));
                }
                CtrlReq::DeleteBufferCmd(name, resp) => {
                    let _ = resp.send(crate::commands::run_delete_buffer(&mut app, name.as_deref()));
                }
                CtrlReq::DeleteNamedBuffer(name, resp) => {
                    let found = app.paste_delete(&name);
                    if let Some(resp) = resp { let _ = resp.send(found); }
                }
                CtrlReq::PasteBufferAt(name, idx) => {
                    // The chooser pastes by name; an index is the older form.
                    let text = match name {
                        Some(name) => app.paste_get(&name).map(str::to_string),
                        None => app.paste_buffers.get(idx).map(|b| b.data.clone()),
                    };
                    if let Some(text) = text {
                        let win = &mut app.windows[app.active_idx];
                        // Not into an input-off pane (cmd-paste-buffer.c
                        // checks PANE_INPUTOFF before it writes).
                        if let Some(p) = crate::tree::active_pane_mut(&mut win.root, &win.active_path).filter(|p| p.accepts_input()) {
                            let _ = write!(p.writer, "{}", text);
                        }
                    }
                }
                CtrlReq::DisplayMessage(resp, fmt, target_pane_idx, set_status_bar, duration_ms, client_sel, flags) => {
                    // Propagate OSC titles so #{pane_title} reflects latest state
                    if helpers::propagate_osc_titles(&mut app) { state_dirty = true; }
                    // `-c` picks the client the client_* variables describe. A
                    // client tmux cannot find is not an error for this command
                    // (CMD_CLIENT_CANFAIL): the best client answers instead.
                    let client = client_sel.as_ref().and_then(|s| crate::format::resolve_client_sel(&app, s));
                    let result = if flags.literal {
                        fmt.clone()
                    } else {
                        crate::format::with_format_client(client, || if let Some(pane_idx) = target_pane_idx {
                            // -t targeting: evaluate format for the specific pane
                            // using PANE_POS_OVERRIDE so #{pane_active} reflects
                            // the REAL active pane, not the target (#113)
                            match pane_idx.checked_sub(app.pane_base_index_of(app.active_idx)) {
                                Some(pos) => crate::format::expand_format_for_pane(&fmt, &app, app.active_idx, pos),
                                None => String::new(),
                            }
                        } else {
                            expand_format(&fmt, &app)
                        })
                    };
                    if set_status_bar {
                        let shown_at = Instant::now();
                        app.status_message = Some((result.clone(), shown_at, duration_ms));
                        app.status_message_ignore_keys = flags.ignore_keys.then_some(shown_at);
                        state_dirty = true;
                    }
                    let _ = resp.send(result);
                }
                CtrlReq::DisplayMessageById(resp, fmt, pane_id, set_status_bar, duration_ms, client_sel, flags) => {
                    // Bare %N pane targeting (#332) — resolve the pane ID
                    // globally across all windows and expand the format with
                    // PANE_POS_OVERRIDE pointing at it.
                    if helpers::propagate_osc_titles(&mut app) { state_dirty = true; }
                    let client = client_sel.as_ref().and_then(|s| crate::format::resolve_client_sel(&app, s));
                    let result = if flags.literal {
                        fmt.clone()
                    } else {
                        crate::format::with_format_client(client, || {
                            crate::format::expand_format_for_pane_by_id(&fmt, &app, pane_id)
                        })
                    };
                    if set_status_bar {
                        let shown_at = Instant::now();
                        app.status_message = Some((result.clone(), shown_at, duration_ms));
                        app.status_message_ignore_keys = flags.ignore_keys.then_some(shown_at);
                        state_dirty = true;
                    }
                    let _ = resp.send(result);
                }
                CtrlReq::LastWindow { resp } => {
                    match app.last_window_pos() {
                        Some(last) => {
                            switch_with_copy_save(&mut app, |app| {
                                let tmp = app.active_idx;
                                app.active_idx = last;
                                app.last_window_idx = tmp;
                            });
                            meta_dirty = true;
                            hook_event = Some("after-select-window");
                            if let Some(r) = resp { let _ = r.send(Ok(())); }
                        }
                        // cmd-select-window.c:118-120.  psmux exited 0 in
                        // silence here, with no window to go back to.
                        None => {
                            if let Some(r) = resp { let _ = r.send(Err("no last window".to_string())); }
                        }
                    }
                }
                CtrlReq::LastPane { resp } => {
                    match last_pane_path(&app) {
                        Some(target) => {
                            switch_with_copy_save(&mut app, |app| {
                                let win = &mut app.windows[app.active_idx];
                                let tmp = win.active_path.clone();
                                win.active_path = target;
                                app.last_pane_path = tmp;
                            });
                            let win = &mut app.windows[app.active_idx];
                            if let Some(pid) = get_active_pane_id(&win.root, &win.active_path) {
                                crate::tree::touch_mru(&mut win.pane_mru, pid);
                            }
                            unzoom_if_zoomed(&mut app);
                            meta_dirty = true;
                            note_pane_focus_change(&app, &mut notify_events);
                            let _ = resp.send(Ok(()));
                        }
                        // cmd-select-pane.c:175-177.  psmux exited 0 in silence
                        // here (issue #693 item 5).
                        None => { let _ = resp.send(Err("no last pane".to_string())); }
                    }
                }
                CtrlReq::RotateWindow(upward) => {
                    rotate_panes(&mut app, upward);
                    // The panes changed slots and sizes, so an attached client
                    // has to be told (swap-pane does the same, #601).
                    meta_dirty = true;
                    hook_event = Some("after-rotate-window");
                }
                CtrlReq::DisplayPanes => {
                    app.mode = Mode::PaneChooser { opened_at: std::time::Instant::now() };
                    state_dirty = true;
                }
                CtrlReq::DisplayPaneSelect(digit) => {
                    let previous = crate::program_status::focused_identity(&app);
                    // User pressed a digit during display-panes overlay: select the matching pane
                    let win = &app.windows[app.active_idx];
                    let mut rects: Vec<(Vec<usize>, ratatui::layout::Rect)> = Vec::new();
                    crate::tree::compute_rects(&win.root, app.last_window_area, &mut rects);
                    for (i, (path, _)) in rects.iter().enumerate() {
                        if i >= 10 { break; }
                        let mapped = (i + app.pane_base_index_of(app.active_idx)) % 10;
                        if mapped == digit {
                            let new_path = path.clone();
                            let old_path = app.windows[app.active_idx].active_path.clone();
                            app.windows[app.active_idx].active_path = new_path;
                            if crate::program_status::focused_identity(&app) != previous {
                                crate::program_status::acknowledge_focused(&app);
                            }
                            if app.windows[app.active_idx].active_path != old_path {
                                app.last_pane_path = old_path;
                            }
                            break;
                        }
                    }
                    app.mode = Mode::Passthrough;
                    state_dirty = true;
                    meta_dirty = true;
                }
                CtrlReq::BreakPaneReq { req, print, resp } => {
                    unzoom_if_zoomed(&mut app);
                    match crate::window_ops::break_pane(&mut app, &req) {
                        Ok(broken) => {
                            crate::resize_window::refresh_dynamic_window_sizes(&mut app);
                            resize_all_panes(&mut app);
                            // break-pane puts the pane in a NEW window, which
                            // tmux links into the session: cmd-break-pane.c:182
                            // `session_attach`, and session.c:333 fires
                            // window-linked from there (issue #691).
                            notify_events.push("window-linked");
                            hook_event = Some("after-break-pane");
                            meta_dirty = true;
                            // -P prints where the pane ended up, expanded
                            // against the window it landed in, not the active
                            // one (with -d they are different windows).
                            let text = match print {
                                Some(fmt) => crate::format::expand_format_for_window(&fmt, &app, broken.win_pos),
                                None => String::new(),
                            };
                            let _ = broken.pane_id;
                            let _ = resp.send(Ok(text));
                        }
                        Err(e) => {
                            app.status_message = Some((format!("break-pane: {}", e), std::time::Instant::now(), None));
                            meta_dirty = true;
                            let _ = resp.send(Err(e));
                        }
                    }
                }
                CtrlReq::JoinPane { src_raw, src, dst, horizontal, detach, before, resp, same_window, size } => {
                    unzoom_if_zoomed(&mut app);
                    // One implementation with the embedded fallback (#725);
                    // join_pane_request resolves %id ends and answers the
                    // refusals the CLI prints at exit 1.
                    let r = crate::commands::join_pane_request(&mut app, src_raw.as_deref(), &src, &dst, horizontal, detach, before, same_window, size);
                    match r {
                        Ok(()) => {
                            resize_all_panes(&mut app);
                            hook_event = Some("after-join-pane");
                        }
                        Err(ref e) => {
                            app.status_message = Some((format!("join-pane: {}", e), std::time::Instant::now(), None));
                        }
                    }
                    let _ = resp.send(r);
                    meta_dirty = true;
                }
                // ── Cross-session pane forwarding ───────────────────────
                CtrlReq::PaneForwardExtract(target, resp) => {
                    crate::cross_session_server::handle_pane_forward_extract(&mut app, &target, resp);
                    resize_all_panes(&mut app);
                    meta_dirty = true;
                }
                CtrlReq::PaneForwardInject {
                    source_session, source_addr, source_key,
                    forward_id, fwd_port, pid, title, rows, cols,
                    screen_b64, target, horizontal, resp,
                } => {
                    let r = crate::cross_session_server::handle_pane_forward_inject(
                        &mut app, source_session, source_addr, source_key,
                        forward_id, fwd_port, pid, title, rows, cols,
                        screen_b64, &target, horizontal,
                    );
                    let _ = resp.send(r);
                    resize_all_panes(&mut app);
                    meta_dirty = true;
                    hook_event = Some("after-join-pane");
                }
                CtrlReq::PaneForwardResize(fwd_id, fwd_rows, fwd_cols) => {
                    crate::cross_session_server::forward_resize(&mut app, fwd_id, fwd_rows, fwd_cols);
                }
                CtrlReq::PaneForwardStatus(fwd_id, resp) => {
                    let _ = resp.send(crate::cross_session_server::forward_status(&mut app, fwd_id));
                }
                CtrlReq::PaneForwardKill(fwd_id) => {
                    crate::cross_session_server::forward_kill(&mut app, fwd_id);
                }
                CtrlReq::SetPaneOption {
                    target,
                    option,
                    value,
                    unset,
                    append,
                    only_if_unset,
                    quiet,
                    resp,
                } => {
                    // #613 `@mouse-force`, #580 `remain-on-exit` and every
                    // `@name` user option (#728) share one writer with the
                    // command prompt and config routes.
                    let reply = crate::server::options::apply_set_pane_option(
                        &mut app, &target, &option, &value, unset, append, only_if_unset, quiet,
                    );
                    if reply.is_empty() {
                        // A user option can feed the status line or a border
                        // format, so a write must reach attached clients.
                        meta_dirty = true;
                        state_dirty = true;
                    }
                    let _ = resp.send(reply);
                }
                CtrlReq::ShowPaneOptions(raw, resp) => {
                    let pane = crate::server::options::resolve_option_target_pane(&mut app, &raw);
                    let reply = match pane {
                        None => format!("ERROR: can't find pane: {}", raw),
                        Some(p) => {
                            let mut keys: Vec<&String> = p.pane_options.keys().collect();
                            keys.sort();
                            keys.iter()
                                .map(|k| format!("{} {}", k, p.pane_options[*k]))
                                .collect::<Vec<_>>()
                                .join("\n")
                        }
                    };
                    let _ = resp.send(reply);
                }
                CtrlReq::RespawnPane(workdir, kill, command, empty, resp, env_sets) => {
                    // A refused respawn is a COMMAND error, not a server fault.
                    // The `?` that used to sit here carried "pane ... still
                    // active" (respawn-pane on a live pane without -k, the
                    // documented tmux refusal) out of the event loop and out of
                    // `run_server`, so the server exited and every window and
                    // pane in the session died — while the client, which never
                    // read a reply, printed nothing and exited 0.
                    // A focused floating pane (a -t naming one runs focused on
                    // it) is respawned in place; respawn_active_pane knows the
                    // tiled tree only, so `respawn-pane -k -t <float>` used to
                    // be refused or hit the tiled pane (issue #793 follow up).
                    let float_fi = {
                        let w = &app.windows[app.active_idx];
                        w.floating_focus.filter(|fi| *fi < w.floating.len())
                    };
                    let outcome = match float_fi {
                        Some(fi) => respawn_floating_pane(&mut app, fi, workdir.as_deref(), kill, command.as_deref(), empty),
                        None => respawn_active_pane(&mut app, Some(&*pty_system), workdir.as_deref(), kill, command.as_deref(), empty, &env_sets),
                    };
                    match outcome {
                        Ok(()) => {
                            hook_event = Some("after-respawn-pane");
                            let _ = resp.send(Ok(()));
                        }
                        Err(e) => {
                            // tmux cmd-respawn-pane.c: cmdq_error(item,
                            // "respawn pane failed: %s", cause) -> exit 1.
                            let msg = format!("respawn pane failed: {}", e);
                            // Attached (TUI) clients have no reply stream for
                            // this path, so mirror the error into the status
                            // bar the way move-window does.
                            app.status_message = Some((msg.clone(), Instant::now(), None));
                            state_dirty = true;
                            let _ = resp.send(Err(msg));
                        }
                    }
                }
                CtrlReq::BindKey(table_name, key, command, repeat, note) => {
                    if let Some(kc) = parse_key_string(&key) {
                        let kc = normalize_key_for_binding(kc);
                        // Support `\;` chaining in server-side bind-key
                        let sub_cmds = crate::config::bind_commands(&app.command_aliases, &command);
                        let action = if sub_cmds.len() > 1 {
                            Some(Action::CommandChain(sub_cmds))
                        } else {
                            sub_cmds.first().and_then(|c| parse_command_to_action(c))
                        };
                        if let Some(act) = action {
                            let table = app.key_tables.entry(table_name).or_default();
                            table.retain(|b| b.key != kc);
                            table.push(Bind { key: kc, action: act, repeat, note });
                        }
                    }
                    meta_dirty = true;
                    state_dirty = true;
                }
                CtrlReq::ListKeyNotes(resp, table, all, key) => {
                    let _ = resp.send(crate::config::list_key_notes(
                        &app, table.as_deref(), all, key.as_deref(),
                    ));
                }
                CtrlReq::UnbindKey(key, table, resp) => {
                    let result = helpers::unbind_key_request(&mut app, &key, table);
                    if let Some(resp) = resp {
                        let _ = resp.send(result);
                    }
                    meta_dirty = true;
                    state_dirty = true;
                }
                CtrlReq::UnbindAll => {
                    // `unbind-key -a` with no table: the prefix table only,
                    // as tmux cmd-unbind-key.c.
                    crate::config::unbind_all_in_table(&mut app, "prefix");
                    app.defaults_suppressed = true;
                    meta_dirty = true;
                    state_dirty = true;
                }
                CtrlReq::UnbindAllInTable(table) => {
                    crate::config::unbind_all_in_table(&mut app, &table);
                    meta_dirty = true;
                    state_dirty = true;
                }
                CtrlReq::ListKeys(resp) => {
                    // Key tables plus the built-in copy-mode keys (tmux lists
                    // its copy-mode defaults, key-bindings.c).
                    let entries = crate::config::list_keys_entries(&app);
                    let user_iter = entries.iter().map(|(t, k, c, r)| (t.as_str(), k.clone(), c.clone(), *r));
                    let output = help::build_list_keys_output(user_iter, app.defaults_suppressed);
                    let _ = resp.send(output);
                }
                CtrlReq::SetOption(option, value) => {
                    if apply_set_option(&mut app, &option, &value, false).is_ok() {
                        app.user_set_options.insert(option.clone());
                        // Reconcile the warm pane with the new option value.
                        // All option-driven warm-pane lifecycle decisions
                        // route through this single module, see #271.
                        let sync = crate::warm_pane_sync::for_option_change(&option, &app);
                        crate::warm_pane_sync::apply(&mut app, &*pty_system, sync);
                        // pane-border-status changes the effective content height (#288)
                        if option == "pane-border-status" {
                            resize_all_panes(&mut app);
                        }
                        if option == "window-size" && crate::resize_window::refresh_dynamic_window_sizes(&mut app) {
                            resize_all_panes(&mut app);
                        }
                        meta_dirty = true;
                        state_dirty = true;
                    }
                }
                CtrlReq::SetWindowSize(value) => {
                    match crate::resize_window::set_active_window_size_mode(&mut app, value) {
                        Ok(()) => {
                            meta_dirty = true;
                            state_dirty = true;
                        }
                        Err(error) => {
                            app.status_message = Some((error, Instant::now(), None));
                        }
                    }
                }
                CtrlReq::SetOptionQuiet(option, value, quiet) => {
                    if apply_set_option(&mut app, &option, &value, quiet).is_ok() {
                        app.user_set_options.insert(option.clone());
                        // Reconcile the warm pane with the new option value.
                        // Replaces the prior inline default-shell-only kill
                        // (#99) with a uniform table-driven policy that
                        // also covers history-limit (#271), allow-predictions,
                        // default-terminal, and claude-code-* options.
                        let sync = crate::warm_pane_sync::for_option_change(&option, &app);
                        crate::warm_pane_sync::apply(&mut app, &*pty_system, sync);
                        // pane-border-status changes the effective content height (#288)
                        if option == "pane-border-status" {
                            resize_all_panes(&mut app);
                        }
                        if option == "window-size" && crate::resize_window::refresh_dynamic_window_sizes(&mut app) {
                            resize_all_panes(&mut app);
                        }
                        meta_dirty = true;
                        state_dirty = true;
                    }
                }
                CtrlReq::SetOptionUnset(option) => {
                    // Restore the table default, or remove an @user-option.
                    //
                    // This arm used to carry a hand written restore table of
                    // about thirty options with a `_ => {}` catch all, so an
                    // option it had never heard of kept its value: `set -s
                    // default-terminal xterm-256color` then `set -su
                    // default-terminal` still read xterm-256color, and every
                    // -u on status-left restored `psmux:#I` where a fresh
                    // server reports `[#S] `. The one restore table now lives
                    // in OPTION_CATALOG, which
                    // tests-rs/test_option_default_parity.rs already pins to a
                    // freshly constructed AppState (#619 follow up).
                    crate::server::options::reset_option_to_default(&mut app, &option);
                    // The value moved, so reconcile the warm pane the same way
                    // a plain set does (default-shell, history-limit and the
                    // claude-code-* options all matter here).
                    let sync = crate::warm_pane_sync::for_option_change(&option, &app);
                    crate::warm_pane_sync::apply(&mut app, &*pty_system, sync);
                    meta_dirty = true;
                    state_dirty = true;
                }
                CtrlReq::SetOptionAppend(option, value) => {
                    // Append to existing option value
                    if option.starts_with('@') {
                        let existing = app.global_session_user_options.get(&option).cloned().unwrap_or_default();
                        app.global_session_user_options.insert(option, format!("{}{}", existing, value));
                    } else {
                        match option.as_str() {
                            // ARRAY option: `-a` appends an item (see the
                            // sibling arm in the main request loop).
                            name if crate::command_alias::is_alias_option(name) => {
                                let _ = crate::command_alias::write(&app.command_aliases).set(name, &value, true);
                            }
                            name if crate::server::options::is_stored_array_option(name) => {
                                let _ = crate::server::options::set_array_option(&mut app, name, &value, true);
                            }
                            "status-left" => { app.status_left.push_str(&value); }
                            "status-right" => { app.status_right.push_str(&value); }
                            "status-style" => { app.status_style.push_str(&value); }
                            // A colour is set, not appended to (options.c:1303-1305).
                            "status-bg" | "status-fg" => {
                                let _ = apply_set_option(&mut app, &option, &value, true);
                            }
                            "pane-border-style" => { app.pane_border_style.push_str(&value); }
                            "pane-active-border-style" => { app.pane_active_border_style.push_str(&value); }
                            "pane-border-hover-style" => { app.pane_border_hover_style.push_str(&value); }
                            "window-style" | "window-active-style" => {
                                app.builtin_text_options
                                    .entry(option.clone())
                                    .or_default()
                                    .push_str(&value);
                                app.user_set_options.insert(option.clone());
                                state_dirty = true;
                            }
                            "window-status-format" => { app.window_status_format.push_str(&value); }
                            "window-status-current-format" => { app.window_status_current_format.push_str(&value); }
                            _ => {}
                        }
                    }
                }
                CtrlReq::SetOptionToggle(option) => {
                    // `set -g <bool-option>` with no value flips it (#535).
                    // Only the server knows the current value, so the flip has
                    // to happen here rather than client-side.
                    if crate::server::options::toggle_option(&mut app, &option) {
                        app.user_set_options.insert(option.clone());
                        let sync = crate::warm_pane_sync::for_option_change(&option, &app);
                        crate::warm_pane_sync::apply(&mut app, &*pty_system, sync);
                        meta_dirty = true;
                        state_dirty = true;
                    }
                }
                CtrlReq::SetOptionOnlyIfUnset(option, value, resp) => {
                    let already_set = if option.starts_with('@') {
                        app.global_session_user_options.contains_key(&option)
                    } else {
                        app.user_set_options.contains(&option)
                    };
                    if already_set {
                        // tmux does not merely skip the write, it FAILS:
                        // cmd-set-option.c prints `already set: <name>` through
                        // cmdq_error and returns CMD_RETURN_ERROR unless -q.
                        // psmux swallowed the refusal on every route, so `-o`
                        // could not answer the only question it exists to ask
                        // (#619 follow up). A -q caller passes no channel and
                        // still gets the silent exit 0 tmux gives it.
                        if let Some(r) = resp {
                            let _ = r.send(format!("ERROR: already set: {}", option));
                        }
                    } else {
                        if apply_set_option(&mut app, &option, &value, false).is_ok() {
                            app.user_set_options.insert(option.clone());
                            meta_dirty = true;
                            state_dirty = true;
                            if let Some(r) = resp {
                                let _ = r.send(String::new());
                            }
                        }
                    }
                }
                CtrlReq::ShowOptions(resp) => {
                    let mut output = String::new();
                    output.push_str(&format!("prefix {}\n", crate::config::format_option_key(&app.prefix_key)));
                    if let Some(ref p2) = app.prefix2_key {
                        output.push_str(&format!("prefix2 {}\n", format_key_binding(p2)));
                    }
                    output.push_str(&format!("base-index {}\n", app.window_base_index));
                    output.push_str(&format!("pane-base-index {}\n", app.pane_base_index));
                    output.push_str(&format!("escape-time {}\n", app.escape_time_ms));
                    output.push_str(&format!("mouse {}\n", if app.mouse_enabled { "on" } else { "off" }));
                    output.push_str(&format!("scroll-enter-copy-mode {}\n", if app.scroll_enter_copy_mode { "on" } else { "off" }));
                    output.push_str(&format!("mouse-drag-enter-copy-mode {}\n", if app.mouse_drag_enter_copy_mode { "on" } else { "off" }));
                    output.push_str(&format!("ctrl-wheel-zoom {}\n", if app.ctrl_wheel_zoom { "on" } else { "off" }));
                    output.push_str(&format!("pwsh-mouse-selection {}\n", if app.pwsh_mouse_selection { "on" } else { "off" }));
                    output.push_str(&format!("mouse-selection {}\n", if app.mouse_selection { "on" } else { "off" }));
                    output.push_str(&format!("mouse-selection-force {}\n", if app.mouse_selection_force { "on" } else { "off" }));
                    output.push_str(&format!("paste-detection {}\n", if app.paste_detection { "on" } else { "off" }));
                    output.push_str(&format!("choose-tree-preview {}\n", if app.choose_tree_preview { "on" } else { "off" }));
                    output.push_str(&format!("status {}\n", if app.status_visible { "on" } else { "off" }));
                    output.push_str(&format!("status-position {}\n", app.status_position));
                    output.push_str(&format!("status-left \"{}\"\n", app.status_left));
                    output.push_str(&format!("status-right \"{}\"\n", app.status_right));
                    output.push_str(&format!("history-limit {}\n", app.history_limit));
                    output.push_str(&format!("display-time {}\n", app.display_time_ms));
                    output.push_str(&format!("display-panes-time {}\n", app.display_panes_time_ms));
                    // #606: repeat-time answered `show-options -g repeat-time`
                    // but was missing from this full dump, so the obvious way
                    // to check it (`show-options -g | findstr repeat`) said the
                    // option did not exist. Same shape as #559 for
                    // monitor-silence.
                    output.push_str(&format!("repeat-time {}\n", app.repeat_time_ms));
                    // #608: this dump is hand written, so a new option is
                    // invisible to a bare `show-options -g` unless it is listed
                    // here as well as in get_option_value. Same trap as #606.
                    output.push_str(&format!("priority {}\n", app.priority));
                    output.push_str(&format!("mode-keys {}\n", app.mode_keys));
                    output.push_str(&format!("focus-events {}\n", if app.focus_events { "on" } else { "off" }));
                    output.push_str(&format!("program-status {}\n", if app.program_status { "on" } else { "off" }));
                    output.push_str(&format!("renumber-windows {}\n", if app.renumber_windows { "on" } else { "off" }));
                    output.push_str(&format!("automatic-rename {}\n", if app.automatic_rename { "on" } else { "off" }));
                    output.push_str(&format!("monitor-activity {}\n", if app.monitor_activity { "on" } else { "off" }));
                    // #559: monitor-silence was queryable one-by-one but absent
                    // from this full dump, so `show-options -g | grep monitor`
                    // looked like the option had been silently dropped.
                    output.push_str(&format!("monitor-silence {}\n", app.monitor_silence));
                    output.push_str(&format!("synchronize-panes {}\n", if app.sync_input { "on" } else { "off" }));
                    output.push_str(&format!("remain-on-exit {}\n", app.remain_on_exit.as_str()));
                    output.push_str(&format!("destroy-unattached {}\n", if app.destroy_unattached { "on" } else { "off" }));
                    output.push_str(&format!("exit-empty {}\n", if app.exit_empty { "on" } else { "off" }));
                    output.push_str(&format!("set-titles {}\n", if app.set_titles { "on" } else { "off" }));
                    if !app.set_titles_string.is_empty() {
                        output.push_str(&format!("set-titles-string \"{}\"\n", app.set_titles_string));
                    }
                    output.push_str(&format!(
                        "prediction-dimming {}\n",
                        if app.prediction_dimming { "on" } else { "off" }
                    ));
                    output.push_str(&format!("allow-predictions {}\n", if app.allow_predictions { "on" } else { "off" }));
                    output.push_str(&format!("cursor-style {}\n", std::env::var("PSMUX_CURSOR_STYLE").unwrap_or_else(|_| "default".to_string())));
                    output.push_str(&format!("cursor-blink {}\n", if crate::rendering::cursor_blink_option()
                        .unwrap_or(crate::rendering::CURSOR_BLINK_DEFAULT_BLINKS) { "on" } else { "off" }));
                    {
                        let shell_val = if app.default_shell.is_empty() {
                            crate::pane::cached_shell().unwrap_or("pwsh.exe").to_string()
                        } else {
                            app.default_shell.clone()
                        };
                        output.push_str(&format!("default-shell {}\n", shell_val));
                    }
                    output.push_str(&format!("default-size {}\n",
                        crate::util::quote_arg_if_needed(&app.default_size)));
                    // Quoted the way tmux shows it: the default holds `"` and
                    // `\`, which go escaped inside the quotes (#862).
                    output.push_str(&format!("word-separators {}\n",
                        crate::util::quote_arg_if_needed(&app.word_separators)));
                    // tmux lists key-table with its root default; the value
                    // itself lives in builtin_text_options, skipped in the loop below.
                    output.push_str(&format!("key-table {}\n",
                        crate::util::quote_arg_if_needed(helpers::default_key_table(&app))));
                    if !app.pane_border_style.is_empty() {
                        output.push_str(&format!("pane-border-style \"{}\"\n", app.pane_border_style));
                    }
                    if !app.pane_active_border_style.is_empty() {
                        output.push_str(&format!("pane-active-border-style \"{}\"\n", app.pane_active_border_style));
                    }
                    if !app.pane_border_hover_style.is_empty() {
                        output.push_str(&format!("pane-border-hover-style \"{}\"\n", app.pane_border_hover_style));
                    }
                    if !app.status_style.is_empty() {
                        output.push_str(&format!("status-style \"{}\"\n", app.status_style));
                    }
                    output.push_str(&format!("status-bg {}\n", app.status_bg));
                    output.push_str(&format!("status-fg {}\n", app.status_fg));
                    if !app.status_left_style.is_empty() {
                        output.push_str(&format!("status-left-style \"{}\"\n", app.status_left_style));
                    }
                    if !app.status_right_style.is_empty() {
                        output.push_str(&format!("status-right-style \"{}\"\n", app.status_right_style));
                    }
                    output.push_str(&format!("status-interval {}\n", app.status_interval));
                    output.push_str(&format!("status-justify {}\n", app.status_justify));
                    output.push_str(&format!("window-status-format \"{}\"\n", app.window_status_format));
                    output.push_str(&format!("window-status-current-format \"{}\"\n", app.window_status_current_format));
                    if !app.window_status_style.is_empty() {
                        output.push_str(&format!("window-status-style \"{}\"\n", app.window_status_style));
                    }
                    if !app.window_status_current_style.is_empty() {
                        output.push_str(&format!("window-status-current-style \"{}\"\n", app.window_status_current_style));
                    }
                    if !app.window_status_activity_style.is_empty() {
                        output.push_str(&format!("window-status-activity-style \"{}\"\n", app.window_status_activity_style));
                    }
                    if !app.message_style.is_empty() {
                        output.push_str(&format!("message-style \"{}\"\n", app.message_style));
                    }
                    if !app.message_command_style.is_empty() {
                        output.push_str(&format!("message-command-style \"{}\"\n", app.message_command_style));
                    }
                    if !app.mode_style.is_empty() {
                        output.push_str(&format!("mode-style \"{}\"\n", app.mode_style));
                    }
                    // The built in options kept as text. The @user options
                    // are a request of their own (UserOptionListing), since
                    // the flags pick their table.
                    for (key, val) in &app.builtin_text_options {
                        if key == "key-table" { continue; }
                        output.push_str(&format!("{} \"{}\"\n", key, val));
                    }
                    // New options
                    output.push_str(&format!("main-pane-width {}\n", app.main_pane_width));
                    output.push_str(&format!("main-pane-height {}\n", app.main_pane_height));
                    output.push_str(&format!("status-left-length {}\n", app.status_left_length));
                    output.push_str(&format!("status-right-length {}\n", app.status_right_length));
                    output.push_str(&format!("window-size {}\n", app.window_size));
                    output.push_str(&format!("allow-passthrough {}\n", app.allow_passthrough));
                    output.push_str(&format!("sixel {}\n", app.sixel.as_str()));
                    output.push_str(&format!("set-clipboard {}\n", app.set_clipboard));
                    if !app.copy_command.is_empty() {
                        output.push_str(&format!("copy-command \"{}\"\n", app.copy_command));
                    }
                    output.push_str(&format!("allow-rename {}\n", if app.allow_rename { "on" } else { "off" }));
                    output.push_str(&format!("allow-set-title {}\n", if app.allow_set_title { "on" } else { "off" }));
                    output.push_str(&format!("bell-action {}\n", app.bell_action));
                    output.push_str(&format!("activity-action {}\n", app.activity_action));
                    output.push_str(&format!("silence-action {}\n", app.silence_action));
                    // One line per element, as tmux lists an array
                    // (cmd-show-options.c:156-192).
                    output.push_str(&app.update_environment.show_lines("update-environment", false));
                    if let Some(ref group) = app.session_group {
                        output.push_str(&format!("session-group \"{}\"\n", group));
                    }
                    let aliases = crate::command_alias::read(&app.command_aliases);
                    if !aliases.is_empty() {
                        output.push_str(&aliases.show_lines(false));
                    }
                    let _ = resp.send(output);
                }
                CtrlReq::SourceFile(path, done) => {
                    // `done` is the one-shot source-file's answer: sent at the
                    // end of this arm when the file kept no command, or by the
                    // source job once the file's commands have run.
                    // tmux's source-file only runs the file's commands
                    // (cmd-source-file.c): bindings made before it stay, so
                    // a `bind` from the CLI and the files a plugin manager
                    // sources one after another all survive. psmux keeps one
                    // deliberate difference: sourcing the server's STARTUP
                    // config is a reload and starts from the default
                    // bindings, so a config that stops saying `unbind-key -a`
                    // gets the defaults back on reload (#195, 266d414). tmux
                    // keeps them unbound until the server restarts.
                    if crate::config::is_startup_config(&app, &path) {
                        app.defaults_suppressed = false;
                        app.key_tables.clear();
                        crate::config::populate_default_bindings(&mut app);
                    }
                    // Options and bindings before the file's first command
                    // apply now; the commands, and every line after the first
                    // of them, come back in file order for the source job,
                    // which runs them one after another as tmux's queue does
                    // (issue #842). The -F form and globs are handled there.
                    let spawn_inputs = pool_spawn_inputs(&app);
                    let parsed = crate::config::source_runtime(&mut app, &path);
                    reconcile_pool_after_source(&mut app, &*pty_system, &spawn_inputs);
                    // A plugin the file declares before its first command
                    // starts its script now, as one declared after it does
                    // when the job replays the line.
                    drop(spawn_plugin_scripts(&mut app));
                    // A runtime source-file can record warnings (e.g. an
                    // unreadable path); flush them like the startup load does
                    // or they never reach config-warnings.log.
                    write_config_warnings_log(&app.config_warnings);
                    // source-file may change pane-border-status which
                    // affects pane content height (#288)
                    resize_all_panes(&mut app);
                    // Mark dirty so the client receives updated config
                    // (status bar, bindings, styles, etc.) on the next
                    // dump-state instead of getting an NC fast-path reply.
                    state_dirty = true;
                    meta_dirty = true;
                    match (parsed.lines.is_empty(), app.control_port, app.control_tx.clone()) {
                        (false, Some(port), Some(job_tx)) => {
                            // The job answers `done` once the last line ran.
                            // It starts from this source's own warnings, not
                            // the whole list, which may hold another job's.
                            if source_job::spawn_source_job(
                                port,
                                app.session_key.clone(),
                                job_tx,
                                parsed.lines,
                                parsed.errors.clone(),
                                parsed.errors,
                                done,
                                source_job::SourceJobKind::Source,
                            ) {
                                app.source_jobs_running += 1;
                            }
                        }
                        _ => {
                            // Nothing to run, or a file that sources itself,
                            // refused before any of it took effect.
                            if let Some(done) = done {
                                let _ = done.send(crate::types::SourceOutcome {
                                    output: String::new(),
                                    errors: parsed.errors,
                                });
                            }
                        }
                    }
                }
                CtrlReq::SourceReplay(item, resp) => {
                    // A config line a source job kept, now that the commands
                    // before it have run (issue #842).
                    let spawn_inputs = pool_spawn_inputs(&app);
                    let result = crate::config::replay_deferred_line(&mut app, &item);
                    reconcile_pool_after_source(&mut app, &*pty_system, &spawn_inputs);
                    // A `set -g @plugin` after the file's first command is
                    // replayed here, once the startup drain has run: its
                    // script starts now, in file order, as a `run-shell -b`
                    // would. It used to stay queued and never run.
                    drop(spawn_plugin_scripts(&mut app));
                    resize_all_panes(&mut app);
                    state_dirty = true;
                    meta_dirty = true;
                    let _ = resp.send(result);
                }
                CtrlReq::SourceReplayRun(items, resp) => {
                    // A run of kept config lines with no command between
                    // them, each handled as the SourceReplay arm handles one,
                    // all in this one turn of the loop so no frame shows the
                    // state halfway through the run (#1164).
                    let mut done = crate::types::SourceReplayRunResult::default();
                    let mut items = std::collections::VecDeque::from(items);
                    while let Some(item) = items.pop_front() {
                        let spawn_inputs = pool_spawn_inputs(&app);
                        let result = crate::config::replay_deferred_line(&mut app, &item);
                        reconcile_pool_after_source(&mut app, &*pty_system, &spawn_inputs);
                        drop(spawn_plugin_scripts(&mut app));
                        let nested = !result.deferred.is_empty();
                        done.results.push(result);
                        if nested {
                            break;
                        }
                    }
                    done.rest = items.into();
                    resize_all_panes(&mut app);
                    state_dirty = true;
                    meta_dirty = true;
                    let _ = resp.send(done);
                }
                CtrlReq::SourceJobDone { warnings, new_from, outcome, waiter } => {
                    // The source's warnings, the parse's and the commands',
                    // are reported now that the whole file has run. The
                    // commands' join the list, where the parse's already are:
                    // replacing it dropped those of a source that had
                    // finished while this one ran, from config-warnings.log
                    // and the status line (#853).
                    crate::config::finish_source_job_warnings(&mut app, &warnings, new_from);
                    write_config_warnings_log(&app.config_warnings);
                    state_dirty = true;
                    meta_dirty = true;
                    if let Some(waiter) = waiter {
                        let _ = waiter.send(outcome);
                    }
                }
                CtrlReq::MoveWindow { src, dst, detach, kill, renumber, after, before, resp } => {
                    // tmux cmd-move-window.c. Both outcomes mark the state
                    // dirty: an attached client renders its window list from
                    // the frame the server pushes, and with neither flag set
                    // the status bar kept the pre-move list until some
                    // UNRELATED command happened to dirty the state (#601).
                    let outcome = move_window_request(
                        &mut app, src.as_deref(), dst.as_deref(),
                        detach, kill, renumber, after, before);
                    match outcome {
                        Ok(()) => {
                            resize_all_panes(&mut app);
                            state_dirty = true;
                            meta_dirty = true;
                            let _ = resp.send(Ok(()));
                        }
                        Err(msg) => {
                            // Persistent (TUI) clients have no reply stream for
                            // this path; surface the error in the status bar
                            // like kill-window does. That message is only ever
                            // drawn if the frame is pushed, so it needs the
                            // dirty flag as much as the success path does.
                            app.status_message = Some((format!("move-window: {}", msg), Instant::now(), None));
                            state_dirty = true;
                            let _ = resp.send(Err(msg));
                        }
                    }
                }
                CtrlReq::SwapWindow { src, dst, detach, resp } => {
                    // The two windows trade Vec positions while `window_indices`
                    // stays put, so they exchange display numbers (tmux swap-window
                    // swaps the two winlinks' window pointers, leaving the indices
                    // and therefore the current window NUMBER alone).
                    // #559: a spec that resolves to no window is an error the
                    // caller must see (tmux: "can't find window: N", exit 1).
                    let resolved = (|| -> Result<(usize, usize), String> {
                        // A window of another session lives in another server.
                        // The resolver drops the session part, so `xa:0` named
                        // THIS session's window 0: the swap either exited 0 doing
                        // nothing or swapped two windows of the wrong session.
                        // Refuse it the way move-window does (#602 follow up).
                        for spec in [src.as_deref(), Some(dst.as_str())].into_iter().flatten() {
                            if let Some(s) = crate::commands::foreign_session_in_spec(&app, spec) {
                                return Err(crate::commands::cross_session_refusal("swap-window", &s));
                            }
                        }
                        let spos = match src.as_deref() {
                            Some(s) => app.resolve_window_spec(s, false)?.pos()
                                .ok_or_else(|| format!("can't find window: {}", s))?,
                            None => app.active_idx,
                        };
                        let tpos = app.resolve_window_spec(&dst, false)?.pos()
                            .ok_or_else(|| format!("can't find window: {}", dst))?;
                        Ok((spos, tpos))
                    })();
                    match resolved {
                        Err(msg) => {
                            let shown = if msg.starts_with("swap-window:") { msg.clone() } else { format!("swap-window: {}", msg) };
                            app.status_message = Some((shown, Instant::now(), None));
                            state_dirty = true;
                            let _ = resp.send(Err(msg));
                        }
                        Ok((spos, tpos)) => {
                            if spos != tpos {
                                app.windows.swap(spos, tpos);
                                // tmux only re-selects WITH -d, and it selects the
                                // DESTINATION index (cmd-swap-window.c), which now
                                // holds the window that used to be the source.
                                if detach && tpos < app.windows.len() {
                                    let prev = app.active_idx;
                                    if prev != tpos {
                                        app.last_window_idx = prev;
                                        app.active_idx = tpos;
                                    }
                                }
                                resize_all_panes(&mut app);
                            }
                            // The window LIST changed even though no pane
                            // content did, so the dump-state fast path would
                            // answer "NC" and the attached client would keep
                            // rendering the old order (#601).
                            state_dirty = true;
                            meta_dirty = true;
                            // psmux extension, symmetric with after-swap-pane,
                            // which has fired since long before #691 while
                            // after-swap-window fired nothing. Upstream tmux
                            // gives neither command a hook (cmd-swap-window.c
                            // `.flags = 0`, and no swap-window entry in
                            // options-table.c's after hook list), so docs must
                            // call both psmux's own.
                            hook_event = Some("after-swap-window");
                            let _ = resp.send(Ok(()));
                        }
                    }
                }
                CtrlReq::LinkWindowReq { ref src, ref dst, detach, kill, after, before, ref resp } => {
                    // link-window: within a single session, create a linked window
                    // referencing the source window. Since PTY handles can't be shared
                    // across windows, this spawns a new shell and marks it as linked.
                    //
                    // `-s` and `-t` are RAW specs resolved by the shared #602
                    // resolver, so a session qualified source (`-s sess:0`)
                    // reads, and a destination index that no window holds yet
                    // is a free slot rather than an error
                    // (CMD_FIND_WINDOW_INDEX, cmd-move-window.c:83). Both used
                    // to be `trim_start_matches(':').parse::<usize>()`, which
                    // read neither (#693 item 1).
                    let resolved = (|| -> Result<(usize, Option<usize>), String> {
                        // One window shared by two sessions cannot be
                        // expressed by two servers: refuse it rather than
                        // link this session's window of the same number.
                        for spec in [src.as_deref(), dst.as_deref()].into_iter().flatten() {
                            if let Some(s) = crate::commands::foreign_session_in_spec(&app, spec) {
                                return Err(crate::commands::cross_session_refusal("link-window", &s));
                            }
                        }
                        let spos = match src.as_deref() {
                            Some(s) => app.resolve_window_spec(s, false)?.pos()
                                .ok_or_else(|| format!("can't find window: {}", s))?,
                            None => app.active_idx,
                        };
                        let didx = match dst.as_deref() {
                            Some(d) => Some(match app.resolve_window_spec(d, true)? {
                                crate::types::WindowTarget::Pos(p) => app.win_display_index(p),
                                crate::types::WindowTarget::FreeIndex(i) => i,
                            }),
                            None => None,
                        };
                        Ok((spos, didx))
                    })();
                    match resolved {
                        Err(msg) => {
                            app.status_message = Some((format!("link-window: {}", msg), std::time::Instant::now(), None));
                            let _ = resp.send(Err(msg));
                        }
                        Ok((spos, didx)) => {
                            // -a / -b shuffle the destination up so the link
                            // lands after / before it (cmd-move-window.c:94).
                            let mut didx = didx;
                            if after || before {
                                if let Some(i) = didx.as_mut() {
                                    if after { *i += 1; }
                                    app.shuffle_window_indices_up(*i);
                                }
                            }
                            // -k kills whatever already holds the destination,
                            // otherwise an occupied index is tmux's
                            // "index in use: N" at exit 1 (server_link_window).
                            let occupied = didx.and_then(|i| app.win_pos(i));
                            // tmux selects the new link when -k removes the
                            // current window, -d or not (server_link_window,
                            // server-fn.c: "Force select/redraw if current").
                            let detach = detach && !(kill && occupied == Some(app.active_idx));
                            let mut refused = None;
                            if let Some(pos) = occupied {
                                if kill {
                                    crate::copy_mode::remove_keeping_modes(&mut app, |app| {
                                        let mut win = app.windows.remove(pos);
                                        kill_all_children(&mut win.root);
                                        app.on_window_removed(pos);
                                        // The current window slides down with the
                                        // ones after the occupant, so -d keeps it.
                                        if pos < app.active_idx {
                                            app.active_idx -= 1;
                                        }
                                        if app.active_idx >= app.windows.len() && !app.windows.is_empty() {
                                            app.active_idx = app.windows.len() - 1;
                                        }
                                    });
                                    notify_events.push("window-unlinked");
                                } else {
                                    refused = Some(format!("index in use: {}", didx.unwrap_or(0)));
                                }
                            }
                            if let Some(msg) = refused {
                                app.status_message = Some((format!("link-window: {}", msg), std::time::Instant::now(), None));
                                let _ = resp.send(Err(msg));
                            } else {
                            // The source slid down too when it came after the
                            // occupant, or the window after it was linked.
                            let spos = match occupied {
                                Some(p) if kill && p < spos => spos - 1,
                                _ => spos,
                            };
                            let spos = spos.min(app.windows.len().saturating_sub(1));
                            let src_id = app.windows[spos].id;
                            let src_name = app.windows[spos].name.clone();
                            let prev_active_id = app.windows.get(app.active_idx).map(|w| w.id);
                            let pty_system = portable_pty::native_pty_system();
                            match crate::pane::create_window(&*pty_system, &mut app, None, None, false) {
                                Ok(()) => {
                                    let new_idx = app.windows.len() - 1;
                                    app.windows[new_idx].linked_from = Some(src_id);
                                    app.windows[new_idx].name = src_name;
                                    let new_id = app.windows[new_idx].id;
                                    if let Some(d) = didx {
                                        if app.window_indices_valid() {
                                            // d is a display index; place the newly
                                            // created (active) linked window there.
                                            app.move_active_window_to_index(d);
                                        } else if d < new_idx {
                                            let win = app.windows.remove(new_idx);
                                            app.windows.insert(d, win);
                                            if app.active_idx > d && app.active_idx <= new_idx {
                                                app.active_idx = app.active_idx.saturating_sub(1);
                                            }
                                        }
                                    }
                                    // Without -d the linked window is selected
                                    // (tmux passes !dflag to server_link_window);
                                    // with -d the current window stays put.
                                    if detach {
                                        // Back to the window that had the focus,
                                        // with its own mode: create_window parked it.
                                        if let Some(p) = prev_active_id
                                            .and_then(|id| app.windows.iter().position(|w| w.id == id))
                                        {
                                            switch_with_copy_save(&mut app, |app| { app.active_idx = p; });
                                        }
                                    } else if let Some(p) = app.windows.iter().position(|w| w.id == new_id) {
                                        if p != app.active_idx {
                                            app.last_window_idx = app.active_idx;
                                        }
                                        app.active_idx = p;
                                    }
                                    resize_all_panes(&mut app);
                                    meta_dirty = true;
                                    hook_event = Some("window-linked");
                                    let _ = resp.send(Ok(()));
                                }
                                Err(e) => {
                                    let msg = format!("create window failed: {}", e);
                                    app.status_message = Some((format!("link-window: {}", msg), std::time::Instant::now(), None));
                                    let _ = resp.send(Err(msg));
                                }
                            }
                            }
                        }
                    }
                    // Every arm above changes something a client shows (a
                    // status message on the refusals, the window list on
                    // success), so one mark here covers them all.
                    state_dirty = true;
                }
                CtrlReq::UnlinkWindowReq { ref target, ref resp } => {
                    // tmux's unlink branch acts on `target->wl`
                    // (cmd-kill-window.c:75-83), the window its own `-t` named.
                    // psmux always removed `app.active_idx` and only looked
                    // right because the generic temp focus had moved the active
                    // window onto the target first (#693 item 2).
                    let resolved = match target.as_deref() {
                        Some(t) => app.resolve_window_spec(t, false)
                            .and_then(|w| w.pos().ok_or_else(|| format!("can't find window: {}", t))),
                        None => Ok(app.active_idx),
                    };
                    match resolved {
                        Err(msg) => {
                            app.status_message = Some((format!("unlink-window: {}", msg), std::time::Instant::now(), None));
                            state_dirty = true;
                            let _ = resp.send(Err(msg));
                        }
                        Ok(removed_pos) if app.windows.len() > 1 => {
                            crate::copy_mode::remove_keeping_modes(&mut app, |app| {
                                let mut win = app.windows.remove(removed_pos);
                                kill_all_children(&mut win.root);
                                app.on_window_removed(removed_pos);
                                if removed_pos < app.active_idx {
                                    app.active_idx -= 1;
                                }
                                if app.active_idx >= app.windows.len() {
                                    app.active_idx = app.windows.len() - 1;
                                }
                            });
                            resize_all_panes(&mut app);
                            meta_dirty = true;
                            state_dirty = true;
                            hook_event = Some("window-unlinked");
                            let _ = resp.send(Ok(()));
                        }
                        Ok(_) => { let _ = resp.send(Ok(())); }
                    }
                }
                CtrlReq::SelectWindowSpec { ref spec, ref pane, relative, toggle, ref resp } => {
                    // Every symbolic and offset form goes through the same
                    // resolver move-window and swap-window have used since
                    // #602; select-window simply never called it (#693 item 4).
                    // -n/-p/-l keep the hooks of NextWindow, PrevWindow and
                    // LastWindow: before-select-window for the first two only.
                    // A target that names nothing runs no hook at all: tmux
                    // resolves the target before the command runs, so a miss
                    // never reaches it. The target is resolved again after
                    // the hook, which may have moved or killed windows.
                    let resolved = match temp_target::select_window_target_pos(&app, spec, pane.as_deref()) {
                        Err(msg) => Err(msg),
                        Ok(_) => {
                            if relative != Some(crate::types::RelativeWindow::Last) {
                                if let Some(cmds) = app.hooks.get("before-select-window") { let cmds = cmds.clone(); crate::commands::run_hook_commands(&mut app, &cmds); }
                            }
                            temp_target::select_window_target_pos(&app, spec, pane.as_deref())
                        }
                    };
                    match resolved {
                        Ok(pos) => match relative {
                            // `-T` on the current window selects the last
                            // one; with none it is an error and no after
                            // hook runs (cmd-select-window.c:131-138).
                            None => match temp_target::select_window_destination(&app, pos, toggle) {
                                Ok(dest) => {
                                    focus_window_at(&mut app, dest);
                                    meta_dirty = true;
                                    hook_event = Some("after-select-window");
                                    let _ = resp.send(Ok(()));
                                }
                                Err(msg) => {
                                    app.status_message = Some((msg.clone(), std::time::Instant::now(), None));
                                    state_dirty = true;
                                    let _ = resp.send(Err(msg));
                                }
                            },
                            // The target was only checked; the move is the
                            // one NextWindow and PrevWindow make.
                            Some(crate::types::RelativeWindow::Next) => {
                                if !app.windows.is_empty() { switch_with_copy_save(&mut app, |app| { app.last_window_idx = app.active_idx; app.active_idx = (app.active_idx + 1) % app.windows.len(); }); resize_all_panes(&mut app); } meta_dirty = true; hook_event = Some("after-select-window");
                                let _ = resp.send(Ok(()));
                            }
                            Some(crate::types::RelativeWindow::Prev) => {
                                if !app.windows.is_empty() { switch_with_copy_save(&mut app, |app| { app.last_window_idx = app.active_idx; app.active_idx = (app.active_idx + app.windows.len() - 1) % app.windows.len(); }); resize_all_panes(&mut app); } meta_dirty = true; hook_event = Some("after-select-window");
                                let _ = resp.send(Ok(()));
                            }
                            // And the one LastWindow makes, with its error.
                            Some(crate::types::RelativeWindow::Last) => match app.last_window_pos() {
                                Some(last) => {
                                    switch_with_copy_save(&mut app, |app| {
                                        let tmp = app.active_idx;
                                        app.active_idx = last;
                                        app.last_window_idx = tmp;
                                    });
                                    meta_dirty = true;
                                    hook_event = Some("after-select-window");
                                    let _ = resp.send(Ok(()));
                                }
                                None => { let _ = resp.send(Err("no last window".to_string())); }
                            },
                        },
                        Err(msg) => {
                            app.status_message = Some((format!("select-window: {}", msg), std::time::Instant::now(), None));
                            state_dirty = true;
                            let _ = resp.send(Err(msg));
                        }
                    }
                }
                CtrlReq::SetSessionGroup(group_name) => {
                    app.session_group = Some(group_name);
                    state_dirty = true;
                }
                CtrlReq::FindWindow(resp, pattern) => {
                    let mut output = String::new();
                    for (i, win) in app.windows.iter().enumerate() {
                        if win.name.contains(&pattern) {
                            output.push_str(&format!("{}: {} []\n", app.win_display_index(i), win.name));
                        }
                    }
                    let _ = resp.send(output);
                }
                CtrlReq::PipePane(cmd, stdin, stdout, toggle, mut reply) => {
                    // The `-t` target (if any) was temp-focused by the connection
                    // layer before this request ran, so the active pane here IS the
                    // requested target pane (issue #440 defect 2). The pipe binds to
                    // this concrete pane_id and keeps receiving that pane's output
                    // even after focus moves elsewhere.
                    let win = &app.windows[app.active_idx];
                    let pane_id = get_active_pane_id(&win.root, &win.active_path).unwrap_or(0);
                    service_pipe_panes(&mut app);
                    let has_existing = app.pipe_panes.iter().any(|p| p.pane_id == pane_id);
                    let mut outcome = String::new();
                    // Closing/replacing drops only this pipe's owned handles.
                    if let Some(idx) = app.pipe_panes.iter().position(|p| p.pane_id == pane_id) {
                        app.pipe_panes.remove(idx);
                    }
                    if !cmd.is_empty() && !(toggle && has_existing) {
                        // Direct file sink: the canonical tmux logging idiom
                        // `cat > file` / `cat >> file` cannot work through the
                        // Windows sink shell — PowerShell's `cat` is the
                        // Get-Content alias, never reads stdin, and exits at
                        // once, so the redirect left a 0-byte file with rc 0.
                        // Service the idiom in-process instead: the reader
                        // thread tees the pane's raw ConPTY bytes straight
                        // into the file (byte-faithful, no shell, no child to
                        // fail silently). Output direction only; `-I` and
                        // every other command shape keep the shell sink.
                        let file_sink = if stdout && !stdin {
                            crate::util::parse_cat_file_sink(&cmd)
                        } else {
                            None
                        };
                        if let Some((path, append)) = file_sink {
                            // The open runs on the server's single event loop,
                            // so it must never be a call that can stall or hit
                            // a device. A local CreateFile is microseconds;
                            // UNC/remote-drive resolution against an
                            // unreachable host blocks for tens of seconds and
                            // would freeze every pane, and a DOS device name
                            // opens the DEVICE (`cat > CON` would tee VT bytes
                            // into the server's own console). All of those are
                            // refused loudly; a sink command that reads stdin
                            // runs as a child process and stalls only itself.
                            // Known residual: a local directory junction that
                            // resolves to an unreachable target can still
                            // stall the open.
                            if let Some(reason) = crate::util::refuse_file_sink_path(&path) {
                                outcome = format!("ERROR: pipe-pane: {}: {}", reason, path);
                            } else if file_sink_drive_is_remote(&path) {
                                outcome = format!(
                                    "ERROR: pipe-pane: remote drive not supported for the direct file sink (use a sink command that reads stdin): {}",
                                    path
                                );
                            } else {
                            let mut opts = std::fs::OpenOptions::new();
                            opts.create(true).write(true);
                            if append { opts.append(true); } else { opts.truncate(true); }
                            match opts.open(&path) {
                                Ok(file) => {
                                    if let Ok(mut writers) = crate::types::PIPE_WRITERS.lock() {
                                        let output: crate::pipe_pane::PipeWriter =
                                            std::sync::Arc::new(std::sync::Mutex::new(Box::new(file)));
                                        writers.push((pane_id, output.clone()));
                                        crate::types::PIPE_PANE_COUNT
                                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                        app.pipe_panes.push(PipePaneState {
                                            pane_id, process: None, input: None,
                                            pending: None, output: Some(std::sync::Arc::downgrade(&output)),
                                        });
                                    } else {
                                        // Poisoned registry: recording the pane as
                                        // piped with no writer would be exactly the
                                        // phantom pipe this change removes.
                                        outcome =
                                            "ERROR: pipe-pane: writer registry unavailable".to_string();
                                    }
                                }
                                Err(e) => {
                                    outcome = format!("ERROR: pipe-pane: can't open {}: {}", path, e);
                                }
                            }
                            }
                            // The reply channel only reaches the one-shot CLI;
                            // a pipe-pane issued from a key binding or the
                            // command prompt discards it, so mirror the
                            // failure on the status bar (same surface the
                            // shell-sink spawn failure below uses).
                            if !outcome.is_empty() {
                                app.status_message = Some((
                                    outcome.trim_start_matches("ERROR: ").to_string(),
                                    std::time::Instant::now(),
                                    None,
                                ));
                            }
                        } else {
                        // Start new pipe. Answer "accepted" BEFORE spawning:
                        // CreateProcess can stall for seconds on a cold
                        // antivirus scan of the shell image, and holding the
                        // reply hostage to it turns a successful pipe-pane
                        // into a client-side timeout error. A spawn failure
                        // is still not recorded (no phantom pipe) and is
                        // surfaced on the status bar below.
                        if let Some(tx) = reply.take() {
                            let _ = tx.send(String::new());
                        }
                        let (shell_prog, shell_args) = crate::commands::resolve_run_shell();
                        let spawn_result = {
                            let mut c = std::process::Command::new(&shell_prog);
                            for a in &shell_args { c.arg(a); }
                            c.arg(&cmd);
                            c.stdin(if stdout { std::process::Stdio::piped() } else { std::process::Stdio::null() });
                            c.stdout(if stdin { std::process::Stdio::piped() } else { std::process::Stdio::null() });
                            c.stderr(std::process::Stdio::null());
                            { use crate::platform::HideWindowCommandExt; c.hide_window(); }
                            c.spawn()
                        };
                        match spawn_result {
                            Ok(mut child) => {
                                let mut output = None;
                                if stdout {
                                    if let Some(handle) = child.stdin.take() {
                                        let sink: crate::pipe_pane::PipeWriter =
                                            std::sync::Arc::new(std::sync::Mutex::new(Box::new(handle)));
                                        if let Ok(mut writers) = crate::types::PIPE_WRITERS.lock() {
                                            writers.push((pane_id, sink.clone()));
                                            crate::types::PIPE_PANE_COUNT
                                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                            output = Some(std::sync::Arc::downgrade(&sink));
                                        }
                                    }
                                }
                                let input = if stdin { child.stdout.take() } else { None };
                                app.pipe_panes.push(PipePaneState {
                                    pane_id, process: Some(child), input,
                                    pending: None, output,
                                });
                            }
                            Err(e) => {
                                // A sink that never started must not be recorded:
                                // the dead entry made a later `-o` toggle OFF a
                                // nonexistent pipe and hid the failure behind rc 0
                                // (`spawn().ok()` swallowed the error). The reply
                                // was already sent, so report where run-shell -b
                                // reports its spawn failures: the status bar.
                                app.status_message = Some((
                                    format!("pipe-pane: can't spawn sink: {}", e),
                                    std::time::Instant::now(),
                                    None,
                                ));
                            }
                        }
                        }
                    }

                    if let Some(reply) = reply {
                        let _ = reply.send(outcome);
                    }
                }
                CtrlReq::SelectLayout(layout, reply) => {
                    unzoom_if_zoomed(&mut app);
                    let applied = apply_layout(&mut app, &layout);
                    if let Some(reply) = reply {
                        let _ = reply.send(applied.as_ref().err().cloned().unwrap_or_default());
                    }
                    resize_all_panes(&mut app);
                    meta_dirty = true;
                    state_dirty = true;
                    // tmux gives select-layout the generic after hook:
                    // cmd-select-layout.c:41 `.flags = CMD_AFTERHOOK`, which
                    // cmd-queue.c:635 turns into one `after-select-layout`
                    // (issue #691, it fired nothing before).
                    if applied.is_ok() { hook_event = Some("after-select-layout"); }
                }
                CtrlReq::NextLayout => {
                    unzoom_if_zoomed(&mut app);
                    cycle_layout(&mut app);
                    resize_all_panes(&mut app);
                    meta_dirty = true;
                    state_dirty = true;
                }
                CtrlReq::ListClients(resp) => {
                    // Emit exactly one row per real registered client. When the
                    // registry is empty (a detached session, or every client has
                    // been reaped) the output is empty, matching tmux, which
                    // prints nothing for a session with no attached clients.
                    //
                    // Issue #434: an old "backward compat" branch synthesized a
                    // phantom `/dev/pts/0` row from session geometry whenever the
                    // registry was empty. That fabricated a ghost client for a
                    // detached session that had never been attached, and left a
                    // stale row behind after a clean detach reaped the last real
                    // client, even though `#{session_attached}` correctly read 0.
                    // The registry is the single source of truth here, exactly as
                    // it already is for the ListClientsFormat (-F) path below.
                    //
                    // Issue #724: the row is tmux's LIST_CLIENTS_TEMPLATE,
                    // expanded for each client in turn.
                    let fmt = crate::format::default_list_clients_format();
                    let _ = resp.send(crate::format::format_list_clients(&app, fmt, None));
                }
                CtrlReq::ListClientsFormat(resp, fmt, filter) => {
                    // Every row is expanded for ITS client, so `#{client_pid}`,
                    // `#{client_readonly}` and the rest tell clients apart
                    // (issue #724; this used to be a string replace of eight
                    // names that the CLI never even forwarded -F to).
                    let _ = resp.send(crate::format::format_list_clients(&app, &fmt, filter.as_deref()));
                }
                CtrlReq::SetClientReadonly(cid, readonly) => {
                    if let Some(info) = app.client_registry.get_mut(&cid) {
                        info.readonly = readonly;
                    }
                }
                CtrlReq::SetClientIgnoreSize(cid, ignore) => {
                    // Only an attached client carries the flag; it goes with
                    // the client (reap_client).
                    let changed = if ignore {
                        app.client_registry.contains_key(&cid) && app.ignore_size_clients.insert(cid)
                    } else {
                        app.ignore_size_clients.remove(&cid)
                    };
                    if changed && crate::resize_window::refresh_dynamic_window_sizes(&mut app) {
                        resize_all_panes(&mut app);
                        state_dirty = true;
                        meta_dirty = true;
                    }
                }
                CtrlReq::SetClientFocus(cid, focused) => {
                    if let Some(info) = app.client_registry.get_mut(&cid) {
                        info.focused = focused;
                    }
                }
                CtrlReq::ForceDetachClient(target_cid) => {
                    // Force-detach a specific client by shutting down its TCP stream
                    app.client_sizes.remove(&target_cid);
                    let removed = app.client_registry.remove(&target_cid);
                    let was_present = removed.is_some();
                    // The name it was listed under (issue #724: no longer
                    // always derived from the connection id).
                    let detached_name = removed
                        .map(|ci| ci.tty_name)
                        .unwrap_or_else(|| crate::types::client_tty_name(target_cid, None));
                    if was_present {
                        app.attached_clients = app.attached_clients.saturating_sub(1);
                    }
                    if app.latest_client_id == Some(target_cid) {
                        app.latest_client_id = app.client_registry.keys().max().copied();
                    }
                    // Send a clean DETACH directive first so the client exits instead
                    // of treating the stream drop as a transient disconnect and
                    // reconnecting.
                    let told = crate::types::send_directive_to_client(target_cid, "DETACH");
                    // Shut down the TCP stream to force disconnect: at once
                    // when the client was not told, otherwise once its writer
                    // has flushed the DETACH, off this loop.
                    if !control::detach_control_client(&mut app, target_cid) {
                        if told { crate::types::shutdown_client_stream_after_flush(target_cid); }
                        else { crate::types::shutdown_client_stream(target_cid); }
                    }
                    // Recompute dynamic windows from the remaining clients.
                    if crate::resize_window::refresh_dynamic_window_sizes(&mut app) {
                        resize_all_panes(&mut app);
                    }
                    // Fire detach notification
                    control::emit_notification(&app, crate::types::ControlNotification::ClientDetached {
                        client: detached_name,
                    });
                    hook_event = Some("client-detached");
                    if app.attached_clients == 0 && app.destroy_unattached {
                        destroy_unattached_exit(&mut app, &mut session_guard);
                    }
                }
                CtrlReq::ForceDetachClientByTty(tty, kill_parent) => {
                    // Look up the client by name the way tmux's cmd_find_client
                    // does (tty, tty without /dev/, trailing colon; #724).
                    let target_cid: Option<u64> = resolve_detach_target(&app, &tty);
                    let tty = target_cid
                        .and_then(|cid| app.client_registry.get(&cid))
                        .map(|ci| ci.tty_name.clone())
                        .unwrap_or(tty);
                    if let Some(cid) = target_cid {
                        // Send a clean directive first so the client exits instead of
                        // reconnecting on the stream drop. -P also kills the parent.
                        // A failed send means the client is already gone, and its
                        // stream is shut at once.
                        let directive = if kill_parent { "DETACH-KILL-PARENT" } else { "DETACH" };
                        let told = crate::types::send_directive_to_client(cid, directive);
                        app.client_sizes.remove(&cid);
                        let was_present = app.client_registry.remove(&cid).is_some();
                        if was_present {
                            app.attached_clients = app.attached_clients.saturating_sub(1);
                        }
                        if app.latest_client_id == Some(cid) {
                            app.latest_client_id = app.client_registry.keys().max().copied();
                        }
                        if !control::detach_control_client(&mut app, cid) {
                            if told { crate::types::shutdown_client_stream_after_flush(cid); }
                            else { crate::types::shutdown_client_stream(cid); }
                        }
                        if crate::resize_window::refresh_dynamic_window_sizes(&mut app) {
                            resize_all_panes(&mut app);
                        }
                        control::emit_notification(&app, crate::types::ControlNotification::ClientDetached {
                            client: tty.clone(),
                        });
                        hook_event = Some("client-detached");
                        // The last client of a destroy-unattached session
                        // takes the session with it, as every other detach
                        // arm does.
                        if was_present && app.attached_clients == 0 && app.destroy_unattached {
                            destroy_unattached_exit(&mut app, &mut session_guard);
                        }
                    }
                }
                CtrlReq::DetachAllOtherClients(except_cid, except_tty, kill_parent) => {
                    // Detach all clients except the sender (`except_cid`;
                    // u64::MAX or a one-shot connection id means none) and the
                    // client `-t` names: tmux's `detach-client -a -t X`
                    // detaches every client but X.
                    let targets = detach_others_targets(&app, except_cid, except_tty.as_deref());
                    // Send a clean directive to each target first so they exit instead
                    // of reconnecting on the stream drop. -P also kills the parent.
                    let directive = if kill_parent { "DETACH-KILL-PARENT" } else { "DETACH" };
                    let mut told: std::collections::HashSet<u64> = std::collections::HashSet::new();
                    for (cid, _) in &targets {
                        if crate::types::send_directive_to_client(*cid, directive) { told.insert(*cid); }
                    }
                    for (cid, tty) in &targets {
                        app.client_sizes.remove(cid);
                        if app.client_registry.remove(cid).is_some() {
                            app.attached_clients = app.attached_clients.saturating_sub(1);
                        }
                        // A told client's stream closes once its writer has
                        // flushed the DETACH, off this loop; it used to cost a
                        // 50 ms sleep of the whole server here.
                        if !control::detach_control_client(&mut app, *cid) {
                            if told.contains(cid) { crate::types::shutdown_client_stream_after_flush(*cid); }
                            else { crate::types::shutdown_client_stream(*cid); }
                        }
                        control::emit_notification(&app, crate::types::ControlNotification::ClientDetached {
                            client: tty.clone(),
                        });
                    }
                    if !targets.is_empty() {
                        if app.latest_client_id.map_or(false, |c| !app.client_registry.contains_key(&c)) {
                            app.latest_client_id = app.client_registry.keys().max().copied();
                        }
                        if crate::resize_window::refresh_dynamic_window_sizes(&mut app) {
                            resize_all_panes(&mut app);
                        }
                        hook_event = Some("client-detached");
                    }
                    if app.attached_clients == 0 && app.destroy_unattached {
                        destroy_unattached_exit(&mut app, &mut session_guard);
                    }
                }
                CtrlReq::DetachAllClients(kill_parent) => {
                    // Detach every attached client of this session.
                    let targets: Vec<(u64, String)> = app.client_registry.iter()
                        .map(|(cid, ci)| (*cid, ci.tty_name.clone()))
                        .collect();
                    // Send a clean directive to each client first so they exit instead
                    // of reconnecting on the stream drop. -P also kills the parent.
                    let directive = if kill_parent { "DETACH-KILL-PARENT" } else { "DETACH" };
                    let mut told: std::collections::HashSet<u64> = std::collections::HashSet::new();
                    for (cid, _) in &targets {
                        if crate::types::send_directive_to_client(*cid, directive) { told.insert(*cid); }
                    }
                    for (cid, tty) in &targets {
                        app.client_sizes.remove(cid);
                        if app.client_registry.remove(cid).is_some() {
                            app.attached_clients = app.attached_clients.saturating_sub(1);
                        }
                        // A told client's stream closes once its writer has
                        // flushed the DETACH, off this loop; it used to cost a
                        // 50 ms sleep of the whole server here.
                        if !control::detach_control_client(&mut app, *cid) {
                            if told.contains(cid) { crate::types::shutdown_client_stream_after_flush(*cid); }
                            else { crate::types::shutdown_client_stream(*cid); }
                        }
                        control::emit_notification(&app, crate::types::ControlNotification::ClientDetached {
                            client: tty.clone(),
                        });
                    }
                    if !targets.is_empty() {
                        app.latest_client_id = None;
                        app.client_prefix_active = false;
                        app.current_key_table = None;
                        if crate::resize_window::refresh_dynamic_window_sizes(&mut app) {
                            resize_all_panes(&mut app);
                        }
                        hook_event = Some("client-detached");
                    }
                    if app.attached_clients == 0 && app.destroy_unattached {
                        destroy_unattached_exit(&mut app, &mut session_guard);
                    }
                }
                CtrlReq::SetClientLastSession(cid, prev) => {
                    if let Some(info) = app.client_registry.get_mut(&cid) {
                        info.last_session = Some(prev);
                    }
                }
                CtrlReq::SwitchClient(target, flag, resp_tx) => {
                    // Resolve the target session name based on the flag
                    let current = app.port_file_base();
                    // This server's own `-L` namespace, as tmux's switch-client
                    // only ever sees the sessions of the server it runs on. The
                    // unscoped listing held only default namespace bases, so
                    // under -L `-l` never found the (namespaced) last session
                    // and `-n`/`-p`, finding no current session in the list,
                    // moved the client into the DEFAULT namespace's first one.
                    let all_sessions = crate::session::list_session_names_ns(app.socket_name.as_deref());
                    // Last session, taken from THIS client's own history
                    // (issue #566): never the data-dir-global `last_session`
                    // file, which every attach overwrites with the session
                    // being entered. No recorded previous session is "no last
                    // session", as tmux reports for a client that has not moved.
                    let last = app.latest_client_id
                        .and_then(|cid| app.client_registry.get(&cid))
                        .and_then(|info| info.last_session.clone());
                    let resolved = crate::session::resolve_switch_client(
                        flag,
                        &target,
                        &current,
                        &all_sessions,
                        last.as_deref(),
                        app.socket_name.as_deref(),
                    );
                    // #566: every branch now reports its outcome on the optional
                    // channel as well as on the TUI status line, because a
                    // one-shot CLI caller never sees a status line and so could
                    // not tell a completed switch from a silent no-op.
                    let mut reply = "OK".to_string();
                    match resolved {
                        Some(ref sess) if sess != &current => {
                            // Signal the attached client to switch by sending a directive
                            if let Some(cid) = app.latest_client_id {
                                crate::types::send_directive_to_client(cid, &format!("SWITCH {}", sess));
                            } else {
                                // No specific client ID, send to all attached clients
                                crate::types::send_directive_to_all_clients(&format!("SWITCH {}", sess));
                            }
                        }
                        Some(_) => {
                            // Target is the same as current session
                            app.status_message = Some(("switch-client: already on that session".to_string(), std::time::Instant::now(), None));
                            state_dirty = true;
                        }
                        None => {
                            let msg = if flag == 't' && !target.is_empty() {
                                format!("switch-client: session not found: {}", target)
                            } else if flag == 'l' {
                                "switch-client: no last session".to_string()
                            } else if all_sessions.len() <= 1 {
                                "switch-client: only one session available".to_string()
                            } else {
                                "switch-client: no target session".to_string()
                            };
                            reply = format!("ERROR {}", msg);
                            app.status_message = Some((msg, std::time::Instant::now(), None));
                            state_dirty = true;
                        }
                    }
                    if let Some(rtx) = resp_tx {
                        let _ = rtx.send(reply);
                    }
                }
                CtrlReq::SwitchClientTarget(raw, resp_tx) => {
                    // #483: `switch-client -t <target>` with a full
                    // session:window.pane / @window / %pane spec. Switch the
                    // client's session AND select the addressed window/pane, and
                    // validate the target exists so the CLI can exit non-zero.
                    let now = std::time::Instant::now();
                    let current = app.port_file_base();
                    // Resolve inside this server's own `-L` namespace. The
                    // unscoped listing skips every namespaced base, so on a
                    // `-L` socket it came back empty and any `-t <session>`
                    // failed with "can't find session" even though the target
                    // was right there in `list-sessions`. Registry bases carry
                    // the `<ns>__` prefix while the user types the bare name,
                    // so the request is qualified before it is matched.
                    let nav_ns = crate::session::session_namespace(&current).map(|s| s.to_string());
                    let all_sessions = crate::session::list_session_names_ns(nav_ns.as_deref());
                    let qualify = |name: &str| match nav_ns.as_deref() {
                        Some(ns) => format!("{}__{}", ns, name),
                        None => name.to_string(),
                    };
                    let pt = crate::cli::parse_target(&raw);
                    let sess_req = pt.session.clone().filter(|s| !s.is_empty());

                    // Resolve destination session: explicit prefix, else current.
                    let target_session = match &sess_req {
                        Some(s) => {
                            let q = qualify(s);
                            if all_sessions.contains(&q) {
                                Some(q)
                            } else {
                                all_sessions.iter().find(|x| x.starts_with(&q)).cloned()
                            }
                        }
                        None => Some(current.clone()),
                    };

                    let outcome: Result<bool, String> = match target_session {
                        None => Err(format!("can't find session: {}", sess_req.clone().unwrap_or_default())),
                        Some(dest) => {
                            let same_session = dest == current;
                            if !same_session {
                                // Cross-session (#483): if the target also names
                                // a window/pane, pre-select it on the DESTINATION
                                // server (one server per session) so the client
                                // lands there after it re-attaches, then signal
                                // the client to re-attach to dest.
                                //
                                // #555: the window/pane component is resolved on
                                // the destination BEFORE anything is signalled.
                                // The old shape forwarded the pre-select
                                // fire-and-forget (FocusWindow silently no-ops on
                                // a miss) and emitted SWITCH unconditionally, so
                                // an unresolvable cross-session component exited
                                // 0 and switched anyway, while the identical
                                // same-session target correctly errored — a
                                // driver's exit code was right exactly half the
                                // time. resolve_session also replaces the
                                // hand-rolled port-file/key reads.
                                match crate::cross_session::resolve_session(&dest) {
                                    // Report the name the user typed, not the
                                    // `<ns>__` registry base it resolved to.
                                    Err(_) => Err(format!(
                                        "can't find session: {}",
                                        sess_req.clone().unwrap_or_else(|| dest.clone())
                                    )),
                                    Ok((port, key)) => {
                                        match crate::cross_session::validate_switch_target(port, &key, &pt) {
                                            Err(e) => Err(e),
                                            Ok(()) => {
                                                // tmux's cmd-switch-client sets BOTH the
                                                // session's current window and the
                                                // window's active pane (test_issue483:
                                                // dstWin=0 dstPane=1 when only the pane
                                                // was selected).
                                                crate::cross_session::preselect_window_pane(port, &key, &raw, &pt);
                                                if let Some(cid) = app.latest_client_id {
                                                    crate::types::send_directive_to_client(cid, &format!("SWITCH {}", dest));
                                                } else {
                                                    crate::types::send_directive_to_all_clients(&format!("SWITCH {}", dest));
                                                }
                                                Ok(false)
                                            }
                                        }
                                    }
                                }
                            } else {
                            // Same-session window/pane selection acts on THIS
                            // server directly.
                                if let Some(pid) = pt.pane {
                                    if pt.pane_is_id {
                                        if crate::tree::find_pane_by_id_global(&app, pid).is_some() {
                                            switch_with_copy_save(&mut app, |app| { crate::tree::focus_pane_by_id(app, pid); });
                                            unzoom_if_zoomed(&mut app);
                                            resize_all_panes(&mut app);
                                            Ok(true)
                                        } else {
                                            Err(format!("can't find pane: %{}", pid))
                                        }
                                    } else {
                                        // tmux (cmd-switch-client.c:140-151):
                                        // window_set_active_pane on the TARGET
                                        // window, then session_set_current to
                                        // it. focus_pane_by_index works on the
                                        // active window, so a `s:1.1` sent from
                                        // window 0 used to pick pane 1 of window
                                        // 0 and never move (test_issue483
                                        // case 3: srcWin=0 srcPane=0). Resolve
                                        // the window part first.
                                        let target_win = if let Some(w) = pt.window {
                                            if pt.window_is_id {
                                                app.windows.iter().position(|x| x.id == w)
                                            } else {
                                                app.win_pos(w)
                                            }
                                        } else if let Some(ref wname) = pt.window_name {
                                            app.windows.iter().position(|x| x.name == *wname)
                                        } else {
                                            Some(app.active_idx)
                                        };
                                        match target_win {
                                            Some(i) => {
                                                switch_with_copy_save(&mut app, |app| {
                                                    if i != app.active_idx {
                                                        app.last_window_idx = app.active_idx;
                                                        app.active_idx = i;
                                                    }
                                                    if let Some(pos) = pid.checked_sub(app.pane_base_index_of(i)) {
                                                        crate::tree::focus_pane_by_index(app, pos);
                                                    }
                                                });
                                                if let Some(win) = app.windows.get_mut(i) {
                                                    win.activity_flag = false; win.bell_flag = false; win.silence_flag = false;
                                                }
                                                unzoom_if_zoomed(&mut app);
                                                resize_all_panes(&mut app);
                                                Ok(true)
                                            }
                                            None => Err(format!("can't find window: {}", raw)),
                                        }
                                    }
                                } else if let Some(w) = pt.window {
                                    let internal = if pt.window_is_id {
                                        app.windows.iter().position(|x| x.id == w)
                                    } else {
                                        app.win_pos(w)
                                    };
                                    match internal {
                                        Some(i) => {
                                            if i != app.active_idx {
                                                switch_with_copy_save(&mut app, |app| {
                                                    app.last_window_idx = app.active_idx;
                                                    app.active_idx = i;
                                                });
                                                if let Some(win) = app.windows.get_mut(i) {
                                                    win.activity_flag = false; win.bell_flag = false; win.silence_flag = false;
                                                }
                                                resize_all_panes(&mut app);
                                            }
                                            Ok(true)
                                        }
                                        None => Err(format!("can't find window: {}", raw)),
                                    }
                                } else if let Some(ref wname) = pt.window_name {
                                    match app.windows.iter().position(|x| x.name == *wname) {
                                        Some(i) => {
                                            if i != app.active_idx {
                                                switch_with_copy_save(&mut app, |app| {
                                                    app.last_window_idx = app.active_idx;
                                                    app.active_idx = i;
                                                });
                                                resize_all_panes(&mut app);
                                            }
                                            Ok(true)
                                        }
                                        None => Err(format!("can't find window: {}", wname)),
                                    }
                                } else {
                                    // Session-only target equal to the current session: no-op.
                                    Ok(false)
                                }
                            }
                        }
                    };

                    match outcome {
                        Ok(selected) => {
                            meta_dirty = true;
                            state_dirty = true;
                            if selected { hook_event = Some("after-select-window"); }
                            let _ = resp_tx.send("OK".to_string());
                        }
                        Err(msg) => {
                            app.status_message = Some((helpers::status_line_error(&msg), now, None));
                            state_dirty = true;
                            let _ = resp_tx.send(format!("ERROR {}", msg));
                        }
                    }
                }
                CtrlReq::SwitchClientTable(table, resp_tx) => {
                    // tmux `cmd_switch_client_exec`: `key_bindings_get_table(name, 0)`
                    // does NOT create the table, so naming one that has no
                    // bindings is an error, not a silent latch (issue #640).
                    // "root" and "prefix" always exist in tmux, and "root" is
                    // the default table the client falls back to.
                    match crate::server::helpers::resolve_switch_client_table(&app, &table) {
                        Ok(resolved) => {
                            app.current_key_table = resolved;
                            if let Some(rt) = resp_tx { let _ = rt.send("OK".to_string()); }
                        }
                        Err(msg) => {
                            app.status_message = Some((msg.clone(), std::time::Instant::now(), None));
                            if let Some(rt) = resp_tx { let _ = rt.send(format!("ERROR {}", msg)); }
                        }
                    }
                    state_dirty = true;
                }
                CtrlReq::ListCommands(args, resp) => {
                    // An unknown or ambiguous command is the command's error.
                    let args = crate::list_commands::ListCommandsArgs::parse(&args);
                    let text = crate::list_commands::render_with_app(&app, &args)
                        .unwrap_or_else(|e| format!("ERROR: {}", e));
                    let _ = resp.send(text);
                }
                CtrlReq::LockClient => {
                    app.status_message = Some(("lock: not available on Windows".to_string(), std::time::Instant::now(), None));
                    state_dirty = true;
                }
                CtrlReq::RefreshClient => {
                    // Sixel M4 resync: a full redraw (refresh-client) means the
                    // client repaints from scratch, discarding any painted sixel,
                    // so re-ship every visible blob on the next frame.
                    app.shipped_image_ids.clear();
                    crate::types::invalidate_delivered_frames();
                    state_dirty = true;
                    meta_dirty = true;
                }
                CtrlReq::SuspendClient => {
                    app.status_message = Some(("suspend: not available on Windows".to_string(), std::time::Instant::now(), None));
                    state_dirty = true;
                }
                CtrlReq::CopyModePageUp => {
                    // Same motion as `copy-mode -u`: enter copy mode and scroll
                    // up one page.  This used to move the cursor 20 rows, which
                    // is neither a page nor anything tmux does.
                    enter_copy_mode(&mut app);
                    crate::copy_mode::page_scroll(&mut app, true, false);
                }
                CtrlReq::ResetPaneTerminal => {
                    crate::window_ops::reset_active_pane_terminal(&mut app);
                }
                CtrlReq::ClearHistory(reset_hyperlinks) => {
                    // Leaves copy mode first and frees the LIVE grid's history,
                    // the way tmux does; see clear_active_pane_history.
                    crate::window_ops::clear_active_pane_history(&mut app, reset_hyperlinks);
                }
                CtrlReq::DebugStall(ms) => {
                    // TEST ONLY, see CtrlReq::DebugStall: a deliberate stall
                    // of the server loop, reachable only through the env
                    // gated `debug-stall` wire command.
                    std::thread::sleep(Duration::from_millis(ms.min(60_000)));
                }
                CtrlReq::SaveBuffer(path) => {
                    if let Some(content) = app.paste_top() {
                        let _ = std::fs::write(&path, content);
                    }
                }
                CtrlReq::LoadBuffer(path) => {
                    if let Ok(content) = std::fs::read_to_string(&path) {
                        app.paste_add(content);
                    }
                }
                CtrlReq::SetEnvironment(args) => {
                    // tmux global vs session scopes, removal markers and
                    // hidden entries (#775); the process environment stays
                    // equal to what a new child inherits.
                    crate::environ::apply_set(&mut app.environment, &mut app.env_scopes, &args);
                    // Env vars affect the child shell's process state,
                    // which can't be patched in place — must respawn.
                    // Centralised through warm_pane_sync (#137 / #271).
                    let sync = crate::warm_pane_sync::for_env_change();
                    crate::warm_pane_sync::apply(&mut app, &*pty_system, sync);
                }
                CtrlReq::ClientEnviron(env) => {
                    app.env_scopes.pending_client_environ = Some(env);
                }
                CtrlReq::ShowEnvironment(args, resp) => {
                    let _ = resp.send(crate::environ::show(&app.environment, &app.env_scopes, &args));
                }
                CtrlReq::SetHook(hook, cmd) => {
                    // Replace (not append) to match tmux semantics – prevents
                    // duplicate hooks on config reload (issue #133).
                    app.hooks.insert(hook, vec![cmd]);
                }
                CtrlReq::AppendHook(hook, cmd) => {
                    // -a/-ga: append to existing hook list so multiple
                    // plugins can register separate handlers (tmux semantics).
                    // Skip an identical command that is already registered: a
                    // config re-sourced N times (e.g. a plugin panel firing
                    // "Configuration reloaded" repeatedly) would otherwise
                    // accumulate N copies of the same handler and fire all of
                    // them every tick, spawning a runaway of processes for a
                    // status-interval run-shell hook (issue #459). This mirrors
                    // the replace path's dedup guard for issue #133.
                    let entry = app.hooks.entry(hook).or_insert_with(Vec::new);
                    if !entry.contains(&cmd) {
                        entry.push(cmd);
                    }
                }
                CtrlReq::ShowHooks(args, resp) => {
                    let output = crate::show_hooks::format_show_hooks(&app.hooks, &crate::show_hooks::ShowHooksArgs::parse(&args));
                    let _ = resp.send(output);
                }
                CtrlReq::RemoveHook(hook) => {
                    app.hooks.remove(&hook);
                }
                CtrlReq::KillServerScoped(all) => {
                    // tmux's kill-server from an attached client ends the whole
                    // server it is attached to. psmux runs one server per
                    // session, so the equivalent is every server on this
                    // client's socket: this server's `-L` namespace, or the
                    // default one. Another namespace is another socket and
                    // survives (#649); `-a` is the explicit everything sweep.
                    // Peers first, with this server excluded — it cannot answer
                    // its own graceful kill from inside this handler; it ends
                    // itself immediately afterwards.
                    let scope = if all {
                        crate::session::KillScope::All
                    } else {
                        crate::session::KillScope::Namespace(app.socket_name.as_deref())
                    };
                    let own_base = app.port_file_base();
                    crate::session::kill_servers_in_scope(
                        std::path::Path::new(&crate::paths::psmux_dir()),
                        scope,
                        Some(&own_base),
                    );
                    shutdown_this_server(&mut app, &mut session_guard);
                }
                CtrlReq::KillServer => {
                    shutdown_this_server(&mut app, &mut session_guard);
                }
                CtrlReq::WaitFor(channel, op, waiter) => {
                    crate::server::wait_for::apply(&mut app.wait_channels, channel, op, &waiter);
                }
                CtrlReq::DisplayMenu(menu_def, x, y) => {
                    let mut menu = parse_menu_definition(&menu_def, x, y);
                    if !menu.items.is_empty() {
                        crate::commands::expand_menu_formats(&mut menu, &app);
                        app.mode = Mode::MenuMode { menu };
                        state_dirty = true;
                    }
                }
                CtrlReq::DisplayMenuDirect(mut menu) => {
                    if !menu.items.is_empty() {
                        crate::commands::expand_menu_formats(&mut menu, &app);
                        app.mode = Mode::MenuMode { menu };
                        state_dirty = true;
                    }
                }
                CtrlReq::DisplayPopup(req, reply) => {
                    // Percentages resolve against the terminal area (#154), -T
                    // and -d expand as formats (e.g. #{pane_current_path}), and
                    // the PTY child is sized to the content area of the frame
                    // it is drawn in (full size with -B, #792). No server chdir:
                    // the start directory is handed to the shell alone (#630).
                    // An EMPTY command runs an interactive shell (#351).
                    let area = (app.last_window_area.width, app.last_window_area.height);
                    let session_name = app.session_name.clone();
                    let closing = req.close_existing;
                    crate::popup::open_display_popup(&mut app, req, area, true, &session_name);
                    // A command line waits until this popup closes, as tmux's
                    // does (cmd-display-menu.c:696-703); -C closes and returns.
                    if let Some(reply) = reply {
                        if !closing && crate::popup::command_line_waits(&app) {
                            crate::popup::wait_for_popup(&mut app, reply);
                        } else {
                            let _ = reply.send(String::new());
                        }
                    }
                    state_dirty = true;
                }
                CtrlReq::NewFloat { command, x, y, w, h, border, title, start_dir, detached, empty, resp, extra } => {
                    // A floating pane (tmux new-pane): a PTY-backed pane rendered
                    // over the active window's tiled layout. Flags match tmux:
                    // -x/-y are SIZE, -X/-Y are POSITION. Reuses the popup pane
                    // constructor for all PTY/vt100/reader-thread infrastructure.
                    let win_w = app.last_window_area.width.max(10);
                    let win_h = app.last_window_area.height.max(10);
                    let (dw, dh) = crate::floating::default_size(win_w, win_h);
                    // Panic-free clamp: min then max (win_w/win_h are >= 10 above).
                    let fw = w.unwrap_or(dw).min(win_w).max(3);
                    let fh = h.unwrap_or(dh).min(win_h).max(3);
                    // Position via -X/-Y (top-left); else centred (tmux default).
                    let (fx, fy) = if x.is_some() || y.is_some() {
                        crate::floating::clamp_into(x.unwrap_or(0), y.unwrap_or(0), fw, fh, win_w, win_h)
                    } else {
                        crate::floating::resolve_position("centre", win_w, win_h, fw, fh)
                    };
                    let sd = start_dir.map(|d| expand_format(&d, &app)).filter(|d| !d.is_empty());
                    let inner_h = fh.saturating_sub(2).max(1);
                    let inner_w = fw.saturating_sub(2).max(1);
                    let pane_id = app.next_pane_id;
                    // -E: an empty pane has no process (blank until respawn-pane).
                    let pane_opt = if empty {
                        crate::popup::create_empty_pane(inner_h, inner_w, pane_id)
                    } else {
                        crate::popup::create_popup_pane(
                            &command,
                            sd.as_deref(),
                            inner_h,
                            inner_w,
                            pane_id,
                            &app.session_name,
                            // -e KEY=VALUE (tmux new-pane environ_put into the
                            // spawn environment) over the session's.
                            &{
                                let mut env = app.environment.clone();
                                for (k, v) in &extra.env { env.insert(k.clone(), v.clone()); }
                                env
                            },
                            &app.env_scopes.child_removals(&app.environment),
                            app.host_colors.as_ref(),
                            &crate::format::expand_format(&app.default_shell, &app),
                        )
                    };
                    if let Some(mut pane) = pane_opt {
                        app.next_pane_id += 1;
                        let title_str = title.clone().unwrap_or_default();
                        if !title_str.is_empty() {
                            pane.title = title_str.clone();
                            pane.title_locked = true;
                        }
                        let border_style = if border.is_empty() { "single".to_string() } else { border.clone() };
                        let fp = crate::types::FloatingPane {
                            pane,
                            x: fx, y: fy, w: fw, h: fh,
                            border: border_style,
                            id: pane_id,
                            title: title_str,
                            position: None,
                            styles: extra.styles.clone(),
                        };
                        let win = &mut app.windows[app.active_idx];
                        win.floating.push(fp);
                        if !detached {
                            win.floating_focus = Some(win.floating.len() - 1);
                        }
                        state_dirty = true;
                        // -P: print the new pane id (tmux new-pane -P).
                        if let Some(r) = resp { let _ = r.send(format!("%{}", pane_id)); }
                    } else {
                        app.status_message = Some(("new-pane: failed to start pane".to_string(), std::time::Instant::now(), None));
                        if let Some(r) = resp { let _ = r.send(String::new()); }
                    }
                }
                CtrlReq::ConfirmBefore(spec, cmd, resp) => {
                    let reply = match helpers::open_confirm_prompt(&mut app, &spec, cmd) {
                        Ok(()) => { state_dirty = true; String::new() }
                        Err(e) => format!("ERROR: {}", e),
                    };
                    if let Some(r) = resp { let _ = r.send(reply); }
                }
                CtrlReq::ResizePaneAbsolute(axis, size) => {
                    // tmux: resize-pane -x/-y sets the focused float's absolute
                    // OUTER size (and its PTY) instead of the tiled pane.
                    let mut handled_float = false;
                    {
                        let win_w = app.last_window_area.width.max(10);
                        let win_h = app.last_window_area.height.max(10);
                        let win = &mut app.windows[app.active_idx];
                        if let Some(fi) = win.floating_focus {
                            if let Some(fp) = win.floating.get_mut(fi) {
                                match axis.as_str() {
                                    "x" => fp.w = size.max(3).min(win_w),
                                    "y" => fp.h = size.max(3).min(win_h),
                                    _ => {}
                                }
                                let (nx, ny) = crate::floating::clamp_into(fp.x, fp.y, fp.w, fp.h, win_w, win_h);
                                fp.x = nx; fp.y = ny;
                                let inner_h = fp.h.saturating_sub(2).max(1);
                                let inner_w = fp.w.saturating_sub(2).max(1);
                                if fp.pane.last_rows != inner_h || fp.pane.last_cols != inner_w {
                                    let _ = fp.pane.master.resize(portable_pty::PtySize { rows: inner_h, cols: inner_w, pixel_width: 0, pixel_height: 0 });
                                    if let Ok(mut parser) = fp.pane.term.lock() { parser.screen_mut().set_size(inner_h, inner_w); }
                                    fp.pane.last_rows = inner_h;
                                    fp.pane.last_cols = inner_w;
                                }
                                handled_float = true;
                            }
                        }
                    }
                    if handled_float {
                        state_dirty = true;
                    } else {
                        unzoom_if_zoomed(&mut app);
                        resize_pane_absolute(&mut app, &axis, size);
                        resize_all_panes(&mut app);
                        hook_event = Some("after-resize-pane");
                    }
                }
                CtrlReq::ResizePanePercent(axis, pct) => {
                    unzoom_if_zoomed(&mut app);
                    // Convert percentage to absolute size based on current window dimensions
                    let area = app.last_window_area;
                    let total = if axis == "x" { area.width } else { area.height };
                    let abs_size = ((total as u32) * (pct as u32) / 100).max(1) as u16;
                    resize_pane_absolute(&mut app, &axis, abs_size);
                    resize_all_panes(&mut app);
                    hook_event = Some("after-resize-pane");
                }
                CtrlReq::ShowOptionValue(resp, name) => {
                    let val = get_option_value(&app, &name);
                    let _ = resp.send(val);
                }
                CtrlReq::ShowArrayOption(resp, name, values_only, global, mark_inherited) => {
                    let _ = resp.send(crate::server::options::array_option_show_lines_scoped(&app, &name, values_only, global, mark_inherited));
                }
                CtrlReq::ShowPaneColours { resp, option, scope, target, inherited, values_only } => {
                    let _ = resp.send(crate::pane_colours::show(&app, scope, &target, &option, inherited, values_only));
                }
                CtrlReq::ShowWindowOptionValue(resp, name, target) => {
                    let val = crate::server::options::window_option_value_for_target(&app, &name, &target);
                    let _ = resp.send(val);
                }
                CtrlReq::UserOptionLookup(resp, name, target, table) => {
                    let _ = resp.send(crate::server::options::lookup_user_option(&app, &name, &target, table));
                }
                CtrlReq::SetSessionOption { option, value, unset, append, only_if_unset, quiet, resp } => {
                    let reply = crate::server::options::apply_set_session_option(
                        &mut app, &option, &value, unset, append, only_if_unset, quiet,
                    );
                    // The value the session uses may have moved, so reconcile
                    // the warm pane and redraw, as the global setter does.
                    let sync = crate::warm_pane_sync::for_option_change(&option, &app);
                    crate::warm_pane_sync::apply(&mut app, &*pty_system, sync);
                    meta_dirty = true;
                    state_dirty = true;
                    let _ = resp.send(reply);
                }
                CtrlReq::SetUserOption { scope, option, value, unset, append, only_if_unset, quiet, resp } => {
                    let reply = crate::server::options::apply_set_user_option(
                        &mut app, scope, &option, &value, unset, append, only_if_unset, quiet,
                    );
                    // The status line and the border formats read them.
                    meta_dirty = true;
                    state_dirty = true;
                    let _ = resp.send(reply);
                }
                CtrlReq::UserOptionListing(resp, table, values_only) => {
                    let _ = resp.send(crate::server::options::render_user_option_listing(&app, table, values_only));
                }
                CtrlReq::SessionOptionQuery(resp, name, global) => {
                    let _ = resp.send(crate::server::options::session_option_query(&app, &name, global));
                }
                CtrlReq::ScopeSessionListing(resp, text, global, mark_inherited) => {
                    let _ = resp.send(crate::server::options::scope_session_listing(&app, &text, global, mark_inherited));
                }
                CtrlReq::SetWindowOption { target, option, value, unset, append, only_if_unset, quiet, resp } => {
                    let reply = crate::server::options::apply_set_window_option(
                        &mut app, &target, &option, &value, unset, append, only_if_unset, quiet,
                    );
                    // A window option can change what the status bar and the
                    // layout draw (window-status-*, main-pane-*), so the frame
                    // has to be rebuilt, not just the value stored.
                    meta_dirty = true;
                    state_dirty = true;
                    let _ = resp.send(reply);
                }
                CtrlReq::ShowWindowOptions(resp) => {
                    let _ = resp.send(render_window_options(&app));
                }
                CtrlReq::ShowWindowOptionsFor(resp, target, listing) => {
                    let index = crate::server::options::resolve_option_target_window(&app, &target).ok();
                    let _ = resp.send(crate::server::options::render_window_options_for(
                        &app, index, listing,
                    ));
                }
                CtrlReq::ChooseBuffer(resp) => {
                    let _ = resp.send(app.paste_listing(true));
                }
                CtrlReq::ServerInfo(resp) => {
                    let _ = resp.send(crate::commands::server_info_text(&app));
                }
                CtrlReq::SendPrefix => {
                    // Send the prefix key to the active pane as if typed
                    // Nothing to send when the prefix is None (tmux cmd-send-keys.c).
                    let encoded: Vec<u8> = match app.prefix_key {
                        Some((crossterm::event::KeyCode::Char(c), m)) if m.contains(crossterm::event::KeyModifiers::CONTROL) => {
                            vec![(c.to_ascii_lowercase() as u8) & 0x1F]
                        }
                        Some((crossterm::event::KeyCode::Char(c), _)) => format!("{}", c).into_bytes(),
                        _ => vec![],
                    };
                    if !encoded.is_empty() {
                        let win = &mut app.windows[app.active_idx];
                        // send-prefix is a key (tmux window_pane_key), so an
                        // input-off pane does not get it.
                        if let Some(p) = active_pane_mut(&mut win.root, &win.active_path).filter(|p| p.accepts_input()) {
                            let _ = p.writer.write_all(&encoded);
                            let _ = p.writer.flush();
                        }
                    }
                }
                CtrlReq::PrevLayout => {
                    unzoom_if_zoomed(&mut app);
                    cycle_layout_reverse(&mut app);
                    resize_all_panes(&mut app);
                    meta_dirty = true;
                    state_dirty = true;
                }
                CtrlReq::FocusIn => {
                    if app.focus_events {
                        // Forward focus-in escape sequence to all panes in active window
                        let win = &mut app.windows[app.active_idx];
                        fn send_focus_seq(node: &mut Node, seq: &[u8]) {
                            match node {
                                Node::Leaf(p) => { let _ = p.writer.write_all(seq); let _ = p.writer.flush(); }
                                Node::Split { children, .. } => { for c in children { send_focus_seq(c, seq); } }
                            }
                        }
                        send_focus_seq(&mut win.root, b"\x1b[I");
                    }
                    hook_event = Some("pane-focus-in");
                }
                CtrlReq::FocusOut => {
                    if app.focus_events {
                        let win = &mut app.windows[app.active_idx];
                        fn send_focus_seq(node: &mut Node, seq: &[u8]) {
                            match node {
                                Node::Leaf(p) => { let _ = p.writer.write_all(seq); let _ = p.writer.flush(); }
                                Node::Split { children, .. } => { for c in children { send_focus_seq(c, seq); } }
                            }
                        }
                        send_focus_seq(&mut win.root, b"\x1b[O");
                    }
                    hook_event = Some("pane-focus-out");
                }
                CtrlReq::CommandPrompt(args, wait, resp) => {
                    // Opened on an attached client, which gets it in its next
                    // state frame (#789 follow up). It used to open a prompt in
                    // the server that no client drew, with only -I kept.
                    match helpers::request_client_prompt(&mut app, &args) {
                        Ok(helpers::PromptRequestOutcome::Queued(id)) => {
                            if wait {
                                app.prompt_waiters.push((id, resp));
                            } else {
                                let _ = resp.send(String::new());
                            }
                            state_dirty = true;
                        }
                        Ok(helpers::PromptRequestOutcome::Ignored) => { let _ = resp.send(String::new()); }
                        Err(e) => { let _ = resp.send(format!("ERROR: {}", e)); }
                    }
                }
                CtrlReq::PromptDone(id) => {
                    app.finish_prompt_request(id);
                    state_dirty = true;
                }
                CtrlReq::ConfigWarnings(resp) => {
                    let _ = resp.send(config_warnings_reply(&app.config_warnings));
                }
                CtrlReq::ResizeWindow(request, resp) => {
                    let result = crate::resize_window::apply_resize_window(&mut app, &request);
                    match result {
                        Ok(resized) => {
                            state_dirty = true;
                            meta_dirty = true;
                            if let Some(n) = control::layout_change(&app, resized.window_index, resized.area) {
                                control::emit_notification(&app, n);
                            }
                            let _ = resp.send(Ok(()));
                        }
                        Err(error) => {
                            let _ = resp.send(Err(error));
                        }
                    }
                }
                CtrlReq::ControlClientResize { client_id, window_id, size } => {
                    let old_areas: std::collections::HashMap<usize, Rect> = app
                        .windows
                        .iter()
                        .map(|window| (window.id, window.area))
                        .collect();
                    if let Some(client) = app.control_clients.get_mut(&client_id) {
                        if let Some(window_id) = window_id {
                            if let Some(size) = size {
                                client.window_sizes.insert(window_id, size);
                            } else {
                                client.window_sizes.remove(&window_id);
                            }
                        } else {
                            client.size = size;
                        }
                        if size.is_some() {
                            app.latest_size_client_id = Some(client_id);
                        }
                        if window_id.is_none() {
                            if let Some((width, height)) = size {
                                app.client_area = Rect::new(0, 0, width, height);
                                // The client's own size is what `-C WxH` set,
                                // as tmux's tty_set_size does
                                // (cmd-refresh-client.c:101), so
                                // #{client_width} and list-clients follow it.
                                app.set_control_client_size(client_id, width, height);
                            }
                        }
                        let geometry_changed = crate::resize_window::refresh_dynamic_window_sizes(&mut app);
                        if geometry_changed {
                            resize_all_panes(&mut app);
                        }
                        state_dirty = true;
                        meta_dirty = true;
                        for (idx, window) in app.windows.iter().enumerate().filter(|(_, window)| {
                            old_areas.get(&window.id).copied() != Some(window.area)
                        }) {
                            if let Some(n) = control::layout_change(&app, idx, window.area) {
                                control::emit_notification(&app, n);
                            }
                        }
                    }
                }
                CtrlReq::RespawnWindow(workdir, kill, command, resp, env_sets) => {
                    // Kill all panes in the active window and respawn. Same
                    // rule as RespawnPane above: a spawn refusal here (bad -c
                    // directory, unspawnable command) is the caller's error and
                    // must not unwind the event loop. Without -k a window with
                    // a live pane is refused, as tmux does; it used to be
                    // killed whether -k was given or not.
                    let outcome = match crate::window_ops::respawn_window_refusal(&app, app.active_idx).filter(|_| !kill) {
                        Some(cause) => Err(std::io::Error::new(std::io::ErrorKind::Other, cause)),
                        None => {
                            // tmux keeps only the window's first pane and
                            // respawns it at the full window size (spawn.c).
                            let idx = app.active_idx;
                            if crate::window_ops::reduce_window_to_first_pane(&mut app, idx) > 0 {
                                meta_dirty = true;
                            }
                            respawn_active_pane(&mut app, Some(&*pty_system), workdir.as_deref(), true, command.as_deref(), false, &env_sets)
                        }
                    };
                    match outcome {
                        Ok(()) => {
                            state_dirty = true;
                            let _ = resp.send(Ok(()));
                        }
                        Err(e) => {
                            // tmux cmd-respawn-window.c: "respawn window failed: %s".
                            let msg = format!("respawn window failed: {}", e);
                            app.status_message = Some((msg.clone(), Instant::now(), None));
                            state_dirty = true;
                            let _ = resp.send(Err(msg));
                        }
                    }
                }
                CtrlReq::PopupInput(data) => {
                    if let Mode::PopupMode { ref mut popup_pane, close, .. } = app.mode {
                        if let Some(ref mut pty) = popup_pane {
                            // Escape and C-c close it with no -E, and once its
                            // command has exited; -k lets any key close it
                            // then, and q always did (PopupClose).
                            let child_exited = matches!(pty.child.try_wait(), Ok(Some(_)));
                            if close.closes_on_key(&data, child_exited) {
                                app.mode = Mode::Passthrough;
                            } else if !child_exited {
                                let _ = pty.writer.write_all(&data);
                                let _ = pty.writer.flush();
                            }
                        } else {
                            // No PTY means static popup — 'q' closes it
                            if data == b"q" {
                                app.mode = Mode::Passthrough;
                            }
                        }
                    }
                    state_dirty = true;
                }
                CtrlReq::OverlayClose => {
                    match app.mode {
                        Mode::PopupMode { .. } | Mode::MenuMode { .. } | Mode::ConfirmMode { .. } | Mode::PaneChooser { .. } | Mode::ClockMode | Mode::CustomizeMode { .. } => {
                            app.mode = Mode::Passthrough;
                            state_dirty = true;
                        }
                        _ => {}
                    }
                }
                CtrlReq::ConfirmRespond(yes) => {
                    if let Mode::ConfirmMode { ref command, .. } = app.mode {
                        let cmd = command.clone();
                        app.mode = Mode::Passthrough;
                        if yes {
                            let _ = execute_command_string(&mut app, &cmd);
                        }
                        state_dirty = true;
                    }
                }
                CtrlReq::MenuSelect(idx) => {
                    if let Mode::MenuMode { ref menu } = app.mode {
                        if let Some(item) = menu.items.get(idx) {
                            if !item.is_separator && !item.command.is_empty() {
                                let cmd = item.command.clone();
                                app.mode = Mode::Passthrough;
                                let _ = execute_command_string(&mut app, &cmd);
                                state_dirty = true;
                            }
                        }
                    }
                }
                CtrlReq::MenuNavigate(delta) => {
                    if let Mode::MenuMode { ref mut menu } = app.mode {
                        let len = menu.items.len();
                        if len > 0 {
                            if delta > 0 {
                                // Move down, skipping separators
                                let mut next = (menu.selected + 1) % len;
                                let start = next;
                                while menu.items[next].is_separator {
                                    next = (next + 1) % len;
                                    if next == start { break; }
                                }
                                menu.selected = next;
                            } else {
                                // Move up, skipping separators
                                let mut next = if menu.selected == 0 { len - 1 } else { menu.selected - 1 };
                                let start = next;
                                while menu.items[next].is_separator {
                                    next = if next == 0 { len - 1 } else { next - 1 };
                                    if next == start { break; }
                                }
                                menu.selected = next;
                            }
                            state_dirty = true;
                        }
                    }
                }
                // A command typed at the prompt that failed: its error goes to
                // the status line, as tmux's cmdq_error puts it there.
                CtrlReq::ShowTextPopup(_, content) if helpers::popup_prompt_error(&content).is_some() => {
                    if let Some(message) = helpers::popup_prompt_error(&content) {
                        app.status_message = Some((message, std::time::Instant::now(), None));
                        state_dirty = true;
                    }
                }
                CtrlReq::ShowTextPopup(title, content) => {
                    let lines: Vec<&str> = content.lines().collect();
                    let width = lines.iter().map(|l| l.len()).max().unwrap_or(40).max(20) as u16 + 4;
                    let height = (lines.len() as u16 + 2).max(5);
                    app.mode = Mode::PopupMode {
                        look: crate::popup::PopupLook::titled(&title),
                        command: title,
                        output: content,
                        process: None,
                        width: width.min(120),
                        height,
                        close: Default::default(),
                        popup_pane: None,
                        scroll_offset: 0,
                    };
                    state_dirty = true;
                }
                CtrlReq::OpenChooser(kind, template, format, expand) => {
                    crate::commands::open_client_chooser(&app, kind, template.as_deref(), format.as_deref(), expand);
                }
                CtrlReq::StatusMessage(msg) => {
                    app.status_message = Some((msg, std::time::Instant::now(), None));
                    state_dirty = true;
                }
                CtrlReq::ClearPromptHistory => {
                    app.command_history.clear();
                    app.command_history_idx = 0;
                }
                CtrlReq::ShowPromptHistory(persistent) => {
                    if persistent {
                        let content = if app.command_history.is_empty() {
                            "(no prompt history)\n".to_string()
                        } else {
                            app.command_history.iter().enumerate()
                                .map(|(i, cmd)| format!("{}: {}", i, cmd))
                                .collect::<Vec<_>>().join("\n")
                        };
                        let lines: Vec<&str> = content.lines().collect();
                        let width = lines.iter().map(|l| l.len()).max().unwrap_or(40).max(20) as u16 + 4;
                        let height = (lines.len() as u16 + 2).max(5);
                        app.mode = Mode::PopupMode {
                            look: crate::popup::PopupLook::titled("show-prompt-history"),
                            command: "show-prompt-history".to_string(),
                            output: content,
                            process: None,
                            width: width.min(120),
                            height: height.min(40),
                            close: Default::default(),
                            popup_pane: None,
                            scroll_offset: 0,
                        };
                        state_dirty = true;
                    }
                }
                CtrlReq::ControlRegister { client_id, echo, notif_tx, pid, output_gate } => {
                    app.control_clients.insert(client_id, crate::types::ControlClient {
                        client_id,
                        cmd_counter: 0,
                        echo_enabled: echo,
                        notification_tx: notif_tx,
                        paused_panes: std::collections::HashSet::new(),
                        subscriptions: std::collections::HashMap::new(),
                        subscription_values: std::collections::HashMap::new(),
                        subscription_last_check: std::collections::HashMap::new(),
                        output_gate,
                        size: None,
                        window_sizes: std::collections::HashMap::new(),
                    });
                    // Register control clients with the same idempotent
                    // counter/registry invariant as normal TUI clients.
                    app.register_client_with_pid(client_id, true, pid);
                    // Its %output starts with what the panes write from now.
                    crate::control::start_consuming_output(&app);
                    // Real tmux fires server hooks (session-changed, window-add,
                    // etc.) as side effects of the initial attach-session command.
                    // iTerm2 depends on %session-changed to enable writes
                    // (_canWrite = YES) and flush its command queue. Without
                    // this notification, iTerm2 never sends any commands and
                    // sits idle forever.
                    //
                    // The unsolicited %begin/%end pair (flags=0) is emitted by
                    // connection.rs right after the DCS opener. That triggers
                    // tmuxInitialCommandDidCompleteSuccessfully in iTerm2 which
                    // queues the initialization commands. Then the
                    // %session-changed notification below enables writes so
                    // those queued commands actually get sent.
                    crate::control::emit_initial_state(&app, client_id);
                }
                CtrlReq::ControlSubscribe { client_id, name, target, format } => {
                    if let Some(cc) = app.control_clients.get_mut(&client_id) {
                        cc.subscriptions.insert(name.clone(), (target, format));
                        // Clear cached values so the first check always emits
                        clear_subscription_values(&mut cc.subscription_values, &name);
                        cc.subscription_last_check.remove(&name);
                    }
                }
                CtrlReq::ControlUnsubscribe { client_id, name } => {
                    if let Some(cc) = app.control_clients.get_mut(&client_id) {
                        cc.subscriptions.remove(&name);
                        clear_subscription_values(&mut cc.subscription_values, &name);
                        cc.subscription_last_check.remove(&name);
                    }
                }
                CtrlReq::ControlSetPauseAfter { client_id, pause_after_secs } => {
                    if let Some(cc) = app.control_clients.get_mut(&client_id) {
                        // tmux only sets or clears the flag: a pane already
                        // paused stays paused until continue.
                        cc.output_gate.set_pause_after(
                            pause_after_secs.map(|s| s.saturating_mul(1000)),
                        );
                    }
                }
                // The %continue / %pause line goes in the command's reply,
                // inside its %begin/%end block, as tmux writes it
                // (control.c control_continue_pane / control_pause_pane).
                // Sent through the writer instead, it came after the %end,
                // so a client that paused and resumed at once read the late
                // %pause as a new pause.
                CtrlReq::ControlContinuePane { client_id, pane_id, reply } => {
                    let due = app.control_clients.get_mut(&client_id)
                        .map_or(false, |cc| cc.output_gate.continue_pane(pane_id));
                    let _ = reply.send(due);
                }
                CtrlReq::ControlPausePane { client_id, pane_id, reply } => {
                    let due = app.control_clients.get_mut(&client_id)
                        .map_or(false, |cc| cc.output_gate.pause_pane(pane_id));
                    let _ = reply.send(due);
                }
                CtrlReq::ControlDeregister { client_id } => {
                    app.control_clients.remove(&client_id);
                    // Idempotent reap keeps the counter in lock-step with the
                    // registry even if a control client is deregistered twice.
                    app.reap_client(client_id);
                    if crate::resize_window::refresh_dynamic_window_sizes(&mut app) {
                        resize_all_panes(&mut app);
                        state_dirty = true;
                        meta_dirty = true;
                    }
                }
                CtrlReq::CustomizeMode => {
                    let options = crate::server::option_catalog::build_option_list(&app);
                    app.mode = Mode::CustomizeMode {
                        options,
                        selected: 0,
                        scroll_offset: 0,
                        editing: false,
                        edit_buffer: String::new(),
                        edit_cursor: 0,
                        filter: String::new(),
                    };
                    state_dirty = true;
                }
                CtrlReq::CustomizeNavigate(delta) => {
                    if let Mode::CustomizeMode { ref options, ref mut selected, ref filter, ref mut scroll_offset, editing, .. } = app.mode {
                        if !editing {
                            let visible: Vec<usize> = options.iter().enumerate()
                                .filter(|(_, (name, _, _))| filter.is_empty() || name.contains(filter.as_str()))
                                .map(|(i, _)| i)
                                .collect();
                            if !visible.is_empty() {
                                let cur_pos = visible.iter().position(|&i| i == *selected).unwrap_or(0);
                                let new_pos = if delta > 0 {
                                    (cur_pos + delta as usize).min(visible.len() - 1)
                                } else {
                                    cur_pos.saturating_sub((-delta) as usize)
                                };
                                *selected = visible[new_pos];
                                // Update scroll offset to keep selection visible
                                if new_pos < *scroll_offset {
                                    *scroll_offset = new_pos;
                                } else if new_pos >= *scroll_offset + 20 {
                                    *scroll_offset = new_pos.saturating_sub(19);
                                }
                            }
                            state_dirty = true;
                        }
                    }
                }
                CtrlReq::CustomizeEdit => {
                    if let Mode::CustomizeMode { ref options, selected, ref mut editing, ref mut edit_buffer, ref mut edit_cursor, .. } = app.mode {
                        if !*editing {
                            if let Some((_, value, _)) = options.get(selected) {
                                *edit_buffer = value.clone();
                                *edit_cursor = edit_buffer.len();
                                *editing = true;
                                state_dirty = true;
                            }
                        }
                    }
                }
                CtrlReq::CustomizeEditUpdate(text) => {
                    if let Mode::CustomizeMode { editing, ref mut edit_buffer, ref mut edit_cursor, .. } = app.mode {
                        if editing {
                            *edit_buffer = text.clone();
                            *edit_cursor = edit_buffer.len();
                            state_dirty = true;
                        }
                    }
                }
                CtrlReq::CustomizeEditConfirm => {
                    let pending = match &app.mode {
                        Mode::CustomizeMode {
                            options,
                            selected,
                            editing: true,
                            edit_buffer,
                            ..
                        } => Some((options[*selected].0.clone(), edit_buffer.clone())),
                        _ => None,
                    };
                    if let Some((name, value)) = pending {
                        match options::apply_set_option(&mut app, &name, &value, true) {
                            Ok(()) => {
                                app.user_set_options.insert(name.clone());
                                if let Mode::CustomizeMode {
                                    ref mut options,
                                    selected,
                                    ref mut editing,
                                    ..
                                } = app.mode
                                {
                                    options[selected].1 = value;
                                    *editing = false;
                                }
                            }
                            Err(error) => {
                                app.status_message = Some((
                                    format!("set-option: {}", error),
                                    Instant::now(),
                                    None,
                                ));
                            }
                        }
                        state_dirty = true;
                    }
                }
                CtrlReq::CustomizeEditCancel => {
                    if let Mode::CustomizeMode { ref mut editing, ref mut edit_buffer, .. } = app.mode {
                        if *editing {
                            *editing = false;
                            *edit_buffer = String::new();
                            state_dirty = true;
                        }
                    }
                }
                CtrlReq::CustomizeResetDefault => {
                    let pending = match &app.mode {
                        Mode::CustomizeMode {
                            options,
                            selected,
                            editing: false,
                            ..
                        } => option_catalog::default_for(&options[*selected].0)
                            .map(|_| options[*selected].0.clone()),
                        _ => None,
                    };
                    if let Some(name) = pending {
                        options::reset_option_to_default(&mut app, &name);
                        let value = options::get_option_value(&app, &name);
                        if let Mode::CustomizeMode {
                            ref mut options,
                            selected,
                            ..
                        } = app.mode
                        {
                            options[selected].1 = value;
                        }
                        state_dirty = true;
                    }
                }
                CtrlReq::CustomizeFilter(text) => {
                    if let Mode::CustomizeMode { ref mut filter, ref mut selected, ref mut scroll_offset, ref options, .. } = app.mode {
                        *filter = text;
                        // Reset selection to first matching option
                        let first_match = options.iter().enumerate()
                            .find(|(_, (name, _, _))| filter.is_empty() || name.contains(filter.as_str()))
                            .map(|(i, _)| i);
                        if let Some(idx) = first_match {
                            *selected = idx;
                        }
                        *scroll_offset = 0;
                        state_dirty = true;
                    }
                }
                CtrlReq::RunCommand(cmd, resp) => {
                    let result = execute_command_string(&mut app, &cmd);
                    match result {
                        Ok(()) => { let _ = resp.send("OK".to_string()); }
                        Err(e) => { let _ = resp.send(format!("error: {}", e)); }
                    }
                }
                CtrlReq::DecideOtherSession(line, resp) => {
                    let words = crate::commands::parse_command_line(&line);
                    let parts: Vec<&str> = words.iter().map(String::as_str).collect();
                    let decision = if parts.is_empty() {
                        crate::commands::OtherSessionDecision::Local
                    } else {
                        crate::commands::decide_other_session(&app, &parts, &line)
                    };
                    let reply = match decision {
                        crate::commands::OtherSessionDecision::Local => Ok(None),
                        crate::commands::OtherSessionDecision::Other { port, key, line, .. } => Ok(Some((port, key, line))),
                        crate::commands::OtherSessionDecision::Refused(msg) => {
                            app.status_message = Some((msg.clone(), std::time::Instant::now(), None));
                            state_dirty = true;
                            Err(msg)
                        }
                    };
                    let _ = resp.send(reply);
                }
                CtrlReq::ForwardToOtherSession(line, resp) => {
                    let words = crate::commands::parse_command_line(&line);
                    let parts: Vec<&str> = words.iter().map(String::as_str).collect();
                    let route = if parts.is_empty() {
                        crate::commands::OtherSessionRoute::Local
                    } else {
                        crate::commands::route_to_other_session(&mut app, &parts, &line)
                    };
                    let reply = match route {
                        crate::commands::OtherSessionRoute::Local => Ok(false),
                        crate::commands::OtherSessionRoute::Forwarded => Ok(true),
                        // The connection answers ERROR; the status line says
                        // it too, as for any refused target.
                        crate::commands::OtherSessionRoute::Refused(msg) => {
                            app.status_message = Some((msg.clone(), std::time::Instant::now(), None));
                            Err(msg)
                        }
                    };
                    if reply != Ok(false) {
                        state_dirty = true;
                    }
                    let _ = resp.send(reply);
                }
            }
            // A claim just made the standby a session: its hooks see it.
            crate::format::set_sessionless(app.is_held_standby());
            // Log any active_idx change for debugging window-switch issues
            if app.active_idx != _prev_active_idx && crate::debug_log::server_log_enabled() {
                crate::debug_log::server_log("switch", &format!(
                    "active_idx changed {} -> {} by req={} hook={:?}",
                    _prev_active_idx, app.active_idx, _req_tag, hook_event));
            }
            // Notification hooks first (issue #691): tmux's events_fire_* run
            // inside the command, before the command queue reaches the
            // after-<command> hook cmdq_fire_command inserted for it.
            for event in std::mem::take(&mut notify_events) {
                if crate::commands::hook_debug_enabled() {
                    crate::commands::hook_debug_trace(&format!("{} req={}", event, _req_tag));
                }
                let cmds: Vec<String> = app.hooks.get(event).cloned().unwrap_or_default();
                crate::commands::run_hook_commands(&mut app, &cmds);
            }
            // Fire any hooks registered for the event that just occurred
            if let Some(event) = hook_event {
                if crate::commands::hook_debug_enabled() {
                    crate::commands::hook_debug_trace(&format!("{} req={}", event, _req_tag));
                }
                let _pre_hook_idx = app.active_idx;
                let cmds: Vec<String> = app.hooks.get(event).cloned().unwrap_or_default();
                // A hook can change anything, even after a read only request.
                if !cmds.is_empty() { state_dirty = true; }
                crate::commands::run_hook_commands(&mut app, &cmds);
                // Emit control mode notifications for hook events
                if !app.control_clients.is_empty() {
                    let active_win = &app.windows[app.active_idx];
                    let win_id = active_win.id;
                    let active_pane_id = get_active_pane_id(&active_win.root, &active_win.active_path).unwrap_or(0);
                    match event {
                        // %window-add, %window-close and
                        // %session-window-changed come from the window list
                        // diff after the request (emit_window_changes), which
                        // names the window that changed, not the current one.
                        "after-rename-window" => {
                            let name = active_win.name.clone();
                            control::emit_notification(&app, crate::types::ControlNotification::WindowRenamed { window_id: win_id, name });
                        }
                        "after-select-pane" => {
                            control::emit_notification(&app, crate::types::ControlNotification::WindowPaneChanged {
                                window_id: win_id, pane_id: active_pane_id,
                            });
                        }
                        "after-rename-session" => {
                            let name = app.session_name.clone();
                            control::emit_notification(&app, crate::types::ControlNotification::SessionRenamed { name });
                        }
                        "client-attached" => {
                            let name = app.session_name.clone();
                            control::emit_notification(&app, crate::types::ControlNotification::SessionChanged {
                                session_id: app.session_id, name,
                            });
                        }
                        "client-detached" => {
                            control::emit_notification(&app, crate::types::ControlNotification::ClientDetached {
                                client: "client".to_string(),
                            });
                        }
                        "after-split-window" | "after-resize-pane" | "after-break-pane"
                        | "after-join-pane" | "after-rotate-window" | "after-swap-pane" => {
                            let n = app.windows.iter().position(|w| w.id == win_id)
                                .and_then(|idx| control::layout_change(&app, idx, app.windows[idx].area))
                                .unwrap_or_else(|| {
                                    let area = app.last_window_area;
                                    let layout = format!("0000,{}x{},0,0", area.width, area.height);
                                    crate::types::ControlNotification::LayoutChange {
                                        window_id: win_id,
                                        visible_layout: layout.clone(),
                                        layout,
                                        flags: String::new(),
                                    }
                                });
                            control::emit_notification(&app, n);
                        }
                        _ => {}
                    }
                }
                // Check if the hook itself changed active_idx
                if app.active_idx != _pre_hook_idx && crate::debug_log::server_log_enabled() {
                    crate::debug_log::server_log("switch", &format!(
                        "active_idx changed {} -> {} by HOOK event={}",
                        _pre_hook_idx, app.active_idx, event));
                }
            }
            // The request that carried a -t target is done: put the real
            // focus back (by pane id, see restore_temp_focus).
            temp_target::restore_temp_focus(&mut app, &mut temp_focus_restore);
            crate::config::restore_current_config_file(&mut current_file_restore);
            // What the request did to the window list, now that the real
            // focus is back.
            control::sync_window_changes(&mut app);
            if mutates_state {
                state_dirty = true;
            }
            // A copy-mode command that changed only how the mode is drawn asks
            // for its frame here. `SendText` and `SendKey` are left out of
            // `mutates_state` because an ordinary keystroke's frame comes from
            // the pty echo, and a copy-mode key has no echo to ride on (#704).
            if app.copy_needs_redraw {
                app.copy_needs_redraw = false;
                state_dirty = true;
            }
        }
            }
        }
        // The server's own work below (status, hooks, renames) is not a
        // client's command: it formats against the real state.
        crate::format::set_sessionless(false);
        crate::config::restore_current_config_file(&mut current_file_restore);
        // Drain async run-shell results (non-blocking).
        if let Some(rx) = app.run_shell_rx.as_ref() {
            while let Ok((title, text)) = rx.try_recv() {
                if title == crate::run_shell::STATUS_TITLE {
                    // A `-b` job's failure: a status line message, never the
                    // modal popup (run_shell::wait_background).
                    app.status_message = Some((text, std::time::Instant::now(), None));
                    state_dirty = true;
                } else if !text.is_empty() {
                    let lines: Vec<&str> = text.lines().collect();
                    let width = lines.iter().map(|l| l.len()).max().unwrap_or(40).max(20) as u16 + 4;
                    let height = (lines.len() as u16 + 2).max(5);
                    app.mode = Mode::PopupMode {
                        look: crate::popup::PopupLook::titled(&title),
                        command: title,
                        output: text,
                        process: None,
                        width: width.min(120),
                        height,
                        close: Default::default(),
                        popup_pane: None,
                        scroll_offset: 0,
                    };
                    state_dirty = true;
                }
            }
        }
        // Drain async #(command) format-job results (non-blocking): refresh the
        // cache entry and repaint so the fresh output replaces the stale one.
        if let Some(rx) = app.format_job_rx.as_ref() {
            while let Ok((cmd, output)) = rx.try_recv() {
                if let Ok(mut guard) = app.format_shell_cache.lock() {
                    let now = std::time::Instant::now();
                    guard.insert(cmd, crate::types::ShellEntry { at: now, value: output, running: false });
                }
                state_dirty = true;
            }
        }
        // ── Server-push: proactively send frames to attached clients ──
        // Instead of waiting for clients to poll dump-state, serialize
        // and push whenever state changed (PTY output, new window, key
        // echo, etc.).  This gives event-driven rendering like wezterm:
        // frames arrive within 1-5ms of ConPTY output instead of waiting
        // for the next client poll cycle (up to 50ms).
        // `pty_batch_pending`: the dirt this iteration saw is a pty batch the
        // top of the loop has not consumed yet, so the next iteration owns the
        // frame. Skipping the push here does not drop it and cannot lose data:
        // `state_dirty` stays set, `PTY_DATA_READY` is cleared only by the swap
        // at the top of the loop, and that swap re-sets `state_dirty` before
        // this push is reached again. It costs one loop iteration and no wait at
        // all, because `push_deferred` makes the next recv_timeout zero, and it
        // halves the frames a keystroke produces.
        // `refresh-on`: a pushed frame rebuilds the copy-mode snapshot too,
        // or the output that caused it never reaches the view.
        // A set-option a hook or a key binding ran in process already wrote
        // its value; this is the rest of what the SetOption request does.
        for option in std::mem::take(&mut app.in_process_option_writes) {
            let sync = crate::warm_pane_sync::for_option_change(&option, &app);
            crate::warm_pane_sync::apply(&mut app, &*pty_system, sync);
            if option == "pane-border-status" {
                resize_all_panes(&mut app);
            }
            if option == "window-size" && crate::resize_window::refresh_dynamic_window_sizes(&mut app) {
                resize_all_panes(&mut app);
            }
            meta_dirty = true;
            state_dirty = true;
        }
        // #1089, below build 22523 only: a frame that marked the active pane
        // from a cached "not a record reader" owes one more frame once that
        // answer is stale (window_ops::leaf_record_reader).  Elsewhere this is
        // one false atomic load.
        if crate::window_ops::take_reader_recheck_due() {
            state_dirty = true;
        }
        if state_dirty {
            crate::copy_mode::tick_auto_refresh(&mut app);
        }
        if (state_dirty || meta_dirty) && crate::types::has_frame_receivers() {
            state_dirty |= helpers::refresh_program_status_tabs(&app, &mut cached_program_status_version, &mut cached_windows_json)?;
        }
        let owe_push = (state_dirty || meta_dirty) && crate::types::has_frame_receivers();
        push_deferred = owe_push && pty_batch_pending;
        if owe_push && !pty_batch_pending {
            // PTY output can change only an OSC title. Refresh pane.title before
            // expanding host/status formats, just as an explicit DumpState does.
            helpers::propagate_osc_titles(&mut app);
            // Check bell/activity state for the pushed frame
            let push_alerts = helpers::check_window_activity(&mut app);
            if push_alerts.flags_changed {
                meta_dirty = true;
            }
            for event in &push_alerts.hooks {
                crate::commands::fire_hooks(&mut app, event);
            }
            // Rebuild metadata cache if structural changes happened.
            if meta_dirty {
                cached_windows_json = list_windows_json_with_tabs(&app)?;
                cached_tree_json = list_tree_json(&app)?;
                (cached_prefix_str, cached_prefix2_str) = prefix_json_strings(&app.prefix_key, app.prefix2_key.as_ref());
                cached_base_index = app.window_base_index;
                cached_pred_dim = app.prediction_dimming;
                cached_status_style = app.status_style.clone();
                cached_bindings_json = serialize_bindings_json(&app);
                meta_dirty = false;
            }
            let layout_json = dump_layout_json_fast(&mut app)?;
            combined_buf.clear();
            // #372: style options must be format-expanded too (see persistent
            // path above). wsf/wscf stay raw: per-window formats the client
            // expands with each window's own context.
            // All of it goes through the one guarded helper — this block used to
            // carry its own copy of the list WITHOUT the async guard, which is
            // what made every keystroke wait on a status-bar #() spawn.
            let sf = helpers::expand_status_formats(&app, &cached_status_style);
            let ss_escaped = json_escape_string(&sf.status_style);
            let sl_expanded = json_escape_string(&sf.status_left);
            let sr_expanded = json_escape_string(&sf.status_right);
            let pbs_escaped = json_escape_string(&sf.pane_border_style);
            let pabs_escaped = json_escape_string(&sf.pane_active_border_style);
            let pbhs_escaped = json_escape_string(&sf.pane_border_hover_style);
            let wsf_escaped = json_escape_string(&app.window_status_format);
            let wscf_escaped = json_escape_string(&app.window_status_current_format);
            let wss_escaped = json_escape_string(&sf.window_status_separator);
            let ws_style_escaped = json_escape_string(&sf.window_status_style);
            let wsc_style_escaped = json_escape_string(&sf.window_status_current_style);
            let mode_style_escaped = json_escape_string(&sf.mode_style);
            // #372: message-style was never sent to the client (it hard-coded
            // bg=yellow,fg=black). Send it, format-expanded.
            let message_style_escaped = json_escape_string(&sf.message_style);
            let message_command_style_escaped = json_escape_string(&sf.message_command_style);
            let status_position_escaped = json_escape_string(&app.status_position);
            let status_justify_escaped = json_escape_string(&app.status_justify);
            let status_format_json = &sf.status_format_json;
            let cursor_style_code = crate::rendering::configured_cursor_code();
            // The blink on its own, for a `cursor-style` that names no shape.
            let cursor_blink_mode = match crate::rendering::blink_only_mode() {
                Some(true) => "true",
                Some(false) => "false",
                None => "null",
            };
            let _ = std::fmt::Write::write_fmt(&mut combined_buf, format_args!(
                "{{\"layout\":{},\"windows\":{},\"prefix\":\"{}\",\"prefix2\":\"{}\",\"tree\":{},\"base_index\":{},\"pane_base_index\":{},\"prediction_dimming\":{},\"status_style\":\"{}\",\"status_left\":\"{}\",\"status_right\":\"{}\",\"pane_border_style\":\"{}\",\"pane_active_border_style\":\"{}\",\"pane_border_hover_style\":\"{}\",\"wsf\":\"{}\",\"wscf\":\"{}\",\"wss\":\"{}\",\"ws_style\":\"{}\",\"wsc_style\":\"{}\",\"clock_mode\":{},\"bindings\":{},\"status_left_length\":{},\"status_right_length\":{},\"status_lines\":{},\"status_format\":{},\"mode_style\":\"{}\",\"message_style\":\"{}\",\"message_command_style\":\"{}\",\"status_position\":\"{}\",\"status_justify\":\"{}\",\"cursor_style_code\":{},\"cursor_blink_mode\":{},\"status_visible\":{},\"repeat_time\":{},\"escape_time\":{},\"zoomed\":{},\"mouse_all\":{},\"pwsh_mouse_selection\":{},\"mouse_selection\":{},\"mouse_selection_force\":{},\"paste_detection\":{},\"choose_tree_preview\":{},\"scroll_enter_copy_mode\":{},\"mouse_drag_enter_copy_mode\":{},\"ctrl_wheel_zoom\":{},\"drag_end_default\":{},\"mouse_overrides\":{},\"bold_is_bright\":{},\"sixel\":{},\"sixel_mode\":\"{}\"}}",
                layout_json, cached_windows_json, cached_prefix_str, cached_prefix2_str, cached_tree_json, cached_base_index, app.pane_base_index_of(app.active_idx), cached_pred_dim, ss_escaped, sl_expanded, sr_expanded, pbs_escaped, pabs_escaped, pbhs_escaped, wsf_escaped, wscf_escaped, wss_escaped, ws_style_escaped, wsc_style_escaped,
                matches!(app.mode, Mode::ClockMode), cached_bindings_json,
                app.status_left_length, app.status_right_length, app.status_lines, status_format_json,
                mode_style_escaped, message_style_escaped, message_command_style_escaped, status_position_escaped, status_justify_escaped,
                cursor_style_code, cursor_blink_mode, app.status_visible, app.repeat_time_ms, app.escape_time_ms,
                app.windows.get(app.active_idx).map_or(false, |w| w.zoom_saved.is_some()),
                crate::window_ops::window_wants_all_motion(app.windows.get(app.active_idx)),
                app.pwsh_mouse_selection,
                app.mouse_selection,
                app.mouse_selection_force,
                app.paste_detection,
                app.choose_tree_preview,
                app.scroll_enter_copy_mode,
                app.mouse_drag_enter_copy_mode,
                app.ctrl_wheel_zoom,
                crate::mouse_keys::drag_end_is_default(&app),
                crate::mouse_keys::client_overrides(&app),
                app.bold_is_bright,
                app.sixel != crate::types::SixelMode::Off,
                app.sixel.as_str(),
            ));
            // #633 follow up: a malformed buffer here used to be a quiet
            // no op; never let it end the server. Skipping the append degrades
            // to the client's own defaults for these fields.
            if let Err(e) = helpers::append_client_render_options_json(
                &mut combined_buf,
                &sf.client_render_options,
            ) {
                if crate::debug_log::server_log_enabled() {
                    crate::debug_log::server_log(
                        "render",
                        &format!("client render options omitted: {e}"),
                    );
                }
            }
            // The session's name, as the dump-state reply carries it. Attached
            // clients take most frames from this push, so without it their
            // `[#S]` and the rename overlay never saw the live name.
            helpers::append_session_name_json(&app.session_name, &mut combined_buf);
            helpers::append_key_table_json(app.current_key_table.as_deref(), &mut combined_buf); helpers::append_default_key_table_json(helpers::default_key_table(&app), &mut combined_buf);
            // Inject overlay state (popup, menu, confirm, display_panes)
            {
                // Inject clock_colour if set
                if let Some(cc) = app.builtin_text_options.get("clock-mode-colour") {
                    if combined_buf.ends_with('}') {
                        combined_buf.pop();
                        combined_buf.push_str(",\"clock_colour\":\"");
                        combined_buf.push_str(&json_escape_string(cc));
                        combined_buf.push_str("\"}");
                    }
                }
                // clock-mode-style, the active window's or the global one.
                crate::clock_style::append_frame_json(&app, &mut combined_buf);
                        crate::pane_style::append_frame_json(&app, &mut combined_buf);
                // Inject pane-border-status and pane-border-format
                if let Some(pbs) = app.builtin_text_options.get("pane-border-status") {
                    if combined_buf.ends_with('}') {
                        combined_buf.pop();
                        combined_buf.push_str(",\"pane_border_status\":\"");
                        combined_buf.push_str(&json_escape_string(pbs));
                        combined_buf.push('"');
                        if let Some(pbf) = app.builtin_text_options.get("pane-border-format") {
                            combined_buf.push_str(",\"pane_border_format\":\"");
                            combined_buf.push_str(&json_escape_string(pbf));
                            combined_buf.push('"');
                        }
                        combined_buf.push('}');
                    }
                }
                // Inject pane-border-lines independently — it may be set
                // without pane-border-status.
                if let Some(pbl) = app.builtin_text_options.get("pane-border-lines") {
                    if combined_buf.ends_with('}') {
                        combined_buf.pop();
                        combined_buf.push_str(",\"pane_border_lines\":\"");
                        combined_buf.push_str(&json_escape_string(pbl));
                        combined_buf.push('"');
                        combined_buf.push('}');
                    }
                }
                helpers::append_copy_ln_json(&app, &mut combined_buf);
                helpers::append_floats_json(&app, &mut combined_buf);
                // set-titles: when on, ship the expanded set-titles-string so the
                // client emits OSC 0 to its host terminal. Expanded up in
                // expand_status_formats, under the async guard — it used to be
                // expanded right here, outside it.
                if let Some(title) = sf.host_title.as_deref() {
                    if combined_buf.ends_with('}') {
                        combined_buf.pop();
                        combined_buf.push_str(",\"host_title\":\"");
                        combined_buf.push_str(&json_escape_string(title));
                        combined_buf.push_str("\"}");
                    }
                }
                // Issue #269: forward OSC 9;4 progress from the active pane.
                if combined_buf.ends_with('}') {
                    if let Some((s, v)) = helpers::active_pane_progress(&app) {
                        combined_buf.pop();
                        combined_buf.push_str(",\"host_progress\":\"");
                        combined_buf.push_str(&format!("{};{}", s, v));
                        combined_buf.push_str("\"}");
                    }
                }
                let overlay_json = serialize_overlay_json(&app);
                if !overlay_json.is_empty() && combined_buf.ends_with('}') {
                    combined_buf.pop();
                    combined_buf.push_str(&overlay_json);
                    combined_buf.push('}');
                }
            }
            // Ingest OSC 52 from pane child processes (e.g. Claude Code
            // `/copy`).  See sibling call in the dump-state response path
            // for full context.  Gated by `set-clipboard` inside the helper.
            crate::server::helpers::drain_osc52(&mut app);
            cached_dump_state.clear();
            cached_dump_state.push_str(&combined_buf);
            // One-shot clipboard and bell AFTER caching (they must not
            // persist in the cache), last in the frame (frame_oneshot).
            crate::frame_oneshot::append(&mut combined_buf, &helpers::take_frame_oneshots(&mut app));
            cached_data_version = combined_data_version(&app);
            state_dirty = false;
            crate::pty_trace::mark_plain("f", combined_buf.len());
            crate::types::push_frame(&combined_buf);
        }
        if auto_rename_owed {
            auto_rename_owed = false;
            if auto_rename_windows(&mut app) {
                meta_dirty = true;
                state_dirty = true;
            }
        }
        // ── Status-interval timer: fire hooks periodically ──
        if app.should_run_status_interval_timer() {
            let elapsed = app.last_status_interval_fire.elapsed().as_secs();
            if elapsed >= app.status_interval {
                app.last_status_interval_fire = std::time::Instant::now();
                let _pre_status_idx = app.active_idx;
                let cmds: Vec<String> = app.hooks.get("status-interval").cloned().unwrap_or_default();
                let cmds: Vec<String> = cmds.iter().map(|c| crate::commands::ensure_background(c)).collect();
                crate::commands::run_hook_commands(&mut app, &cmds);
                if app.active_idx != _pre_status_idx && crate::debug_log::server_log_enabled() {
                    crate::debug_log::server_log("switch", &format!(
                        "active_idx changed {} -> {} by status-interval hook",
                        _pre_status_idx, app.active_idx));
                }
                // Mark state dirty so the next loop iteration pushes a fresh
                // frame with re-expanded strftime codes (%H:%M:%S, %r, etc.)
                // in status-left / status-right.  Without this, the status
                // bar clock never updates for persistent (TUI) clients.
                state_dirty = true;
            }
        }
        // ── Subscription check: expand format strings and emit %subscription-changed ──
        // Zero cost when no clients have subscriptions.
        if !app.control_clients.is_empty() {
            let now_sub = std::time::Instant::now();
            // Phase 1: collect (client_id, sub_name, format) pairs that need checking
            let mut to_check: Vec<(u64, String, String, String)> = Vec::new();
            for client in app.control_clients.values_mut() {
                if client.subscriptions.is_empty() {
                    continue;
                }
                let sub_names: Vec<String> = client.subscriptions.keys().cloned().collect();
                for name in sub_names {
                    // Rate limit: at most once per second per subscription
                    if let Some(last) = client.subscription_last_check.get(&name) {
                        if now_sub.duration_since(*last).as_secs() < 1 {
                            continue;
                        }
                    }
                    client.subscription_last_check.insert(name.clone(), now_sub);
                    let (target, format) = client.subscriptions[&name].clone();
                    to_check.push((client.client_id, name, target, format));
                }
            }
            // Phase 2: check each due subscription once per object its
            // target names (see check_subscription). iTerm2 subscribes once
            // per pane (`<name>:%<id>:#{pane_title}`); expanding every
            // subscription against the active pane put the active pane's
            // title on every tab.
            let mut sub_notifs: Vec<(u64, crate::types::ControlNotification)> = Vec::new();
            for (cid, name, target, format) in &to_check {
                let Some(mut last) = app.control_clients.get_mut(cid)
                    .map(|cc| std::mem::take(&mut cc.subscription_values)) else { continue };
                let notifs = check_subscription(&app, &mut last, name, target, format);
                if let Some(cc) = app.control_clients.get_mut(cid) {
                    cc.subscription_values = last;
                }
                sub_notifs.extend(notifs.into_iter().map(|n| (*cid, n)));
            }
            for (cid, notif) in sub_notifs {
                if let Some(cc) = app.control_clients.get(&cid) {
                    let _ = cc.notification_tx.send(notif);
                }
            }
        }
        // ── PaneChooser timeout ──
        // Auto-close display-panes overlay after display-panes-time (default 1000ms).
        if let Mode::PaneChooser { opened_at } = &app.mode {
            if opened_at.elapsed() > Duration::from_millis(app.display_panes_time_ms) {
                app.mode = Mode::Passthrough;
                state_dirty = true;
            }
        }
        // ── Popup child exit detection ──
        // Check if popup PTY's child process has exited; if so, auto-close.
        // A command line waiting on the popup keeps its command's status.
        if !app.popup_waiters.is_empty() {
            crate::popup::note_popup_exit(&mut app);
        }
        // Whether it closes then is -E's, -EE's (exit status 0 only) or -K's.
        if let Mode::PopupMode { ref mut popup_pane, close, .. } = app.mode {
            let should_close = match popup_pane {
                Some(ref mut pane) => matches!(pane.child.try_wait(), Ok(Some(status)) if close.closes_on_exit(status.exit_code())),
                None => false,
            };
            if should_close {
                app.mode = Mode::Passthrough;
                state_dirty = true;
            }
        }
        // However the popup went away this round (its command's exit above, a
        // key, -C, another overlay), the command lines waiting on it return.
        crate::popup::settle_popup_waiters(&mut app);
        // Reap exited floating panes (tmux new-pane) across all windows: a float
        // whose child process has exited is removed, and the focus index is
        // fixed up so it never dangles past the end of the vec.
        for win in app.windows.iter_mut() {
            if win.floating.is_empty() { continue; }
            let before = win.floating.len();
            win.floating.retain_mut(|fp| !matches!(fp.pane.child.try_wait(), Ok(Some(_))));
            if win.floating.len() != before {
                // Simplest correct focus fix: focus the last remaining float, or
                // drop focus entirely when none remain.
                win.floating_focus = if win.floating.is_empty() {
                    None
                } else {
                    Some(win.floating.len() - 1)
                };
                state_dirty = true;
            }
        }
        // Check if all windows/panes have exited (throttled to every 250ms)
        if last_reap.elapsed() >= Duration::from_millis(100) {
            last_reap = Instant::now();
            // tmux parity (input_osc_52 paste_add): pane initiated OSC 52
            // must land in the paste buffer stack even when NO client is
            // attached, because tmux captures it server side during input
            // parsing. The dump-state builders only drain while a client
            // polls, so this tick is what makes show-buffer work for
            // detached sessions.
            crate::server::helpers::drain_osc52(&mut app);
            // #450: self-heal the warm pane pool.  The spare shell can die
            // while idling (shell crash, external kill, dead conhost); the
            // consume-time gate in create_window/split then falls back to a
            // cold spawn, but replacing the corpse here keeps the next
            // new-window on the instant warm path.
            // Dropping the corpses is all that is needed: the deficit they
            // leave behind is refilled by the background spawner on the very
            // next loop tick, off the command path.
            // Panes joined into other sessions: end the ones whose tunnel
            // closed (the target dropped them or its server ended) and drop
            // the ones whose child exited.
            crate::cross_session_server::reap_forwarded_panes(&mut app);
            let reaped = app.warm_pane.reap_dead();
            if reaped > 0 {
                crate::warm_trace!("pool: reaped {} dead spare(s), depth now {}", reaped, app.warm_pane.len());
            }
            // #450 (opt-in `@heal-crashed-panes`): a shell can FailFast on its
            // very first ConPTY read right after a warm-pane transplant (pwsh
            // whose PSReadLine is not the active reader hits ERROR_INVALID_PARAMETER
            // in its fallback ReadLineFromFile). The pane passed the consume-time
            // liveness gate, then died a beat later, so the reaper would prune it
            // to a broken/empty window. If a pane's shell exits within a short
            // grace window of being spawned, treat it as crash-on-startup and
            // respawn a fresh shell IN PLACE (at most once per pane) so the user
            // still gets a working window. Runs BEFORE reap so the revived pane
            // is not pruned.
            if app.heal_crashed_panes() {
                let grace = Duration::from_millis(4000);
                let mut to_heal: Vec<(usize, Vec<usize>, usize)> = Vec::new();
                for wi in 0..app.windows.len() {
                    for id in tree::collect_pane_ids(&app.windows[wi].root) {
                        if app.healed_pane_ids.contains(&id) { continue; }
                        let Some(path) = tree::find_path_by_id(&app.windows[wi].root, id) else { continue; };
                        if let Some(pane) = tree::active_pane_mut(&mut app.windows[wi].root, &path) {
                            let young = pane.spawned_at.map(|t| t.elapsed() < grace).unwrap_or(false);
                            if !young { continue; }
                            if matches!(pane.child.try_wait(), Ok(Some(_))) {
                                to_heal.push((wi, path, id));
                            }
                        }
                    }
                }
                for (wi, path, id) in to_heal {
                    match crate::window_ops::heal_respawn_pane(&mut app, &*pty_system, wi, &path) {
                        Ok(()) => {
                            app.healed_pane_ids.insert(id);
                            state_dirty = true;
                            crate::debug_log::server_log("heal", &format!(
                                "respawned crashed pane {} in window {} (@heal-crashed-panes)", id, wi));
                        }
                        Err(e) => crate::debug_log::server_log("heal", &format!(
                            "heal respawn failed for pane {}: {}", id, e)),
                    }
                }
            }
            // Snapshot per-window state BEFORE reap so we can diff and emit
            // accurate %window-close / %layout-change / %window-pane-changed
            // notifications to control-mode clients (iTerm2 etc.).  Without
            // this, a pane that exits naturally (`exit` in pwsh, child dies)
            // is silently pruned server-side but iTerm2 keeps showing the
            // dead split forever.  Fixes the "exit doesn't kill the pane"
            // report on issue #261.
            let pre_reap: Vec<(usize, Option<usize>, usize)> = if !app.control_clients.is_empty() {
                app.windows.iter().map(|w| (
                    w.id,
                    tree::get_active_pane_id(&w.root, &w.active_path),
                    tree::count_panes(&w.root),
                )).collect()
            } else { Vec::new() };
            let (all_empty, any_pruned, any_newly_dead) = tree::reap_children(&mut app)?;
            if any_pruned {
                // A pane was removed from the tree - resize remaining panes to fill the space
                resize_all_panes(&mut app);
                // Notify any attached control-mode clients about the diff.
                if !app.control_clients.is_empty() {
                    for (win_id, prev_active, prev_leaves) in &pre_reap {
                        if let Some((w_idx, w)) = app.windows.iter().enumerate().find(|(_, w)| w.id == *win_id) {
                            let new_leaves = tree::count_panes(&w.root);
                            let new_active = tree::get_active_pane_id(&w.root, &w.active_path);
                            if new_leaves != *prev_leaves {
                                if let Some(n) = control::layout_change(&app, w_idx, w.area) {
                                    control::emit_notification(&app, n);
                                }
                            }
                            if new_active != *prev_active {
                                if let Some(pid) = new_active {
                                    control::emit_notification(&app, crate::types::ControlNotification::WindowPaneChanged {
                                        window_id: *win_id,
                                        pane_id: pid,
                                    });
                                }
                            }
                        }
                        // A window that lost its last pane is announced by
                        // sync_window_changes below.
                    }
                }
            }
            if any_pruned || any_newly_dead {
                // A pane exited — fire hooks whether it was removed (remain-on-exit off)
                // or just marked dead (remain-on-exit on).  Fixes #227.
                state_dirty = true;
                meta_dirty = true;
                crate::commands::fire_hooks(&mut app, "pane-died");
                crate::commands::fire_hooks(&mut app, "pane-exited");
            }
            // Windows a pane exit removed, and any the hooks above made or
            // closed, outside any request (#811).
            control::sync_window_changes(&mut app);
            if app.exit_empty && all_empty && !app.forwarded_panes.is_empty() {
                // The session's last pane went, and one of them went into
                // another session through join-pane. In tmux the session is
                // destroyed and that pane lives on in its new session; here
                // this process holds its ConPTY, so it stays up as the host.
                warm_debug(&format!("EXIT_EMPTY for session '{}' while hosting {} forwarded pane(s) -> forward host", app.session_name, app.forwarded_panes.len()));
                crate::cross_session_server::become_forward_host(&mut app, session_guard.take());
            }
            if app.exit_empty && all_empty {
                warm_debug(&format!("EXIT_EMPTY firing for session '{}' (all panes empty/dead) -> removing port file + process::exit", app.session_name));
                // Notify CC clients that the session is ending so iTerm2
                // closes the native window cleanly (same path as KillServer).
                if !app.control_clients.is_empty() {
                    control::emit_notification(
                        &app,
                        crate::types::ControlNotification::Exit { reason: None },
                    );
                    // Give notification threads time to flush %exit through
                    // the DCS stream before we tear down the process.
                    std::thread::sleep(std::time::Duration::from_millis(80));
                }
                // Every registry file of the session, not only .port and .key:
                // .pid and .sid used to stay behind after a natural exit.
                crate::session::remove_session_registry_files(std::path::Path::new(
                    &crate::paths::port_file(&app.port_file_base()),
                ));
                release_session_name(&mut session_guard);
                if crate::types::send_directive_to_all_clients("DETACH") > 0 {
                    crate::types::wait_client_writers_gone(crate::types::DETACH_FLUSH_BUDGET);
                }
                crate::types::shutdown_persistent_streams();
                // Kill warm pane's child (process::exit skips Drop)
                app.warm_pane.kill_all();
                // ...and the spares whose spawn is still in flight, which the pool
                // cannot see because they have not reached AppState yet. Without this,
                // a teardown during a surge left the shells born a few milliseconds
                // later parented to a dead psmux, idle at a prompt forever (#686).
                crate::warm_pane_sync::reap_inflight_spares();
                // Panes removed just before the end whose kill is still queued.
                tree::pane_kill::flush(Duration::from_secs(3));
                std::thread::sleep(std::time::Duration::from_millis(10));
                app.pipe_panes.clear();
                // Let one-shot replies already answered finish their close first.
                crate::server::connection::wait_one_shot_replies(crate::server::connection::ONE_SHOT_EXIT_BUDGET);
                std::process::exit(0);
            }
        }
        // recv_timeout already handles the wait; no additional sleep needed.
    }
    #[allow(unreachable_code)]
    Ok(())
}

/// The objects a `refresh-client -B name:target:format` subscription is
/// expanded for, as tmux 3.8's monitor_check_* (monitor.c) walk them: `%*`
/// every pane, `%N` that pane unless it is dead, `@*` every window, `@N` that
/// window, empty the session (its active window and pane). Floating panes
/// count as panes, after the tiled ones, as `#{P:}` walks them. Each entry is
/// (cache-key suffix, window position, pane id, expanded value). The suffix
/// names the object and its window's index, `%id:index` or `@id:index`, as
/// tmux keys its last values by pane or window and `wl->idx`; it is empty for
/// the session. The window and pane are `None` where tmux writes `-` (the
/// pane of a window target, both for the session target). A pane or window
/// that no longer exists yields nothing.
fn subscription_instances(app: &AppState, target: &str, format: &str) -> Vec<(String, Option<usize>, Option<usize>, String)> {
    use crate::control::SubscriptionTarget;
    // tmux expands subscriptions with FORMAT_NOJOBS (monitor.c
    // monitor_create_formats): `#()` is empty and starts no command. Here a
    // `#()` would run synchronously in the server loop, once per object.
    let _nojobs = crate::format::NoJobsFormatGuard::new();
    let mut out = Vec::new();
    if app.windows.is_empty() {
        return out;
    }
    match crate::control::parse_subscription_target(target) {
        Some(SubscriptionTarget::AllPanes) => {
            for (wi, w) in app.windows.iter().enumerate() {
                let mut ids = tree::collect_pane_ids(&w.root);
                ids.extend(w.floating.iter().map(|fp| fp.id));
                for pid in ids {
                    let value = crate::format::expand_format_for_pane_by_id(format, app, pid);
                    out.push((format!("%{}:{}", pid, app.win_display_index(wi)), Some(wi), Some(pid), value));
                }
            }
        }
        Some(SubscriptionTarget::Pane(pid)) => {
            // tmux skips a pane whose process is gone (`wp->fd == -1`).
            let found = tree::find_pane_by_id_global(app, pid)
                .and_then(|(wi, pos)| tree::get_nth_pane(&app.windows[wi].root, pos).map(|p| (wi, p.dead)))
                .or_else(|| tree::find_floating_by_id(app, pid)
                    .map(|(wi, fi)| (wi, app.windows[wi].floating[fi].pane.dead)));
            if let Some((wi, false)) = found {
                let value = crate::format::expand_format_for_pane_by_id(format, app, pid);
                out.push((format!("%{}:{}", pid, app.win_display_index(wi)), Some(wi), Some(pid), value));
            }
        }
        Some(SubscriptionTarget::AllWindows) => {
            for wi in 0..app.windows.len() {
                let value = crate::format::expand_format_for_window(format, app, wi);
                out.push((format!("@{}:{}", app.windows[wi].id, app.win_display_index(wi)), Some(wi), None, value));
            }
        }
        Some(SubscriptionTarget::Window(wid)) => {
            if let Some(wi) = find_window_index_by_id(app, wid) {
                let value = crate::format::expand_format_for_window(format, app, wi);
                out.push((format!("@{}:{}", wid, app.win_display_index(wi)), Some(wi), None, value));
            }
        }
        Some(SubscriptionTarget::Session) => {
            if app.active_idx < app.windows.len() {
                out.push((String::new(), None, None, crate::format::expand_format(format, app)));
            }
        }
        // Never stored: parse_subscription_request turns it into a removal.
        None => {}
    }
    out
}

/// One check of subscription `name`, as tmux 3.8's monitor_check_*: a
/// `%subscription-changed` for each object whose value differs from the last
/// one sent. `last` holds those values, under `name` for the session and
/// `name` + U+001F + `%id:index` / `@id:index` for a pane or window, and is
/// updated here. A pane or window seen under a new index has no last value,
/// so it is reported again, as in tmux. For `%*` and `@*`, the entries not
/// seen in this check are dropped, as tmux's monitor_sweep_all_panes /
/// monitor_sweep_all_windows drop them; tmux keeps the entries of `%N` and
/// `@N`, so a dead pane that comes back with the same value is not reported.
fn check_subscription(
    app: &AppState,
    last: &mut std::collections::HashMap<String, String>,
    name: &str,
    target: &str,
    format: &str,
) -> Vec<crate::types::ControlNotification> {
    use crate::control::SubscriptionTarget;
    let sweep = matches!(
        crate::control::parse_subscription_target(target),
        Some(SubscriptionTarget::AllPanes | SubscriptionTarget::AllWindows)
    );
    let prefix = format!("{}\u{1f}", name);
    let mut live = std::collections::HashSet::new();
    let mut out = Vec::new();
    for (suffix, wi, pane_id, value) in subscription_instances(app, target, format) {
        let key = if suffix.is_empty() { name.to_string() } else { format!("{}{}", prefix, suffix) };
        live.insert(key.clone());
        if last.get(&key) == Some(&value) {
            continue;
        }
        last.insert(key, value.clone());
        out.push(crate::types::ControlNotification::SubscriptionChanged {
            name: name.to_string(),
            session_id: app.session_id,
            window: wi.map(|wi| (app.windows[wi].id, app.win_display_index(wi))),
            pane_id,
            value,
        });
    }
    if sweep {
        last.retain(|k, _| !k.starts_with(&prefix) || live.contains(k));
    }
    out
}

/// Forget the last values of subscription `name`: its own entry and its
/// per-object entries (`name` + U+001F + `%id:index` / `@id:index`).
fn clear_subscription_values(values: &mut std::collections::HashMap<String, String>, name: &str) {
    let prefix = format!("{}\u{1f}", name);
    values.retain(|k, _| k != name && !k.starts_with(&prefix));
}

#[cfg(test)]
#[path = "../../tests-rs/test_issue505_rename_session_guard.rs"]
mod tests_issue505_rename_session_guard;

#[cfg(test)]
#[path = "../../tests-rs/test_detach_all_but_target.rs"]
mod test_detach_all_but_target;

#[cfg(test)]
#[path = "../../tests-rs/test_issue574_rename_loop_guard.rs"]
mod tests_issue574_rename_loop_guard;

#[cfg(test)]
#[path = "../../tests-rs/test_server.rs"]
mod tests;

#[cfg(test)]
#[path = "../../tests-rs/test_issue169_manual_rename.rs"]
mod test_issue169;

#[cfg(test)]
#[path = "../../tests-rs/test_pane_title.rs"]
mod test_pane_title;

#[cfg(test)]
#[path = "../../tests-rs/test_issue202_switch_client.rs"]
mod test_issue202;

#[cfg(test)]
#[path = "../../tests-rs/test_new_session_env.rs"]
mod test_new_session_env;

#[cfg(test)]
#[cfg(windows)]
#[path = "../../tests-rs/test_issue167_startup_log.rs"]
mod test_issue167_startup_log;

#[cfg(test)]
#[path = "../../tests-rs/test_issue370_startup_error_passthrough.rs"]
mod test_issue370_startup_error_passthrough;

#[cfg(test)]
#[path = "../../tests-rs/test_issue431_m4_blobs.rs"]
pub(crate) mod test_issue431_m4_blobs;

#[cfg(test)]
#[path = "../../tests-rs/test_issue459_warm_single_instance.rs"]
mod test_issue459_warm_single_instance;

#[cfg(test)]
#[path = "../../tests-rs/test_issue658_nc_decision.rs"]
mod test_issue658_nc_decision;

#[cfg(test)]
#[path = "../../tests-rs/test_issue674_claim_window_name.rs"]
mod test_issue674_claim_window_name;
#[cfg(test)]
#[path = "../../tests-rs/test_issue1147_1149_claim.rs"]
mod test_issue1147_1149_claim;

#[cfg(test)]
#[path = "../../tests-rs/test_issue677_warm_spawn_lock.rs"]
mod test_issue677_warm_spawn_lock;

#[cfg(test)]
#[path = "../../tests-rs/test_issue706_config_warnings_reply.rs"]
mod test_issue706_config_warnings_reply;

#[cfg(test)]
#[path = "../../tests-rs/test_copy_mode_parity_send_keys_x.rs"]
mod tests_copy_mode_parity_send_keys_x;

#[cfg(test)]
#[path = "../../tests-rs/test_select_pane_input_off.rs"]
mod tests_select_pane_input_off;

#[cfg(test)]
#[path = "../../tests-rs/test_control_subscription_targets.rs"]
mod tests_control_subscription_targets;

#[cfg(test)]
#[path = "../../tests-rs/test_issue1118_prefix_json_escape.rs"]
mod tests_issue1118_prefix_json_escape;

#[cfg(test)]
#[path = "../../tests-rs/test_issue1127_claim_spawn_inputs.rs"]
mod tests_issue1127_claim_spawn_inputs;
