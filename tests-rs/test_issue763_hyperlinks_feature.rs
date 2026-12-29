// Issue #763: whether a client writes OSC 8 hyperlinks, from its own report,
// `terminal-features` and `terminal-overrides`. That the feature, a pattern for
// another TERM, `Hls@` and an `Hls=` with no feature decide it was measured from
// tmux 3.4 under script(1); `name@` follows the `progressbar` rules, measured
// from tmux 3.8 (test_progress_bar_features.rs).

use super::*;
use crate::terminal_features::TerminalFeatures;

const TERM: &str = "xterm-256color";
const WITH: TerminalFeatures = TerminalFeatures::from_bits(0xf);
const WITHOUT: TerminalFeatures = TerminalFeatures::from_bits(0xb);

fn writes(reported: TerminalFeatures, features: &[&str], overrides: &[&str]) -> bool {
    writes_hyperlinks(reported, Some(features), overrides, TERM)
}

#[test]
fn the_default_option_leaves_the_clients_report_alone() {
    for term in [TERM, "", "vt100"] {
        assert!(writes_hyperlinks::<&str>(WITH, None, &[], term), "{term:?}");
        assert!(!writes_hyperlinks::<&str>(WITHOUT, None, &[], term), "{term:?}");
    }
    // The default is not on the frame, and means the same when it is.
    let default = crate::option_array::default_values("terminal-features");
    assert!(writes(WITH, &default, &[]));
    assert!(!writes(WITHOUT, &default, &[]));
}

#[test]
fn a_list_that_does_not_name_it_leaves_the_report_alone() {
    // Unlike progressbar, which only the option gives: replacing the list must
    // not take links from a terminal that has them.
    assert!(writes(WITH, &[], &[]));
    assert!(writes(WITH, &["xterm*:title"], &[]));
    assert!(!writes(WITHOUT, &["xterm*:title"], &[]));
}

#[test]
fn the_option_adds_and_removes_it() {
    assert!(writes(WITHOUT, &["*:hyperlinks"], &[]));
    assert!(writes(WITHOUT, &["xterm*:RGB:HyperLinks"], &[]));
    assert!(!writes(WITH, &["*:hyperlinks@"], &[]));
    assert!(!writes(WITH, &["*:hyperlinks@", "*:hyperlinks"], &[]));
    assert!(!writes(WITH, &["*:hyperlinks", "*:hyperlinks@"], &[]));
    // Another TERM, and a name tmux does not know, reach nothing.
    assert!(!writes(WITHOUT, &["vt100:hyperlinks"], &[]));
    assert!(writes(WITH, &["vt100:hyperlinks@"], &[]));
    assert!(!writes(WITHOUT, &["*:bogus:hyperlinks"], &[]));
}

#[test]
fn hls_applies_after_the_feature() {
    let hls = r"*:Hls=\E]8;%?%p1%l%tid=%p1%s%;;%p2%s\E\\";
    assert!(!writes(WITH, &[], &["*:Hls@"]));
    assert!(!writes(WITH, &[], &["*:Hls="]));
    assert!(!writes(WITH, &["*:hyperlinks"], &["*:Hls@"]));
    assert!(writes(WITH, &[], &["vt100:Hls@"]));
    assert!(writes(WITHOUT, &[], &[hls]));
    assert!(writes(WITH, &["*:hyperlinks@"], &[hls]));
    assert!(writes(WITHOUT, &[], &["*:Hls@", hls]));
    assert!(!writes(WITHOUT, &[], &[hls, "*:Hls@"]));
    // Another capability says nothing about links.
    assert!(writes(WITH, &[], &["*:Spb@:smcup@"]));
}

#[test]
fn each_feature_is_removed_on_its_own() {
    let both = |entries: &[&str]| TerminalFeatures::from_bits(0xf).with_option(entries, TERM).to_string();
    assert_eq!(both(&["*:hyperlinks@:progressbar"]), "256,RGB,title,progressbar");
    assert_eq!(both(&["*:progressbar@", "*:hyperlinks:progressbar"]), "256,RGB,hyperlinks,title");
    // Nothing psmux writes depends on these yet, so the report stands.
    assert_eq!(both(&["*:RGB@:title@:256@"]), "256,RGB,hyperlinks,title");
    // A bit psmux has no name for is kept.
    let unknown = TerminalFeatures::from_bits(1u64 << 63);
    assert_eq!(unknown.with_option(["*:hyperlinks"], TERM).bits(), (1u64 << 63) | TerminalFeatures::HYPERLINKS.bits());
}
