use std::path::{Path, PathBuf};

pub const VERSION: &str = "4.36.0";
pub const REVISION: &str = "611c117bfaf7b7ae1cfcf246ce6fba31e8f509e9";

/// Only the runtime shipped beside the running application may check a model.
/// The package inventory verifies its files during installation.
pub fn bundled_runtime() -> Option<PathBuf> {
    let app = std::env::current_exe().ok()?;
    let runtime = app.parent()?.join("lean").join("bin").join(binary("lean"));
    runtime.is_file().then_some(runtime)
}

pub(crate) fn named_checker() -> Option<PathBuf> {
    let app = std::env::current_exe().ok()?;
    let checker = app.parent()?.join(binary("moyai-lean-check"));
    (checker.is_file() && bundled_runtime().is_some()).then_some(checker)
}

fn binary(name: &str) -> std::ffi::OsString {
    Path::new(name)
        .with_extension(std::env::consts::EXE_EXTENSION)
        .into_os_string()
}
