//! The Wine conformance suite, one trial per test file. See README.md.

fn main() {
    winetest_runner::main(env!("CARGO_MANIFEST_DIR"), env!("CARGO_TARGET_TMPDIR")).exit();
}
