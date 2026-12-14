# LilacAnime for Android

> 이 프로젝트는 [LilacAnime](https://github.com/dream150/LilacAnime)와 [LilacAnime-desktop](https://github.com/whispelyn-byte/LilacAnime-desktop)을 기반으로 본인의 안드로이드 환경에 맞게 포크·개발한 앱입니다.
>
> **안내:** 이 프로젝트는 원 제작자의 허락을 받지 않고 개인적으로 포크·개발한 것입니다. 원 제작자가 요청하면 저장소와 배포 파일(APK)을 포함해 이 프로젝트 전체를 삭제할 수 있습니다.

안드로이드용 애니메이션 스트리밍 · 오프라인 다운로드 · AI 프레임 보간 · 온디바이스 AI 자막 번역 앱입니다.  
Kotlin(WebView · ExoPlayer · Android 브리지), Rust 네이티브 백엔드(`liblilac_rust.so`), C++ GPU/AI 네이티브 엔진(`liblilacglplayer.so`, `llama.cpp`, `whisper.cpp`)으로 구성되어 있습니다.

---

## 주요 기능

### 통합 탐색 및 재생
- 다양한 애니메이션 소스 탐색, 검색, 방영 시간표 및 작품 상세 정보(TMDB · AniList · Jikan) 제공
- HLS / MP4 스트림 프록시, OP/ED 스킵(AniSkip), 화질·배속·화면비·제스처·전체화면 제어
- Rust `rustls` 기반 **DoH + TLS 1.3 ECH(Encrypted Client Hello)** 내장
- 시스템 라이트/다크 테마 자동 적용

### 네이티브 AI 재생 · 프레임 보간 · 업스케일링 (선택형 토글)
- **설정 > 기능 및 AI > AI 재생**에서 켜고 끌 수 있는 **Media3 ExoPlayer 제로카피(`SurfaceTexture`) + 네이티브 GPU 렌더러** (기본값 OFF, 재생 중 즉시 기본 WebView 플레이어로 복귀 가능)
- **온디바이스 AI 프레임 보간 (RIFE 4.6 UHD · NCNN Vulkan FP16)**
  - AI가 양방향 광학 흐름(Flow)과 가림 마스크만 추론하고 **1080p 원본 픽셀을 안티-링잉 5-tap Catmull-Rom으로 직접 워핑**해 해상도 저하 없이 60/90/120fps 출력
  - 모델(약 10MB)은 앱 내에서 1회 자동 다운로드(SHA-256 무결성 검증)하며 별도 런타임이 필요 없음
  - 급격한 장면 전환(Scene Cut) 시 추론을 생략하고 원본 프레임으로 깔끔하게 전환
  - AI 보간이 정상 동작(`drop=0`)할 때는 중복 블록 매칭 모션 추정을 생략해 발열과 배터리를 절감
  - 기기 성능상 AI 추론이 지속적으로 느릴 경우(`>50ms`) 기본 프레임 보간으로 자동 전환 및 안내
- **비동기 Vulkan Compute / GLES 3.2 Compute 프레임 보간**
  - `AHardwareBuffer` 제로카피 연동 비동기 Vulkan Compute 모션 추정 및 GLES 3.2 Compute 폴백
  - 목표 프레임(`원본` / `60fps` / `90fps` / `120fps`) 및 **잔상·뭉개짐 줄이기** 4단계(`끄기` / `약하게` / `보통` / `강하게`) 지원
- **Qualcomm SGSR 1 업스케일링**
  - 하드웨어 `textureGather` 기반 SGSR 업스케일(`끄기` / `GSR 업스케일` / `GSR · 더 선명하게`), 애니 선화 링잉 억제 튜닝
- **고주사율 · 자막 · 클린업 완벽 연동**
  - `WindowManager.preferredDisplayModeId` · `Surface.setFrameRate`로 HyperOS/LTPO 기기의 대기 주사율 하락(50Hz 등) 방지
  - 네이티브 모드에서도 **ASS(`JASSUB`)** 및 **VTT/SRT/SMI** 자막 실시간 동기화
  - 워터마크 제거 및 박힌 자막 지우기 셰이더 4종 네이티브 GLES 포팅 및 실시간 영역 지정 지원

### Chromecast(TV) 전송
- 재생 중인 회차를 Chromecast · Google TV로 전송 (휴대폰이 같은 Wi-Fi의 TV에 스트림을 중계하는 LAN 게이트웨이, VPN 사용 중에도 Wi-Fi 주소로 중계)
- 화면의 자막(싱크 보정 · 번역 포함)을 TV에 함께 표시, 자막 켜기/끄기
- 플레이어 컨트롤 · OP/ED 스킵 · 시청 기록 동기화, 다음 화 자동 전송, 전송 종료 시 폰에서 이어보기
- 알림 · 잠금화면 컨트롤, Wi-Fi 변경 시 자동 종료

### 오프라인 다운로드
- HLS(분리 오디오 포함) 및 MP4 회차 다운로드, 이어받기, 자막·포스터·트랙 자동 첨부

### 자막 검색 · 렌더링 · 자동 싱크
- Kairan · Csora · Anissia · Aniall · Jimaku 자막 검색 (ZIP · 7z · RAR4/RAR5 압축 해제 지원), 교차/한국 사이트 자막 트랙 조회, 로컬 자막/폰트 불러오기
- ASS/SSA(`JASSUB`) 렌더링(번역 위치 유지), TV 방송 자막 정리(VTT 변환·조각난 줄 합치기) 및 트랙/음성 기반 자막 싱크 자동 보정
- **음성 기반 자동 싱크**
  - 회차 오디오를 MediaCodec으로 디코딩해 **Silero VAD v5**(`whisper.cpp`, 앱 내장 약 0.9MB)로 말소리 구간과 연속 확률 곡선을 추출 (VAD를 쓸 수 없으면 대역 에너지 기반 판정으로 자동 대체)
  - HLS 스트림은 회차의 **15% · 50% · 82% 지점 3구간(각 약 90초)만 먼저 받아** 세 구간의 결과가 일치하면 전체 다운로드 없이 바로 싱크, 어긋나면 전체 분석으로 전환
  - 챕터 정보가 없는 스트림도 아이캐치 등 4초 이상 무음 구간에서 나눠 구간별로 맞추고, 말소리 시작점(Onset) 일치와 프레임레이트 차이(배속 보정)까지 반영해 0.01초 단위로 보정

### AI 자막 번역 및 음성 인식
- 클라우드 번역 API(Gemini · OpenAI · Claude · Qwen · DeepL · Raon · K-EXAONE) 지원
- 온디바이스 로컬 AI 번역(`llama.cpp`, Snapdragon Hexagon NPU · Adreno OpenCL · Vulkan GPU · ARM64 CPU / `LiteRT-LM` `.litertlm`, GPU · CPU · Snapdragon NPU)
- 온디바이스 Whisper AI 일본어 음성 인식 자막 생성(`whisper.cpp`)

### 보안
- 번역·TMDB API 키를 **Android Keystore(하드웨어 보호) + AES-256-GCM**으로 암호화해 저장

### 기기 동기화 · 인앱 업데이트
- 시청 기록 · 찜 목록 기기 간 동기화 및 GitHub 릴리스 기반 APK 업데이트

---

## 프레임 보간 · AI 재생 권장 사양

네이티브 플레이어 보간은 **Android 8.0+(API 26), 64비트(`arm64-v8a`), OpenGL ES 3.1+ / Vulkan 1.1+** 기기에서 동작합니다.  
**설정 > 기능 및 AI > AI 재생**에서 켤 수 있으며, 켜두면 플레이어 내부 설정에도 **`AI 재생`** 탭이 표시됩니다.

### 보간 방식별 비교

| 방식 | 엔진 | 권장 AP / GPU | 특징 |
|---|---|---|---|
| **RIFE 4.6 UHD AI 보간** (권장) | NCNN Vulkan FP16 + 1080p Catmull-Rom 워핑 | Snapdragon 8 Gen 2 / 8 Gen 3 / 8 Elite 이상 (Adreno 740+) | 반복 패턴(지붕·창살)·빠른 액션에서도 잔상·자글거림 최소, 1080p 원본 선명도 유지 |
| **Vulkan 비동기 Compute 보간** | Vulkan 1.1+ `AHardwareBuffer` 제로카피 | 중급기 이상 Vulkan 1.1 지원 기기 (Adreno · Mali · Xclipse) | 초저부하(~1.5ms), AI 보간이 무거운 기기에서 60/90/120fps 안정 출력 |
| **GLES 3.2 Compute 보간** | OpenGL ES 3.1/3.2 Compute Shader | Vulkan AHB 미지원 기기 자동 폴백 | 별도 설정 없이 자동 전환 |

### AI 모션 추론 해상도 선택 가이드

RIFE 4.6 UHD는 저해상도 이미지를 덮어쓰지 않고 **모션(Flow)만 추론해 1080p 원본 픽셀을 직접 워핑**하므로, 추론 해상도를 낮춰도 화면 선명도는 1080p 그대로 유지됩니다.

| 옵션 | 내부 추론 크기 | 24fps 기준 실측 (Adreno 830) | 권장 |
|---|---|---|---|
| **320p (권장)** | `512 × 288` | **24 ~ 28ms (`drop=0`, 100% AI)** | 대부분의 기기 기본 권장 (1080p 선명도 유지 + 무드롭) |
| **360p (균형)** | `576 × 320` | 33 ~ 36ms (간헐적 소폭 드롭 가능) | 최상위 플래그십에서 미세 모션 정밀도 우선 시 |

- **고주사율 팁:** 120Hz 이상 디스플레이에서는 목표 프레임을 **`120fps`**(24fps의 정확히 5배수)로 설정하면 60fps보다 24fps 페이싱이 균일해 미세 끊김이 가장 적습니다.
- **자동 안전장치:** AI 추론이 평균 `50ms`를 초과하며 드롭이 4초 이상 지속되면 자동으로 AI 보간을 끄고 기본 Vulkan/GLES 보간으로 전환합니다.

---

## 로컬 번역 권장 사양

로컬 AI 번역은 64비트(`arm64-v8a`) 기기에서 동작합니다. 속도는 AP(가속 장치)가, 고를 수 있는 모델은 램 용량이 정합니다.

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

`.litertlm` 모델은 `llama.cpp` 대신 Google의 LiteRT-LM으로 실행됩니다(고른 모델의 파일 형식으로 엔진이 결정됩니다). 같은 Gemma 4를 더 작게 담아 메모리를 덜 씁니다.

| 모델 | 크기 | 가속 |
|---|---|---|
| Gemma 4 E4B (LiteRT-LM) | 3.7GB | GPU → CPU |
| Gemma 4 E2B (LiteRT-LM) | 2.6GB | GPU → CPU |
| Gemma 4 E2B NPU (LiteRT-LM) | 2.6GB | Snapdragon NPU 전용 (처음 한 번 기기에서 컴파일) |

- LiteRT-LM의 Snapdragon NPU는 **설정 > 자막 자동 번역 > 로컬 AI 실행 환경**에서 **Snapdragon NPU 런타임**(Qualcomm QNN, 약 82MB)을 받아야 쓸 수 있습니다.
- Exynos NPU는 LiteRT의 Samsung 디스패치 라이브러리가 앱에 들어 있을 때만 쓸 수 있습니다(현재 빌드에는 없음).
- `모델 파일 추가 (GGUF · LiteRT-LM)`로 기기에 있는 `.litertlm` 파일도 추가할 수 있습니다.

---

## 기술 스택

| 영역 | 구성 요소 |
|---|---|
| **Android (Kotlin)** | WebView UI 호스트, 네이티브 브리지, Media3 ExoPlayer 1.11.1 · 네이티브 플레이어 컨트롤러, MediaCodec 음성 처리 · Silero VAD, Android Keystore 키 보호, Local AI / Whisper JNI 서비스, Google Cast SDK |
| **Backend (Rust)** | 로컬 HTTP/IPC 서버, 스트림·ECH 프록시(`rustls`), Cast LAN 게이트웨이, 사이트 스크래퍼, 다운로드 매니저, 자막 검색/변환/싱크, 번역 파이프라인, API 키 AES-256-GCM 암호화 |
| **Native (C++ / CMake)** | 네이티브 영상 렌더러(EGL/GLES 3.2 · 비동기 Vulkan Compute · `ncnn` Vulkan RIFE 4.6 UHD · Qualcomm SGSR 1 · 워터마크/자막 클린업 셰이더), `llama.cpp` JNI(OpenCL · Vulkan), `whisper.cpp` JNI(음성 인식 · Silero VAD), OpenCL 프록시 |
| **Frontend** | HTML / CSS / JavaScript (`hls.js`, `JASSUB`, `Anime4K`, 네이티브 플레이어 어댑터) |

---

## 빌드 방법

새 PC에서 처음 설정하는 방법, 고정된 툴체인 버전, 자주 나는 빌드 문제는 [docs/DEV_ENVIRONMENT.md](docs/DEV_ENVIRONMENT.md)에 정리돼 있습니다.

### 요구 사항
- **JDK 17 이상** (`JAVA_HOME`), **Gradle 9.6** · **AGP 9.5** · **Kotlin 2.4**
- **Android SDK** (`compileSdk 36`, `targetSdk 35`, `minSdk 26`) · **NDK 27 (`27.2.12479018`)** · **CMake 3.22.1** (`ANDROID_HOME`, `ANDROID_NDK_HOME`)
- **Rust** (`aarch64-linux-android` 타깃, `arm64-v8a` 단일 ABI 빌드) 및 **`cargo-ndk`**

### 테스트
```bash
cd rust && cargo test --lib                               # Rust 단위 테스트
./.cache/gradle-9.6.0/bin/gradle :app:testDebugUnitTest   # Kotlin JVM 테스트
```

### Debug APK 빌드
```bash
./.cache/gradle-9.6.0/bin/gradle assembleDebug --no-daemon
# Rust 변경 없이 Android/C++/JS만 빠르게 빌드할 때:
./.cache/gradle-9.6.0/bin/gradle assembleDebug -x buildRust --no-daemon
```

### Release APK 빌드 (Windows, R8 적용)
JDK·Gradle 경로와 앱 버전을 자동 감지해 `LilacAnime-v<버전>.apk`를 생성합니다.
```bat
build-apk.bat
```

---

## 출처 및 라이선스

- 원 제작자 프로젝트:
  - [dream150/LilacAnime](https://github.com/dream150/LilacAnime)
  - [whispelyn-byte/LilacAnime-desktop](https://github.com/whispelyn-byte/LilacAnime-desktop)
- 온디바이스 AI 프레임 보간 모델 및 런타임:
  - [Tencent/ncnn](https://github.com/Tencent/ncnn) (BSD-3-Clause)
  - [nihui/rife-ncnn-vulkan](https://github.com/nihui/rife-ncnn-vulkan) (`rife-v4.6`, MIT)
  - Qualcomm Snapdragon Game Super Resolution 1 (BSD-3-Clause)
- 음성 구간 감지 모델:
  - [snakers4/silero-vad](https://github.com/snakers4/silero-vad) (v5, MIT) · [ggml-org/whisper.cpp](https://github.com/ggml-org/whisper.cpp) (MIT)
