//! GPUI window that renders ACP `session/update` chunks as they arrive.
//!
//! The ACP client runs on a background thread and appends rendered lines from
//! each `session/update` to a shared buffer keyed by session id, so concurrent
//! sessions cannot splice their text into one answer. A GPUI task waits on a
//! wake-up signal and calls `cx.notify()` whenever the buffer changes, so
//! updates appear live without a 100 ms polling loop. `AgentMessageChunk(Text)` is
//! still appended verbatim (no marker or separator); other DSH update variants
//! get a labelled line or an explicit ignore reason. With an exhausted model
//! balance no chunks arrive, but the wiring is exercised and the connection
//! status is visible. The prompt is supplied as CLI arguments (or via
//! `DSH_ACP_PROMPT`); with no input the original fixed prompt is used so the
//! legacy demo still works.
//!
//! Lifetime: the repaint task holds only a `WeakEntity<StreamPanel>`, so it can
//! never keep the view alive after its window is gone. Closing the window
//! cancels `StreamSignal::done`, which ends the detached task instead of
//! leaking it forever.

#[path = "../../acp_launch.rs"]
mod acp_launch;
mod acp_runner;
mod stream;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use gpui::{App, Context as GpuiContext, Render, SharedString, Window, div, prelude::*, rgb};

use acp_launch::*;
use acp_runner::spawn_acp;
use stream::{StreamBuffer, StreamSignal, lock_buffer, run_stream_pump};

/// Prompt sent to the agent when the user supplies no CLI argument or env var.
///
/// `PROMPT_ENV` / `MAX_PROMPT_CHARS` / `sanitize_prompt` now come from the
/// shared `acp_launch` module via `use acp_launch::*` above.
const DEFAULT_PROMPT: &str = "Explain this repository in one sentence.";

struct StreamPanel {
    buffer: Arc<Mutex<StreamBuffer>>,
}

impl Render for StreamPanel {
    fn render(&mut self, _window: &mut Window, _cx: &mut GpuiContext<Self>) -> impl IntoElement {
        let (status, text) = {
            let buffer = lock_buffer(&self.buffer);
            (buffer.status.clone(), buffer.render_transcript())
        };
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(0x141418))
            .p_4()
            .gap_3()
            .text_color(rgb(0xe8e8ef))
            .child(div().text_xl().child("cordis-rs × GPUI — ACP live stream"))
            .child(div().text_sm().child(SharedString::from(status)))
            .child(
                div()
                    .flex_1()
                    .p_3()
                    .rounded_md()
                    .bg(rgb(0x24242c))
                    .child(SharedString::from(if text.is_empty() {
                        "(waiting for first chunk…)".to_string()
                    } else {
                        text
                    })),
            )
    }
}

/// Resolve the prompt from CLI arguments, then the environment, then this
/// binary's built-in default.
///
/// The join / trim / control-character / length contract now lives in the
/// shared `acp_launch` module (`resolve_prompt_with_default`, backed by
/// `sanitize_prompt`, `PROMPT_ENV` and `MAX_PROMPT_CHARS`, all brought in by
/// `use acp_launch::*`). This two-argument wrapper keeps the existing call site
/// and tests unchanged while supplying `DEFAULT_PROMPT` as the final fallback.
fn resolve_prompt(args: &[String], env_prompt: Option<&str>) -> String {
    resolve_prompt_with_default(args, env_prompt, DEFAULT_PROMPT)
}

/// Single source for the window-creation log line. The checked `open_window`
/// result feeds this helper, so success and failure wording stays identical
/// across the GPUI demo binaries.
fn window_log_line(opened: bool, detail: &str) -> String {
    if opened {
        "GPUI window created".to_string()
    } else {
        format!("failed to create window: {detail}")
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let env_prompt = std::env::var(PROMPT_ENV).ok();
    let prompt = resolve_prompt(&args, env_prompt.as_deref());

    let buffer = Arc::new(Mutex::new(StreamBuffer {
        status: "connecting to dsh --profile acp…".to_string(),
        sessions: HashMap::new(),
    }));
    let signal = StreamSignal::default();
    // The producer observes the same completion token as the repaint pump, so
    // `signal.complete()` from `on_window_closed` also cancels connect_with /
    // prompt and reaches the child's kill + wait teardown. Keep a local clone
    // so we can release the producer if `run` ever returns without the hook
    // firing, which makes the final `join()` deadlock-free.
    let done = signal.done.clone();
    let producer = spawn_acp(buffer.clone(), signal.clone(), prompt, done.clone());

    gpui_platform::application().run(move |cx: &mut App| {
        let panel = cx.new(|_cx| StreamPanel {
            buffer: buffer.clone(),
        });

        // The detached repaint task holds only a weak handle: it can never keep
        // the view alive after its window is gone.
        let weak_panel = panel.downgrade();
        let pump_signal = signal.clone();

        // Window lifecycle owns the completion signal, so closing the window
        // ends the repaint task instead of leaving an infinite detached task
        // behind. `complete()` cancels the shared `done` token, which was also
        // passed to `spawn_acp`: that cancels the ACP producer's in-flight
        // connect_with / prompt and routes it through kill + wait of the dsh
        // child, so the producer cannot outlive its window.
        let close_signal = signal.clone();
        cx.on_window_closed(move |_cx: &mut App, _window_id| {
            close_signal.complete();
        })
        .detach();

        cx.spawn(async move |app: &mut gpui::AsyncApp| {
            run_stream_pump(&pump_signal, || {
                // A failed weak upgrade is reported as `false`, which stops the
                // pump. `cx.notify()` in `refresh_from` repaints from the buffer.
                app.update(|cx| weak_panel.update(cx, |panel, cx| panel.refresh_from(cx)))
                    .is_ok()
            })
            .await;
        })
        .detach();

        // Check the result instead of discarding it: a failed window must be
        // reported on stderr with the same binary-name prefix as success.
        let window_task = cx.open_window(Default::default(), move |_window, _cx| panel.clone());
        cx.spawn(async move |_cx| match window_task.await {
            Ok(_window) => eprintln!("acp_stream_ui: {}", window_log_line(true, "")),
            Err(error) => eprintln!(
                "acp_stream_ui: {}",
                window_log_line(false, &error.to_string())
            ),
        })
        .detach();
    });

    // `complete()` is idempotent: normally the window-close hook already
    // cancelled `done`, but cancelling here guarantees a pending turn is
    // released even if `run` returned by another path. The producer then runs
    // kill + wait, joins the stderr drain and exits, so joining cannot hang.
    done.cancel();
    let _ = producer.join();
}

impl StreamPanel {
    fn refresh_from(&mut self, cx: &mut GpuiContext<Self>) {
        // The Render impl reads the shared buffer each frame, so a notify is
        // sufficient to repaint with the latest chunks.
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use tokio::io::AsyncWriteExt;

    use super::*;

    #[test]
    fn window_log_line_reports_success_without_detail() {
        assert_eq!(window_log_line(true, ""), "GPUI window created");
        assert_eq!(
            window_log_line(true, "unused detail"),
            "GPUI window created"
        );
    }

    #[test]
    fn window_log_line_reports_failure_with_detail() {
        assert_eq!(
            window_log_line(false, "no display"),
            "failed to create window: no display"
        );
    }

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    /// A user-supplied CLI prompt replaces the previously hard-coded one.
    #[test]
    fn prompt_comes_from_cli_args() {
        assert_eq!(
            resolve_prompt(&args(&["Summarise", "the", "README"]), None),
            "Summarise the README"
        );
    }

    /// Several arguments are joined so an unquoted shell invocation works.
    #[test]
    fn prompt_joins_multiple_cli_args_with_spaces() {
        assert_eq!(
            resolve_prompt(&args(&["explain", "this", "repository"]), None),
            "explain this repository"
        );
    }

    /// With no CLI argument the environment variable is the next source.
    #[test]
    fn prompt_falls_back_to_environment_variable() {
        assert_eq!(
            resolve_prompt(&[], Some("  describe the tests  ")),
            "describe the tests"
        );
    }

    /// CLI arguments take precedence over the environment variable.
    #[test]
    fn prompt_cli_args_override_environment_variable() {
        assert_eq!(
            resolve_prompt(&args(&["from cli"]), Some("from env")),
            "from cli"
        );
    }

    /// Blank input at every layer falls back to the legacy fixed prompt, so an
    /// empty argument can never send an empty prompt to the agent.
    #[test]
    fn prompt_rejects_control_chars_and_overlong_input() {
        // NUL in CLI falls through to the env value.
        assert_eq!(
            resolve_prompt(&args(&["a\0b"]), Some("env prompt")),
            "env prompt"
        );
        // ESC is rejected; env fallback then applies.
        assert_eq!(
            resolve_prompt(&args(&["a\u{1b}b"]), Some("env prompt")),
            "env prompt"
        );
        // An overlong env value falls back to the default.
        let long = "x".repeat(MAX_PROMPT_CHARS + 1);
        assert_eq!(resolve_prompt(&[], Some(&long)), DEFAULT_PROMPT);
        // Newlines and tabs remain allowed for multi-line demo prompts.
        assert_eq!(
            resolve_prompt(&args(&["hello\nworld"]), None),
            "hello\nworld"
        );
    }

    #[test]
    fn prompt_falls_back_to_default_when_input_is_blank() {
        assert_eq!(resolve_prompt(&[], None), DEFAULT_PROMPT);
        assert_eq!(resolve_prompt(&[], Some("   ")), DEFAULT_PROMPT);
        assert_eq!(
            resolve_prompt(&args(&["   "]), Some("env prompt")),
            "env prompt"
        );
        assert_eq!(resolve_prompt(&args(&["   "]), Some("   ")), DEFAULT_PROMPT);
    }

    // ---- Secure `dsh` launch: offline regression tests (no subprocess) ----

    #[test]
    fn dsh_candidates_prefer_dsh_bin_and_stay_absolute() {
        let cwd = PathBuf::from("/work");
        let dirs = vec![PathBuf::from("/trusted/bin")];

        let from_abs = super::dsh_candidates(Some(&PathBuf::from("/opt/dsh")), &cwd, &dirs);
        assert_eq!(from_abs.first(), Some(&PathBuf::from("/opt/dsh")));

        let from_rel = super::dsh_candidates(Some(&PathBuf::from("local/dsh")), &cwd, &dirs);
        assert_eq!(from_rel.first(), Some(&PathBuf::from("/work/local/dsh")));

        let from_search = super::dsh_candidates(None, &cwd, &dirs);
        assert_eq!(from_search, vec![PathBuf::from("/trusted/bin/dsh")]);

        assert!(
            from_abs
                .iter()
                .chain(&from_rel)
                .chain(&from_search)
                .all(|path| path.is_absolute())
        );
    }

    #[test]
    fn trusted_dsh_dirs_are_absolute_and_system_backed() {
        let dirs = super::trusted_dsh_dirs(Some(&PathBuf::from("/home/operator")));
        assert!(
            dirs.iter().all(|dir| dir.is_absolute()),
            "no relative (hijackable) dir: {dirs:?}"
        );
        assert!(dirs.iter().any(|dir| dir == &PathBuf::from("/usr/bin")));
        assert!(
            dirs.iter()
                .any(|dir| dir == &PathBuf::from("/home/operator/.npm-global/bin"))
        );
        assert!(
            dirs.iter()
                .all(|dir| dir != &PathBuf::from(".") && dir != &PathBuf::from("/tmp"))
        );
    }

    #[test]
    fn resolve_dsh_from_picks_existing_file_and_reports_missing() {
        let tmp = std::env::temp_dir().join(format!("dsh-pathpin-resolve-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("create temp dir");
        let fake = tmp.join("dsh");
        std::fs::write(&fake, "#!/bin/sh\nexit 0\n").expect("write fake dsh");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&fake)
                .expect("metadata fake dsh")
                .permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&fake, perms).expect("chmod fake dsh");
        }

        let resolved = super::resolve_dsh_from(Some(&fake), &PathBuf::from("/"), &[])
            .expect("resolve fake dsh");
        assert_eq!(resolved, fake);
        assert!(resolved.is_absolute());

        let missing = super::resolve_dsh_from(Some(&tmp.join("absent")), &PathBuf::from("/"), &[]);
        assert!(missing.is_err(), "missing DSH_BIN must be an error");

        std::fs::remove_dir_all(&tmp).expect("remove temp dir");
    }

    #[test]
    fn minimal_child_path_is_fixed_and_keeps_node_discoverable() {
        let path = super::minimal_child_path(&PathBuf::from("/home/operator/.npm-global/bin/dsh"))
            .expect("build minimal PATH");
        let parts: Vec<PathBuf> = std::env::split_paths(&path).collect();
        assert_eq!(
            parts.first(),
            Some(&PathBuf::from("/home/operator/.npm-global/bin"))
        );
        assert!(
            parts.iter().any(|part| part == &PathBuf::from("/usr/bin")),
            "`env node` shebang needs /usr/bin: {parts:?}"
        );
        assert!(
            parts.iter().all(|part| part.is_absolute()),
            "no empty/relative PATH entry: {parts:?}"
        );
        assert!(
            parts
                .iter()
                .all(|part| part != &PathBuf::from("/tmp") && part != &PathBuf::from("."))
        );
    }

    // ---- dsh stderr capture: redaction + correlation (offline) ------------

    /// The redaction policy masks credentials but keeps ordinary diagnostics.
    #[test]
    fn redaction_masks_credentials_but_keeps_ordinary_text() {
        assert_eq!(redact_secrets("plain message"), "plain message");

        let masked = redact_secrets("api_key=sk-secret-value ordinary");
        assert!(masked.contains("api_key=[REDACTED]"), "masked: {masked}");
        assert!(!masked.contains("sk-secret-value"), "masked: {masked}");
        assert!(masked.contains("ordinary"), "masked: {masked}");
    }

    /// URL / JSON / quoted boundaries must reduce to the same bare key list.
    #[test]
    fn redaction_key_strips_url_json_and_quote_wrappers() {
        assert_eq!(redaction_key("?token"), "token");
        assert_eq!(redaction_key("&access_token"), "access_token");
        assert_eq!(redaction_key("\"api_key\""), "api_key");
        assert_eq!(redaction_key("{\"api_key\""), "api_key");
        assert_eq!(redaction_key("['refresh_token'"), "refresh_token");
        assert_eq!(redaction_key("api_key"), "api_key");
    }

    /// Credentials wrapped in URL queries, JSON quotes or shell quotes must
    /// never survive into a diagnostic line.
    #[test]
    fn redaction_masks_url_json_and_quoted_values() {
        let cases = [
            "https://host/path?api_key=sk-leaked-url",
            "\"api_key\":\"sk-leaked-json\"",
            "{'token': 'sk-leaked-quoted'}",
            "api_key=\"sk-leaked-dq\"",
            "token='abcd'",
        ];
        for case in cases {
            let masked = redact_secrets(case);
            assert!(
                masked.contains("[REDACTED]")
                    && !masked.contains("sk-leaked")
                    && !masked.contains("abcd"),
                "unmasked boundary: {case} -> {masked}"
            );
        }
        // The original `?token=` contract is unchanged.
        assert_eq!(redact_secrets("?token=abcd"), "token=[REDACTED]");
    }

    /// The offline sink used by transport tests never prints diagnostics.
    #[test]
    fn offline_correlation_never_emits() {
        let correlation = DshCorrelation::offline();
        correlation.set_session_id("offline-session");
        correlation.record_stderr_line("api_key=sk-would-leak".to_string());
        // `flush` is a no-op for the offline sink; reaching it without a panic
        // is the whole assertion (stderr output is not capturable here).
        correlation.flush();
        let expected = format!(
            "[dsh pid={} session=offline-session] api_key=[REDACTED]",
            std::process::id()
        );
        assert_eq!(correlation.rendered_lines(), vec![expected]);
    }

    /// A piped stderr is drained line by line and rendered with the pid and
    /// the session id published by the handshake, with secrets masked.
    #[tokio::test]
    async fn stderr_pipe_is_drained_and_rendered_with_correlation_id() {
        let correlation = DshCorrelation::new(4242);
        correlation.set_session_id("offline-session");
        let (mut writer, reader) = tokio::io::duplex(1024);
        let drain = spawn_stderr_capture(reader, correlation.clone());
        writer
            .write_all(b"api_key=sk-secret-value\nordinary line\n")
            .await
            .expect("write to in-memory stderr pipe");
        drop(writer);
        drain.await.expect("stderr drain task should finish");

        let rendered = correlation.rendered_lines();
        assert_eq!(rendered.len(), 2, "every stderr line is rendered");
        assert!(
            rendered[0].starts_with("[dsh pid=4242 session=offline-session]"),
            "correlation id must lead the line: {}",
            rendered[0]
        );
        assert!(
            rendered[0].contains("[REDACTED]") && !rendered[0].contains("sk-secret-value"),
            "secret must be masked: {}",
            rendered[0]
        );
        assert!(
            rendered[1].ends_with("ordinary line"),
            "ordinary text is preserved: {}",
            rendered[1]
        );
    }
}

#[cfg(test)]
mod tests_snapshots;
#[cfg(test)]
mod ui_snapshot;
