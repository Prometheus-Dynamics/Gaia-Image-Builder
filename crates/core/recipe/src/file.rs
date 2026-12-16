//! The recipe file: reading it, checking it, and making its group.

use crate::{Error, ParamType, VERSION};
use daedalus::layers::graph::{GroupDoc, StageConstDoc, StagePortDoc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// A recipe file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recipe {
    /// The recipe file. Not written in it.
    #[serde(skip)]
    pub file: PathBuf,
    #[serde(skip_serializing)]
    version: i64,
    /// What products name it by, and the group's id.
    pub name: String,
    pub description: Option<String>,
    /// Stage name to node id.
    pub stages: BTreeMap<String, String>,
    #[serde(default)]
    pub connects: Vec<Connect>,
    /// The group's input ports, each feeding stage ports (`stage.port`).
    #[serde(default)]
    pub inputs: BTreeMap<String, Vec<String>>,
    /// The group's output ports, each a stage port.
    #[serde(default)]
    pub outputs: BTreeMap<String, String>,
    #[serde(default)]
    pub parameters: BTreeMap<String, Parameter>,
    /// Fixed constants on stage ports, `"stage.port" = value`.
    #[serde(default)]
    pub consts: BTreeMap<String, toml::Value>,
}

/// An edge between two stages, or, with a list of sources, one edge from
/// each into a fan-in port: `to = "merge.layers"` takes them on `layers0`,
/// `layers1` and so on, in list order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Connect {
    pub from: Sources,
    pub to: String,
}

/// One stage port, or a list of them for a fan-in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Sources {
    One(String),
    Many(Vec<String>),
}

impl Sources {
    /// The `stage.port` texts, in order.
    pub fn ports(&self) -> &[String] {
        match self {
            Self::One(one) => std::slice::from_ref(one),
            Self::Many(many) => many,
        }
    }
}

/// A value the recipe takes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Parameter {
    #[serde(rename = "type")]
    pub kind: ParamType,
    /// When not set, the parameter must be given.
    pub default: Option<toml::Value>,
    /// The stage ports (`stage.port`) it sets. Written empty (`sets = []`),
    /// it sets none: a value only the descriptions read, with a
    /// `@setting:<name>@` token (a package's version, a build's variable).
    pub sets: Vec<String>,
    pub description: Option<String>,
}

/// The node that makes a package installed onto an image already on a
/// device (an add-on), rather than an image of its own.
pub const ADDON_NODE: &str = "gaia.package.signed-archive";

impl Recipe {
    /// Why an image of this recipe cannot be in a product that extends
    /// `base`, or `None`: a recipe that makes an add-on (a package installed
    /// onto an image) is refused, since extending a product makes another
    /// image of it.
    pub fn refuses_extends(&self, base: &Path) -> Option<String> {
        let (stage, _) = self.stages.iter().find(|(_, id)| *id == ADDON_NODE)?;
        Some(format!(
            "recipe {} makes an add-on (its stage {stage} is {ADDON_NODE}), a package installed onto an image already on a device; this product extends {}, which would make it another image of that product, with its board, components and OS. An add-on names its board and its own components, and extends no product",
            self.name,
            base.display()
        ))
    }

    /// Reads and checks the recipe file at `path`.
    pub fn read(path: impl AsRef<Path>) -> Result<Self, Error> {
        let path = path.as_ref();
        let text = std::fs::read_to_string(path)
            .map_err(|e| Error::new(path, "", format!("cannot read: {e}")))?;
        let line_of = |offset: usize| text[..offset.min(text.len())].matches('\n').count() + 1;
        let deserializer = toml::de::Deserializer::parse(&text).map_err(|e| {
            Error::new(path, "", e.message().to_string())
                .at_line(e.span().map(|s| line_of(s.start)))
        })?;
        let mut recipe: Recipe = match serde_path_to_error::deserialize(deserializer) {
            Ok(recipe) => recipe,
            Err(e) => {
                // Only parse into a generic Table on the error path so valid
                // recipes pay for a single TOML parse while preserving exact
                // version-first and recipe-name error diagnostics.
                if let Ok(table) = toml::from_str::<toml::Table>(&text) {
                    check_version_value(path, table.get("version"))?;
                    let name = table.get("name").and_then(|n| n.as_str());
                    let key = e.path().to_string();
                    let key = if key == "." { String::new() } else { key };
                    let line = e.inner().span().map(|s| line_of(s.start));
                    let (key, message) = unknown_key(key, e.inner().message());
                    let error = Error::new(path, key, message).at_line(line);
                    return Err(match name {
                        Some(name) => error.recipe(name),
                        None => error,
                    });
                }
                let key = e.path().to_string();
                let key = if key == "." { String::new() } else { key };
                let line = e.inner().span().map(|s| line_of(s.start));
                let (key, message) = unknown_key(key, e.inner().message());
                return Err(Error::new(path, key, message).at_line(line));
            }
        };
        if recipe.version != VERSION {
            return Err(Error::new(
                path,
                "version",
                format!(
                    "{} is not a version of this format; it is at {VERSION}",
                    recipe.version
                ),
            ));
        }
        recipe.file = path.to_path_buf();
        recipe.check()?;
        Ok(recipe)
    }

    fn error(&self, key: impl Into<String>, message: impl Into<String>) -> Error {
        Error::new(&self.file, key, message).recipe(&self.name)
    }

    /// Every stage port names a stage; every default has its type.
    fn check(&self) -> Result<(), Error> {
        if self.stages.is_empty() {
            return Err(self.error("stages", "a recipe needs at least one stage"));
        }
        for (i, c) in self.connects.iter().enumerate() {
            if c.from.ports().is_empty() {
                return Err(self.error(
                    format!("connects[{i}].from"),
                    "an empty list; name the stage ports that feed the fan-in",
                ));
            }
            for from in c.from.ports() {
                self.check_port(|| format!("connects[{i}].from"), from)?;
            }
            self.check_port(|| format!("connects[{i}].to"), &c.to)?;
        }
        for (name, targets) in &self.inputs {
            for target in targets {
                self.check_port(|| format!("inputs.{name}"), target)?;
            }
        }
        for (name, target) in &self.outputs {
            self.check_port(|| format!("outputs.{name}"), target)?;
        }
        for (name, p) in &self.parameters {
            for target in &p.sets {
                self.check_port(|| format!("parameters.{name}.sets"), target)?;
            }
            if let Some(default) = &p.default {
                if p.kind == ParamType::File {
                    return Err(self.error(
                        format!("parameters.{name}.default"),
                        "a file parameter has no default: unset, the ports it sets are left unconnected",
                    ));
                }
                p.kind
                    .check(default)
                    .map_err(|e| self.error(format!("parameters.{name}.default"), e))?;
            }
        }
        for at in self.consts.keys() {
            self.check_port(|| format!("consts.{at}"), at)?;
        }
        Ok(())
    }

    /// Validates `stage.port` against the stages without allocating on the happy path.
    fn check_port<'a>(
        &self,
        make_key: impl FnOnce() -> String,
        text: &'a str,
    ) -> Result<(&'a str, &'a str), Error> {
        let Some((stage, port)) = text.split_once('.') else {
            return Err(self.error(make_key(), format!("{text:?} is not `stage.port`")));
        };
        if !self.stages.contains_key(stage) {
            let known: Vec<&str> = self.stages.keys().map(String::as_str).collect();
            return Err(self.error(
                make_key(),
                format!("no stage {stage:?}; the stages are {}", known.join(", ")),
            ));
        }
        Ok((stage, port))
    }

    /// `stage.port`, checked against the stages.
    fn port_with(
        &self,
        make_key: impl FnOnce() -> String,
        text: &str,
    ) -> Result<StagePortDoc, Error> {
        let (stage, port) = self.check_port(make_key, text)?;
        Ok(StagePortDoc {
            stage: stage.to_string(),
            port: port.to_string(),
        })
    }
}

fn check_version_value(path: &Path, version: Option<&toml::Value>) -> Result<(), Error> {
    match version {
        Some(toml::Value::Integer(VERSION)) => Ok(()),
        None => Err(Error::new(
            path,
            "version",
            format!("missing; write `version = {VERSION}`"),
        )),
        Some(other) => Err(Error::new(
            path,
            "version",
            format!("{other} is not a version of this format; it is at {VERSION}"),
        )),
    }
}

pub(crate) fn check_settings(
    recipe: &Recipe,
    values: &toml::Table,
    from: &Path,
) -> Result<(), Error> {
    let param_error = |name: &str, message: String| {
        Error::new(from, format!("parameters.{name}"), message).recipe(&recipe.name)
    };
    for name in values.keys() {
        if !recipe.parameters.contains_key(name) {
            let known: Vec<&str> = recipe.parameters.keys().map(String::as_str).collect();
            let hint = closest(name, &known)
                .map(|near| format!("; did you mean {near}?"))
                .unwrap_or_else(|| {
                    if known.is_empty() {
                        "; it takes none".to_string()
                    } else {
                        format!("; it takes {}", known.join(", "))
                    }
                });
            return Err(param_error(
                name,
                format!("not a parameter of this recipe{hint}"),
            ));
        }
    }
    for (name, value) in values {
        recipe.parameters[name]
            .kind
            .check(value)
            .map_err(|e| param_error(name, e))?;
    }
    Ok(())
}

pub(crate) fn group(recipe: &Recipe, values: &toml::Table, from: &Path) -> Result<GroupDoc, Error> {
    let param_error = |name: &str, message: String| {
        Error::new(from, format!("parameters.{name}"), message).recipe(&recipe.name)
    };
    check_settings(recipe, values, from)?;
    let mut consts = Vec::with_capacity(recipe.consts.len() + recipe.parameters.len());
    for (at, value) in &recipe.consts {
        consts.push(StageConstDoc {
            at: recipe.port_with(|| format!("consts.{at}"), at)?,
            value: literal(value).map_err(|e| recipe.error(format!("consts.{at}"), e))?,
        });
    }
    for (name, p) in &recipe.parameters {
        // A file is not a constant: the graph feeds it to its ports.
        if p.kind == ParamType::File {
            continue;
        }
        let lit = match (values.get(name), &p.default) {
            (Some(value), _) => p.kind.lit(value).map_err(|e| param_error(name, e))?,
            (None, Some(default)) => p
                .kind
                .lit(default)
                .map_err(|e| recipe.error(format!("parameters.{name}.default"), e))?,
            (None, None) => {
                return Err(param_error(
                    name,
                    format!("missing; it has no default and wants {}", p.kind),
                ));
            }
        };
        for target in &p.sets {
            consts.push(StageConstDoc {
                at: recipe.port_with(|| format!("parameters.{name}.sets"), target)?,
                value: lit.clone(),
            });
        }
    }
    let mut connects = Vec::with_capacity(recipe.connects.len());
    for (i, c) in recipe.connects.iter().enumerate() {
        let to = recipe.port_with(|| format!("connects[{i}].to"), &c.to)?;
        let fan_in = matches!(c.from, Sources::Many(_));
        for (n, from) in c.from.ports().iter().enumerate() {
            let from = recipe.port_with(|| format!("connects[{i}].from"), from)?;
            let to = if fan_in {
                StagePortDoc {
                    stage: to.stage.clone(),
                    port: format!("{}{n}", to.port),
                }
            } else {
                to.clone()
            };
            connects.push((from, to));
        }
    }
    let inputs = recipe
        .inputs
        .iter()
        .map(|(name, targets)| {
            let ports = targets
                .iter()
                .map(|t| recipe.port_with(|| format!("inputs.{name}"), t))
                .collect::<Result<_, _>>()?;
            Ok((name.clone(), ports))
        })
        .collect::<Result<_, Error>>()?;
    let outputs = recipe
        .outputs
        .iter()
        .map(|(name, t)| {
            Ok((
                name.clone(),
                recipe.port_with(|| format!("outputs.{name}"), t)?,
            ))
        })
        .collect::<Result<_, Error>>()?;
    Ok(GroupDoc {
        id: recipe.name.clone(),
        stages: recipe.stages.clone(),
        connects,
        inputs,
        outputs,
        consts,
        edge_policies: Default::default(),
        metadata: Default::default(),
    })
}

/// A fixed constant: any TOML value but a date or a table.
fn literal(value: &toml::Value) -> Result<daedalus::layers::graph::Lit, String> {
    use daedalus::layers::graph::Lit;
    Ok(match value {
        toml::Value::Boolean(v) => Lit::Bool(*v),
        toml::Value::Integer(v) => Lit::Int(*v),
        toml::Value::Float(v) => Lit::Float(*v),
        toml::Value::String(v) => Lit::Str(v.clone()),
        toml::Value::Array(items) => {
            Lit::List(items.iter().map(literal).collect::<Result<_, _>>()?)
        }
        _ => return Err("a constant is a bool, int, float, string or list".into()),
    })
}

/// The known name nearest `name`, when one is close.
/// A key a recipe does not have, said as the descriptions say it: `unknown
/// key`, with the key meant when one is close, else the keys there are.
/// Any other message is kept.
fn unknown_key(key: String, message: &str) -> (String, String) {
    let Some((field, rest)) = message
        .strip_prefix("unknown field `")
        .and_then(|rest| rest.split_once('`'))
    else {
        return (key, message.to_string());
    };
    let expected: Vec<&str> = rest.split('`').skip(1).step_by(2).collect();
    let key = if key.is_empty() {
        field.to_string()
    } else if key.ends_with(field) {
        key
    } else {
        format!("{key}.{field}")
    };
    let mut said = "unknown key".to_string();
    if let Some(near) = closest(field, &expected) {
        let full = match key.rsplit_once('.') {
            Some((parent, _)) => format!("{parent}.{near}"),
            None => near.to_string(),
        };
        said.push_str(&format!("; did you mean `{full}`?"));
    } else if !expected.is_empty() {
        said.push_str(&format!("; the keys here are {}", expected.join(", ")));
    }
    (key, said)
}

/// The one of `known` closest to `name`, when one is close: a few edits
/// away, for a typo.
pub fn closest<'a>(name: &str, known: &[&'a str]) -> Option<&'a str> {
    known
        .iter()
        .map(|k| (distance(name, k), *k))
        .filter(|(d, k)| *d <= 2.max(k.len() / 3))
        .min()
        .map(|(_, k)| k)
}

fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cur = row[j + 1];
            row[j + 1] = (prev + usize::from(ca != *cb)).min(row[j] + 1).min(cur + 1);
            prev = cur;
        }
    }
    row[b.len()]
}

/// Every recipe in a directory, by name.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Recipes {
    pub by_name: BTreeMap<String, Recipe>,
}

impl Recipes {
    /// Reads every `*.toml` file in `dir`. Two recipes with one name is an
    /// error naming both files.
    pub fn load_dir(dir: impl AsRef<Path>) -> Result<Self, Error> {
        let dir = dir.as_ref();
        let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
            .map_err(|e| Error::new(dir, "", format!("cannot read: {e}")))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "toml"))
            .collect();
        files.sort();
        let mut by_name: BTreeMap<String, Recipe> = BTreeMap::new();
        for file in files {
            let recipe = Recipe::read(&file)?;
            if let Some(first) = by_name.get(&recipe.name) {
                return Err(
                    recipe.error("name", format!("also the name of {}", first.file.display()))
                );
            }
            by_name.insert(recipe.name.clone(), recipe);
        }
        Ok(Self { by_name })
    }

    /// The recipe `name`, or an error naming the file that asked for it.
    pub fn get(&self, name: &str, asked_in: &Path) -> Result<&Recipe, Error> {
        self.by_name.get(name).ok_or_else(|| {
            let known: Vec<&str> = self.by_name.keys().map(String::as_str).collect();
            let hint = closest(name, &known)
                .map(|near| format!("; did you mean {near}?"))
                .unwrap_or_default();
            Error::new(asked_in, "recipe", format!("no recipe {name:?}{hint}"))
        })
    }
}
