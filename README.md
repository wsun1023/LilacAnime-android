# LilacAnime for Android

> 이 프로젝트는 [LilacAnime](https://github.com/dream150/LilacAnime)와 [LilacAnime-desktop](https://github.com/whispelyn-byte/LilacAnime-desktop)을 기반으로 본인의 안드로이드 환경에 맞게 포크·개발한 앱입니다.
>
> **안내:** 이 프로젝트는 원 제작자의 허락을 받지 않고 개인적으로 포크·개발한 것입니다. 원 제작자가 요청하면 저장소와 배포 파일(APK)을 포함해 이 프로젝트 전체를 삭제할 수 있습니다.

안드로이드용 애니메이션 스트리밍 · 만화/소설 리더 · 오프라인 다운로드 · AI 프레임 보간 · 온디바이스 AI 자막 번역 · AniList 연동 앱입니다.  
Kotlin(WebView · ExoPlayer · Android 브리지), Rust 네이티브 백엔드(`liblilac_rust.so`, QuickJS 확장 런타임 포함), C++ GPU/AI 네이티브 엔진(`liblilacglplayer.so`, `llama.cpp`, `whisper.cpp`)으로 구성되어 있습니다.

---

## 화면 미리보기

> 모바일 다크 모드 기준 주요 설정 및 기능 화면입니다 (`v0.0.22` 기준 캡쳐).

### 앱 설정 · DPI 우회 · AI 재생 · AniList 커뮤니티

| 설정 메인 | 일반 > DPI 우회 (로컬 프록시) |
| :---: | :---: |
| <img src="docs/screenshots/settings-menu.png" width="270" alt="설정 메인 화면" /> | <img src="docs/screenshots/settings-dpi.png" width="270" alt="DPI 우회 로컬 프록시 설정 화면" /> |
| **앱 설정 · 기능 및 AI · 업데이트 정보**를 카테고리별로 정리한 메인 설정 화면입니다. | VPN(`VpnService`) 없이 **TLS 레코드 분할 / TCP 청크 분할 · DoH DNS**를 적용하는 앱 내 로컬 DPI 우회 프록시입니다. |

| AI 재생 (프레임 보간 · 업스케일) | 커뮤니티 (AniList 리뷰 · 계정 연동) |
| :---: | :---: |
| <img src="docs/screenshots/settings-aiplay.png" width="270" alt="AI 재생 설정 화면" /> | <img src="docs/screenshots/settings-community.png" width="270" alt="커뮤니티 및 AniList 연동 설정 화면" /> |
| **RIFE 4.6 UHD AI 보간(1080p 직접 워핑)**, **Vulkan 비동기 Compute**, 목표 프레임(`60/90/120fps`), **SGSR 1 업스케일링**을 제어합니다. | 작품 상세 **리뷰 · 평점** 표시, 성인물 추천 필터, **AniList OAuth/토큰 연동** 및 시청 완료 자동 기록을 설정합니다. |

### 자막 · 클라우드/온디바이스 AI 번역 · Whisper 음성 인식

| 자막 (소스 · 블로그 · 자막 관리) | 자막 자동 번역 (클라우드 · 로컬 폴백) |
| :---: | :---: |
| <img src="docs/screenshots/settings-subtitle.png" width="270" alt="자막 설정 화면" /> | <img src="docs/screenshots/settings-translate.png" width="270" alt="자막 자동 번역 설정 화면" /> |
| 자막 자동 탐색 우선순위, **사용자 지정 블로그 관리**, 작품별 **자막 저장·공유·삭제(자막 관리)** 및 폰트·스타일을 조정합니다. | **Gemini · OpenAI · DeepL · Qwen · Claude · Raon · K-EXAONE** 7종 API와 로컬 AI 간 자동 이어받기 번역을 지원합니다. |

| 로컬 AI (`llama.cpp` · `LiteRT-LM`) | Whisper AI 자막 (일본어 음성 인식) |
| :---: | :---: |
| <img src="docs/screenshots/settings-localai.png" width="270" alt="로컬 AI 설정 화면" /> | <img src="docs/screenshots/settings-whisper.png" width="270" alt="Whisper AI 자막 설정 화면" /> |
| 인터넷 없이 기기에서 실행하는 **GGUF(`llama.cpp`) / `.litertlm`(`LiteRT-LM`)** 모델과 NPU·GPU·CPU 가속을 관리합니다. | 자막이 없는 회차의 일본어 음성을 온디바이스 **`whisper.cpp`**(`Base` · 일본어 특화 **`Kotoba v2.2`**)로 인식해 자막을 생성합니다. |

---

## 주요 기능

### 통합 탐색 · 재생 · 네트워크 우회
- **다중 콘텐츠 소스 및 탐색**: 6종 소스(`Linkkf` · `애니24` · `링크애니` · `Animenosub` · `RE:Anime` · `Miruro`) 탐색, 통합 검색, 상세 필터(장르·형태·연도·분기), 이번 주 방영표, 작품 메타데이터(TMDB · AniList · Wikidata · Jikan) 제공
- **재생 및 모바일 UX**: HLS / MP4 스트림 프록시(메인 플레이어 버퍼 한도 100MB, `hls.js` 지연 로딩), **다음 화 미리 준비**(영상 · 자막/싱크 · AI 번역 · Whisper), OP/ED 스킵(AniSkip + 오프라인 오디오 Fingerprint 분석), 화질·배속·화면비·PIP·화면 잠금·모바일 터치 제스처(탭/더블탭/길게 눌러 2배속/탐색·밝기·볼륨 스와이프)
- **DoH + TLS 1.3 ECH 내장**: Rust `rustls` 기반 DoH(Cloudflare + Google DoH `/resolve` 예비 서버) + ECH 지원. 일반 연결이 끊긴 스트림 호스트는 10분간 즉시 Rust ECH로 직행
- **앱 내 로컬 DPI 우회 프록시 (`설정 > 일반 > DPI 우회`)**:
  - `VpnService` 없이 앱 내부 `127.0.0.1` HTTP/CONNECT 프록시로 WebView 및 백엔드 요청에 **TLS 레코드 분할(권장)** · **TCP 청크 분할** · HTTP `Host` 헤더 분할 · DoH DNS 적용
  - VPN·보안 앱 충돌 등으로 TLS 레코드 분할 연결이 실패하면 **TCP 청크 분할 방식으로 자동 폴백**하고 안내 표시
- **테마 및 UI**: 시스템 / 라이트 / 다크 테마 및 선택형 **리퀴드 글래스** UI

### 만화 · 소설
- **홈 탭 길게 누르기 전환**: 하단/사이드바의 **홈** 탭을 길게 누르면 열리는 **콘텐츠 전환 창**에서 `애니` · `만화` · `소설` 모드를 전환(데스크톱에서는 우클릭도 지원)
- **모드별 메뉴 완전 분리**: 선택한 모드에 따라 **홈 · 전체 · 검색 · 보관함**이 각각 애니·만화·소설 전용 목록·검색·찜·기록·다운로드만 표시하며, 앱 재시작 시 설정한 시작 화면(`홈` · `전체` · `보관함`)도 마지막 모드에 맞춰 복원
- **내 파일 읽기**: 만화 `CBZ` · `CBR` · `CB7`(CBR·CB7은 가져올 때 CBZ로 다시 묶어 앱 안에 보관), 소설 `EPUB` · `TXT`(UTF-8 · CP949 등 인코딩 자동 판별)
- **JS 확장 (`설정 > 만화·소설 확장`)**: 직접 추가한 **Mangayomi(JavaScript)** · **LNReader** 저장소에서 확장을 설치·업데이트·설정(Cloudflare 확인이 필요한 사이트는 앱 내 인증 창으로 사용자가 직접 인증 후 이어서 조회). 기본으로 들어 있는 저장소는 없으며, Dart 확장은 지원하지 않습니다(목록에 "미지원(Dart)"으로 표시)
- **만화 리더**: 웹툰(세로) · 왼쪽→오른쪽 · 오른쪽→왼쪽, 확대, 읽던 쪽 저장. **소설 리더**: 글꼴(공용 폰트 보관함) · 크기 · 간격 · 배경 4종 · 스크롤/쪽 넘김, **AI 번역**(원문 · 번역문 · 병렬)
- 회차 다운로드 후 오프라인 읽기, 다 읽은 회차의 AniList 만화 목록 기록(작품 화면에서 AniList 작품을 직접 연결)
- 확장은 WebView가 아닌 Rust 안의 별도 JS 엔진(QuickJS)에서 메모리·시간 제한을 두고 실행되며, 앱의 화면·저장소·로그인 정보·파일이나 사설 네트워크에 접근할 수 없습니다. 읽은 기록과 보관함은 이 기기에만 저장됩니다(기기 동기화 제외)

### AniList 커뮤니티 · 맞춤 추천 · 계정 연동
- **시리즈 순서 및 추천작**: 작품 상세에서 **시리즈 순서(전편 → 후속편)**와 **비슷한 추천작**을 표시하며, 카드를 누르면 현재 소스에서 바로 이동하거나 검색
- **홈 "내 취향 맞춤 추천"**: 최근 시청·찜 목록을 기반으로 AniList 추천을 집계(이미 시청·찜한 작품 제외, 성인물 추천 필터 설정 가능)
- **리뷰 · 평점 탭**: AniList 점수 분포 · 완결률 · 하차율 및 커뮤니티 리뷰(정렬 · 스포일러 가림 · 무료 구글 번역 · 설정된 번역 API 기반 **AI 3줄 요약**) 제공
- **AniList 계정 연동 (`설정 > 커뮤니티`)**:
  - OAuth 딥링크(`lilacanime://anilist-callback`) 또는 액세스 토큰으로 연동(Android Keystore 하드웨어 키 암호화 저장)
  - 회차 완료 기준(`70%` / `80%` / `90%`) 도달 시 진행 화수 자동 기록(역행 방지 · 오프라인 재시도 큐)
  - 작품 상세 **내 AniList** 카드(즐겨찾기 · 목록 상태 · 점수) 및 앱 찜 목록 연동

### 네이티브 AI 재생 · 프레임 보간 · 업스케일링 (선택형 토글)
- **설정 > 기능 및 AI > AI 재생**에서 켜고 끌 수 있는 **Media3 ExoPlayer 제로카피(`SurfaceTexture`) + 네이티브 GPU 렌더러** (기본값 OFF, 재생 중 즉시 기본 WebView 플레이어로 복귀 가능)
- **온디바이스 AI 프레임 보간 (RIFE 4.6 UHD · NCNN Vulkan FP16)**
  - AI가 양방향 광학 흐름(Flow)과 가림 마스크만 추론하고 **1080p 원본 픽셀을 안티-링잉 5-tap Catmull-Rom으로 직접 워핑**해 해상도 저하 없이 60/90/120fps 출력
  - 모델(약 10MB)은 앱 내에서 1회 자동 다운로드(SHA-256 무결성 검증)하며 별도 런타임이 필요 없음
  - 급격한 장면 전환(Scene Cut) 시 추론을 생략하고 원본 프레임으로 깔끔하게 전환
  - AI 보간이 정상 동작(`drop=0`)할 때는 중복 블록 매칭 모션 추정을 생략해 발열과 배터리를 절감
  - 기기 성능상 AI 추론이 지속적으로 느릴 경우(`>50ms`) 기본 프레임 보간으로 자동 전환 및 안내
- **비동기 Vulkan Compute / GLES 3.2 Compute 프레임 보간**
  - `AHardwareBuffer` 제로카피 연동 비동기 Vulkan Compute 모션 추정 및 GLES 3.2 Compute 폴백
  - 목표 프레임(`원본` / `60fps` / `90fps` / `120fps`) 및 **잔상·뭉개짐 줄이기** 4단계(`끄기` / `약하게` / `보통` / `강하게`) 지원
- **Qualcomm SGSR 1 업스케일링**
  - 하드웨어 `textureGather` 기반 SGSR 업스케일(`끄기` / `GSR 업스케일` / `GSR · 더 선명하게`), 애니 선화 링잉 억제 튜닝
- **고주사율 · 자막 · 클린업 완벽 연동**
  - `WindowManager.preferredDisplayModeId` · `Surface.setFrameRate`로 HyperOS/LTPO 기기의 대기 주사율 하락(50Hz 등) 방지
  - 네이티브 모드에서도 **ASS(`JASSUB`)** 및 **VTT/SRT/SMI** 자막 실시간 동기화
  - 워터마크 제거 및 박힌 자막 지우기 셰이더 4종 네이티브 GLES 포팅 및 실시간 영역 지정 지원

### Chromecast(TV) 전송
- 재생 중인 회차를 Chromecast · Google TV로 전송 (휴대폰이 같은 Wi-Fi의 TV에 스트림을 중계하는 LAN 게이트웨이, VPN 사용 중에도 Wi-Fi 주소로 중계)
- 화면의 자막(싱크 보정 · 번역 포함)을 TV에 함께 표시, 자막 켜기/끄기
- 플레이어 컨트롤 · OP/ED 스킵 · 시청 기록 동기화, 다음 화 자동 전송, 전송 종료 시 폰에서 이어보기
- 알림 · 잠금화면 컨트롤, Wi-Fi 변경 시 자동 종료

### 오프라인 다운로드
- HLS(분리 오디오 포함) 및 MP4 회차 다운로드, 이어받기, 자막·포스터·트랙 자동 첨부, 다운로드 시 자막 자동 번역 옵션

### 자막 검색 · 렌더링 · 관리 · 자동 싱크
- **자막 소스 및 사용자 지정 블로그**: Kairan · Csora · Anissia · Aniall · Jimaku 및 **사용자 지정 블로그**(`설정 > 자막 > 블로그 관리`, 네이버 블로그 · 티스토리 · 블로그스팟 · 구글 드라이브 폴더 최대 10개) 검색, ZIP · 7z · RAR4/RAR5 압축 해제, 교차 사이트 자막 트랙 조회(RE:Anime · Miruro)
- **자막 관리 · 내보내기 · 공용 폰트 보관함**:
  - `설정 > 자막 > 자막 관리` 및 플레이어 자막 탭에서 받은 자막·완료된 AI 번역 자막을 ASS 폰트와 함께 기기(`Download/LilacAnime/자막`)에 저장하거나 공유(Google Drive 등)
  - 여러 회차·작품 전체를 ZIP 하나로 일괄 내보내기, 저장한 ZIP을 열어 회차별 자막·폰트 자동 복원, 회차별 삭제 지원
  - 로컬 자막(`ASS` · `SSA` · `SRT` · `VTT` · `SMI`) · 폰트 불러오기 및 공용 폰트 보관함 자동 수집
- **렌더링 및 음성 기반 자동 싱크**:
  - ASS/SSA(`JASSUB`) 원본 효과 렌더링(번역 위치 유지, `PlayResY` 누락 보완 · 작은 대사 폰트 최소 가독 크기 자동 보정 · 스타일 및 인라인 `\fs`·`\bord`·`\shad` 배율 일괄 적용), TV 방송 자막 정리(VTT 변환·조각난 줄 합치기)
  - 회차 오디오를 MediaCodec으로 디코딩해 **Silero VAD v5**(`whisper.cpp`, 앱 내장 약 0.9MB)로 말소리 구간과 연속 확률 곡선을 추출 (VAD 미사용 시 대역 에너지 기반 판정으로 자동 대체)
  - HLS 스트림은 회차의 **15% · 50% · 82% 지점 3구간(각 약 90초)만 먼저 받아** 세 구간의 결과가 일치하면 전체 다운로드 없이 바로 싱크, 어긋나면 전체 분석으로 전환
  - 챕터 정보가 없는 스트림도 아이캐치 등 4초 이상 무음 구간에서 나눠 구간별로 맞추고, 말소리 시작점(Onset) 일치와 프레임레이트 차이(배속 보정)까지 반영해 0.01초 단위로 보정

### AI 자막 번역 및 음성 인식
- **클라우드 번역 API 7종**: Gemini · OpenAI · Claude · Qwen · DeepL · Raon · K-EXAONE 지원 (작품 정보·등장인물 문맥 반영, 번역 프롬프트 커스터마이징, 효과음·화자 제거 옵션, 클라우드 ↔ 로컬 AI 자동 폴백)
- **온디바이스 로컬 AI 번역**:
  - `llama.cpp` (GGUF): Snapdragon Hexagon NPU · Adreno OpenCL · Vulkan GPU · ARM64 CPU
  - `LiteRT-LM` (`.litertlm`): GPU · CPU · Snapdragon(QNN) / MediaTek(NeuroPilot) / Google Tensor(Edge TPU) NPU
- **온디바이스 Whisper AI 자막 (`whisper.cpp`)**: 일본어 음성 인식 자막 생성 및 자동 번역 (`Base` · 일본어 특화 **`Kotoba-Whisper v2.2 Q8_0 / Q5_0`**)

### 보안
- 번역 API 키 · TMDB API 키 · **AniList 연동 토큰**을 **Android Keystore(하드웨어 보호) + AES-256-GCM**으로 암호화해 저장

### 기기 동기화 · 인앱 업데이트
- 자체 배포 LilacAnime 서버(Vercel) 기반 시청 기록 · 찜 목록 기기 간 동기화 및 GitHub 릴리스 기반 APK 자동 업데이트 확인(설치 후 변경 사항 안내 포함)

---

## 프레임 보간 · AI 재생 권장 사양

네이티브 플레이어 보간은 **Android 8.0+(API 26), 64비트(`arm64-v8a`), OpenGL ES 3.1+ / Vulkan 1.1+** 기기에서 동작합니다.  
**설정 > 기능 및 AI > AI 재생**에서 켤 수 있으며, 켜두면 플레이어 내부 설정에도 **`AI 재생`** 탭이 표시됩니다.

### 보간 방식별 비교

| 방식 | 엔진 | 권장 AP / GPU | 특징 |
|---|---|---|---|
| **RIFE 4.6 UHD AI 보간** (권장) | NCNN Vulkan FP16 + 1080p Catmull-Rom 워핑 | Snapdragon 8 Gen 2 / 8 Gen 3 / 8 Elite 이상 (Adreno 740+) | 반복 패턴(지붕·창살)·빠른 액션에서도 잔상·자글거림 최소, 1080p 원본 선명도 유지 |
| **Vulkan 비동기 Compute 보간** | Vulkan 1.1+ `AHardwareBuffer` 제로카피 | 중급기 이상 Vulkan 1.1 지원 기기 (Adreno · Mali · Xclipse) | 초저부하(~1.5ms), AI 보간이 무거운 기기에서 60/90/120fps 안정 출력 |
| **GLES 3.2 Compute 보간** | OpenGL ES 3.1/3.2 Compute Shader | Vulkan AHB 미지원 기기 자동 폴백 | 별도 설정 없이 자동 전환 |

### AI 모션 추론 해상도 선택 가이드

RIFE 4.6 UHD는 저해상도 이미지를 덮어쓰지 않고 **모션(Flow)만 추론해 1080p 원본 픽셀을 직접 워핑**하므로, 추론 해상도를 낮춰도 화면 선명도는 1080p 그대로 유지됩니다.

| 옵션 | 내부 추론 크기 | 24fps 기준 실측 (Adreno 830) | 권장 |
|---|---|---|---|
| **320p (권장)** | `512 × 288` | **24 ~ 28ms (`drop=0`, 100% AI)** | 대부분의 기기 기본 권장 (1080p 선명도 유지 + 무드롭) |
| **360p (균형)** | `576 × 320` | 33 ~ 36ms (간헐적 소폭 드롭 가능) | 최상위 플래그십에서 미세 모션 정밀도 우선 시 |

- **고주사율 팁:** 120Hz 이상 디스플레이에서는 목표 프레임을 **`120fps`**(24fps의 정확히 5배수)로 설정하면 60fps보다 24fps 페이싱이 균일해 미세 끊김이 가장 적습니다.
- **자동 안전장치:** AI 추론이 평균 `50ms`를 초과하며 드롭이 4초 이상 지속되면 자동으로 AI 보간을 끄고 기본 Vulkan/GLES 보간으로 전환합니다.

---

## 로컬 번역 권장 사양

로컬 AI 번역은 64비트(`arm64-v8a`) 기기에서 동작합니다. 속도는 AP(가속 장치)가, 고를 수 있는 모델은 램 용량이 정합니다.

### AP별 가속 (`llama.cpp`)

| AP | 가속 방식 | 비고 |
|---|---|---|
| Snapdragon 8 Gen 2 이상 (8 Gen 2 · 8 Gen 3 · 8 Elite · 8 Elite Gen 5) | Hexagon NPU → Adreno GPU(OpenCL) → CPU | 가장 빠름. 앱에 Hexagon v73~v85용 NPU 라이브러리 내장 |
| Snapdragon 8 Gen 1 이하, 7 시리즈 등 | Adreno GPU(OpenCL) → CPU | NPU 미지원 |
| Exynos | GPU(Vulkan) → CPU | NPU 미지원 |
| 그 외 (Dimensity 등) | CPU | 가벼운 모델 권장 |

**설정 > 로컬 AI > 가속 방식**에서 이 기기에서 쓸 수 있는 장치만 고를 수 있습니다. 고른 장치로 모델을 불러오지 못하면 CPU로 번역합니다.

### 램별 GGUF 모델 (`llama.cpp`)

| 모델 | 크기 | 권장 | 기종 예 |
|---|---|---|---|
| **Gemma 4 E4B** (기본, 가장 정확) | 5.2GB | Snapdragon 8 Gen 2 이상 + 램 12GB 이상 | 갤럭시 S25 시리즈, S24 Ultra, S23 Ultra, Z 폴드5 · 6, Z 플립6 |
| **Aya Expanse 8B** (호칭 우수) | 5.1GB | 램 12GB 이상 | 형/누나 등 한국어 호칭 정확도 중시 시 |
| **Gemma 4 E2B** (가볍고 빠름) | 3.4GB | Snapdragon 8 Gen 2 이상 + 램 8GB 이상 | 갤럭시 S23 · S23+, Z 플립5 |
| **Hy-MT2 1.8B** (가장 가벼움) | 1.1GB | 그 외 기기 | Snapdragon 8 Gen 1 이하, Exynos · Dimensity 기기 |

- 램이 10GB 미만인 기기에서 Gemma 4 E4B / Aya Expanse 8B를 고르면 앱이 메모리 부족 경고를 띄웁니다.
- 국내판 갤럭시 S24 · S24+는 Exynos 2400이라 `llama.cpp` NPU 가속이 되지 않습니다(S24 Ultra만 Snapdragon).
- Whisper AI 자막(`Base` · `Kotoba v2.2`)의 NPU 가속도 Snapdragon 8 Gen 2 이상에서만 동작하며, 그 외 기기에서는 CPU로 처리합니다.

### LiteRT-LM 모델 (시험 기능)

`.litertlm` 모델은 `llama.cpp` 대신 Google의 LiteRT-LM으로 실행됩니다(고른 모델의 파일 형식으로 엔진이 결정됩니다). 같은 Gemma 4를 더 작게 담아 메모리를 덜 씁니다.

| 모델 | 크기 | 가속 |
|---|---|---|
| Gemma 4 E4B (LiteRT-LM) | 3.7GB | GPU → CPU (12GB+ 램 권장) |
| Gemma 4 E2B (LiteRT-LM) | 2.6GB | GPU → CPU (8GB+ 램 권장) |
| Gemma 4 E2B NPU (LiteRT-LM) | 2.6GB | Snapdragon · MediaTek NPU (처음 한 번 기기에서 컴파일) |
| Gemma 4 E2B Tensor G5 / G6 (LiteRT-LM) | 3.2GB / 3.5GB | Google Tensor G5 · G6 NPU 전용 (사전 컴파일, 바로 실행) |

- 앱에 LiteRT NPU 디스패치(`2.4.1` — Qualcomm · MediaTek · Google Tensor)가 내장되어 있습니다.
- Snapdragon NPU는 **설정 > 로컬 AI > 로컬 AI 실행 환경**에서 **Snapdragon NPU 런타임**(Qualcomm QNN, 약 82MB)을 1회 추가로 받아야 쓸 수 있습니다.
- Exynos NPU는 LiteRT의 Samsung 디스패치 라이브러리가 앱에 들어 있을 때만 쓸 수 있습니다(현재 빌드에는 없음).
- 직접 추가 버튼으로 기기에 있는 `.gguf` · `.litertlm` 파일도 불러올 수 있습니다.

---

## 기술 스택

| 영역 | 구성 요소 |
|---|---|
| **Android (Kotlin)** | WebView UI 호스트, `VerifyWebView`(확장 사이트 사용자 인증 창), 네이티브 브리지, `WebViewProxyManager`(로컬 DPI 우회 연동), Media3 ExoPlayer `1.11.1` · 네이티브 플레이어 컨트롤러, MediaCodec 음성 처리 · Silero VAD, Android Keystore 키 보호, `LiteRT-LM 0.19.1` + NPU 디스패치 `2.4.1`, Local AI / Whisper JNI 서비스, Google Cast SDK |
| **Backend (Rust)** | 로컬 HTTP/IPC 서버(`axum`), 스트림·ECH 프록시(`rustls`), 로컬 DPI 우회 프록시(`dpi_proxy`), Cast LAN 게이트웨이, 6종 사이트 스크래퍼, 다운로드 매니저, 자막 검색(블로그 포함)/변환/싱크/내보내기, AniList 리뷰·추천·OAuth 연동, 번역 파이프라인, `QuickJS`(`rquickjs`) 만화·소설 JS 확장 런타임(`Mangayomi` · `LNReader`) 및 `CBZ`/`CBR`/`CB7`/`EPUB`/`TXT` 리더 백엔드, API 키·토큰 AES-256-GCM 암호화, Fat LTO 릴리스 최적화 |
| **Native (C++ / CMake)** | 네이티브 영상 렌더러(EGL/GLES 3.2 · 비동기 Vulkan Compute · `ncnn` Vulkan RIFE 4.6 UHD · Qualcomm SGSR 1 · 워터마크/자막 클린업 셰이더), `llama.cpp` JNI(Hexagon NPU · OpenCL · Vulkan), `whisper.cpp` JNI(음성 인식 · Silero VAD), OpenCL 프록시 |
| **Frontend** | HTML / CSS / JavaScript (`hls.js` 지연 로딩, `JASSUB`, `Anime4K`, 네이티브 플레이어 어댑터, 모바일 제스처, 리퀴드 글래스 탭 바 · 홈 탭 길게 누르기 콘텐츠 전환, 만화·소설 리더, AniList 커뮤니티 UI) |

---

## 빌드 방법

새 PC에서 처음 설정하는 방법, 고정된 툴체인 버전, 자주 나는 빌드 문제는 [docs/DEV_ENVIRONMENT.md](docs/DEV_ENVIRONMENT.md)에 정리돼 있습니다.

### 요구 사항
- **JDK 17 이상** (`JAVA_HOME`), **Gradle 9.6.0** · **AGP 9.5.3** · **Kotlin 2.4.21**
- **Android SDK** (`compileSdk 36`, `targetSdk 35`, `minSdk 26`) · **NDK 27 (`27.2.12479018`)** · **CMake 3.22.1** (`ANDROID_HOME`, `ANDROID_NDK_HOME`)
- **Rust** (`aarch64-linux-android` 타깃, `arm64-v8a` 단일 ABI 빌드) 및 **`cargo-ndk`**

### 테스트
```bash
cd rust && cargo test --lib                               # Rust 단위 테스트
./.cache/gradle-9.6.0/bin/gradle :app:testDebugUnitTest   # Kotlin JVM 테스트
```

### Debug APK 빌드
```bash
./.cache/gradle-9.6.0/bin/gradle assembleDebug --no-daemon
# Rust 변경 없이 Android/C++/JS만 빠르게 빌드할 때:
./.cache/gradle-9.6.0/bin/gradle assembleDebug -x buildRust --no-daemon
```

### Release APK 빌드 (Windows, R8 적용)
JDK·Gradle 경로와 앱 버전을 자동 감지해 `LilacAnime-v<버전>.apk`를 생성합니다.
```bat
build-apk.bat
```

---

## 출처 및 라이선스

- 원 제작자 프로젝트:
  - [dream150/LilacAnime](https://github.com/dream150/LilacAnime)
  - [whispelyn-byte/LilacAnime-desktop](https://github.com/whispelyn-byte/LilacAnime-desktop)
- 온디바이스 AI 프레임 보간 모델 및 런타임:
  - [Tencent/ncnn](https://github.com/Tencent/ncnn) (BSD-3-Clause)
  - [nihui/rife-ncnn-vulkan](https://github.com/nihui/rife-ncnn-vulkan) (`rife-v4.6`, MIT)
  - Qualcomm Snapdragon Game Super Resolution 1 (BSD-3-Clause)
- 음성 구간 감지 · 음성 인식 모델:
  - [snakers4/silero-vad](https://github.com/snakers4/silero-vad) (v5, MIT) · [ggml-org/whisper.cpp](https://github.com/ggml-org/whisper.cpp) (MIT) · Kotoba-Whisper v2.2
- 만화 · 소설 JS 확장 런타임:
  - [QuickJS](https://bellard.org/quickjs/) (`rquickjs`, MIT)
