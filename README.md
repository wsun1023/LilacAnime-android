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
  - 온디바이스 로컬 AI 번역(`llama.cpp`, Snapdragon Hexagon NPU · Adreno OpenCL · Vulkan GPU(Exynos 등) · ARM64 CPU), Gemma 4 E4B 전용 프롬프트
  - 온디바이스 Whisper AI 일본어 음성 인식 자막 생성(`whisper.cpp`)
- **기기 동기화 및 인앱 업데이트**
  - 시청 기록 · 내 목록 기기 간 동기화 및 GitHub 릴리스 기반 APK 업데이트
- **보안 및 안정성**
  - 로컬 서버(`127.0.0.1`) · `/__flix` 프록시 토큰 인증, Cross-Site 요청 차단, CORS `*` 제거
  - 스트림 프록시의 루프백·사설 대역 접근(SSRF) 차단, 로컬 파일 경로 제한, ECH 프록시 호스트 화이트리스트
  - 숨김 WebView eval 채널 랜덤 호출 ID · 프레임 출처 검증 · 파일 접근 비활성화
  - Rust `parking_lot::Mutex` 및 IPC/JNI `catch_unwind` 패닉 격리, Release 빌드 R8 코드/리소스 축소 적용

## 기술 스택

- **Android (Kotlin):** WebView UI 호스트, 네이티브 브리지, MediaCodec 음성 처리, Local AI / Whisper JNI 서비스, Google Cast SDK
- **Backend (Rust):** 로컬 HTTP/IPC 서버, 스트림·ECH 프록시, Cast LAN 게이트웨이, 사이트 스크래퍼, 다운로드 매니저, 자막 검색/변환/싱크, 번역 파이프라인
- **Native (C++ / CMake):** `llama.cpp` JNI(OpenCL · Vulkan), `whisper.cpp` JNI, OpenCL 프록시
- **Frontend:** HTML / CSS / JavaScript (`hls.js`, `JASSUB`, `Anime4K`)

## 빌드 방법

### 요구 사항
- JDK 17 (`JAVA_HOME`)
- Android SDK / NDK 27 · CMake (`ANDROID_HOME`, `ANDROID_NDK_HOME`)
- Rust (`aarch64-linux-android` 타깃, `arm64-v8a` 단일 ABI 빌드) 및 `cargo-ndk`

### 테스트
```bash
cd rust && cargo test --lib                               # Rust 단위 테스트
./.cache/gradle-8.11.1/bin/gradle :app:testDebugUnitTest  # Kotlin JVM 테스트
```

### Debug APK 빌드
```bash
./.cache/gradle-8.11.1/bin/gradle assembleDebug --no-daemon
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
