# Sourced by binary release scripts from the repository root.
# Sets VERSION and DIST only after validating the tag against the binary version.
stage_dsh_release() {
    local cargo_version archive
    cargo_version=$(awk -F'"' '
        /^\[workspace\.package\]/ { in_section = 1; next }
        /^\[/ { in_section = 0 }
        in_section && /^version *=/ { print $2; exit }
    ' Cargo.toml)
    if [ -z "$cargo_version" ]; then
        echo "Cannot determine the binary version from Cargo.toml" >&2
        return 1
    fi
    VERSION="${1:-v$cargo_version}"
    if [ "$VERSION" != "v$cargo_version" ]; then
        echo "DSH first-use downloads target v$cargo_version; cannot stage the archive under $VERSION" >&2
        return 1
    fi
    DIST="$PWD/dist/$VERSION"
    archive="${DSH_RUNTIME_ARCHIVE:-$DIST/dsh-runtime.tar.gz}"
    if [ ! -f "$archive" ]; then
        echo "Missing DSH release archive: $archive. Run scripts/build-dsh-runtime.sh \"$DIST\" or set DSH_RUNTIME_ARCHIVE." >&2
        return 1
    fi
    python3 integrations/dsh/package-runtime.py --from-archive "$archive" "$DIST"
}
