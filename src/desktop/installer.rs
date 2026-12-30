//! Steps the Windows Installer package (installer/Package.wxs) runs with
//! moyai-desktop.exe, and the one-time cleanup of the script-based installation
//! the package replaces.
//!
//! The legacy cleanup (`clean_legacy_machine`, `remove_legacy_user_registrations`)
//! exists only for PCs that still carry the script-based Setup. Retire it with
//! that Setup (REC-WINDOWS-INSTALLER-01, stage 5) once supported upgrades no
//! longer start from a script-based version.
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Files the MSI places under `Program Files\moyAI\Desktop`. Everything else
/// there was left by the script-based Setup.
const DESKTOP_MSI_FILES: [&str; 8] = [
    "app/bin/moyai.exe",
    "app/bin/moyai-desktop.exe",
    "app/bin/moyai-runner.exe",
    "app/bin/moyai-sandbox.exe",
    "app/maintenance/moyai-cleanup-desktop.exe",
    "LICENSE",
    "THIRD_PARTY_NOTICES.txt",
    // Z3 and Lean: thousands of files the script-based Setup never placed.
    "app/fre/",
];
/// The MSI's file under `Program Files\moyAI\SandboxService`.
const SANDBOX_MSI_FILES: [&str; 1] = ["moyai-sandbox.exe"];
const SANDBOX_RECORD: &str = "installation.json";
/// Locks the script-based Setup held while it changed `Program Files\moyAI`.
const LEGACY_LOCKS: [&str; 2] = ["component-setup.lock", "sandbox-setup.lock"];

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
    let sandbox = base.join("SandboxService");
    // Read before the cleanup removes the record with the other leftovers.
    let had_sandbox_record = sandbox.join(SANDBOX_RECORD).exists();
    let mut lines = clean_legacy_machine(&base, &known_folder(Folder::ProgramData)?.join("moyAI"));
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

#[derive(Clone, Copy)]
enum Folder {
    ProgramFiles,
    ProgramData,
}

/// A Windows known folder, from the operating system rather than the
/// environment, so a changed variable cannot move the trusted location.
fn known_folder(folder: Folder) -> Result<PathBuf, String> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::{
            System::Com::CoTaskMemFree,
            UI::Shell::{FOLDERID_ProgramData, FOLDERID_ProgramFiles, SHGetKnownFolderPath},
        };
        let id = match folder {
            Folder::ProgramFiles => &FOLDERID_ProgramFiles,
            Folder::ProgramData => &FOLDERID_ProgramData,
        };
        let mut value = std::ptr::null_mut();
        let status = unsafe { SHGetKnownFolderPath(id, 0, std::ptr::null_mut(), &mut value) };
        if status < 0 || value.is_null() {
            return Err("Windowsの既定のフォルダーの場所を確認できません。".into());
        }
        let mut length = 0;
        while unsafe { *value.add(length) } != 0 {
            length += 1;
        }
        let path = String::from_utf16(unsafe { std::slice::from_raw_parts(value, length) });
        unsafe { CoTaskMemFree(value.cast()) };
        Ok(PathBuf::from(path.map_err(|error| error.to_string())?))
    }
    #[cfg(not(windows))]
    {
        let _ = folder;
        Err("Known folders are a Windows location.".into())
    }
}

/// `Program Files\moyAI`.
pub(crate) fn moyai_program_files() -> Result<PathBuf, String> {
    Ok(known_folder(Folder::ProgramFiles)?.join("moyAI"))
}

/// Remove what the script-based Setup left on this PC: everything in the
/// Desktop and SandboxService folders that the MSI does not own, the staging,
/// backup and shared-runtime folders and the locks next to them, and the
/// Setup's result records under ProgramData. Saved data is in each user's
/// profile and is not touched here, and neither is the Hub's folder.
///
/// While a script-based Setup holds its lock, nothing is removed. A leftover
/// that cannot be removed is reported and never fails the installation.
fn clean_legacy_machine(base: &Path, program_data: &Path) -> Vec<String> {
    let mut held = Vec::new();
    for name in LEGACY_LOCKS {
        let path = base.join(name);
        if std::fs::symlink_metadata(&path).is_err() {
            continue;
        }
        match open_lock_for_removal(&path) {
            Ok(lock) => held.push(lock),
            Err(error) => {
                return vec![format!(
                    "Kept the script-based setup's files because {name} is in use: {error}"
                )];
            }
        }
    }
    let mut sweep = Sweep::default();
    if let Ok(entries) = std::fs::read_dir(base) {
        for entry in entries.flatten() {
            if is_legacy_folder(&entry.file_name().to_string_lossy()) {
                sweep.remove(&entry.path());
            }
        }
    }
    sweep.keep_only(&base.join("Desktop"), &DESKTOP_MSI_FILES);
    sweep.keep_only(&base.join("SandboxService"), &SANDBOX_MSI_FILES);
    sweep.remove(&program_data.join("setup-results"));
    let _ = std::fs::remove_dir(program_data);
    // The locks were opened delete-on-close; closing them removes the files.
    drop(held);
    for name in LEGACY_LOCKS {
        sweep.remove(&base.join(name));
    }
    sweep.report()
}

/// Staging, backup and shared-runtime folders the script-based Setup made
/// next to the products in `Program Files\moyAI`.
fn is_legacy_folder(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name == "sandbox"
        || ["desktop", "hub", "sandboxservice"].iter().any(|product| {
            name.starts_with(&format!("{product}.previous-"))
                || name.starts_with(&format!("{product}.stage-"))
                || name.starts_with(&format!(".{product}.stage-"))
        })
}

/// Open a Setup lock the way the Setup did (no sharing), so a running Setup
/// makes this fail, and mark it to be deleted when the handle closes.
#[cfg(windows)]
fn open_lock_for_removal(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    const DELETE: u32 = 0x0001_0000;
    const GENERIC_READ: u32 = 0x8000_0000;
    const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
    std::fs::OpenOptions::new()
        .access_mode(GENERIC_READ | DELETE)
        .share_mode(0)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
        .open(path)
}

#[cfg(not(windows))]
fn open_lock_for_removal(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::File::open(path)
}

#[derive(Default)]
struct Sweep {
    removed: usize,
    failed: Vec<String>,
}

impl Sweep {
    /// Remove a file or folder. A link is removed itself and never followed.
    fn remove(&mut self, path: &Path) {
        let Ok(metadata) = std::fs::symlink_metadata(path) else {
            return;
        };
        let kind = metadata.file_type();
        let result = if kind.is_symlink() {
            std::fs::remove_dir(path).or_else(|_| std::fs::remove_file(path))
        } else if kind.is_dir() {
            std::fs::remove_dir_all(path)
        } else {
            std::fs::remove_file(path)
        };
        match result {
            Ok(()) => self.removed += 1,
            Err(error) => self.failed.push(format!("{}: {error}", path.display())),
        }
    }

    /// Remove everything under `root` except the `keep` files, given relative
    /// to `root` with `/` separators. An entry ending in `/` keeps that whole
    /// folder.
    fn keep_only(&mut self, root: &Path, keep: &[&str]) {
        self.keep_under(root, "", keep);
    }

    fn keep_under(&mut self, directory: &Path, prefix: &str, keep: &[&str]) {
        let Ok(entries) = std::fs::read_dir(directory) else {
            return;
        };
        for entry in entries.flatten() {
            let relative = format!("{prefix}{}", entry.file_name().to_string_lossy());
            let is_directory = entry
                .file_type()
                .is_ok_and(|kind| kind.is_dir() && !kind.is_symlink());
            let inside = format!("{relative}/");
            if is_directory
                && keep
                    .iter()
                    .any(|folder| folder.eq_ignore_ascii_case(&inside))
            {
                continue;
            }
            if is_directory
                && keep.iter().any(|file| {
                    file.get(..inside.len())
                        .is_some_and(|head| head.eq_ignore_ascii_case(&inside))
                })
            {
                self.keep_under(&entry.path(), &inside, keep);
            } else if is_directory || !keep.iter().any(|file| file.eq_ignore_ascii_case(&relative))
            {
                self.remove(&entry.path());
            }
        }
    }

    fn report(self) -> Vec<String> {
        let mut lines = Vec::new();
        if self.removed > 0 {
            lines.push(format!(
                "Removed {} leftovers of the script-based setup.",
                self.removed
            ));
        }
        lines.extend(
            self.failed.into_iter().map(|item| {
                format!("Could not remove a leftover of the script-based setup: {item}")
            }),
        );
        lines
    }
}

/// Remove the Setup's per-run records: those next to the user's saved data and
/// those the per-user Setup kept beside its default folder in `programs`
/// (`%LOCALAPPDATA%\Programs`). The saved data itself (conversations,
/// settings, migration records) stays, and so does an old per-user
/// installation folder, which may still hold a Hub in use.
fn remove_legacy_setup_logs(installations: &Path, programs: &Path) -> bool {
    let beside_install = programs.join("moyAI-setup-logs");
    let mut removed = std::fs::symlink_metadata(&beside_install)
        .is_ok_and(|metadata| metadata.is_dir() && !metadata.file_type().is_symlink())
        && std::fs::remove_dir_all(&beside_install).is_ok();
    if let Ok(entries) = std::fs::read_dir(installations) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            let is_directory = entry
                .file_type()
                .is_ok_and(|kind| kind.is_dir() && !kind.is_symlink());
            if is_directory
                && name.ends_with("-setup-logs")
                && std::fs::remove_dir_all(entry.path()).is_ok()
            {
                removed = true;
            }
        }
    }
    // An empty folder the Setup created; anything inside it is kept.
    std::fs::remove_dir(installations.join("logs")).is_ok() || removed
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

/// Remove this Windows user's Start menu shortcut, `.moyai-join` association,
/// record and per-run logs from the script-based Setup. They start moyAI
/// through a script that the MSI removed, and the per-user association would
/// hide the MSI's.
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
        let installations = PathBuf::from(&local).join(r"midi-ai-labs\moyai-data\installations");
        if let Ok(true) = remove_user_record(&installations.join("desktop.json"), &root) {
            done.push("以前の導入記録".into());
        }
        if remove_legacy_setup_logs(&installations, &PathBuf::from(&local).join("Programs")) {
            done.push("以前のセットアップの記録".into());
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

    fn write(path: &Path, body: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    #[test]
    fn legacy_machine_cleanup_keeps_only_the_msi_files_and_the_hub() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("moyAI");
        let program_data = dir.path().join("ProgramData").join("moyAI");
        let msi_files = DESKTOP_MSI_FILES
            .into_iter()
            .filter(|file| !file.ends_with('/'))
            .chain(["app/fre/z3.exe", "app/fre/lean/bin/lean.exe"])
            .collect::<Vec<_>>();
        for file in &msi_files {
            write(&base.join("Desktop").join(file), b"from msi");
        }
        write(&base.join("SandboxService/moyai-sandbox.exe"), b"from msi");
        let leftovers = [
            "Desktop/machine-component.json",
            "Desktop/scripts/Start-moyAI.ps1",
            "Desktop/app/ui/desktop-web/dist/index.html",
            "Desktop/app/bin/vcruntime140.dll",
            "Desktop/README.md",
            "SandboxService/installation.json",
            "SandboxService/msvcp140.dll",
            "Sandbox/01M4VD8ZSA49FXB7K65NF8Q1JS/moyai-sandbox.exe",
            ".Desktop.stage-61f2/app/bin/moyai.exe",
            "Desktop.previous-1a2b/LICENSE",
            "SandboxService.previous-3c4d/moyai-sandbox.exe",
            "Hub.previous-5e6f/moyai-hub.exe",
            "component-setup.lock",
            "sandbox-setup.lock",
        ];
        for path in leftovers {
            write(&base.join(path), b"left by the script-based setup");
        }
        write(&base.join("Hub/moyai-hub.exe"), b"hub msi");
        write(&base.join("notes.txt"), b"not a setup name");
        write(&program_data.join("setup-results/run-1/result.json"), b"{}");

        let lines = clean_legacy_machine(&base, &program_data);
        assert!(
            lines.iter().all(|line| !line.starts_with("Could not")),
            "{lines:?}"
        );
        for file in &msi_files {
            assert!(base.join("Desktop").join(file).exists(), "{file}");
        }
        assert!(base.join("SandboxService/moyai-sandbox.exe").exists());
        for path in leftovers {
            assert!(!base.join(path).exists(), "{path}");
        }
        for folder in [
            "Desktop/scripts",
            "Desktop/app/ui",
            "Sandbox",
            ".Desktop.stage-61f2",
        ] {
            assert!(!base.join(folder).exists(), "{folder}");
        }
        assert!(base.join("Hub/moyai-hub.exe").exists());
        assert!(base.join("notes.txt").exists());
        assert!(!program_data.exists());
        // Nothing is left to do on the next installation.
        assert!(clean_legacy_machine(&base, &program_data).is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn a_running_script_setup_keeps_all_of_its_files() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("moyAI");
        write(&base.join("Desktop/scripts/Start-moyAI.ps1"), b"script");
        write(&base.join("component-setup.lock"), b"");
        let _setup = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(base.join("component-setup.lock"))
            .unwrap();
        let lines = clean_legacy_machine(&base, &dir.path().join("ProgramData"));
        assert_eq!(lines.len(), 1);
        assert!(
            lines[0].contains("component-setup.lock is in use"),
            "{lines:?}"
        );
        assert!(base.join("Desktop/scripts/Start-moyAI.ps1").exists());
    }

    #[test]
    fn only_setup_logs_are_removed_beside_the_saved_data() {
        let dir = tempfile::tempdir().unwrap();
        let installations = dir.path().join("installations");
        write(
            &installations.join("desktop-setup-logs/setup-1/diagnostic.json"),
            b"{}",
        );
        std::fs::create_dir_all(installations.join("moyAI-setup-logs")).unwrap();
        std::fs::create_dir_all(installations.join("logs")).unwrap();
        write(&installations.join("hub.json"), b"{}");
        let programs = dir.path().join("Programs");
        write(
            &programs.join("moyAI-setup-logs/setup-1/diagnostic.json"),
            b"{}",
        );
        write(&programs.join("moyAI/installation.json"), b"{}");
        write(
            &programs.join("other-setup-logs/log.txt"),
            b"another product",
        );
        assert!(remove_legacy_setup_logs(&installations, &programs));
        assert!(!installations.join("desktop-setup-logs").exists());
        assert!(!installations.join("moyAI-setup-logs").exists());
        assert!(!installations.join("logs").exists());
        assert!(installations.join("hub.json").exists());
        assert!(!programs.join("moyAI-setup-logs").exists());
        assert!(programs.join("moyAI/installation.json").exists());
        assert!(programs.join("other-setup-logs/log.txt").exists());
        assert!(!remove_legacy_setup_logs(&installations, &programs));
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
