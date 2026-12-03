#[path = "src/embed_build.rs"]
mod embed_build;

fn main() {
    println!("cargo:rerun-if-changed=dist");
    let out = std::env::var_os("OUT_DIR").expect("OUT_DIR must be set");
    embed_build::generate(std::path::Path::new("dist"), std::path::Path::new(&out))
        .expect("failed to embed dashboard assets");
}
