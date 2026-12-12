/*
 * `rustc` as the agent sees it: point the stub at the data package's sysroot, then
 * exec it.
 *
 * Why this exists: rustc derives its sysroot (the `lib/rustlib` tree with the
 * target's rlibs) from its own location. On Android the executable must live in
 * the APK's `nativeLibraryDir`, while the sysroot is a market data package under
 * the app's files directory — never siblings, so the compiler has to be told.
 *
 * Why a binary and not a shell script: a script in the data directory cannot be
 * executed either (the same exit 126 that forced the APK carrier at all).
 *
 * The sysroot comes from the environment, set by the launcher that links the data
 * package (`ATOMCODE_RUST_SYSROOT`), so this binary carries no build-time path.
 *
 * Build: see scripts/build-android-rust-provider.sh (NDK clang).
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define MAX_PATH 4096

int main(int argc, char **argv) {
    char exe[MAX_PATH];
    ssize_t n = readlink("/proc/self/exe", exe, sizeof exe - 1);
    if (n <= 0) {
        perror("rustc: cannot resolve my own path");
        return 127;
    }
    exe[n] = '\0';

    /* The stub sits beside this launcher as `librustc-real.so`. */
    char *slash = strrchr(exe, '/');
    if (slash == NULL) {
        fprintf(stderr, "rustc: unexpected executable path %s\n", exe);
        return 127;
    }
    *slash = '\0';
    char real[MAX_PATH];
    if (snprintf(real, sizeof real, "%s/librustc-real.so", exe) >= (int)sizeof real) {
        fprintf(stderr, "rustc: path too long\n");
        return 127;
    }

    const char *sysroot = getenv("ATOMCODE_RUST_SYSROOT");
    if (sysroot == NULL || *sysroot == '\0') {
        fprintf(stderr,
                "rustc: ATOMCODE_RUST_SYSROOT is not set (install the rust-sysroot data package)\n");
        return 127;
    }

    /* argv: [launcher, --sysroot, <root>, original args…] — rustc takes the flag
     * anywhere before the crate path, so prepending is safe. */
    char **args = calloc((size_t)argc + 3, sizeof *args);
    if (args == NULL) {
        perror("rustc: out of memory");
        return 127;
    }
    args[0] = real;
    args[1] = "--sysroot";
    args[2] = (char *)sysroot;
    for (int i = 1; i < argc; i++) {
        args[i + 2] = argv[i];
    }
    args[argc + 2] = NULL;

    execv(real, args);
    perror("rustc: cannot exec the compiler");
    return 127;
}
