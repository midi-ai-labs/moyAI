use super::runtime;
use serde_json::{Value, json};

const ROLES: [&str; 3] = ["requirement", "design", "implementation"];
const DOMAIN: &str = "(set-option :timeout 5000)
(set-option :produce-models true)
(set-logic QF_LIA)
(declare-const demand Int)
(declare-const a Int)
(declare-const b Int)
(declare-const c Int)
(declare-const A Int)
(declare-const B Int)
(declare-const C Int)
(assert (and (<= 1 demand 4) (= demand (+ A B C))
 (<= 1 a 3) (<= 1 b 3) (<= 1 c 3) (<= 0 A a) (<= 0 B b) (<= 0 C c)))
(define-fun sites () Int (+ (ite (> A 0) 1 0) (ite (> B 0) 1 0) (ite (> C 0) 1 0)))
";

fn witness(text: &str, left: u8, right: u8) -> Result<Value, String> {
    let bad = "Z3の反例を同じ制約で再現できません。";
    let mut it = text
        .split(|c: char| c.is_whitespace() || c == '(' || c == ')')
        .filter(|s| !s.is_empty());
    if it.next() != Some("sat") {
        return Err(bad.into());
    }
    let mut values = [0u8; 7];
    for (value, key) in values
        .iter_mut()
        .zip(["demand", "a", "b", "c", "A", "B", "C"])
    {
        if it.next() != Some(key) {
            return Err(bad.into());
        }
        *value = it.next().and_then(|s| s.parse().ok()).ok_or(bad)?;
    }
    let demand = values[0];
    let caps = &values[1..4];
    let ship = &values[4..];
    let count = ship.iter().filter(|q| **q > 0).count() as u8;
    if it.next().is_some()
        || !(1..=4).contains(&demand)
        || caps
            .iter()
            .zip(ship)
            .any(|(k, q)| !(1..=3).contains(k) || q > k)
        || ship.iter().sum::<u8>() != demand
        || count > left
        || count <= right
    {
        return Err(bad.into());
    }
    Ok(json!({"demand":demand,"capacity_ABC":caps,"ship_ABC":ship}))
}

fn directions(limits: [u8; 3]) -> Result<Vec<Value>, String> {
    let mut results = Vec::new();
    for (i, left) in limits.into_iter().enumerate() {
        for (j, right) in limits.into_iter().enumerate() {
            if i == j {
                continue;
            }
            let smt = format!(
                "{DOMAIN}(assert (and (<= sites {left}) (> sites {right})))\n(check-sat)\n"
            );
            let mut row = json!({"allowed_by":ROLES[i],"excluded_by":ROLES[j]});
            match runtime::solve(&smt)?.trim() {
                "unsat" if left <= right => row["status"] = json!("指定範囲で反例なし"),
                "sat" if left > right => {
                    let model = runtime::solve(&(smt + "(get-value (demand a b c A B C))\n"))?;
                    row["example"] = witness(&model, left, right)?;
                    row["status"] = json!("反例あり");
                }
                _ => return Err("Z3が判定不能または抽出上限と不整合です。".into()),
            }
            results.push(row);
        }
    }
    Ok(results)
}

pub(super) fn compare(limits: [u8; 3]) -> Value {
    let solver = directions(limits);
    let proof = runtime::refinement(limits);
    let status = match (&solver, &proof) {
        (Ok(rows), Ok(_)) if rows.iter().any(|row| row.get("example").is_some()) => {
            "反例あり・要確認"
        }
        (Ok(_), Ok(_)) => "指定範囲で反例なし",
        _ => "未検証",
    };
    let failed = |e: String| json!({"status":"未検証","reason":e});
    json!({
        "scope":"1顧客、3拠点、整数需要1〜4、各容量1〜3。合計一致、必要拠点は稼働可。便の積載上限・費用は対象外。引用一致は解釈の正しさを保証しない。",
        "roles":ROLES,"site_limits_in_scope":limits,"Z3":solver.map(Value::Array).unwrap_or_else(failed),
        "status":status,"Lean_LHL":proof.unwrap_or_else(failed),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_missing_or_invalid_models() {
        let valid = "sat\n((demand 3) (a 1) (b 1) (c 1) (A 1) (B 1) (C 1))";
        assert!(witness(valid, 3, 2).is_ok());
        for bad in [
            "unknown",
            "unsat",
            "sat",
            "sat (error)",
            &valid.replace("demand 3", "demand 4"),
            &valid.replace("A 1", "A 2"),
            &valid.replace("c 1", "c 0"),
            &valid.replace("A 1", "B 1"),
        ] {
            assert!(witness(bad, 3, 2).is_err());
        }
        assert!(witness(valid, 2, 3).is_err());
    }
}
