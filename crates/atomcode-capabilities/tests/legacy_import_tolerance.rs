//! Sessions written by older recovery tools must survive the catalog scan.
//!
//! `read_meta_artifact` deserializes each `.meta`; anything that fails disappears
//! from the catalog instead of being listed. Two shapes did exactly that:
//! an `import_info.kind` this build does not know, and a missing
//! `import_info.source_sha256`. Both are covered here at the serde boundary,
//! which is where the drop happened.

#![cfg(feature = "session")]

use atomcode_capabilities::session::manager::{ImportInfo, ImportKind};

#[test]
fn unknown_import_kind_deserializes_instead_of_losing_the_session() {
    let json = r#"{"legacy_schema":"v1","source_sha256":"","importer_version":1,
                   "kind":"snapshot_only"}"#;
    let info: ImportInfo =
        serde_json::from_str(json).expect("an unknown kind must not fail the whole .meta");
    assert_eq!(info.kind, ImportKind::Unknown);
}

#[test]
fn missing_source_sha256_deserializes_instead_of_losing_the_session() {
    let json = r#"{"legacy_schema":"v1","importer_version":1,"kind":"full"}"#;
    let info: ImportInfo =
        serde_json::from_str(json).expect("a missing digest must not fail the whole .meta");
    assert_eq!(info.source_sha256, "");
    assert_eq!(info.kind, ImportKind::Full);
}

#[test]
fn known_values_are_unaffected() {
    let json = r#"{"legacy_schema":"v2","source_sha256":"aaaa","importer_version":3,
                   "kind":"metadata_only"}"#;
    let info: ImportInfo = serde_json::from_str(json).expect("known shape still parses");
    assert_eq!(info.kind, ImportKind::MetadataOnly);
    assert_eq!(info.source_sha256, "aaaa");
}
