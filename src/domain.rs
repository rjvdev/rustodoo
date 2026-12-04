//! Odoo domains (Polish notation) parsed into a tree, then compiled to parameterised SQL,
//! modelled on `odoo/osv/expression.py`.

use crate::orm::{quote, table_of, FieldType, Model, OrmError, Param, Result};
use serde_json::Value;

#[derive(Debug, PartialEq)]
pub enum Node {
    And(Box<Node>, Box<Node>),
    Or(Box<Node>, Box<Node>),
    Not(Box<Node>),
    Leaf(String, String, Value),
}

pub fn mentions(dom: &[Value], field: &str) -> bool {
    dom.iter().any(|t| t.get(0).and_then(Value::as_str) == Some(field))
}

/// `[A, '|', B, C]` -> `A AND (B OR C)`: top-level terms are implicitly AND-ed.
pub fn parse(dom: &[Value]) -> Result<Option<Node>> {
    let mut pos = 0;
    let mut acc: Option<Node> = None;
    while pos < dom.len() {
        let n = term(dom, &mut pos)?;
        acc = Some(match acc {
            None => n,
            Some(a) => Node::And(Box::new(a), Box::new(n)),
        });
    }
    Ok(acc)
}

fn term(dom: &[Value], pos: &mut usize) -> Result<Node> {
    let t = dom.get(*pos).ok_or_else(|| OrmError::validation("Invalid domain: missing operand"))?;
    *pos += 1;
    match t {
        Value::String(op) if op == "&" || op == "|" => {
            let (a, b) = (Box::new(term(dom, pos)?), Box::new(term(dom, pos)?));
            Ok(if op == "&" { Node::And(a, b) } else { Node::Or(a, b) })
        }
        Value::String(op) if op == "!" => Ok(Node::Not(Box::new(term(dom, pos)?))),
        Value::Array(l) if l.len() == 3 => match (l[0].as_str(), l[1].as_str()) {
            (Some(f), Some(op)) => Ok(Node::Leaf(f.into(), op.to_ascii_lowercase(), l[2].clone())),
            _ => Err(OrmError::validation(format!("Invalid domain term {t}"))),
        },
        other => Err(OrmError::validation(format!("Invalid domain term {other}"))),
    }
}

pub fn to_sql(n: &Node, m: &Model, p: &mut Vec<Param>) -> Result<String> {
    Ok(match n {
        Node::And(a, b) => format!("({} AND {})", to_sql(a, m, p)?, to_sql(b, m, p)?),
        Node::Or(a, b) => format!("({} OR {})", to_sql(a, m, p)?, to_sql(b, m, p)?),
        Node::Not(a) => format!("(NOT {})", to_sql(a, m, p)?),
        Node::Leaf(f, op, v) => leaf(f, op, v, m, p)?,
    })
}

fn escape_like(s: &str) -> String {
    s.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

fn leaf(name: &str, op: &str, v: &Value, m: &Model, p: &mut Vec<Param>) -> Result<String> {
    if name.contains('.') {
        return Err(OrmError::user(format!("Dotted paths ({name}) are not supported by rustodoo yet")));
    }
    let f = m.get(name)?;
    if !f.stored() {
        return Err(OrmError::user(format!("Non-stored field {name} cannot be searched")));
    }
    let col = format!("{}.{}", quote(&m.table), quote(name));
    let falsy = v.is_null() || *v == Value::Bool(false);
    let is_bool = matches!(f.ftype, FieldType::Boolean);
    Ok(match op {
        "=" if falsy => format!("{col} IS {}", if is_bool { "NOT TRUE" } else { "NULL" }),
        "!=" if falsy => format!("{col} IS {}", if is_bool { "TRUE" } else { "NOT NULL" }),
        "=" | "!=" | "<" | ">" | "<=" | ">=" => {
            p.push(f.param(v)?);
            let ph = f.placeholder(p.len());
            if op == "!=" {
                format!("({col} != {ph} OR {col} IS NULL)")
            } else {
                format!("{col} {op} {ph}")
            }
        }
        "in" | "not in" => {
            let arr = v.as_array().ok_or_else(|| OrmError::validation(format!("Operator {op} expects a list")))?;
            let bad = || OrmError::validation(format!("Invalid value in {name} {op} {v}"));
            let (param, colx): (Param, String) = match f.ftype {
                FieldType::Integer | FieldType::Many2one(_) => (
                    Box::new(arr.iter().map(|x| x.as_i64().map(|i| i as i32)).collect::<Option<Vec<i32>>>().ok_or_else(bad)?),
                    col.clone(),
                ),
                FieldType::Char | FieldType::Text | FieldType::Selection(_) | FieldType::Date => (
                    Box::new(arr.iter().map(|x| x.as_str().map(String::from)).collect::<Option<Vec<String>>>().ok_or_else(bad)?),
                    format!("{col}::text"),
                ),
                _ => return Err(OrmError::user(format!("Operator {op} is not supported on {name}"))),
            };
            p.push(param);
            if op == "in" {
                format!("{colx} = ANY(${})", p.len())
            } else {
                format!("({colx} != ALL(${}) OR {col} IS NULL)", p.len())
            }
        }
        "like" | "ilike" | "not like" | "not ilike" | "=like" | "=ilike" => {
            let s = match v {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                _ => return Err(OrmError::validation(format!("Operator {op} expects a string"))),
            };
            // On a many2one, Odoo matches the name of the target record.
            let target = match &f.ftype {
                FieldType::Many2one(co) => format!("(SELECT c.name FROM {} c WHERE c.id = {col})", quote(&table_of(co))),
                _ => format!("{col}::text"),
            };
            p.push(Box::new(if op.starts_with('=') { s } else { format!("%{}%", escape_like(&s)) }));
            let sql_op = if op.ends_with("ilike") { "ILIKE" } else { "LIKE" };
            if op.starts_with("not") {
                format!("({target} NOT {sql_op} ${} OR {col} IS NULL)", p.len())
            } else {
                format!("{target} {sql_op} ${}", p.len())
            }
        }
        _ => return Err(OrmError::user(format!("Operator {op:?} is not supported by rustodoo"))),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orm::{Field, Registry};
    use serde_json::json;

    fn partner() -> Registry {
        Registry::build(&crate::addons::all()).unwrap()
    }

    #[test]
    fn implicit_and_and_polish_or() {
        let d = json!([["a", "=", 1], "|", ["b", "=", 2], ["c", "=", 3]]);
        let n = parse(d.as_array().unwrap()).unwrap().unwrap();
        let leaf = |f: &str, v| Box::new(Node::Leaf(f.into(), "=".into(), json!(v)));
        assert_eq!(n, Node::And(leaf("a", 1), Box::new(Node::Or(leaf("b", 2), leaf("c", 3)))));
    }

    #[test]
    fn compiles_to_parameterised_sql() {
        let reg = partner();
        let m = reg.model("res.partner").unwrap();
        let d = json!(["|", ["name", "ilike", "50%"], ["parent_id", "=", false], ["type", "in", ["contact"]]]);
        let mut p = vec![];
        let sql = to_sql(&parse(d.as_array().unwrap()).unwrap().unwrap(), m, &mut p).unwrap();
        assert_eq!(p.len(), 2);
        assert!(sql.contains("\"res_partner\".\"name\"::text ILIKE $1"), "{sql}");
        assert!(sql.contains("\"res_partner\".\"parent_id\" IS NULL"), "{sql}");
        assert!(sql.contains("= ANY($2)"), "{sql}");
    }

    #[test]
    fn rejects_bad_values_and_unknown_fields() {
        let reg = partner();
        let m = reg.model("res.partner").unwrap();
        let mut p = vec![];
        let bad_sel = parse(&[json!(["type", "=", "pirate"])]).unwrap().unwrap();
        assert!(to_sql(&bad_sel, m, &mut p).is_err());
        let unknown = parse(&[json!(["nope", "=", 1])]).unwrap().unwrap();
        assert!(to_sql(&unknown, m, &mut p).is_err());
        let _ = Field::new("x", FieldType::Char, "X");
    }

    #[test]
    fn modules_load_in_dependency_order_and_extend_models() {
        let reg = partner();
        assert_eq!(reg.modules, vec!["base", "partner_loyalty"]);
        let m = reg.model("res.partner").unwrap();
        assert_eq!(m.modules, vec!["base", "partner_loyalty"]);
        assert_eq!(m.get("ref").unwrap().string, "Loyalty Card Number");
    }
}
