use std::io::Read;

use serde::{Deserialize, Serialize};

use crate::config::ShellConfig;
use crate::tool::executable::ResolvedExecutable;
use crate::tool::sandbox_process::captured_process_environment;
use crate::workspace::{AccessKind, PathGuard, Workspace};

/// Discovery only reads metadata. Commands still go through normal shell admission.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectTools {
    commands_on_shell_path: Vec<String>,
    locked_packages_with_local_metadata: Vec<String>,
    named_lean_checker: Option<std::path::PathBuf>,
}

impl ProjectTools {
    pub(super) fn discover(workspace: &Workspace, shell: &ShellConfig) -> Self {
        let environment = captured_process_environment(shell);
        let commands_on_shell_path = ["uv", "python", "highs"]
            .into_iter()
            .filter(|name| {
                ResolvedExecutable::discover_shell_from_captured_search_path(
                    name,
                    &environment,
                    workspace.authority_root(),
                )
                .is_ok()
            })
            .map(str::to_owned)
            .collect();
        Self {
            commands_on_shell_path,
            locked_packages_with_local_metadata: local_packages(workspace),
            named_lean_checker: crate::runtime::lean::named_checker(),
        }
    }
}

fn project_text(workspace: &Workspace, relative: &str, limit: u64) -> Option<String> {
    let path =
        PathGuard::require_path(workspace, &workspace.cwd.join(relative), AccessKind::Read).ok()?;
    if !path.inside_workspace {
        return None;
    }
    let file = PathGuard::open_validated_read_file(&path).ok()?;
    let mut text = String::new();
    file.take(limit + 1).read_to_string(&mut text).ok()?;
    (text.len() as u64 <= limit).then_some(text)
}

fn local_packages(workspace: &Workspace) -> Vec<String> {
    #[derive(Deserialize)]
    struct Lock {
        package: Vec<Package>,
    }
    #[derive(Deserialize)]
    struct Package {
        name: String,
        version: String,
    }
    let Some(lock) = project_text(workspace, "uv.lock", 256 * 1024)
        .and_then(|text| toml::from_str::<Lock>(&text).ok())
    else {
        return Vec::new();
    };
    let mut installed = Vec::new();
    for package in lock.package.iter().take(32) {
        let safe = |s: &str| {
            !s.is_empty()
                && s.len() <= 128
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.+".contains(&b))
        };
        if !safe(&package.name) || !safe(&package.version) {
            continue;
        }
        let normalized = package.name.replace('-', "_");
        let metadata = format!(
            ".venv/Lib/site-packages/{normalized}-{}.dist-info/METADATA",
            package.version
        );
        let Some(text) = project_text(workspace, &metadata, 64 * 1024) else {
            continue;
        };
        let mut headers = text.lines().take_while(|s| !s.is_empty());
        let name = headers.clone().find_map(|s| s.strip_prefix("Name: "));
        let version = headers.find_map(|s| s.strip_prefix("Version: "));
        if let (Some(name), Some(version)) = (name, version)
            && name.replace('_', "-").eq_ignore_ascii_case(&package.name)
            && version == package.version
        {
            installed.push(format!("{name} {version}"));
        }
    }
    installed
}
