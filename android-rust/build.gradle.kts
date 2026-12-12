// Root build file: the plugin version lives here so `app` only applies it, the
// same split the product's own `android/` project uses (AGP 8.7.3).
plugins {
    id("com.android.application") version "8.7.3" apply false
}
