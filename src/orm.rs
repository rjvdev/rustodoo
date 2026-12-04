//! The ORM: fields, models, the module registry and the CRUD methods,
//! modelled on `odoo/fields.py`, `odoo/models.py` and `odoo/modules/registry.py`.

use crate::domain;
use postgres::types::ToSql;
use postgres::GenericClient;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;

pub type Vals = Map<String, Value>;
pub type Param = Box<dyn ToSql + Sync>;
pub type ComputeFn = fn(&Vals) -> Value;
pub type Result<T> = std::result::Result<T, OrmError>;

#[derive(Debug)]
pub struct OrmError {
    pub kind: &'static str,
    pub msg: String,
}

impl OrmError {
    pub fn user(msg: impl Into<String>) -> Self {
        Self { kind: "odoo.exceptions.UserError", msg: msg.into() }
    }
    pub fn validation(msg: impl Into<String>) -> Self {
        Self { kind: "odoo.exceptions.ValidationError", msg: msg.into() }
    }
    pub fn access(msg: impl Into<String>) -> Self {
        Self { kind: "odoo.exceptions.AccessDenied", msg: msg.into() }
    }
}

impl fmt::Display for OrmError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}: {}", self.kind, self.msg)
    }
}

impl From<postgres::Error> for OrmError {
    fn from(e: postgres::Error) -> Self {
        Self { kind: "psycopg2.Error", msg: e.to_string() }
    }
}

fn boxed<T: ToSql + Sync + 'static>(t: T) -> Param {
    Box::new(t)
}

pub fn table_of(model: &str) -> String {
    model.replace('.', "_")
}

/// Identifiers only ever come from the registry (field and model names declared in Rust),
/// never from the request, so quoting is enough.
pub fn quote(ident: &str) -> String {
    format!("\"{ident}\"")
}

#[derive(Clone, Debug)]
pub enum FieldType {
    Char,
    Text,
    Integer,
    Float,
    Boolean,
    Date,
    Selection(Vec<(&'static str, &'static str)>),
    Many2one(&'static str),
    One2many(&'static str, &'static str),
}

#[derive(Clone)]
pub struct Field {
    pub name: String,
    pub ftype: FieldType,
    pub string: String,
    pub required: bool,
    pub default: Option<Value>,
    pub compute: Option<(ComputeFn, Vec<&'static str>)>,
}

impl Field {
    pub fn new(name: &str, ftype: FieldType, string: &str) -> Self {
        Field { name: name.into(), ftype, string: string.into(), required: false, default: None, compute: None }
    }
    pub fn required(mut self) -> Self {
        self.required = true;
        self
    }
    pub fn default(mut self, v: Value) -> Self {
        self.default = Some(v);
        self
    }
    pub fn compute(mut self, f: ComputeFn, depends: &[&'static str]) -> Self {
        self.compute = Some((f, depends.to_vec()));
        self
    }
    pub fn stored(&self) -> bool {
        self.compute.is_none() && !matches!(self.ftype, FieldType::One2many(..))
    }
    pub fn type_name(&self) -> &'static str {
        use FieldType::*;
        match self.ftype {
            Char => "char",
            Text => "text",
            Integer => "integer",
            Float => "float",
            Boolean => "boolean",
            Date => "date",
            Selection(_) => "selection",
            Many2one(_) => "many2one",
            One2many(..) => "one2many",
        }
    }
    fn sql_type(&self) -> String {
        use FieldType::*;
        match &self.ftype {
            Char | Selection(_) => "varchar".into(),
            Text => "text".into(),
            Integer => "integer".into(),
            Float => "double precision".into(),
            Boolean => "boolean".into(),
            Date => "date".into(),
            Many2one(c) => format!("integer REFERENCES {}(id) ON DELETE SET NULL", quote(&table_of(c))),
            One2many(..) => unreachable!("one2many fields have no column"),
        }
    }
    fn select_expr(&self) -> String {
        match self.ftype {
            FieldType::Date => format!("to_char({}, 'YYYY-MM-DD')", quote(&self.name)),
            _ => quote(&self.name),
        }
    }
    pub fn placeholder(&self, n: usize) -> String {
        match self.ftype {
            FieldType::Date => format!("CAST(${n}::text AS date)"),
            _ => format!("${n}"),
        }
    }
    /// Converts a JSON value into a typed SQL parameter: this is where Python's duck typing
    /// becomes an explicit, checked conversion.
    pub fn param(&self, v: &Value) -> Result<Param> {
        use FieldType::*;
        let bad = || OrmError::validation(format!("Wrong value for {}: {}", self.name, v));
        let null = v.is_null() || (*v == Value::Bool(false) && !matches!(self.ftype, Boolean));
        Ok(match &self.ftype {
            Char | Text | Date => boxed(if null { None } else { Some(v.as_str().ok_or_else(bad)?.to_string()) }),
            Selection(opts) => {
                if null {
                    boxed(None::<String>)
                } else {
                    let s = v.as_str().ok_or_else(bad)?;
                    if !opts.iter().any(|(k, _)| *k == s) {
                        return Err(bad());
                    }
                    boxed(Some(s.to_string()))
                }
            }
            Integer | Many2one(_) => boxed(if null {
                None
            } else {
                Some(i32::try_from(v.as_i64().ok_or_else(bad)?).map_err(|_| bad())?)
            }),
            Float => boxed(if null { None } else { Some(v.as_f64().ok_or_else(bad)?) }),
            Boolean => boxed(if v.is_null() { None } else { Some(v.as_bool().ok_or_else(bad)?) }),
            One2many(..) => {
                return Err(OrmError::user(format!("Field {} is not writable (x2many commands are not supported)", self.name)))
            }
        })
    }
    fn from_row(&self, row: &postgres::Row, i: usize) -> Value {
        use FieldType::*;
        match &self.ftype {
            Char | Text | Date | Selection(_) => row.get::<_, Option<String>>(i).map(Value::from).unwrap_or(Value::Bool(false)),
            Integer => json!(row.get::<_, Option<i32>>(i).unwrap_or(0)),
            Many2one(_) => row.get::<_, Option<i32>>(i).map(Value::from).unwrap_or(Value::Bool(false)),
            Float => json!(row.get::<_, Option<f64>>(i).unwrap_or(0.0)),
            Boolean => json!(row.get::<_, Option<bool>>(i).unwrap_or(false)),
            One2many(..) => json!([]),
        }
    }
}

pub struct Model {
    pub name: String,
    pub table: String,
    pub order: String,
    pub fields: Vec<Field>,
    /// Modules that defined or extended the model, in load order (Odoo's `_inherit` chain).
    pub modules: Vec<String>,
}

impl Model {
    pub fn field(&self, n: &str) -> Option<&Field> {
        self.fields.iter().find(|f| f.name == n)
    }
    pub fn get(&self, n: &str) -> Result<&Field> {
        self.field(n).ok_or_else(|| OrmError::validation(format!("Invalid field {n:?} on model {:?}", self.name)))
    }
    /// Adds a field, or overrides it when a previous module already declared it.
    pub fn add(&mut self, f: Field) -> &mut Self {
        match self.fields.iter().position(|x| x.name == f.name) {
            Some(p) => self.fields[p] = f,
            None => self.fields.push(f),
        }
        self
    }
}

/// A module (an addon): its dependencies and what it adds to the registry.
pub trait Module: Sync {
    fn name(&self) -> &'static str;
    fn depends(&self) -> &'static [&'static str];
    fn load(&self, reg: &mut Registry);
}

#[derive(Default)]
pub struct Registry {
    pub models: BTreeMap<String, Model>,
    pub modules: Vec<&'static str>,
    current: &'static str,
}

impl Registry {
    /// Loads modules in dependency order, whatever order they are given in.
    pub fn build(available: &[&dyn Module]) -> std::result::Result<Self, String> {
        let mut reg = Registry::default();
        let mut pending: Vec<&dyn Module> = available.to_vec();
        while !pending.is_empty() {
            let Some(i) = pending.iter().position(|m| m.depends().iter().all(|d| reg.modules.contains(d))) else {
                let names: Vec<_> = pending.iter().map(|m| m.name()).collect();
                return Err(format!("unmet or circular dependencies: {names:?}"));
            };
            let m = pending.remove(i);
            reg.current = m.name();
            m.load(&mut reg);
            reg.modules.push(m.name());
        }
        Ok(reg)
    }

    pub fn define(&mut self, name: &str, order: &str) -> &mut Model {
        let module = self.current.to_string();
        self.models.entry(name.into()).or_insert_with(|| Model {
            name: name.into(),
            table: table_of(name),
            order: order.into(),
            fields: vec![Field::new("id", FieldType::Integer, "ID")],
            modules: vec![module],
        })
    }

    pub fn extend(&mut self, name: &str) -> &mut Model {
        let cur = self.current;
        let m = self
            .models
            .get_mut(name)
            .unwrap_or_else(|| panic!("module {cur}: model {name} is not defined (missing dependency?)"));
        m.modules.push(cur.to_string());
        m
    }

    pub fn model(&self, name: &str) -> Result<&Model> {
        self.models.get(name).ok_or_else(|| OrmError::user(format!("Object {name} doesn't exist")))
    }

    /// Creates or completes the tables, like `-i`/`-u` does for stored fields.
    pub fn init_schema<C: GenericClient>(&self, cr: &mut C) -> Result<()> {
        for m in self.models.values() {
            cr.batch_execute(&format!("CREATE TABLE IF NOT EXISTS {} (id serial PRIMARY KEY)", quote(&m.table)))?;
        }
        for m in self.models.values() {
            for f in m.fields.iter().filter(|f| f.stored() && f.name != "id") {
                let (t, c) = (quote(&m.table), quote(&f.name));
                cr.batch_execute(&format!("ALTER TABLE {t} ADD COLUMN IF NOT EXISTS {c} {}", f.sql_type()))?;
                if matches!(f.ftype, FieldType::Many2one(_)) {
                    let idx = quote(&format!("{}__{}_index", m.table, f.name));
                    cr.batch_execute(&format!("CREATE INDEX IF NOT EXISTS {idx} ON {t} ({c})"))?;
                }
            }
        }
        Ok(())
    }
}

fn refs(p: &[Param]) -> Vec<&(dyn ToSql + Sync)> {
    p.iter().map(|b| b.as_ref()).collect()
}

fn where_clause(m: &Model, dom: &Value, p: &mut Vec<Param>) -> Result<String> {
    let mut dom = match dom {
        Value::Array(a) => a.clone(),
        Value::Null => vec![],
        _ => return Err(OrmError::validation("Invalid domain")),
    };
    // Like Odoo: archived records are hidden unless the domain talks about `active`.
    if m.field("active").is_some() && !domain::mentions(&dom, "active") {
        dom.insert(0, json!(["active", "=", true]));
    }
    match domain::parse(&dom)? {
        Some(node) => domain::to_sql(&node, m, p),
        None => Ok("TRUE".into()),
    }
}

fn order_by(m: &Model, spec: &str) -> Result<String> {
    let mut out = vec![];
    for part in spec.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let mut it = part.split_whitespace();
        let f = m.get(it.next().unwrap_or_default())?;
        if !f.stored() {
            return Err(OrmError::user(format!("Cannot order by non-stored field {}", f.name)));
        }
        let dir = match it.next().map(str::to_ascii_lowercase).as_deref() {
            None | Some("asc") => "ASC",
            Some("desc") => "DESC",
            Some(d) => return Err(OrmError::user(format!("Invalid order direction {d}"))),
        };
        out.push(format!("{} {dir}", quote(&f.name)));
    }
    if out.is_empty() {
        out.push("\"id\" ASC".into());
    }
    Ok(out.join(", "))
}

pub fn search<C: GenericClient>(
    reg: &Registry, cr: &mut C, model: &str, dom: &Value, offset: i64, limit: Option<i64>, order: Option<&str>,
) -> Result<Vec<i32>> {
    let m = reg.model(model)?;
    let mut p = vec![];
    let w = where_clause(m, dom, &mut p)?;
    let o = order_by(m, order.unwrap_or(&m.order))?;
    let lim = limit.map(|l| format!(" LIMIT {l}")).unwrap_or_default();
    let sql = format!("SELECT id FROM {} WHERE {w} ORDER BY {o} OFFSET {offset}{lim}", quote(&m.table));
    Ok(cr.query(&sql, &refs(&p))?.iter().map(|r| r.get(0)).collect())
}

pub fn search_count<C: GenericClient>(reg: &Registry, cr: &mut C, model: &str, dom: &Value) -> Result<i64> {
    let m = reg.model(model)?;
    let mut p = vec![];
    let w = where_clause(m, dom, &mut p)?;
    let sql = format!("SELECT count(*) FROM {} WHERE {w}", quote(&m.table));
    Ok(cr.query_one(&sql, &refs(&p))?.get(0))
}

pub fn read<C: GenericClient>(reg: &Registry, cr: &mut C, model: &str, ids: &[i32], fields: &[String]) -> Result<Vec<Vals>> {
    let m = reg.model(model)?;
    let wanted: Vec<&Field> = if fields.is_empty() {
        m.fields.iter().collect()
    } else {
        fields.iter().map(|n| m.get(n)).collect::<Result<_>>()?
    };
    // Columns to load: requested stored fields + dependencies of requested computed fields.
    let mut load: Vec<&Field> = vec![m.get("id")?];
    for f in &wanted {
        let needed: Vec<&Field> = match &f.compute {
            Some((_, deps)) => deps.iter().map(|d| m.get(d)).collect::<Result<_>>()?,
            None if f.stored() => vec![*f],
            None => vec![],
        };
        for n in needed {
            if !load.iter().any(|x| x.name == n.name) {
                load.push(n);
            }
        }
    }
    let cols = load.iter().map(|f| f.select_expr()).collect::<Vec<_>>().join(", ");
    let ids_v = ids.to_vec();
    let rows = cr.query(&format!("SELECT {cols} FROM {} WHERE id = ANY($1)", quote(&m.table)), &[&ids_v])?;
    let mut by_id: HashMap<i32, Vals> = HashMap::with_capacity(rows.len());
    for row in &rows {
        let mut v = Vals::new();
        for (i, f) in load.iter().enumerate() {
            v.insert(f.name.clone(), f.from_row(row, i));
        }
        by_id.insert(row.get(0), v);
    }
    for f in &wanted {
        match &f.ftype {
            _ if f.compute.is_some() => {
                let func = f.compute.as_ref().unwrap().0;
                for v in by_id.values_mut() {
                    let x = func(v);
                    v.insert(f.name.clone(), x);
                }
            }
            // Many2one -> [id, name], one query per field for the whole batch (no N+1).
            FieldType::Many2one(co) => {
                let set: HashSet<i32> = by_id.values().filter_map(|v| v[&f.name].as_i64()).map(|x| x as i32).collect();
                if set.is_empty() {
                    continue;
                }
                let list: Vec<i32> = set.into_iter().collect();
                let sql = format!("SELECT id, name FROM {} WHERE id = ANY($1)", quote(&table_of(co)));
                let names: HashMap<i32, String> = cr
                    .query(&sql, &[&list])?
                    .iter()
                    .map(|r| (r.get(0), r.get::<_, Option<String>>(1).unwrap_or_default()))
                    .collect();
                for v in by_id.values_mut() {
                    if let Some(id) = v[&f.name].as_i64() {
                        let id = id as i32;
                        v.insert(f.name.clone(), json!([id, names.get(&id).cloned().unwrap_or_default()]));
                    }
                }
            }
            FieldType::One2many(co, inv) => {
                let active = if reg.model(co)?.field("active").is_some() { " AND \"active\"" } else { "" };
                let sql = format!(
                    "SELECT {i}, id FROM {} WHERE {i} = ANY($1){active} ORDER BY id",
                    quote(&table_of(co)),
                    i = quote(inv)
                );
                let mut groups: HashMap<i32, Vec<i32>> = HashMap::new();
                for r in cr.query(&sql, &[&ids_v])? {
                    groups.entry(r.get(0)).or_default().push(r.get(1));
                }
                for (id, v) in by_id.iter_mut() {
                    v.insert(f.name.clone(), json!(groups.remove(id).unwrap_or_default()));
                }
            }
            _ => {}
        }
    }
    Ok(ids
        .iter()
        .filter_map(|id| by_id.get(id))
        .map(|v| {
            let mut out = Vals::new();
            out.insert("id".into(), v["id"].clone());
            for f in &wanted {
                out.insert(f.name.clone(), v.get(&f.name).cloned().unwrap_or(Value::Bool(false)));
            }
            out
        })
        .collect())
}

fn check_writable(m: &Model, k: &str) -> Result<()> {
    let f = m.get(k)?;
    if !f.stored() || k == "id" {
        return Err(OrmError::user(format!("Field {k} is read-only on {}", m.name)));
    }
    Ok(())
}

fn check_required(m: &Model, v: &Vals, creating: bool) -> Result<()> {
    for f in m.fields.iter().filter(|f| f.required) {
        let missing = match v.get(&f.name) {
            None => creating,
            Some(x) => x.is_null() || *x == Value::Bool(false) || x.as_str() == Some(""),
        };
        if missing {
            return Err(OrmError::validation(format!(
                "The field '{}' ({}) is required on model {}",
                f.string, f.name, m.name
            )));
        }
    }
    Ok(())
}

/// Batch create: one multi-row INSERT per chunk, like Odoo's `@api.model_create_multi`.
pub fn create<C: GenericClient>(reg: &Registry, cr: &mut C, model: &str, vals_list: &[Vals]) -> Result<Vec<i32>> {
    let m = reg.model(model)?;
    let mut rows: Vec<Vals> = Vec::with_capacity(vals_list.len());
    for vals in vals_list {
        let mut v = Vals::new();
        for f in m.fields.iter().filter(|f| f.stored()) {
            if let Some(d) = &f.default {
                v.insert(f.name.clone(), d.clone());
            }
        }
        for (k, x) in vals {
            check_writable(m, k)?;
            v.insert(k.clone(), x.clone());
        }
        check_required(m, &v, true)?;
        rows.push(v);
    }
    let cols: Vec<&Field> = m
        .fields
        .iter()
        .filter(|f| f.stored() && rows.iter().any(|r| r.contains_key(&f.name)))
        .collect();
    let mut ids = Vec::with_capacity(rows.len());
    if cols.is_empty() {
        for _ in &rows {
            ids.push(cr.query_one(&format!("INSERT INTO {} DEFAULT VALUES RETURNING id", quote(&m.table)), &[])?.get(0));
        }
        return Ok(ids);
    }
    let names = cols.iter().map(|f| quote(&f.name)).collect::<Vec<_>>().join(", ");
    for chunk in rows.chunks((60_000 / cols.len()).max(1)) {
        let mut p: Vec<Param> = vec![];
        let mut tuples = Vec::with_capacity(chunk.len());
        for r in chunk {
            let mut ph = Vec::with_capacity(cols.len());
            for f in &cols {
                p.push(f.param(r.get(&f.name).unwrap_or(&Value::Null))?);
                ph.push(f.placeholder(p.len()));
            }
            tuples.push(format!("({})", ph.join(", ")));
        }
        let sql = format!("INSERT INTO {} ({names}) VALUES {} RETURNING id", quote(&m.table), tuples.join(", "));
        ids.extend(cr.query(&sql, &refs(&p))?.iter().map(|r| r.get::<_, i32>(0)));
    }
    Ok(ids)
}

pub fn write<C: GenericClient>(reg: &Registry, cr: &mut C, model: &str, ids: &[i32], vals: &Vals) -> Result<bool> {
    let m = reg.model(model)?;
    if ids.is_empty() || vals.is_empty() {
        return Ok(true);
    }
    check_required(m, vals, false)?;
    let mut p: Vec<Param> = vec![];
    let mut sets = vec![];
    for (k, x) in vals {
        check_writable(m, k)?;
        let f = m.get(k)?;
        p.push(f.param(x)?);
        sets.push(format!("{} = {}", quote(k), f.placeholder(p.len())));
    }
    p.push(boxed(ids.to_vec()));
    let sql = format!("UPDATE {} SET {} WHERE id = ANY(${})", quote(&m.table), sets.join(", "), p.len());
    cr.execute(&sql, &refs(&p))?;
    Ok(true)
}

pub fn unlink<C: GenericClient>(reg: &Registry, cr: &mut C, model: &str, ids: &[i32]) -> Result<bool> {
    let m = reg.model(model)?;
    cr.execute(&format!("DELETE FROM {} WHERE id = ANY($1)", quote(&m.table)), &[&ids.to_vec()])?;
    Ok(true)
}

pub fn fields_get(reg: &Registry, model: &str) -> Result<Value> {
    let m = reg.model(model)?;
    let mut out = Map::new();
    for f in &m.fields {
        let mut d = json!({
            "type": f.type_name(), "string": f.string, "required": f.required,
            "readonly": !f.stored() || f.name == "id", "store": f.stored(),
        });
        match &f.ftype {
            FieldType::Selection(o) => d["selection"] = json!(o.iter().map(|(k, l)| [k, l]).collect::<Vec<_>>()),
            FieldType::Many2one(c) => d["relation"] = json!(c),
            FieldType::One2many(c, i) => {
                d["relation"] = json!(c);
                d["relation_field"] = json!(i);
            }
            _ => {}
        }
        out.insert(f.name.clone(), d);
    }
    Ok(Value::Object(out))
}
