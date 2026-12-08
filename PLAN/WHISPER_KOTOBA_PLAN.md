# Android Whisper → Kotoba-Whisper 업그레이드 계획

## 0. 현재 상태 (출발점)

Android는 **이미 whisper.cpp v1.9.6 기반**입니다. 이번 작업의 핵심은 엔진 교체가 아니라 **Kotoba-Whisper(일본어 특화) ggml 모델 추가 + 인식 옵션 조정**입니다.

| 층 | 파일 | 현재 |
|---|---|---|
| Rust | `rust/src/ipc/whisper.rs` | `MODELS` = Tiny·Base, 기본 base, 주소 = `ggerganov/whisper.cpp` 고정(`LILAC_WHISPER_MODELS`로 덮어쓰기) |
| Kotlin | `WhisperService.kt`, `WhisperNative.kt` | MediaCodec → 16kHz 모노, 18~30초 사이 조용한 곳에서 컷, 무음 조각 건너뜀, 1분 뒤 모델 해제 |
| C++ | `app/src/main/cpp/whisper_jni.cpp` | CPU 전용(`use_gpu=false`), greedy, `ja`, 온도 0, `no_context` |
| 빌드 | `app/src/main/cpp/CMakeLists.txt` | arm64-v8a, `armv8.2-a+dotprod+fp16`, OpenMP 끔, ggml 정적 |

결과 캐시는 `subtitles/whisper/<키>.<모델id>.vtt`라서 새 모델 결과가 기존 결과와 섞이지 않습니다.

## 1. 최종 모델 구성 (HF 확인, 2026-12-08)

**Tiny는 삭제하고 아래 3개만 남깁니다.**

| id | 표시 이름 | 파일 | 크기 | SHA-256 | 받는 곳 |
|---|---|---|---|---|---|
| `base` (기본) | Base | `ggml-base.bin` | 147,951,465 B | — | `ggerganov/whisper.cpp` (기존) |
| `kotoba-v2.2-q8` | Kotoba v2.2 Q8_0 | `ggml-kotoba-v2.2-q8_0.bin` | 818,305,955 B | `c4071b2f8f0129d463c6c7fd2e72c82f7276f9882a8f9cd9474e0c2b699100c4` | `Pomni/kotoba-whisper-v2.2-ggml-allquants` |
| `kotoba-v2.2-q5` | Kotoba v2.2 Q5_0 | `ggml-kotoba-v2.2-q5_0.bin` | 537,819,875 B | `4a3b92192b5d3578ff854a5876213e2e27af0c2d357492c2d14271e82c303658` | `Pomni/kotoba-whisper-v2.2-ggml-allquants` |

- 주소: `https://huggingface.co/Pomni/kotoba-whisper-v2.2-ggml-allquants/resolve/main/<파일>` (Apache-2.0)
- Q8_0: Q5_0보다 원본(f16)에 더 가까운 정확도, 용량·메모리 약 1.5배. 폰 CPU에서 속도는 비슷하거나 약간 느림 → 4단계에서 확인.
- 같은 저장소의 f16·f32·q2~q6 다른 양자화는 넣지 않음.
- 다운로드 후 **SHA-256 검사**를 넣어 다른 파일이면 거부(제3자 저장소라 변조·교체 대비).

### 참고: v2.2 = v2.0과 같은 가중치
이 저장소 파일의 SHA-256이 공식 `kotoba-tech/kotoba-whisper-v2.0-ggml`의 Q5_0·f16과 **완전히 같습니다**(Q8_0도 다른 v2.0 저장소 파일과 동일). Kotoba v2.2는 음성 인식 모델은 v2.0 그대로이고, 화자 구분·문장부호 추가는 Python 파이프라인에만 있는 기능이라 whisper.cpp에서는 쓸 수 없습니다. 따라서 **문장부호 부족 문제는 그대로** 남습니다(4단계에서 확인).

- 구조: large-v3 인코더(32층, 128 mel) + 디코더 2층. Apache-2.0.
- 장점: 일본 TV 방송(ReazonSpeech)으로 학습 → 애니 대사·고유명사 정확도 향상 기대. Tiny·Base보다 헛말 감소 기대.
- 주의
  - **인코더가 large-v3 그대로**라 폰 CPU에서는 Base보다 훨씬 느림(재생 속도보다 느릴 가능성 큼).
  - 메모리: 모델 Q5_0 약 540MB · Q8_0 약 820MB + 작업 메모리 수백 MB.
  - 문장부호(。、)가 적게 나옴.
  - 공식 README: whisper.cpp 방식(긴 음성을 순서대로)보다 15초 단위 처리가 더 좋았다고 언급 → 조각 길이 검증 필요.

## 2. 작업 단계

### 1단계 — 모델별 다운로드 주소 (Rust)
- `whisper.rs` `Model`에 `url`·`sha256` 필드 추가. Base는 기존 주소, Kotoba는 1절 주소.
- `LILAC_WHISPER_MODELS` 덮어쓰기는 PC 시험용으로 유지(설정 시 모든 모델을 그 주소 + 파일명으로).
- `MODELS` = Base, Kotoba Q8_0, Kotoba Q5_0 **3개**(Tiny 삭제).
  - Q8_0 `note`: "가장 정확 · 메모리 많이 씀, 고사양 폰 전용"
  - Q5_0 `note`: "일본어 특화 · Q8_0보다 가벼움, 느림"
- 다운로드 완료 시 SHA-256 검사(불일치 → 파일 삭제 후 오류).
- 기본 모델은 base 유지.
- **기존 Tiny 사용자 처리:** 설정이 `tiny`면 기존 로직대로 base로 바뀜(목록에 없는 id → 기본값). 남은 `ggml-tiny.bin`은 모델 폴더 정리 시 삭제(또는 그대로 두고 용량 안내).

### 2단계 — JNI 점검·조정 (C++)
- 128 mel(large-v3 계열) 모델 로딩 확인 — v1.9.6 지원.
- `flash_attn`: v1.9.6 기본값이 이미 `true` → JNI 변경 없음. (완료)
- 스레드 수: `min(4, 코어 수)` 유지(작은 코어까지 쓰면 오히려 느려짐). 4단계 측정에서 재검토.
- 메모리 확인: 로딩 전 `/proc/meminfo` MemAvailable이 모델 크기 + 300MB보다 적으면 앱이 죽기 전에 안내 오류. 로딩 실패 문구도 메모리·손상 둘 다 안내. (완료, `WhisperService.kt`)

### 3단계 — 조각 길이 (Kotlin)
- Rust `MODELS`에 모델별 최대 조각 길이 `piece` 추가(Base 30초, Kotoba 15초) → `/whisper/start` 요청에 `piece`로 넘김. (완료)
- `WhisperService.kt`: `piece`(5~30초로 제한, 없으면 30) 기준으로 60%~100% 구간의 가장 조용한 곳에서 끊음 → Kotoba는 9~15초. (완료)
- 4단계 측정에서 30초보다 나쁘면 Kotoba의 `piece` 값만 30으로 되돌림.

### 4단계 — 실기기 측정
- 같은 5분 구간으로 Base vs Kotoba Q5_0 vs Q8_0 비교: 처리 시간(재생 대비 배속), 최대 메모리, 발열, 오인식·헛말 수.
- 조각 길이 30초 vs 15초 비교.
- 헛말 필터(`MADE_UP` 등)에 Kotoba 특유 헛말이 있으면 추가.
- 문장부호 부족이 번역 줄 나눔에 미치는 영향 확인.
- 결과에 따라 결정: (a) 그대로 노출, (b) "실험적" 표시로 노출, (c) 고사양 기기(RAM 기준)에만 노출.

### 5단계 — UI·문서
- 설정 > 자막 > Whisper AI 자막 모델 목록은 `MODELS`를 그대로 그리므로 문구·용량 표시만 확인.
- `RUST_PORT_GUIDE.md` 번역 3-4 절 갱신(“Tiny·Base만” → Kotoba 추가).

### 6단계 — GPU·NPU 가속 준비 (빌드 구조)
현재: whisper.cpp는 **자체 ggml을 CPU 백엔드만 남겨 정적으로** 넣고(`whisper-src/.../ggml/src`에 `ggml-cpu`만 있음), `use_gpu = false`. llama.cpp 쪽은 미리 빌드된 `libggml-opencl.so`·`libggml-vulkan.so`·`libggml-hexagon.so`(+ `assets/hexagon/libggml-htp-v73~v85.so`)를 이미 APK에 싣고 있음.

두 가지 길 중 하나를 고름(먼저 A안 빌드 시험 후 결정):
- **A안 (권장): llama와 ggml 공유** — whisper를 `WHISPER_USE_SYSTEM_GGML`로 빌드해 APK에 이미 있는 `libggml*.so`에 연결. APK 크기 증가 거의 없음, OpenCL·Vulkan·Hexagon을 한 번에 얻음, `oclpxy`(OpenCL 안전 프록시)도 그대로 씀.
  - 조건: whisper.cpp 1.9.6과 llama 쪽 ggml 버전의 API가 맞아야 함 → 안 맞으면 whisper.cpp를 llama의 ggml과 같은 시점 버전으로 올림.
  - 지금은 `whisper_jni.map`으로 ggml을 일부러 숨겨 분리한 구조라, 이를 풀었을 때 llama와 whisper가 **동시에** 같은 백엔드를 쓰는 경우(번역 + 인식) 충돌이 없는지 확인.
- **B안: whisper 전용 ggml에 백엔드 추가** — whisper.cpp 1.9.6 소스에서 `ggml-vulkan`/`ggml-opencl`을 되살려 정적으로 넣음. llama와 독립이지만 APK 증가, Vulkan 셰이더 빌드(NDK `glslc`) 필요. Hexagon은 Hexagon SDK 빌드가 따로 필요해 사실상 A안에서만 현실적.

#### 6단계 조사 결과 (2026-12-08)
- **llama 쪽 ggml:** 모두 llama.cpp **b12952**(ggml 1.1.1). `libggml-base/opencl/hexagon/rpc`는 공식 Snapdragon 배포본, `libggml-cpu/vulkan`은 `.cache/llama-vulkan-build`에서 직접 빌드. 소스·헤더는 `.cache/llama-vulkan-build/llama.cpp-b12952/ggml/include`.
- **whisper.cpp 1.9.6:** ggml 1.0.0 포함. `ggml.h`가 275줄 달라 **바이너리 호환은 안 됨**. 그러나 `src/whisper.cpp`와 `whisper_jni.cpp`를 b12952 헤더로 **컴파일하면 오류 없음**(`WHISPER_VERSION` 매크로만 지정) → A안 가능.
- **백엔드 연결 방식:** `libggml.so`가 `libggml-cpu`·`opencl`·`hexagon`·`rpc`를 NEEDED로 직접 연결(등록 고정), Vulkan만 `ggml_backend_load()`로 나중에 불러옴(llama도 `LILAC_LOAD_VULKAN=1`일 때만).
- **llama와의 관계:** llama-server는 별도 프로세스(`LocalAiService`, `:localai`)에서 돌아 ggml 등록이 whisper(메인 프로세스)와 섞이지 않음. 다만 ggml은 장치를 처음 나열할 때 환경 변수를 한 번만 읽으므로, whisper도 불러오기 전에 Hexagon·OpenCL 환경 변수를 설정해야 함.

#### 6단계 구현 (A안, 2026-12-08 완료)
- `whisper-src/ggml-b12952/include`: llama.cpp b12952 ggml 헤더 복사본.
- `libwhisperimpl.so` (`whisper_impl.cpp` + `whisper.cpp` + aneforge): llama의 `libggml.so`·`libggml-base.so`에 연결, `lw_init/lw_transcribe/lw_abort/lw_free`만 내보냄. 장치는 이름(`HTP0`, `GPUOpenCL`, `Vulkan0`, `cpu`)으로 받아 whisper의 GPU 번호로 바꿈(Hexagon·OpenCL 모두 GPU 종류로 등록). Vulkan은 `ggml_backend_load`로 불러옴.
- `libwhisperjni.so`: ggml 없음. 첫 `init` 때 환경 변수 설정 → `dlopen(libwhisperimpl.so)`, 세션이 0개가 되면 `dlclose`.
- Rust `accel()`: llama와 같은 하드웨어 조사(`local::probe`)로 장치 순서(`HTP0` → `GPUOpenCL` 또는 `Vulkan0` → `cpu`)와 환경 변수(`GGML_HEXAGON_*`, `ADSP/CDSP_LIBRARY_PATH`, `GGML_OPENCL_KERNEL_CACHE_DIR`, `LILAC_NATIVE_LIB_DIR`)를 `/whisper/start`에 넘김.
- Kotlin: 장치를 차례로 시도, 불러오기·조각 인식 실패 장치는 앱 실행 중 제외하고 다음 장치로 그 조각을 다시 인식. debug 로그에 사용 장치 표시.
- **1차 기기 시험 (Kotoba Q8_0, Snapdragon 8 Elite):** HTP0으로 불러오다 앱 강제 종료 — `pre-allocated tensor ((view) (copy of )) in a buffer (HTP0) that cannot run the operation (CPY)`. whisper.cpp가 KV 캐시를 첫 백엔드(HTP0) 버퍼에 두는데 Hexagon은 그 캐시에 쓰는 CPY를 지원하지 않음.
  - 대응 1: `ggml_set_abort_callback`으로 중단 문구를 로그에 남김. `whisper/accel.json`의 "시도 중" 표시로 강제 종료된 장치(장치:모델 단위)는 다음 실행부터 건너뜀(동작 확인).
  - 대응 2: `whisper-src/.../src/whisper.cpp`에 `whisper_kv_cache_backend()` 추가(LilacAnime 패치) — KV 캐시를 CPY를 지원하는 첫 백엔드에 둠(Hexagon이면 CPU).
  - 2차 시험: 같은 오류 — Hexagon의 CPY 지원은 텐서 크기에 따라 달라 32칸 시험으로는 "지원"으로 판정됨. 실제 크기(n_text_state × 1행, × n_audio_ctx행)로 확인하도록 수정.
- **3차 시험 — Hexagon NPU 성공 (Kotoba v2.2 Q8_0, Snapdragon 8 Elite / OnePlus OPD2415, debug 빌드):**
  - 모델 불러오기 0.75초, 메모리(RSS) 730~860MB, 강제 종료·오류 0건, `accel.json`에 `HTP0:...q8_0` 정상 기록.
  - 조각 239개(9~15초), 음성 2,860초를 계산 202초에 처리 → **평균 14.1배속**(조각당 0.6~1.5초).
  - 참고: 같은 기기 CPU(4스레드, Q5_0)는 15초 조각 하나가 4분 넘게 끝나지 않음 → CPU 경로는 별도 원인 확인 필요.
  - 인식 품질(블랙 클로버): 대사·인명 대부분 정확(アスタ, ダンテ, ランギルス 등). 틀린 예: 魔法帝→魔法廷, 冥府→迷府/名婦/明婦, 降臨→後輪, アンチ魔法→アンチマホウ. 오프닝 가사도 받아 적음. 음악 구간에 "ごめん" 반복 헛말(반복 거르기로 1줄만 남음).
#### 7단계 구현 (2026-12-08)
- 실패 장치 기억·"시도 중" 표시: `whisper/accel.json` (`failed`/`good`/`trying`, "장치:모델 파일" 단위) — 6단계 시험 중 구현·확인.
- 설정 > 자막 > Whisper AI 자막 > **가속 방식**: 자동(NPU → GPU → CPU) / Snapdragon Hexagon NPU / GPU(Adreno OpenCL 또는 Vulkan) / CPU만. 이 폰에 있는 것만 표시, 고른 모델에서 실패한 장치는 "(이 모델에서 실패)" 표시. `settings.json`의 `accel`, IPC `whisper:accel`.
- 상태 `engine`: 마지막으로 쓴 장치(예: "Snapdragon Hexagon NPU(whisper.cpp)"). 장치를 고르지 않아도 환경 변수는 폰에 있는 모든 장치 것을 넘김(ggml은 처음 불러올 때 한 번만 읽음).
- 모델 안내 문구를 Android 모델(Base·Kotoba Q8_0/Q5_0)에 맞게 바꿈.
- release APK 42.1MB(이전 42.4MB — whisper 전용 정적 ggml이 빠짐).
- **CPU 측정(1차, Kotoba Q5_0, Snapdragon 8 Elite, 4스레드):** 모델 불러오기 0.54초, 메모리 약 1.2GB. 그러나 **15초 조각 하나가 4분 이상 끝나지 않음**(4코어 100%). whisper는 조각 길이와 관계없이 항상 30초 창을 인코딩하므로 15초 조각은 인코딩 비용이 2배. 온도 재시도(`temperature_inc` 기본 0.2, 최대 5회)가 겹쳤을 가능성도 있어 확인 필요.

### 7단계 — 백엔드별 연결 (JNI·Kotlin·Rust)
- JNI `init(model, accel)`: `use_gpu = true` + `gpu_device`로 원하는 ggml 장치를 고름. 쓰지 못하는 연산은 ggml 스케줄러가 CPU로 넘김.
- **GPU — OpenCL(Adreno 우선):** Qualcomm이 Adreno용으로 다듬은 백엔드, llama에서 이미 쓰는 경로.
- **GPU — Vulkan(Mali·기타):** 기기별 드라이버 품질 편차가 커서 자동 판정·대체 필요.
- **NPU — Hexagon(Snapdragon 8 Gen 2 이상, HTP v73+):** 행렬곱 위주 오프로드, 지원 양자화 형식이 제한적 → **Q8_0이 유리**, Q5_0은 CPU로 넘어갈 수 있음(확인 필요). htp 라이브러리 로딩은 llama 방식(`assets/hexagon` → 앱 폴더, `ADSP_LIBRARY_PATH`)을 재사용.
- 인코더(무거운 부분)만 가속하고 디코더(2층)는 CPU로 두는 구성도 비교.
- 설정: `whisper/settings.json`에 `accel: "auto" | "cpu" | "gpu" | "npu"`, 상태 `engine` 문구(예: "Adreno GPU(OpenCL)", "Hexagon NPU") 표시. PC의 CUDA → CPU 대체처럼:
  - `auto`: NPU → GPU → CPU 순서로 시도, 초기화 실패나 첫 조각 실패 시 다음 단계로 내려가고 기기별 결과를 기억.
  - 드라이버가 앱을 죽이는 경우 대비: 가속 시작 전에 "시도 중" 표시를 저장, 다음 실행 때 남아 있으면 그 가속을 끔.
- 첫 실행 때 짧은 조각으로 CPU 결과와 크게 다르지 않은지(가속 백엔드 버그) 비교하는 검사 검토.

### 8단계 — 가속 측정
- 기기 최소 2종(Snapdragon 8 Gen 2 이상 / Mali 계열) × (CPU·OpenCL·Vulkan·Hexagon) × (Base·Q5_0·Q8_0)으로 4단계와 같은 5분 구간 측정: 배속, 메모리, 발열·배터리, 인식 결과 차이.
- 재생 중(영상 디코딩 + 번역 llama 동시 실행) GPU·NPU 경합 확인.
- 결과로 `auto` 순서와 기기별 기본값 결정.

## 3. 수정 대상 파일

- `rust/src/ipc/whisper.rs` (MODELS, 주소)
- `app/src/main/cpp/whisper_jni.cpp` (가속 장치 선택)
- `app/src/main/cpp/CMakeLists.txt`, `whisper_jni.map` (ggml 공유 또는 백엔드 추가)
- `app/src/main/java/com/lilac/anime/android/WhisperService.kt` (메모리 확인, 조각 길이, 가속 대체·기억)
- `../RUST_PORT_GUIDE.md`

## 4. 검증

- PC: 가짜 브리지·모델 서버로 Rust만 시험 — Kotoba 목록 표시, 다운로드·`.part` 이어받기, 선택·저장, 모델별 캐시 분리.
- 폰: `build-apk.bat` 후 실제 영상으로 4단계 측정.

## 5. 범위 밖

- Qualcomm QNN/AI Hub용 Whisper(미리 변환된 모델) — Kotoba 변환본이 없어 제외.
- f16·q4_0 모델, bilingual 모델, Tiny.

## 6. 위험 요소

| 위험 | 대응 |
|---|---|
| 재생보다 느림 | 기본 base 유지, "실험적"/고사양 전용 표시 |
| 메모리 부족으로 앱 종료 | 로딩 실패 처리 확인, RAM 기준 노출 제한 검토 |
| 긴 조각에서 품질 저하 | 3단계 15초 컷 비교 |
| 문장부호 부족 | 번역 단계 영향 확인 후 필요 시 후처리 |
| 540MB·820MB 다운로드 | 기존 `.part` 이어받기·용량 표시 + SHA-256 검사 |
| GPU 드라이버 버그·앱 종료 | `auto` 대체 순서, "시도 중" 표시로 다음 실행 때 끔 |
| llama·whisper ggml 버전 불일치(A안) | whisper.cpp를 llama의 ggml 시점으로 올리거나 B안 |
| Hexagon 미지원 연산·양자화 | CPU 대체, Q8_0 우선 |
| 제3자 저장소(Pomni) 파일 변조·삭제 | SHA-256 고정 검사, 삭제 시 같은 해시의 공식 v2.0 Q5_0 주소로 교체 가능 |

## GPU 제외 (2026-12-08)
- OpenCL: 첫 조각에서 `libggml-opencl.so` SIGSEGV(fault addr 0x60). 시도 중 기록으로 다음 실행부터 건너뜀은 확인.
- Vulkan: 동작함(Kotoba Q5_0 0.6배속, Base 3.6배속)이지만 영상 화면이 계속 끊김.
- 결정: Whisper 가속은 NPU → CPU만. GPU 선택지 제거, 저장된 `gpu` 설정은 자동으로 처리.
