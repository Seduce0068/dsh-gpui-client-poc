use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Base directory for persistent state, following the XDG state-home
/// convention: `$XDG_STATE_HOME` when it is absolute, otherwise
/// `$HOME/.local/state` (temp dir only as a last resort).
pub(super) fn xdg_state_home_from(xdg: Option<&OsStr>, home: Option<&OsStr>) -> PathBuf {
    if let Some(raw) = xdg {
        let candidate = PathBuf::from(raw);
        if !raw.is_empty() && candidate.is_absolute() {
            return candidate;
        }
    }
    if let Some(raw) = home {
        let candidate = PathBuf::from(raw);
        if !raw.is_empty() && candidate.is_absolute() {
            return candidate.join(".local/state");
        }
    }
    std::env::temp_dir()
}

pub(super) fn xdg_state_home() -> PathBuf {
    xdg_state_home_from(
        std::env::var_os("XDG_STATE_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
    )
}

/// The two state locations used by one run.
///
/// `stable` is derived from the app id and the user, never the pid, so a
/// restarted process resolves the same directory and reads the toggle choices
/// saved by its predecessor. `process` is pid-scoped run scratch, so
/// concurrent runs still cannot clobber each other's temporary files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct StateDirs {
    pub(super) stable: PathBuf,
    pub(super) process: PathBuf,
}

/// Reduce an environment-provided user id to one safe path component. Without
/// this, a value such as `../../etc` could escape `base` through `Path::join`.
pub(super) fn sanitize_id_component(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .take(64)
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('_');
    if trimmed.is_empty() {
        "unknown".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Stable user id from the usual environment names, with a safe fallback.
fn stable_user() -> String {
    std::env::var_os("USER")
        .or_else(|| std::env::var_os("USERNAME"))
        .filter(|value| !value.is_empty())
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Pure path computation, kept separate from I/O so the restart case (same
/// app + user, different pid) can be tested directly.
pub(super) fn state_dirs_for(base: &Path, app: &str, user: &str, pid: u32) -> StateDirs {
    let root = base.join(app);
    StateDirs {
        stable: root.join(format!("user-{}", sanitize_id_component(user))),
        process: root.join(format!("pid-{pid}")),
    }
}

fn ensure_private_dir(path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!(
                        "refusing to use symlink state directory: {}",
                        path.display()
                    ),
                ));
            }
            if !meta.is_dir() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    format!("state path is not a directory: {}", path.display()),
                ));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                std::fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(path)?;
            }
            #[cfg(not(unix))]
            {
                std::fs::create_dir_all(path)?;
            }
        }
        Err(error) => return Err(error),
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Resolve and create both directories under `base`. `ensure_private_dir` is
/// idempotent, non-destructive, rejects symlinks, and restricts permissions.
pub(super) fn prepare_state_dir_at(base: &Path, app: &str) -> Result<StateDirs, std::io::Error> {
    let dirs = state_dirs_for(base, app, &stable_user(), std::process::id());
    let root = base.join(app);
    ensure_private_dir(&root)?;
    ensure_private_dir(&dirs.stable)?;
    ensure_private_dir(&dirs.process)?;
    Ok(dirs)
}

pub(super) fn prepare_state_dir(app: &str) -> Result<StateDirs, std::io::Error> {
    prepare_state_dir_at(&xdg_state_home(), app)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cordis_rs::loader::CompositionState;

    fn test_base(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "dsh-entries-state-test-{}-{label}",
            std::process::id()
        ))
    }

    #[test]
    fn state_dirs_use_stable_user_id_and_pid_scratch() {
        let base = test_base("dirs");
        let dirs = state_dirs_for(&base, "cordis-entries-toggle", "testuser", 4321);
        assert_eq!(
            dirs.stable,
            base.join("cordis-entries-toggle/user-testuser")
        );
        assert_eq!(dirs.process, base.join("cordis-entries-toggle/pid-4321"));
        assert!(dirs.stable.starts_with(&base));
        assert!(dirs.process.starts_with(&base));
        assert!(xdg_state_home().is_absolute());
    }

    #[test]
    fn saved_toggle_state_is_read_after_restart_pid_change() {
        // A restart is exactly this: same app + user, new pid. The enable/disable
        // choices saved by the old process must still be loaded by the new one.
        let base = test_base("restart");
        let before = state_dirs_for(&base, "cordis-entries-toggle", "testuser", 1000);
        let after = state_dirs_for(&base, "cordis-entries-toggle", "testuser", 2000);
        assert_eq!(before.stable, after.stable);
        assert_ne!(before.process, after.process);

        std::fs::create_dir_all(&before.stable).unwrap();
        let path = before.stable.join("entries-state.json");
        let mut saved = CompositionState::new();
        saved.set("tool-subagent", false);
        saved.save(&path).unwrap();

        // The restarted process resolves the same path via its new pid dir.
        let restored_path = after.stable.join("entries-state.json");
        assert_eq!(restored_path, path);
        let restored = CompositionState::load(&restored_path);
        assert_eq!(restored, saved);
        assert!(!restored.is_enabled("tool-subagent", true));

        std::fs::remove_file(&path).unwrap();
        let _ = std::fs::remove_dir(&after.stable);
        let _ = std::fs::remove_dir(after.stable.parent().unwrap());
        let _ = std::fs::remove_dir(&base);
    }

    #[test]
    fn user_id_is_sanitized_to_one_safe_component() {
        assert_eq!(sanitize_id_component("testuser"), "testuser");
        assert_eq!(sanitize_id_component("a/b c"), "a_b_c");
        assert_eq!(sanitize_id_component("../../etc"), "etc");
        assert_eq!(sanitize_id_component(".."), "unknown");
        assert_eq!(sanitize_id_component(""), "unknown");

        let base = test_base("sanitize");
        let dirs = state_dirs_for(&base, "cordis-entries-toggle", "../../etc", 7);
        assert!(
            dirs.stable.starts_with(&base),
            "user id must not escape base"
        );
        assert_eq!(dirs.stable.file_name().unwrap(), "user-etc");
    }

    #[test]
    fn prepare_state_dir_keeps_existing_files() {
        let base = test_base("preserve");
        let first = prepare_state_dir_at(&base, "cordis-entries-toggle").unwrap();
        assert!(first.stable.is_dir());
        assert!(first.process.is_dir());
        let sentinel = first.stable.join("keep-me.txt");
        std::fs::write(&sentinel, "persist").unwrap();

        let second = prepare_state_dir_at(&base, "cordis-entries-toggle").unwrap();
        assert_eq!(first, second);
        assert_eq!(
            std::fs::read_to_string(second.stable.join("keep-me.txt")).unwrap(),
            "persist"
        );

        std::fs::remove_file(&sentinel).unwrap();
        let _ = std::fs::remove_dir(&second.stable);
        let _ = std::fs::remove_dir(&second.process);
        let _ = std::fs::remove_dir(second.stable.parent().unwrap());
        let _ = std::fs::remove_dir(&base);
    }

    #[test]
    fn state_json_save_is_atomic_and_surfaces_errors() {
        let base = test_base("json");
        let dirs = prepare_state_dir_at(&base, "cordis-entries-toggle").unwrap();
        let dir = &dirs.stable;
        let path = dir.join("entries-state.json");
        let mut saved = CompositionState::new();
        saved.set("entry-a", true);
        saved.set("entry-b", false);

        // `CompositionState::save` reuses the sibling temp file + rename
        // protocol: the final file appears in one step and the temp is gone.
        saved.save(&path).unwrap();
        assert!(!path.with_extension("tmp").exists());
        let value: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(value["entry-a"], serde_json::json!(true));
        assert_eq!(value["entry-b"], serde_json::json!(false));
        assert_eq!(CompositionState::load(&path), saved);

        // A failed write must produce Err so the UI can visualize it.
        let blocked = dir.join("not-a-directory");
        std::fs::write(&blocked, "occupied").unwrap();
        assert!(saved.save(blocked.join("state.json")).is_err());

        std::fs::remove_file(&path).unwrap();
        std::fs::remove_file(&blocked).unwrap();
        let _ = std::fs::remove_dir(dir);
        let _ = std::fs::remove_dir(&dirs.process);
        let _ = std::fs::remove_dir(dir.parent().unwrap());
        let _ = std::fs::remove_dir(&base);
    }

    #[test]
    fn xdg_state_home_rejects_relative_home() {
        let resolved = xdg_state_home_from(None, Some(OsStr::new("relative/home")));
        assert_eq!(resolved, std::env::temp_dir());
    }

    #[cfg(unix)]
    #[test]
    fn prepare_state_dir_rejects_symlink_and_sets_0700() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let base = std::env::temp_dir().join(format!(
            "dsh-gpui-entries-symlink-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let target = base.join("target");
        std::fs::create_dir_all(&target).unwrap();
        let app_root = base.join("cordis-entries-toggle");
        symlink(&target, &app_root).unwrap();

        let err = prepare_state_dir_at(&base, "cordis-entries-toggle").unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);

        std::fs::remove_file(&app_root).unwrap();
        let dirs = prepare_state_dir_at(&base, "cordis-entries-toggle").unwrap();
        let mode = std::fs::metadata(&dirs.stable)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);
        let _ = std::fs::remove_dir_all(&base);
    }
}
