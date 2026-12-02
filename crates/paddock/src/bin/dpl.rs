//! Deprecated `dpl` shim: the CLI is now `paddock`. Forwards every argument.
#[path = "../shim.rs"]
mod shim;

fn main() {
    shim::run(Some(
        "note: `dpl` is now `paddock` (alias `pdk`); this `dpl` shim is deprecated and will be removed.",
    ));
}
