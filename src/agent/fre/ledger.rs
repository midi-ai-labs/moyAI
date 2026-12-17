use super::source::Source;
use crate::fre::{Evidence, Failure, Implication};
use crate::harness::artifact::hash_bytes;
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Plan {
    pub kind: Task,
    pub checks: Vec<Value>,
}

#[derive(Debug, Default, Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Task {
    #[default]
    Review,
    Change,
    Preserve,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Reference {
    pub id: usize,
    pub quote: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Check {
    pub title: String,
    pub refs: Vec<Reference>,
    pub relation: Relation,
    pub model: Option<Value>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Relation {
    Consistent,
    LeftImpliesRight,
    RightImpliesLeft,
    Equivalent,
    Balance,
    Read,
    Test,
    Preserve,
    Decision,
    Review,
}

impl Relation {
    fn label(self) -> &'static str {
        match self {
            Self::Consistent => "両立",
            Self::LeftImpliesRight => "左→右",
            Self::RightImpliesLeft => "右→左",
            Self::Equivalent => "同値",
            Self::Balance => "合計保存",
            Self::Read => "資料の取得",
            Self::Test => "実行確認",
            Self::Preserve => "表記の維持",
            Self::Decision => "判断待ち",
            Self::Review => "原文照合",
        }
    }
}

pub(super) fn brief(s: &str, limit: usize) -> String {
    s.chars()
        .filter(|c| {
            !c.is_control() && !matches!(*c, '\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
        })
        .take(limit)
        .collect()
}

// Compact notation for an already validated model. Never send display strings
// back to the verifier or treat them as executable input.
fn notation(v: &Value) -> String {
    let Some(args) = v.get("args").and_then(Value::as_array) else {
        return v
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| v.to_string());
    };
    let op = v["op"].as_str().unwrap_or_default();
    let symbol = match op {
        "eq" => "=",
        "lt" => "<",
        "le" => "≤",
        "gt" => ">",
        "ge" => "≥",
        "implies" => "⇒",
        "sub" => "−",
        _ => {
            return format!(
                "{op}({})",
                args.iter().map(notation).collect::<Vec<_>>().join(", ")
            );
        }
    };
    format!(
        "({})",
        args.iter()
            .map(notation)
            .collect::<Vec<_>>()
            .join(&format!(" {symbol} "))
    )
}

/// A number in a quote must not be a substring of a different number.
pub(super) fn contains_literal(text: &str, q: &str) -> bool {
    !q.is_empty()
        && text.match_indices(q).any(|(start, _)| {
            !(q.starts_with(char::is_numeric) && text[..start].ends_with(char::is_numeric)
                || q.ends_with(char::is_numeric)
                    && text[start + q.len()..].starts_with(char::is_numeric))
        })
}

pub(super) fn parse(text: &str) -> Result<Plan, &'static str> {
    let text = text.trim();
    let text = text
        .strip_prefix("```json")
        .or_else(|| text.strip_prefix("```"))
        .and_then(|s| s.strip_suffix("```"))
        .unwrap_or(text)
        .trim();
    if text.len() > 32768 {
        return Err("抽出結果が上限を超えました");
    }
    let plan: Plan = serde_json::from_str(text).map_err(|_| "抽出結果の形式が不正です")?;
    if plan.checks.is_empty() || plan.checks.len() > 8 {
        return Err("検証項目が空か、8件を超えました");
    }
    Ok(plan)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Status {
    Holds,
    HoldsWithDifference,
    Refuted,
    Pending,
    Decision,
    Unknown,
    Error,
    Stale,
}

#[derive(Debug)]
pub(super) struct Entry {
    pub check: Check,
    pub links: Vec<(usize, usize, String)>,
    pub status: Status,
    pub detail: String,
    pub launches: usize,
    pub verifier: Option<String>,
}

impl Entry {
    pub fn bind(check: Check, sources: &[Source]) -> Result<Self, &'static str> {
        if check.title.trim().is_empty()
            || check.title.len() > 300
            || check.refs.is_empty()
            || check.refs.len() > 12
        {
            return Err("項目名または引用数が不正です");
        }
        let mut links = Vec::new();
        for r in &check.refs {
            let source = sources
                .get(r.id)
                .filter(|s| s.current)
                .ok_or("出典を確認できません")?;
            let q = r.quote.trim();
            if q.is_empty() || q.len() > 768 {
                return Err("引用が空か長すぎます");
            }
            let line = source
                .text
                .lines()
                .position(|line| contains_literal(line, q))
                .ok_or("引用が原文と一致しません")?;
            links.push((r.id, line + 1, source.hash.clone()));
        }
        let detail = brief(
            check
                .reason
                .as_deref()
                .unwrap_or("対応する検査条件がありません"),
            100,
        );
        let status = if check.relation == Relation::Decision {
            Status::Decision
        } else {
            Status::Pending
        };
        Ok(Self {
            check,
            links,
            status,
            detail,
            launches: 0,
            verifier: None,
        })
    }

    pub fn matches(&self, sources: &[Source]) -> bool {
        self.links.iter().all(|(id, _, hash)| {
            sources
                .get(*id)
                .is_some_and(|s| s.current && s.hash == *hash)
        })
    }

    pub fn confirm_read(&mut self, sources: &[Source], root: &camino::Utf8Path) {
        let mut read = vec![];
        for r in &self.check.refs {
            let name = r.quote.trim().replace('\\', "/");
            let Some((id, s)) = sources.iter().enumerate().find(|(_, s)| {
                s.current
                    && s.path
                        .as_ref()
                        .and_then(|p| p.strip_prefix(root).ok())
                        .is_some_and(|p| p.as_str().replace('\\', "/") == name)
            }) else {
                self.status = Status::Pending;
                self.detail = "指定された資料の全体を確認できません".into();
                return;
            };
            read.push(format!("出典{id} {}", &s.hash[..12]));
        }
        self.status = Status::Holds;
        self.detail = format!("{} を全行取得。内容の判定は別項目です", read.join("、"));
    }

    /// Only check execution of a verbatim, pre-registered command. This never
    /// grants permission to execute a command or asserts test-suite adequacy.
    pub fn observe_test(
        &mut self,
        command: &str,
        metadata: &Value,
        id: crate::session::ToolCallId,
    ) {
        if self.status == Status::Stale
            || self.check.relation != Relation::Test
            || self.check.refs.len() != 1
            || self.check.refs[0].quote.trim() != command.trim()
        {
            return;
        }
        let Some(code) = metadata["exit_code"].as_i64().filter(|_| {
            metadata["timeout"] == false
                && metadata["cancelled"] == false
                && metadata["cleanup_failed"] == false
        }) else {
            self.status = Status::Unknown;
            self.detail = "コマンドの終了を確認できません".into();
            return;
        };
        self.status = if code == 0 && metadata["success"] == true {
            Status::Holds
        } else if code != 0 {
            Status::Refuted
        } else {
            Status::Unknown
        };
        self.detail =
            format!("指定コマンドの終了コード {code}（操作 {id}）。テスト内容の妥当性は未確認です");
    }

    pub fn stamp(&self) -> String {
        let model = self
            .check
            .model
            .as_ref()
            .map(|value| format!("、式 {}", &hash_bytes(value.to_string().as_bytes())[..10]))
            .unwrap_or_default();
        let refs = self
            .links
            .iter()
            .map(|(id, n, _)| format!("{id}の{n}行目"))
            .collect::<Vec<_>>()
            .join("・");
        format!(
            "{}（{}、出典{}{}）",
            if self.check.relation == Relation::Read {
                "資料を読む".to_owned()
            } else {
                brief(&self.check.title, 56)
            },
            self.check.relation.label(),
            refs,
            model
        )
    }

    pub fn same(&self, other: &Self) -> bool {
        self.links == other.links
            && self.check.relation == other.check.relation
            && self.check.model == other.check.model
            && self.check.refs.iter().map(|r| r.quote.trim()).eq(other
                .check
                .refs
                .iter()
                .map(|r| r.quote.trim()))
    }

    pub async fn run(&mut self, cancel: tokio_util::sync::CancellationToken) {
        use Relation::*;
        use Status::*;
        let Some(model) = self.check.model.as_ref() else {
            return;
        };
        let relation = self.check.relation;
        let expected = match relation {
            Balance => "balance",
            Consistent | LeftImpliesRight | RightImpliesLeft | Equivalent => "compare",
            _ => return,
        };
        if model.get("check").and_then(Value::as_str) != Some(expected) {
            self.detail = "検証関係とモデルの種類が一致しません".into();
            return;
        }
        self.verifier = crate::fre::verifier_id(relation == Balance).await;
        let (result, count) = crate::fre::observed(&model.to_string(), cancel).await;
        self.launches += count;
        (self.status, self.detail) = match result {
            Err(Failure::Invalid(_)) => (Pending, "検証式の型・変数・引数が不正です".into()),
            Err(Failure::Unsupported(reason)) => {
                (Pending, format!("未対応または検証資材なし（{reason}）"))
            }
            Err(Failure::Unknown(_)) => (Unknown, "時間または判定範囲の上限に達しました".into()),
            Err(Failure::Backend(_)) => (Error, "検証器の実行結果を確認できません".into()),
            Ok(Evidence::Balance {
                left_delta: p,
                right_delta: q,
                preserves_sum,
            }) => (
                if preserves_sum { Holds } else { Refuted },
                format!(
                    "Lean＋LHL　増減 {p:+}, {q:+}、合計の差 {:+}（整数の更新モデル）",
                    i128::from(p) + i128::from(q)
                ),
            ),
            Ok(Evidence::Compare(c)) => {
                let verdict = |x: &Implication| match x {
                    Implication::Holds => "成立",
                    Implication::Refuted => "不成立",
                    Implication::EmptyPremise => "前提を満たす例なし",
                };
                let directions = format!(
                    "左→右 {}、右→左 {}、同値 {}",
                    verdict(&c.left_implies_right),
                    verdict(&c.right_implies_left),
                    verdict(&c.equivalent)
                );
                let different = c.equivalent == Implication::Refuted;
                let decision = match relation {
                    Equivalent => c.equivalent,
                    LeftImpliesRight => c.left_implies_right,
                    RightImpliesLeft => c.right_implies_left,
                    Consistent if c.consistent => Implication::Holds,
                    Consistent => Implication::Refuted,
                    _ => unreachable!(),
                };
                let assumptions = model["assumptions"]
                    .as_array()
                    .map(|a| a.iter().map(notation).collect::<Vec<_>>().join(", "))
                    .unwrap_or_default();
                let premise = if assumptions.is_empty() {
                    String::new()
                } else {
                    format!("前提 {}、", brief(&assumptions, 140))
                };
                let mut info = vec![
                    format!(
                        "整数　{premise}左 {}、右 {}",
                        brief(&notation(&model["left"]), 160),
                        brief(&notation(&model["right"]), 160)
                    ),
                    if c.consistent {
                        "Z3　両立"
                    } else {
                        "Z3　両立しない"
                    }
                    .to_owned(),
                    directions,
                ];
                for (label, w) in [
                    ("左のみ", c.left_only),
                    ("右のみ", c.right_only),
                    ("両方", c.both),
                ] {
                    if let Some(values) = w {
                        info.push(format!(
                            "{label} {}",
                            brief(&serde_json::to_string(&values).unwrap_or_default(), 160)
                        ));
                    }
                }
                let status = match decision {
                    Implication::Refuted => Refuted,
                    Implication::Holds if different => HoldsWithDifference,
                    Implication::Holds => Holds,
                    Implication::EmptyPremise => {
                        info.push("前提を満たす例がありません".into());
                        Unknown
                    }
                };
                (status, info.join(" / "))
            }
        };
    }

    pub fn line(&self, index: usize) -> String {
        let state = match self.status {
            Status::Holds => "成立",
            Status::HoldsWithDifference => "指定した関係は成立・同値ではありません",
            Status::Refuted => "不成立",
            Status::Pending => "未検証",
            Status::Decision => "判断待ち",
            Status::Unknown => "判定不能",
            Status::Error => "実行エラー",
            Status::Stale => "失効",
        };
        let quotes = self
            .check
            .refs
            .iter()
            .take(3)
            .map(|r| format!("「{}」", brief(r.quote.trim(), 42)))
            .collect::<Vec<_>>()
            .join(" ");
        let version = self
            .verifier
            .as_ref()
            .map(|h| format!("　検証器 {}", &h[..12]))
            .unwrap_or_default();
        format!(
            "V{} {}　{}　{}{}　{}",
            index + 1,
            state,
            self.stamp(),
            self.detail,
            version,
            quotes
        )
    }
}

/// A matched quote only covers its own text, not every rule in the paragraph.
pub(super) fn gaps(sources: &[Source], entries: &[Entry]) -> Vec<String> {
    let mut spans: BTreeMap<(usize, usize), Vec<&str>> = BTreeMap::new();
    for item in entries
        .iter()
        .filter(|e| e.status != Status::Stale && e.matches(sources))
    {
        for ((id, line, _), r) in item.links.iter().zip(&item.check.refs) {
            spans.entry((*id, *line)).or_default().push(r.quote.trim());
        }
    }
    let mut missing = Vec::new();
    for (id, s) in sources.iter().enumerate().filter(|(_, s)| s.current) {
        let mut lines = BTreeSet::new();
        for (i, line) in s.text.lines().enumerate() {
            if !line.chars().any(char::is_alphanumeric) {
                continue;
            }
            let Some(covered) = spans.get(&(id, i + 1)) else {
                if s.path.is_some() || line.chars().any(char::is_numeric) {
                    lines.insert(i + 1);
                }
                continue;
            };
            let mut rest = line.to_owned();
            for q in covered {
                rest = rest.replacen(q, "", 1);
            }
            if rest.chars().any(|c| c.is_numeric())
                || s.path.is_some()
                    && rest
                        .split('。')
                        .any(|s| s.chars().filter(|c| c.is_alphanumeric()).count() >= 8)
            {
                lines.insert(i + 1);
            }
        }
        if !lines.is_empty() {
            let kind = if s.path.is_some() {
                "条件の漏れ候補"
            } else {
                "依頼文で引用されていない数字"
            };
            missing.push(format!(
                "{kind}　出典{id}の{}行（行番号 {}）",
                lines.len(),
                lines
                    .iter()
                    .take(8)
                    .map(usize::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }
    missing
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn amounts_do_not_match_inside_larger_values() {
        assert!(!contains_literal("額は1500円", "500円"));
        assert!(!contains_literal("上限50", "上限5"));
        assert!(contains_literal("額は1500円から500円へ", "500円"));
    }

    #[test]
    fn commands_are_never_treated_as_executed_without_an_exact_receipt() {
        let sources = [Source::instruction("run the specified tests".into())];
        let mut e = Entry::bind(
            serde_json::from_value(json!({
                "title":"execution", "relation":"test",
                "refs":[{"id":0,"quote":"specified tests"}]
            }))
            .unwrap(),
            &sources,
        )
        .unwrap();
        let id = crate::session::ToolCallId::new();
        let mut status = json!({"success":true,"exit_code":0,"timeout":false,"cancelled":false,"cleanup_failed":false});
        e.observe_test("unrelated", &status, id);
        assert_eq!(e.status, Status::Pending);
        e.observe_test("specified tests", &status, id);
        assert_eq!(e.status, Status::Holds);
        status["success"] = json!(false);
        status["exit_code"] = json!(1);
        e.observe_test("specified tests", &status, id);
        assert_eq!(e.status, Status::Refuted);
        status["timeout"] = json!(true);
        e.observe_test("specified tests", &status, id);
        assert_eq!(e.status, Status::Unknown);
    }
}
