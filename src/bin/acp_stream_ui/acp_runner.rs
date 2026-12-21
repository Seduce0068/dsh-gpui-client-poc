use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::{
    ContentBlock, InitializeRequest, NewSessionRequest, PromptRequest, SessionNotification,
    TextContent,
};
use agent_client_protocol::{Agent, ByteStreams, Client, ConnectTo, v1::ConnectionTo};
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};
use tokio_util::sync::CancellationToken;

use super::acp_launch::{
    DshCorrelation, dsh_command_parts, redact_secrets, scrub_child_env, spawn_stderr_capture,
};
use super::stream::{StreamBuffer, StreamSignal, lock_buffer, record_notification};

/// Stable prefixes for ACP startup failures. Centralising them lets the
/// mapping be tested without spawning the external `dsh` process (swarm
/// review R17-DUAL2-01).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StartupErrorKind {
    Runtime,
    Resolution,
    Spawn,
    NoStdio,
}

impl StartupErrorKind {
    pub(super) fn prefix(self) -> &'static str {
        match self {
            Self::Runtime => "runtime error",
            Self::Resolution => "dsh resolution error",
            Self::Spawn => "spawn error",
            Self::NoStdio => "no stdio",
        }
    }

    pub(super) fn message(self, detail: &str) -> String {
        if detail.is_empty() {
            self.prefix().to_string()
        } else {
            format!("{}: {}", self.prefix(), redact_secrets(detail))
        }
    }
}

/// Run one ACP turn on a transport that is independent of `dsh` itself.
///
/// `done` is the very token `StreamSignal::complete()` cancels from
/// `on_window_closed`. `biased` keeps cancellation ahead of ACP work when both
/// are ready at once (e.g. the window closed before the turn started), so a
/// closed window can never leave an in-flight `connect_with`/`prompt` behind.
/// Turn errors are masked by `redact_secrets` before they reach `status`, so a
/// credential echoed in an ACP error cannot leak into the GPUI status label.
pub(super) async fn run_acp_turn(
    transport: impl ConnectTo<Client> + 'static,
    cwd: PathBuf,
    prompt: String,
    buffer: &Arc<Mutex<StreamBuffer>>,
    signal: &StreamSignal,
    correlation: &DshCorrelation,
    done: &CancellationToken,
) -> String {
    let notified = buffer.clone();
    let notified_signal = signal.clone();
    let handshake_correlation = correlation.clone();

    let connect = Client
        .v1()
        .name("cordis-acp-stream-ui")
        .on_receive_notification(
            move |notification: SessionNotification, _cx| {
                let notified = notified.clone();
                let signal = notified_signal.clone();
                async move {
                    record_notification(&notified, &notification);
                    signal.changed();
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_with(
            transport,
            move |connection: ConnectionTo<Agent>| async move {
                connection
                    .send_request(InitializeRequest::new(ProtocolVersion::V1))
                    .block_task()
                    .await?;
                let session = connection
                    .send_request(NewSessionRequest::new(cwd))
                    .block_task()
                    .await?;
                handshake_correlation.set_session_id(session.session_id.to_string());
                let response = connection
                    .send_request(PromptRequest::new(
                        session.session_id,
                        vec![ContentBlock::Text(TextContent::new(prompt))],
                    ))
                    .block_task()
                    .await?;
                Ok(format!("{:?}", response.stop_reason))
            },
        );

    tokio::select! {
        biased;
        _ = done.cancelled() => {
            "cancelled: window closed".to_string()
        }
        result = connect => {
            match result {
                Ok(reason) => format!("turn finished: {reason}"),
                Err(error) => format!("turn error: {}", redact_secrets(&error.to_string())),
            }
        }
    }
}

/// Spawn the ACP producer thread.
///
/// `done` is the completion token owned by `StreamSignal`; closing the window
/// cancels it, ending both the repaint pump and this producer's turn. The child
/// is always killed and reaped after the turn (or its cancellation) and the
/// stderr drain is joined before its lines are flushed.
///
/// The `JoinHandle` is returned so `main` can join the producer after
/// `Application::run` returns; otherwise the process could exit before
/// kill + wait finished and leave the dsh child behind.
pub(super) fn spawn_acp(
    buffer: Arc<Mutex<StreamBuffer>>,
    signal: StreamSignal,
    prompt: String,
    done: CancellationToken,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(error) => {
                lock_buffer(&buffer).status = StartupErrorKind::Runtime.message(&error.to_string());
                signal.changed();
                return;
            }
        };
        runtime.block_on(async move {
            let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));

            let (dsh_path, child_path) = match dsh_command_parts() {
                Ok(parts) => parts,
                Err(error) => {
                    lock_buffer(&buffer).status =
                        StartupErrorKind::Resolution.message(&error.to_string());
                    signal.changed();
                    return;
                }
            };
            let mut cmd = tokio::process::Command::new(&dsh_path);
            cmd.env("PATH", child_path);
            scrub_child_env(&mut cmd);
            cmd.args(["--profile", "acp"])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
            let mut child = match cmd.spawn() {
                Ok(child) => child,
                Err(error) => {
                    lock_buffer(&buffer).status =
                        StartupErrorKind::Spawn.message(&error.to_string());
                    signal.changed();
                    return;
                }
            };

            // Capture stderr before any fallible stdio/ACP work. `child.id()`
            // is always Some after a successful spawn; the fallback keeps the
            // correlation total instead of another early-return leak path.
            let correlation = DshCorrelation::new(child.id().unwrap_or(0));
            let capture = child
                .stderr
                .take()
                .map(|stderr| spawn_stderr_capture(stderr, correlation.clone()));

            let stdin = child.stdin.take();
            let stdout = child.stdout.take();
            let status = match (stdin, stdout) {
                (Some(stdin), Some(stdout)) => {
                    let transport = ByteStreams::new(stdin.compat_write(), stdout.compat());
                    run_acp_turn(
                        transport,
                        cwd,
                        prompt,
                        &buffer,
                        &signal,
                        &correlation,
                        &done,
                    )
                    .await
                }
                _ => StartupErrorKind::NoStdio.message(""),
            };
            lock_buffer(&buffer).status = status;
            signal.changed();

            // Guaranteed teardown on completion, error, and window-close
            // cancellation alike: kill + reap so no dsh child is left behind,
            // then join the stderr drain before rendering its lines.
            let _ = child.kill().await;
            let _ = child.wait().await;
            if let Some(capture) = capture {
                let _ = capture.await;
            }
            correlation.flush();
        });
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn startup_error_prefixes_are_stable() {
        use StartupErrorKind::*;
        assert_eq!(Runtime.prefix(), "runtime error");
        assert_eq!(Resolution.prefix(), "dsh resolution error");
        assert_eq!(Spawn.prefix(), "spawn error");
        assert_eq!(NoStdio.prefix(), "no stdio");
        assert_eq!(Spawn.message("boom"), "spawn error: boom");
        assert_eq!(NoStdio.message(""), "no stdio");
    }

    #[test]
    fn startup_error_message_redacts_secrets() {
        let msg = StartupErrorKind::Spawn.message(
            r#"exec failed: {"api_key":"sk-leaked-startup","url":"https://u1:p1@proxy.example/v1"}"#,
        );
        assert!(msg.starts_with("spawn error: "), "{msg}");
        assert!(!msg.contains("sk-leaked-startup"), "{msg}");
        assert!(!msg.contains("u1:p1"), "{msg}");
        assert!(msg.contains("[REDACTED]"), "{msg}");
    }

    // ---- Turn errors are redacted before reaching GPUI status -------------

    /// An ACP-level failure is rendered by `run_acp_turn` into a status line.
    /// The fake agent answers `initialize` with a protocol error carrying an
    /// API key, so the offline transport exercises the exact Err branch that
    /// used to forward the raw provider credential into the status label.
    #[tokio::test]
    async fn turn_error_status_masks_secrets() {
        use agent_client_protocol::{Channel, Error};

        let (client_channel, agent_channel) = Channel::duplex();
        tokio::spawn(async move {
            let builder = Agent.v1().name("offline-error-agent").on_receive_request(
                async move |_request: InitializeRequest, responder, _cx| {
                    responder.respond_with_error(Error::new(-32603, "api_key=sk-leaked-turn"))
                },
                agent_client_protocol::on_receive_request!(),
            );
            let _ = builder.connect_to(agent_channel).await;
        });

        let buffer = Arc::new(Mutex::new(StreamBuffer::default()));
        let signal = StreamSignal::default();
        let correlation = DshCorrelation::offline();
        let done = signal.done.clone();

        let status = tokio::time::timeout(
            Duration::from_secs(2),
            run_acp_turn(
                client_channel,
                PathBuf::from("/tmp/acp-stream-ui"),
                "prompt".to_string(),
                &buffer,
                &signal,
                &correlation,
                &done,
            ),
        )
        .await
        .expect("a rejected initialize must end the turn promptly");
        assert!(status.starts_with("turn error:"), "{status}");
        assert!(status.contains("[REDACTED]"), "{status}");
        assert!(!status.contains("sk-leaked-turn"), "{status}");
    }

    // ---- Window close cancels the ACP producer ----------------------------

    /// An already-cancelled token ends the turn before any ACP work starts.
    /// This is the window-closed-before-connect case; `biased` guarantees the
    /// cancel branch wins without polling the pending ACP future.
    #[tokio::test]
    async fn cancelled_done_ends_turn_before_acp_work() {
        use agent_client_protocol::Channel;

        let (client_channel, _agent_channel) = Channel::duplex();
        let buffer = Arc::new(Mutex::new(StreamBuffer::default()));
        let signal = StreamSignal::default();
        let correlation = DshCorrelation::offline();
        let done = signal.done.clone();
        signal.complete(); // what on_window_closed does

        let status = tokio::time::timeout(
            Duration::from_secs(1),
            run_acp_turn(
                client_channel,
                PathBuf::from("/tmp/acp-stream-ui"),
                "prompt".to_string(),
                &buffer,
                &signal,
                &correlation,
                &done,
            ),
        )
        .await
        .expect("cancelled turn must end immediately");
        assert!(status.contains("cancelled"), "{status}");
    }

    /// Cancellation interrupts a *pending* connect: no fake agent is attached,
    /// so this deliberately does NOT observe an `InitializeRequest` receipt and
    /// must not be read as proof of a post-initialize in-flight turn. Its scope
    /// is the window-close race where connect_with is still awaiting its first
    /// response; `cancelled_done_ends_turn_before_acp_work` covers the other
    /// extreme (cancel before any ACP work starts).
    #[tokio::test]
    async fn cancellation_interrupts_a_pending_connect() {
        use agent_client_protocol::Channel;

        let (client_channel, _agent_channel) = Channel::duplex();
        let buffer = Arc::new(Mutex::new(StreamBuffer::default()));
        let signal = StreamSignal::default();
        let correlation = DshCorrelation::offline();
        let done = signal.done.clone();

        let cancel_done = done.clone();
        let cancel_armed = Arc::new(tokio::sync::Notify::new());
        let armed = Arc::clone(&cancel_armed);
        tokio::spawn(async move {
            armed.notified().await;
            cancel_done.cancel();
        });

        // Drive `run_acp_turn` as a task so the main task can first let it be
        // polled (and park on the pending connect) before arming the cancel.
        // A fixed sleep is unnecessary: yielding hands control to the turn
        // task, and the cancel only fires once the connect is actually pending.
        let turn = tokio::spawn(async move {
            run_acp_turn(
                client_channel,
                PathBuf::from("/tmp/acp-stream-ui"),
                "prompt".to_string(),
                &buffer,
                &signal,
                &correlation,
                &done,
            )
            .await
        });
        tokio::task::yield_now().await;
        cancel_armed.notify_one();

        let status = tokio::time::timeout(Duration::from_secs(2), turn)
            .await
            .expect("an in-flight turn must end when the window closes")
            .expect("turn task must not panic");
        assert!(status.contains("cancelled"), "{status}");
    }
}
