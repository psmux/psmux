// PR #1017 on the shared server: the attached client draws the prompt in vi
// command mode with the frame's `message_command_style`
// (client.rs prompt_style). run_server's frame carries it; the shared
// frame (build_frame, a copy) did not, so the client fell back to its
// default and test_pr1017_message_command_style read background 00 where
// `set -g message-command-style bg=red` wants 40.

use super::{build_frame, FrameCache};

#[test]
fn shared_frame_carries_message_command_style() {
    let mut app = crate::server::test_issue431_m4_blobs::app_with_sixel_pane();
    app.message_style = "bg=green,fg=black".to_string();
    app.message_command_style = "bg=red,fg=white".to_string();
    let mut cache = FrameCache::new();
    let mut meta_dirty = true;
    build_frame(&mut app, &mut cache, &mut meta_dirty).expect("build_frame");
    let frame: serde_json::Value = serde_json::from_str(&cache.combined_buf)
        .unwrap_or_else(|e| panic!("the shared frame is no JSON: {e}: {}", cache.combined_buf));
    assert_eq!(frame["message_style"], "bg=green,fg=black");
    assert_eq!(frame["message_command_style"], "bg=red,fg=white",
        "BUG: the shared frame has no message_command_style");
}
