# 만화·소설 리더 및 Mangayomi / LNReader JS 확장 호환 구현 계획서

> 작성: 2026-12-17  
> 방식: **Rust 내장 QuickJS-NG(`rquickjs`) 격리 런타임 + 기존 WebView UI 확장 + 공용 로컬/네트워크 백엔드**  
> 참고: [01826B/mangayomi-glitch (`glitch-github`)](https://github.com/01826B/mangayomi-glitch/tree/glitch-github) (Apache-2.0 — 로직/계약 참고용, 코드 직접 차용 시 라이선스 고지 유지)

---

## 1. 목표 및 배경

### 1.1 왜 이 방식으로 설계하는가
`LilacAnime-android`는 **Kotlin(WebView 호스트) + HTML/CSS/JS 프론트엔드 + Rust `axum` 백엔드 + C++ JNI** 구조다. 반면 `mangayomi-glitch`는 **Flutter / Dart** 기반이다. Flutter 엔진을 Add-to-App으로 임베드하면 APK 크기·빌드 복잡도·이중 상태 관리 부담이 크게 늘어나므로, 기존 `LilacAnime` 아키텍처 위에 만화·소설 기능과 JS 확장 런타임을 네이티브하게 통합한다.

### 1.2 목표 완료 조건
1. **만화·소설 열람(로컬 + 온라인):** `CBZ / CBR / CB7 / EPUB / TXT` 로컬 파일과 사용자가 등록한 **Mangayomi JS / LNReader JS** 확장을 통해 작품을 탐색·열람·이어보기할 수 있다.
2. **네트워크·우회 자동 통합:** 모든 확장 HTTP 요청과 이미지 로드는 기존 [rust/src/ech.rs](../rust/src/ech.rs)(DoH+ECH) 및 [rust/src/dpi_proxy.rs](../rust/src/dpi_proxy.rs)(로컬 DPI 우회 프록시)를 자동으로 경유한다.
3. **강력한 샌드박스 보안:**
   * 서드파티 확장 JS는 메인 WebView·`localStorage`·`lilac_auth` 쿠키·`x-lilac-token`·파일시스템에 접근할 수 없다.
   * [index.html](../app/src/main/assets/nodejs-project/src/index.html)의 CSP(`script-src 'self' 'wasm-unsafe-eval'`)를 완화하지 않는다.
   * 모든 확장 요청·이미지 프록시·리다이렉트 hop에 `stream::public_ip` SSRF 차단을 강제한다.
   * 소설 HTML은 WebView 렌더링 전 Rust에서 엄격히 새니타이징한다(XSS 차단).
4. **기존 기능 100% 하위 호환:** 기존 애니 목록·시청 기록·다운로드·AniList·기기 동기화 스키마를 깨뜨리지 않는다.
5. **PC 자동화 테스트:** 확장 런타임·파서·새니타이저·SSRF 필터를 `cargo test --lib`로 Android 기기 없이 검증할 수 있다.

### 1.3 비목표 (이번 범위 제외)
* **Dart 확장 / Mihon APK 확장 / Aidoku WASM 확장:** 별도 런타임 부담이 크므로 제외(필요 시 후속 단계에서 `wasmi` 기반 Aidoku만 별도 검토).
* **기본 확장 저장소/콘텐츠 번들:** 앱에 외부 확장 저장소 URL을 기본 내장하지 않으며, 사용자가 직접 URL을 등록해 설치한다.
* **만화 이미지 OCR/식자 번역:** 소설 텍스트 AI 번역만 이번 범위에 포함하고, 만화 말풍선 번역은 후속 과제로 둔다.

---

## 2. 핵심 설계 결정

### 2.1 JS 실행 엔진: 왜 `rquickjs` (Rust 내장 QuickJS-NG)인가

| 항목 | `rquickjs` (Rust QuickJS-NG) — **채택** | `androidx.javascriptengine` (V8) | WebView `iframe` / `Worker` |
|---|---|---|---|
| 동기 호스트 API (`SharedPreferences.get`, `Document.select`, `storage.get`) | **네이티브 지원** (Rust 함수 바인딩) | 비동기 메시지만 가능 (호환 매우 어려움) | `Worker`는 동기 불가, 메인 스레드는 UI 블로킹 |
| Mangayomi / LNReader 호환성 | **최상** (Mangayomi 자체가 QuickJS 계열) | 높음 | 높음 (단, DOM/네트워크 격리 복잡) |
| 보안 격리 | 기본 API 0개, 화이트리스트만 노출, 메모리/스택/타임아웃 강제 | 별도 프로세스 (최상) | CSP 완화(`unsafe-eval`) 필요 위험 |
| APK 크기 증가 | **~300–500 KB** (압축 기준) | 최소 (시스템 WebView 의존) | 0 |
| 기존 Rust 자산 재사용 | `scraper`, `ring`, `ech`, `dpi_proxy`, `public_ip` 직접 호출 | JNI/HTTP 왕복 필요 | HTTP 왕복 필요 |
| PC 단위 테스트 | **`cargo test --lib` 100% 지원** | Android 13+/WebView 108+ 기기 필요 | 불가 |

### 2.2 UI 내비게이션: 기존 5탭 유지 + 미디어 모드 스위처
[liquid-tabbar.js](../app/src/main/assets/nodejs-project/src/liquid-tabbar.js)가 모바일 하단 5개 탭(`홈 · 전체 · 검색 · 보관함 · 설정`) 기준으로 동작한다. 탭을 7개로 늘리지 않고 **상단 바(또는 홈/전체 헤더)에 `애니 | 만화 | 소설` 세그먼트 스위처**를 배치하고, `보관함`과 `검색`에 미디어 필터 칩을 추가한다.

### 2.3 소설 HTML 렌더링 보안: Rust 서버 측 새니타이징
메인 WebView가 `http://127.0.0.1:38917` 앱 오리진에서 실행되므로, 확장/EPUB이 반환한 HTML에 `<script>`나 `onerror=`가 섞이면 `window.lilac` IPC가 노출될 수 있다. 따라서 소설 본문 HTML은 **반드시 Rust에서 화이트리스트 기반 새니타이징(`ammonia` 크레이트)**을 거친 뒤 전달하고, 본문 내 외부 `<img src>`는 `/__lilac_media` 프록시 URL로 치환한다.

---

## 3. 전체 아키텍처

```text
[MainActivity WebView (http://127.0.0.1:38917)]
  ├── 미디어 스위처 (애니 | 만화 | 소설)
  ├── reader-manga.js  (가상 스크롤 · LTR/RTL/웹툰 · 줌 · 프리로드)
  ├── reader-novel.js  (새니타이징 HTML · 폰트/테마 · AI 번역 병렬 보기)
  └── 설정 > 확장      (저장소 URL 등록 · 설치/업데이트 · 확장별 설정 · 로컬 파일 추가)
        │
        │  IPC: /__lilac_ipc/{ext:*, read:*, novel:*}
        │  SSE: /__lilac_events (다운로드·번역 진행률)
        │  IMG: /__lilac_media?token=... (커스텀 Referer/UA + SSRF 차단)
        ▼
[Rust App Server (rust/src/server.rs)]
  ├── rust/src/ext/                 (신규: 확장 관리 & rquickjs 격리 런타임)
  │     ├── mod.rs                  • 상태, 런타임 풀(Semaphore + TTL 5분), IPC 라우팅
  │     ├── repo.rs                 • Mangayomi index.json / LNReader plugins.min.json 파서
  │     ├── runtime.rs              • rquickjs AsyncRuntime (메모리 64MB, 스택 4MB, 타임아웃 30s)
  │     ├── http.rs                 • SSRF-safe HTTP (ech.rs + app.web/dpi_proxy + 16MB 상한)
  │     ├── dom.rs                  • scraper 기반 Document/Element 핸들 테이블
  │     ├── crypto.rs               • AES-CBC/GCM, CryptoJS, MD5/SHA, Base64
  │     ├── utils.rs                • unpackJs, parseDates, String/URL 헬퍼
  │     ├── mangayomi.rs            • MProvider / DefaultExtension 어댑터
  │     └── lnreader.rs             • CommonJS require / cheerio / @libs/* 어댑터
  │
  ├── rust/src/read/                (신규: 로컬 파일 · 라이브러리 · 다운로드 · 번역)
  │     ├── mod.rs                  • read:* IPC 라우팅
  │     ├── local.rs                • EPUB(epub), CBZ(zip), CBR(rar-rs), CB7(sevenz-rust2), TXT
  │     ├── library.rs              • <user_data>/read-library.json (찜 · 진행률 · 로컬 항목)
  │     ├── sanitize.rs             • ammonia 기반 소설 HTML 새니타이저
  │     ├── media_proxy.rs          • /__lilac_media (stream.rs public_ip 재사용, 확장 헤더 서명)
  │     ├── download.rs             • 챕터 이미지/HTML 오프라인 저장 및 이어받기
  │     └── translate.rs            • 기존 ipc/translate/ 파이프라인 재사용 (소설 문단 배치 번역)
  │
  └── 기존 자산 연동
        ├── ipc/anilist_auth.rs     • mediaType: ANIME | MANGA 확장
        ├── ipc/fontlib.rs          • 소설 리더 공용 폰트 보관함
        └── NativeBridgeServer.kt   • /dialog/open, /window/keep-screen-on, /webview/* (HiddenWebView)
```

---

## 4. 상세 기술 설계

### 4.1 저장소(Repo) 인덱스 포맷 지원 (`rust/src/ext/repo.rs`)

사용자가 `설정 > 확장 > 저장소 추가`에 JSON URL을 입력하면 구조를 검사해 자동 판별한다.

| 포맷 | 판별 기준 | 핵심 필드 |
|---|---|---|
| **Mangayomi JS** (`index.json`) | 배열 원소에 `sourceCodeUrl` + `typeSource` 존재 | `id`, `name`, `baseUrl`, `lang`, `iconUrl`, `version`, `isNsfw`, `hasCloudflare`, `dateFormat`, `dateFormatLocale`, `itemType`(`0`=manga, `2`=novel, `1`=anime 제외), `sourceCodeLanguage`(`1`=JavaScript만 설치 허용) |
| **LNReader** (`plugins.min.json`) | 배열 원소에 `site` + `url` 존재 (`sourceCodeUrl` 없음) | `id`, `name`, `site`, `lang`, `version`, `url`, `iconUrl`, `customCSS` *(초기 버전에서 `customJS`는 보안상 미실행)* |

* `id` 충돌 방지를 위해 내부 식별자는 `my:<id>` / `ln:<id>` 네임스페이스로 저장한다.
* `sourceCodeLanguage != 1`(Dart 등)인 Mangayomi 항목은 목록에 **"미지원(Dart)"** 배지로 비활성 표시한다.

---

### 4.2 공용 내부 모델 (`rust/src/ext/mod.rs`)

Mangayomi와 LNReader의 반환값을 Rust에서 단일 JSON 계약으로 정규화해 프론트엔드에 전달한다.

```rust
pub struct ExtItem {
    pub title: String,
    pub url: String,           // 확장 내부 식별 경로/URL
    pub cover: Option<String>, // 프록시 URL로 변환 가능
}

pub struct ExtPage {
    pub items: Vec<ExtItem>,
    pub has_next: bool,
}

pub struct ExtDetail {
    pub title: String,
    pub url: String,
    pub cover: Option<String>,
    pub author: Option<String>,
    pub artist: Option<String>,
    pub description: Option<String>,
    pub genres: Vec<String>,
    pub status: String,        // "ongoing" | "completed" | "hiatus" | "canceled" | "unknown"
    pub chapters: Vec<ExtChapter>,
}

pub struct ExtChapter {
    pub name: String,
    pub url: String,
    pub date_upload: Option<i64>, // epoch ms
    pub scanlator: Option<String>,
    pub number: Option<f64>,
}

pub struct MangaPageUrl {
    pub url: String,              // /__lilac_media?k=<signed_id>
    pub index: usize,
}
```

---

### 4.3 Mangayomi JS 호환 레이어 (`rust/src/ext/mangayomi.rs`)

`mangayomi-glitch/lib/eval/javascript/` 계약에 맞춰 아래 전역 객체·함수를 바인딩한다.

1. **`MProvider` 베이스 클래스 및 인스턴스화**
   * `source` getter (`id`, `name`, `baseUrl`, `lang`, `isNsfw`, `dateFormat`, `dateFormatLocale`, `apiUrl`, `additionalParams` JSON)
   * 확장 코드 로드 후 `var extension = new DefaultExtension();` 생성 (평가 오류 시 즉시 에러 반환, 미초기화 상태로 성공 처리하지 않음).
   * 호출 메서드: `supportsLatest`, `getHeaders(baseUrl)`, `getPopular(page)`, `getLatestUpdates(page)`, `search(query, page, filters)`, `getDetail(url)`, `getPageList(url)`, `getHtmlContent(name, url)`, `cleanHtmlContent(html)`, `getFilterList()`, `getSourcePreferences()`.
2. **`Client(reqcopyWith)` HTTP 브리지 (`http.rs`)**
   * `head`, `get`, `post`, `put`, `delete`, `patch` → `{ body, statusCode, headers, request }`
   * `reqcopyWith`의 `followRedirects`, `maxRedirects`(상한 10), `useDartHttpClient` 등 옵션 해석.
   * `body`가 `String` / `Object`(JSON 또는 `application/x-www-form-urlencoded`) 모두 처리.
3. **`Document` / `Element` DOM 셀렉터 (`dom.rs`)**
   * `new Document(html)` → Rust `scraper::Html` 파싱 및 `u32` 핸들 맵 저장(런타임 `dispose` 시 일괄 해제, 핸들 상한 50,000개로 메모리 폭주 방지).
   * `select(css)`, `selectFirst(css)`, `body`, `head`, `documentElement`, `text`, `innerHtml`, `outerHtml`, `attr(name)`, `className`, `localName`, `getSrc`, `getImg`, `getHref`, `getDataSrc`, `nextElementSibling`, `previousElementSibling`, `children`, `parent`, `select` 내 확장 가상 셀렉터(`:contains(...)` 등) 지원.
4. **`SharedPreferences`**
   * `get(key)`, `getString(key, defaultValue)`, `setString(key, value)` → `<user_data>/ext-prefs/my_<id>.json`.
   * `get()`은 저장값이 없으면 `getSourcePreferences()`의 기본값을 반환(단, `setString`은 값 크기 상한 64 KB).
5. **유틸리티 (`crypto.rs`, `utils.rs`)**
   * 암호화: `cryptoHandler`, `encryptAESCryptoJS`, `decryptAESCryptoJS`, `decryptAESGCM`
   * 난독화 해제: `unpackJs`, `unpackJsAndCombine`, `deobfuscateJsPassword`
   * 날짜/문자열: `parseDates(values, format, locale)`, `String.prototype.{substringBefore, substringAfter, substringBetween, substringBeforeLast, substringAfterLast}`
   * 웹뷰 평가: `evaluateJavascriptViaWebview(url, headers, scripts, time)` → 기존 `HiddenWebViewManager.kt`(`/webview/create` · `/load` · `/eval` · `/destroy`) 호출. (`time` 상한 30초, `127.0.0.1`/`localhost`/사설 IP 차단)
   * EPUB: `parseEpub`, `parseEpubChapter` → `read/local.rs` 공용 파서 호출.

---

### 4.4 LNReader JS 호환 레이어 (`rust/src/ext/lnreader.rs`)

`mangayomi-glitch/lib/eval/lnreader/` 계약에 맞춰 CommonJS 로더와 `require()` 화이트리스트를 제공한다.

1. **CommonJS 셔틀:** `module = { exports: {} }; exports = module.exports;` (플러그인 로드 후 `module.exports.default ?? module.exports`를 `extension`으로 바인딩).
2. **`require(pkg)` 화이트리스트** (그 외 패키지는 즉시 `Error("Module not allowed")`):
   * `cheerio`: `{ load }` — Rust `dom.rs` 기반 경량 어댑터 또는 `include_str!` JS 래퍼 (`$(sel)`, `.text()`, `.html()`, `.attr()`, `.each()`, `.map()`, `.find()`, `.first()`, `.last()`, `.remove()`, `.eq()`, `.parent()`, `.next()`).
   * `htmlparser2`: `{ Parser }` — 경량 순수 JS 셔틀(`rust/src/ext/shims/htmlparser2.min.js`).
   * `dayjs`: 경량 `dayjs.min.js` 번들(`customParseFormat`, `relativeTime` 플러그인 포함).
   * `urlencode`: `{ encode, decode }` — Rust `percent-encoding` + `encoding_rs` 연동.
   * `@libs/fetch`: `{ fetchApi, fetchText }` — `http.rs` 재사용, Web Fetch 유사 `Response`(`ok`, `status`, `statusText`, `url`, `headers`, `text()`, `json()`, `blob()` 미지원).
   * `@libs/novelStatus`: `NovelStatus` 열거형 (`Unknown`, `Ongoing`, `Completed`, `Licensed`, `PublishingFinished`, `Cancelled`, `OnHiatus`).
   * `@libs/isAbsoluteUrl`: `{ isUrlAbsolute }`.
   * `@libs/filterInputs`: `FilterTypes` 및 타입 가드 함수들.
   * `@libs/defaultCover`: 기본 커버 플레이스홀더(앱 내 로컬 SVG 데이터 URI).
   * `@libs/storage`: `storage.{get, set, delete, clearAll, getAllKeys}` (TTL `expires` 지원) + `localStorage` → `<user_data>/ext-prefs/ln_<id>.json`.
3. **메서드 매핑:**
   * `getPopular(page)` → `extension.popularNovels(page, { showLatestNovels: false, filters })`
   * `getLatestUpdates(page)` → `extension.popularNovels(page, { showLatestNovels: true, filters })`
   * `search(q, page)` → `extension.searchNovels(q, page)`
   * `getDetail(path)` → `extension.parseNovel(path)` + 다중 페이지 챕터 시 `extension.parsePage(item.path, String(pageNum))` (최대 50페이지 상한)
   * `getHtmlContent(_, path)` → `extension.parseChapter(path)`
   * `getHeaders()` → `extension.imageRequestInit?.headers ?? extension.headers ?? {}`

---

### 4.5 런타임 생명주기 및 보안 모델

| 보호 계층 | 구현 |
|---|---|
| **메모리·스택 제한** | `rquickjs` `set_memory_limit(64 * 1024 * 1024)`, `set_max_stack_size(4 * 1024 * 1024)` |
| **실행 타임아웃** | `set_interrupt_handler`로 단일 IPC 호출 30초 초과 시 즉시 중단(무한 루프 방지) |
| **동시성·풀링** | 확장별 최대 1개 런타임 캐시, 전체 동시 실행 `Semaphore(3)`, 유휴 5분 후 자동 `dispose()` |
| **SSRF 차단** | `http`/`https`만 허용, DNS 해석(DoH 우선) 후 `stream::public_ip` 검증, 리다이렉트 hop마다 재검증(자동 리다이렉트 끄고 수동 최대 10회) |
| **토큰 격리** | 확장 HTTP 요청 및 `HiddenWebView`에 `x-lilac-token` / `lilac_auth` 절대 첨부 금지 |
| **응답 크기 제한** | 일반 HTTP 16 MB, 이미지 프록시 32 MB, 확장 JS 파일 4 MB |
| **이미지 프록시 (`/__lilac_media`)** | URL과 커스텀 헤더(`Referer`, `User-Agent`, `Cookie`)를 클라이언트에 평문 노출하지 않고, Rust 메모리 캐시(LRU, 2,000개)의 불투명 키(`k=<hex>`)로 매핑. `server.rs`의 `needs_auth()`에 포함 |
| **소설 HTML 새니타이징** | `ammonia::Builder` — 허용 태그: `p, br, div, span, h1..h6, em, strong, b, i, u, s, blockquote, hr, ul, ol, li, ruby, rt, rp, sup, sub, img, table, thead, tbody, tr, th, td, pre, code`. `script/iframe/object/style/form` 및 모든 `on*` 속성 제거. `<img src>`는 `http(s)`만 허용 후 `/__lilac_media`로 재작성 |
| **Cloudflare 챌린지** | `403`/`503` + `cf-mitigated` 응답 시 UI에 **"브라우저에서 인증"** 버튼 제공 → `HiddenWebView` 또는 임시 WebView에서 사용자가 직접 통과 후 쿠키를 `/cookies` 브리지로 동기화 |

---

### 4.6 로컬 파일 리더 & 이미지/텍스트 서빙 (`rust/src/read/`)

* **지원 포맷:**
  * 만화: `.cbz` (`zip`), `.cbr` (기존 `rar-rs`), `.cb7` (기존 `sevenz-rust2`)
  * 소설: `.epub` (`epub`), `.txt` (기존 `encoding_rs`로 UTF-8/EUC-KR/CP949/Shift_JIS 자동 감지)
* **파일 추가:** 기존 `NativeBridgeServer`의 `/dialog/open`으로 파일 선택 → `<user_data>/read-local/<work_id>/`로 복사(또는 SAF URI 접근) 후 표지 추출 및 `read-library.json` 등록.
* **자연 정렬(Natural Sort):** `1.jpg, 2.jpg, 10.jpg`가 `1, 10, 2`로 섞이지 않도록 숫자 구간 기준 정렬.
* **Zip Slip 방지:** 압축 내부 경로에 `..`나 절대 경로가 포함된 엔트리는 무시(메모리에서 직접 스트리밍, 디스크 무작위 해제 금지).

---

### 4.7 프론트엔드 리더 & 소설 AI 번역

#### (1) 만화 리더 (`reader-manga.js`, `reader-manga.css`)
* **읽기 모드:** 웹툰(세로 연속 스크롤), 좌→우(LTR), 우→좌(RTL).
* **OOM 방지 가상 스크롤:** `IntersectionObserver`로 현재 뷰포트 기준 **앞뒤 4장만** `<img src="/__lilac_media?k=...">`를 유지. 범위를 벗어난 이미지는 기존 측정된 `width/height` 비율 플레이스홀더를 고정한 채 `src`를 비워 비트맵 메모리를 회수.
* **프리로드 & 제스처:** 다음 2장 선행 디코드(`img.decode()`), 중앙 탭(상/하단 HUD 토글), 좌/우 탭(페이지 이동), 더블탭/핀치 줌, 진입 시 `/window/keep-screen-on` 및 몰입 모드(`/window/fullscreen`) 호출.

#### (2) 소설 리더 (`reader-novel.js`, `reader-novel.css`)
* **표시 옵션:** 글꼴(기존 `fontlib.rs` 공용 폰트 보관함 연동), 글자 크기, 줄간격, 문단 간격, 좌우 여백, 테마(라이트 · 세피아 · 다크 · AMOLED), 스크롤/페이지 모드.
* **AI 원문 번역 연동 (`rust/src/read/translate.rs`):**
  * 새니타이징된 HTML의 블록 요소(`<p>`, `<h1>..<h6>`, `<blockquote>`)에 순차 `data-pid` 부여.
  * 15~25문단(약 2,000~3,500자) 청크로 묶어 기존 `ipc/translate/cloud.rs` 및 `local.rs`(`llama.cpp` / `LiteRT-LM`)에 전달(자동 폴백·취소 `Abort`·프롬프트/용어집 `glossary.rs` 재사용).
  * 결과를 `<user_data>/read-translations/<work_hash>/<chapter_hash>.json`에 캐시하고, SSE(`read:translate-progress`)로 문단별 스트리밍 반영.
  * UI 토글: **원문 / 번역문 / 원문·번역 병렬 보기**.

---

### 4.8 데이터 저장소 & 기존 기능 연동

| 파일 경로 | 용도 |
|---|---|
| `<user_data>/ext-repos.json` | 등록된 저장소 URL 목록 및 마지막 갱신 시각 |
| `<user_data>/ext-installed.json` | 설치된 확장 메타데이터(`my:<id>`, `ln:<id>`, 버전, 활성 여부) |
| `<user_data>/ext-code/<ext_id>.js` | 확장 JS 소스 (최대 4 MB) |
| `<user_data>/ext-prefs/<ext_id>.json` | 확장별 설정 및 `@libs/storage` 데이터 |
| `<user_data>/read-library.json` | 만화/소설 찜, 최근 읽음, 챕터별 진행률(페이지 또는 스크롤 %), 로컬 파일 메타 |
| `<user_data>/read-translations/<work>/<ch>.json` | 소설 AI 번역 캐시 |
| `<downloads>/reading/<work_id>/<chapter_id>/` | 오프라인 다운로드된 챕터 이미지/HTML |

* **AniList 연동 ([anilist_auth.rs](../rust/src/ipc/anilist_auth.rs)):**
  * 현재 `type:ANIME`, `ToggleFavourite(animeId:$id)`가 하드코딩돼 있다.
  * 요청에 선택적 `mediaType`(`"ANIME"` 기본, `"MANGA"` 지원 — AniList에서 라이트노벨도 `MANGA` 타입)을 추가하고, `MANGA`일 때 `chapters` · `ToggleFavourite(mangaId:$id)`로 분기한다.
* **기기 동기화 ([sync.rs](../rust/src/ipc/sync.rs)):**
  * 기존 애니 동기화 페이로드를 변경하지 않고 별도 `reading` 스냅샷으로 확장(구버전 서버가 미지원일 경우 로컬 전용으로 안전 폴백).

---

### 4.9 신규 IPC 채널 요약 (`preload-android.js` → `window.lilac`)

| 그룹 | 채널 | 설명 |
|---|---|---|
| **저장소/확장** | `ext:repos`, `ext:repo-add`, `ext:repo-remove`, `ext:repo-refresh` | 저장소 관리 |
| | `ext:catalog`, `ext:installed`, `ext:install`, `ext:uninstall`, `ext:toggle` | 확장 목록·설치·제거 |
| | `ext:prefs-get`, `ext:prefs-set` | 확장별 설정 조회/저장 |
| **탐색/열람** | `read:popular`, `read:latest`, `read:search`, `read:filters`, `read:detail` | 확장 작품 탐색 |
| | `read:pages`, `read:chapter` | 만화 페이지 목록 / 소설 HTML 조회 |
| **로컬/보관함** | `read:local-import`, `read:local-remove` | 로컬 파일 가져오기/삭제 |
| | `read:library`, `read:favorite`, `read:progress`, `read:history` | 찜·진행률·기록 |
| **다운로드/번역** | `read:download-start`, `read:download-cancel`, `read:download-delete`, `read:download-list` | 오프라인 챕터 관리 |
| | `read:translate-start`, `read:translate-cancel`, `read:translate-get`, `read:translate-clear` | 소설 AI 번역 |

---

## 5. 신규 의존성 및 APK 영향 추정

[rust/Cargo.toml](../rust/Cargo.toml) 기준 (`lto = "fat"`, `codegen-units = 1`):

| 크레이트 | 용도 | 예상 영향 |
|---|---|---|
| `rquickjs` (`features = ["futures", "bindgen", "loader"]` 등) | QuickJS-NG JS 실행 엔진 | `.so` ~0.8–1.2 MB (APK ~350–500 KB), `cc`로 NDK 27 빌드 |
| `ammonia` | 소설 HTML 화이트리스트 새니타이징 | 기존 `scraper`의 `html5ever` 계열과 버전 정렬 필요 |
| `zip` (`default-features = false, features = ["deflate"]`) | CBZ / EPUB 읽기 | 기존 `flate2` 재사용, 경량 |
| `epub` | EPUB 메타/목차/리소스 파싱 | 경량 (`zip` + XML) |
| `aes`, `cbc`, `md-5`, `sha2` | Mangayomi `CryptoJS` / AES-CBC 호환 (`AES-GCM`은 기존 `ring` 재사용) | 매우 경량 |

> **참고:** `rust/Cargo.toml`의 `fat LTO` 특성상 첫 클린 빌드 시간이 약 1~2분 늘어날 수 있다. `ammonia`와 `scraper 0.29`의 `html5ever` 버전이 다르면 중복 컴파일이 생기므로 `Cargo.lock`을 확인해 호환 버전을 고정한다.

---

## 6. 단계별 구현 로드맵

| 단계 | 범위 | 주요 산출물 |
|---|---|---|
| **Phase 0** | 공통 기반 | IPC 라우팅(`ext:*`, `read:*`), `/__lilac_media` 프록시, `sanitize.rs`, UI 미디어 스위처(`애니\|만화\|소설`) |
| **Phase 1** | 로컬 파일 리더 | `read/local.rs`(`CBZ/CBR/CB7/EPUB/TXT`), `read/library.rs`, `reader-manga.js`, `reader-novel.js`, 진행률 저장 |
| **Phase 2** | 확장 엔진 코어 | `rquickjs` 런타임(메모리/스택/타임아웃), `http.rs`(SSRF + ECH + DPI), `repo.rs`, `설정 > 확장` UI |
| **Phase 3** | **Mangayomi JS** | `mangayomi.rs`, `dom.rs`, `crypto.rs`, `utils.rs`, `SharedPreferences`, `HiddenWebView` 브리지 |
| **Phase 4** | **LNReader JS** | `lnreader.rs`, CommonJS `require`, `cheerio`/`htmlparser2`/`dayjs`/`urlencode`/`@libs/*` |
| **Phase 5** | 다운로드·AI 번역·AniList | `read/download.rs`, `read/translate.rs`(클라우드+로컬 AI), `anilist_auth.rs` `MANGA` 지원 |
| **Phase 6** | 하드닝 & 테스트 | 대용량 웹툰 OOM 검증, 실제 확장 호환성 테스트, APK 크기·빌드 시간 측정, `sync.rs` 선택 확장 |

---

## 7. 검증 계획

1. **Rust 단위·통합 테스트 (`cd rust && cargo test --lib`):**
   * `rquickjs` 샌드박스: 무한 루프 타임아웃 중단, 64 MB 초과 OOM 안전 종료, 미허용 `require()` 차단.
   * SSRF 필터: `127.0.0.1`, `10.x`, `169.254.x`, `::1`, 리다이렉트 우회 시도 차단.
   * `sanitize.rs`: `<script>`, `onerror`, `javascript:`, `<iframe>`, `style` 제거 및 허용 태그 보존.
   * `local.rs`: 샘플 `CBZ/EPUB/TXT` 파싱, 자연 정렬, Zip Slip(`../`) 엔트리 거부.
   * `mangayomi.rs` / `lnreader.rs`: 로컬 목업 HTTP 서버 + 픽스처 JS 확장으로 `popular/search/detail/pages/chapter` 전 경로 검증.
2. **Android 실기기 검증:**
   * 100장 이상 고해상도 웹툰 스크롤 시 WebView 메모리 프로파일링(가상 스크롤 해제 확인).
   * DPI 우회 ON/OFF 상태에서 차단 도메인 확장 탐색 및 이미지 로드.
   * Cloudflare 챌린지 페이지의 WebView 인증 후 쿠키 재사용.
   * 소설 1화 AI 번역(클라우드 + 로컬 AI 폴백 + 캐시 재로드).
   * 기존 애니 재생·AI 보간·자막·AniList 연동 회귀 없음 확인.

---

## 8. 리스크 및 대응

| 리스크 | 영향 | 대응 |
|---|---|---|
| 일부 Mangayomi 확장이 비표준 CSS 선택자(`:contains`, `xpath`) 사용 | 파싱 실패 | `dom.rs`에 대표 확장 가상 선택자 우선 구현, 필요 시 XPath 보조 |
| `cheerio` 풀 스펙과 경량 래퍼 간 미세 차이 | 일부 LNReader 플러그인 오류 | 핵심 메서드 우선 지원 후, 호환성 부족 시 번들 `cheerio` 또는 `htmlparser2` 직접 사용 |
| `rquickjs` + NDK 27 + Windows 크로스컴파일 이슈 | `cargo ndk` 빌드 실패 | Phase 2 착수 직후 `cargo ndk -t arm64-v8a`로 최소 스켈레톤 먼저 검증 |
| `HiddenWebView`를 통한 Cloudflare 우회 실패(Turnstile 등) | 특정 사이트 접근 불가 | 사용자에게 직접 인증 WebView 표시(자동 우회 시도 안 함) |

---

## 9. 착수 전 확인 사항

1. **확장 우선순위:** Phase 3(**Mangayomi JS**)과 Phase 4(**LNReader JS**) 중 먼저 검증하고 싶은 쪽이 있는지?
2. **로컬 파일 저장 방식:** 선택한 `EPUB/CBZ`를 앱 내부(`<user_data>`)로 복사할지, 원본 경로(SAF 권한)만 참조할지?
3. **기기 동기화:** 기존 Vercel 동기화 서버에도 `reading` 데이터 저장을 함께 반영할지, 앱 로컬 전용으로 먼저 둘지?
