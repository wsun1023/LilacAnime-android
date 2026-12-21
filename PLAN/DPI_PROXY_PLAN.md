# 앱 내 로컬 DPI 우회 프록시(방식 A) 구현 계획서

> 작성: 2026-12-17  
> 방식: **방식 A — 앱 내 로컬 HTTP/CONNECT DPI 우회 프록시** (VPN 권한 없음, 기존 VPN과 충돌 없음, 설정 토글로 즉시 ON/OFF)

---

## 1. 목표 및 배경

### 1.1 왜 필요한가
현재 앱은 [rust/src/ech.rs](../rust/src/ech.rs)를 통해 **DoH + TLS 1.3 ECH** 우회를 이미 지원한다. 하지만 다음과 같은 사각지대가 남는다.

| 영역 | 현재 상태 | 한계 |
|---|---|---|
| ECH 미지원 HTTPS 사이트·CDN | `ech::fetch()`가 HTTPS DNS 레코드(`ech=`)가 없으면 일반 `reqwest`로 폴백 | 국내 ISP SNI 차단 대상 중 Cloudflare ECH를 쓰지 않는 호스트/영상 CDN은 차단됨 |
| `HiddenWebViewManager` | `WebView`가 외부 사이트·임베디드 iframe(`flixcloud.cc`, 플레이어 페이지 등)을 직접 로드 | Android WebView는 ECH/SNI 분할을 강제할 수 없어 차단 시 로드 실패 |
| `MainActivity` WebView | `shouldInterceptRequest`가 하드코딩된 3개 도메인(`ohli24.com`, `linkani.tv`, `reanime.cz`)만 `/__lilac_ech`로 우회 | 그 외 차단 도메인의 포스터·자막·서브리소스는 우회 불가 |
| 다운로드(`downloads/`) / 번역(`translate/cloud.rs`) | `reqwest::Client::builder().no_proxy()`로 직접 연결 | ECH 폴백 경로 자체가 없음 |

### 1.2 목표 완료 조건
1. **설정 토글 ON/OFF**만으로 앱 내 모든 외부 HTTP/HTTPS 통신에 **GoodbyeDPI 계열 DPI 우회(TLS ClientHello 분할 + DoH + HTTP Host 분할)**를 즉시 적용·해제한다.
2. **VPN 권한 팝업, 상태바 VPN 아이콘, 포그라운드 서비스 알림, 타 VPN(WARP·AdGuard 등) 충돌이 전혀 없다.**
3. **토글 OFF 시** 기존 동작과 100% 동일(프록시 리스너 종료, 네트워크 오버헤드 0).
4. **MITM/사설 인증서 없음**: HTTPS는 `CONNECT` 터널의 ClientHello 프레임/패킷만 분할하며 TLS 종단간 암호화·인증서 검증을 그대로 유지한다.
5. **보안(SSRF 차단)** 유지: [STREAM_PROXY_AUTH_PLAN.md](./STREAM_PROXY_AUTH_PLAN.md)의 사설/루프백 IP 차단 규칙을 프록시 출구에서도 동일하게 강제한다.

---

## 2. 핵심 설계 결정: 왜 순수 Rust 내장 프록시인가

외부 바이너리(`ByeDPI / ciadpi`)를 `jniLibs`에 번들하는 대신, 기존 `liblilac_rust.so`(`tokio` 멀티스레드 런타임) 안에 **순수 Rust 로컬 HTTP/CONNECT 프록시 모듈(`rust/src/dpi_proxy.rs`)**을 직접 구현한다.

| 항목 | 순수 Rust 내장 (`dpi_proxy.rs`) | 외부 `ciadpi` 바이너리 번들 |
|---|---|---|
| 추가 크레이트 / APK 크기 | **신규 크레이트 0개**, 코드 ~500줄 (~20–30 KB) | C 크로스컴파일 파이프라인·바이너리 유지 필요 |
| 프로세스/생명주기 | 기존 Tokio 런타임 내 태스크 (좀비 프로세스/SELinux `execve` 위험 없음) | `ProcessBuilder` 실행·감시·종료 관리 필요 |
| 기존 코드 재사용 | `ech.rs`의 DoH, `stream.rs`의 `public_ip` SSRF 필터 직접 재사용 | 별도 설정·SSRF 제어 불가 |
| 토글 속도 | 리스너 즉시 바인드/종료 (수 ms) | 프로세스 기동/SIGKILL 대기 |
| PC 테스트 | `cargo test --lib`로 단위·통합 테스트 100% 자동화 | Android 기기/에뮬레이터 의존 |

---

## 3. 전체 아키텍처 및 트래픽 흐름

```text
[설정 UI (index.html / app.js)]
   │  IPC: dpi:status / dpi:set / dpi:test
   ▼
[Rust App Server (127.0.0.1:38917)] ── 영구 저장: <user_data>/dpi-proxy.json
   │
   ├── 1) Rust DPI 프록시 (rust/src/dpi_proxy.rs)
   │      • 토글 ON 시에만 127.0.0.1:0 (랜덤 임시 포트) 바인드
   │      • 토글 OFF 시 CancellationToken으로 리스너·유휴 태스크 즉시 종료
   │      • 출구: DoH(1.1.1.1 / dns.google) DNS 해석 + stream::public_ip SSRF 차단
   │      • HTTPS(CONNECT): TCP_NODELAY + TLS Record 분할(tlsrec) 또는 TCP 청크 분할(split)
   │      • HTTP(평문): Host 헤더 분할/대소문자 변형 + origin-form 포워딩
   │
   ├── 2) Rust HTTP 클라이언트 (Proxy::custom 동적 라우팅)
   │      • app.web, StreamProxy, downloads::Manager, translate::cloud
   │      • OFF → None (직접 연결)
   │      • ON  → 루프백·LAN·DoH 호스트 제외하고 http://127.0.0.1:<dpi_port> 경유
   │      • ech.rs & dpi_proxy DoH 클라이언트 → 항상 no_proxy() (무한 루프 차단)
   │
   └── 3) Kotlin Bridge (/network/dpi-proxy & /ready)
          • MainActivity / WebViewProxyManager
          • androidx.webkit.ProxyController.setProxyOverride(...)
          • 프로세스 내 MainWebView + HiddenWebView 전체에 자동 적용
          • Bypass 규칙: 127.0.0.1, localhost, [::1], <local>, 사설 IP 대역
```

### 컴포넌트별 커버리지 매트릭스

| 트래픽 경로 | 파일 위치 | 토글 ON 시 우회 경로 | 비고 |
|---|---|---|---|
| 사이트 스크래핑 (`net_request`) | `rust/src/ipc/sites/mod.rs` | ECH 우선 시도 → 미지원/실패 시 `app.web` → **DPI 프록시** | ECH와 상호 보완 |
| 영상 스트림 프록시 (`/__lilac_stream`) | `rust/src/stream.rs` | `StreamProxy.client` → **DPI 프록시** (실패 시 ECH 폴백) | hls.js, `<video>`, Chromecast, ExoPlayer 대부분 포함 |
| FlixCloud 프록시 (`/__flix/`) | `rust/src/ipc/play/flix.rs` | `app.web` → **DPI 프록시** | RE:Anime 재생 자동 포함 |
| 다운로드 (`downloads/`) | `rust/src/ipc/downloads/mod.rs` | `Manager.client` → **DPI 프록시** | HLS 세그먼트·단일 파일 다운로드 포함 |
| 자막 검색·블로그·외부 API | `subfind/`, `meta/`, `jikan.rs`, `translate/` | `app.web` / `cloud::client()` → **DPI 프록시** | |
| MainWebView (포스터·서브리소스) | `MainActivity.kt` | `ProxyController` → **DPI 프록시** (`ohli24/linkani/reanime`는 `/__lilac_ech` 유지, 폴백도 DPI 프록시) | `127.0.0.1`은 bypass |
| HiddenWebView (iframe·플레이어 탐색) | `HiddenWebViewManager.kt` | `ProxyController` → **DPI 프록시** (프로세스 전역 적용) | `flixcloud.cc`, Animenosub/Linkkf iframe 포함 |
| 네이티브 ExoPlayer | `NativePlayerController.kt` | Rust `wrap_url`을 통해 `/__lilac_stream` 경유 → **DPI 프록시** | LAN 직접 주소는 원래대로 직결 |
| 로컬/LAN 통신 (동기화·로컬AI·브리지) | `sync.rs`, `llama.rs`, `bridge.rs`, `cast_gateway.rs` | **우회 안 함 (자동 Bypass)** | LAN·루프백 기능 영향 0 |

---

## 4. 상세 기술 설계

### 4.1 DPI 우회 엔진 — `rust/src/dpi_proxy.rs` (신규)

#### (1) 상태 및 설정 스키마 (`<user_data>/dpi-proxy.json`)
```json
{
  "enabled": false,
  "mode": "tlsrec",
  "splitPos": 2,
  "doh": true
}
```
* `enabled`: `bool` (기본 `false`) — 토글 상태.
* `mode`:
  * `"tlsrec"` (**기본·권장**, ByeDPI/PowerTunnel 방식): TLS Record 레이어에서 첫 `ClientHello` 레코드를 2개의 유효한 TLS Handshake 레코드(`0x16`)로 분할하고, `TCP_NODELAY` 상태에서 별도 `write_all` + `flush`로 전송한다. Wi-Fi 드라이버·모바일 모뎀·중간 장비가 TCP 세그먼트를 재병합(TSO/GSO)하더라도 TLS 레코드 경계가 유지되어 SNI 파싱 기반 DPI를 안정적으로 우회한다.
  * `"split"` (호환성 폴백, SpoofDPI/GoodbyeDPI `-e` 방식): TLS 레코드 헤더는 건드리지 않고 TCP `write_all` 호출만 두 번으로 나누어 전송한다(중간에 짧은 `yield_now`/1ms 지연). 레코드 분할을 싫어하는 일부 비표준 구형 서버용 폴백.
* `splitPos`: `usize` (기본 `2`, 허용 범위 `1..=64` 또는 특수값 `"sni"` — SNI 호스트명 중간 지점 계산).
  * `"tlsrec"` 기본 동작: ClientHello payload 안에서 **SNI 확장(extension type `0x0000`)의 호스트명 중간 지점**을 찾아 분할한다. SNI 파싱에 실패하면 안전하게 `splitPos`(예: 2바이트) 위치에서 분할한다.
* `doh`: `bool` (기본 `true`) — DoH로 도메인 IP를 먼저 해석해 통신사 DNS 오염(`warning.or.kr` 리다이렉트)을 차단한다.

#### (2) 대용량 Post-Quantum ClientHello 처리 (중요)
Chrome 131+ WebView 및 최신 `rustls`는 `X25519MLKEM768` 키 공유로 인해 `ClientHello`가 **1,500~2,500 바이트**로 커져 첫 `read()`에 레코드 전체가 한 번에 들어오지 않을 수 있다.
* `"tlsrec"` 모드 처리 절차:
  1. 클라이언트로부터 먼저 5바이트 TLS 레코드 헤더 `[type=0x16, ver_hi, ver_lo, len_hi, len_lo]`를 확인한다.
  2. `record_len`이 유효 범위(`6..=16384`)이고 Handshake type이 `ClientHello(0x01)`이면, **`5 + record_len` 바이트가 모두 도착할 때까지(짧은 타임아웃 3초)** 버퍼에 마저 읽는다. (여분 바이트가 같이 읽혔다면 보존해 뒤에 이어 붙인다.)
  3. payload(`&buf[5..5+record_len]`)를 `cut` 지점에서 둘로 나눠 2개의 유효한 TLS 레코드 헤더(`[0x16, ver_hi, ver_lo, part1_len..]` + `part1`, `[0x16, ver_hi, ver_lo, part2_len..]` + `part2`)를 생성한다.
  4. `upstream.set_nodelay(true)` 설정 후 첫 레코드 `write_all` + `flush` → 두 번째 레코드 `write_all` + `flush` → 남은 여분 바이트 전송.
  5. 이후 `tokio::io::copy_bidirectional(&mut client, &mut upstream)`으로 제로카피 스트리밍 전환.
* ClientHello가 아닌 트래픽(예: 비-TLS 프로토콜, 이미 분할된 짧은 레코드 등)은 변형 없이 그대로 전달한다.

#### (3) 평문 HTTP 프록시 요청 처리
* 요청 라인이 `CONNECT`가 아닌 일반 HTTP 메서드(`GET`, `POST`, `HEAD` 등)인 경우:
  1. Absolute-URI(`http://example.com/path?q=1`)에서 `host`, `port`(기본 80), origin-form 경로(`/path?q=1`)를 추출.
  2. `Proxy-Connection`, `Proxy-Authorization` 등 hop-by-hop 프록시 헤더 제거.
  3. DoH 해석 + `public_ip` 검증 후 `TcpStream` 연결(`TCP_NODELAY`).
  4. 요청 헤더를 `Host:` 라인 중간에서 2청크로 분할 전송 후 나머지 본문과 응답을 양방향 중계.

#### (4) DoH DNS 해석 및 무한 루프 방지 (`rust/src/ech.rs` 리팩토링)
* 현재 `rust/src/ech.rs`의 `DOH_JSON_ENDPOINTS`, `doh_query()`는 호출자가 넘긴 `app.web` / `StreamProxy.client`를 사용한다.
* `app.web`에 `Proxy::custom`을 붙이면 `ech.rs`나 `dpi_proxy.rs`의 DoH 요청이 다시 DPI 프록시로 들어가는 **무한 재귀**가 발생할 수 있다.
* **해결**:
  1. `ech.rs`에 전용 정적/공유 `doh_client()` (`reqwest::Client::builder().no_proxy().connect_timeout(5s).build()`)를 두고, `ech::fetch()`와 `dpi_proxy.rs`의 A/AAAA DoH 조회가 모두 이 `no_proxy` 클라이언트를 사용하도록 통일한다.
  2. `ech.rs`에서 공용 헬퍼 `pub async fn resolve_ips_doh(host: &str) -> Vec<IpAddr>` (TTL 캐시 포함, `A` 우선 + `AAAA` 폴백)를 노출해 `dpi_proxy.rs`가 재사용한다.
  3. 방어 심층화: `DpiProxy::proxy_for_url(url)` 자체에서도 `1.1.1.1`, `1.0.0.1`, `dns.google`, `8.8.8.8`, `8.8.4.4`는 무조건 `None`(직접 연결)을 반환한다.

#### (5) 보안 및 SSRF 방어
* **로컬 포트 바인딩**: `127.0.0.1:0`(루프백 전용 + 매 시작마다 랜덤 임시 포트). 외부 네트워크(Wi-Fi/모바일)에서는 접근 불가.
* **토글 연동 생명주기**: OFF 시 `TcpListener`를 즉시 닫아 포트 자체가 열려 있지 않도록 한다.
* **엄격한 출구 IP 제한 (SSRF 방지)**:
  * 도메인 리터럴 `localhost` / `*.localhost` 차단.
  * IP 리터럴 및 DNS(DoH/시스템) 해석 결과 전체를 `crate::stream::public_ip(&ip)`로 필터링. 공개 IP가 하나도 없으면 `403 Forbidden` 반환.
  * 결과적으로 `StreamProxy`가 DPI 프록시를 경유하더라도 `PublicResolver`와 동등한 SSRF 차단 수준(루프백·RFC1918·CGNAT·링크로컬·DNS 리바인딩 방어)을 유지한다.
* **동시 연결 수 및 타임아웃 상한**:
  * 동시 터널 세마포어 상한(예: 256개), 요청 헤더 읽기 타임아웃 10초, 업스트림 TCP 연결 타임아웃 12초, 헤더 크기 상한 16 KB.
* **프록시 인증(`Proxy-Authorization`) 검토 메모**:
  * `reqwest`는 `Proxy::http(...).basic_auth(...)`를 지원하지만, Android WebView `ProxyController.addProxyRule()`은 URL 내 `user:pass@`를 지원하지 않으며 `407` 인증 챌린지는 서브워커/미디어 요청에서 호환성 이슈가 발생할 수 있다.
  * 따라서 1차 구현에서는 **루프백 전용 + 랜덤 임시 포트 + 토글 OFF 시 즉시 종료 + 공개 IP 전용 출구(SSRF 차단)** 조합으로 로컬 보안 위험을 차단한다. (같은 기기 내 다른 앱이 임시 포트를 스캔하더라도 사설망·로컬 서버·앱 API에는 접근 불가하며, 외부 인터넷만 연결 가능.)

---

### 4.2 Rust HTTP 클라이언트 동적 연동

#### 변경 대상 클라이언트 목록 (전수 조사 완료)
1. `rust/src/server.rs` — `web_client(dpi: Arc<DpiProxy>)` (`App.web`)
2. `rust/src/stream.rs` — `client(dpi: Arc<DpiProxy>)` (`StreamProxy.client`)
3. `rust/src/ipc/downloads/mod.rs` — `Manager.client`
4. `rust/src/ipc/translate/cloud.rs` — `client()` (또는 `App`에서 DPI 프록시 핸들 주입/글로벌 `OnceLock<Arc<DpiProxy>>` 참조)

#### 제외 대상 (반드시 `.no_proxy()` 유지)
* `rust/src/server.rs` — `local_client()` (`NativeBridgeServer` 호출 전용)
* `rust/src/ech.rs` — 신규 `doh_client()` (DoH 질의 전용)

#### `reqwest::Proxy::custom` 라우팅 규칙 (`DpiProxy::proxy_for_url`)
```rust
pub fn proxy_for_url(&self, url: &reqwest::Url) -> Option<String> {
    let port = self.active_port(); // AtomicU16: OFF이면 0
    if port == 0 {
        return None;
    }
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    if should_bypass(url) {
        return None;
    }
    Some(format!("http://127.0.0.1:{port}"))
}
```
* `should_bypass(url)`가 `true`를 반환하는 경우:
  * `localhost`, `*.localhost`, `127.0.0.1`, `::1`
  * 사설/링크로컬/CGNAT IP 리터럴 (`!stream::public_ip(&ip)`) → `sync.rs`(LAN 기기 동기화), `llama.rs`(로컬 AI), NAS 스트림 보호
  * DoH 엔드포인트 (`1.1.1.1`, `1.0.0.1`, `dns.google`, `8.8.8.8`, `8.8.4.4`)
* **커넥션 풀 동작**: `reqwest`/`hyper`는 프록시 URI를 풀 키에 포함하므로, 토글 ON/OFF 전환이나 포트 변경 시 이전 상태의 커넥션이 재사용되지 않고 즉시 전환된다.

#### `stream.rs`와의 상호작용 조정
* 현재 `StreamProxy::fetch()`는 `ech_first` 캐시(10분)를 유지한다.
* DPI 프록시가 켜진 상태에서 `self.client`(DPI 프록시 경유)가 성공하면 일반 스트리밍(`Body::from_stream`)으로 즉시 재생되므로 메모리 버퍼링 없이(기존 `ech::fetch`는 전체 바디를 `Vec<u8>`로 버퍼링함) 더 빠르고 안정적이다.
* DPI 토글 상태가 바뀔 때 `app.streams.clear_ech_first()`를 호출해 이전 차단 캐시를 초기화하면 전환 직후 바로 새 경로가 검증된다.

---

### 4.3 Android (Kotlin) WebView 프록시 연동

#### (1) `WebViewProxyManager.kt` (신규 헬퍼)
`androidx.webkit:webkit:1.12.1`에 이미 포함된 `ProxyController`, `ProxyConfig`, `WebViewFeature`를 사용한다(추가 Gradle 의존성 없음).

* **지원 여부 확인**: `WebViewFeature.isFeatureSupported(WebViewFeature.PROXY_OVERRIDE)`
  * 미지원 구형 WebView에서는 예외를 내지 않고 `webViewApplied = false`를 반환(Rust 백엔드/스트림 우회는 정상 동작).
* **적용 (`apply(port: Int, onDone: () -> Unit)`)**:
  ```kotlin
  val config = ProxyConfig.Builder()
      .addProxyRule("http://127.0.0.1:$port")
      .addBypassRule("127.0.0.1")
      .addBypassRule("localhost")
      .addBypassRule("[::1]")
      .addBypassRule("<local>")
      .addBypassRule("10.*")
      .addBypassRule("192.168.*")
      .addBypassRule("172.16.*") // 172.16.* ~ 172.31.*
      .addBypassRule("169.254.*")
      .build()
  ProxyController.getInstance().setProxyOverride(config, mainExecutor, onDone)
  ```
* **해제 (`clear(onDone: () -> Unit)`)**:
  ```kotlin
  ProxyController.getInstance().clearProxyOverride(mainExecutor, onDone)
  ```
* **비동기 완료 대기**: `NativeBridgeServer`의 `/network/dpi-proxy` 핸들러는 `CompletableFuture`로 `setProxyOverride`/`clearProxyOverride` 완료를 최대 3초 대기한 뒤 응답해, 토글 직후 프론트엔드 요청이 이전 프록시 상태로 나가는 경쟁 조건을 방지한다.

#### (2) `NativeBridgeServer.kt` & `MainActivity.kt` 연동
* **Bridge 라우트 추가** (`NativeBridgeServer.kt`):
  * `POST /network/dpi-proxy` — 요청 `{ "enabled": true, "port": 54321 }` → `delegate?.onDpiProxyChanged(enabled, port)` 호출, `{ "ok": true, "webViewSupported": true, "webViewApplied": true }` 반환.
* **초기 부팅 순서 (경쟁 조건 방지)**:
  1. Rust `server::serve()`가 시작 직후 `<user_data>/dpi-proxy.json`을 읽는다.
  2. `enabled == true`이면 `dpi_proxy.start()`로 포트를 연 뒤, `/ready` 페이로드에 `"dpiProxyPort": port`를 함께 보낸다.
  3. `MainActivity.onServerReady(port, url, dpiProxyPort)`에서:
     * `dpiProxyPort > 0`이면 `WebViewProxyManager.apply(dpiProxyPort)` 완료 콜백 안에서 `mainWebView.loadUrl(url)` 실행.
     * `dpiProxyPort == 0`이면 기존과 동일하게 즉시 `mainWebView.loadUrl(url)` 실행.
* **`MainActivity.kt`의 `shouldInterceptRequest` 유지**:
  * 기존 `ohli24.com`, `linkani.tv`, `reanime.cz` 인터셉트(`/__lilac_ech`)는 그대로 둔다. `/__lilac_ech` 내부의 폴백(`app.web`)도 DPI 프록시를 타게 되므로 ECH 미지원 하위 도메인까지 보완된다.
* **ExoPlayer (`NativePlayerController.kt`)**:
  * 모든 원격 재생 스트림은 이미 Rust `wrap_url`을 거쳐 `http://127.0.0.1:<appPort>/__lilac_stream`으로 전달되므로 추가 변경 없이 DPI 프록시 혜택을 받는다.

---

### 4.4 IPC 채널 및 프론트엔드 설정 UI

#### (1) IPC 채널 (`rust/src/ipc/mod.rs`, `rust/src/ipc/dpi.rs`, `preload-android.js`)
| 채널명 | 인자 | 반환값 | 설명 |
|---|---|---|---|
| `dpi:status` | 없음 | `{ enabled, mode, splitPos, doh, port, active, webViewSupported, webViewApplied, stats: { connections, tlsSplit, httpSplit, errors } }` | 현재 상태 및 통계 조회 |
| `dpi:set` | `{ enabled?, mode?, splitPos?, doh? }` | `dpi:status`와 동일 | 설정 저장 + 프록시 시작/재시작/종료 + Kotlin WebView 적용 |
| `dpi:test` | `url?` (기본: 차단 확인용 HTTPS 호스트 또는 사용자 선택) | `{ ok, status, elapsedMs, viaProxy, error? }` | 현재 설정으로 실제 연결 진단 |

`preload-android.js`의 `window.lilac`에 노출:
* `dpiStatus: () => invoke('dpi:status')`
* `setDpiSettings: (opts) => invoke('dpi:set', opts)`
* `testDpiProxy: (url) => invoke('dpi:test', url)`

#### (2) 설정 UI (`index.html`, `app.js`, `settings.css`)
새 탭을 늘리지 않고 **설정 > 일반 (`data-settings-pane="general"`)** 하단에 **네트워크 / DPI 우회** 영역을 배치한다.

* **메인 토글 (`#dpiBypassEnabled`, `label.setting-switch`)**:
  * 제목: **DPI 우회 (로컬 프록시)**
  * 설명: `차단된 사이트와 영상 서버에 VPN 없이 접속합니다. 끄면 기본 연결을 사용합니다.`
* **상세 옵션 (토글 ON일 때만 펼쳐 표시, `#dpiBypassDetails`)**:
  * **우회 방식 (`choice-row`)**: `TLS 레코드 분할 (권장)` (`tlsrec`) / `TCP 청크 분할` (`split`)
  * **DoH DNS 사용 (`setting-switch`)**: `통신사 DNS 차단을 피해 Cloudflare·Google DoH로 주소를 찾습니다.` (기본 ON)
  * **상태 표시 + 연결 테스트 버튼**:
    * 예: `실행 중 · 포트 54321 · WebView 적용됨` / `꺼짐`
    * `[연결 테스트]` 버튼: 클릭 시 테스트 결과(성공·응답 시간 또는 오류 메시지)를 인라인 표시.
* **UX 디테일**:
  * 토글 변경 중에는 체크박스를 잠시 `disabled` 처리해 연타로 인한 중복 리스너 기동/해제를 방지(`#trayMode` 패턴과 동일).
  * Android WebView가 `PROXY_OVERRIDE`를 지원하지 않는 구형 기기라면 상태 문구에 `앱 백엔드만 적용 (WebView 미지원)`을 안내.

---

## 5. 단계별 구현 순서

| 단계 | 작업 내용 | 주요 파일 |
|---|---|---|
| **Phase 1** | **DoH 공용화 & 순수 Rust DPI 프록시 코어 구현** | `rust/src/ech.rs`, `rust/src/dpi_proxy.rs`, `rust/src/lib.rs` |
| | - `ech.rs`에 전용 `no_proxy` `doh_client()` 분리 및 `resolve_ips_doh()` 노출 | |
| | - `dpi_proxy.rs`: `DpiProxy` 상태 관리, `127.0.0.1:0` 리스너, `CONNECT` 핸들러, SNI 오프셋 파싱, `tlsrec`/`split` 분할, 대용량 ClientHello 버퍼링, 평문 HTTP 분할, `public_ip` SSRF 차단, 연결 통계 | |
| **Phase 2** | **Rust 서버 & 전체 HTTP 클라이언트 연동 + IPC** | `rust/src/server.rs`, `rust/src/stream.rs`, `rust/src/ipc/mod.rs`, `rust/src/ipc/dpi.rs`, `rust/src/ipc/downloads/mod.rs`, `rust/src/ipc/translate/cloud.rs` |
| | - `<user_data>/dpi-proxy.json` 영속화, 부팅 시 자동 기동 | |
| | - `App.web`, `StreamProxy.client`, `downloads::Manager.client`, `translate::cloud::client()`에 `Proxy::custom` 연결 | |
| | - `dpi:status`, `dpi:set`, `dpi:test` IPC 구현 및 `/ready`에 `dpiProxyPort` 추가 | |
| **Phase 3** | **Android Kotlin `ProxyController` 연동** | `WebViewProxyManager.kt`(신규), `NativeBridgeServer.kt`, `MainActivity.kt` |
| | - `WebViewProxyManager` 구현 (bypass 목록 포함) | |
| | - `/network/dpi-proxy` 브리지 엔드포인트 및 `onServerReady` 부팅 순서 연동 | |
| **Phase 4** | **설정 UI 토글 & 상태/테스트 연결** | `preload-android.js`, `src/index.html`, `src/app.js`, `src/settings.css` |
| | - 일반 설정 내 DPI 우회 토글·모드 선택·DoH 스위치·상태/테스트 버튼 추가 | |
| **Phase 5** | **자동화 테스트 & 실기기 검증** | `rust/src/dpi_proxy.rs` (`#[cfg(test)]`), release APK 실기기 테스트 |

---

## 6. 검증 및 테스트 계획

### 6.1 Rust 단위·통합 테스트 (`cargo test --lib`)
1. **SNI 파서 테스트**: 표준 TLS 1.2/1.3 ClientHello 및 2KB 이상 Post-Quantum ClientHello 바이트열에서 SNI 호스트명 오프셋이 정확히 탐지되는지 검증.
2. **TLS 레코드 분할 테스트**: `split_tls_record()`가 생성한 2개 레코드를 이어 붙여 복원하면 원본 ClientHello와 바이트 단위로 100% 일치하는지, 각 레코드 헤더 길이 필드가 정확한지 검증.
3. **로컬 종단간(E2E) 프록시 테스트**: 로컬 목업 TLS 서버(`tokio-rustls` 또는 원시 TCP 서버)에 `reqwest` (`Proxy::custom`)로 접속해:
   * 토글 OFF → 프록시 미경유 확인.
   * 토글 ON → 프록시 경유, 업스트림이 분할된 2개의 TLS 레코드(`0x16 ...`, `0x16 ...`)를 수신하고 정상 응답 반환 확인.
   * 토글 OFF → 포트 닫힘 및 연결 거부 확인, `reqwest`는 즉시 직결로 복귀.
4. **SSRF 차단 테스트**: `CONNECT 127.0.0.1:80`, `CONNECT 192.168.0.1:443`, `CONNECT localhost:443`, `CONNECT [::1]:443`, 사설 IP로 해석되는 도메인이 모두 `403 Forbidden`으로 차단되는지 검증.
5. **무한 루프 방지 테스트**: `proxy_for_url`이 `127.0.0.1`, `192.168.1.10`, `https://1.1.1.1/dns-query`, `https://dns.google/resolve`에 대해 `None`을 반환하는지 검증.

### 6.2 Android 실기기 검증 체크리스트 (모바일 데이터 LTE/5G + Wi-Fi)
1. **기본 회귀(토글 OFF)**: 기존 앱 부팅, 홈 목록, 재생, 다운로드, 기기 동기화(LAN), 로컬 AI 번역, 크롬캐스트가 이전과 완전히 동일하게 동작.
2. **토글 ON 전환**:
   * 권한 팝업·VPN 아이콘 없이 즉시 켜짐.
   * 기존 VPN 앱(예: AdGuard)과 충돌 없음.
   * 차단 사이트(애니24, 링크애니, RE:Anime, ECH 미지원 CDN, HiddenWebView 임베드 플레이어) 정상 로드 및 재생.
   * 일반 사이트(YouTube/AniList/TMDB/GitHub 업데이트 확인) 정상 동작(호환성 깨짐 없음).
3. **네이티브 ExoPlayer + 일반 `<video>` + 다운로드**: 모두 토글 ON 상태에서 정상 스트리밍·탐색·다운로드 완료.
4. **LAN 기능 유지**: 토글 ON 상태에서도 기기 동기화(LAN IP), 로컬 AI(`127.0.0.1`), 크롬캐스트 정상 동작.
5. **재시작 영속성**: 토글 ON 상태로 앱 완전 종료 후 재실행 시 부팅 직후부터 프록시 + WebView 오버라이드가 자동 복원됨.
6. **토글 반복 전환**: ON ↔ OFF를 빠르게 10회 전환해도 포트 누수·데드락·WebView 멈춤 없음.

---

## 7. 알려진 제약 및 추후 확장 여지
* **QUIC(HTTP/3) 관련**: WebView가 HTTP/3(UDP 443)을 시도할 때 `ProxyController`에 HTTP 프록시가 설정되면 Chromium은 자동으로 프록시 경유 TCP `CONNECT`를 사용하므로 UDP 우회 누수가 발생하지 않는다.
* **극단적 ISP DPI 대응**: 만약 특정 통신사/사이트에서 `tlsrec`·`split`만으로 부족한 경우가 발견되면, 추후 `dpi-proxy.json`의 `mode`에 `oob`(TCP Out-of-Band 1바이트)나 다중 레코드 분할(`multi-tlsrec`, 3~4조각)을 Rust 코드 몇 줄로 쉽게 추가할 수 있다.
* **도메인별 화이트/블랙리스트(선택)**: 기본은 전체 외부 트래픽 적용으로 단순하게 시작하되, 특정 사이트 호환성 문제가 생기면 추후 예외 도메인 목록(`bypassDomains`)만 설정에 추가할 수 있도록 `should_bypass()` 구조를 열어 둔다.
