# Chromecast 전송 계획서 (Android)

## 1. 목표
- 플레이어에서 재생 중인 회차(스트리밍 / 다운로드)를 Chromecast·Google TV로 보낸다.
- 자막(한국어·번역본·Whisper 결과)을 함께 보낸다.
- 휴대폰은 리모컨 역할을 한다. 재생/일시정지/탐색/배속, OP·ED 건너뛰기, 다음 화 자동 재생, 시청 기록 저장까지 한다.
- 범위 밖: Anime4K 업스케일, ASS 효과(1차에서는 제외하고 6단계에서 검토), Google Play 서비스가 없는 기기.

## 2. 현재 구조에서 걸리는 점
| 항목 | 현재 | Chromecast에서 생기는 문제 |
|---|---|---|
| 앱 서버 | `rust/src/server.rs`가 `127.0.0.1`에만 bind | Chromecast가 휴대폰에 접속할 수 없다 |
| 스트림 프록시 | `/__lilac_stream`(`stream.rs`)이 Referer·Origin·Cookie를 붙이고, `rewrite_m3u8`가 모든 URL을 `http://127.0.0.1:<port>`로 바꾼다 | CDN에 직접 보내면 헤더가 없어 막히고, 바꾼 주소는 Chromecast에서 보면 자기 자신(localhost)이다 |
| ECH 사이트 | `/__lilac_ech`(`ech.rs`)를 거쳐서 받는다 | Chromecast는 ECH 우회를 못 하므로 반드시 휴대폰을 거쳐야 한다 |
| 다운로드 파일 | `/__lilac_file` | LAN으로 Range 요청에 응답해야 한다 |
| 자막 | 스타일이 있는 ASS는 JASSUB(`ass-renderer.js`), 나머지는 VTT 트랙. 번역·Whisper는 줄 단위로 점점 채워진다 | Default Media Receiver는 WebVTT만 지원하고, 재생 중에는 트랙 내용을 바꿀 수 없다 |
| 네이티브 | `NativeBridgeServer.kt` 라우트 방식. Cast SDK 의존성 없음(minSdk 26) | Cast SDK, MediaRouter, 경로 선택 UI가 필요하다 |

**결론**: 휴대폰을 LAN 미디어 서버(게이트웨이)로 쓰는 방식이 유일하게 현실적이다. Chromecast가 원본 URL을 직접 받는 방식은 헤더·ECH·CORS 때문에 쓸 수 없다.

## 3. 구조
```
[WebView 플레이어] --cast:* IPC--> [Rust ipc/cast.rs] --bridge /cast/*--> [Kotlin CastManager (Cast SDK)]
                                          |                                        |
                                   [Cast 게이트웨이]  <---- HTTP(LAN, 토큰) ----  [Chromecast 수신기]
                                   0.0.0.0:<임의 포트>
                                   /c/<token>/stream?h=..  (stream.rs 재사용, m3u8 재작성)
                                   /c/<token>/file?..       (다운로드 파일, Range)
                                   /c/<token>/sub/<n>.vtt   (변환된 자막)
```
- 수신기: 1차는 **Default Media Receiver**(앱 ID `CC1AD845`)로 하고, 등록·호스팅 없이 시작한다.
- 상태 이벤트(진행 위치, 재생 상태, 세션 종료)는 Kotlin에서 bridge, Rust를 거쳐 `/__lilac_events`로 JS에 전달한다.

## 4. 단계별 계획

### 0단계: PoC 검증 (가장 먼저, 0.5~1일)
기존 프록시 URL을 LAN IP로 바꿔 Default Media Receiver에 하드코딩으로 load해 보고, 다음을 확인한다.
1. https 수신기 페이지가 `http://<휴대폰 IP>` 미디어를 받는지 (mixed content). **가장 큰 위험 요소다.**
2. HLS(+AES-128 키), MP4 Range 탐색이 되는지, CORS 헤더가 충분한지(`Access-Control-Allow-Origin: *`, Range·Content-Range 노출).
3. 사이트별로 Re:Anime, Miruro, Linkkf, Ohli24, Animenosub, ECH 경유 사이트를 하나씩 재생해 본다.

→ 1번이 실패하면 이 계획은 6단계(커스텀 수신기)를 1차 범위로 옮겨야 하므로 다시 검토한다.

### 1단계: 네이티브 Cast 계층 (Kotlin, 1~2일)
- 의존성: `com.google.android.gms:play-services-cast-framework`, `androidx.mediarouter:mediarouter`.
- `CastOptionsProvider`(수신기 ID, 알림·잠금화면 컨트롤 활성화)를 만들고 manifest에 등록한다.
- `CastManager.kt`: `CastContext`, `SessionManagerListener`, `RemoteMediaClient`를 감싼다.
- `NativeBridgeServer.kt` 라우트를 추가한다.
  - `/cast/available`: Play 서비스 여부와 기기 검색 결과. 없으면 버튼을 숨긴다.
  - `/cast/choose`: `MediaRouteChooserDialog` / `MediaRouteControllerDialog`를 띄운다. UI가 WebView라서 `MediaRouteButton` 대신 대화상자를 직접 쓴다.
  - `/cast/load`: url, contentType, 제목, 포스터, 시작 위치, 자막 트랙, 스타일
  - `/cast/control`: play, pause, seek, rate, stop, 트랙 선택
  - `/cast/lan-ip`: `ConnectivityManager`/`LinkProperties`에서 Wi-Fi IPv4를 구한다.
- 전송 중에는 `WifiLock`과 기존 FOREGROUND_SERVICE_MEDIA_PLAYBACK 서비스를 유지해 화면이 꺼져도 게이트웨이가 살아 있게 한다.

### 2단계: Cast 게이트웨이 (Rust, 2~3일)
- `rust/src/cast_gateway.rs`(신규): 세션을 시작할 때만 `0.0.0.0:<임의 포트>`에 두 번째 리스너를 열고, 세션이 끝나면 닫는다.
- 경로를 `/c/<token>/…`로 제한하고, 토큰은 세션마다 새로 만드는 128비트 랜덤 값이다. IPC, storage, index 같은 기존 라우트는 절대 노출하지 않는다.
- `stream.rs`를 재사용한다.
  - `rewrite_m3u8`에 base(호스트:포트 + 토큰 경로)를 인자로 받는 변형을 추가한다. 지금은 `127.0.0.1:port`로 고정돼 있다.
  - 헤더 저장소(`hid`)를 세션 동안 유지하고 만료를 막는다.
- 다운로드 파일은 `/__lilac_file` 로직을 재사용하고 Range/206을 보장한다.
- 단위 테스트: LAN base로 m3u8 재작성, 잘못된 토큰이면 403.

### 3단계: 자막 변환 (Rust, 2일)
- `rust/src/ipc/cast_subs.rs`(신규): ASS·SRT·VTT를 Chromecast용 WebVTT로 바꾼다.
  - ASS: 태그를 제거하고 `\N`을 줄바꿈으로, `\an8`은 `line:0`으로 바꾼다. 효과·간판 자막은 버리거나(옵션) 위쪽에 배치한다.
  - 앱의 자막 싱크 오프셋(ms)을 큐 시간에 반영한다.
  - 「효과음·화자 이름 빼기」 같은 기존 정리 규칙을 그대로 적용한다.
- 스타일: 앱의 VTT 설정(크기, 굵게, 테두리)을 `TextTrackStyle`(fontScale, edgeType=OUTLINE, edgeColor)로 옮긴다.
- 진행 중인 번역·Whisper 처리
  - 기본: 지금까지 번역된 줄과 원문을 섞어 보낸다. 번역이 일정 비율 진행될 때마다 현재 위치에서 `load`를 다시 한다(1~2초 끊김). 다시 load하는 주기는 설정으로 조절한다.
  - 다음 화는 미리 번역(기존 `prepareNextCloud`, 로컬 AI 사전 번역)을 해 둬서 처음부터 완성본으로 보낸다.

### 4단계: 플레이어 연동 (JS, 2~3일)
- 플레이어 컨트롤에 Cast 버튼을 둔다(`player.js`, `player-android.css`). 기기가 있을 때만 보인다.
- 전송을 시작하면 로컬 `<video>`를 일시정지하고 현재 위치에서 원격 재생을 시작한다. 화면은 「TV에서 재생 중」 오버레이와 리모컨 UI로 바꾼다.
- 제스처·버튼이 원격을 조작하게 한다. 탐색, 배속, 자막 켜기/끄기·트랙 변경, 싱크 조절(VTT를 다시 만들어 다시 load)이 대상이다.
- 진행 이벤트로 시청 기록과 이어보기 위치를 저장한다. 기기 동기화에도 반영된다.
- OP/ED: 기존 구간 데이터로 「건너뛰기」 버튼을 누르면 seek하고, 자동 건너뛰기 설정을 따른다.
- 다음 화: FINISHED 이벤트가 오면 다음 화를 resolve하고 load한다(자동 재생 설정을 따른다).
- 전송을 끝내면 원격 위치에서 로컬 재생을 이어간다.
- MediaSession: 전송 중에는 Cast SDK 알림이 잠금화면 컨트롤을 맡도록 기존 `mediaSession` 핸들러를 끈다.

### 5단계: 예외 처리·마무리 (1~2일)
- AP 격리, 게스트 Wi-Fi, VPN 때문에 Chromecast가 게이트웨이에 접속하지 못하면 load 오류를 감지해 「같은 Wi-Fi인지 확인」 안내를 띄운다.
- Wi-Fi가 바뀌거나 IP가 바뀌면 세션을 종료하고 안내한다.
- 스트림 URL이 만료되면 `provider:resolve`를 다시 호출해 현재 위치에서 다시 load한다.
- 세션 도중 앱 프로세스가 죽은 뒤 복귀하면 Cast SDK 세션 재개(resume)에 맞춰 게이트웨이를 다시 연다.

### 6단계(선택): 커스텀 수신기
- 하는 일: ASS 원본 렌더링(JASSUB를 수신기에 넣음), 번역 줄 실시간 반영(커스텀 메시지 채널), 끊김 없는 자막 교체.
- 필요한 것: Cast 개발자 등록(1회 $5), HTTPS 수신기 호스팅(GitHub Pages 등), 미게시 상태에서 테스트 기기 시리얼 등록.
- 0단계에서 mixed content가 막히면 이 단계가 필수가 될 수 있다(수신기에서 처리 방식이 달라짐).

## 5. 수정·추가 파일
| 파일 | 내용 |
|---|---|
| `app/build.gradle.kts` | Cast·MediaRouter 의존성 |
| `app/src/main/AndroidManifest.xml` | `OptionsProvider` meta-data |
| `app/…/CastManager.kt`, `CastOptionsProvider.kt` (신규) | Cast 세션·제어 |
| `app/…/NativeBridgeServer.kt` | `/cast/*` 라우트 |
| `rust/src/cast_gateway.rs` (신규), `rust/src/stream.rs` | LAN 게이트웨이, m3u8 base 인자화 |
| `rust/src/ipc/cast_subs.rs` (신규), `rust/src/ipc/mod.rs` | 자막 변환, `cast:*` 명령 |
| `assets/nodejs-project/src/player.js`, `app.js`, `player-android.css` | 버튼, 원격 모드 UI, 이벤트 처리 |

## 6. 위험 요소
| 위험 | 영향 | 대응 |
|---|---|---|
| 수신기가 http 미디어를 거부 (mixed content) | 높음 | 0단계에서 먼저 검증하고, 실패하면 6단계 우선 |
| LAN에 서버가 노출됨 | 중간 | 세션 동안에만 bind, 토큰 경로, 게이트웨이 라우트만 허용 |
| 사이트 CDN의 IP·세션 제한 | 중간 | 모든 요청이 휴대폰을 거치므로 출발 IP는 그대로다. 사이트별로 확인 |
| 진행 중 번역 반영 시 끊김 | 낮음 | 다시 load하는 주기 조절, 다음 화 미리 번역 |
| 휴대폰 배터리·발열 (프록시 상주) | 낮음 | 세그먼트를 그대로 중계하므로 재인코딩은 없다 |
| GMS 없는 기기 | 낮음 | 버튼 숨김 |

## 7. 테스트
- Rust 단위 테스트: m3u8 LAN 재작성, 토큰 검사, ASS→VTT 변환(태그, `\N`, `\an8`, 오프셋).
- 실기기 수동 매트릭스: 사이트 6종 + 다운로드 파일 × {HLS, AES-128, MP4} × {한국어 자막, 번역 중, Whisper}. 화면 끄기, 전송 중 다음 화, 전송 종료 후 이어보기도 확인한다.
- 에뮬레이터에서는 Cast 기기 검색이 안 되므로 실기기와 Chromecast(또는 Google TV)가 필요하다.

## 8. 예상 일정
| 단계 | 기간 |
|---|---|
| 0 PoC | 0.5~1일 |
| 1 네이티브 | 1~2일 |
| 2 게이트웨이 | 2~3일 |
| 3 자막 | 2일 |
| 4 플레이어 연동 | 2~3일 |
| 5 마무리 | 1~2일 |
| **합계 (6단계 제외)** | **약 9~13일** |
