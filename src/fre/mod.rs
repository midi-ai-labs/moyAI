//! Domain-independent checks over explicitly supplied models. A verified model
//! does not establish that it covers the source documents or implementation.
mod constraints;
mod infix;
pub(crate) mod procedure;
mod runtime;
pub(crate) mod smt;

use serde::Serialize;

pub(crate) use constraints::{Comparison, Witness};
pub(crate) use runtime::Verifiers;
use smt::{Expr, Types};

/// Keep malformed input, unsupported properties, inconclusive searches and
/// execution failures separate from a genuine counterexample.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Failure {
    #[error("invalid model: {0}")]
    Invalid(String),
    #[error("unverified: {0}")]
    Unsupported(&'static str),
    #[error("solver evaluated the query but returned unknown")]
    Undecided,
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

#[derive(Debug, Serialize, PartialEq, Eq)]
pub(crate) enum Decision {
    ImpossiblePremise,
    ImpossibleClaim,
    TrivialClaim,
    ImpossibleModel,
    Refuted(Witness),
    Restricted(Witness),
    Holds,
}

impl constraints::Comparison {
    pub(crate) fn decide(self) -> Decision {
        // a is the requirement and b is the artifact. Retain the reverse
        // direction: a stricter artifact can exclude a required scenario.
        use Decision::*;
        match (self.both, self.left_only, self.right_only, self.neither) {
            (None, None, None, None) => ImpossiblePremise,
            (None, None, _, _) => ImpossibleClaim,
            (_, _, None, None) => TrivialClaim,
            (None, _, None, _) => ImpossibleModel,
            (_, _, Some(w), _) => Refuted(w),
            (_, Some(w), None, _) => Restricted(w),
            _ => Holds,
        }
    }
}

impl Verifiers {
    pub(crate) fn identity_for(&self, procedure: bool) -> Result<String, Failure> {
        if procedure {
            let build = std::fs::read_to_string(self.lean_root.join("version.txt"))?;
            let bin = Self::fingerprint(&self.lean_root.join("bin/lean.exe"))?;
            return Ok(format!("lean:{build}:{bin}"));
        }
        Self::fingerprint(&self.z3)
    }
    fn fingerprint(path: &std::path::Path) -> Result<String, Failure> {
        use sha2::{Digest, Sha256};
        use std::io::Read;
        let file = std::fs::File::open(path)?;
        let mut reader = file.take(128 * 1024 * 1024 + 1);
        let mut h = Sha256::new();
        if std::io::copy(&mut reader, &mut h)? > 128 * 1024 * 1024 {
            return Err(Failure::Unsupported("verifier size"));
        }
        Ok(format!("{:x}", h.finalize()))
    }

    pub(crate) fn launches(&self) -> usize {
        self.launches.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub(crate) async fn compare(
        &self,
        types: &Types,
        assumptions: Vec<Expr>,
        claim: Expr,
        artifact: Expr,
    ) -> Result<Comparison, Failure> {
        constraints::compare(self, types, assumptions, claim, artifact).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn pred(op: &str, x: i64) -> Expr {
        smt::term(&format!("({op} n {x})"), &mut Types::new(), "test").unwrap()
    }
    #[test]
    fn single_expression_excludes_commands_and_incomplete_terms() {
        for s in [
            "(exit)",
            "((check-sat))",
            "(get-model)",
            "(check-sat) and p",
            "(set-option :timeout 1)",
            "(assert true)",
            "a b",
            "(not a",
            "(> n 1);",
            ")",
            "(not |x|)",
            "(@left n)",
            "(and (get-model) a)",
        ] {
            assert!(smt::term(s, &mut Types::new(), "test").is_err(), "{s}");
        }
    }

    #[tokio::test]
    #[ignore = "requires staged local fre/z3.exe"]
    async fn actual_z3_distinguishes_non_vacuity_and_both_directions() {
        use Decision::*;
        let v = Verifiers::installed(Default::default()).unwrap();
        let types = Types::from([("n".into(), smt::Kind::Int)]);
        let test =
            async |a, b, assumptions| v.compare(&types, assumptions, a, b).await.unwrap().decide();
        assert_eq!(test(pred("<=", 5), pred("<", 6), vec![]).await, Holds);
        assert_eq!(
            test(pred("<=", 5), pred("<=", 6), vec![]).await,
            Refuted(Witness::from([(
                "n".into(),
                constraints::Value::Integer(6)
            )]))
        );
        assert_eq!(
            test(pred("<=", 5), pred("<", 5), vec![]).await,
            Restricted(Witness::from([(
                "n".into(),
                constraints::Value::Integer(5)
            )]))
        );
        assert_eq!(
            test(
                pred("<=", 5),
                pred("<", 5),
                vec![pred(">", 5), pred("<", 5)]
            )
            .await,
            ImpossiblePremise
        );
        assert_eq!(
            test(pred("<=", 5), pred("<", 5), vec![pred("<=", 5)]).await,
            TrivialClaim
        );
        assert_eq!(
            test(pred("<=", 5), pred("<", 5), vec![pred(">", 5)]).await,
            ImpossibleClaim
        );
        assert_eq!(
            test(pred("<=", 5), pred("<", 5), vec![pred(">=", 5)]).await,
            ImpossibleModel
        );
        v.cancel.cancel();
        assert!(matches!(
            v.compare(&types, vec![], pred("<=", 5), pred("<=", 5))
                .await,
            Err(Failure::Unknown(_))
        ));
    }
}
