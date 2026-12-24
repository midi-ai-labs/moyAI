//! A compact observation of the shell PATH, never an execution authority.
use crate::config::ShellConfig;
use crate::workspace::Workspace;

pub(crate) fn capture(workspace: &Workspace, shell: &ShellConfig) -> Option<String> {
    #[cfg(windows)]
    {
        let env = crate::tool::sandbox_process::captured_process_environment(shell);
        windows::inventory(&env, workspace.authority_root())
    }
    #[cfg(not(windows))]
    {
        let _ = (workspace, shell);
        None
    }
}

#[cfg(windows)]
mod windows {
    use std::collections::{BTreeMap, HashMap, HashSet};
    use std::fs;
    use std::io::Read;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use camino::{Utf8Path, Utf8PathBuf};
    use windows_sys::Win32::Storage::FileSystem::*;
    use windows_sys::Win32::System::SystemInformation::GetWindowsDirectoryW;
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    use crate::tool::executable::ResolvedExecutable;
    use crate::workspace::PathGuard;

    const BASE: [&str; 4] = ["git", "node", "python", "uv"];
    const MAX_BYTES: usize = 1200;
    const BUDGET: Duration = Duration::from_millis(350);

    pub(super) fn inventory(env: &HashMap<String, String>, workspace: &Utf8Path) -> Option<String> {
        let value = |key: &str| {
            env.iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(key))
                .map(|(_, v)| v.clone())
        };
        let path = value("PATH")?;
        let extensions = value("PATHEXT").unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".into());
        let root = workspace.to_owned();
        let (send, recv) = mpsc::channel();
        let deadline = Instant::now() + BUDGET;
        // A slow filesystem or a version query must not hold up the model request.
        std::thread::Builder::new()
            .name("path-programs".into())
            .spawn(move || {
                let Some(mut programs) = scan(&path, &extensions, &root, deadline) else {
                    return;
                };
                // Validate candidates in display order. Never open hundreds of unused images
                // just to count the remaining names.
                let mut remaining = 0;
                let mut size = 0;
                for name in ordered_names(&programs) {
                    if size >= MAX_BYTES {
                        remaining += 1;
                        programs.remove(&name);
                    } else if !runnable(&programs[&name]) {
                        programs.remove(&name);
                    } else {
                        size += name.len() + 2;
                    }
                    if Instant::now() >= deadline {
                        break;
                    }
                }
                if Instant::now() >= deadline {
                    return;
                }
                let mut versions = BTreeMap::new();
                if send.send(summary(&programs, &versions, remaining)).is_err() {
                    return;
                }
                for name in BASE {
                    if Instant::now() >= deadline {
                        break;
                    }
                    if let Some(file) = programs.get(name)
                        && let Some(version) = version(file, &root, name, deadline)
                    {
                        versions.insert(name, version);
                        if send.send(summary(&programs, &versions, remaining)).is_err() {
                            return;
                        }
                    }
                }
            })
            .ok()?;
        let mut last = None;
        while let Ok(result) = recv.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            last = Some(result);
        }
        last.filter(|s| !s.is_empty())
    }

    fn scan(
        path: &str,
        extensions: &str,
        root: &Utf8Path,
        deadline: Instant,
    ) -> Option<BTreeMap<String, Utf8PathBuf>> {
        let mut buf = [0u16; 32768];
        let len = unsafe { GetWindowsDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
        if len == 0 || len >= buf.len() {
            return None;
        }
        let windows = Utf8PathBuf::from(String::from_utf16(&buf[..len]).ok()?);
        let extensions: Vec<_> = extensions.split(';').map(str::to_ascii_lowercase).collect();
        let mut visited = HashSet::new();
        let mut seen = HashSet::new();
        let mut programs = BTreeMap::new();
        for dir in std::env::split_paths(path) {
            if Instant::now() >= deadline {
                return None;
            }
            let Ok(dir) = Utf8PathBuf::from_path_buf(dir) else {
                continue;
            };
            if !dir.is_absolute()
                || dir.as_str().starts_with(r"\\")
                || !visited.insert(PathGuard::stable_identity_key(&dir))
            {
                continue;
            }
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            let excluded = Utf8Path::new(&PathGuard::stable_identity_key(&dir))
                .starts_with(PathGuard::stable_identity_key(root))
                || PathGuard::security_path_is_within(&dir, root).unwrap_or(true)
                || PathGuard::security_path_is_within(&dir, &windows).unwrap_or(true);
            let mut candidates = Vec::new();
            for entry in entries.flatten() {
                if Instant::now() >= deadline {
                    return None;
                }
                let Ok(file) = Utf8PathBuf::from_path_buf(entry.path()) else {
                    continue;
                };
                let Some(ext) = file.extension() else {
                    continue;
                };
                let Some(rank) = extensions.iter().position(|s| {
                    s.strip_prefix('.')
                        .is_some_and(|e| e.eq_ignore_ascii_case(ext))
                }) else {
                    continue;
                };
                let name = file.file_stem()?.to_ascii_lowercase();
                if name.is_empty()
                    || !name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_.+-".contains(&b))
                {
                    continue;
                }
                candidates.push((rank, name, file, entry));
            }
            candidates.sort_unstable_by_key(|(rank, ..)| *rank);
            for (rank, name, file, entry) in candidates {
                if !seen.insert(name.clone()) || excluded {
                    continue;
                }
                let Ok(meta) = entry.metadata() else { continue };
                if !meta.is_file()
                    || meta.len() == 0
                    || meta.file_attributes()
                        & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_OFFLINE)
                        != 0
                {
                    continue;
                }
                if !matches!(extensions[rank].as_str(), ".bat" | ".cmd" | ".com" | ".exe") {
                    continue;
                }
                programs.insert(name, file);
            }
        }
        Some(programs)
    }

    fn runnable(file: &Utf8Path) -> bool {
        if fs::OpenOptions::new()
            .access_mode(FILE_EXECUTE | FILE_READ_DATA)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(file)
            .is_err()
        {
            return false;
        }
        if file
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("bat") || e.eq_ignore_ascii_case("cmd"))
        {
            return true;
        }
        let mut kind = 0;
        // GetBinaryType reports 0 for Win32 and 6 for Win64 applications.
        unsafe {
            GetBinaryTypeW(wide(file.as_str()).as_ptr(), &mut kind) != 0 && matches!(kind, 0 | 6)
        }
    }

    fn ordered_names(programs: &BTreeMap<String, Utf8PathBuf>) -> Vec<String> {
        let mut names: Vec<_> = programs.keys().cloned().collect();
        // A stable sort preserves alphabetical order among equally long names.
        names.sort_by_key(|name| (!BASE.contains(&name.as_str()), name.len()));
        names
    }

    fn summary(
        programs: &BTreeMap<String, Utf8PathBuf>,
        versions: &BTreeMap<&str, String>,
        mut remaining: usize,
    ) -> String {
        let names = ordered_names(programs);
        let mut text = String::new();
        for (i, name) in names.iter().enumerate() {
            if text.len() + name.len() + 2 > MAX_BYTES - 32 {
                remaining += names.len() - i;
                break;
            }
            if i > 0 {
                text.push_str(", ")
            }
            text.push_str(name);
            if let Some(version) = versions.get(name.as_str()) {
                text.push(' ');
                text.push_str(version);
            }
        }
        if remaining > 0 {
            text.push_str(&format!(" (+{remaining} more)"));
        }
        text
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    fn version(file: &Utf8Path, root: &Utf8Path, name: &str, deadline: Instant) -> Option<String> {
        if !file.extension()?.eq_ignore_ascii_case("exe") {
            return None;
        }
        let exe = ResolvedExecutable::resolve(file.as_str(), root, &HashMap::new()).ok()?;
        if PathGuard::security_path_is_within(exe.path(), root).ok()? {
            return None;
        }
        // Prefer passive inspection. Some stand-alone programs lack a VERSIONINFO resource.
        if let Some(v) = product_version(exe.path()) {
            return Some(v);
        }
        let handle = fs::File::open(exe.path()).ok()?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        if unsafe { GetFileInformationByHandle(handle.as_raw_handle(), &mut info) } == 0
            || info.nNumberOfLinks != 1
        {
            return None;
        }
        exe.revalidate().ok()?;
        let mut child = Command::new(exe.path())
            .current_dir(exe.path().parent()?)
            .env_clear()
            .arg("--version")
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .ok()?;
        while child.try_wait().ok()?.is_none() {
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let mut data = String::new();
        child
            .stdout
            .take()?
            .take(128)
            .read_to_string(&mut data)
            .ok()?;
        if !child.wait().ok()?.success() {
            return None;
        }
        let rest = data
            .trim()
            .trim_start_matches(name)
            .trim()
            .trim_start_matches("version ")
            .trim_start_matches('v');
        number(rest.split_whitespace().next()?)
    }

    fn number(s: &str) -> Option<String> {
        let parts: Vec<_> = s.split('.').take(3).collect();
        (parts.len() == 3
            && parts
                .iter()
                .all(|s| !s.is_empty() && s.len() <= 6 && s.bytes().all(|b| b.is_ascii_digit())))
        .then(|| parts.join("."))
    }

    fn product_version(path: &Utf8Path) -> Option<String> {
        let path = wide(path.as_str());
        let size = unsafe { GetFileVersionInfoSizeW(path.as_ptr(), std::ptr::null_mut()) };
        if size == 0 || size > 1024 * 1024 {
            return None;
        }
        let mut data = vec![0u32; (size as usize).div_ceil(4)];
        if unsafe { GetFileVersionInfoW(path.as_ptr(), 0, size, data.as_mut_ptr().cast()) } == 0 {
            return None;
        }
        let mut p = std::ptr::null_mut();
        let mut len = 0;
        let query = |key: &str, p: &mut *mut std::ffi::c_void, len: &mut u32| unsafe {
            VerQueryValueW(data.as_ptr().cast(), wide(key).as_ptr(), p, len) != 0
        };
        if !query(r"\VarFileInfo\Translation", &mut p, &mut len) || len < 4 {
            return None;
        }
        let langs = unsafe { std::ptr::read_unaligned(p.cast::<[u16; 2]>()) };
        let key = format!(
            r"\StringFileInfo\{:04x}{:04x}\ProductVersion",
            langs[0], langs[1]
        );
        if !query(&key, &mut p, &mut len) || !(2..128).contains(&len) {
            return None;
        }
        let value = unsafe { std::slice::from_raw_parts(p.cast::<u16>(), len as usize - 1) };
        number(&String::from_utf16(value).ok()?)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn captured_path_excludes_shadowed_programs_placeholders_and_the_workspace() {
            let dir = tempfile::tempdir().unwrap();
            let root = Utf8Path::from_path(dir.path()).unwrap();
            let bin = root.join("bin");
            let work = root.join("work");
            fs::create_dir(&bin).unwrap();
            fs::create_dir(&work).unwrap();
            for name in ["Beta.cmd", "alpha.BAT", "inside.cmd", "placeholder.cmd"] {
                fs::write(bin.join(name), "@echo ok").unwrap();
            }
            fs::write(work.join("inside.cmd"), "@echo workspace").unwrap();
            fs::write(work.join("python.exe"), b"not executable").unwrap();
            fs::write(bin.join("placeholder.exe"), []).unwrap();
            fs::write(bin.join("bad.exe"), "not executable").unwrap();
            let path = format!("{work};{bin};{bin}");
            let mut env = HashMap::from([("Path".to_string(), path)]);
            assert_eq!(inventory(&env, &work).as_deref(), Some("beta, alpha"));
            env.insert("PathExt".into(), ".bat".into());
            assert_eq!(inventory(&env, &work).as_deref(), Some("alpha"));
            assert_eq!(inventory(&HashMap::new(), &work), None);
        }

        #[test]
        fn names_are_bounded_and_omissions_are_counted() {
            let mut programs: BTreeMap<_, _> = (0..500)
                .map(|i| (format!("program{i:03}"), Utf8PathBuf::new()))
                .collect();
            programs.insert("python".into(), Utf8PathBuf::new());
            let text = summary(&programs, &BTreeMap::from([("python", "3.14.1".into())]), 0);
            assert!(text.starts_with("python 3.14.1, program000, program001"));
            assert!(text.len() <= MAX_BYTES);
            let count = text.split(", ").count();
            assert!(text.ends_with(&format!(" (+{} more)", 501 - count)));
            assert_eq!(number("3.1.2</injected>"), None);
        }

        #[test]
        fn version_never_runs_a_workspace_program_or_a_shared_file() {
            let dir = tempfile::tempdir().unwrap();
            let base = Utf8Path::from_path(dir.path()).unwrap();
            let work = base.join("work");
            fs::create_dir(&work).unwrap();
            let inside = work.join("uv.exe");
            fs::write(&inside, b"test").unwrap();
            let outside = base.join("uv.exe");
            fs::hard_link(&inside, &outside).unwrap();
            for file in [&inside, &outside] {
                assert_eq!(version(file, &work, "uv", Instant::now() + BUDGET), None);
            }
        }
    }
}
