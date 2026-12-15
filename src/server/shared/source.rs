//! `source-file` on the shared server (#798).
//!
//! The per session server runs a sourced file in two parts (issue #842):
//! `config::source_runtime` applies the options and bindings before the
//! file's first command to the session's own state, and a source job runs
//! the rest in file order, each command on a one shot connection to the
//! session's listener and each config line back on the loop
//! (`CtrlReq::SourceReplay`). The shared server runs exactly that, with the
//! per session building blocks unchanged, plus two things a server with many
//! sessions needs:
//!
//! * Server wide writes. tmux keeps one copy of the global options, hooks,
//!   environment and key tables; the shared server keeps one per session and
//!   applies a server wide write to every session (`router::is_global_write`).
//!   A file's lines that the parse applies in place (`set -g`, `bind`, ...)
//!   are written into the sourcing session's state only, so while the parse
//!   runs on the loop thread every such line it applies is noted here
//!   (`note_applied_line`, reached from `config::parse_config_line`), and the
//!   noted writes go to every other session and to the replay list for
//!   sessions made later, BEFORE the source goes on (the next command, or the
//!   answer to the client), so `source-file f; show -g` in another session
//!   already sees them.
//! * The job's connections. They open with `SOURCE-JOB` (and `CURRENT-FILE`)
//!   before the command, which `router::parse_opening` reads as header lines.
//!
//! Outside the shared server `shared::note_config_line` returns at its first
//! check, before it gets here.

use std::cell::RefCell;
use std::sync::mpsc;

use crate::server::source_job::{self, SourceJobIo};
use crate::types::{AppState, CtrlReq, DeferredConfigLine, SourceOutcome, SourceReplayResult};

use super::router;

thread_local! {
    /// The server wide writes the running parse applied, while one runs.
    static CAPTURE: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
}

/// Called by `config::parse_config_line` for every line it is about to apply
/// in place. Notes the line's server wide writes while a shared source parse
/// runs on this thread; does nothing otherwise.
pub(crate) fn note_applied_line(line: &str) {
    CAPTURE.with(|c| {
        if let Some(writes) = c.borrow_mut().as_mut() {
            writes.extend(router::global_writes(line));
        }
    });
}

/// Run `parse` with the server wide writes it applies noted; returns its
/// result and the writes, in the order they were applied.
pub(crate) fn capturing<T>(parse: impl FnOnce() -> T) -> (T, Vec<String>) {
    let outer = CAPTURE.with(|c| c.borrow_mut().replace(Vec::new()));
    let out = parse();
    let writes = CAPTURE.with(|c| std::mem::replace(&mut *c.borrow_mut(), outer)).unwrap_or_default();
    (out, writes)
}

/// The source job's connection to its session, as `source_job`'s own.
struct SharedIo {
    port: u16,
    key: String,
    tx: mpsc::Sender<CtrlReq>,
    /// The startup config's job: its connections open with
    /// STARTUP_JOB_LINE, as the per session startup job's do.
    startup: bool,
}

impl SourceJobIo for SharedIo {
    fn run_command(&mut self, file: &str, line: &str) -> std::io::Result<String> {
        let first = if self.startup { source_job::STARTUP_JOB_LINE } else { source_job::SOURCE_JOB_LINE };
        let request = if file.is_empty() {
            format!("{}\n{}\n", first, line)
        } else {
            format!("{}\n{}{}\n{}\n", first, source_job::CURRENT_FILE_PREFIX, file, line)
        };
        crate::session::exchange_on_port(self.port, &self.key, None, &request, None)
    }

    fn replay(&mut self, item: DeferredConfigLine) -> Option<SourceReplayResult> {
        let (rtx, rrx) = mpsc::channel();
        self.tx.send(CtrlReq::SourceReplay(item, rtx)).ok()?;
        rrx.recv().ok()
    }
}

/// What a `CtrlReq::SourceFile` leaves for after the loop: the job to run, or
/// only the answer to give.
pub(crate) struct Pending {
    pub own: usize,
    pub writes: Vec<String>,
    pub job: Option<(u16, String, mpsc::Sender<CtrlReq>, Vec<DeferredConfigLine>)>,
    pub errors: Vec<String>,
    pub done: Option<mpsc::Sender<SourceOutcome>>,
}

/// The `CtrlReq::SourceFile` arm's shared part, run on the loop thread after
/// the parse: the noted writes go to the other sessions on a thread of their
/// own, then the job runs there too (it reports with `SourceJobDone`, as the
/// per session job does), or the client gets its answer. Returns whether a
/// job was started, for `source_jobs_running`.
pub(crate) fn finish_source(p: Pending) -> bool {
    let Pending { own, writes, job, errors, done } = p;
    let has_job = job.is_some();
    super::server::spread_writes_then(own, writes, move || match job {
        Some((port, key, tx, lines)) => {
            let done_tx = tx.clone();
            let new_from = errors.len();
            let mut io = SharedIo { port, key, tx, startup: false };
            let (warnings, outcome) =
                source_job::run_source_job_reporting(&mut io, lines, errors.clone(), errors);
            let _ = done_tx.send(CtrlReq::SourceJobDone { warnings, new_from, outcome, waiter: done });
        }
        None => {
            if let Some(done) = done {
                let _ = done.send(SourceOutcome { output: String::new(), errors });
            }
        }
    });
    has_job
}

/// Start the job for the commands the startup config kept, in the server's
/// first session (`server::start_startup_config_job`). It runs as a runtime
/// source's job does here: the replayed config lines through
/// `CtrlReq::SourceReplay`, which the shared dispatcher serves and whose
/// server wide writes reach every session, rather than the per session job's
/// `SourceReplayRun`, which it does not. Reports with `SourceJobDone`.
/// Returns whether the thread started.
pub(crate) fn spawn_startup_job(port: u16, key: String, tx: mpsc::Sender<CtrlReq>, lines: Vec<DeferredConfigLine>) -> bool {
    std::thread::Builder::new()
        .name("psmux-startup-config".into())
        .spawn(move || {
            let done_tx = tx.clone();
            let mut io = SharedIo { port, key, tx, startup: true };
            let (warnings, outcome) = source_job::run_source_job_reporting(&mut io, lines, Vec::new(), Vec::new());
            let _ = done_tx.send(CtrlReq::SourceJobDone { warnings, new_from: 0, outcome, waiter: None });
        })
        .is_ok()
}

/// The `CtrlReq::SourceReplay` arm's shared part: the replayed line's server
/// wide writes reach the other sessions before the job hears the result.
pub(crate) fn finish_replay(app: &AppState, writes: Vec<String>, result: SourceReplayResult, resp: mpsc::Sender<SourceReplayResult>) {
    if writes.is_empty() {
        let _ = resp.send(result);
        return;
    }
    super::server::spread_writes_then(app.session_id, writes, move || {
        let _ = resp.send(result);
    });
}

#[cfg(test)]
#[path = "../../../tests-rs/test_issue798_shared_source_file.rs"]
mod tests;
