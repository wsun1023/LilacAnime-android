# LilacAnime-android 보안 패치 내역 및 향후 개선 과제

## 1. 이번에 변경한 내용 (1순위 보안 작업)

### 1.1 로컬 서버 토큰 인증 및 Cross-Site 차단
- **토큰 생성 (`app/src/main/java/com/lilac/anime/android/LocalAuth.kt`, 신규)**
  - 프로세스당 1회 `SecureRandom`으로 32바이트(64자리 hex) 랜덤 토큰 생성.
  - 상수 시간 비교(`MessageDigest.isEqual`) 헬퍼 `matches()` 제공.
- **WebView 쿠키 주입 (`app/src/main/java/com/lilac/anime/android/MainActivity.kt`)**
  - `bootBackend()`에서 Rust 서버 시작 `Config`에 `"token": LocalAuth.token` 전달.
  - `onServerReady()`에서 `loadUrl` 직전 `CookieManager`로 `http://127.0.0.1:<port>`에 `lilac_auth=<token>; Path=/; HttpOnly; SameSite=Strict` 쿠키 설정(프론트엔드 JS 수정 없이 동일 출처 요청에 자동 첨부).
- **Rust 서버 인증·Cross-Site 검증 (`rust/src/server.rs`, `rust/src/bin/lilac-server.rs`)**
  - `Config.token` 필드 추가(`lilac-server`는 `LILAC_TOKEN` 환경변수 지원, 비어 있으면 PC 테스트용으로 인증 우회).
  - `/__lilac_*` 경로(공개 예외 5개: `/__lilac_preload.js`, `/__lilac_android.css`, `/__lilac_snapdragon.js`, `/__lilac_gestures.js`, `/__lilac_stream` 제외)에 대해:
    - `Origin` 불일치(`null` 포함) 또는 `Sec-Fetch-Site: cross-site` 요청 → `403 Forbidden`
    - `x-lilac-token` 헤더 또는 `lilac_auth` 쿠키 불일치 → `401 Unauthorized`
    - 거부 시 `[auth] denied <method> <path>` 경고 로그 출력.
  - `App::local_auth()` 헬퍼 추가 및 내부 자체 요청 4곳 적용:
    - `rust/src/ipc/misc.rs` (`stream_alive`)
    - `rust/src/ipc/subfile.rs` (`save_remote`)
    - `rust/src/ipc/subsync/audio.rs` (`fetch_with`)
    - `rust/src/ipc/play/mod.rs` (`hls_probe`)
  - `rust/src/cast_gateway.rs`: `relay()`에서 로컬 서버로 중계 시 `x-lilac-token` 헤더 첨부.
- **Kotlin → Rust 내부 HTTP 호출 인증 헤더 추가**
  - `app/src/main/java/com/lilac/anime/android/HiddenWebViewManager.kt` (`postEventToApp`)
  - `app/src/main/java/com/lilac/anime/android/CastManager.kt` (`post`)
  - `app/src/main/java/com/lilac/anime/android/NativeBridgeServer.kt` (`fetchForWebView`, 외부 요청의 `x-lilac-token`/`cookie` 전달 차단 후 앱 토큰 설정)

### 1.2 CORS `*` 제거
- `rust/src/server.rs` (`cors_json`, `OPTIONS`, `ech_proxy`, `events`) 및 `rust/src/files.rs` (`plain`, `serve_file`, `416` 응답)에서 `Access-Control-Allow-Origin: *` 제거.
- `OPTIONS`는 CORS 헤더 없이 `204 No Content`만 반환.
- Chromecast TV 수신기용 `rust/src/cast_gateway.rs`의 CORS 헤더는 유지.

### 1.3 로컬 파일 경로 제한 (`/__lilac_file`, `/__lilac_fs/`)
- `rust/src/files.rs`에 `allowed_in()`, `allowed_file()` 추가.
- `rust/src/server.rs` 라우팅 단계에서 `Path::canonicalize()` 기준으로 아래 허용 루트 밖의 경로(상위 경로 이탈 `..`, 심볼릭 링크 우회 포함)를 `403 Forbidden`으로 차단:
  - 앱 디렉터리: `config.root`, `config.user_data`, `config.downloads`, `config.temp`, `config.temp`의 상위(`cacheDir`, 파일 선택기 복사본 `cache/picked` 포함)
  - 현재 다운로드 루트(`ipc::downloads::current_root`)
  - 공용 저장소: `/storage`, `/sdcard`

### 1.4 ECH 프록시 호스트 화이트리스트 (`/__lilac_ech`)
- `rust/src/server.rs`에 `ech_allowed()` 추가.
- `ohli24.com`, `linkani.tv`, `reanime.cz` 및 각 서브도메인(HTTP/HTTPS) 외의 대상 요청은 `403 Forbidden`으로 차단.

### 1.5 Kotlin 브릿지 인증·입력 상한 및 숨김 WebView 권한 축소
- `rust/src/bridge.rs`: `Bridge::call()`, `Bridge::post()` 요청에 `x-lilac-token` 헤더 추가.
- `app/src/main/java/com/lilac/anime/android/NativeBridgeServer.kt`:
  - 요청 헤더 크기 64KB 상한(초과 시 연결 종료).
  - `X-Lilac-Token` 불일치 시 `403 Forbidden` 응답.
  - `Content-Length` 음수 또는 32MB 초과 시 `413 Payload Too Large` 응답.
  - 응답 작성용 `respond()` 헬퍼로 정리.
- `app/src/main/java/com/lilac/anime/android/HiddenWebViewManager.kt`: `allowFileAccess = false`로 변경.

### 1.6 네트워크 보안 설정 및 백업 비활성화
- `app/src/main/res/xml/network_security_config.xml`: `<base-config>`에서는 `system` 인증서만 신뢰하고, 사용자 CA 신뢰는 `<debug-overrides>`로 분리.
- `app/src/main/AndroidManifest.xml`: `android:allowBackup="false"`로 변경(`adb backup` 및 클라우드 자동 백업에서 민감 데이터 제외).

### 1.7 검증 결과
- `cargo test --lib`: **86 passed, 0 failed, 1 ignored** (기존 81개 + 신규 보안 테스트 5개 모두 통과)
  - 신규 테스트: `files::tests::file_path_restrictions`, `server::tests::auth_token_and_cookie`, `server::tests::auth_required_paths`, `server::tests::cross_site_check`, `server::tests::ech_host_allowlist`
- `cargo build --lib`: 성공 (기존 `ring::constant_time::verify_slices_are_equal` deprecated 경고 2건 외 오류 없음)
- `rust/src/server.rs`, `rust/src/files.rs` 내 `Access-Control-Allow-Origin` 검색 결과: **0건**

---

## 2. 변경된 파일 목록 (총 16개)

| 구분 | 파일 |
|---|---|
| 신규 | `app/src/main/java/com/lilac/anime/android/LocalAuth.kt` |
| Kotlin | `app/src/main/java/com/lilac/anime/android/MainActivity.kt` |
| Kotlin | `app/src/main/java/com/lilac/anime/android/NativeBridgeServer.kt` |
| Kotlin | `app/src/main/java/com/lilac/anime/android/HiddenWebViewManager.kt` |
| Kotlin | `app/src/main/java/com/lilac/anime/android/CastManager.kt` |
| 리소스/매니페스트 | `app/src/main/AndroidManifest.xml` |
| 리소스/매니페스트 | `app/src/main/res/xml/network_security_config.xml` |
| Rust | `rust/src/server.rs` |
| Rust | `rust/src/files.rs` |
| Rust | `rust/src/bridge.rs` |
| Rust | `rust/src/cast_gateway.rs` |
| Rust | `rust/src/bin/lilac-server.rs` |
| Rust IPC | `rust/src/ipc/misc.rs` |
| Rust IPC | `rust/src/ipc/play/mod.rs` |
| Rust IPC | `rust/src/ipc/subfile.rs` |
| Rust IPC | `rust/src/ipc/subsync/audio.rs` |

---

## 3. 기기 빌드 후 확인 체크리스트

- [ ] 앱 시작 및 홈 화면 로딩
- [ ] 스트림 재생 (HLS · MP4 · FlixCloud)
- [ ] 로컬 영상 파일 재생 및 자막/폰트 파일 불러오기
- [ ] 오프라인 다운로드 및 다운로드 목록 재생
- [ ] Chromecast(TV) 전송 및 자막 표시
- [ ] 숨김 WebView 기반 사이트(`ohli24`, `linkani`, `reanime`) 포스터 및 에피소드 로딩
- [ ] 앱 재시작 후 설정·API 키·시청 기록(`localStorage`) 유지
- [ ] 인앱 업데이트 확인 및 설치 흐름
- [ ] `adb logcat`에서 정상 사용 중 `[auth] denied` 로그가 찍히지 않는지 확인

---

## 4. 앞으로 변경해야 할 내용

### 4.1 남은 보안 취약점 (우선순위순)

1. ~~**[높음] `/__lilac_stream` 무인증 오픈 프록시 · SSRF (`rust/src/server.rs`, `rust/src/stream.rs`)**~~ **완료 (2026-12-07, `STREAM_PROXY_AUTH_PLAN.md`)**
   - 인증 대상에 포함, CORS `*` 제거, 프록시 전용 클라이언트(사설 IP를 거르는 DNS 리졸버, 리다이렉트 검사)와 ECH 재시도에서 루프백·사설·CGNAT 대역 차단. LAN 직접 스트림은 프록시 없이 재생.
   - 함께 고친 것: 캐스트 HLS 형식 확인 요청에 토큰 추가, 사이트 `Origin`을 단 내부 요청이 cross-site로 막히던 문제(토큰 헤더가 맞으면 Origin 검사 생략), 거부 로그에 요청 출처 기록.
   - 기기 확인: Miruro 재생·TV 전송 시 인증 거부 0건.
2. ~~**[중간] `/__flix/*` 인증 미적용 및 CORS `*` 유지 (`rust/src/ipc/play/flix.rs`)**~~ **완료 (2026-12-07, `FLIX_WEBVIEW_HARDENING_PLAN.md`)**
   - `needs_auth`에 포함, 응답의 `access-control-allow-origin: *` 제거. 내부 요청(warm, `readable`, 다운로드)은 `LocalToken`으로 앱 포트에만 토큰 헤더 전달.
   - 기기 확인: RE:Anime 재생·TV 전송 시 `/__flix/` 인증 거부 0건.
3. ~~**[중간] 숨김 WebView 브릿지·혼합 콘텐츠 (`HiddenWebViewManager.kt`)**~~ **완료 (2026-12-07, `FLIX_WEBVIEW_HARDENING_PLAN.md`)**
   - `MIXED_CONTENT_COMPATIBILITY_MODE`로 하향, eval 호출 ID를 128비트 랜덤 토큰으로 변경, 프레임 `eval-result`는 보낸 프레임 출처만 수락, `frame-register`는 실제 출처와 다른 URL 주장 불가(`EvalSecurity.kt`, JVM 테스트 `EvalSecurityTest`).
4. **[중간] 전역 평문 통신(HTTP) 허용 (`AndroidManifest.xml`, `network_security_config.xml`)**
   - **조치:** `127.0.0.1`·`localhost` 등 필요한 도메인만 `<domain-config cleartextTrafficPermitted="true">`로 제한하고 기본값을 `false`로 전환(HTTP-only 스트림 CDN 호환성 확인 필요).
5. **[중간] 민감 정보의 평문 저장 및 `user_data` 전체 서빙 허용 (`server.rs`, `files.rs`)**
   - API 키·동기화 토큰 등이 `filesDir/userdata`에 평문 저장되어 있고, `/__lilac_file` 허용 목록에 `user_data` 전체가 포함됨.
   - **조치:** `allowed_file`에서 `user_data` 전체 대신 자막·폰트·다운로드 하위 디렉터리만 허용하고, 가능하면 키는 Android Keystore(`EncryptedSharedPreferences`)로 분리.
6. **[낮음] 로컬 `llama.cpp` HTTP 서버 무인증 (`rust/src/ipc/translate/llama.rs`)**
   - **조치:** 실행 인자에 `--api-key <랜덤키>` 전달 및 요청에 `Authorization: Bearer` 헤더 추가.
7. **[낮음] 메인 WebView 설정 및 CSP `'unsafe-inline'` (`MainActivity.kt`, `server.rs`)**
   - **조치:** `index_html()` 인라인 스크립트에 nonce를 적용해 `'unsafe-inline'` 제거 검토.
8. **[낮음] Cast LAN 게이트웨이 평문 HTTP (`rust/src/cast_gateway.rs`)**
   - 공용 Wi-Fi 환경에서 세션 토큰 노출 가능(Cast 수신기 제약상 구조적 한계).
9. **[참고] `ring::constant_time::verify_slices_are_equal` deprecated 경고 (`rust/src/server.rs`)**
   - `subtle::ConstantTimeEq` 등으로 교체해 컴파일 경고 제거.

### 4.2 안정성 · 유지보수 · 빌드 개선

- **Rust 패닉 격리:** 현재 `panic = "abort"`에 `.lock().unwrap()`이 328곳 있어 스크래퍼 파싱 중 패닉이 나면 앱과 Cast 스트림 전체가 종료됨. 외부 입력 파싱의 `unwrap` 제거, `parking_lot::Mutex` 도입 또는 `panic = "unwind"` + IPC `catch_unwind` 검토.
- **프론트엔드 정리:** `app.js`(244KB) ES 모듈 분리, 중복 덧대기 CSS(`*-port.css`, `parity-port.css` 등) 통합, `index_html()` 문자열 치환 실패 시 경고 로그 추가.
- **Release R8 적용:** `app/build.gradle.kts`의 `isMinifyEnabled = true` 활성화(Cast `OptionsProvider` 및 JNI 클래스 keep 규칙 추가 필요).
- **테스트 및 CI:** Kotlin 단위 테스트 추가, 사이트 스크래퍼 HTML 픽스처 테스트, GitHub Actions(`cargo test`, `cargo clippy`, `assembleDebug`) 구성.
- **APK 크기 최적화:** `assets/hexagon/` `.so` 5종(약 9MB)의 온디맨드 다운로드 또는 ABI별 분리 검토.
