// #() commands reach cmd.exe as `/S /C "<cmd>"` written verbatim, as pane
// commands do. Passed as an ordinary argument they got `\"` escapes that cmd
// reads literally.
use super::*;

#[cfg(windows)]
fn run(cmd: &str) -> String {
    let out = format_job_command(cmd).output().expect("spawn cmd");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[cfg(windows)]
#[test]
fn quotes_in_a_job_command_reach_cmd_unescaped() {
    assert_eq!(run(r#"echo "a b""#), r#""a b""#);
}

#[cfg(windows)]
#[test]
fn nested_cmd_c_leaves_no_stray_quote() {
    assert_eq!(run("cmd /c echo a b"), "a b");
}

#[cfg(windows)]
#[test]
fn quoted_program_path_runs() {
    assert_eq!(run(r#""C:\Windows\System32\cmd.exe" /c echo q"#), "q");
}

#[cfg(windows)]
#[test]
fn pipes_and_redirects_still_work() {
    assert_eq!(run("echo x|findstr x"), "x");
    assert_eq!(run("echo y 2>nul"), "y");
}
