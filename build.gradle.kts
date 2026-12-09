plugins {
    id("com.android.application") version "9.5.3" apply false
    // AGP 9 compiles Kotlin itself (built-in Kotlin); this only picks the Kotlin version it uses (litertlm needs 2.3+).
    id("org.jetbrains.kotlin.android") version "2.4.21" apply false
}
