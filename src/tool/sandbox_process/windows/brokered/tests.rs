use super::*;
use crate::config::ResolvedConfig;
use crate::tool::executable::ResolvedExecutable;
use crate::workspace::WorkspaceDiscovery;

mod identity;
mod python_gate;

pub(super) fn fixture() -> (tempfile::TempDir, Utf8PathBuf, WorkspaceWriteSandboxProfile) {
    let parent = std::env::current_dir().unwrap().join("target");
    std::fs::create_dir_all(&parent).unwrap();
    let fixture = tempfile::Builder::new()
        .prefix("moyai-broker-handoff-")
        .tempdir_in(parent)
        .unwrap();
    let root = Utf8PathBuf::from_path_buf(fixture.path().join("workspace")).unwrap();
    let temp = Utf8PathBuf::from_path_buf(fixture.path().join("temp")).unwrap();
    std::fs::create_dir(&root).unwrap();
    std::fs::create_dir(&temp).unwrap();
    let workspace =
        WorkspaceDiscovery::discover_fixed_root(&root, &ResolvedConfig::default()).unwrap();
    let profile = WorkspaceWriteSandboxProfile::compile(&workspace, [temp]).unwrap();
    (fixture, root, profile)
}

#[test]
fn fixed_local_root_accepts_the_same_folder_as_saved_by_the_runner() {
    let (_fixture, root, ordinary) = fixture();
    // Shared Runner mappings persist the absolute path returned by canonicalize.
    let saved = Utf8PathBuf::from_path_buf(std::fs::canonicalize(&root).unwrap()).unwrap();
    let workspace =
        WorkspaceDiscovery::discover_fixed_root(&saved, &ResolvedConfig::default()).unwrap();
    let shared = WorkspaceWriteSandboxProfile::compile(&workspace, []).unwrap();
    let before = &ordinary.writable_roots[0];
    let after = &shared.writable_roots[0];
    assert_eq!(before.identity, after.identity);
    assert_eq!(before.canonical, after.canonical);
    for entry in [before, after] {
        assert!(is_fixed_local_windows_path(&entry.requested));
        assert!(canonical_windows_path_is_local(&entry.canonical));
        let pin = open_verified_acl_path(entry).unwrap();
        assert_eq!(opened_object_identity(pin.raw()).unwrap(), before.identity);
    }
}

#[test]
fn fixed_local_root_rejects_relative_network_and_device_paths() {
    for path in [
        r"relative",
        r"C:relative",
        r"\rooted",
        r"\\server\share\folder",
        r"\\?\UNC\server\share\folder",
        r"\\.\C:\folder",
        r"\\.\pipe\test",
        r"\\?\GLOBALROOT\Device\HarddiskVolume1\folder",
        r"\\?\C:relative",
    ] {
        assert!(
            !is_fixed_local_windows_path(camino::Utf8Path::new(path)),
            "{path}"
        );
    }
}

fn run(
    profile: WorkspaceWriteSandboxProfile,
    root: &Utf8PathBuf,
    script: String,
) -> SandboxedProcessOutput {
    let environment = crate::tool::sandbox_process::captured_process_environment(
        &ResolvedConfig::default().shell,
    );
    let executable = ResolvedExecutable::resolve("powershell.exe", root, &environment).unwrap();
    let request = SandboxedProcessRequest {
        argv: vec![
            executable.path().to_string(),
            "-NoProfile".into(),
            "-NonInteractive".into(),
            "-Command".into(),
            script,
        ],
        executable,
        cwd: root.clone(),
        environment,
        stdin: Vec::new(),
        timeout_ms: Some(30_000),
        max_output_bytes: 128 * 1024,
        hide_window: true,
        cancel: tokio_util::sync::CancellationToken::new(),
    };
    crate::sandbox_broker::execute(profile, request, None).unwrap()
}

fn literal(path: &camino::Utf8Path) -> String {
    path.as_str().replace('\'', "''")
}

const CREATE_PRIVATE: &str = r#"
$ErrorActionPreference='Stop';
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class PrivateDirectory {
 [StructLayout(LayoutKind.Sequential)] public struct SA { public int Length; public IntPtr Descriptor; public int Inherit; }
 [DllImport("advapi32.dll", CharSet=CharSet.Unicode, SetLastError=true)] static extern bool ConvertStringSecurityDescriptorToSecurityDescriptorW(string text,uint revision,out IntPtr descriptor,out uint bytes);
 [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)] static extern bool CreateDirectoryW(string path,ref SA attributes);
 [DllImport("kernel32.dll")] static extern IntPtr LocalFree(IntPtr allocation);
 public static void Create(string path) {
  IntPtr descriptor; uint bytes;
  if(!ConvertStringSecurityDescriptorToSecurityDescriptorW("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;OW)",1,out descriptor,out bytes)) throw new System.ComponentModel.Win32Exception();
  try { var attributes=new SA { Length=Marshal.SizeOf(typeof(SA)),Descriptor=descriptor,Inherit=0 };
   if(!CreateDirectoryW(path,ref attributes)) throw new System.ComponentModel.Win32Exception();
  } finally { LocalFree(descriptor); }
 }
}
'@;
"#;

#[test]
fn broker_private_0700_temp_and_workspace_survive_host_and_next_effect() {
    let (_fixture, root, profile) = fixture();
    let private = root.join("private");
    let normal = root.join("normal");
    let script = format!(
        r#"{CREATE_PRIVATE}
[PrivateDirectory]::Create('{}');
New-Item -ItemType Directory -Path '{}' | Out-Null;
[PrivateDirectory]::Create((Join-Path $env:TEMP 'private'));
New-Item -ItemType Directory -Path (Join-Path $env:TEMP 'normal') | Out-Null;
foreach($directory in @('{}','{}',(Join-Path $env:TEMP 'private'),(Join-Path $env:TEMP 'normal'))) {{
 [IO.File]::WriteAllText((Join-Path $directory 'first.txt'),'first');
 if([IO.File]::ReadAllText((Join-Path $directory 'first.txt')) -ne 'first') {{ throw 'readback' }};
 if(@(Get-ChildItem -LiteralPath $directory).Count -ne 1) {{ throw 'enumeration' }};
}};
Write-Output private-and-normal-rw-ok;
"#,
        literal(&private),
        literal(&normal),
        literal(&private),
        literal(&normal)
    );
    let output = run(profile.clone(), &root, script);
    assert_eq!(
        output.exit_code,
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr.bytes)
    );
    assert!(output.process_tree_reaped);
    assert!(
        output.cleanup_errors.is_empty(),
        "{:?}",
        output.cleanup_errors
    );
    assert!(String::from_utf8_lossy(&output.stdout.bytes).contains("private-and-normal-rw-ok"));
    assert_eq!(
        std::fs::read_dir(
            profile
                .effect_temp_base
                .as_ref()
                .unwrap()
                .requested
                .as_std_path()
        )
        .unwrap()
        .count(),
        0
    );
    for directory in [&private, &normal] {
        assert_eq!(
            std::fs::read_to_string(directory.join("first.txt")).unwrap(),
            "first"
        );
        std::fs::write(directory.join("host.txt"), "host").unwrap();
        assert_eq!(std::fs::read_dir(directory).unwrap().count(), 2);
    }
    let script = format!(
        r#"{CREATE_PRIVATE}
foreach($directory in @('{}','{}')) {{
 if([IO.File]::ReadAllText((Join-Path $directory 'host.txt')) -ne 'host') {{ throw 'host input' }};
 [PrivateDirectory]::Create((Join-Path $directory 'nested-private'));
 New-Item -ItemType Directory -Path (Join-Path $directory 'nested-normal') | Out-Null;
 foreach($nested in @('nested-private','nested-normal')) {{
  [IO.File]::WriteAllText((Join-Path (Join-Path $directory $nested) 'second.txt'),'second');
 }};
}};
Write-Output next-effect-rw-ok;
"#,
        literal(&private),
        literal(&normal)
    );
    let output = run(profile, &root, script);
    assert_eq!(
        output.exit_code,
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr.bytes)
    );
    assert!(output.process_tree_reaped);
    assert!(
        output.cleanup_errors.is_empty(),
        "{:?}",
        output.cleanup_errors
    );
    for directory in [&private, &normal] {
        for nested in ["nested-private", "nested-normal"] {
            let nested = directory.join(nested);
            assert_eq!(
                std::fs::read_to_string(nested.join("second.txt")).unwrap(),
                "second"
            );
            std::fs::write(nested.join("host-second.txt"), "host-second").unwrap();
        }
    }
}

#[test]
fn directory_handoff_inherits_to_future_children_without_changing_existing_child_acl() {
    check_directory_handoff(false, false);
}

#[test]
fn directory_handoff_legacy_inheritance_remains_effective_after_a_parent_update() {
    check_directory_handoff(true, false);
}

fn deep_cache(root: &camino::Utf8Path) -> Utf8PathBuf {
    let mut path = root.to_owned();
    while path.as_str().encode_utf16().count() <= 260 {
        path.push("cache-entry-0123456789abcdef");
    }
    std::fs::create_dir_all(&path).unwrap();
    path
}

#[test]
fn long_path_temp_walk_skips_links_and_workspace_handoff_rejects_them() {
    let (_fixture, root, profile) = fixture();
    let temp = profile.effect_temp_base.as_ref().unwrap();
    let cache = deep_cache(&temp.requested);
    let file = cache.join("index");
    std::fs::write(&file, "cached").unwrap();
    let validate = || {
        walk(
            &temp.requested,
            &temp.canonical,
            &profile,
            &mut WalkBudget {
                objects: 0,
                deadline: Instant::now() + HANDOFF_TIMEOUT,
            },
            0,
            None,
        )
    };
    validate().unwrap();
    let outside = root.join("existing.txt");
    std::fs::write(&outside, "unchanged").unwrap();
    let before = dacl_bytes(&outside);
    std::fs::hard_link(&outside, cache.join("alias")).unwrap();
    // TEMP cleanup unlinks aliases without visiting their targets. A workspace
    // handoff must refuse to repair the ACL of a newly owned shared file.
    validate().unwrap();
    let alias = deep_cache(&root).join("alias");
    std::fs::hard_link(&file, &alias).unwrap();
    let caller = open_effective_cleanup_token().unwrap();
    let owner =
        LocalSid::from_string(&crate::sandbox_broker::token::user_sid(caller.raw()).unwrap())
            .unwrap();
    let workspace = profile
        .writable_roots
        .iter()
        .find(|snapshot| snapshot.requested == root)
        .unwrap();
    let capability = LocalSid::from_string(&capability_sid_for_root(workspace)).unwrap();
    let before_file = dacl_bytes(&file);
    let error = walk(
        &alias,
        &workspace.canonical,
        &profile,
        &mut WalkBudget {
            objects: 0,
            deadline: Instant::now() + HANDOFF_TIMEOUT,
        },
        0,
        Some((owner.raw(), owner.raw(), capability.raw(), caller.raw())),
    )
    .unwrap_err();
    assert_eq!(dacl_bytes(&file), before_file);
    assert!(error.to_string().contains("hard-linked"), "{error}");
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "unchanged");
    assert_eq!(dacl_bytes(&outside), before);
}

#[test]
fn long_path_directory_handoff_keeps_existing_children_and_future_access() {
    check_directory_handoff(false, true);
}

fn check_directory_handoff(legacy: bool, deep: bool) {
    use windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
    use windows_sys::Win32::Security::{GetSecurityDescriptorDacl, SetKernelObjectSecurity};
    let (_fixture, root, profile) = fixture();
    let token = open_current_process_token().unwrap();
    let sid = crate::sandbox_broker::token::user_sid(token.raw()).unwrap();
    let host = LocalSid::from_string(&sid).unwrap();
    let acl = |extra: &str| {
        let dacl = format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{sid}){extra}");
        let mut sd = null_mut();
        assert_ne!(
            unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    to_wide(&dacl).as_ptr(),
                    1,
                    &mut sd,
                    null_mut(),
                )
            },
            0
        );
        LocalAllocation(sd)
    };
    if legacy {
        let pin = open_walk_object(&root, READ_CONTROL | WRITE_DAC | FILE_READ_ATTRIBUTES).unwrap();
        assert_ne!(
            unsafe { SetKernelObjectSecurity(pin.raw(), DACL_SECURITY_INFORMATION, acl("").0) },
            0
        );
    }
    let parent = if deep {
        deep_cache(&root)
    } else {
        root.clone()
    };
    let directory = parent.join("recovered");
    std::fs::create_dir(&directory).unwrap();
    let existing = directory.join("existing.txt");
    std::fs::write(&existing, "unchanged").unwrap();
    let before = dacl_bytes(&existing);
    let snapshot = profile
        .writable_roots
        .iter()
        .find(|snapshot| snapshot.requested == root)
        .unwrap();
    let capability = LocalSid::from_string(&capability_sid_for_root(snapshot)).unwrap();
    let _root_pin = open_verified_identity_path(snapshot).unwrap();
    let pin = open_walk_object(
        &directory,
        READ_CONTROL | WRITE_DAC | WRITE_OWNER | FILE_READ_ATTRIBUTES,
    )
    .unwrap();
    checked_walk_object(pin.raw(), &directory, &snapshot.canonical).unwrap();
    handoff_security(
        pin.raw(),
        &directory,
        host.raw(),
        capability.raw(),
        &profile,
        &mut WalkBudget {
            objects: 0,
            deadline: Instant::now() + HANDOFF_TIMEOUT,
        },
    )
    .unwrap();
    assert_eq!(
        dacl_bytes(&existing),
        before,
        "unchecked existing child was changed by propagation"
    );
    assert_eq!(std::fs::read_to_string(&existing).unwrap(), "unchanged");
    for path in [
        directory.join("host.txt"),
        directory.join("host-dir/child.txt"),
    ] {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&path, "host input").unwrap();
        let child = open_walk_object(&path, READ_CONTROL | FILE_READ_ATTRIBUTES).unwrap();
        assert!(
            has_capability_write(child.raw(), capability.raw()).unwrap(),
            "future host child lost root capability: {path}"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "host input");
    }
    if legacy {
        // A later, intentional parent update must still reach the existing child.
        let next = acl(&format!(
            "(A;OICI;0x1301bf;;;{})",
            capability_sid_for_root(snapshot)
        ));
        let (mut present, mut defaulted, mut dacl) = (0, 0, null_mut());
        assert_ne!(
            unsafe { GetSecurityDescriptorDacl(next.0, &mut present, &mut dacl, &mut defaulted) },
            0
        );
        assert!(!dacl.is_null());
        assert_eq!(
            unsafe {
                SetSecurityInfo(
                    pin.raw(),
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION,
                    null_mut(),
                    null_mut(),
                    dacl,
                    null_mut(),
                )
            },
            ERROR_SUCCESS
        );
        let child = open_walk_object(&existing, READ_CONTROL | FILE_READ_ATTRIBUTES).unwrap();
        assert!(has_capability_write(child.raw(), capability.raw()).unwrap());
        assert_eq!(std::fs::read_to_string(&existing).unwrap(), "unchanged");
    }
}

fn dacl_bytes(path: &camino::Utf8Path) -> Vec<u8> {
    let pin = open_walk_object(path, READ_CONTROL | FILE_READ_ATTRIBUTES).unwrap();
    let mut descriptor = null_mut();
    let mut acl = null_mut();
    assert_eq!(
        unsafe {
            GetSecurityInfo(
                pin.raw(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                &mut acl,
                null_mut(),
                &mut descriptor,
            )
        },
        ERROR_SUCCESS
    );
    let _descriptor = LocalAllocation(descriptor);
    assert!(!acl.is_null());
    unsafe { std::slice::from_raw_parts(acl.cast::<u8>(), (*acl).AclSize as usize).to_vec() }
}

fn restricted_writer(caller: HANDLE, capability: &LocalSid) -> OwnedHandle {
    use windows_sys::Win32::Security::{
        CreateRestrictedToken, DISABLE_MAX_PRIVILEGE, WRITE_RESTRICTED,
    };
    let restriction = SID_AND_ATTRIBUTES {
        Sid: capability.raw(),
        Attributes: 0,
    };
    let mut token = null_mut();
    assert_ne!(
        unsafe {
            CreateRestrictedToken(
                caller,
                DISABLE_MAX_PRIVILEGE | WRITE_RESTRICTED,
                0,
                null(),
                0,
                null(),
                1,
                &restriction,
                &mut token,
            )
        },
        0
    );
    OwnedHandle::new(token, "restricted test writer").unwrap()
}

#[test]
fn handoff_repairs_temp_permissions_under_the_caller() {
    // Exercise the service code without installing it. The fixture owner stands
    // in for the fresh SID; the two write restrictions are real Windows tokens.
    let (_fixture, root, profile) = fixture();
    let caller = open_effective_cleanup_token().unwrap();
    let sid = crate::sandbox_broker::token::user_sid(caller.raw()).unwrap();
    let owner = LocalSid::from_string(&sid).unwrap();
    let temp = profile.effect_temp_base.as_ref().unwrap();
    let workspace = profile
        .writable_roots
        .iter()
        .find(|s| s.requested == root)
        .unwrap();
    let cache = LocalSid::from_string(&capability_sid_for_root(temp)).unwrap();
    let capability = LocalSid::from_string(&capability_sid_for_root(workspace)).unwrap();
    let cleanup = restricted_writer(caller.raw(), &cache);
    let next = restricted_writer(caller.raw(), &capability);
    let pin = open_verified_acl_path(temp).unwrap();
    replace_effect_temp_acl(pin.raw(), &temp.requested, cache.raw()).unwrap();
    let _root_pin = open_verified_identity_path(workspace).unwrap();
    let source = temp.requested.join("package");
    let moved = root.join("package");
    let single = root.join("single.txt");
    let linked = root.join("linked.txt");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(source.join("data.txt"), "moved").unwrap();
    std::fs::write(temp.requested.join("single.txt"), "single").unwrap();
    std::fs::rename(temp.requested.join("single.txt"), &single).unwrap();
    std::fs::write(temp.requested.join("cache"), "linked").unwrap();
    std::fs::rename(&source, &moved).unwrap();
    std::fs::hard_link(temp.requested.join("cache"), &linked).unwrap();
    std::fs::remove_file(temp.requested.join("cache")).unwrap();
    let files = [moved.join("data.txt"), single.clone(), linked.clone()];
    impersonated(next.raw(), || {
        for file in &files {
            assert!(open_walk_object(file, FILE_GENERIC_WRITE).is_err());
        }
        Ok(())
    })
    .unwrap();
    impersonated(cleanup.raw(), || {
        let mut budget = WalkBudget {
            objects: 0,
            deadline: Instant::now() + HANDOFF_TIMEOUT,
        };
        let mut hand_back = |path: &camino::Utf8Path, token| {
            walk(
                path,
                &workspace.canonical,
                &profile,
                &mut budget,
                0,
                Some((owner.raw(), owner.raw(), capability.raw(), token)),
            )
        };
        // A caller with only data access must not borrow the process's ACL rights.
        let before = dacl_bytes(&single);
        assert!(hand_back(&single, cleanup.raw()).is_err());
        assert_eq!(dacl_bytes(&single), before);
        for path in [&moved, &single, &linked] {
            assert!(open_walk_object(path, WRITE_OWNER).is_err());
            hand_back(path, caller.raw())?;
            assert!(open_walk_object(path, WRITE_OWNER).is_err());
        }
        Ok(())
    })
    .unwrap();
    for file in &files {
        std::fs::write(file, "host").unwrap();
    }
    impersonated(next.raw(), || {
        for file in &files {
            std::fs::write(file, "next").unwrap();
        }
        std::fs::write(moved.join("new.txt"), "created").unwrap();
        Ok(())
    })
    .unwrap();
    for file in &files {
        assert_eq!(std::fs::read_to_string(file).unwrap(), "next");
    }
}

#[test]
fn handoff_keeps_outside_links_protected_paths_and_other_owners_unchanged() {
    let (fixture, root, _) = fixture();
    let outside = Utf8PathBuf::from_path_buf(fixture.path().join("outside.txt")).unwrap();
    let protected = root.join("AGENTS.md");
    let unrelated = root.join("other.txt");
    let paths = [&outside, &protected, &unrelated];
    for path in paths {
        std::fs::write(path, "unchanged").unwrap();
    }
    let before = paths.map(|p| dacl_bytes(p));
    let workspace =
        WorkspaceDiscovery::discover_fixed_root(&root, &ResolvedConfig::default()).unwrap();
    let profile = WorkspaceWriteSandboxProfile::compile(&workspace, std::iter::empty()).unwrap();
    assert!(
        profile
            .read_only_roots
            .iter()
            .any(|s| s.requested == protected)
    );
    let snapshot = profile
        .writable_roots
        .iter()
        .find(|s| s.requested == root)
        .unwrap();
    let _pin = open_verified_identity_path(snapshot).unwrap();
    let caller = open_effective_cleanup_token().unwrap();
    let sid = crate::sandbox_broker::token::user_sid(caller.raw()).unwrap();
    let host = LocalSid::from_string(&sid).unwrap();
    let other = LocalSid::from_string(&sandbox_process_private_sid()).unwrap();
    let capability = LocalSid::from_string(&capability_sid_for_root(snapshot)).unwrap();
    let check = |path: &camino::Utf8Path, owner: &LocalSid| {
        walk(
            path,
            &snapshot.canonical,
            &profile,
            &mut WalkBudget {
                objects: 0,
                deadline: Instant::now() + HANDOFF_TIMEOUT,
            },
            0,
            Some((owner.raw(), host.raw(), capability.raw(), caller.raw())),
        )
    };
    let error = check(&outside, &host).unwrap_err();
    assert!(
        error.to_string().contains("escaped its admitted root"),
        "{error}"
    );
    let alias = root.join("alias.txt");
    std::fs::hard_link(&outside, &alias).unwrap();
    let error = check(&alias, &host).unwrap_err();
    assert!(error.to_string().contains("hard-linked"), "{error}");
    check(&protected, &host).unwrap();
    check(&unrelated, &other).unwrap();
    for (path, acl) in paths.into_iter().zip(before) {
        assert_eq!(dacl_bytes(path), acl);
        assert_eq!(std::fs::read_to_string(path).unwrap(), "unchanged");
    }
}

#[test]
fn files_and_directories_moved_from_temp_remain_writable_after_handoff() {
    let (_fixture, root, profile) = fixture();
    let base = profile.effect_temp_base.clone().unwrap().requested;
    let script = r#"
$ErrorActionPreference = 'Stop'
$file = Join-Path $env:TEMP 'single.txt'
$directory = Join-Path $env:TEMP 'package'
[IO.Directory]::CreateDirectory($directory) | Out-Null
[IO.File]::WriteAllText($file, 'initial')
[IO.File]::WriteAllText((Join-Path $directory 'data.txt'), 'initial')
Move-Item -LiteralPath $file -Destination .
Move-Item -LiteralPath $directory -Destination .
"#;
    let output = run(profile.clone(), &root, script.into());
    assert_eq!(
        output.exit_code,
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr.bytes)
    );
    assert!(output.process_tree_reaped);
    assert!(
        output.cleanup_errors.is_empty(),
        "{:?}",
        output.cleanup_errors
    );
    assert_eq!(std::fs::read_dir(&base).unwrap().count(), 0);
    let files = [root.join("single.txt"), root.join("package/data.txt")];
    for file in &files {
        assert_eq!(std::fs::read_to_string(file).unwrap(), "initial");
        std::fs::write(file, "host").unwrap();
    }
    std::fs::write(root.join("package/host.txt"), "host").unwrap();
    let script = r#"
$ErrorActionPreference = 'Stop'
foreach ($path in 'single.txt', 'package/data.txt', 'package/host.txt') {
    if ([IO.File]::ReadAllText($path) -ne 'host') { throw $path }
    [IO.File]::WriteAllText($path, 'next')
}
[IO.File]::WriteAllText('package/new.txt', 'next')
"#;
    let output = run(profile, &root, script.into());
    assert_eq!(
        output.exit_code,
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr.bytes)
    );
    assert!(output.process_tree_reaped);
    assert!(
        output.cleanup_errors.is_empty(),
        "{:?}",
        output.cleanup_errors
    );
    for file in files
        .into_iter()
        .chain([root.join("package/host.txt"), root.join("package/new.txt")])
    {
        assert_eq!(std::fs::read_to_string(file).unwrap(), "next");
    }
}

#[test]
fn handoff_rejects_fresh_owner_hardlink_without_changing_shared_object() {
    let (_fixture, root, profile) = fixture();
    let script = "[IO.File]::WriteAllText('original.txt','content'); New-Item -ItemType HardLink -Path 'alias.txt' -Target 'original.txt' | Out-Null".to_string();
    let output = run(profile, &root, script);
    assert_eq!(
        output.exit_code,
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr.bytes)
    );
    assert!(output.process_tree_reaped);
    assert!(
        output
            .cleanup_errors
            .iter()
            .any(|error| error.contains("hard-linked")),
        "{:?}",
        output.cleanup_errors
    );
    assert_eq!(
        std::fs::read_to_string(root.join("original.txt")).unwrap(),
        "content"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("alias.txt")).unwrap(),
        "content"
    );
}

#[test]
fn a_tool_cache_is_writable_and_its_files_can_be_linked_into_the_workspace() {
    let (_fixture, root, profile) = fixture();
    let base = profile.effect_temp_base.clone().unwrap().requested;
    let script = "$ErrorActionPreference='Stop'; foreach($cache in @($env:UV_CACHE_DIR,$env:GOCACHE)) { if(-not $cache.StartsWith($env:TEMP)) { throw 'cache location' }; New-Item -ItemType Directory -Force $cache | Out-Null; [IO.File]::WriteAllText((Join-Path $cache '.lock'),'cached') }; New-Item -ItemType HardLink -Path 'installed.txt' -Target (Join-Path $env:UV_CACHE_DIR '.lock') | Out-Null".to_string();
    let output = run(profile.clone(), &root, script);
    assert_eq!(
        output.exit_code,
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr.bytes)
    );
    assert!(
        output.cleanup_errors.is_empty(),
        "{:?}",
        output.cleanup_errors
    );
    assert_eq!(std::fs::read_dir(base.as_std_path()).unwrap().count(), 0);
    // Both the user and the next command can keep working on the installed file.
    std::fs::write(root.join("installed.txt"), "host").unwrap();
    let output = run(
        profile,
        &root,
        "[IO.File]::WriteAllText('installed.txt','next')".into(),
    );
    assert_eq!(output.exit_code, Some(0));
    assert!(output.cleanup_errors.is_empty());
    assert_eq!(
        std::fs::read_to_string(root.join("installed.txt")).unwrap(),
        "next"
    );
}

#[test]
fn handoff_skips_existing_junction_without_traversing_outside() {
    let (fixture, root, profile) = fixture();
    let outside = Utf8PathBuf::from_path_buf(fixture.path().join("outside")).unwrap();
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("sentinel.txt"), "unchanged").unwrap();
    let link = root.join("existing-junction");
    let before = dacl_bytes(&outside.join("sentinel.txt"));
    let command = format!(
        "New-Item -ErrorAction Stop -ItemType Junction -Path '{}' -Target '{}' | Out-Null",
        literal(&link),
        literal(&outside)
    );
    let status = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &command])
        .status()
        .unwrap();
    assert!(status.success());
    // Low integrity may prevent creating a junction at all. Exercise the
    // matching-owner branch independently against this real fixture link.
    let snapshot = profile
        .writable_roots
        .iter()
        .find(|r| r.requested == root)
        .unwrap();
    let token = open_current_process_token().unwrap();
    let owner =
        LocalSid::from_string(&crate::sandbox_broker::token::user_sid(token.raw()).unwrap())
            .unwrap();
    let capability = LocalSid::from_string(&capability_sid_for_root(snapshot)).unwrap();
    let mut budget = WalkBudget {
        objects: 0,
        deadline: Instant::now() + HANDOFF_TIMEOUT,
    };
    let error = walk(
        &link,
        &snapshot.canonical,
        &profile,
        &mut budget,
        0,
        Some((owner.raw(), owner.raw(), capability.raw(), token.raw())),
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("rejects fresh-owner reparse"),
        "{error}"
    );
    assert_eq!(budget.objects, 1);
    let output = run(
        profile,
        &root,
        "[IO.File]::WriteAllText('normal.txt','content')".into(),
    );
    assert_eq!(output.exit_code, Some(0));
    assert!(
        output.cleanup_errors.is_empty(),
        "{:?}",
        output.cleanup_errors
    );
    assert_eq!(
        std::fs::read_to_string(outside.join("sentinel.txt")).unwrap(),
        "unchanged"
    );
    assert_eq!(before, dacl_bytes(&outside.join("sentinel.txt")));
    // Remove the junction itself before TempDir cleanup; never recurse through it.
    std::fs::remove_dir(root.join("existing-junction")).unwrap();
}

#[test]
fn handoff_rejects_fresh_owner_junction_without_traversing_outside() {
    let (fixture, root, profile) = fixture();
    let outside = Utf8PathBuf::from_path_buf(fixture.path().join("outside")).unwrap();
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("sentinel.txt"), "unchanged").unwrap();
    let script = format!(
        "$ErrorActionPreference='Stop'; try {{ New-Item -ItemType Junction -Path '{}' -Target '{}' | Out-Null; 'created' }} catch [System.ComponentModel.Win32Exception] {{ if ($_.Exception.NativeErrorCode -ne 5) {{ throw }}; 'creation-denied' }}",
        literal(&root.join("fresh-junction")),
        literal(&outside)
    );
    let output = run(profile, &root, script);
    assert_eq!(
        output.exit_code,
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr.bytes)
    );
    assert!(output.process_tree_reaped);
    let link = root.join("fresh-junction");
    match String::from_utf8_lossy(&output.stdout.bytes).trim() {
        "created" => {
            assert!(
                output
                    .cleanup_errors
                    .iter()
                    .any(|error| error.contains("reparse")),
                "{:?}",
                output.cleanup_errors
            );
            std::fs::remove_dir(&link).unwrap();
        }
        "creation-denied" => {
            assert!(
                output.cleanup_errors.is_empty(),
                "{:?}",
                output.cleanup_errors
            );
            assert_eq!(
                std::fs::symlink_metadata(&link).unwrap_err().kind(),
                std::io::ErrorKind::NotFound
            );
        }
        other => panic!("unexpected junction result: {other}"),
    }
    assert_eq!(
        std::fs::read_to_string(outside.join("sentinel.txt")).unwrap(),
        "unchanged"
    );
}
