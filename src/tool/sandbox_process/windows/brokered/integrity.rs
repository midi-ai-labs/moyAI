use super::*;
use camino::Utf8Path;
use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE, FILE_OPEN_REPARSE_POINT, NtOpenFile,
};
use windows_sys::Win32::Foundation::{RtlNtStatusToDosError, UNICODE_STRING};
use windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
use windows_sys::Win32::Security::{
    GetKernelObjectSecurity, GetSecurityDescriptorSacl, INHERITED_ACE, LABEL_SECURITY_INFORMATION,
    SYSTEM_MANDATORY_LABEL_ACE, SetKernelObjectSecurity,
};
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_DELETE;
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

type Result<T> = std::result::Result<T, SandboxExecutionError>;
fn refused(reason: impl Into<String>) -> SandboxExecutionError {
    SandboxExecutionError::Initialization(reason.into())
}

struct Candidate {
    pin: OwnedHandle,
    path: Utf8PathBuf,
    directory: bool,
    id: [u8; 20],
    label: Option<Vec<u8>>,
    had_grant: bool,
}

fn read_label(handle: HANDLE) -> Result<Vec<usize>> {
    // LABEL_SECURITY_INFORMATION returns only the mandatory label, never the audit ACL.
    let mut data = vec![0usize; 128];
    let mut needed = 0;
    if unsafe {
        GetKernelObjectSecurity(
            handle,
            LABEL_SECURITY_INFORMATION,
            data.as_mut_ptr().cast(),
            std::mem::size_of_val(data.as_slice()) as u32,
            &mut needed,
        )
    } == 0
    {
        return Err(win32("read mandatory label"));
    }
    Ok(data)
}

fn ace(data: &mut [usize]) -> Result<Option<Vec<u8>>> {
    let (mut present, mut defaulted, mut acl) = (0, 0, null_mut());
    if unsafe {
        GetSecurityDescriptorSacl(
            data.as_mut_ptr().cast(),
            &mut present,
            &mut acl,
            &mut defaulted,
        )
    } == 0
    {
        return Err(win32("read mandatory label ACL"));
    }
    if present == 0 || acl.is_null() || unsafe { (*acl).AceCount } == 0 {
        return Ok(None);
    }
    let mut entry = null_mut();
    if unsafe { (*acl).AceCount != 1 || GetAce(acl, 0, &mut entry) == 0 } {
        return Err(refused("ambiguous mandatory label"));
    }
    let header = unsafe { &*entry.cast::<ACE_HEADER>() };
    if header.AceType != 0x11
        || usize::from(header.AceSize) < size_of::<SYSTEM_MANDATORY_LABEL_ACE>()
    {
        return Err(refused("invalid mandatory label"));
    }
    Ok(Some(
        unsafe { std::slice::from_raw_parts(entry.cast::<u8>(), header.AceSize as usize) }.to_vec(),
    ))
}

fn descriptor(label: &str) -> Result<LocalAllocation> {
    let mut sd = null_mut();
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            to_wide(label).as_ptr(),
            1,
            &mut sd,
            null_mut(),
        )
    } == 0
    {
        return Err(win32("create integrity descriptor"));
    }
    Ok(LocalAllocation(sd))
}

fn set_label(handle: HANDLE, descriptor: *mut c_void) -> Result<()> {
    // Set only this opened object. SetSecurityInfo can propagate inheritable ACEs
    // to existing descendants that the caller has not verified.
    if unsafe { SetKernelObjectSecurity(handle, LABEL_SECURITY_INFORMATION, descriptor) } == 0 {
        return Err(win32("set mandatory label on verified object"));
    }
    Ok(())
}
fn reopen(candidate: &Candidate) -> Result<OwnedHandle> {
    // Reopen exactly the caller's pin. The service never resolves a user-supplied name.
    let mut nul = 0u16;
    let empty = UNICODE_STRING {
        Buffer: &mut nul,
        ..Default::default()
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: candidate.pin.raw(),
        ObjectName: &empty,
        ..Default::default()
    };
    let mut handle = null_mut();
    let mut io = IO_STATUS_BLOCK::default();
    // SAFETY: the pin, empty name and both output buffers live through NtOpenFile.
    let status = unsafe {
        NtOpenFile(
            &mut handle,
            FILE_READ_ATTRIBUTES | READ_CONTROL | WRITE_OWNER,
            &attributes,
            &mut io,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_OPEN_REPARSE_POINT
                | if candidate.directory {
                    FILE_DIRECTORY_FILE
                } else {
                    FILE_NON_DIRECTORY_FILE
                },
        )
    };
    if status < 0 {
        let error =
            std::io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(status) } as i32);
        return Err(refused(format!("NtOpenFile({status:#x}): {error}")));
    }
    let target = OwnedHandle::new(handle, "reopen pinned object")?;
    let raw = target.raw();
    if opened_object_identity(raw)? != opened_object_identity(candidate.pin.raw())? {
        return Err(refused("object identity changed"));
    }
    let info = walk_object_information(raw)?;
    if !candidate.directory && info.nNumberOfLinks != 1 {
        return Err(refused("file has another name"));
    }
    verify_opened_path(raw, &candidate.path)?;
    Ok(target)
}
use rusqlite::{Connection, params};
use std::os::windows::fs::OpenOptionsExt;
use tokio_util::sync::CancellationToken;

fn database_error(error: rusqlite::Error) -> SandboxExecutionError {
    refused(format!("sandbox label register: {error}"))
}

fn data_directory() -> Result<std::path::PathBuf> {
    let parent = crate::sandbox_broker::program_files()
        .map_err(refused)?
        .join("moyAI");
    Ok(parent.join(format!("{}.labels", crate::sandbox_broker::SERVICE_NAME)))
}

fn database(create: bool) -> Result<Option<Connection>> {
    let path = data_directory()?;
    let open_dir = |p: &std::path::Path| -> Result<()> {
        use std::os::windows::fs::MetadataExt;
        let dir = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(3)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
            .open(p)
            .map_err(|e| refused(format!("open label register directory: {e}")))?;
        let info = dir.metadata().map_err(|e| refused(e.to_string()))?;
        if !info.is_dir() || info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(refused("invalid sandbox label register directory"));
        }
        crate::sandbox_broker::verify_protected(&dir).map_err(refused)
    };
    open_dir(
        path.parent()
            .ok_or_else(|| refused("missing service directory"))?,
    )?;
    if !path.try_exists().map_err(|e| refused(e.to_string()))? {
        if !create {
            return Ok(None);
        }
        let sd = descriptor("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)")?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: 0,
        };
        let name = to_wide(
            path.to_str()
                .ok_or_else(|| refused("invalid install path"))?,
        );
        if unsafe {
            windows_sys::Win32::Storage::FileSystem::CreateDirectoryW(name.as_ptr(), &attributes)
        } == 0
        {
            return Err(win32("create sandbox label register directory"));
        }
    }
    open_dir(&path)?;
    let file = path.join("roots.sqlite");
    if !create && !file.try_exists().map_err(|e| refused(e.to_string()))? {
        return Ok(None);
    }
    let db = Connection::open(file).map_err(database_error)?;
    db.execute_batch(
        "PRAGMA trusted_schema=OFF;
        CREATE TABLE IF NOT EXISTS registered(
            sid TEXT, workspace TEXT, root TEXT, snapshot TEXT,
            PRIMARY KEY(sid,workspace,root));
        CREATE TABLE IF NOT EXISTS preexisting_low(
            identity BLOB PRIMARY KEY
        ) WITHOUT ROWID;",
    )
    .map_err(database_error)?;
    Ok(Some(db))
}

fn low(label: &[u8]) -> bool {
    label.get(4..) == Some(&[1, 0, 0, 0, 1, 1, 0, 0, 0, 0, 0, 16, 0, 16, 0, 0][..])
}

fn protected(path: &Utf8Path, profile: Option<&WorkspaceWriteSandboxProfile>) -> bool {
    path.file_name().is_some_and(|s| {
        matches!(
            s.to_ascii_lowercase().as_str(),
            ".git" | ".moyai" | ".codex" | ".agents" | ".claude"
        )
    }) || profile.is_some_and(|p| {
        p.read_only_roots
            .iter()
            .any(|r| path_is_within(path, &r.requested) || path_is_within(path, &r.canonical))
    })
}

// Existing hard links and reparse points are never labelled, even if another
// name is under the same root. Keep the parent pinned during enumeration.
struct Tree<'a> {
    root: &'a SandboxPathSnapshot,
    capability: *mut c_void,
    profile: Option<&'a WorkspaceWriteSandboxProfile>,
    remaining: &'a [SandboxPathSnapshot],
    caller: Option<HANDLE>,
    cancel: &'a CancellationToken,
}

impl Tree<'_> {
    fn as_caller<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        if let Some(caller) = self.caller {
            impersonated(caller, f)
        } else {
            f()
        }
    }

    fn inspect(&self, path: Utf8PathBuf, root: bool) -> Result<Option<Candidate>> {
        if self.cancel.is_cancelled() {
            return Err(refused("sandbox preparation cancelled"));
        }
        // Exclusions prevent granting write access. A new child can still
        // inherit the registered directory's label before our next visit.
        let excluded = protected(&path, self.profile);
        if (excluded && self.profile.is_some())
            || self
                .remaining
                .iter()
                .any(|r| path_is_within(&path, &r.canonical))
        {
            return Ok(None);
        }
        let mut rights = READ_CONTROL | FILE_READ_ATTRIBUTES;
        if self.profile.is_some() {
            rights |= FILE_WRITE_DATA | FILE_APPEND_DATA;
        }
        let pin = match open_walk_object(&path, rights) {
            Ok(pin) => pin,
            Err(_) if !root && self.profile.is_some() => return Ok(None),
            Err(e) => return Err(e),
        };
        let info = walk_object_information(pin.raw())?;
        let directory = info.dwFileAttributes & 0x10 != 0;
        if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
            || (!directory && info.nNumberOfLinks != 1)
        {
            return Ok(None);
        }
        verify_opened_path(pin.raw(), &path)?;
        if root && (!directory || opened_object_identity(pin.raw())? != self.root.identity) {
            return Err(refused("sandbox registration root changed"));
        }
        let label = ace(&mut read_label(pin.raw())?)?;
        let mut id = [0u8; 20];
        for (chunk, value) in id.chunks_exact_mut(4).zip([
            info.dwVolumeSerialNumber,
            info.nFileIndexHigh,
            info.nFileIndexLow,
            info.ftCreationTime.dwHighDateTime,
            info.ftCreationTime.dwLowDateTime,
        ]) {
            chunk.copy_from_slice(&value.to_le_bytes());
        }
        let granted = has_capability_write(pin.raw(), self.capability)?;
        // Never adopt pre-existing, explicit labels in excluded subtrees.
        // Only follow a matching inherited grant and mandatory label on release.
        if excluded
            && (!granted
                || !label
                    .as_deref()
                    .is_some_and(|l| low(l) && l[1] & INHERITED_ACE as u8 != 0))
        {
            return Ok(None);
        }
        if self.profile.is_some() && !granted && !root {
            // WRITE_DAC is acquired with the caller's token, only after link checks.
            let Ok(write) =
                open_walk_object(&path, READ_CONTROL | WRITE_DAC | FILE_READ_ATTRIBUTES)
            else {
                return Ok(None);
            };
            if opened_object_identity(write.raw())? != opened_object_identity(pin.raw())? {
                return Err(refused("sandbox capability target changed"));
            }
            update_opened_path_acl(write.raw(), &path, self.capability, AclChange::AllowWrite)?;
        }
        Ok(Some(Candidate {
            pin,
            path,
            directory,
            id,
            label,
            had_grant: granted,
        }))
    }

    fn visit(
        &self,
        parent: &Candidate,
        depth: usize,
        apply: &mut impl FnMut(&[Candidate]) -> Result<()>,
        mut missed: Option<&mut Vec<Utf8PathBuf>>,
    ) -> Result<()> {
        if !parent.directory {
            return Ok(());
        }
        if depth > MAX_HANDOFF_DEPTH {
            return Err(refused("sandbox directory nesting limit"));
        }
        let mut entries = self.as_caller(|| match std::fs::read_dir(&parent.path) {
            Ok(it) => Ok(Some(it)),
            Err(e)
                if self.profile.is_some()
                    && depth != 0
                    && e.kind() == std::io::ErrorKind::PermissionDenied =>
            {
                Ok(None)
            }
            Err(e) => Err(refused(format!("read workspace directory: {e}"))),
        })?;
        let Some(entries) = entries.as_mut() else {
            return Ok(());
        };
        loop {
            let (batch, done) = self.as_caller(|| {
                let mut batch = Vec::new();
                for _ in 0..256 {
                    let Some(entry) = entries.next() else {
                        return Ok((batch, true));
                    };
                    let entry = entry.map_err(|e| refused(format!("read workspace entry: {e}")))?;
                    let Ok(child) = Utf8PathBuf::from_path_buf(entry.path()) else {
                        continue;
                    };
                    match self.inspect(child.clone(), false) {
                        Ok(Some(item)) => batch.push(item),
                        Ok(None) => {}
                        Err(e) => match missed.as_deref_mut() {
                            Some(paths) => paths.push(child),
                            None if self.profile.is_none() => {
                                return Err(refused(format!(
                                    "restore sandbox label at {child}: {e}"
                                )));
                            }
                            None => return Err(e),
                        },
                    }
                }
                Ok((batch, false))
            })?;
            apply(&batch)?;
            for child in batch.iter().filter(|item| item.directory) {
                if let Err(error) = self.visit(child, depth + 1, apply, missed.as_deref_mut()) {
                    if let Some(paths) = missed.as_deref_mut() {
                        paths.push(child.path.clone());
                    } else {
                        return Err(error);
                    }
                }
            }
            if done {
                break;
            }
        }
        Ok(())
    }
}

fn key(path: &Utf8Path) -> String {
    normalize_windows_identity(path.as_str())
}

pub(super) fn prepare(
    caller: HANDLE,
    profile: &WorkspaceWriteSandboxProfile,
    prepared: &PreparedSandbox,
    cancel: &CancellationToken,
) -> Result<()> {
    let sid = crate::sandbox_broker::token::user_sid(caller).map_err(refused)?;
    let workspace = key(&profile.workspace_root);
    if !prepared
        .roots
        .iter()
        .any(|r| r.deny_outside_root && key(&r.root.canonical) == workspace)
    {
        return Err(refused(
            "workspace registration does not match a pinned root",
        ));
    }
    let db = database(true)?.ok_or_else(|| refused("missing sandbox register"))?;
    let directory = descriptor("S:(ML;OICI;NW;;;LW)")?;
    let file = descriptor("S:(ML;;NW;;;LW)")?;
    let mut selected = Vec::new();
    for cap in &prepared.roots {
        let root = &cap.root;
        let temporary = !cap.deny_outside_root;
        let tree = Tree {
            root,
            capability: cap.sid.raw(),
            profile: Some(profile),
            remaining: &[],
            caller: Some(caller),
            cancel,
        };
        let top = tree
            .as_caller(|| tree.inspect(root.canonical.clone(), true))?
            .ok_or_else(|| refused("invalid or protected sandbox write root"))?;
        let path = key(&root.canonical);
        // Only roots and exceptions are persistent. A matching label may
        // already be ours through a different workspace or user.
        let mut known = Vec::new();
        if !temporary {
            let mut query = db
                .prepare("SELECT DISTINCT root FROM registered")
                .map_err(database_error)?;
            for row in query
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(database_error)?
            {
                known.push(Utf8PathBuf::from(row.map_err(database_error)?));
            }
            let snapshot = serde_json::to_string(root).map_err(|e| refused(e.to_string()))?;
            db.execute(
                "INSERT INTO registered VALUES(?1,?2,?3,?4)
                ON CONFLICT(sid,workspace,root) DO UPDATE SET snapshot=excluded.snapshot
                WHERE registered.snapshot != excluded.snapshot",
                params![sid, workspace, path, snapshot],
            )
            .map_err(database_error)?;
            selected.push(path);
        }
        let mut apply = |items: &[Candidate]| -> Result<()> {
            if !temporary {
                for item in items.iter().filter(|i| i.label.as_deref().is_some_and(low)) {
                    // A file moved into a registered tree has no root grant yet.
                    // A nested registration must not adopt its parent's labels.
                    if !known.iter().any(|r| {
                        path_is_within(&item.path, r)
                            && (item.had_grant || !same_windows_path(r, &root.canonical))
                    }) {
                        db.execute(
                            "INSERT OR IGNORE INTO preexisting_low VALUES(?1)",
                            [item.id.as_slice()],
                        )
                        .map_err(database_error)?;
                    }
                }
            }
            for item in items.iter().filter(|i| i.label.is_none()) {
                if cancel.is_cancelled() {
                    return Err(refused("sandbox preparation cancelled"));
                }
                let handle = reopen(item)?;
                if ace(&mut read_label(handle.raw())?)?.is_some() {
                    continue;
                }
                set_label(
                    handle.raw(),
                    if item.directory { directory.0 } else { file.0 },
                )?;
                if !ace(&mut read_label(handle.raw())?)?
                    .as_deref()
                    .is_some_and(low)
                {
                    return Err(refused("low mandatory label was not retained"));
                }
            }
            Ok(())
        };
        apply(std::slice::from_ref(&top))?;
        if !temporary {
            tree.visit(&top, 0, &mut apply, None)?;
        }
    }
    // Reconcile removed additional directories when the new profile is used.
    restore(&db, Some((&sid, &workspace)), &selected, cancel).map(|_| ())
}

fn restore(
    db: &Connection,
    owner: Option<(&str, &str)>,
    keep: &[String],
    cancel: &CancellationToken,
) -> Result<Vec<Utf8PathBuf>> {
    let mut pending = Vec::new();
    let mut remaining = Vec::new();
    {
        let mut query = db
            .prepare("SELECT sid,workspace,root,snapshot FROM registered")
            .map_err(database_error)?;
        let rows = query
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })
            .map_err(database_error)?;
        for row in rows {
            let (sid, ws, path, snapshot) = row.map_err(database_error)?;
            let root: SandboxPathSnapshot = serde_json::from_str(&snapshot)
                .map_err(|e| refused(format!("invalid sandbox registration at {path}: {e}")))?;
            if owner.is_none_or(|o| o == (sid.as_str(), ws.as_str())) && !keep.contains(&path) {
                pending.push((sid, ws, path, root));
            } else {
                remaining.push(root);
            }
        }
    }
    if pending.is_empty() {
        return Ok(Vec::new());
    }
    let exceptions = db
        .prepare("SELECT identity FROM preexisting_low")
        .map_err(database_error)?
        .query_map([], |r| r.get::<_, Vec<u8>>(0))
        .map_err(database_error)?
        .collect::<std::result::Result<std::collections::HashSet<_>, _>>()
        .map_err(database_error)?;
    let empty = descriptor("S:")?;
    let mut missed = Vec::new();
    for (sid, ws, path, root) in pending {
        let before = missed.len();
        let mut remove = || -> Result<()> {
            if !is_fixed_local_windows_path(&root.canonical) || key(&root.canonical) != path {
                return Err(refused("invalid stored sandbox registration"));
            }
            if !root
                .canonical
                .try_exists()
                .map_err(|e| refused(e.to_string()))?
            {
                return Ok(());
            }
            let cap = LocalSid::from_string(&capability_sid_for_root(&root))?;
            let tree = Tree {
                root: &root,
                capability: cap.raw(),
                profile: None,
                remaining: &remaining,
                caller: None,
                cancel,
            };
            let Some(top) = tree.inspect(root.canonical.clone(), true)? else {
                return Ok(());
            };
            let mut clear = |items: &[Candidate]| -> Result<()> {
                for item in items {
                    let Some(label) = item.label.as_deref().filter(|l| low(l)) else {
                        continue;
                    };
                    if !item.had_grant
                        || exceptions.contains(item.id.as_slice())
                        || label[1] & !(INHERITED_ACE as u8) != if item.directory { 3 } else { 0 }
                    {
                        continue;
                    }
                    let clear_one = || -> Result<()> {
                        let handle = reopen(item)?;
                        if ace(&mut read_label(handle.raw())?)?.as_deref() != Some(label) {
                            return Ok(());
                        }
                        set_label(handle.raw(), empty.0)?;
                        if ace(&mut read_label(handle.raw())?)?.is_some() {
                            return Err(refused("mandatory label not removed"));
                        }
                        Ok(())
                    };
                    if let Err(e) = clear_one() {
                        if owner.is_some() {
                            return Err(refused(format!(
                                "restore sandbox label at {}: {e}",
                                item.path
                            )));
                        }
                        missed.push(item.path.clone());
                    }
                }
                Ok(())
            };
            let mut unvisited = Vec::new();
            tree.visit(
                &top,
                0,
                &mut clear,
                owner.is_none().then_some(&mut unvisited),
            )?;
            clear(std::slice::from_ref(&top))?;
            missed.extend(unvisited);
            Ok(())
        };
        if let Err(e) = remove() {
            if owner.is_some() {
                return Err(e);
            }
            // Failure to visit a subtree must not strand the other registrations.
            missed.push(root.canonical.clone());
        }
        // A retry needs the original root identity and the exceptions for labels
        // that already existed when the workspace was registered.
        if missed.len() != before {
            continue;
        }
        db.execute(
            "DELETE FROM registered WHERE sid=?1 AND workspace=?2 AND root=?3",
            params![sid, ws, path],
        )
        .map_err(database_error)?;
    }
    if remaining.is_empty() && missed.is_empty() {
        db.execute("DELETE FROM preexisting_low", [])
            .map_err(database_error)?;
    }
    missed.sort();
    missed.dedup();
    Ok(missed)
}

pub(crate) fn release(owner: Option<(&str, &Utf8Path)>) -> Result<Vec<Utf8PathBuf>> {
    let _lock = ACL_MUTATION
        .lock()
        .map_err(|_| refused("sandbox ACL lock is poisoned"))?;
    let Some(db) = database(false)? else {
        return Ok(Vec::new());
    };
    let Some((sid, path)) = owner else {
        return restore_all(db, &data_directory()?);
    };
    restore(&db, Some((sid, &key(path))), &[], &CancellationToken::new())
}

fn restore_all(db: Connection, dir: &std::path::Path) -> Result<Vec<Utf8PathBuf>> {
    let missed = restore(&db, None, &[], &CancellationToken::new())?;
    if missed.is_empty() {
        db.close().map_err(|(_, e)| database_error(e))?;
        std::fs::remove_file(dir.join("roots.sqlite")).map_err(|e| refused(e.to_string()))?;
        std::fs::remove_dir(dir).map_err(|e| refused(e.to_string()))?;
    }
    Ok(missed)
}

#[cfg(test)]
mod tests {
    use super::super::tests::fixture;
    use super::*;

    fn grant(path: &Utf8Path, cap: *mut c_void) {
        let pin = open_walk_object(path, READ_CONTROL | WRITE_DAC | FILE_READ_ATTRIBUTES).unwrap();
        update_opened_path_acl(pin.raw(), path, cap, AclChange::AllowWrite).unwrap();
    }

    fn label(path: &Utf8Path) -> Option<Vec<u8>> {
        let pin = open_walk_object(path, READ_CONTROL | FILE_READ_ATTRIBUTES).unwrap();
        ace(&mut read_label(pin.raw()).unwrap()).unwrap()
    }

    fn registered(db: Connection, root: &SandboxPathSnapshot) -> Connection {
        db.execute_batch(
            "CREATE TABLE registered(sid TEXT, workspace TEXT, root TEXT, snapshot TEXT);
                          CREATE TABLE preexisting_low(identity BLOB PRIMARY KEY) WITHOUT ROWID;",
        )
        .unwrap();
        db.execute(
            "INSERT INTO registered VALUES('test','workspace',?1,?2)",
            params![key(&root.canonical), serde_json::to_string(root).unwrap()],
        )
        .unwrap();
        db
    }

    #[test]
    fn release_preserves_existing_labels_and_links_and_reports_unreadable_paths() {
        let (_dir, workspace, profile) = fixture();
        let root = profile
            .writable_roots
            .iter()
            .find(|r| r.requested == workspace)
            .unwrap();
        let cap = LocalSid::from_string(&capability_sid_for_root(root)).unwrap();
        let register = workspace.parent().unwrap().join("labels");
        std::fs::create_dir(&register).unwrap();
        let file = register.join("roots.sqlite");
        let db = registered(Connection::open(&file).unwrap(), root);
        db.execute("INSERT INTO preexisting_low VALUES(zeroblob(20))", [])
            .unwrap();
        let outside = workspace.parent().unwrap().join("outside");
        std::fs::write(&outside, b"outside").unwrap();
        let explicit = workspace.join(".agents");
        std::fs::write(&explicit, b"prior").unwrap();
        let prior = descriptor("S:(ML;;NW;;;LW)").unwrap();
        for path in [&outside, &explicit] {
            let pin =
                open_walk_object(path, READ_CONTROL | WRITE_OWNER | FILE_READ_ATTRIBUTES).unwrap();
            set_label(pin.raw(), prior.0).unwrap();
            grant(path, cap.raw());
        }
        std::fs::hard_link(&outside, workspace.join("link")).unwrap();
        let directory = descriptor("S:(ML;OICI;NW;;;LW)").unwrap();
        grant(&workspace, cap.raw());
        let pin = open_walk_object(
            &workspace,
            READ_CONTROL | WRITE_OWNER | FILE_READ_ATTRIBUTES,
        )
        .unwrap();
        set_label(pin.raw(), directory.0).unwrap();
        drop(pin);
        let locked = workspace.join(".claude");
        let sibling = workspace.join(".git");
        std::fs::write(&locked, b"busy").unwrap();
        std::fs::create_dir(&sibling).unwrap();
        let leaf = sibling.join("child");
        std::fs::write(&leaf, b"ok").unwrap();
        assert!(low(&label(&leaf).unwrap()));
        let before = [label(&outside).unwrap(), label(&explicit).unwrap()];
        // An exclusive data handle still permits security metadata access.
        // Deny READ_CONTROL for this disposable file and retain a restore handle.
        let pin =
            open_walk_object(&locked, READ_CONTROL | WRITE_DAC | FILE_READ_ATTRIBUTES).unwrap();
        let mut previous = vec![0usize; 1024];
        let mut needed = 0;
        assert_ne!(
            unsafe {
                GetKernelObjectSecurity(
                    pin.raw(),
                    DACL_SECURITY_INFORMATION,
                    previous.as_mut_ptr().cast(),
                    std::mem::size_of_val(&previous[..]) as u32,
                    &mut needed,
                )
            },
            0
        );
        let denied = descriptor("D:P(D;;RC;;;OW)(A;;FA;;;OW)(A;;FA;;;SY)").unwrap();
        assert_ne!(
            unsafe { SetKernelObjectSecurity(pin.raw(), DACL_SECURITY_INFORMATION, denied.0) },
            0
        );
        let inaccessible = open_walk_object(&locked, READ_CONTROL | FILE_READ_ATTRIBUTES).is_err();
        let result = restore_all(db, register.as_std_path());
        assert_ne!(
            unsafe {
                SetKernelObjectSecurity(
                    pin.raw(),
                    DACL_SECURITY_INFORMATION,
                    previous.as_mut_ptr().cast(),
                )
            },
            0
        );
        assert!(inaccessible);
        assert_eq!(result.unwrap(), vec![locked.clone()]);
        let db = Connection::open_with_flags(&file, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)
            .unwrap();
        assert_eq!(
            db.query_row("SELECT root FROM registered", [], |row| {
                row.get::<_, String>(0)
            })
            .unwrap(),
            key(&workspace)
        );
        assert!(
            db.query_row("SELECT EXISTS(SELECT 1 FROM preexisting_low)", [], |row| {
                row.get::<_, bool>(0)
            })
            .unwrap()
        );
        assert!(low(&label(&locked).unwrap()));
        assert!(label(&sibling).is_none() && label(&leaf).is_none());
        assert!(restore_all(db, register.as_std_path()).unwrap().is_empty());
        assert!(!register.exists());
        assert!(label(&locked).is_none());
        assert_eq!(
            [label(&outside).unwrap(), label(&explicit).unwrap()],
            before
        );
        assert_eq!(std::fs::read(&outside).unwrap(), b"outside");
    }

    #[test]
    fn release_restores_inherited_labels_even_on_names_excluded_from_preparation() {
        for uninstall in [true, false] {
            let (_dir, workspace, profile) = fixture();
            let root = profile
                .writable_roots
                .iter()
                .find(|r| r.requested == workspace)
                .unwrap();
            let cap = LocalSid::from_string(&capability_sid_for_root(root)).unwrap();
            let db = registered(Connection::open_in_memory().unwrap(), root);
            let cache = workspace.join("cache");
            std::fs::create_dir(&cache).unwrap();
            let prior = cache.join(".codex");
            std::fs::write(&prior, b"").unwrap();
            let dir = descriptor("S:(ML;OICI;NW;;;LW)").unwrap();
            for path in [&workspace, &cache] {
                grant(path, cap.raw());
                let target =
                    open_walk_object(path, READ_CONTROL | WRITE_OWNER | FILE_READ_ATTRIBUTES)
                        .unwrap();
                set_label(target.raw(), dir.0).unwrap();
            }
            let cancel = CancellationToken::new();
            let check = Tree {
                root,
                capability: cap.raw(),
                profile: Some(&profile),
                remaining: &[],
                caller: None,
                cancel: &cancel,
            };
            assert!(check.inspect(prior.clone(), false).unwrap().is_none());
            assert!(label(&prior).is_none());
            let mut paths = vec![];
            for (name, data) in [
                ("empty", ""),
                ("normal", "abc"),
                (".git", ""),
                (".moyai", "abc"),
                (".agents", "other"),
            ] {
                let p = cache.join(name);
                std::fs::write(&p, data).unwrap();
                let tag = label(&p).unwrap();
                assert!(low(&tag));
                let pin = open_walk_object(&p, READ_CONTROL | FILE_READ_ATTRIBUTES).unwrap();
                assert!(has_capability_write(pin.raw(), cap.raw()).unwrap());
                if name.starts_with('.') {
                    assert!(check.inspect(p.clone(), false).unwrap().is_none());
                }
                assert_ne!(tag[1] & INHERITED_ACE as u8, 0);
                paths.push(p);
            }
            let owner = (!uninstall).then_some(("test", "workspace"));
            let missed = restore(&db, owner, &[], &cancel).unwrap();
            let left = paths
                .iter()
                .filter(|path| label(path).is_some())
                .collect::<Vec<_>>();

            assert!(left.is_empty() && missed.is_empty());
            assert!(label(&prior).is_none());
        }
    }
}
