// AI-hint: Python-like data for the Xbox tools: ordered tables, truthiness, repr and JSON text, and an optional record of the keys read.
// AI-related: usr/libexec/mios/win/xbox/render_spec.py, usr/libexec/mios/win/xbox/spec_coverage.py
use mios_runtime::support::{float_repr, Json, Outcome};
use std::{
    collections::BTreeSet,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, PoisonError,
    },
};

/// The dotted paths read from a traced tree. Reads while `pause`d are not recorded.
#[derive(Debug, Default)]
pub struct Trace {
    read: Mutex<BTreeSet<String>>,
    paused: AtomicBool,
}

impl Trace {
    pub fn pause(&self, on: bool) {
        self.paused.store(on, Ordering::Relaxed);
    }
    pub fn read(&self) -> BTreeSet<String> {
        self.read
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Value {
    #[default]
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    /// A TOML date or time, as written.
    Date(String),
    List(Vec<Value>),
    Dict(Dict),
}

/// An insertion-ordered table. Lookups and iteration report to the trace, when it has one; a clone keeps it.
#[derive(Clone, Debug, Default)]
pub struct Dict {
    rows: Vec<(String, Value)>,
    trace: Option<(String, Arc<Trace>)>,
}

impl PartialEq for Dict {
    fn eq(&self, other: &Self) -> bool {
        self.rows.len() == other.rows.len()
            && self
                .rows
                .iter()
                .all(|(k, v)| other.rows.iter().any(|(ok, ov)| ok == k && ov == v))
    }
}

impl Dict {
    pub fn new() -> Self {
        Self::default()
    }
    fn record(&self, key: &str) {
        if let Some((path, trace)) = &self.trace {
            if !trace.paused.load(Ordering::Relaxed) {
                let full = if path.is_empty() {
                    key.to_owned()
                } else {
                    format!("{path}.{key}")
                };
                trace
                    .read
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(full);
            }
        }
    }
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.record(key);
        self.rows.iter().find(|row| row.0 == key).map(|row| &row.1)
    }
    pub fn get_mut(&mut self, key: &str) -> Option<&mut Value> {
        self.record(key);
        self.rows
            .iter_mut()
            .find(|row| row.0 == key)
            .map(|row| &mut row.1)
    }
    pub fn contains(&self, key: &str) -> bool {
        self.get(key).is_some()
    }
    /// Every row; this counts as reading every key.
    pub fn items(&self) -> std::slice::Iter<'_, (String, Value)> {
        for (key, _) in &self.rows {
            self.record(key);
        }
        self.rows.iter()
    }
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.items().map(|row| row.0.as_str())
    }
    /// `dict[key] = value`: an existing key keeps its place.
    pub fn insert(&mut self, key: impl Into<String>, value: impl Into<Value>) {
        let (key, value) = (key.into(), value.into());
        match self.rows.iter_mut().find(|row| row.0 == key) {
            Some(row) => row.1 = value,
            None => self.rows.push((key, value)),
        }
    }
    pub fn remove(&mut self, key: &str) -> Option<Value> {
        let at = self.rows.iter().position(|row| row.0 == key)?;
        Some(self.rows.remove(at).1)
    }
    pub fn len(&self) -> usize {
        self.rows.len()
    }
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
}

static NULL: Value = Value::Null;

/// `value["key"]`: Null when absent or not a table. Test with `get` where Python raises KeyError.
impl std::ops::Index<&str> for Value {
    type Output = Value;
    fn index(&self, key: &str) -> &Value {
        self.get(key).unwrap_or(&NULL)
    }
}

impl Value {
    pub fn dict() -> Self {
        Value::Dict(Dict::new())
    }
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.as_dict()?.get(key)
    }
    /// `a.b.c`, or None when a step is missing or not a table.
    pub fn at(&self, dotted: &str) -> Option<&Value> {
        dotted.split('.').try_fold(self, |node, key| node.get(key))
    }
    pub fn as_dict(&self) -> Option<&Dict> {
        match self {
            Value::Dict(dict) => Some(dict),
            _ => None,
        }
    }
    pub fn as_dict_mut(&mut self) -> Option<&mut Dict> {
        match self {
            Value::Dict(dict) => Some(dict),
            _ => None,
        }
    }
    pub fn as_list(&self) -> Option<&[Value]> {
        match self {
            Value::List(rows) => Some(rows),
            _ => None,
        }
    }
    /// The list's rows, or none when this is not a list.
    pub fn rows(&self) -> &[Value] {
        self.as_list().unwrap_or_default()
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(text) => Some(text),
            _ => None,
        }
    }
    /// The text of a string, or "" for anything else.
    pub fn text(&self) -> &str {
        self.as_str().unwrap_or_default()
    }
    /// An integer; a boolean is not one here.
    pub fn as_int(&self) -> Option<i64> {
        match self {
            Value::Int(value) => Some(*value),
            _ => None,
        }
    }
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(value) => Some(*value),
            _ => None,
        }
    }
    /// Python's bool().
    pub fn truthy(&self) -> bool {
        match self {
            Value::Null => false,
            Value::Bool(value) => *value,
            Value::Int(value) => *value != 0,
            Value::Float(value) => *value != 0.0,
            Value::Str(text) => !text.is_empty(),
            Value::Date(_) => true,
            Value::List(rows) => !rows.is_empty(),
            Value::Dict(dict) => !dict.is_empty(),
        }
    }
    /// Python's type(value).__name__.
    pub fn type_name(&self) -> &'static str {
        match self {
            Value::Null => "NoneType",
            Value::Bool(_) => "bool",
            Value::Int(_) => "int",
            Value::Float(_) => "float",
            Value::Str(_) => "str",
            Value::Date(_) => "datetime",
            Value::List(_) => "list",
            Value::Dict(_) => "dict",
        }
    }
    /// Python's repr().
    pub fn repr(&self) -> String {
        match self {
            Value::Str(text) => repr(text),
            Value::List(rows) => {
                let rows: Vec<_> = rows.iter().map(Value::repr).collect();
                format!("[{}]", rows.join(", "))
            }
            Value::Dict(dict) => {
                let rows: Vec<_> = dict
                    .items()
                    .map(|(k, v)| format!("{}: {}", repr(k), v.repr()))
                    .collect();
                format!("{{{}}}", rows.join(", "))
            }
            Value::Null => "None".into(),
            Value::Bool(true) => "True".into(),
            Value::Bool(false) => "False".into(),
            Value::Int(value) => value.to_string(),
            Value::Float(value) if value.is_nan() => "nan".into(),
            Value::Float(value) if value.is_infinite() => {
                if *value > 0.0 { "inf" } else { "-inf" }.into()
            }
            Value::Float(value) => float_repr(*value),
            Value::Date(text) => text.clone(),
        }
    }
    /// The same tree, reporting every read to `trace`. `path` is where the tree hangs ("" for the root).
    pub fn traced(self, path: &str, trace: &Arc<Trace>) -> Value {
        match self {
            Value::Dict(dict) => {
                let rows = dict
                    .rows
                    .into_iter()
                    .map(|(key, value)| {
                        let below = if path.is_empty() {
                            key.clone()
                        } else {
                            format!("{path}.{key}")
                        };
                        let value = value.traced(&below, trace);
                        (key, value)
                    })
                    .collect();
                Value::Dict(Dict {
                    rows,
                    trace: Some((path.to_owned(), Arc::clone(trace))),
                })
            }
            Value::List(rows) => {
                let below = format!("{path}[]");
                let rows = rows.into_iter().map(|row| match row {
                    Value::Dict(_) => row.traced(&below, trace),
                    other => other,
                });
                Value::List(rows.collect())
            }
            other => other,
        }
    }
    pub fn parse_json(text: &str) -> Outcome<Value> {
        Ok(Json::parse(text)?.into())
    }
    /// For `Json::dumps`, `compact` and `pretty`; reads every key.
    pub fn json(&self) -> Json {
        match self {
            Value::Null => Json::Null,
            Value::Bool(value) => Json::Bool(*value),
            Value::Int(value) => Json::Int(*value),
            Value::Float(value) => Json::Float(*value),
            Value::Str(text) | Value::Date(text) => Json::Str(text.clone()),
            Value::List(rows) => Json::List(rows.iter().map(Value::json).collect()),
            Value::Dict(dict) => {
                Json::Dict(dict.items().map(|(k, v)| (k.clone(), v.json())).collect())
            }
        }
    }
}

/// Python's str().
impl std::fmt::Display for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Value::Str(text) => f.write_str(text),
            other => f.write_str(&other.repr()),
        }
    }
}

/// Python's repr() of a string.
pub fn repr(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from(quote);
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || (0x7f..0xa1).contains(&(c as u32)) || c == '\u{ad}' => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            '\u{2028}' | '\u{2029}' | '\u{feff}' => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

impl From<Json> for Value {
    fn from(value: Json) -> Self {
        match value {
            Json::Null => Value::Null,
            Json::Bool(value) => Value::Bool(value),
            Json::Int(value) => Value::Int(value),
            Json::Float(value) => Value::Float(value),
            Json::Str(text) => Value::Str(text),
            Json::List(rows) => Value::List(rows.into_iter().map(Value::from).collect()),
            Json::Dict(rows) => rows.into_iter().map(|(k, v)| (k, Value::from(v))).collect(),
        }
    }
}

impl From<toml::Value> for Value {
    fn from(value: toml::Value) -> Self {
        match value {
            toml::Value::String(text) => Value::Str(text),
            toml::Value::Integer(value) => Value::Int(value),
            toml::Value::Float(value) => Value::Float(value),
            toml::Value::Boolean(value) => Value::Bool(value),
            toml::Value::Datetime(value) => Value::Date(value.to_string()),
            toml::Value::Array(rows) => Value::List(rows.into_iter().map(Value::from).collect()),
            toml::Value::Table(rows) => {
                rows.into_iter().map(|(k, v)| (k, Value::from(v))).collect()
            }
        }
    }
}

impl<K: Into<String>, V: Into<Value>> FromIterator<(K, V)> for Value {
    fn from_iter<T: IntoIterator<Item = (K, V)>>(rows: T) -> Self {
        let rows = rows
            .into_iter()
            .map(|(key, value)| (key.into(), value.into()))
            .collect();
        Value::Dict(Dict { rows, trace: None })
    }
}

macro_rules! from {
    ($($kind:ty => $make:expr),* $(,)?) => {$(
        impl From<$kind> for Value {
            fn from(value: $kind) -> Self {
                $make(value)
            }
        }
    )*};
}
from! {
    bool => Value::Bool,
    i64 => Value::Int,
    i32 => |v| Value::Int(i64::from(v)),
    u32 => |v| Value::Int(i64::from(v)),
    f64 => Value::Float,
    String => Value::Str,
    &str => |v: &str| Value::Str(v.to_owned()),
    &String => |v: &String| Value::Str(v.clone()),
    Dict => Value::Dict,
    Vec<Value> => Value::List,
    Vec<String> => |v: Vec<String>| Value::List(v.into_iter().map(Value::Str).collect()),
    Vec<&str> => |v: Vec<&str>| Value::List(v.into_iter().map(Value::from).collect()),
    &Value => |v: &Value| v.clone(),
}

impl<T: Into<Value>> From<Option<T>> for Value {
    fn from(value: Option<T>) -> Self {
        value.map_or(Value::Null, Into::into)
    }
}

/// `dict! { "key" => value, ... }` in that order.
#[macro_export]
macro_rules! dict {
    ($($key:expr => $value:expr),* $(,)?) => {{
        #[allow(unused_mut)]
        let mut made = $crate::xbox::value::Dict::new();
        $(made.insert($key, $value);)*
        $crate::xbox::value::Value::Dict(made)
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repr_and_truth_match_python() {
        let value =
            Value::parse_json(r#"{"a":[1,true,null,2.0],"b'":"it's","c":"\u0007\\"}"#).unwrap();
        assert_eq!(
            value.repr(),
            r#"{'a': [1, True, None, 2.0], "b'": "it's", 'c': '\x07\\'}"#
        );
        assert!(!Value::dict().truthy() && !value["missing"]["deeper"].truthy());
        assert_eq!(value.at("a.b"), None);
    }

    #[test]
    fn a_trace_names_what_was_read_and_survives_a_clone() {
        let trace = Arc::new(Trace::default());
        let tree = dict! {"a" => dict! {"b" => 1, "c" => vec![dict! {"d" => 2}]}, "e" => 3}
            .traced("", &trace);
        let copy = tree.clone();
        assert_eq!(copy["a"]["c"].rows()[0]["d"], Value::Int(2));
        assert!(copy.get("gone").is_none());
        trace.pause(true);
        assert_eq!(copy["e"], Value::Int(3));
        trace.pause(false);
        let read: Vec<_> = trace.read().into_iter().collect();
        assert_eq!(read, ["a", "a.c", "a.c[].d", "gone"]);
        // Going through a table reads each of its keys, and so does asking for one.
        assert_eq!(copy["a"].as_dict().unwrap().items().count(), 2);
        assert!(copy.as_dict().unwrap().contains("e"));
        let read = trace.read();
        assert!(read.contains("a.b") && read.contains("e"));
    }
}
