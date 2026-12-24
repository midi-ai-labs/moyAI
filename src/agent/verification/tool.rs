use super::*;
use crate::error::ToolError;
use crate::tool::{ToolEffectPolicy, ToolSpec, context::ToolContext, registry::Tool};
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Question {
    pub checks: Vec<Value>,
    #[serde(default)]
    pub targets: Vec<clarification::Target>,
    #[serde(default)]
    pub unresolved: Vec<clarification::Part>,
    pub within: Option<Excerpt>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Excerpt {
    pub source: String,
    pub markdown_heading: Option<String>,
}

#[derive(Deserialize, Serialize, Clone)]
#[serde(deny_unknown_fields)]
pub(super) struct Decision {
    pub decision: String,
    pub impact: String,
    pub evidence: Option<usize>,
}

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
pub(super) enum Operation {
    Check(Question),
    Consult(Decision),
}

pub(super) fn missing_fields(index: usize, check: &Value) -> Option<String> {
    let missing_text = |v: &Value| v.as_str().is_none_or(|s| s.trim().is_empty());
    let mut fields = Vec::new();
    if missing_text(&check["method"]) {
        fields.push("method");
    }
    if missing_text(&check["left"]["expr"])
        && !(check["method"] == "procedure" && check["left"]["expr"].is_null())
    {
        fields.push("left.expr");
    }
    if missing_text(&check["right"]["expr"]) {
        fields.push("right.expr");
    }
    if check["method"] == "procedure" {
        if !check["procedure"]["inputs"].is_array() {
            fields.push("procedure.inputs");
        }
        if missing_text(&check["procedure"]["body"]) {
            fields.push("procedure.body");
        }
    }
    (!fields.is_empty()).then(|| {
        format!(
            "checks[{index}] は未確認です。補う欄は {} です。式は一つの文字列で書きます。",
            fields.join("、")
        )
    })
}

pub(in crate::agent) struct FormalCheck {
    pub(super) reply: bool,
}

#[async_trait::async_trait(?Send)]
impl Tool for FormalCheck {
    fn spec(&self) -> ToolSpec {
        let mut schema: Value = serde_json::from_str(include_str!(
            "../../../assets/prompts/verification-input.json"
        ))
        .expect("embedded check schema");
        schema["properties"]["checks"]["description"] = json!(super::NOTATION);
        if self.reply {
            schema["properties"]["reply"] = json!({"type":"object","additionalProperties":false,
            "description":concat!("今回の入力を実際の質問と比べ、最初の呼び出しで記入します。直後の発言でも別件かもしれません。\n",include_str!("../../../assets/prompts/verification-reply.md")),
            "required":["kind"],"properties":{
                "kind":{"type":"string","enum":["continue","new","withdraw","unclear"]},
                "ref":{"type":"string"},"quote":{"type":"string"},"change":{"type":"string"},
                "affected":{"type":"array","items":{"type":"integer"}}
            }});
        }
        ToolSpec {
            name: ToolName::FormalCheck,
            effect: ToolEffectPolicy::read(),
            description: include_str!("../../../assets/prompts/verification-tool.md"),
            input_schema: schema,
        }
    }
    async fn execute(&self, raw: Value, mut ctx: ToolContext<'_>) -> Result<ToolResult, ToolError> {
        if ctx.cancel.is_cancelled() {
            return Err(ToolError::RunInterrupted);
        }
        ctx.confirm_if_needed(
            AccessKind::Read,
            "依頼や読取済みの資料の条件を確認".into(),
            Vec::new(),
            false,
            Vec::new(),
        )
        .await?
        .admit()?;
        // Only the admitted main loop can evaluate the request. It consumes
        // the arguments before projecting a result into canonical history.
        Ok(ToolResult {
            title: "条件の確認".into(),
            output_text: String::new(),
            metadata: raw,
            truncated_output_path: None,
            recorded_changes: vec![],
            change_summaries: vec![],
            _internal_file_lease: None,
        })
    }
}
