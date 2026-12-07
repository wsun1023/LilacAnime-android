# `/__lilac_stream` 인증·SSRF 차단 계획서

> SECURITY_CHANGES.md 4.1-1 **[높음]** 항목의 작업 계획. 작성: 2026-12-07, 대상 브랜치 `main_1207`.

## 1. 목표

`/__lilac_stream`은 사이트의 HLS·MP4를 Referer 등 헤더를 붙여 대신 받아 주는 프록시다. 지금은 다음 세 가지가 열려 있다.

| 문제 | 위치 | 위험 |
|---|---|---|
| 토큰 인증 예외 | `rust/src/server.rs:218` `needs_auth()` 예외 목록 | 같은 폰의 다른 앱이나 웹 페이지가 `127.0.0.1:38917`로 아무 URL이나 대신 요청 가능 |
| CORS `*` | `rust/src/stream.rs:153` `cors()`, `:318` Expose-Headers | 외부 웹 페이지가 프록시 응답 본문을 읽을 수 있음 |
| 대상 주소 무제한 | `rust/src/stream.rs:275` `handle()`은 `http(s)`인지만 확인 | 루프백·사설 IP(공유기 관리 페이지, 로컬 llama.cpp 서버 등)로 요청하는 SSRF |

완료 조건: 위 세 가지를 막으면서 앱 재생, 크롬캐스트, 다운로드가 기존과 똑같이 동작한다.

## 2. 현재 구조 (조사 결과)

**`/__lilac_stream`을 호출하는 쪽**

| 호출자 | 방식 | 인증 적용 후 |
|---|---|---|
| 앱 페이지(hls.js, `<video>`) | 같은 출처 `http://127.0.0.1:<port>` 요청 | `lilac_auth` 쿠키(HttpOnly, SameSite=Strict)가 자동으로 붙음 → 동작해야 함 (**기기 확인 필요**: `<video>` 미디어 요청과 hls.js 워커 요청에 쿠키가 실리는지) |
| 캐스트 게이트웨이 | `cast_gateway.rs` `relay()`가 `x-lilac-token` 헤더를 붙여 중계 | 이미 토큰을 보냄 → 영향 없음 |
| Rust 내부 요청 | `App::local_auth()` 사용(`misc.rs`, `play/mod.rs`, `subfile.rs`, `subsync/audio.rs`) | 토큰 자동 부착 → 영향 없음 |
| Kotlin | 호출 없음(`/__lilac_cast_event`, `/__lilac_wv_event`, `/__lilac_ech`만 사용) | 해당 없음 |
| 다운로드(`downloads/hls.rs:259`) | `self.client.get(url)`, 토큰 없음 | **확인 필요**: 다운로드 작업에 `/__lilac_stream` 주소가 넘어오는 경로가 있는지. 있으면 401로 실패함 |

**주소를 감싸는 곳 (`wrap_url`)**
- `server.rs:446` `stream_answer()`: `provider:resolve` 등의 응답 URL을 프록시 주소로 바꿈.
- `cast_gateway.rs:353`: 캐스트할 소스를 프록시 주소로 바꿈.

**요청을 보내는 클라이언트**
- `StreamProxy::new(web.clone())`(`server.rs:99, 171`): 앱 공용 `web_client()`를 그대로 씀. 리다이렉트를 최대 10번 자동으로 따라감(`server.rs:134`).
- 실패하면 `crate::ech::fetch`로 한 번 더 시도(`stream.rs:269`). 이 경로도 같은 검사가 필요함.
- 게이트웨이는 응답 헤더를 직접 만들고 업스트림의 CORS 헤더를 옮기지 않음(`cast_gateway.rs:329~334`) → stream.rs의 CORS를 없애도 게이트웨이 CORS는 유지됨.

## 3. 변경 계획

### Step 1. 인증 적용 — `rust/src/server.rs`
- `needs_auth()` 예외 목록에서 `"/__lilac_stream"` 제거.
- 기존 테스트 `assert!(!needs_auth("/__lilac_stream"))`(`server.rs:717`)를 `assert!(needs_auth(...))`로 변경.

### Step 2. CORS 제거 — `rust/src/stream.rs`
- `cors()`의 `Access-Control-Allow-Origin: *`와 `Access-Control-Expose-Headers` 제거. 앱 페이지는 같은 출처라 필요 없음.
- 캐스트 수신기는 게이트웨이의 CORS를 받으므로 영향 없음.

### Step 3. 대상 주소 제한(SSRF) — `rust/src/stream.rs`, `rust/src/server.rs`
1. **스트림 전용 HTTP 클라이언트**를 만든다. 앱 공용 `web_client()`는 동기화(`sync.rs`)처럼 LAN 주소를 써야 하는 기능도 쓰므로 공용 클라이언트를 바꾸지 않는다.
2. 이 클라이언트에 **사설 주소를 걸러 내는 DNS 리졸버**(`reqwest::dns::Resolve` 구현)를 붙인다. 도메인이 사설 IP로 풀리면 연결 자체를 하지 않으므로 다음을 한 번에 막는다.
   - 사설 IP로 풀리는 도메인
   - 공개 주소에서 사설 주소로 넘기는 리다이렉트
   - DNS 리바인딩(검사와 연결 사이에 IP가 바뀌는 공격)
3. 리졸버를 거치지 않는 **IP 직접 주소**(`http://192.168.0.1/` 등)와 `localhost`는 `handle()` 시작 부분과 리다이렉트 정책(`Policy::custom`)에서 따로 막는다.
4. ECH 재시도(`ech::fetch`) 전에도 같은 검사를 한다.
5. 차단할 대역:
   - IPv4: `0.0.0.0/8`, `10/8`, `100.64/10`(CGNAT), `127/8`, `169.254/16`, `172.16/12`, `192.168/16`, `224/4`(멀티캐스트), `255.255.255.255`
   - IPv6: `::`, `::1`, `fc00::/7`, `fe80::/10`, `ff00::/8`, IPv4-mapped(`::ffff:a.b.c.d`)는 IPv4 규칙으로 판정
6. 차단 시 `403 Forbidden`과 `[stream] blocked <host>` 경고 로그를 남긴다.

### Step 4. LAN 직접 스트림 처리 — `rust/src/stream.rs` `wrap_url()`
- 사용자가 "직접 스트림" 칸에 LAN 주소(예: 집 NAS의 `http://192.168.0.10/video.m3u8`)를 넣으면 지금은 프록시를 거친다. Step 3 이후에는 차단된다.
- 처리: 사설 IP 직접 주소는 감싸지 않고 원래 주소를 그대로 돌려줘서 페이지가 바로 재생하게 한다. CSP의 `media-src`와 `connect-src`가 `http:`를 이미 허용한다.
- 영향: LAN 스트림에는 Referer 같은 사이트 헤더를 붙일 수 없다. LAN 서버에는 대개 필요 없다.

## 4. 테스트 계획

**단위 테스트 (`cargo test --lib`)**
- `needs_auth("/__lilac_stream")` → `true`.
- 주소 판정 함수: 공개 IP와 도메인은 허용하고, 2-5의 대역과 `localhost`, `LOCALHOST.`, `[::1]`, `::ffff:127.0.0.1`은 차단.
- `handle()`: `?url=http://127.0.0.1:1/x` → 403, `?url=http://10.0.0.1/x` → 403.
- 리졸버: 사설 IP만 돌려주는 이름은 연결 실패, 공개와 사설이 섞이면 공개만 남김.
- `wrap_url()`: 사설 IP 주소는 그대로 반환하고 공개 주소는 프록시 주소로 감쌈.
- 기존 `rewrite_m3u8` 테스트(`stream.rs:351~355`)와 게이트웨이 테스트는 그대로 통과해야 함.
- 참고: 로컬 테스트 서버(`127.0.0.1`)를 업스트림으로 쓰는 테스트가 생기면 차단에 걸리므로, `#[cfg(test)]`에서만 루프백을 허용하는 스위치를 둔다.

**기기 확인 (release APK)**
1. Miruro 재생: `__lilac_stream`, `.jpg`로 위장한 TS, 오디오 분리 HLS.
2. 애니24·Linkkf 재생: 플레이어 헤더가 적용되는지.
3. RE:Anime(`__flix`): 이번 변경과 관계없어야 함.
4. 크롬캐스트로 Miruro 전송: 게이트웨이 → 토큰 헤더 → `/__lilac_stream` 경로.
5. 에피소드 다운로드(Miruro, 애니24): 다운로드가 `/__lilac_stream`을 쓰는지 확인.
6. "직접 스트림"에 공개 HTTPS 주소와 LAN 주소를 넣어 재생.
7. 로그에 `[auth] denied ... /__lilac_stream`, `[stream] blocked`가 정상 재생 중에 나오지 않는지(`adb logcat -s LilacRust`).

## 5. 수정 대상 파일

| 파일 | 변경 |
|---|---|
| `rust/src/server.rs` | `needs_auth()` 예외 제거, 스트림 전용 클라이언트로 `StreamProxy::new()` 호출, 테스트 수정 |
| `rust/src/stream.rs` | CORS 제거, 주소 판정 함수, 리졸버, 리다이렉트 정책, ECH 전 검사, `wrap_url()` LAN 예외, 테스트 |
| `SECURITY_CHANGES.md` | 4.1-1 완료 처리 |

`Cargo.toml`은 바꾸지 않는다(`reqwest`의 `dns::Resolve`와 `std::net`으로 충분).

## 6. 위험과 되돌리기

- **가장 큰 위험:** `<video>`나 hls.js 요청에 인증 쿠키가 실리지 않아 재생이 전부 401로 실패하는 경우. 기기 확인 1번에서 바로 드러난다.
  - 대안: 토큰을 쿠키 대신 `wrap()`이 만드는 주소의 쿼리(`&t=`)로 넘긴다. 이 경우 주소가 로그나 캐스트에 남지 않도록 주의해야 한다.
- 다운로드가 `/__lilac_stream`을 쓰면 다운로드 요청에 `local_auth()`를 붙인다.
- 되돌리기: Step 1~4를 커밋 하나로 묶으면 `git revert` 한 번으로 원래대로 돌아간다.

## 7. 결정이 필요한 사항

1. LAN 직접 스트림을 Step 4처럼 "프록시 없이 직접 재생"으로 허용할지, 아예 막을지.
2. `100.64/10`(CGNAT) 차단 여부: Tailscale 같은 VPN의 주소 대역이다. 이 대역의 미디어 서버를 프록시로 보는 일이 없다면 차단한다.
