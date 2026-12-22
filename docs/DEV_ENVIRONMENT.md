# 개발·빌드 환경 (다른 PC에서 시작하기)

이 문서만 따라 하면 새 Windows PC에서 저장소를 받아 Debug/Release APK를 빌드할 수 있습니다.
2026-12-09에 툴체인을 올렸습니다(AGP 8.7.3 → 9.5.3 등). 예전 환경에서 넘어온다면 [달라진 점](#2026-12-09에-달라진-점)부터 보세요.

## 한눈에 보기

| 항목 | 버전 | 어디에 정해져 있나 |
|---|---|---|
| JDK | **17** 이상 (17.0.19로 확인) | `JAVA_HOME` |
| Gradle | **9.6.0** | `gradle/wrapper/gradle-wrapper.properties`, `build-apk.bat`, CI |
| Android Gradle Plugin | **9.5.3** | `build.gradle.kts` |
| Kotlin | **2.4.21** (AGP 9 내장 Kotlin, 버전만 루트에서 고정) | `build.gradle.kts` |
| compileSdk / targetSdk / minSdk | 36 / 35 / 26 | `app/build.gradle.kts` |
| Android SDK Build-Tools | **36.0.0** (AGP가 첫 빌드 때 자동 설치) | AGP 9.5 기본값 |
| NDK | **27.2.12479018** (고정) | `app/build.gradle.kts`의 `ndkVersion`, CI |
| CMake | **3.22.1** (고정) | `app/build.gradle.kts`의 `externalNativeBuild.cmake.version` |
| Rust | stable (1.100.0으로 확인), 타깃 `aarch64-linux-android` | — |
| cargo-ndk | 4.x (4.1.2로 확인) | — |
| ABI | `arm64-v8a`만 | `app/build.gradle.kts`의 `abiFilters` |

Python과 Node.js는 빌드에 필요 없습니다(웹 화면은 `app/src/main/assets/nodejs-project/`의 정적 파일입니다).

## 1. 설치

### JDK 17
- Temurin 17 등 아무 JDK 17 이상을 설치하고 `JAVA_HOME`을 지정합니다.
- `build-apk.bat`은 `JAVA_HOME`이 없으면 `C:\jdk-17.0.2`, `D:\JAVA` 순서로 찾습니다.
- JDK 25는 **필요 없습니다.** (LiteRT-LM 0.20.x는 Java 25 바이트코드지만 지금은 0.19.1(Java 21)을 씁니다. 0.20.x로 올려도) 그걸 읽는 건 AGP 9의 D8이라 실행 JDK와 무관합니다. 다만 앞으로 `.java` 소스나 PC에서 도는 JVM 단위 테스트가 LiteRT-LM 클래스를 직접 쓰게 되면 그때는 JDK 25가 필요합니다.

### Android SDK
Android Studio를 설치하거나 command-line tools만 받은 뒤, SDK 경로(보통 `%LOCALAPPDATA%\Android\Sdk`)에 아래를 설치합니다.

```powershell
sdkmanager "platform-tools" "platforms;android-36" "ndk;27.2.12479018" "cmake;3.22.1"
```

- **NDK와 CMake 버전을 꼭 맞추세요.** 고정한 버전이 없으면 AGP 9.5가 기본 NDK(28 이상, 약 1GB)를 빌드 도중 몰래 받기 시작해서 빌드가 멈춘 것처럼 보입니다.
- Build-Tools 36.0.0은 첫 빌드 때 AGP가 알아서 설치합니다(라이선스는 이미 동의돼 있어야 함: `sdkmanager --licenses`).
- 저장소 루트에 `local.properties`를 만들고 SDK 경로를 적습니다(git에 올리지 않는 파일).

```properties
sdk.dir=C\:\\Users\\<사용자>\\AppData\\Local\\Android\\Sdk
```

### Gradle 9.6.0
저장소에는 `gradlew` 스크립트가 **없습니다**(`gradle/wrapper/gradle-wrapper.properties`만 있음). 아래 중 하나로 준비합니다.

1. [gradle-9.6.0-bin.zip](https://services.gradle.org/distributions/gradle-9.6.0-bin.zip)을 받아 저장소의 `.cache\gradle-9.6.0\`에 풉니다(`.cache\gradle-9.6.0\bin\gradle.bat`이 되게). `build-apk.bat`이 가장 먼저 찾는 위치입니다. `.cache/`는 git에서 제외돼 있습니다.
2. 또는 PATH에 Gradle 9.6.0을 둡니다. `build-apk.bat`은 `%USERPROFILE%\.gradle\wrapper\dists\gradle-9.*`도 찾아 봅니다.

### Rust
```powershell
rustup toolchain install stable
rustup target add aarch64-linux-android
cargo install cargo-ndk --locked
```

Gradle의 `buildRust` 태스크가 `preBuild` 전에 `cargo ndk -t arm64-v8a -P 26 build --release --lib`로 `rust/`를 빌드합니다. cargo는 PATH에 없으면 `%USERPROFILE%\.cargo\bin`에서 찾고, `ANDROID_NDK_HOME`은 Gradle이 위에서 고정한 NDK로 넣어 줍니다.

## 2. 저장소에 이미 들어 있는 것 (따로 받을 필요 없음)

| 경로 | 내용 |
|---|---|
| `app/src/main/jniLibs/arm64-v8a/` | 미리 빌드된 llama.cpp / ggml 라이브러리(llama.cpp b12952). CMake가 이들과 링크합니다 |
| `app/src/main/assets/hexagon/` | Hexagon NPU용 ggml HTP 라이브러리(v73~v85) |
| `whisper-src/` | whisper.cpp 1.9.6 + ggml b12952 헤더(Whisper JNI를 CMake로 빌드) |
| `app/src/main/assets/nodejs-project/` | WebView 화면(HTML/JS/CSS) |
| `rust/vendor/rquickjs-sys/` | 만화·소설 확장을 실행하는 QuickJS 바인딩 0.15.0. Android용 바인딩을 미리 만들어 넣어 `libclang` 없이 빌드됩니다(`rust/Cargo.toml`의 `[patch.crates-io]`). rquickjs를 올릴 때는 이 폴더도 같은 버전으로 바꿔야 합니다 |

Maven에서 받는 것: `litertlm-android:0.19.1`(LiteRT 내장), `litert-npu-runtime-qualcomm`·`-mediatek`·`-google-tensor` 2.3.2(NPU 디스패치), AndroidX, Cast SDK 등. 첫 빌드에 인터넷이 필요합니다.

앱이 실행 중에 받는 것(빌드와 무관): 로컬 AI 모델(Hugging Face), Snapdragon NPU용 QNN 런타임(Maven Central `com.qualcomm.qti:qnn-runtime:2.52.0`, 설정 > 로컬 AI에서 받기 버튼).

## 3. 빌드와 테스트

PowerShell 기준입니다(`.cache\gradle-9.6.0`에 Gradle을 푼 경우).

```powershell
$env:JAVA_HOME = "C:\Program Files\Eclipse Adoptium\jdk-17"   # 설치한 JDK 경로
$env:GRADLE_OPTS = "-Djavax.net.ssl.trustStoreType=Windows-ROOT"
```

```powershell
cd rust; cargo test --lib; cd ..
```

```powershell
.\.cache\gradle-9.6.0\bin\gradle.bat testDebugUnitTest --no-daemon
```

```powershell
.\.cache\gradle-9.6.0\bin\gradle.bat assembleDebug --no-daemon
```

- Debug APK: `app/build/outputs/apk/debug/app-debug.apk` (패키지 `com.lilac.anime.android.debug`, 릴리스 앱과 따로 설치됨)
- Release APK: `build-apk.bat`을 실행하면 `assembleRelease` 후 `LilacAnime-v<versionName>.apk`로 복사합니다.
- 첫 빌드는 C++(llama JNI, whisper.cpp)와 Rust를 모두 컴파일해서 10분 가까이 걸립니다. 이후엔 1~3분입니다.
- Rust만 바꾸지 않았다면 `-x buildRust`로 Rust 빌드를 건너뛸 수 있습니다(이미 `app/build/rustJniLibs`가 있을 때).

### Release 서명
Release 서명에는 git에서 빠져 있는 두 파일이 필요합니다. 기존 PC에서 **안전한 방법으로 따로 옮기세요**(메신저·저장소에 올리지 말 것).

- `lilac-release.jks` (저장소 루트)
- `keystore.properties` (저장소 루트)

```properties
storeFile=lilac-release.jks
storePassword=...
keyAlias=...
keyPassword=...
```

없으면 Release도 debug 키로 서명됩니다. 이렇게 만든 APK는 기존 설치본 위에 업데이트로 설치되지 않습니다. CI는 GitHub Secrets(`RELEASE_KEYSTORE_B64` 등)로 같은 파일을 만듭니다.

## 4. CI (GitHub Actions)
`.github/workflows/ci.yml`이 로컬과 같은 버전을 씁니다: JDK 17(Temurin), Gradle 9.6.0, NDK 27.2.12479018, CMake 3.22.1, Rust stable + `aarch64-linux-android` + cargo-ndk. 툴체인을 바꿀 때는 `app/build.gradle.kts`, `ci.yml`, `build-apk.bat`, 이 문서를 함께 고쳐 주세요.

## 5. 알려진 문제와 해결

| 증상 | 원인 | 해결 |
|---|---|---|
| 빌드가 CPU를 거의 안 쓰고 멈춘 것 같음 | AGP가 없는 NDK/CMake를 받는 중 | `ndkVersion`·CMake 버전이 설치된 것과 같은지 확인. 받다 만 `Sdk\ndk\<버전>` 폴더(`source.properties` 없음)는 지우기 |
| `PKIX path building failed`, SSL 오류, `sdkmanager`의 `IO exception while downloading manifest` | 회사망 등에서 Java 기본 인증서 저장소로는 TLS 검증 실패 | Gradle은 `GRADLE_OPTS`, sdkmanager는 `SDKMANAGER_OPTS`에 `-Djavax.net.ssl.trustStoreType=Windows-ROOT`. curl은 `--ssl-no-revoke` |
| `NDK at ... did not have a source.properties file` | NDK 설치가 중간에 끊김 | 그 버전 폴더를 지우고 `sdkmanager`로 다시 설치 |
| `다른 프로세스가 파일을 사용 중이기 때문에...` (`.cxx`, `build/kotlin`, Gradle 캐시) | 백신/보안 프로그램이 새 파일을 검사하는 동안 잠금 | 같은 명령을 다시 실행하면 대부분 통과. 자주 나면 저장소와 `%USERPROFILE%\.gradle`을 검사 예외로 |
| `Unsupported class file major version 69` (D8) | AGP 8.x로 LiteRT-LM 0.20+를 빌드 | AGP 9 이상 필요(현재 9.5.3) |
| Gradle 스크립트 컴파일 오류(`tasks.registering`, `jniLibs.srcDir`, `android.ndkDirectory`) | Gradle 9/AGP 9에서 막힌 옛 API | 이미 `tasks.register<Exec>`, `jniLibs.directories`, `androidComponents.sdkComponents.ndkDirectory`로 바꿈 |

## 6. 네이티브 라이브러리 16KB 페이지 정렬

- CMake로 빌드하는 라이브러리(`liblilacllama`, `liboclpxy`, `libwhisperjni`, `libwhisperimpl`)는 `-DANDROID_SUPPORT_FLEXIBLE_PAGE_SIZES=ON`으로 16KB 정렬됩니다.
- 남은 4KB 정렬 2개: `jniLibs`에 미리 빌드돼 있는 `libggml-cpu.so`, `libggml-vulkan.so`(llama.cpp b12952, 예전 NDK). 16KB 페이지 기기를 지원하려면 llama.cpp b12952에서 NDK 27.2 + 위 옵션으로 다시 빌드해 교체해야 합니다.
- 확인 방법(정렬 `0x4000`이면 16KB):

```powershell
& "$env:LOCALAPPDATA\Android\Sdk\ndk\27.2.12479018\toolchains\llvm\prebuilt\windows-x86_64\bin\llvm-readelf.exe" -lW app\src\main\jniLibs\arm64-v8a\libggml-cpu.so
```

## 2026-12-09에 달라진 점

| 항목 | 이전 | 현재 | 이유 |
|---|---|---|---|
| AGP | 8.7.3 | 9.5.3 | LiteRT-LM 0.20.1(Java 25 바이트코드)을 dex하려고 |
| Gradle | 8.11.1 | 9.6.0 | AGP 9 요구 |
| Kotlin | 2.2.21 (`kotlin-android` 플러그인) | 2.4.21 (AGP 내장 Kotlin, 루트에서 버전만 고정) | litertlm이 kotlin-reflect 2.4를 씀 |
| `kotlinOptions` | `jvmTarget = "17"` | `kotlin { compilerOptions { jvmTarget = JVM_17 } }` | Kotlin 2.4/AGP 9 |
| NDK | 지정 없음(AGP 기본 27.0) | 27.2.12479018 고정 | AGP 9 기본 NDK 자동 다운로드 방지, CI와 일치 |
| CMake | 지정 없음 | 3.22.1 고정 | 같은 이유 |
| CMake 인자 | `-DANDROID_STL=c++_shared` | + `-DANDROID_SUPPORT_FLEXIBLE_PAGE_SIZES=ON` | 16KB 페이지 정렬 |
| coroutines | 1.9.0 | 1.11.0 | litertlm 의존성에 맞춤 |
| 새 의존성 | — | `litertlm-android:0.19.1`, `litert-npu-runtime-qualcomm`·`-mediatek`·`-google-tensor:2.3.2` | 로컬 AI LiteRT-LM 엔진, 벤더별 NPU. 0.20.x는 NPU JIT 컴파일을 Kotlin에서 켤 수 없어 0.19.1 유지(계획서 10-8) |
| Manifest | `libOpenCL`, `libcdsprpc` | + `libvndksupport`, `libOpenCL-pixel`, `libOpenCL-car`, `libenn_public_api_cpp/ndk` | LiteRT GPU, Exynos ENN (MediaTek·Tensor 시스템 NPU 라이브러리는 디스패치 AAR이 Manifest에 합쳐 줌) |
| ProGuard | — | `com.google.ai.edge.litertlm.**`, `com.google.ai.edge.litert.**` keep | Release(R8)에서 JNI 클래스 보존 |

앱 기능 쪽 변경(로컬 AI 페이지, LiteRT-LM 엔진, QNN 런타임 받기)은 [`PLAN/LITERT_LM_PLAN.md`](../PLAN/LITERT_LM_PLAN.md)의 "10. 구현 현황"에 정리돼 있습니다.
