import java.util.Properties

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

val keystorePropsFile = rootProject.file("keystore.properties")
val keystoreProps = Properties().apply {
    if (keystorePropsFile.exists()) {
        keystorePropsFile.inputStream().use { load(it) }
    }
}

android {
    namespace = "com.lilac.anime.android"
    compileSdk = 36

    defaultConfig {
        applicationId = "com.lilac.anime.android"
        minSdk = 26
        targetSdk = 35
        versionCode = 10
        versionName = "0.0.10"

        ndk {
            abiFilters += listOf("arm64-v8a")
        }

        externalNativeBuild {
            cmake {
                cppFlags += "-std=c++17"
                arguments += listOf("-DANDROID_STL=c++_shared")
            }
        }
    }

    signingConfigs {
        if (keystorePropsFile.exists()) {
            create("release") {
                storeFile = rootProject.file(keystoreProps.getProperty("storeFile"))
                storePassword = keystoreProps.getProperty("storePassword")
                keyAlias = keystoreProps.getProperty("keyAlias")
                keyPassword = keystoreProps.getProperty("keyPassword")
            }
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                "proguard-rules.pro"
            )
            signingConfig = if (keystorePropsFile.exists()) {
                signingConfigs.getByName("release")
            } else {
                signingConfigs.getByName("debug")
            }
        }
        debug {
            isMinifyEnabled = false
            // Installs beside the release app (own package, own data) and shows as "LilacAnime-debug"
            // (src/debug/res/values/strings.xml); the version reads e.g. 0.0.10-debug.
            applicationIdSuffix = ".debug"
            versionNameSuffix = "-debug"
        }
    }

    buildFeatures {
        // BuildConfig.DEBUG gates the debug-only logcat output and WebView inspection.
        buildConfig = true
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    kotlinOptions {
        jvmTarget = "17"
    }

    externalNativeBuild {
        cmake {
            path = file("src/main/cpp/CMakeLists.txt")
        }
    }

    packaging {
        jniLibs {
            useLegacyPackaging = true
        }
    }

    androidResources {
        noCompress += listOf("wasm", "woff2", "png", "jpg", "js", "json")
    }
}

dependencies {
    implementation("androidx.core:core-ktx:1.15.0")
    implementation("androidx.appcompat:appcompat:1.7.0")
    implementation("androidx.activity:activity-ktx:1.9.3")
    implementation("androidx.webkit:webkit:1.12.1")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.9.0")
    implementation("com.google.android.gms:play-services-cast-framework:22.0.0")
    implementation("androidx.mediarouter:mediarouter:1.7.0")
    testImplementation("junit:junit:4.13.2")
}

// Rust (../rust, the backend the page is served by): `cargo ndk` builds liblilac_rust.so for each ABI into build/rustJniLibs, packaged with the other
// native libraries. Needs Rust from rustup (with the aarch64-linux-android and armv7-linux-androideabi targets) and
// cargo-ndk; cargo is taken from ~/.cargo/bin when it is not on PATH.
val rustDir = rootProject.file("rust")
val rustJniLibs = layout.buildDirectory.dir("rustJniLibs")
android.sourceSets.getByName("main").jniLibs.srcDir(rustJniLibs)
val buildRust by tasks.registering(Exec::class) {
    group = "build"
    description = "Builds the Rust library (rust/) for Android with cargo-ndk."
    inputs.dir(rustDir.resolve("src"))
    inputs.files(rustDir.resolve("Cargo.toml"), rustDir.resolve("Cargo.lock"))
    outputs.dir(rustJniLibs)
    workingDir = rustDir
    val cargoBin = File(System.getProperty("user.home"), ".cargo/bin")
    val windows = System.getProperty("os.name").lowercase().contains("windows")
    val cargo = File(cargoBin, if (windows) "cargo.exe" else "cargo").takeIf { it.exists() }?.path ?: "cargo"
    commandLine(cargo, "ndk", "-t", "arm64-v8a", "-P", "26", "-o", rustJniLibs.get().asFile.path, "build", "--release", "--lib")
    environment("PATH", cargoBin.path + File.pathSeparator + System.getenv("PATH"))
    doFirst { environment("ANDROID_NDK_HOME", android.ndkDirectory.path) }
}
tasks.named("preBuild") { dependsOn(buildRust) }
