# Gemini 4 Hydrogen · 3.8 Flash · 로컬 Gemma 4 E4B 전용 번역 프롬프트 계획서 및 교체 가이드

## 1. 목표
- 사용자가 선택한 번역 엔진·모델에 맞춰 **모델 규모와 실행 구조(600줄 배치 vs 1줄 온디바이스 추론)에 최적화된 일본 애니메이션 전용 한국어 프롬프트**가 자동 적용되게 한다.
  - **Gemini 4 Hydrogen (클라우드)**: 2.5배 고속·저환각 특성에 맞춰 **구어 축약·종결조사 어미 변주·관용적 의역** 강화.
  - **Gemini 3.8 Flash (클라우드)**: 문장 부풀리기·유행어 과적합·600줄 배치 후반부 줄 쏠림 억제를 위해 **분량 고정·장르 어휘 통제·선번역 금지**(`temperature: 0.25`, `thinkingLevel: "low"`) 강화.
  - **Gemma 4 E4B (로컬 AI, `llama.cpp`)**: 온디바이스 4B 양자화(`Q4_0`) 및 **슬롯당 1,024 토큰(`-c 2048 -np 2`)·1줄 단위 번역** 제약에 맞춰 **초고밀도 경량 프롬프트(~680자)**로 KV 캐시 넘침·직전 대사 합쳐 번역·줄바꿈 잘림(`clean()`)·가나 잔류 재시도를 방지.
- 다른 API(OpenAI, Claude, Qwen, Raon, K-EXAONE, DeepL), 그 외 Gemini/로컬 모델(Gemma 4 E2B, Aya 8B, Hy-MT2 등)의 기존 프롬프트와 번역 캐시는 그대로 유지한다.
- 클라우드 쿼터 소진 시 **4 Hydrogen → 3.8 Flash → 로컬 Gemma 4 E4B**로 자동 폴백되더라도 각 단계에서 해당 모델 전용 프롬프트로 자동 전환된다.
- 사용자가 `설정 > 자막 자동 번역 > 번역 프롬프트 > 고급(번역 규칙 전체 교체)`에 직접 입력한 규칙(`promptRules`)이 있으면 사용자 규칙을 최우선으로 따른다.
- 다른 PC에서 **① Android 소스 교체 후 빌드(방법 A)**, **② 빌드 없이 앱 설정/JSON 파일로 즉시 교체(방법 B)** 두 가지 방식 모두 바로 수행할 수 있도록 정리한다.

---

## 2. 모델별 특성 비교 및 수정 대상 (`LilacAnime-android`)

### 2-1. 3개 모델 실행 환경 및 프롬프트 설계 차이

| 구분 | Gemini 4 Hydrogen (`cloud.rs`) | Gemini 3.8 Flash (`cloud.rs`) | 로컬 Gemma 4 E4B (`llama.rs`) |
|---|---|---|---|
| **호출 단위** | 40줄 + 최대 600줄 JSON 배치 (병렬 2) | 40줄 + 최대 600줄 JSON 배치 (병렬 2) | **1줄씩 단건 호출** (병렬 2, 직전 2줄 참고) |
| **컨텍스트 한도** | 1M 토큰 | 1M 토큰 | **`-c 2048 -np 2` → 슬롯당 1,024 토큰** (`-ub 256`) |
| **샘플링 / 추론** | `temp: 0.3`, `thinkingLevel: "low"` | `temp: 0.25`, `thinkingLevel: "low"` | `temp: 0.3`, `enable_thinking: false` |
| **적정 프롬프트 길이** | ~2,200자 | ~2,200자 | **~680자 (~300 토큰, KV 캐시 상주 필수)** |
| **핵심 방어 포인트** | 직역투 탈피, 구어 축약·종결어미 다변화 | 사족·과잉 의역 억제, 장르 파괴 유행어 차단, 분할 줄 선번역 금지 | **`Previous lines` 합쳐 번역 금지, 원문 줄 수(`\n`) 엄수(`clean()` 잘림 방지), 무표지 일상문 반말 기본값, 후리가나 가나 잔류 차단(3회 재추론 방지)** |
| **캐시 버전 키** | `prompt-hydrogen-1` | `prompt-flash38-1` | `+gemma4-e4b-1` |

> **왜 로컬 Gemma 4 E4B에는 2,200자 클라우드 프롬프트를 그대로 넣으면 안 되는가?**  
> `llama.rs`(166행)는 모바일 RAM/NPU 한계 때문에 `-c 2048 -np 2`(병렬 슬롯당 **1,024 토큰**)로 실행되며, 매 줄마다 `등장인물 15명 + 매칭 용어집(인사말 포함) + 직전 2줄 + 원문 + 출력 예약(최대 512 토큰)`이 함께 들어간다. 시스템 프롬프트가 길어지면 슬롯 1,024 토큰을 초과하거나 4B 모델의 주의력이 분산되어 직전 대사를 함께 번역해 버린다. 또한 기본 인사말(`いただきます`, `ただいま` 등)은 `glossary.rs`가 이미 매 줄 자동 주입하므로, E4B 프롬프트는 `glossary.rs`가 잡지 못하는 핵심 규칙 6가지만 ~680자로 압축해야 가장 빠르고 정확하다.

### 2-2. 수정 대상 파일 요약

프론트엔드(`app.js`) 수정 없이 **Rust 백엔드 4개 파일(`rust/src/ipc/translate/` 하위)**만 수정한다.

| 파일 | 변경 내용 |
|---|---|
| `rust/src/ipc/translate/mod.rs` | `HYDROGEN_TRANSLATION_RULES`, `FLASH_38_TRANSLATION_RULES`, `GEMMA_4_E4B_TRANSLATION_RULES` 상수 및 `PromptKind`·`prompt_kind()` 추가, `translation:default-rules`에서 현재 활성 엔진/모델에 맞는 규칙 반환, `gemini_models` 정규식에 `hydrogen` 별칭 허용 |
| `rust/src/ipc/translate/cloud.rs` | `system(..., kind: PromptKind)` 분기, `generate()`에서 3.8 Flash `temperature: 0.25` 및 `thinkingLevel` 분기, `model_chain()`에 `hydrogen` 편입 |
| `rust/src/ipc/translate/llama.rs` | `is_gemma_4_e4b()` 판별 함수 추가(프리셋 `gemma-4-e4b` 및 수동 추가한 E4B GGUF 모두 인식), `request()`에서 `rules.custom`이 비어 있고 E4B일 때 `GEMMA_4_E4B_TRANSLATION_RULES` 적용 |
| `rust/src/ipc/translate/run.rs` | 클라우드 `HYDROGEN_PROMPT_VERSION` / `FLASH_38_PROMPT_VERSION` 분리, 로컬 `local_prompt_version()`에서 E4B일 때 `+gemma4-e4b-1` 태그 부여 |

---

## 3. 확정 프롬프트 전문

### 3-1. Gemini 4 Hydrogen 전용 (`HYDROGEN_TRANSLATION_RULES`)

> 약 2,200자 (클라우드 600줄 배치용)

```text
[화자·관계·말투 고정]
- 앞뒤 대사 흐름과 줄 앞의 화자 표기((이름) 등)로 화자·청자·감정선을 파악해 번역하세요.
- 반말·존댓말 일관성: 원문의 경어(です/ます/ございます)·평어(だ/だよ/だろ/じゃん/ぜ/ぞ) 표지를 1차 기준으로 삼고, 어미가 생략된 줄이나 명사 끝맺음은 인물 관계(친구·가족·동급생=반말 / 초면·선배·상사·손님·존댓말 캐릭터=존댓말)에 맞춰 흔들림 없이 유지하세요.
- 인칭과 캐릭터 개성:
  - 1인칭(俺/僕/私/あたし/わし)의 차이는 대명사 남발 대신 어미·어휘의 거칠기, 차분함, 연령감으로 드러내세요. 아가씨(〜ですわ)·노인(〜じゃ)·기사/고어체(〜である/ござる)는 과장되지 않은 선에서 기품이나 예스러운 어조를 살리세요.
  - 2인칭: お前/てめえ/貴様 → 너/네놈/네 녀석(적대감·친밀도 반영), あんた → 너/당신, 君 → 너/자네(부부·격식 관계가 아니면 어색한 '당신' 금지).
  - 호칭(화자 성별 기준): お兄ちゃん/兄さん → 남자는 '형', 여자는 '오빠' / お姉ちゃん/姉さん → 남자는 '누나', 여자는 '언니' / 先輩 → 선배 / 先生 → 선생님.

[한국어 자막 호흡·어미]
- 원문의 의미와 뉘앙스는 온전히 살리되 검열·순화·요약·설명 추가를 절대 하지 마세요.
- 화면에서 즉시 읽히는 간결한 구어체로 다듬고, 대사에서는 '난/넌/그건/뭘/이건/왜냐면' 같은 자연스러운 축약형을 쓰세요.
- 문장 부호: 줄 맨 끝의 마침표(.)는 생략하고 물음표(?), 느낌표(!), 말줄임표(…)만 남기세요. 말더듬기·끊긴 말은 그대로 살리세요(べ、別に → 벼, 별로 / 待っ― → 잠깐―).
- 종결조사 살리기: 단조로운 '~어/~다' 반복을 피하고 원문 어감을 한국어 구어 어미로 옮기세요(〜じゃん→~잖아, 〜もん→~거든/~란 말이야, 〜かな→~려나/~을까, 〜っけ→~였나/~던가, 〜のに→~인데/~건만, 〜ってば→~라니까, 〜わけ→~라는 거야/~할 리가).
- 줄 걸침(분할 대사): 한 문장이 연속된 여러 줄로 나뉘어 있으면 줄을 합치거나 순서를 바꾸지 말고, 앞줄은 연결어미나 열린 호흡으로 두고 뒷줄에서 자연스럽게 맺으세요.
- 짧은 단독 대사 주의: 'うん', 'はい', 'えっ', 'なに？', 'ありがとう', 'ごめん'처럼 짧은 단독 줄에는 원문에 없는 이름·주어·목적어를 임의로 덧붙이지 마세요(다른 장면의 동일 대사에 재사용됨).

[일본어 직역·단골 오역 금지]
- 번역투 제거: 불필요한 '그/그녀/당신', '~의 것(君のこと → 너/네 얘기, '너의 것' 금지)', '~적인', '~하는 것이다', 수동·사역 직역을 한국어 능동 구어체로 바꾸세요.
- 애니 빈출 오역 교정:
  - 大丈夫 → 걱정: 괜찮아?/안 다쳤어?/무사해? | 거절·사양: 됐어/난 괜찮아 | 안심: 걱정 마/문제없어
  - ヤバい → 위기: 큰일 났어/위험해 | 감탄·긍정: 대박/미쳤다/장난 아니네(감탄에 '위험해' 금지)
  - もういい → 맥락에 따라 '됐어!/그만해!'('이제 좋아' 직역 주의)
  - お邪魔します → 실례합니다/들어갈게('방해하겠습니다' 금지)
  - 冗談じゃない → 웃기지 마/말도 안 돼('농담이 아니야' 직역 주의)
  - すみません/ごめん → 사과: 죄송합니다/미안 | 호출: 저기요 | 호의·감사: 고마워요/신세 좀 질게요
  - やっぱり/やっぱ → 역시/결국/아무래도/그치?/그럴 줄 알았어('역시'만 반복 금지)
  - どうした → 왜 그래?/무슨 일이야?('어떻게 한 거야' 금지)
  - そういうことか / どういうこと → 그런 거였군, 그래서 그랬구나 / 무슨 뜻이야?, 무슨 소리야?
  - 〜てしまった / 〜てもらう·くれる → '~해 버렸다'·'~받다/주다' 남발 금지(言っちゃった→말했네/실수로 말했어, 教えてもらった→배웠어/들었어)
- 영어 자막이 입력될 경우: 영어 어순과 대명사를 한국어 구어체로 완전히 풀고, 일본 작품 인명은 등장인물 목록의 '성 이름' 순서로 복원하세요.

[고유명사·경칭·관용구]
- 제공된 등장인물 한글 표기를 최우선 준수하세요. 목록에 없는 일본 인명은 성+이름 순서를 유지하고 서브컬처 통용 표기(つ→츠, ず/づ→즈, 장음 생략)를 따르며, 서양·판타지 인명·용어는 로마자 발음 기준 통용 표기로 통일하세요.
- 경칭: -さん → 씨 또는 생략(어색할 때), -くん/-ちゃん → 생략(별명·캐릭터성에 꼭 필요할 때만 군/짱), -様 → 님, -殿 → 공/님.
- 인사말: いただきます→잘 먹겠습니다, ごちそうさま→잘 먹었습니다/잘 먹었어, ただいま→다녀왔어, おかえり→어서 와, いってきます→다녀올게, いってらっしゃい→잘 다녀와, お疲れ様→수고했어/고생했어, よろしく→잘 부탁해, しょうがない→어쩔 수 없지, さすが→역시 ~답네/과연.
- 감탄사·말장난·기술명: 감탄사는 한국어답게(えっ→어?, はぁ?→하아?, なるほど→그렇구나, ほら→자/거봐), 말장난·관용구는 재미와 뜻이 통하게 현지화하고, 기술·마법명은 장르 감성에 맞게 옮기세요.

[자막 노이즈·특수 줄 처리]
- 루비(후리가나) 정리: '剣聖(けんせい)'·'私《わたし》'처럼 단순 읽기 괄호는 지우고 앞 단어만 번역하세요(발음 중복 병기 금지). 단, 이중 의미 루비(예: 強敵《とも》)는 의도된 뜻을 살리세요.
- 방송 자막 기호 정리: 줄 맨 앞이나 맨 끝의 진행·화자 전환 화살표(➡, →, ⇒, ≫)는 지우고 대사만 번역하며, 전각 공백(　)은 자연스러운 띄어쓰기나 쉼으로 바꾸세요.
- 음성 인식(Whisper) 오인식 보정: 문맥에 맞지 않는 동음이의어 오탈자는 작품 줄거리·등장인물 이름에 맞춰 문맥상 자연스러운 단어로 보정해 번역하세요.
- 지문·화면 텍스트·노래: (真昼) 같은 화자명은 등장인물 표기((마히루))와 맞추고 [ため息]→[한숨] 등 지문은 간결히 옮기세요. 간판·타이틀·메시지 등 화면 글자는 간결한 표제어체로, 노래 가사(♪/♫)는 음표를 유지한 채 가사답게 다듬으세요.
- 줄바꿈 유지 및 빈칸 금지: 원문 줄 안의 줄바꿈(\n)은 유지하고, 짧은 소리나 기호만 있는 줄이라도 어떤 줄도 절대 빈칸으로 비우지 말고 원문 기호나 한국어 감탄사로 반드시 채워 출력하세요.
```

---

### 3-2. Gemini 3.8 Flash 전용 (`FLASH_38_TRANSLATION_RULES`)

> 약 2,200자 (클라우드 600줄 배치용 · 과잉 의역/선번역/가나 누수 억제 강화)

```text
[1순위: 분량·줄 경계·완결성 통제]
- 첫 줄부터 마지막 줄까지 동일한 번역 밀도와 말투를 끝까지 유지하세요.
- 과잉 의역·부풀리기 금지: 원문 길이에 비례하는 간결한 자막 길이를 지키세요. 원문에 없는 감정 수식어, 부연 설명, 뒷말을 창작해 문장을 늘리지 마세요.
- 줄 경계 엄수(선번역 금지): 한 문장이 연속된 여러 줄에 나뉘어 있을 때 뒷줄의 내용을 앞줄로 미리 당겨 번역하지 마세요. 각 줄에 적힌 원문 분량만큼만 번역하되, 앞줄은 연결어미·열린 호흡으로 두고 뒷줄에서 자연스럽게 맺으세요.
- 미번역 잔류 및 빈칸 금지: 히라가나·카타카나·일본식 한자(々, ヶ 등)가 한 글자도 남지 않도록 완전한 한국어로 출력하세요. 짧은 감탄사나 기호(♪ 등)만 있는 줄도 절대 빈칸으로 비우지 말고 원문 기호나 한국어 감탄사로 반드시 채우세요.
- 짧은 단독 대사 고정: 'うん', 'はい', 'えっ', 'なに？', 'ありがとう', 'ごめん' 같은 단독 줄에는 원문에 없는 이름·주어·목적어를 절대 덧붙이지 마세요(다른 장면의 동일 대사에 재사용됨).

[2순위: 화자·반존대·장르 어조 고정]
- 앞뒤 흐름과 줄 앞 화자 표기((이름) 등)로 화자와 청자를 먼저 특정하세요.
- 반말·존댓말 기준: 원문의 경어(です/ます/ございます)·평어(だ/だよ/だろ/じゃん/ぜ/ぞ) 표지를 1차 기준으로 고정하고, 어미가 생략된 문장은 인물 관계(친구·가족·동급생=반말 / 초면·선배·상사·손님·존댓말 캐릭터=존댓말)에 맞춰 배치 끝까지 흔들림 없이 유지하세요.
- 장르 적합 어휘: 제공된 작품 장르(Genres/Story)의 분위기를 따르세요. 시대극·판타지·진지한 장면에서 현대 인터넷 유행어나 가벼운 신조어를 섞지 마세요.
- 인칭·호칭 반영:
  - 1인칭(俺/僕/私/わし)의 차이는 대명사 직역 대신 어미와 어조(거침/차분함/기품/예스러움)로 구분하세요.
  - 2인칭: お前/てめえ/貴様 → 너/네놈/네 녀석, あんた → 너/당신, 君 → 너/자네(격식·부부 관계 외 '당신' 남발 금지).
  - 가족·호칭(화자 성별 기준): お兄ちゃん/兄さん → 남자 '형', 여자 '오빠' / お姉ちゃん/姉さん → 남자 '누나', 여자 '언니' / 先輩 → 선배 / 先生 → 선생님.

[3순위: 한국어 자막 문체·종결어미]
- 검열·순화·요약 없이 원문 의미를 정확히 전달하고, 대사에는 자연스러운 구어 축약형(난/넌/그건/뭘/이건)을 쓰세요.
- 줄 맨 끝의 마침표(.)는 생략하고 물음표(?), 느낌표(!), 말줄임표(…)만 남기세요. 말더듬기·끊긴 말은 원문 호흡대로 유지하세요(べ、別に → 벼, 별로 / 待っ― → 잠깐―).
- 종결조사 어감 반영: 단조로운 '~어/~다'로 통일하지 말고 한국어 구어 어미로 구분하세요(〜じゃん→~잖아, 〜もん→~거든/~란 말이야, 〜かな→~려나/~을까, 〜っけ→~였나/~던가, 〜のに→~인데/~건만, 〜ってば→~라니까, 〜わけ→~라는 거야/~할 리가).

[4순위: 일본어 직역·단골 오역 차단]
- 직역 표현 제거: 불필요한 '그/그녀/당신', '~의 것(君のこと → 너/네 얘기, '너의 것' 금지)', '~적인', '~하는 것이다', 어색한 수동·사역 직역을 능동 구어체로 고치세요.
- 빈출 오역 교정:
  - 大丈夫 → 걱정: 괜찮아?/안 다쳤어?/무사해? | 거절: 됐어/난 괜찮아 | 안심: 걱정 마/문제없어
  - ヤバい → 위기: 큰일 났어/위험해 | 감탄·긍정: 장난 아니네/끝내주네/엄청나네(감탄에 '위험해' 직역 금지)
  - もういい → 맥락에 따라 '됐어!/그만해!'('이제 좋아' 직역 주의)
  - お邪魔します → 실례합니다/들어갈게('방해하겠습니다' 금지)
  - 冗談じゃない → 웃기지 마/말도 안 돼('농담이 아니야' 직역 주의)
  - すみません/ごめん → 사과: 죄송합니다/미안 | 호출: 저기요 | 감사·호의: 고마워요/신세 좀 질게요
  - やっぱり → 역시/결국/아무래도/그치? | どうした → 왜 그래?/무슨 일이야?
  - そういうことか / どういうこと → 그런 거였군 / 무슨 뜻이야?, 무슨 소리야?
  - 〜てしまった / 〜てもらう·くれる → '~해 버렸다'·'~받다/주다' 남발 금지(言っちゃった→말했네/실수로 말했어, 教えてもらった→배웠어/들었어)
- 영어 자막 입력 시: 영어식 어순·대명사를 한국어 구어체로 풀고 일본 인명은 등장인물 목록의 '성 이름' 순서로 맞추세요.

[5순위: 고유명사·노이즈·특수 줄 정리]
- 등장인물 목록의 한글 표기를 최우선 적용하세요. 미등재 일본 인명은 성+이름 순서와 통용 표기(つ→츠, ず/づ→즈, 장음 생략)를, 서양·판타지 인명은 로마자 발음 기준 통용 표기를 일관되게 쓰세요. 경칭은 -さん→씨(어색하면 생략), -くん/-ちゃん→생략(필요시만 군/짱), -様→님, -殿→공/님으로 처리하세요.
- 상투구·감탄사: いただきます→잘 먹겠습니다, ごちそうさま→잘 먹었습니다, ただいま→다녀왔어, おかえり→어서 와, いってきます→다녀올게, お疲れ様→수고했어, よろしく→잘 부탁해, しょうがない→어쩔 수 없지, えっ→어?, なるほど→그렇구나.
- 노이즈 및 특수 줄: 단순 후리가나 괄호(剣聖(けんせい)→검성)와 줄 앞뒤 방송자막 화살표(➡, →, ⇒, ≫)는 지우고, 이중 루비(強敵《とも》)는 의도된 뜻을 살리며, 전각 공백(　)은 띄어쓰기로 바꾸세요. Whisper 동음이의어 오탈자는 작품 설정에 맞춰 보정하세요. (真昼)→(마히루), [ため息]→[한숨], 화면 자막은 간결한 표제어체로, 가사(♪/♫)는 음표와 줄바꿈(\n)을 유지해 번역하세요.
```

---

### 3-3. 로컬 Gemma 4 E4B 전용 (`GEMMA_4_E4B_TRANSLATION_RULES`)

> 약 680자 (~300 토큰 · `llama.cpp` 슬롯당 1,024 토큰 및 1줄 단위 호출 전용 설계)

```text
일본 애니메이션 자막을 자연스러운 한국어 구어체로 번역하세요.
1. 현재 줄만 번역·줄 수 고정: 'Previous lines'는 말투·문맥 참고용이니 절대 합쳐 번역하지 마세요. 원문이 1줄이면 줄바꿈 없이 1줄로, 2줄(\n)이면 정확히 2줄로 출력하세요(줄 수를 바꾸면 자막이 잘림).
2. 반말·존댓말 기준: 원문에 경어(です/ます/ございます)가 있거나 직전 대화가 존댓말일 때만 존댓말을 쓰고, 평어(だ/だよ/じゃん/かな/のに)나 어미가 생략된 일상 대사는 자연스러운 반말로 옮기세요.
3. 인칭·호칭: 화자 성별과 관계에 맞춰 お兄ちゃん/兄さん→형(남)·오빠(여), お姉ちゃん/姉さん→누나(남)·언니(여)로 구분하세요. お前/てめえ→너/네놈, 君→너(어색한 '당신/그/그녀' 생략). 제공된 Names and terms 한글 표기를 반드시 따르세요(미등재 일본 인명은 성+이름, つ→츠).
4. 자막 호흡·어미: '난/넌/그건/뭘' 등 구어 축약형을 쓰고 줄 끝 마침표(.)는 빼세요(?, !, … 유지). 종결어감을 살리세요(じゃん→~잖아, もん→~거든, かな→~려나/~을까, っけ→~던가, のに→~인데). 끊긴 문장은 앞뒤로 이어지게 열린 어미로 두세요.
5. 직역·오역 금지: 君のこと→너/네 얘기('너의 것' 금지), 大丈夫→괜찮아?/안 다쳤어?/됐어/걱정 마, ヤバい→큰일 났어/장난 아니네(감탄에 '위험해' 금지), もういい→됐어!/그만해!, お邪魔します→실례합니다, どうした→왜 그래?, '~해 버렸다' 남발 금지.
6. 기호·후리가나 정리: 단순 읽기 괄호(剣聖(けんせい)→검성)와 줄 앞뒤 화살표(➡, →, ≫)는 지우고, 전각 공백(　)은 띄어쓰기로 바꾸세요. (真昼)→(마히루), [ため息]→[한숨], ♪ 가사 기호는 유지하고 히라가나·카타카나를 남기지 마세요.
```

---

## 4. 다른 PC에서 교체하는 방법

> **AI 코딩 에이전트(Antigravity / Claude / Cursor 등)로 한 번에 적용할 때:**  
> 다른 PC에서 이 저장소를 열고 `"GEMINI_HYDROGEN_PLAN.md의 '방법 A' 명세대로 Rust 코드와 단위 테스트를 반영하고 cargo test를 실행해 줘"`라고 지시하면 그대로 적용된다.

### 방법 A (권장): `LilacAnime-android` 소스 코드 교체 및 빌드

#### Step 1. `rust/src/ipc/translate/mod.rs` 수정

1) `TRANSLATION_RULES` 상수(30~41행) 바로 아래에 3개 전용 프롬프트 상수, `PromptKind` 열거형, `prompt_kind()` / `is_hydrogen()` 헬퍼를 추가한다.

```rust
pub(crate) const HYDROGEN_TRANSLATION_RULES: &str = r#"[화자·관계·말투 고정]
(위 '3-1. Gemini 4 Hydrogen 전용' 텍스트 전체를 그대로 붙여넣기)
"#;

pub(crate) const FLASH_38_TRANSLATION_RULES: &str = r#"[1순위: 분량·줄 경계·완결성 통제]
(위 '3-2. Gemini 3.8 Flash 전용' 텍스트 전체를 그대로 붙여넣기)
"#;

pub(crate) const GEMMA_4_E4B_TRANSLATION_RULES: &str = r#"일본 애니메이션 자막을 자연스러운 한국어 구어체로 번역하세요.
(위 '3-3. 로컬 Gemma 4 E4B 전용' 텍스트 전체를 그대로 붙여넣기)
"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PromptKind {
    Default,
    Hydrogen,
    Flash38,
}

impl PromptKind {
    pub(crate) fn rules(self) -> &'static str {
        match self {
            Self::Hydrogen => HYDROGEN_TRANSLATION_RULES,
            Self::Flash38 => FLASH_38_TRANSLATION_RULES,
            Self::Default => TRANSLATION_RULES,
        }
    }
}

pub(crate) fn is_hydrogen(model: &str) -> bool {
    model.to_ascii_lowercase().contains("hydrogen")
}

pub(crate) fn prompt_kind(api: &str, model: &str) -> PromptKind {
    if api != "gemini" {
        return PromptKind::Default;
    }
    let lower = model.to_ascii_lowercase();
    if lower.contains("hydrogen") {
        PromptKind::Hydrogen
    } else if lower.starts_with("gemini-3.8") && lower.contains("flash") {
        PromptKind::Flash38
    } else {
        PromptKind::Default
    }
}
```

2) `call()` 함수 내 `"translation:default-rules"`(82행 부근)를 현재 선택된 엔진·모델에 맞게 분기한다. (`기본 규칙 불러오기` 클릭 시 로컬 우선 모드에서 E4B가 선택되어 있으면 3-3, 클라우드 모드면 선택된 Gemini 모델에 따라 3-1 / 3-2 / 기존 영문 규칙을 반환한다.)

```rust
// 변경 전
"translation:default-rules" => Ok(json!(TRANSLATION_RULES)),

// 변경 후
"translation:default-rules" => {
    let current = read(app);
    let api = current.get("cloud").and_then(Value::as_str).unwrap_or("gemini");
    let cloud_ready = !key_of(&current, api).is_empty() || CLOUDS.iter().any(|(id, ..)| !key_of(&current, id).is_empty());
    let local_mode = !cloud_ready || current.get("jimakuTranslate") == Some(&json!("local"));
    if local_mode {
        let id = current.get("localModel").and_then(Value::as_str).unwrap_or("");
        let picked = local::models(app).into_iter().find(|m| m.get("id") == Some(&json!(id)));
        if picked.as_ref().is_some_and(llama::is_gemma_4_e4b) {
            return Some(Ok(json!(GEMMA_4_E4B_TRANSLATION_RULES)));
        }
    }
    let kind = prompt_kind(api, &run::model_for(&current, api));
    Ok(json!(kind.rules()))
}
```

3) `gemini_models()`(355행 부근)에서 숫자가 없는 `gemini-hydrogen-*` / `gemini-flash-*` 별칭 모델도 필터를 통과하도록 정규식을 보강한다.

```rust
// 변경 전
static GEMINI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^gemini-\d").unwrap());

// 변경 후
static GEMINI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^gemini-(?:\d|hydrogen|flash)").unwrap());
```

*(선택 사항)* 새 Gemini API 키 등록 시 Flash뿐만 아니라 Hydrogen 안정판도 기본 모델 후보에 포함하려면 `gemini_default()`(388행 부근)를 다음과 같이 바꾼다.

```rust
fn gemini_default(models: &[String]) -> String {
    let main = |n: &str| n.contains("flash") || is_hydrogen(n);
    models
        .iter()
        .find(|n| main(n) && !n.contains("lite") && !n.contains("preview"))
        .or_else(|| models.iter().find(|n| main(n)))
        .or(models.first())
        .cloned()
        .unwrap_or_default()
}
```

---

#### Step 2. `rust/src/ipc/translate/cloud.rs` 수정

1) `system()` 함수(188~227행)에 `kind: super::PromptKind` 인자를 추가하고 `rules.custom`이 비어 있을 때 모델별 기본 프롬프트로 분기한다.

```rust
// 변경 전
pub fn system(context: &Value, rules: &Rules, wrapped: bool) -> String {
    ...
        "TRANSLATION".into(),
        if rules.custom.is_empty() { super::TRANSLATION_RULES.to_string() } else { rules.custom.clone() },
    ];

// 변경 후
pub fn system(context: &Value, rules: &Rules, wrapped: bool, kind: super::PromptKind) -> String {
    ...
        "TRANSLATION".into(),
        if !rules.custom.is_empty() {
            rules.custom.clone()
        } else {
            kind.rules().to_string()
        },
    ];
```

2) `generate()` 함수(434~439행 부근)에서 모델별 `temperature`와 `thinkingConfig`를 분기한다.

```rust
// 변경 전
let thinking = if model.starts_with("gemini-2.5") { json!({ "thinkingBudget": if model.contains("pro") { 128 } else { 0 } }) } else { json!({ "thinkingLevel": "low" }) };
let configs = [
    json!({ "responseMimeType": "application/json", "responseSchema": schema, "temperature": 0.3, "thinkingConfig": thinking }),
    json!({ "responseMimeType": "application/json", "responseSchema": schema, "temperature": 0.3 }),
    json!({ "responseMimeType": "application/json" }),
];

// 변경 후
let kind = super::prompt_kind("gemini", model);
let temperature = if kind == super::PromptKind::Flash38 { 0.25 } else { 0.3 };
let thinking = if model.starts_with("gemini-2.5") {
    json!({ "thinkingBudget": if model.contains("pro") { 128 } else { 0 } })
} else if kind == super::PromptKind::Hydrogen {
    json!({ "thinkingLevel": "low" }) // 캐해·문맥 품질 우선 시 "medium"으로 변경 가능
} else {
    // 3.8 Flash는 minimal 미지원(400 오류) + 600줄 배치 지연 방지를 위해 "low" 고정
    json!({ "thinkingLevel": "low" })
};
let configs = [
    json!({ "responseMimeType": "application/json", "responseSchema": schema, "temperature": temperature, "thinkingConfig": thinking }),
    json!({ "responseMimeType": "application/json", "responseSchema": schema, "temperature": temperature }),
    json!({ "responseMimeType": "application/json" }),
];
```

3) `model_chain()` 함수(576행 부근)에서 Gemini 폴백 체인에 `hydrogen` 계열도 포함시킨다.

```rust
// 변경 전
"gemini" => ranked(strings(settings, "models"), &|n| if !n.contains("flash") || GEMINI_OTHER.is_match(n) { -1 } else { (if n.contains("lite") { 2 } else { 0 }) + i32::from(n.contains("preview")) }),

// 변경 후
"gemini" => ranked(strings(settings, "models"), &|n| if !(n.contains("flash") || super::is_hydrogen(n)) || GEMINI_OTHER.is_match(n) { -1 } else { (if n.contains("lite") { 2 } else { 0 }) + i32::from(n.contains("preview")) }),
```

4) `translate_cloud()` 내부 `ask` 클로저(672~678행 부근)에서 `system()` 호출부에 `super::prompt_kind`를 넘긴다.

```rust
// 변경 전
if api == "gemini" {
    let input = Value::Array(items(&group)).to_string();
    return answer_items(&generate(app, &js_string(settings.get("key")), &model, &system(context, rules, false), &input, abort).await?);
}
let input = json!({ "lines": items(&group) }).to_string();
let instructions = system(context, rules, true);

// 변경 후
if api == "gemini" {
    let input = Value::Array(items(&group)).to_string();
    let kind = super::prompt_kind("gemini", &model);
    return answer_items(&generate(app, &js_string(settings.get("key")), &model, &system(context, rules, false, kind), &input, abort).await?);
}
let input = json!({ "lines": items(&group) }).to_string();
let instructions = system(context, rules, true, super::PromptKind::Default);
```

---

#### Step 3. `rust/src/ipc/translate/llama.rs` 수정 (로컬 Gemma 4 E4B 연동)

1) `model_kind()` 함수(484~506행 부근) 바로 아래에 `is_gemma_4_e4b()` 헬퍼를 추가한다. (기본 프리셋 `gemma-4-e4b`와 사용자가 직접 추가한 `gemma-4-E4B*.gguf` 모두 인식하며, `gemma-4-e2b`나 `gemma-4-26b`와는 구분된다.)

```rust
pub(crate) fn is_gemma_4_e4b(model: &Value) -> bool {
    static E4B: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)gemma[-_ ]?4[-_ ]?e4b").unwrap());
    let name = format!(
        "{} {} {}",
        js_string(model.get("id")),
        model.get("file").filter(|v| truthy(v)).map(|v| js_string(Some(v))).unwrap_or_default(),
        js_string(model.get("label"))
    );
    E4B.is_match(&name)
}
```

2) `request()` 함수(512행 및 547~555행 부근)에 `e4b: bool` 인자를 추가하고, `rules.custom`이 비어 있을 때 E4B면 `GEMMA_4_E4B_TRANSLATION_RULES`를 넣는다.

```rust
// 변경 전 (512행, 547~555행)
fn request(source: &str, terms: &[Term], kind: &str, before: &[String], cast: &[String], rules: &super::run::Rules) -> Value {
    ...
        "gemma" | "general" => {
            ...
            let mut system: Vec<String> = if rules.custom.is_empty() {
                vec![
                    "You translate Japanese anime subtitles into natural spoken Korean, keeping each speaker's tone (반말 or 존댓말 as the scene calls for).".into(),
                    "Words for family follow the speaker: お兄ちゃん / 兄さん → 형 from a boy, 오빠 from a girl; お姉ちゃん / 姉さん → 누나 from a boy, 언니 from a girl.".into(),
                    "A speaker's name or a sound in brackets at the start stays in brackets, translated: （創太） → (소타), （ため息） → (한숨). Keep the line breaks.".into(),
                ]
            } else {
                vec![rules.custom.clone()]
            };

// 변경 후
fn request(source: &str, terms: &[Term], kind: &str, before: &[String], cast: &[String], rules: &super::run::Rules, e4b: bool) -> Value {
    ...
        "gemma" | "general" => {
            ...
            let mut system: Vec<String> = if !rules.custom.is_empty() {
                vec![rules.custom.clone()]
            } else if e4b {
                vec![super::GEMMA_4_E4B_TRANSLATION_RULES.to_string()]
            } else {
                vec![
                    "You translate Japanese anime subtitles into natural spoken Korean, keeping each speaker's tone (반말 or 존댓말 as the scene calls for).".into(),
                    "Words for family follow the speaker: お兄ちゃん / 兄さん → 형 from a boy, 오빠 from a girl; お姉ちゃん / 姉さん → 누나 from a boy, 언니 from a girl.".into(),
                    "A speaker's name or a sound in brackets at the start stays in brackets, translated: （創太） → (소타), （ため息） → (한숨). Keep the line breaks.".into(),
                ]
            };
```

3) `translate_lines()`(631행 및 687행 부근)에서 `let e4b = is_gemma_4_e4b(&model);`을 계산해 `request()`에 전달한다.

```rust
// 631행 부근에 추가
let e4b = is_gemma_4_e4b(&model);

// 687행 변경 전
request(source, &terms, kind, &before, &cast, job.rules)

// 687행 변경 후
request(source, &terms, kind, &before, &cast, job.rules, e4b)
```

---

#### Step 4. `rust/src/ipc/translate/run.rs` 수정

1) 상단 상수(20행 부근)에 클라우드 모델별 프롬프트 버전 상수를 추가한다.

```rust
const PROMPT_VERSION: &str = "prompt-3";
const HYDROGEN_PROMPT_VERSION: &str = "prompt-hydrogen-1";
const FLASH_38_PROMPT_VERSION: &str = "prompt-flash38-1";
const LOCAL_PROMPT_VERSION: &str = "local-4";
```

2) `model_for` 함수(239행) 가시성을 `pub(crate)`로 넓히고, `local_prompt_version()`(257~266행)에서 E4B일 때 전용 버전 태그(`+gemma4-e4b-1`)를 부여한다.

```rust
// 239행: fn -> pub(crate) fn
pub(crate) fn model_for(settings: &Map<String, Value>, api: &str) -> String {
```

```rust
// 264~265행 변경 전
let kind = super::llama::model_kind(model, "");
format!("+input-1:{list}{}", if kind == "hy-mt2" { "+context-1" } else if kind == "gemma" { "+gemma-3" } else { "" })

// 264~265행 변경 후
let kind = super::llama::model_kind(model, "");
let tag = if super::llama::is_gemma_4_e4b(model) {
    "+gemma4-e4b-1"
} else if kind == "hy-mt2" {
    "+context-1"
} else if kind == "gemma" {
    "+gemma-3"
} else {
    ""
};
format!("+input-1:{list}{tag}")
```

3) `translate_once()`의 `version` 클로저(445행 부근)에서 클라우드 `prompt_kind`별로 버전 키를 분리한다.

```rust
// 변경 전
let version = |name: &str| if name == "local" { format!("{LOCAL_PROMPT_VERSION}{}", local_prompt_version(local_model.as_ref())) } else { PROMPT_VERSION.to_string() };

// 변경 후
let version = |name: &str| {
    if name == "local" {
        format!("{LOCAL_PROMPT_VERSION}{}", local_prompt_version(local_model.as_ref()))
    } else {
        match super::prompt_kind(name, &model_for(&settings, name)) {
            super::PromptKind::Hydrogen => HYDROGEN_PROMPT_VERSION.to_string(),
            super::PromptKind::Flash38 => FLASH_38_PROMPT_VERSION.to_string(),
            super::PromptKind::Default => PROMPT_VERSION.to_string(),
        }
    }
};
```

---

#### Step 5. 테스트 및 APK 빌드 명령어 (다른 PC에서 실행)

```powershell
# 1) Rust 단위 테스트 실행 (호스트 PC에서 즉시 검증)
Push-Location rust
cargo test
Pop-Location

# 2) Debug APK 빌드
.\.cache\gradle-8.11.1\bin\gradle assembleDebug --no-daemon

# 또는 Release APK 빌드 (Windows)
.\build-apk.bat
```

---

### 방법 B: 소스 빌드 없이 앱 설정(UI)으로 즉시 적용

코드를 다시 빌드하지 않고 안드로이드 기기에서 곧바로 테스트·적용할 때 사용한다.

1. **기본 프리셋 `Gemma 4 E4B`를 쓸 때**
   - `설정 > 자막 자동 번역`에서 로컬 AI 모델을 **`Gemma 4 E4B`**로 선택.
   - **번역 프롬프트 > 고급: 번역 규칙 전체 교체**를 펼치고 **3-3(로컬 Gemma 4 E4B 전용)** 프롬프트(~680자)를 붙여넣은 뒤 **저장** 클릭.
   - *(주의)* 클라우드(Hydrogen / 3.8 Flash)와 로컬(Gemma 4 E4B)을 오가며 쓰는 경우, UI 칸에 2,200자짜리 클라우드 프롬프트를 넣어 두면 로컬 폴백 시 `llama.cpp`의 슬롯당 1,024 토큰 한도를 압박한다. 두 엔진을 함께 쓸 때는 UI 칸을 비워 두고 **방법 A(코드 교체)**로 엔진별 자동 분기를 쓰는 것이 가장 좋다.

2. **`직접 추가한 GGUF 파일` 옵션의 개별 프롬프트(`customPrompt`)에 넣을 때**
   - 수동 추가한 GGUF 모델 설정창은 `{text}` 자리표시자가 필수(`local.rs` 246행)이므로 아래 형태로 넣는다.

```text
일본 애니메이션 자막을 자연스러운 한국어 구어체로 번역하세요. 설명·따옴표 없이 번역문만 답하고 원문 줄 수를 그대로 유지하세요.
- 경어(です/ます)가 있을 때만 존댓말, 평어·생략형 일상 대사는 반말 사용.
- お兄ちゃん/兄さん→형(남)·오빠(여), お姉ちゃん/姉さん→누나(남)·언니(여), 君のこと→너('너의 것' 금지), 大丈夫→괜찮아?/안 다쳤어?/됐어/걱정 마, ヤバい→큰일 났어/장난 아니네(감탄에 '위험해' 금지), もういい→됐어!/그만해!, お邪魔します→실례합니다.
- 구어 축약형(난/넌/그건/뭘) 사용, 줄 끝 마침표(.) 생략, 단순 후리가나 괄호·화살표(➡, ≫) 제거, 가나 미번역 금지.

번역할 대사:
{text}
```

---

## 5. 적용 후 검증 체크리스트

1. **단위 테스트 (`cloud.rs` 및 `llama.rs` `#[cfg(test)]` 추가 권장)**
   - `prompt_kind("gemini", "gemini-4-hydrogen")` → `PromptKind::Hydrogen` 확인.
   - `prompt_kind("gemini", "gemini-3.8-flash")` → `PromptKind::Flash38` 확인.
   - `llama::is_gemma_4_e4b(&json!({"id": "gemma-4-e4b"}))` → `true`, `gemma-4-e2b` 및 `gemma-4-26b-a4b` → `false` 확인.
   - `Rules::default()`일 때 클라우드 Hydrogen(3-1), 클라우드 3.8 Flash(3-2), 로컬 Gemma 4 E4B(3-3)가 각각 전용 프롬프트를 선택하고, `rules.custom` 지정 시 사용자 규칙이 우선되는지 확인.
2. **앱 동작 확인**
   - 로컬 AI `Gemma 4 E4B`로 번역 시 `Previous lines`가 현재 줄에 합쳐지지 않고, 1줄 원문이 2줄로 쪼개져 앞부분이 잘리는 현상이 없는지 확인.
   - 후리가나가 포함된 자막(`剣聖(けんせい)` 등)에서 가나 잔류 재시도(`kana_left` 3회 루프) 없이 1회 추론으로 빠르게 넘어가는지 확인.
   - 클라우드(4 Hydrogen) → 클라우드 폴백(3.8 Flash) → 로컬 폴백(Gemma 4 E4B) 전환 시 각 단계의 전용 프롬프트가 충돌 없이 동작하는지 확인.
