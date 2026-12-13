//! Purpose: Compile the shared syntax dump with the patched Swift grammar.
//! Input: The Oniguruma-compatible two-face syntax data and local Swift grammar.
//! Output: A build artifact that avoids syntax compilation during the first render.
//! Adapted from xai-org/grok-build 2bdd1d6 (Apache-2.0).

use std::env;
use std::path::Path;

use syntect::dumps::dump_to_uncompressed_file;
use syntect::parsing::SyntaxDefinition;

fn main() {
    println!("cargo:rerun-if-changed=assets/Swift.sublime-syntax");
    // Runtime `SyntaxSet::build` of two-face stalls first Read paint (GB-5513 PTY fold).
    let swift =
        SyntaxDefinition::load_from_str(include_str!("assets/Swift.sublime-syntax"), true, None)
            .expect("parse Swift.sublime-syntax");
    let mut builder = two_face::syntax::extra_newlines().into_builder();
    builder.add(swift);
    let set = builder.build();
    dump_to_uncompressed_file(
        &set,
        Path::new(&env::var("OUT_DIR").unwrap()).join("syntaxes.bin"),
    )
    .expect("dump syntaxes");
}
