//! Checking one description file on its own: its format, and every name
//! and file it refers to. Nothing is fetched, locked or run.

use crate::{Board, Component, Error, Product, board};
use std::path::Path;

/// What a description file is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Product,
    Board,
    Family,
    Component,
    /// A recipe: read by `gaia_recipe`, whose format it is.
    Recipe,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Product => "product",
            Self::Board => "board",
            Self::Family => "family",
            Self::Component => "component",
            Self::Recipe => "recipe",
        }
    }

    /// The kind named `text`, as `--kind` takes it.
    pub fn parse(text: &str) -> Option<Self> {
        [
            Self::Product,
            Self::Board,
            Self::Family,
            Self::Component,
            Self::Recipe,
        ]
        .into_iter()
        .find(|kind| kind.as_str() == text)
    }
}

/// Top-level keys only a board or a family has.
const BOARD_KEYS: [&str; 8] = [
    "extends",
    "target",
    "kernel",
    "bootloader",
    "firmware",
    "partitions",
    "disk",
    "flash",
];

/// The kind of the file at `path`, from its top-level keys:
///
/// - `images`, or `extends` naming a product: a product.
/// - `stages`: a recipe.
/// - a key only boards have (`target`, `kernel`, `partitions`, ...): a
///   board, or a family when it has no `name` and no `extends`.
/// - anything else: a component.
pub fn kind_of(path: &Path) -> Result<Kind, Error> {
    kind_at(path, 0)
}

/// [`kind_of`], `depth` files down a chain of `extends`. A chain longer than
/// any real one is taken as products: reading it names the cycle.
fn kind_at(path: &Path, depth: usize) -> Result<Kind, Error> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| Error::new(path, "", format!("cannot read: {error}")))?;
    let table: toml::Table =
        toml::from_str(&text).map_err(|error| Error::new(path, "", error.message().to_string()))?;
    let extends_a_product = || match table.get("extends").and_then(toml::Value::as_str) {
        Some(base) if depth < 32 => {
            let base = path.parent().unwrap_or(Path::new("")).join(base);
            base.is_file() && matches!(kind_at(&base, depth + 1), Ok(Kind::Product))
        }
        Some(_) => true,
        None => false,
    };
    Ok(if table.contains_key("images") || extends_a_product() {
        Kind::Product
    } else if table.contains_key("stages") {
        Kind::Recipe
    } else if BOARD_KEYS.iter().any(|key| table.contains_key(*key)) {
        if table.contains_key("name") || table.contains_key("extends") {
            Kind::Board
        } else {
            Kind::Family
        }
    } else {
        Kind::Component
    })
}

/// Checks the file at `path` as `kind`, or as the kind its keys give it.
///
/// - A product is read with the products it extends, and every board and
///   component file it names.
/// - A board is read with the family it extends.
/// - A family is checked alone: its keys, and the sources it names itself.
/// - A recipe is read as `gaia_recipe` reads it: its keys, and that every
///   port it names is a stage's. Which nodes its stages are is not checked
///   here: that needs the nodes, and planning has them.
///
/// The first error is returned: the file, the key, and the line when known.
pub fn validate(path: &Path, kind: Option<Kind>) -> Result<Kind, Error> {
    let kind = match kind {
        Some(kind) => kind,
        None => kind_of(path)?,
    };
    match kind {
        Kind::Product => Product::load(path).map(|_| ())?,
        Kind::Board => Board::read(path).map(|_| ())?,
        Kind::Family => board::check_family(path)?,
        Kind::Component => Component::read(path).map(|_| ())?,
        Kind::Recipe => gaia_recipe::Recipe::read(path)
            .map(|_| ())
            .map_err(Error::from_recipe)?,
    }
    Ok(kind)
}
