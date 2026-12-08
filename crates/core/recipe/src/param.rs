//! Parameter types, and a TOML value as a Daedalus constant.

use daedalus::layers::graph::Lit;
use serde::{Deserialize, Serialize};
use std::fmt;

/// What a parameter holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParamType {
    Bool,
    Int,
    Float,
    String,
    /// A list of strings.
    Strings,
    /// A file: `{ source = "<source>", path = "<path>" }`, a file in a
    /// source of the product or of a component of the image, or
    /// `{ file = "<path>" }`, beside the product. It feeds the stage ports it
    /// sets as an artifact, keyed on its content; unset, those ports are left
    /// unconnected.
    File,
}

impl fmt::Display for ParamType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Bool => "a bool",
            Self::Int => "an int",
            Self::Float => "a float",
            Self::String => "a string",
            Self::Strings => "a list of strings",
            Self::File => "a file ({ source = ..., path = ... } or { file = ... })",
        })
    }
}

impl ParamType {
    /// `text`, as given on a command line, as a value of this type: `true`
    /// or `false`, a decimal int, a float, the text itself, or a
    /// comma-separated list of strings. None when it is not one.
    pub fn from_text(self, text: &str) -> Option<toml::Value> {
        match self {
            Self::Bool => text.parse().ok().map(toml::Value::Boolean),
            Self::Int => text.parse().ok().map(toml::Value::Integer),
            Self::Float => text.parse().ok().map(toml::Value::Float),
            Self::String => Some(toml::Value::String(text.into())),
            Self::Strings => Some(toml::Value::Array(
                text.split(',')
                    .filter(|item| !item.is_empty())
                    .map(|item| toml::Value::String(item.into()))
                    .collect(),
            )),
            Self::File => None,
        }
    }

    /// Why `value` is not one of this type, or `Ok` when it is.
    pub fn check(self, value: &toml::Value) -> Result<(), String> {
        match (self, value) {
            (Self::Bool, toml::Value::Boolean(_))
            | (Self::Int, toml::Value::Integer(_))
            | (Self::Float, toml::Value::Float(_) | toml::Value::Integer(_))
            | (Self::String, toml::Value::String(_)) => Ok(()),
            (Self::Strings, toml::Value::Array(items)) => {
                for item in items {
                    if !matches!(item, toml::Value::String(_)) {
                        return Err(format!("wants {self}, but an item is {}", describe(item)));
                    }
                }
                Ok(())
            }
            (Self::File, _) => file_value(value).map(|_| ()),
            (_, other) => Err(format!("wants {self}, got {}", describe(other))),
        }
    }

    /// `value` as this type's constant, or what it was instead.
    pub fn lit(self, value: &toml::Value) -> Result<Lit, String> {
        match (self, value) {
            (Self::Bool, toml::Value::Boolean(v)) => Ok(Lit::Bool(*v)),
            (Self::Int, toml::Value::Integer(v)) => Ok(Lit::Int(*v)),
            (Self::Float, toml::Value::Float(v)) => Ok(Lit::Float(*v)),
            (Self::Float, toml::Value::Integer(v)) => Ok(Lit::Float(*v as f64)),
            (Self::String, toml::Value::String(v)) => Ok(Lit::Str(v.clone())),
            (Self::Strings, toml::Value::Array(items)) => items
                .iter()
                .map(|item| match item {
                    toml::Value::String(v) => Ok(Lit::Str(v.clone())),
                    other => Err(format!("wants {self}, but an item is {}", describe(other))),
                })
                .collect::<Result<_, _>>()
                .map(Lit::List),
            (Self::File, _) => {
                Err("a file is fed to its ports as an artifact, not a constant".into())
            }
            (_, other) => Err(format!("wants {self}, got {}", describe(other))),
        }
    }
}

/// A `file` parameter's value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileValue {
    /// A file in a source: the product's (`<source>`) or a component's of
    /// the image (`<component>.<source>`).
    InSource { source: String, path: String },
    /// A file beside the product file.
    Beside { file: String },
}

/// A `file` parameter's value read from its table; the error says why it is
/// not one. Every path is relative and stays inside where it is from.
pub fn file_value(value: &toml::Value) -> Result<FileValue, String> {
    let want = ParamType::File;
    let toml::Value::Table(table) = value else {
        return Err(format!("wants {want}, got {}", describe(value)));
    };
    let text = |key: &str| -> Result<Option<String>, String> {
        match table.get(key) {
            None => Ok(None),
            Some(toml::Value::String(v)) => Ok(Some(v.clone())),
            Some(other) => Err(format!("`{key}` wants a string, got {}", describe(other))),
        }
    };
    if let Some(key) = table
        .keys()
        .find(|key| !matches!(key.as_str(), "source" | "path" | "file"))
    {
        return Err(format!(
            "`{key}` is not a key of a file; it takes `source` and `path`, or `file`"
        ));
    }
    let value = match (text("source")?, text("path")?, text("file")?) {
        (Some(source), Some(path), None) if !source.is_empty() => {
            FileValue::InSource { source, path }
        }
        (None, None, Some(file)) => FileValue::Beside { file },
        _ => return Err(format!("wants {want}")),
    };
    let path = match &value {
        FileValue::InSource { path, .. } => path,
        FileValue::Beside { file } => file,
    };
    inside(path)?;
    Ok(value)
}

/// `path` is relative, names a file, and does not leave where it is from.
fn inside(path: &str) -> Result<(), String> {
    if path.is_empty() || path.starts_with('/') {
        return Err(format!("`{path}` is not a relative path"));
    }
    if path
        .split('/')
        .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(format!(
            "`{path}` leaves the place it is in, or has an empty, `.` or `..` part"
        ));
    }
    Ok(())
}

/// A value, said with its type.
fn describe(value: &toml::Value) -> String {
    match value {
        toml::Value::String(v) => format!("the string {v:?}"),
        toml::Value::Integer(v) => format!("the int {v}"),
        toml::Value::Float(v) => format!("the float {v}"),
        toml::Value::Boolean(v) => format!("the bool {v}"),
        toml::Value::Datetime(v) => format!("the date {v}"),
        toml::Value::Array(_) => "a list".to_string(),
        toml::Value::Table(_) => "a table".to_string(),
    }
}
