import java.util.Properties

plugins {
    id("com.android.application")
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
    // Pinned (CI installs this one): AGP 9's default NDK is newer and would be downloaded on the first build.
    ndkVersion = "27.2.12479018"

    defaultConfig {
        applicationId = "com.lilac.anime.android"
        minSdk = 26
        targetSdk = 35
        versionCode = 20
        versionName = "0.0.20"

        ndk {
            abiFilters += listOf("arm64-v8a")
        }

        externalNativeBuild {
            cmake {
                cppFlags += "-std=c++17"
                // FLEXIBLE_PAGE_SIZES: 16 KB-aligned libraries, which 16 KB page devices need (NDK 28+ does it by default).
                arguments += listOf("-DANDROID_STL=c++_shared", "-DANDROID_SUPPORT_FLEXIBLE_PAGE_SIZES=ON")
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


    externalNativeBuild {
        cmake {
            path = file("src/main/cpp/CMakeLists.txt")
            version = "3.22.1"
        }
    }

    packaging {
        jniLibs {
            useLegacyPackaging = true
            // LiteRT-LM and the Qualcomm NPU dispatch ship x86_64/armeabi-v7a copies; abiFilters keeps arm64-v8a only.
            pickFirsts += "lib/arm64-v8a/libc++_shared.so"
        }
    }

    androidResources {
        noCompress += listOf("wasm", "woff2", "png", "jpg", "js", "json")
    }
}

kotlin {
    compilerOptions {
        jvmTarget.set(org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17)
    }
}

dependencies {
    implementation("androidx.core:core-ktx:1.15.0")
    implementation("androidx.appcompat:appcompat:1.7.0")
    implementation("androidx.activity:activity-ktx:1.9.3")
    // One launch screen from the tap to the page (MainActivity holds it until the page has loaded), on every Android version.
    implementation("androidx.core:core-splashscreen:1.0.1")
    implementation("androidx.webkit:webkit:1.12.1")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.11.0")
    // LiteRT-LM (.litertlm models, run in :localai by LiteRtLmServer): GPU (ML Drift), CPU (XNNPACK) and LiteRT built in.
    // Kept at 0.19.1: from 0.20.0 LiteRT-LM JIT-compiles an NPU_Uncompiled model for the NPU only when given a
    // compiler plugin directory (litert_compiler_lib_dir), which its Kotlin API cannot pass, so the model ran on the
    // CPU. 0.19.1 takes the plugin from the dispatch directory Backend.NPU names. Move up once the Kotlin API takes it.
    implementation("com.google.ai.edge.litertlm:litertlm-android:0.19.1")
    // NPU dispatches: 2.4.x, not 2.3.x. The LiteRT in litertlm 0.19.1 looks up the new C ABI
    // (LiteRtDispatchQueryInterface, LiteRtCompilerPluginQueryInterface); 2.3.2 exports only the old one
    // (LiteRtDispatchGetApi, LiteRtCreateCompilerPlugin), so the NPU failed to register and the model ran on the CPU.
    // Snapdragon (~1.4 MB): the QNN HTP runtime it drives is not bundled: 설정 downloads it
    // (rust/src/ipc/translate/qnn.rs) from Maven Central (com.qualcomm.qti:qnn-runtime) when the user asks for it.
    implementation("com.google.ai.edge.litert:litert-npu-runtime-qualcomm:2.4.1")
    // MediaTek Dimensity (NeuroPilot, ~0.5 MB) and Google Tensor (Edge TPU, ~1.5 MB) NPU dispatches: both drive the
    // phone's own system NPU libraries, which their AARs declare as <uses-native-library> (merged into the manifest).
    implementation("com.google.ai.edge.litert:litert-npu-runtime-mediatek:2.4.1")
    implementation("com.google.ai.edge.litert:litert-npu-runtime-google-tensor:2.4.1")
    implementation("com.google.android.gms:play-services-cast-framework:22.0.0")
    implementation("androidx.mediarouter:mediarouter:1.7.0")
    // Native opt-in ExoPlayer + GLES 3.2 frame interpolation player (Phase 0~1)
    implementation("androidx.media3:media3-exoplayer:1.11.1")
    implementation("androidx.media3:media3-exoplayer-hls:1.11.1")
    implementation("androidx.media3:media3-datasource:1.11.1")
    testImplementation("junit:junit:4.13.2")
}

// Rust (../rust, the backend the page is served by): `cargo ndk` builds liblilac_rust.so for each ABI into build/rustJniLibs, packaged with the other
// native libraries. Needs Rust from rustup (with the aarch64-linux-android and armv7-linux-androideabi targets) and
// cargo-ndk; cargo is taken from ~/.cargo/bin when it is not on PATH.
val rustDir = rootProject.file("rust")
val rustJniLibs = layout.buildDirectory.dir("rustJniLibs")
android.sourceSets.getByName("main").jniLibs.directories.add(rustJniLibs.get().asFile.path)
val ndkDirectory = androidComponents.sdkComponents.ndkDirectory
val buildRust = tasks.register<Exec>("buildRust") {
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
    doFirst { environment("ANDROID_NDK_HOME", ndkDirectory.get().asFile.path) }
}
tasks.named("preBuild") { dependsOn(buildRust) }
