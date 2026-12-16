# Sourced by binary release scripts from the repository root.
# Sets VERSION and DIST only after validating the tag against the binary version
# and checking that the DSH runtime this build pins is already published.
release_version() {
    local cargo_version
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
        echo "The binary reports v$cargo_version; cannot release it as $VERSION" >&2
        return 1
    fi
    DIST="$PWD/dist/$VERSION"
    mkdir -p "$DIST"
    # The runtime ships from its own repository, once per pin; a release whose
    # users could not fetch it must not go out.
    bash scripts/check-dsh-runtime-published.sh
}
