//! `pdk` — short alias for `paddock`. Forwards every argument.
#[path = "../shim.rs"]
mod shim;

fn main() {
    shim::run(None);
}
