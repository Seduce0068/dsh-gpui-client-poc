//! GPUI demo: toggle individual entries of a real DSH composition.
//!
//! Loads the upstream sdk/text-turn fixture, mounts every mapped entry as a
//! Fiber, and renders one clickable row per entry. Clicking unloads that
//! fiber; clicking again remounts it from the entry's factory.

mod config;
mod credential;
mod state_dir;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use cordis_rs::core_services::{
    provide_commands, provide_fs, provide_llm, provide_skills, provide_subagents, provide_tools,
};
use cordis_rs::loader::{Composition, CompositionState, PluginFactory, PluginRegistry, VarTable};
use cordis_rs::plugin_ports::{
    mount_feedback_producer, mount_llm_deepseek, mount_message_feedback,
    mount_session_persistence_jsonl, mount_skill_filesystem, mount_tool_subagent,
    turn_stopping_event,
};
use cordis_rs::{Context, Fiber, Lifecycle};
use gpui::{App, Context as GpuiContext, Render, SharedString, Window, div, prelude::*, rgb};

use config::{
    deepseek_config, message_feedback_config, session_root, skill_fs_config, tool_subagent_config,
    unapplied_config_lines,
};
use credential::{llm_env, llm_key_env_name, resolve_credential};
use state_dir::prepare_state_dir;

/// Single source for the window-creation log line, kept pure so the
/// success/failure wording is regression-tested.
fn window_log_line(opened: bool, detail: &str) -> String {
    if opened {
        "GPUI window created".to_string()
    } else {
        format!("failed to create window: {detail}")
    }
}

/// Format `MountReport::failed` entries so the window shows why a plugin
/// could not be mounted instead of dropping the error entirely.
fn failed_lines(failed: &[(String, String)]) -> Vec<String> {
    failed
        .iter()
        .map(|(id, error)| format!("(failed) {id}: {error}"))
        .collect()
}

/// Failure labels shared by the click handler and its regression tests. The
/// wording mirrors `cordis_composition_toggle_ui.rs` so both UIs report the
/// same kind of failure the same way.
fn unload_error_message(error: &str) -> String {
    format!("unload error: {error}")
}

fn mount_error_message(error: &str) -> String {
    format!("mount error: {error}")
}

fn plugin_error_message(error: &str) -> String {
    format!("plugin error: {error}")
}

struct EntrySlot {
    id: String,
    fiber: Option<Fiber>,
}

struct ToggleState {
    entries: Vec<EntrySlot>,
    ctx: Context,
    registry: PluginRegistry,
    composition: Composition,
    /// Persisted enable/disable choices, saved on every toggle.
    saved: CompositionState,
    state_path: std::path::PathBuf,
}

struct Panel {
    state: Arc<Mutex<ToggleState>>,
    lines: Vec<SharedString>,
    /// Most recent mount/save failure, rendered in the window instead of
    /// being silently discarded.
    error: Option<SharedString>,
    /// Startup `MountReport::failed` rows, kept visible instead of dropped.
    failed: Vec<SharedString>,
}

impl Panel {
    fn refresh(&mut self) {
        let state = self.state.lock().expect("toggle state poisoned");
        self.lines = state
            .entries
            .iter()
            .map(|slot| {
                let label = match slot.fiber.as_ref().map(|fiber| fiber.state()) {
                    Some(Lifecycle::Active) => "active",
                    _ => "unloaded",
                };
                SharedString::from(format!("{}: {label}", slot.id))
            })
            .collect();
    }

    fn toggle(&mut self, index: usize) {
        self.error = None;
        // Collect the data needed for a remount before taking a mutable slot
        // borrow, so `state` is not borrowed both ways at once. A `to_plugin`
        // error is carried forward instead of being dropped with `.ok()`, so a
        // failed remount is reported just like the startup path's failed rows.
        let (ctx, plugin, plugin_error) = {
            let state = self.state.lock().expect("toggle state poisoned");
            let Some(slot) = state.entries.get(index) else {
                return;
            };
            if slot.fiber.is_some() {
                (None, None, None)
            } else {
                let entry = state
                    .composition
                    .entries
                    .iter()
                    .find(|entry| entry.id == slot.id)
                    .cloned();
                match entry {
                    Some(entry) => match entry.to_plugin(&state.registry) {
                        Ok(plugin) => (Some(state.ctx.clone()), Some(plugin), None),
                        Err(error) => (None, None, Some(plugin_error_message(&error.to_string()))),
                    },
                    None => (None, None, None),
                }
            }
        };

        let error_message = if let Some(message) = plugin_error {
            Some(message)
        } else {
            let mut state = self.state.lock().expect("toggle state poisoned");
            if let Some(slot) = state.entries.get_mut(index) {
                if let Some(fiber) = slot.fiber.take() {
                    match futures::executor::block_on(fiber.unload()) {
                        Ok(()) => None,
                        Err(error) => {
                            // Keep the fiber in its slot on a failed unload so
                            // a retry cannot mount a second fiber over effects
                            // that are still live (same as the sibling UI).
                            slot.fiber = Some(fiber);
                            Some(unload_error_message(&error.to_string()))
                        }
                    }
                } else if let (Some(ctx), Some(plugin)) = (ctx, plugin) {
                    match futures::executor::block_on(Fiber::mount(&ctx, Box::new(plugin))) {
                        Ok(fiber) => {
                            slot.fiber = Some(fiber);
                            None
                        }
                        Err(error) => Some(mount_error_message(&error.to_string())),
                    }
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some(message) = error_message {
            eprintln!("cordis_entries_toggle_ui: mount failed: {message}");
            self.error = Some(SharedString::from(message));
            // A failed toggle must never persist a choice that disagrees with
            // the live slots (e.g. a `disabled` from a failed unload).
            self.refresh();
            return;
        }

        // Persist the new enable/disable state only after a successful toggle.
        // `CompositionState::save` already writes a sibling temp file and
        // renames it into place, so the atomic-write mechanism is reused as-is;
        // the old code's only gap was discarding its Result with `let _ =`.
        let save_error = {
            let mut state = self.state.lock().expect("toggle state poisoned");
            let choice = state
                .entries
                .get(index)
                .map(|slot| (slot.id.clone(), slot.fiber.is_some()));
            if let Some((id, enabled)) = choice {
                state.saved.set(id, enabled);
            }
            let path = state.state_path.clone();
            state.saved.save(&path).err().map(|error| error.to_string())
        };
        if let Some(message) = save_error {
            eprintln!("cordis_entries_toggle_ui: state save failed: {message}");
            self.error = Some(SharedString::from(format!("save error: {message}")));
        }
        self.refresh();
    }
}

impl Render for Panel {
    fn render(&mut self, _window: &mut Window, cx: &mut GpuiContext<Self>) -> impl IntoElement {
        let mut pane = div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(0x141418))
            .p_4()
            .gap_2()
            .text_color(rgb(0xe8e8ef))
            .child(div().text_xl().child("cordis-rs × GPUI — entry toggles"));
        if let Some(error) = &self.error {
            pane = pane.child(
                div()
                    .text_sm()
                    .text_color(rgb(0xff6b6b))
                    .child(error.clone()),
            );
        }
        for failure in &self.failed {
            pane = pane.child(
                div()
                    .text_sm()
                    .text_color(rgb(0xffa94d))
                    .child(failure.clone()),
            );
        }
        for (index, line) in self.lines.clone().into_iter().enumerate() {
            pane = pane.child(
                div()
                    .id(("entry", index))
                    .p_2()
                    .rounded_md()
                    .bg(rgb(0x2a2a33))
                    .child(line)
                    .on_click(cx.listener(move |panel, _event, _window, _cx| {
                        panel.toggle(index);
                    })),
            );
        }
        pane
    }
}

fn build_registry(
    ctx: &Context,
    sessions: &std::path::Path,
    port_env: BTreeMap<String, String>,
) -> PluginRegistry {
    let mut registry = PluginRegistry::new();
    let c = ctx.clone();
    let s = sessions.to_path_buf();
    registry.register(
        "@deepseek-ai/dsh-session-persistence-jsonl",
        PluginFactory::new(move |_ctx, config| {
            let c = c.clone();
            let root = session_root(config, &s);
            async move {
                mount_session_persistence_jsonl(&c, &root).await?;
                Ok(())
            }
        }),
    );
    let c = ctx.clone();
    registry.register(
        "@deepseek-ai/dsh-skill-filesystem",
        PluginFactory::new(move |_ctx, config| {
            let c = c.clone();
            let parsed = skill_fs_config(config);
            async move {
                mount_skill_filesystem(&c, parsed).await?;
                Ok(())
            }
        }),
    );
    let c = ctx.clone();
    let env = port_env.clone();
    registry.register(
        "@deepseek-ai/dsh-llm-deepseek-api-key",
        PluginFactory::new(move |_ctx, config| {
            let c = c.clone();
            let env = env.clone();
            let parsed = deepseek_config(config);
            async move {
                mount_llm_deepseek(&c, parsed, env).await?;
                Ok(())
            }
        }),
    );
    let c = ctx.clone();
    registry.register(
        "@deepseek-ai/dsh-message-feedback",
        PluginFactory::new(move |_ctx, config| {
            let c = c.clone();
            let parsed = message_feedback_config(config);
            async move {
                mount_message_feedback(&c, parsed).await?;
                Ok(())
            }
        }),
    );
    let c = ctx.clone();
    registry.register(
        "@deepseek-ai/dsh-tool-subagent",
        PluginFactory::new(move |_ctx, config| {
            let c = c.clone();
            let parsed = tool_subagent_config(config);
            async move {
                mount_tool_subagent(&c, parsed).await?;
                Ok(())
            }
        }),
    );
    let c = ctx.clone();
    registry.register(
        "./feedback-producer.mjs",
        PluginFactory::new(move |_ctx, _config| {
            let c = c.clone();
            async move {
                mount_feedback_producer(&c, turn_stopping_event()).await?;
                Ok(())
            }
        }),
    );
    registry
}

#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let dirs = prepare_state_dir("cordis-entries-toggle")?;
    let home = dirs.stable.join("home");
    let sessions = dirs.stable.join("sessions");
    let state_path = dirs.stable.join("entries-state.json");
    eprintln!(
        "cordis_entries_toggle_ui: persistent state {} (run scratch {})",
        dirs.stable.display(),
        dirs.process.display()
    );
    let yaml = include_str!("../../../fixtures/text-turn.cordis.yml");
    let vars = VarTable::new()
        .with_home_path(&home)
        .with_env_value("DSH_SNAPSHOT_FEEDBACK", "1");
    let composition = Composition::parse_with_vars(yaml, &vars)?;
    let config_diagnostics = unapplied_config_lines(&composition);
    for line in &config_diagnostics {
        eprintln!("cordis_entries_toggle_ui: {line}");
    }

    // Fail-closed credential gate: no key from CLI/env means the binary exits
    // here, rather than mounting the LLM port with a fabricated demo secret.
    let key_env_name = llm_key_env_name(&composition);
    let cli_args: Vec<String> = std::env::args().skip(1).collect();
    let credential = resolve_credential(
        cli_args,
        // var_os + to_string_lossy keeps a non-UTF-8 value distinguishable
        // from an unset variable (swarm review round 283).
        |name| std::env::var_os(name).map(|value| value.to_string_lossy().into_owned()),
        &key_env_name,
    )?;
    eprintln!(
        "cordis_entries_toggle_ui: DeepSeek credential supplied via {} (value not logged)",
        credential.source.label()
    );
    let port_env = llm_env(&key_env_name, &credential);

    let ctx = Context::root("entries-toggle");
    let _ = provide_tools(&ctx).await?;
    let _ = provide_fs(&ctx).await?;
    let _ = provide_skills(&ctx).await?;
    let _ = provide_subagents(&ctx).await?;
    let _ = provide_llm(&ctx).await?;
    let _ = provide_commands(&ctx).await?;
    let registry = build_registry(&ctx, &sessions, port_env);

    // Restore previously saved enable/disable choices. Use `try_load` so a
    // schema-invalid file (e.g. `{"a": "yes"}`) is flagged too: the old JSON
    // syntax-only check missed those, and `load` silently fell back to empty
    // overrides, losing the user's disable settings (swarm review R5-VU05).
    // A single `try_load` also avoids reading the file twice (TOCTOU).
    let saved = match CompositionState::try_load(&state_path) {
        Ok(saved) => saved,
        Err(error) => {
            if state_path.exists() {
                eprintln!(
                    "cordis_entries_toggle_ui: saved enable/disable choices were lost; using YAML defaults: {error}"
                );
            }
            CompositionState::default()
        }
    };

    // `enabled_with` layers saved overrides onto each entry's YAML `disabled`
    // default. The old code hardcoded `saved.is_enabled(&id, true)`, so a
    // YAML `disabled: true` entry was mounted anyway.
    let enabled: BTreeSet<String> = composition
        .enabled_with(&saved)
        .into_iter()
        .map(|entry| entry.id)
        .collect();

    let report = composition.mount_available(&ctx, &registry).await?;

    // Keep only fibers that the YAML + persisted state enable; unload the
    // rest instead of showing them as active.
    let mut mounted: BTreeMap<String, Fiber> = BTreeMap::new();
    for fiber in report.mounted {
        let id = fiber.name().to_string();
        if enabled.contains(&id) {
            mounted.insert(id, fiber);
        } else {
            let _ = fiber.unload().await;
        }
    }

    // Surface `MountReport::failed` to the window and stderr rather than
    // dropping the entries (and their retry slots) silently.
    let mut failed: Vec<(String, String)> = report
        .failed
        .iter()
        .filter(|(id, _)| enabled.contains(id))
        .cloned()
        .collect();

    // `mount_available` only walks YAML-enabled rows. A saved override may
    // re-enable a YAML-disabled row, which was never mounted; mount it here.
    let attempted: BTreeSet<String> = mounted
        .keys()
        .cloned()
        .chain(failed.iter().map(|(id, _)| id.clone()))
        .chain(report.skipped_unknown.iter().map(|(id, _)| id.clone()))
        .collect();
    for entry in composition.enabled_with(&saved) {
        if attempted.contains(&entry.id) {
            continue;
        }
        match entry.to_plugin(&registry) {
            Ok(plugin) => match Fiber::mount(&ctx, Box::new(plugin)).await {
                Ok(fiber) => {
                    mounted.insert(entry.id.clone(), fiber);
                }
                Err(error) => failed.push((entry.id.clone(), format!("mount: {error}"))),
            },
            Err(error) => failed.push((entry.id.clone(), error.to_string())),
        }
    }

    for (id, error) in &failed {
        eprintln!("cordis_entries_toggle_ui: mount failed for {id}: {error}");
    }
    let mut failed_view: Vec<SharedString> = failed_lines(&failed)
        .into_iter()
        .map(SharedString::from)
        .collect();
    failed_view.extend(config_diagnostics.into_iter().map(SharedString::from));

    // Give every composition row a slot; disabled rows stay unloaded but can
    // still be toggled back on, so no entry vanishes from the window.
    let entries: Vec<EntrySlot> = composition
        .entries
        .iter()
        .map(|entry| EntrySlot {
            id: entry.id.clone(),
            fiber: mounted.remove(&entry.id),
        })
        .collect();
    let state = Arc::new(Mutex::new(ToggleState {
        entries,
        ctx: ctx.clone(),
        registry,
        composition,
        saved,
        state_path,
    }));

    gpui_platform::application().run(move |cx: &mut App| {
        let mut panel = Panel {
            state: state.clone(),
            lines: Vec::new(),
            error: None,
            failed: failed_view,
        };
        panel.refresh();
        let panel = cx.new(|_cx| panel);
        let window_task = cx.open_window(Default::default(), move |_window, _cx| panel.clone());
        cx.spawn(async move |_cx| match window_task.await {
            Ok(_window) => eprintln!("cordis_entries_toggle_ui: {}", window_log_line(true, "")),
            Err(error) => eprintln!(
                "cordis_entries_toggle_ui: {}",
                window_log_line(false, &error.to_string())
            ),
        })
        .detach();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use cordis_rs::config::Value;

    use super::*;

    #[test]
    fn window_log_line_success_keeps_existing_message() {
        assert_eq!(window_log_line(true, ""), "GPUI window created");
    }

    #[test]
    fn window_log_line_failure_reports_error_detail() {
        assert_eq!(
            window_log_line(false, "display unavailable"),
            "failed to create window: display unavailable"
        );
    }

    fn test_base(label: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "dsh-entries-state-test-{}-{label}",
            std::process::id()
        ))
    }

    #[test]
    fn failed_mount_reports_are_rendered() {
        let failed = vec![("plugin-a".to_string(), "mount: boom".to_string())];
        let lines = failed_lines(&failed);
        assert_eq!(lines, vec!["(failed) plugin-a: mount: boom"]);
        assert!(failed_lines(&[]).is_empty());
    }

    #[test]
    fn toggle_roundtrip_keeps_slots_and_saved_state_in_sync() {
        let base = test_base("roundtrip");
        std::fs::create_dir_all(&base).unwrap();
        let state_path = base.join("entries-state.json");
        let ctx = Context::root("entries-toggle-test-roundtrip");
        let mut registry = PluginRegistry::new();
        registry.register(
            "noop",
            PluginFactory::new(move |_ctx, _config| async move { Ok::<(), cordis_rs::Error>(()) }),
        );
        let composition = Composition {
            entries: vec![cordis_rs::loader::Entry {
                id: "noop-entry".to_owned(),
                plugin: "noop".to_owned(),
                config: Value::Object(BTreeMap::new()),
                disabled: false,
                inject: Vec::new(),
            }],
            warnings: Vec::new(),
        };
        let plugin = composition.entries[0].to_plugin(&registry).unwrap();
        let fiber = futures::executor::block_on(Fiber::mount(&ctx, Box::new(plugin))).unwrap();
        assert_eq!(fiber.state(), Lifecycle::Active);

        let state = Arc::new(Mutex::new(ToggleState {
            entries: vec![EntrySlot {
                id: "noop-entry".to_owned(),
                fiber: Some(fiber),
            }],
            ctx,
            registry,
            composition,
            saved: CompositionState::new(),
            state_path: state_path.clone(),
        }));
        let mut panel = Panel {
            state,
            lines: Vec::new(),
            error: None,
            failed: Vec::new(),
        };

        // First click unloads and persists `false`.
        panel.toggle(0);
        assert!(panel.error.is_none());
        {
            let guard = panel.state.lock().expect("toggle state poisoned");
            assert!(guard.entries[0].fiber.is_none());
            assert!(!guard.saved.is_enabled("noop-entry", true));
        }
        let first: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&state_path).unwrap()).unwrap();
        assert_eq!(first["noop-entry"], serde_json::json!(false));

        // Second click remounts from the entry's factory and persists `true`.
        panel.toggle(0);
        assert!(panel.error.is_none());
        {
            let guard = panel.state.lock().expect("toggle state poisoned");
            assert_eq!(
                guard.entries[0].fiber.as_ref().map(Fiber::state),
                Some(Lifecycle::Active)
            );
            assert!(guard.saved.is_enabled("noop-entry", false));
        }
        let second: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&state_path).unwrap()).unwrap();
        assert_eq!(second["noop-entry"], serde_json::json!(true));

        std::fs::remove_file(&state_path).unwrap();
        std::fs::remove_dir(&base).unwrap();
    }

    #[test]
    fn to_plugin_failure_is_visible_and_does_not_persist_disabled() {
        let base = test_base("to-plugin-error");
        std::fs::create_dir_all(&base).unwrap();
        let state_path = base.join("entries-state.json");
        let mut saved = CompositionState::new();
        saved.set("stable", true);
        saved.save(&state_path).unwrap();
        let before = std::fs::read(&state_path).unwrap();

        // An entry pointing at an unregistered plugin makes `to_plugin` fail
        // before any mount is attempted.
        let composition = Composition {
            entries: vec![cordis_rs::loader::Entry {
                id: "ghost".to_owned(),
                plugin: "not-registered".to_owned(),
                config: Value::Object(BTreeMap::new()),
                disabled: false,
                inject: Vec::new(),
            }],
            warnings: Vec::new(),
        };
        let state = Arc::new(Mutex::new(ToggleState {
            entries: vec![EntrySlot {
                id: "ghost".to_owned(),
                fiber: None,
            }],
            ctx: Context::root("entries-toggle-test-plugin-error"),
            registry: PluginRegistry::new(),
            composition,
            saved: saved.clone(),
            state_path: state_path.clone(),
        }));
        let mut panel = Panel {
            state,
            lines: Vec::new(),
            error: None,
            failed: Vec::new(),
        };

        panel.toggle(0);
        let message = panel
            .error
            .as_ref()
            .expect("to_plugin error must be shown")
            .to_string();
        assert!(message.contains("not-registered"), "{message}");
        {
            let guard = panel.state.lock().expect("toggle state poisoned");
            assert!(guard.entries[0].fiber.is_none());
            assert!(!guard.saved.overrides.contains_key("ghost"));
            assert_eq!(
                guard.saved, saved,
                "failed toggle must not add a disable override"
            );
        }
        assert_eq!(
            std::fs::read(&state_path).unwrap(),
            before,
            "failed toggle must not rewrite the saved state"
        );

        std::fs::remove_file(&state_path).unwrap();
        std::fs::remove_dir(&base).unwrap();
    }

    #[test]
    fn unload_failure_restores_fiber_and_skips_save() {
        let base = test_base("unload-error");
        std::fs::create_dir_all(&base).unwrap();
        let state_path = base.join("entries-state.json");
        let mut saved = CompositionState::new();
        saved.set("stable", true);
        saved.save(&state_path).unwrap();
        let before = std::fs::read(&state_path).unwrap();

        let ctx = Context::root("entries-toggle-test-unload-error");
        futures::executor::block_on(async {
            let _ = provide_tools(&ctx).await.unwrap();
            let _ = provide_fs(&ctx).await.unwrap();
        });
        let fiber = futures::executor::block_on(Fiber::mount(
            &ctx,
            Box::new(cordis_rs::ports::tool_fs::ToolFs {
                config: cordis_rs::plugin_ports::ToolFsConfig::default(),
            }),
        ))
        .unwrap();
        assert_eq!(fiber.state(), Lifecycle::Active);

        // Inject a failing disposer into the fiber's own effect list so
        // `unload()` returns Err, exercising the failure branch for real.
        futures::executor::block_on(fiber.context().effect(|scope| async move {
            scope.on_dispose(|| async {
                Err::<(), cordis_rs::Error>(cordis_rs::Error::Domain(
                    "injected",
                    "injected unload failure".to_owned(),
                ))
            });
            Ok::<(), cordis_rs::Error>(())
        }))
        .unwrap();

        let state = Arc::new(Mutex::new(ToggleState {
            entries: vec![EntrySlot {
                id: "tool-fs-entry".to_owned(),
                fiber: Some(fiber),
            }],
            ctx,
            registry: PluginRegistry::new(),
            composition: Composition::default(),
            saved: saved.clone(),
            state_path: state_path.clone(),
        }));
        let mut panel = Panel {
            state,
            lines: Vec::new(),
            error: None,
            failed: Vec::new(),
        };

        panel.toggle(0);
        let message = panel
            .error
            .as_ref()
            .expect("unload error must be shown")
            .to_string();
        assert!(message.contains("injected unload failure"), "{message}");
        {
            let guard = panel.state.lock().expect("toggle state poisoned");
            assert!(
                guard.entries[0].fiber.is_some(),
                "a failed unload must keep the fiber in its slot"
            );
            assert_eq!(
                guard.saved, saved,
                "failed unload must not persist disabled"
            );
        }
        assert_eq!(
            std::fs::read(&state_path).unwrap(),
            before,
            "failed unload must not rewrite the saved state"
        );

        std::fs::remove_file(&state_path).unwrap();
        std::fs::remove_dir(&base).unwrap();
    }
}
