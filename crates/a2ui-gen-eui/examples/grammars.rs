//! Writes a catalog's grammars, for llama.cpp, vLLM and other engines:
//!
//! ```sh
//! cargo run -p a2ui-gen-eui --no-default-features --example grammars -- catalog.json gen.gbnf [patch.gbnf]
//! ```
//!
//! A path ending in `.lark` gets llguidance's Lark dialect (vLLM's `guidance` backend), any other GBNF.
//! The patch grammar needs the `at_exponential_express` extension.

use a2ui_gen_eui::grammar;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [catalog, screen, rest @ ..] = args.as_slice() else {
        eprintln!("usage: grammars CATALOG.json GEN.gbnf|GEN.lark [PATCH.gbnf|PATCH.lark]");
        std::process::exit(2);
    };
    let lark = |path: &str| path.ends_with(".lark");
    let text = std::fs::read_to_string(catalog).unwrap_or_else(|e| panic!("{catalog}: {e}"));
    let catalog: serde_json::Value = serde_json::from_str(&text).expect("a JSON catalog");
    let screen_grammar = if lark(screen) {
        grammar::lark(&catalog)
    } else {
        grammar::gbnf(&catalog)
    };
    std::fs::write(screen, screen_grammar).expect("written");
    if let Some(path) = rest.first() {
        let patch = if lark(path) {
            grammar::lark_patch(&catalog)
        } else {
            grammar::gbnf_patch(&catalog)
        };
        let Some(patch) = patch else {
            eprintln!("the catalog does not declare at_exponential_express: no patch grammar");
            std::process::exit(1);
        };
        std::fs::write(path, patch).expect("written");
    }
}
