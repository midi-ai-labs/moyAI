//! Launch the independently installed Hub, or the Hub in an unpacked package.
//! No PATH search, download, or transfer of human credentials.

use std::path::{Path, PathBuf};

fn regular_installation_file(path: &Path) -> Result<(), String> {
    let path = camino::Utf8Path::from_path(path).ok_or("Hubの配置先がUTF-8ではありません。")?;
    crate::user_data::assert_regular_tree(path).map_err(|error| {
        format!("Hubの配置先を確認できません。通常のフォルダーへ導入してください。\n{error}")
    })
}

/// The installed Hub is trusted by its place: Program Files\moyAI\Hub, which
/// only administrators can change. This holds for the Hub installer (MSI) and
/// for the earlier script setup alike, so no installation record is needed.
fn resolve_hub(desktop: &Path, installed_root: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(root) = installed_root.filter(|root| root.exists()) {
        let hub = root.join("moyai-hub.exe");
        regular_installation_file(&hub)?;
        let image =
            std::fs::File::open(&hub).map_err(|error| format!("Hub本体を開けません: {error}"))?;
        #[cfg(windows)]
        crate::sandbox_broker::verify_protected(&image).map_err(|error| {
            format!(
                "Hub本体を管理者以外も変更できる状態のため、起動しません。Hubを導入し直してください。\n{error}"
            )
        })?;
        drop(image);
        return Ok(hub);
    }
    bundled_hub(desktop)
}

fn bundled_hub(desktop: &Path) -> Result<PathBuf, String> {
    let bin = desktop
        .parent()
        .ok_or("Desktop installation path is unavailable")?;
    let app = bin
        .parent()
        .ok_or("Desktop installation path is unavailable")?;
    if bin.file_name().is_none_or(|name| name != "bin")
        || app.file_name().is_none_or(|name| name != "app")
    {
        return Err(
            "Hub単体版のSetup-Hub.cmdで導入してください。既存のHubは管理PCから起動できます。"
                .into(),
        );
    }
    let root = app
        .parent()
        .ok_or("Desktop installation path is unavailable")?;
    let hub = root.join("hub/bin/moyai-hub.exe");
    if !hub.is_file() {
        return Err("この配布物にチーム管理用Hubがありません。Hub単体版のSetup-Hub.cmdで導入するか、既存の管理PCでHubを起動してください。保存済みデータの初期化は不要です。".into());
    }
    regular_installation_file(&hub)?;
    Ok(hub)
}

pub fn launch_team_setup() -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let desktop = std::env::current_exe().map_err(|error| error.to_string())?;
        let installed = super::installer::moyai_program_files()?.join("Hub");
        let hub = resolve_hub(&desktop, Some(&installed))?;
        let output = std::process::Command::new(&hub)
            .arg("--launch")
            .current_dir(hub.parent().expect("bundled executable parent"))
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW; Hub opens its authenticated browser.
            .output()
            .map_err(|error| format!("チーム管理を起動できませんでした: {error}"))?;
        if !output.status.success() {
            return Err(format!(
                "チーム管理を起動できませんでした。既存Hubの状態と導入先を確認してください。\n{}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        Err("このチーム管理の起動入口はWindows配布物で利用できます。".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_only_the_bundled_hub_and_reports_missing_component() {
        let root = tempfile::tempdir().unwrap();
        let desktop = root.path().join("app/bin/moyai-desktop.exe");
        assert!(bundled_hub(&desktop).unwrap_err().contains("Hub単体版"));
        let hub = root.path().join("hub/bin/moyai-hub.exe");
        std::fs::create_dir_all(hub.parent().unwrap()).unwrap();
        std::fs::write(&hub, b"fixture").unwrap();
        assert_eq!(bundled_hub(&desktop).unwrap(), hub);
        assert!(bundled_hub(&root.path().join("target/debug/moyai-desktop.exe")).is_err());
    }

    #[test]
    fn installed_hub_must_be_changeable_only_by_administrators() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("Hub");
        std::fs::create_dir(&root).unwrap();
        let desktop = fixture.path().join("Desktop/app/bin/moyai-desktop.exe");
        assert!(resolve_hub(&desktop, Some(&root)).is_err());
        // A file the current user created can be replaced by that user.
        std::fs::write(root.join("moyai-hub.exe"), b"user-writable Hub").unwrap();
        let error = resolve_hub(&desktop, Some(&root)).unwrap_err();
        assert!(error.contains("管理者以外"), "{error}");
        // Without an installed Hub, only the bundled layout is considered.
        let missing = fixture.path().join("missing");
        assert!(
            resolve_hub(&desktop, Some(&missing))
                .unwrap_err()
                .contains("Hub単体版")
        );
    }
}
