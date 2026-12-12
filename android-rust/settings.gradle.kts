// The rust provider is one module: an APK whose whole job is to carry binaries in
// `nativeLibraryDir`. Nothing here is Kotlin, so only the Android plugin is
// declared — the version comes from the app's root build so both halves of the
// product build with one AGP.
pluginManagement {
    repositories {
        google()
        mavenCentral()
        gradlePluginPortal()
    }
}

dependencyResolutionManagement {
    repositories {
        google()
        mavenCentral()
    }
}

rootProject.name = "rust-provider"
include(":app")
