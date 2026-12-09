# Android 로컬 AI — LiteRT-LM 엔진 추가 계획서

> **진행 현황 (2026-12-09)**: 0~4단계 구현 완료, 5단계 실기기 확인은 사용자가 진행, 6단계(MediaTek·Tensor NPU) 코드 구현 완료(해당 기기 미검증). 계획과 달라진 점과 지금 상태는 [10. 구현 현황](#10-구현-현황-2026-12-09)에 정리했습니다. 원래 계획 본문은 그대로 두고, 바뀐 곳에는 `> 변경:` 표시를 달았습니다. 빌드 환경은 [`docs/DEV_ENVIRONMENT.md`](../docs/DEV_ENVIRONMENT.md)를 보세요.

## 1. 목표 및 도입 배경

현재 `LilacAnime-android`의 온디바이스 자막 번역은 **`llama.cpp` (GGUF)** 단일 엔진으로 동작합니다. 여기에 Google AI Edge의 공식 온디바이스 LLM 런타임인 **LiteRT-LM (`com.google.ai.edge.litertlm:litertlm-android`, `.litertlm` 포맷)**을 **병행(Dual-Engine)** 추가합니다.

### 도입 기대 효과
- **모델 용량·메모리 절감**: 공식 `litert-community`의 Gemma 4 `.litertlm` 패키지는 혼합 양자화(INT2/INT4/INT8) 및 임베딩 mmap 구조를 사용해 기존 GGUF(`Q4_0`) 대비 디스크 용량이 크게 작습니다.
  - `Gemma 4 E4B`: **5.15 GB (GGUF)** → **3.66 GB (`.litertlm`, 약 29% 절감)**
  - `Gemma 4 E2B`: **3.35 GB (GGUF)** → **2.59 GB (`.litertlm`, 약 23% 절감)**
- **디코딩 속도 개선 (MTP)**: Gemma 4 LiteRT-LM 패키지는 Multi-Token Prediction(MTP) 드래프트를 지원해 모바일 GPU/CPU에서 토큰 생성 속도 향상을 기대할 수 있습니다.
- **폭넓은 모바일 GPU·NPU 가속 (Snapdragon NPU + Exynos NPU 모두 지원)**:
  - ML Drift 기반 GPU 백엔드(`Backend.GPU()`) 및 XNNPACK CPU 백엔드(`Backend.CPU()`)로 Adreno·Mali·Xclipse(Exynos)·Pixel 전반을 지원합니다.
  - **Qualcomm Snapdragon NPU (Hexagon HTP / QNN)**: `litert-npu-runtime-qualcomm` + QNN HTP 런타임으로 `Backend.NPU(nativeLibraryDir)` 가속을 지원하며, 공식 `litert-community`의 SoC별 AOT `.litertlm`(예: `SM8750` 8 Elite용 Gemma 4 E4B/E2B)을 활용할 수 있습니다.
  - **Samsung Exynos NPU (Exynos AI LiteCore / ENN)**: LiteRT의 Samsung Dispatch 라이브러리(`libLiteRtDispatch_Samsung.so`)를 연동해 `Backend.NPU(nativeLibraryDir)`로 가속합니다(`llama.cpp`/ggml에는 Exynos NPU 백엔드가 없어 기존에는 Vulkan GPU/CPU만 가능).
- **기존 `llama.cpp` 유지**: `Aya Expanse 8B`, `Hy-MT2 1.8B`, 사용자가 직접 추가한 `.gguf` 파일, Snapdragon Hexagon NPU(`libggml-hexagon.so`) 경로는 그대로 유지하며, 모델 포맷(`.litertlm` / `.gguf`)에 따라 엔진이 자동 선택됩니다.

---

## 2. 현재 상태 (출발점)

| 층 | 파일 | 현재 구조 |
|---|---|---|
| 빌드/Gradle | `build.gradle.kts`, `app/build.gradle.kts`, `build-apk.bat` | AGP `8.7.3`, Kotlin `2.2.21`, Gradle `8.11.1`, **JDK 17**, `minSdk 26`, `compileSdk 36`, `arm64-v8a` 단일 ABI, `c++_shared`, Release R8(`isMinifyEnabled = true`) |
| Manifest / R8 | `app/src/main/AndroidManifest.xml`, `app/proguard-rules.pro` | `:localai` 별도 프로세스 서비스 선언, `<uses-native-library>`로 `libOpenCL.so`·`libcdsprpc.so`만 선언 |
| Kotlin 브리지 | `NativeBridgeServer.kt`, `LocalAiManager.kt`, `LocalAiService.kt`, `LlamaNative.kt` | `/localai/probe\|start\|status\|stop` 제공. `LocalAiService`(`:localai`)가 `libllama-server-impl.so`를 로컬 HTTP 서버로 실행하고 `run_<id>.log`·`status.json` 기록, 종료 시 프로세스 강제 회수 |
| Rust 백엔드 | `rust/src/ipc/translate/local.rs`, `llama.rs`, `mod.rs`, `run.rs` | `android_presets()`(GGUF 4종 우선), HF `.part` 이어받기, `accel.json`(`auto`/`npu`/`gpu`/`cpu`), `127.0.0.1:<port>/v1/chat/completions` 단건 호출(`PARALLEL = 2`), 30초 유휴 자동 종료, `GEMMA_4_E4B_TRANSLATION_RULES`, `runs.json` |
| WebView UI | `index.html`, `app.js`, `preload-android.js` | `설정 > 자막 자동 번역`에 실행 환경, 가속 방식, 모델 목록, `GGUF 파일 추가` 버튼 표시. `localRunText(run)`이 `run.layers`/`run.total` 기준으로 실행 장치 문구 생성 |

---

## 3. 핵심 아키텍처 설계

### 3-1. 엔진 공존 및 자동 선택 원칙
- 사용자가 엔진 스위치를 따로 고르지 않고, **선택한 모델의 포맷/메타데이터로 엔진을 자동 결정**합니다.
  - `engine = "litert"` (`.litertlm` 프리셋 또는 수동 추가 `.litertlm` 파일) → **LiteRT-LM**
  - `engine = "llama"` (`.gguf` 프리셋 또는 수동 추가 `.gguf` 파일) → **`llama.cpp`**
- 두 엔진은 동시에 메모리에 올리지 않습니다(`LocalAiService` 단일 활성 세션 유지). 모델 전환 시 기존 `:localai` 프로세스를 정리하고 새 엔진으로 기동합니다.

> 변경: 엔진은 이제 **사용자가 설정 > 로컬 AI > 로컬 AI 실행 환경에서 고릅니다**(`localEngine`). 모델 목록과 가속 방식이 고른 엔진에 맞춰 바뀌고, 모델을 받거나 파일을 추가하면 그 모델의 엔진으로 따라 바뀝니다. 실행 시 엔진은 여전히 모델 파일 형식으로 정해집니다(10절 참고).

### 3-2. 프로세스 격리 및 통신 구조 (A안 권장)

| 구분 | A안 (권장): `:localai` 프로세스 + 경량 OpenAI 호환 HTTP 서버 | B안: 메인 프로세스 `NativeBridgeServer` 직접 호출 |
|---|---|---|
| **안정성 / OOM 격리** | LiteRT-LM 네이티브 크래시·OOM 발생 시 `:localai`만 종료, **영상 재생·WebView·다운로드 유지**. 기존 `killedBySystem` 감지 그대로 재사용 | GPU 드라이버 SIGSEGV·OOM 시 **앱 전체 강제 종료** |
| **네이티브 라이브러리 격리** | `llama.cpp`(`:localai`)와 LiteRT-LM(`:localai`)이 절대 같은 프로세스 수명 안에 공존하지 않아 OpenCL/QNN/메모리 충돌 원천 차단 | 메인 프로세스의 `WhisperService`(ggml/Hexagon)와 OpenCL·메모리 경합 위험 |
| **Rust 변경 범위** | 기존 `llama.rs`의 `/health`, `/v1/chat/completions`, `Abort`, `kana_left` 재시도, 30초 유휴 종료, 용어집·프롬프트 파이프라인 **그대로 재사용** | `/litert/load\|chat\|stop` 별도 프로토콜과 번역 루프 중복 구현 필요 |
| **추가 구현** | `:localai` 내부에 `ServerSocket` 기반 경량 HTTP 서버(~150줄) 작성 | 브리지 엔드포인트 및 상태 폴링 추가 |

**결론: A안을 채택합니다.** `LocalAiService`가 인텐트의 `EXTRA_ENGINE`(`"llama"` | `"litert"`)에 따라 `LlamaNative.runServer(...)` 또는 `LiteRtLmServer.run(...)`을 실행합니다.

```mermaid
flowchart LR
    UI["WebView UI (app.js)"] -->|"IPC"| Rust["Rust Backend (translate/run.rs, llama.rs)"]
    Rust -->|"/localai/probe, start(engine), status, stop"| Bridge["NativeBridgeServer (Main Process)"]
    Bridge -->|"Service Intent + Binder"| Svc["LocalAiService (:localai Process)"]
    Svc -->|"engine=llama (.gguf)"| Llama["llama-server (JNI)"]
    Svc -->|"engine=litert (.litertlm)"| LiteRT["LiteRtLmServer (Kotlin + litertlm-android)"]
    Rust -->|"HTTP 127.0.0.1:port/v1/chat/completions"| Llama
    Rust -->|"HTTP 127.0.0.1:port/v1/chat/completions"| LiteRT
```

### 3-3. 자막 1줄 번역 워크로드 대응 (`LiteRtLmServer`)
- **HTTP 엔드포인트 계약 (`127.0.0.1:<port>`)**:
  - `GET /health` → 엔진 초기화 완료 시 `200 {"status":"ok","engine":"litert-lm","backend":"gpu|cpu|npu"}`, 로딩 중 `503`.
  - `GET /props` → `200 {"chat_template":"","engine":"litert-lm"}` (Rust의 기존 `/props` 조회와 호환).
  - `POST /v1/chat/completions` → `messages`(system/user), `temperature`, `top_p`, `top_k`, `max_tokens`, `chat_template_kwargs.enable_thinking`를 파싱해 LiteRT-LM `Conversation` 호출 후 OpenAI 형식 JSON(`choices[0].message.content`) 반환.
- **`Conversation` 생명주기 및 컨텍스트 관리**:
  - `Engine`은 세션 동안 메모리에 상주시킵니다(`EngineConfig(modelPath, backend, maxNumTokens = 2048, cacheDir = litertCacheDir)`).
  - 자막 번역은 **1줄 단위 독립 요청**(`Previous lines` 2줄을 user 메시지에 직접 포함)이므로, 단일 `Conversation`에 수백 줄을 누적하면 KV 캐시가 즉시 포화되고 속도가 급락합니다.
  - 따라서 **요청 1건당 `engine.createConversation(config).use { ... }`로 생성·해제**합니다(5단계 실기기 측정에서 `createConversation` 생성 비용이 크다면 N줄 주기 리셋 방식과 비교 검증).
- **Gemma 4 Thinking 모드 비활성화**:
  - Rust가 기존과 동일하게 `chat_template_kwargs: { "enable_thinking": false }`를 전송하면, `LiteRtLmServer`가 `sendMessage(..., extraContext = mapOf("enable_thinking" to false))`로 전달해 사고 토큰 누수 및 지연 방지.
- **동시성 제어 (`PARALLEL`)**:
  - `llama-server`는 `-np 2` 멀티 슬롯을 지원하지만, LiteRT-LM `Engine`은 단일 추론 큐로 동작하는 것이 안전합니다.
  - Rust에서 `engine == "litert"`일 때 워커 수를 **`PARALLEL = 1`**로 설정(Kotlin 서버에도 `ReentrantLock` 직렬화 안전장치 유지).
- **지연 중지·취소**:
  - 앱 종료·모델 변경·번역 취소 시 `ACTION_STOP` → 진행 중인 요청 중단 + `engine.close()` → `:localai` 프로세스 회수.

### 3-4. 가속 백엔드 전략 (Snapdragon NPU · Exynos NPU 동시 지원)

LiteRT-LM의 백엔드 우선순위는 **`NPU (Snapdragon / Exynos) → GPU (ML Drift) → CPU (XNNPACK)`** 자동 폴백으로 설계합니다.

#### (1) Qualcomm Snapdragon NPU (Hexagon HTP / QNN) 연동 구조
- **지원 칩셋**: Snapdragon 8 Gen 1 (`SM8450`), 8+ Gen 1 (`SM8475`), 8 Gen 2 (`SM8550`), 8 Gen 3 (`SM8650`), 8 Elite (`SM8750`), 8 Elite Gen 5 (`SM8850`).
- **런타임 패키징 및 용량 최적화**:
  - Google Maven의 **`com.google.ai.edge.litert:litert-npu-runtime-qualcomm`** (~500 KB, `libLiteRtDispatch_Qualcomm.so`) + Qualcomm QNN HTP 런타임(`com.qualcomm.qti:qnn-runtime`, `libQnnHtp.so`·`libQnnHtpV*Stub.so`·`libQnnHtpV*Skel.so`).
  - **APK 용량 절감 전략**:
    1. `arm64-v8a` 단일 ABI 유지.
    2. `packaging.jniLibs.excludes`로 미사용 QNN 백엔드(`libQnnCpu.so`, `libQnnGpu.so`, 구형 HTP v68/v69 등)를 제외하고 HTP(v73/v75/v79/v81/v85)만 유지.
    3. Hexagon DSP 스켈레톤(`libQnnHtpV*Skel.so`)은 ARM64 `dlopen` 대상이 아닌 DSP FastRPC 로딩 파일이므로, APK 용량 초과 시 기존 `assets/hexagon/` 패턴 또는 최초 1회 온디맨드 다운로드(`ADSP_LIBRARY_PATH` 주입)로 분리 가능.
- **Manifest**: `libcdsprpc.so` (`android:required="false"`, 이미 선언됨).
- **AOT 모델 지원**: `litert-community/gemma-4-E4B-it-litert-lm` 및 `gemma-4-E2B-it-litert-lm`에 공식 배포된 Qualcomm AOT 파일(예: `gemma-4-E4B-it_qualcomm_sm8750.litertlm`, `gemma-4-E2B-it_qualcomm_sm8750.litertlm`)을 기기 `socModel`에 맞춰 자동 선택/제공하고, 미지원 SoC는 범용 `.litertlm`으로 GPU 폴백.

#### (2) Samsung Exynos NPU (Exynos AI LiteCore / ENN) 연동 구조
- **지원 칩셋 및 시스템 런타임**:
  - **대상 SoC**: Exynos 2500 (`s5e9955` / `E9955`), Exynos 2600 (`s5e9965` / `E9965`) 공식 타깃 (Exynos 2400 `s5e9945` / `E9945`는 기기 ENN 드라이버 유무·연산 지원 여부를 런타임 탐지 및 실기기 검증으로 분기).
  - **기기 내장 시스템 라이브러리**: `/vendor/lib64/libenn_public_api_cpp.so` 또는 `libenn_public_api_ndk.so` (Samsung ENN). Android 12+ 링커 네임스페이스 제한 우회를 위해 `AndroidManifest.xml`에 `<uses-native-library android:required="false" />` 선언이 필수입니다.
- **Dispatch 라이브러리 확보 방식 (중요 제약)**:
  - Qualcomm·MediaTek과 달리 **Samsung Exynos용 사전 빌드 Maven 아티팩트(`litert-npu-runtime-samsung`)는 Google Maven에 배포되지 않습니다.**
  - `google-ai-edge/LiteRT`의 `//litert/vendors/samsung:dispatch_api_so` (`arm64-v8a`)를 Bazel로 빌드해 **`libLiteRtDispatch_Samsung.so`**를 생성한 뒤 `app/src/main/jniLibs/arm64-v8a/`에 번들링합니다.
  - 시스템 ENN 드라이버를 호출하는 경량 래퍼이므로 APK 용량 부담은 매우 작습니다.

#### (3) 단일 APK 다중 벤더 Dispatch 충돌 방지 (Multiple Dispatch Trap 대응)
- **문제**: 단일 APK의 `nativeLibraryDir`에 `libLiteRtDispatch_Qualcomm.so`와 `libLiteRtDispatch_Samsung.so`가 동시에 존재할 때, LiteRT의 `Backend.NPU(nativeLibraryDir)` 자동 탐색이 현재 기기와 맞지 않는 첫 번째 Dispatch `.so`를 로드해 초기화 실패·크래시가 발생할 수 있습니다.
- **대응 설계 (0단계 검증 후 확정)**:
  - **1순위 (단일 APK 유지)**: `:localai` 시작 시 `cacheDir/litert-dispatch/<qualcomm|samsung>/` 디렉터리를 만들고, 현재 기기 벤더에 해당하는 `.so`만 `nativeLibraryDir`의 읽기 전용 원본을 가리키는 **심볼릭 링크(`Os.symlink`)**로 연결한 뒤 그 경로를 `Backend.NPU(nativeLibraryDir = vendorDir)`에 전달합니다(실제 inode가 `/data/app/.../lib/arm64/`에 있으므로 Android 10+ W^X 제약을 통과하면서 벤더별 Dispatch 완전 격리 가능).
  - **2순위 (대안)**: 심볼릭 링크 경로를 LiteRT 내부 로더가 정규화/거부하거나 QNN 포함 APK 용량이 허용치를 초과할 경우, Gradle `productFlavors`(`universal`, `snapdragon`, `exynos`)로 벤더별 Dispatch를 분리 빌드합니다.

#### (4) 크래시 안전장치 (`trying` 가드) 및 가속 설정(`accel.json`) 매핑
- Whisper의 `whisper/accel.json`과 동일하게 NPU 초기화 직전 `local-ai/litert-accel.json`에 `"trying"` 상태를 기록해, QNN/ENN 드라이버 SIGSEGV가 발생하더라도 다음 실행부터 해당 `장치:모델` 조합의 NPU를 자동 건너뛰고 `GPU → CPU`로 안전 복구합니다.

| 사용자 설정 | LiteRT-LM (`.litertlm`) 실행 순서 | `llama.cpp` (`.gguf`) 실행 순서 |
|---|---|---|
| `auto` (기본) | **NPU (Snapdragon QNN / Exynos ENN)** → GPU (ML Drift) → CPU (XNNPACK) | Hexagon NPU (Snapdragon) → OpenCL/Vulkan GPU → CPU |
| `npu` | **NPU (Snapdragon / Exynos)** → (실패 시) GPU → CPU | Snapdragon: Hexagon NPU → CPU / Exynos: Vulkan GPU → CPU *(ggml은 Exynos NPU 미지원)* |
| `gpu` | GPU (ML Drift) → CPU | OpenCL/Vulkan GPU → CPU |
| `cpu` | CPU (XNNPACK) | CPU |

#### (5) 기타 벤더 NPU (MediaTek Dimensity / Google Tensor) 확장
- MediaTek NeuroPilot(`litert-npu-runtime-mediatek`, Dimensity 7300/8300/9000~9500) 및 Google Tensor(`litert-npu-runtime-google-tensor`)는 동일한 벤더별 Dispatch 격리 구조를 그대로 재사용해 6단계에서 선택적으로 확장합니다.

---

## 4. 프리셋 모델 구성 (HF 확인, 2026-12-09)

기존 GGUF 프리셋은 유지하되, 공식 `litert-community`의 Apache-2.0 공개 `.litertlm` 모델을 신규 프리셋으로 추가합니다. 다운로드 완료 시 `whisper.rs`와 동일하게 **SHA-256 무결성 검증**을 적용합니다.

| id | 표시 이름 | engine | 파일 | 크기 | SHA-256 | 저장소 (Apache-2.0, 비제한) |
|---|---|---|---|---|---|---|
| `gemma-4-e4b-litert` | Gemma 4 E4B (LiteRT-LM) | `litert` | `gemma-4-E4B-it.litertlm` | `3,659,530,240 B` (3.66 GB) | `0b2a8980ce155fd97673d8e820b4d29d9c7d99b8fa6806f425d969b145bd52e0` | `litert-community/gemma-4-E4B-it-litert-lm` |
| `gemma-4-e2b-litert` | Gemma 4 E2B (LiteRT-LM) | `litert` | `gemma-4-E2B-it.litertlm` | `2,588,147,712 B` (2.59 GB) | `181938105e0eefd105961417e8da75903eacda102c4fce9ce90f50b97139a63c` | `litert-community/gemma-4-E2B-it-litert-lm` |

- **칩셋별 NPU AOT 모델 대응 (Snapdragon / Exynos)**:
  - 위 기본 2종은 모든 기기(GPU/CPU 및 온디바이스 컴파일)에서 동작하는 범용 `.litertlm`입니다.
  - **Snapdragon NPU AOT 모델**: `litert-community/gemma-4-E4B-it-litert-lm` 및 `gemma-4-E2B-it-litert-lm`에 공식 제공되는 SoC별 파일(예: `gemma-4-E4B-it_qualcomm_sm8750.litertlm`, `gemma-4-E2B-it_qualcomm_sm8750.litertlm` 등)을 기기 `qualcommSoc`(`SM8550`~`SM8850`)와 매칭해 다운로드 후보/조건부 프리셋으로 노출합니다(구현 시 HF 파일 목록 및 SHA-256 최종 고정).
  - **Exynos NPU AOT 모델**: 5단계 검증 결과 Exynos 2500(`E9955`) / 2600(`E9965`) NPU에서 AOT 사전 컴파일된 `.litertlm`이 별도로 필요한 경우, 기기 `exynosSoc`에 맞는 AOT 프리셋을 조건부 노출하거나 사용자가 직접 추가한 AOT `.litertlm` 파일을 NPU로 실행합니다.
- **검토 후보 (5단계 측정 후 추가 여부 결정)**:
  - `Hy-MT3 1.8B (LiteRT-LM)`: `litert-community/Hy-MT3-1.8B` / `Hy-MT3-1.8B_int8.litertlm` (~1.83 GB) — 초경량 번역 특화 모델. 한국어 애니 자막 품질(반존대·호칭) 확인 후 편입 여부 결정.
- **권장 RAM 안내**:
  - `gemma-4-e4b-litert`: 실행 시 작업 메모리 약 6~7 GB 필요 → `ram: Some(10)` (12GB+ 기기 권장, 8GB 기기는 경고 팝업).
  - `gemma-4-e2b-litert`: 실행 시 작업 메모리 약 4~4.6 GB → `ram: None` (8GB+ 기기 권장).
- **전용 프롬프트 자동 적용**:
  - `llama.rs`의 `is_gemma_4_e4b()` 정규식(`(?i)gemma[-_ ]?4[-_ ]?e4b`)이 `gemma-4-e4b-litert` 및 `gemma-4-E4B-it.litertlm`에 이미 매칭되므로 `GEMMA_4_E4B_TRANSLATION_RULES`가 자동 적용됩니다.
- **번역 캐시 자동 분리**:
  - `run.rs`의 `model_of("local")`이 파일명(`local:gemma-4-E4B-it.litertlm` vs `local:gemma-4-E4B_q4_0-it.gguf`)을 해시 키에 포함하므로 기존 GGUF 번역 캐시와 섞이지 않습니다.

---

## 5. 단계별 구현 계획

### 0단계 — 빌드·툴체인 호환성 선행 검증 (가장 중요)
현재 프로젝트는 **Kotlin `2.2.21` + AGP `8.7.3` + Gradle `8.11.1` + JDK 17**입니다. `litertlm-android` 버전에 따라 Kotlin 메타데이터 및 바이트코드 요구사항이 다릅니다.

- **확인 사항**:
  1. **라이브러리 버전 및 Kotlin 호환성**:
     - `com.google.ai.edge.litertlm:litertlm-android:0.17.0+` (`0.18.x` / `0.19.x` 등 최신판)은 **Kotlin 메타데이터 2.4.0**을 포함해 **Kotlin 컴파일러 2.3+** 및 일부 클래스에서 JDK 17/21 확인이 필요합니다.
     - 선택지 비교 후 결정:
       - **권장**: `build.gradle.kts`의 Kotlin 플러그인을 `2.3.x`로 업그레이드하고 최신 안정 `litertlm-android` 버전 사용 (Gemma 4 MTP·버그 수정 반영). JDK 21이 필요한 경우 `build-apk.bat` 및 CI(`.github/workflows/ci.yml`) JDK 버전 동시 점검.
       - **대안**: 당장 툴체인 업그레이드를 피해야 할 경우 Kotlin 2.2 호환 버전(`0.16.x`)으로 PoC 후 업그레이드(단, Gemma 4 `.litertlm` 최신 스키마 지원 여부를 반드시 확인).
  2. **네이티브 라이브러리 충돌 점검**:
     - `litertlm-android` AAR에 `libc++_shared.so`가 포함된 경우 기존 CMake(`-DANDROID_STL=c++_shared`)와 중복 오류 발생 가능 → `app/build.gradle.kts`의 `packaging { jniLibs { pickFirsts += "lib/arm64-v8a/libc++_shared.so" } }` 설정 확인.
     - `abiFilters += listOf("arm64-v8a")`로 다른 ABI(`.so`)는 제외해 APK 크기 최소화.
  3. **APK 크기, 다중 Dispatch 격리 및 R8 검증**:
     - `litertlm-android`(~21 MB) + `litert-npu-runtime-qualcomm`(~0.5 MB) + QNN HTP 런타임(excludes 적용 후) + `libLiteRtDispatch_Samsung.so` 추가 전후 Release APK 크기(현재 v0.0.12 기준 ~42 MB) 변화량 측정.
     - `Os.symlink` 기반 벤더별 Dispatch 디렉터리 격리가 Snapdragon/Exynos 양쪽에서 정상 동작하는지 확인(불가 시 flavor 분리 결정).
     - `assembleRelease` 빌드 후 `litertlm-android`의 JNI 클래스/네이티브 메서드가 R8에 의해 제거되지 않는지 확인.

### 1단계 — Android Gradle · Manifest · ProGuard · NPU Dispatch 바이너리 준비
- `build.gradle.kts`: (0단계 결과에 따라) Kotlin 버전 상향 및 호환 AGP/Gradle 확인.
- `app/build.gradle.kts`:
  - `implementation("com.google.ai.edge.litertlm:litertlm-android:<확정버전>")` 추가.
  - **Snapdragon NPU 런타임 추가**:
    - `implementation("com.google.ai.edge.litert:litert-npu-runtime-qualcomm:<호환버전>")`
    - `implementation("com.qualcomm.qti:qnn-runtime:<매칭버전>")` (필요 시 `packaging.jniLibs.excludes`로 `libQnnCpu.so`·`libQnnGpu.so`·구형 HTP 스켈레톤 제외해 용량 최적화).
  - 필요 시 `packaging.jniLibs.pickFirsts` (`libc++_shared.so` 등) 추가.
- **Exynos NPU Dispatch 라이브러리 빌드 및 번들링**:
  - Linux(Ubuntu 22.04) / WSL2 + Bazel 7.4.1 + Android NDK 환경에서 `google-ai-edge/LiteRT`의 `//litert/vendors/samsung:dispatch_api_so` 타깃을 `arm64-v8a`로 빌드(버전은 `litertlm-android` 내부 LiteRT ABI와 일치시킴).
  - 산출물 `libLiteRtDispatch_Samsung.so`를 `app/src/main/jniLibs/arm64-v8a/libLiteRtDispatch_Samsung.so`에 배치.
- `app/src/main/AndroidManifest.xml`:
  - 기존 `libOpenCL.so`, `libcdsprpc.so` 유지 (Snapdragon GPU + QNN FastRPC 공용).
  - LiteRT-LM GPU 백엔드용 `<uses-native-library>` 추가 (`android:required="false"`):
    - `libvndksupport.so`
    - `libOpenCL-pixel.so`
    - `libOpenCL-car.so`
  - **Exynos NPU (Samsung ENN)용 `<uses-native-library>` 추가 (`android:required="false"`)**:
    - `libenn_public_api_cpp.so`
    - `libenn_public_api_ndk.so`
- `app/proguard-rules.pro`:
  - `-keep class com.google.ai.edge.litertlm.** { *; }`
  - `-keep class com.google.ai.edge.litert.** { *; }`

### 2단계 — Kotlin LiteRT-LM 실행기 및 `:localai` HTTP 서버 구현
- **신규 `app/src/main/java/com/lilac/anime/android/LiteRtLmServer.kt`**:
  - `:localai` 프로세스 내부에서 동작하는 블로킹 실행 함수 `run(modelPath, port, backendName, npuVendor, nativeLibDir, maxNumTokens, cacheDir, logPath): Int` 및 `terminate()`.
  - `npuVendor`(`"qualcomm"` | `"samsung"`)에 따라 `cacheDir/litert-dispatch/<vendor>/`에 해당 벤더 `.so`만 심볼릭 링크로 구성해 `dispatchDir` 준비 (Qualcomm의 경우 QNN HTP 스켈레톤 경로를 `ADSP_LIBRARY_PATH`에도 반영).
  - `backendName`에 따라 `EngineConfig` 분기:
    - `"npu"` → `Backend.NPU(nativeLibraryDir = dispatchDir)` (`libLiteRtDispatch_Qualcomm.so` 또는 `libLiteRtDispatch_Samsung.so`만 선택 로드)
    - `"gpu"` → `Backend.GPU()`
    - `"cpu"` → `Backend.CPU()`
  - `maxNumTokens = 2048`, `cacheDir` 설정 후 `engine.initialize()` 실행.
  - 초기화 로그·실제 선택된 백엔드·Dispatch 실패 메시지(`No usable Dispatch runtime found`, QNN/ENN 오류 등)를 `logPath`에 기록(기존 `LocalAiManager.status`의 `logChunk` 스트리밍·오류 파싱 구조 재사용).
  - `ServerSocket(port, 16, InetAddress.getByName("127.0.0.1"))` 경량 HTTP 서버 기동:
    - `GET /health`
    - `GET /props`
    - `POST /v1/chat/completions` (`messages`에서 system/user 분리, `SamplerConfig(topK, topP, temperature)`, `extraContext`에 `enable_thinking = false` 전달, `conversation.sendMessage(...)` 결과를 OpenAI 응답 JSON으로 반환).
  - 추론 전 `ReentrantLock` 직렬화 및 `terminate()` 호출 시 서버 소켓 닫기 + `engine.close()` 정리.
- **수정 `LocalAiService.kt`**:
  - `EXTRA_ENGINE` (`"llama"` 기본값 | `"litert"`), `EXTRA_MODEL_PATH`, `EXTRA_PORT`, `EXTRA_BACKEND`, `EXTRA_NPU_VENDOR`, `EXTRA_NATIVE_LIB_DIR`, `EXTRA_MAX_TOKENS`, `EXTRA_CACHE_DIR` 추가.
  - `ACTION_START`에서 `engine == "litert"`면 `LiteRtLmServer.run(...)`, 아니면 기존 `LlamaNative.runServer(...)` 실행.
  - `ACTION_STOP` / `onDestroy()`에서 활성 엔진에 따라 `LiteRtLmServer.terminate()` 또는 `LlamaNative.terminateServer()` 호출.
- **수정 `LocalAiManager.kt` & `LlamaNative.kt` / `llama_jni.cpp` & `MainActivity.kt`**:
  - `litertCacheDirPath` (`File(cacheDir, "litert-cache")`) 전달.
  - **Snapdragon & Exynos NPU 하드웨어 프로브 추가**:
    - `llama_jni.cpp`에 `nativeHasExynosEnn()` 추가: `dlopen("libenn_public_api_cpp.so", RTLD_LAZY | RTLD_LOCAL)` 또는 `dlopen("libenn_public_api_ndk.so", RTLD_LAZY | RTLD_LOCAL)` 성공 여부 확인. (Snapdragon FastRPC는 기존 `nativeHasHexagon()` / `libcdsprpc.so` 재사용.)
    - `LocalAiManager.probe()`에서 아래 필드 추가 반환:
      - `litert`: `arm64 && LiteRT Engine 클래스 로드 가능`
      - `qualcommDispatch`: `File(libDir, "libLiteRtDispatch_Qualcomm.so").exists()`
      - `qualcommNpu`: `(isSnapdragon || hasHexagonLib) && qualcommDispatch && hasHexagonLib`
      - `qualcommSoc`: `SM8850` / `SM8750` / `SM8650` / `SM8550` / `SM8475` / `SM8450` 등 식별 코드 (`Build.SOC_MODEL` 기반)
      - `samsungDispatch`: `File(libDir, "libLiteRtDispatch_Samsung.so").exists()`
      - `exynosEnn`: `isExynos && nativeHasExynosEnn()`
      - `exynosNpu`: `isExynos && samsungDispatch && exynosEnn`
      - `exynosSoc`: `E9965` / `E9955` / `E9945` 등 식별 코드 (`Build.SOC_MODEL` / `Build.HARDWARE` / `Build.BOARD` 기반)
      - `litertCacheDir`: `litertCacheDirPath`
  - `start(body)`에서 `body.optString("engine", "llama")` 및 LiteRT 파라미터(`npuVendor`, `nativeLibDir` 포함)를 `LocalAiService` 인텐트로 전달.

### 3단계 — Rust 백엔드 연동 (`rust/src/ipc/translate/`)
- **`local.rs`**:
  - 프리셋 메타데이터에 `engine` (`"llama"` | `"litert"`) 및 선택적 `sha256` 필드 추가.
  - `android_presets()`에 `gemma-4-e4b-litert`, `gemma-4-e2b-litert` 추가 (기존 GGUF 4종과 함께 표시, 5단계 측정 결과에 따라 기본 노출 순서 최종 확정).
  - `install_model()` / `download()`: 프리셋에 `sha256`가 지정되어 있으면 다운로드 완료 후 검증, 불일치 시 `.part` 삭제 및 오류 반환.
  - `add_file()`: `.gguf`뿐만 아니라 `.litertlm` 확장자도 허용, 확장자에 따라 `engine` 자동 부여(`"litert"` / `"llama"`).
  - `added()` 및 `models()`: 각 모델 JSON에 `engine` 필드 포함.
  - **`accel_choices(hw)` 및 `runtime_label(hw)` Snapdragon + Exynos NPU 대응**:
    - Snapdragon: `hw["hexagon"]` 또는 `hw["qualcommNpu"]`가 참이면 `"npu"` 카드(`Hexagon NPU / Snapdragon`) 노출.
    - Exynos: `hw["exynosNpu"] == true`이면 **`("npu", "Exynos NPU", "LiteRT-LM")`** 선택 카드를 노출하고, `"auto"` 카드 부제를 `"NPU → GPU → CPU"`로 갱신.
    - `runtime_label(hw)`에 Snapdragon/Exynos LiteRT NPU 표기 반영(예: `Exynos NPU(LiteRT) + GPU(Vulkan) · s5e9955 (내장)`).
    - 기존 `accel_choices` 단위 테스트에 **Exynos NPU + Vulkan** 및 **Snapdragon LiteRT NPU** 케이스 추가.
- **`mod.rs`**:
  - `"localai:add-file"` 파일 선택기 필터를 `&["gguf", "litertlm"]`, 제목 `"로컬 AI 모델 파일 선택"`으로 확장.
- **`llama.rs`** (필요 시 엔진 공통 모듈로 정리):
  - `model_engine(model: &Value) -> &str` 헬퍼 추가 (`"litert"` | `"llama"`).
  - `State`에 `litert_npu_failed: AtomicBool`, `litert_gpu_failed: AtomicBool` 추가 + 디스크 크래시 가드(`local-ai/litert-accel.json`, `장치:모델` 단위 `"trying"` / `"failed"` / `"good"` 기록).
  - `start_android()`에서 `engine == "litert"` 분기:
    - 벤더 판별: `hw["qualcommNpu"]` → `npu_vendor = "qualcomm"` (`"Snapdragon Hexagon NPU · LiteRT-LM"`), `hw["exynosNpu"]` → `npu_vendor = "samsung"` (`"Exynos NPU · LiteRT-LM"`).
    - 백엔드 스텝 구성:
      - `litert-npu`: `npu_vendor`가 존재하고 실패/크래시 기록 없을 때 최우선 추가 (`backend: "npu"`, 상태 문구 `"Snapdragon/Exynos NPU(LiteRT-LM)로 모델 불러오는 중"`).
      - `litert-gpu`: `backend: "gpu"`, 상태 문구 `"GPU(LiteRT-LM)로 모델 불러오는 중"`.
      - `litert-cpu`: `backend: "cpu"`, 상태 문구 `"ARM64 CPU(LiteRT-LM)로 모델 불러오는 중"`.
    - `accel` 설정(`auto` / `npu` / `gpu` / `cpu`)에 따라 스텝 필터링(CPU는 항상 최후 폴백 유지).
    - `/localai/start` 호출 시 `engine: "litert"`, `modelPath`, `port`, `backend`, `npuVendor`, `nativeLibDir`, `maxNumTokens: 2048`, `cacheDir` 전송.
    - `/health` 응답 성공 시 `litert-accel.json`을 `"good"`으로 갱신하고, `runs.json`에 `{ "engine": "litert", "device": "Snapdragon Hexagon NPU · LiteRT-LM" | "Exynos NPU · LiteRT-LM" | "GPU · LiteRT-LM" | "CPU · LiteRT-LM", "layers": 0, "total": 0, "reason": ... }` 기록.
    - NPU 초기화 실패(`No usable Dispatch runtime found`, 미지원 연산, 프로세스 비정상 종료 등) 시 `litert_npu_failed` 기록 후 즉시 `GPU → CPU`로 폴백.
  - `start_android()`에서 `engine == "llama"`일 때 Exynos 사용자가 `accel = "npu"`를 고른 경우: `llama.cpp`에는 Exynos NPU 백엔드가 없으므로 Vulkan GPU → CPU로 자연스럽게 폴백되도록 필터 조건 보완(`"npu"` 선택 시 `hexagon`이 없으면 GPU 스텝 유지).
  - `translate_lines()`:
    - `engine == "litert"`이면 워커 동시성을 `1`로 설정(`llama`는 기존 `PARALLEL = 2` 유지).
    - `model_kind()` 및 `is_gemma_4_e4b()`가 `.litertlm` 파일명에서도 정확히 동작하는지 단위 테스트 추가.
- **`run.rs`**:
  - `local_prompt_version()` 및 캐시 해시 생성에서 `.litertlm` 모델이 GGUF와 독립된 캐시 키를 갖는지 확인(이미 `file` 기반이라 자연 분리됨, 테스트로 고정).

### 4단계 — WebView UI 업데이트
- **`app/src/main/assets/nodejs-project/src/index.html`**:
  - `로컬 AI 실행 환경 (llama.cpp)` → Android에서는 `로컬 AI 실행 환경` (또는 `llama.cpp · LiteRT-LM`).
  - `로컬 AI 모델 (llama.cpp)` → `로컬 AI 모델`.
  - `GGUF 파일 추가` 버튼 → `모델 파일 추가 (GGUF · LiteRT-LM)`.
- **`app/src/main/assets/nodejs-project/src/app.js`**:
  - `localRunText(run)` 보완: 현재는 `run.layers`가 0이면 무조건 `마지막 실행: CPU만 사용`으로 표시됨.
    - `run.engine === 'litert'`이면 `마지막 실행: ${run.device || 'LiteRT-LM'}${run.reason ? ` (${run.reason})` : ''}`로 표시하도록 수정.
- **`app/src/main/assets/nodejs-project/preload-android.js`**:
  - `#localAiState` 안내 문구에 LiteRT-LM 모델 권장 가이드 반영.

> 변경: 로컬 AI 설정을 **자막 자동 번역에서 떼어 설정의 별도 "로컬 AI" 페이지**로 옮겼습니다(실행 환경 → 모델 → 가속 방식 순). 버튼·안내 문구는 고른 엔진에 맞춰 바뀝니다(10절 참고).

### 5단계 — 실기기 측정 및 품질 검증
동일한 일본어 애니메이션 1화(약 24분, 300~400줄)를 기준으로 **GGUF(`llama.cpp`) vs `.litertlm`(LiteRT-LM: Exynos NPU / GPU / CPU)** 비교 측정:
- **측정 기기**:
  1. **Exynos 기기 (Exynos 2500 / 2600 우선, 가능 시 Exynos 2400 포함)**:
     - `libenn_public_api_cpp.so` / `libenn_public_api_ndk.so` 로드 확인 및 `libLiteRtDispatch_Samsung.so` 초기화 검증
     - **Exynos NPU vs Exynos GPU(ML Drift / Vulkan) vs CPU** 비교 (초기 로딩/컴파일 시간, 줄당 번역 시간, RSS, 발열)
     - 범용 `.litertlm` 온디바이스 컴파일 성공 여부 vs AOT `.litertlm` 필요 여부 판별
     - NPU 강제 실패/크래시 시 `litert-accel.json` 가드 및 `GPU → CPU` 자동 폴백 확인
  2. **Snapdragon 기기 (8 Gen 2 이상 / 8 Elite `SM8750`)**:
     - `libLiteRtDispatch_Qualcomm.so` + QNN HTP 초기화 및 `gemma-4-E4B-it_qualcomm_sm8750.litertlm` / `gemma-4-E2B-it_qualcomm_sm8750.litertlm` AOT 모델 실행 검증
     - **LiteRT-LM (Hexagon QNN NPU vs ML Drift GPU) vs `llama.cpp` (Hexagon HTP NPU vs OpenCL GPU)** 4자 비교 (로딩 시간, 줄당 번역 시간, RSS, 발열, 품질)
     - NPU 강제 실패/범용 모델 실행 시 `GPU → CPU` 자동 폴백 확인
- **공통 측정 항목**:
  - 모델 초기 로딩 시간 (콜드 스타트 / 캐시 웜 스타트)
  - 1줄당 평균 번역 시간 및 전체 1화 완료 시간
  - 최대 메모리(RSS) 및 OOM 발생 여부 (영상 재생 + 번역 동시 수행)
  - `enable_thinking: false` 적용 여부(생각 과정 출력 누수 0건 확인)
  - `Conversation` 매 줄 생성 vs N줄 주기 리셋 속도·품질 비교
  - 가나 잔류 재시도율(`kana_left`) 및 한국어 자막 품질(반존대·호칭·줄바꿈 유지)
  - 발열 및 영상 재생 프레임 드롭 여부
- **결과 기반 결정**:
  - Snapdragon/Exynos NPU가 안정적·고속이면 각 기기 기본 가속(`auto`) 최우선으로 확정하고 SoC별 AOT 프리셋 매핑 적용.
  - LiteRT-LM Gemma 4 E4B/E2B가 메모리·속도·품질 면에서 우수하면 Android 기본 모델(`localModel` 기본값) 승격 검토.

### 6단계 (후속/선택) — MediaTek Dimensity · Google Tensor NPU 백엔드 확장
- 5단계 완료 후 추가 칩셋 수요가 있을 때 동일한 벤더 Dispatch 격리 구조(`cacheDir/litert-dispatch/<vendor>/`)에 아래 런타임 추가:
  - MediaTek NeuroPilot: `com.google.ai.edge.litert:litert-npu-runtime-mediatek` (Dimensity 7300/8300/9000~9500)
  - Google Tensor: `com.google.ai.edge.litert:litert-npu-runtime-google-tensor` (Pixel)

> 변경: 구현했습니다(10-7). 두 디스패치를 APK에 넣었고(현재 2.3.2, 10-8), NPU 드라이버는 폰 시스템 것을 씁니다.

---

## 6. 수정·신규 대상 파일 요약

| 구분 | 파일 | 변경 요약 |
|---|---|---|
| 신규 | `app/src/main/java/com/lilac/anime/android/LiteRtLmServer.kt` | `:localai` 프로세스 내 LiteRT-LM 엔진 로딩(벤더 격리 `NPU` / `GPU` / `CPU`) + Loopback OpenAI 호환 HTTP 서버 |
| 신규(바이너리) | `app/src/main/jniLibs/arm64-v8a/libLiteRtDispatch_Samsung.so` | Bazel `//litert/vendors/samsung:dispatch_api_so` 빌드 산출물 (Exynos NPU Dispatch) |
| 수정 | `build.gradle.kts`, `app/build.gradle.kts`, `build-apk.bat` | `litertlm-android`, `litert-npu-runtime-qualcomm`, `qnn-runtime` 의존성, Kotlin/JDK 호환성 조정, `jniLibs` excludes/pickFirsts 정리 |
| 수정 | `app/src/main/AndroidManifest.xml`, `app/proguard-rules.pro` | GPU 및 Exynos ENN(`libenn_public_api_cpp.so`, `libenn_public_api_ndk.so`) `<uses-native-library>` 추가(Qualcomm `libcdsprpc.so` 유지), R8 keep 규칙 |
| 수정 | `app/src/main/cpp/llama_jni.cpp`, `LlamaNative.kt` | `nativeHasExynosEnn()` (`dlopen` 프로브) 추가 |
| 수정 | `app/src/main/java/com/lilac/anime/android/LocalAiService.kt` | `EXTRA_ENGINE` (`llama` / `litert`) 및 `EXTRA_NPU_VENDOR` 분기·종료 처리 |
| 수정 | `app/src/main/java/com/lilac/anime/android/LocalAiManager.kt` | `probe()`에 `litert`·`qualcommNpu`·`qualcommSoc`·`exynosNpu`·`exynosSoc`·캐시 경로 추가, `start()` 파라미터 전달 |
| 수정 | `app/src/main/java/com/lilac/anime/android/MainActivity.kt` | `litertCacheDirPath` 초기화 전달 |
| 수정 | `rust/src/ipc/translate/local.rs` | LiteRT-LM 프리셋(Gemma 4 E4B/E2B + SoC별 AOT 매핑), `engine` 필드, SHA-256 검증, `.litertlm` 파일 추가, Snapdragon/Exynos NPU `accel_choices`/`runtime_label` 추가 |
| 수정 | `rust/src/ipc/translate/llama.rs` | LiteRT-LM 시작/폴백(`NPU(Qualcomm/Exynos) → GPU → CPU`), `litert-accel.json` 크래시 가드, `PARALLEL=1` 분기, `runs.json` 기록 |
| 수정 | `rust/src/ipc/translate/mod.rs` | `localai:add-file`에 `litertlm` 확장자 허용 |
| 수정 | `app/src/main/assets/nodejs-project/src/index.html`, `app.js`, `preload-android.js` | `localRunText` LiteRT 표시, 버튼·안내 문구 정리 |

---

## 7. 검증 계획

1. **PC 단위 테스트 (`cargo test` in `rust/`)**:
   - `local.rs`: 프리셋 목록에 `gemma-4-e4b-litert` / `gemma-4-e2b-litert` 포함, `add_file()`이 `.gguf`와 `.litertlm` 모두 수락하고 다른 확장자는 거부, `engine` 자동 판별, SHA-256 불일치 시 다운로드 거부, **`accel_choices`에서 `exynosNpu: true`일 때 `["auto", "npu", "gpu", "cpu"]` 및 `Exynos NPU / LiteRT-LM` 카드 노출 검증**.
   - `llama.rs`: `is_gemma_4_e4b()`가 `gemma-4-e4b-litert` 및 수동 추가 `gemma-4-E4B-it.litertlm`을 `true`로 판별, `model_kind()`가 `"gemma"` 반환, Exynos `accel = "npu"` 설정 시 LiteRT-LM은 NPU→GPU→CPU, GGUF(`llama.cpp`)는 Vulkan GPU→CPU로 분기 검증.
   - `run.rs`: `gemma-4-e4b` (GGUF)와 `gemma-4-e4b-litert` (`.litertlm`)의 캐시 해시가 서로 다른지 검증.
2. **Android 빌드 검증**:
   - `assembleDebug` 및 `assembleRelease` (`build-apk.bat`) 모두 성공 확인.
   - APK 내 `lib/arm64-v8a/libLiteRtDispatch_Samsung.so` 포함 여부 및 최종 APK 크기 확인.
3. **실기기 통합 테스트**:
   - 설정에서 `Gemma 4 E2B (LiteRT-LM)` / `Gemma 4 E4B (LiteRT-LM)` 다운로드 → 이어받기(`.part`) → SHA-256 검증 통과 확인.
   - **Exynos 기기**: 설정 > 가속 방식에 `Exynos NPU (LiteRT-LM)` 카드 표시 확인, NPU 초기화 → 1줄 단위 스트리밍 표시, NPU 실패/크래시 시 `litert-accel.json` 가드 및 `GPU → CPU` 자동 폴백 확인.
   - **Snapdragon 기기**: `libLiteRtDispatch_Qualcomm.so` 격리 로드 → Qualcomm AOT `.litertlm`(예: `SM8750`) NPU 초기화 → 1줄 단위 스트리밍 표시, NPU 실패 시 `GPU → CPU` 폴백 및 `llama.cpp` Hexagon NPU와의 전환·공존 확인.
   - GPU 강제 실패 또는 `CPU만` 선택 시 CPU 폴백 및 `runs.json` UI 표시 확인.
   - `.litertlm` 모델 ↔ 기존 `.gguf` 모델 전환 시 `:localai` 프로세스 정상 교체 및 메모리 해제 확인.
   - 수동 `모델 파일 추가`로 기기 내 `.litertlm` (범용 및 Exynos AOT 포함) 파일 추가·삭제·번역 확인.

---

## 8. 범위 밖 (Non-goals)

- **Whisper(음성 인식)의 LiteRT 교체**: Whisper는 이미 `whisper.cpp` + Hexagon NPU(14.1배속)로 최적화되어 있으므로 이번 범위에서 제외합니다.
- **멀티모달(이미지/오디오 입력) 번역**: Gemma 4 `.litertlm`에 비전/오디오 인코더가 포함되어 있더라도, 자막 텍스트 번역 전용으로만 사용하며 온디맨드 비전/오디오 로딩은 호출하지 않습니다.
- **기존 `llama.cpp` 및 `.gguf` 지원 제거**: 기존 사용자 모델과 Hexagon NPU 경로를 깨지 않도록 병행 유지합니다.
- **웹 전용 `.task` 포맷 (TranslateGemma MediaPipe Web)**: LiteRT-LM 네이티브 `.litertlm`만 대상으로 합니다.

---

## 9. 위험 요소 및 대응

| 위험 요소 | 영향 | 대응 방안 |
|---|---|---|
| **Kotlin 2.2.21 / JDK 17 메타데이터 불일치** | `litertlm-android` 0.17+ 컴파일 실패 | 0단계에서 Kotlin 2.3+ 업그레이드(및 JDK/CI 호환)를 최우선 검증 후 구현 착수 |
| **`libc++_shared.so` 중복 패키징** | Gradle `mergeNativeLibs` 빌드 실패 | `packaging.jniLibs.pickFirsts` 설정 및 NDK STL 호환성 실기기 확인 |
| **Release R8 난독화로 JNI 크래시** | Debug는 동작하나 Release APK에서 크래시 | `proguard-rules.pro`에 `com.google.ai.edge.litertlm.**` keep 추가, 반드시 `assembleRelease`로 실기기 테스트 |
| **Gemma 4 Thinking 토큰 출력 누수** | 번역문 앞에 영어 사고 과정이 붙어 자막 오염·속도 저하 | `extraContext`로 `enable_thinking = false` 전달 + 출력 검증, 필요 시 후처리 필터 보강 |
| **`Conversation` 매 줄 생성 오버헤드** | 300줄 번역 시 누적 지연 발생 가능 | 5단계 실기기 측정에서 매 줄 생성 vs N줄(예: 10~20줄)마다 리셋 방식 비교 후 최적안 채택 |
| **GPU/NPU 드라이버 크래시·OOM** | 특정 기기(Exynos ENN/Mali/구형 Adreno)에서 네이티브 종료 | `:localai` 별도 프로세스 격리로 메인 앱 보호 + `litert-accel.json` `"trying"` 크래시 가드로 다음 실행부터 실패 장치 건너뛰고 `GPU → CPU` 폴백 |
| **Samsung Exynos Dispatch Maven 미배포** | Gradle 한 줄로 `libLiteRtDispatch_Samsung.so`를 받을 수 없음 | `google-ai-edge/LiteRT` (`//litert/vendors/samsung:dispatch_api_so`)를 Bazel(Ubuntu/WSL2)로 직접 빌드해 `jniLibs/arm64-v8a`에 번들링하고, LiteRT-LM 업그레이드 시 ABI 호환성 재검증 |
| **Exynos NPU AOT 모델·구형 칩셋(2400 이하) 제약** | 범용 `.litertlm`이 Exynos NPU에서 실행 거부되거나 E9955/E9965 외 기기에서 ENN 미지원 | 런타임 `dlopen(libenn_public_api_*.so)` 프로브 + 실패 시 즉시 `GPU(ML Drift)` 폴백, AOT 전용 모델이 필요하면 SoC별 프리셋/수동 추가 경로 제공 |
| **다중 벤더 Dispatch 충돌 (Qualcomm + Samsung 동시 탑재)** | 단일 APK의 `nativeLibraryDir`에 두 Dispatch `.so`가 공존하면 잘못된 벤더 `.so` 로드 후 크래시 | 기기 벤더에 맞는 `.so`만 `cacheDir/litert-dispatch/<vendor>/`에 심볼릭 링크로 격리 전달(불가 시 `snapdragon`/`exynos` flavor 분리) |
| **APK 용량 증가 (QNN HTP + `litertlm-android`)** | 직접 배포 APK 크기가 기존 ~42 MB에서 크게 증가 | `arm64-v8a` 단일 ABI 유지, `jniLibs.excludes`로 `libQnnCpu/Gpu`·구형 HTP 제외, 필요 시 Hexagon HTP Skel 온디맨드 다운로드 또는 flavor 분리 |
| **대용량 모델(2.6~3.7 GB) 다운로드 중단·변조** | 손상 파일 로딩 시 크래시 | 기존 `.part` HTTP Range 이어받기 + 완료 시 SHA-256 검증 적용 |

---

## 10. 구현 현황 (2026-12-09)

### 10-1. 단계별 진행

| 단계 | 상태 | 비고 |
|---|---|---|
| 0. 툴체인 검증 | 완료 | litertlm 0.20.1은 Java 25 바이트코드 → AGP 9로 업그레이드(10-2) |
| 1. Gradle·Manifest·ProGuard·디스패치 | 완료 (Exynos 디스패치 제외) | QNN 런타임은 APK에 넣지 않고 앱에서 받기(10-3) |
| 2. `LiteRtLmServer`·`:localai` | 완료 | |
| 3. Rust 연동 | 완료 | 프리셋·SHA-256·`engine`·가속·크래시 가드·QNN 받기 |
| 4. WebView UI | 완료 (계획보다 확장) | 별도 "로컬 AI" 페이지, 엔진 선택(10-4) |
| 5. 실기기 확인 | Snapdragon(SM8750) 완료 | 측정 스크립트 `PLAN/bench/measure_localai.py`, 결과·비교 요약 10-9. Exynos 기기 미측정 |
| 6. MediaTek·Tensor NPU | 완료 (해당 기기 미검증) | 10-7 |

검증한 것: Rust 단위 테스트 127개, Kotlin 단위 테스트, Debug·Release(R8) APK 빌드, PC에서 설정 화면 미리보기(가짜 Snapdragon 8 Elite 정보). 실기기 확인은 사용자가 했습니다. 6단계(MediaTek·Tensor)는 Rust 테스트와 Debug 빌드까지만 확인했고, 해당 칩 기기에서는 돌려 보지 않았습니다.

### 10-2. 빌드·툴체인

| 항목 | 이전 | 현재 | 이유 |
|---|---|---|---|
| AGP | 8.7.3 | **9.5.3** | litertlm 0.20.x는 Java 25 바이트코드(class 69)라 AGP 8.x의 D8이 dex하지 못함(0.19.1까지는 Java 21) |
| Gradle | 8.11.1 | **9.6.0** | AGP 9 요구 |
| Kotlin | 2.2.21 (`kotlin-android`) | **2.4.21** (AGP 내장 Kotlin, 루트에서 버전만 고정) | litertlm이 kotlin-reflect 2.4.0을 씀 |
| JDK | 17 | 17 (그대로) | JDK 25는 필요 없음. D8이 class 69를 읽을 뿐 실행 JDK와 무관 |
| NDK | 지정 없음 | **27.2.12479018** 고정 | AGP 9 기본 NDK(28+, 약 1GB) 자동 다운로드 방지. NDK 28은 이 PC 네트워크로 1시간 이상 걸려 보류 |
| CMake | 지정 없음 | **3.22.1** 고정 | 같은 이유 |
| CMake 인자 | — | `-DANDROID_SUPPORT_FLEXIBLE_PAGE_SIZES=ON` | 16KB 페이지 정렬(10-5) |
| 의존성 | — | `litertlm-android:0.19.1`(LiteRT 내장), `litert-npu-runtime-qualcomm`·`-mediatek`·`-google-tensor:2.4.1`, coroutines 1.11.0 (litertlm만 0.20.1에서 내림 10-8, NPU 런타임은 2.4.1 유지 10-9) | |
| Gradle 스크립트 | `kotlinOptions`, `tasks.registering`, `jniLibs.srcDir`, `android.ndkDirectory` | `kotlin { compilerOptions }`, `tasks.register<Exec>`, `jniLibs.directories`, `androidComponents.sdkComponents.ndkDirectory` | Gradle 9/AGP 9에서 막힌 API |

APK 크기(Release, R8): 기존 v0.0.12 약 42MB → **52.5MB**(+약 10MB: `liblitertlm_jni` 10.9MB, `libLiteRt` 5.9MB, GPU 가속기 3.4MB, Qualcomm 디스패치 1.4MB, 압축 후). 6단계에서 MediaTek(약 0.5MB)·Google Tensor(약 1.5MB) 디스패치가 더해졌습니다(압축 전).

### 10-3. 계획과 달라진 결정

- **Snapdragon AOT 모델은 없음**: HF `litert-community/gemma-4-E4B/E2B-it-litert-lm`에 `_qualcomm_sm8750` 파일이 없습니다. 폰용 NPU 파일은 E2B의 `gemma-4-E2B-it_NPU_Uncompiled.litertlm`(기기에서 컴파일)뿐입니다(그 외는 QCS8275·Tensor G5/G6·Intel). → 프리셋 `gemma-4-e2b-litert-npu`(NPU 전용, Snapdragon + Qualcomm 디스패치 기기에서만 노출)로 대체했습니다.
- **QNN 런타임은 APK에 넣지 않음**: `com.qualcomm.qti:qnn-runtime:2.52.0`은 AAR 82MB(풀면 250MB)이고 라이선스가 Qualcomm AI Hub Model License입니다. 그래서 설정 > 로컬 AI > 실행 환경(LiteRT-LM 선택 시)의 **받기 버튼**으로 Maven Central에서 받습니다(`.part` 이어받기 + SHA-256). 받은 뒤 이 칩의 `libQnnHtp.so`·`libQnnSystem.so`·`libQnnHtpPrepare.so`·`libQnnHtpV**Stub/Skel.so`만 `local-ai/qnn/2.52.0/`에 풀고(`rust/src/ipc/translate/qnn.rs`), 디스패치(`libLiteRtDispatch_Qualcomm.so`)를 그 폴더에 심볼릭 링크로 넣어 `Backend.NPU(nativeLibraryDir = 그 폴더)`로 넘깁니다.
- **Exynos 디스패치 미포함**: `libLiteRtDispatch_Samsung.so`는 Bazel 빌드가 필요해 넣지 않았습니다. 프로브(`exynosEnn`·`samsungDispatch`·`exynosNpu`)와 격리 경로는 구현돼 있어서, `.so`를 `jniLibs/arm64-v8a/`에 넣으면 켜집니다.
- **NPU 모델과 범용 모델 분리**: 범용 `.litertlm`은 GPU → CPU로 돌고, NPU 모델은 NPU에서만 돕니다(다른 장치로 폴백 불가). 크래시 가드는 `local-ai/litert-accel.json`(`npu|gpu:<파일>` → `trying`/`failed`/`good`)이고, 가속 방식을 다시 고르면 초기화됩니다.
- **범용 모델 파일**: 계획대로 `gemma-4-E4B-it.litertlm`(3.66GB)·`gemma-4-E2B-it.litertlm`(2.59GB)을 씁니다. 저장소에 GPU 전용판(`-gpu.litertlm`, E4B 3.31GB·E2B 2.34GB)도 있는데, 5단계 측정에서 비교해 볼 후보입니다.

### 10-4. 설정 화면: "로컬 AI" 페이지

- 설정 목록에서 "자막 자동 번역" 바로 아래에 **"로컬 AI"** 페이지를 새로 만들었습니다(`data-settings-pane="localai"`). 자막 자동 번역 페이지에는 지금 엔진·모델 요약과 "로컬 AI 설정 열기" 버튼만 남겼습니다.
- 순서: **로컬 AI 실행 환경 → 로컬 AI 모델 → 가속 방식**
  1. **실행 환경**: `llama.cpp`(GGUF) / `LiteRT-LM`(.litertlm) 카드. 아래에 이 기기에서 그 엔진이 쓸 장치가 표시됩니다(`runtime_label(hw, engine)`). LiteRT-LM이고 Snapdragon이면 "Snapdragon NPU 런타임" 받기 줄이 여기에 나옵니다.
  2. **모델**: 고른 엔진의 모델만 표시. 파일 추가 버튼과 파일 선택기 형식도 엔진별입니다(`localai:add-file <engine>`).
  3. **가속 방식**: 엔진별로 따로 저장합니다(`accel.json`: llama.cpp는 `accel`, LiteRT-LM은 `litertAccel`). llama.cpp: 자동/Hexagon NPU/Adreno OpenCL 또는 Vulkan/CPU. LiteRT-LM: 자동/(QNN 받은 Snapdragon·ENN Exynos면) NPU/GPU(ML Drift)/CPU.
- 저장: `translation.json`의 `localEngine`. 저장된 값이 없으면 지금 고른 모델의 엔진이라 기존 사용자는 llama.cpp로 시작합니다.
  - 엔진을 바꾸면 그 엔진에서 받아 둔 첫 모델로 `localModel`이 바뀝니다. 받은 모델이 없으면 기본 프리셋(`gemma-4-e4b` / `gemma-4-e4b-litert`)이 선택되고 "모델을 받아 주세요"로 표시됩니다.
  - 모델을 받거나 고르거나 파일을 추가하면 `localEngine`이 그 모델의 엔진으로 맞춰집니다.

### 10-5. 16KB 페이지 정렬

- CMake로 빌드하는 `liblilacllama`·`liboclpxy`·`libwhisperjni`·`libwhisperimpl`은 이제 16KB로 정렬됩니다. LiteRT-LM·디스패치·Rust·나머지 ggml/llama 라이브러리는 원래 16KB였습니다.
- **4KB 2개 재빌드 완료(2026-12-09)**: `jniLibs`의 `libggml-cpu.so`·`libggml-vulkan.so`를 llama.cpp b12952 소스로 다시 빌드해 교체했습니다. 옵션은 예전 빌드(`.cache/llama-vulkan-build/build-arm64*`)와 같고(NDK 27.0.12077973, android-26, c++_static, Release, CPU `armv8.2-a+dotprod+fp16`, Vulkan `GGML_BACKEND_DL=ON`) `ANDROID_SUPPORT_FLEXIBLE_PAGE_SIZES=ON`·`-Wl,-z,max-page-size=16384`만 더했습니다. 빌드 폴더 `build-arm64-16k`·`build-arm64-cpu-16k`, `llvm-strip --strip-unneeded`. 내보내는 심볼(630·1383개)과 NEEDED가 예전과 같습니다. 예전 파일은 `.cache/llama-vulkan-build/jnilibs-4k-backup/`. 이제 APK의 `.so`는 모두 16KB이고 `zipalign -c -P 16` 통과. Vulkan 셰이더 생성기는 PC용(llvm-mingw)으로 빌드되므로 ninja와 llvm-mingw `bin`이 PATH에 있어야 합니다.

### 10-6. 남은 일 · 실기기 확인 항목

1. 범용 LiteRT-LM 모델(E2B/E4B)이 GPU로 로딩되고 번역되는지, 출력에 생각 과정이 섞이지 않는지(`enable_thinking`을 extraContext로 넘김)
2. `Conversation`을 줄마다 만들고 닫는 비용(계획 3-3의 N줄 리셋과 비교)
3. QNN 런타임을 받은 뒤 NPU 모델이 기기에서 컴파일되고 돌아가는지. QNN 디스패치가 같은 폴더의 QNN 라이브러리를 찾는지, 디스패치(2.4.1)와 QNN(2.52.0) 버전이 맞는지는 아직 확인하지 못했습니다.
4. GGUF ↔ LiteRT-LM 엔진 전환 시 `:localai` 프로세스가 교체되고 메모리가 풀리는지
5. 5단계 측정(속도·메모리·품질·발열), 그 결과로 기본 엔진·모델 결정
6. Exynos 디스패치 빌드(Bazel). (`libggml-cpu`·`libggml-vulkan` 16KB 재빌드는 완료, 10-5. 실기기 llama.cpp CPU·Vulkan 동작 확인은 남음)
7. CI(GitHub Actions)를 새 툴체인(Gradle 9.6.0)으로 돌려 보기

### 10-7. 6단계: MediaTek Dimensity · Google Tensor NPU

- **의존성**: `litert-npu-runtime-mediatek:2.4.1`(디스패치 + 컴파일러 플러그인, 약 0.5MB), `litert-npu-runtime-google-tensor:2.4.1`(약 1.5MB). Qualcomm과 달리 **따로 받을 런타임이 없습니다.** NPU 드라이버(MediaTek NeuroPilot `libneuronusdk_adapter*.mtk.so`, Tensor `libedgetpu_litert.so`)는 폰 시스템에 있고, 두 AAR이 선언한 `<uses-native-library required=false>`가 Manifest에 합쳐져 앱에서 열 수 있게 됩니다.
- **프로브**(`LocalAiManager.probe`): `mediatek`·`mediatekSoc`(MT6991 등)·`mediatekDispatch`·`mediatekNeuron`·`mediatekNpu`, `tensor`·`tensorSoc`(G1~G5, 코드명 gs101/gs201/zuma/zumapro/laguna 포함)·`googleTensorDispatch`·`googleTensorEdgeTpu`·`googleTensorNpu`. 시스템 드라이버는 새 JNI `LlamaNative.canLoadAny(...)`(dlopen)로 확인합니다. Tensor·MediaTek으로 판정되면 Exynos로 보지 않습니다.
- **디스패치 격리**: `LiteRtLmServer.dispatchDir`가 `cacheDir/litert-dispatch/mediatek`·`google_tensor`에 그 벤더의 디스패치와 컴파일러 플러그인만 심볼릭 링크로 넣어 `Backend.NPU(nativeLibraryDir=...)`로 넘깁니다(Exynos와 같은 방식).
- **모델 프리셋**(벤더별 노출):
  - `gemma-4-e2b-litert-npu`(NPU_Uncompiled, 기기에서 컴파일): Snapdragon(QNN 받기 필요)과 **MediaTek**에서 노출.
  - `gemma-4-e2b-litert-tensor-g5` `gemma-4-E2B-it_Google_Tensor_G5.litertlm`(3.21GB, SHA-256 `72d056…4191`), `gemma-4-e2b-litert-tensor-g6` `…_Google_Tensor_G6.litertlm`(3.45GB, `d6cbe8…af58`): 미리 컴파일된 파일이라 **그 Tensor 칩에서만** 노출. G4 이하에는 맞는 파일이 없어 GPU/CPU 모델만 씁니다.
  - 미리 컴파일된 NPU 모델은 그 벤더 NPU에서만 실행합니다(`npu_vendor_of_model`). 다른 칩에서 고르면 "이 모델은 ○○ NPU 전용입니다"로 막습니다.
- **가속 방식 카드**(LiteRT-LM): MediaTek은 "MediaTek NPU / NeuroPilot", Tensor는 "Tensor NPU / Google Tensor", GPU는 "Mali GPU / ML Drift". 실행 환경 문구는 "MediaTek NPU(NeuroPilot)", "Tensor NPU(Edge TPU)".
- **미검증**: MediaTek·Tensor 실기기 전부. 특히 (1) 시스템 NeuroPilot 버전이 디스패치 2.4.1과 맞는지(Dimensity 9000 이후 권장), (2) Tensor G5/G6 파일이 `Backend.NPU`로 바로 로딩되는지, (3) 앱의 `uses-native-library` 허용으로 Tensor `libedgetpu_litert.so`가 실제로 열리는지.

### 10-8. NPU 번역이 GPU보다 느렸던 원인과 조치 (LiteRT-LM 0.20.1 → 0.19.1)

- **증상**: 실기기에서 QNN NPU로 번역하면 GPU보다 훨씬 느림.
- **원인**: LiteRT-LM 0.20.0(2026-11-23)부터 컴파일러 플러그인 폴더(`litert_compiler_lib_dir`)를 **따로 지정했을 때만** 미리 컴파일되지 않은 모델을 NPU용으로 JIT 컴파일합니다(커밋 d7ed592, 2026-11-21). 지정하지 않으면 런타임이 "No compiler library dir set… run on the CPU"를 남기고 **CPU에서 실행**합니다. 그런데 Kotlin API `Backend.NPU(nativeLibraryDir)`는 이 값을 디스패치 폴더로만 넘기고(JNI `SetLitertDispatchLibDir`), 컴파일러 폴더를 넘기는 방법은 0.20.1에도 main에도 없습니다. → `gemma-4-E2B-it_NPU_Uncompiled.litertlm`이 CPU에서 돌았습니다.
- **확인한 것(원인 아님)**: HTP 성능 모드는 LiteRT-LM이 이미 Burst로 설정, NPU 샘플링은 기본 greedy, 줄마다 Conversation을 새로 만드는 비용은 KV 캐시 지우기 정도.
- **조치**: `litertlm-android`를 **0.19.1**로 내렸습니다. 0.19.1은 디스패치 폴더를 컴파일러 플러그인 폴더로 함께 씁니다("Setting compiler plugin library path from main_executor_settings"). 우리 디스패치 폴더에는 이미 `libLiteRtCompilerPlugin_<벤더>.so`를 링크해 두므로 코드는 그대로입니다. 디스패치는 0.19.1이 쓰는 LiteRT에 맞춰 2.3.2로 내렸습니다. Debug·Release 빌드 통과, Release APK 54.0MB, `liblitertlm_jni.so` 16KB 정렬.
- **0.19.1의 차이**: LiteRT·GPU 가속이 JNI 하나(22.7MB)에 들어 있어 `litert`·`litert-gpu` 의존성이 없습니다. 0.20.x에서 이 문제를 고친 커밋 설명대로, 0.19.1은 보조 모델(임베딩 등)도 NPU로 JIT 컴파일하려 합니다.
- **미검증(실기기)**: (1) 첫 실행 때 NPU용 컴파일이 실제로 일어나는지(엔진 준비 시간이 길어짐), (2) 그 뒤 속도가 GPU와 비교해 어떤지(공식 수치에서도 NPU decode는 GPU보다 빠르지 않음: QCS8275 AOT 31.7 tok/s, S26 Ultra GPU 52.1 tok/s), (3) 0.19.1에서 GPU·CPU 경로와 Tensor G5/G6 모델이 그대로 동작하는지, (4) 컴파일 결과가 다음 실행 때 재사용되는지.
- **나중에**: Kotlin API가 컴파일러 폴더를 받게 되면(또는 0.20.x에 실험 플래그가 생기면) 다시 올립니다.

### 10-9. 5단계 측정 결과 (2026-12-09, Xiaomi 25010PN30G · SM8750 · Android 17, Debug APK)

측정: `python PLAN/bench/measure_localai.py record <라벨>` → 앱에서 번역 → `finish <라벨>`(강제 종료 시) → `summary`. 결과 폴더 `PLAN/bench/<라벨>/`.

| 라벨 | 실제 모델·장치 | 엔진 준비 | 줄당(요청 응답) | 실효 처리량 | `:localai` RSS 최대 | 온도 최대 (CPU/GPU/NPU/skin) | UI jank |
|---|---|---|---|---|---|---|---|
| `litert-e4b-gpu` | **E2B NPU_Uncompiled, 실제로는 CPU(XNNPACK)** | 2.97s | n=32, 평균 7.0s / p90 8.3s (2개 동시 요청이 대기 포함) | 약 3.7s/줄 | 2.5GB | 84.9 / 61.2 / 58.5 / 37.3°C | 0.11% |

- 이 실행은 E4B GPU를 재려 했으나, 선택된 모델이 `gemma-4-e2b-litert-npu`였습니다. E4B GPU는 다시 재야 합니다.
- **NPU가 CPU로 돈 원인 (10-8 조치가 틀렸음)**: litertlm 0.19.1 JNI는 `LiteRtDispatchQueryInterface`·`LiteRtCompilerPluginQueryInterface`(새 ABI)를 찾는데, `litert-npu-runtime-qualcomm:2.3.2`는 `LiteRtDispatchGetApi`·`LiteRtCreateCompilerPlugin`(예전 ABI)만 내보냅니다. 로그: `NPU accelerator could not be loaded and registered: kLiteRtStatusErrorNotFound`, `Could not load symbol LiteRtCompilerPluginQueryInterface` → `No compiler plugin found` → XNNPACK CPU. `2.4.1` AAR은 두 심볼 모두 새 ABI입니다. → **조치**: Qualcomm·MediaTek·Tensor NPU 런타임을 2.4.1로 올림(litertlm은 0.19.1 유지, 2.4.1 AAR은 전이 의존성 없음). Debug 빌드 통과, APK 62.6MB, 6개 디스패치·플러그인 모두 `…QueryInterface` 확인.
- **2.4.1 재측정(`litert-e2b-npu`)**: 컴파일러 플러그인 로드 성공(`Resolved plugin api`), NPU 가속기 등록 성공. QNN이 기기에서 그래프를 컴파일(`qnn_compiler_plugin … Composing graph qnn_partition_0`)하는 중 `:localai` RSS가 약 45초 만에 6.6GB까지 올라 **네이티브 메모리 부족으로 종료**(`Scudo ERROR: internal map failure (Out of memory)` → SIGABRT). 엔진 준비·번역 0줄. 기기 RAM 15.5GB(당시 가용 8.7GB), 온도 최대 CPU 63.6°C. 크래시 가드는 정상: `litert-accel.json`에 `npu:…NPU_Uncompiled… = failed`.
- **2차 재측정(`litert-e2b-npu-2`, 다른 앱 정리 후)**: 컴파일 성공, 엔진 준비 **52.4s**, 27줄 번역, 요청 평균 4.3s / 중앙 3.7s / p90 5.9s, **실효 4.25s/줄**. `:localai` RSS 최대 6.7GB(컴파일 중, 그 뒤 약 2.8GB 유지), 시스템 가용 메모리 최저 2.6GB, 메모리 매핑 최대 약 5,965개, 온도 최대 CPU 74.9 / NPU 51.2°C, UI jank 0.04%. 1차 종료는 실제 메모리 부족(앱 memcg 한도 없음, failcnt 0)으로 판단.
  - **하지만 본체는 NPU가 아님**: 메인 트랜스포머(decode 2022 ops, prefill 1072 ops)는 QNN이 1개 파티션으로 잡았으나 컴파일 실패(`0 compiler plugins were applied successfully`, `compiler_plugin.cc:578`; `DynamicUpdateSlice`×30, `EmbeddingLookup`×2 미지원) → **XNNPACK CPU로 실행**. NPU에서 도는 것은 보조 그래프(`decode_cache_update`·`decode_mask`·`decode_rope`·`prefill_*_128`)뿐.
  - **실패 원인(재분석)**: 미지원 연산(`DynamicUpdateSlice`·`EmbeddingLookup`)은 보조 그래프(`*_cache_update`) 쪽이라 정상입니다. 본체 실패 직전에 `scudo: Can't populate more pages for size class 29456 / 33296 / 65552`가 찍힙니다. Android의 네이티브 할당기 Scudo가 크기 등급별 전용 영역(65552는 가장 큰 등급)을 다 써서 malloc이 실패한 것으로, 1차의 `internal map failure → SIGABRT`와 같은 원인입니다. 즉 **QNN 컴파일러(`libQnnHtpPrepare.so`)가 기기 안에서 E2B 본체를 컴파일할 때 프로세스 할당기 한도를 넘습니다**(기기 전체 메모리 부족과는 별개). QNN 옵션에서 `EnableWeightSharing: false`라 decode·prefill이 가중치를 따로 들고 컴파일해 메모리를 더 쓰는 것으로 보이는데, 0.19.1 Kotlin API는 `Backend.NPU(nativeLibraryDir)`뿐이라 앱에서 바꿀 수 없습니다.
  - **우리 쪽 문제**: 연결(플러그인·디스패치·QNN 라이브러리 로드, 보조 그래프 NPU 실행)은 정상입니다. 다만 본체가 CPU로 떨어져도 엔진은 "준비됨"이 되어 `litert-accel.json`은 `good`, `runs.json`은 "Snapdragon Hexagon NPU · LiteRT-LM"으로 남습니다. 사용자에게는 NPU로 보이지만 실제로는 느린 CPU입니다.
  - **조치(CPU 떨어짐 감지)**: `LiteRtLmServer.CompileWatch`가 기기에서 컴파일하는 NPU 모델(`npuJit`, Rust `litert_steps`가 `npu_vendor_of_model`이 없을 때 true)을 불러오는 동안 자기 프로세스의 `litert` 로그(`logcat --pid`)를 읽어, `0 compiler plugins were applied successfully` 또는 `Failed to apply compiler plugins`가 나오면 엔진을 준비됨으로 두지 않고 실패(-110)로 끝냅니다. Rust는 기존 경로대로 `litert-accel.json`을 `failed`로, 메시지는 "NPU 컴파일에 실패해 모델 본체가 CPU에서 돌게 되어 중단했습니다 … GPU용 LiteRT-LM 모델을 써 주세요"로 보여 줍니다. 미리 컴파일된 모델(Tensor G5/G6 등)은 감지하지 않습니다. Rust `litert_steps` 테스트에 `npuJit` 값 검증 추가. 실기기(21:11) 재시도는 이번엔 컴파일 중 Scudo 메모리 고갈로 다시 크래시해(약 35초) 기존 크래시 처리(가드 `failed`, 번역 중단)로 끝났고, 감지 경로 자체는 아직 실기기에서 타지 않았습니다(21:13 재시도도 같은 크래시. 지금까지 4번 중 크래시 3번, CPU 대체 1번). 앱 권한 logcat이 자기 프로세스 로그를 읽는 것과 로그 문구가 정규식에 맞는 것은 확인.
  - 그래서 1차 CPU 실행(3.77s/줄)보다 오히려 느림. `cache/litert-cache`가 비어 있어 컴파일 결과가 저장되지 않고 **매번 52초·6.7GB 컴파일을 반복**.
- **결론**: LiteRT-LM 0.19.1 + QNN 2.52.0에서는 기기 내 JIT로 Gemma 4 E2B 본체를 NPU에 올릴 수 없습니다. 지금 `gemma-4-e2b-litert-npu` 프리셋은 "느린 CPU"이므로 Snapdragon LiteRT-LM 기본 가속은 GPU로 두고, NPU 프리셋은 숨기거나 실험용으로 표시하는 것을 검토합니다. NPU를 제대로 쓰려면 SM8750용 AOT `.litertlm`(PC에서 컴파일, HF에는 없음 10-3)이 필요합니다.
- 측정 라벨 `litert-e4b-gpu`는 실제로 E2B NPU 모델이 CPU로 돈 1차 실행입니다(이름 착오).

**E4B GPU (`litert-e4b-gpu-2`)**: `gemma-4-E4B-it.litertlm`, GPU(OpenCL, `gpu_environment … Created OpenCL device`).
- 27줄, 요청 평균 **1.52s** / 중앙 1.51s / p90 1.85s, **실효 2.21s/줄**(약 58초). E2B CPU(3.77s)보다 약 1.7배, E2B NPU 시도(4.25s)보다 약 1.9배 빠름.
- `:localai` RSS 최대 **1.4GB**(E2B CPU 2.5GB, NPU 시도 6.7GB보다 훨씬 적음), 시스템 가용 메모리 약 4.9~5.1GB 유지, LMK 0.
- **발열·끊김**: 약 1분 동안 GPU 최대 **93.0°C**, CPU 88.4°C, skin 39.5°C(thermal status 0). UI jank **2.48%**(다른 실행은 0.04~0.11%). 1화 전체(300~400줄, 약 10~15분 연속)에서는 스로틀링·재생 끊김 확인이 필요하고, `gpuSmooth`(줄 사이 쉬기)의 효과도 같이 봐야 합니다.
- 엔진 준비 시간은 기록 시작 전에 끝나 미측정. 번역 뒤 앱이 같은 모델로 `:localai`를 한 번 다시 시작함(20:58:57, 원인 미확인).
- **품질**(`litert-e4b-gpu-2/quality.txt`, 블랙 클로버 25줄): 생각 과정 누수 0줄, 가나 잔류 1줄(4%, `ヴァンジャンス` 그대로), 줄바꿈은 1줄 빼고 유지, 반말 톤 일관. 문제는 고유명사: 같은 이름이 줄마다 다르게 번역됨(`ヴァンジャンス` → 가나/`밴전스`, `クリフォト` → `크리프토`/`크리포토`), `カンデロ` → `캔들`(오역), `ヤミ` → `스케히로`(캐릭터 사전의 이름 쪽 사용).
- **측정 한계**: 세 실행 모두 번역이 25~32줄 묶음 하나뿐이라 1화 전체 완료 시간·장시간 발열은 아직 없습니다.

**llama.cpp E4B Hexagon NPU (`llama-e4b-hexagon`)**: `gemma-4-E4B_q4_0-it.gguf`(5.15GB), 가속 자동 → Hexagon NPU v79, 43/43 레이어(HTP0 1173MiB), 동시 요청 2개.
- **1화 전체**(블랙 클로버, VTT 큐 319개, 0:02~23:46): 요청 314건, 첫~마지막 응답 약 **237초 → 실효 약 0.75s/줄**. 서버 준비 약 7.6초(시작 21:17:50).
- 요청당 평균 1.44s / 중앙 1.39s / p90 2.23s, prompt eval 평균 346ms, 생성 평균 10.9토큰, decode 약 9.2 tok/s(슬롯당).
- `:localai` RSS 최대 **1.1GB**, LMK 0. 온도 최대 CPU 77.9 / GPU 69.0 / NPU 77.5 / skin 40.4°C, thermal status 0. UI jank 0.27%.
- **품질**(`llama-e4b-hexagon/quality.txt`): 가나 잔류 0, 생각 누수 0, 한글 없는 줄은 음악 기호(`♪～`) 4개뿐. 문제: 고유명사 흔들림(`クリフォト` → 클리포토/클로포토, 칠흑의 삼극성/다크 트라이어드 혼용, `カンデロ` → 캔델라), 문장 뜻 오류 1건(014~015: 야미·반장스가 납치됐는데 "단장 스케히로가 반장 로로페티카를 납치당해"), 두 줄을 한 줄로 합친 경우 일부(021·024).
- **비교**: 같은 E4B인데 LiteRT-LM GPU(실효 2.21s/줄, 한 번에 1개 요청)보다 약 3배 빠르고, 발열(GPU 93°C → NPU 77.5°C)·화면 끊김(2.48% → 0.27%)도 낮습니다. 

**llama.cpp E4B OpenCL GPU (`llama-e4b-opencl`)**: 같은 GGUF, 가속 GPU → `QUALCOMM Adreno · OpenCL`, 43/43 레이어(CPU 버퍼 2730MiB + OpenCL 2696MiB), `gpuSmooth` 켜짐이라 한 번에 1개 요청 + 줄 사이 쉼.
- 1화 전체(큐 319개): 요청 315건, 첫~마지막 응답 약 **459초 → 실효 약 1.46s/줄**. 서버 준비 약 **52초**(Hexagon 7.6초).
- 요청당 평균 0.97s / 중앙 0.92s / p90 1.42s, decode 약 15.5 tok/s(Hexagon 9.2). 요청 하나는 더 빠르지만 1개씩 + 쉼이라 전체는 Hexagon(2개 동시)의 약 2배 걸림.
- `:localai` RSS 최대 **3.1GB**(Hexagon 1.1GB). 온도 최대 CPU 88.0 / **GPU 94.2** / skin **46.6** / 배터리 43.4°C(thermal status 0), GPU 평균 77.1°C, 후반 1/3은 83.2°C로 계속 오름(Hexagon GPU 평균 61°C, skin 40.4°C). UI jank 0.41%.
- 품질: 가나 잔류 0, 생각 누수 0, Hexagon과 같은 줄 183/319(57%). 수준은 비슷하고 원문 줄바꿈은 조금 더 잘 지킴. 고유명사 흔들림은 같음(벤전스/밴잔스, 클리포토/클로포토).

**5단계 비교 요약 (SM8750, 블랙 클로버 1화)**

| 조합 | 실효 s/줄 | 준비 | 최대 RSS | 최고 온도 | jank | 비고 |
|---|---|---|---|---|---|---|
| llama.cpp E4B Hexagon NPU | **0.75** | 7.6s | 1.1GB | NPU 77.5 / skin 40.4 | 0.27% | 1화 전체 약 4분 |
| llama.cpp E4B OpenCL GPU | 1.46 | 52s | 3.1GB | GPU 94.2 / skin 46.6 | 0.41% | 1화 전체 약 7.6분 |
| LiteRT-LM E4B GPU | 2.21 | 미측정 | 1.4GB | GPU 93.0 / skin 39.5 | 2.48% | 27줄만 |
| LiteRT-LM E2B CPU(NPU 모델이 CPU로) | 3.77 | 3.0s | 2.5GB | CPU 84.9 | 0.11% | 32줄만 |
| LiteRT-LM E2B NPU 시도 | 4.25 또는 크래시 | 52s | 6.7GB | CPU 74.9 | 0.04% | 4번 중 3번 크래시 |

- **결과 기반 결정(제안)**: Snapdragon 8 Elite에서는 **llama.cpp + Hexagon NPU를 기본으로 유지**합니다(가장 빠르고 시원하고 메모리도 적음). LiteRT-LM은 이 기기에서 기본 모델로 승격할 근거가 없습니다(GPU는 llama.cpp Hexagon보다 약 3배 느리고 뜨거움, NPU는 기기 내 컴파일 불가). LiteRT-LM은 Hexagon이 없는 기기(Exynos·Tensor·MediaTek 등)의 GPU/NPU 대안으로 둡니다.
- **LiteRT-LM이 느리고 뜨거운 이유**: (1) 줄마다 `Conversation`을 새로 만들어 약 700토큰 프롬프트를 매번 처음부터 계산(prefill). llama.cpp는 앞부분 KV 캐시를 재사용해 줄당 **평균 약 45토큰**만 계산(Hexagon 314건·OpenCL 315건 로그 기준) → LiteRT는 프롬프트 계산이 약 15배. 10-8의 "Conversation 재생성 비용은 KV 캐시 지우기 정도" 판단은 틀림. (2) 엔진이 한 번에 1개 요청 + GPU라 `gpuSmooth` 쉼(요청 1.52s → 실효 2.21s). (3) GPU 자체 발열(같은 모델 llama.cpp OpenCL도 GPU 94°C).
- **공통 프롬프트 재사용 조사(0.19.1 Kotlin API)**:
  - Rust `request()`의 gemma 프롬프트는 system 메시지(번역 규칙·등장인물·사용자 규칙·"한국어만 답하기", 1화 동안 고정)와 user 메시지(이 줄의 용어·앞 2줄·번역할 줄, 줄마다 다름)로 나뉩니다. 약 700토큰 중 대부분이 system.
  - `Conversation.clone()`: KDoc "Clones the current conversation into a new [Conversation] instance sharing the current history, KV cache state, and configuration." `Session.clone()`도 KV 캐시 공유.
  - `ConversationConfig.prefillPrefaceOnInit`(기본 false): 만들 때 system·initialMessages를 미리 계산.
  - `sendMessage(…, maxOutputToken: Int?, …)`: 호출마다 최대 출력 토큰을 바꿀 수 있음(지금은 대화 설정 `maxOutputToken`으로 줄마다 줌).
  - **구현안**: `LiteRtLmServer.complete()`에서 (system 문자열, 샘플러 설정, extraContext)가 같으면 `prefillPrefaceOnInit = true`로 만든 기준 대화를 하나 두고, 줄마다 `base.clone()` → `sendMessage(user, extra, maxOutputToken = 줄별 값)` → 복제본 닫기. 키가 바뀌면 기준 대화를 새로 만들고, 엔진 종료 시 닫음. 기대: 줄당 계산 프롬프트 약 700 → 수십 토큰(llama.cpp와 비슷).
  - **미확인**: GPU(ML Drift)·NPU 백엔드에서 `clone()`이 되는지와 복제(KV 캐시 복사) 비용, `enable_thinking` 같은 extraContext를 기준 대화 설정에 넣어도 출력이 같은지. 실기기에서 줄당 시간·출력 동일성을 비교해야 합니다.
- **clone 재사용 실측 (`litert-e4b-gpu-clone`, E4B GPU, 32줄)**: `clone()`은 GPU에서 오류 없이 동작했지만 **오히려 느려짐**. 줄 사이 실제 간격 **4.83s**(이전 2.21s), 서버 기준 줄당 평균 7.5s(요청 2개가 잠금을 기다린 시간 포함). 기준 대화 미리 계산(`preface prefilled`)은 **790ms**뿐이라, 이전에도 줄마다 700토큰을 다시 계산하는 비용은 1초 미만이었음 → 앞의 "15배" 원인 분석은 과대평가. 복제마다 2048토큰 크기 KV 캐시 전체를 복사하는 비용이 더 큰 것으로 보임(GPU 최고 64°C·CPU 82°C로 GPU는 덜 쓰고 CPU가 일함, jank 0.13%, RSS 1.8GB). 결론: GPU에서는 clone 재사용을 쓰지 않음 → 코드를 줄마다 새 Conversation을 만드는 원래 방식으로 되돌림(위 "구현안"은 폐기).
- 품질 과제(엔진 무관): 고유명사 일관성(같은 이름이 줄마다 다름), 줄바꿈 합침. 프롬프트·용어 사전 쪽에서 다룰 문제.
- 측정 중 정리: OpenCL 측정 전에 Hexagon 번역 캐시(`subtitles/translated/bc26369982f107d54680.vtt`)를 기기의 `subtitles/translated-bak/`로 옮겼고, 지금 `translated/`의 같은 이름 파일은 OpenCL 결과입니다. PC 사본은 `PLAN/bench/llama-e4b-*/translated.vtt`.

### 10-10. Exynos NPU 조사 (2026-12-09)

- **현재 상태**: 감지(`exynosEnn`·`samsungDispatch`·`exynosNpu`)와 실행 단계(`"samsung"`)는 구현돼 있지만 `libLiteRtDispatch_Samsung.so`가 APK에 없어 `exynosNpu`가 항상 꺼져 있음. 엑시노스는 지금 Vulkan GPU(Xclipse)만 사용.
- **Samsung 디스패치 라이브러리**:
  - Google Maven에 Samsung용 NPU 런타임 없음(2.4.1 기준 google-tensor·mediatek·qualcomm·intel-openvino만). LiteRT NPU 문서도 "Samsung Exynos AI LiteCore는 미리 빌드된 NPU 런타임이 없고 소스는 `litert/vendors/samsung`"이라고 명시.
  - LiteRT v2.4.1에 소스 있음. Bazel 타깃 `//litert/vendors/samsung/dispatch:dispatch_api_so`(`--config=android_arm64`) → `libLiteRtDispatch_Samsung.so`.
  - 디스패치는 Samsung SDK 헤더가 필요 없음: `enn_manager.cc`가 기기의 `libenn_public_api_cpp.so`를 실행 중에 로드(`EnnInitialize`·`EnnExecuteModel` 등). 의존성은 LiteRT 내부 + absl뿐. (Samsung AI LiteCore SDK는 PC에서 모델을 AOT 컴파일하는 컴파일러 플러그인 쪽에만 필요.)
  - 빌드 환경: 공식 Ubuntu 22.04 + Bazel 7.4.1 + NDK(또는 LiteRT `docker_build`). CMake 경로는 Samsung 벤더 전체가 `LITERT_ENABLE_SAMSUNG`(LiteCore 헤더 필요)에 묶여 있어 디스패치만 따로 빌드 불가. 이 PC에는 WSL·Docker·Bazel이 없음.
  - 우리 앱은 LiteRT-LM 0.19.1 + NPU 런타임 2.4.1 → 같은 v2.4.1 태그로 빌드하면 C ABI(`LiteRtDispatchQueryInterface`)가 맞음.
- **모델**:
  - 공식 `litert-community`에는 Exynos용 Gemma 4 없음(E2B 커밋 기록에도 없음). Samsung 컴파일러는 PC에서 AOT 컴파일 전용이라 `NPU_Uncompiled`를 기기에서 컴파일하는 길도 없음.
  - 개인이 올린 `redenbacher/gemma-4-e2b-it-litert-exynos2500`: `gemma-4-E2B-it_E9955.litertlm`(2.4GB, Apache-2.0). Exynos 2500(E9955) 전용, 텍스트만, Context 4096. LiteRT 2.4.1 Samsung 플러그인 + AI LiteCore 1.3.0으로 AOT 컴파일(플러그인·그래프를 손봄). 카드 기준 "LiteRT-LM 0.20.1 + Backend.NPU"로 실행, Galaxy Z Flip7에서 초당 약 20조각 생성·로드 2.6초(카드 자체도 미검증 수치). 개인 배포 모델이라 신뢰·유지보수는 보장 없음.
  - 앱 쪽 주의: 파일 이름 `…_E9955`는 `local::npu_model`/`npu_vendor_of_model` 정규식(`exynos|samsung`)에 안 걸림 → 이 모델을 쓰려면 `_e99\d\d` 같은 패턴 추가 필요. 0.19.1에서 돌아가는지도 미확인.
- **하려면 필요한 일**: (1) WSL2(또는 Docker) + Bazel 7.4.1로 v2.4.1 디스패치 빌드 → `jniLibs/arm64-v8a/`에 번들, (2) E9955 모델 파일 이름 인식 추가, (3) Exynos 2500 실기기 검증. Exynos 2400·2600은 해당 모델 없음.

### 10-11. SM8750 AOT 컴파일 E2B NPU 실측 (2026-12-09, `litert-e2b-sm8750`)

- 모델: `gemma-4-E2B-it_qualcomm_sm8750.litertlm`(2.72GB). `litert-community/gemma-4-E4B-it-litert-lm` 리비전 `7a65ee7`에 잘못 올라갔다 3분 만에 지워진 파일(E2B 저장소의 SM8750/SM8850 파일도 같은 날 이유 표기 없이 모두 삭제). 앱 "파일 추가"로 등록 → 경로가 `cache/picked/`(캐시라 저장 공간 부족 시 지워질 수 있음).
- 동작: 앱이 `vendor=qualcomm`(AOT)로 인식 → 기기 내 컴파일 없음(`model is pre-compiled. Plugins won't be applied`), QNN 2.52 런타임 + `libLiteRtDispatch_Qualcomm.so` DispatchDelegate로 HTP 실행. 10-9의 Scudo 크래시 경로를 완전히 피함.
- 속도: 엔진 준비 **4.3s**, 요청 367건 116.4s → **실효 0.32s/줄**(서버 기준 평균 316ms·중앙 285ms·p90 463ms). llama.cpp E4B Hexagon(0.75s)의 약 2.3배.
- 장치: `:localai` RSS 최대 1.5GB, 최고 NPU 82.6 / CPU 87.6 / GPU 72.1 / skin 37.8 / 배터리 35.7°C, thermal status 0, jank 0.16%. 실행 시간이 2분 남짓이라 4분짜리 Hexagon 측정과 발열은 직접 비교 어려움.
- 품질(약사의 혼잣말 1화, 큐 380 — 블랙 클로버가 아니라 Hexagon과 직접 비교 불가):
  - 가나 잔류 12줄, 일본어 그대로 3줄(`あんまり おいしくない これ` 등).
  - **화자 괄호 환각**: 등장하지 않는 `(소타)`가 46줄. E2B용 시스템 프롬프트 예시(`（創太） → (소타)`, `（ため息） → (한숨)`)를 그대로 따라 붙임. `(한숨)` 9줄도 상당수 의심.
  - 결론: 속도는 최고지만 E2B + 지금 프롬프트로는 품질이 부족. 프롬프트 예시를 실제 이름이 아닌 형식 설명으로 바꾸고 같은 화(블랙 클로버 1화)로 다시 비교해야 함.
- **E2B 전용 프롬프트 재측정 (`litert-e2b-sm8750-2`)**: `GEMMA_4_E2B_TRANSLATION_RULES`(이름 예시 없는 짧은 규칙 6개, 원문에 괄호가 없으면 괄호를 만들지 말 것)를 추가하고 `gemma_4_rules()`로 E2B 모델에 연결, 캐시 태그 `+gemma4-e2b-1`.
  - 블랙 클로버 1화(319큐)와 다음 화(302큐)를 함께 번역: 요청 635건 199.5s → **실효 0.31s/줄**(두 화가 한 엔진을 번갈아 써서 요청당 평균 610ms). 준비 4.8s, RSS 1.5GB, 최고 NPU 76.8 / CPU 79.5 / skin 39.4°C, jank 0.18%.
  - 품질(1화, Hexagon E4B와 비교): 괄호로 시작하는 줄 1(Hexagon 3) → **화자 괄호 환각 해결**. 가나 잔류 9줄(Hexagon 0), 일본어 그대로 3줄. Hexagon과 같은 줄 48/319(15%). 뜻 오류가 E4B보다 많음(`납치당해 버려`→`데려가져 버려져`, `魔法帝`→`마법 제국`/`마법 여제`, 4번째 줄 "마법이 전부인" 누락), 고유명사 흔들림(`반장스`/`반자ンス`, `칸데로`, `크리포토`).
  - 결론: E2B NPU는 Hexagon E4B보다 약 2.4배 빠르고 덜 뜨겁지만 번역 품질은 한 단계 낮음. 품질 우선이면 Hexagon E4B, 속도 우선(긴 시즌 일괄 번역 등)이면 E2B NPU. 가나 잔류 줄은 재요청 등 후처리로 줄일 여지 있음.
