# `/__flix` 인증 · 숨김 WebView 강화 계획서

> SECURITY_CHANGES.md 4.1의 **[중간] 2번(`/__flix/*`)**과 **3번(숨김 WebView)** 작업 계획. 작성: 2026-12-07, 대상 브랜치 `main_1207`.
> 두 작업은 서로 다른 파일을 고치므로 따로 커밋한다(A → B 순서, 각각 기기 확인 후 커밋).

---

## A. `/__flix/*` 인증 적용 및 CORS 제거

### A-1. 문제

`/__flix/<session>/<base64url 주소>`는 RE:Anime(FlixCloud) 재생용 로컬 프록시다(`rust/src/ipc/play/flix.rs`).

| 문제 | 위치 |
|---|---|
| 토큰 인증 없음: `needs_auth()`가 `/__lilac_`로 시작하는 경로만 검사 | `rust/src/server.rs` `needs_auth()`, 라우팅 `server.rs:386` |
| CORS `*`: 다른 출처의 웹 페이지가 응답(재생 목록·복호화 키·영상 조각)을 읽을 수 있음 | `flix.rs:580`(master.m3u8), `flix.rs:680`(나머지 응답) |

세션 id를 알아야 접근할 수 있지만, id가 로그와 재생 주소에 그대로 남아 있어 인증을 대신하지 못한다.

### A-2. `/__flix`를 호출하는 쪽 (조사 결과)

| 호출자 | 위치 | 토큰 | 인증 적용 후 |
|---|---|---|---|
| 앱 페이지(hls.js, `<video>`) | `player.js`, `app.js`, `continue-preview.js:68`(이어보기 미리보기) | 같은 출처 쿠키 | 동작(이번 `/__lilac_stream` 작업에서 쿠키 전달을 기기로 확인함) |
| 캐스트 게이트웨이 | `cast_gateway.rs` `relay()` | 헤더 | 동작 |
| 캐스트 형식 확인 | `cast_gateway.rs` `probe_hls()` | 헤더(이번에 추가) | 동작 |
| 자막 싱크 오디오 | `subsync/audio.rs:212` `fetch_with()` | 헤더 | 동작 |
| HLS 속도 측정 | `play/mod.rs:437` `hls_probe()` | 헤더 | 동작 |
| **다음 화 미리 받기** | `play/mod.rs:947` `warm()`: `app.web.get(...)` | **없음** | **401로 실패** → 수정 필요 |
| **다운로드** | `downloads/hls.rs:259` `Fetcher::once()`: `self.client.get(url)` (`downloads/mod.rs:639`에서 `__flix` 주소를 HLS로 받음) | **없음** | **401로 실패** → 수정 필요 |

### A-3. 변경 계획

1. **인증 대상 추가** (`server.rs`): `needs_auth()`에 `path.starts_with("/__flix/")`를 추가한다. 기존 테스트 `assert!(!needs_auth("/__flix/a"))`(`server.rs:741`)를 `assert!(needs_auth(...))`로 바꾼다.
2. **CORS 제거** (`flix.rs:580`, `flix.rs:680`): `access-control-allow-origin` 헤더 두 줄을 삭제한다. 캐스트 수신기는 게이트웨이가 붙이는 CORS를 받으므로 영향이 없다.
3. **`warm()`에 토큰 추가** (`play/mod.rs:947`): `app.local_auth(app.web.get(&address), &address)`로 바꾼다.
4. **다운로드에 토큰 추가** (`downloads/hls.rs`):
   - `Fetcher`에 앱 포트와 토큰을 넘기고, `once()`에서 **요청 주소가 `127.0.0.1:<앱 포트>`일 때만** `x-lilac-token`을 붙인다. 외부 CDN 주소에는 절대 붙이지 않는다.
   - `App::local_auth()`와 같은 판정 규칙을 쓰도록 공용 함수로 뽑는다.
   - `downloads/transfer.rs`의 단일 파일 다운로드(`download_file`)도 같은 방식으로 맞춘다. `__flix`는 항상 HLS로 처리되지만 로컬 주소를 받을 가능성을 막는다.

### A-4. 테스트

- 단위: `needs_auth("/__flix/a")` → `true`. 로컬 주소 판정 함수: `http://127.0.0.1:<port>/__flix/..`에만 토큰을 붙이고 다른 포트·외부 주소에는 붙이지 않음. 기존 `flix.rs` 테스트(로컬 CDN 모의 서버 사용)가 그대로 통과해야 함. 이 테스트는 `/__flix`를 서버 라우터가 아니라 `flix::handle`로 직접 부르므로 인증과 무관하다(구현 시 재확인).
- 기기:
  1. RE:Anime 재생, 탐색(seek), 다음 화 자동 재생(`warm` 경로)
  2. 이어보기 미리보기(`continue-preview.js`)
  3. RE:Anime 에피소드 다운로드(처음부터, 이어받기)
  4. RE:Anime TV 전송
  5. 로그에 `[auth] denied ... /__flix/`가 없는지(`adb logcat -s LilacRust`)

---

## B. 숨김 WebView 강화 (`HiddenWebViewManager.kt`)

### B-1. 현재 구조

숨김 WebView는 사이트 페이지(플레이어 iframe 포함)를 실제로 띄워 스트림 주소·`window.__pk` 등을 추출한다. 앱은 두 통로로 페이지에 코드를 실행하고 결과를 받는다.

| 통로 | 용도 | 결과 반환 |
|---|---|---|
| `evaluateJavascript` + `addJavascriptInterface(EvalBridge(), "__lilacHiddenBridge")`(`:212`) | 최상위 프레임 eval(`:448~466`) | `__lilacHiddenBridge.onResult(callId, json)` |
| `addWebMessageListener("__lilacFrameBridge", setOf("*"))`(`:304`) + 문서 시작 스크립트 `FRAME_AGENT_JS`(`:40`) | 다른 출처 iframe eval(`:410~443`) | `{type:'eval-result', callId, ...}` 메시지 |

### B-2. 문제

| 문제 | 위치 | 위험 |
|---|---|---|
| `MIXED_CONTENT_ALWAYS_ALLOW` | `:205` | HTTPS 페이지가 HTTP 스크립트·XHR을 불러올 수 있음 → 공용 Wi-Fi에서 스크립트를 바꿔치기해 추출 결과(스트림 주소)를 조작 가능 |
| `callId`가 1부터 1씩 증가(`evalSeq = AtomicInteger(1)`, `:148`) | `:148`, `:155`, `:335` | 광고 iframe 등 **다른 프레임**이 다음 번호를 추측해 `onResult()`나 `eval-result`를 먼저 보내면, 다른 프레임에 요청한 결과(스트림 주소, `__pk`)를 가짜로 바꿀 수 있음 |
| 메시지 리스너가 모든 출처(`*`)를 허용 | `:307` | 어느 프레임이든 `frame-register`로 가짜 URL을 등록해 프레임 선택을 속일 수 있음 |
| `__lilacHiddenBridge`가 모든 프레임에 노출 | `:212` | `addJavascriptInterface`는 iframe에도 주입되므로, 위 `callId` 추측 공격의 통로가 됨 |

출처를 `*`에서 좁히기는 어렵다. 플레이어 iframe의 도메인(flixcloud.cc, 각 사이트의 중첩 플레이어)이 미리 정해져 있지 않기 때문이다. 그래서 **허용 출처는 유지하고 메시지 자체를 검증**하는 방향으로 간다.

### B-3. 변경 계획

1. **혼합 콘텐츠 하향**: `MIXED_CONTENT_ALWAYS_ALLOW` → `MIXED_CONTENT_COMPATIBILITY_MODE`. 이미지·영상 같은 수동 콘텐츠는 계속 허용하고, HTTP 스크립트·XHR·iframe은 막는다.
2. **`callId`를 랜덤 토큰으로**:
   - `evalSeq` 대신 `SecureRandom` 128비트 hex 문자열(또는 `UUID.randomUUID()`)을 쓴다. `pendingEvals`의 키를 `Int`에서 `String`으로 바꾼다.
   - `EvalBridge.onResult(callId: Int, …)`는 `onResult(callId: String, …)`로 바꾸고, 최상위 eval 래퍼(`:454`, `:456`)에서 문자열로 넘긴다.
   - 프레임 eval 메시지(`:426`)와 `FRAME_AGENT_JS`의 `eval-result`는 이미 `callId`를 그대로 돌려주므로 문자열로 바꿔도 그대로 동작한다. Kotlin 쪽(`:335`)만 `optString`으로 바꾼다.
   - 토큰은 실행할 대상 프레임에만 전달된다(그 프레임의 `replyProxy` 또는 최상위 `evaluateJavascript`). 그래서 다른 프레임은 값을 알 수 없다.
3. **결과를 보낸 프레임 확인**: `eval-result`를 받을 때 `pendingEvals`에 대상 `frameId`와 그 프레임의 `sourceOrigin`을 함께 저장한다. 보낸 프레임의 `sourceOrigin`이 다르면 버리고 경고 로그만 남긴다.
4. **`frame-register` 검증**: 메시지의 `url` 출처가 `sourceOrigin`과 다르면 `sourceOrigin`을 기준으로 기록한다. 가짜 URL로 다른 사이트 프레임인 척하지 못하게 한다.
5. 바꾸지 않는 것: 허용 출처 `*`(B-2 이유), `FRAME_AGENT_JS`의 eval 방식, `allowFileAccess = false`(이미 적용).

### B-4. 테스트

- Kotlin 단위 테스트는 현재 없다. 토큰 생성·검증 로직을 작은 순수 함수로 분리해 `app/src/test`에 JVM 테스트를 추가한다(SECURITY_CHANGES.md 4.2 "Kotlin 단위 테스트 추가"의 첫걸음).
- 기기(숨김 WebView를 쓰는 사이트):
  1. RE:Anime: `window.__pk`를 iframe에서 추출
  2. Linkkf, Animenosub: 중첩 플레이어 iframe에서 스트림 주소 추출(`lilacClicked` 경로)
  3. 애니24: ECH 프록시 경유 페이지
  4. 각 사이트에서 혼합 콘텐츠로 막힌 요청이 추출을 깨뜨리지 않는지 확인(`adb logcat`의 `Mixed Content` 경고)
- 혼합 콘텐츠로 어떤 사이트가 깨지면, 그 사이트만 예외로 두기보다 해당 요청을 Rust 프록시로 받는 방안을 먼저 검토한다. WebView 설정은 페이지 단위로 나눌 수 없기 때문이다.

---

## 수정 대상 파일

| 작업 | 파일 |
|---|---|
| A | `rust/src/server.rs`, `rust/src/ipc/play/flix.rs`, `rust/src/ipc/play/mod.rs`, `rust/src/ipc/downloads/hls.rs`, `rust/src/ipc/downloads/transfer.rs`(필요 시), `rust/src/ipc/downloads/mod.rs`(Fetcher에 포트·토큰 전달) |
| B | `app/src/main/java/com/lilac/anime/android/HiddenWebViewManager.kt`, `app/src/test/...`(새 JVM 테스트) |
| 공통 | `SECURITY_CHANGES.md` 4.1-2, 4.1-3 완료 표시 |

## 위험과 되돌리기

- **A:** 토큰 없이 `/__flix`를 부르는 내부 경로를 놓치면 그 기능만 401로 실패한다. 이번에 추가한 거부 로그(사유·Origin·UA)로 바로 찾을 수 있다.
- **B:** 혼합 콘텐츠 하향으로 일부 사이트 추출이 깨질 수 있다. 이 설정은 한 줄이라 단독으로 되돌릴 수 있다. 랜덤 토큰은 동작을 바꾸지 않는다.
- 두 작업을 각각 커밋하므로 `git revert`로 하나씩 되돌릴 수 있다.

## 결정이 필요한 사항

1. **B-3의 3·4번(보낸 프레임과 출처 검증)을 이번에 함께 할지:** 랜덤 토큰만으로도 번호 추측 공격은 막힌다. 3·4번은 추가 방어라 생략해도 된다.
2. **Kotlin JVM 테스트 추가:** `app/build.gradle.kts`에 `testImplementation("junit:junit:4.13.2")` 의존성 추가가 필요하다.
