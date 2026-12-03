//! Build engine version fingerprints without embedding the source in releases.

#[path = "src/source_fingerprints.rs"]
mod source_fingerprint_inputs;

fn main() {
    generate_source_fingerprints();
}

fn generate_source_fingerprints() {
    use sha2::{Digest, Sha256};

    println!("cargo:rerun-if-changed=src/source_fingerprints.rs");
    let manifest_dir = std::path::PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("Cargo manifest directory"),
    );
    let mut generated = String::new();
    for (name, paths) in source_fingerprint_inputs::GROUPS {
        let mut hash = Sha256::new();
        for path in *paths {
            println!("cargo:rerun-if-changed=src/{path}");
            let source = manifest_dir.join("src").join(path);
            hash.update(std::fs::read(&source).unwrap_or_else(|error| {
                panic!("read fingerprint source {}: {error}", source.display())
            }));
        }
        generated.push_str(&format!(
            "pub const {name}: &str = \"{:x}\";\n",
            hash.finalize(),
        ));
    }
    let out_dir = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("Cargo OUT_DIR"));
    std::fs::write(out_dir.join("source_fingerprints.rs"), generated)
        .expect("write generated source fingerprints");
}
