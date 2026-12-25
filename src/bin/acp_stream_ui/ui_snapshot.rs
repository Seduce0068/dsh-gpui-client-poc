//! Zero-dependency semantic UI snapshot harness for `acp_stream_ui`.
//!
//! Captures the rendered state of `StreamPanel` (prompt resolution, window
//! lifecycle log line, connection status, per-session chunk counts, and
//! rendered transcript) into deterministic YAML without opening a GPUI window.

use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;

use super::stream::StreamBuffer;
use super::{resolve_prompt, window_log_line};

fn yaml_quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub(super) fn capture_stream_panel_snapshot(
    args: &[String],
    env_prompt: Option<&str>,
    buffer: &StreamBuffer,
    window_opened: bool,
    window_detail: &str,
) -> String {
    let prompt = resolve_prompt(args, env_prompt);
    let window_log = window_log_line(window_opened, window_detail);
    let raw_transcript = buffer.render_transcript();
    let display_transcript = if raw_transcript.is_empty() {
        "(waiting for first chunk…)".to_string()
    } else {
        raw_transcript
    };

    let mut sessions: Vec<_> = buffer
        .sessions
        .iter()
        .map(|(id, chunks)| (id.to_string(), chunks.len()))
        .collect();
    sessions.sort_by(|a, b| a.0.cmp(&b.0));

    let mut out = String::new();
    let _ = writeln!(
        out,
        "title: {}",
        yaml_quote("cordis-rs × GPUI — ACP live stream")
    );
    let _ = writeln!(out, "prompt: {}", yaml_quote(&prompt));
    let _ = writeln!(out, "window_log: {}", yaml_quote(&window_log));
    let _ = writeln!(out, "status: {}", yaml_quote(&buffer.status));
    let _ = writeln!(out, "session_count: {}", sessions.len());
    if sessions.is_empty() {
        let _ = writeln!(out, "sessions: []");
    } else {
        let _ = writeln!(out, "sessions:");
        for (id, chunk_count) in sessions {
            let _ = writeln!(out, "  - id: {}", yaml_quote(&id));
            let _ = writeln!(out, "    chunk_count: {chunk_count}");
        }
    }
    let _ = writeln!(out, "transcript: {}", yaml_quote(&display_transcript));
    out
}

fn snapshot_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("snapshots")
        .join(format!("{name}.snap.yaml"))
}

pub(super) fn assert_semantic_snapshot(name: &str, actual: &str) {
    let path = snapshot_path(name);
    if std::env::var("UPDATE_SNAPSHOTS").ok().as_deref() == Some("1") {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create snapshot directory");
        }
        fs::write(&path, actual).expect("write golden snapshot");
        return;
    }

    let expected = fs::read_to_string(&path).unwrap_or_else(|err| {
        panic!(
            "missing golden snapshot {} ({err}); run with UPDATE_SNAPSHOTS=1 to generate",
            path.display()
        )
    });
    assert_eq!(
        actual, expected,
        "semantic UI snapshot mismatch for {name} (run with UPDATE_SNAPSHOTS=1 to update)"
    );
}
