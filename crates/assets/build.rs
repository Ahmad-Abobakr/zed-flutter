fn main() {
    // `assets` embeds files from `../../assets` via `rust_embed`, which is
    // outside this crate's package directory. Tell Cargo to rerun this build
    // script (and rebuild the embedded asset table) when assets change.
    println!("cargo::rerun-if-changed=../../assets");
}
