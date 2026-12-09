# LilacAnime for Android

> 이 프로젝트는 [LilacAnime](https://github.com/dream150/LilacAnime)와 [LilacAnime-desktop](https://github.com/whispelyn-byte/LilacAnime-desktop)을 기반으로 안드로이드 환경에 맞게 포크·개발한 앱입니다.
>
> **안내:** 이 프로젝트는 원 제작자의 허락을 받지 않고 개인적으로 포크·개발한 것입니다. 원 제작자가 요청하면 저장소와 배포 파일(APK)을 포함해 이 프로젝트 전체를 삭제할 수 있습니다.

안드로이드용 애니메이션 스트리밍 · 오프라인 다운로드 · AI 자막 번역 앱입니다.  
Kotlin(WebView · Android 브리지)과 Rust 네이티브 백엔드(`liblilac_rust.so`)로 구성되어 있습니다.

## 주요 기능

- **통합 탐색 및 재생**
  - 다양한 애니메이션 소스 탐색, 검색, 방영 시간표 및 작품 상세 정보(TMDB · AniList · Jikan) 제공
  - HLS / MP4 스트림 프록시, OP/ED 스킵(AniSkip), 화질·배속·제스처·전체화면 제어
  - Rust `rustls` 기반 **DoH + TLS 1.3 ECH(Encrypted Client Hello)** 내장
  - 시스템 라이트/다크 테마 자동 적용
- **Chromecast(TV) 전송**
  - 재생 중인 회차를 Chromecast · Google TV로 전송(휴대폰이 같은 Wi-Fi의 TV에 스트림을 중계하는 LAN 게이트웨이, VPN 사용 중에도 Wi-Fi 주소로 중계)
  - 화면의 자막(싱크 보정 · 번역 포함)을 TV에 함께 표시, 자막 켜기/끄기
  - 플레이어 컨트롤 · OP/ED 스킵 · 시청 기록이 TV 재생을 따라가고, 다음 화 자동 전송, 전송 종료 시 폰에서 이어보기
  - 알림 · 잠금화면 컨트롤, 같은 Wi-Fi 안내, Wi-Fi 변경 시 자동 종료
- **오프라인 다운로드**
  - HLS(분리 오디오 포함) 및 MP4 회차 다운로드, 이어받기, 자막·포스터·트랙 자동 첨부
- **자막 검색 · 렌더링 · 자동 싱크**
  - Kairan · Csora · Anissia · Aniall · Jimaku 자막 검색 (ZIP · 7z · RAR4/RAR5 압축 해제 지원), 교차/한국 사이트 자막 트랙 조회, 로컬 자막/폰트 불러오기
  - ASS/SSA(JASSUB) 렌더링(번역 위치 유지), TV 방송 자막 정리(VTT 변환·조각난 줄 합치기) 및 트랙/음성 기반 자막 싱크 자동 보정
- **AI 자막 번역 및 음성 인식**
  - 클라우드 번역 API(Gemini · OpenAI · Claude · Qwen · DeepL · Raon · K-EXAONE) 지원, Gemini 4 Hydrogen · 3.8 Flash 전용 프롬프트
  - 온디바이스 로컬 AI 번역(`llama.cpp`, Snapdragon Hexagon NPU · Adreno OpenCL · Vulkan GPU(Exynos 등) · ARM64 CPU / `LiteRT-LM` `.litertlm`, GPU · CPU · Snapdragon NPU), Gemma 4 E4B 전용 프롬프트
  - 온디바이스 Whisper AI 일본어 음성 인식 자막 생성(`whisper.cpp`)
- **기기 동기화 및 인앱 업데이트**
  - 시청 기록 · 찜 목록 기기 간 동기화 및 GitHub 릴리스 기반 APK 업데이트
- **보안 및 안정성**
  - 로컬 서버(`127.0.0.1`) · `/__flix` 프록시 토큰 인증, Cross-Site 요청 차단, CORS `*` 제거
  - 스트림 프록시의 루프백·사설 대역 접근(SSRF) 차단, 로컬 파일 경로 제한, ECH 프록시 호스트 화이트리스트
  - 숨김 WebView eval 채널 랜덤 호출 ID · 프레임 출처 검증 · 파일 접근 비활성화
  - Rust `parking_lot::Mutex` 및 IPC/JNI `catch_unwind` 패닉 격리, Release 빌드 R8 코드/리소스 축소 적용

## 로컬 번역 권장 사양

로컬 AI 번역은 64비트(arm64-v8a) 기기에서 동작합니다. 속도는 AP(가속 장치)가, 고를 수 있는 모델은 램 용량이 정합니다.

### AP별 가속

| AP | 가속 방식 | 비고 |
|---|---|---|
| Snapdragon 8 Gen 2 이상 (8 Gen 2 · 8 Gen 3 · 8 Elite · 8 Elite Gen 5) | Hexagon NPU → Adreno GPU(OpenCL) → CPU | 가장 빠름. 앱에 Hexagon v73 이상용 NPU 라이브러리 내장 |
| Snapdragon 8 Gen 1 이하, 7 시리즈 등 | Adreno GPU(OpenCL) → CPU | NPU 미지원 |
| Exynos | GPU(Vulkan) → CPU | NPU 미지원 |
| 그 외 (Dimensity 등) | CPU | 가벼운 모델 권장 |

**설정 > 자막 자동 번역 > 가속 방식**에서 이 기기에서 쓸 수 있는 장치만 고를 수 있습니다. 고른 장치로 모델을 불러오지 못하면 CPU로 번역합니다.

### 램별 모델

| 모델 | 크기 | 권장 | 기종 예 |
|---|---|---|---|
| **Gemma 4 E4B** (기본, 가장 정확) | 5.2GB | Snapdragon 8 Gen 2 이상 + 램 12GB 이상 | 갤럭시 S25 시리즈, S24 Ultra, S23 Ultra, Z 폴드5 · 6, Z 플립6 |
| **Gemma 4 E2B** (가볍고 빠름) | 3.4GB | Snapdragon 8 Gen 2 이상 + 램 8GB 이상 | 갤럭시 S23 · S23+, Z 플립5 |
| **Hy-MT2 1.8B** (가장 가벼움) | 1.1GB | 그 외 기기 | Snapdragon 8 Gen 1 이하, Exynos · Dimensity 기기 |

- 램이 10GB 미만인 기기에서 Gemma 4 E4B를 고르면 앱이 메모리 부족 경고를 띄웁니다.
- 국내판 갤럭시 S24 · S24+는 Exynos 2400이라 NPU 가속이 되지 않습니다(S24 Ultra만 Snapdragon).
- Whisper AI 자막(음성 인식)의 NPU 가속도 Snapdragon 8 Gen 2 이상에서만 동작하며, 그 외 기기에서는 CPU로 처리합니다.

### LiteRT-LM 모델 (시험 기능)

`.litertlm` 모델은 llama.cpp 대신 Google의 LiteRT-LM으로 실행됩니다(고른 모델의 파일 형식으로 엔진이 정해져요). 같은 Gemma 4를 더 작게 담아 메모리를 덜 씁니다.

| 모델 | 크기 | 가속 |
|---|---|---|
| Gemma 4 E4B (LiteRT-LM) | 3.7GB | GPU → CPU |
| Gemma 4 E2B (LiteRT-LM) | 2.6GB | GPU → CPU |
| Gemma 4 E2B NPU (LiteRT-LM) | 2.6GB | Snapdragon NPU 전용 (처음 한 번 기기에서 컴파일) |

- LiteRT-LM의 Snapdragon NPU는 **설정 > 자막 자동 번역 > 로컬 AI 실행 환경**에서 **Snapdragon NPU 런타임**(Qualcomm QNN, 약 82MB)을 받아야 쓸 수 있습니다. APK에는 넣지 않았어요.
- Exynos NPU는 LiteRT의 Samsung 디스패치 라이브러리가 앱에 들어 있을 때만 쓸 수 있습니다(현재 빌드에는 없음).
- `모델 파일 추가 (GGUF · LiteRT-LM)`로 기기에 있는 `.litertlm` 파일도 추가할 수 있습니다.

## 기술 스택

- **Android (Kotlin):** WebView UI 호스트, 네이티브 브리지, MediaCodec 음성 처리, Local AI / Whisper JNI 서비스, Google Cast SDK
- **Backend (Rust):** 로컬 HTTP/IPC 서버, 스트림·ECH 프록시, Cast LAN 게이트웨이, 사이트 스크래퍼, 다운로드 매니저, 자막 검색/변환/싱크, 번역 파이프라인
- **Native (C++ / CMake):** `llama.cpp` JNI(OpenCL · Vulkan), `whisper.cpp` JNI, OpenCL 프록시
- **Frontend:** HTML / CSS / JavaScript (`hls.js`, `JASSUB`, `Anime4K`)

## 빌드 방법

새 PC에서 처음 설정하는 방법, 고정된 툴체인 버전, 자주 나는 빌드 문제는 [docs/DEV_ENVIRONMENT.md](docs/DEV_ENVIRONMENT.md)에 정리돼 있습니다.

### 요구 사항
- JDK 17 이상 (`JAVA_HOME`), Gradle 9.6 · AGP 9.5 · Kotlin 2.4
- Android SDK / NDK 27 (27.2.12479018) · CMake 3.22.1 (`ANDROID_HOME`, `ANDROID_NDK_HOME`)
- Rust (`aarch64-linux-android` 타깃, `arm64-v8a` 단일 ABI 빌드) 및 `cargo-ndk`

### 테스트
```bash
cd rust && cargo test --lib                               # Rust 단위 테스트
./.cache/gradle-9.6.0/bin/gradle :app:testDebugUnitTest   # Kotlin JVM 테스트
```

### Debug APK 빌드
```bash
./.cache/gradle-9.6.0/bin/gradle assembleDebug --no-daemon
```

### Release APK 빌드 (Windows, R8 적용)
JDK·Gradle 경로와 앱 버전을 자동 감지해 `LilacAnime-v<버전>.apk`를 생성합니다.
```bat
build-apk.bat
```

## 출처 및 라이선스

- 원 제작자 프로젝트:
  - [dream150/LilacAnime](https://github.com/dream150/LilacAnime)
  - [whispelyn-byte/LilacAnime-desktop](https://github.com/whispelyn-byte/LilacAnime-desktop)
