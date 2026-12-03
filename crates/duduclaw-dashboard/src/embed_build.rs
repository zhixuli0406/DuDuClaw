//! Shared deterministic dashboard asset generation for the build script and tests.
use std::{fs, io::{self, Write}, path::Path};
use flate2::{Compression, GzBuilder};

pub fn normalize_path(path: &str) -> String {
    path.replace('\\', "/")
}

pub fn encode_asset(path: &str, bytes: &[u8]) -> io::Result<(bool, Vec<u8>)> {
    let extension = Path::new(path).extension().and_then(|s| s.to_str()).unwrap_or("");
    if path == "index.html" || !matches!(extension, "js" | "mjs" | "css" | "svg" | "json" | "txt" | "map" | "webmanifest") {
        return Ok((false, bytes.to_vec()));
    }
    let mut encoder = GzBuilder::new().mtime(0).operating_system(255)
        .write(Vec::new(), Compression::best());
    encoder.write_all(bytes)?;
    let compressed = encoder.finish()?;
    if (compressed.len() as u128) * 100 < (bytes.len() as u128) * 90 {
        Ok((true, compressed))
    } else {
        Ok((false, bytes.to_vec()))
    }
}

fn collect(root: &Path, directory: &Path, paths: &mut Vec<String>) -> io::Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            collect(root, &path, paths)?;
        } else if entry.file_type()?.is_file() {
            paths.push(normalize_path(path.strip_prefix(root).unwrap().to_str()
                .expect("dashboard asset path must be UTF-8")));
        }
    }
    Ok(())
}

pub fn generate(dist: &Path, out: &Path) -> io::Result<()> {
    assert!(dist.is_dir(), "dashboard dist/ is missing; build the frontend first");
    let mut paths = Vec::new();
    collect(dist, dist, &mut paths)?;
    paths.sort();
    fs::create_dir_all(out)?;
    let mut source = String::from("static DASHBOARD_ASSETS: AssetTable = &[\n");
    for (index, path) in paths.iter().enumerate() {
        let (gzip, bytes) = encode_asset(path, &fs::read(dist.join(path))?)?;
        let output_path = format!("/dashboard-asset-{index}.bin");
        fs::write(out.join(format!("dashboard-asset-{index}.bin")), bytes)?;
        let encoding = if gzip { "Gzip" } else { "Identity" };
        source.push_str(&format!("    ({path:?}, Encoding::{encoding}, include_bytes!(concat!(env!(\"OUT_DIR\"), {output_path:?}))),\n"));
    }
    source.push_str("];\n");
    fs::write(out.join("dashboard_assets.rs"), source)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deterministic_generation() {
        let root = std::env::temp_dir().join(format!("duduclaw-embed-{}", std::process::id()));
        let dist = root.join("dist");
        fs::create_dir_all(dist.join("assets")).unwrap();
        fs::write(dist.join("index.html"), "<head></head>").unwrap();
        fs::write(dist.join("assets/z.js"), "const value = 1;\n".repeat(200)).unwrap();
        fs::write(dist.join("assets/a.css"), "body {}".repeat(200)).unwrap();
        generate(&dist, &root.join("one")).unwrap();
        generate(&dist, &root.join("two")).unwrap();
        for name in ["dashboard_assets.rs", "dashboard-asset-0.bin", "dashboard-asset-1.bin", "dashboard-asset-2.bin"] {
            assert_eq!(fs::read(root.join("one").join(name)).unwrap(), fs::read(root.join("two").join(name)).unwrap());
        }
        let source = fs::read_to_string(root.join("one/dashboard_assets.rs")).unwrap();
        assert!(source.find("assets/a.css").unwrap() < source.find("assets/z.js").unwrap());
        let gzip = fs::read(root.join("one/dashboard-asset-1.bin")).unwrap();
        assert_eq!(&gzip[3..8], &[0, 0, 0, 0, 0]); // No filename, mtime zero.
        assert_eq!(gzip[9], 255);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn keeps_raw_when_compression_is_not_worthwhile() {
        assert_eq!(encode_asset("tiny.js", b"hi").unwrap(), (false, b"hi".to_vec()));
        let bytes = vec![b'a'; 1024];
        for path in ["index.html", "font.woff2", "image.png", "image.jpg", "image.webp", "favicon.ico"] {
            assert_eq!(encode_asset(path, &bytes).unwrap(), (false, bytes.clone()));
        }
    }

    #[test]
    fn normalizes_backslash_paths() {
        assert_eq!(normalize_path("assets\\nested\\app.js"), "assets/nested/app.js");
    }
}
