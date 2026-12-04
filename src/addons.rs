//! Addons. Each one is a `Module`: `base` defines `res.partner`, `partner_loyalty`
//! extends it the way an Odoo module does with `_inherit = 'res.partner'`.

use crate::orm::{Field, FieldType::*, Module, Registry, Vals};
use serde_json::{json, Value};

pub struct Base;
pub struct PartnerLoyalty;

/// Deliberately listed out of order: the registry sorts them by dependency.
pub fn all() -> Vec<&'static dyn Module> {
    vec![&PartnerLoyalty, &Base]
}

fn s<'a>(v: &'a Vals, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

fn contact_address(v: &Vals) -> Value {
    let city = format!("{} {}", s(v, "zip"), s(v, "city")).trim().to_string();
    let lines: Vec<&str> = [s(v, "street"), city.as_str()].into_iter().filter(|x| !x.is_empty()).collect();
    json!(lines.join("\n"))
}

impl Module for Base {
    fn name(&self) -> &'static str {
        "base"
    }
    fn depends(&self) -> &'static [&'static str] {
        &[]
    }
    fn load(&self, reg: &mut Registry) {
        reg.define("res.partner", "name, id")
            .add(Field::new("name", Char, "Name").required())
            .add(Field::new("ref", Char, "Reference"))
            .add(Field::new("email", Char, "Email"))
            .add(Field::new("phone", Char, "Phone"))
            .add(Field::new("street", Char, "Street"))
            .add(Field::new("zip", Char, "Zip"))
            .add(Field::new("city", Char, "City"))
            .add(Field::new("comment", Text, "Notes"))
            .add(Field::new("date", Date, "Date"))
            .add(Field::new("color", Integer, "Color Index").default(json!(0)))
            .add(Field::new("partner_latitude", Float, "Geo Latitude"))
            .add(Field::new("partner_longitude", Float, "Geo Longitude"))
            .add(Field::new("is_company", Boolean, "Is a Company").default(json!(false)))
            .add(Field::new("active", Boolean, "Active").default(json!(true)))
            .add(
                Field::new(
                    "type",
                    Selection(vec![
                        ("contact", "Contact"),
                        ("invoice", "Invoice Address"),
                        ("delivery", "Delivery Address"),
                        ("other", "Other Address"),
                        ("private", "Private Address"),
                    ]),
                    "Address Type",
                )
                .default(json!("contact")),
            )
            .add(Field::new("parent_id", Many2one("res.partner"), "Related Company"))
            .add(Field::new("child_ids", One2many("res.partner", "parent_id"), "Contact"))
            .add(Field::new("contact_address", Text, "Complete Address").compute(contact_address, &["street", "zip", "city"]));
    }
}

fn loyalty_level(v: &Vals) -> Value {
    json!(match v.get("loyalty_points").and_then(Value::as_i64).unwrap_or(0) {
        p if p >= 1000 => "gold",
        p if p >= 200 => "silver",
        _ => "bronze",
    })
}

impl Module for PartnerLoyalty {
    fn name(&self) -> &'static str {
        "partner_loyalty"
    }
    fn depends(&self) -> &'static [&'static str] {
        &["base"]
    }
    fn load(&self, reg: &mut Registry) {
        reg.extend("res.partner")
            .add(Field::new("loyalty_points", Integer, "Loyalty Points").default(json!(0)))
            .add(
                Field::new("loyalty_level", Selection(vec![("bronze", "Bronze"), ("silver", "Silver"), ("gold", "Gold")]), "Level")
                    .compute(loyalty_level, &["loyalty_points"]),
            )
            // Overriding an existing field, like redefining it in an inherited model.
            .add(Field::new("ref", Char, "Loyalty Card Number"));
    }
}
