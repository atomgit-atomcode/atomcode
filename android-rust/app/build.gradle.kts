plugins {
    id("com.android.application")
}

/// A provider APK is a carrier, not an app: its payload is `jniLibs/arm64-v8a/`
/// and the only thing Android must do is unpack those into `nativeLibraryDir`,
/// where this product's launcher may execute them (§P5.7: a data-dir binary
/// returns 126).
///
/// `scripts/build-android-rust-provider.sh` fills `jniLibs` before Gradle runs, so
/// this file has no source dependencies and no build config of its own.
android {
    namespace = "com.atomcode.tools.rust"
    compileSdk = 36

    defaultConfig {
        applicationId = "com.atomcode.tools.rust"
        minSdk = 26
        targetSdk = 36
        versionCode = 1
        versionName = providers.environmentVariable("ATOMCODE_RUST_VERSION").orNull ?: "1.100.1"
    }

    buildFeatures {
        buildConfig = false
    }

    packaging {
        jniLibs {
            // Must stay true. With the modern default the `.so` files stay inside
            // the APK and are loaded from there, so `nativeLibraryDir` would be
            // empty and every provider command would be missing.
            useLegacyPackaging = true
        }
    }
}
