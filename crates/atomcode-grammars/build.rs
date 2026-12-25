//! Compile the C half of each grammar in `grammars/`: everything upstream ships
//! except the two parse tables, which `src/lib.rs` embeds compressed.

fn main() {
    for name in ["kotlin"] {
        let dir = std::path::Path::new("grammars").join(name);
        println!("cargo:rerun-if-changed={}", dir.display());
        let mut build = cc::Build::new();
        build.std("c11").include(&dir).warnings(false);
        if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
            build.flag("-utf-8");
        }
        for file in ["parser.c", "scanner.c"] {
            build.file(dir.join(file));
        }
        build.compile(&format!("atomcode-grammar-{name}"));
    }
}
