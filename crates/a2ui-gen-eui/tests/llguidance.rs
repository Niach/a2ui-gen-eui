//! Every grammar the crate emits, through llguidance as vLLM's `guidance` backend drives it: compiled with
//! the default parser limits, then walked over replies with a mask computed before every token.
//!
//! With `IDENT: /[A-Za-z_][A-Za-z0-9_]{0,63}/` (and `XTOKPART` alike), the Earley parser passed its
//! 50,000-item step cap at the first identifier inside a component (`children=[bandInner`):
//! "Too many items (limit 50000; mask)", ParserTooComplex. vLLM then ends the request with HTTP 500.
//! 21 of round 4's 60 reference patches hit it (genui-bench #12). `fixtures/round4/reference_patches.jsonl`
//! holds those 60 and the 40 theme-switch patches.
//!
//! This runs the crate's llguidance (Cargo.lock: 1.9.1; Cargo cannot link a second 1.x beside it). 1.9.1 and
//! vLLM 0.34's 1.7.6 fail the same 21 patches on the bounded lexeme (genui-bench `gramcheck.py`, Qwen3.5's
//! tokenizer) and pass 58 of 60 without it.

use a2ui_gen_eui::constraint::{Constraint, ConstraintFactory};
use a2ui_gen_eui::{Catalog, grammar};
use serde_json::{Value, json};

const PATCHES: &str = include_str!("fixtures/round4/reference_patches.jsonl");
const TARGETS: &str = include_str!("fixtures/round4/targets.jsonl");

/// Reference patches the patch grammar refuses on purpose (props it does not take), not a crash.
const REFUSED: [&str; 2] = ["scb_careers8:patch:163", "scb_compliance10:patch:177"];

fn document() -> Value {
    let mut doc = Catalog::eui().document().clone();
    doc["metadata"]["extensions"]["at_exponential_express"] = json!({"version": 1});
    doc
}

/// Single bytes, plus 10,000 words of the shape that blew the cap in Qwen3.5's vocabulary (the ones vLLM
/// serves round 4 with): a space, 1 to 8 ASCII letters, a non-ASCII letter (` für`, ` dé`). Walking such a
/// vocabulary's trie after an identifier made the bounded lexeme's Earley items pass 50,000; single bytes alone
/// never do.
fn vocabulary() -> toktrie::TokEnv {
    let mut words: Vec<Vec<u8>> = (0..=255u8).map(|b| vec![b]).collect();
    let mut seed: u64 = 1;
    let mut next = |n: u64| {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 33) % n
    };
    let mut seen = std::collections::HashSet::new();
    while seen.len() < 10_000 {
        let len = 1 + next(8);
        let mut w = vec![b' '];
        w.extend((0..len).map(|_| b'a' + next(26) as u8));
        w.extend("é".as_bytes());
        if seen.insert(w.clone()) {
            words.push(w);
        }
    }
    words.push(b"\xFF<|end|>".to_vec());
    let n = words.len() as u32;
    let info = toktrie::TokRxInfo::new(n, n - 1);
    std::sync::Arc::new(toktrie::ApproximateTokEnv::new(toktrie::TokTrie::from(
        &info, &words,
    )))
}

fn compile(grammar: &str) -> Constraint {
    static ENV: std::sync::OnceLock<toktrie::TokEnv> = std::sync::OnceLock::new();
    let env = ENV.get_or_init(vocabulary);
    ConstraintFactory::new(env).unwrap().compile(grammar).unwrap()
}

/// Feeds `text` byte by byte, computing the mask before each byte as a sampler does.
fn walk(constraint: &Constraint, text: &str) -> Result<(), String> {
    let mut m = constraint.matcher();
    for (i, b) in text.bytes().enumerate() {
        let mask = m.compute_mask().map_err(|e| format!("mask at byte {i}: {e}"))?;
        if !mask.is_allowed(u32::from(b)) {
            return Err(format!(
                "refused at byte {i}: …{}",
                &text[i.saturating_sub(60)..i]
            ));
        }
        m.consume_token(u32::from(b))
            .map_err(|e| format!("consume at byte {i}: {e}"))?;
    }
    match m.is_accepting() {
        Ok(true) => Ok(()),
        _ => Err("incomplete".into()),
    }
}

fn patch(body: &str) -> String {
    format!("<a2ui>\n{}\n</a2ui>", body.trim())
}

#[test]
fn every_grammar_compiles() {
    let doc = document();
    for (name, g) in [
        ("lark", grammar::lark(&doc)),
        ("lark_patch", grammar::lark_patch(&doc).unwrap()),
        ("lark (eUI)", grammar::lark(Catalog::eui().document())),
    ] {
        let c = compile(&g);
        assert!(!c.matcher().is_error(), "{name}");
    }
}

#[test]
fn identifiers_are_unbounded_lexemes() {
    let doc = document();
    for g in [grammar::lark(&doc), grammar::lark_patch(&doc).unwrap()] {
        assert!(g.contains("\nIDENT: /[A-Za-z_][A-Za-z0-9_]*/\n"));
        assert!(g.contains("\nXTOKPART: /[A-Za-z][A-Za-z0-9]*/\n"));
    }
    for g in [grammar::gbnf(&doc), grammar::gbnf_patch(&doc).unwrap()] {
        assert!(g.contains("\nident ::= [A-Za-z_] [A-Za-z0-9_]*\n"));
        assert!(g.contains("\nXTOKPART ::= [A-Za-z] [A-Za-z0-9]*\n"));
        assert!(!g.contains("[A-Za-z0-9_]{0,"), "a bounded identifier");
    }
}

/// The smallest reply that used to stop with ParserTooComplex.
#[test]
fn an_id_inside_a_component() {
    let c = compile(&grammar::lark_patch(&document()).unwrap());
    walk(&c, &patch("page = Stack(children=[bandInner, heroBtn])")).unwrap();
}

#[test]
fn the_reference_patches_walk_the_patch_grammar() {
    let c = compile(&grammar::lark_patch(&document()).unwrap());
    let (mut passed, mut total, mut failed) = (0, 0, Vec::new());
    for line in PATCHES.lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        let id = row["id"].as_str().unwrap();
        total += 1;
        match walk(&c, &patch(row["target"].as_str().unwrap())) {
            Ok(()) => passed += 1,
            Err(e) => {
                assert!(!e.contains("Too many items"), "{id}: {e}");
                failed.push(id.to_owned());
            }
        }
    }
    assert_eq!(failed, REFUSED, "{passed}/{total} pass");
}

#[test]
fn the_round_4_targets_walk_their_grammars() {
    let doc = document();
    let screens = compile(&grammar::lark(&doc));
    let patches = compile(&grammar::lark_patch(&doc).unwrap());
    for line in TARGETS.lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        let (kind, target) = (row["kind"].as_str().unwrap(), row["target"].as_str().unwrap());
        let walked = if kind.starts_with("patch") {
            walk(&patches, &patch(target))
        } else {
            walk(
                &screens,
                &format!("<a2ui>\nsurface(\"main\")\n{}\n</a2ui>", target.trim()),
            )
        };
        if let Err(e) = walked {
            panic!("{} ({kind}): {e}", row["id"]);
        }
    }
}
