# 코드 점검 · 버그 수정 · 최적화 · 리팩토링 계획서

> 작성: 2026-12-11, 대상 브랜치 `main` (기준 커밋 `bd5c3a3`).
> 범위: Kotlin(`app/src/main/java`), Rust(`rust/src`), 웹 화면(`app/src/main/assets/nodejs-project`).

## 1. 점검 방법과 결과 요약

| 점검 | 결과 |
|---|---|
| `cargo test --lib` | **137 통과, 1 실패** (`ipc::oped::tests::two_episode_training_detects_op_and_ed`). main의 CI가 최근 계속 실패하는 원인 |
| `cargo clippy --lib` | 경고 75개 (폐기 예정 API 2개 포함, 나머지는 대부분 스타일) |
| Kotlin 전 파일 읽기 | 실제 버그 3건, 중복 코드 1건 |
| 웹 화면 JS `innerHTML` 점검 | 외부 문자열은 `escapeHtml` / `cssUrl`로 처리되고 있음 → 수정할 것 없음 |

규칙: **동작이 바뀌는 수정은 버그 수정만** 한다. 리팩토링·최적화는 동작을 그대로 두고, 위험이 큰 대규모 구조 변경(예: 25만 자짜리 `app.js` 분할)은 이번 범위에서 뺀다(7절).

## 2. 버그 수정

### B1. OP/ED 자동 감지가 2초 격자에 맞는 위치의 반복 구간만 찾음 (높음, CI 실패 원인)

- 위치: `rust/src/ipc/oped.rs` `find_top_repeated_regions()`
- 원인: 두 회차를 비교할 때 A 회차의 시작 위치와 B 회차의 시작 위치를 **둘 다** 2초(20프레임) 간격으로만 맞춰 본다. 두 회차에서 OP가 시작하는 시각의 차이가 2초의 배수가 아니면(예: 20초 vs 35초 → 차이 15초) 프레임이 최대 1초 어긋난 채로 비교돼 같은 노래인데도 유사도가 낮게 나온다.
  - 실패 테스트가 바로 이 경우다: ED(230초 vs 220초, 차이 10초 = 2초의 배수)는 찾고 OP(20초 vs 35초)는 못 찾는다.
  - 실제 기기에서는 2화만 보고 학습할 때 OP를 놓치는 일이 잦고, 5화 학습도 우연히 맞는 회차 쌍이 있을 때만 찾는다.
- 수정: B 쪽 위치(대각선 `d`)를 **프레임 단위**로 훑고, 대신 한 구간(20초) 안에서 비교하는 프레임을 10프레임마다 하나씩 표본으로 뽑아 비교량을 줄인다. 계산량은 지금의 약 2배로, 정확한 위치를 놓치지 않는다. 찾은 후보는 지금처럼 전체 프레임으로 앞뒤를 넓혀 검증하므로 결과 품질은 유지된다.

### B2. 저장된 OP/ED 템플릿 찾기도 1초 격자 위치만 거친 탐색으로 봄 (중간)

- 위치: `rust/src/ipc/oped.rs` `score_template_against_current()`
- 원인: 1초 간격으로 거칠게 훑어 가장 좋은 곳 근처만 0.1초 단위로 다듬는다. 템플릿이 0.5초쯤 어긋난 곳에 있으면 거친 단계에서 점수가 낮아 아예 탈락하거나 엉뚱한 곳을 고른다.
- 수정: 거친 단계를 프레임 단위 위치 × 10프레임 표본 비교로 바꾼다(계산량 동일). 다듬는 단계에서는 표본 점수가 아니라 전체 프레임 점수로 다시 고른다(표본 점수가 높게 나와 다듬기 결과를 막는 일 방지).

### B3. 숨김 WebView 렌더러가 죽으면 죽은 WebView가 목록에 남음 (중간)

- 위치: `HiddenWebViewManager.kt` `onRenderProcessGone`
- 원인: 뷰를 떼고 `destroy()` 하지만 `webViews` 맵에서는 빼지 않는다. 그 뒤 Rust가 그 id로 `eval`을 보내면 파괴된 WebView에 `evaluateJavascript`를 부르고, 응답이 영영 오지 않아 **30초(프레임은 15초) 타임아웃까지 브리지 스레드가 묶인다**. 대기 중이던 eval도 같은 시간을 기다린다.
- 수정: 렌더러가 죽으면 맵에서 빼고, 그 WebView로 보낸 대기 중 eval을 즉시 오류로 끝낸다. `destroy(id)`도 같은 정리를 한다(대기 eval에 WebView id를 기록).

### B4. 파일 선택 창이 겹쳐 열리면 앞 요청이 5분 동안 묶임 (낮음)

- 위치: `MainActivity.kt` `launchFilePicker()`
- 원인: 새 요청이 `pendingPickerFuture`를 덮어쓰면 앞 요청의 future는 완료되지 않아 그 브리지 스레드가 300초 타임아웃까지 기다린다.
- 수정: 새 요청 전에 앞 future를 `null`(취소)로 끝낸다.

### B5. Whisper 작업 결과를 아무도 가져가지 않으면 메모리에 계속 남음 (낮음)

- 위치: `WhisperService.kt` `jobs`
- 원인: 끝난 작업은 `status()`가 한 번 더 불려야 지워진다. Rust 쪽이 취소·오류로 상태 조회를 멈추면 작업과 인식된 줄이 프로세스 끝까지 남는다.
- 수정: 새 작업을 시작할 때 끝난 지 10분이 지난 작업을 지운다.

### B6. 폐기 예정·부채널 보장이 없는 토큰 비교 함수 사용 (낮음, 보안)

- 위치: `rust/src/server.rs` `ring::constant_time::verify_slices_are_equal` (2곳)
- 원인: ring이 "부채널에 대한 약속 없음, 삭제 예정"으로 표시한 함수다. 다음 ring 업데이트에서 빌드가 깨지고, 지금도 상수 시간 비교를 보장하지 않는다.
- 수정: 길이를 먼저 비교한 뒤 모든 바이트를 XOR로 모아 비교하는 작은 `ct_eq()`를 두고 테스트를 붙인다. 쿠키 접두어 문자열(`format!`)을 반복문 밖에서 한 번만 만든다.

## 3. 최적화

| # | 위치 | 지금 | 바꾼 뒤 |
|---|---|---|---|
| O1 | `HiddenWebViewManager.postEventToApp` | 하위 요청 하나마다 `newCachedThreadPool` 스레드가 생길 수 있어, 광고가 많은 페이지에서 스레드가 수십~수백 개까지 늘어남 | 스레드 4개짜리 고정 풀 (순서 보장은 원래도 없었음) |
| O2 | `HiddenWebViewManager`, `CastManager` | 이벤트를 보낼 때마다 연결 응답 본문을 읽지 않고 끊어 keep-alive 재사용 불가 | 공용 헬퍼가 응답을 끝까지 읽고 닫음 → `HttpURLConnection` 연결 재사용 |
| O3 | `WhisperService.status` | 줄 목록을 복사한 뒤 뒤에서부터 하나씩 지움 | 목록을 통째로 새 것으로 바꿔치기 |
| O4 | `MainActivity` | 같은 색을 `Color.parseColor`로 여러 번 파싱 | 상수로 한 번만 |
| O5 | `LocalAiManager.probe` | 반복문 안에서 매번 `Regex` 생성 | 미리 만든 `Regex` 재사용 |
| O6 | Rust clippy 성능 지적 | `Iterator::last()`(끝까지 순회), `filter().next_back()`, `sort_by` → `sort_by_key` 등 | clippy 제안대로 |

## 4. 리팩토링 (동작 그대로)

- R1. **로컬 서버로 JSON POST 하는 중복 코드 통합**: `HiddenWebViewManager`와 `CastManager`가 같은 코드(연결 열기, 토큰 헤더, 본문 쓰기, 응답 코드 읽기)를 따로 갖고 있다 → `LocalHttp.postJson(port, path, json, timeout)` 하나로.
- R2. **Rust clippy 경고 정리**: `cargo clippy --fix`로 안전한 기계적 수정(중복 클로저, `map_or(false, …)` → `is_some_and`, 불필요한 변환 등)을 적용하고 테스트 모듈 뒤에 있던 함수를 앞으로 옮긴다. NaN을 일부러 걸러내는 `!(a > b)` 같은 비교는 의도가 있으므로 고치지 않고 해당 위치에만 `#[allow]`와 이유를 단다.
  - 구조를 크게 바꿔야 하는 경고(`Err`가 큰 타입, 인자 8개 이상 함수, 복잡한 타입)는 이번 범위에서 빼고 `lib.rs`에 명시적으로 허용해 CI clippy 출력을 깨끗하게 한다.
- R3. **테스트 경고 정리**: `assert_eq!(x, true)` → `assert!(x)` 등.

## 5. 작업 순서

1. B1·B2 (OP/ED) → `cargo test --lib`로 실패 테스트 통과 확인, 실제 길이(24분) 합성 데이터로 소요 시간 비교
2. B6 + R2·R3·O6 (Rust 정리) → `cargo clippy --lib --all-targets` 경고 0개 목표, `cargo test --lib`
3. R1·O1·O2 (Kotlin 공용 헬퍼) → B3·B4·B5 → O3~O5
4. 검증: `gradle :app:testDebugUnitTest`, `gradle assembleDebug`

## 6. 검증 기준

- `cargo test --lib` 전부 통과 (현재 1개 실패 → 0개)
- `cargo clippy --lib --all-targets` 경고 0개
- Kotlin JVM 테스트 통과, Debug APK 빌드 성공
- **기기 확인 필요**(이 PC에서는 못 함): 숨김 WebView 재생 주소 찾기, 크롬캐스트 이벤트, OP/ED 자동 감지, Whisper 자막

## 7. 이번 범위에서 뺀 것 (다음 작업 후보)

- `app.js`(1,923줄 · 257KB)와 `player.js`(103KB) 모듈 분할: 전역 함수에 기대는 클래식 스크립트라 나누면 로드 순서·전역 이름 충돌을 기기에서 하나하나 확인해야 한다.
- 큰 `Err` 타입 박싱, 인자 많은 함수의 구조체화(Rust): 호출부가 많아 별도 작업으로.
- `MainActivity.onDestroy`에서 `LocalAiManager.stop()`이 메인 스레드에서 최대 약 0.8초 기다리는 문제: 앱 종료 중에만 일어나고, 백그라운드로 옮기면 프로세스가 먼저 죽어 `:localai`가 남을 수 있어 기기 확인과 함께 다룬다.

## 8. 결과 (2026-12-11)

| 항목 | 결과 |
|---|---|
| B1·B2 OP/ED | 실패하던 테스트 통과. 24분 합성 회차(두 회차의 OP 시작 차이 34.3초)에서 예전 코드는 OP를 못 찾았고(184ms), 고친 코드는 63~153초를 정확히 찾음(482ms, 이 PC 기준). 템플릿 찾기도 97.3초 위치를 정확히 찾음(예전: 못 찾음). 시간 측정 테스트 `oped_timing_24_minutes`(`#[ignore]`) 추가 |
| B3 | 렌더러가 죽거나 WebView를 없애면 맵에서 빼고 대기 중 eval을 바로 오류로 끝냄 |
| B4 | 앞선 파일 선택 요청은 취소로 바로 끝남 (`AtomicReference`) |
| B5 | 끝난 지 10분 넘은 Whisper 작업은 새 작업 시작 때 지움 |
| B6 | `ct_eq()` + 테스트 2개 (`ct_eq_compares_whole_strings`, `token_in_a_later_cookie_header`) |
| R1·O1·O2 | `LocalHttp.postJson()` / `LocalHttp.boundedExecutor()` + JVM 테스트 3개 (`LocalHttpTest`) |
| R2 | clippy 경고 75개 → 0개 (`--all-targets`). 구조 관련 4종은 `lib.rs`에서 이유와 함께 허용 |
| `cargo test --lib` | 140 통과, 0 실패 (시간 측정 포함 2개 무시) |
| Kotlin JVM 테스트 | 11개 통과 (새 3개 포함), Debug APK 빌드 성공 |
| 기기 확인 | **아직 안 함** (6절 목록) |
