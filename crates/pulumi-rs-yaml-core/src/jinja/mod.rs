// Author: spicyzhug@gmail.com
// Copyright: lituus-io, all rights reserved

//! Jinja2 template pre-processing with GAT-based architecture.
//!
//! This module provides a `TemplatePreprocessor` trait with two implementations:
//! - `NoopPreprocessor`: zero-cost passthrough (returns `&'src str`)
//! - `JinjaPreprocessor`: renders Jinja2 syntax via `minijinja`, returning
//!   `Cow::Borrowed` when no Jinja syntax is detected (zero-copy fast path)

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

mod arith;
mod compat;
mod containers;
mod dates;
mod limits;
mod methods;
mod prepass;

pub use limits::{JinjaLimits, RenderStats, LIMITS_ENV, MAX_RECURSION};
pub use methods::method_names;

// ---------------------------------------------------------------------------
// GAT-based trait (B.1)
// ---------------------------------------------------------------------------

/// GAT-based trait for template preprocessors.
/// The associated types carry the source lifetime, enabling zero-copy passthrough.
pub trait TemplatePreprocessor {
    /// The output type. For NoopPreprocessor: `&'src str`. For Jinja: `Cow<'src, str>`.
    type Output<'src>: AsRef<str>
    where
        Self: 'src;
    /// The error type.
    type Err<'src>: fmt::Display
    where
        Self: 'src;

    fn preprocess<'src>(
        &self,
        source: &'src str,
        filename: &str,
    ) -> Result<Self::Output<'src>, Self::Err<'src>>;
}

/// True zero-cost passthrough. Returns a reference to the input (no allocation).
pub struct NoopPreprocessor;

impl TemplatePreprocessor for NoopPreprocessor {
    type Output<'src> = &'src str;
    type Err<'src> = std::convert::Infallible;

    fn preprocess<'src>(
        &self,
        source: &'src str,
        _filename: &str,
    ) -> Result<&'src str, std::convert::Infallible> {
        Ok(source)
    }
}

// ---------------------------------------------------------------------------
// Rich Error Types (B.2)
// ---------------------------------------------------------------------------

/// Classification of pre-processing errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderErrorKind {
    JinjaSyntax,
    JinjaUndefinedVariable,
    JinjaFilterError,
    JinjaTypeError,
    /// An `{% include %}` or `{% import %}` the loader could not or would not
    /// serve: the file is absent from both roots, or it was refused — by
    /// extension, as an absolute path, or because it resolves outside the
    /// sandbox. The message says which.
    JinjaTemplateNotFound,
    YamlSyntax,
    YamlIndentation,
    YamlDuplicateKey,
    /// A provider-templated block scalar whose extent could not be determined
    /// with certainty. Refusing is deliberate: silently altering a model's SQL
    /// is worse than declining the file.
    ProviderScope,
    /// The render executed more instructions than [`JinjaLimits::fuel`].
    FuelExhausted,
    /// Macro or include nesting went deeper than [`JinjaLimits::recursion`].
    RecursionLimit,
    /// The output grew past [`JinjaLimits::output_bytes`].
    OutputTooLarge,
    /// Templates include or import each other in a cycle.
    IncludeCycle,
    /// A `range()` call asked for more than [`JinjaLimits::range`] elements.
    RangeTooLarge,
}

/// Rich diagnostic from template pre-processing.
///
/// `source_line` and `expression` are zero-copy slices of the original
/// source. `column` and `end_column` are 1-based and bound the failing
/// expression on that line — `expression` is exactly
/// `source_line[column - 1..end_column - 1]` — or both are `0` and
/// `expression` is empty when the engine could not say where on the line
/// the fault lies.
pub struct RenderDiagnostic<'src> {
    pub kind: RenderErrorKind,
    pub line: u32,
    pub column: u32,
    pub end_column: u32,
    pub source_line: &'src str,
    pub expression: &'src str,
    pub message: String,
    pub suggestion: Option<&'static str>,
    /// Where the fault actually lies when it arose inside an included or
    /// imported template. The fields above then point at the `{% include %}`
    /// in this file; this names the other file, its line and column, and
    /// the chain of includes between the two. Boxed: rare, and kept off the
    /// size of every diagnostic.
    pub origin: Option<Box<IncludeOrigin>>,
}

/// One step of an include chain: a file, and the line in it that led on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncludeStep {
    pub file: String,
    pub line: u32,
}

/// The place inside an included template where a render fault arose.
///
/// Owned, unlike the rest of a diagnostic: the text is the included file's,
/// which the caller never held. `column`/`end_column` follow the same
/// convention as [`RenderDiagnostic`]'s -- 1-based, or both `0` with an empty
/// `expression` when the engine could not say where on the line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncludeOrigin {
    pub file: String,
    pub line: u32,
    pub column: u32,
    pub end_column: u32,
    pub source_line: String,
    pub expression: String,
    /// From the file being rendered to the one that failed, each with the
    /// line of the include (or, last, of the fault).
    pub chain: Vec<IncludeStep>,
}

impl fmt::Display for RenderDiagnostic<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl fmt::Debug for RenderDiagnostic<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RenderDiagnostic")
            .field("kind", &self.kind)
            .field("line", &self.line)
            .field("column", &self.column)
            .field("end_column", &self.end_column)
            .field("expression", &self.expression)
            .field("message", &self.message)
            .field("suggestion", &self.suggestion)
            .field("origin", &self.origin)
            .finish()
    }
}

impl RenderDiagnostic<'_> {
    /// Formats as a rich error message with context for stderr output.
    ///
    /// `file:line:column: error: message`, then the source line under a
    /// gutter, then — when the column is known — a caret row under the
    /// failing expression, then the suggestion. The caret is measured in
    /// characters of the source line, not bytes, so it lands under the
    /// token whatever precedes it.
    pub fn format_rich(&self, filename: &str) -> String {
        let mut out = format!(
            "{}:{}:{}: error: {}",
            filename, self.line, self.column, self.message
        );
        excerpt(
            &mut out,
            self.line,
            self.column,
            self.source_line,
            self.expression,
        );
        if let Some(origin) = &self.origin {
            out.push_str(&format!(
                "\n  --> in {}:{}:{}",
                origin.file, origin.line, origin.column
            ));
            excerpt(
                &mut out,
                origin.line,
                origin.column,
                &origin.source_line,
                &origin.expression,
            );
            let chain: Vec<String> = origin
                .chain
                .iter()
                .map(|s| format!("{}:{}", s.file, s.line))
                .collect();
            out.push_str(&format!("\n  include chain: {}", chain.join(" -> ")));
        }
        if let Some(suggestion) = self.suggestion {
            out.push_str(&format!("\n  suggestion: {}", suggestion));
        }
        out
    }

    /// Removes every secret value from what this diagnostic would print.
    ///
    /// The message is rewritten in place. A source line is borrowed and
    /// cannot be, so a line holding a secret is dropped, with its column and
    /// expression -- the location survives, the value does not.
    pub fn redact(&mut self, secrets: &[&str]) {
        let secrets: Vec<&str> = secrets.iter().copied().filter(|s| !s.is_empty()).collect();
        if secrets.is_empty() {
            return;
        }
        let scrub = |text: &str| redact_secrets(text, &secrets).into_owned();
        if secrets.iter().any(|s| self.message.contains(s)) {
            self.message = scrub(&self.message);
        }
        if secrets
            .iter()
            .any(|s| self.source_line.contains(s) || self.expression.contains(s))
        {
            self.source_line = "";
            self.expression = "";
            self.column = 0;
            self.end_column = 0;
        }
        if let Some(origin) = &mut self.origin {
            origin.source_line = scrub(&origin.source_line);
            origin.expression = scrub(&origin.expression);
        }
    }
}

/// `text` with every non-empty secret value replaced by `[secret]`;
/// borrowed when there is nothing to replace.
///
/// For error text that may quote rendered output: a config value marked
/// secret can be interpolated into a line the YAML gate then rejects, and
/// that line is what an error excerpt shows.
pub fn redact_secrets<'t>(text: &'t str, secrets: &[&str]) -> Cow<'t, str> {
    let mut out = Cow::Borrowed(text);
    for secret in secrets.iter().filter(|s| !s.is_empty()) {
        if out.contains(secret) {
            out = Cow::Owned(out.replace(secret, "[secret]"));
        }
    }
    out
}

/// The source line under a gutter and, when the column is known, a caret
/// row under the failing expression -- measured in characters, not bytes, so
/// it lands under the token whatever precedes it.
fn excerpt(out: &mut String, line: u32, column: u32, source_line: &str, expression: &str) {
    if source_line.is_empty() {
        return;
    }
    let gutter = format!("  {} | ", line);
    out.push('\n');
    out.push_str(&gutter);
    out.push_str(source_line);
    if column > 0 {
        let byte_col = (column - 1) as usize;
        let pad = source_line
            .get(..byte_col)
            .map_or(byte_col, |prefix| prefix.chars().count());
        let width = expression.chars().count().max(1);
        out.push('\n');
        out.push_str(&" ".repeat(gutter.len() - 2));
        out.push_str("| ");
        out.push_str(&" ".repeat(pad));
        out.push_str(&"^".repeat(width));
    }
}

/// Why the template loader declined a name. Built on the failure path only,
/// carried to the render error as the detail of a `BadInclude` — the one
/// kind the VM returns verbatim, where a `TemplateNotFound` from a loader is
/// folded into its own generic message and the reason would be lost.
///
/// A file that is simply absent is not a refusal: the loader answers
/// `Ok(None)` for that, so `{% include "x" ignore missing %}` keeps its
/// meaning, and the VM's `TemplateNotFound` names the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IncludeRefusal {
    /// Absolute paths are never served, wherever they point.
    AbsolutePath { name: String },
    /// A name holding a NUL or another control character: no file in a
    /// project is named that way, and the platform would cut or reject it.
    BadName { name: String },
    /// A candidate exists but canonicalizes outside both roots.
    EscapesSandbox { name: String },
    /// The file is inside the tree but is not UTF-8 text.
    NotText { name: String },
    /// The file is inside the tree but larger than [`MAX_INCLUDE_BYTES`].
    TooLarge { name: String },
}

/// The most an include inlines: the same bound the SQL lineage reader puts
/// on one statement, because both are "the text a stack keeps beside
/// itself". Decided from the file's size before it is read, so an oversized
/// file costs one `stat` and no allocation.
pub const MAX_INCLUDE_BYTES: u64 = 1024 * 1024;

impl IncludeRefusal {
    /// The stable tag inside the detail text, which is what a classifier
    /// reads back — one spelling here, one reader there.
    pub const PREFIX: &'static str = "include refused";
    pub const TAG_ABSOLUTE: &'static str = "[absolute]";
    pub const TAG_BAD_NAME: &'static str = "[bad name]";
    pub const TAG_ESCAPE: &'static str = "[escape]";
    pub const TAG_BINARY: &'static str = "[binary]";
    pub const TAG_TOO_LARGE: &'static str = "[too large]";

    fn tag(&self) -> &'static str {
        match self {
            Self::AbsolutePath { .. } => Self::TAG_ABSOLUTE,
            Self::BadName { .. } => Self::TAG_BAD_NAME,
            Self::EscapesSandbox { .. } => Self::TAG_ESCAPE,
            Self::NotText { .. } => Self::TAG_BINARY,
            Self::TooLarge { .. } => Self::TAG_TOO_LARGE,
        }
    }

    /// The remedy for each refusal, static because there is one per cause.
    pub fn suggestion_for(detail: &str) -> Option<&'static str> {
        if !detail.starts_with(Self::PREFIX) {
            return None;
        }
        if detail.contains(Self::TAG_ABSOLUTE) {
            Some("use a path relative to the stack directory or the render root")
        } else if detail.contains(Self::TAG_BAD_NAME) {
            Some("an include name cannot hold a NUL or a control character")
        } else if detail.contains(Self::TAG_ESCAPE) {
            Some(
                "the file resolves outside both the stack directory and the \
                 render root, so it is not served; move it inside the tree \
                 the render root contains",
            )
        } else if detail.contains(Self::TAG_BINARY) {
            Some(
                "an include inlines text, and this file is not UTF-8; keep the \
                 value as text, or read the file at deploy time with fn::readFile",
            )
        } else if detail.contains(Self::TAG_TOO_LARGE) {
            Some(
                "the file is over 1 MiB, the most an include inlines; keep large \
                 data beside the stack and read it at deploy time with \
                 fn::readFile, or split it",
            )
        } else {
            None
        }
    }
}

impl fmt::Display for IncludeRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::AbsolutePath { name }
            | Self::BadName { name }
            | Self::EscapesSandbox { name }
            | Self::NotText { name }
            | Self::TooLarge { name } => name,
        };
        write!(f, "{} {}: {:?}", Self::PREFIX, self.tag(), name)
    }
}

// ---------------------------------------------------------------------------
// Heuristic Suggestion Engine (B.3)
// ---------------------------------------------------------------------------

/// Classifies a minijinja error and returns a (kind, suggestion) pair.
/// The error chain from the outermost failure -- the `{% include %}` or
/// `{% import %}` in the file being rendered -- down to the root cause in
/// whichever template it arose. A failure inside an include reaches the
/// caller wrapped as `error in "<name>"` with the cause as its source; the
/// cause, not the wrapper, says what went wrong.
pub(crate) fn error_chain(err: &minijinja::Error) -> Vec<&minijinja::Error> {
    let mut chain = vec![err];
    let mut cur = err;
    while let Some(next) =
        std::error::Error::source(cur).and_then(|s| s.downcast_ref::<minijinja::Error>())
    {
        chain.push(next);
        cur = next;
    }
    chain
}

/// The templates an include chain passes through, outermost first, read
/// from the `error in "<name>"` wrappers the engine puts round a failure
/// inside an include.
fn included_names<'e>(chain: &[&'e minijinja::Error]) -> Vec<&'e str> {
    chain
        .iter()
        .filter(|e| e.kind() == minijinja::ErrorKind::BadInclude)
        .filter_map(|e| e.detail()?.strip_prefix("error in \"")?.strip_suffix('"'))
        .collect()
}

/// Whether a chain passes through the same template twice: the include
/// cycle that recursion exhaustion is the symptom of.
fn chain_repeats(chain: &[&minijinja::Error]) -> bool {
    let names = included_names(chain);
    names
        .iter()
        .enumerate()
        .any(|(i, n)| names[..i].contains(n))
}

/// Classifies a minijinja error -- by its root cause, through any include
/// wrappers -- and returns a (kind, suggestion) pair.
fn classify_jinja_error(err: &minijinja::Error) -> (RenderErrorKind, Option<&'static str>) {
    let chain = error_chain(err);
    let root = chain.last().copied().unwrap_or(err);
    let detail = root.detail().unwrap_or("");
    // Every readFile failure starts with its tag. Anchored, as the tags
    // below are: a refused include quotes the name it was given, and a name
    // may contain any text, the tag included.
    if detail.starts_with("readFile:") {
        return (
            RenderErrorKind::JinjaFilterError,
            Some("Check the file path. Relative paths are resolved from the project directory."),
        );
    }
    if detail.starts_with(prepass::NAMESPACE_TAG) {
        return (RenderErrorKind::JinjaTypeError, Some(NAMESPACE_SUGGESTION));
    }
    if detail.starts_with(containers::HOLDS_ITSELF_TAG) {
        return (
            RenderErrorKind::JinjaTypeError,
            Some(HOLDS_ITSELF_SUGGESTION),
        );
    }
    if detail.starts_with(OUTPUT_TAG) {
        return (RenderErrorKind::OutputTooLarge, Some(OUTPUT_SUGGESTION));
    }
    if detail.starts_with(limits::RANGE_TAG) || detail.starts_with(limits::LIST_TAG) {
        return (RenderErrorKind::RangeTooLarge, Some(RANGE_SUGGESTION));
    }
    if detail.starts_with("recursion limit exceeded") {
        return if chain_repeats(&chain) {
            (RenderErrorKind::IncludeCycle, Some(CYCLE_SUGGESTION))
        } else {
            (RenderErrorKind::RecursionLimit, Some(RECURSION_SUGGESTION))
        };
    }
    use minijinja::ErrorKind as K;
    match root.kind() {
        K::OutOfFuel => (RenderErrorKind::FuelExhausted, Some(FUEL_SUGGESTION)),
        // The only writer a render has is the capped one.
        K::WriteFailure => (RenderErrorKind::OutputTooLarge, Some(OUTPUT_SUGGESTION)),
        K::UndefinedError | K::UnknownFunction => (
            RenderErrorKind::JinjaUndefinedVariable,
            Some("Check variable name. Available context: config.*, pulumi_*, env.*"),
        ),
        K::TemplateNotFound => (
            RenderErrorKind::JinjaTemplateNotFound,
            Some(
                "the include was looked for relative to the stack directory and \
                 the render root; check the path, and that the file is in the tree",
            ),
        ),
        K::BadInclude if detail.starts_with(IncludeRefusal::PREFIX) => (
            RenderErrorKind::JinjaTemplateNotFound,
            IncludeRefusal::suggestion_for(detail),
        ),
        K::SyntaxError | K::UnknownBlock | K::BadEscape => (
            RenderErrorKind::JinjaSyntax,
            Some("Check Jinja syntax: {{ var }}, {% block %}, {# comment #}"),
        ),
        // Jinja2 rejects these when it compiles the template.
        K::UnknownFilter | K::UnknownTest => (
            RenderErrorKind::JinjaSyntax,
            Some("Check the name: JINJA.md lists every filter and test"),
        ),
        K::InvalidOperation => (
            RenderErrorKind::JinjaFilterError,
            Some("Check filter arguments and types"),
        ),
        K::TooManyArguments
        | K::MissingArgument
        | K::UnknownMethod
        | K::CannotUnpack
        | K::NonKey
        | K::NonPrimitive
        | K::BadSerialization => (
            RenderErrorKind::JinjaTypeError,
            Some("Check the arguments, and the type of the value they apply to"),
        ),
        _ => (RenderErrorKind::JinjaSyntax, None),
    }
}

/// Classifies a serde_yaml error on rendered output and suggests fixes.
fn classify_yaml_error(msg: &str, line_content: &str) -> (RenderErrorKind, Option<&'static str>) {
    if msg.contains("mapping values are not allowed") {
        (
            RenderErrorKind::YamlSyntax,
            Some("Add a space after ':' — YAML requires 'key: value' not 'key:value'"),
        )
    } else if msg.contains("block sequence entries are not allowed") {
        (
            RenderErrorKind::YamlIndentation,
            Some("Check indentation — list items may need more or fewer spaces"),
        )
    } else if msg.contains("found duplicate key") || msg.contains("duplicate entry with key") {
        (
            RenderErrorKind::YamlDuplicateKey,
            Some("A Jinja loop may have generated duplicate resource names — use {{ loop.index }}"),
        )
    } else if line_content.contains("{{") && line_content.contains("}}") {
        (
            RenderErrorKind::YamlSyntax,
            Some("Jinja output may need quoting — try wrapping in quotes: \"{{ value }}\""),
        )
    } else {
        (RenderErrorKind::YamlSyntax, None)
    }
}

// ---------------------------------------------------------------------------
// Zero-Copy Jinja Context (B.4)
// ---------------------------------------------------------------------------

/// How a render treats a name it cannot resolve.
///
/// There is one rule: **every render is strict**. A name that does not
/// resolve is an error naming it, never an empty string -- an empty bucket
/// name or region rendered silently into a program is a deploy that does the
/// wrong thing, where an error is a deploy that does nothing. Jinja2's
/// default lenient `Undefined` is therefore not offered.
///
/// - `Strict` (default): every `{{ expr }}` must resolve or the render fails.
/// - `Passthrough`: for text addressed to another Jinja engine (dbt models):
///   expressions whose root is NOT a name this runtime defines are wrapped in
///   `{% raw %}` before rendering and come out verbatim, so `{{ ref('m') }}`
///   reaches dbt untouched. The render itself is still strict: a typo in a
///   name this runtime does define (`config.regoin`) is still an error.
///
/// `validate_jinja_syntax` compiles without rendering, so no mode applies
/// there: nothing is evaluated, and an undefined name cannot be seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UndefinedMode {
    #[default]
    Strict,
    Passthrough,
}

/// Selects the mode for the language host: `strict` or `passthrough`.
pub const UNDEFINED_ENV: &str = "PULUMI_YAML_JINJA_UNDEFINED";

impl UndefinedMode {
    /// The mode named by a value of [`UNDEFINED_ENV`]. Unset or empty is
    /// `Strict`; any value other than `strict` or `passthrough` is an error
    /// naming it -- a misspelt mode must not silently become another.
    pub fn from_env_value(value: Option<&str>) -> Result<Self, String> {
        match value {
            None | Some("") | Some("strict") => Ok(Self::Strict),
            Some("passthrough") => Ok(Self::Passthrough),
            Some(other) => Err(format!(
                "{}={:?}: expected \"strict\" or \"passthrough\"",
                UNDEFINED_ENV, other
            )),
        }
    }

    /// [`from_env_value`](Self::from_env_value) on this process's environment.
    pub fn from_env() -> Result<Self, String> {
        match std::env::var(UNDEFINED_ENV) {
            Ok(v) => Self::from_env_value(Some(&v)),
            Err(std::env::VarError::NotPresent) => Ok(Self::Strict),
            Err(std::env::VarError::NotUnicode(_)) => {
                Err(format!("{} is not valid UTF-8", UNDEFINED_ENV))
            }
        }
    }
}

/// Jinja rendering context. Borrows ALL data — no cloning, no Arc.
pub struct JinjaContext<'cfg> {
    pub project_name: &'cfg str,
    pub stack_name: &'cfg str,
    pub cwd: &'cfg str,
    pub organization: &'cfg str,
    pub root_directory: &'cfg str,
    pub config: &'cfg HashMap<String, String>,
    pub project_dir: &'cfg str,
    pub undefined: UndefinedMode,
    /// Packages whose block scalars this runtime must not render, from
    /// `runtime.options.providerTemplatedPackages`.
    ///
    /// A dbt model's SQL is addressed to the provider, not to us, and it uses
    /// the same delimiters we do. Listing the package scopes it out by where it
    /// sits rather than by what it says. Empty — the default — leaves rendering
    /// exactly as it has always been.
    pub provider_templated_packages: &'cfg [&'cfg str],
    /// Extra context variables passed through from the caller.
    /// Inserted into the Jinja context BEFORE built-in keys, so built-ins
    /// always win on collision (prevents override attacks).
    pub extra: &'cfg HashMap<String, String>,
    /// Bounds on the render's time, depth and output; see [`JinjaLimits`].
    pub limits: JinjaLimits,
}

/// Builds a minijinja context Value from borrowed references.
/// This is the ONLY allocation boundary — minijinja requires owned values internally.
///
/// Extras are inserted FIRST, then built-in keys overwrite them.
/// This prevents extra vars from overriding built-in Pulumi context.
fn build_minijinja_context(ctx: &JinjaContext<'_>) -> minijinja::Value {
    let mut map = std::collections::BTreeMap::<String, minijinja::Value>::new();

    // Insert extras first (built-ins will overwrite on collision)
    for (k, v) in ctx.extra {
        map.insert(k.clone(), minijinja::Value::from(v.as_str()));
    }

    // Built-in keys always win
    map.insert(
        "pulumi_project".into(),
        minijinja::Value::from(ctx.project_name),
    );
    map.insert(
        "pulumi_stack".into(),
        minijinja::Value::from(ctx.stack_name),
    );
    map.insert("pulumi_cwd".into(), minijinja::Value::from(ctx.cwd));
    map.insert(
        "pulumi_organization".into(),
        minijinja::Value::from(ctx.organization),
    );
    map.insert(
        "pulumi_root_directory".into(),
        minijinja::Value::from(ctx.root_directory),
    );
    map.insert("config".into(), build_config_value(ctx.config));
    map.insert("env".into(), build_env_value());

    minijinja::Value::from_serialize(&map)
}

fn build_config_value(config: &HashMap<String, String>) -> minijinja::Value {
    let map: std::collections::BTreeMap<String, minijinja::Value> = config
        .iter()
        .map(|(k, v)| {
            // Strip project namespace prefix (e.g., "project:key" → "key")
            let key = if let Some(pos) = k.find(':') {
                &k[pos + 1..]
            } else {
                k.as_str()
            };
            (key.to_string(), minijinja::Value::from(v.as_str()))
        })
        .collect();
    minijinja::Value::from_serialize(&map)
}

fn build_env_value() -> minijinja::Value {
    let env_vars: std::collections::BTreeMap<String, String> = std::env::vars()
        .filter(|(k, _)| k.starts_with("JINJA_VAR_"))
        .map(|(k, v)| (k.strip_prefix("JINJA_VAR_").unwrap_or("").to_lowercase(), v))
        .collect();
    minijinja::Value::from_serialize(&env_vars)
}

// ---------------------------------------------------------------------------
// JinjaPreprocessor Implementation (B.5)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Passthrough Mode — Pre-Escape Scanner (A.2)
// ---------------------------------------------------------------------------

/// Known root identifiers that exist in the Jinja context.
const KNOWN_ROOTS: &[&str] = &[
    "config",
    "env",
    "pulumi_project",
    "pulumi_stack",
    "pulumi_cwd",
    "pulumi_organization",
    "pulumi_root_directory",
];

/// Roots that are dict-like objects (attribute access should be evaluated).
const DICT_ROOTS: &[&str] = &["config", "env"];

/// Known Pulumi functions (always evaluated).
const KNOWN_FUNCTIONS: &[&str] = &["readFile"];

/// Whether an expression should be evaluated by Jinja or passed through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExprClassification {
    Evaluate,
    Passthrough,
}

/// Extracts the root identifier from a Jinja expression body.
///
/// Returns `(identifier, is_function_call)` where `is_function_call` is true
/// when the identifier is immediately followed by `(`.
///
/// Examples:
///   `"config.region"` → `Some(("config", false))`
///   `"config(materialized='view')"` → `Some(("config", true))`
///   `"ref('model')"` → `Some(("ref", true))`
///   `"amount_cents"` → `Some(("amount_cents", false))`
///   `"\"literal\""` → `None` (string literal, not an identifier)
pub fn extract_root_identifier(expr: &str) -> Option<(&str, bool)> {
    let trimmed = expr.trim();
    if trimmed.is_empty() {
        return None;
    }
    // String literals are not identifiers
    if trimmed.starts_with('"') || trimmed.starts_with('\'') {
        return None;
    }
    // Find the end of the identifier (alphanumeric + underscore)
    let end = trimmed
        .find(|c: char| !c.is_alphanumeric() && c != '_')
        .unwrap_or(trimmed.len());
    if end == 0 {
        return None;
    }
    let ident = &trimmed[..end];
    // Check what follows the identifier
    let rest = trimmed[end..].trim_start();
    let is_function_call = rest.starts_with('(');
    Some((ident, is_function_call))
}

/// Classifies a Jinja expression for passthrough mode.
///
/// Rules:
/// - Unknown root → Passthrough (dbt variables like `ref`, `source`, `amount_cents`)
/// - Known root + function call syntax on a DICT root → Passthrough
///   (e.g. `config(materialized='view')` is dbt, not Pulumi's `config.key`)
/// - Known function → Evaluate (e.g. `readFile('file.sql')`)
/// - Known root + attribute/bare access → Evaluate (catches typos)
pub fn classify_expression(expr: &str) -> ExprClassification {
    let Some((root, is_fn_call)) = extract_root_identifier(expr) else {
        // Can't parse → pass through to be safe
        return ExprClassification::Passthrough;
    };

    // Known Pulumi functions are always evaluated
    if KNOWN_FUNCTIONS.contains(&root) {
        return ExprClassification::Evaluate;
    }

    let is_known = KNOWN_ROOTS.contains(&root);
    let is_dict = DICT_ROOTS.contains(&root);

    if !is_known {
        // Unknown root → passthrough (dbt variable or function)
        return ExprClassification::Passthrough;
    }

    if is_fn_call && is_dict {
        // Dict root used as function call: `config(materialized='view')` → dbt
        return ExprClassification::Passthrough;
    }

    // Known root with attribute access or bare usage → evaluate
    ExprClassification::Evaluate
}

/// Finds the end of a `{{ ... }}` expression, handling nested strings and braces.
/// `start` is the byte offset of the first `{` in `{{`.
/// Returns the byte offset AFTER the closing `}}`, or `None` if not found.
pub(crate) fn find_expression_end(source: &str, start: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut i = start + 2; // skip opening {{
    let mut depth: u32 = 0; // nested brace depth (not counting the outer {{ }})

    while i < len {
        match bytes[i] {
            b'"' | b'\'' => {
                let quote = bytes[i];
                i += 1;
                while i < len && bytes[i] != quote {
                    if bytes[i] == b'\\' {
                        i += 1; // skip escaped char
                    }
                    i += 1;
                }
                // skip closing quote
            }
            b'{' => {
                depth += 1;
            }
            b'}' => {
                if depth > 0 {
                    depth -= 1;
                } else if i + 1 < len && bytes[i + 1] == b'}' {
                    return Some(i + 2);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Finds the end of a `{% raw %}` block, returning the byte offset AFTER `{% endraw %}`.
fn skip_raw_block(source: &str, start: usize) -> usize {
    // start is at the `{` of `{% raw %}`
    if let Some(pos) = source[start..].find("{% endraw %}") {
        start + pos + "{% endraw %}".len()
    } else if let Some(pos) = source[start..].find("{%- endraw -%}") {
        start + pos + "{%- endraw -%}".len()
    } else if let Some(pos) = source[start..].find("{%- endraw %}") {
        start + pos + "{%- endraw %}".len()
    } else if let Some(pos) = source[start..].find("{% endraw -%}") {
        start + pos + "{% endraw -%}".len()
    } else {
        source.len() // unterminated raw block — skip to end
    }
}

/// Returns true if position `i` starts a `{% raw %}` tag (with optional whitespace trim).
fn is_raw_block_start(source: &str, i: usize) -> bool {
    source[i..].starts_with("{% raw %}")
        || source[i..].starts_with("{%- raw %}")
        || source[i..].starts_with("{% raw -%}")
        || source[i..].starts_with("{%- raw -%}")
}

/// Allocation-free first pass: returns true if ANY expression needs escaping.
fn scan_needs_escaping(source: &str) -> bool {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i + 1 < len {
        // Skip existing {% raw %} blocks
        if bytes[i] == b'{' && bytes[i + 1] == b'%' && is_raw_block_start(source, i) {
            i = skip_raw_block(source, i);
            continue;
        }
        if bytes[i] == b'{' && bytes[i + 1] == b'{' {
            if let Some(end) = find_expression_end(source, i) {
                let expr_body = extract_expr_body(source, i, end);
                if classify_expression(expr_body) == ExprClassification::Passthrough {
                    return true;
                }
                i = end;
                continue;
            }
        }
        i += 1;
    }
    false
}

/// Extracts the expression body from a `{{ ... }}` expression span,
/// handling whitespace-trim variants (`{{-` and `-}}`).
fn extract_expr_body(source: &str, start: usize, end: usize) -> &str {
    let bytes = source.as_bytes();
    // Skip opening `{{` or `{{-`
    let body_start = if start + 2 < end && bytes[start + 2] == b'-' {
        start + 3
    } else {
        start + 2
    };
    // Skip closing `}}` or `-}}`
    let body_end = if end >= 3 && bytes[end - 3] == b'-' {
        end - 3
    } else {
        end - 2
    };
    if body_start >= body_end {
        return "";
    }
    &source[body_start..body_end]
}

/// Pre-escapes Jinja expressions for passthrough mode.
///
/// Expressions classified as `Passthrough` are wrapped in `{% raw %}...{% endraw %}`.
/// Expressions classified as `Evaluate` are left untouched.
///
/// Returns `Cow::Borrowed` when no escaping is needed (zero-copy fast path).
pub fn pre_escape_for_passthrough(source: &str) -> Cow<'_, str> {
    if !scan_needs_escaping(source) {
        return Cow::Borrowed(source);
    }

    let bytes = source.as_bytes();
    let len = bytes.len();
    let expr_count = source.matches("{{").count();
    let mut result = String::with_capacity(source.len() + expr_count * 25);
    let mut i = 0;

    while i < len {
        // Skip existing {% raw %} blocks verbatim
        if i + 1 < len && bytes[i] == b'{' && bytes[i + 1] == b'%' && is_raw_block_start(source, i)
        {
            let end = skip_raw_block(source, i);
            result.push_str(&source[i..end]);
            i = end;
            continue;
        }
        if i + 1 < len && bytes[i] == b'{' && bytes[i + 1] == b'{' {
            if let Some(end) = find_expression_end(source, i) {
                let full_expr = &source[i..end];
                let expr_body = extract_expr_body(source, i, end);
                if classify_expression(expr_body) == ExprClassification::Passthrough {
                    result.push_str("{% raw %}");
                    result.push_str(full_expr);
                    result.push_str("{% endraw %}");
                } else {
                    result.push_str(full_expr);
                }
                i = end;
                continue;
            }
        }
        // Safe for ASCII-heavy Jinja templates; handles UTF-8 correctly
        let ch = source[i..].chars().next().unwrap();
        result.push(ch);
        i += ch.len_utf8();
    }

    Cow::Owned(result)
}

/// Jinja preprocessor. Borrows its configuration context.
pub struct JinjaPreprocessor<'cfg> {
    context: &'cfg JinjaContext<'cfg>,
}

impl<'cfg> JinjaPreprocessor<'cfg> {
    pub fn new(context: &'cfg JinjaContext<'cfg>) -> Self {
        Self { context }
    }
}

impl TemplatePreprocessor for JinjaPreprocessor<'_> {
    type Output<'src>
        = Cow<'src, str>
    where
        Self: 'src;
    type Err<'src>
        = RenderDiagnostic<'src>
    where
        Self: 'src;

    fn preprocess<'src>(
        &self,
        source: &'src str,
        filename: &str,
    ) -> Result<Cow<'src, str>, RenderDiagnostic<'src>> {
        self.render(source, filename)
    }
}

/// What every render's environment starts from, built once per process:
/// strict undefined names, no escaping, and every filter, test, global and
/// method that does not depend on the render. Built from empty -- the
/// engine's defaults include builtins this engine replaces, which would
/// stay in the binary, unreachable, if they were registered first -- and
/// built once: registering some 120 functions allocates each, which per
/// render cost more than a small render itself.
fn base_environment() -> &'static minijinja::Environment<'static> {
    static BASE: std::sync::OnceLock<minijinja::Environment<'static>> = std::sync::OnceLock::new();
    BASE.get_or_init(|| {
        let mut env = minijinja::Environment::empty();
        env.set_undefined_behavior(minijinja::UndefinedBehavior::Strict);
        // Output is YAML, never HTML. Said explicitly: minijinja picks an
        // escape from the template name, and with its `json` feature on a
        // `.yaml` name would be JSON-escaped.
        env.set_auto_escape_callback(|_| minijinja::AutoEscape::None);
        register_custom_filters(&mut env);
        env.add_function(prepass::SLICE_FN, prepass::slice);
        env
    })
}

/// Whether a template can recurse past its own nesting: it names a macro
/// (`macro`, `call`, `caller`), another template (`include`, `import`,
/// `extends`) or a recursive loop. A byte scan, so a word that merely
/// contains one of these (`callback`) costs a handoff, never a crash.
fn may_recurse(source: &str) -> bool {
    ["macro", "call", "include", "import", "extends", "recursive"]
        .iter()
        .any(|w| source.contains(w))
}

/// A render, owned so that it can cross to the deep-stack worker: the
/// source and every context value are copied (a render's own cost dwarfs
/// the copy), and the answer comes back with byte ranges where a
/// [`RenderDiagnostic`] borrows, re-sliced from the caller's source.
pub(crate) struct RenderJob {
    source: String,
    filename: String,
    project_name: String,
    stack_name: String,
    cwd: String,
    organization: String,
    root_directory: String,
    config: HashMap<String, String>,
    project_dir: String,
    undefined: UndefinedMode,
    provider_templated_packages: Vec<String>,
    extra: HashMap<String, String>,
    limits: JinjaLimits,
}

/// A render's answer: the output and its cost, or where and why it failed.
pub(crate) type RenderReply = Result<(String, RenderStats), OwnedDiagnostic>;

/// A [`RenderDiagnostic`] with its two borrowed slices as byte ranges of
/// the source the job carried, which is byte-identical to the caller's.
pub(crate) struct OwnedDiagnostic {
    kind: RenderErrorKind,
    line: u32,
    column: u32,
    end_column: u32,
    source_line: std::ops::Range<usize>,
    expression: std::ops::Range<usize>,
    message: String,
    suggestion: Option<&'static str>,
    origin: Option<Box<IncludeOrigin>>,
}

/// Where `part` lies inside `whole`, or an empty range when it does not
/// (an empty `""`, which carries no place).
fn range_in(whole: &str, part: &str) -> std::ops::Range<usize> {
    let (w, p) = (whole.as_ptr() as usize, part.as_ptr() as usize);
    if p >= w && p + part.len() <= w + whole.len() {
        p - w..p - w + part.len()
    } else {
        0..0
    }
}

impl OwnedDiagnostic {
    fn of(source: &str, d: RenderDiagnostic<'_>) -> Self {
        OwnedDiagnostic {
            kind: d.kind,
            line: d.line,
            column: d.column,
            end_column: d.end_column,
            source_line: range_in(source, d.source_line),
            expression: range_in(source, d.expression),
            message: d.message,
            suggestion: d.suggestion,
            origin: d.origin,
        }
    }

    /// The render never ran: no worker could be reached.
    fn unplaced(message: String) -> Self {
        OwnedDiagnostic {
            kind: RenderErrorKind::RecursionLimit,
            line: 0,
            column: 0,
            end_column: 0,
            source_line: 0..0,
            expression: 0..0,
            message,
            suggestion: None,
            origin: None,
        }
    }

    /// Back to a diagnostic borrowing the caller's `source`.
    fn on(self, source: &str) -> RenderDiagnostic<'_> {
        RenderDiagnostic {
            kind: self.kind,
            line: self.line,
            column: self.column,
            end_column: self.end_column,
            source_line: source.get(self.source_line).unwrap_or(""),
            expression: source.get(self.expression).unwrap_or(""),
            message: self.message,
            suggestion: self.suggestion,
            origin: self.origin,
        }
    }
}

impl RenderJob {
    fn new(ctx: &JinjaContext<'_>, source: &str, filename: &str) -> Self {
        RenderJob {
            source: source.to_string(),
            filename: filename.to_string(),
            project_name: ctx.project_name.to_string(),
            stack_name: ctx.stack_name.to_string(),
            cwd: ctx.cwd.to_string(),
            organization: ctx.organization.to_string(),
            root_directory: ctx.root_directory.to_string(),
            config: ctx.config.clone(),
            project_dir: ctx.project_dir.to_string(),
            undefined: ctx.undefined,
            provider_templated_packages: ctx
                .provider_templated_packages
                .iter()
                .map(|p| p.to_string())
                .collect(),
            extra: ctx.extra.clone(),
            limits: ctx.limits,
        }
    }

    /// Runs on the deep-stack worker.
    pub(crate) fn execute(self) -> RenderReply {
        let packages: Vec<&str> = self
            .provider_templated_packages
            .iter()
            .map(String::as_str)
            .collect();
        let ctx = JinjaContext {
            project_name: &self.project_name,
            stack_name: &self.stack_name,
            cwd: &self.cwd,
            organization: &self.organization,
            root_directory: &self.root_directory,
            config: &self.config,
            project_dir: &self.project_dir,
            undefined: self.undefined,
            provider_templated_packages: &packages,
            extra: &self.extra,
            limits: self.limits,
        };
        match JinjaPreprocessor::new(&ctx).render_deep(&self.source, &self.filename) {
            Ok((out, stats)) => Ok((out.into_owned(), stats)),
            Err(d) => Err(OwnedDiagnostic::of(&self.source, d)),
        }
    }
}

impl JinjaPreprocessor<'_> {
    /// The render itself, with the diagnostic's lifetime tied to `source`
    /// alone.
    ///
    /// The trait spells its error as `Err<'src> where Self: 'src`, which
    /// binds a diagnostic to the preprocessor's context as well as to the
    /// source. A caller that builds its context on the stack — the language
    /// binding does — could then never hand the diagnostic out, and the only
    /// way round would be to copy the source into it. This method has no
    /// such bound: what comes back borrows `source` and nothing else, so the
    /// trait delegates here rather than the other way round.
    pub fn render<'src>(
        &self,
        source: &'src str,
        filename: &str,
    ) -> Result<Cow<'src, str>, RenderDiagnostic<'src>> {
        self.render_with_stats(source, filename).map(|(out, _)| out)
    }

    /// [`render`](Self::render), also answering what the render cost.
    ///
    /// The counts are deterministic -- the same template and context always
    /// use the same fuel -- which is what lets the performance tests assert
    /// on work done rather than on a clock.
    pub fn render_with_stats<'src>(
        &self,
        source: &'src str,
        filename: &str,
    ) -> Result<(Cow<'src, str>, RenderStats), RenderDiagnostic<'src>> {
        // Zero-copy fast path: no Jinja syntax → return borrowed reference
        if !has_jinja_syntax(source) {
            let stats = RenderStats {
                fuel: 0,
                output_bytes: source.len(),
            };
            return Ok((Cow::Borrowed(source), stats));
        }
        // A render recurses as deep as the recursion limit allows only
        // through macros, call blocks, other templates and recursive loops;
        // without them its depth is the template's own nesting, which the
        // parser bounds. Those renders, which the caller's stack may not
        // hold (1 MiB on a Windows main thread), run on the deep-stack
        // worker, as SQL parsing does; the rest stay on the caller's thread,
        // where the handoff (two thread wake-ups, ~35us on a Linux VM) would
        // cost more than the render.
        if !may_recurse(source) {
            return self.render_deep(source, filename);
        }
        let job = Box::new(RenderJob::new(self.context, source, filename));
        let reply = match crate::deep_stack::run(crate::deep_stack::Job::Render(job)) {
            Ok(crate::deep_stack::Reply::Render(reply)) => reply,
            #[cfg(feature = "sql-lineage")]
            Ok(crate::deep_stack::Reply::Sql(_)) => unreachable!("a render answers a render"),
            Err(message) => Err(OwnedDiagnostic::unplaced(message)),
        };
        reply
            .map(|(out, stats)| (Cow::Owned(out), stats))
            .map_err(|d| d.on(source))
    }

    /// The render past the fast path, on a stack sized for the recursion
    /// limit.
    fn render_deep<'src>(
        &self,
        source: &'src str,
        filename: &str,
    ) -> Result<(Cow<'src, str>, RenderStats), RenderDiagnostic<'src>> {
        let limits = self.context.limits;

        // Scope out text addressed to a provider before anything else looks at
        // it. `Unchanged` is the default and costs nothing.
        let protected =
            crate::provider_scope::protect(source, self.context.provider_templated_packages)
                .map_err(|e| scope_diagnostic(source, &e))?;
        let scoped_source = protected.source(source);

        // Passthrough mode: pre-escape unknown expressions before rendering
        let effective_source = if self.context.undefined == UndefinedMode::Passthrough {
            pre_escape_for_passthrough(scoped_source)
        } else {
            Cow::Borrowed(scoped_source)
        };

        // Slow path: render through minijinja, in a copy of the process's
        // base environment -- a copy shares its filters, tests and globals,
        // so a render pays for what is particular to it and nothing else.
        let mut env = base_environment().clone();
        env.set_fuel(Some(limits.fuel));
        env.set_recursion_limit(limits.recursion);
        // Every `{{ ... }}` is charged to the output budget before it is
        // written, so a runaway expression stops at its own line.
        let budget = Arc::new(limits::OutputBudget::new(limits.output_bytes));
        let charged = Arc::clone(&budget);
        env.set_formatter(move |out, state, value| {
            let mut size = limits::CountingSink(0);
            let _ = fmt::Write::write_fmt(&mut size, format_args!("{value}"));
            if !charged.charge(size.0) {
                return Err(minijinja::Error::new(
                    minijinja::ErrorKind::InvalidOperation,
                    OUTPUT_TAG,
                ));
            }
            minijinja::escape_formatter(out, state, value)
        });
        env.add_global(methods::OUTPUT_LIMIT_GLOBAL, limits.output_bytes);
        env.add_global(limits::RANGE_LIMIT_GLOBAL, limits.range);
        let range_limit = limits.range;
        env.add_function(
            "range",
            move |lower: i64, upper: Option<i64>, step: Option<i64>| {
                limits::range(range_limit, lower, upper, step)
            },
        );

        let cache = Arc::new(Mutex::new(ReadFileCache::new()));
        register_readfile_function(
            &mut env,
            self.context.project_dir,
            Arc::clone(&budget),
            Arc::clone(&cache),
        );

        // Register filesystem template loader for {% import %} / {% include %}
        // Resolves paths relative to project_dir with path traversal protection.
        register_template_loader(
            &mut env,
            self.context.project_dir,
            self.context.root_directory,
        );

        // Slices that could step backwards go through a safe implementation;
        // see `slice`. Borrowed unless the template has one.
        let mut edits = Vec::new();
        let rewritten =
            match prepass::prepare_mapped(effective_source.as_ref(), filename, &mut edits) {
                Ok(rewritten) => rewritten,
                Err(refusal) => return Err(prepass_refusal(source, refusal)),
            };
        let compiled = Compiled {
            text: rewritten.as_ref(),
            original: effective_source.as_ref(),
            edits: &edits,
        };
        // Compiling this file involves no other template.
        env.add_template(filename, compiled.text)
            .map_err(|e| build_render_diagnostic(source, compiled, filename, &e))?;

        // The text of an included template, for an error that arose in one:
        // minijinja attaches it to the error only in debug builds.
        let template_text =
            |name: &str| env.get_template(name).ok().map(|t| t.source().to_string());
        let fail = |e: &minijinja::Error| {
            let mut diag =
                build_render_diagnostic_with(source, compiled, filename, e, template_text);
            explain_limit(&mut diag, &limits);
            diag
        };
        let tmpl = env.get_template(filename).map_err(|e| fail(&e))?;

        // Rendered into a writer that refuses to grow past the output limit,
        // so an oversized render stops where it crosses the line rather than
        // after it has filled memory.
        let mj_ctx = build_minijinja_context(self.context);
        let mut out =
            limits::CappedWriter::new(Arc::clone(&budget), source.len() * 2, compiled.text);
        let fuel = match tmpl.render_captured_to(&mj_ctx, &mut out) {
            Ok(captured) => captured.state().fuel_levels().map_or(0, |(used, _)| used),
            Err(e) => {
                let mut diag = fail(&e);
                // Literal text crossed the limit: the engine does not place
                // a write, so it is placed by where the text lies.
                if let (RenderErrorKind::OutputTooLarge, 0, Some(at)) =
                    (diag.kind, diag.line, out.crossed())
                {
                    place_at(&mut diag, source, compiled, at);
                }
                return Err(diag);
            }
        };
        // Every crossing fails the render above; a write refused and yet
        // not reported must never pass as a complete file.
        if budget.is_over() {
            return Err(output_too_large(out.buf.len(), &limits));
        }
        let rendered = String::from_utf8(out.buf).map_err(|_| RenderDiagnostic {
            kind: RenderErrorKind::JinjaSyntax,
            line: 0,
            column: 0,
            end_column: 0,
            source_line: "",
            expression: "",
            message: "the render produced text that is not UTF-8".to_string(),
            suggestion: None,
            origin: None,
        })?;

        // Put provider-templated blocks back before readFile markers are
        // resolved, so a restored block cannot be mistaken for one.
        let restored = crate::provider_scope::restore(&rendered, protected.regions())
            .map_err(|e| scope_diagnostic(source, &e))?;

        // Resolve readFile markers with auto-indentation. With nothing read,
        // no marker can resolve and the resolver carries every line through
        // as it is, so its answer would be `restored` itself -- nor could it
        // stop at the cap when `restored` is inside it. A render without
        // `readFile()` is the common case, and it skips the scan for a NUL.
        let files = cache.lock().unwrap_or_else(|e| e.into_inner());
        let resolved = if files.entries.is_empty() && restored.len() <= limits.output_bytes {
            Ok(None)
        } else {
            resolve_readfile_markers_capped(&restored, &files, limits.output_bytes)
        };
        drop(files);
        let final_output = match resolved {
            Ok(Some(resolved)) => resolved,
            // No marker resolved, so the answer is what the restore made --
            // and when it restored nothing, that is the render's own string,
            // handed back rather than copied.
            Ok(None) => match restored {
                Cow::Owned(restored) => restored,
                Cow::Borrowed(_) => rendered,
            },
            Err(len) => return Err(output_too_large(len, &limits)),
        };
        // `readFile()` contents land after the render, so the cap is checked
        // again on what is actually handed back.
        if final_output.len() > limits.output_bytes {
            return Err(output_too_large(final_output.len(), &limits));
        }

        let stats = RenderStats {
            fuel,
            output_bytes: final_output.len(),
        };
        Ok((Cow::Owned(final_output), stats))
    }
}

/// The diagnostic for a template the pre-pass refused before it compiled.
fn prepass_refusal<'src>(source: &'src str, refusal: prepass::Refusal) -> RenderDiagnostic<'src> {
    let (kind, suggestion) = match refusal.cause {
        prepass::RefusalCause::LoopControl => (
            RenderErrorKind::JinjaSyntax,
            "`break` and `continue` act on the loop whose body holds them; a loop's \
             `else` and a macro's body are outside it",
        ),
        prepass::RefusalCause::ImportTarget => (
            RenderErrorKind::JinjaSyntax,
            "name the imported template with a plain name: {% import 'lib.j2' as lib %}",
        ),
        prepass::RefusalCause::NamespaceCycle => {
            (RenderErrorKind::JinjaTypeError, NAMESPACE_SUGGESTION)
        }
    };
    RenderDiagnostic {
        kind,
        line: refusal.line,
        column: 0,
        end_column: 0,
        source_line: source
            .lines()
            .nth(refusal.line.saturating_sub(1) as usize)
            .unwrap_or(""),
        expression: "",
        message: refusal.message,
        suggestion: Some(suggestion),
        origin: None,
    }
}

const HOLDS_ITSELF_SUGGESTION: &str = "put a copy in (`x.copy()`), or the values you need, \
     not the list or dict itself";

const NAMESPACE_SUGGESTION: &str = "store the values you need in the namespace's attributes, \
     not the namespace itself";

/// Places `diag` at byte `at` of the compiled text: the line, and the
/// column when the author's line is the one compiled (a rewrite or a
/// passthrough escape on the line leaves the column unknown). Every slice
/// is checked, so a mismatch degrades to an unplaced column, never a panic.
fn place_at<'src>(
    diag: &mut RenderDiagnostic<'src>,
    source: &'src str,
    compiled: Compiled<'_>,
    at: usize,
) {
    let (at, _) = prepass::to_source(compiled.edits, at, at.saturating_add(1));
    let Some(before) = compiled.original.get(..at) else {
        return;
    };
    let line_start = before.rfind('\n').map_or(0, |i| i + 1);
    let line = before.matches('\n').count() + 1;
    let Some(source_line) = source.lines().nth(line - 1) else {
        return;
    };
    diag.line = line as u32;
    diag.source_line = source_line;
    let compiled_line = compiled.original[line_start..]
        .split('\n')
        .next()
        .unwrap_or("");
    let col = at - line_start;
    if compiled_line.trim_end_matches('\r') == source_line && source_line.is_char_boundary(col) {
        let width = source_line[col..].chars().next().map_or(1, char::len_utf8);
        diag.column = col as u32 + 1;
        diag.end_column = diag.column + width as u32;
        diag.expression = source_line.get(col..col + width).unwrap_or("");
    }
}

/// The diagnostic for a render whose output crossed the limit after the
/// engine finished (`readFile()` contents are spliced in afterwards).
fn output_too_large<'src>(len: usize, limits: &JinjaLimits) -> RenderDiagnostic<'src> {
    RenderDiagnostic {
        kind: RenderErrorKind::OutputTooLarge,
        line: 0,
        column: 0,
        end_column: 0,
        source_line: "",
        expression: "",
        message: format!(
            "{} of {} bytes ({len} bytes written)",
            OUTPUT_TAG, limits.output_bytes
        ),
        suggestion: Some(OUTPUT_SUGGESTION),
        origin: None,
    }
}

/// The words every output-limit refusal starts with, read back by the
/// classifier.
pub(super) const OUTPUT_TAG: &str = "the render crossed the output limit";

const FUEL_SUGGESTION: &str = "a loop or recursion runs far longer than any real stack needs; \
     look for an unbounded or nested loop. If the work is real, raise the budget with \
     PULUMI_YAML_JINJA_LIMITS=fuel=<instructions>";
const RECURSION_SUGGESTION: &str = "a macro or include calls itself without end; give the \
     recursion a base case. If the nesting is real, PULUMI_YAML_JINJA_LIMITS=recursion=<n> \
     raises it (at most 500)";
const OUTPUT_SUGGESTION: &str = "the template writes far more text than a stack needs; look \
     for a loop or string repetition that multiplies output. If the size is real, raise it \
     with PULUMI_YAML_JINJA_LIMITS=output=<bytes>";
const RANGE_SUGGESTION: &str = "iterate a shorter range, or raise the limit with \
     PULUMI_YAML_JINJA_LIMITS=range=<n>";
const CYCLE_SUGGESTION: &str = "the templates include each other in a cycle; break the cycle \
     so that every include chain ends";

/// Rewrites the message of a limit diagnostic to name the limit and its
/// value -- the engine's own words ("engine ran out of fuel") say neither.
fn explain_limit(diag: &mut RenderDiagnostic<'_>, limits: &JinjaLimits) {
    match diag.kind {
        RenderErrorKind::FuelExhausted => {
            diag.message = format!(
                "the render ran out of fuel: more than {} instructions",
                limits.fuel
            );
        }
        RenderErrorKind::RecursionLimit => {
            diag.message = format!(
                "recursion limit exceeded: nesting deeper than {} (a macro call costs about 4, an include 10)",
                limits.recursion
            );
        }
        RenderErrorKind::OutputTooLarge
            if diag.message == OUTPUT_TAG || !diag.message.starts_with(OUTPUT_TAG) =>
        {
            diag.message = format!("{} of {} bytes", OUTPUT_TAG, limits.output_bytes);
        }
        _ => {}
    }
}

/// Quick check for Jinja syntax markers (no allocation).
///
/// Detects expressions (`{{ }}`), blocks (`{% %}`), and comments (`{# #}`).
/// Pulumi YAML's own interpolation is `${...}`, so any of these markers is
/// unambiguously jinjanator syntax that must be rendered before the file
/// reaches the Pulumi CLI's YAML parser.
pub fn has_jinja_syntax(s: &str) -> bool {
    // One pass: every delimiter starts with `{`, which `find(char)` locates
    // with memchr; three substring searches were three full passes, and
    // the loader now asks this of every included file.
    let bytes = s.as_bytes();
    let mut from = 0;
    while let Some(off) = s[from..].find('{') {
        let at = from + off;
        if matches!(bytes.get(at + 1), Some(b'{' | b'%' | b'#')) {
            return true;
        }
        from = at + 1;
    }
    false
}

/// Turns the runtime's own Jinja pass off: `PULUMI_YAML_JINJA=off`.
///
/// For a caller that has already rendered the project and hands over the
/// result. Rendered text can legitimately hold `{{` -- a `{% raw %}` block
/// emits it as literal text -- and a second pass would read that as an
/// expression. With the pass off, every project file is parsed exactly as
/// written. Unset, empty or `on` keeps the pass; any other value is an error,
/// never a guess.
pub const JINJA_ENV: &str = "PULUMI_YAML_JINJA";

/// Whether the runtime renders project files, from the value of
/// [`JINJA_ENV`]. `Err` names the bad value.
pub fn jinja_enabled_from(value: Option<&str>) -> Result<bool, String> {
    match value {
        None | Some("") | Some("on") => Ok(true),
        Some("off") => Ok(false),
        Some(other) => Err(format!(
            "{}={:?}: expected \"on\" or \"off\"",
            JINJA_ENV, other
        )),
    }
}

/// [`jinja_enabled_from`] on this process's environment.
pub fn jinja_enabled() -> Result<bool, String> {
    match std::env::var(JINJA_ENV) {
        Ok(v) => jinja_enabled_from(Some(&v)),
        Err(std::env::VarError::NotPresent) => Ok(true),
        Err(std::env::VarError::NotUnicode(_)) => Err(format!("{} is not valid UTF-8", JINJA_ENV)),
    }
}

// ---------------------------------------------------------------------------
// Block-Level Stripping for exec Wrapper (B.10)
// ---------------------------------------------------------------------------

/// Checks if source contains Jinja block syntax (`{% %}`) on standalone lines.
/// Only detects lines where the trimmed content starts with `{%` and ends with `%}`.
pub fn has_jinja_block_syntax(s: &str) -> bool {
    s.lines().any(|line| {
        let trimmed = line.trim();
        trimmed.starts_with("{%") && trimmed.ends_with("%}")
    })
}

/// Checks if source contains any `{% %}` syntax anywhere (including inline).
///
/// Unlike `has_jinja_block_syntax`, this detects inline blocks like
/// `val: {% if x %}y{% endif %}` which are valid Jinja but not on standalone lines.
pub fn has_any_jinja_block_syntax(s: &str) -> bool {
    s.contains("{%")
}

/// Strips lines containing Jinja block syntax (`{% %}`), preserving everything else.
/// `{{ }}` expressions in quoted strings are untouched.
/// Returns the stripped content with the original trailing newline preserved.
pub fn strip_jinja_blocks(source: &str) -> String {
    let result: Vec<&str> = source
        .lines()
        .filter(|line| {
            let trimmed = line.trim();
            !(trimmed.starts_with("{%") && trimmed.ends_with("%}"))
        })
        .collect();
    let joined = result.join("\n");
    if source.ends_with('\n') {
        joined + "\n"
    } else {
        joined
    }
}

/// Validates Jinja syntax without rendering (no context needed).
/// Catches unclosed blocks, invalid expressions, etc.
/// Returns `Ok(())` if syntax is valid, or a `RenderDiagnostic` with rich error info.
pub fn validate_jinja_syntax<'src>(
    source: &'src str,
    filename: &str,
) -> Result<(), RenderDiagnostic<'src>> {
    if !has_jinja_syntax(source) {
        return Ok(());
    }
    // Compiled, never rendered: nothing is evaluated, so there is no
    // undefined behaviour to choose -- a name that will not resolve is the
    // render's to report, with the context in hand.
    // Compiling needs no filter, test or global.
    prepass::refuse_unbindable_import(source, filename)
        .map_err(|refusal| prepass_refusal(source, refusal))?;
    let mut env = minijinja::Environment::empty();
    env.add_template(filename, source)
        .map_err(|e| build_render_diagnostic(source, Compiled::plain(source), filename, &e))?;
    Ok(())
}

/// Converts a provider-scope refusal into a RenderDiagnostic.
#[cold]
#[inline(never)]
fn scope_diagnostic<'src>(
    source: &'src str,
    err: &crate::provider_scope::ScopeError,
) -> RenderDiagnostic<'src> {
    use crate::provider_scope::ScopeError;
    let line = match err {
        ScopeError::TabIndent { line }
        | ScopeError::BadIndentIndicator { line }
        | ScopeError::MarkerNotAlone { line }
        | ScopeError::UnknownMarker { line } => *line as u32,
    };
    RenderDiagnostic {
        kind: RenderErrorKind::ProviderScope,
        line,
        column: 0,
        end_column: 0,
        source_line: source
            .lines()
            .nth(line.saturating_sub(1) as usize)
            .unwrap_or(""),
        expression: "",
        message: err.to_string(),
        suggestion: Some(
            "provider-templated block scalars are left unrendered; \
             move the SQL to a file and load it with fn::readFile if this cannot be fixed",
        ),
        origin: None,
    }
}

/// Converts a minijinja::Error into a RenderDiagnostic with zero-copy source reference.
///
/// `compiled` is the text minijinja actually compiled — `source` itself on
/// the common path, or the passthrough-escaped copy of it — because the
/// error's byte range indexes that text, not the original. The failing
/// expression is located in `compiled`, then verified against the same line
/// of `source` before it is trusted: only when the bytes agree does the
/// diagnostic carry a column and an expression, and both then borrow from
/// `source`. When they do not — or the engine attached no range — the column
/// is `0` and the expression empty, which is what every caller read before.
///
/// The message is the fault alone: minijinja's `Display` appends
/// `(in <name>:<line>)`, which repeats the location the caller already has.
/// The text a template was compiled from, and how it relates to the text
/// the prepass was given: where errors are located.
#[derive(Clone, Copy)]
struct Compiled<'a> {
    text: &'a str,
    original: &'a str,
    edits: &'a [prepass::Edit],
}

impl<'a> Compiled<'a> {
    /// Text compiled as it was written: no rewrites to map through.
    fn plain(text: &'a str) -> Self {
        Compiled {
            text,
            original: text,
            edits: &[],
        }
    }
}

fn build_render_diagnostic<'src>(
    source: &'src str,
    compiled: Compiled<'_>,
    filename: &str,
    err: &minijinja::Error,
) -> RenderDiagnostic<'src> {
    build_render_diagnostic_with(source, compiled, filename, err, |_| None)
}

/// [`build_render_diagnostic`], with `template_text` answering the source of
/// another template by name when the error does not carry it.
fn build_render_diagnostic_with<'src, T>(
    source: &'src str,
    compiled: Compiled<'_>,
    filename: &str,
    err: &minijinja::Error,
    template_text: T,
) -> RenderDiagnostic<'src>
where
    T: Fn(&str) -> Option<String>,
{
    // A fault inside an imported macro surfaces unwrapped, located in the
    // macro's own file. Its line is not a line of this one, so this file's
    // location is left unknown and the origin carries the real one.
    let foreign = err.name().is_some_and(|n| n != filename);
    let line = if foreign {
        0
    } else {
        err.line().unwrap_or(0) as u32
    };
    let source_line = source
        .lines()
        .nth(line.saturating_sub(1) as usize)
        .filter(|_| line > 0)
        .unwrap_or("");
    let (kind, suggestion) = classify_jinja_error(err);
    let (column, end_column, expression) = if foreign {
        (0, 0, "")
    } else {
        locate_expression(source_line, compiled, err)
    };

    // The message is the root cause's, not the `error in "<name>"` wrapper
    // an include puts round it.
    let chain = error_chain(err);
    let root = chain.last().copied().unwrap_or(err);
    let origin = include_origin(&chain, filename, template_text);
    let mut message = match root.detail() {
        Some(detail) => detail.to_string(),
        None => root.kind().to_string(),
    };
    if kind == RenderErrorKind::IncludeCycle {
        let mut names: Vec<&str> = err.name().into_iter().collect();
        for name in included_names(&chain) {
            let repeat = names.contains(&name);
            names.push(name);
            if repeat {
                break;
            }
        }
        message = format!("include cycle: {}", names.join(" -> "));
    } else if kind == RenderErrorKind::JinjaUndefinedVariable && message == "undefined value" {
        // Name what was undefined: the engine says only that something was.
        let what = origin
            .as_ref()
            .map_or(expression, |o| o.expression.as_str());
        if !what.is_empty() {
            message = format!("undefined value: `{}`", what);
        }
    }

    RenderDiagnostic {
        kind,
        line,
        column,
        end_column,
        source_line,
        expression,
        message,
        suggestion,
        origin,
    }
}

/// Where in an included template the root cause of `chain` lies, when it
/// lies in one at all. `None` for a fault in the file being rendered.
fn include_origin<T>(
    chain: &[&minijinja::Error],
    filename: &str,
    template_text: T,
) -> Option<Box<IncludeOrigin>>
where
    T: Fn(&str) -> Option<String>,
{
    let root = chain.last()?;
    let file = root.name()?;
    if file == filename {
        return None;
    }
    let line = root.line().unwrap_or(0) as u32;
    let fetched;
    let text = match root.template_source() {
        Some(text) => text,
        None => {
            fetched = template_text(file).unwrap_or_default();
            fetched.as_str()
        }
    };
    let source_line = text
        .lines()
        .nth(line.saturating_sub(1) as usize)
        .unwrap_or("");
    let (column, end_column, expression) =
        locate_expression(source_line, Compiled::plain(text), root);
    // Every error in the chain names the template it arose in and the line
    // there: for a wrapper that is the include statement, for the root the
    // fault itself.
    // A cycle repeats forever; the chain stops at the first file seen twice.
    let mut steps: Vec<IncludeStep> = Vec::with_capacity(chain.len());
    for e in chain {
        if let Some(name) = e.name() {
            let line = e.line().unwrap_or(0) as u32;
            if steps
                .last()
                .is_some_and(|s| s.file == name && s.line == line)
            {
                continue;
            }
            let repeat = steps.iter().any(|s| s.file == name);
            steps.push(IncludeStep {
                file: name.to_string(),
                line,
            });
            if repeat {
                break;
            }
        }
    }
    Some(Box::new(IncludeOrigin {
        file: file.to_string(),
        line,
        column,
        end_column,
        source_line: source_line.to_string(),
        expression: expression.to_string(),
        chain: steps,
    }))
}

/// The failing expression on `source_line`, as `(column, end_column, slice)`,
/// 1-based; `(0, 0, "")` when it cannot be established.
///
/// Every index is checked: the range must lie inside `compiled` on character
/// boundaries, its line must not run past the range, and the bytes it names
/// must be the bytes found at the same offset of `source_line`. No slice is
/// taken unchecked, so a hostile or mismatched input degrades to "no column"
/// rather than to a panic.
fn locate_expression<'src>(
    source_line: &'src str,
    compiled: Compiled<'_>,
    err: &minijinja::Error,
) -> (u32, u32, &'src str) {
    let Some(range) = err.range() else {
        return (0, 0, "");
    };
    if range.start >= range.end
        || range.end > compiled.text.len()
        || !compiled.text.is_char_boundary(range.start)
        || !compiled.text.is_char_boundary(range.end)
    {
        return (0, 0, "");
    }
    // Where the prepass rewrote the text, the range is mapped back to what
    // the author wrote before it is looked for.
    let (compiled, range) = if compiled.edits.is_empty() {
        (compiled.text, range)
    } else {
        let (s, e) = prepass::to_source(compiled.edits, range.start, range.end);
        if s >= e
            || e > compiled.original.len()
            || !compiled.original.is_char_boundary(s)
            || !compiled.original.is_char_boundary(e)
        {
            return (0, 0, "");
        }
        (compiled.original, s..e)
    };
    let line_start = compiled[..range.start].rfind('\n').map_or(0, |i| i + 1);
    let col = range.start - line_start;
    let Some(expr) = compiled.get(range.start..range.end) else {
        return (0, 0, "");
    };
    if expr.contains('\n') {
        return (0, 0, "");
    }
    // Trust the location only where the compiled text and the source agree.
    match source_line.get(col..col + expr.len()) {
        Some(found) if found == expr => ((col + 1) as u32, (col + expr.len() + 1) as u32, found),
        _ => (0, 0, ""),
    }
}

// ---------------------------------------------------------------------------
// Post-Rendering YAML Validation (B.6)
// ---------------------------------------------------------------------------

/// Validates rendered YAML is parseable. Returns rich diagnostic on failure.
pub fn validate_rendered_yaml<'src>(
    rendered: &'src str,
    original: &'src str,
    filename: &str,
) -> Result<(), RenderDiagnostic<'src>> {
    validate_rendered_yaml_value(rendered, original, filename).map(|_| ())
}

/// [`validate_rendered_yaml`], keeping the document it had to deserialize.
///
/// The loader hands the value to `parse_template_value` instead of parsing the
/// same text again -- every Jinja-path file used to be deserialized twice.
pub fn validate_rendered_yaml_value<'src>(
    rendered: &'src str,
    _original: &'src str,
    filename: &str,
) -> Result<serde_yaml::Value, RenderDiagnostic<'src>> {
    // This gate runs before `parse_template` on every Jinja path, so it has to
    // accept what the parser accepts. Shadowing rather than stripping inline
    // keeps `source_line` and the reported column measured against the same
    // text the deserializer read.
    let rendered = crate::encoding::strip_bom(rendered);
    match serde_yaml::from_str::<serde_yaml::Value>(rendered) {
        Ok(value) => Ok(value),
        Err(e) => {
            let line = e.location().map(|l| l.line()).unwrap_or(0) as u32;
            let col = e.location().map(|l| l.column()).unwrap_or(0) as u32;
            let rendered_line = rendered
                .lines()
                .nth(line.saturating_sub(1) as usize)
                .unwrap_or("");
            let (kind, suggestion) = classify_yaml_error(&e.to_string(), rendered_line);

            Err(RenderDiagnostic {
                kind,
                line,
                column: col,
                end_column: 0,
                source_line: rendered_line,
                expression: "",
                message: format!(
                    "YAML parse error after Jinja rendering at {}:{}:{}: {}",
                    filename, line, col, e
                ),
                suggestion,
                origin: None,
            })
        }
    }
}

// ---------------------------------------------------------------------------
// readFile() Support — Marker-Based Deferred Auto-Indentation
// ---------------------------------------------------------------------------

/// Cache of file contents read by `readFile()` during Jinja rendering.
/// Each entry is indexed by a marker ID.
struct ReadFileCache {
    entries: Vec<String>,
    /// The id each file was given, so a file read in a loop is held once.
    by_path: HashMap<PathBuf, usize>,
    /// Bytes held across all entries, bounded by the output limit.
    bytes: usize,
}

impl ReadFileCache {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
            by_path: HashMap::new(),
            bytes: 0,
        }
    }

    fn add(&mut self, content: String) -> usize {
        let id = self.entries.len();
        self.bytes += content.len();
        self.entries.push(content);
        id
    }

    fn get(&self, id: usize) -> Option<&str> {
        self.entries.get(id).map(|s| s.as_str())
    }
}

/// Constructs a NUL-delimited marker: `\x00RF:<id>\x00`
fn readfile_marker(id: usize) -> String {
    format!("\x00RF:{}\x00", id)
}

/// Extracts the ID from a marker string like `\x00RF:42\x00`.
fn parse_marker_id(s: &str) -> Option<usize> {
    let s = s.strip_prefix("\x00RF:")?.strip_suffix('\x00')?;
    s.parse().ok()
}

/// Returns true if the trimmed line contains only a single readFile marker.
fn is_single_marker(trimmed: &str) -> bool {
    trimmed.starts_with("\x00RF:")
        && trimmed.ends_with('\x00')
        && trimmed.matches('\x00').count() == 2
}

/// Returns the leading whitespace of a line.
fn leading_whitespace(line: &str) -> &str {
    let trimmed = line.trim_start();
    &line[..line.len() - trimmed.len()]
}

/// Prepends `indent` to all non-empty lines of `content`.
/// Trailing newline from the content is stripped to avoid double-newlines.
fn indent_content(content: &str, indent: &str) -> String {
    let content = content
        .strip_suffix("\r\n")
        .or_else(|| content.strip_suffix('\n'))
        .unwrap_or(content);
    if content.is_empty() {
        return String::new();
    }
    let line_sep = if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut result = String::new();
    for (i, line) in content.lines().enumerate() {
        if i > 0 {
            result.push_str(line_sep);
        }
        if !line.is_empty() {
            result.push_str(indent);
            result.push_str(line);
        }
    }
    result
}

/// Replaces all markers in a line with their file content (no indentation).
fn replace_inline_markers(line: &str, cache: &ReadFileCache) -> String {
    let mut result = String::new();
    let mut rest = line;
    while let Some(start) = rest.find('\x00') {
        result.push_str(&rest[..start]);
        let after_start = &rest[start..];
        if let Some(end) = after_start[1..].find('\x00') {
            let marker = &after_start[..end + 2];
            if let Some(id) = parse_marker_id(marker) {
                if let Some(content) = cache.get(id) {
                    let stripped = content
                        .strip_suffix("\r\n")
                        .or_else(|| content.strip_suffix('\n'))
                        .unwrap_or(content);
                    result.push_str(stripped);
                } else {
                    result.push_str(marker);
                }
            } else {
                result.push_str(marker);
            }
            rest = &after_start[end + 2..];
        } else {
            result.push_str(after_start);
            rest = "";
        }
    }
    result.push_str(rest);
    result
}

/// Post-processes rendered template output, replacing readFile markers with
/// properly indented file content.
///
/// - **Fast path:** if no NUL bytes are present, returns the input as-is.
/// - **Standalone markers** (only non-whitespace on the line) get auto-indented.
/// - **Inline markers** get simple text replacement.
#[cfg(test)]
fn resolve_readfile_markers(rendered: &str, cache: &ReadFileCache) -> Option<String> {
    resolve_readfile_markers_capped(rendered, cache, usize::MAX).unwrap_or(None)
}

/// [`resolve_readfile_markers`], stopping with the length reached once the
/// result passes `cap` -- one file read in a loop expands once per marker,
/// so the expansion is bounded as it is built, not after.
fn resolve_readfile_markers_capped(
    rendered: &str,
    cache: &ReadFileCache,
    cap: usize,
) -> Result<Option<String>, usize> {
    if !rendered.contains('\x00') {
        return Ok(None);
    }

    let mut result = String::with_capacity(rendered.len());
    for raw in rendered.split_inclusive('\n') {
        // Carry the line's own terminator through rather than rebuilding with
        // `\n`: a CRLF file must stay CRLF, and the last line must keep
        // whatever it had.
        let line = raw
            .strip_suffix("\r\n")
            .or_else(|| raw.strip_suffix('\n'))
            .unwrap_or(raw);
        let term = &raw[line.len()..];

        if !line.contains('\x00') {
            result.push_str(raw);
            continue;
        }

        let trimmed = line.trim();
        if is_single_marker(trimmed) {
            let indent = leading_whitespace(line);
            // A marker this engine wrote always carries a numeric id that is in
            // the cache. One that does not is not ours -- it is author text
            // that happens to look like a marker -- so it is carried through
            // unchanged rather than dropped.
            //
            // Dropping it is what this used to do, and `replace_inline_markers`
            // already got the same case right: it pushes the marker back
            // verbatim on a parse failure or a cache miss. The two paths
            // disagreeing about one situation is the whole of the defect, found
            // by the scheduled fuzz run on a subject containing
            // `\x00RF:\x0b\x00`, which vanished from the output.
            match parse_marker_id(trimmed).and_then(|id| cache.get(id)) {
                Some(content) => result.push_str(&indent_content(content, indent)),
                None => result.push_str(line),
            }
        } else {
            result.push_str(&replace_inline_markers(line, cache));
        }
        result.push_str(term);
        if result.len() > cap {
            return Err(result.len());
        }
    }
    Ok(Some(result))
}

/// SECURITY: resolves `path` relative to `project_dir` with containment.
///
/// Rejects absolute paths; canonicalizes the project directory and the
/// joined candidate (resolving `..` AND symlinks to their real targets
/// BEFORE the containment check — preserve that ordering); rejects
/// anything that escapes the project directory. Shared by the Jinja
/// `readFile()` function and static analyzers reading referenced files
/// (e.g. `fn::readFile` SQL in the lineage exporter).
/// Whether a name carries its own root — `/x` on every platform, and on
/// Windows also `\x`, `C:\x`, `C:x` and `\\server\share\x`.
///
/// `Path::is_absolute` is the wrong test: on Windows it is false for `/x`,
/// which `Path::join` would still treat as rooted and place outside the
/// project directory. A name that supplies any prefix or root component is
/// refused before a path is built from it.
pub(crate) fn is_rooted(name: &str) -> bool {
    matches!(
        Path::new(name).components().next(),
        Some(std::path::Component::Prefix(_) | std::path::Component::RootDir)
    )
}

pub(crate) fn resolve_contained_path(
    project_dir: &str,
    path: &str,
) -> Result<std::path::PathBuf, String> {
    if is_rooted(path) {
        return Err(format!(
            "readFile: absolute paths are not allowed: '{}'",
            path
        ));
    }
    let project_canonical = Path::new(project_dir)
        .canonicalize()
        .map_err(|e| format!("readFile: failed to resolve project directory: {}", e))?;
    let resolved = project_canonical
        .join(path)
        .canonicalize()
        .map_err(|e| format!("readFile: failed to resolve '{}': {}", path, e))?;
    if !resolved.starts_with(&project_canonical) {
        return Err(format!(
            "readFile: path '{}' escapes project directory",
            path
        ));
    }
    Ok(resolved)
}

/// Registers the `readFile(path)` function in the minijinja environment.
///
/// Security: rejects absolute paths and path traversals that escape
/// the project directory (e.g. `../../../etc/passwd`) — see
/// [`resolve_contained_path`].
fn register_readfile_function(
    env: &mut minijinja::Environment<'_>,
    project_dir: &str,
    budget: Arc<limits::OutputBudget>,
    cache: Arc<Mutex<ReadFileCache>>,
) {
    let project_dir = project_dir.to_string();
    let max_bytes = budget.cap();
    env.add_function(
        "readFile",
        move |path: String| -> Result<String, minijinja::Error> {
            let resolved = resolve_contained_path(&project_dir, &path).map_err(|msg| {
                minijinja::Error::new(minijinja::ErrorKind::InvalidOperation, msg)
            })?;
            // Each call's contents land in the output where its marker is
            // written, after the render; charged here, a call that would
            // carry the output over the limit is refused at its own line.
            let refuse = || {
                minijinja::Error::new(
                    minijinja::ErrorKind::InvalidOperation,
                    format!("{} of {} bytes reading {:?}", OUTPUT_TAG, max_bytes, path),
                )
            };
            let mut cache = cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(&id) = cache.by_path.get(&resolved) {
                let held = cache.get(id).map_or(0, str::len);
                if !budget.charge(held) {
                    return Err(refuse());
                }
                return Ok(readfile_marker(id));
            }
            // Sized before it is read: what every file read so far holds,
            // plus this one, may not pass the output limit.
            let size = std::fs::metadata(&resolved).map(|m| m.len()).unwrap_or(0);
            if (cache.bytes as u64).saturating_add(size) > max_bytes as u64 {
                return Err(refuse());
            }

            let content = std::fs::read_to_string(&resolved).map_err(|e| {
                minijinja::Error::new(
                    minijinja::ErrorKind::InvalidOperation,
                    format!("readFile: failed to read '{}': {}", path, e),
                )
            })?;

            if !budget.charge(content.len()) {
                return Err(refuse());
            }
            let id = cache.add(content);
            cache.by_path.insert(resolved, id);
            Ok(readfile_marker(id))
        },
    );
}

/// Registers a filesystem template loader for `{% import %}` and `{% include %}`.
///
/// Resolves template paths relative to `project_dir` (the directory containing
/// the Pulumi.yaml being processed). Paths with `..` components are resolved
/// naturally — `../environment.j2` from `stacks/bucket1/` finds
/// `stacks/environment.j2` or walks further up the tree.
///
/// The `root_directory` acts as an additional search base: if a template is not
/// found relative to `project_dir`, it is tried relative to `root_directory`.
/// This supports the common pattern where shared templates live at the repo root.
///
/// Containment is the boundary: a candidate is served only when its own
/// canonicalized path lies inside the stack directory or the render root.
/// Within that tree an include is any UTF-8 text file up to
/// [`MAX_INCLUDE_BYTES`]; a rooted name is refused before a path is built.
fn register_template_loader(
    env: &mut minijinja::Environment<'_>,
    project_dir: &str,
    root_directory: &str,
) {
    let base_dir = project_dir.to_string();
    let root_dir = if root_directory.is_empty() {
        project_dir.to_string()
    } else {
        root_directory.to_string()
    };
    // Canonicalize the containment roots ONCE. A resolved template must stay
    // within one of these after its own symlinks are resolved — otherwise a
    // template controlled by an untrusted author (e.g. a PR's Pulumi.yaml)
    // could `{% include '../../../secret.yaml' %}` to read and inline any
    // yaml/j2 file on the host (LFI / secret exfiltration). SECURITY-CRITICAL.
    let allowed_roots: Vec<PathBuf> = [base_dir.as_str(), root_dir.as_str()]
        .iter()
        .filter_map(|d| Path::new(d).canonicalize().ok())
        .collect();

    // What one candidate path turned out to be. `Escaped` is kept apart from
    // `Missing` because they mean opposite things to the author: one file is
    // not there, the other is there and will not be served.
    enum Candidate {
        Missing,
        Escaped,
        NotText,
        TooLarge,
        Content(String),
    }

    // Read a candidate only if it canonicalizes to a path CONTAINED in an
    // allowed root. canonicalize() resolves `..` and symlinks first, so an
    // escaping traversal or a symlink pointing outside the tree is rejected.
    let resolve = move |candidate: PathBuf| -> Candidate {
        let Ok(canonical) = candidate.canonicalize() else {
            return Candidate::Missing;
        };
        if !allowed_roots.iter().any(|root| canonical.starts_with(root)) {
            return Candidate::Escaped;
        }
        // The size is decided from the metadata, before any read, so an
        // oversized file costs one `stat` and never an allocation; a
        // directory is as absent to an include as it always was.
        let Ok(meta) = std::fs::metadata(&canonical) else {
            return Candidate::Missing;
        };
        if !meta.is_file() {
            return Candidate::Missing;
        }
        if meta.len() > MAX_INCLUDE_BYTES {
            return Candidate::TooLarge;
        }
        let Ok(bytes) = std::fs::read(&canonical) else {
            return Candidate::Missing;
        };
        // Validated in place: one allocation, the same as `read_to_string`.
        match String::from_utf8(bytes) {
            Ok(content) => Candidate::Content(content),
            Err(_) => Candidate::NotText,
        }
    };

    // A refusal crosses the render as the detail of a `BadInclude`: the VM
    // returns that kind verbatim, where it folds a loader's `TemplateNotFound`
    // into its own message and the reason would be lost. Built only when
    // refusing — the success path allocates the file's contents and nothing
    // else, as before.
    fn refuse(reason: IncludeRefusal) -> minijinja::Error {
        minijinja::Error::new(minijinja::ErrorKind::BadInclude, reason.to_string())
    }

    env.set_loader(move |name: &str| {
        if name.chars().any(char::is_control) {
            return Err(refuse(IncludeRefusal::BadName {
                name: name.to_string(),
            }));
        }
        if is_rooted(name) {
            return Err(refuse(IncludeRefusal::AbsolutePath {
                name: name.to_string(),
            }));
        }

        // Relative to project_dir first (handles local and .. paths that stay
        // inside the tree, e.g. '../environment.j2' at the repo root), then the
        // render root (shared templates), then the name stripped of leading
        // ../ against the render root — '../environment.j2' from a subdir
        // resolving to the project root.
        let stripped = name.trim_start_matches("../").trim_start_matches("..\\");
        let candidates = [
            Some(Path::new(&base_dir).join(name)),
            (root_dir != base_dir).then(|| Path::new(&root_dir).join(name)),
            (stripped != name).then(|| Path::new(&root_dir).join(stripped)),
        ];
        // A file that exists where the author named it answers at once,
        // served or refused: falling through to the render root would serve
        // a different file under the same name, silently.
        let mut escaped = false;
        for candidate in candidates.into_iter().flatten() {
            match resolve(candidate) {
                Candidate::Content(content) => {
                    // The same slice rewrite the file being rendered gets.
                    return match prepass::prepare(&content, name) {
                        Ok(Cow::Borrowed(_)) => Ok(Some(content)),
                        Ok(Cow::Owned(rewritten)) => Ok(Some(rewritten)),
                        Err(refusal) => Err(minijinja::Error::new(
                            minijinja::ErrorKind::InvalidOperation,
                            format!("{} (in {}, line {})", refusal.message, name, refusal.line),
                        )),
                    };
                }
                Candidate::NotText => {
                    return Err(refuse(IncludeRefusal::NotText {
                        name: name.to_string(),
                    }))
                }
                Candidate::TooLarge => {
                    return Err(refuse(IncludeRefusal::TooLarge {
                        name: name.to_string(),
                    }))
                }
                Candidate::Escaped => escaped = true,
                Candidate::Missing => {}
            }
        }
        if escaped {
            return Err(refuse(IncludeRefusal::EscapesSandbox {
                name: name.to_string(),
            }));
        }
        Ok(None) // genuinely absent: the VM names it, and `ignore missing` still applies
    });
}

// ---------------------------------------------------------------------------
// Custom Jinja Filters (B.7)
// ---------------------------------------------------------------------------

fn register_custom_filters(env: &mut minijinja::Environment<'_>) {
    compat::builtins(env);
    // A value that cannot be serialised is an error, as it is for `tojson`:
    // an empty string in its place is a broken template that renders green.
    env.add_filter(
        "to_json",
        |v: minijinja::Value| -> Result<String, minijinja::Error> {
            serde_json::to_string(&v)
                .map(yaml_safe_json)
                .map_err(|e| json_error(&e))
        },
    );

    // Jinja2 spells this `tojson` (no underscore); `to_json` above is the
    // Ansible/Salt spelling. Templates ported from Jinja2 — which is all of
    // them — failed with "unknown filter: tojson", and because a render error
    // is reported per file the stack then read as *missing* rather than
    // broken. Same class as the `indent` kwargs gap fixed in 0.5.19: the
    // semantics were already here, under a name real templates never use.

    env.add_filter(
        "to_yaml",
        |v: minijinja::Value| -> Result<String, minijinja::Error> {
            serde_yaml::to_string(&v).map_err(|e| {
                minijinja::Error::new(
                    minijinja::ErrorKind::InvalidOperation,
                    format!("to_yaml could not serialise value: {e}"),
                )
            })
        },
    );
    env.add_filter("base64_encode", |s: String| -> String {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.encode(s.as_bytes())
    });
    env.add_filter(
        "base64_decode",
        |s: String| -> Result<String, minijinja::Error> {
            use base64::Engine;
            base64::engine::general_purpose::STANDARD
                .decode(s.as_bytes())
                .map_err(|e| {
                    minijinja::Error::new(
                        minijinja::ErrorKind::InvalidOperation,
                        format!(
                            "base64 decode failed: {}",
                            crate::eval::builtins::base64_decode_error_text(&e)
                        ),
                    )
                })
                .and_then(|bytes| {
                    String::from_utf8(bytes).map_err(|e| {
                        minijinja::Error::new(
                            minijinja::ErrorKind::InvalidOperation,
                            format!("base64 decode produced invalid UTF-8: {}", e),
                        )
                    })
                })
        },
    );

    // Jinja2 authors write `indent(width=2, first=True)`. minijinja's builtin
    // is positional-only, so the kwargs map lands in `width` and fails with
    // "cannot convert map to usize". Accept both spellings; the positional
    // form keeps the builtin's exact semantics.

    // Three Jinja2 string filters minijinja does not carry. A template that
    // names one fails the render, and because a render fault is reported per
    // file the stack then reads as unrenderable rather than as using a filter
    // the engine lacks -- the same shape as the `tojson` gap closed in 0.5.20.
    //
    // Semantics are Jinja2's, pinned against it rather than against its prose:
    // `truncate`'s leeway and word-boundary rule, `center`'s asymmetric pad,
    // and `wordwrap`'s hyphen breaking are each odd enough to get wrong by
    // reading the documentation. Every case in the tests carries the value the
    // reference implementation produces.

    // Jinja2's own filters, tests, globals and methods where minijinja's
    // differ or are missing; registered last so they replace the builtins.
    compat::register(env);
}

/// Jinja2's `tojson`, including its optional `indent`.
///
/// Jinja2 accepts `tojson`, `tojson(2)` and `tojson(indent=2)`; a
/// positional-only registration would reproduce, for this filter, exactly the
/// "cannot convert map to usize" failure that `indent_compat` exists to
/// prevent. `indent=None`/absent yields the compact form, matching both
/// Jinja2 and the `to_json` spelling above, so the two names agree on every
/// input.
///
/// Serialisation cannot fail for a renderable `Value`, but an unserialisable
/// one returns an error rather than an empty string: a silently empty JSON
/// literal is a corrupt template that renders green.
pub(super) fn tojson_compat(
    state: &minijinja::State<'_, '_>,
    value: minijinja::Value,
    args: &[minijinja::Value],
    kwargs: minijinja::value::Kwargs,
) -> Result<minijinja::Value, minijinja::Error> {
    let indent = match args.first() {
        Some(v) => v.as_i64().map(|n| n.max(0) as u64),
        None => kwargs
            .get::<Option<i64>>("indent")?
            .map(|n| n.max(0) as u64),
    };
    kwargs.assert_all_used()?;

    let rendered = match indent {
        Some(width) => {
            // The indent is written once per nesting level per line, so
            // the text can outgrow the width many times over: the buffer
            // itself refuses to pass the output limit.
            let cap = methods::output_cap(state);
            if width > cap as u64 {
                return Err(output_refused("tojson's indent", width, cap));
            }
            let mut buf = limits::LimitedBuf::new(cap);
            let indent_bytes = " ".repeat(width as usize);
            let fmt = serde_json::ser::PrettyFormatter::with_indent(indent_bytes.as_bytes());
            let mut ser = serde_json::Serializer::with_formatter(&mut buf, fmt);
            let done = serde::Serialize::serialize(&value, &mut ser);
            if buf.over {
                return Err(output_refused(
                    "tojson's output",
                    buf.bytes.len() as u64,
                    cap,
                ));
            }
            let buf = buf.bytes;
            done.map_err(|e| json_error(&e)).and_then(|()| {
                String::from_utf8(buf).map_err(|e| {
                    minijinja::Error::new(
                        minijinja::ErrorKind::InvalidOperation,
                        format!("tojson produced invalid UTF-8: {}", e),
                    )
                })
            })?
        }
        None => serde_json::to_string(&value).map_err(|e| json_error(&e))?,
    };
    Ok(minijinja::Value::from(yaml_safe_json(rendered)))
}

/// JSON that YAML reads back unchanged.
///
/// JSON escapes only C0 control characters. YAML also refuses DEL and the C1
/// controls outright, reads U+0085, U+2028 and U+2029 as line breaks --
/// folding them to a space inside a quoted scalar -- and drops a byte order
/// mark. A value quoted with `tojson` must survive the YAML it is written
/// into, so those characters are written as `\uXXXX` escapes, which JSON and
/// YAML both read as the character itself. They can only occur inside JSON
/// strings, so a plain replacement is exact; text without them is returned
/// as it came, unallocated.
fn yaml_safe_json(json: String) -> String {
    fn unsafe_in_yaml(c: char) -> bool {
        matches!(
            c,
            '\u{7f}'..='\u{9f}' | '\u{2028}' | '\u{2029}' | '\u{feff}' | '\u{fffe}' | '\u{ffff}'
        )
    }
    if !json.contains(unsafe_in_yaml) {
        return json;
    }
    let mut out = String::with_capacity(json.len() + 16);
    for c in json.chars() {
        if unsafe_in_yaml(c) {
            out.push_str(&format!("\\u{:04x}", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

/// A filter that would write past the output limit, classified with it.
#[cold]
#[inline(never)]
fn output_refused(what: &str, size: u64, cap: usize) -> minijinja::Error {
    minijinja::Error::new(
        minijinja::ErrorKind::InvalidOperation,
        format!("{OUTPUT_TAG}: {what} needs {size} bytes, past the {cap}-byte limit"),
    )
}

#[cold]
#[inline(never)]
fn json_error(e: &serde_json::Error) -> minijinja::Error {
    minijinja::Error::new(
        minijinja::ErrorKind::InvalidOperation,
        format!("tojson could not serialise value: {}", e),
    )
}

/// `indent` accepting Jinja2 keyword arguments as well as positional ones.
///
/// Delegates to the builtin semantics: `width` spaces prepended to every
/// non-blank line, `first` also indenting line 1, `blank` also indenting
/// empty lines.
pub(super) fn indent_compat(
    state: &minijinja::State<'_, '_>,
    value: minijinja::Value,
    args: &[minijinja::Value],
    kwargs: minijinja::value::Kwargs,
) -> Result<minijinja::Value, minijinja::Error> {
    // minijinja's builtin took any value as its text, as its `String`
    // argument did here.
    let value = value.to_string();
    let width = match args.first() {
        Some(v) => v.as_i64().unwrap_or(4).max(0) as u64,
        None => kwargs.get::<Option<i64>>("width")?.unwrap_or(4).max(0) as u64,
    };
    let first = match args.get(1) {
        Some(v) => v.is_true(),
        None => kwargs.get::<Option<bool>>("first")?.unwrap_or(false),
    };
    let blank = match args.get(2) {
        Some(v) => v.is_true(),
        None => kwargs.get::<Option<bool>>("blank")?.unwrap_or(false),
    };
    kwargs.assert_all_used()?;

    // The prefix goes on every line: bounded by the output limit, as the
    // width alone and as it accumulates.
    let cap = methods::output_cap(state);
    if width > cap as u64 {
        return Err(output_refused("indent's width", width, cap));
    }
    let prefix = " ".repeat(width as usize);
    let mut out = String::with_capacity(value.len() + prefix.len() * 4);
    for (idx, line) in value.split('\n').enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let indentable = if line.trim().is_empty() { blank } else { true };
        if indentable && (idx > 0 || first) {
            out.push_str(&prefix);
        }
        out.push_str(line);
        if out.len() > cap {
            return Err(output_refused("the indented text", out.len() as u64, cap));
        }
    }
    Ok(minijinja::Value::from(out))
}

/// Byte offset of the `n`-th character, or the string's length when it is
/// shorter than that.
///
/// Slicing a `&str` by a character count needs a boundary, and computing one
/// with `chars().count()` first walks the string twice. Callers here walk it
/// once and keep the offset they pass in.
#[inline]
fn char_boundary(s: &str, n: usize) -> usize {
    s.char_indices().nth(n).map_or(s.len(), |(i, _)| i)
}

/// Jinja2's `truncate(length=255, killwords=False, end='...', leeway=5)`.
///
/// Returns the input BORROWED when it is short enough to keep, which is the
/// overwhelmingly common case: a filter applied to every name in a program
/// must not allocate for the values it leaves alone. The walk stops as soon as
/// the string is known to be too long, so a 4 KB description costs
/// `length + leeway + 1` characters of scanning rather than all of it.
///
/// `length` counts the returned string INCLUDING `end`, and `leeway` is slack
/// on the decision to truncate at all -- a string only a few characters over
/// is returned whole. Both are Jinja2's, and both are easy to misread: the
/// tests carry the reference implementation's answers.
pub(super) fn truncate_compat(
    value: minijinja::Value,
    args: &[minijinja::Value],
    kwargs: minijinja::value::Kwargs,
) -> Result<minijinja::Value, minijinja::Error> {
    let Some(subject) = value.as_str() else {
        return Err(minijinja::Error::new(
            minijinja::ErrorKind::InvalidOperation,
            "truncate: expected a string",
        ));
    };
    let given = match args.first() {
        Some(v) => v.as_i64().unwrap_or(255),
        None => kwargs.get::<Option<i64>>("length")?.unwrap_or(255),
    };
    let length = usize::try_from(given).unwrap_or(0);
    let killwords = match args.get(1) {
        Some(v) => v.is_true(),
        None => kwargs.get::<Option<bool>>("killwords")?.unwrap_or(false),
    };
    let end: Cow<'_, str> = match args.get(2) {
        Some(v) => Cow::Owned(v.as_str().unwrap_or("...").to_owned()),
        None => match kwargs.get::<Option<Cow<'_, str>>>("end")? {
            Some(e) => Cow::Owned(e.into_owned()),
            None => Cow::Borrowed("..."),
        },
    };
    let leeway = match args.get(3) {
        Some(v) => usize::try_from(v.as_i64().unwrap_or(5).max(0)).unwrap_or(5),
        None => kwargs.get::<Option<usize>>("leeway")?.unwrap_or(5),
    };
    kwargs.assert_all_used()?;

    let end_chars = end.chars().count();
    if given < end_chars as i64 {
        // Jinja2 asserts here. An assertion is a crash; a render error names
        // the template and the line, which is the difference between "fix this
        // filter call" and a stack trace out of the engine.
        return Err(minijinja::Error::new(
            minijinja::ErrorKind::InvalidOperation,
            format!("truncate: expected length >= {end_chars}, got {given}"),
        ));
    }

    // One walk. `cut` is at most `limit`, so its offset is always recorded
    // before the early exit fires.
    let cut = length - end_chars;
    let limit = length.saturating_add(leeway);
    let mut cut_at = None;
    let mut seen = 0usize;
    let mut too_long = false;
    for (offset, _) in subject.char_indices() {
        if seen == cut {
            cut_at = Some(offset);
        }
        seen += 1;
        if seen > limit {
            too_long = true;
            break;
        }
    }
    if !too_long {
        // The pass-through path: the value is MOVED out, so a name the filter
        // leaves alone costs no allocation and no copy of its bytes.
        return Ok(value);
    }

    let head = &subject[..cut_at.unwrap_or(subject.len())];
    // Jinja2 drops the partial last word unless `killwords`. Its `rsplit(' ', 1)`
    // yields the whole string when there is no space, which is what `None` means
    // here -- an id with no spaces is truncated at the cut, not emptied.
    let kept = if killwords {
        head
    } else {
        head.rsplit_once(' ').map_or(head, |(before, _)| before)
    };
    let mut out = String::with_capacity(kept.len() + end.len());
    out.push_str(kept);
    out.push_str(&end);
    Ok(minijinja::Value::from(out))
}

/// The most padding `center` will produce for one value.
///
/// `width` comes from the template, so this is the difference between a render
/// error and an allocation the operating system refuses. 1 MiB is the bound the
/// include loader already puts on one piece of template text, and a centred
/// string a megabyte wide is not a thing anybody means.
const MAX_CENTER_PAD: usize = 1024 * 1024;

/// Jinja2's `center(width=80)`, which is Python's `str.center`.
///
/// The pad is NOT symmetric, and not in the obvious direction: CPython gives
/// the extra space to the left when `marg & width & 1`, so `'ab'.center(5)` is
/// `"  ab "` while `'x'.center(4)` is `" x  "`. Reproduced rather than
/// approximated -- a centred string is usually going into a banner somebody
/// diffs.
///
/// A string already at or past `width` is returned borrowed.
pub(super) fn center_compat(
    value: minijinja::Value,
    args: &[minijinja::Value],
    kwargs: minijinja::value::Kwargs,
) -> Result<minijinja::Value, minijinja::Error> {
    // The reference COERCES here rather than refusing: `center` is
    // `soft_str(value).center(width)`, so `{{ count | center(8) }}` centres the
    // number. Refusing it would fail a template that works under every other
    // Jinja toolchain, which is the whole failure mode this release removes.
    // `truncate` and `wordwrap` genuinely RAISE on a non-string in the reference,
    // so those two keep their errors -- verified against it, not assumed.
    //
    // The rendering is minijinja's, so a value reads the same through this
    // filter as it does written bare in the template. Where minijinja and
    // CPython spell a value differently -- `none` against `None` -- that
    // difference is the engine's everywhere and is not papered over here.
    let owned: Cow<'_, str> = match value.as_str() {
        Some(s) => Cow::Borrowed(s),
        None => Cow::Owned(value.to_string()),
    };
    let subject: &str = &owned;
    let width = match args.first() {
        Some(v) => usize::try_from(v.as_i64().unwrap_or(80).max(0)).unwrap_or(80),
        None => kwargs.get::<Option<usize>>("width")?.unwrap_or(80),
    };
    kwargs.assert_all_used()?;

    // Stop counting once the string cannot need padding.
    let mut chars = 0usize;
    for _ in subject.chars() {
        chars += 1;
        if chars >= width {
            // Already wide enough. A string is moved through untouched; anything
            // else is returned as the text it renders to, which is what the
            // reference produces.
            return Ok(match owned {
                Cow::Borrowed(_) => value,
                Cow::Owned(s) => minijinja::Value::from(s),
            });
        }
    }
    let marg = width - chars;
    if marg > MAX_CENTER_PAD {
        // `width` is author-controlled and this is the only one of the three
        // filters that ALLOCATES from it. Unbounded, `center(10**18)` is an
        // allocation of that many bytes, which aborts the process rather than
        // failing a render -- found by the security suite before it shipped.
        // A bound turns a crash into a message naming the template.
        return Err(minijinja::Error::new(
            minijinja::ErrorKind::InvalidOperation,
            format!(
                "center: a width of {width} would pad {marg} characters, over \
                 the {MAX_CENTER_PAD} this engine will produce in one value"
            ),
        ));
    }
    // The padding itself is `str.center`'s, shared with the method.
    let padded = methods::pad(
        subject,
        width,
        ' ',
        methods::Align::Center,
        usize::MAX,
        "center",
    )?;
    Ok(minijinja::Value::from(padded.into_owned()))
}

/// The most text `wordwrap` will produce for one value.
///
/// `wrapstring` is author-controlled and goes in ONCE PER LINE, and the line
/// count is the subject divided by `width` -- so the output is the product of
/// two things a template chooses, not a function of its own size. Measured
/// before this bound existed: an 11 KiB template with `width=1` and a 1 KiB
/// separator produced 5 MB, an amplification of 452x, and it scales linearly in
/// both factors. Neither `truncate` nor `center` can amplify like this: one
/// appends its `end` once, and the other's pad has its own bound.
///
/// Checked as the output grows rather than estimated up front, so it holds for
/// any future path that writes here too.
const MAX_WRAPPED_OUTPUT: usize = 8 * 1024 * 1024;

/// Jinja2's `wordwrap(width=79, break_long_words=True, wrapstring=None,
/// break_on_hyphens=True)`.
///
/// Jinja2 delegates to Python's `textwrap`, which is a two-stage algorithm
/// rather than a greedy scan: it first splits a line into CHUNKS -- a run of
/// whitespace is a chunk of its own, and a hyphen ends a chunk only under a
/// specific rule -- and then fills lines from those chunks. A greedy
/// implementation gets realistic widths right and then disagrees on hyphenated
/// words and narrow widths, which is worse than not having the filter at all: a
/// template would render differently here than under every other Jinja
/// toolchain, and silently. So both stages are reproduced, and the whole
/// parameter space is held to the reference by the differential corpus in
/// `tests/jinja_string_filter_tests.rs`.
///
/// Chunks borrow the input, so no word is copied. One allocation for the
/// result, sized from the input, and one reused chunk buffer for the render.
pub(super) fn wordwrap_compat(
    value: minijinja::Value,
    args: &[minijinja::Value],
    kwargs: minijinja::value::Kwargs,
) -> Result<minijinja::Value, minijinja::Error> {
    let Some(subject) = value.as_str() else {
        return Err(minijinja::Error::new(
            minijinja::ErrorKind::InvalidOperation,
            "wordwrap: expected a string",
        ));
    };
    let width = match args.first() {
        Some(v) => v.as_i64().unwrap_or(79),
        None => kwargs.get::<Option<i64>>("width")?.unwrap_or(79),
    };
    // textwrap's own refusal, which Jinja2 lets through.
    let width = usize::try_from(width)
        .ok()
        .filter(|w| *w > 0)
        .ok_or_else(|| {
            minijinja::Error::new(
                minijinja::ErrorKind::InvalidOperation,
                format!("invalid width {width} (must be > 0)"),
            )
        })?;
    let break_long_words = match args.get(1) {
        Some(v) => v.is_true(),
        None => kwargs
            .get::<Option<bool>>("break_long_words")?
            .unwrap_or(true),
    };
    let wrapstring: Cow<'_, str> = match args.get(2) {
        Some(v) => match v.as_str() {
            Some(s) => Cow::Owned(s.to_owned()),
            None => Cow::Borrowed("\n"), // Jinja2's None => the environment newline
        },
        None => match kwargs.get::<Option<Cow<'_, str>>>("wrapstring")? {
            Some(w) => Cow::Owned(w.into_owned()),
            None => Cow::Borrowed("\n"),
        },
    };
    let break_on_hyphens = match args.get(3) {
        Some(v) => v.is_true(),
        None => kwargs
            .get::<Option<bool>>("break_on_hyphens")?
            .unwrap_or(true),
    };
    kwargs.assert_all_used()?;

    let mut out = String::with_capacity(subject.len() + subject.len() / width + 8);
    let mut chunks: Vec<&str> = Vec::new();
    let mut first = true;
    for line in subject.split('\n') {
        if !first {
            out.push_str(&wrapstring);
        }
        first = false;
        if line.is_empty() {
            continue;
        }
        chunks.clear();
        split_chunks(line, break_on_hyphens, &mut chunks);
        if let Err(reached) = fill_chunks(
            &mut chunks,
            width,
            break_long_words,
            break_on_hyphens,
            &wrapstring,
            &mut out,
        ) {
            return Err(minijinja::Error::new(
                minijinja::ErrorKind::InvalidOperation,
                format!(
                    "wordwrap: a width of {width} with a {}-byte separator would \
                     produce at least {reached} bytes for one value, over the \
                     {MAX_WRAPPED_OUTPUT} this engine will emit",
                    wrapstring.len()
                ),
            ));
        }
    }
    Ok(minijinja::Value::from(out))
}

/// The characters `textwrap`'s word rule counts as letters: word characters
/// that are not digits, i.e. letters and `_`.
#[inline]
fn is_wordish(c: char) -> bool {
    (c.is_alphanumeric() && !c.is_numeric()) || c == '_'
}

/// One line into `textwrap`'s chunks, each borrowed from `line`.
///
/// A run of whitespace is its own chunk, because the fill stage counts it toward
/// the width and may drop it at a line edge. A hyphen ends a chunk only when two
/// letters precede it, or letter-hyphen-letter does, AND a letter follows with an
/// optional hyphen between -- `textwrap`'s rule, and the reason `well-known`
/// splits at width 6 while `a-b-c-d` splits only after `a-b-`.
fn split_chunks<'a>(line: &'a str, break_on_hyphens: bool, out: &mut Vec<&'a str>) {
    // A three-character rolling window stands in for the regex lookbehind, so
    // the line is walked once and no Vec<char> is built.
    let mut back: [Option<char>; 3] = [None; 3];
    let mut start = 0usize;
    let mut in_ws: Option<bool> = None;
    for (offset, ch) in line.char_indices() {
        let ws = ch.is_whitespace();
        if in_ws.is_some_and(|prev| prev != ws) {
            out.push(&line[start..offset]);
            start = offset;
        }
        in_ws = Some(ws);

        if break_on_hyphens && ch == '-' {
            let behind_two = back[0].is_some_and(is_wordish) && back[1].is_some_and(is_wordish);
            let behind_alt = back[0].is_some_and(is_wordish)
                && back[1] == Some('-')
                && back[2].is_some_and(is_wordish);
            if behind_two || behind_alt {
                let rest = &line[offset + ch.len_utf8()..];
                let mut ahead = rest.chars();
                let ahead_ok = match (ahead.next(), ahead.next(), ahead.next()) {
                    (Some(a), Some(b), _) if is_wordish(a) && is_wordish(b) => true,
                    (Some(a), Some('-'), Some(c)) if is_wordish(a) && is_wordish(c) => true,
                    _ => false,
                };
                if ahead_ok {
                    let cut = offset + ch.len_utf8();
                    out.push(&line[start..cut]);
                    start = cut;
                    in_ws = None;
                }
            }
        }
        back[2] = back[1];
        back[1] = back[0];
        back[0] = Some(ch);
    }
    if start < line.len() {
        out.push(&line[start..]);
    }
}

/// `textwrap`'s fill stage: greedy over chunks, dropping whitespace at a line
/// edge and splitting a chunk wider than the line when asked to.
///
/// The head chunk is re-sliced in place when a long word is split, which is how
/// the reference makes progress without copying. Every iteration either emits a
/// line or advances the cursor, so this terminates on any input -- and the fuzz
/// target asserts it.
fn fill_chunks(
    chunks: &mut [&str],
    width: usize,
    break_long_words: bool,
    break_on_hyphens: bool,
    wrapstring: &str,
    out: &mut String,
) -> Result<(), usize> {
    let mut i = 0usize;
    let mut wrote_line = false;
    while i < chunks.len() {
        // Whitespace opening a continuation line is dropped.
        if wrote_line && chunks[i].trim().is_empty() {
            i += 1;
            if i >= chunks.len() {
                break;
            }
        }
        let line_start = i;
        let mut taken = 0usize;
        let mut len = 0usize;
        while i < chunks.len() {
            let l = chunks[i].chars().count();
            if len + l <= width {
                len += l;
                i += 1;
                taken += 1;
            } else {
                break;
            }
        }
        let mut long_head: Option<&str> = None;
        if i < chunks.len() && chunks[i].chars().count() > width {
            let space_left = width - len;
            if break_long_words {
                let chunk = chunks[i];
                let mut end = space_left;
                if break_on_hyphens && chunk.chars().count() > space_left {
                    // Break after the last hyphen within the space left, but
                    // only when something other than hyphens precedes it.
                    if let Some(h) = last_hyphen_before(chunk, space_left) {
                        if h > 0 && chunk.chars().take(h).any(|c| c != '-') {
                            end = h + 1;
                        }
                    }
                }
                let cut = char_boundary(chunk, end);
                let (head, tail) = chunk.split_at(cut);
                long_head = Some(head);
                chunks[i] = tail;
            } else if taken == 0 {
                // Nothing on the line yet, so the word takes it whole.
                taken = 1;
                i += 1;
            }
        }
        // Trailing whitespace is dropped -- but a zero-width long-word fragment
        // is dropped FIRST, which is what leaves a trailing space on some lines
        // the reference produces.
        let mut end_chunk = line_start + taken;
        if long_head.is_some_and(str::is_empty) {
            long_head = None;
        } else if long_head.is_none()
            && end_chunk > line_start
            && chunks[end_chunk - 1].trim().is_empty()
        {
            end_chunk -= 1;
        }
        let emitted = end_chunk > line_start || long_head.is_some();
        if emitted {
            if wrote_line {
                if out.len() + wrapstring.len() > MAX_WRAPPED_OUTPUT {
                    return Err(out.len() + wrapstring.len());
                }
                out.push_str(wrapstring);
            }
            for chunk in &chunks[line_start..end_chunk] {
                out.push_str(chunk);
            }
            if let Some(head) = long_head {
                out.push_str(head);
            }
            wrote_line = true;
        }
        if i == line_start && !emitted {
            break; // unreachable, and never an infinite loop if it is not
        }
    }
    Ok(())
}

/// Character index of the last `-` strictly before character `limit`.
#[inline]
fn last_hyphen_before(s: &str, limit: usize) -> Option<usize> {
    let mut found = None;
    for (n, c) in s.chars().enumerate() {
        if n >= limit {
            break;
        }
        if c == '-' {
            found = Some(n);
        }
    }
    found
}

// ---------------------------------------------------------------------------
// Core-Level API Entry Point (B.9)
// ---------------------------------------------------------------------------

/// Parses a template with a preprocessor applied first (static dispatch, no boxing).
pub fn parse_template_with_preprocessor<P: TemplatePreprocessor>(
    source: &str,
    preprocessor: &P,
    span: Option<crate::syntax::Span>,
) -> (
    crate::ast::template::TemplateDecl<'static>,
    crate::diag::Diagnostics,
) {
    let mut diags = crate::diag::Diagnostics::new();

    let effective_source = match preprocessor.preprocess(source, "Pulumi.yaml") {
        Ok(output) => output,
        Err(e) => {
            diags.error(span, format!("Template pre-processing error: {}", e), "");
            return (crate::ast::template::TemplateDecl::new(), diags);
        }
    };

    let (template, parse_diags) =
        crate::ast::parse::parse_template(effective_source.as_ref(), span);
    diags.extend(parse_diags);
    (template, diags)
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- has_jinja_syntax ----

    #[test]
    fn test_has_jinja_syntax_expression() {
        assert!(has_jinja_syntax("{{ var }}"));
    }

    #[test]
    fn test_has_jinja_syntax_block() {
        assert!(has_jinja_syntax("{% if true %}yes{% endif %}"));
    }

    #[test]
    fn test_has_jinja_syntax_comment() {
        assert!(has_jinja_syntax("{# a comment #}"));
    }

    #[test]
    fn test_has_jinja_syntax_plain_yaml() {
        assert!(!has_jinja_syntax("name: test\nruntime: yaml\n"));
    }

    #[test]
    fn test_has_jinja_syntax_pulumi_interp() {
        // Pulumi ${} syntax should NOT trigger Jinja
        assert!(!has_jinja_syntax("name: ${resource.id}"));
    }

    #[test]
    fn test_has_jinja_syntax_single_brace() {
        // Single braces are not Jinja
        assert!(!has_jinja_syntax("{ key: value }"));
    }

    #[test]
    fn the_jinja_pass_is_on_unless_turned_off_exactly() {
        assert_eq!(jinja_enabled_from(None), Ok(true));
        assert_eq!(jinja_enabled_from(Some("")), Ok(true));
        assert_eq!(jinja_enabled_from(Some("on")), Ok(true));
        assert_eq!(jinja_enabled_from(Some("off")), Ok(false));
        for bad in ["OFF", "false", "0", " off", "off\n", "no"] {
            let err = jinja_enabled_from(Some(bad)).unwrap_err();
            assert!(err.starts_with("PULUMI_YAML_JINJA="), "{err}");
        }
    }

    // ---- classify_yaml_error ----

    #[test]
    fn test_classify_yaml_mapping_not_allowed() {
        let (kind, suggestion) =
            classify_yaml_error("mapping values are not allowed here", "foo:bar");
        assert_eq!(kind, RenderErrorKind::YamlSyntax);
        assert!(suggestion.unwrap().contains("space after ':'"));
    }

    #[test]
    fn test_classify_yaml_block_sequence() {
        let (kind, suggestion) = classify_yaml_error(
            "block sequence entries are not allowed in this context",
            "  - item",
        );
        assert_eq!(kind, RenderErrorKind::YamlIndentation);
        assert!(suggestion.unwrap().contains("indentation"));
    }

    #[test]
    fn test_classify_yaml_duplicate_key() {
        let (kind, suggestion) = classify_yaml_error("found duplicate key", "key: value");
        assert_eq!(kind, RenderErrorKind::YamlDuplicateKey);
        assert!(suggestion.unwrap().contains("loop.index"));
    }

    #[test]
    fn test_classify_yaml_jinja_residue() {
        let (kind, suggestion) = classify_yaml_error("some error", "name: {{ var }}");
        assert_eq!(kind, RenderErrorKind::YamlSyntax);
        assert!(suggestion.unwrap().contains("quoting"));
    }

    #[test]
    fn test_classify_yaml_unknown_error() {
        let (kind, suggestion) = classify_yaml_error("something went wrong", "plain line");
        assert_eq!(kind, RenderErrorKind::YamlSyntax);
        assert!(suggestion.is_none());
    }

    // ---- format_rich ----

    #[test]
    fn test_format_rich_basic() {
        let diag = RenderDiagnostic {
            kind: RenderErrorKind::JinjaSyntax,
            line: 5,
            column: 3,
            end_column: 0,
            source_line: "{% bad %}",
            expression: "",
            message: "syntax error".to_string(),
            suggestion: None,
            origin: None,
        };
        let formatted = diag.format_rich("Pulumi.yaml");
        assert!(formatted.contains("Pulumi.yaml:5:3: error: syntax error"));
        assert!(formatted.contains("5 | {% bad %}"));
        assert!(!formatted.contains("suggestion:"));
    }

    #[test]
    fn test_format_rich_with_suggestion() {
        let diag = RenderDiagnostic {
            kind: RenderErrorKind::JinjaUndefinedVariable,
            line: 2,
            column: 0,
            end_column: 0,
            source_line: "name: {{ unknown }}",
            expression: "",
            message: "undefined variable".to_string(),
            suggestion: Some("Check variable name"),
            origin: None,
        };
        let formatted = diag.format_rich("test.yaml");
        assert!(formatted.contains("suggestion: Check variable name"));
    }

    #[test]
    fn test_format_rich_empty_source_line() {
        let diag = RenderDiagnostic {
            kind: RenderErrorKind::JinjaSyntax,
            line: 1,
            column: 0,
            end_column: 0,
            source_line: "",
            expression: "",
            message: "error".to_string(),
            suggestion: None,
            origin: None,
        };
        let formatted = diag.format_rich("test.yaml");
        // Should not contain a source line section
        assert!(!formatted.contains(" | "));
    }

    #[test]
    fn test_format_rich_caret_under_the_expression() {
        let diag = RenderDiagnostic {
            kind: RenderErrorKind::JinjaUndefinedVariable,
            line: 24,
            column: 21,
            end_column: 28,
            source_line: "  mhda_project: {{ mapping[key] }}",
            expression: "mapping",
            message: "undefined value".to_string(),
            suggestion: None,
            origin: None,
        };
        let formatted = diag.format_rich("Pulumi.yaml");
        let lines: Vec<&str> = formatted.lines().collect();
        assert_eq!(lines[0], "Pulumi.yaml:24:21: error: undefined value");
        assert_eq!(
            lines[1],
            "  24 | \u{20}\u{20}mhda_project: {{ mapping[key] }}"
        );
        assert_eq!(lines[2], "     |                     ^^^^^^^");
        let caret_at = lines[2].find('^').unwrap_or(0) - lines[2].find('|').unwrap_or(0) - 2;
        assert_eq!(caret_at, 20, "the caret starts under column 21");
    }

    #[test]
    fn test_format_rich_caret_is_measured_in_characters() {
        let diag = RenderDiagnostic {
            kind: RenderErrorKind::JinjaUndefinedVariable,
            line: 1,
            column: 15,
            end_column: 19,
            source_line: "日本語: {{ nope }}",
            expression: "nope",
            message: "undefined value".to_string(),
            suggestion: None,
            origin: None,
        };
        let formatted = diag.format_rich("t.yaml");
        let caret_row = formatted.lines().nth(2).unwrap_or("");
        // Three ideographs then ": {{ " — fourteen bytes, eight characters —
        // so the caret sits at character 8, not at byte 14.
        let visual = caret_row.find('^').unwrap_or(0) - caret_row.find('|').unwrap_or(0) - 2;
        assert_eq!(visual, 8);
    }

    // ---- locating the expression ----

    fn strict_ctx<'a>(
        config: &'a HashMap<String, String>,
        extra: &'a HashMap<String, String>,
    ) -> JinjaContext<'a> {
        JinjaContext {
            project_name: "test",
            stack_name: "dev",
            cwd: "/tmp",
            organization: "",
            root_directory: "",
            config,
            project_dir: "",
            undefined: UndefinedMode::Strict,
            provider_templated_packages: &[],
            extra,
            limits: crate::jinja::JinjaLimits::default(),
        }
    }

    fn fail<'s>(source: &'s str) -> RenderDiagnostic<'s> {
        let config = HashMap::new();
        let extra = HashMap::new();
        let ctx = strict_ctx(&config, &extra);
        let Err(diag) = JinjaPreprocessor::new(&ctx).render(source, "t.yaml") else {
            panic!("the fixture must fail to render")
        };
        diag
    }

    #[test]
    fn an_undefined_name_is_located_to_the_character() {
        let diag = fail("a: 1\nname: {{ unknown_var }}\n");
        assert_eq!(diag.kind, RenderErrorKind::JinjaUndefinedVariable);
        assert_eq!((diag.line, diag.column, diag.end_column), (2, 10, 21));
        assert_eq!(diag.expression, "unknown_var");
        assert_eq!(diag.source_line, "name: {{ unknown_var }}");
        // Named, and with no location suffix: the location is in the fields.
        assert_eq!(diag.message, "undefined value: `unknown_var`");
    }

    #[test]
    fn a_failed_subscript_names_the_whole_lookup() {
        let diag = fail("x: {{ a.b[c] }}\n");
        assert_eq!(diag.kind, RenderErrorKind::JinjaUndefinedVariable);
        assert!(diag.column > 0);
        let col = (diag.column - 1) as usize;
        assert_eq!(
            &diag.source_line[col..col + diag.expression.len()],
            diag.expression
        );
    }

    #[test]
    fn a_filter_error_is_located_too() {
        let diag = fail("x: {{ 1 | no_such_filter }}\n");
        assert_eq!(diag.line, 1);
        assert!(diag.message.contains("no_such_filter"));
    }

    #[test]
    fn the_first_and_last_lines_locate_alike() {
        let first = fail("{{ nope }}\nb: 2\n");
        assert_eq!((first.line, first.column), (1, 4));
        assert_eq!(first.expression, "nope");
        let last = fail("a: 1\nb: 2\n{{ nope }}");
        assert_eq!((last.line, last.column), (3, 4));
        assert_eq!(last.expression, "nope");
    }

    #[test]
    fn a_multi_byte_prefix_keeps_the_column_a_byte_offset_into_the_line() {
        let diag = fail("é: {{ nope }}\n");
        let col = (diag.column - 1) as usize;
        assert_eq!(&diag.source_line[col..col + 4], "nope");
        assert_eq!(diag.column, 8, "é is two bytes; the column indexes bytes");
    }

    #[test]
    fn the_expression_and_the_line_borrow_the_source() {
        let source = String::from("a: 1\nname: {{ unknown_var }}\n");
        let diag = fail(&source);
        let start = source.as_ptr() as usize;
        let end = start + source.len();
        assert!((start..end).contains(&(diag.source_line.as_ptr() as usize)));
        assert!((start..end).contains(&(diag.expression.as_ptr() as usize)));
    }

    #[test]
    fn a_range_the_source_does_not_agree_with_degrades_to_no_column() {
        // The compiled text is not the source: passthrough escaping rewrote
        // it, so the range indexes different bytes. The line still names the
        // fault; the column and expression must not lie about where.
        let source = "a: 1\nb: {{ nope }}\n";
        let rewritten = "a: 1\nb: {% raw %}{{ ref('m') }}{% endraw %}{{ nope }}\n";
        let mut env = minijinja::Environment::new();
        env.set_undefined_behavior(minijinja::UndefinedBehavior::Strict);
        env.add_template("t", rewritten).expect("compiles");
        let err = env
            .get_template("t")
            .expect("registered")
            .render(minijinja::context! {})
            .expect_err("nope is undefined");
        let diag = build_render_diagnostic(source, Compiled::plain(rewritten), "t", &err);
        assert_eq!(diag.line, 2);
        assert_eq!((diag.column, diag.end_column), (0, 0));
        assert_eq!(diag.expression, "");
        assert_eq!(diag.source_line, "b: {{ nope }}");
    }

    #[test]
    fn an_error_with_no_range_has_no_column() {
        let err = minijinja::Error::new(minijinja::ErrorKind::InvalidOperation, "x");
        let diag = build_render_diagnostic("a: 1\n", Compiled::plain("a: 1\n"), "t", &err);
        assert_eq!((diag.line, diag.column, diag.end_column), (0, 0, 0));
        assert_eq!(diag.expression, "");
        assert_eq!(diag.message, "x");
    }

    #[test]
    fn a_message_without_detail_is_the_kind() {
        let err = minijinja::Error::from(minijinja::ErrorKind::UndefinedError);
        let diag = build_render_diagnostic("", Compiled::plain(""), "t", &err);
        assert_eq!(diag.message, "undefined value");
    }

    // ---- includes ----

    /// A render whose stack directory and render root may differ — the
    /// shape every nested stack has.
    fn render_in_roots(
        project: &std::path::Path,
        root: &std::path::Path,
        source: &str,
    ) -> Result<String, String> {
        let p = project.to_str().expect("utf-8 path").to_string();
        let r = root.to_str().expect("utf-8 path").to_string();
        let config = HashMap::new();
        let extra = HashMap::new();
        let ctx = JinjaContext {
            project_dir: &p,
            root_directory: &r,
            cwd: &p,
            ..strict_ctx(&config, &extra)
        };
        JinjaPreprocessor::new(&ctx)
            .render(source, "Pulumi.yaml")
            .map(|r| r.into_owned())
            .map_err(|e| format!("{:?}|{}", e.kind, e.message))
    }

    fn render_in(dir: &std::path::Path, source: &str) -> Result<String, String> {
        render_in_roots(dir, dir, source)
    }

    /// A repo root with `images/app/VERSION` and a stack three levels down.
    fn nested_stack(root: &std::path::Path) -> std::path::PathBuf {
        std::fs::create_dir_all(root.join("images/app")).expect("mkdir");
        std::fs::write(root.join("images/app/VERSION"), "1.2.3\n").expect("write");
        let project = root.join("stacks/app/bigquery");
        std::fs::create_dir_all(&project).expect("mkdir");
        project
    }

    #[test]
    fn any_text_file_inside_the_tree_is_served() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(dir.path().join("schemas")).expect("mkdir");
        std::fs::write(dir.path().join("schemas/t.json"), "[1]").expect("write");
        std::fs::write(dir.path().join("q.sql"), "SELECT 1").expect("write");
        std::fs::write(dir.path().join("VERSION"), "1.2.3\n").expect("write");
        std::fs::write(dir.path().join("notes.txt"), "text").expect("write");
        for (name, body) in [
            ("schemas/t.json", "[1]"),
            ("q.sql", "SELECT 1"),
            ("VERSION", "1.2.3"),
            ("notes.txt", "text"),
        ] {
            assert_eq!(
                render_in(dir.path(), &format!("a: '{{% include \"{name}\" %}}'\n")),
                Ok(format!("a: '{body}'")),
                "{name}"
            );
        }
    }

    #[test]
    fn a_set_block_around_an_include_trims_to_the_version() {
        let root = tempfile::tempdir().expect("tempdir");
        let project = nested_stack(root.path());
        let out = render_in_roots(
            &project,
            root.path(),
            "{% set v %}{% include '../../../images/app/VERSION' %}{% endset -%}\n\
             name: app\ntag: {{ v | trim }}\n",
        )
        .expect("renders");
        assert!(out.ends_with("name: app\ntag: 1.2.3"), "{out:?}");
    }

    #[test]
    fn each_refusal_is_reported_distinctly() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("logo.png"), [0x89, 0x50, 0xff, 0xfe, 0x00]).expect("write");
        let bin = render_in(dir.path(), "a: '{% include \"logo.png\" %}'\n").unwrap_err();
        assert!(
            bin.starts_with("JinjaTemplateNotFound|include refused [binary]"),
            "{bin}"
        );
        std::fs::write(
            dir.path().join("big.txt"),
            vec![b'x'; MAX_INCLUDE_BYTES as usize + 1],
        )
        .expect("write");
        let big = render_in(dir.path(), "a: '{% include \"big.txt\" %}'\n").unwrap_err();
        assert!(
            big.starts_with("JinjaTemplateNotFound|include refused [too large]"),
            "{big}"
        );
        let abs = render_in(dir.path(), "a: '{% include \"/etc/hosts.yaml\" %}'\n").unwrap_err();
        assert!(
            abs.starts_with("JinjaTemplateNotFound|include refused [absolute]"),
            "{abs}"
        );
        let missing = render_in(dir.path(), "a: '{% include \"gone.yaml\" %}'\n").unwrap_err();
        assert!(missing.starts_with("JinjaTemplateNotFound|"), "{missing}");
        assert!(
            missing.contains("gone.yaml") && !missing.contains("refused"),
            "{missing}"
        );
    }

    #[test]
    fn a_rooted_name_is_refused_on_every_platform() {
        assert!(is_rooted("/etc/hosts.yaml"));
        assert!(!is_rooted("a/b.yaml"));
        assert!(!is_rooted("../environment.j2"));
        assert!(!is_rooted(""));
        #[cfg(windows)]
        {
            assert!(is_rooted("\\x.yaml"));
            assert!(is_rooted("C:\\x.yaml"));
            assert!(is_rooted("C:x.yaml"));
            assert!(is_rooted("\\\\server\\share\\x.yaml"));
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let abs = render_in(dir.path(), "a: '{% include \"/etc/hosts.yaml\" %}'\n").unwrap_err();
        assert!(abs.contains("[absolute]"), "{abs}");
        assert_eq!(
            resolve_contained_path(dir.path().to_str().expect("utf-8"), "/etc/hosts").unwrap_err(),
            "readFile: absolute paths are not allowed: '/etc/hosts'"
        );
    }

    #[test]
    fn ignore_missing_still_ignores_an_absent_file_but_never_a_refusal() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            render_in(
                dir.path(),
                "a: '{% include \"gone.yaml\" ignore missing %}'\n"
            ),
            Ok("a: ''".to_string())
        );
        std::fs::write(dir.path().join("logo.png"), [0xff, 0xfe]).expect("write");
        std::fs::write(
            dir.path().join("big.txt"),
            vec![b'x'; MAX_INCLUDE_BYTES as usize + 1],
        )
        .expect("write");
        for name in ["/abs.yaml", "logo.png", "big.txt"] {
            let refused = render_in(
                dir.path(),
                &format!("a: '{{% include \"{name}\" ignore missing %}}'\n"),
            );
            assert!(
                refused.is_err(),
                "{name}: a refusal is not something to ignore"
            );
        }
    }

    #[test]
    fn a_file_at_the_cap_is_served_and_one_byte_over_is_not() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            dir.path().join("cap.txt"),
            vec![b'x'; MAX_INCLUDE_BYTES as usize],
        )
        .expect("write");
        let out = render_in(dir.path(), "{% include \"cap.txt\" %}").expect("at the cap");
        assert_eq!(out.len(), MAX_INCLUDE_BYTES as usize);
        std::fs::write(
            dir.path().join("over.txt"),
            vec![b'x'; MAX_INCLUDE_BYTES as usize + 1],
        )
        .expect("write");
        let err = render_in(dir.path(), "{% include \"over.txt\" %}").unwrap_err();
        assert!(err.contains(IncludeRefusal::TAG_TOO_LARGE), "{err}");
        assert!(!err.contains("xxxx"), "no contents in the error");

        // Text on both sides of the file, as a value is written: the buffer
        // grows for the file and must still take what follows it.
        let source = "a: '{% include \"cap.txt\" %}'\nb: {{ 1 + 1 }}\n";
        let want = format!("a: '{}'\nb: 2", "x".repeat(MAX_INCLUDE_BYTES as usize));
        let out = render_in(dir.path(), source).expect("at the cap, inside a value");
        assert_eq!(out, want);
        // The output limit at exactly that length passes. A byte under it is
        // crossed by the expression on line 2; under the end of the file, by
        // the file, placed at the line that brings it in.
        let at = |output_bytes| {
            render_limited(
                dir.path(),
                source,
                JinjaLimits {
                    output_bytes,
                    ..JinjaLimits::default()
                },
                &[],
            )
        };
        assert_eq!(at(want.len()), Ok(want.clone()));
        let (kind, line, message) = at(want.len() - 1).unwrap_err();
        assert_eq!((kind, line), (RenderErrorKind::OutputTooLarge, 2));
        assert_eq!(message, format!("{OUTPUT_TAG} of {} bytes", want.len() - 1));
        let inside = "a: '".len() + MAX_INCLUDE_BYTES as usize - 1;
        let (kind, line, message) = at(inside).unwrap_err();
        assert_eq!((kind, line), (RenderErrorKind::OutputTooLarge, 1));
        assert_eq!(message, format!("{OUTPUT_TAG} of {inside} bytes"));
    }

    /// [`render_in`] under `limits`, with `packages` scoped to their
    /// provider; a refusal as its kind, line and message.
    fn render_limited(
        dir: &std::path::Path,
        source: &str,
        limits: JinjaLimits,
        packages: &[&str],
    ) -> Result<String, (RenderErrorKind, u32, String)> {
        let p = dir.to_str().expect("utf-8 path").to_string();
        let config = HashMap::new();
        let extra = HashMap::new();
        let ctx = JinjaContext {
            project_dir: &p,
            root_directory: &p,
            cwd: &p,
            provider_templated_packages: packages,
            limits,
            ..strict_ctx(&config, &extra)
        };
        JinjaPreprocessor::new(&ctx)
            .render(source, "Pulumi.yaml")
            .map(|r| r.into_owned())
            .map_err(|e| (e.kind, e.line, e.message))
    }

    /// A render that read no file hands its output back as it is: a lone NUL
    /// and text shaped like a `readFile()` marker pass through, and the same
    /// lines come out the same when a file IS read further down.
    #[test]
    fn a_render_without_read_file_passes_marker_shaped_text_through() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("f.txt"), "hello\n").expect("write");
        let body = "a: '\x00'\n  \x00RF:\x0b\x00\nb: x \x00RF:\x0b\x00 \x00RF:7\x00 y\n\
                    \x00RF:7\x00\nc: {{ 1 + 1 }}\n";
        let want = "a: '\x00'\n  \x00RF:\x0b\x00\nb: x \x00RF:\x0b\x00 \x00RF:7\x00 y\n\
                    \x00RF:7\x00\nc: 2";
        let none = render_in(dir.path(), body).expect("renders");
        assert_eq!(none, want);
        let read = render_in(
            dir.path(),
            &format!("{body}d: {{{{ readFile('f.txt') }}}}\n"),
        )
        .expect("renders");
        assert_eq!(read, format!("{want}\nd: hello"));
        // At an output limit of exactly its length the same render passes.
        let exact = render_limited(
            dir.path(),
            body,
            JinjaLimits {
                output_bytes: want.len(),
                ..JinjaLimits::default()
            },
            &[],
        );
        assert_eq!(exact.as_deref(), Ok(want));
    }

    /// A provider-scoped block is put back after the render, so the text
    /// handed back can be longer than what the engine wrote. With no file
    /// read, that text is still held to the output limit, and the refusal
    /// still names the full length.
    #[test]
    fn a_restored_block_past_the_output_limit_is_refused_with_no_file_read() {
        let dir = tempfile::tempdir().expect("tempdir");
        let source = format!(
            "name: p\nruntime: yaml\nresources:\n  m:\n    type: gcpx:dbt/model:Model\n    \
             properties:\n      sql: |\n        {{{{ ref('a') }}}} {}\n        {{{{ this }}}}\n\
             x: {{{{ 1 }}}}\n",
            "s".repeat(300)
        );
        let full = render_limited(dir.path(), &source, JinjaLimits::default(), &["gcpx"])
            .expect("renders");
        assert!(full.contains(&"s".repeat(300)), "{full}");
        let at = |output_bytes| {
            render_limited(
                dir.path(),
                &source,
                JinjaLimits {
                    output_bytes,
                    ..JinjaLimits::default()
                },
                &["gcpx"],
            )
        };
        assert_eq!(at(full.len()), Ok(full.clone()));
        let (kind, line, message) = at(full.len() - 1).unwrap_err();
        assert_eq!((kind, line), (RenderErrorKind::OutputTooLarge, 0));
        assert_eq!(
            message,
            format!(
                "{OUTPUT_TAG} of {} bytes ({} bytes written)",
                full.len() - 1,
                full.len()
            )
        );
    }

    #[test]
    fn a_directory_named_as_an_include_is_absent() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(dir.path().join("dir.txt")).expect("mkdir");
        let err = render_in(dir.path(), "a: '{% include \"dir.txt\" %}'\n").unwrap_err();
        assert!(err.contains("dir.txt") && !err.contains("refused"), "{err}");
        assert_eq!(
            render_in(
                dir.path(),
                "a: '{% include \"dir.txt\" ignore missing %}'\n"
            ),
            Ok("a: ''".to_string())
        );
    }

    #[test]
    fn a_refusal_on_the_first_candidate_is_not_retried_against_the_root() {
        let root = tempfile::tempdir().expect("tempdir");
        let project = nested_stack(root.path());
        std::fs::write(root.path().join("x.txt"), "root copy").expect("write");
        std::fs::write(project.join("x.txt"), [0xff, 0xfe]).expect("write");
        let err =
            render_in_roots(&project, root.path(), "a: '{% include \"x.txt\" %}'\n").unwrap_err();
        assert!(err.contains(IncludeRefusal::TAG_BINARY), "{err}");
    }

    #[test]
    fn the_root_candidate_serves_a_shared_template() {
        let root = tempfile::tempdir().expect("tempdir");
        let project = nested_stack(root.path());
        std::fs::write(root.path().join("shared.txt"), "S").expect("write");
        assert_eq!(
            render_in_roots(&project, root.path(), "a: '{% include \"shared.txt\" %}'\n"),
            Ok("a: 'S'".to_string())
        );
    }

    #[test]
    fn every_leading_dotdot_is_stripped_against_the_root() {
        let root = tempfile::tempdir().expect("tempdir");
        let project = nested_stack(root.path());
        std::fs::write(root.path().join("shared.txt"), "S").expect("write");
        // Five levels up from a stack three levels down: the first candidate
        // resolves above the root (and does not exist there); the stripped
        // name against the root is what serves it.
        assert_eq!(
            render_in_roots(
                &project,
                root.path(),
                "a: '{% include \"../../../../../shared.txt\" %}'\n"
            ),
            Ok("a: 'S'".to_string())
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_in_root_symlink_is_served() {
        let root = tempfile::tempdir().expect("tempdir");
        let project = nested_stack(root.path());
        std::fs::write(root.path().join("real.txt"), "R").expect("write");
        std::os::unix::fs::symlink(root.path().join("real.txt"), project.join("link.txt"))
            .expect("symlink");
        assert_eq!(
            render_in_roots(&project, root.path(), "a: '{% include \"link.txt\" %}'\n"),
            Ok("a: 'R'".to_string())
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_escaping_first_candidate_does_not_hide_a_served_second() {
        let outside = tempfile::tempdir().expect("outside");
        std::fs::write(outside.path().join("x.txt"), "OUTSIDE").expect("write");
        let root = tempfile::tempdir().expect("tempdir");
        let project = nested_stack(root.path());
        std::os::unix::fs::symlink(outside.path().join("x.txt"), project.join("x.txt"))
            .expect("symlink");
        std::fs::write(root.path().join("x.txt"), "R").expect("write");
        assert_eq!(
            render_in_roots(&project, root.path(), "a: '{% include \"x.txt\" %}'\n"),
            Ok("a: 'R'".to_string())
        );
    }

    #[test]
    fn an_empty_root_directory_means_the_stack_dir_alone() {
        let root = tempfile::tempdir().expect("tempdir");
        let project = nested_stack(root.path());
        std::fs::write(root.path().join("shared.txt"), "S").expect("write");
        let err = render_in_roots(
            &project,
            std::path::Path::new(""),
            "a: '{% include \"shared.txt\" %}'\n",
        )
        .unwrap_err();
        assert!(
            err.contains("shared.txt") && !err.contains("refused"),
            "{err}"
        );
    }

    #[test]
    fn a_root_that_does_not_exist_is_simply_not_searched() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("a.txt"), "A").expect("write");
        assert_eq!(
            render_in_roots(
                dir.path(),
                std::path::Path::new("/nonexistent-render-root"),
                "a: '{% include \"a.txt\" %}'\n"
            ),
            Ok("a: 'A'".to_string())
        );
    }

    #[test]
    fn an_included_file_is_a_template_not_a_verbatim_paste() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("frag.txt"), "{{ 1 + 1 }}").expect("write");
        assert_eq!(
            render_in(dir.path(), "a: '{% include \"frag.txt\" %}'\n"),
            Ok("a: '2'".to_string())
        );
    }

    #[test]
    fn an_included_files_trailing_newline_is_dropped() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("one.txt"), "v\n").expect("write");
        std::fs::write(dir.path().join("two.txt"), "v\n\n").expect("write");
        assert_eq!(
            render_in(dir.path(), "a: '{% include \"one.txt\" %}'"),
            Ok("a: 'v'".to_string())
        );
        assert_eq!(
            render_in(dir.path(), "a: '{% include \"two.txt\" %}'"),
            Ok("a: 'v\n'".to_string()),
            "exactly one trailing newline is dropped"
        );
    }

    #[test]
    fn an_include_reads_the_callers_set_and_import_names() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("m.j2"), "{% set x = 'M' %}").expect("write");
        std::fs::write(dir.path().join("frag.txt"), "{{ y }}-{{ m.x }}").expect("write");
        assert_eq!(
            render_in(
                dir.path(),
                "{% import 'm.j2' as m %}{% set y = 'Y' %}a: '{% include \"frag.txt\" %}'"
            ),
            Ok("a: 'Y-M'".to_string())
        );
    }

    #[test]
    fn a_set_inside_an_include_is_visible_after_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("frag.txt"), "{% set z = 'Z' %}").expect("write");
        assert_eq!(
            render_in(dir.path(), "{% include 'frag.txt' %}a: '{{ z }}'"),
            Ok("a: 'Z'".to_string())
        );
    }

    #[test]
    fn an_import_exports_only_its_own_names() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("m.j2"), "{% set inner = y %}").expect("write");
        assert_eq!(
            render_in(
                dir.path(),
                "{% set y = 'Y' %}{% import 'm.j2' as m %}a: '{{ m.inner }}'"
            ),
            Ok("a: 'Y'".to_string()),
            "an import reads the parent's names"
        );
        let err = render_in(
            dir.path(),
            "{% set y = 'Y' %}{% import 'm.j2' as m %}a: '{{ m.y }}'",
        )
        .unwrap_err();
        assert!(err.starts_with("JinjaUndefinedVariable|"), "{err}");
    }

    #[test]
    fn with_context_is_accepted_and_changes_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("m.j2"), "{% set x = 'M' %}").expect("write");
        let plain = render_in(dir.path(), "{% import 'm.j2' as m %}a: '{{ m.x }}'");
        let with = render_in(
            dir.path(),
            "{% import 'm.j2' as m with context %}a: '{{ m.x }}'",
        );
        assert_eq!(plain, Ok("a: 'M'".to_string()));
        assert_eq!(with, plain);
    }

    #[test]
    fn a_self_including_file_is_an_error_not_an_absence() {
        let dir = tempfile::tempdir().expect("tempdir");
        // The render's own name resolves to the compiled template, not the
        // loader: it is the file's own text, bounded by the recursion limit,
        // and it never reads as a missing file.
        let err = render_in(dir.path(), "{% include 'Pulumi.yaml' %}").unwrap_err();
        assert!(!err.starts_with("JinjaTemplateNotFound|"), "{err}");
    }

    #[test]
    fn extras_never_override_builtins() {
        let config = HashMap::new();
        let mut extra = HashMap::new();
        extra.insert("pulumi_project".to_string(), "evil".to_string());
        let ctx = strict_ctx(&config, &extra);
        let out = JinjaPreprocessor::new(&ctx)
            .render("{{ pulumi_project }}", "Pulumi.yaml")
            .expect("renders");
        assert_ne!(out, "evil");
        assert_eq!(out, ctx.project_name);
    }

    #[test]
    fn crlf_survives_readfile_marker_resolution() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("f.txt"), "X").expect("write");
        let out = render_in(dir.path(), "a: 1\r\nb: {{ readFile('f.txt') }}\r\nc: 3\r\n")
            .expect("renders");
        assert!(out.contains("a: 1\r\nb: X\r\nc: 3"), "{out:?}");
    }

    #[test]
    fn a_base64_decode_failure_is_a_filter_error_not_empty() {
        let dir = tempfile::tempdir().expect("tempdir");
        let err = render_in(dir.path(), "a: {{ '!!!' | base64_decode }}").unwrap_err();
        assert!(err.contains("base64"), "{err}");
    }

    #[test]
    fn the_refusal_reads_back_its_own_suggestion() {
        for reason in [
            IncludeRefusal::AbsolutePath {
                name: "/a.yaml".into(),
            },
            IncludeRefusal::EscapesSandbox {
                name: "../a.yaml".into(),
            },
            IncludeRefusal::NotText {
                name: "logo.png".into(),
            },
            IncludeRefusal::TooLarge {
                name: "big.txt".into(),
            },
        ] {
            let text = reason.to_string();
            assert!(text.starts_with(IncludeRefusal::PREFIX));
            assert!(IncludeRefusal::suggestion_for(&text).is_some(), "{text}");
        }
        assert!(IncludeRefusal::suggestion_for("something else").is_none());
    }

    #[test]
    fn the_trait_and_the_inherent_render_are_one_body() {
        let config = HashMap::new();
        let extra = HashMap::new();
        let ctx = strict_ctx(&config, &extra);
        let pre = JinjaPreprocessor::new(&ctx);
        for source in ["a: {{ pulumi_project }}\n", "a: {{ nope }}\n", "plain: 1\n"] {
            let via_trait = pre
                .preprocess(source, "t.yaml")
                .map_err(|e| e.format_rich("t.yaml"));
            let inherent = pre
                .render(source, "t.yaml")
                .map_err(|e| e.format_rich("t.yaml"));
            assert_eq!(via_trait, inherent, "{source}");
        }
    }

    // ---- Display impl ----

    #[test]
    fn test_render_diagnostic_display() {
        let diag = RenderDiagnostic {
            kind: RenderErrorKind::JinjaSyntax,
            line: 1,
            column: 0,
            end_column: 0,
            source_line: "",
            expression: "",
            message: "test message".to_string(),
            suggestion: None,
            origin: None,
        };
        assert_eq!(format!("{}", diag), "test message");
    }

    // ---- build_config_value ----

    #[test]
    fn test_build_config_value_strips_namespace() {
        let mut config = HashMap::new();
        config.insert("myproject:region".to_string(), "us-west-2".to_string());
        config.insert("plain_key".to_string(), "value".to_string());
        let val = build_config_value(&config);
        // The key "myproject:region" should be accessible as "region"
        let region = val.get_attr("region").unwrap();
        assert_eq!(region.to_string(), "us-west-2");
        let plain = val.get_attr("plain_key").unwrap();
        assert_eq!(plain.to_string(), "value");
    }

    #[test]
    fn test_build_config_value_empty() {
        let config = HashMap::new();
        let val = build_config_value(&config);
        // Should be truthy (an empty map object, not undefined)
        assert!(!val.is_undefined());
    }

    // ---- validate_rendered_yaml ----

    #[test]
    fn test_validate_rendered_yaml_valid() {
        let yaml = "name: test\nruntime: yaml\n";
        assert!(validate_rendered_yaml(yaml, yaml, "test.yaml").is_ok());
    }

    #[test]
    fn test_validate_rendered_yaml_leading_byte_order_mark() {
        // This gate runs before parse_template on every Jinja path, so a marked
        // render must pass it — and a marked render that is genuinely broken
        // must still be reported at the line the author can see.
        let ok = "\u{feff}name: app\nruntime: yaml\n";
        assert!(validate_rendered_yaml(ok, ok, "Pulumi.yaml").is_ok());

        // Before the strip, a mark turned *every* error in the file into the
        // same phantom "more than one document", with no location at all. The
        // real defect is now named, at the line and column the author can see.
        let broken = "\u{feff}name: app\nruntime: yaml\n  bad: 1\n";
        let Err(d) = validate_rendered_yaml(broken, broken, "Pulumi.yaml") else {
            unreachable!("a mapping value in that position must not parse")
        };
        assert!(
            !d.message.contains("more than one document"),
            "{}",
            d.message
        );
        assert_eq!((d.line, d.column), (3, 6));
        assert_eq!(d.source_line, "  bad: 1");
    }

    #[test]
    fn test_validate_rendered_yaml_invalid() {
        let yaml = ":\n  :\n   :\n    [\n";
        let result = validate_rendered_yaml(yaml, yaml, "test.yaml");
        assert!(result.is_err());
        let diag = result.unwrap_err();
        assert!(diag.message.contains("YAML parse error"));
        assert!(diag.message.contains("test.yaml"));
    }

    // ---- NoopPreprocessor ----

    #[test]
    fn test_noop_returns_same_reference() {
        let source = "hello world";
        let result = NoopPreprocessor.preprocess(source, "test").unwrap();
        assert!(std::ptr::eq(result, source));
    }

    // ---- JinjaPreprocessor fast path ----

    #[test]
    fn test_jinja_fast_path_no_syntax() {
        let config = HashMap::new();
        let ctx = JinjaContext {
            project_name: "test",
            stack_name: "dev",
            cwd: "/tmp",
            organization: "",
            root_directory: "",
            config: &config,
            project_dir: "",
            undefined: UndefinedMode::Strict,
            provider_templated_packages: &[],
            extra: &HashMap::new(),
            limits: crate::jinja::JinjaLimits::default(),
        };
        let preprocessor = JinjaPreprocessor::new(&ctx);
        let source = "name: test\nruntime: yaml\n";
        let result = preprocessor.preprocess(source, "test.yaml").unwrap();
        assert!(matches!(result, Cow::Borrowed(_)));
    }

    #[test]
    fn test_jinja_renders_expression() {
        let config = HashMap::new();
        let ctx = JinjaContext {
            project_name: "myproject",
            stack_name: "dev",
            cwd: "/tmp",
            organization: "",
            root_directory: "",
            config: &config,
            project_dir: "",
            undefined: UndefinedMode::Strict,
            provider_templated_packages: &[],
            extra: &HashMap::new(),
            limits: crate::jinja::JinjaLimits::default(),
        };
        let preprocessor = JinjaPreprocessor::new(&ctx);
        let source = "name: {{ pulumi_project }}\n";
        let result = preprocessor.preprocess(source, "test.yaml").unwrap();
        assert!(matches!(result, Cow::Owned(_)));
        assert!(result.as_ref().contains("name: myproject"));
    }

    // ---- tojson (Jinja2 spelling) ----

    /// Render `source` through a default context.
    ///
    /// Both sides are owned: the diagnostic borrows from the context, which
    /// dies with this frame.
    fn render_str(source: &str) -> Result<String, String> {
        let config = HashMap::new();
        let extra = HashMap::new();
        let ctx = JinjaContext {
            project_name: "test",
            stack_name: "dev",
            cwd: "/tmp",
            organization: "",
            root_directory: "",
            config: &config,
            project_dir: "",
            undefined: UndefinedMode::Strict,
            provider_templated_packages: &[],
            extra: &extra,
            limits: crate::jinja::JinjaLimits::default(),
        };
        match JinjaPreprocessor::new(&ctx).preprocess(source, "test.yaml") {
            Ok(c) => Ok(c.into_owned()),
            Err(d) => Err(format!("{d:?}")),
        }
    }

    #[test]
    fn test_tojson_list() {
        let out = render_str("x: {% set v = [1, 2] %}{{ v | tojson }}\n").unwrap();
        assert!(out.contains("x: [1,2]"), "got: {out}");
    }

    #[test]
    fn test_tojson_map() {
        let out = render_str("x: {% set v = {\"a\": 1} %}{{ v | tojson }}\n").unwrap();
        assert!(out.contains(r#"{"a":1}"#), "got: {out}");
    }

    #[test]
    fn test_tojson_string_is_quoted() {
        let out = render_str("x: {{ \"hi\" | tojson }}\n").unwrap();
        assert!(out.contains(r#"x: "hi""#), "got: {out}");
    }

    #[test]
    fn test_tojson_escapes_embedded_quotes() {
        // The reason a template reaches for tojson at all: emitting a value
        // into YAML without hand-rolling the escaping.
        let out = render_str("x: {{ 'a\"b' | tojson }}\n").unwrap();
        assert!(out.contains(r#""a\"b""#), "got: {out}");
    }

    #[test]
    fn test_tojson_agrees_with_to_json_spelling() {
        // Both names must serialise identically, or a template's meaning would
        // depend on which spelling its author happened to use.
        let a = render_str("x: {% set v = {\"a\": [1, 2]} %}{{ v | tojson }}\n").unwrap();
        let b = render_str("x: {% set v = {\"a\": [1, 2]} %}{{ v | to_json }}\n").unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn test_tojson_indent_positional_and_kwarg() {
        // Jinja2 accepts tojson(2) and tojson(indent=2). A positional-only
        // registration would reproduce the "cannot convert map to usize"
        // failure that indent_compat exists to prevent.
        let pos = render_str("{% set v = {\"a\": 1} %}{{ v | tojson(2) }}\n").unwrap();
        let kw = render_str("{% set v = {\"a\": 1} %}{{ v | tojson(indent=2) }}\n").unwrap();
        assert_eq!(pos, kw);
        assert!(
            pos.contains("\n  \"a\": 1"),
            "expected pretty form, got: {pos}"
        );
    }

    #[test]
    fn test_tojson_rejects_unknown_kwarg() {
        // assert_all_used: a typo'd kwarg must fail loudly, not be ignored.
        assert!(render_str("{{ [1] | tojson(indnet=2) }}\n").is_err());
    }

    #[test]
    fn test_jinja_strict_undefined() {
        let config = HashMap::new();
        let ctx = JinjaContext {
            project_name: "test",
            stack_name: "dev",
            cwd: "/tmp",
            organization: "",
            root_directory: "",
            config: &config,
            project_dir: "",
            undefined: UndefinedMode::Strict,
            provider_templated_packages: &[],
            extra: &HashMap::new(),
            limits: crate::jinja::JinjaLimits::default(),
        };
        let preprocessor = JinjaPreprocessor::new(&ctx);
        let source = "name: {{ nonexistent }}\n";
        let result = preprocessor.preprocess(source, "test.yaml");
        assert!(result.is_err());
        let diag = result.unwrap_err();
        assert_eq!(diag.kind, RenderErrorKind::JinjaUndefinedVariable);
    }

    #[test]
    fn test_jinja_syntax_error() {
        let config = HashMap::new();
        let ctx = JinjaContext {
            project_name: "test",
            stack_name: "dev",
            cwd: "/tmp",
            organization: "",
            root_directory: "",
            config: &config,
            project_dir: "",
            undefined: UndefinedMode::Strict,
            provider_templated_packages: &[],
            extra: &HashMap::new(),
            limits: crate::jinja::JinjaLimits::default(),
        };
        let preprocessor = JinjaPreprocessor::new(&ctx);
        let source = "{% for %}\n";
        let result = preprocessor.preprocess(source, "test.yaml");
        assert!(result.is_err());
        let diag = result.unwrap_err();
        assert_eq!(diag.kind, RenderErrorKind::JinjaSyntax);
        assert!(diag.suggestion.is_some());
    }

    #[test]
    fn test_jinja_preserves_pulumi_interpolation() {
        let config = HashMap::new();
        let ctx = JinjaContext {
            project_name: "test",
            stack_name: "dev",
            cwd: "/tmp",
            organization: "",
            root_directory: "",
            config: &config,
            project_dir: "",
            undefined: UndefinedMode::Strict,
            provider_templated_packages: &[],
            extra: &HashMap::new(),
            limits: crate::jinja::JinjaLimits::default(),
        };
        let preprocessor = JinjaPreprocessor::new(&ctx);
        // Jinja {{ }} gets processed but Pulumi ${} passes through
        let source = "name: {{ pulumi_project }}\nref: ${resource.id}\n";
        let result = preprocessor.preprocess(source, "test.yaml").unwrap();
        assert!(result.contains("name: test"));
        assert!(result.contains("${resource.id}"));
    }

    // ---- has_jinja_block_syntax ----

    #[test]
    fn test_has_jinja_block_syntax_for_loop() {
        assert!(has_jinja_block_syntax(
            "resources:\n{% for i in range(3) %}\n  bucket{{ i }}:\n{% endfor %}\n"
        ));
    }

    #[test]
    fn test_has_jinja_block_syntax_if() {
        assert!(has_jinja_block_syntax("{% if true %}\nyes\n{% endif %}\n"));
    }

    #[test]
    fn test_has_jinja_block_syntax_with_indent() {
        assert!(has_jinja_block_syntax("  {% for i in range(3) %}\n"));
    }

    #[test]
    fn test_has_jinja_block_syntax_false_no_blocks() {
        // Only {{ }} expressions, no {% %} blocks
        assert!(!has_jinja_block_syntax("name: {{ var }}\nruntime: yaml\n"));
    }

    #[test]
    fn test_has_jinja_block_syntax_false_plain_yaml() {
        assert!(!has_jinja_block_syntax("name: test\nruntime: yaml\n"));
    }

    #[test]
    fn test_has_jinja_block_syntax_false_inline_block() {
        // {% %} embedded in a non-standalone line should still be detected
        // as long as the trimmed line starts with {% and ends with %}
        assert!(has_jinja_block_syntax("  {% if x %}  \n"));
        // But not if there's content before/after
        assert!(!has_jinja_block_syntax("foo {% if x %} bar\n"));
    }

    // ---- strip_jinja_blocks ----

    #[test]
    fn test_strip_jinja_blocks_for_loop() {
        let source = "resources:\n{% for i in range(3) %}\n  bucket{{ i }}:\n    type: aws:s3:Bucket\n{% endfor %}\noutputs:\n  x: y\n";
        let stripped = strip_jinja_blocks(source);
        assert!(!stripped.contains("{% for"));
        assert!(!stripped.contains("{% endfor"));
        assert!(stripped.contains("bucket{{ i }}"));
        assert!(stripped.contains("resources:"));
        assert!(stripped.contains("outputs:"));
    }

    #[test]
    fn test_strip_jinja_blocks_conditional() {
        let source = "{% if true %}\n  resource:\n    type: test\n{% endif %}\n";
        let stripped = strip_jinja_blocks(source);
        assert!(!stripped.contains("{% if"));
        assert!(!stripped.contains("{% endif"));
        assert!(stripped.contains("resource:"));
    }

    #[test]
    fn test_strip_jinja_blocks_preserves_rest() {
        let source = "name: test\nruntime: yaml\n";
        let stripped = strip_jinja_blocks(source);
        assert_eq!(stripped, source);
    }

    #[test]
    fn test_strip_jinja_blocks_preserves_trailing_newline() {
        let with_newline = "name: test\n{% if x %}\nfoo\n{% endif %}\n";
        let stripped = strip_jinja_blocks(with_newline);
        assert!(stripped.ends_with('\n'));

        let without_newline = "name: test\n{% if x %}\nfoo\n{% endif %}";
        let stripped2 = strip_jinja_blocks(without_newline);
        assert!(!stripped2.ends_with('\n'));
    }

    #[test]
    fn test_strip_jinja_blocks_preserves_expressions() {
        let source = "  \"bucket{{ i }}\":\n    name: \"{{ project }}-{{ i }}\"\n";
        let stripped = strip_jinja_blocks(source);
        assert_eq!(stripped, source);
    }

    // ---- validate_jinja_syntax ----

    #[test]
    fn test_validate_jinja_syntax_valid() {
        let source = "name: {{ var }}\n{% for i in range(3) %}\n  item{{ i }}\n{% endfor %}\n";
        assert!(validate_jinja_syntax(source, "test.yaml").is_ok());
    }

    #[test]
    fn test_validate_jinja_syntax_plain_yaml() {
        let source = "name: test\nruntime: yaml\n";
        assert!(validate_jinja_syntax(source, "test.yaml").is_ok());
    }

    #[test]
    fn test_validate_jinja_syntax_unclosed_for() {
        let source = "{% for i in range(3) %}\n  item{{ i }}\n";
        let result = validate_jinja_syntax(source, "test.yaml");
        assert!(result.is_err());
        let diag = result.unwrap_err();
        assert_eq!(diag.kind, RenderErrorKind::JinjaSyntax);
    }

    #[test]
    fn test_validate_jinja_syntax_unclosed_if() {
        let source = "{% if true %}\nyes\n";
        let result = validate_jinja_syntax(source, "test.yaml");
        assert!(result.is_err());
    }

    #[test]
    fn test_validate_jinja_syntax_invalid_expression() {
        let source = "{{ 1 + }}\n";
        let result = validate_jinja_syntax(source, "test.yaml");
        assert!(result.is_err());
    }

    // ---- Single-line {% set %} tests ----

    #[test]
    fn test_has_jinja_block_syntax_set_variable() {
        assert!(has_jinja_block_syntax("{% set x = 5 %}\nname: test\n"));
    }

    #[test]
    fn test_has_jinja_syntax_detects_expressions_blocks_comments() {
        // The render-before-gate trigger must fire for a Pulumi.yaml that
        // uses ONLY {{ }} interpolation (no {% %} blocks) — otherwise raw
        // Jinja reaches the Pulumi CLI's YAML parser and fails to unmarshal.
        assert!(has_jinja_syntax("name: {{ project }}"));
        assert!(has_jinja_syntax("{% set x = 5 %}\nname: test"));
        assert!(has_jinja_syntax("{# comment #}\nname: test"));
        // Pulumi's own ${...} interpolation is NOT Jinja.
        assert!(!has_jinja_syntax("name: ${project}"));
        assert!(!has_jinja_syntax("name: plain\nruntime: yaml"));
    }

    #[test]
    fn test_strip_jinja_blocks_set_variable() {
        let source = "{% set x = 5 %}\nname: test\nruntime: yaml\n";
        let stripped = strip_jinja_blocks(source);
        assert_eq!(stripped, "name: test\nruntime: yaml\n");
    }

    #[test]
    fn test_single_line_set_and_use() {
        let source = "{% set prefix = \"test\" %}\nname: {{ prefix }}-bucket\nruntime: yaml\n";
        let ctx = JinjaContext {
            project_name: "myproject",
            stack_name: "dev",
            cwd: "/tmp",
            organization: "",
            root_directory: "/tmp",
            config: &std::collections::HashMap::new(),
            project_dir: "/tmp",
            undefined: UndefinedMode::Strict,
            provider_templated_packages: &[],
            extra: &HashMap::new(),
            limits: crate::jinja::JinjaLimits::default(),
        };
        let preprocessor = JinjaPreprocessor::new(&ctx);
        let result = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();
        // Jinja renders {% set %} to empty, leaving a blank line at the start
        assert!(result.contains("name: test-bucket"), "got: {}", result);
        assert!(result.contains("runtime: yaml"), "got: {}", result);
    }

    #[test]
    fn test_set_with_list() {
        let source =
            "{% set envs = [\"dev\", \"staging\"] %}\nname: {{ envs[0] }}-app\nruntime: yaml\n";
        let ctx = JinjaContext {
            project_name: "myproject",
            stack_name: "dev",
            cwd: "/tmp",
            organization: "",
            root_directory: "/tmp",
            config: &std::collections::HashMap::new(),
            project_dir: "/tmp",
            undefined: UndefinedMode::Strict,
            provider_templated_packages: &[],
            extra: &HashMap::new(),
            limits: crate::jinja::JinjaLimits::default(),
        };
        let preprocessor = JinjaPreprocessor::new(&ctx);
        let result = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();
        assert!(result.contains("name: dev-app"), "got: {}", result);
        assert!(result.contains("runtime: yaml"), "got: {}", result);
    }

    #[test]
    fn test_set_not_standalone_not_detected() {
        // `{% set x = 1 %}` embedded inline in a YAML value (not standalone) should NOT
        // be detected as block syntax by has_jinja_block_syntax
        assert!(!has_jinja_block_syntax("foo {% set x = 1 %} bar\n"));
        // But standalone set IS detected
        assert!(has_jinja_block_syntax("  {% set x = 1 %}\nname: test\n"));
    }

    // ---- readFile marker helpers ----

    /// The exact subject the scheduled fuzz run found on 2026-09-30.
    ///
    /// `\x00RF:<id>\x00` is this module's own in-band marker for a
    /// `readFile()` result, resolved after the render. A subject that merely
    /// LOOKS like one -- here with `\x0b` where the id belongs -- used to be
    /// deleted: the whole-line branch matched the marker shape, failed to parse
    /// the id, and pushed nothing. The target noticed because wrapping a
    /// subject may only move characters between lines, never remove them.
    #[test]
    fn a_marker_shaped_line_that_is_not_ours_survives() {
        let cache = ReadFileCache::new();
        let subject = "\n\n\x00RF:\x0b\x00\n";
        assert_eq!(
            resolve_readfile_markers(subject, &cache).as_deref(),
            Some(subject),
            "author text shaped like a marker must not be deleted"
        );
    }

    /// A numeric id simply not in the cache is the same situation: not a marker
    /// this engine wrote, so not the engine's to consume.
    #[test]
    fn a_marker_with_an_uncached_id_survives() {
        let cache = ReadFileCache::new();
        for subject in [
            "\x00RF:0\x00\n",
            "  \x00RF:7\x00\n",
            "a\n\x00RF:999\x00\nb\n",
        ] {
            assert_eq!(
                resolve_readfile_markers(subject, &cache).as_deref(),
                Some(subject),
                "{subject:?} names no cached file and must be left alone"
            );
        }
    }

    /// The whole-line path and the inline path must agree. They did not, and
    /// the inline one was right -- it already pushed the marker back verbatim
    /// on a parse failure or a cache miss.
    #[test]
    fn the_whole_line_and_inline_paths_agree_on_a_foreign_marker() {
        let cache = ReadFileCache::new();
        let inline = "x \x00RF:\x0b\x00 y\n";
        let whole = "\x00RF:\x0b\x00\n";
        assert_eq!(
            resolve_readfile_markers(inline, &cache).as_deref(),
            Some(inline)
        );
        assert_eq!(
            resolve_readfile_markers(whole, &cache).as_deref(),
            Some(whole)
        );
    }

    /// The fix must not stop a REAL marker resolving, which is the point of the
    /// mechanism.
    #[test]
    fn a_real_marker_still_resolves() {
        let mut cache = ReadFileCache::new();
        let id = cache.add("hello\n".to_string());
        let subject = format!("before\n{}\nafter\n", readfile_marker(id));
        let out = resolve_readfile_markers(&subject, &cache).expect("has a NUL");
        assert!(out.contains("hello"), "{out:?}");
        assert!(
            !out.contains('\x00'),
            "the marker must be consumed: {out:?}"
        );
    }

    #[test]
    fn test_readfile_marker_format() {
        assert_eq!(readfile_marker(0), "\x00RF:0\x00");
        assert_eq!(readfile_marker(42), "\x00RF:42\x00");
    }

    #[test]
    fn test_parse_marker_id_valid() {
        assert_eq!(parse_marker_id("\x00RF:0\x00"), Some(0));
        assert_eq!(parse_marker_id("\x00RF:42\x00"), Some(42));
        assert_eq!(parse_marker_id("\x00RF:999\x00"), Some(999));
    }

    #[test]
    fn test_parse_marker_id_invalid() {
        assert_eq!(parse_marker_id("not a marker"), None);
        assert_eq!(parse_marker_id("\x00RF:abc\x00"), None);
        assert_eq!(parse_marker_id("RF:0"), None);
        assert_eq!(parse_marker_id("\x00RF:0"), None);
        assert_eq!(parse_marker_id(""), None);
    }

    #[test]
    fn test_is_single_marker_true() {
        assert!(is_single_marker("\x00RF:0\x00"));
        assert!(is_single_marker("\x00RF:42\x00"));
    }

    #[test]
    fn test_is_single_marker_false_prefix() {
        assert!(!is_single_marker("data: \x00RF:0\x00"));
    }

    #[test]
    fn test_is_single_marker_false_suffix() {
        assert!(!is_single_marker("\x00RF:0\x00 extra"));
    }

    #[test]
    fn test_leading_whitespace() {
        assert_eq!(leading_whitespace("    hello"), "    ");
        assert_eq!(leading_whitespace("hello"), "");
        assert_eq!(leading_whitespace("  \thello"), "  \t");
        assert_eq!(leading_whitespace(""), "");
    }

    #[test]
    fn test_indent_content_single_line() {
        assert_eq!(indent_content("hello", "    "), "    hello");
    }

    #[test]
    fn test_indent_content_multi_line() {
        assert_eq!(
            indent_content("line1\nline2\nline3", "  "),
            "  line1\n  line2\n  line3"
        );
    }

    #[test]
    fn test_indent_content_preserves_empty_lines() {
        assert_eq!(indent_content("line1\n\nline3", "  "), "  line1\n\n  line3");
    }

    #[test]
    fn test_indent_content_preserves_relative_indent() {
        let content = "{\n  \"key\": 1\n}";
        assert_eq!(
            indent_content(content, "    "),
            "    {\n      \"key\": 1\n    }"
        );
    }

    #[test]
    fn test_indent_content_empty() {
        assert_eq!(indent_content("", "    "), "");
    }

    #[test]
    fn test_indent_content_trailing_newline_stripped() {
        assert_eq!(indent_content("hello\n", "  "), "  hello");
    }

    #[test]
    fn test_replace_inline_markers_single() {
        let mut cache = ReadFileCache::new();
        cache.add("content".to_string());
        let line = format!("data: {}", readfile_marker(0));
        assert_eq!(replace_inline_markers(&line, &cache), "data: content");
    }

    #[test]
    fn test_replace_inline_markers_multiple() {
        let mut cache = ReadFileCache::new();
        cache.add("aaa".to_string());
        cache.add("bbb".to_string());
        let line = format!("x: {} y: {}", readfile_marker(0), readfile_marker(1));
        assert_eq!(replace_inline_markers(&line, &cache), "x: aaa y: bbb");
    }

    #[test]
    fn test_replace_inline_markers_no_marker() {
        let cache = ReadFileCache::new();
        assert_eq!(
            replace_inline_markers("no markers here", &cache),
            "no markers here"
        );
    }

    #[test]
    fn test_resolve_readfile_markers_fast_path() {
        let cache = ReadFileCache::new();
        assert!(resolve_readfile_markers("no markers here\n", &cache).is_none());
    }

    #[test]
    fn test_resolve_readfile_markers_standalone() {
        let mut cache = ReadFileCache::new();
        cache.add("line1\nline2\n".to_string());
        let input = format!("        {}\n", readfile_marker(0));
        let result = resolve_readfile_markers(&input, &cache).unwrap();
        assert_eq!(result, "        line1\n        line2\n");
    }

    #[test]
    fn test_resolve_readfile_markers_inline() {
        let mut cache = ReadFileCache::new();
        cache.add("1.2.3".to_string());
        let input = format!("version: {}\n", readfile_marker(0));
        let result = resolve_readfile_markers(&input, &cache).unwrap();
        assert_eq!(result, "version: 1.2.3\n");
    }
}

#[cfg(test)]
mod string_filter_units {
    //! The pieces of `truncate` / `center` / `wordwrap` that a differential
    //! corpus proves but does not EXPLAIN. Behaviour is pinned against the
    //! reference in `tests/jinja_string_filter_tests.rs`; these name the rules
    //! that behaviour rests on, so a future edit fails against an intention
    //! rather than against 2,992 opaque strings.
    use super::{char_boundary, is_wordish, last_hyphen_before, split_chunks};

    #[test]
    fn a_char_boundary_is_never_inside_a_character() {
        assert_eq!(char_boundary("héllo", 0), 0);
        assert_eq!(char_boundary("héllo", 1), 1);
        assert_eq!(char_boundary("héllo", 2), 3); // é is two bytes
        assert_eq!(char_boundary("héllo", 99), "héllo".len());
        assert_eq!(char_boundary("", 3), 0);
    }

    #[test]
    fn wordish_is_letters_and_underscore_but_not_digits() {
        for c in ['a', 'Z', 'é', '_', 'ぁ'] {
            assert!(is_wordish(c), "{c:?} should be word-ish");
        }
        for c in ['0', '9', '-', ' ', '.', '!'] {
            assert!(!is_wordish(c), "{c:?} should not be word-ish");
        }
    }

    #[test]
    fn the_last_hyphen_is_found_only_before_the_limit() {
        assert_eq!(last_hyphen_before("a-b-c", 5), Some(3));
        assert_eq!(last_hyphen_before("a-b-c", 3), Some(1));
        assert_eq!(last_hyphen_before("a-b-c", 1), None);
        assert_eq!(last_hyphen_before("abc", 3), None);
        // Counted in CHARACTERS, so a multi-byte prefix does not shift it.
        assert_eq!(last_hyphen_before("é-b", 3), Some(1));
    }

    fn chunks(line: &str, hyphens: bool) -> Vec<&str> {
        let mut out = Vec::new();
        split_chunks(line, hyphens, &mut out);
        out
    }

    #[test]
    fn whitespace_is_a_chunk_of_its_own() {
        // The fill stage counts it toward the width and may drop it at a line
        // edge, so it cannot be folded into the words either side.
        assert_eq!(chunks("aaa bbb", true), vec!["aaa", " ", "bbb"]);
        assert_eq!(chunks("aaa  bbb", true), vec!["aaa", "  ", "bbb"]);
        assert_eq!(chunks(" lead", true), vec![" ", "lead"]);
        assert_eq!(chunks("trail ", true), vec!["trail", " "]);
    }

    #[test]
    fn a_hyphen_splits_only_under_the_reference_rule() {
        // Two letters before it, and a letter after.
        assert_eq!(chunks("well-known", true), vec!["well-", "known"]);
        // One letter before is not enough on its own ...
        assert_eq!(chunks("a-b", true), vec!["a-b"]);
        // ... but letter-hyphen-letter before it is, which is why `a-b-c-d`
        // breaks after `a-b-` and nowhere else.
        assert_eq!(chunks("a-b-c-d", true), vec!["a-b-", "c-d"]);
        // Nothing follows, so nothing to break toward.
        assert_eq!(chunks("trailing-", true), vec!["trailing-"]);
        // A leading hyphen is not a break point (nothing word-ish precedes it),
        // but the one inside the word still is -- confirmed against the
        // reference, which was how this expectation got corrected.
        assert_eq!(chunks("-leading-hyphen", true), vec!["-leading-", "hyphen"]);
        // Digits are not letters for this rule.
        assert_eq!(chunks("ab-12", true), vec!["ab-12"]);
    }

    #[test]
    fn hyphens_are_inert_when_the_caller_says_so() {
        assert_eq!(
            chunks("well-known thing", false),
            vec!["well-known", " ", "thing"]
        );
    }

    #[test]
    fn an_empty_line_yields_no_chunks() {
        assert!(chunks("", true).is_empty());
    }
}
