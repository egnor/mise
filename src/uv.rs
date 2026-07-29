use crate::cli::args::BackendArg;
use crate::config::env_directive::venv::{Venv, create_python_venv, load_venv};
use crate::config::{Config, Settings};
use crate::env_diff::EnvMap;
use crate::file::display_path;
use crate::toolset::Toolset;
use crate::{dirs, env, file};
use std::path::{Path, PathBuf};
use std::sync::LazyLock as Lazy;
use std::{collections::HashMap, sync::Arc};
use tokio::sync::OnceCell;

// use a mutex to prevent deadlocks that occurs due to reentrantly initialization
// when resolving the venv path or env vars
static UV_VENV: Lazy<OnceCell<Option<Venv>>> = Lazy::new(Default::default);
// the venv dir uv_venv resolved, recorded even when no venv was sourced so the
// env cache can watch the location for a venv appearing or disappearing later
static UV_VENV_PATH: Lazy<OnceCell<Option<PathBuf>>> = Lazy::new(Default::default);

pub async fn uv_venv(config: &Arc<Config>, ts: &Toolset) -> &'static Option<Venv> {
    UV_VENV
        .get_or_init(async || {
            let settings = Settings::get();
            let uv_auto = settings.python.uv_venv_auto;
            if !uv_auto.should_source() {
                return None;
            }
            let uv_root = uv_root()?;
            // Values produced late by `tools = true` directives or env plugins are
            // intentionally not consulted here -- resolving them would re-enter
            // environment resolution while it is still in progress.
            let mise_env: EnvMap = config
                .env()
                .await
                .map(|env| env.into_iter().collect())
                .unwrap_or_default();
            let uv_project_environment = mise_env
                .get("UV_PROJECT_ENVIRONMENT")
                .or_else(|| env::PRISTINE_ENV.get("UV_PROJECT_ENVIRONMENT"))
                .map(|s| s.as_str());
            let venv_path = resolve_venv_path(&uv_root, uv_project_environment);
            let _ = UV_VENV_PATH.set(Some(venv_path.clone()));
            if !venv_path.exists() {
                if uv_auto.should_create() {
                    match create_python_venv(
                        config, ts, &venv_path, mise_env, None, None, None, true,
                    )
                    .await
                    {
                        Ok(true) => {}            // venv created successfully, fall through to load it
                        Ok(false) => return None, // uv not available, venv not created
                        Err(err) => {
                            warn_once!(
                                "uv venv creation failed at: {p}\n\n{err}",
                                p = display_path(&venv_path)
                            );
                            return None;
                        }
                    }
                } else {
                    if !deps_uv_enabled(config, &uv_root) {
                        warn_once!(
                            "uv venv not found at: {p}\n\n\
                            To create it, run a `uv` command like `uv sync` or `uv venv`. \
                            Alternatively, enable `[deps.uv]` and run `mise deps`.",
                            p = display_path(&venv_path)
                        );
                    }
                    return None;
                }
            }

            let mut extra_env = HashMap::new();
            // Set UV_PYTHON for legacy behavior
            if uv_auto.is_legacy_true()
                && let Some(python_tv) = ts.versions.get(&BackendArg::from("python"))
                && let Some(tv) = python_tv.versions.first()
            {
                extra_env.insert("UV_PYTHON".to_string(), tv.version.to_string());
            }
            Some(load_venv(&venv_path, extra_env))
        })
        .await
}

pub(crate) fn uv_root() -> Option<PathBuf> {
    file::find_up(dirs::CWD.as_ref()?, &["uv.lock"]).map(|p| p.parent().unwrap().to_path_buf())
}

/// The venv dir uv will use for this project: `UV_PROJECT_ENVIRONMENT` if set
/// (relative paths resolve from the uv workspace root, matching uv), otherwise
/// `<uv_root>/.venv`. An empty value is treated as unset, matching uv.
pub(crate) fn resolve_venv_path(uv_root: &Path, uv_project_environment: Option<&str>) -> PathBuf {
    match uv_project_environment.filter(|v| !v.is_empty()) {
        Some(v) => {
            let path = PathBuf::from(v);
            if path.is_absolute() {
                path
            } else {
                uv_root.join(path)
            }
        }
        None => uv_root.join(".venv"),
    }
}

/// The venv dir resolved by `uv_venv`, if it has run. Used by the env cache to
/// watch the resolved location -- the cache key itself is computed before mise
/// env resolution, so it cannot see a `[env]`-provided `UV_PROJECT_ENVIRONMENT`.
pub(crate) fn resolved_venv_path() -> Option<PathBuf> {
    UV_VENV_PATH.get().cloned().flatten()
}

fn deps_uv_enabled(config: &Config, uv_root: &Path) -> bool {
    config.config_files.values().any(|cf| {
        if cf.config_root() != uv_root {
            return false;
        }
        cf.deps_config()
            .is_some_and(|deps| deps.providers.contains_key("uv"))
    })
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;

    #[test]
    fn test_resolve_venv_path() {
        let root = Path::new("/proj");
        assert_eq!(resolve_venv_path(root, None), PathBuf::from("/proj/.venv"));
        assert_eq!(
            resolve_venv_path(root, Some("")),
            PathBuf::from("/proj/.venv")
        );
        assert_eq!(
            resolve_venv_path(root, Some("my.venv")),
            PathBuf::from("/proj/my.venv")
        );
        assert_eq!(
            resolve_venv_path(root, Some(".cache/native/venv")),
            PathBuf::from("/proj/.cache/native/venv")
        );
        assert_eq!(
            resolve_venv_path(root, Some("/abs/venv")),
            PathBuf::from("/abs/venv")
        );
    }
}
