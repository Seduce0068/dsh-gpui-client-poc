use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use agent_client_protocol::v1::schema::{
    ContentBlock, SessionId, SessionNotification, SessionUpdate,
};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

/// One independent transcript per ACP session, plus connection-level status.
///
/// A single ACP connection can deliver `session/update` notifications for more
/// than one `sessionId`. A shared `Vec<String>` lets those sessions splice their
/// text into one answer, so each session owns its own vector keyed by
/// `SessionId`. `status` stays global on purpose: runtime/spawn/turn errors are
/// connection-scoped and are not the text of any one session.
#[derive(Default)]
pub(super) struct StreamBuffer {
    pub(super) sessions: HashMap<SessionId, Vec<String>>,
    pub(super) status: String,
}

impl StreamBuffer {
    /// Append a rendered line to exactly one session's transcript.
    pub(super) fn append_update(&mut self, session_id: &SessionId, line: String) {
        self.sessions
            .entry(session_id.clone())
            .or_default()
            .push(line);
    }

    /// Verbatim transcript of one session: no separator is inserted between its
    /// chunks, preserving the legacy rendering of agent message chunks.
    pub(super) fn session_transcript(&self, session_id: &SessionId) -> String {
        self.sessions
            .get(session_id)
            .map(|chunks| chunks.concat())
            .unwrap_or_default()
    }

    /// Render every session into the panel's single text area. With one session
    /// this is the legacy byte-for-byte join; with several, stable labelled
    /// sections keep their text from reading as one continuous answer.
    pub(super) fn render_transcript(&self) -> String {
        if self.sessions.len() <= 1 {
            return self
                .sessions
                .keys()
                .next()
                .map(|session_id| self.session_transcript(session_id))
                .unwrap_or_default();
        }

        let mut sessions: Vec<_> = self.sessions.iter().collect();
        sessions.sort_by_key(|(session_id, _)| session_id.to_string());
        let mut rendered = String::new();
        for (session_id, chunks) in sessions {
            rendered.push_str(&format!("\n[session {session_id}]\n"));
            rendered.push_str(&chunks.concat());
        }
        rendered
    }
}

/// Turn one `session/update` into a line for the shared transcript.
///
/// `AgentMessageChunk(Text)` deliberately keeps the legacy behaviour: the bare
/// text is returned and concatenated without a separator, so the agent's answer
/// is unchanged. Every other variant gets a leading/trailing newline so its
/// marker cannot be spliced into the middle of a word. Variants not handled
/// explicitly below (for example `usage_update`, which has a typed v1 variant
/// in agent-client-protocol 5.7.0 but is not rendered here) get an explicit
/// ignore reason instead of being silently dropped.
pub(super) fn render_update_line(update: &SessionUpdate) -> String {
    match update {
        SessionUpdate::AgentMessageChunk(chunk) => match &chunk.content {
            ContentBlock::Text(text) => text.text.clone(),
            other => ignored_content("AgentMessageChunk", other),
        },
        SessionUpdate::AgentThoughtChunk(chunk) => match &chunk.content {
            ContentBlock::Text(text) => {
                let thought = &text.text;
                format!("\n[thought] {thought}\n")
            }
            other => ignored_content("AgentThoughtChunk", other),
        },
        SessionUpdate::ToolCall(call) => {
            let id = &call.tool_call_id;
            let title = &call.title;
            let status = call.status;
            format!("\n[tool_call id={id}] {title} (status={status:?})\n")
        }
        SessionUpdate::ToolCallUpdate(update) => {
            let id = &update.tool_call_id;
            let status = match update.fields.status {
                Some(status) => format!("{status:?}"),
                None => "(unchanged)".to_owned(),
            };
            let title = update.fields.title.as_deref().unwrap_or("(unchanged)");
            format!("\n[tool_call_update id={id}] status={status} title={title}\n")
        }
        SessionUpdate::ConfigOptionUpdate(update) => {
            let names = update
                .config_options
                .iter()
                .map(|option| option.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let names = if names.is_empty() { "(none)" } else { &names };
            format!("\n[config_option_update] {names}\n")
        }
        other => {
            let kind = update_kind(other);
            format!(
                "\n[ignored sessionUpdate={kind}] not rendered in this build (unsupported or unstable variant)\n"
            )
        }
    }
}

/// Extract the wire-level `sessionUpdate` tag without depending on a variant
/// being available in this crate's feature set.
fn update_kind(update: &SessionUpdate) -> String {
    tag_from_json(serde_json::to_value(update), "sessionUpdate")
}

/// Extract the wire-level `type` tag of a content block.
fn content_kind(content: &ContentBlock) -> String {
    tag_from_json(serde_json::to_value(content), "type")
}

/// Render the wire tag for `key`. Unknown or non-string tags become
/// `<unknown>`; a serialization failure becomes `<unserializable: {key}>`
/// (swarm review R20-DUAL5-01).
fn tag_from_json(
    value: std::result::Result<serde_json::Value, serde_json::Error>,
    key: &str,
) -> String {
    match value {
        Ok(json) => json
            .get(key)
            .and_then(|tag| tag.as_str())
            .map(str::to_owned)
            .unwrap_or_else(|| "<unknown>".to_owned()),
        Err(error) => {
            // Keep the serialization failure visible instead of silently
            // hiding a cordis-rs payload mismatch (swarm review round 283).
            eprintln!("cannot serialize {key} for display: {error}");
            format!("<unserializable: {key}>")
        }
    }
}

fn ignored_content(update: &str, content: &ContentBlock) -> String {
    let kind = content_kind(content);
    format!("\n[ignored {update} content={kind}] only Text content is rendered in this build\n")
}

pub(super) fn lock_buffer(buffer: &Mutex<StreamBuffer>) -> MutexGuard<'_, StreamBuffer> {
    buffer
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Route one ACP notification into its own session's transcript.
///
/// `SessionNotification::session_id` is the routing key; the rendered line is
/// unchanged. Kept out of the callback so the routing is regression-testable
/// without opening a real ACP connection.
pub(super) fn record_notification(
    buffer: &Mutex<StreamBuffer>,
    notification: &SessionNotification,
) {
    let line = render_update_line(&notification.update);
    if line.is_empty() {
        return;
    }
    lock_buffer(buffer).append_update(&notification.session_id, line);
}

/// Wake-up and completion channel shared by the ACP producer thread and the
/// GPUI repaint task.
///
/// * `wake` replaces the old 100 ms poll: every buffer mutation calls
///   `notify_one`, so the repaint task runs exactly when new text exists.
/// * `done` is the completion notification tied to window lifecycle. Closing
///   the window cancels it, ending the detached task. The task keeps only a
///   `WeakEntity`, so neither the view nor the task is leaked.
#[derive(Clone)]
pub(super) struct StreamSignal {
    wake: Arc<Notify>,
    pub(super) done: CancellationToken,
}

impl Default for StreamSignal {
    fn default() -> Self {
        Self {
            wake: Arc::new(Notify::new()),
            done: CancellationToken::new(),
        }
    }
}

impl StreamSignal {
    /// Signal that the shared buffer changed and the view should repaint.
    pub(super) fn changed(&self) {
        self.wake.notify_one();
    }

    /// Signal completion from the window-close lifecycle hook. Idempotent.
    pub(super) fn complete(&self) {
        self.done.cancel();
    }
}

/// Repaint on every buffer change until the owning window completes us.
///
/// Deliberately free of GPUI types so the wake/cancel contract is regression
/// testable with a plain tokio runtime. `on_change` returns `false` when its
/// weak target no longer resolves; that also ends the pump so a released view
/// can never strand a live task.
pub(super) async fn run_stream_pump(signal: &StreamSignal, mut on_change: impl FnMut() -> bool) {
    let wake = signal.wake.clone();
    let done = signal.done.clone();
    loop {
        tokio::select! {
            _ = wake.notified() => {
                if !on_change() {
                    break;
                }
            }
            _ = done.cancelled() => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use agent_client_protocol::v1::schema::{
        ConfigOptionUpdate, ContentChunk, TextContent, ToolCall, ToolCallStatus, ToolCallUpdate,
        ToolCallUpdateFields,
    };

    use super::*;

    #[test]
    fn lock_buffer_recovers_after_poison() {
        let buffer = Arc::new(Mutex::new(StreamBuffer {
            status: "initial".to_string(),
            sessions: HashMap::new(),
        }));
        let poisoned = buffer.clone();
        let _ = std::thread::spawn(move || {
            let _guard = poisoned.lock().unwrap();
            panic!("intentional poison");
        })
        .join();
        assert_eq!(lock_buffer(&buffer).status, "initial");
    }

    fn text_chunk(text: &str) -> ContentChunk {
        ContentChunk::new(ContentBlock::Text(TextContent::new(text.to_string())))
    }

    #[test]
    fn agent_message_chunk_text_is_verbatim() {
        let update = SessionUpdate::AgentMessageChunk(text_chunk("Hello "));
        assert_eq!(render_update_line(&update), "Hello ");
    }

    /// The legacy `chunks.join("")` rendering must stay byte-for-byte identical
    /// for ordinary agent message chunks. The panel still renders one plain-text
    /// `SharedString` child, so its DOM/aria shape is left untouched.
    #[test]
    fn agent_message_chunk_join_is_unchanged() {
        let mut chunks = Vec::new();
        for update in [
            SessionUpdate::AgentMessageChunk(text_chunk("Hello ")),
            SessionUpdate::AgentMessageChunk(text_chunk("world")),
        ] {
            chunks.push(render_update_line(&update));
        }
        assert_eq!(chunks.join(""), "Hello world");
    }

    #[test]
    fn agent_thought_chunk_is_rendered() {
        let update = SessionUpdate::AgentThoughtChunk(text_chunk("need to check the tool"));
        let line = render_update_line(&update);
        assert!(line.contains("[thought] need to check the tool"), "{line}");
        assert!(line.starts_with('\n') && line.ends_with('\n'), "{line}");
    }

    #[test]
    fn tool_call_is_rendered() {
        let call = ToolCall::new("call-1", "read file").status(ToolCallStatus::InProgress);
        let line = render_update_line(&SessionUpdate::ToolCall(call));
        assert!(line.contains("[tool_call id=call-1] read file"), "{line}");
        assert!(line.contains("InProgress"), "{line}");
    }

    #[test]
    fn tool_call_update_is_rendered() {
        let fields = ToolCallUpdateFields::new()
            .status(Some(ToolCallStatus::Completed))
            .title(Some("read file".to_owned()));
        let update = SessionUpdate::ToolCallUpdate(ToolCallUpdate::new("call-1", fields));
        let line = render_update_line(&update);
        assert!(line.contains("[tool_call_update id=call-1]"), "{line}");
        assert!(line.contains("status=Completed"), "{line}");
        assert!(line.contains("title=read file"), "{line}");
    }

    #[test]
    fn tag_from_json_renders_unknown_tags() {
        // A missing tag and a non-string tag both render as `<unknown>`
        // (swarm review R20-DUAL5-01).
        assert_eq!(
            super::tag_from_json(Ok(serde_json::json!({})), "sessionUpdate"),
            "<unknown>"
        );
        assert_eq!(
            super::tag_from_json(Ok(serde_json::json!({ "type": 42 })), "type"),
            "<unknown>"
        );
    }

    #[test]
    fn tag_from_json_reports_serialization_failure() {
        // A normal value still returns its tag.
        let ok = serde_json::json!({ "sessionUpdate": "foo" });
        assert_eq!(super::tag_from_json(Ok(ok), "sessionUpdate"), "foo");
        // A serialization error is no longer hidden as "<unknown>".
        let err = serde_json::from_str::<serde_json::Value>("not json").unwrap_err();
        let tag = super::tag_from_json(Err(err), "sessionUpdate");
        assert!(tag.contains("unserializable"), "{tag}");
    }

    #[test]
    fn config_option_update_is_rendered() {
        let update = SessionUpdate::ConfigOptionUpdate(ConfigOptionUpdate::new(Vec::new()));
        let line = render_update_line(&update);
        assert!(line.contains("[config_option_update] (none)"), "{line}");
    }

    /// Variants that are not rendered explicitly (such as `usage_update`,
    /// which has a typed v1 variant in agent-client-protocol 5.7.0 but no
    /// rendering arm here) go through the wildcard arm.
    /// `UserMessageChunk` exercises that same arm using a variant that does
    /// exist in this build.
    #[test]
    fn unknown_update_variant_has_explicit_ignore_reason() {
        let update = SessionUpdate::UserMessageChunk(text_chunk("echo"));
        let line = render_update_line(&update);
        assert!(line.contains("sessionUpdate=user_message_chunk"), "{line}");
        assert!(line.contains("not rendered in this build"), "{line}");
    }

    #[test]
    fn non_text_content_has_explicit_ignore_reason() {
        let content: ContentBlock = serde_json::from_value(serde_json::json!({
            "type": "image",
            "data": "AAAA",
            "mimeType": "image/png",
        }))
        .expect("image content block should decode");
        let update = SessionUpdate::AgentMessageChunk(ContentChunk::new(content));
        let line = render_update_line(&update);
        assert!(
            line.contains("ignored AgentMessageChunk content=image"),
            "{line}"
        );
    }

    fn session(id: &str) -> SessionId {
        SessionId::new(id)
    }

    fn notification(session_id: &str, update: SessionUpdate) -> SessionNotification {
        SessionNotification::new(session(session_id), update)
    }

    /// Regression: notifications for two sessions arriving over one connection
    /// must never splice into a single transcript. This drives the same
    /// `record_notification` path that `spawn_acp` uses, including the
    /// `session_id` routing key.
    #[test]
    fn concurrent_sessions_do_not_share_a_transcript() {
        let buffer = Arc::new(Mutex::new(StreamBuffer::default()));

        record_notification(
            &buffer,
            &notification(
                "session-a",
                SessionUpdate::AgentMessageChunk(text_chunk("Hello from A: ")),
            ),
        );
        record_notification(
            &buffer,
            &notification(
                "session-b",
                SessionUpdate::AgentMessageChunk(text_chunk("Bonjour from B")),
            ),
        );
        record_notification(
            &buffer,
            &notification(
                "session-a",
                SessionUpdate::AgentMessageChunk(text_chunk("done")),
            ),
        );

        let guard = buffer.lock().expect("stream buffer poisoned");
        assert_eq!(guard.sessions.len(), 2);
        let a = guard.session_transcript(&session("session-a"));
        let b = guard.session_transcript(&session("session-b"));
        assert_eq!(a, "Hello from A: done");
        assert_eq!(b, "Bonjour from B");
        assert!(!a.contains("Bonjour"), "{a}");
        assert!(!b.contains("Hello") && !b.contains("done"), "{b}");
    }

    /// One session still renders exactly as before: the plain chunks are joined
    /// with no marker or separator inserted.
    #[test]
    fn single_session_render_is_legacy_verbatim_join() {
        let mut buffer = StreamBuffer::default();
        buffer.append_update(&session("solo"), "Hello ".to_owned());
        buffer.append_update(&session("solo"), "world".to_owned());
        assert_eq!(buffer.render_transcript(), "Hello world");
    }

    #[test]
    fn empty_buffer_renders_empty_transcript() {
        assert_eq!(StreamBuffer::default().render_transcript(), "");
    }

    /// Multi-session rendering uses a stable order so the text area is
    /// deterministic even though `HashMap` iteration is not.
    #[test]
    fn multiple_sessions_render_with_stable_labelled_sections() {
        let mut buffer = StreamBuffer::default();
        buffer.append_update(&session("zeta"), "Z".to_owned());
        buffer.append_update(&session("alpha"), "A".to_owned());

        let rendered = buffer.render_transcript();
        let alpha = rendered
            .find("[session alpha]")
            .expect("alpha session label missing");
        let zeta = rendered
            .find("[session zeta]")
            .expect("zeta session label missing");
        assert!(alpha < zeta, "{rendered}");
        assert!(
            rendered.contains('A') && rendered.contains('Z'),
            "{rendered}"
        );
    }

    /// An update that renders to nothing must not create an empty session.
    #[test]
    fn empty_rendered_line_does_not_create_session() {
        let buffer = Arc::new(Mutex::new(StreamBuffer::default()));
        record_notification(
            &buffer,
            &notification("silent", SessionUpdate::AgentMessageChunk(text_chunk(""))),
        );
        assert!(
            buffer
                .lock()
                .expect("stream buffer poisoned")
                .sessions
                .is_empty()
        );
    }

    /// Regression: a buffer change wakes the repaint closure without any timer,
    /// and the window-close completion ends the detached pump. Together these
    /// replace the old 100 ms infinite poll that leaked a strong `Entity`.
    #[tokio::test]
    async fn pump_repaints_on_change_and_stops_on_completion() {
        let signal = StreamSignal::default();
        let repaints = Arc::new(AtomicUsize::new(0));

        let pump_signal = signal.clone();
        let pump_repaints = repaints.clone();
        let pump = tokio::spawn(async move {
            run_stream_pump(&pump_signal, || {
                pump_repaints.fetch_add(1, Ordering::SeqCst);
                true
            })
            .await;
        });

        // Producer-side changes collapse into at least one repaint; no clock is
        // involved, so this can only happen through `Notify::notify_one`.
        signal.changed();
        signal.changed();
        // Wait for at least one repaint instead of sleeping a fixed 20 ms: the
        // pump is notification-driven, so yielding lets it run immediately while
        // the timeout only bounds a genuinely stalled pump.
        let repaints_seen = tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if repaints.load(Ordering::SeqCst) >= 1 {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await;
        assert!(repaints_seen.is_ok(), "pump must repaint after a change");
        assert!(repaints.load(Ordering::SeqCst) >= 1);

        // Simulate the window-close hook firing.
        signal.complete();
        tokio::time::timeout(Duration::from_secs(1), pump)
            .await
            .expect("pump must terminate when the window completes it")
            .expect("pump task must not panic");
    }

    /// The completion notification is idempotent (several lifecycle hooks may
    /// fire) and must not itself count as a buffer-change wake-up.
    #[test]
    fn completion_is_idempotent_and_independent_of_change() {
        let signal = StreamSignal::default();
        assert!(!signal.done.is_cancelled());
        signal.complete();
        signal.complete();
        assert!(signal.done.is_cancelled());
    }

    /// A pump started after the window already completed exits immediately, so
    /// a late-scheduled task cannot outlive its window.
    #[tokio::test]
    async fn pump_started_after_completion_exits_immediately() {
        let signal = StreamSignal::default();
        signal.complete();
        tokio::time::timeout(Duration::from_secs(1), run_stream_pump(&signal, || true))
            .await
            .expect("pump should return immediately when already completed");
    }

    /// When the weak target no longer resolves (`on_change` returns `false`),
    /// the pump stops on its own instead of spinning on further notifications.
    #[tokio::test]
    async fn pump_stops_when_weak_target_is_gone() {
        let signal = StreamSignal::default();
        let pump_signal = signal.clone();
        let pump = tokio::spawn(async move { run_stream_pump(&pump_signal, || false).await });

        signal.changed();
        tokio::time::timeout(Duration::from_secs(1), pump)
            .await
            .expect("pump must stop when its weak target no longer resolves")
            .expect("pump task must not panic");
    }
}
