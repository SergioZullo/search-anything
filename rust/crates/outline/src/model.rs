//! What [`crate::outline`] gives back. All of it is plain data with serde, so it can be stored per content hash.

use serde::{Deserialize, Serialize};

/// A language the reader knows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    /// C#.
    CSharp,
    /// TypeScript, without markup.
    TypeScript,
    /// TypeScript with JSX.
    Tsx,
    /// JavaScript (the grammar reads JSX too).
    JavaScript,
    /// JavaScript with JSX, the same grammar as [`Language::JavaScript`].
    Jsx,
    /// Python.
    Python,
    /// Rust.
    Rust,
}

impl Language {
    /// The language of a file name, by its extension in any letter case. Razor (`.cshtml`, `.razor`) is not read: see
    /// the crate documentation.
    pub fn of(file_name: &str) -> Option<Language> {
        let (_, extension) = file_name.rsplit_once('.')?;
        Some(match extension.to_ascii_lowercase().as_str() {
            "cs" | "csx" => Language::CSharp,
            "ts" | "mts" | "cts" => Language::TypeScript,
            "tsx" => Language::Tsx,
            "js" | "mjs" | "cjs" => Language::JavaScript,
            "jsx" => Language::Jsx,
            "py" | "pyi" => Language::Python,
            "rs" => Language::Rust,
            _ => return None,
        })
    }

    /// Its name for people.
    pub fn name(self) -> &'static str {
        match self {
            Language::CSharp => "C#",
            Language::TypeScript => "TypeScript",
            Language::Tsx => "TSX",
            Language::JavaScript => "JavaScript",
            Language::Jsx => "JSX",
            Language::Python => "Python",
            Language::Rust => "Rust",
        }
    }
}

/// What a symbol is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A namespace (C#, TypeScript `namespace` and `declare module`).
    Namespace,
    /// A Rust `mod`.
    Module,
    /// A class.
    Class,
    /// A struct (also a Rust `union`, which has the modifier `union`).
    Struct,
    /// An interface.
    Interface,
    /// A Rust trait.
    Trait,
    /// A Rust `impl` block; its name is the type, its bases the trait.
    Impl,
    /// An enum.
    Enum,
    /// One member of an enum.
    EnumMember,
    /// A C# record (`record struct` has the modifier `struct`).
    Record,
    /// A C# delegate.
    Delegate,
    /// A method: a function that belongs to a type.
    Method,
    /// A constructor.
    Constructor,
    /// A C# finalizer.
    Destructor,
    /// A property (also TypeScript `get` and `set`).
    Property,
    /// A C# indexer, named `this`.
    Indexer,
    /// A C# event.
    Event,
    /// A C# operator or conversion operator.
    Operator,
    /// A field that is const or static readonly.
    Field,
    /// A constant: C# const, Rust const and static, an exported TypeScript object.
    Constant,
    /// A function that is not in a type.
    Function,
    /// A React component: a function with a capital letter that returns markup.
    Component,
    /// A function inside a method or another function (C#).
    LocalFunction,
    /// The statements at the top of a C# file, taken as one symbol.
    TopLevel,
    /// A type alias.
    TypeAlias,
    /// A Rust `macro_rules!`.
    Macro,
    /// A C# `#region` to its `#endregion`. Members inside it have the type as parent, not the region.
    Region,
}

impl Kind {
    /// Its name as it is stored and shown, in lower case with spaces: "enum member".
    pub fn name(self) -> &'static str {
        match self {
            Kind::Namespace => "namespace",
            Kind::Module => "module",
            Kind::Class => "class",
            Kind::Struct => "struct",
            Kind::Interface => "interface",
            Kind::Trait => "trait",
            Kind::Impl => "impl",
            Kind::Enum => "enum",
            Kind::EnumMember => "enum member",
            Kind::Record => "record",
            Kind::Delegate => "delegate",
            Kind::Method => "method",
            Kind::Constructor => "constructor",
            Kind::Destructor => "destructor",
            Kind::Property => "property",
            Kind::Indexer => "indexer",
            Kind::Event => "event",
            Kind::Operator => "operator",
            Kind::Field => "field",
            Kind::Constant => "constant",
            Kind::Function => "function",
            Kind::Component => "component",
            Kind::LocalFunction => "local function",
            Kind::TopLevel => "top-level statements",
            Kind::TypeAlias => "type alias",
            Kind::Macro => "macro",
            Kind::Region => "region",
        }
    }
}

/// One thing the file declares. Lines count from 1 as the engine counts them: a line ends at `\n`, a `\r` before it
/// goes with it, a lone `\r` is not a line end, and a leading byte order mark is not text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Symbol {
    /// What it is.
    pub kind: Kind,
    /// Its own name as written: `Cancel`, `IPriced<T>.Price` for an explicit interface implementation, `this`,
    /// `operator +`. Without generic parameters, which are in the signature.
    pub name: String,
    /// Its name with those of everything it is inside, joined by dots: `Acme.Orders.OrderService.Cancel`.
    pub qualified_name: String,
    /// Index in [`Outline::symbols`] of what it is inside, always smaller than its own.
    pub parent: Option<u32>,
    /// Its head as written, on one line, without attributes and without the body.
    pub signature: String,
    /// Base types, implemented interfaces, a Rust impl's trait.
    pub bases: Vec<String>,
    /// Attributes (C#, Rust) or decorators (TypeScript, Python), one each, as written, without the brackets or `@`.
    pub attributes: Vec<String>,
    /// `public`, `static`, `async`, `partial`, `export`, `pub` and the like, in the order written.
    pub modifiers: Vec<String>,
    /// Its doc comment as plain text, or the plain comment right above it when there is none.
    pub doc: String,
    /// First line, counting its attributes and decorators but not its doc comment.
    pub first_line: u32,
    /// Last line.
    pub last_line: u32,
    /// The line its body begins on (the `{` or the `=>`), if it has one.
    pub body_first_line: Option<u32>,
}

/// Why an outline is not all of the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Incomplete {
    /// The text was longer than the limit and was read as far as the last line end before it.
    TextTooLong,
    /// More symbols than the limit; the rest are left out.
    TooManySymbols,
    /// Declarations nested deeper than the limit, or syntax deeper than the walk goes; what is inside is left out.
    TooDeep,
    /// Parsing took longer than the limit. Nothing was found.
    ParseTimeout,
    /// Reading the tree took longer than the limit; what was found so far is given.
    WalkTimeout,
    /// The caller asked to stop.
    Cancelled,
    /// The parser could not be set up or gave no tree, for a reason that is not the clock or the caller.
    NoParser,
}

/// What a code file is made of.
///
/// The same text gives the same bytes every time unless `why` is [`Incomplete::ParseTimeout`],
/// [`Incomplete::WalkTimeout`] or [`Incomplete::Cancelled`]: those depend on the clock or the caller, so an outline
/// with one of them must not be stored under the file's content hash.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outline {
    /// In the order they start in the file; a symbol comes after its parent.
    pub symbols: Vec<Symbol>,
    /// What the file imports: `using` namespaces, module paths, `use` paths. At most [`crate::limits::MAX_IMPORTS`].
    pub imports: Vec<String>,
    /// Whether all of the file was read. A file with syntax errors is still complete.
    pub complete: bool,
    /// Why not, when it is not.
    pub why: Option<Incomplete>,
    /// How many places the parser could not make sense of (error and missing nodes; the ones inside an error are not
    /// counted again).
    pub errors: u32,
    /// How many bytes of the text those places cover.
    pub error_bytes: u32,
    /// Lines in the text that was read, as the engine counts them.
    pub lines: u32,
}
