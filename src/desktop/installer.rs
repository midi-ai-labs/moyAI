//! Steps the Windows Installer package (installer/Package.wxs) runs with
//! moyai-desktop.exe, and the one-time cleanup of the script-based installation
//! the package replaces.
//!
//! The legacy cleanup (`migrate_legacy_*`, `remove_legacy_user_registrations`)
//! exists only for PCs that still carry the script-based Setup. Retire it with
//! that Setup (REC-WINDOWS-INSTALLER-01, stage 5) once supported upgrades no
//! longer start from a script-based version.
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

/// Files the MSI places under `Program Files\moyAI\Desktop`. The legacy record
/// also lists them, but the MSI has replaced them before the cleanup runs.
const DESKTOP_MSI_FILES: [&str; 7] = [
    "app/bin/moyai.exe",
    "app/bin/moyai-desktop.exe",
    "app/bin/moyai-runner.exe",
    "app/bin/moyai-sandbox.exe",
    "app/maintenance/moyai-cleanup-desktop.exe",
    "LICENSE",
    "THIRD_PARTY_NOTICES.txt",
];
/// The MSI's file under `Program Files\moyAI\SandboxService`.
const SANDBOX_MSI_FILES: [&str; 1] = ["moyai-sandbox.exe"];
const COMPONENT_RECORD: &str = "machine-component.json";
const SANDBOX_RECORD: &str = "installation.json";

/// An internal step of the Desktop MSI. Each is the only argument.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// After the files are in place, as an administrator: remove what the
    /// script-based Setup left and the MSI does not own.
    InstallMachine,
    /// On removal, as the person removing: remove this person's logon start
    /// of the Runner in this installation.
    UninstallUser,
}

impl Step {
    pub fn parse(args: &[OsString]) -> Option<Self> {
        match args {
            [arg] if arg == "--installer-install-machine" => Some(Self::InstallMachine),
            [arg] if arg == "--installer-uninstall-user" => Some(Self::UninstallUser),
            _ => None,
        }
    }
}

/// Run a step. Messages are in English because Windows Installer logs them in
/// the system code page. A failure is reported, never forced through.
pub fn run(step: Step) -> std::process::ExitCode {
    let result = match step {
        Step::InstallMachine => install_machine(),
        Step::UninstallUser => uninstall_user(),
    };
    match result {
        Ok(lines) => {
            for line in lines {
                println!("{line}");
            }
            std::process::ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn install_machine() -> Result<Vec<String>, String> {
    let base = moyai_program_files()?;
    let mut lines = Vec::new();
    let desktop = migrate_legacy_component(&base.join("Desktop"), "Desktop", &DESKTOP_MSI_FILES)?;
    lines.extend(describe("Desktop", &desktop));
    let sandbox = base.join("SandboxService");
    let had_sandbox_record = sandbox.join(SANDBOX_RECORD).exists();
    let service = migrate_legacy_sandbox(&sandbox)?;
    lines.extend(describe("SandboxService", &service));
    if had_sandbox_record {
        lines.push(remove_legacy_service(&sandbox.join("moyai-sandbox.exe"))?);
    }
    Ok(lines)
}

fn uninstall_user() -> Result<Vec<String>, String> {
    Ok(vec![
        match crate::runner::autostart::remove_adjacent_runner() {
            Ok(()) => "Runner logon start of this installation: removed or absent.".into(),
            Err(error) => format!("Runner logon start kept: {error}"),
        },
    ])
}

fn describe(name: &str, cleanup: &LegacyCleanup) -> Vec<String> {
    let mut lines = Vec::new();
    if !cleanup.removed.is_empty() {
        lines.push(format!(
            "{name}: removed {} files of the script-based setup.",
            cleanup.removed.len()
        ));
    }
    for path in &cleanup.kept {
        lines.push(format!(
            "{name}: kept changed file {path} and its setup record."
        ));
    }
    lines
}

/// `Program Files\moyAI`, from the operating system rather than the
/// environment, so a changed variable cannot move the trusted location.
pub(crate) fn moyai_program_files() -> Result<PathBuf, String> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::{
            System::Com::CoTaskMemFree,
            UI::Shell::{FOLDERID_ProgramFiles, SHGetKnownFolderPath},
        };
        let mut value = std::ptr::null_mut();
        let status = unsafe {
            SHGetKnownFolderPath(&FOLDERID_ProgramFiles, 0, std::ptr::null_mut(), &mut value)
        };
        if status < 0 || value.is_null() {
            return Err("Program Filesの場所を確認できません。".into());
        }
        let mut length = 0;
        while unsafe { *value.add(length) } != 0 {
            length += 1;
        }
        let path = String::from_utf16(unsafe { std::slice::from_raw_parts(value, length) });
        unsafe { CoTaskMemFree(value.cast()) };
        Ok(PathBuf::from(path.map_err(|error| error.to_string())?).join("moyAI"))
    }
    #[cfg(not(windows))]
    {
        Err("Program Files is a Windows location.".into())
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct LegacyCleanup {
    pub removed: Vec<String>,
    /// Listed files whose content changed since the script installed them.
    pub kept: Vec<String>,
}

fn relative_file(path: &str) -> Option<PathBuf> {
    let path = Path::new(path);
    let normal = path
        .components()
        .all(|part| matches!(part, Component::Normal(_)));
    (normal && !path.as_os_str().is_empty() && !path.to_string_lossy().contains(':'))
        .then(|| path.to_path_buf())
}

fn same_directory(a: &Path, b: &Path) -> bool {
    let normalize = |path: &Path| {
        path.to_string_lossy()
            .replace('/', "\\")
            .trim_start_matches("\\\\?\\")
            .trim_end_matches('\\')
            .to_lowercase()
    };
    normalize(a) == normalize(b)
}

fn read_record(path: &Path) -> Result<Option<serde_json::Value>, String> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("旧方式の導入記録を読み取れません: {error}")),
    };
    serde_json::from_slice(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes))
        .map(Some)
        .map_err(|_| "旧方式の導入記録の形式を確認できません。".into())
}

/// Remove the listed files whose SHA-256 still matches the record, except the
/// ones the MSI owns. A changed file stays together with the record, so
/// nothing of unknown ownership is deleted.
fn remove_recorded_files(
    root: &Path,
    record_path: &Path,
    files: &[(String, String)],
    msi_files: &[&str],
) -> Result<LegacyCleanup, String> {
    let mut cleanup = LegacyCleanup::default();
    let mut directories = Vec::new();
    for (path, expected) in files {
        let relative = relative_file(path).ok_or("旧方式の導入記録に不正なパスがあります。")?;
        if msi_files
            .iter()
            .any(|owned| owned.eq_ignore_ascii_case(&path.replace('\\', "/")))
        {
            continue;
        }
        let target = root.join(&relative);
        let body = match std::fs::read(&target) {
            Ok(body) => body,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(format!("旧方式のファイルを確認できません: {path}: {error}")),
        };
        if !format!("{:x}", Sha256::digest(&body)).eq_ignore_ascii_case(expected) {
            cleanup.kept.push(path.clone());
            continue;
        }
        std::fs::remove_file(&target)
            .map_err(|error| format!("旧方式のファイルを削除できません: {path}: {error}"))?;
        cleanup.removed.push(path.clone());
        let mut parent = relative.parent();
        while let Some(directory) = parent.filter(|p| !p.as_os_str().is_empty()) {
            directories.push(root.join(directory));
            parent = directory.parent();
        }
    }
    // Deepest first; a directory that still holds anything stays.
    directories.sort_by_key(|path| std::cmp::Reverse(path.components().count()));
    directories.dedup();
    for directory in directories {
        let _ = std::fs::remove_dir(directory);
    }
    if cleanup.kept.is_empty() {
        std::fs::remove_file(record_path)
            .map_err(|error| format!("旧方式の導入記録を削除できません: {error}"))?;
    }
    Ok(cleanup)
}

/// Clean `root` after the script-based Setup of `component` (Desktop).
pub fn migrate_legacy_component(
    root: &Path,
    component: &str,
    msi_files: &[&str],
) -> Result<LegacyCleanup, String> {
    let record_path = root.join(COMPONENT_RECORD);
    let Some(record) = read_record(&record_path)? else {
        return Ok(LegacyCleanup::default());
    };
    if record["schema"] != 1
        || record["product"] != "moyai-machine-component"
        || record["component"] != component
        || !same_directory(
            Path::new(record["install_root"].as_str().unwrap_or_default()),
            root,
        )
    {
        return Err(format!(
            "旧方式の導入記録がこの導入先の{component}のものではありません。"
        ));
    }
    let files = record["files"]
        .as_array()
        .ok_or("旧方式の導入記録にファイルの一覧がありません。")?
        .iter()
        .map(
            |file| match (file["path"].as_str(), file["sha256"].as_str()) {
                (Some(path), Some(sha)) => Ok((path.to_owned(), sha.to_owned())),
                _ => Err("旧方式の導入記録のファイルの形式を確認できません。".to_string()),
            },
        )
        .collect::<Result<Vec<_>, _>>()?;
    remove_recorded_files(root, &record_path, &files, msi_files)
}

/// Clean `Program Files\moyAI\SandboxService` after the script-based Setup.
pub fn migrate_legacy_sandbox(root: &Path) -> Result<LegacyCleanup, String> {
    let record_path = root.join(SANDBOX_RECORD);
    let Some(record) = read_record(&record_path)? else {
        return Ok(LegacyCleanup::default());
    };
    if record["schema"] != 1
        || record["product"] != "moyai-machine-sandbox"
        || record["service"] != crate::sandbox_broker::SERVICE_NAME
        || !same_directory(
            Path::new(record["install_root"].as_str().unwrap_or_default()),
            root,
        )
    {
        return Err("旧方式の導入記録がこの導入先の実行補助サービスのものではありません。".into());
    }
    let files = record["files"]
        .as_array()
        .ok_or("旧方式の導入記録にファイルの一覧がありません。")?
        .iter()
        .map(
            |file| match (file["name"].as_str(), file["sha256"].as_str()) {
                (Some(name), Some(sha)) => Ok((name.to_owned(), sha.to_owned())),
                _ => Err("旧方式の導入記録のファイルの形式を確認できません。".to_string()),
            },
        )
        .collect::<Result<Vec<_>, _>>()?;
    remove_recorded_files(root, &record_path, &files, &SANDBOX_MSI_FILES)
}

/// The Windows Installer creates `MoyAISandbox` itself and cannot take over a
/// registration that the script-based Setup made. Remove that registration
/// only when it is exactly the Setup's fixed form and the service is stopped.
#[cfg(windows)]
fn remove_legacy_service(image: &Path) -> Result<String, String> {
    use windows_sys::Win32::System::Services::*;
    let wide = |text: &str| -> Vec<u16> { text.encode_utf16().chain(Some(0)).collect() };
    struct Handle(SC_HANDLE);
    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe { CloseServiceHandle(self.0) };
        }
    }
    let manager = unsafe { OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT) };
    if manager.is_null() {
        return Err(format!(
            "Cannot open the service manager: {}",
            std::io::Error::last_os_error()
        ));
    }
    let manager = Handle(manager);
    let name = wide(crate::sandbox_broker::SERVICE_NAME);
    let raw = unsafe {
        OpenServiceW(
            manager.0,
            name.as_ptr(),
            SERVICE_QUERY_CONFIG | SERVICE_QUERY_STATUS | 0x0001_0000, // DELETE
        )
    };
    if raw.is_null() {
        return Ok("MoyAISandbox: no registration from the script-based setup.".into());
    }
    let service = Handle(raw);
    let mut needed = 0;
    unsafe { QueryServiceConfigW(service.0, std::ptr::null_mut(), 0, &mut needed) };
    let mut buffer = vec![
        0usize;
        (needed as usize)
            .div_ceil(std::mem::size_of::<usize>())
            .max(1)
    ];
    if unsafe { QueryServiceConfigW(service.0, buffer.as_mut_ptr().cast(), needed, &mut needed) }
        == 0
    {
        return Err(format!(
            "Cannot read the MoyAISandbox configuration: {}",
            std::io::Error::last_os_error()
        ));
    }
    let config = unsafe { &*buffer.as_ptr().cast::<QUERY_SERVICE_CONFIGW>() };
    let text = |pointer: *mut u16| -> String {
        if pointer.is_null() {
            return String::new();
        }
        let mut length = 0;
        while unsafe { *pointer.add(length) } != 0 {
            length += 1;
        }
        String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(pointer, length) })
    };
    let expected = format!("\"{}\" --service", image.display());
    if config.dwServiceType != SERVICE_WIN32_OWN_PROCESS
        || !text(config.lpBinaryPathName).eq_ignore_ascii_case(&expected)
        || !text(config.lpServiceStartName).eq_ignore_ascii_case("LocalSystem")
    {
        return Ok("MoyAISandbox: kept a registration that is not the setup's fixed form.".into());
    }
    let mut status: SERVICE_STATUS = unsafe { std::mem::zeroed() };
    if unsafe { QueryServiceStatus(service.0, &mut status) } == 0
        || status.dwCurrentState != SERVICE_STOPPED
    {
        return Ok("MoyAISandbox: kept the setup's registration because it is not stopped.".into());
    }
    if unsafe { DeleteService(service.0) } == 0 {
        return Err(format!(
            "Cannot remove the setup's MoyAISandbox registration: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok("MoyAISandbox: removed the script-based setup's registration.".into())
}

#[cfg(not(windows))]
fn remove_legacy_service(_image: &Path) -> Result<String, String> {
    Ok(String::new())
}

/// Remove this Windows user's Start menu shortcut, `.moyai-join` association
/// and record from the script-based Setup. They start moyAI through a script
/// that the MSI removed, and the per-user association would hide the MSI's.
/// Runs at Desktop start, only when this Desktop is the MSI's installation.
pub fn remove_legacy_user_registrations() -> Vec<String> {
    let mut done = Vec::new();
    let Ok(exe) = std::env::current_exe() else {
        return done;
    };
    let Ok(base) = moyai_program_files() else {
        return done;
    };
    let root = base.join("Desktop");
    if !same_directory(
        exe.parent().unwrap_or(Path::new("")),
        &root.join("app\\bin"),
    ) || root.join("scripts\\Start-moyAI.ps1").exists()
    {
        return done;
    }
    if let Some(appdata) = std::env::var_os("APPDATA") {
        let programs = PathBuf::from(appdata).join(r"Microsoft\Windows\Start Menu\Programs");
        if let Ok(true) = remove_legacy_shortcut_in(&programs) {
            done.push("以前のスタートメニューのショートカット".into());
        }
    }
    #[cfg(windows)]
    if let Ok(true) = registry::remove_legacy_association(r"Software\Classes") {
        done.push("以前の接続ファイルの関連付け".into());
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let receipt =
            PathBuf::from(local).join(r"midi-ai-labs\moyai-data\installations\desktop.json");
        if let Ok(true) = remove_user_record(&receipt, &root) {
            done.push("以前の導入記録".into());
        }
    }
    done
}

fn remove_legacy_shortcut_in(programs: &Path) -> Result<bool, String> {
    let path = programs.join("moyAI").join("moyAI.lnk");
    let Ok(body) = std::fs::read(&path) else {
        return Ok(false);
    };
    let utf16 =
        |text: &str| -> Vec<u8> { text.encode_utf16().flat_map(u16::to_le_bytes).collect() };
    let needle = utf16("Start-moyAI.ps1");
    if !body.windows(needle.len()).any(|window| window == needle) {
        return Ok(false);
    }
    std::fs::remove_file(&path)
        .map_err(|error| format!("以前のショートカットを削除できません: {error}"))?;
    let _ = std::fs::remove_dir(programs.join("moyAI"));
    Ok(true)
}

fn remove_user_record(path: &Path, root: &Path) -> Result<bool, String> {
    let Some(record) = read_record(path)? else {
        return Ok(false);
    };
    if record["product"] != "moyai-windows-user"
        || !same_directory(
            Path::new(record["install_root"].as_str().unwrap_or_default()),
            root,
        )
    {
        return Ok(false);
    }
    std::fs::remove_file(path).map_err(|error| error.to_string())?;
    Ok(true)
}

#[cfg(windows)]
mod registry {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::*;

    const PROG_ID: &str = "moyAI.JoinConfig";

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    struct Key(HKEY);
    impl Drop for Key {
        fn drop(&mut self) {
            unsafe { RegCloseKey(self.0) };
        }
    }

    fn open(path: &str, access: u32) -> Option<Key> {
        let mut key = std::ptr::null_mut();
        (unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, wide(path).as_ptr(), 0, access, &mut key) }
            == ERROR_SUCCESS)
            .then_some(Key(key))
    }

    fn default_value(path: &str) -> Option<String> {
        let key = open(path, KEY_QUERY_VALUE)?;
        let mut kind = 0;
        let mut size = 0u32;
        if unsafe {
            RegQueryValueExW(
                key.0,
                std::ptr::null(),
                std::ptr::null(),
                &mut kind,
                std::ptr::null_mut(),
                &mut size,
            )
        } != ERROR_SUCCESS
            || kind != REG_SZ
            || size > 8192
        {
            return None;
        }
        let mut value = vec![0u16; (size as usize).div_ceil(2)];
        if unsafe {
            RegQueryValueExW(
                key.0,
                std::ptr::null(),
                std::ptr::null(),
                &mut kind,
                value.as_mut_ptr().cast(),
                &mut size,
            )
        } != ERROR_SUCCESS
        {
            return None;
        }
        while value.last() == Some(&0) {
            value.pop();
        }
        String::from_utf16(&value).ok()
    }

    fn is_empty(path: &str) -> bool {
        let Some(key) = open(path, KEY_QUERY_VALUE) else {
            return false;
        };
        let (mut subkeys, mut values) = (0u32, 0u32);
        let status = unsafe {
            RegQueryInfoKeyW(
                key.0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
                &mut subkeys,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut values,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        status == ERROR_SUCCESS && subkeys == 0 && values == 0
    }

    /// Remove the per-user `.moyai-join` association when its open command
    /// starts the script-based Setup's launcher. Anything else is kept.
    pub(super) fn remove_legacy_association(classes: &str) -> Result<bool, String> {
        let command_path = format!(r"{classes}\{PROG_ID}\shell\open\command");
        let Some(command) = default_value(&command_path) else {
            return Ok(false);
        };
        if !command.contains("Start-moyAI.ps1") || !command.contains("-JoinConfig") {
            return Ok(false);
        }
        let parent = open(classes, KEY_ALL_ACCESS).ok_or("Cannot open the user's classes")?;
        let status = unsafe { RegDeleteTreeW(parent.0, wide(PROG_ID).as_ptr()) };
        if status != ERROR_SUCCESS {
            return Err(format!("Cannot remove {PROG_ID}: {status}"));
        }
        unsafe { RegDeleteKeyW(parent.0, wide(PROG_ID).as_ptr()) };
        let extension = format!(r"{classes}\.moyai-join");
        if default_value(&extension).as_deref() == Some(PROG_ID) {
            if let Some(key) = open(&extension, KEY_SET_VALUE) {
                unsafe { RegDeleteValueW(key.0, std::ptr::null()) };
            }
            if is_empty(&extension) {
                unsafe { RegDeleteKeyW(parent.0, wide(".moyai-join").as_ptr()) };
            }
        }
        // Tell Explorer that the associations changed (SHCNE_ASSOCCHANGED).
        unsafe {
            windows_sys::Win32::UI::Shell::SHChangeNotify(
                0x0800_0000,
                0,
                std::ptr::null(),
                std::ptr::null(),
            )
        };
        Ok(true)
    }

    #[cfg(test)]
    pub(super) fn set_default(path: &str, value: &str) {
        let mut key = std::ptr::null_mut();
        unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                wide(path).as_ptr(),
                0,
                std::ptr::null(),
                0,
                KEY_ALL_ACCESS,
                std::ptr::null(),
                &mut key,
                std::ptr::null_mut(),
            );
            let data = wide(value);
            RegSetValueExW(
                key,
                std::ptr::null(),
                0,
                REG_SZ,
                data.as_ptr().cast(),
                (data.len() * 2) as u32,
            );
            RegCloseKey(key);
        }
    }

    #[cfg(test)]
    pub(super) fn exists(path: &str) -> bool {
        open(path, KEY_QUERY_VALUE).is_some()
    }

    #[cfg(test)]
    pub(super) fn delete_tree(path: &str) {
        unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide(path).as_ptr()) };
        unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, wide(path).as_ptr()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha(body: &[u8]) -> String {
        format!("{:x}", Sha256::digest(body))
    }

    fn legacy_desktop(entries: &[(&str, &[u8], &[u8])]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Desktop");
        std::fs::create_dir_all(&root).unwrap();
        let mut files = Vec::new();
        for (path, recorded, actual) in entries {
            let target = root.join(path);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(&target, actual).unwrap();
            files.push(serde_json::json!({"path": path, "sha256": sha(recorded)}));
        }
        let record = serde_json::json!({"schema":1,"product":"moyai-machine-component",
            "component":"Desktop","install_root": root.to_string_lossy(), "files": files});
        std::fs::write(
            root.join(COMPONENT_RECORD),
            serde_json::to_vec(&record).unwrap(),
        )
        .unwrap();
        (dir, root)
    }

    #[test]
    fn installer_steps_are_only_recognized_alone() {
        let args = |list: &[&str]| list.iter().map(OsString::from).collect::<Vec<_>>();
        assert_eq!(
            Step::parse(&args(&["--installer-install-machine"])),
            Some(Step::InstallMachine)
        );
        assert_eq!(
            Step::parse(&args(&["--installer-uninstall-user"])),
            Some(Step::UninstallUser)
        );
        assert_eq!(
            Step::parse(&args(&["--installer-install-machine", "x"])),
            None
        );
        assert_eq!(Step::parse(&args(&["--join-config"])), None);
    }

    #[test]
    fn legacy_desktop_cleanup_keeps_msi_and_changed_files() {
        let (_dir, root) = legacy_desktop(&[
            ("scripts/Start-moyAI.ps1", b"start", b"start"),
            ("app/ui/desktop-web/dist/index.html", b"ui", b"ui"),
            ("app/bin/moyai-desktop.exe", b"old", b"new from msi"),
            ("README.md", b"readme", b"edited"),
        ]);
        std::fs::write(root.join("app/ui/mine.txt"), b"not recorded").unwrap();
        let cleanup = migrate_legacy_component(&root, "Desktop", &DESKTOP_MSI_FILES).unwrap();
        assert_eq!(
            cleanup.removed,
            [
                "scripts/Start-moyAI.ps1",
                "app/ui/desktop-web/dist/index.html"
            ]
        );
        assert_eq!(cleanup.kept, ["README.md"]);
        assert!(!root.join("scripts").exists());
        assert!(!root.join("app/ui/desktop-web").exists());
        assert!(root.join("app/ui/mine.txt").exists());
        assert_eq!(
            std::fs::read(root.join("app/bin/moyai-desktop.exe")).unwrap(),
            b"new from msi"
        );
        assert!(root.join(COMPONENT_RECORD).exists());
    }

    #[test]
    fn legacy_cleanup_refuses_other_components_roots_and_escaping_paths() {
        let (_dir, root) = legacy_desktop(&[("Start-moyAI.cmd", b"s", b"s")]);
        assert!(migrate_legacy_component(&root, "Hub", &DESKTOP_MSI_FILES).is_err());
        let elsewhere = root.parent().unwrap().join("Other");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::copy(
            root.join(COMPONENT_RECORD),
            elsewhere.join(COMPONENT_RECORD),
        )
        .unwrap();
        assert!(migrate_legacy_component(&elsewhere, "Desktop", &DESKTOP_MSI_FILES).is_err());
        let (_dir, root) = legacy_desktop(&[("../outside.txt", b"x", b"x")]);
        assert!(migrate_legacy_component(&root, "Desktop", &DESKTOP_MSI_FILES).is_err());
        assert!(root.join("../outside.txt").exists());
        // The full cleanup removes the record; a second run does nothing.
        let (_dir, root) = legacy_desktop(&[("Start-moyAI.cmd", b"s", b"s")]);
        migrate_legacy_component(&root, "Desktop", &DESKTOP_MSI_FILES).unwrap();
        assert!(!root.join(COMPONENT_RECORD).exists());
        assert_eq!(
            migrate_legacy_component(&root, "Desktop", &DESKTOP_MSI_FILES).unwrap(),
            LegacyCleanup::default()
        );
    }

    #[test]
    fn legacy_sandbox_record_is_removed_but_the_msi_helper_stays() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("SandboxService");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("moyai-sandbox.exe"), b"from msi").unwrap();
        let record = serde_json::json!({"schema":1,"product":"moyai-machine-sandbox",
            "service":"MoyAISandbox","install_root": root.to_string_lossy(),
            "files":[{"name":"moyai-sandbox.exe","sha256":sha(b"old")}]});
        std::fs::write(
            root.join(SANDBOX_RECORD),
            serde_json::to_vec(&record).unwrap(),
        )
        .unwrap();
        let cleanup = migrate_legacy_sandbox(&root).unwrap();
        assert_eq!(cleanup, LegacyCleanup::default());
        assert!(!root.join(SANDBOX_RECORD).exists());
        assert!(root.join("moyai-sandbox.exe").exists());
    }

    #[test]
    fn only_the_script_launch_shortcut_and_matching_record_are_removed() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("moyAI");
        std::fs::create_dir_all(&folder).unwrap();
        let utf16 =
            |text: &str| -> Vec<u8> { text.encode_utf16().flat_map(u16::to_le_bytes).collect() };
        let shortcut = folder.join("moyAI.lnk");
        std::fs::write(
            &shortcut,
            utf16(r"C:\Program Files\moyAI\Desktop\app\bin\moyai-desktop.exe"),
        )
        .unwrap();
        assert!(!remove_legacy_shortcut_in(dir.path()).unwrap());
        std::fs::write(
            &shortcut,
            utf16(r"C:\Program Files\moyAI\Desktop\scripts\Start-moyAI.ps1"),
        )
        .unwrap();
        std::fs::write(folder.join("moyAI Team Management.lnk"), b"hub").unwrap();
        assert!(remove_legacy_shortcut_in(dir.path()).unwrap());
        assert!(!shortcut.exists());
        assert!(folder.join("moyAI Team Management.lnk").exists());

        let root = dir.path().join("Desktop");
        let record = dir.path().join("desktop.json");
        std::fs::write(
            &record,
            serde_json::to_vec(&serde_json::json!({
            "product":"moyai-windows-user","install_root":dir.path().join("Other")}))
            .unwrap(),
        )
        .unwrap();
        assert!(!remove_user_record(&record, &root).unwrap());
        std::fs::write(
            &record,
            serde_json::to_vec(&serde_json::json!({
            "product":"moyai-windows-user","install_root":root}))
            .unwrap(),
        )
        .unwrap();
        assert!(remove_user_record(&record, &root).unwrap());
        assert!(!record.exists());
    }

    #[cfg(windows)]
    #[test]
    fn only_the_script_association_is_removed() {
        let base = format!(r"Software\moyAI-test-{}", std::process::id());
        let classes = format!(r"{base}\Classes");
        registry::set_default(&format!(r"{classes}\.moyai-join"), "moyAI.JoinConfig");
        registry::set_default(
            &format!(r"{classes}\moyAI.JoinConfig\shell\open\command"),
            r#""C:\Program Files\moyAI\Desktop\app\bin\moyai-desktop.exe" --join-config "%1""#,
        );
        assert!(!registry::remove_legacy_association(&classes).unwrap());
        assert!(registry::exists(&format!(r"{classes}\moyAI.JoinConfig")));
        registry::set_default(
            &format!(r"{classes}\moyAI.JoinConfig\shell\open\command"),
            r#""powershell.exe" -File "C:\Program Files\moyAI\Desktop\scripts\Start-moyAI.ps1" -JoinConfig "%1""#,
        );
        assert!(registry::remove_legacy_association(&classes).unwrap());
        assert!(!registry::exists(&format!(r"{classes}\moyAI.JoinConfig")));
        assert!(!registry::exists(&format!(r"{classes}\.moyai-join")));
        registry::delete_tree(&base);
    }
}
