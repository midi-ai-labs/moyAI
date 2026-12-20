//! An editorial destination alone is not a verification requirement.
//! Keep each explicit request bound to its original words and sources.
use super::*;
use serde::{Deserialize, Serialize};

pub(super) const REQUEST: &str = "依頼";
pub(super) const DRAFT: &str = "回答案";
pub(super) type Sources = BTreeMap<String, Material>;

// Use the same key for selection, citation, and invalidation. Match only an
// already visible document, never open a path supplied in a model response.
pub(super) fn match_document(name: &mut String, sources: &Sources) {
    if sources.contains_key(name) {
        return;
    }
    let path = name.replace('\\', "/");
    if matches!(path.as_str(), REQUEST | DRAFT)
        || path.starts_with("変更前/")
        || ["質問", "返答", "添付"].iter().any(|prefix| {
            path.strip_prefix(prefix)
                .is_some_and(|index| index.parse::<usize>().is_ok())
        })
    {
        return;
    }
    let relative = path.strip_prefix("./").unwrap_or(&path);
    let key = format!("./{relative}");
    if sources.contains_key(&key) {
        *name = key;
    }
}

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Target {
    pub quote: String,
    pub sources: Vec<String>,
    pub relation: bool,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(super) struct Scope {
    #[serde(default, skip_serializing)]
    pub reply: Option<dialogue::Reply>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remaining: Vec<Part>,
    pub material: bool,
    #[serde(default)]
    pub question: String,
    pub targets: Vec<Target>,
    pub selected: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub transcripts: BTreeMap<String, String>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(super) struct Batch {
    // Decode each task separately. One malformed proposal must not drop its siblings.
    pub checks: Vec<Value>,
    #[serde(default)]
    pub unresolved: Vec<Part>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Part {
    pub target: Option<usize>,
    pub question: String,
    pub reason: String,
}
#[derive(PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Reference {
    pub source: String,
    pub hash: String,
    pub line: usize,
    pub partial: bool,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Evaluation {
    pub check: Check,
    pub verifier: String,
    pub specified: Option<Target>,
    pub references: Vec<Reference>,
    pub inputs: domain::Inputs,
    pub result: Outcome,
}

impl Check {
    pub(super) fn validate_limits(&self) -> Result<(), String> {
        if self.question.trim().is_empty()
            || self.question.len() > 1024
            || self.interpretation.len() > 2048
            || self.assumptions.len() > 8
            || self.assumptions.iter().any(|a| a.reason.len() > 1024)
            || self.citations().count() > 16
            || self.citations().any(|a| a.quote.len() > 2048)
        {
            return Err("問い、解釈または両側の根拠が不足しているか、上限を超えました".into());
        }
        Ok(())
    }

    fn has_basis(&self) -> bool {
        let source = |c: &domain::Citation| !c.source.starts_with("質問") && c.source != DRAFT;
        self.left.sources.iter().any(source)
            || (!matches!(
                self.method,
                domain::Method::Implies | domain::Method::Procedure
            ) && self.right.sources.iter().any(source))
    }

    fn describe_conditions(&self, source: &str) -> String {
        let assumptions = self
            .assumptions
            .iter()
            .map(|a| format!("{} ({})", a.reason, a.expr))
            .collect::<Vec<_>>();
        let extra = if assumptions.is_empty() {
            String::new()
        } else {
            format!("　追加の仮定　{}", assumptions.join("、"))
        };
        let operation = self
            .procedure
            .as_ref()
            .map_or_else(String::new, |p| format!("\n手順\n{}", p.body));
        format!(
            "問い　{}\n検査前の仮説と記号　{}{extra}\n出典　{}\n調べた条件　{} ／ {}{operation}",
            self.question, self.interpretation, source, self.left.expr, self.right.expr
        )
    }

    pub(super) fn hypothesis(
        &self,
        reason: &str,
        result: &Outcome,
        inputs: &domain::Inputs,
    ) -> String {
        format!(
            "資料との対応は未確認です。依頼の検査実績には含めません。\n{}\n式の上での帰結　{}",
            self.describe_conditions(reason),
            result.hypothesis(self.method, inputs)
        )
    }
}

pub(super) fn narrow(part: &mut tool::Excerpt, sources: &mut Sources) -> Result<String, String> {
    match_document(&mut part.source, sources);
    let key = &part.source;
    let m = sources
        .get_mut(key)
        .filter(|_| key == REQUEST || key.starts_with("./"))
        .ok_or_else(|| {
            format!(
                "指定の出典 {:?} を依頼・読取済みの資料と照合できません",
                bounded(key, 160)
            )
        })?;
    if let Some(heading) = part.markdown_heading.as_deref() {
        let section = material::section(&m.text, Some(heading)).ok_or_else(|| {
            format!(
                "指定の出典で見出し {:?} を一つに特定できません",
                bounded(heading, 160)
            )
        })?;
        m.first += m.text[..m.text.find(section).expect("verified section")]
            .matches('\n')
            .count();
        m.text = section.to_string();
        m.partial = true;
    }
    Ok(key.clone())
}

impl Evaluation {
    pub fn grounded(&self) -> bool {
        if matches!(&self.result,Outcome::Procedure(f) if !f.proved && !f.refuted()) {
            return false;
        }
        self.check.has_basis()
            && self.references.len() == self.check.citations().count()
            && self
                .references
                .iter()
                .zip(self.check.citations())
                .all(|(r, c)| r.source == c.source)
    }

    pub fn report(&self) -> String {
        // Keep the same order as Check::citations. A common source on both
        // sides is different from a comparison between two documents.
        let locations = |refs: &[Reference]| {
            if refs.is_empty() {
                return "引用なし".to_owned();
            }
            refs.iter()
                .map(|r| format!("{} {}行目", r.source, r.line))
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>()
                .join("、")
        };
        let source = match self
            .references
            .split_at_checked(self.check.left.sources.len())
        {
            Some((left, right)) if right.len() == self.check.right.sources.len() => {
                let (a, b) = match self.check.method {
                    domain::Method::Implies => ("前提", "結論"),
                    domain::Method::Procedure => ("開始条件・手順", "終了条件"),
                    _ => ("条件1", "条件2"),
                };
                format!("{a}　{} ／ {b}　{}", locations(left), locations(right))
            }
            _ => "引用と式の対応は未確認です".to_owned(),
        };
        let bound = if self.grounded() {
            ""
        } else {
            "　仮説の検討または一部試行のみ。依頼の検査実績には含めません。"
        };
        format!(
            "{}\n判定　{}。{bound}",
            self.check.describe_conditions(&source),
            self.result.describe(self.check.method, &self.inputs)
        )
    }
}

impl Scope {
    pub fn missing<'a>(&'a self, evaluated: &[Evaluation]) -> Vec<(usize, &'a Target)> {
        self.targets
            .iter()
            .enumerate()
            .filter(|(i, t)| {
                self.remaining.iter().any(|p| p.target == Some(*i))
                    || !evaluated
                        .iter()
                        .any(|e| e.grounded() && e.specified.as_ref() == Some(*t))
            })
            .collect()
    }

    pub fn resolve(
        &self,
        sources: &Sources,
        c: &Check,
    ) -> Result<(Option<Target>, Vec<Reference>), String> {
        let t = c
            .target
            .map(|i| self.targets.get(i).ok_or("指定と対応しない問いです"))
            .transpose()?;
        let mut refs = vec![];
        for cite in c.citations() {
            let Some(m) = sources.get(&cite.source) else {
                return Err(format!(
                    "{:?} は選んだ資料に含まれません。提出された引用 {:?}",
                    bounded(&cite.source, 160),
                    bounded(&cite.quote, 160)
                ));
            };
            let Some(line) = m.locate(&cite.quote) else {
                return Err(format!(
                    "{:?} の引用 {:?} を一か所に特定できません",
                    bounded(&cite.source, 160),
                    bounded(&cite.quote, 160)
                ));
            };
            refs.push(Reference {
                source: cite.source.clone(),
                hash: m.hash.clone(),
                line,
                partial: m.partial,
            });
        }
        if let Some(t) = t {
            if t.sources.is_empty()
                || !t
                    .sources
                    .iter()
                    .all(|s| refs.iter().any(|a| &a.source == s))
            {
                return Err(format!("「{}」の出典が不足しています", t.quote));
            }
            if t.relation
                && !c.left.sources.iter().any(|a| {
                    t.sources.contains(&a.source)
                        && c.right.sources.iter().any(|b| {
                            t.sources.contains(&b.source)
                                && (a.source != b.source
                                    || (t.sources.len() == 1 && a.quote != b.quote))
                        })
                })
            {
                return Err(format!("「{}」の関係の両側を確認できません", t.quote));
            }
        }
        if !c.has_basis() {
            return Err("資料に基づく前提がなく、仮説だけを検討しました".into());
        }
        Ok((t.cloned(), refs))
    }
}

pub(super) fn bounded(text: &str, limit: usize) -> &str {
    let mut end = text.len().min(limit);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

// Return the actual visible excerpt as the quoting boundary. A hash over the
// underlying version does not grant access to its omitted text.
pub(super) fn excerpt(doc: &Material, limit: usize) -> Material {
    let t = bounded(&doc.text, limit);
    Material {
        text: t.to_string(),
        hash: doc.hash.clone(),
        first: doc.first,
        partial: doc.partial || t.len() < doc.text.len(),
    }
}

pub(super) fn data(sources: &Sources, limit: usize) -> Vec<Value> {
    sources.iter().map(|(name,m)|{
        let text=bounded(&m.text,limit);
        json!({"source":name,"first_line":m.first,"partial":m.partial||text.len()!=m.text.len(),"text":text})
    }).collect()
}

// Use only the accepted turn's bytes; never reopen the client-side source path.
// The text read from a picture is an interpretation, not a verified quotation.
pub(super) fn selection_input(
    input: String,
    images: &BTreeMap<String, ModelContentPart>,
) -> ModelMessage {
    if images.is_empty() {
        return ModelMessage::User { content: input };
    }
    let mut parts = vec![ModelContentPart::Text { text: input }];
    for (name, image) in images {
        parts.push(ModelContentPart::Text {
            text: json!({"source":name}).to_string(),
        });
        parts.push(image.clone());
    }
    ModelMessage::UserParts { parts }
}

pub(super) fn image_sources(images: &BTreeMap<String, ModelContentPart>, scope: &Scope) -> Sources {
    images
        .iter()
        .filter_map(|(name, image)| {
            let ModelContentPart::Image { data_base64, .. } = image else {
                return None;
            };
            let text = scope.transcripts.get(name)?.trim();
            if text.is_empty() {
                return None;
            }
            Some((
                name.clone(),
                Material {
                    text: text.to_string(),
                    hash: hash_bytes(data_base64.as_bytes()),
                    first: 1,
                    partial: true,
                },
            ))
        })
        .collect()
}

fn keep_supplied(output: &mut Value, source: &Value) {
    if let (Some(out), Some(input)) = (output.as_object_mut(), source.as_object()) {
        for (k, v) in input {
            if !v.is_null() && v != "" {
                keep_supplied(out.entry(k).or_insert(Value::Null), v)
            }
        }
    } else {
        *output = source.clone()
    }
}

impl Batch {
    // A worker may skip an item or change the order. Never attach its formula
    // to the next citation just because both occur at the same array index.
    pub fn complete(
        &mut self,
        pending: &[Value],
        mut answers: Vec<Value>,
        failed: &mut BTreeSet<String>,
    ) {
        for original in pending {
            let Some(q) = original["question"].as_str() else {
                continue;
            };
            let matches = |v: &Value| {
                v["question"].as_str().is_some_and(|x| x.trim() == q.trim())
                    && (original["target"].is_null()
                        || v["target"].is_null()
                        || original["target"] == v["target"])
            };
            let mut candidates = answers.iter().enumerate().filter(|(_, v)| matches(v));
            if let Some((index, _)) = candidates.next()
                && candidates.next().is_none()
            {
                let mut filled = answers.swap_remove(index);
                keep_supplied(&mut filled, original);
                self.checks.push(filled);
            } else {
                failed.insert(format!("「{q}」に対応する式を特定できませんでした"));
                self.unresolved.push(Part {
                    target: original["target"].as_u64().map(|v| v as usize),
                    question: q.to_string(),
                    reason: "元の問いと式の対応が未確認です".into(),
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_an_accepted_attachment_can_supply_a_reading() {
        let bytes = "YXNkZg==";
        let images = BTreeMap::from([(
            "添付1".into(),
            ModelContentPart::Image {
                mime_type: "image/png".into(),
                data_base64: bytes.into(),
            },
        )]);
        let scope = Scope {
            transcripts: BTreeMap::from([
                ("添付1".into(), "作業手順".into()),
                ("添付2".into(), "未送信".into()),
            ]),
            ..Default::default()
        };
        let sources = image_sources(&images, &scope);
        assert_eq!(sources.len(), 1);
        assert_eq!(sources["添付1"].hash, hash_bytes(bytes.as_bytes()));
        assert_eq!(sources["添付1"].locate("作業手順"), Some(1));
        assert!(sources["添付1"].partial);
        let input = selection_input("{}".into(), &images);
        assert!(
            matches!(input,ModelMessage::UserParts{parts} if matches!(&parts[..],[_,_,ModelContentPart::Image{data_base64,..}] if data_base64==bytes))
        );
    }
    #[test]
    fn document_matching_never_guesses_a_directory_version_or_conversation_source() {
        let sources = ["./dir/note", "./変更前/note", "./回答案", "./返答1"]
            .into_iter()
            .map(|name| (name.into(), Material::new("same text".into())))
            .collect();
        for name in [
            "note",
            "../dir/note",
            "変更前/note",
            "回答案",
            "返答1",
            "dir/other",
        ] {
            let mut actual = name.to_owned();
            match_document(&mut actual, &sources);
            assert_eq!(actual, name);
        }
        let mut name = r"dir\note".to_owned();
        match_document(&mut name, &sources);
        assert_eq!(name, "./dir/note");
    }

    #[test]
    fn clipping_does_not_grant_a_quote_outside_the_visible_range() {
        let doc = Material::new("冒頭\r\n中間\r\n末尾".into());
        let short = excerpt(&doc, 12);
        assert!(short.partial);
        assert_eq!(short.hash, doc.hash);
        assert_eq!(short.locate("冒頭"), Some(1));
        assert_eq!(short.locate("末尾"), None);
        assert_eq!(doc.locate("中間\n末尾"), Some(2));
        assert_eq!(Material::new("重複\n重複".into()).locate("重複"), None);
    }

    #[test]
    fn a_skipped_question_never_receives_a_different_formula_or_loses_its_source() {
        let mut batch = Batch::default();
        let pending = [
            json!({"question":"対象が重なるか","target":0}),
            json!({"question":"同じ結果か","method":"equivalent","left":{"sources":[{"source":"依頼","quote":"会員"}]}}),
        ];
        let mut failures = BTreeSet::new();
        batch.complete(&pending,vec![json!({"question":"同じ結果か","method":"implies","left":{"expr":"registered"},"right":{"expr":"active"}})],&mut failures);
        assert_eq!(batch.checks.len(), 1);
        assert_eq!(batch.checks[0]["question"], "同じ結果か");
        assert_eq!(batch.checks[0]["left"]["expr"], "registered");
        assert_eq!(batch.checks[0]["left"]["sources"][0]["quote"], "会員");
        assert_eq!(batch.checks[0]["method"], "equivalent");
        assert_eq!(batch.unresolved[0].target, Some(0));
    }
}
