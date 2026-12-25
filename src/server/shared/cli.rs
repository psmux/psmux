//! The CLI side of shared mode (#798 step 2), entered from the step 1 gates
//! (`gate_server_start`) wherever the CLI is about to start a server: `new-session`,
//! `start-server`, a bare `psmux`, `-C`/`-CC`. It never returns.
//!
//! `new-session` finds the namespace's live shared server through its marker
//! (`registry`), starts one if there is none, and sends the request to the
//! server's control listener. Without `-d` it then attaches exactly as
//! `psmux attach -t <session>` does, by running that command: the session's
//! registry files have today's shape, so the ordinary client attaches to it.

use std::io::{self, BufRead, Write};
use std::time::{Duration, Instant};

use super::registry::{self, Marker};
use super::router::{self, NewSessionArgs};

const GLOBAL_VALUE_FLAGS: &[&str] = &["-t", "-L", "-f", "-S", "-T"];

fn fail(msg: &str) -> ! {
    let _ = io::stdout().flush();
    eprintln!("{}", msg);
    std::process::exit(1);
}

/// The command word and its arguments, after the global flags.
fn split_command(args: &[String]) -> (Option<String>, Vec<String>, bool) {
    let (index, control) = command_index(args);
    match index {
        Some(i) => (Some(args[i].clone()), args[i + 1..].to_vec(), control),
        None => (None, Vec::new(), control),
    }
}

/// Where the command word is in `args` (past the global flags), and whether
/// the global flags ask for control mode.
fn command_index(args: &[String]) -> (Option<usize>, bool) {
    let mut i = 1;
    let mut control = false;
    while i < args.len() {
        let a = args[i].as_str();
        if GLOBAL_VALUE_FLAGS.contains(&a) {
            i += 2;
            continue;
        }
        if a == "-C" || a == "-CC" {
            control = true;
            i += 1;
            continue;
        }
        if a.starts_with('-') && a.len() > 1 {
            i += 1;
            continue;
        }
        return (Some(i), control);
    }
    (None, control)
}

/// The commands after `new-session` in a CLI command list
/// (`psmux new-session -d -s x \; split-window -t x`), with the global flags
/// (`-L ns`, ...) they run under. The default mode runs them on the session
/// it made (main.rs `run_new_session_list`); here `new-session` read them as
/// its pane command, so the list never ran and an attached one's pane got
/// `; split-window ...` as its program.
#[derive(Debug, PartialEq)]
struct NewSessionList {
    globals: Vec<String>,
    commands: Vec<Vec<String>>,
}

/// `args` (the whole argv) cut to the `new-session` command's own words, and
/// the rest of its list, when there is one. Control mode reads its commands
/// from stdin and keeps its argv, as in the default mode
/// (main.rs `split_command_list_args`).
fn split_new_session_list(args: &[String]) -> (Vec<String>, Option<NewSessionList>) {
    let (Some(index), false) = command_index(args) else { return (args.to_vec(), None) };
    let Some((first, queued)) = crate::cli::split_cli_command_list(&args[index..]) else {
        return (args.to_vec(), None);
    };
    let mut cut = args[..index].to_vec();
    cut.extend(first);
    (cut, Some(NewSessionList { globals: args[1..index].to_vec(), commands: queued }))
}

/// Run `list` on the session `name` made (or found, `-A`): one invocation of
/// this binary with the same global flags and the whole rest of the list,
/// the new session as its default target, so each command is routed, run and
/// stopped at the first error exactly as any CLI command list is
/// (main.rs `run_command_list_on`). Returns its exit status.
fn run_new_session_list(list: Option<&NewSessionList>, ns: Option<&str>, name: &str) -> i32 {
    let Some(list) = list else { return 0 };
    let exe = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("psmux"));
    let mut cmd = std::process::Command::new(exe);
    cmd.args(new_session_list_argv(list));
    cmd.env("PSMUX_TARGET_SESSION", session_base(ns, name));
    cmd.env_remove("PSMUX_TARGET_FULL");
    let _ = io::stdout().flush();
    match cmd.status() {
        Ok(st) => st.code().unwrap_or(1),
        Err(e) => {
            eprintln!("psmux: {e}");
            1
        }
    }
}

/// The argv (past the program) that runs `list`: its global flags, then its
/// commands with a `;` between each two.
fn new_session_list_argv(list: &NewSessionList) -> Vec<String> {
    let mut argv = list.globals.clone();
    for (i, c) in list.commands.iter().enumerate() {
        if i > 0 {
            argv.push(";".to_string());
        }
        argv.extend(c.iter().cloned());
    }
    argv
}

/// Parsed `new-session` flags (tmux: `Ac:dDe:EF:f:n:Ps:t:x:Xy:`).
#[derive(Debug, Default)]
struct NewSessionCli {
    args: NewSessionArgs,
    detached: bool,
    attach_if_exists: bool,
    group: Option<String>,
    client_flags: crate::cli::ClientFlags,
}

fn parse_new_session(words: &[String]) -> Result<NewSessionCli, String> {
    let mut out = NewSessionCli::default();
    let mut i = 0;
    let mut positional: Vec<String> = Vec::new();
    let mut raw = false;
    while i < words.len() {
        let w = &words[i];
        if w == "--" {
            raw = true;
            positional.extend(words[i + 1..].iter().cloned());
            break;
        }
        if !w.starts_with('-') || w.len() < 2 {
            positional.extend(words[i..].iter().cloned());
            break;
        }
        let flags: Vec<char> = w[1..].chars().collect();
        let mut j = 0;
        while j < flags.len() {
            let f = flags[j];
            let takes_value = matches!(f, 'c' | 'e' | 'F' | 'f' | 'n' | 's' | 't' | 'x' | 'y');
            if takes_value {
                let attached: String = flags[j + 1..].iter().collect();
                let value = if !attached.is_empty() {
                    attached
                } else {
                    i += 1;
                    words
                        .get(i)
                        .cloned()
                        .ok_or_else(|| format!("new-session: option requires an argument -- {}", f))?
                };
                match f {
                    'c' => out.args.start_dir = Some(value),
                    // r27: validated as the default mode's parser does
                    // (main.rs new-session arm): a name that is not a
                    // variable or a value without `=` is refused (#205).
                    'e' => out.args.env.push(crate::util::parse_new_session_e_value_token(Some(value.as_str()))?),
                    'F' => out.args.format = Some(value),
                    'n' => out.args.window_name = Some(value),
                    's' => out.args.name = Some(value),
                    't' => out.group = Some(value),
                    'x' => out.args.width = value.parse().ok(),
                    'y' => out.args.height = value.parse().ok(),
                    'f' => out.client_flags.apply(&value),
                    _ => {}
                }
                break;
            }
            match f {
                'd' => out.detached = true,
                'A' => out.attach_if_exists = true,
                'P' => out.args.print = true,
                'D' | 'E' | 'X' => {}
                // r27: an unknown flag is skipped, as the default mode's
                // parser skips it (main.rs new-session arm), so `new-session
                // -d -L ns -s x` behaves the same in both modes (#33).
                _ => {}
            }
            j += 1;
        }
        i += 1;
    }
    if !positional.is_empty() {
        if raw {
            out.args.raw = Some(positional);
        } else {
            out.args.command = Some(positional.join(" "));
        }
    }
    Ok(out)
}

fn ping(m: &Marker) -> bool {
    control_request(m, &["ping".to_string()]).is_ok()
}

/// One request on the server's control listener. `Ok` is the reply text
/// after the server's `OK` line; an `ERROR: ` reply is `Err(message)`.
pub(super) fn control_request(m: &Marker, lines: &[String]) -> Result<String, String> {
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], m.port));
    let mut s = std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(1000))
        .map_err(|e| format!("cannot reach the shared server: {e}"))?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(70)));
    let mut msg = format!("AUTH {}\n", m.key);
    for l in lines {
        msg.push_str(l);
        msg.push('\n');
    }
    s.write_all(msg.as_bytes()).map_err(|e| e.to_string())?;
    let _ = s.flush();
    let mut r = io::BufReader::new(s);
    let mut first = String::new();
    r.read_line(&mut first).map_err(|e| e.to_string())?;
    if let Some(e) = first.trim_end().strip_prefix("ERROR: ") {
        return Err(e.to_string());
    }
    if first.trim_end() != "OK" {
        return Err("no response from the shared server".to_string());
    }
    let mut rest = String::new();
    let _ = io::Read::read_to_string(&mut r, &mut rest);
    if let Some(e) = rest.strip_prefix("ERROR: ") {
        return Err(e.trim_end().to_string());
    }
    Ok(rest)
}

/// Mark this process's stdout/stderr non-inheritable before spawning the
/// server, as the per session cold spawn does (main.rs), so a caller waiting
/// on our pipes is not held open by the server.
#[cfg(windows)]
fn stdio_not_inheritable() {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetStdHandle(n: u32) -> *mut std::ffi::c_void;
        fn SetHandleInformation(h: *mut std::ffi::c_void, mask: u32, flags: u32) -> i32;
    }
    unsafe {
        SetHandleInformation(GetStdHandle(0xFFFF_FFF5), 1, 0);
        SetHandleInformation(GetStdHandle(0xFFFF_FFF4), 1, 0);
    }
}
#[cfg(not(windows))]
fn stdio_not_inheritable() {}

/// The namespace's live shared server, started if there is none.
fn ensure_server(ns: Option<&str>) -> Result<Marker, String> {
    ensure_server_started(ns).map(|(m, _)| m)
}

/// `ensure_server`, and whether this call started the server (it read the
/// startup config then, so its warnings are this client's to print).
fn ensure_server_started(ns: Option<&str>) -> Result<(Marker, bool), String> {
    if let Some(m) = registry::live_marker(ns) {
        if ping(&m) {
            return Ok((m, false));
        }
    }
    let exe = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("psmux"));
    let mut args: Vec<String> = vec!["server".into(), super::SHARED_SERVER_ARG.into()];
    if let Some(n) = ns {
        args.push("-L".into());
        args.push(crate::session::namespace_label(n));
    }
    stdio_not_inheritable();
    #[cfg(windows)]
    let started = crate::platform::ProcessWatch::open(
        crate::platform::spawn_server_hidden(&exe, &args).map_err(|e| format!("failed to start the shared server: {e}"))?,
    );
    #[cfg(not(windows))]
    let started: Option<crate::platform::ProcessWatch> = None;
    #[cfg(not(windows))]
    {
        std::process::Command::new(&exe)
            .args(&args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("failed to start the shared server: {e}"))?;
    }
    // A concurrent start may win the race; either way the marker that
    // answers a ping is the namespace's server.
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        // Read before the marker: a server that answers wins over this one's end.
        let ended = started.as_ref().and_then(|p| p.exit_code());
        if let Some(m) = registry::live_marker(ns) {
            if ping(&m) {
                return Ok((m, true));
            }
        }
        // Dead before it answered: say so now, not at the deadline, as the per
        // session client does. 0 is a server that found the namespace taken by
        // another one still starting: that is the one to wait for.
        if let Some(code) = ended.filter(|c| *c != 0) {
            return Err(format!("the shared server exited while starting (exit code {code:#x})"));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Err("the shared server did not start (timed out)".to_string())
}

pub(super) fn session_base(ns: Option<&str>, name: &str) -> String {
    match ns {
        Some(n) => format!("{}__{}", n, name),
        None => name.to_string(),
    }
}

fn session_exists(ns: Option<&str>, name: &str) -> bool {
    let base = session_base(ns, name);
    let Ok(p) = std::fs::read_to_string(crate::paths::port_file(&base)) else { return false };
    let Ok(port) = p.trim().parse::<u16>() else { return false };
    std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_millis(300),
    )
    .is_ok()
}

/// Ignore Ctrl+C and Ctrl+Break console signals in this process (a close,
/// logoff or shutdown still ends it).
#[cfg(windows)]
fn ignore_console_interrupts() {
    type HandlerRoutine = unsafe extern "system" fn(u32) -> i32;
    #[link(name = "kernel32")]
    extern "system" {
        fn SetConsoleCtrlHandler(handler: Option<HandlerRoutine>, add: i32) -> i32;
    }
    unsafe extern "system" fn handler(ctrl_type: u32) -> i32 {
        // CTRL_C_EVENT 0, CTRL_BREAK_EVENT 1
        (ctrl_type <= 1) as i32
    }
    unsafe {
        SetConsoleCtrlHandler(Some(handler), 1);
    }
}

#[cfg(not(windows))]
fn ignore_console_interrupts() {}

/// Attach to a session the ordinary way and leave with the client's code.
/// `control` is `-C` or `-CC` for a control mode client (#798 stage 3).
fn attach(ns: Option<&str>, name: &str, control: Option<&str>, flags: crate::cli::ClientFlags) -> ! {
    let exe = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("psmux"));
    let mut cmd = std::process::Command::new(exe);
    if let Some(n) = ns {
        cmd.arg("-L").arg(crate::session::namespace_label(n));
    }
    if let Some(c) = control {
        cmd.arg(c);
    }
    // The client is that process, so it is the one to carry this one's `-T`.
    let features = crate::terminal_features::client_flag_features();
    if features.bits() != 0 {
        cmd.arg("-T").arg(features.to_string());
    }
    cmd.arg("attach-session").arg("-t").arg(name);
    if flags.scrollback {
        cmd.arg("-f").arg("scrollback");
    }
    if let Some(names) = flags.server_names() {
        cmd.arg("-f").arg(names);
    }
    // This process only waits for the client, on the same console. A Ctrl+C
    // or Ctrl+Break signal reaches both: the client traps it and passes it to
    // the pane (#454), and this one, with no handler, was ended by it, so the
    // shell that started `psmux new-session` came back while the client still
    // drew on its console. The client decides; this one ignores them.
    ignore_console_interrupts();
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => fail(&format!("psmux: {e}")),
    };
    // The attached client is that child, but to whoever started this
    // process (a terminal tab, a script holding its pid) this process is the
    // client: when it is killed, the client goes with it, as a per session
    // `new-session` client does. A client left behind stayed attached, so
    // `command-prompt` with nobody at the screen still found "a client"
    // (test_cli_command_prompt "no client", r27).
    let _job = tie_to_this_process(&child);
    match child.wait() {
        Ok(st) => std::process::exit(st.code().unwrap_or(1)),
        Err(e) => fail(&format!("psmux: {e}")),
    }
}

/// Put `child` in a job object that ends it when this process ends (the
/// job's last handle closes with this process, killed or not). Only the
/// child itself: what it starts breaks away silently. `None` (and the child
/// simply outlives a killed parent, as before) when the job cannot be made.
#[cfg(windows)]
fn tie_to_this_process(child: &std::process::Child) -> Option<isize> {
    use std::os::windows::io::AsRawHandle;
    #[repr(C)]
    #[derive(Default)]
    struct BasicLimit {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }
    #[repr(C)]
    #[derive(Default)]
    struct IoCounters([u64; 6]);
    #[repr(C)]
    #[derive(Default)]
    struct ExtendedLimit {
        basic: BasicLimit,
        io: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }
    extern "system" {
        fn CreateJobObjectW(attributes: *const std::ffi::c_void, name: *const u16) -> isize;
        fn SetInformationJobObject(job: isize, class: i32, info: *const std::ffi::c_void, len: u32) -> i32;
        fn AssignProcessToJobObject(job: isize, process: isize) -> i32;
        fn CloseHandle(handle: isize) -> i32;
    }
    const JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK: u32 = 0x1000;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x2000;
    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: i32 = 9;
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job == 0 {
            return None;
        }
        let mut info = ExtendedLimit::default();
        info.basic.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
        let ok = SetInformationJobObject(
            job,
            JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
            &info as *const ExtendedLimit as *const std::ffi::c_void,
            std::mem::size_of::<ExtendedLimit>() as u32,
        ) != 0
            && AssignProcessToJobObject(job, child.as_raw_handle() as isize) != 0;
        if !ok {
            CloseHandle(job);
            return None;
        }
        // Never closed here: the handle closes when this process exits.
        Some(job)
    }
}

#[cfg(not(windows))]
fn tie_to_this_process(_child: &std::process::Child) -> Option<isize> {
    None
}

fn new_session(ns: Option<&str>, words: &[String], control: Option<&str>, list: Option<&NewSessionList>) -> ! {
    let parsed = match parse_new_session(words) {
        Ok(p) => p,
        Err(e) => fail(&format!("psmux: {e}")),
    };
    // r27: the default mode's nesting guard (main.rs new-session arm, #55,
    // #424): only an attaching new-session from inside a pane is refused, and
    // before anything is made. It used to make the session and then let the
    // attach refuse, leaving it behind.
    if !parsed.detached
        && std::env::var("PSMUX_ALLOW_NESTING").ok().as_deref() != Some("1")
        && crate::util::inside_psmux_pane()
    {
        eprintln!("psmux: sessions should be nested with care, unset PSMUX_SESSION to force");
        std::process::exit(0);
    }
    // Refused before the shared server is started for it; the server checks
    // again for a new-session that reaches it another way.
    if let Some(name) = parsed.args.name.as_deref().filter(|n| !n.is_empty()) {
        if let Some(msg) = crate::session::reserved_session_name_error(ns, name) {
            fail(&msg);
        }
        // r27: as the default mode (main.rs, issue #774): a live session
        // whose name differs only in case is in the way, with or without -A.
        if session_exists(ns, name) {
            if let Some(stored) = crate::session::registry_case_variant(&session_base(ns, name)) {
                crate::command_line_error_exit(control_code(control), "", &format!(
                    "duplicate session: {} (differs only in case from session {}, which psmux cannot keep apart on Windows)",
                    name,
                    crate::session::display_session_name(ns, &stored)
                ));
            }
        }
    }
    if parsed.attach_if_exists {
        if let Some(ref name) = parsed.args.name {
            if session_exists(ns, name) {
                // The rest of a command list runs on it first (main.rs -A arm).
                let _ = run_new_session_list(list, ns, name);
                if parsed.detached {
                    std::process::exit(0);
                }
                attach(ns, name, control, parsed.client_flags);
            }
        }
    }
    let mut args = parsed.args;
    args.cwd = std::env::current_dir().ok().map(|p| p.to_string_lossy().into_owned());
    let attempt_start_epoch = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let requested = args.name.clone().filter(|n| !n.is_empty());
    let (marker, started) = match ensure_server_started(ns) {
        Ok(m) => m,
        Err(e) => fail(&format!("psmux: {e}")),
    };
    let mut lines = vec!["new-session".to_string()];
    lines.extend(router::new_session_fields(&args));
    // `-t`: the session joins a group (#798 stage 3, `groups.rs`).
    if let Some(ref g) = parsed.group {
        lines.push(format!("group={}", router::encode_field(g)));
    }
    lines.push("end".to_string());
    let reply = match control_request(&marker, &lines) {
        Ok(r) => r,
        // r27: a -C/-CC client gets the refusal as the default mode prints
        // it (command_line_error_exit, #857): the flag 0 %error block and
        // %exit on stdout, nothing on stderr. Without -C it is unchanged.
        Err(e) if control.is_some() => crate::command_line_error_exit(control_code(control), "", &e),
        Err(e) => fail_new_session(ns, requested.as_deref(), &e, attempt_start_epoch),
    };
    let mut name = String::new();
    let mut printed = String::new();
    for (i, l) in reply.lines().enumerate() {
        if i == 0 {
            if let Some(n) = l.strip_prefix("session=") {
                name = n.to_string();
                continue;
            }
        }
        printed.push_str(l);
        printed.push('\n');
    }
    // The client that started the server prints its config warnings, as the
    // per session client does for the server it starts (#370): tmux reads
    // the config when the server starts, so a later session has none new.
    if started && !name.is_empty() {
        print_config_warnings(&session_base(ns, &name));
    }
    if !printed.is_empty() {
        print!("{}", printed);
        let _ = io::stdout().flush();
    }
    if parsed.detached {
        // tmux stops a list at its first error and exits with it.
        std::process::exit(run_new_session_list(list, ns, &name));
    }
    // The client attaches whatever the list did, as the default mode's does.
    let _ = run_new_session_list(list, ns, &name);
    attach(ns, &name, control, parsed.client_flags);
}

/// A failed `new-session`. A first window that could not start wrote its
/// reason to `server-startup.log` under the session's base, as the per
/// session server does, and then the message has the per session client's
/// shape (#370): the session, the reason, and where the full report is.
/// Anything else is the server's message as it was.
fn fail_new_session(ns: Option<&str>, name: Option<&str>, err: &str, since_epoch: u64) -> ! {
    if let Some(name) = name {
        if let Some((reason, log_path)) = crate::server::read_fresh_startup_error(since_epoch, &session_base(ns, name)) {
            let _ = io::stdout().flush();
            eprintln!("psmux: failed to create session '{}'", name);
            eprintln!("psmux: {}", reason);
            eprintln!("psmux: full startup diagnostics in {}", log_path);
            std::process::exit(1);
        }
    }
    fail(err)
}

/// Ask the session at `base` for the warnings of its config load and print
/// them the way the per session client does (main.rs
/// `surface_config_warnings`).
fn print_config_warnings(base: &str) {
    let Some(port) = std::fs::read_to_string(crate::paths::port_file(base))
        .ok()
        .and_then(|s| s.trim().parse::<u16>().ok())
    else {
        return;
    };
    let Ok(key) = crate::session::read_session_key(base) else { return };
    let Ok(reply) = crate::session::exchange_on_port(port, &key, None, "__config-warnings\n", Some(Duration::from_secs(5))) else {
        return;
    };
    let Some(warnings) = crate::server::parse_config_warnings_reply(&reply) else { return };
    if warnings.is_empty() {
        return;
    }
    let _ = io::stdout().flush();
    eprintln!("psmux: {} config warning(s):", warnings.len());
    for w in &warnings {
        eprintln!("psmux:   {}", w);
    }
}

/// A `psmux server -s NAME ...` process started while the switch says shared
/// (#798 step 3). A shared server's protocol handler starts one for a
/// `new-session` from a key binding or the prompt, exactly as a per session
/// server starts its new session's server (connection.rs), and then waits on
/// its connection thread for the session's registry files. With a live shared
/// server in the namespace this process hands the session to it, as the
/// shared CLI's `new-session -d` does, and exits: 0 when it was made, 1 with
/// the server's message when not. With none it returns, and the caller refuses
/// as before. The arguments are the ones that handler passes: `-s`, `-L`,
/// `-d` (start directory), `-n`, `-c` (command), `-x`, `-y`, `-e K=V`.
pub(super) fn forward_server_start() {
    let args: Vec<String> = std::env::args().collect();
    let Some(args) = server_start_args(&args) else { return };
    let ns = args.0;
    let Some(marker) = registry::live_marker(ns.as_deref()) else { return };
    let mut req = args.1;
    req.cwd = std::env::current_dir().ok().map(|p| p.to_string_lossy().into_owned());
    // `forwarded-session`: the server makes it only when it let one of its
    // own connection threads start a session just now; anything else is
    // refused there, and then here as before.
    let mut lines = vec!["forwarded-session".to_string()];
    lines.extend(router::new_session_fields(&req));
    lines.push("end".to_string());
    match control_request(&marker, &lines) {
        Ok(_) => std::process::exit(0),
        Err(e) if e == super::server::FORWARD_NOT_EXPECTED => {}
        Err(e) => fail(&format!("psmux: {e}")),
    }
}

/// The namespace and the session request of `psmux server -s NAME ...`
/// arguments (see `forward_server_start`). None for any other process.
pub(super) fn server_start_args(args: &[String]) -> Option<(Option<String>, NewSessionArgs)> {
    if args.get(1).map(String::as_str) != Some("server") {
        return None;
    }
    let mut ns = None;
    let mut out = NewSessionArgs::default();
    let mut i = 2;
    while i < args.len() {
        let value = args.get(i + 1).cloned();
        match args[i].as_str() {
            "-s" => out.name = value,
            "-L" => ns = value.as_deref().map(crate::session::namespace_key),
            "-d" => out.start_dir = value,
            "-n" => out.window_name = value,
            "-c" => out.command = value,
            "-x" => out.width = value.and_then(|v| v.parse().ok()),
            "-y" => out.height = value.and_then(|v| v.parse().ok()),
            "-e" => {
                if let Some((k, v)) = value.as_deref().and_then(|v| v.split_once('=')) {
                    out.env.push((k.to_string(), v.to_string()));
                }
            }
            _ => {
                i += 1;
                continue;
            }
        }
        i += 2;
    }
    out.name.as_ref()?;
    Some((ns, out))
}

/// The shared mode CLI. Never returns.
pub(super) fn run(ns: Option<&str>) -> ! {
    let args: Vec<String> = std::env::args().collect();
    let (args, list) = split_new_session_list(&args);
    let (cmd, rest, control) = split_command(&args);
    // Control mode (#798 stage 3): the session is made as for any client,
    // and then a `-C`/`-CC` client attaches to it, as `psmux -CC attach -t`.
    let control = control.then(|| control_flag(&args));
    match cmd.as_deref() {
        None => new_session(ns, &[], control, None),
        Some("new-session") | Some("new") => new_session(ns, &rest, control, list.as_ref()),
        Some(other) if control.is_some() => fail(&format!(
            "psmux: control mode (-C/-CC) with {}: not supported by the shared server yet (#798)",
            other
        )),
        Some("start-server") | Some("start") | Some("warmup") => start_server(ns, start_server_list(&args).as_ref()),
        Some(other) => fail(&format!(
            "psmux: {}: not supported by the shared server yet (step 2 of #798)",
            other
        )),
    }
}

/// The commands queued after `start-server` in `args` (the whole argv) and
/// the global flags they run under, as the default mode reads them (main.rs
/// `start-server`: `split_command_queue` over the words after the command,
/// whose first group is start-server's own). `split_new_session_list` keeps
/// a start-server line whole, so the list is read here. None without one.
fn start_server_list(args: &[String]) -> Option<NewSessionList> {
    let (Some(index), _) = command_index(args) else { return None };
    let commands: Vec<Vec<String>> = crate::cli::split_command_queue(&args[index + 1..])
        .into_iter()
        .skip(1)
        .filter(|c| !c.is_empty())
        .collect();
    (!commands.is_empty()).then(|| NewSessionList { globals: args[1..index].to_vec(), commands })
}

/// `start-server` and the commands queued after it (#798 step 3, #897 D).
///
/// tmux starts the server and runs the whole list there before its
/// server_loop looks at `exit-empty` (client.c, server.c): `start-server \;
/// set -g exit-empty off` leaves an empty server that answers commands, and
/// a plain `start-server` with exit-empty on leaves nothing. Here the shared
/// server holds its empty server for the list (`hold`), each command runs as
/// one invocation of this binary with the same global flags, the ones before
/// the list's `new-session` addressed to the held server (the default mode's
/// standby routing, main.rs `start-server`), and `release` hands the
/// decision back to `exit-empty`. The list stops at its first error.
fn start_server(ns: Option<&str>, list: Option<&NewSessionList>) -> ! {
    let marker = match ensure_server(ns) {
        Ok(m) => m,
        Err(e) => fail(&format!("psmux: {e}")),
    };
    if let Err(e) = control_request(&marker, &["hold".to_string()]) {
        fail(&format!("psmux: {e}"));
    }
    let mut code = 0;
    if let Some(list) = list {
        let held = crate::session::warm_base_for(ns);
        let makes_session = list
            .commands
            .iter()
            .any(|c| matches!(c.first().map(String::as_str), Some("new-session" | "new")));
        let exe = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("psmux"));
        let mut to_held = true;
        for command in &list.commands {
            let mut child = std::process::Command::new(&exe);
            child.args(&list.globals).args(command);
            if to_held {
                child.env(crate::session::ROUTE_WARM_ENV, &held);
                if makes_session {
                    child.env(crate::session::ROUTE_WARM_PIN_ENV, "1");
                }
            } else {
                child.env_remove(crate::session::ROUTE_WARM_ENV);
                child.env_remove(crate::session::ROUTE_WARM_PIN_ENV);
            }
            let _ = io::stdout().flush();
            let status = child.status();
            if matches!(command.first().map(String::as_str), Some("new-session" | "new")) {
                to_held = false;
            }
            match status {
                Ok(st) if st.success() => {}
                Ok(st) => {
                    code = st.code().unwrap_or(1);
                    break;
                }
                Err(e) => {
                    eprintln!("psmux: {e}");
                    code = 1;
                    break;
                }
            }
        }
    }
    // The server may already be gone (a `kill-server` in the list).
    let _ = control_request(&marker, &["release".to_string()]);
    std::process::exit(code)
}

/// The default mode's `control_mode` number for a control flag: 0 without
/// one, 1 for `-C`, 2 for `-CC` (main.rs).
fn control_code(control: Option<&str>) -> u8 {
    match control {
        Some("-CC") => 2,
        Some(_) => 1,
        None => 0,
    }
}

/// `-CC` when the global flags have it, else `-C` (the last one wins).
fn control_flag(args: &[String]) -> &'static str {
    match args.iter().rev().find(|a| *a == "-C" || *a == "-CC").map(String::as_str) {
        Some("-CC") => "-CC",
        _ => "-C",
    }
}

/// What a `new-session -t GROUP` line run inside the shared server asks for.
struct GroupedStart {
    args: NewSessionArgs,
    group: String,
    detached: bool,
}

/// Parse a `new-session` line's words (after the command name) for a start
/// inside the shared server. None without `-t`; Err for a bad line or a
/// reserved name.
fn grouped_start(words: &[String]) -> Option<Result<GroupedStart, String>> {
    let parsed = match parse_new_session(words) {
        Ok(p) => p,
        Err(e) => {
            return words.iter().any(|w| w.starts_with("-t")).then_some(Err(e));
        }
    };
    let group = parsed.group?;
    let ns = crate::server::server_namespace();
    if let Some(name) = parsed.args.name.as_deref().filter(|n| !n.is_empty()) {
        if let Some(msg) = crate::session::reserved_session_name_error(ns.as_deref(), name) {
            return Some(Err(msg));
        }
    }
    Some(Ok(GroupedStart { args: parsed.args, group, detached: parsed.detached }))
}

/// Make a grouped session through the control listener, as the CLI's
/// `new-session -t` does (`create_grouped_session`); the new session's name.
/// Only from a thread the loop is not waiting on.
fn make_grouped(mut start: GroupedStart) -> Result<String, String> {
    start.args.cwd = std::env::current_dir().ok().map(|p| p.to_string_lossy().into_owned());
    let ns = crate::server::server_namespace();
    let marker = registry::live_marker(ns.as_deref()).ok_or_else(|| "cannot reach the shared server".to_string())?;
    let mut lines = vec!["new-session".to_string()];
    lines.extend(router::new_session_fields(&start.args));
    lines.push(format!("group={}", router::encode_field(&start.group)));
    lines.push("end".to_string());
    let reply = control_request(&marker, &lines)?;
    Ok(reply
        .lines()
        .next()
        .and_then(|l| l.strip_prefix("session="))
        .unwrap_or_default()
        .to_string())
}

/// `new-session -t GROUP` run by the in server arm (commands.rs): a hook's
/// line, or any other line the server runs itself. That arm used to skip the
/// `-t`, making a session in no group. On the loop thread, which cannot wait
/// on itself, the start is queued for the loop (`queue_grouped_start`), as a
/// hook's start is; elsewhere it is made through the control listener and,
/// without `-d`, the client switches to it, as the arm does for a session in
/// no group. False (the arm goes on) for a line without `-t`.
pub(super) fn start_grouped_inside(app: &mut crate::types::AppState, parts: &[&str]) -> bool {
    let words: Vec<String> = parts.iter().skip(1).map(|w| w.trim_matches('"').to_string()).collect();
    let mut start = match grouped_start(&words) {
        None => return false,
        Some(Err(e)) => {
            app.status_message = Some((e, Instant::now(), None));
            return true;
        }
        Some(Ok(s)) => s,
    };
    let area = app.client_area;
    if start.args.width.is_none() && start.args.height.is_none() && area.width > 1 && area.height > 1 {
        start.args.width = Some(area.width);
        start.args.height = Some(area.height);
    }
    if super::server::on_loop_thread() {
        super::server::queue_grouped_start(app.session_id, start.args, start.group);
        return true;
    }
    let detached = start.detached;
    match make_grouped(start) {
        Ok(name) => {
            if !detached && !name.is_empty() {
                if let Some(port) = app.control_port {
                    let switch = format!("switch-client -t {}\n", crate::util::quote_arg(&name));
                    let _ = crate::session::send_control_to_port(port, &switch, &app.session_key);
                }
            }
            app.status_message = Some((format!("created session '{}'", name), Instant::now(), None));
        }
        Err(e) => app.status_message = Some((e, Instant::now(), None)),
    }
    true
}

/// `new-session -t GROUP` on a connection of the shared server: a key
/// binding's or the prompt's line from an attached client, which the
/// protocol handler (connection.rs) serves on its connection thread. The
/// handler takes the `-t` off the arguments before its arm runs, so the arm
/// made a session in no group. `words` are the command's own words as the
/// handler parsed them (`parsed`, aliases expanded, `-t` still in), so only a
/// `-t` the line itself carries counts. The session is made through the
/// control listener; the arm then switches the client unless `-d`. None for
/// a line without `-t` (the arm goes on as before); Some(Ok((name,
/// detached))) when made, Some(Err) with the message otherwise.
pub(super) fn start_grouped_on_connection(words: &[String]) -> Option<Result<(String, bool), String>> {
    let (name, rest) = words.split_first()?;
    if !matches!(name.as_str(), "new-session" | "new") {
        return None;
    }
    let start = match grouped_start(rest)? {
        Ok(s) => s,
        Err(e) => return Some(Err(e)),
    };
    let detached = start.detached;
    Some(make_grouped(start).map(|name| (name, detached)))
}

#[cfg(test)]
#[path = "../../../tests-rs/test_r27_shared_new_session_cli.rs"]
mod tests_r27_shared_new_session_cli;

#[cfg(test)]
#[path = "../../../tests-rs/test_issue798_shared_start_server_list.rs"]
mod tests_issue798_shared_start_server_list;
