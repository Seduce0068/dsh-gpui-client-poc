use std::collections::BTreeMap;
use std::fmt;

use cordis_rs::loader::Composition;
use cordis_rs::plugin_ports::DEFAULT_API_KEY_ENV;

use super::config::deepseek_config;

/// CLI flag for the DeepSeek credential. The environment is the primary
/// source (argv is visible to other users on many systems); the flag exists
/// for launchers that can only inject secrets as arguments.
pub(super) const API_KEY_FLAG: &str = "--api-key";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum CredentialSource {
    Cli,
    Env(String),
}

impl CredentialSource {
    /// Source label for logs; the credential value itself is never logged.
    pub(super) fn label(&self) -> String {
        match self {
            Self::Cli => API_KEY_FLAG.to_owned(),
            Self::Env(name) => format!("env:{name}"),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct ResolvedCredential {
    pub(super) key: String,
    pub(super) source: CredentialSource,
}

impl fmt::Debug for ResolvedCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedCredential")
            .field("key", &"[REDACTED]")
            .field("source", &self.source)
            .finish()
    }
}

fn redact_flag_arg(arg: &str) -> String {
    match arg.split_once('=') {
        Some((flag, _)) => format!("{flag}=[REDACTED]"),
        None => arg.to_owned(),
    }
}

/// Every variant is fatal at startup: no placeholder key may ever replace a
/// missing credential (fail-closed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum CredentialSetupError {
    Missing { env_name: String },
    Empty { source: String },
    MalformedFlag(String),
    UnknownFlag(String),
    DuplicateFlag,
}

impl fmt::Display for CredentialSetupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing { env_name } => write!(
                f,
                "DeepSeek credential not configured: pass {API_KEY_FLAG} <KEY> or export {env_name}"
            ),
            Self::Empty { source } => write!(f, "DeepSeek credential from {source} is empty"),
            Self::MalformedFlag(flag) => write!(f, "{flag} requires a non-empty value"),
            Self::UnknownFlag(flag) => write!(f, "unknown argument: {flag}"),
            Self::DuplicateFlag => write!(f, "{API_KEY_FLAG} specified more than once"),
        }
    }
}

impl std::error::Error for CredentialSetupError {}

/// Resolve the credential from CLI (`--api-key VALUE` / `--api-key=VALUE`) or
/// from the environment variable named by the composition's `apiKeyEnv`.
/// `lookup` is injected so the logic is testable without touching the process
/// environment. Absence, blank values and malformed flags are all errors;
/// there is deliberately no demo fallback.
pub(super) fn resolve_credential<I>(
    args: I,
    lookup: impl Fn(&str) -> Option<String>,
    env_name: &str,
) -> Result<ResolvedCredential, CredentialSetupError>
where
    I: IntoIterator<Item = String>,
{
    let mut from_cli: Option<String> = None;
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        if let Some(tail) = arg.strip_prefix(API_KEY_FLAG) {
            let value = if let Some(value) = tail.strip_prefix('=') {
                value.to_owned()
            } else {
                if !tail.is_empty() {
                    return Err(CredentialSetupError::MalformedFlag(redact_flag_arg(&arg)));
                }
                iter.next()
                    .ok_or_else(|| CredentialSetupError::MalformedFlag(redact_flag_arg(&arg)))?
            };
            // A value that looks like another flag is a typo; a blank value is
            // classified later as `Empty` so the message names the source.
            if value.starts_with('-') {
                return Err(CredentialSetupError::MalformedFlag(redact_flag_arg(&arg)));
            }
            if from_cli.replace(value).is_some() {
                return Err(CredentialSetupError::DuplicateFlag);
            }
        } else {
            return Err(CredentialSetupError::UnknownFlag(redact_flag_arg(&arg)));
        }
    }

    let (key, source) = if let Some(key) = from_cli {
        (key, CredentialSource::Cli)
    } else {
        (
            lookup(env_name).ok_or_else(|| CredentialSetupError::Missing {
                env_name: env_name.to_owned(),
            })?,
            CredentialSource::Env(env_name.to_owned()),
        )
    };
    let key = key.trim().to_owned();
    if key.is_empty() {
        return Err(CredentialSetupError::Empty {
            source: source.label(),
        });
    }
    Ok(ResolvedCredential { key, source })
}

/// Env snapshot handed to the LLM port: exactly one entry under the name the
/// composition configured. The port's own `resolve_api_key` then succeeds only
/// because the host supplied a validated, non-empty credential.
pub(super) fn llm_env(
    key_env_name: &str,
    resolved: &ResolvedCredential,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    env.insert(key_env_name.to_owned(), resolved.key.clone());
    env
}

/// `apiKeyEnv` from the fixture config (default `DEEPSEEK_API_KEY`) decides
/// which variable the port reads; the host and the port agree by construction.
pub(super) fn llm_key_env_name(composition: &Composition) -> String {
    composition
        .entries
        .iter()
        .find(|entry| entry.id == "llm-deepseek")
        .map(|entry| deepseek_config(&entry.config).api_key_env)
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_API_KEY_ENV.to_owned())
}

#[cfg(test)]
mod tests {
    use cordis_rs::config::Value;

    use super::*;
    use crate::config::parsed_composition;

    fn cli_args(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| (*part).to_owned()).collect()
    }

    fn env_lookup<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        }
    }

    #[test]
    fn api_key_cli_flag_wins_over_environment() {
        let resolved = resolve_credential(
            cli_args(&["--api-key", "cli-secret"]),
            env_lookup(&[("DEEPSEEK_API_KEY", "env-secret")]),
            "DEEPSEEK_API_KEY",
        )
        .unwrap();
        assert_eq!(resolved.key, "cli-secret");
        assert_eq!(resolved.source, CredentialSource::Cli);
    }

    #[test]
    fn api_key_equals_form_env_name_and_config_override_are_honoured() {
        let from_equals = resolve_credential(
            cli_args(&["--api-key=cli-secret"]),
            |_| None,
            "DEEPSEEK_API_KEY",
        )
        .unwrap();
        assert_eq!(from_equals.key, "cli-secret");

        let from_env = resolve_credential(
            cli_args(&[]),
            env_lookup(&[("CUSTOM_KEY", "custom-secret")]),
            "CUSTOM_KEY",
        )
        .unwrap();
        assert_eq!(from_env.key, "custom-secret");
        assert_eq!(
            from_env.source,
            CredentialSource::Env("CUSTOM_KEY".to_owned())
        );

        // The env name itself comes from the fixture config (`apiKeyEnv`).
        let mut config = BTreeMap::new();
        config.insert(
            "apiKeyEnv".to_owned(),
            Value::String("CUSTOM_KEY".to_owned()),
        );
        assert_eq!(
            deepseek_config(&Value::Object(config)).api_key_env,
            "CUSTOM_KEY"
        );
    }

    #[test]
    fn missing_api_key_fails_closed_without_a_placeholder() {
        let error = resolve_credential(cli_args(&[]), |_| None, "DEEPSEEK_API_KEY").unwrap_err();
        assert_eq!(
            error,
            CredentialSetupError::Missing {
                env_name: "DEEPSEEK_API_KEY".to_owned()
            }
        );
        let message = error.to_string();
        assert!(message.contains("DEEPSEEK_API_KEY"));
        assert!(
            !message.contains("sk-demo"),
            "no demo credential may be suggested"
        );
    }

    #[test]
    fn blank_cli_or_env_value_is_rejected() {
        assert_eq!(
            resolve_credential(
                cli_args(&["--api-key", "  \t "]),
                |_| None,
                "DEEPSEEK_API_KEY"
            )
            .unwrap_err(),
            CredentialSetupError::Empty {
                source: API_KEY_FLAG.to_owned()
            }
        );
        assert_eq!(
            resolve_credential(
                cli_args(&[]),
                |_| Some("   ".to_owned()),
                "DEEPSEEK_API_KEY"
            )
            .unwrap_err(),
            CredentialSetupError::Empty {
                source: "env:DEEPSEEK_API_KEY".to_owned()
            }
        );
    }

    #[test]
    fn malformed_unknown_and_duplicated_flags_are_rejected() {
        assert!(matches!(
            resolve_credential(cli_args(&["--api-key"]), |_| None, "DEEPSEEK_API_KEY").unwrap_err(),
            CredentialSetupError::MalformedFlag(_)
        ));
        assert!(matches!(
            resolve_credential(
                cli_args(&["--api-ke", "secret"]),
                |_| None,
                "DEEPSEEK_API_KEY"
            )
            .unwrap_err(),
            CredentialSetupError::UnknownFlag(_)
        ));
        assert_eq!(
            resolve_credential(
                cli_args(&["--api-key", "a", "--api-key", "b"]),
                |_| None,
                "DEEPSEEK_API_KEY"
            )
            .unwrap_err(),
            CredentialSetupError::DuplicateFlag
        );
    }

    #[test]
    fn credential_env_map_uses_the_configured_name_and_resolved_key() {
        let composition = parsed_composition("1");
        let name = llm_key_env_name(&composition);
        assert_eq!(
            name, "DEEPSEEK_API_KEY",
            "fixture has no apiKeyEnv override"
        );
        let resolved =
            resolve_credential(cli_args(&["--api-key", "real-key"]), |_| None, &name).unwrap();
        let env = llm_env(&name, &resolved);
        assert_eq!(env.len(), 1);
        assert_eq!(
            env.get("DEEPSEEK_API_KEY").map(String::as_str),
            Some("real-key")
        );
        assert!(!env.values().any(|value| value == "sk-demo"));
    }

    #[test]
    fn resolved_credential_debug_and_flag_errors_redact_secrets() {
        let resolved = resolve_credential(
            cli_args(&["--api-key", "sk-super-secret"]),
            |_| None,
            "DEEPSEEK_API_KEY",
        )
        .unwrap();
        let debug = format!("{resolved:?}");
        assert!(
            !debug.contains("sk-super-secret"),
            "leaked in Debug: {debug}"
        );
        assert!(debug.contains("[REDACTED]"));

        let malformed = resolve_credential(
            cli_args(&["--api-key=-sk-secret-dash"]),
            |_| None,
            "DEEPSEEK_API_KEY",
        )
        .unwrap_err()
        .to_string();
        assert!(!malformed.contains("sk-secret-dash"), "leaked: {malformed}");
        assert!(malformed.contains("--api-key=[REDACTED]"));

        let unknown = resolve_credential(
            cli_args(&["--api-ke=sk-secret-typo"]),
            |_| None,
            "DEEPSEEK_API_KEY",
        )
        .unwrap_err()
        .to_string();
        assert!(!unknown.contains("sk-secret-typo"), "leaked: {unknown}");
        assert!(unknown.contains("--api-ke=[REDACTED]"));
    }
}
