use std::sync::{Arc, OnceLock};

use a2ui_express::compile::Compiler;
use a2ui_express::prompt::{PromptOptions, PromptStyle, generate_prompt};
use a2ui_express::response::{ExpressParser, Part};
use a2ui_express::schema::Catalog as Schema;
use serde_json::Value;

use crate::{Error, Result, SURFACE_ID, grammar, prompt, prune};

const EUI: &str = include_str!("../vendor/eui/catalog/core.schema.json");

/// A catalog with everything made from it. Cheap to clone.
#[derive(Clone)]
pub struct Catalog {
    inner: Arc<Inner>,
}

struct Inner {
    document: Value,
    parser: ExpressParser,
    system: String,
    lark: OnceLock<String>,
}

/// A reply the compiler accepts.
#[derive(Debug, Clone, PartialEq)]
pub struct Validated {
    /// The `<a2ui>…</a2ui>` block.
    pub express: String,
    /// The A2UI messages it compiles to.
    pub messages: Vec<Value>,
    /// Ids dropped by [`Catalog::validate_pruned`], each once: statements nothing reaches from `root`,
    /// and child ids no statement defines.
    pub pruned: Vec<String>,
}

impl Catalog {
    /// eui's core catalog, the one the default models are trained on.
    pub fn eui() -> Self {
        static CATALOG: OnceLock<Catalog> = OnceLock::new();
        CATALOG
            .get_or_init(|| {
                let document = serde_json::from_str(EUI).expect("the vendored catalog is JSON");
                Self::build(document, Some(prompt::SYSTEM)).expect("the vendored catalog loads")
            })
            .clone()
    }

    /// Any A2UI 1.0 catalog schema; one that does not declare `protocolVersion` 1.0 is refused. Its signatures go into the system prompt.
    ///
    /// The default models know eui's catalog well and no other: the grammar and the compiler still keep
    /// their replies valid, but how well they use another catalog is not something they were trained for.
    pub fn from_json(document: Value) -> Result<Self> {
        Self::build(document, None)
    }

    fn build(document: Value, system: Option<&str>) -> Result<Self> {
        let err = |e: &dyn std::fmt::Display| Error::Catalog(e.to_string());
        let schema = Schema::from_json(document.clone()).map_err(|e| err(&e))?;
        let compiler = Compiler::new(vec![schema], None).map_err(|e| err(&e))?;
        let system = match system {
            Some(s) => s.to_owned(),
            None => {
                let options = PromptOptions {
                    style: PromptStyle::Compact,
                    ..Default::default()
                };
                let full = generate_prompt(compiler.catalogs(), &options).map_err(|e| err(&e))?;
                let at = full
                    .find("## Component Signatures")
                    .ok_or_else(|| Error::Catalog("the prompt has no signatures".into()))?;
                format!("{}{}", prompt::CATALOG_HEADER, &full[at..])
            }
        };
        Ok(Catalog {
            inner: Arc::new(Inner {
                parser: ExpressParser::new(compiler, SURFACE_ID),
                document,
                system,
                lark: OnceLock::new(),
            }),
        })
    }

    /// The catalog's JSON schema.
    pub fn document(&self) -> &Value {
        &self.inner.document
    }

    /// The system prompt that goes with the catalog.
    pub fn system_prompt(&self) -> &str {
        &self.inner.system
    }

    /// The grammar for llguidance.
    pub fn lark(&self) -> &str {
        self.inner
            .lark
            .get_or_init(|| grammar::lark(&self.inner.document))
    }

    /// The grammar for llama.cpp.
    pub fn gbnf(&self) -> String {
        grammar::gbnf(&self.inner.document)
    }

    /// The grammar of a patch for llguidance, when the catalog declares the `at_exponential_express`
    /// extension ([`grammar::lark_patch`]).
    pub fn lark_patch(&self) -> Option<String> {
        grammar::lark_patch(&self.inner.document)
    }

    /// The grammar of a patch for llama.cpp ([`grammar::gbnf_patch`]).
    pub fn gbnf_patch(&self) -> Option<String> {
        grammar::gbnf_patch(&self.inner.document)
    }

    #[cfg(feature = "llama")]
    pub(crate) fn key(&self) -> usize {
        Arc::as_ptr(&self.inner) as usize
    }

    pub(crate) fn parser(&self) -> &ExpressParser {
        &self.inner.parser
    }

    /// Compiles a whole reply against the catalog.
    pub fn validate(&self, reply: &str) -> Result<Vec<Value>> {
        self.compile_reply(reply).map_err(|e| match e {
            Rejection::Compiler(e) => Error::Invalid(e.to_string()),
            Rejection::Reply(m) => Error::Invalid(m),
        })
    }

    fn compile_reply(&self, reply: &str) -> std::result::Result<Vec<Value>, Rejection> {
        let reply = reply.trim();
        if !reply.starts_with("<a2ui>") || !reply.ends_with(prompt::REPLY_END) {
            return Err(Rejection::Reply(
                "the reply is not one complete <a2ui> block".into(),
            ));
        }
        let parts = self
            .parser()
            .parse_response(reply, true)
            .map_err(|e| Rejection::Compiler(e.error))?;
        let mut blocks = Vec::new();
        for part in parts {
            match part {
                Part::A2ui(m) => blocks.push(m),
                Part::Error(e) => return Err(Rejection::Compiler(e)),
                Part::Text(_) => {}
            }
        }
        match blocks.len() {
            1 if !blocks[0].is_empty() => Ok(blocks.remove(0)),
            1 => Err(Rejection::Reply("the block is empty".into())),
            n => Err(Rejection::Reply(format!("{n} blocks instead of one"))),
        }
    }

    /// [`Self::validate`], first repairing the two tree errors whose repair changes nothing the reply
    /// meant to show, one at a time, validating again after each:
    /// - a component the compiler calls unreachable from `root` (either wording): its statement is
    ///   dropped. It never renders.
    /// - a child id no statement defines, in a `children=[…]` list: the id is dropped from the list.
    ///   It names nothing, so nothing renders in its place.
    ///
    /// Each dropped id goes into [`Validated::pruned`]. Any other error is returned, and so is one of
    /// these when the repair is not that safe: an unreachable component with no statement of its own
    /// (an inline one), a missing id in a slot, a `_template` or a single-child property, or a
    /// missing id that would leave `root`'s own `children` empty. A screen that dropped child ids and
    /// is left with nothing but `root` and empty containers fails with the first error.
    pub fn validate_pruned(&self, reply: &str) -> Result<Validated> {
        let compiler = self.parser().compiler();
        let mut express = reply.trim().to_owned();
        let mut pruned: Vec<String> = Vec::new();
        // Statements dropped, as opposed to child ids dropped from a list.
        let mut statements: Vec<String> = Vec::new();
        let mut first: Option<String> = None;
        let mut dropped_refs = false;
        loop {
            let message = match self.compile_reply(&express) {
                Ok(messages) => {
                    if dropped_refs && !has_content(&messages) {
                        return Err(Error::Invalid(first.expect("a drop follows an error")));
                    }
                    return Ok(Validated {
                        express,
                        messages,
                        pruned,
                    });
                }
                Err(Rejection::Compiler(a2ui_express::Error::Validation(message))) => message,
                Err(e) => {
                    return Err(match e {
                        Rejection::Compiler(e) => Error::Invalid(e.to_string()),
                        Rejection::Reply(m) => Error::Invalid(m),
                    });
                }
            };
            let full = format!("validation error: {message}");
            first.get_or_insert_with(|| full.clone());
            let next = if let Some(id) = prune::unreachable_id(&message) {
                prune::without_statement(compiler, &express, id).map(|e| (id, e, true))
            } else if let Some((parent, child)) = prune::dangling_ref(&message) {
                if statements.iter().any(|p| p == child) {
                    // A dropped statement's referrer: it is itself unreachable, or the dropped one
                    // would not be.
                    prune::without_statement(compiler, &express, parent).map(|e| (parent, e, true))
                } else {
                    dropped_refs = true;
                    prune::without_child(compiler, &express, parent, child).map(|e| (child, e, false))
                }
            } else {
                None
            };
            let Some((id, shorter, statement)) = next else {
                return Err(Error::Invalid(full));
            };
            if statement {
                statements.push(id.to_owned());
            }
            if !pruned.iter().any(|p| p == id) {
                pruned.push(id.to_owned());
            }
            express = shorter;
        }
    }
}

/// Why a reply does not compile.
enum Rejection {
    /// The compiler's error.
    Compiler(a2ui_express::Error),
    /// The reply is not one block.
    Reply(String),
}

/// Whether the screen shows anything but `root` and empty containers.
fn has_content(messages: &[Value]) -> bool {
    messages
        .iter()
        .flat_map(|m| ["createSurface", "updateComponents"].map(|k| &m[k]["components"]))
        .filter_map(Value::as_array)
        .flatten()
        .any(|c| {
            c["id"] != "root"
                && c.get("children")
                    .is_none_or(|k| k.as_array().is_none_or(|a| !a.is_empty()))
        })
}
