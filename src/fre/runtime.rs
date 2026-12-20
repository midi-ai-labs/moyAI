use super::Failure;
use crate::tool::process::ManagedProcess;
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{io::AsyncWriteExt, process::Command, time::timeout};

pub(crate) struct Verifiers {
    pub(super) cancel: tokio_util::sync::CancellationToken,
    pub(super) launches: std::sync::atomic::AtomicUsize,
    pub(super) z3: PathBuf,
    pub(super) lean_root: PathBuf,
}

impl Verifiers {
    pub(crate) fn installed(cancel: tokio_util::sync::CancellationToken) -> Result<Self, Failure> {
        let app = std::env::current_exe()?;
        let dir = app
            .parent()
            .ok_or_else(|| Failure::Backend("no application directory".into()))?;
        let root = verifier_root(dir);
        Ok(Self {
            cancel,
            launches: Default::default(),
            z3: root.join("z3.exe"),
            lean_root: root.join("lean"),
        })
    }

    pub(super) async fn lean(&self, input: &str) -> Result<String, Failure> {
        run(
            self,
            &self.lean_root.join("bin/lean.exe"),
            &["-j1", "-M1024", "--stdin"],
            input,
        )
        .await
    }
    pub(super) async fn z3(&self, input: &str) -> Result<String, Failure> {
        run(
            self,
            &self.z3,
            &["-in", "-smt2", "-T:7", "-memory:512"],
            input,
        )
        .await
    }
}

async fn run(
    backend: &Verifiers,
    exe: &Path,
    args: &[&str],
    input: &str,
) -> Result<String, Failure> {
    if !exe.is_absolute() || !exe.is_file() {
        return Err(Failure::Unsupported("local verifier unavailable"));
    }
    // Never resolve tools, imports or package managers through the workspace.
    let dir = tempfile::tempdir()?;
    let mut cmd = Command::new(exe);
    cmd.current_dir(dir.path())
        .env_clear()
        .args(args)
        .stdin(Stdio::piped());
    for k in ["SystemRoot", "WINDIR"] {
        if let Some(v) = std::env::var_os(k) {
            cmd.env(k, v);
        }
    }
    if backend.cancel.is_cancelled() {
        return Err(Failure::Unknown("cancelled"));
    }
    let mut child = ManagedProcess::spawn(cmd, true, 64 * 1024).await?;
    backend
        .launches
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let io = async {
        let mut stdin = child
            .take_stdin()
            .ok_or_else(|| std::io::Error::other("missing stdin"))?;
        stdin.write_all(input.as_bytes()).await?;
        drop(stdin);
        child.wait().await
    };
    let completion = tokio::select! {
        value=timeout(Duration::from_secs(12),io)=>value.map_err(|_|Failure::Unknown("verifier deadline exceeded")).and_then(|v|v.map_err(Failure::from)),
        _=backend.cancel.cancelled()=> Err(Failure::Unknown("cancelled")),
    };
    let output = match completion {
        Ok(status) => child.finish_after_exit(status).await,
        Err(failed) => {
            if let Some(e) = child.terminate().await.cleanup_error() {
                return Err(Failure::Backend(e));
            }
            return Err(failed);
        }
    };
    if let Some(e) = output.cleanup_error() {
        return Err(Failure::Backend(e));
    }
    if !output.status.is_some_and(|status| status.success())
        || output.stdout.truncated
        || output.stderr.truncated
        || !output.stderr.bytes.is_empty()
    {
        return Err(Failure::Backend(
            "failed process, diagnostics or incomplete output".into(),
        ));
    }
    String::from_utf8(output.stdout.bytes).map_err(|_| Failure::Backend("invalid UTF-8".into()))
}

// Installed app/bin DLLs also form the sandbox service payload. Keep the
// verifier distribution out of that directory. Development builds are flat.
fn verifier_root(dir: &Path) -> PathBuf {
    if dir.ends_with("app/bin") {
        dir.parent().expect("app/bin has a parent").join("fre")
    } else {
        dir.join("fre")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installed_verifiers_are_isolated_from_sandbox_service_files() {
        assert_eq!(
            verifier_root(Path::new("Desktop/app/bin")),
            Path::new("Desktop/app/fre")
        );
        assert_eq!(
            verifier_root(Path::new("target/debug/deps")),
            Path::new("target/debug/deps/fre")
        );
    }
}
