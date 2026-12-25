//! Compile the C half of each grammar in `grammars/`: everything upstream ships
//! except the two parse tables, which `src/lib.rs` embeds compressed.

const BASH: &[&str] = &["bash"];
const CODE: &[&str] = &[
    "c",
    "c_sharp",
    "cpp",
    "go",
    "java",
    "javascript",
    "kotlin",
    "php",
    "python",
    "rust",
    "tsx",
    "typescript",
];

fn main() {
    for (feature, names) in [("CARGO_FEATURE_BASH", BASH), ("CARGO_FEATURE_CODE", CODE)] {
        if std::env::var_os(feature).is_some() {
            names.iter().for_each(|name| compile(name));
        }
    }
}

fn compile(name: &str) {
    let dir = std::path::Path::new("grammars").join(name);
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut build = cc::Build::new();
    build.std("c11").include(&dir).warnings(false);
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        build.flag("-utf-8");
    }
    build.file(dir.join("parser.c"));
    // Not every language needs one.
    let scanner = dir.join("scanner.c");
    if scanner.exists() {
        build.file(scanner);
    }
    build.compile(&format!("atomcode-grammar-{name}"));
}
