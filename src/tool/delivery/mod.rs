//! The delivery project owns a small, offline verification language. Model text
//! is never passed to either verifier as a program or executable path.
mod plans;
mod runtime;
#[cfg(test)]
mod tests;

use std::io::Read;

use async_trait::async_trait;
use camino::Utf8PathBuf;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::config::ResolvedConfig;
use crate::error::ToolError;
use crate::llm::ModelMessage;
use crate::tool::context::ToolContext;
use crate::tool::registry::Tool;
use crate::tool::{ToolEffectPolicy, ToolName, ToolResult, ToolSpec};
use crate::workspace::{AccessKind, PathGuard, Workspace};

pub(crate) fn enabled(config: &ResolvedConfig, workspace: &Workspace) -> bool {
    config
        .session
        .delivery_verification_roots
        .iter()
        .any(|root| PathGuard::same_path_identity(root, &workspace.root))
}

// Use canonical tool metadata, never assistant text or quoted user content.
// This exposes normal editing tools on the follow-up. Their permission checks still apply.
pub(crate) fn after_review(messages: &[ModelMessage]) -> bool {
    let mut follow_up = false;
    for msg in messages.iter().rev() {
        match msg {
            ModelMessage::User { .. } | ModelMessage::UserParts { .. } => {
                if follow_up {
                    return false;
                }
                follow_up = true;
            }
            ModelMessage::Tool {
                tool_name,
                metadata,
                ..
            } if tool_name == "verify_delivery" => {
                return follow_up
                    && metadata.get("success") == Some(&Value::Bool(true))
                    && metadata.pointer("/tool_metadata/success") == Some(&Value::Bool(true));
            }
            _ => {}
        }
    }
    false
}

pub(crate) struct VerifyDelivery;

#[derive(Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Direct,
    Group,
    Free,
    Unknown,
}

#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
struct Claim {
    path: Utf8PathBuf,
    quote: String,
    kind: Kind,
    max: Option<u8>,
    per: Option<u8>,
    complete: Option<bool>,
}

impl Claim {
    // Project the existential choice of loading locations onto the common
    // quantities. Any covered site can carry its full share in one group.
    fn limit(&self) -> Result<u8, String> {
        let valid = |v: Option<u8>| v.filter(|n| (1..=8).contains(n));
        match (self.kind, valid(self.max), valid(self.per), self.complete) {
            (Kind::Direct, Some(n), None, None) if self.per.is_none() => Ok(n.min(3)),
            (Kind::Group, Some(n), Some(m), Some(true)) => Ok((n * m).min(3)),
            (Kind::Group, _, None, _) => Err(format!(
                "{} で group の per が不足または範囲外です。1単位あたりの積込拠点数上限を原文から確認してください。",
                self.path
            )),
            (Kind::Free, None, None, None) if self.max.is_none() && self.per.is_none() => Ok(3),
            _ => Err(
                "割当上限、1単位の積込拠点数、全量を覆う条件のいずれかが不明または不正です。"
                    .into(),
            ),
        }
    }

    fn check(&self, workspace: &Workspace) -> Result<(Utf8PathBuf, String), String> {
        if self.path.is_absolute() || self.quote.trim().is_empty() || self.quote.len() > 4096 {
            return Err("作業フォルダーの相対パスと短い逐語引用が必要です。".into());
        }
        let file = PathGuard::require_path(workspace, &self.path, AccessKind::Read)
            .map_err(|e| e.to_string())?;
        if !file.inside_workspace {
            return Err("資料がプロジェクトの外にあります。".into());
        }
        let mut bytes = Vec::new();
        let reader = PathGuard::open_validated_read_file(&file).map_err(|e| e.to_string())?;
        reader
            .take(1_048_577)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        if bytes.len() > 1_048_576 {
            return Err("資料が1 MiBの上限を超えました。".into());
        }
        let source =
            std::str::from_utf8(&bytes).map_err(|_| "資料はUTF-8である必要があります。")?;
        if !source
            .replace("\r\n", "\n")
            .contains(&self.quote.replace("\r\n", "\n"))
        {
            return Err(format!("{} の引用を原文と照合できません。", self.path));
        }
        Ok((file.absolute, format!("{:x}", Sha256::digest(&bytes))))
    }
}

#[derive(Deserialize)]
#[serde(tag = "check", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Plans {
        period: String,
        requirement: Claim,
        design: Claim,
        implementation: Claim,
    },
    Instructions {
        procedure: runtime::Procedure,
    },
}

fn claim_schema() -> Value {
    json!({"type":"object","additionalProperties":false,
    "required":["path","quote","kind"],"properties":{
        "path":{"type":"string","description":"読み取った資料の作業フォルダー相対パス"},
        "quote":{"type":"string","description":"割当規則の根拠を原文の連続部分から引用。記号を残す"},
            "kind":{"type":"string","enum":["direct","group","free","unknown"],
                "description":"direct=配送元数に直接上限（max必須）、group=業務単位を介す（max・per・completeの3項目必須）、free=分割数の制限なし、unknown=不明"},
        "max":{"type":"integer","minimum":1,"maximum":8,"description":"direct は顧客あたりの拠点数上限、group は単位数上限。ほかは省略"},
        "per":{"type":"integer","minimum":1,"maximum":8,"description":"groupのみ。単位あたりの積込拠点数上限"},
        "complete":{"type":"boolean","description":"groupのみ。その単位で注文全量を扱うか"}
    }})
}

fn verify(req: Request, workspace: &Workspace) -> Result<Value, String> {
    match req {
        Request::Plans {
            period,
            requirement,
            design,
            implementation,
        } => {
            if period.trim().is_empty() || period.len() > 120 {
                return Err("対象期間を指定してください。".into());
            }
            let files = [&requirement, &design, &implementation];
            let mut sources: Vec<(Utf8PathBuf, String)> = Vec::new();
            for f in files {
                let (path, sha) = f.check(workspace)?;
                if sources
                    .iter()
                    .any(|(p, _)| PathGuard::same_path_identity(p, &path))
                {
                    return Err("要件、設計、実装は別の原本で照合してください。".into());
                }
                sources.push((path, sha));
            }
            let limits = [
                requirement.limit()?,
                design.limit()?,
                implementation.limit()?,
            ];
            let mut result = plans::compare(limits);
            for (source, previous) in files.into_iter().zip(&sources) {
                if &source.check(workspace)? != previous {
                    return Err("検査中に資料が変わりました。再読してください。".into());
                }
            }
            result["period"] = json!(period);
            result["source_sha256"] = json!(sources.iter().map(|(_, sha)| sha).collect::<Vec<_>>());
            Ok(result)
        }
        Request::Instructions { procedure } => runtime::instructions(procedure),
    }
}

#[async_trait(?Send)]
impl Tool for VerifyDelivery {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: ToolName::VerifyDelivery,
            effect: ToolEffectPolicy::read(),
            description: "配送規則を検証する。plans は同一期間の requirement・design・implementation の3資料から抽出した割当をZ3で比較し、Leanで出荷元別の指示数を検査する。instructions は行別または拠点別の指示生成モデルをLHLで検査する。",
            input_schema: json!({"type":"object","additionalProperties":false,"required":["check"],"properties":{
                "check":{"type":"string","enum":["plans","instructions"],"description":"plans は period と3資料のみ。instructions は check と procedure の2項目だけを渡す。"},
                "period":{"type":"string","description":"plans の対象モードまたは期間"},
                "requirement":claim_schema(),"design":claim_schema(),"implementation":claim_schema(),
                "procedure":{"type":"string","enum":["per_row","by_site"],"description":"instructionsのみ。商品行別または拠点別発行。資料・期間を指定しない。"}
            }}),
        }
    }
    async fn execute(&self, args: Value, ctx: ToolContext<'_>) -> Result<ToolResult, ToolError> {
        if !enabled(ctx.config, ctx.workspace) || ctx.cancel.is_cancelled() {
            return Err(ToolError::Message(
                "この依頼では配送検査を実行できません。".into(),
            ));
        }
        let workspace = ctx.workspace.clone();
        let claim = args.clone();
        let result = tokio::task::spawn_blocking(move || {
            let request = serde_json::from_value(args).map_err(|e| e.to_string())?;
            verify(request, &workspace)
        })
        .await
        .map_err(|e| ToolError::Message(e.to_string()))?;
        let (verified, report) = match result {
            Ok(data) => (data["status"] != "未検証", data),
            Err(reason) => (false, json!({"status":"未検証","reason":reason})),
        };
        Ok(ToolResult {
            title: "配送規則の検証".into(),
            output_text: report.to_string(),
            metadata: json!({"success":verified,"claim":claim,"report":report}),
            recorded_changes: vec![],
            change_summaries: vec![],
            truncated_output_path: None,
            _internal_file_lease: None,
        })
    }
}
