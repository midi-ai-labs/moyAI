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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    python_cli_usage: Option<String>,
    named_lean_checker: Option<std::path::PathBuf>,
}

fn python_cli_usage(commands: &[String], packages: &[String]) -> Option<String> {
    const USAGE: &str = "Check pulp.listSolvers(onlyAvailable=True) in the project interpreter. \
        If it lists HiGHS_CMD, use pulp.HiGHS_CMD(msg=False) for the HiGHS executable. \
        A successful solve confirms execution.";
    let highs = commands.iter().any(|name| name == "highs");
    let pulp = packages.iter().any(|entry| {
        entry
            .split_once(' ')
            .is_some_and(|(name, _)| name.eq_ignore_ascii_case("pulp"))
    });
    (highs && pulp).then(|| USAGE.to_owned())
}

impl ProjectTools {
    pub(super) fn discover(workspace: &Workspace, shell: &ShellConfig) -> Self {
        let environment = captured_process_environment(shell);
        let commands_on_shell_path: Vec<_> = ["uv", "python", "highs"]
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
        let locked_packages_with_local_metadata = local_packages(workspace);
        Self {
            python_cli_usage: python_cli_usage(
                &commands_on_shell_path,
                &locked_packages_with_local_metadata,
            ),
            commands_on_shell_path,
            locked_packages_with_local_metadata,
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

#[cfg(test)]
mod tests {
    use super::python_cli_usage;

    #[test]
    fn cli_usage_requires_both_a_local_package_and_its_command() {
        let highs = ["highs".to_owned()];
        let pulp = ["PuLP 3.3.0".to_owned()];
        assert!(python_cli_usage(&[], &pulp).is_none());
        assert!(python_cli_usage(&highs, &["pulp_utils 1.0".to_owned()]).is_none());
        assert!(python_cli_usage(&highs, &pulp).is_some());
    }
}
