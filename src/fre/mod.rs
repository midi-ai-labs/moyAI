//! Domain-independent checks over explicitly supplied models. A verified model
//! does not establish that it covers the source documents or implementation.
mod balance;
mod constraints;
mod runtime;

#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};

pub use constraints::{Comparison, Implication, Witness};
use runtime::Verifiers;

/// Keep malformed input, unsupported properties, inconclusive searches and
/// execution failures separate from a genuine counterexample.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Failure {
    #[error("invalid model: {0}")]
    Invalid(String),
    #[error("unverified: {0}")]
    Unsupported(&'static str),
    #[error("inconclusive: {0}")]
    Unknown(&'static str),
    #[error("verifier error: {0}")]
    Backend(String),
}

impl From<std::io::Error> for Failure {
    fn from(error: std::io::Error) -> Self {
        Self::Backend(error.to_string())
    }
}

#[derive(Deserialize)]
#[serde(tag = "check", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Compare {
        variables: Vec<String>,
        #[serde(default)]
        assumptions: Vec<constraints::Expr>,
        left: constraints::Expr,
        right: constraints::Expr,
    },
    Balance {
        left_delta: i64,
        right_delta: i64,
    },
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "check", rename_all = "snake_case")]
pub enum Evidence {
    Compare(Comparison),
    Balance {
        left_delta: i64,
        right_delta: i64,
        preserves_sum: bool,
    },
}

/// No paths, raw SMT commands or proof scripts are accepted from the caller.
pub async fn verify(input: &str) -> Result<Evidence, Failure> {
    Verifiers::installed()?.check(input).await
}

pub(crate) async fn observed(
    input: &str,
    cancel: tokio_util::sync::CancellationToken,
) -> (Result<Evidence, Failure>, usize) {
    let mut v = match Verifiers::installed() {
        Ok(v) => v,
        Err(e) => return (Err(e), 0),
    };
    v.cancel = cancel;
    let result = v.check(input).await;
    (result, v.launches.into_inner())
}

pub(crate) async fn verifier_id(balance: bool) -> Option<String> {
    tokio::task::spawn_blocking(move || {
        use crate::harness::artifact::{hash_bytes, hash_file};
        let v = Verifiers::installed().ok()?;
        let hash = |p| {
            hash_file(&camino::Utf8PathBuf::from_path_buf(p).ok()?)
                .ok()
                .map(|x| x.0)
        };
        if balance {
            Some(hash_bytes(
                format!(
                    "{}{}{}",
                    hash(v.lean)?,
                    hash(v.lhl.join("LHL/Opsem.olean"))?,
                    include_str!("../../assets/fre/Balance.lean")
                )
                .as_bytes(),
            ))
        } else {
            hash(v.z3)
        }
    })
    .await
    .ok()
    .flatten()
}

impl Verifiers {
    async fn check(&self, input: &str) -> Result<Evidence, Failure> {
        if input.len() > 32 * 1024 {
            return Err(Failure::Unsupported("JSON exceeds 32 KiB"));
        }
        // Names and operators cannot contain brackets in this grammar. Bound
        // nesting before recursive deserialization, including malformed input.
        let mut depth = 0usize;
        for byte in input.bytes() {
            match byte {
                b'{' | b'[' => depth += 1,
                b'}' | b']' => depth = depth.saturating_sub(1),
                _ => {}
            }
            if depth > 32 {
                return Err(Failure::Unsupported("model exceeds the nesting limit"));
            }
        }
        let request: Request =
            serde_json::from_str(input).map_err(|e| Failure::Invalid(e.to_string()))?;
        match request {
            Request::Compare {
                variables,
                assumptions,
                left,
                right,
            } => constraints::compare(self, variables, assumptions, left, right)
                .await
                .map(Evidence::Compare),
            Request::Balance {
                left_delta,
                right_delta,
            } => balance::check(self, left_delta, right_delta).await,
        }
    }
}
