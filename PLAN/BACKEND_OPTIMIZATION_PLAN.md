# 백엔드(Rust) 최적화 계획서

> 작성: 2026-12-11, 대상 브랜치 `main` (기준 커밋 `b6840cc`).
> 범위: `rust/src` (화면 쪽 JS·CSS, Kotlin은 뺌). 앞선 `REFACTOR_OPTIMIZATION_PLAN.md`(OP/ED·clippy·Kotlin 헬퍼, 완료)와 겹치지 않는 항목만.

## 1. 목표와 원칙

- 사용자가 기다리는 순간(SMI 자막 처음 열기, Reanime 작품 페이지 열기, Jimaku 자막 찾기, 다운로드 중)의 불필요한 CPU·디스크 작업을 줄인다.
- 앱이 쓰는 저장 파일(JSON)이 쓰는 도중 앱이 꺼져도 깨지지 않게 한다.
- **결과는 그대로, 속도만 바꾼다.** 결과가 바뀔 수 있는 항목은 바꾸기 전에 지금 결과를 고정하는 테스트를 먼저 붙인다.

## 2. 조사 결과 요약

| # | 위치 | 문제 | 영향 | 우선순위 |
|---|---|---|---|---|
| O1 | `ipc/subfile.rs:79` `smi_to_vtt()` | 자막 줄(SYNC)마다 HTML 문자(`&nbsp;` `&lt;` `&gt;` `&quot;` `&apos;` `&amp;`) 6종을 바꾸며 **정규식을 매번 새로 만듦** → SMI 하나에 수천 번 | SMI 자막 처음 적용·재변환이 느림 | 높음 |
| O2 | `ipc/sites/reanime.rs:529` `ssr_episodes()` | 회차마다 항목 11개를 꺼내며 **항목마다 정규식을 새로 만듦** (`from_html()` 440~491줄도 페이지마다 15개쯤) | Reanime 작품 페이지가 회차 수에 비례해 늦게 열림 | 높음 |
| O3 | `ipc/subfind/jimaku.rs:310` `jimaku_episode_score()` | 파일 이름 하나마다 정규식을 최대 4개 새로 만듦. 한 번 찾을 때 회차 번호는 같아서 같은 정규식을 반복해서 만듦 | 파일이 수백 개인 작품에서 Jimaku 자막 찾기가 느림 | 중간 |
| O4 | `ipc/downloads/mod.rs:838` 진행률 보고 | 진행률이 1% 바뀔 때마다 **모든 다운로드 목록을 보기 좋은 JSON으로 디스크에 통째로 다시 씀** (잠금을 잡은 채, 비동기 스레드에서) | 다운로드 중 디스크 쓰기·발열, 여러 개 받을 때 목록이 길수록 커짐 | 중간 |
| S1 | 아래 3-5 목록 | 저장 파일을 **그 자리에 바로 덮어씀**. 쓰는 도중 앱이 꺼지면 파일이 깨지고, 다음 실행 때 빈 값으로 읽은 뒤 다음 저장에서 빈 내용으로 덮어씀 | 저장된 자막 목록·다운로드 목록·번역 설정 등이 통째로 사라질 수 있음 | 높음 (안정성) |

이미 괜찮은 것 (손대지 않음):
- Node 워커는 빠져 있음. 웹 요청 클라이언트(`server.rs` `local_client`/`web_client`, 다운로드, 클라우드 번역)는 한 번 만들어 재사용함.
- 저장된 자막 목록(`subtitles.rs`)·표시 제목(`meta/display.rs`)은 메모리에 올려 두고 씀.
- 나머지 정규식 대부분(약 490개)은 이미 `LazyLock`으로 한 번만 만듦.

## 3. 설계

### 3-1. O1 SMI 변환

- `ci()` 클로저를 없애고, 6종 각각을 `LazyLock<Regex>`(대소문자 무시)로 한 번만 만든다.
- 바꾸는 **순서는 그대로**(`&nbsp;` → `&lt;` → `&gt;` → `&quot;` → `&apos;` → 16진·10진 숫자 → 마지막에 `&amp;`). `&amp;lt;`가 `&lt;`로 남는 지금 동작을 유지하려면 `&amp;`가 마지막이어야 한다.
- 먼저 붙일 테스트 `smi_entities_and_tags`: 대소문자 섞인 `&NBSP;` `&Lt;`, `&amp;lt;`, `&#x41;` `&#65;`, `<br>`, `<p>` 태그가 든 SMI → 지금 코드의 출력 VTT를 그대로 기대값으로 고정.
- 시간 측정 테스트 `smi_timing_2000_cues`(`#[ignore]`): SYNC 2,000개짜리 합성 SMI로 전후 비교.

### 3-2. O2 Reanime 회차·작품 정보

- `ssr_episodes()`의 `field(key)`: 꺼내는 항목이 정해져 있으므로(`episode_number`, `title`, `title_japanese`, `aired`, `is_filler`, `is_recap`, `playable`, `subbed`, `dubbed`, `thumbnail`) 항목별 정규식을 `LazyLock`에 한 번만 만들어 두고 이름으로 찾는다.
- `from_html()`의 `str_of`/`list`/`date`/`id_of`도 같은 방식(패턴이 모두 고정 문자열).
- 먼저 붙일 테스트 `ssr_episodes_reads_fields`, `from_html_reads_media`: 실제 페이지 모양을 줄인 합성 HTML(따옴표 안 `\"` 이스케이프, `true/false`, 숫자 항목 포함)로 지금 결과를 고정.

### 3-3. O3 Jimaku 회차 판별

- 회차 번호(`n`)가 패턴에 들어가므로 고정 정규식으로는 못 바꾼다. 의미를 그대로 두려고 **만든 정규식을 패턴 문자열로 기억해 두는 작은 캐시**를 둔다 (`thread_local!` `HashMap<String, Regex>`, 64개가 넘으면 비움. `Regex` 복제는 내부 `Arc`라 가벼움).
- `jimaku.rs:456`(`season_re`, 한 번 찾을 때 1번)은 그대로 둔다.
- 기존 테스트(`jimaku.rs` 773~835줄의 점수 테스트)가 그대로 통과하면 된다.

### 3-4. O4 다운로드 진행률 저장

- 진행률만 바뀔 때는 화면 알림(`downloads:changed`)과 안드로이드 알림은 지금처럼 바로 보내고, **디스크 쓰기는 마지막으로 쓴 뒤 2초가 지났을 때만** 한다.
- 상태가 바뀌는 저장(완료·실패·취소·일시정지·삭제·추가)은 지금처럼 바로 쓴다. 다운로드가 끝나면 마지막 진행률도 그때 함께 쓰인다.
- 앱이 받는 도중 꺼지면 디스크의 진행률이 최대 2초만큼 뒤처지는데, 이어받기는 받은 파일 크기를 기준으로 하므로 영향 없음(구현 때 `transfer.rs` 이어받기 경로에서 다시 확인).
- 구현: `save()`를 "알림만"과 "알림 + 디스크"로 나누고, `Inner`에 마지막 디스크 저장 시각을 둔다. 저장할 JSON도 보기 좋은 형식(`to_string_pretty`) 대신 한 줄 형식으로 쓴다(읽는 쪽은 둘 다 읽음).

### 3-5. S1 저장 파일을 깨지지 않게 쓰기

- `files.rs`에 `write_atomic(path, bytes)` 하나를 둔다: 같은 폴더의 `<이름>.tmp`에 쓰고 `rename`으로 바꿔치기(같은 파일 시스템이면 원자적). 폴더가 없으면 만든다.
- 바꿀 곳 (사용자 데이터가 든 저장 파일):

| 파일 | 위치 |
|---|---|
| `subtitle-store.json` (저장된 자막 목록) | `ipc/subtitles.rs:78` |
| `subtitle-works.json` (자막 관리의 작품 정보) | `ipc/subexport.rs:483` |
| 다운로드 목록 | `ipc/downloads/mod.rs:432` |
| 다운로드 저장 위치 | `ipc/downloads/mod.rs:1238` |
| `translation.json` (번역 설정·API 키) | `ipc/translate/mod.rs:831` |
| 기기 동기화 설정 | `ipc/sync.rs:103` |
| 공용 폰트 보관함 `index.json` | `ipc/fontlib.rs:279` |
| 로컬 AI 추가 모델·가속 설정 | `ipc/translate/local.rs:211`, `:697` |
| Whisper 설정 | `ipc/whisper.rs:188` |

- 이미 같은 방식으로 따로 구현된 5곳(`server.rs:766`, `ipc/window.rs:85`, `ipc/subfind/blogs.rs:84`, `ipc/meta/mod.rs:249`, `ipc/oped.rs:215`)도 이 헬퍼를 쓰게 바꾼다(동작 같음).
- 자막·영상 파일 자체, 캐시 파일, 번역 중간 결과는 이번 범위에서 뺀다(깨져도 다시 받거나 다시 만들면 됨).
- 테스트 `write_atomic_replaces_whole_file`: 기존 파일을 덮어쓰고 `.tmp`가 남지 않는지, 폴더가 없을 때 만드는지.

## 4. 작업 순서

1. 결과 고정 테스트 먼저: O1·O2 테스트 추가 → `cargo test --lib`로 지금 코드에서 통과 확인
2. O1 → O2 → O3 (각각 `cargo test --lib`, O1은 시간 측정 테스트로 전후 비교)
3. S1: `write_atomic` + 테스트 → 3-5 표의 파일들에 적용 → 기존 5곳 통일
4. O4: 진행률 디스크 쓰기 줄이기
5. `cargo clippy --lib --all-targets` 경고 0개 유지, APK 빌드

PC에서 `cargo test`는 llvm-mingw + `gnullvm` 도구 모음으로 돌린다(에뮬레이터는 쓰지 않음).

## 5. 검증 기준

- `cargo test --lib` 전부 통과 (새 테스트 포함), clippy 경고 0개
- O1: 2,000줄 SMI 변환 시간이 줄어듦 (측정값을 8절에 기록)
- **기기 확인 필요**: SMI 자막 적용, Reanime 작품 페이지·회차 목록, Jimaku 자막 찾기, 다운로드 진행률 표시와 앱을 껐다 켠 뒤 이어받기, 자막 관리 목록

## 6. 위험과 대응

| 위험 | 대응 |
|---|---|
| O1·O2 정규식을 옮기다 결과가 달라짐 | 바꾸기 전에 지금 출력을 고정하는 테스트를 먼저 붙임 |
| O4로 진행률이 화면에 늦게 보임 | 화면 알림은 지금처럼 바로 보내고 디스크 쓰기만 줄임 |
| `rename`이 실패하는 저장소(다른 파일 시스템) | 앱 데이터 폴더 안에서만 쓰므로 같은 파일 시스템. 실패하면 지금처럼 경고 로그만 남김 |

## 7. 이번 범위에서 뺀 것 (우선순위 낮음)

- `ipc/sites/dom.rs` `selector()`: CSS 선택자를 부를 때마다 다시 해석함(호출 58곳). 페이지 하나에 수십 번 정도라 체감이 작음.
- `cast_gateway.rs:390`: 크롬캐스트로 보낼 때마다 HTTP 클라이언트를 새로 만듦(보낼 때 한 번뿐).
- `subtitles.rs` 저장: 잠금을 잡은 채 비동기 스레드에서 디스크에 씀. 파일이 작아 지금은 문제 없음.

## 8. 결과 (2026-12-11)

| 항목 | 결과 |
|---|---|
| O1 SMI 변환 | 6종 HTML 엔티티 정규식을 `LazyLock<Regex>`로 고정(치환 순서 유지). 결과 고정 테스트 `smi_entities_and_tags` 및 시간 측정 테스트 `smi_timing_2000_cues`(`#[ignore]`) 추가. 2,000줄 합성 SMI 변환: **5,578.65 ms → 160.50 ms** (약 35배 단축, debug 테스트 빌드·이 PC 기준) |
| O2 Reanime | `from_html()` 17개·`ssr_episodes()` 10개 정규식을 `LazyLock<Regex>`로 고정. 결과 고정 테스트 `ssr_episodes_reads_fields`, `from_html_reads_media` 추가 |
| O3 Jimaku | `jimaku_episode_score()` 패턴 컴파일을 `thread_local!` `HashMap<String, Regex>` 캐시(64개 상한)로 변경. 기존 점수 테스트 9개 통과 |
| S1 원자적 저장 | `files.rs`에 `write_atomic()` + `write_atomic_replaces_whole_file` 테스트 추가. 표의 9개 저장 파일(10곳) 적용 및 기존 개별 구현 5곳 통일 |
| O4 다운로드 진행률 | `Manager::set_progress()`·`save_throttled()` 추가: 화면(`downloads:changed`)·안드로이드 알림은 즉시 전송, 디스크 쓰기는 2초 간격 제한 + 한 줄 JSON(`to_string`). `transfer.rs` 이어받기가 `.part.source` 파일 크기·메타 기준임을 확인 |
| `cargo test --lib` | **171 통과, 0 실패, 3 무시** (`gnullvm` 도구 모음, 새 테스트 4개 + `#[ignore]` 1개 포함) |
| 경고 검사 | 로컬 도구 모음에 `clippy` 미설치(사내 프록시 인증서로 `rustup` 다운로드 불가) → `RUSTFLAGS="-D warnings" cargo check --lib --all-targets` 경고 0개 통과 |
| APK 빌드 | `assembleDebug` 성공 (`arm64-v8a` `liblilac_rust.so` release 빌드 포함) |
| 기기 확인 | **아직 안 함** (5절 목록) |
