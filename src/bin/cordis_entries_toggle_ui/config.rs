use std::path::{Path, PathBuf};

use cordis_rs::config::Value;
use cordis_rs::loader::{Composition, Entry};
use cordis_rs::plugin_ports::{
    DeepSeekConfig, MessageFeedbackConfig, SkillFsConfig, ToolSubagentConfig,
};

// Convert the loader's `config::Value` into each port's typed config. Missing
// or wrongly typed fields keep the port's defaults; every registered factory
// consumes its config instead of discarding it with `_config`.
fn config_str<'a>(config: &'a Value, key: &str) -> Option<&'a str> {
    config.as_object()?.get(key)?.as_str()
}

fn config_i64(config: &Value, key: &str) -> Option<i64> {
    config.as_object()?.get(key)?.as_i64()
}

fn config_bool(config: &Value, key: &str) -> Option<bool> {
    config.as_object()?.get(key)?.as_bool()
}

/// Keep diagnostic values readable without exposing the `Value` wrapper. The
/// fixture only uses scalar strings; the debug fallback also covers future
/// non-scalar values without making configuration loading fail.
fn config_value_label(value: &Value) -> String {
    if let Some(value) = value.as_str() {
        value.to_owned()
    } else if let Some(value) = value.as_bool() {
        value.to_string()
    } else if let Some(value) = value.as_i64() {
        value.to_string()
    } else {
        format!("{value:?}")
    }
}

/// Mirrors the keys consumed by the registered factories. Diagnostics are
/// deliberately non-fatal: an unsupported fixture setting must be visible,
/// not prevent the supported entries from mounting.
fn config_key_is_applied(entry: &Entry, key: &str, value: &Value) -> bool {
    match entry.plugin.as_str() {
        "@deepseek-ai/dsh-skill-filesystem" => match key {
            "roots" | "rank" => true,
            // This host never injects default roots, so `false` is honoured.
            "includeDefaultRoots" => value.as_bool() == Some(false),
            _ => false,
        },
        "@deepseek-ai/dsh-llm-deepseek-api-key" => {
            matches!(key, "apiKeyEnv" | "baseUrl" | "model" | "thinking")
        }
        "@deepseek-ai/dsh-session-persistence-jsonl" => key == "root" && value.as_str().is_some(),
        "@deepseek-ai/dsh-message-feedback" => {
            matches!(key, "maxNoteBytes" | "max_note_bytes")
        }
        "@deepseek-ai/dsh-tool-subagent" => {
            matches!(
                key,
                "provider" | "toolName" | "tool_name" | "maxDepth" | "max_depth"
            )
        }
        // The feedback producer has a fixed event and consumes no config.
        _ => false,
    }
}

pub(super) fn unapplied_config_lines(composition: &Composition) -> Vec<String> {
    let mut lines = Vec::new();
    for entry in &composition.entries {
        let Some(config) = entry.config.as_object() else {
            continue;
        };
        let unapplied: Vec<String> = config
            .iter()
            .filter(|(key, value)| !config_key_is_applied(entry, key, value))
            .map(|(key, value)| format!("{key}={}", config_value_label(value)))
            .collect();
        if !unapplied.is_empty() {
            lines.push(format!(
                "(diagnostics) {}: 未適用: {}",
                entry.id,
                unapplied.join(" / ")
            ));
        }
    }
    lines
}

pub(super) fn skill_fs_config(config: &Value) -> SkillFsConfig {
    let mut parsed = SkillFsConfig::default();
    if let Some(roots) = config
        .as_object()
        .and_then(|map| map.get("roots"))
        .and_then(Value::as_array)
    {
        parsed.roots = roots
            .iter()
            .filter_map(Value::as_str)
            .map(PathBuf::from)
            .collect();
    }
    if let Some(rank) = config_i64(config, "rank") {
        parsed.rank = rank;
    }
    // `includeDefaultRoots: false` is already honoured: this host never
    // injects default skill roots, so the empty `roots` default applies.
    parsed
}

pub(super) fn deepseek_config(config: &Value) -> DeepSeekConfig {
    let mut parsed = DeepSeekConfig::default();
    if let Some(value) = config_str(config, "apiKeyEnv") {
        parsed.api_key_env = value.to_string();
    }
    if let Some(value) = config_str(config, "baseUrl") {
        parsed.base_url = value.to_string();
    }
    if let Some(value) = config_str(config, "model") {
        parsed.model = value.to_string();
    }
    if let Some(flag) = config_bool(config, "thinking") {
        parsed.thinking = flag;
    } else if let Some(value) = config_str(config, "thinking") {
        parsed.thinking = value == "enabled";
    }
    parsed
}

pub(super) fn message_feedback_config(config: &Value) -> MessageFeedbackConfig {
    let mut parsed = MessageFeedbackConfig::default();
    if let Some(bytes) =
        config_i64(config, "maxNoteBytes").or_else(|| config_i64(config, "max_note_bytes"))
    {
        // A negative or out-of-range value is a config typo; keep the default
        // instead of clamping to zero, which MessageFeedback rejects
        // (same rule as cordis_composition_ui.rs).
        if let Ok(bytes) = usize::try_from(bytes)
            && bytes > 0
        {
            parsed.max_note_bytes = bytes;
        }
    }
    parsed
}

pub(super) fn tool_subagent_config(config: &Value) -> ToolSubagentConfig {
    let mut parsed = ToolSubagentConfig::default();
    if let Some(value) = config_str(config, "provider") {
        parsed.provider = value.to_string();
    }
    if let Some(value) = config_str(config, "toolName").or_else(|| config_str(config, "tool_name"))
    {
        parsed.tool_name = value.to_string();
    }
    if let Some(depth) = config_i64(config, "maxDepth").or_else(|| config_i64(config, "max_depth"))
    {
        // Mirror cordis_composition_ui.rs: a converted 0 is a valid depth and
        // is adopted; only negative/out-of-range values keep the default.
        if let Ok(depth) = usize::try_from(depth) {
            parsed.max_depth = depth;
        }
    }
    parsed
}

pub(super) fn session_root(config: &Value, fallback: &Path) -> PathBuf {
    config_str(config, "root")
        .map(PathBuf::from)
        .unwrap_or_else(|| fallback.to_path_buf())
}

#[cfg(test)]
pub(super) fn parsed_composition(feedback_flag: &str) -> Composition {
    use cordis_rs::loader::VarTable;

    let home =
        std::env::temp_dir().join(format!("dsh-entries-fixture-home-{}", std::process::id()));
    let vars = VarTable::new()
        .with_home_path(&home)
        .with_env_value("DSH_SNAPSHOT_FEEDBACK", feedback_flag);
    Composition::parse_with_vars(
        include_str!("../../../fixtures/text-turn.cordis.yml"),
        &vars,
    )
    .unwrap()
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use cordis_rs::loader::CompositionState;

    use super::*;

    #[test]
    fn fixture_unapplied_config_warnings_are_non_fatal_and_precise() {
        let composition = parsed_composition("1");
        let entry_count = composition.entries.len();

        let diagnostics = unapplied_config_lines(&composition);

        assert_eq!(
            diagnostics,
            vec![
                "(diagnostics) llm-deepseek: 未適用: reasoningEffort=max".to_string(),
                "(diagnostics) session-persistence-jsonl: 未適用: compression=zstd".to_string(),
            ]
        );
        assert!(
            !diagnostics.iter().any(|line| line.contains("root=")),
            "the evaluated session root is applied and must not be warned"
        );
        assert_eq!(
            composition.entries.len(),
            entry_count,
            "diagnostics must not remove or disable fixture entries"
        );
    }

    #[test]
    fn enabled_with_respects_yaml_disabled_and_overrides() {
        let ids = |composition: &Composition, state: &CompositionState| -> BTreeSet<String> {
            composition
                .enabled_with(state)
                .into_iter()
                .map(|entry| entry.id)
                .collect()
        };

        // With the feedback flag off, the two `disabled: true` rows must be
        // excluded even though no saved override exists.
        let off = parsed_composition("0");
        let default_state = CompositionState::new();
        let off_ids = ids(&off, &default_state);
        assert!(!off_ids.contains("snapshot-message-feedback"));
        assert!(!off_ids.contains("snapshot-feedback-producer"));
        assert!(off_ids.contains("tool-subagent"));

        // With the flag on, the YAML default enables both rows.
        let on = parsed_composition("1");
        let on_ids = ids(&on, &default_state);
        assert!(on_ids.contains("snapshot-message-feedback"));
        assert!(on_ids.contains("snapshot-feedback-producer"));

        // A persisted `true` override can re-enable a YAML-disabled row.
        let mut override_state = CompositionState::new();
        override_state.set("snapshot-message-feedback", true);
        assert!(ids(&off, &override_state).contains("snapshot-message-feedback"));

        // A persisted `false` override disables an otherwise enabled row.
        let mut disable_state = CompositionState::new();
        disable_state.set("tool-subagent", false);
        assert!(!ids(&on, &disable_state).contains("tool-subagent"));
    }

    #[test]
    fn factory_configs_are_applied_from_fixture() {
        let composition = parsed_composition("1");
        let config_of = |id: &str| -> Value {
            composition
                .entries
                .iter()
                .find(|entry| entry.id == id)
                .unwrap()
                .config
                .clone()
        };

        let subagent = tool_subagent_config(&config_of("tool-subagent"));
        assert_eq!(subagent.provider, "spawn");
        assert_eq!(subagent.tool_name, "subagent");
        assert_eq!(subagent.max_depth, 1);

        let feedback = message_feedback_config(&config_of("snapshot-message-feedback"));
        assert_eq!(feedback.max_note_bytes, 1024);

        let llm = deepseek_config(&config_of("llm-deepseek"));
        assert!(llm.thinking, "`thinking: enabled` must become true");

        let fallback = Path::new("/tmp/fallback-sessions");
        assert_ne!(
            session_root(&config_of("session-persistence-jsonl"), fallback),
            fallback,
            "the YAML `root` must win over the fallback"
        );

        assert!(
            skill_fs_config(&config_of("skill-filesystem"))
                .roots
                .is_empty()
        );
    }

    fn int_config(key: &str, value: i64) -> Value {
        let mut map = BTreeMap::new();
        map.insert(key.to_owned(), Value::Integer(value));
        Value::Object(map)
    }

    #[test]
    fn numeric_config_negative_zero_and_extreme_values_keep_defaults() {
        let feedback_default = MessageFeedbackConfig::default().max_note_bytes;
        let depth_default = ToolSubagentConfig::default().max_depth;

        // Positive, in-range values are still adopted (both key spellings).
        assert_eq!(
            message_feedback_config(&int_config("maxNoteBytes", 2048)).max_note_bytes,
            2048
        );
        assert_eq!(
            message_feedback_config(&int_config("max_note_bytes", 4096)).max_note_bytes,
            4096
        );
        assert_eq!(
            tool_subagent_config(&int_config("maxDepth", 3)).max_depth,
            3
        );
        assert_eq!(
            tool_subagent_config(&int_config("max_depth", 4)).max_depth,
            4
        );

        // Negative values used to be clamped to 0 by `max(0) as usize`; the
        // port defaults must survive instead.
        for negative in [i64::MIN, -1] {
            assert_eq!(
                message_feedback_config(&int_config("maxNoteBytes", negative)).max_note_bytes,
                feedback_default
            );
            assert_eq!(
                tool_subagent_config(&int_config("maxDepth", negative)).max_depth,
                depth_default
            );
        }

        // A zero byte limit would be rejected by MessageFeedback, so its
        // default survives; a zero subagent depth is valid and is adopted,
        // matching cordis_composition_ui.rs.
        assert_eq!(
            message_feedback_config(&int_config("maxNoteBytes", 0)).max_note_bytes,
            feedback_default
        );
        assert_eq!(
            tool_subagent_config(&int_config("maxDepth", 0)).max_depth,
            0
        );

        // Extreme i64 value: adopted on 64-bit, out-of-range on 32-bit. Either
        // way it must never wrap or truncate into a small number.
        let extreme = i64::MAX;
        assert_eq!(
            message_feedback_config(&int_config("maxNoteBytes", extreme)).max_note_bytes,
            usize::try_from(extreme).unwrap_or(feedback_default)
        );
        assert_eq!(
            tool_subagent_config(&int_config("maxDepth", extreme)).max_depth,
            usize::try_from(extreme).unwrap_or(depth_default)
        );
    }
}
