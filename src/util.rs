use std::io;

use serde::{Serialize, Deserialize};

use crate::types::{AppState, Node};

/// Shared lock for tests that mutate the process-global USERPROFILE/HOME env.
/// `std::env::set_var`/`remove_var` are process-wide, so every test module that
/// touches them (e.g. test_config_plugin_paths and test_issue167_startup_log)
/// must serialise through THIS single lock rather than a per-module mutex.
/// With separate mutexes, a reader in one module can observe a half-swapped env
/// set by another module and panic (flaky server-startup.log tests under the
/// full parallel suite). `lock_test_env` recovers a poisoned lock so a panicking
/// test cannot cascade failures into every later env-touching test.
#[cfg(test)]
pub(crate) static TEST_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
pub(crate) fn lock_test_env() -> std::sync::MutexGuard<'static, ()> {
    TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// The variables that change a fresh `AppState`'s warm pool (`PSMUX_NO_WARM`
/// turns it off, `PSMUX_WARM_POOL_SIZE` sets its depth). A test that compares
/// a fresh server's defaults would otherwise pass or fail on how the suite was
/// started: run with PSMUX_NO_WARM=1, as psmux's own test runners set it, six
/// of them failed every time.
#[cfg(test)]
pub(crate) const WARM_ENV_VARS: [&str; 2] = ["PSMUX_NO_WARM", "PSMUX_WARM_POOL_SIZE"];

/// Clears `WARM_ENV_VARS` and puts them back on drop. The caller must hold
/// `lock_test_env` for as long as this lives (see `pristine_warm_env` for a
/// guard that takes it).
#[cfg(test)]
pub(crate) struct WarmEnvCleared(Vec<(&'static str, Option<String>)>);

#[cfg(test)]
impl WarmEnvCleared {
    pub(crate) fn clear() -> Self {
        WarmEnvCleared(WARM_ENV_VARS.into_iter().map(|name| {
            let previous = std::env::var(name).ok();
            std::env::remove_var(name);
            (name, previous)
        }).collect())
    }
}

#[cfg(test)]
impl Drop for WarmEnvCleared {
    fn drop(&mut self) {
        for (name, previous) in &self.0 {
            match previous {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
    }
}

/// `lock_test_env` plus `WarmEnvCleared`: a fresh `AppState` built while this
/// lives has the warm pool a user's server gets, whatever the suite's env.
/// Fields drop in order, so the variables are back before the lock goes.
#[cfg(test)]
pub(crate) struct PristineWarmEnv {
    _cleared: WarmEnvCleared,
    _lock: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
pub(crate) fn pristine_warm_env() -> PristineWarmEnv {
    let lock = lock_test_env();
    PristineWarmEnv { _cleared: WarmEnvCleared::clear(), _lock: lock }
}

/// The pty a pane fixture needs when no process is ever going to use it.
///
/// A fixture that only has to hand `Pane` a master, a writer and a child used
/// to open a real pseudo console and spawn `cmd /c exit` into it. Measured over
/// one full run of the suite, that is 464 pseudo consoles and 464 processes,
/// plus the console host Windows starts behind each one, for tests whose
/// subject is a struct field. Every one of them is also a chance to hit the
/// spawn-then-close race #695 reports.
///
/// `resize` answers Ok because the warm pool probes a spare's liveness with it
/// (`pane.rs`), reads yield nothing, and writes are discarded: no test in the
/// suite reads back what was written to a pane's master.
#[cfg(test)]
#[derive(Debug)]
pub(crate) struct StubMasterPty {
    size: std::sync::Mutex<portable_pty::PtySize>,
}

#[cfg(test)]
impl portable_pty::MasterPty for StubMasterPty {
    fn resize(&self, size: portable_pty::PtySize) -> Result<(), anyhow::Error> {
        *self.size.lock().unwrap_or_else(|e| e.into_inner()) = size;
        Ok(())
    }
    fn get_size(&self) -> Result<portable_pty::PtySize, anyhow::Error> {
        Ok(*self.size.lock().unwrap_or_else(|e| e.into_inner()))
    }
    fn try_clone_reader(&self) -> Result<Box<dyn io::Read + Send>, anyhow::Error> {
        Ok(Box::new(io::empty()))
    }
    fn take_writer(&self) -> Result<Box<dyn io::Write + Send>, anyhow::Error> {
        Ok(Box::new(io::sink()))
    }
}

/// The master and the writer for a pane fixture, without a pseudo console.
#[cfg(test)]
pub(crate) fn stub_pane_pty(
    size: portable_pty::PtySize,
) -> (Box<dyn portable_pty::MasterPty>, Box<dyn crate::pane::PaneInputSink>) {
    (Box::new(StubMasterPty { size: std::sync::Mutex::new(size) }), Box::new(io::sink()))
}

/// The child a pane fixture names when no process is ever going to run.
///
/// `exited` is what `cmd /c exit` had already become by the time the test body
/// ran, and `running` is what `cmd /c pause` was: the pools reap a spare whose
/// child has exited (#450), so a fixture holding a spare has to say running.
/// There is no pid to report, which is the state those fixtures already
/// documented as "no live child, so every process probe fails"; the difference
/// is that it is now true every time rather than most of the time.
#[cfg(test)]
#[derive(Debug)]
pub(crate) struct StubChild {
    running: bool,
}

#[cfg(test)]
impl StubChild {
    pub(crate) fn exited() -> Box<dyn portable_pty::Child + Send + Sync> {
        Box::new(Self { running: false })
    }

    pub(crate) fn running() -> Box<dyn portable_pty::Child + Send + Sync> {
        Box::new(Self { running: true })
    }
}

#[cfg(test)]
impl portable_pty::ChildKiller for StubChild {
    fn kill(&mut self) -> io::Result<()> {
        self.running = false;
        Ok(())
    }
    fn clone_killer(&self) -> Box<dyn portable_pty::ChildKiller + Send + Sync> {
        Box::new(Self { running: self.running })
    }
}

#[cfg(test)]
impl portable_pty::Child for StubChild {
    fn try_wait(&mut self) -> io::Result<Option<portable_pty::ExitStatus>> {
        if self.running {
            Ok(None)
        } else {
            Ok(Some(portable_pty::ExitStatus::with_exit_code(0)))
        }
    }
    fn wait(&mut self) -> io::Result<portable_pty::ExitStatus> {
        self.running = false;
        Ok(portable_pty::ExitStatus::with_exit_code(0))
    }
    fn process_id(&self) -> Option<u32> {
        None
    }
    fn as_raw_handle(&self) -> Option<std::os::windows::io::RawHandle> {
        None
    }
}

/// How long a test pty child is given to get out of its own loader.
///
/// Measured on Windows 11 with pwsh behind a ConPTY: a child whose pty is
/// closed 0ms or 1ms after the spawn dies as 0xC0000142 (STATUS_DLL_INIT_FAILED)
/// every time, one closed at 3ms survives, and from 8ms on it dies as
/// 0xC000013A (STATUS_CONTROL_C_EXIT) like any console process whose console
/// went away. The window is a couple of milliseconds wide; this budget is two
/// orders above it so a loaded machine still clears it.
#[cfg(test)]
const PTY_CHILD_LOADER_GRACE: std::time::Duration = std::time::Duration::from_millis(250);

/// Spawn the child that holds a test pty open, and do not hand it back until it
/// is past the point where closing that pty would kill it in the loader.
///
/// A test helper used to spawn and walk away:
///
/// ```ignore
/// let child = pair.slave.spawn_command(cmd).expect("spawn dummy");
/// ```
///
/// `CreateProcessW` has returned success by then, so the spawn looks fine, but
/// the child is still loading its DLLs. A short test can finish and drop the
/// pty inside that window, and the child dies as 0xC0000142. Nothing observed
/// it: the exit code was never read, so the suite stayed green while Windows
/// put an error dialog on the screen for a failure no test could attribute.
///
/// This waits for one of two proofs that the loader is done. A child that exits
/// on its own, which is what `cmd /c exit` does, has plainly finished, and its
/// code is checked. A child meant to stay up, which is what `cmd /c pause`
/// does, proves it by still being alive after the grace period.
/// It returns a `Result` because several helpers spawn inside a retry loop and
/// treat a refusal as a reason to try again rather than to fail; an early bad
/// exit is reported the same way so those loops keep their shape.
#[cfg(test)]
pub(crate) fn spawn_pty_child(
    slave: &dyn portable_pty::SlavePty,
    cmd: portable_pty::CommandBuilder,
) -> io::Result<Box<dyn portable_pty::Child + Send + Sync>> {
    let mut child = slave
        .spawn_command(cmd)
        .map_err(|e| io::Error::other(format!("spawn: {e:?}")))?;
    let deadline = std::time::Instant::now() + PTY_CHILD_LOADER_GRACE;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let code = status.exit_code();
                if code != 0 {
                    return Err(io::Error::other(format!(
                        "the child exited 0x{code:08X} before the test could use it; \
                         0xC0000142 means its pty was closed while it was still loading"
                    )));
                }
                return Ok(child);
            }
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    return Ok(child);
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            Err(e) => return Err(io::Error::other(format!("try_wait: {e:?}"))),
        }
    }
}

/// End every real shell an `AppState` is holding, before the state drops.
///
/// Only two test modules reach the production spawn, and both of them do it
/// with a real shell rather than the dummy the other helpers use. Dropping the
/// state closes those ptys, and a shell young enough is still in its loader
/// when that happens, so the test has to end them itself and wait.
///
/// Both stores are drained: the windows, whose panes hold a transplanted or
/// cold spawned shell, and the pool, whose spares were never claimed.
#[cfg(test)]
pub(crate) fn kill_app_shells(app: &mut AppState) {
    fn walk(node: &mut Node) {
        match node {
            Node::Leaf(p) => kill_pty_child(&mut *p.child),
            Node::Split { children, .. } => {
                for c in children {
                    walk(c);
                }
            }
        }
    }
    for win in &mut app.windows {
        walk(&mut win.root);
        for f in &mut win.floating {
            kill_pty_child(&mut *f.pane.child);
        }
    }
    while let Some(mut spare) = app.warm_pane.take() {
        kill_pty_child(&mut *spare.child);
    }
}

/// End a test pty child and wait for it, so the pty outlives the process using
/// it.
///
/// Killing without waiting is the same race from the other side: `kill` only
/// asks, and a pty dropped before the ask lands leaves the child to die in its
/// loader instead.
///
/// Takes the child by reference rather than by box so that both shapes in
/// the suite fit: a pane's child carries `Send + Sync`, a warm pane's does
/// not.
#[cfg(test)]
pub(crate) fn kill_pty_child(child: &mut dyn portable_pty::Child) {
    // Look before ending it. A child that is already gone died on its own, and
    // the code says how: 0xC0000142 means its pty was closed while it was
    // still loading, which is the failure the suite used to swallow whole.
    if let Ok(Some(status)) = child.try_wait() {
        let code = status.exit_code();
        assert!(
            code != 0xC000_0142,
            "a test shell died as 0xC0000142 before its test could end it,              which means its pty was closed while it was still loading"
        );
        return;
    }
    let _ = child.kill();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("a test pty child did not report exit within 5s of kill()");
}

/// The directory a new SESSION starts in for `new-session -c <dir>` (or the
/// client's own folder when there is no `-c`): `dir` itself when it is a
/// directory, otherwise the same home fallback `new-window`, `split-window`
/// and `respawn-pane` get from [`usable_start_dir`] (#1152). tmux does the
/// same for every command (spawn.c: chdir to the requested directory, else
/// home, else `/`), and accepts the missing directory at exit 0.
///
/// An existing directory is taken as it is, UNC paths included, which is what
/// the server did before; only a directory that does not exist changes.
pub fn session_start_dir(dir: &str) -> Option<std::path::PathBuf> {
    if !dir.is_empty() && std::path::Path::new(dir).is_dir() {
        return Some(std::path::PathBuf::from(dir));
    }
    usable_start_dir(dir)
}

/// Resolve a `-c` start-dir to one a freshly spawned pane shell can actually
/// enter, falling back to the user's home directory when it cannot.
///
/// `portable_pty`'s `cwd()` maps to the child's initial working directory, and
/// on Windows a directory the child cannot enter makes the spawn itself fail —
/// before the shell runs, so no amount of profile-level healing helps. The pane
/// dies on creation and psmux tears it straight back down. That is the
/// "prefix + | splits, opens, then immediately aborts" report.
///
/// Two cases produce an unusable start-dir in practice:
///   - the directory no longer exists (it was deleted, or renamed, since the
///     pane that is being split last `cd`'d into it), and
///   - a UNC path. `\\wsl.localhost\...` after a `cd` into WSL is the common
///     one. These are rejected even when currently reachable: whether they work
///     depends on the WSL VM being up and the share being mounted, so a split
///     that succeeds now and dies in ten minutes is worse than one that
///     predictably lands in the home directory.
///
/// Returning `None` means "do not set a cwd at all" and lets the child inherit
/// the server's — the last resort for the case where even home is unusable.
pub fn usable_start_dir(dir: &str) -> Option<std::path::PathBuf> {
    // UNC rejection is a Windows concept (the `\\wsl.localhost\...` case). On
    // Unix a leading `//` is a legitimate absolute path, so treating it as UNC
    // would wrongly send existing directories to the home fallback.
    #[cfg(windows)]
    fn is_unc(p: &str) -> bool {
        p.starts_with("\\\\") || p.starts_with("//")
    }
    #[cfg(not(windows))]
    fn is_unc(_p: &str) -> bool {
        false
    }

    if !dir.is_empty() && !is_unc(dir) && std::path::Path::new(dir).is_dir() {
        return Some(std::path::PathBuf::from(dir));
    }

    let home = crate::paths::home_dir();
    if !home.is_empty() && std::path::Path::new(&home).is_dir() {
        return Some(std::path::PathBuf::from(home));
    }

    None
}

/// Render a directory the way `#{pane_current_path}` renders one read out of a
/// live process, so a directory psmux was HANDED (`split-window -c <dir>`) and
/// one psmux READ back out of the pane's process compare and print alike.
///
/// Windows accepts `/` and `\` interchangeably and tolerates a trailing
/// separator; the PEB reading never has one except on a drive root (`C:\`),
/// which must keep it or the value stops being a usable path. Case is left
/// exactly as given: `C:\Users` is what the user typed and what the reading
/// comes back as, and lowercasing it to compare would mean printing something
/// nobody asked for.
pub fn normalize_dir_for_display(dir: &str) -> String {
    let mut s = if cfg!(windows) { dir.replace('/', "\\") } else { dir.to_string() };
    if cfg!(windows) {
        // `C:\` (and `\\server\share\`) keep their trailing separator; anything
        // else loses it.  A bare `\` or `/` is a path in its own right.
        while s.len() > 1 && s.ends_with('\\') && !s.ends_with(":\\") {
            s.pop();
        }
    } else {
        while s.len() > 1 && s.ends_with('/') {
            s.pop();
        }
    }
    s
}

/// True when two directory strings name the same directory as far as this
/// platform is concerned: separator- and trailing-separator-insensitive
/// everywhere, and case-insensitive on Windows, where `C:\USERS` and
/// `C:\Users` are one directory.
pub fn same_dir(a: &str, b: &str) -> bool {
    let (a, b) = (normalize_dir_for_display(a), normalize_dir_for_display(b));
    if cfg!(windows) {
        a.eq_ignore_ascii_case(&b)
    } else {
        a == b
    }
}

/// Expand `~` to the user's home directory in a shell command string,
/// then rewrite `~/.psmux/plugins/` to `~/.config/psmux/plugins/` when
/// the classic path does not exist but the XDG path does (issue psmux-plugins#2).
pub fn expand_run_shell_path(cmd: &str) -> String {
    // Step 1: expand ~ to home directory
    let cmd = if cmd.contains('~') {
        let home = std::env::var("USERPROFILE")
            .or_else(|_| std::env::var("HOME"))
            .unwrap_or_default();
        cmd.replace("~/", &format!("{}/", home))
           .replace("~\\", &format!("{}\\", home))
    } else {
        cmd.to_string()
    };

    // Step 2: XDG fallback for plugin paths
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_default();
    let classic_fwd = format!("{}/.psmux/plugins/", home);
    let classic_win = format!("{}\\.psmux\\plugins\\", home);
    if cmd.contains(&classic_fwd) || cmd.contains(&classic_win) {
        let classic_dir = std::path::Path::new(&home).join(".psmux").join("plugins");
        let xdg_base = std::env::var("XDG_CONFIG_HOME")
            .unwrap_or_else(|_| format!("{}\\.config", home));
        let xdg_dir = std::path::Path::new(&xdg_base).join("psmux").join("plugins");
        if !classic_dir.is_dir() && xdg_dir.is_dir() {
            let xdg_fwd = format!("{}/psmux/plugins/", xdg_base.replace('\\', "/"));
            let xdg_win = format!("{}\\psmux\\plugins\\", xdg_base);
            cmd.replace(&classic_fwd, &xdg_fwd).replace(&classic_win, &xdg_win)
        } else {
            cmd
        }
    } else {
        cmd
    }
}

pub fn infer_title_from_prompt(screen: &vt100::Screen, rows: u16, cols: u16) -> Option<String> {
    // Scan from cursor row (most likely prompt location) then fall back to last non-empty row
    let cursor_row = screen.cursor_position().0;
    let mut candidate_row: Option<u16> = None;
    // Try cursor row first, then scan downward, then scan upward
    for &r in [cursor_row].iter().chain((cursor_row + 1..rows).collect::<Vec<_>>().iter()).chain((0..cursor_row).rev().collect::<Vec<_>>().iter()) {
        let mut s = String::new();
        for c in 0..cols { if let Some(cell) = screen.cell(r, c) { s.push_str(cell.contents()); } else { s.push(' '); } }
        let t = s.trim_end();
        if !t.is_empty() && (t.contains('>') || t.contains('$') || t.contains('#') || t.contains(':')) {
            candidate_row = Some(r);
            break;
        }
    }
    // Fall back: use the row the cursor is on even if no prompt marker
    let row = candidate_row.unwrap_or(cursor_row);
    let mut s = String::new();
    for c in 0..cols { if let Some(cell) = screen.cell(row, c) { s.push_str(cell.contents()); } else { s.push(' '); } }
    let trimmed = s.trim().to_string();
    if trimmed.is_empty() { return None; }
    // Only infer title from lines that look like prompts (contain a prompt marker)
    let has_prompt_marker = trimmed.contains('>') || trimmed.ends_with('$') || trimmed.ends_with('#');
    if !has_prompt_marker {
        // If no prompt marker, don't change the title — this is likely command output
        return None;
    }
    if let Some(pos) = trimmed.rfind('>') {
        let before = trimmed[..pos].trim().to_string();
        if before.contains("\\") || before.contains("/") {
            let parts: Vec<&str> = before.trim_matches(|ch: char| ch == '"').split(['\\','/']).collect();
            if let Some(base) = parts.last() { return Some(base.to_string()); }
        }
        return Some(before);
    }
    if let Some(pos) = trimmed.rfind('$') { return Some(trimmed[..pos].trim().to_string()); }
    if let Some(pos) = trimmed.rfind('#') { return Some(trimmed[..pos].trim().to_string()); }
    Some(trimmed)
}

// resolve_last_session_name and resolve_default_session_name are in session.rs

#[derive(Serialize, Deserialize)]
pub struct WinInfo {
    pub id: usize,
    pub name: String,
    pub active: bool,
    #[serde(default)] pub activity: bool,
    #[serde(default)] pub bell: bool,
    #[serde(default)] pub last: bool,
    #[serde(default)] pub tab_text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ps_status: Option<crate::program_status::Status>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ps_panes: Vec<crate::program_status::PaneInfo>,
    #[serde(default)] pub idx: usize,
    /// This window's OWN `window-status-*-style`, when it set one (#648).
    ///
    /// The five window status styles used to travel once per frame as server
    /// wide strings, so a per window override had nowhere to live. They travel
    /// per window now, and ONLY when the window overrode them: a default
    /// configuration still adds nothing to the frame, and the client keeps
    /// patching the server wide style when a field is absent.
    #[serde(default, skip_serializing_if = "Option::is_none")] pub ws_style: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub wsc_style: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub wsa_style: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub wsb_style: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub wsl_style: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct PaneInfo {
    pub id: usize,
    pub title: String,
    /// The pane's index (`#{pane_index}`), the name its choose-tree row shows.
    #[serde(default)] pub idx: usize,
    /// The pane's choose-tree row text, its format expanded for it
    /// (`list-tree -F`); empty from a plain `list-tree`.
    #[serde(default, skip_serializing_if = "String::is_empty")] pub text: String,
    /// The find-window of `list-tree -M` matches this pane.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")] pub matched: bool,
}

#[derive(Serialize, Deserialize)]
pub struct WinTree {
    pub id: usize,
    pub name: String,
    pub active: bool,
    pub panes: Vec<PaneInfo>,
    #[serde(default)] pub idx: usize,
    /// The window's choose-tree row text (`list-tree -F`); empty from a plain
    /// `list-tree`.
    #[serde(default, skip_serializing_if = "String::is_empty")] pub text: String,
}

/// What `list-tree -F fmt` answers: the session's own choose-tree row text
/// and its windows, each window and pane carrying its row text. tmux's
/// window_tree_build_session, _window and _pane expand the tree's format once
/// per row (`format_single(NULL, data->format, NULL, s, wl, wp)`), with the
/// session alone, the session and window, or all three.
#[derive(Serialize, Deserialize)]
pub struct TreeRows {
    pub session: String,
    pub windows: Vec<WinTree>,
}

/// tmux's WINDOW_TREE_DEFAULT_FORMAT (window-tree.c), the row text of
/// `choose-tree` without `-F`.
pub const WINDOW_TREE_DEFAULT_FORMAT: &str = concat!(
    "#{?pane_format,",
        "#{?pane_marked,#[reverse],}",
        "#{pane_current_command}#{?pane_active,*,}#{?pane_marked,M,}",
        "#{?#{&&:#{pane_title},#{!=:#{pane_title},#{host_short}}},: \"#{pane_title}\",}",
    ",",
        "#{?window_format,",
            "#{?window_marked_flag,#[reverse],}",
            "#{window_name}#{window_flags}",
            "#{?#{&&:#{==:#{window_panes},1},#{&&:#{pane_title},#{!=:#{pane_title},#{host_short}}}},: \"#{pane_title}\",}",
        ",",
            "#{session_windows} windows",
            "#{?session_grouped, ",
                "(group #{session_group}: ",
                "#{session_group_list}),",
            "}",
            "#{?session_attached, (attached),}",
        "}",
    "}"
);

/// Lightweight layout description for cross-session preview rendering
/// (issue #257). Mirrors the structural part of `LayoutJson` without any
/// pane content. Uses the same `type` discriminant so it deserializes
/// alongside the heavier dump-state layout.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "type")]
pub enum LayoutSimple {
    #[serde(rename = "split")]
    Split { kind: String, sizes: Vec<u16>, children: Vec<LayoutSimple> },
    #[serde(rename = "leaf")]
    Leaf { id: usize, #[serde(default)] active: bool },
}

pub fn list_windows_json(app: &AppState) -> io::Result<String> {
    let mut v: Vec<WinInfo> = Vec::new();
    for (i, w) in app.windows.iter().enumerate() { v.push(WinInfo { id: w.id, name: w.name.clone(), active: i == app.active_idx, activity: w.activity_flag, bell: w.bell_flag, last: app.last_window_pos() == Some(i), tab_text: String::new(), ps_status: crate::program_status::window_status(w), ps_panes: crate::program_status::window_records(w), idx: app.win_display_index(i), ws_style: None, wsc_style: None, wsa_style: None, wsb_style: None, wsl_style: None }); }
    let s = serde_json::to_string(&v).map_err(|e| io::Error::new(io::ErrorKind::Other, format!("json error: {e}")))?;
    Ok(s)
}

/// tmux-compatible list-windows output: one line per window
/// Format: `<index>: <name><flag> (<pane_count> panes) [<width>x<height>]`
pub fn list_windows_tmux(app: &AppState) -> String {
    use crate::tree::*;
    fn count_panes(node: &Node) -> usize {
        match node {
            Node::Leaf(_) => 1,
            Node::Split { children, .. } => children.iter().map(|c| count_panes(c)).sum(),
        }
    }
    let mut lines = Vec::new();
    for (i, w) in app.windows.iter().enumerate() {
        let flag = if i == app.active_idx { "*" } else if w.activity_flag { "#" } else { "-" };
        // The window's floats are panes of it, the way tmux counts them.
        let pane_count = count_panes(&w.root) + w.floating.len();
        let (width, height) = if let Some(p) = active_pane(&w.root, &w.active_path) {
            (p.last_cols, p.last_rows)
        } else { (120, 30) };
        lines.push(format!("{}: {}{} ({} panes) [{}x{}]", app.win_display_index(i), w.name, flag, pane_count, width, height));
    }
    lines.join("\n")
}

pub fn list_tree_json(app: &AppState) -> io::Result<String> {
    let v = list_tree(app, None);
    let s = serde_json::to_string(&v).map_err(|e| io::Error::new(io::ErrorKind::Other, format!("json error: {e}")))?;
    Ok(s)
}

/// `list-tree -F fmt`: the tree with every row's text expanded from `fmt`
/// (see [`TreeRows`]). Expanded without the strftime pass, as tmux's
/// format_single is. With `find`, every pane says whether it matches.
pub fn list_tree_rows_json(app: &AppState, fmt: &str, find: Option<&crate::find_window::FindWindow>) -> io::Result<String> {
    use crate::format::{with_format_type, FormatType};
    let mut windows = list_tree(app, Some(fmt));
    if let Some(find) = find {
        for (win, hits) in windows.iter_mut().zip(find.pane_matches(app)) {
            for (pane, hit) in win.panes.iter_mut().zip(hits) {
                pane.matched = hit;
            }
        }
    }
    let session = with_format_type(FormatType::Session, || {
        crate::format::expand_format_untimed(fmt, app)
    });
    serde_json::to_string(&TreeRows { session, windows })
        .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("json error: {e}")))
}

fn list_tree(app: &AppState, fmt: Option<&str>) -> Vec<WinTree> {
    use crate::format::{with_format_type, FormatType};
    fn collect_panes(node: &Node, out: &mut Vec<PaneInfo>) {
        match node {
            Node::Leaf(p) => { out.push(PaneInfo { id: p.id, title: p.title.clone(), idx: 0, text: String::new(), matched: false }); }
            Node::Split { children, .. } => { for c in children.iter() { collect_panes(c, out); } }
        }
    }
    let mut v: Vec<WinTree> = Vec::new();
    for (i, w) in app.windows.iter().enumerate() {
        let mut panes = Vec::new();
        collect_panes(&w.root, &mut panes);
        // The window's floats are panes of it, so `choose-tree` lists them.
        // tmux walks one pane list per window and a float is in it, which is
        // why its tree shows a float and this one did not.
        panes.extend(w.floating.iter().map(|fp| PaneInfo {
            id: fp.pane.id,
            title: if fp.title.is_empty() { fp.pane.title.clone() } else { fp.title.clone() },
            idx: 0,
            text: String::new(),
            matched: false,
        }));
        // Floats follow the tiled panes, as pane_index counts them (#767).
        let base = app.pane_base_index_of(i);
        for (pos, p) in panes.iter_mut().enumerate() {
            p.idx = base + pos;
            if let Some(fmt) = fmt {
                p.text = with_format_type(FormatType::Pane, || {
                    crate::format::with_untimed(|| crate::format::expand_format_for_pane(fmt, app, i, pos))
                });
            }
        }
        let text = match fmt {
            Some(fmt) => with_format_type(FormatType::Window, || {
                crate::format::with_untimed(|| crate::format::expand_format_for_window(fmt, app, i))
            }),
            None => String::new(),
        };
        v.push(WinTree { id: w.id, name: w.name.clone(), active: i == app.active_idx, panes, idx: app.win_display_index(i), text });
    }
    v
}

/// Build a simplified layout tree for a specific window (issue #257
/// preview rendering). Returns `None` if the window id is not found.
pub fn window_layout_simple(app: &AppState, win_id: usize) -> Option<LayoutSimple> {
    fn build(node: &Node, active_path: &[usize], cur_path: &mut Vec<usize>) -> LayoutSimple {
        match node {
            Node::Split { kind, sizes, children } => {
                let k = match *kind {
                    crate::types::LayoutKind::Horizontal => "Horizontal".to_string(),
                    crate::types::LayoutKind::Vertical => "Vertical".to_string(),
                };
                let mut ch = Vec::with_capacity(children.len());
                for (i, c) in children.iter().enumerate() {
                    cur_path.push(i);
                    ch.push(build(c, active_path, cur_path));
                    cur_path.pop();
                }
                LayoutSimple::Split { kind: k, sizes: sizes.clone(), children: ch }
            }
            Node::Leaf(p) => LayoutSimple::Leaf {
                id: p.id,
                active: cur_path.as_slice() == active_path,
            },
        }
    }
    let w = app.windows.iter().find(|w| w.id == win_id)?;
    let mut path = Vec::new();
    Some(build(&w.root, &w.active_path, &mut path))
}

pub fn window_layout_json(app: &AppState, win_id: usize) -> io::Result<String> {
    let layout = window_layout_simple(app, win_id)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "window not found"))?;
    serde_json::to_string(&layout)
        .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("json error: {e}")))
}

pub const BASE64_CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn base64_encode(data: &str) -> String {
    let bytes = data.as_bytes();
    let mut result = String::new();
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = chunk.get(1).copied().unwrap_or(0) as usize;
        let b2 = chunk.get(2).copied().unwrap_or(0) as usize;
        result.push(BASE64_CHARS[b0 >> 2] as char);
        result.push(BASE64_CHARS[((b0 & 0x03) << 4) | (b1 >> 4)] as char);
        if chunk.len() > 1 {
            result.push(BASE64_CHARS[((b1 & 0x0f) << 2) | (b2 >> 6)] as char);
        } else {
            result.push('=');
        }
        if chunk.len() > 2 {
            result.push(BASE64_CHARS[b2 & 0x3f] as char);
        } else {
            result.push('=');
        }
    }
    result
}

pub fn base64_decode(encoded: &str) -> Option<String> {
    let mut result = Vec::new();
    // tmux parity: b64_pton (compat/base64.c) skips ASCII whitespace anywhere
    // in the payload, so OSC 52 producers that wrap long base64 still decode.
    // Any other non-alphabet byte still rejects the whole payload below.
    let chars: Vec<u8> = encoded
        .bytes()
        .filter(|&b| b != b'=' && !b.is_ascii_whitespace())
        .collect();
    for chunk in chars.chunks(4) {
        if chunk.len() < 2 { break; }
        let b0 = BASE64_CHARS.iter().position(|&c| c == chunk[0])? as u8;
        let b1 = BASE64_CHARS.iter().position(|&c| c == chunk[1])? as u8;
        result.push((b0 << 2) | (b1 >> 4));
        if chunk.len() > 2 {
            let b2 = BASE64_CHARS.iter().position(|&c| c == chunk[2])? as u8;
            result.push((b1 << 4) | (b2 >> 2));
            if chunk.len() > 3 {
                let b3 = BASE64_CHARS.iter().position(|&c| c == chunk[3])? as u8;
                result.push((b2 << 6) | b3);
            }
        }
    }
    String::from_utf8(result).ok()
}

/// Return color name as a string. Uses static strings for Default and
/// the 256 indexed colors to avoid heap allocations on every cell.
/// Quote and escape an argument for safe transmission over the control protocol.
/// Wraps the value in double quotes and escapes any embedded double quotes or
/// backslashes. Also escapes the two line-terminator bytes (0x0A/0x0D): the wire
/// protocol is line-oriented and the server reads one command per `read_line`, so
/// a raw newline inside an argument would cut the line and the tail would be
/// executed as a separate command against the caller's session (issue #560, a
/// send-keys injection). Escaping them to `\n`/`\r` keeps the whole argument on a
/// single wire line. Backslash is escaped first so the escape bytes introduced
/// here are not doubled.
pub fn quote_arg(s: &str) -> String {
    let escaped = s
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r");
    format!("\"{}\"", escaped)
}

/// Split `claim-session` arguments into its positionals and its `-p` priority.
///
/// Lives here rather than inline in the connection handler so the wire contract
/// can be unit tested against the real parser instead of a copy that drifts
/// (#608). Returns `(positionals, priority)`, where positionals keep their
/// historical meaning: `[0]` session name, `[1]` optional client CWD.
///
/// Priority is a FLAG and not a third positional on purpose. The CWD is
/// optional, so a bare third positional would slide into index 1 whenever the
/// CWD was omitted and be silently mistaken for the directory. Consuming
/// `-p <value>` as a pair leaves both existing positionals exactly where they
/// were, and cannot collide with a real path, because the pre-existing filter
/// this replaces already assumed no positional starts with a dash.
pub fn parse_claim_args(args: &[&str]) -> (Vec<String>, Option<String>) {
    let parsed = parse_claim_args_full(args);
    (parsed.positionals, parsed.priority)
}

/// Everything a `claim-session` line carries.
#[derive(Debug, Default, PartialEq)]
pub struct ClaimArgs {
    /// `[0]` session name, `[1]` optional client CWD.
    pub positionals: Vec<String>,
    /// `-p`: the scheduling class the claiming client resolved (#608).
    pub priority: Option<String>,
    /// `-e`: file holding the claiming client's environment block (#659).
    pub env_file: Option<String>,
    /// `-n`: the `new-session -n NAME` window name (#674).
    ///
    /// The name belongs to the claim itself, not to a follow up request.
    /// tmux names the initial window and turns `automatic-rename` off for it
    /// before the session is ever visible (cmd-new-session.c), and psmux's
    /// cold spawn path does the same. Carrying it here is what makes the warm
    /// path match: a claim that answers OK has already applied the name, so
    /// nothing can be observed under the standby's pool name and no second
    /// request can fail and leave the name lost.
    pub window_name: Option<String>,
    /// `-E`: the same environment block as `-e`, inline as hex, so a current
    /// standby does not have to open a file the client has just written
    /// (`client_env::own_environment_hex`). `-e` is still sent for a standby
    /// that predates this flag; it parses `-E` as an unknown flag and its value
    /// as a third positional, which it ignores.
    pub env_inline: Option<String>,
    /// `-x` / `-y`: the `new-session -x W -y H` size of a held claim
    /// (#1149). The claimed session takes it as its default size, as a cold
    /// spawn does with `server --init-size`, so later windows are made at it.
    pub width: Option<u16>,
    pub height: Option<u16>,
    /// `-d`: the claim is a `new-session -d`, so no client will size the
    /// session; it takes `default-size` (cmd-new-session.c:255-266). A
    /// standby that predates the flag skips it as an unknown flag.
    pub detached: bool,
}

/// Split a `claim-session` line into its positionals and its flags.
///
/// Every flag takes a value, and the value of a flag is NEVER a positional:
/// the CWD is optional, so a stray value sliding into index 1 would be
/// silently mistaken for the working directory. [`parse_claim_args`] is the
/// two-field view of this, kept so the #608 wire tests read the same parser
/// rather than a copy that can drift.
pub fn parse_claim_args_full(args: &[&str]) -> ClaimArgs {
    let mut parsed = ClaimArgs::default();
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i];
        if a == "-p" {
            parsed.priority = args.get(i + 1).map(|s| (*s).to_string());
            i += 2;
            continue;
        }
        if a == "-e" {
            parsed.env_file = args.get(i + 1).map(|s| (*s).to_string());
            i += 2;
            continue;
        }
        if a == "-n" {
            parsed.window_name = args.get(i + 1).map(|s| (*s).to_string());
            i += 2;
            continue;
        }
        if a == "-E" {
            parsed.env_inline = args.get(i + 1).map(|s| (*s).to_string());
            i += 2;
            continue;
        }
        if a == "-d" {
            parsed.detached = true;
            i += 1;
            continue;
        }
        if a == "-x" || a == "-y" {
            let v = args.get(i + 1).and_then(|s| s.parse::<u16>().ok()).filter(|v| *v > 0);
            if a == "-x" { parsed.width = v; } else { parsed.height = v; }
            i += 2;
            continue;
        }
        if !a.starts_with('-') {
            parsed.positionals.push(a.to_string());
        }
        i += 1;
    }
    parsed
}

/// Quote an argument for the wire only when the server's quote-aware
/// re-tokenizer would otherwise corrupt it: empty (collapses into joining
/// whitespace), whitespace (re-split), or quote characters (stripped as
/// quoting syntax). Quoting always goes through `quote_arg` so backslashes
/// are escaped to match what `parse_command_line` decodes inside double
/// quotes — the old encoders escaped only `"`, so every `\\` collapsed to
/// `\` and a trailing `\` consumed the closing quote and swallowed the
/// following flags (issue #547). Values needing no quoting are passed
/// through untouched on purpose: outside quotes the parser treats
/// backslashes as literal, so an unquoted value is byte-exact.
pub fn quote_arg_if_needed(s: &str) -> String {
    if s.is_empty()
        || s.chars().any(char::is_whitespace)
        || s.contains('"')
        || s.contains('\'')
        // An argv element ending in `;` is data on the CLI route (only a
        // lone `;` separates there, cli::split_cli_command_list), but bare on
        // the wire the server's splitter now reads `word;` as the end of a
        // command, as tmux's command string lexer does (#734 follow up).
        // Quoted it stays one argument. A lone `;` is a separator either way
        // and a modified `;` key (`M-;`) is left raw for bind-key.
        || (s.len() > 1 && s.ends_with(';') && !s.ends_with("\\;")
            && !crate::config::is_modified_semicolon_key(s))
    {
        quote_arg(s)
    } else {
        s.to_string()
    }
}

pub fn quote_arg_for_handler(word: &str) -> String {
    let quoted = quote_arg_if_needed(word);
    if crate::config::split_chained_commands_pub(&quoted) == [quoted.as_str()] {
        quoted
    } else {
        quote_arg(word)
    }
}

/// An argv as one wire line whose arguments the server reads back unchanged:
/// each argument that needs it is quoted ([`quote_arg_if_needed`]), so one
/// holding `cmd1 \; cmd2` stays one argument instead of being cut at the
/// separator by the server's line splitter.
pub fn quoted_wire_line<S: AsRef<str>>(argv: &[S]) -> String {
    argv.iter().map(|a| quote_arg_if_needed(a.as_ref())).collect::<Vec<_>>().join(" ")
}

/// The wire line for a CLI `bind-key` argv (`argv[0]` is the command name).
///
/// tmux keeps every argument of the bound command as its own argument, so
/// `bind-key Y if-shell 'cond' 'set -g @k yes' 'set -g @k no'` binds an
/// if-shell with three arguments. Joining argv with spaces flattened it to
/// `if-shell cond set -g @k yes set -g @k no`, which no longer means anything.
/// So each argument that needs it is quoted, EXCEPT when the bound command is
/// one single argument: that one is a command string (tmux parses a lone
/// argument as a command list, `bind x "split-window -h"`), and goes raw.
pub fn bind_key_wire_line<S: AsRef<str>>(argv: &[S]) -> String {
    let argv: Vec<&str> = argv.iter().map(|s| s.as_ref()).collect();
    // Skip bind-key's own flags to find the key; what follows is the command.
    let mut i = 1;
    while i < argv.len() {
        match argv[i] {
            "-T" | "-N" => i += 2,
            a if a.starts_with('-') && a.len() > 1 && a != "--" => i += 1,
            "--" => { i += 1; break; }
            _ => break,
        }
    }
    let tail_start = i + 1; // argv[i] is the key
    let single_tail = argv.len() == tail_start + 1;
    let words: Vec<String> = argv.iter().enumerate().map(|(n, a)| {
        if n == 0 || (single_tail && n == tail_start) {
            a.to_string()
        } else {
            quote_arg_if_needed(a)
        }
    }).collect();
    if words.len() <= tail_start {
        return words.join(" ");
    }
    // A bound command LIST (`bind x 'a; b'`, `bind x a \; b`) has to reach
    // the server as one statement: bare on the wire, the server's line
    // splitter cut it at the `;`, bound the first command and RAN the rest
    // at once (tmux binds the whole list). A brace block keeps it together;
    // bind_command_list unwraps it again on the server.
    let head = words[..tail_start].join(" ");
    let tail = words[tail_start..].join(" ");
    let subs = crate::config::split_chained_commands_pub(&tail);
    let balanced = crate::config::block_depth_map(&tail.chars().collect::<Vec<_>>()).is_some();
    if subs.len() > 1 && balanced {
        format!("{} {{ {} }}", head, subs.join(" ; "))
    } else {
        format!("{} {}", head, tail)
    }
}

/// Parse the canonical tmux logging idiom `cat > <path>` / `cat >> <path>`
/// so `pipe-pane` can service it in-process as a direct file sink.
///
/// On Windows the piped command runs under PowerShell (`resolve_run_shell`),
/// where `cat` is the `Get-Content` alias: it never reads stdin, exits at
/// once, and the redirection leaves a 0-byte file — so the single most
/// common tmux sink, and the one this repo's own docs show, could not work
/// through the shell at all. Recognizing the idiom here lets the server
/// write the pane's raw ConPTY bytes to the file itself: byte-faithful (no
/// PowerShell line decoding/re-encoding) and with no child process to fail
/// silently.
///
/// Returns `(path, append)` — `append` is true for `>>`. The path may be
/// single- or double-quoted (one level stripped; inner quote characters
/// arrive intact through the #547/#563 wire round-trip). Anything that is
/// not exactly this shape — options on `cat`, an unquoted path containing
/// whitespace, trailing tokens after a quoted path, shell metacharacters,
/// anything a shell would expand (`$var`, backticks, `%var%`, leading `~`)
/// — returns `None` and falls through to the shell sink unchanged: the
/// file sink must only ever intercept a path the user meant literally.
pub fn parse_cat_file_sink(cmd: &str) -> Option<(String, bool)> {
    let trimmed = cmd.trim();
    // PowerShell aliases are case-insensitive, so `CAT`/`Cat` hit the same
    // Get-Content trap as `cat` — match the word the same way.
    // `get`, not `[..3]`: byte 3 of `caé ...` falls inside the é, and the
    // slice used to panic the server on a pipe-pane command (#712 audit).
    if !trimmed.get(..3).is_some_and(|w| w.eq_ignore_ascii_case("cat")) {
        return None;
    }
    let rest = &trimmed[3..];
    // `cat` must end at a word boundary: whitespace or the redirection itself.
    if !rest.is_empty() && !rest.starts_with('>') && !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let rest = rest.trim_start();
    let (append, rest) = if let Some(r) = rest.strip_prefix(">>") {
        (true, r)
    } else if let Some(r) = rest.strip_prefix('>') {
        (false, r)
    } else {
        return None;
    };
    let path_part = rest.trim();
    if path_part.is_empty() {
        return None;
    }
    let quoted = |q: char| {
        path_part.len() >= 2 && path_part.starts_with(q) && path_part.ends_with(q)
    };
    let path = if quoted('"') || quoted('\'') {
        let inner = &path_part[1..path_part.len() - 1];
        // A quote character inside means this was not one plainly quoted
        // path (e.g. `"a" "b"`, or nested quoting) — shell territory. `$`
        // and backticks are what PowerShell would expand inside double
        // quotes; `#` is what tmux would expand as a format (`#I`, `#{...}`).
        // Intercepting any of them would silently take the LITERAL text as
        // a filename, so they go to the shell too.
        if inner.is_empty() || inner.contains(['"', '\'', '$', '`', '#']) {
            return None;
        }
        inner.to_string()
    } else {
        // Unquoted: whitespace, further shell syntax, or anything a shell
        // would expand means the command is more than a plain literal file
        // redirect — leave it to the shell.
        if path_part.chars().any(char::is_whitespace)
            || path_part.contains(['>', '<', '|', '&', '"', '\'', ';', '$', '`', '%', '(', ')', '^', '#'])
            || path_part.starts_with('~')
        {
            return None;
        }
        path_part.to_string()
    };
    Some((path, append))
}

/// Path-shape gate for the direct file sink. The open runs on the server's
/// single event loop, so every path class whose CreateFile can stall or hit
/// a device instead of a file must be refused BEFORE opening:
///
/// - UNC (`\\server\share`, `//server/share`, `\\?\UNC\...`): CreateFile
///   against an unreachable host blocks for tens of seconds and would
///   freeze every pane. `\\?\C:\...` (extended-length local) is allowed.
/// - DOS reserved device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1`-`COM9`,
///   `LPT1`-`LPT9`, with or without an extension, in any directory):
///   CreateFile opens the DEVICE — `cat > CON` would tee raw VT bytes into
///   the server's own console while looking like a successful log.
///
/// Returns `Some(reason)` when the path must be refused. Remote-drive
/// detection needs a live Win32 call and lives with the caller.
pub fn refuse_file_sink_path(path: &str) -> Option<String> {
    if path.starts_with("\\\\.\\") {
        return Some("device namespace not supported for the direct file sink".to_string());
    }
    let is_unc_verbatim = path.to_ascii_lowercase().starts_with("\\\\?\\unc\\");
    let is_verbatim_local = path.starts_with("\\\\?\\") && !is_unc_verbatim;
    if !is_verbatim_local
        && (path.starts_with("\\\\") || path.starts_with("//"))
    {
        return Some("UNC path not supported for the direct file sink".to_string());
    }
    let basename = path
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(path);
    let stem = basename.split('.').next().unwrap_or(basename);
    // `NUL:` / `COM1:` etc. are still the device — strip the DOS-style
    // trailing colon before matching.
    let stem_upper = stem.trim().trim_end_matches(':').to_ascii_uppercase();
    let reserved = matches!(stem_upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem_upper.len() == 4
            && (stem_upper.starts_with("COM") || stem_upper.starts_with("LPT"))
            && stem_upper.as_bytes()[3].is_ascii_digit()
            && stem_upper.as_bytes()[3] != b'0');
    if reserved {
        return Some(format!(
            "reserved device name '{}' not supported for the direct file sink",
            stem_upper
        ));
    }
    None
}

/// Parse `VARIABLE=value` for tmux `new-session -e` / internal `server -e`
/// (split on the first `=` so values may contain `=`).
pub fn parse_env_assignment(s: &str) -> Result<(String, String), &'static str> {
    let s = s.trim();
    let eq = s.find('=').ok_or("expected VARIABLE=value")?;
    if eq == 0 {
        return Err("invalid environment variable name");
    }
    let name = &s[..eq];
    let value = &s[eq + 1..];
    if !is_valid_env_var_name(name) {
        return Err("invalid environment variable name");
    }
    Ok((name.to_string(), value.to_string()))
}

/// Parse the token after `-e` on `new-session` or internal `server -e`.
/// Shared by CLI short flags, control protocol `new-session`, and [`collect_server_session_env_args`].
pub fn parse_new_session_e_value_token(next_arg: Option<&str>) -> Result<(String, String), String> {
    let Some(s) = next_arg else {
        return Err("-e requires a value".to_string());
    };
    parse_env_assignment(s).map_err(|e| format!("invalid -e: {}", e))
}

fn is_valid_env_var_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    for c in chars {
        if !(c.is_ascii_alphanumeric() || c == '_') {
            return false;
        }
    }
    true
}

/// Merge CLI `new-session -e` pairs into session environment.
pub fn merge_session_env_into_app(app: &mut crate::types::AppState, session_env: &[(String, String)]) {
    for (k, v) in session_env {
        app.environment.insert(k.clone(), v.clone());
    }
}

/// Collect `-e` flags from internal `server` argv (only before `--`).
pub fn collect_server_session_env_args(args: &[String]) -> Result<Vec<(String, String)>, String> {
    let limit = args.iter().position(|a| a == "--").unwrap_or(args.len());
    let mut out = Vec::new();
    let mut i = 0;
    while i < limit {
        if args[i] == "-e" {
            let pair = parse_new_session_e_value_token(args.get(i + 1).map(|s| s.as_str()))?;
            out.push(pair);
            i += 2;
        } else {
            i += 1;
        }
    }
    Ok(out)
}

/// Encode bytes as lowercase hex with no separators.
///
/// Used to carry a payload that must survive the control wire BYTE-EXACT.
/// Every command line the server receives is tokenized before a handler sees
/// it (`;` splits it into sub-commands, quote grouping is stripped, runs of
/// whitespace collapse), so any operand that is data rather than a word has to
/// be reduced to `[0-9a-f]` first.  `send -H` already does this for keystrokes;
/// buffer contents use the same shape.
pub fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{:02x}", b));
    }
    out
}

/// The longest prefix of `s` that is at most `max_bytes` bytes long and ends
/// on a char boundary.
///
/// `&s[..max_bytes]` panics when byte `max_bytes` falls inside a multi byte
/// character (#712: the -CC relay thread died on a box drawing line), so every
/// byte budgeted cut of text that can hold non ASCII goes through here.
pub fn str_prefix_within(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// The window of `s` a prompt `cols` wide shows with the cursor visible, and
/// the column that cursor falls in.
///
/// A prompt keeps its cursor as a byte offset, so the column it belongs in is
/// the display WIDTH of the text before it and not the offset itself: eight
/// box drawing characters are 24 bytes and 8 columns, and drawing the cursor
/// at column 24 put it 16 past the text (#741).
///
/// The window follows tmux. When the cursor would fall past the right edge,
/// the text scrolls so the cursor stays inside instead of being drawn outside
/// the prompt (`status.c:937` to `:944`, tag 3.7c, where `pcursor` is
/// `utf8_strwidth(prompt_buffer, prompt_index)` and the drawing starts
/// `offset` columns in). A character straddling the left edge of the window is
/// dropped whole, as tmux's per character redraw drops it.
///
/// Returns `(text to draw, column of the cursor within it)`.
pub fn prompt_window(s: &str, cursor: usize, cols: usize) -> (&str, usize) {
    // A prompt with no room at all. Reachable: the caller hands over the box
    // width less the two columns of its ": " prefix.
    if cols == 0 {
        return ("", 0);
    }
    let before = str_prefix_within(s, cursor);
    // Measured the way the pane's grid measures, which `grid_cells` explains.
    // The prompt used to add up `UnicodeWidthChar` per character, which
    // disagreed with the grid of the same psmux: a heart with a variation
    // selector is one cell of two columns in a pane (#533) while the prompt
    // counted one column, so the cursor sat on top of the next character.
    let pcursor = grid_width(before);
    // One column is kept for the cursor itself, so a cursor at the end of a
    // full line still has somewhere to sit.
    let offset = if pcursor >= cols { pcursor - cols + 1 } else { 0 };
    let start = cell_start_at_least(s, offset);
    let col = grid_width(&s[..start]);
    let shown = str_prefix_within_cols(&s[start..], cols);
    // `col` is where the shown text really starts. It is `offset` unless a
    // wide character straddled the edge and was dropped, which starts the
    // text one column later; the cursor is measured from the same origin as
    // the text drawn at column 0, so it stays right after what precedes it
    // instead of one blank cell further (#741 follow up). tmux's
    // `pcursor - offset` is one column off its own redraw in that case.
    (shown, pcursor.saturating_sub(col))
}

/// The longest prefix of `s` whose display width is at most `max_cols`
/// columns (wide CJK and emoji count 2). For titles cut to a box width,
/// where a byte budget would both split characters and miscount columns.
pub fn str_prefix_within_cols(s: &str, max_cols: usize) -> &str {
    let mut used = 0usize;
    for (i, w) in grid_cells(s) {
        if used + w > max_cols {
            return &s[..i];
        }
        used += w;
    }
    s
}

/// Where each cell of `s` starts, and how many columns it takes, counted the
/// way the pane's grid counts.
///
/// The prompt is drawn into the same terminal as the pane, so it has to count
/// the same way the pane does, or the two disagree inside one psmux. The
/// grid folds an emoji cluster into one cell the way tmux's
/// `screen_write_combine` does: a variation selector sequence (#533, #750), a
/// ZWJ sequence, a skin tone pair and a regional indicator pair are each one
/// cell of two columns (#749). `vt100::str_cells` walks the very rule the
/// grid writes with (`vt100::width::join`), so there is one opinion and not
/// two to keep in step.
fn grid_cells(s: &str) -> Vec<(usize, usize)> {
    vt100::str_cells(s)
}

/// Columns `s` takes in the grid's reckoning.
pub fn grid_width(s: &str) -> usize {
    grid_cells(s).iter().map(|(_, w)| w).sum()
}

/// Byte offset of the first cell of `s` at or past `cols` columns in, or the
/// end of the string when it is narrower than that.
///
/// This is where a scrolled prompt starts drawing. A cell straddling that
/// edge goes with the part scrolled off, which is what tmux's per character
/// redraw does with it.
fn cell_start_at_least(s: &str, cols: usize) -> usize {
    if cols == 0 {
        return 0;
    }
    let mut at = 0usize;
    for (i, w) in grid_cells(s) {
        if at >= cols {
            return i;
        }
        at += w;
    }
    s.len()
}

/// Remove the whole character that ends at byte offset `cursor` (Backspace
/// in a line editor whose cursor is a byte offset). `cursor` inside a
/// character is first floored to a boundary. Returns false at offset 0.
pub fn str_remove_char_before(s: &mut String, cursor: usize) -> bool {
    let cur = str_prefix_within(s, cursor).len();
    match s[..cur].chars().next_back() {
        Some(ch) => {
            s.remove(cur - ch.len_utf8());
            true
        }
        None => false,
    }
}

/// Decode the output of [`hex_encode`].  `None` for an odd length or any
/// non-hex character — a malformed payload is reported to the sender, never
/// silently turned into partial data.
pub fn hex_decode(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(s.len() / 2);
    let mut i = 0;
    while i < bytes.len() {
        let hi = (bytes[i] as char).to_digit(16)?;
        let lo = (bytes[i + 1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
        i += 2;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::parse_command_line;

    /// The whole point of the hex wire: a buffer that the tokenizer would
    /// otherwise destroy survives encode → tokenize → decode byte for byte.
    #[test]
    fn test_hex_buffer_wire_survives_tokenizer() {
        let content = "printf '%s' 'QUOTED ARG'\tTAB\nline \"two\"; not-a-command\n\x1b[0m";
        let line = format!("set-buffer -b pb -H {}", hex_encode(content.as_bytes()));
        // What the server actually receives: the tokenized command line.
        let toks = parse_command_line(&line);
        assert_eq!(toks.len(), 5, "hex payload must stay a single token");
        let decoded = hex_decode(&toks[4]).expect("valid hex");
        assert_eq!(String::from_utf8(decoded).unwrap(), content);
    }

    #[test]
    fn test_hex_encode_is_lowercase_pairs() {
        assert_eq!(hex_encode(b"\x00\x0f\xff A"), "000fff2041");
    }

    #[test]
    fn test_hex_decode_rejects_malformed() {
        assert_eq!(hex_decode("abc"), None, "odd length");
        assert_eq!(hex_decode("zz"), None, "non-hex digit");
        assert_eq!(hex_decode(""), Some(Vec::new()));
    }

    #[test]
    fn test_quote_arg_simple() {
        assert_eq!(quote_arg("hello"), "\"hello\"");
    }

    #[test]
    fn test_quote_arg_with_spaces() {
        assert_eq!(quote_arg("cc 123"), "\"cc 123\"");
    }

    #[test]
    fn test_quote_arg_with_embedded_quotes() {
        assert_eq!(quote_arg("say \"hi\""), "\"say \\\"hi\\\"\"");
    }

    #[test]
    fn test_quote_arg_with_backslash() {
        assert_eq!(quote_arg("C:\\Users\\foo"), "\"C:\\\\Users\\\\foo\"");
    }

    #[test]
    fn test_quote_arg_empty() {
        assert_eq!(quote_arg(""), "\"\"");
    }

    #[test]
    fn test_rename_session_roundtrip_with_spaces() {
        let name = "cc 123";
        let cmd = format!("rename-session {}", quote_arg(name));
        let args = parse_command_line(&cmd);
        assert_eq!(args, vec!["rename-session", "cc 123"]);
    }

    #[test]
    fn test_rename_window_roundtrip_with_spaces() {
        let name = "my window";
        let cmd = format!("rename-window {}", quote_arg(name));
        let args = parse_command_line(&cmd);
        assert_eq!(args, vec!["rename-window", "my window"]);
    }

    #[test]
    fn test_set_pane_title_roundtrip_with_spaces() {
        let title = "pane title here";
        let cmd = format!("set-pane-title {}", quote_arg(title));
        let args = parse_command_line(&cmd);
        assert_eq!(args, vec!["set-pane-title", "pane title here"]);
    }

    #[test]
    fn test_source_file_roundtrip_windows_path_with_spaces() {
        let path = "C:\\Program Files\\psmux\\config.conf";
        let cmd = format!("source-file {}", quote_arg(path));
        let args = parse_command_line(&cmd);
        assert_eq!(args, vec!["source-file", "C:\\Program Files\\psmux\\config.conf"]);
    }

    #[test]
    fn test_claim_session_roundtrip_with_spaces() {
        let name = "my session";
        let cwd = "C:\\Users\\My Name\\Documents";
        let cmd = format!("claim-session {} {}", quote_arg(name), quote_arg(cwd));
        let args = parse_command_line(&cmd);
        assert_eq!(args, vec!["claim-session", "my session", "C:\\Users\\My Name\\Documents"]);
    }

    #[test]
    fn test_roundtrip_name_with_embedded_quotes() {
        let name = "say \"hello\" world";
        let cmd = format!("rename-session {}", quote_arg(name));
        let args = parse_command_line(&cmd);
        assert_eq!(args, vec!["rename-session", "say \"hello\" world"]);
    }

    #[test]
    fn test_roundtrip_no_spaces_still_works() {
        let name = "simple";
        let cmd = format!("rename-session {}", quote_arg(name));
        let args = parse_command_line(&cmd);
        assert_eq!(args, vec!["rename-session", "simple"]);
    }

    #[test]
    fn test_claim_session_roundtrip_root_dir() {
        // Root paths like C:\ end in a backslash which must survive
        // the quote_arg -> parse_command_line roundtrip.
        let name = "mysession";
        let cwd = "C:\\";
        let cmd = format!("claim-session {} {}", quote_arg(name), quote_arg(cwd));
        let args = parse_command_line(&cmd);
        assert_eq!(args, vec!["claim-session", "mysession", "C:\\"]);
    }

    #[test]
    fn test_claim_session_roundtrip_trailing_backslash_dir() {
        // Paths ending in backslash (e.g. D:\Projects\) must roundtrip.
        let cwd = "D:\\Projects\\";
        let cmd = format!("claim-session sess {}", quote_arg(cwd));
        let args = parse_command_line(&cmd);
        assert_eq!(args, vec!["claim-session", "sess", "D:\\Projects\\"]);
    }

    #[test]
    fn test_claim_session_roundtrip_path_with_spaces() {
        let cwd = "C:\\Program Files\\My App\\Data";
        let cmd = format!("claim-session s1 {}", quote_arg(cwd));
        let args = parse_command_line(&cmd);
        assert_eq!(args, vec!["claim-session", "s1", "C:\\Program Files\\My App\\Data"]);
    }

    #[test]
    fn test_claim_session_roundtrip_deep_nested_path() {
        let cwd = "C:\\Users\\test\\Documents\\workspace\\project\\src\\components";
        let cmd = format!("claim-session s1 {}", quote_arg(cwd));
        let args = parse_command_line(&cmd);
        assert_eq!(args, vec!["claim-session", "s1", cwd]);
    }

    #[test]
    fn test_claim_session_roundtrip_unc_path() {
        let cwd = "\\\\server\\share\\folder";
        let cmd = format!("claim-session s1 {}", quote_arg(cwd));
        let args = parse_command_line(&cmd);
        assert_eq!(args, vec!["claim-session", "s1", "\\\\server\\share\\folder"]);
    }

    #[test]
    fn test_claim_session_roundtrip_path_with_parens() {
        let cwd = "C:\\Program Files (x86)\\App";
        let cmd = format!("claim-session s1 {}", quote_arg(cwd));
        let args = parse_command_line(&cmd);
        assert_eq!(args, vec!["claim-session", "s1", "C:\\Program Files (x86)\\App"]);
    }

    #[test]
    fn test_claim_session_roundtrip_path_with_ampersand() {
        let cwd = "C:\\R&D\\project";
        let cmd = format!("claim-session s1 {}", quote_arg(cwd));
        let args = parse_command_line(&cmd);
        assert_eq!(args, vec!["claim-session", "s1", "C:\\R&D\\project"]);
    }

    /// Verify that send-keys with Claude Code agent spawn commands preserves
    /// Windows paths and POSIX-escaped characters (psmux#172, #173, #180).
    /// The CLI wraps the key in double-quotes without escaping backslashes,
    /// and parse_command_line keeps lone backslashes literal (Windows paths).
    #[test]
    fn test_send_keys_claude_code_agent_command_preserves_backslashes() {
        // Simulate the control-protocol line built by the CLI send-keys handler:
        // send-keys "cd 'C:\path with spaces' && env CLAUDECODE=1 'C:\...\claude.exe' --agent-id ..." Enter
        let agent_cmd = "cd 'C:\\cctest\\a long dir name' && env CLAUDECODE=1 'C:\\Users\\foo\\.local\\bin\\claude.exe' --agent-id researcher\\@my-team";
        let line = format!("send-keys \"{}\" Enter", agent_cmd);
        let args = parse_command_line(&line);
        assert_eq!(args[0], "send-keys");
        assert_eq!(args[1], agent_cmd);
        assert_eq!(args[2], "Enter");
    }

    #[test]
    fn test_send_keys_single_quoted_windows_path() {
        // Single-quoted paths from shell-quote: 'C:\Users\foo'
        let line = "send-keys \"cd 'C:\\Users\\foo\\project'\" Enter";
        let args = parse_command_line(line);
        assert_eq!(args[1], "cd 'C:\\Users\\foo\\project'");
    }

    #[test]
    fn parse_env_assignment_basic() {
        assert_eq!(
            parse_env_assignment("FOO=bar").unwrap(),
            ("FOO".to_string(), "bar".to_string())
        );
    }

    #[test]
    fn parse_env_assignment_empty_value() {
        assert_eq!(
            parse_env_assignment("VAR=").unwrap(),
            ("VAR".to_string(), "".to_string())
        );
    }

    #[test]
    fn parse_env_assignment_value_with_equals() {
        assert_eq!(
            parse_env_assignment("FOO=a=b=c").unwrap(),
            ("FOO".to_string(), "a=b=c".to_string())
        );
    }

    #[test]
    fn parse_env_assignment_rejects_no_equals() {
        assert!(parse_env_assignment("FOO").is_err());
    }

    #[test]
    fn parse_env_assignment_rejects_bad_name() {
        assert!(parse_env_assignment("123=x").is_err());
        assert!(parse_env_assignment("bad-name=x").is_err());
    }

    #[test]
    fn parse_new_session_e_value_token_missing() {
        assert_eq!(
            parse_new_session_e_value_token(None).unwrap_err(),
            "-e requires a value"
        );
    }

    #[test]
    fn parse_new_session_e_value_token_ok() {
        let p = parse_new_session_e_value_token(Some("Z=1")).unwrap();
        assert_eq!(p, ("Z".to_string(), "1".to_string()));
    }

    #[test]
    fn collect_server_session_env_skips_after_dd() {
        let args: Vec<String> = vec![
            "psmux".into(), "server".into(), "-s".into(), "s1".into(),
            "-e".into(), "A=1".into(),
            "--".into(), "cmd".into(), "-e".into(), "IGNORE=me".into(),
        ];
        let v = collect_server_session_env_args(&args).unwrap();
        assert_eq!(v, vec![("A".to_string(), "1".to_string())]);
    }

    #[test]
    fn collect_server_session_env_duplicate_key_last_wins() {
        let args: Vec<String> = vec![
            "psmux".into(), "server".into(), "-s".into(), "s1".into(),
            "-e".into(), "FOO=first".into(),
            "-e".into(), "FOO=last".into(),
        ];
        let v = collect_server_session_env_args(&args).unwrap();
        assert_eq!(v.len(), 2);
        let mut app = crate::types::AppState::new("t".to_string());
        merge_session_env_into_app(&mut app, &v);
        assert_eq!(app.environment.get("FOO").map(|s| s.as_str()), Some("last"));
    }
}

pub fn color_to_name(c: vt100::Color) -> std::borrow::Cow<'static, str> {
    use std::borrow::Cow;
    match c {
        vt100::Color::Default => Cow::Borrowed("default"),
        vt100::Color::Idx(i) => {
            // Static lookup table for all 256 indexed colors
            static IDX_STRINGS: std::sync::LazyLock<[String; 256]> = std::sync::LazyLock::new(|| {
                std::array::from_fn(|i| format!("idx:{}", i))
            });
            Cow::Borrowed(&IDX_STRINGS[i as usize])
        }
        vt100::Color::Rgb(r,g,b) => Cow::Owned(format!("rgb:{},{},{}", r,g,b)),
    }
}

/// Environment marker put on a popup/float child so it is not mistaken for a
/// pane child by the nested-session guard.  See [`inside_psmux_pane`].
pub const POPUP_CHILD_ENV: &str = "PSMUX_POPUP";

/// True when this process runs inside a psmux **pane**, i.e. when a client that
/// grabs this terminal would genuinely nest a session inside another one.
///
/// tmux's `server_client_check_nested()` needs BOTH conditions to hold: `$TMUX`
/// is set AND the client's tty is the tty of one of the server's window panes.
/// A `display-popup` runs on a pty created by `job_run()`, which is never
/// registered in `all_window_panes`, so the tty half of the test fails and tmux
/// lets `tmux attach -t other` through inside a popup.  That is precisely what
/// makes the popup scratch-session idiom work upstream.
///
/// psmux has no ttys to compare, so the popup child carries
/// [`POPUP_CHILD_ENV`] instead (set in `popup::create_popup_pane`, cleared for
/// every real pane child in `pane::set_tmux_env`), and a popup child is treated
/// as not-in-a-pane exactly like tmux treats it (#537).
pub fn inside_psmux_pane() -> bool {
    if in_popup_child() {
        return false;
    }
    std::env::var("PSMUX_ACTIVE").ok().as_deref() == Some("1")
        || std::env::var("PSMUX_SESSION")
            .ok()
            .filter(|v| !v.is_empty())
            .is_some()
}

/// True when this process was spawned as a popup/float child.
pub fn in_popup_child() -> bool {
    std::env::var(POPUP_CHILD_ENV).ok().as_deref() == Some("1")
}

/// True when the terminal this process talks to is drawn by psmux itself: a
/// pane child or a popup/float child.
///
/// Use this, not [`inside_psmux_pane`], for anything that treats the terminal
/// as a terminal (querying it and waiting for a reply). The two differ on
/// purpose in both directions:
///
///   * a popup counts here but not there, because a popup is not a nested
///     session yet its terminal is still psmux (#537), and
///   * `PSMUX_ACTIVE` counts there but NOT here. That variable only says "this
///     process is a psmux client", which every top-level client sets on itself
///     before it queries its real terminal. Treating it as evidence that psmux
///     draws the terminal would suppress the host-color query for EVERY client
///     and quietly undo #473. Only what the server plants on the children it
///     spawns is evidence about who draws the terminal.
pub fn psmux_drawn_terminal() -> bool {
    in_popup_child()
        || std::env::var("PSMUX_SESSION")
            .ok()
            .filter(|v| !v.is_empty())
            .is_some()
}

/// tmux's `vis(3)` encoder, the `VIS_OCTAL|VIS_CSTYLE` subset tmux actually
/// uses (compat/vis.c:57-120, driven from utf8.c utf8_strvis).
///
/// Valid UTF-8 passes through untouched, printable ASCII passes through, and
/// anything else becomes a C escape (`\r`, `\a`, `\b`, `\f`, `\v`, `\0`, plus
/// `\t` and `\n` when those are being escaped) or a three digit octal escape
/// (`\033` for ESC, `\177` for DEL).
///
/// `escape_tab` / `escape_nl` are tmux's `VIS_TAB` / `VIS_NL`: unset, a tab or
/// newline counts as visible and is copied through.
///
/// One deliberate deviation from tmux: a backslash is never doubled. tmux
/// doubles it unless `VIS_NOSLASH` is set, which on Windows would rewrite
/// every path shaped window name (`C:\src` becomes `C:\\src`, measured against
/// tmux 3.4). Control characters, which is what #647 is about, are encoded
/// identically.
fn vis_encode(src: &str, escape_tab: bool, escape_nl: bool) -> String {
    let mut out = String::with_capacity(src.len());
    let mut chars = src.chars().peekable();
    while let Some(c) = chars.next() {
        if !c.is_ascii() {
            // utf8.c:690-709: a complete, valid UTF-8 character is copied
            // verbatim and never visually encoded. A Rust `&str` is UTF-8 by
            // construction, so every non-ASCII char takes this branch.
            out.push(c);
            continue;
        }
        let b = c as u8;
        let visible = b.is_ascii_graphic()
            || b == b' '
            || (b == b'\t' && !escape_tab)
            || (b == b'\n' && !escape_nl);
        if visible {
            out.push(c);
            continue;
        }
        match b {
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            0x08 => out.push_str("\\b"),
            0x07 => out.push_str("\\a"),
            0x0b => out.push_str("\\v"),
            b'\t' => out.push_str("\\t"),
            0x0c => out.push_str("\\f"),
            0x00 => {
                out.push_str("\\0");
                // compat/vis.c:104-107: a following octal digit would be read
                // as part of the escape, so pad it out to three digits.
                if matches!(chars.peek(), Some(n) if ('0'..='7').contains(n)) {
                    out.push_str("00");
                }
            }
            _ => out.push_str(&format!("\\{b:03o}")),
        }
    }
    out
}

/// The log `display-message -v` prints before its result. tmux's
/// FORMAT_VERBOSE logs every step of the parse (format.c format_log); psmux
/// logs the first and last of those lines, which are the template and the
/// result exactly as tmux words them:
///
///   # expanding format: #{session_name}
///   # result is: s
pub fn display_verbose_trace(template: &str, result: &str) -> String {
    format!("# expanding format: {}\n# result is: {}\n", template, result)
}

/// Encode a string the way tmux 3.4 and 3.5 encoded the stdout of
/// `display-message -p`. Since #1151 psmux prints `display-message -p`
/// verbatim, as tmux 3.6 and later do (5fd45b38 "Do not strvis output to
/// terminal from commands."); this encoder is still used to show a bad name
/// inside an error message.
///
/// `display-message` prints through `server_client_print(tc, 0, evb)`
/// (cmd-display-message.c:152), and the `parse == 0` arm always runs
/// `utf8_stravisx(&msg, data, size, VIS_OCTAL|VIS_CSTYLE|VIS_NOSLASH)`
/// (server-client.c:3089-3091). `VIS_TAB` and `VIS_NL` are absent, so a tab or
/// a newline in a format result still reaches stdout literally and a multi
/// line `#{...}` value still prints as multiple lines; ESC, CR, BEL and every
/// other control byte become printable escapes. Measured against tmux 3.4:
///
///   display-message -p "A<TAB>B"  => 41 09 42     (tab kept)
///   display-message -p "A<CR>B"   => 41 5C 72 42  (`A\rB`)
///   display-message -p "A<ESC>B"  => 41 5C 30 33 33 42  (`A\033B`)
///   display-message -p "A<DEL>B"  => `A\177B`
///   display-message -p "A<U+2713>B" => 41 E2 9C 93 42  (UTF-8 kept)
pub fn visual_escape_message(src: &str) -> String {
    vis_encode(src, false, false)
}

/// Sanitize a name the way tmux sanitizes window, session and buffer names.
///
/// tmux runs every externally supplied name through `clean_name`
/// (tmux.c:303-317), which visually encodes it with
/// `VIS_OCTAL|VIS_CSTYLE|VIS_TAB|VIS_NL`. A name therefore can never contain a
/// raw control byte, so `#{window_name}` is always safe to drop into a tab or
/// newline separated record, which is what #647 (WIN-03) asks for. Measured
/// against tmux 3.4:
///
///   rename-window "w<TAB>x"  then #{window_name} => `w\tx`
///   rename-window "w<ESC>y"  then #{window_name} => `w\033y`
pub fn clean_name(src: &str) -> String {
    vis_encode(src, true, true)
}

#[cfg(test)]
#[path = "../tests-rs/test_issue647_format_sanitize.rs"]
mod tests_issue647_format_sanitize;

#[cfg(test)]
#[path = "../tests-rs/test_run_shell_format_and_start_dir.rs"]
mod tests_run_shell_format_and_start_dir;

#[cfg(test)]
#[path = "../tests-rs/test_issue537_popup_attach.rs"]
mod tests_issue537_popup_attach;

#[cfg(test)]
#[path = "../tests-rs/test_nested_client_color_query.rs"]
mod tests_nested_client_color_query;

#[cfg(test)]
#[path = "../tests-rs/test_issue597_reply_fallback.rs"]
mod tests_issue597_reply_fallback;

#[cfg(test)]
#[path = "../tests-rs/test_deps_base64_parity.rs"]
mod tests_deps_base64_parity;

#[cfg(test)]
#[path = "../tests-rs/test_issue560_quote_arg_control_bytes.rs"]
mod tests_issue560_quote_arg_control_bytes;

#[cfg(test)]
#[path = "../tests-rs/test_pipe_pane_cat_file_sink.rs"]
mod tests_pipe_pane_cat_file_sink;

#[cfg(test)]
#[path = "../tests-rs/test_issue712_str_prefix_within.rs"]
mod tests_issue712_str_prefix_within;

#[cfg(test)]
#[path = "../tests-rs/test_issue741_prompt_cursor_column.rs"]
mod tests_issue741_prompt_cursor_column;

#[cfg(test)]
#[path = "../tests-rs/test_issue741_prompt_window_edges.rs"]
mod tests_issue741_prompt_window_edges;

#[cfg(test)]
#[path = "../tests-rs/test_issue712_util_audit.rs"]
mod tests_issue712_util_audit;

#[cfg(test)]
#[path = "../tests-rs/test_issue750_prompt_emoji_width.rs"]
mod test_issue750_prompt_emoji_width;

#[cfg(test)]
#[path = "../tests-rs/test_forward_split_word.rs"]
mod tests_forward_split_word;

#[cfg(test)]
#[path = "../tests-rs/test_issue1152_session_start_dir.rs"]
mod tests_issue1152_session_start_dir;

#[cfg(test)]
#[path = "../tests-rs/test_issue1160_choose_tree_rows.rs"]
mod tests_issue1160_choose_tree_rows;
