# Anissia에 없는 블로그에서 자막 불러오기 계획서

> 작성: 2026-12-11, 대상 브랜치 `main`. 1단계 구현 완료(8절). 6절의 결정을 반영함.

## 1. 목표

지금은 네이버 블로그·티스토리·블로그스팟 자막을 **Anissia에 등록된 제작자 블로그**에서만 가져온다. Anissia에 없는 제작자의 블로그도 사용자가 주소를 한 번 넣어 두면, 그 블로그에서 회차 자막을 찾아 쓰게 한다.

완료 조건:
- 자막 시트에서 블로그 주소(블로그 첫 화면 주소 또는 글 주소)를 넣으면 지금 회차의 자막을 찾아 적용한다.
- 넣어 둔 블로그는 저장돼, 다음 화·다른 회차에서도 자동 검색에 쓰인다.
- 기존 Kairan·Csora·Anissia·Aniall 동작은 바뀌지 않는다.

## 2. 현재 구조 (조사 결과)

| 단계 | 위치 | 내용 |
|---|---|---|
| 화면 → Rust | `preload-android.js` `findSubtitle(source, title, episode, anime, options)` → IPC `subtitle:find` | `options.maker`로 Anissia 제작자 하나만 고를 수 있음 |
| 입구 | `rust/src/ipc/subfind/community.rs` `find_online_subtitle()` → `find_community_subtitle_by_titles()` | 한국어 제목 후보와 이전 시즌 회차 수(`offsets`)를 구한 뒤 출처별로 나눔. 출처는 `COMMUNITY_SOURCES` 4개로 고정 |
| Anissia | `find_anissia_subtitle()` (1313행~) | Anissia에서 제작자 목록(`website` 포함)을 받고, **제작자마다 블로그 주소 하나를 처리하는 반복문**이 블로그 종류별 검색을 모두 담고 있음 |
| 블로그별 처리 | 같은 반복문 안 | 블로그스팟: `community_posts()` 전체 글 목록 / 티스토리: `tistory_posts()` 검색 / 네이버: `naver_posts()` 검색, 글 주소면 `naver_post()` / 구글 드라이브 폴더: 바로 받기 / 티스토리 WinPNG: `win_png_subtitle()` |
| 받기 | `rank_community_posts()` → `download_community_match()` | 글 제목·본문으로 회차를 맞추고 첨부 파일(ZIP·7z·RAR 포함)을 받음 |
| 지원 판정 | `anissia_maker_support()` | 블로그스팟·티스토리·네이버 블로그만 `ok` |
| 자동 검색 | `app.js` `onlineSubtitleFor()` | kairan·csora·anissia·aniall을 동시에 물어 먼저 찾은 것을 씀 |
| 다운로드 | `community.rs` `find_download_subtitle()` | `DOWNLOAD_KOREAN_SOURCES` 순서로 찾음 |
| 화면 | `index.html` `#psSubtitleSources`(출처 칩), `#anissiaMakers`(제작자 목록) / `player.js` `renderAnissiaMakers()`, `selectAnissiaMaker()` | |

핵심: **블로그 주소 하나로 자막을 찾는 로직은 이미 다 있다.** Anissia 반복문 안에 묶여 있을 뿐이다.

## 3. 설계

### 3-1. Rust: 블로그 하나를 찾는 함수 꺼내기 (리팩토링, 동작 그대로)

`find_anissia_subtitle()`의 반복문 본문을 다음 함수로 꺼낸다.

```rust
/// 블로그(또는 글) 주소 하나에서 회차 자막을 찾는다. 못 찾으면 None, 글이 비공개·삭제면 Closed.
async fn find_in_blog(app, website: &str, subject: &str, title: &str, episode, original_title, offsets, asked_season, season) -> BlogResult
```

`find_anissia_subtitle()`은 제작자마다 이 함수를 부르도록 바꾼다. 기존 테스트(`cargo test --lib`)가 그대로 통과해야 한다.

### 3-2. Rust: 새 출처 `blog`

- `COMMUNITY_SOURCES`에 `"blog"` 추가. `find_community_subtitle_by_titles()`에서 `source == "blog"`면 `find_saved_blog_subtitle()`로 보낸다.
- `options.blog`(주소)가 있으면 그 블로그만, 없으면 저장된 블로그 전부를 찾는다.
- 작품 이름(`subject`)은 Anissia 대신 화면이 보낸 제목과 한국어 제목 후보(`korean_title_candidates`)를 쓴다.
- 결과 라벨: `블로그 · <블로그 이름> 자막` (`community_subtitle_label()`에 추가). 블로그 이름은 사용자가 정한 이름, 없으면 주소의 블로그 아이디.

### 3-3. Rust: 블로그 목록 저장

- 파일: `userData/subtitle-blogs.json` → `[{ "url": "...", "name": "...", "addedAt": 0 }]`
  - Rust에 두는 이유: 다운로드(`find_download_subtitle`)와 다음 화 미리 준비가 Rust에서 돌기 때문(화면의 localStorage는 Rust가 못 읽음).
- IPC 채널: `subtitle-blogs:list`, `subtitle-blogs:add(url, name)`, `subtitle-blogs:remove(url)`
- `add`에서 주소를 정리하고 검사한다.
  - `http(s)`만, 루프백·사설 IP 거부(스트림 프록시의 SSRF 검사 재사용)
  - 네이버 모바일·PC 주소, `PostView.naver?blogId=…&logNo=…`, `blog.naver.com/<id>/<logNo>`를 같은 블로그로 인식 (`naver_blog_ref()` 재사용)
  - 지원 판정은 `anissia_maker_support()` 재사용. 지원하지 않는 곳은 4절의 단계 2 전까지 저장을 거부하고 이유를 알려 준다.
  - 최대 10개 (블로그 하나마다 회차 검색 요청이 늘기 때문)

### 3-4. 화면

- 자막 시트 출처 칩에 **"블로그 · 내가 넣은 블로그"** 추가 (`#psSubtitleSources`).
- 고르면 `#anissiaMakers`와 같은 모양의 상자가 열린다.
  - 저장된 블로그 목록(누르면 그 블로그에서 지금 회차를 찾음, 길게 누르면 삭제)
  - 주소 입력 칸 + "추가하고 찾기" 버튼
  - 안내: "네이버 블로그·티스토리·블로그스팟 주소. 블로그 첫 화면 주소를 넣으면 다른 회차도 찾아요."
- 자동 검색(`onlineSubtitleFor`): 저장된 블로그가 있으면 `blog`를 기존 4개 **다음 순위**로 함께 묻는다. 기존 출처가 먼저 찾으면 그쪽을 쓴다.
- 다운로드 자동 자막(`DOWNLOAD_KOREAN_SOURCES`)과 다음 화 미리 준비에도 같은 순위로 넣는다.

## 4. 단계

| 단계 | 내용 | 범위 |
|---|---|---|
| 1 | 3-1 리팩토링 → 3-2·3-3 Rust → 3-4 화면. 네이버 블로그·티스토리·블로그스팟·구글 드라이브 폴더 지원 | 이번 작업 |
| 2 (선택) | 그 밖의 사이트(개인 도메인 워드프레스 등)는 **글 주소**일 때만: 글 HTML에서 자막 파일 링크를 찾아 받기(`rank_community_posts`를 그 글 하나에 적용). 블로그 첫 화면 주소로 다른 회차를 찾는 건 사이트마다 달라 지원하지 않음 | 1단계 후 결정 |

## 5. 검증

- **Rust 단위 테스트:** 주소 정리(네이버 4가지 형식, 티스토리, 블로그스팟, 사설 IP 거부), 저장 파일 읽기·쓰기, `find_in_blog` 꺼낸 뒤 기존 테스트 전부 통과
- **PC 서버로 실제 블로그 확인:** `cargo run --bin lilac-server`로 네이버·티스토리 블로그 하나씩
  - 이 PC의 회사 네트워크가 막는 사이트는 확인할 수 없으니, 막히면 기기에서 확인
- Kotlin JVM 테스트, Debug APK 빌드
- **기기 확인:** 블로그 추가 → 지금 회차 적용 → 다음 화 자동 검색 → 다운로드 자막 첨부

## 6. 정한 것 (2026-12-11)

| 질문 | 결정 | 이유 |
|---|---|---|
| 저장한 블로그를 **모든 작품**에서 찾을지, **넣은 작품**에서만 찾을지 | **모든 작품** (사용자 결정) | 제작자 한 명이 여러 작품을 만들고, 블로그 검색이 원래 제목 기준이다. 블로그 수만큼 요청이 늘어 10개 제한을 둔다 |
| 자동 검색에서 기존 출처보다 **먼저** 쓸지 | 기존 출처 다음 (추천안) | 넣은 블로그를 먼저 쓰고 싶으면 자막 시트에서 고르면 된다 |
| 4절 2단계(그 밖의 사이트 글 주소) | 1단계 후 결정 (추천안) | 사이트마다 첨부 방식이 달라 실패가 잦을 수 있다 |

## 7. 위험

- 블로그가 글을 비공개로 돌리거나 로그인한 사람만 첨부를 받게 하면 찾지 못한다. 이때는 "글을 열 수 없습니다(비공개·삭제)"로 알린다(Anissia와 같은 문구).
- 네이버·티스토리가 짧은 시간에 많은 요청을 막을 수 있다: 블로그 글 목록은 지금처럼 캐시(`community_posts`의 캐시, 60초 제목 캐시)를 쓰고, 자동 검색은 저장 블로그를 동시에 최대 3개까지만 묻는다.

## 8. 결과 (1단계, 2026-12-11)

### 바뀐 것

| 위치 | 내용 |
|---|---|
| `rust/src/ipc/subfind/community.rs` | Anissia 반복문 본문을 `scan_blog()`(맞는 글 찾기, 받지 않음)와 `find_in_blog()`(차례로 받기)로 꺼냄. 새 출처 `blog`: `find_blog_subtitle()`(저장 블로그 전부 또는 `options.blog` 하나, 3개씩 동시에, `options.post`면 그 글만 받기), `blog_subtitle_list()`(블로그마다 맞는 글 최대 3개를 받지 않고 목록으로). 제목 후보 계산을 `search_titles()`로 꺼내 둘이 같이 씀. 라벨 `<블로그 이름> 자막` |
| `rust/src/ipc/subfind/blogs.rs` (새 파일) | `subtitle-blogs.json` 읽기·쓰기, 주소 검사(`check`), IPC `subtitle-blogs:list` / `add` / `update` / `remove`. 최대 10개. `update`는 목록 자리를 지킨 채 이름·주소를 바꾸고, 이미 있는 블로그 주소로는 못 바꿈 |
| `rust/src/ipc/subfind/mod.rs`, `rust/src/ipc/mod.rs` | IPC `subtitle-blogs:list` / `add` / `update` / `remove` / `search` 연결 |
| `subtitles.rs`, `downloads/attach.rs`, `translate/prepare.rs` | 저장·다운로드 첨부·번역 준비의 한국어 출처 목록에 `blog` 추가. 빠져 있던 `aniall`도 함께 추가(그동안 Aniall 자막이 "사용자" 자막으로 저장되던 문제) |
| `preload-android.js` | `subtitleBlogs`, `addSubtitleBlog`, `removeSubtitleBlog`, `searchSubtitleBlogs` |
| `index.html`, `player.js`, `player-android.css` | 자막 시트에 "블로그" 칩과 "내가 넣은 블로그" 상자: 블로그 칩(누르면 그 블로그만 찾기, ✕로 지우기), **찾은 자막 목록**(Jimaku 목록처럼, 누르면 그 글의 자막 적용), 주소 입력 + "추가하고 찾기" |
| `index.html`, `player.js`, `settings.css` | 설정 > 자막 > 내가 넣은 블로그: **이름과 함께 추가**·**수정(이름·주소)**·지우기 (자막 시트와 같은 목록). 수정을 누르면 그 줄이 이름·주소 칸으로 바뀌고 저장·취소(Esc) |
| `app.js` | 자동 검색·한국어 출처 목록에 `blog`(기존 4개 다음), 설정 > 자막 소스에 "블로그" |

### 설계와 달라진 것

- **주소 검사:** 사설 IP를 막는 대신 **허용 목록**으로 바꿈. `blog.naver.com`·`m.blog.naver.com`, `*.tistory.com`, `*.blogspot.com`, 구글 드라이브 폴더만 받고, 포트·계정 정보가 든 주소는 거부. 검색기가 읽을 수 있는 곳만 받으니 루프백·사설 IP·다른 사이트는 저절로 막힘. `stream.rs`의 `blocked_host`는 쓰지 않음
- **자막 이름 (사용자 결정):** `블로그 · <이름> 자막` 대신 넣어 둔 이름만 `<이름> 자막`(예: "서버01 자막"). 출처 칩 이름 "블로그"는 그대로
- **삭제:** 길게 누르기 대신 블로그 칩 옆 ✕ 버튼 (휴대폰에서 찾기 쉬움)
- **찾은 자막 목록 (사용자 요청 추가):** 블로그 칩을 누르면 넣어 둔 블로그 전부에서 이 회차 글을 찾아 목록으로 보여 줌. 저장된 블로그 자막이 없으면 첫 번째를 바로 적용하고, 다른 글을 누르면 그 글로 바꿈. 목록을 만들 때는 받지 않고(WinPNG만 예외), 고를 때 그 글 하나만 받음
- **설정 화면 (사용자 요청 추가):** 설정 > 자막에서도 추가(이름 칸은 선택, 비우면 블로그 아이디)·지우기, 블로그 이름 지정과 주소 수정. 안드로이드 화면 CSS(`__lilac_android.css`)가 이 줄의 입력 칸 너비를 `!important`로 정해 두어, 이름·주소 칸 너비는 더 구체적인 선택자와 `!important`로 지정

### 확인한 것

- `cargo test --lib`: 145개 통과, 0개 실패 (새 테스트 5개: 네이버 주소 형식, 티스토리·블로그스팟, 구글 드라이브, 거부할 주소 14가지, 저장·이름 바꾸기·주소 고치기·10개 제한·지우기)
- `cargo clippy --lib --all-targets`: 경고 0개
- PC 서버(`lilac-server`)로 IPC 확인: 추가(네이버 글 주소 → 블로그 첫 화면으로 정리), 지원하지 않는 주소 거부, 목록, 지우기, 블로그가 없을 때·회차가 틀릴 때 오류 문구
- 브라우저로 화면 확인: 자막 시트 상자, 설정 > 자막 추가·수정·지우기(두 화면이 같은 목록, 이미 있는 주소로 고치면 거부, 휴대폰 폭에서 두 줄 배치), 찾은 자막 목록(가짜 검색 결과로 그리기·고르기·블로그 하나만 찾기)
- **확인 못 한 것:** 이 PC는 회사 네트워크가 네이버·티스토리·블로그스팟·Anissia를 막아(TLS 오류) **실제 블로그에서 자막을 받는 것은 확인하지 못함**. 기기에서 확인 필요

## 9. 고친 것: 작품마다 글 하나인 티스토리 (2026-12-11)

사용자 제보: `nezumi99.tistory.com/38`(극장판 "명탐정 코난- 척안의 잔상 자막"), `/117`("여성향 게임 세계는 모브에게 가혹한 세계입니다 2기 자막")을 못 찾음.

이 블로그는 작품마다 글 하나에 제목은 "작품명 [N기] 자막"(회차 없음), 첨부는 회차 범위로 묶은 압축 파일(`여성향 모브2 3-12.Zip`, `100 그녀3 25-36.zip`, 극장판은 `척안의 잔상.Zip`).

| 원인 | 고침 (`community.rs`) |
|---|---|
| 티스토리·네이버 검색 결과 중 **제목에 회차가 있는 글만** 열어 봄 | `tistory_likely_posts()`: 회차가 있는 글 먼저, 그다음 회차 없이 작품·기수만 맞는 글(최대 4개). 맞는 파일은 기존처럼 첨부 이름의 회차 범위로 고름 |
| 티스토리 검색 결과 제목에 글 요약("1.수정 마음대로… 2.수정하신분…")이 붙어 숫자가 회차로 읽힘 | `tistory_search_title()`: 링크의 `data-tiara-name`(없으면 `data-tiara-copy`) 제목을 씀 |
| 찾는 제목에 "극장판"이 있으면 그 말이 없는 글과 점수가 낮음 | `without_movie_mark()`: 극장판을 찾을 때 양쪽에서 극장판 표시를 빼고 비교. 블로그 검색도 극장판을 뺀 제목으로 한 번 더 |
| 글 주소의 제목 "명탐정 코난- 척안의 잔상 자막"을 "- 블로그 이름"으로 보고 "명탐정 코난"까지만 남김 | `linked_page_title()`: 양쪽에 띄어쓰기가 있는 구분자(` - `, ` | `, ` : `, ` :: `) 뒤만 블로그 이름으로 자름 |

확인: 브라우저로 이 블로그의 실제 글·검색 결과·`og:title`을 확인하고, 같은 모양의 단위 테스트 5개 추가(2기 1화→`1-2.zip`, 7화→`3-12.Zip`, 13화는 없음, 3기 1화→`25-36.zip`의 25화, 극장판 표시 있든 없든 맞춤, 회차 글 먼저·작품 글 다음, 검색 결과 제목, 글 제목의 블로그 이름 자르기). `cargo test --lib` 150개 통과, clippy 경고 0개. 앱에서 실제로 받는 것은 이 PC 네트워크가 티스토리를 막아 기기에서 확인 필요.

## 10. 화면 정리 (2026-12-11)

- 이름을 "내가 넣은 블로그"에서 **"사용자 지정 블로그"**로 바꿈 (자막 시트 상자 제목, 출처 칩 설명, 설정 문구, 오류 문구).
- 설정의 블로그 목록을 **설정 > 자막 > 블로그 관리**에서만 들어가는 화면으로 분리(공용 폰트 보관함과 같은 방식, 뒤로 가면 자막으로). 자막 화면에는 블로그 수와 "블로그 관리" 버튼만 둠.
- 주소가 긴 블로그(구글 드라이브 폴더)가 줄을 넓혀 수정·지우기 버튼이 화면 밖으로 밀리던 문제 수정: 목록(grid)의 열과 줄이 글자보다 좁아질 수 있게(`minmax(0,1fr)`, `min-width:0`) 해 주소가 "…"로 줄어듦. 휴대폰 폭(375px)에서 넘치는 요소 없음을 확인.

