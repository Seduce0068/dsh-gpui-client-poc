//! Golden semantic UI snapshot tests for `acp_stream_ui`.

use std::collections::HashMap;
use std::sync::Mutex;

use agent_client_protocol::v1::schema::{
    ConfigOptionUpdate, ContentBlock, ContentChunk, SessionId, SessionNotification, SessionUpdate,
    TextContent, ToolCall, ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields,
};

use super::stream::{StreamBuffer, lock_buffer, record_notification};
use super::ui_snapshot::{assert_semantic_snapshot, capture_stream_panel_snapshot};

fn text_chunk(text: &str) -> ContentChunk {
    ContentChunk::new(ContentBlock::Text(TextContent::new(text.to_string())))
}

#[test]
fn semantic_snapshot_single_session_tool_and_thought_stream() {
    let buffer = Mutex::new(StreamBuffer {
        status: "streaming from dsh --profile acp".to_string(),
        sessions: HashMap::new(),
    });
    let session = SessionId::new("session-1");
    for update in [
        SessionUpdate::AgentThoughtChunk(text_chunk("checking repository layout")),
        SessionUpdate::ToolCall(
            ToolCall::new("call-1", "read Cargo.toml").status(ToolCallStatus::InProgress),
        ),
        SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
            "call-1",
            ToolCallUpdateFields::new()
                .status(Some(ToolCallStatus::Completed))
                .title(Some("read Cargo.toml".to_owned())),
        )),
        SessionUpdate::ConfigOptionUpdate(ConfigOptionUpdate::new(Vec::new())),
        SessionUpdate::AgentMessageChunk(text_chunk("This crate is a GPUI ")),
        SessionUpdate::AgentMessageChunk(text_chunk("ACP client PoC.")),
    ] {
        record_notification(&buffer, &SessionNotification::new(session.clone(), update));
    }

    let guard = lock_buffer(&buffer);
    let yaml = capture_stream_panel_snapshot(&[], None, &guard, true, "");
    assert_semantic_snapshot("acp_single_session_stream", &yaml);
}

#[test]
fn semantic_snapshot_multi_session_interleaved_and_window_error() {
    let buffer = Mutex::new(StreamBuffer {
        status: "acp turn failed: balance exhausted".to_string(),
        sessions: HashMap::new(),
    });
    let session_b = SessionId::new("session-b");
    let session_a = SessionId::new("session-a");

    record_notification(
        &buffer,
        &SessionNotification::new(
            session_b.clone(),
            SessionUpdate::AgentMessageChunk(text_chunk("beta-1 ")),
        ),
    );
    record_notification(
        &buffer,
        &SessionNotification::new(
            session_a.clone(),
            SessionUpdate::AgentMessageChunk(text_chunk("alpha-1 ")),
        ),
    );
    record_notification(
        &buffer,
        &SessionNotification::new(
            session_b,
            SessionUpdate::AgentMessageChunk(text_chunk("beta-2")),
        ),
    );
    record_notification(
        &buffer,
        &SessionNotification::new(
            session_a,
            SessionUpdate::AgentMessageChunk(text_chunk("alpha-2")),
        ),
    );

    let args = vec!["Summarize".to_string(), "recent\tchanges".to_string()];
    let guard = lock_buffer(&buffer);
    let yaml = capture_stream_panel_snapshot(&args, None, &guard, false, "display unavailable");
    assert_semantic_snapshot("acp_multi_session_stream", &yaml);
}

#[test]
fn semantic_snapshot_detects_session_isolation_and_status_regressions() {
    let empty = StreamBuffer {
        status: "connecting to dsh --profile acp…".to_string(),
        sessions: HashMap::new(),
    };
    let snap_waiting = capture_stream_panel_snapshot(&[], None, &empty, true, "");
    assert!(
        snap_waiting.contains("(waiting for first chunk…)"),
        "empty transcript must render waiting placeholder:\n{snap_waiting}"
    );

    let mut active = StreamBuffer {
        status: "streaming".to_string(),
        sessions: HashMap::new(),
    };
    active.append_update(&SessionId::new("s1"), "hello".to_string());
    let snap_single = capture_stream_panel_snapshot(&[], None, &active, true, "");
    assert_ne!(snap_waiting, snap_single);
    assert!(
        !snap_single.contains("[session s1]"),
        "single session must stay verbatim without section header:\n{snap_single}"
    );

    active.append_update(&SessionId::new("s2"), "world".to_string());
    let snap_multi = capture_stream_panel_snapshot(&[], None, &active, true, "");
    assert_ne!(snap_single, snap_multi);
    assert!(
        snap_multi.contains("[session s1]") && snap_multi.contains("[session s2]"),
        "multi-session buffer must render isolated headers:\n{snap_multi}"
    );
}
