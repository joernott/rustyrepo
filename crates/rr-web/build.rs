//! Embeds the documentation (docs/README.md and docs/<guide>/*.md) into the
//! binary: writes `$OUT_DIR/docs.rs` with a table of (path, text).

use std::fmt::Write as _;
use std::path::Path;

fn main() {
    let docs = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs");
    let docs = docs.canonicalize().expect("docs directory");
    println!("cargo:rerun-if-changed={}", docs.display());
    let mut files = vec!["README.md".to_string()];
    let mut guides: Vec<_> = std::fs::read_dir(&docs)
        .expect("read docs")
        .map(|e| e.expect("docs entry").path())
        .filter(|p| p.is_dir())
        .collect();
    guides.sort();
    for guide in guides {
        println!("cargo:rerun-if-changed={}", guide.display());
        let name = guide.file_name().unwrap().to_str().expect("UTF-8 guide name").to_string();
        let mut chapters: Vec<String> = std::fs::read_dir(&guide)
            .expect("read guide")
            .map(|e| e.expect("guide entry").file_name().into_string().expect("UTF-8 file name"))
            .filter(|f| f.ends_with(".md"))
            .collect();
        chapters.sort();
        files.extend(chapters.into_iter().map(|c| format!("{name}/{c}")));
    }
    let mut out = String::from("/// The documentation: (path below docs/, text).\nconst DOCS: &[(&str, &str)] = &[\n");
    for f in &files {
        let full = docs.join(f);
        writeln!(out, "    ({f:?}, include_str!({:?})),", full.display().to_string()).unwrap();
    }
    out.push_str("];\n");
    let dest = Path::new(&std::env::var("OUT_DIR").unwrap()).join("docs.rs");
    std::fs::write(dest, out).expect("write docs.rs");
}
