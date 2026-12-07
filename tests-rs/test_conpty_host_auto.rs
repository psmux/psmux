//! `conpty-host`: parsing, the `auto` search and the pair checks, on fake
//! directories with a fake inspector (no DLL is loaded here).

use super::*;
use std::cell::Cell;
use std::path::{Path, PathBuf};

/// A fake file is `version=1.25.2603.3002\nsigner=Microsoft Corporation`;
/// `signer=` with a value starting `!` is a failed check with that reason.
struct FakeInspect {
    calls: Cell<usize>,
}

impl FakeInspect {
    fn new() -> Self {
        FakeInspect { calls: Cell::new(0) }
    }
    fn field(&self, file: &Path, key: &str) -> Option<String> {
        self.calls.set(self.calls.get() + 1);
        let text = std::fs::read_to_string(file).ok()?;
        text.lines().find_map(|l| l.strip_prefix(&format!("{}=", key)).map(str::to_string))
    }
}

impl Inspect for FakeInspect {
    fn version(&self, file: &Path) -> Option<Version> {
        let v = self.field(file, "version")?;
        let n: Vec<u16> = v.split('.').map(|p| p.parse().unwrap()).collect();
        Some((n[0], n[1], n[2], n[3]))
    }
    fn signer(&self, file: &Path, _held: &Held) -> Result<String, String> {
        match self.field(file, "signer") {
            Some(s) if s.starts_with('!') => Err(s[1..].to_string()),
            Some(s) => Ok(s),
            None => Err("not signed".into()),
        }
    }
}

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("psmux-conpty-host-{}-{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn write_pair(dir: &Path, dll: &str, exe: &str) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("conpty.dll"), dll).unwrap();
    std::fs::write(dir.join("OpenConsole.exe"), exe).unwrap();
}

const GOOD_125: &str = "version=1.25.2603.3002\nsigner=Microsoft Corporation";
const GOOD_124: &str = "version=1.24.2607.10001\nsigner=Microsoft Corporation";
const OLD_121: &str = "version=1.21.100.0\nsigner=Microsoft Corporation";
const UNSIGNED: &str = "version=1.25.2603.3002";
const TAMPERED: &str = "version=1.25.2603.3002\nsigner=!hash mismatch (file was modified)";
const OTHER_SIGNER: &str = "version=1.25.2603.3002\nsigner=Somebody Else Ltd";

fn conpty_under(app: &Path) -> PathBuf {
    app.join("resources").join("app").join("node_modules").join("node-pty").join("build").join("Release").join("conpty")
}

/// Where VS Code keeps the pair: Electron packs `node_modules` into
/// `node_modules.asar` and leaves node-pty's files in
/// `node_modules.asar.unpacked`.
fn conpty_unpacked_under(app: &Path) -> PathBuf {
    app.join("resources")
        .join("app")
        .join("node_modules.asar.unpacked")
        .join("node-pty")
        .join("build")
        .join("Release")
        .join("conpty")
}

fn roots_at(base: &Path) -> Roots {
    Roots {
        local_app_data: Some(base.join("LocalAppData")),
        program_files: Some(base.join("ProgramFiles")),
        program_files_x86: Some(base.join("ProgramFilesX86")),
    }
}

#[test]
fn parse_setting_values() {
    assert_eq!(parse_setting(""), Setting::Inbox);
    assert_eq!(parse_setting("inbox"), Setting::Inbox);
    assert_eq!(parse_setting("INBOX"), Setting::Inbox);
    assert_eq!(parse_setting("default"), Setting::Inbox);
    assert_eq!(parse_setting(" auto "), Setting::Auto);
    assert_eq!(parse_setting("Auto"), Setting::Auto);
    assert_eq!(parse_setting("C:\\oc"), Setting::Dir(PathBuf::from("C:\\oc")));
    assert_eq!(parse_setting("\"C:\\Program Files\\oc\""), Setting::Dir(PathBuf::from("C:\\Program Files\\oc")));
    assert_eq!(parse_setting("'C:\\x y'"), Setting::Dir(PathBuf::from("C:\\x y")));
}

/// The default must not look at anything: no candidate is enumerated and no
/// file inspected, even with a perfect pair installed.
#[test]
fn inbox_resolves_without_probing() {
    let base = scratch("inbox");
    let app = base.join("LocalAppData").join("Programs").join("Microsoft VS Code");
    write_pair(&conpty_under(&app), GOOD_125, GOOD_125);
    let fake = FakeInspect::new();
    let r = resolve(&Setting::Inbox, None, &roots_at(&base), &fake, MIN_VERSION);
    assert_eq!(r.dir, None);
    assert_eq!(r.reason, "conpty-host is inbox");
    assert_eq!(fake.calls.get(), 0, "inbox must not inspect any file");
    let _ = std::fs::remove_dir_all(&base);
}

/// `apply` with the default on a server that never chose another host is a
/// no op: it reports no change and the process keeps the kernel32 ConPTY.
#[test]
fn apply_inbox_on_untouched_server_is_noop() {
    assert!(!apply(&Setting::Inbox));
    assert!(!apply(&parse_setting("")));
    #[cfg(windows)]
    if std::env::var_os("PSMUX_CONPTY_DIR").is_none() {
        assert_eq!(host_name(), "inbox");
        assert_eq!(host_reason(), "conpty-host is inbox");
        assert_eq!(portable_pty::win::conpty_source(), portable_pty::win::ConPtySource::Kernel32);
        assert_eq!(portable_pty::win::conpty_loaded_dir(), None);
    }
}

#[test]
fn candidates_classic_and_versioned_layouts() {
    let base = scratch("layouts");
    // Per user VS Code, versioned layout (two commits during an update).
    let user = base.join("LocalAppData").join("Programs").join("Microsoft VS Code");
    write_pair(&conpty_under(&user.join("4fe60c8b1c")), GOOD_125, GOOD_125);
    write_pair(&conpty_under(&user.join("0aaa000000")), GOOD_124, GOOD_124);
    // Per machine Insiders, classic layout.
    let machine = base.join("ProgramFiles").join("Microsoft VS Code Insiders");
    write_pair(&conpty_under(&machine), GOOD_124, GOOD_124);
    // Only conpty.dll: not a pair (conpty.dll would fall back to the inbox host).
    let half = conpty_under(&base.join("ProgramFilesX86").join("cursor"));
    std::fs::create_dir_all(&half).unwrap();
    std::fs::write(half.join("conpty.dll"), GOOD_125).unwrap();
    // A WezTerm style folder is never searched.
    write_pair(&base.join("ProgramFiles").join("WezTerm"), GOOD_125, GOOD_125);

    let c = candidate_dirs(&roots_at(&base));
    let dirs: Vec<&PathBuf> = c.iter().map(|(_, d)| d).collect();
    assert_eq!(dirs.len(), 3, "{:?}", dirs);
    assert!(dirs.contains(&&conpty_under(&user.join("4fe60c8b1c"))));
    assert!(dirs.contains(&&conpty_under(&user.join("0aaa000000"))));
    assert!(dirs.contains(&&conpty_under(&machine)));
    assert!(c.iter().any(|(l, _)| *l == "VS Code Insiders"));
    let _ = std::fs::remove_dir_all(&base);
}

/// VS Code 1.149 has node-pty only in `node_modules.asar.unpacked`; its plain
/// `node_modules` holds other packages. Both the versioned and the classic
/// layout are found there, next to a pair still in `node_modules`.
#[test]
fn candidates_asar_unpacked_layout() {
    let base = scratch("unpacked");
    let user = base.join("LocalAppData").join("Programs").join("Microsoft VS Code");
    let commit = user.join("fd90a6deb0");
    write_pair(&conpty_unpacked_under(&commit), GOOD_125, GOOD_125);
    std::fs::create_dir_all(commit.join("resources").join("app").join("node_modules").join("zod")).unwrap();
    std::fs::write(commit.join("resources").join("app").join("node_modules.asar"), "packed").unwrap();
    let machine = base.join("ProgramFiles").join("Microsoft VS Code Insiders");
    write_pair(&conpty_unpacked_under(&machine), GOOD_124, GOOD_124);
    let cursor = base.join("LocalAppData").join("Programs").join("cursor");
    write_pair(&conpty_under(&cursor), GOOD_124, GOOD_124);

    let c = candidate_dirs(&roots_at(&base));
    let dirs: Vec<&PathBuf> = c.iter().map(|(_, d)| d).collect();
    assert_eq!(dirs.len(), 3, "{:?}", dirs);
    assert!(dirs.contains(&&conpty_unpacked_under(&commit)));
    assert!(dirs.contains(&&conpty_unpacked_under(&machine)));
    assert!(dirs.contains(&&conpty_under(&cursor)));

    let fake = FakeInspect::new();
    let r = resolve(&Setting::Auto, None, &roots_at(&base), &fake, MIN_VERSION);
    assert_eq!(r.dir, Some(conpty_unpacked_under(&commit)));
    assert_eq!(r.version, Some((1, 25, 2603, 3002)));
    assert!(r.reason.starts_with("auto picked VS Code OpenConsole 1.25.2603.3002 at "), "{}", r.reason);
    let _ = std::fs::remove_dir_all(&base);
}

/// An app folder with the pair in both places lists each folder once.
#[test]
fn candidates_both_node_modules_dirs() {
    let base = scratch("bothdirs");
    let app = base.join("ProgramFiles").join("Microsoft VS Code");
    write_pair(&conpty_unpacked_under(&app), GOOD_125, GOOD_125);
    write_pair(&conpty_under(&app), GOOD_124, GOOD_124);
    let c = candidate_dirs(&roots_at(&base));
    let dirs: Vec<&PathBuf> = c.iter().map(|(_, d)| d).collect();
    assert_eq!(dirs, vec![&conpty_unpacked_under(&app), &conpty_under(&app)]);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn evaluate_pair_refusals() {
    let base = scratch("eval");
    let fake = FakeInspect::new();
    let case = |name: &str, dll: &str, exe: &str| -> Result<Version, String> {
        let d = base.join(name);
        write_pair(&d, dll, exe);
        evaluate_pair(&d, &fake, MIN_VERSION).map(|p| p.version)
    };
    assert_eq!(case("good", GOOD_125, GOOD_125), Ok((1, 25, 2603, 3002)));
    let e = case("old", OLD_121, OLD_121).unwrap_err();
    assert!(e.contains("older than 1.22"), "{}", e);
    let e = case("oldexe", GOOD_125, OLD_121).unwrap_err();
    assert!(e.starts_with("OpenConsole.exe") && e.contains("older"), "{}", e);
    let e = case("unsigned", UNSIGNED, GOOD_125).unwrap_err();
    assert!(e.contains("conpty.dll signature: not signed"), "{}", e);
    let e = case("tampered", GOOD_125, TAMPERED).unwrap_err();
    assert!(e.contains("OpenConsole.exe signature: hash mismatch"), "{}", e);
    let e = case("other", OTHER_SIGNER, GOOD_125).unwrap_err();
    assert!(e.contains("Somebody Else Ltd"), "{}", e);
    let e = case("nover", "signer=Microsoft Corporation", GOOD_125).unwrap_err();
    assert!(e.contains("no file version"), "{}", e);
    let missing = base.join("missing");
    std::fs::create_dir_all(&missing).unwrap();
    std::fs::write(missing.join("conpty.dll"), GOOD_125).unwrap();
    assert_eq!(evaluate_pair(&missing, &fake, MIN_VERSION).unwrap_err(), "OpenConsole.exe missing");
    // A relative folder would depend on the server's working directory.
    assert_eq!(evaluate_pair(Path::new("good"), &fake, MIN_VERSION).unwrap_err(), "not an absolute path");
    // The test hook's raised floor refuses a 1.25 pair.
    let d = base.join("good");
    assert!(evaluate_pair(&d, &fake, (1, 26)).unwrap_err().contains("older than 1.26"));
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn auto_picks_newest_valid_pair() {
    let base = scratch("newest");
    let user = base.join("LocalAppData").join("Programs").join("Microsoft VS Code");
    write_pair(&conpty_under(&user.join("aaa")), GOOD_124, GOOD_124);
    write_pair(&conpty_under(&user.join("bbb")), GOOD_125, GOOD_125);
    write_pair(&conpty_under(&user.join("ccc")), TAMPERED, GOOD_125);
    let fake = FakeInspect::new();
    let r = resolve(&Setting::Auto, None, &roots_at(&base), &fake, MIN_VERSION);
    assert_eq!(r.dir, Some(conpty_under(&user.join("bbb"))));
    assert_eq!(r.version, Some((1, 25, 2603, 3002)));
    assert!(r.reason.starts_with("auto picked VS Code OpenConsole 1.25.2603.3002 at "), "{}", r.reason);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn auto_falls_back_with_reasons() {
    let base = scratch("fallback");
    let fake = FakeInspect::new();
    let r = resolve(&Setting::Auto, None, &roots_at(&base), &fake, MIN_VERSION);
    assert_eq!(r.dir, None);
    assert_eq!(r.reason, "auto found no conpty.dll + OpenConsole.exe pair; using inbox");

    let user = base.join("LocalAppData").join("Programs").join("Microsoft VS Code");
    write_pair(&conpty_under(&user), UNSIGNED, GOOD_125);
    write_pair(&conpty_under(&user.join("x")), OLD_121, OLD_121);
    let r = resolve(&Setting::Auto, None, &roots_at(&base), &fake, MIN_VERSION);
    assert_eq!(r.dir, None);
    assert!(r.reason.starts_with("auto refused "), "{}", r.reason);
    assert!(r.reason.contains("not signed") && r.reason.contains("older than 1.22"), "{}", r.reason);
    assert!(r.reason.ends_with("; using inbox"), "{}", r.reason);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn explicit_dir_is_checked_too() {
    let base = scratch("dir");
    let fake = FakeInspect::new();
    let good = base.join("good");
    write_pair(&good, GOOD_125, GOOD_125);
    let r = resolve(&Setting::Dir(good.clone()), None, &Roots::default(), &fake, MIN_VERSION);
    assert_eq!(r.dir, Some(good));
    let bad = base.join("bad");
    write_pair(&bad, UNSIGNED, UNSIGNED);
    let r = resolve(&Setting::Dir(bad), None, &Roots::default(), &fake, MIN_VERSION);
    assert_eq!(r.dir, None);
    assert!(r.reason.contains("refused: conpty.dll signature: not signed; using inbox"), "{}", r.reason);
    let _ = std::fs::remove_dir_all(&base);
}

/// PSMUX_CONPTY_DIR wins over every setting and is never probed here (the
/// pty crate loads it exactly as before).
#[test]
fn env_dir_wins() {
    let base = scratch("env");
    let user = base.join("LocalAppData").join("Programs").join("Microsoft VS Code");
    write_pair(&conpty_under(&user), GOOD_125, GOOD_125);
    let fake = FakeInspect::new();
    for s in [Setting::Auto, Setting::Dir(conpty_under(&user)), Setting::Inbox] {
        let r = resolve(&s, Some(Path::new("C:\\oc")), &roots_at(&base), &fake, MIN_VERSION);
        assert_eq!(r.dir, None);
        assert_eq!(r.reason, "PSMUX_CONPTY_DIR=C:\\oc chooses the host");
    }
    assert_eq!(fake.calls.get(), 0);
    let _ = std::fs::remove_dir_all(&base);
}

/// The real inspector reads a version resource and refuses an unsigned file
/// and a catalog signed system file (no embedded signature).
#[cfg(windows)]
#[test]
fn win32_inspector_basics() {
    let i = win::Win32Inspect;
    let sys = PathBuf::from(std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into())).join("System32");
    let v = i.version(&sys.join("kernel32.dll")).expect("kernel32 has a version");
    // The fixed version of a system DLL can read 6.2 to an unmanifested
    // process; the build field is the real one.
    assert!(v.2 >= 10240, "{:?}", v);
    let base = scratch("w32");
    let f = base.join("conpty.dll");
    std::fs::write(&f, b"MZ not really a PE").unwrap();
    assert_eq!(i.version(&f), None);
    let h = hold_file(&f).unwrap();
    assert!(i.signer(&f, &h).is_err());
    // A catalog signed system file has no embedded Microsoft signature the
    // check accepts.
    let k = sys.join("notepad.exe");
    if let Ok(h) = hold_file(&k) {
        assert!(i.signer(&k, &h).is_err() || i.signer(&k, &h).unwrap() == MICROSOFT_SIGNER);
    }
    let _ = std::fs::remove_dir_all(&base);
}

/// On a machine with VS Code installed, its node-pty pair passes the real
/// checks (version and Microsoft signature). Skipped where there is none.
#[cfg(windows)]
#[test]
fn win32_inspector_accepts_an_installed_vscode_pair() {
    let roots = Roots::from_env();
    let Some((_, dir)) = candidate_dirs(&roots).into_iter().next() else {
        eprintln!("no VS Code style pair on this machine; skipped");
        return;
    };
    let p = evaluate_pair(&dir, &win::Win32Inspect, MIN_VERSION).expect("installed pair passes");
    assert!((p.version.0, p.version.1) >= MIN_VERSION, "{:?}", p.version);
    assert_eq!(p.held.len(), 2);
    assert!(p.dll.ends_with("conpty.dll"), "{}", p.dll.display());
    let exe = dir.join("OpenConsole.exe");
    let h = hold_file(&exe).unwrap();
    assert_eq!(win::Win32Inspect.signer(&exe, &h).unwrap(), MICROSOFT_SIGNER);
}

/// While a pair is held, its files cannot be written, deleted or renamed,
/// and neither can any folder above them: what was verified stays what is
/// loaded (conpty.dll) and what is started for every pane (OpenConsole.exe).
#[cfg(windows)]
#[test]
fn held_pair_cannot_be_swapped() {
    let base = scratch("held");
    let app = base.join("app");
    let d = app.join("conpty");
    write_pair(&d, GOOD_125, GOOD_125);
    let fake = FakeInspect::new();
    let p = evaluate_pair(&d, &fake, MIN_VERSION).expect("fake pair passes");
    // Readable by others (the loader and CreateProcess open it for read).
    assert!(std::fs::read_to_string(d.join("OpenConsole.exe")).unwrap().contains("version="));
    assert!(std::fs::write(d.join("OpenConsole.exe"), "evil").is_err(), "write must fail while held");
    assert!(std::fs::remove_file(d.join("conpty.dll")).is_err(), "delete must fail while held");
    assert!(std::fs::rename(d.join("conpty.dll"), d.join("old.dll")).is_err(), "rename must fail while held");
    assert!(std::fs::rename(&d, base.join("moved")).is_err(), "renaming the pair folder must fail while held");
    assert!(std::fs::rename(&app, base.join("moved_app")).is_err(), "renaming a folder above must fail while held");
    // The final path names the same folder.
    assert!(p.dll.ends_with(Path::new("app").join("conpty").join("conpty.dll")), "{}", p.dll.display());
    drop(p);
    // Released: the folder can go.
    assert!(std::fs::rename(&d, base.join("moved")).is_ok());
    let _ = std::fs::remove_dir_all(&base);
}

/// A pair whose two files resolve to different folders (OpenConsole.exe a
/// symlink elsewhere) is refused: conpty.dll would start the one beside it.
#[cfg(windows)]
#[test]
fn pair_split_across_folders_is_refused() {
    let base = scratch("split");
    let d = base.join("pair");
    let other = base.join("other");
    std::fs::create_dir_all(&d).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(d.join("conpty.dll"), GOOD_125).unwrap();
    std::fs::write(other.join("OpenConsole.exe"), GOOD_125).unwrap();
    if std::os::windows::fs::symlink_file(other.join("OpenConsole.exe"), d.join("OpenConsole.exe")).is_err() {
        eprintln!("no symlink privilege; skipped");
        let _ = std::fs::remove_dir_all(&base);
        return;
    }
    let e = evaluate_pair(&d, &FakeInspect::new(), MIN_VERSION).unwrap_err();
    assert!(e.contains("different folders"), "{}", e);
    let _ = std::fs::remove_dir_all(&base);
}
