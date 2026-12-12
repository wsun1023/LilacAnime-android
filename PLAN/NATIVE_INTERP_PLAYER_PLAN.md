# Android 네이티브 고성능 프레임 보간 플레이어(C안 토글) 계획서

> **상태**: Phase 0~4 + Phase 6(네이티브 워터마크·박힌 자막 지우기 + 비동기 Vulkan Compute ME + NCNN Vulkan AI 보간 RIFE 4.6 UHD 1080p 직접 워핑 + 안티-링잉 Catmull-Rom + 컷 전환 스냅 + 저사양 자동 안전장치) 구현 및 실기기 검증 완료 (2026-12-12)  
> **선행 작업**: 1단계 WebGL2 셰이더·파이프라인 최적화 + 정지 블록 조기 탈출 + 12fps 중복 프레임 감지([`android-snapdragon-video.js`](../app/src/main/assets/nodejs-project/android-snapdragon-video.js)) 완료.  
> **빌드 환경**: [`docs/DEV_ENVIRONMENT.md`](../docs/DEV_ENVIRONMENT.md) 참고 (`compileSdk 36`, `minSdk 26`, `targetSdk 35`, `arm64-v8a`, NDK `27.2.12479018`).

---

## 1. 목표 및 도입 배경

1단계 WebGL2 최적화로 셰이더 연산량은 크게 줄였으나, **WebView `<video>` + WebGL2** 구조 자체의 근본적 한계가 남아 있습니다.

- **비디오 프레임 복사 + 이중 합성**: `MediaCodec → Chromium Surface → WebGL2 texImage2D 복사 → ANGLE → WebView 캔버스 합성 → SurfaceFlinger` 경로를 매 프레임 거쳐 메모리 대역폭·발열이 큼.
- **JS 메인 스레드 지터**: `requestAnimationFrame`·`requestVideoFrameCallback`이 자막·UI·GC와 같은 스레드를 공유해 90/120fps 페이싱과 PTS 정확도에 한계.
- **Compute Shader 부재**: WebGL2 프래그먼트 셰이더에는 워크그룹 `shared` 메모리가 없어 블록 매칭 시 인접 블록 간 루마 읽기를 공유할 수 없음.

이를 해결하기 위해 **ON/OFF 토글 기반의 네이티브 플레이어 경로(C안)**를 추가합니다.

- **토글 OFF (기본값)**: 기존 WebView `<video>` 경로를 100% 그대로 유지 (워터마크·박힌 자막 지우기, Anime4K, PiP 등 기존 기능 회귀 리스크 0).
- **토글 ON (네이티브 보간 모드)**: **AndroidX Media3(ExoPlayer) + `SurfaceTexture(GL_TEXTURE_EXTERNAL_OES)` 제로카피 + 네이티브 OpenGL ES 3.2 (Compute Shader) + `Choreographer` VSync 전용 렌더 스레드**로 60/90/120fps 프레임 보간 및 SGSR 업스케일을 수행하고, 기존 WebView UI(컨트롤·자막·제스처·설정)만 투명 오버레이로 재사용합니다.
- **칩셋 범위 확대**: WebGL2 경로는 Snapdragon(Adreno) 전용이었으나, 네이티브 GLES 3.2 경로는 Adreno·Mali(Dimensity)·Xclipse(Exynos) 전반에서 동작하며 기기 성능에 따라 60/90/120fps를 선택할 수 있습니다.

---

## 2. 현재 상태 (출발점)

| 층 | 파일 | 현재 구조 |
|---|---|---|
| 빌드 / NDK | `app/build.gradle.kts`, `app/src/main/cpp/CMakeLists.txt` | `minSdk 26`, `compileSdk 36`, `arm64-v8a`, C++17 (`c++_shared`), CMake 3.22.1 이미 구성됨. `androidx.webkit:webkit:1.12.1` 포함. Media3(ExoPlayer) 미포함 |
| 액티비티 / 뷰 | `MainActivity.kt` | `rootLayout(FrameLayout)` 안에 `hiddenContainer` → `mainWebView` → `splashView` 순으로 적층. Edge-to-edge 인셋(`isPlayerFullscreen`), `applyTheme`, `applyKeepScreenOn`, `shouldInterceptRequest` 프록시 구현됨 |
| 브리지 / IPC | `NativeBridgeServer.kt`, `preload-android.js` | 로컬 HTTP 브리지(`127.0.0.1` + `LocalAuth.token`)와 SSE(`/__lilac_events`) 사용. 저지연 프레임 동기화용 `WebMessageListener`는 아직 미사용 |
| 웹 플레이어 | `src/app.js`, `src/player.js` | `play(src, name, context)`([`app.js:615`](../app/src/main/assets/nodejs-project/src/app.js#L615))에서 `hls.js` 또는 `<video>.src`로 재생. 시크·배속·볼륨·화질·이어보기·OP/ED 스킵·제스처 연동 |
| 자막 / 후처리 | `src/ass-renderer.js`, `src/video-cleanup.js`, `android-snapdragon-video.js` | ASS는 `JASSUB`(`manualRender` 보유), VTT는 `<track>`, 후처리는 WebGL2 캔버스(`LilacAnime4K`, `LilacCleanup`) |

---

## 3. 핵심 아키텍처 설계

### 3-1. 하이브리드 뷰 계층 (네이티브 `SurfaceView` + 투명 WebView 오버레이)

UI(컨트롤, 시크바, 에피소드 패널, 설정 시트, 자막)를 새로 만들지 않고 기존 WebView를 그대로 재사용합니다.

```mermaid
flowchart TB
    subgraph Root["MainActivity rootLayout (FrameLayout)"]
        direction TB
        L1["1. hiddenContainer (alpha=0.01)"]
        L2["2. NativePlayerSurfaceView (SurfaceView · GONE 기본 / ON+재생 시 VISIBLE)"]
        L3["3. mainWebView (재생 중 투명 배경 + video 숨김 · UI/제스처/자막 오버레이)"]
        L4["4. splashView"]
    end

    JS["WebView JS (android-native-player.js)"] <-->|"WebMessageListener (127.0.0.1 origin 제한)"| KT["NativePlayerController (Kotlin)"]
    KT -->|"URL + 쿠키/헤더"| EXO["Media3 ExoPlayer (HW MediaCodec)"]
    EXO -->|"Zero-copy SurfaceTexture (OES)"| GL["Native GLES 3.2 Renderer (C++ NDK · 전용 GL 스레드)"]
    CH["Choreographer VSync (60/90/120Hz)"] --> GL
    GL -->|"EGL_ANDROID_presentation_time"| L2
```

- **배경 투명화 규칙**:
  - 네이티브 재생 진입 시: `nativeSurfaceView.visibility = View.VISIBLE`, `mainWebView.setBackgroundColor(Color.TRANSPARENT)`, `rootLayout.setBackgroundColor(Color.BLACK)`, WebView에 `body.native-player-active` 클래스 부여(`#playerView`, `#immersivePlayer`, `#videoStage` 배경 투명화 및 `#video` 숨김).
  - 플레이어 종료·토글 OFF·오류 폴백 시: `nativeSurfaceView.visibility = View.GONE`, `mainWebView.setBackgroundColor(themeBackground)` 즉시 복원.
- **Z-order 주의**: `SurfaceView`는 기본 `setZOrderMediaOverlay(false)`로 `mainWebView` 뒤에 위치하므로, `mainWebView`의 투명 픽셀을 통해 하드웨어 컴포지터(SurfaceFlinger)가 제로카피 합성합니다(TextureView 대비 추가 복사 1회 절약).

---

### 3-2. 네이티브 GLES 3.2 렌더링 & 프레임 보간 파이프라인 (`liblilacglplayer.so`)

렌더 루프는 GC 멈춤 없는 60~120fps 페이싱과 향후 Vulkan/AI(LiteRT·QNN) 확장을 위해 **C++17 NDK 라이브러리(`app/src/main/cpp/player/`)**로 구현하고 `CMakeLists.txt`에 `lilacglplayer` 공유 라이브러리로 추가합니다(`EGL`, `GLESv3`, `android`, `log` 링크).

#### 스레드 모델
- **Main(UI) 스레드**: `ExoPlayer` 제어, `SurfaceHolder.Callback`, `WebMessageListener` 수신/송신.
- **GL Render 스레드 (`HandlerThread` + `ALooper` / `Choreographer`)**: EGL 컨텍스트 생성·유지, `SurfaceTexture.updateTexImage()`, GLES 3.2 모션 추정·보간·GSR 드로우, `eglSwapBuffers`.

#### 프레임 파이프라인 (1080p 기준)

```mermaid
flowchart LR
    OES["SurfaceTexture (GL_TEXTURE_EXTERNAL_OES)"] --> P0["Pass 0: OES→RGBA8(링버퍼) + 1/2 Luma(R8) MRT"]
    P0 --> P1["Pass 1: Luma 피라미드 (1/4, 1/16 R8 · Compute)"]
    P1 --> P2["Pass 2: 중복 프레임 감지 (Compute 리덕션 + 비동기 PBO)"]
    P1 --> P3["Pass 3: Coarse(1/16) → Fine(1/4) → Median(3×3) → Refine(1/2) (Compute + Shared Mem)"]
    P3 -->|"24fps 새 키프레임 시"| FLD["Motion Field Ring (RGBA16F)"]
    P0 -->|"older / prev / curr"| INTERP["Pass 4: 보간 + 선택적 SGSR (60/90/120fps VSync)"]
    FLD --> INTERP
```

1. **Pass 0 — 제로카피 입력 + 동시 1/2 Luma 생성 (MRT)**
   - `GL_TEXTURE_EXTERNAL_OES`를 직접 샘플링(`uStMatrix` 적용)해 링 버퍼(`older`, `prev`, `curr` — `RGBA8`)에 기록하면서, 동일 프래그먼트 패스의 2번째 컬러 어태치먼트(또는 직후 Compute)로 `1/2 Luma(R8)`를 생성합니다.
   - WebGL2의 `texImage2D` 드라이버 복사 + 별도 `DOWN2` 패스를 1패스로 축소합니다.
2. **Pass 1~2 — Luma 피라미드 & 비동기 중복 프레임 감지 (12fps/8fps 애니 대응)**
   - 1단계에서 검증한 `DIFF_REDUCE`(타일 평균 + 타일 최대 diff로 입모양/눈깜빡임 보존)를 **Compute Shader 워크그룹 리덕션**으로 계산해 `1×1` SSBO/버퍼(또는 `4×4` 텍스처)에 기록합니다.
   - `glReadPixels` 동기 블로킹 대신 **더블 버퍼 PBO(`GL_PIXEL_PACK_BUFFER`)** 또는 **GPU-side 조건 플래그**를 사용해 CPU-GPU 스톨을 완전히 제거합니다.
3. **Pass 3 — 모션 추정 (GLES 3.2 Compute Shader + `shared` 메모리)**
   - 1단계 `android-snapdragon-video.js`의 검증된 알고리즘(정지 블록 조기 탈출, 8-tap 체커보드, 4방향 교차 탐색 + 등각선 서브픽셀 피팅, 3×3 메디안)을 **Compute Shader(`#version 310 es` / `320 es`)**로 이식합니다.
   - `SEARCH_FINE` / `SEARCH_REFINE`에서 `8×8` 워크그룹이 인접 영역의 `currL`/`prevL` 타일을 온칩 `shared` 메모리에 1회 로드 후 공유해 글로벌 텍스처 대역폭을 추가 절감합니다.
   - **GLSL ES 3.2 미지원/Compute 오류 폴백**: 기기 드라이버에서 Compute 컴파일 실패 시 동일 알고리즘의 GLES 3.0 프래그먼트 셰이더로 자동 폴백합니다.
4. **Pass 4 — `Choreographer` VSync 보간 + SGSR 업스케일 (60/90/120fps)**
   - **정확한 위상(`t`) 계산**: `SurfaceTexture.getTimestamp()`(디코더 PTS 나노초)와 `ExoPlayer` 미디어 클럭·배속(`playbackSpeed`)을 `Choreographer`의 `frameTimeNanos`에 맞춰 보간 위상 `t ∈ [0, 1]`을 계산합니다.
   - **프레임 페이싱**: `eglPresentationTimeANDROID`에 목표 VSync 시각을 전달해 60/90/120Hz 화면에서 드랍·저더를 최소화합니다.
   - **정지/균일 모션 2탭 패스트패스 + 모션 경계 4후보 워핑**(1단계 검증 식 그대로 유지) + 선택적 SGSR 1 업스케일(보간+업스케일 동시 ON 시 출력 해상도를 화면 실제 크기 또는 최대 1440p로 캡).
   - **디스플레이 주사율 연동**: 목표 FPS(60/90/120)에 맞춰 `Surface.setFrameRate()`(Android 11+, API 30+)를 호출해 LTPO/가변 주사율 기기에서 불필요한 120Hz 고정을 방지합니다.

---

### 3-3. ExoPlayer(Media3) 스트림·프록시·오류 복구 연동

#### Gradle 의존성 (`app/build.gradle.kts`)
- `androidx.media3:media3-exoplayer` (1.5.x 또는 AGP/compileSdk 36 호환 최신 안정판)
- `androidx.media3:media3-exoplayer-hls`
- `androidx.media3:media3-datasource`

#### 스트림 소스 및 인증/프록시 처리
현재 앱의 영상 URL 유형은 4가지입니다.
1. **로컬 Rust 프록시 HLS / MP4 (`http://127.0.0.1:<port>/__flix/...`, `/__proxy/...`, `/__download/...`)**:
   - `DefaultHttpDataSource.Factory`에 `CookieManager.getInstance().getCookie("http://127.0.0.1:$port")` (`LocalAuth.COOKIE`)를 자동 주입.
2. **로컬 파일 (`file://` 또는 `content://`)**:
   - `DefaultDataSource.Factory`가 기본 처리.
3. **외부 직접 URL 중 `shouldInterceptRequest` 대상 도메인 (`ohli24.com`, `linkani.tv`, `reanime.cz`)**:
   - 커스텀 `DataSource` 또는 기존 `NativeBridgeServer.fetchForWebView` / Rust 프록시 URL 변환으로 동일 Referer·쿠키 유지.
4. **일반 외부 HLS/MP4 URL**:
   - `DefaultHttpDataSource` + 필요 시 `context.headers` (`Referer`, `User-Agent`) 전달.

#### 버퍼링·화질·복구 정책 (기존 `hls.js` 패리티)
- `DefaultLoadControl`: 전방 버퍼 최대 60초, 후방 버퍼 10초(기존 [`app.js:625-628`](../app/src/main/assets/nodejs-project/src/app.js#L625-L628)와 동일).
- **화질 목록/전환**: `onTracksChanged`에서 비디오 트랙의 `(height, bitrate, id)` 목록을 JS로 전달, 사용자가 화질을 고르면 `TrackSelectionParameters.Builder().setOverrideForType(...)`로 전환.
- **오류 복구 및 자동 폴백**:
  - 네트워크 일시 오류 최대 3회 재시도(429 FlixCloud 차단 시 재시도 중단 및 동일 안내 메시지 표시).
  - 코덱/디코더/GLES 초기화 실패 또는 치명적 재생 오류 발생 시 **즉시 WebView `<video>` 모드로 자동 폴백**하고 사용자에게 알림.

---

### 3-4. JS ↔ Kotlin 저지연 통신 프로토콜 (`WebMessageListener`)

`NativeBridgeServer`(HTTP)를 거치면 매 `timeupdate`마다 소켓 왕복 비용이 발생하므로, 이미 의존성에 있는 `androidx.webkit:webkit:1.12.1`의 **`WebViewCompat.addWebMessageListener`**를 사용합니다.

- **보안 경계**: `allowedOriginRules = setOf("http://127.0.0.1:$appPort")`로 제한(외부 페이지 접근 원천 차단).
- **JS 노출 객체**: `window.__lilacNativePlayer` (페이지 초기화 시 `postMessage`로 채널 핸드셰이크 후 `JavaScriptReplyProxy`를 Kotlin이 보관해 즉시 push).

| 방향 | 타입 (`type`) | 페이로드 / 역할 |
|---|---|---|
| JS → Kotlin | `probe` | 지원 여부, GLES 버전, Compute 지원 여부, 화면 최대 주사율 조회 |
| JS → Kotlin | `load` | `{ url, isHls, headers, startSec, rate, volume, muted, qualityHeight, aspect, options }` |
| JS → Kotlin | `play` / `pause` / `stop` | 재생 상태 제어 (`stop` 시 Surface 숨김 + WebView 배경 복원) |
| JS → Kotlin | `seek` | `{ sec }` |
| JS → Kotlin | `rate` / `volume` / `quality` | 배속, 볼륨/음소거, HLS 화질 선택 |
| JS → Kotlin | `layout` | `{ aspect, left, top, width, height }` (CSS px × DPR → `SurfaceView` 레이아웃) |
| JS → Kotlin | `options` | `{ interp, maxFps, dedup, upscale }` (재생 중 실시간 반영) |
| JS → Kotlin | `screenshot` | 현재 출력 프레임을 비동기 `glReadPixels` → PNG 저장 또는 data URL 반환 |
| Kotlin → JS | `ready` | `{ duration, videoWidth, videoHeight, levels: [{ index, height, bitrate }] }` |
| Kotlin → JS | `time` | `{ currentTime, bufferedEnd, playing, rate }` (재생 중 ~20Hz push, 시크 직후 즉시 push) |
| Kotlin → JS | `state` | `{ status: 'buffering' \| 'ready' \| 'ended' \| 'idle' }` |
| Kotlin → JS | `stats` | `{ videoFps, renderFps, gpuMs, dedupPct, backend: 'gles32-compute' \| 'gles30' }` (1초 주기) |
| Kotlin → JS | `error` | `{ code, message, fallback: true \| false }` |

---

### 3-5. 프론트엔드 연동 (`android-native-player.js`) & 자막 동기화

`app.js` / `player.js`의 수정 범위를 최소화하기 위해 **별도 모듈 `android-native-player.js`**를 추가합니다.

1. **재생 분기 진입점 ([`app.js:615`](../app/src/main/assets/nodejs-project/src/app.js#L615) `play()`)**:
   - `window.LilacNativePlayer?.shouldUse(src, context)`가 `true`이면 `hlsPlayer`/`video.src` 대신 `LilacNativePlayer.load(src, context)` 호출.
   - `player.js`의 재생/일시정지, 시크, 10초 이동, 배속, 볼륨, 화질, 화면비율, OP/ED 스킵, 이어보기(`state.history`)가 네이티브 활성 시 어댑터를 통해 동일하게 동작하도록 얇은 추상화 함수(`playerMedia()` 또는 훅) 연결.
2. **자막 동기화**:
   - **ASS 자막 (`ass-renderer.js`)**: `JASSUB`는 `<video>` 콜백 외에도 `manualRender({ mediaTime, width, height, expectedDisplayTime })`([`ass-renderer.js:131`](../app/src/main/assets/nodejs-project/src/ass-renderer.js#L131))를 이미 사용 중입니다. 네이티브 모드에서는 `time` 이벤트(20Hz) + `requestAnimationFrame` 로컬 보간 클럭으로 `manualRender`를 구동해 WebView 투명 레이어 위에 ASS 자막을 그대로 렌더링합니다.
   - **VTT/SRT/SMI 자막**: 기존 `<track>` 큐를 파싱한 경량 DOM 오버레이(동일 자막 크기·폰트·위치 CSS 적용)로 표시해 `<video>`가 숨겨져 있어도 자막이 정상 출력되도록 합니다.
3. **충돌 기능 자동 처리 (MVP 안전 규칙)**:
   - 워터마크/박힌 자막 지우기(`LilacCleanup.active()`)가 켜져 있거나 PiP 진입 시: **자동으로 WebView `<video>` 경로를 사용**하거나 사용자에게 안내(향후 Phase 6에서 네이티브 셰이더 이식).
   - 크롬캐스트(`castFollowing()`) 전환 시: 네이티브 플레이어를 정지(`stop`)하고 기존 Cast 흐름 그대로 인계.

---

## 4. UI 및 설정 설계

- **`설정 > 재생`** (`index.html` / `android-native-player.js` 동적 삽입):
  - 스위치: **`네이티브 프레임 보간 플레이어 (실험적)`** (`localStorage['playerNativeInterp']`, 기본 `false`).
  - 보조 설명: *"ExoPlayer와 네이티브 OpenGL ES 3.2(Compute Shader)로 영상을 직접 디코딩·보간합니다. WebView 모드보다 발열이 적고 90/120fps를 지원합니다. 워터마크·박힌 자막 지우기, Anime4K, PiP는 꺼짐(기본) 모드에서 동작합니다."*
- **플레이어 설정 시트 (토글 ON 시)**:
  - 기존 `Snapdragon GSR` / `Anime4K` 섹션 대신 **`네이티브 고성능 보간`** 섹션 표시:
    - **목표 프레임**: `원본` / `60fps` / `90fps` / `120fps` (기기 최대 주사율 초과 버튼 숨김)
    - **애니 12fps 중복 프레임 보간**: 스위치 (기본 ON)
    - **업스케일**: `끄기` / `GSR 업스케일` / `GSR · 더 선명하게`
    - **실시간 상태 줄**: 예) `ExoPlayer · GLES 3.2 Compute · 1080p → 120fps · GPU 2.4ms`
    - 문제 발생 시 1탭 복귀 버튼: **`기본 플레이어로 전환`**

---

## 5. 단계별 구현 계획

### Phase 0: 의존성 & 스캐폴딩
- `app/build.gradle.kts`: Media3(`exoplayer`, `exoplayer-hls`, `datasource`) 의존성 추가, `proguard-rules.pro`에 Media3 / JNI keep 규칙 추가.
- `app/src/main/cpp/CMakeLists.txt`: `lilacglplayer` 타겟 생성(`egl_renderer.cpp`, `gles_shaders.cpp`, `jni_bridge.cpp`).
- `MainActivity.kt`: `WebViewCompat.addWebMessageListener` 연결 및 `probe` 왕복 테스트.
- **완료 기준**: Debug/Release APK 정상 빌드, JS에서 `probe` 호출 시 기기 GLES 버전·최대 주사율 JSON 수신.

### Phase 1: 하이브리드 기본 재생 (보간 없는 제로카피 패스스루 MVP)
- `NativePlayerController.kt` + `NativePlayerSurfaceView`: ExoPlayer 초기화, `SurfaceTexture` → GLES OES 단순 패스스루 출력.
- `MainActivity.kt`: `SurfaceView` 적층, `mainWebView` 투명 배경 전환/복원, `onPause`/`onResume`/`onDestroy` 및 화면 회전·전체화면·인셋 대응.
- `android-native-player.js` + `app.js`/`player.js` 최소 훅: HLS/MP4/로컬 파일 재생, 일시정지, 시크, 배속, 볼륨, HLS 화질 선택, 화면 비율, 오류 시 자동 WebView 폴백.
- **완료 기준**: 토글 ON으로 1080p HLS(FlixCloud·Re:Anime·Miruro) 및 로컬 파일 재생·시크·회전·뒤로가기가 깜박임/누수 없이 동작.

### Phase 2: 네이티브 GLES 3.2 보간 & SGSR 이식
- C++ 렌더러에 링 버퍼(`older/prev/curr`), `1/2·1/4·1/16` Luma 피라미드, 모션 추정(`COARSE/FINE/MEDIAN/REFINE`), `INTERP`, `GSR` 셰이더 이식.
- `Choreographer` VSync 루프 + `SurfaceTexture.getTimestamp()` PTS 기반 위상 계산 구현.
- **완료 기준**: 토글 ON에서 24fps 애니가 60fps로 보간 출력되며, WebGL2 버전과 동등 이상의 화질과 더 낮은 프레임타임 확인.

### Phase 3: Compute Shader 최적화 + 비동기 12fps Dedup + 90/120fps 페이싱
- `COARSE/FINE/MEDIAN/REFINE/DIFF_REDUCE`를 **GLES 3.2 Compute Shader + `shared` 메모리**로 전환(미지원 기기는 Phase 2 프래그먼트 경로 자동 유지).
- 더블 버퍼 PBO 기반 무스톨 중복 프레임 감지(12fps/8fps 키프레임 보간) 적용.
- `eglPresentationTimeANDROID` + `Surface.setFrameRate()` 연동으로 90/120Hz 기기 페이싱 안정화.
- **완료 기준**: 1080p 24fps→60fps / 120fps에서 `gpuMs`가 프레임 예산(16.6ms / 8.3ms) 이내로 안정 유지.

### Phase 4: 자막 동기화 & 플레이어 기능 패리티
- VTT/SRT/SMI 오버레이 렌더러 연동 + ASS(`ass-renderer.js` JASSUB `manualRender`) 네이티브 클럭 동기화(오프셋·크기·폰트 반영).
- 이어보기 진행률 저장, OP/ED 자동 스킵, 터치 제스처(밝기/볼륨/더블탭 시크), 스크린샷(`glReadPixels` → 기존 `saveScreenshot`), 워터마크 활성화/Cast 전환 시 자동 WebView 전환 처리.
- **완료 기준**: 자막 싱크 오차 ±30ms 이내, 연속 에피소드 자동 재생 및 백그라운드 복귀 정상.

### Phase 5: 실기기 검증 & 튜닝
- **성능 측정(WebGL2 vs 네이티브)**: 1080p 24fps→60fps 및 120fps에서 평균/P99 프레임타임, GPU 사용률, 15분 연속 재생 후 배터리 온도·쓰로틀링 비교.
- **호환성 테스트**: Snapdragon(Adreno), Exynos(Xclipse), Dimensity(Mali), Android 10~15, 접이식/회전/노치 화면, 10bit HEVC / HLS 변칙 세그먼트.
- **안정성 테스트**: 10회 이상 빠른 에피소드 전환·시크 연타·앱 전환 후 EGL/Surface/ExoPlayer 메모리 누수 없음 확인.

### Phase 6: 후속 확장 (MVP 완료 후 선택)
- **Vulkan Compute 백엔드**: 비동기 컴퓨트 큐로 모션 추정과 보간 완전 병렬화.
- **워터마크·박힌 자막 지우기 네이티브 셰이더 이식**: Pass 0 직후에 `video-cleanup.js` 셰이더를 네이티브로 실행해 보간과 동시 사용 가능.
- **온디바이스 AI 보간 (RIFE/IFRNet 경량 모델)**: 이미 앱에 포함된 `LiteRT` + `Qualcomm QNN / MediaTek / Tensor NPU` 런타임을 활용해 540p/720p AI 추론 + GSR 업스케일 옵션 추가.

---

## 6. 주요 리스크 및 대응 방안

| 리스크 | 영향 | 대응 방안 |
|---|---|---|
| **WebView 투명 오버레이 깜박임 / 잔상** | 재생 진입·회전 시 검은 깜박임 또는 이전 페이지 잔상 | `SurfaceView` 첫 프레임 렌더링 완료(`onFirstFrameRendered`) 이벤트 수신 후 WebView 배경 투명화, 종료 시 반대로 불투명 복원 후 `SurfaceView` 숨김 |
| **기기별 OES / Compute Shader 드라이버 버그** | 특정 GPU(구형 Mali/Exynos 등)에서 녹색 화면·크래시 | 셰이더 컴파일/링크 검증 + GL 에러 카운터 감시 → Compute 실패 시 GLES 3.0 프래그먼트 폴백, 치명적 오류 시 즉시 WebView `<video>` 폴백 및 해당 기기 세션 비활성화 |
| **FlixCloud 비정상 HLS 세그먼트(키프레임 누락)** | 시크/이어보기 후 멈춤 | ExoPlayer `HlsMediaSource.Factory().setAllowChunklessPreparation(true)` + `onPlayerError`에서 구간 스킵/재시도 복구 로직 구현, 3회 실패 시 WebView(`hls.js`) 폴백 |
| **ASS 자막 싱크 밀림** | 빠른 대사·화면 내 식자(sign)가 영상보다 늦게 뜸 | 20Hz `time` 이벤트 + `performance.now()` 기반 선형 보간 클럭으로 `JASSUB.manualRender` 구동, 시크/배속 변경 시 즉시 리싱크 |
| **APK 용량 증가** | Media3 AAR + C++ `.so` 추가 | `arm64-v8a` 단일 ABI 유지 + R8(`isMinifyEnabled = true`) 적용으로 증가폭 약 1.5~2.5 MB 수준으로 제한 |
| **오디오-비디오 싱크 어긋남 (보간 지연)** | 보간 파이프라인의 1~2프레임(42~83ms) 지연으로 입모양 미세 어긋남 | 1프레임 지연(~42ms)은 체감 임계치 이내이나, 12fps dedup(최대 2프레임) 시 ExoPlayer `AudioSink` 또는 커스텀 오디오 오프셋/지연 보정 검토 |

---

## 7. 예상 추가·수정 파일 목록

### 신규 파일
- `app/src/main/java/com/lilac/anime/android/player/NativePlayerController.kt` — ExoPlayer 생명주기, DataSource/쿠키/화질, `WebMessageListener` 핸들러
- `app/src/main/java/com/lilac/anime/android/player/NativePlayerView.kt` — `SurfaceView` + 화면비율/레이아웃/주사율(`setFrameRate`) 관리
- `app/src/main/java/com/lilac/anime/android/player/NativeGlBridge.kt` — JNI 바인딩(`liblilacglplayer.so`)
- `app/src/main/cpp/player/egl_renderer.cpp` — EGL 컨텍스트, `Choreographer` VSync 루프, `eglPresentationTimeANDROID`
- `app/src/main/cpp/player/gles_pipeline.cpp` — OES 입력, 링 버퍼, Luma 피라미드, Compute/Fragment 모션 추정·보간·GSR, 비동기 PBO dedup
- `app/src/main/cpp/player/gles_shaders.h` — GLES 3.2 Compute & GLES 3.0 Fragment 셰이더 소스
- `app/src/main/cpp/player/jni_bridge.cpp` — Kotlin ↔ C++ JNI 진입점
- `app/src/main/assets/nodejs-project/android-native-player.js` — 설정 토글 UI, `WebMessage` 클라이언트, VTT/ASS 자막 동기화, 자동 폴백 어댑터

### 수정 파일 (최소 변경)
- `app/build.gradle.kts` — Media3 의존성 추가
- `app/proguard-rules.pro` — Media3 / `NativeGlBridge` keep 규칙
- `app/src/main/cpp/CMakeLists.txt` — `lilacglplayer` 타겟 추가
- `app/src/main/java/com/lilac/anime/android/MainActivity.kt` — `NativePlayerView` 적층, `WebMessageListener` 등록, 투명 배경/수명주기 연결
- `app/src/main/assets/nodejs-project/src/app.js` — `play()` 진입점 및 종료 분기 훅
- `app/src/main/assets/nodejs-project/src/player.js` — 재생 제어·시크·배속·화질·비율 어댑터 위임
- `app/src/main/assets/nodejs-project/src/index.html`, `src/player-android.css` — `android-native-player.js` 로드 및 `body.native-player-active` 투명 배경 스타일
