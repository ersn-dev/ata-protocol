//! The neutral interface description (ADR-017).

use std::collections::HashSet;
use std::str::FromStr;

use serde_json::Value as Json;

use crate::json::{array, canonical_json, object, parse_strict, string};
use crate::scenario::{fields, is_name};
use crate::value::{DecodeError, error};

/// Schema id of an IDL document.
pub const SCHEMA: &str = "urn:ata-protocol:schema:idl:0";

/// An IDL document.
#[derive(Debug, Clone)]
pub struct Idl {
    /// Units with unique ids.
    pub units: Vec<Unit>,
}

/// A function unit.
#[derive(Debug, Clone)]
pub struct Unit {
    /// Opaque unique id.
    pub id: String,
    /// Required, ordered, positional parameters with unique names.
    pub params: Vec<Param>,
    /// Return type.
    pub returns: Type,
    /// The unit's canonical JSON text, `x-` members included: what targets receive.
    pub canonical: String,
}

/// A parameter.
#[derive(Debug, Clone)]
pub struct Param {
    /// Unique name within the unit.
    pub name: String,
    /// Its type.
    pub ty: Type,
}

/// A type expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Type {
    /// What kind of type.
    pub kind: TypeKind,
    /// Whether `null` is also allowed.
    pub nullable: bool,
}

/// The kinds of type expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeKind {
    /// `null`.
    Null,
    /// `bool`.
    Bool,
    /// `string`.
    String,
    /// `bytes`.
    Bytes,
    /// Explicitly unknown: a target must refuse rather than guess.
    Unknown,
    /// `int`.
    Int {
        /// Width in bits; `None` is unbounded.
        bits: Option<u32>,
        /// Whether negative values are allowed.
        signed: bool,
    },
    /// `float` of 32 or 64 bits.
    Float {
        /// 32 or 64.
        bits: u8,
    },
    /// `list`.
    List {
        /// Element type.
        items: Box<Type>,
        /// Fixed length, if any.
        len: Option<u64>,
    },
    /// `map`.
    Map {
        /// Key type.
        key: Box<Type>,
        /// Value type.
        value: Box<Type>,
    },
    /// `x-<name>`: the whole type object as canonical JSON.
    Extension {
        /// The type name, `x-` included.
        name: String,
        /// Canonical JSON of the type object.
        canonical: String,
    },
}

impl FromStr for Idl {
    type Err = DecodeError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::from_json(&parse_strict(text)?)
    }
}

impl Idl {
    /// Validates an IDL document that has already been parsed as strict JSON.
    pub fn from_json(json: &Json) -> Result<Self, DecodeError> {
        fields(object(json)?, &["schema", "units"], false)?;
        if json["schema"].as_str() != Some(SCHEMA) {
            return Err(error("$.schema", "not an ADR-017 IDL document"));
        }
        let units = array(&json["units"])?
            .iter()
            .map(Unit::from_json)
            .collect::<Result<Vec<_>, _>>()?;
        let mut seen = HashSet::new();
        for unit in &units {
            if !seen.insert(&unit.id) {
                return Err(error("$.units", format!("duplicate unit id {:?}", unit.id)));
            }
        }
        Ok(Self { units })
    }

    /// The canonical RFC 8785 IDL document, retaining each unit's extension data.
    pub fn to_canonical(&self) -> String {
        let mut out = format!(r#"{{"schema":"{SCHEMA}","units":["#);
        for (index, unit) in self.units.iter().enumerate() {
            if index != 0 {
                out.push(',');
            }
            out.push_str(&unit.canonical);
        }
        out.push_str("]}");
        out
    }
}

impl Unit {
    /// Validates a function unit and keeps its canonical JSON, including extensions.
    pub fn from_json(json: &Json) -> Result<Self, DecodeError> {
        let members = object(json)?;
        fields(members, &["id", "kind", "params", "returns"], true)?;
        let id = string(members, "id")?.to_owned();
        if string(members, "kind")? != "function" {
            return Err(error("$.kind", "expected function"));
        }
        let mut params = Vec::new();
        let mut seen = HashSet::new();
        for param in array(&json["params"])? {
            let members = object(param)?;
            fields(members, &["name", "type"], true)?;
            let name = string(members, "name")?;
            if !seen.insert(name) {
                return Err(error(
                    "$.params",
                    format!("duplicate parameter name {name:?}"),
                ));
            }
            params.push(Param {
                name: name.to_owned(),
                ty: read_type(&param["type"])?,
            });
        }
        let returns = read_type(&json["returns"])?;
        let canonical = canonical_json(json).map_err(|reason| error("$", reason))?;
        Ok(Self {
            id,
            params,
            returns,
            canonical,
        })
    }
}

fn is_extension(name: &str) -> bool {
    name.strip_prefix("x-").is_some_and(is_name)
}

enum Step<'a> {
    Read(&'a Json),
    List { nullable: bool, len: Option<u64> },
    Map { nullable: bool },
}

fn read_type(root: &Json) -> Result<Type, DecodeError> {
    let mut steps = vec![Step::Read(root)];
    let mut done = Vec::<Type>::new();
    while let Some(step) = steps.pop() {
        let (kind, nullable) = match step {
            Step::List { nullable, len } => {
                let items = Box::new(done.pop().expect("list has an item type"));
                (TypeKind::List { items, len }, nullable)
            }
            Step::Map { nullable } => {
                let value = Box::new(done.pop().expect("map has a value type"));
                let key = Box::new(done.pop().expect("map has a key type"));
                (TypeKind::Map { key, value }, nullable)
            }
            Step::Read(json) => {
                let members = object(json)?;
                let name = string(members, "type")?;
                let nullable = match members.get("nullable") {
                    None => false,
                    Some(Json::Bool(true)) => true,
                    _ => return Err(error("$.nullable", "nullable must be true when present")),
                };
                let allowed: &[&str] = match name {
                    "int" => &["type", "nullable", "bits", "signed"],
                    "float" => &["type", "nullable", "bits"],
                    "list" => &["type", "nullable", "items", "len"],
                    "map" => &["type", "nullable", "key", "value"],
                    name if is_extension(name) => &[],
                    _ => &["type", "nullable"],
                };
                if allowed.is_empty() {
                    // Custom types can define ordinary members; reserved extension names
                    // still follow the shared naming rule.
                    if let Some(key) = members
                        .keys()
                        .find(|key| key.starts_with("x-") && !is_extension(key))
                    {
                        return Err(error(&format!("$.{key}"), "invalid extension member name"));
                    }
                } else {
                    fields(members, allowed, true)?;
                }
                let kind = match name {
                    "null" => TypeKind::Null,
                    "bool" => TypeKind::Bool,
                    "string" => TypeKind::String,
                    "bytes" => TypeKind::Bytes,
                    "unknown" => TypeKind::Unknown,
                    "int" => {
                        let bits = if json["bits"].as_str() == Some("unbounded") {
                            None
                        } else {
                            Some(
                                u32::try_from(unsigned(&json["bits"], 1, u32::MAX.into(), "bits")?)
                                    .expect("width is within u32"),
                            )
                        };
                        let signed = json["signed"]
                            .as_bool()
                            .ok_or_else(|| error("$.signed", "signed must be a boolean"))?;
                        TypeKind::Int { bits, signed }
                    }
                    "float" => match integer(&json["bits"]) {
                        Some(32) => TypeKind::Float { bits: 32 },
                        Some(64) => TypeKind::Float { bits: 64 },
                        _ => return Err(error("$.bits", "float bits must be 32 or 64")),
                    },
                    "list" => {
                        let len = members
                            .get("len")
                            .map(|len| unsigned(len, 0, crate::value::MAX_SAFE_INT, "len"))
                            .transpose()?;
                        steps.push(Step::List { nullable, len });
                        steps.push(Step::Read(&json["items"]));
                        continue;
                    }
                    "map" => {
                        steps.push(Step::Map { nullable });
                        steps.push(Step::Read(&json["value"]));
                        steps.push(Step::Read(&json["key"]));
                        continue;
                    }
                    name if is_extension(name) => TypeKind::Extension {
                        name: name.to_owned(),
                        canonical: canonical_json(json).map_err(|reason| error("$", reason))?,
                    },
                    _ => return Err(error("$.type", format!("unknown type {name:?}"))),
                };
                (kind, nullable)
            }
        };
        done.push(Type { kind, nullable });
    }
    Ok(done.pop().expect("the root leaves one type"))
}

fn unsigned(value: &Json, min: u64, max: u64, name: &str) -> Result<u64, DecodeError> {
    integer(value)
        .filter(|n| (min..=max).contains(n))
        .ok_or_else(|| {
            error(
                &format!("$.{name}"),
                format!("expected an integer from {min} to {max}"),
            )
        })
}

/// Reads the mathematical integer, not its rounded binary64 approximation.
fn integer(value: &Json) -> Option<u64> {
    let token = value.as_number()?.as_str();
    let (mantissa, exponent) = token.split_once(['e', 'E']).unwrap_or((token, "0"));
    let (whole, fraction) = mantissa
        .trim_start_matches('-')
        .split_once('.')
        .unwrap_or((mantissa.trim_start_matches('-'), ""));
    let digits = whole.bytes().chain(fraction.bytes());
    let Some(first) = digits.clone().position(|b| b != b'0') else {
        return Some(0);
    };
    if mantissa.starts_with('-') {
        return None;
    }
    let trailing = digits.clone().rev().take_while(|b| *b == b'0').count();
    let scale = exponent
        .parse::<i64>()
        .ok()?
        .checked_add(i64::try_from(trailing).ok()?)?
        .checked_sub(i64::try_from(fraction.len()).ok()?)?;
    let zeros = 10u64.checked_pow(u32::try_from(scale).ok()?)?;
    digits
        .skip(first)
        .take(whole.len() + fraction.len() - first - trailing)
        .try_fold(0u64, |acc, b| {
            acc.checked_mul(10)?.checked_add(u64::from(b - b'0'))
        })?
        .checked_mul(zeros)
}
