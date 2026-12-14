//! subtitle-translator.cjs' settings (설정 > 자막 자동 번역): translation.json (each API's key, checked by listing the
//! models it can use, and model), the app's translation rules, and the local AI's models (local.rs). Translating itself
//! is run.rs (cloud.rs: the APIs, llama.rs: the local AI).

pub mod cloud;
pub mod glossary;
pub mod google;
pub mod llama;
pub mod local;
pub mod npu_find;
pub mod prepare;
pub mod qnn;
pub mod run;

use super::{text, truthy, Answer};
use crate::server::App;
use serde_json::{json, Map, Value};
use std::cmp::Ordering;
use std::sync::{Arc, LazyLock};
use std::time::Duration;
use regex::Regex;

#[derive(Default)]
pub struct State {
    pub local: local::State,
    pub llama: llama::State,
    pub cloud: cloud::State,
    pub run: run::State,
    pub prepare: prepare::State,
}

/// TRANSLATION_RULES: the TRANSLATION part of the APIs' system prompt (번역 프롬프트 > 기본 규칙 불러오기).
const TRANSLATION_RULES: &str = "- Read the lines as a scene: work out from the flow who is speaking to whom, and translate each line for that speaker and listener.
- Translate the meaning faithfully. Do not add, explain, soften or censor anything, and do not invent what is not said.
- Write natural spoken Korean, as short as a subtitle should be. Avoid translationese (needless 그녀/그, 당신, ~하는 것이다, literal idioms).
- Choose 반말 or 존댓말 from the relationship (friends, family, classmates: 반말; strangers, superiors, polite characters: 존댓말) and keep each character's voice the same throughout: rough or gentle, old-fashioned or childish speech, verbal tics and catchphrases.
- Words for people follow the speaker: お兄ちゃん / 兄さん → 오빠 from a girl, 형 from a boy; お姉ちゃん / 姉さん → 언니 from a girl, 누나 from a boy; 先輩 → 선배, 先生 → 선생님.
- Other Japanese names in Hangul by the usual Korean fan spelling (e.g. 마히루, 아마네, 츠카사, 쇼타; つ is 츠, not 쓰). Keep the original name order.
- Honorifics: -san → 씨 or nothing, -kun / -chan → nothing (or 군 / 짱 where it matters), -sama → 님.
- Set phrases as Koreans say them: いただきます → 잘 먹겠습니다, ごちそうさま → 잘 먹었습니다, ただいま → 다녀왔어, おかえり → 어서 와, いってきます → 다녀올게, お疲れ様 → 수고했어, よろしく → 잘 부탁해.
- Stammers and cut-off words stay stammers (べ、別に → 벼, 별로); interjections become Korean ones (えっ → 어?, はぁ? → 하아?, よし → 좋아, まあ → 뭐).
- Jokes and wordplay: keep the effect in Korean rather than the literal words. Song lyrics: translate as lyrics. Attack and spell names: as the fandom would say them, usually translated.
- Lines that are only sounds, music marks or symbols stay as they are. Keep caption labels in their brackets, translated: (男の子) → (남자아이), [ため息] → [한숨].
- Keep a line break (\\n) where the original has one if it still reads well.";

pub(crate) const HYDROGEN_TRANSLATION_RULES: &str = r#"[화자·관계·말투 고정]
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
"#;

pub(crate) const FLASH_38_TRANSLATION_RULES: &str = r#"[1순위: 분량·줄 경계·완결성 통제]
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
"#;

pub(crate) const GEMMA_4_E4B_TRANSLATION_RULES: &str = r#"일본 애니메이션 자막을 자연스러운 한국어 구어체로 번역하세요.
1. 현재 줄만 번역·줄 수 고정: 'Previous lines'는 말투·문맥 참고용이니 절대 합쳐 번역하지 마세요. 원문이 1줄이면 줄바꿈 없이 1줄로, 2줄(\n)이면 정확히 2줄로 출력하세요(줄 수를 바꾸면 자막이 잘림).
2. 반말·존댓말 기준: 원문에 경어(です/ます/ございます)가 있거나 직전 대화가 존댓말일 때만 존댓말을 쓰고, 평어(だ/だよ/じゃん/かな/のに)나 어미가 생략된 일상 대사는 자연스러운 반말로 옮기세요.
3. 인칭·호칭: 화자 성별과 관계에 맞춰 お兄ちゃん/兄さん→형(남)·오빠(여), お姉ちゃん/姉さん→누나(남)·언니(여)로 구분하세요. お前/てめえ→너/네놈, 君→너(어색한 '당신/그/그녀' 생략). 제공된 Names and terms 한글 표기를 반드시 따르세요(미등재 일본 인명은 성+이름, つ→츠).
4. 자막 호흡·어미: '난/넌/그건/뭘' 등 구어 축약형을 쓰고 줄 끝 마침표(.)는 빼세요(?, !, … 유지). 종결어감을 살리세요(じゃん→~잖아, もん→~거든, かな→~려나/~을까, っけ→~던가, のに→~인데). 끊긴 문장은 앞뒤로 이어지게 열린 어미로 두세요.
5. 직역·오역 금지: 君のこと→너/네 얘기('너의 것' 금지), 大丈夫→괜찮아?/안 다쳤어?/됐어/걱정 마, ヤバい→큰일 났어/장난 아니네(감탄에 '위험해' 금지), もういい→됐어!/그만해!, お邪魔します→실례합니다, どうした→왜 그래?, '~해 버렸다' 남발 금지.
6. 기호·후리가나 정리: 단순 읽기 괄호(剣聖(けんせい)→검성)와 줄 앞뒤 화살표(➡, →, ≫)는 지우고, 전각 공백(　)은 띄어쓰기로 바꾸세요. (真昼)→(마히루), [ため息]→[한숨], ♪ 가사 기호는 유지하고 히라가나·카타카나를 남기지 마세요.
"#;

pub(crate) const GEMMA_4_E2B_TRANSLATION_RULES: &str = r#"일본 애니메이션 자막 한 줄을 자연스러운 한국어 구어체로 번역하세요.
1. 'Translate this line' 아래 원문만 번역하세요. 'Previous lines'는 말투 참고용이니 옮기지 마세요. 원문이 1줄이면 1줄, 2줄(
)이면 2줄로 쓰세요.
2. 원문에 없는 말을 덧붙이지 마세요. 원문 맨 앞에 괄호（ ）나 [ ]가 있을 때만 그 안을 한국어로 옮겨 괄호째 남기고, 원문에 괄호가 없으면 화자 이름이나 효과음 괄호를 만들지 마세요.
3. 히라가나·가타카나·한자를 하나도 남기지 말고 전부 한국어로 옮기세요. 한자 뒤 읽기 괄호(예: 剣聖(けんせい))는 지우세요.
4. 원문이 です·ます 같은 존댓말이면 존댓말로, 그 밖에는 반말로 옮기세요.
5. Names and terms와 등장인물 목록의 한글 표기를 그대로 쓰세요.
6. ♪ 기호는 그대로 두고, 줄 끝 마침표는 빼세요.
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

/// CLOUDS: each API, its name and the particle its name takes with 로.
const CLOUDS: [(&str, &str, &str); 7] = [("gemini", "Gemini", "로"), ("openai", "OpenAI", "로"), ("deepl", "DeepL", "로"), ("qwen", "Qwen", "으로"), ("claude", "Claude", "로"), ("raon", "Raon", "으로"), ("exaone", "K-EXAONE", "으로")];
const GEMINI_API: &str = "https://generativelanguage.googleapis.com/v1beta";
const RAON_API: &str = "https://raon-api.krafton.ai/v1";
const ANTHROPIC_API: &str = "https://api.anthropic.com";

fn qwen_api(region: &str) -> &'static str {
    if region == "china" { "https://dashscope.aliyuncs.com/compatible-mode/v1" } else { "https://dashscope-intl.aliyuncs.com/compatible-mode/v1" }
}

/// Free DeepL keys end in ":fx" and have their own server.
fn deepl_api(key: &str) -> &'static str {
    if key.to_ascii_lowercase().ends_with(":fx") { "https://api-free.deepl.com/v2" } else { "https://api.deepl.com/v2" }
}

/// A stand-in for the APIs in tests (LILAC_AI_TEST): https://<host>/<path> becomes <base>/<host>/<path>.
pub(crate) fn target(url: &str) -> String {
    match (std::env::var("LILAC_AI_TEST").ok().filter(|v| !v.is_empty()), url.strip_prefix("https://")) {
        (Some(base), Some(rest)) => format!("{base}/{rest}"),
        _ => url.to_string(),
    }
}

/// JavaScript's trim (its whitespace includes U+FEFF).
pub(crate) fn js_trim(value: &str) -> String {
    value.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}').to_string()
}

pub async fn call(app: &Arc<App>, channel: &str, args: &[Value]) -> Option<Answer> {
    if channel == "subtitle:prepare" {
        return Some(prepare::prepare(app, args.first().unwrap_or(&Value::Null)));
    }
    if let Some(answer) = run::call(app, channel, args).await {
        return Some(answer);
    }
    let arg = |i: usize| args.get(i).unwrap_or(&Value::Null);
    Some(match channel {
        "gemini:get" => Ok(settings(app)),
        "gemini:set" => save_settings(app, &arg(0).as_object().cloned().unwrap_or_default()).await,
        "translation:default-rules" => {
            let current = read(app);
            let api = current.get("cloud").and_then(Value::as_str).unwrap_or("gemini");
            let cloud_ready = !key_of(&current, api).is_empty() || CLOUDS.iter().any(|(id, ..)| !key_of(&current, id).is_empty());
            let local_mode = !cloud_ready || current.get("jimakuTranslate") == Some(&json!("local"));
            if local_mode {
                let id = current.get("localModel").and_then(Value::as_str).unwrap_or("");
                let picked = local::models(app).into_iter().find(|m| m.get("id") == Some(&json!(id)));
                if let Some(rules) = picked.as_ref().and_then(llama::gemma_4_rules) {
                    return Some(Ok(json!(rules)));
                }
            }
            let kind = prompt_kind(api, &run::model_for(&current, api));
            Ok(json!(kind.rules()))
        }
        "localai:install" => {
            let id = text(arg(0));
            let send = |value: Value| {
                let mut event = Map::new();
                if let Some(id) = args.first() {
                    event.insert("id".into(), id.clone());
                }
                if let Value::Object(fields) = value {
                    event.extend(fields);
                }
                app.send("localai:progress", &Value::Object(event));
            };
            let report = |done, total| send(json!({ "done": super::json_number(done), "total": super::json_number(total) }));
            let installed = if id == qnn::ID {
                let hw = local::probe(app).await;
                qnn::install(app, &text(hw.get("qualcommSoc").unwrap_or(&Value::Null)), &report).await
            } else {
                local::install_model(app, &id, &report).await
            };
            match installed {
                Ok(()) => {
                    send(json!({ "finished": true }));
                    if id == qnn::ID {
                        llama::stop_if_idle(app);
                        return Some(Ok(local::runtime_status(app).await));
                    }
                    Ok(settings(app))
                }
                Err(error) => {
                    send(json!({ "error": error }));
                    Err(error)
                }
            }
        }
        "localai:runtime-status" => {
            let status = local::runtime_status(app).await;
            if let Some(hw) = local::probed(app) {
                npu_find::refresh(app, &hw);
            }
            Ok(status)
        }
        "localai:accel" => {
            let answer = local::set_accel(app, &text(arg(0))).await;
            if answer.is_ok() {
                llama::stop_if_idle(app);
            }
            answer
        }
        "localai:runtime-install" => local::install_runtimes(app).await,
        // The player closed: the local model leaves memory unless another translation still uses it.
        "localai:release" => Ok(json!(llama::release_unused(app))),
        // The file kind of the engine 로컬 AI 실행 환경 shows (both when none is given).
        "localai:add-file" => match match text(arg(0)).as_str() {
            "llama" => crate::ipc::files::pick(app, "GGUF 모델 파일 선택", "GGUF", &["gguf"]).await,
            "litert" => crate::ipc::files::pick(app, "LiteRT-LM 모델 파일 선택", "LiteRT-LM", &["litertlm"]).await,
            _ => crate::ipc::files::pick(app, "로컬 AI 모델 파일 선택", "GGUF · LiteRT-LM", &["gguf", "litertlm"]).await,
        } {
            None => Ok(Value::Null),
            Some(file) => match local::add_file(app, &file) {
                Ok(id) => save_settings(app, &Map::from_iter([("localModel".to_string(), json!(id))])).await,
                Err(error) => Err(error),
            },
        },
        "localai:cancel-install" => {
            local::cancel_install(app, &text(arg(0)));
            Ok(json!(true))
        }
        "localai:model-options" => local::set_model_options(app, &text(arg(0)), args.get(1)).map(|()| settings(app)),
        "localai:remove" if text(arg(0)) == qnn::ID => {
            llama::stop(app);
            qnn::remove(app);
            Ok(local::runtime_status(app).await)
        }
        "localai:remove" => {
            local::remove_model(app, &text(arg(0))).await;
            Ok(settings(app))
        }
        _ => return None,
    })
}

// --- translation.json ----------------------------------------------------------------------------------------------

/// 로컬 AI 고급 설정 (translation.json's localGen): name, lowest, highest, whole number. A value left out keeps the
/// model's own; ctx and threads are llama-server's -c and -t, the rest go into each request.
const LOCAL_GEN: [(&str, f64, f64, bool); 13] = [
    ("temperature", 0.0, 2.0, false),
    ("topP", 0.0, 1.0, false),
    ("topK", 0.0, 200.0, true),
    ("maxTokens", 64.0, 2048.0, true),
    ("ctx", 1024.0, 8192.0, true),
    ("threads", 1.0, 16.0, true),
    ("repeatPenalty", 1.0, 2.0, false),
    ("repeatLastN", 0.0, 512.0, true),
    ("minP", 0.0, 1.0, false),
    ("typicalP", 0.0, 1.0, false),
    ("frequencyPenalty", -2.0, 2.0, false),
    ("presencePenalty", -2.0, 2.0, false),
    ("seed", 0.0, 4294967295.0, true),
];

/// 재생 중 GPU 부하 줄이기: "high", "mid", "low" or "off" (the default, none picked); saved before as on (true) or off.
pub(crate) fn smooth_level(value: &Value) -> &'static str {
    match value.as_str() {
        Some("high") => "high",
        Some("mid") => "mid",
        Some("low") => "low",
        _ if value == &json!(true) => "high",
        _ => "off",
    }
}

/// local_gen(): the 고급 설정 values that were set, each kept in its range (a negative seed is the default: left out).
pub(crate) fn local_gen(value: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    for (name, min, max, whole) in LOCAL_GEN {
        let Some(n) = value.get(name).and_then(Value::as_f64).filter(|n| n.is_finite()) else { continue };
        if name == "seed" && n < 0.0 {
            continue;
        }
        let n = n.clamp(min, max);
        out.insert(name.into(), if whole { json!(n.round() as i64) } else { json!((n * 100.0).round() / 100.0) });
    }
    out
}

const API_KEY_FIELDS: &[&str] = &["key", "openaiKey", "deeplKey", "qwenKey", "claudeKey", "raonKey", "exaoneKey"];

/// read(): the settings with their defaults, in subtitle-translator.cjs' order.
pub(crate) fn read(app: &App) -> Map<String, Value> {
    let file = app.config.user_data.join("translation.json");
    let old = app.config.user_data.join("gemini.json");
    // Kept as gemini.json while Gemini was the only API: moved once.
    if !file.exists() && old.exists() {
        let _ = std::fs::rename(&old, &file);
    }
    let source = if file.exists() { file.clone() } else { old };
    let mut value = std::fs::read_to_string(&source).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).and_then(|v| v.as_object().cloned()).unwrap_or_default();
    let mut needs_migration = false;
    for &field in API_KEY_FIELDS {
        if let Some(raw_val) = value.get(field) {
            let raw = js_trim(&text(raw_val)).to_string();
            let (plain, migrate) = app.unseal_secret(&raw);
            if migrate {
                needs_migration = true;
            }
            value.insert(field.into(), json!(plain));
        }
    }
    if needs_migration {
        let mut to_save = value.clone();
        for &field in API_KEY_FIELDS {
            if let Some(plain) = to_save.get(field).and_then(Value::as_str).map(str::to_string) {
                to_save.insert(field.into(), json!(app.seal_secret(&plain)));
            }
        }
        let _ = crate::files::write_atomic(&file, Value::Object(to_save).to_string());
    }
    let get = |name: &str| value.get(name).unwrap_or(&Value::Null);
    let text = |name: &str| json!(js_trim(&text(get(name))));
    let list = |name: &str| if get(name).is_array() { get(name).clone() } else { json!([]) };
    let mut out = Map::new();
    out.insert("key".into(), text("key"));
    out.insert("model".into(), text("model"));
    out.insert("models".into(), list("models"));
    out.insert("translateDownloads".into(), json!(if truthy(get("translateDownloadsChosen")) { get("translateDownloads") == &json!(true) } else { true }));
    out.insert("translateDownloadsChosen".into(), json!(truthy(get("translateDownloadsChosen"))));
    let cloud = get("cloud").as_str().filter(|c| CLOUDS.iter().any(|(id, ..)| id == c)).unwrap_or("gemini");
    out.insert("cloud".into(), json!(cloud));
    out.insert("openaiKey".into(), text("openaiKey"));
    out.insert("openaiModel".into(), text("openaiModel"));
    out.insert("openaiModels".into(), list("openaiModels"));
    out.insert("deeplKey".into(), text("deeplKey"));
    out.insert("qwenKey".into(), text("qwenKey"));
    out.insert("qwenModel".into(), text("qwenModel"));
    out.insert("qwenModels".into(), list("qwenModels"));
    out.insert("qwenRegion".into(), json!(if get("qwenRegion") == &json!("china") { "china" } else { "international" }));
    out.insert("claudeKey".into(), text("claudeKey"));
    out.insert("claudeModel".into(), text("claudeModel"));
    out.insert("claudeModels".into(), list("claudeModels"));
    out.insert("raonKey".into(), text("raonKey"));
    out.insert("raonModel".into(), text("raonModel"));
    out.insert("raonModels".into(), list("raonModels"));
    out.insert("exaoneKey".into(), text("exaoneKey"));
    out.insert("exaoneModel".into(), text("exaoneModel"));
    out.insert("exaoneModels".into(), list("exaoneModels"));
    let local_model = if truthy(get("localModel")) { super::js_string(Some(get("localModel"))) } else { "gemma-4-e4b".into() };
    // 로컬 AI 실행 환경: the engine picked, or (never picked) the one the picked model runs on.
    let engine = get("localEngine").as_str().filter(|e| local::ENGINES.contains(e)).unwrap_or_else(|| local::engine_of_id(app, &local_model)).to_string();
    out.insert("localEngine".into(), json!(engine));
    out.insert("localModel".into(), json!(local::installed_model(app, &local_model, &engine)));
    out.insert("prepareNextCloud".into(), json!(get("prepareNextCloud") == &json!(true)));
    out.insert("dropCaptions".into(), json!(get("dropCaptions") == &json!(true)));
    // 재생 중 GPU 부하 줄이기 (on unless turned off): see llama.rs' GPU_REST.
    out.insert("gpuSmooth".into(), json!(smooth_level(get("gpuSmooth"))));
    out.insert("localGen".into(), Value::Object(local_gen(get("localGen"))));
    out.insert("promptExtra".into(), text("promptExtra"));
    out.insert("promptRules".into(), text("promptRules"));
    let jimaku = get("jimakuTranslate");
    let jimaku = if jimaku == &json!("gemini") {
        "cloud"
    } else if let Some(choice) = jimaku.as_str().filter(|v| ["off", "cloud", "local"].contains(v)) {
        choice
    } else if get("autoJimaku") == &json!(false) {
        "off"
    } else {
        "cloud"
    };
    out.insert("jimakuTranslate".into(), json!(jimaku));
    out
}

pub(crate) fn key_of(value: &Map<String, Value>, api: &str) -> String {
    let name = match api {
        "gemini" => "key",
        "openai" => "openaiKey",
        "deepl" => "deeplKey",
        "qwen" => "qwenKey",
        "claude" => "claudeKey",
        "exaone" => "exaoneKey",
        _ => "raonKey",
    };
    value.get(name).and_then(Value::as_str).unwrap_or("").to_string()
}

/// settings(): what the page shows, with whether an API has its key (the picked one asked first) and the local models.
pub fn settings(app: &App) -> Value {
    let mut value = read(app);
    let cloud = value["cloud"].as_str().unwrap_or("gemini").to_string();
    let ready = !key_of(&value, &cloud).is_empty() || CLOUDS.iter().any(|(id, ..)| !key_of(&value, id).is_empty());
    let (_, name, ro) = CLOUDS.iter().find(|(id, ..)| *id == cloud).copied().unwrap_or(CLOUDS[0]);
    value.insert("cloudReady".into(), json!(ready));
    value.insert("cloudName".into(), json!(name));
    value.insert("cloudRo".into(), json!(ro));
    value.insert("localModels".into(), Value::Array(local::models(app)));
    Value::Object(value)
}

struct HttpError {
    message: String,
    status: u16,
}

impl From<String> for HttpError {
    fn from(message: String) -> Self {
        Self { message, status: 0 }
    }
}

/// A GET as fetch with a 20 s timeout: the status and the JSON body ({} when it is not JSON).
async fn get(app: &App, url: &str, headers: &[(&str, String)], timeout: Duration, failed: &str) -> Result<(u16, Value), String> {
    let mut request = app.web.get(target(url));
    for (name, value) in headers {
        request = request.header(*name, value);
    }
    let response = tokio::time::timeout(timeout, async {
        let response = request.send().await.map_err(|_| failed.to_string())?;
        let status = response.status().as_u16();
        let body = response.bytes().await.map_err(|_| failed.to_string())?;
        Ok::<_, String>((status, serde_json::from_slice::<Value>(&body).unwrap_or(json!({}))))
    })
    .await
    .map_err(|_| "The operation was aborted due to timeout".to_string())??;
    Ok(response)
}

fn message_of(root: &Value, path: &[&str]) -> String {
    let mut value = root;
    for key in path {
        match value.get(key) {
            Some(v) => value = v,
            None => return String::new(),
        }
    }
    text(value)
}

/// http(): an API's own error message and status on a failed answer.
async fn http(app: &App, name: &str, url: &str, headers: &[(&str, String)]) -> Result<Value, HttpError> {
    let (status, root) = get(app, url, headers, Duration::from_secs(20), "fetch failed").await?;
    if !(200..300).contains(&status) {
        let mut message = message_of(&root, &["error", "message"]);
        if message.is_empty() {
            message = message_of(&root, &["message"]);
        }
        return Err(HttpError { message: format!("{name} HTTP {status}{}", if message.is_empty() { String::new() } else { format!(": {message}") }), status });
    }
    Ok(root)
}

fn ids(root: &Value) -> Vec<String> {
    root.get("data").and_then(Value::as_array).map(|items| items.iter().map(|item| super::js_string(item.get("id"))).collect()).unwrap_or_default()
}

/// JavaScript's localeCompare on Android (no Intl): UTF-16 code units.
fn code_units(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

fn version_of(name: &str, pattern: &Regex) -> f64 {
    pattern.captures(name).and_then(|c| c[1].parse::<f64>().ok()).unwrap_or(0.0)
}

fn newest_first(list: &mut [String], pattern: &Regex) {
    list.sort_by(|a, b| {
        version_of(b, pattern)
            .partial_cmp(&version_of(a, pattern))
            .unwrap_or(Ordering::Equal)
            .then(a.encode_utf16().count().cmp(&b.encode_utf16().count()))
            .then(code_units(a, b))
    });
}

static VERSION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d+(?:\.\d+)?)").unwrap());

async fn openai_models(app: &App, key: &str) -> Result<Vec<String>, HttpError> {
    static CHAT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(gpt-\d|o\d)").unwrap());
    static OTHER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)audio|realtime|image|tts|transcribe|search|embedding|moderation|codex|instruct|oss|-\d{4}-\d{2}-\d{2}$").unwrap());
    let root = http(app, "OpenAI", "https://api.openai.com/v1/models", &[("Authorization", format!("Bearer {key}"))]).await?;
    let mut list: Vec<String> = ids(&root).into_iter().filter(|id| CHAT.is_match(id) && !OTHER.is_match(id)).collect();
    newest_first(&mut list, &VERSION);
    Ok(list)
}

async fn qwen_models(app: &App, key: &str, region: &str) -> Result<Vec<String>, HttpError> {
    static QW: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^qw").unwrap());
    static OTHER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)vl|audio|omni|tts|asr|coder|math|embedding|image|-mt-|ocr|realtime|deep-research").unwrap());
    let root = http(app, "Qwen", &format!("{}/models", qwen_api(region)), &[("Authorization", format!("Bearer {key}"))]).await?;
    let mut list: Vec<String> = ids(&root).into_iter().filter(|id| QW.is_match(id) && !OTHER.is_match(id)).collect();
    list.sort_by(|a, b| code_units(a, b));
    Ok(list)
}

async fn raon_models(app: &App, key: &str) -> Result<Vec<String>, HttpError> {
    let root = http(app, "Raon", &format!("{RAON_API}/models"), &[("Authorization", format!("Bearer {key}"))]).await?;
    let mut list: Vec<String> = Vec::new();
    for item in root.get("data").and_then(Value::as_array).into_iter().flatten() {
        let id = js_trim(&text(item.get("id").unwrap_or(&Value::Null)));
        if !id.is_empty() && !list.contains(&id) {
            list.push(id);
        }
    }
    Ok(list)
}

/// anthropic-api.cjs' listModels (the SDK's GET /v1/models, a page of 100 at a time) and its errors.
async fn claude_models(app: &App, key: &str) -> Result<Vec<String>, String> {
    let headers = [("x-api-key", key.to_string()), ("anthropic-version", "2023-06-01".to_string())];
    let mut list: Vec<String> = Vec::new();
    let mut after = String::new();
    loop {
        let url = format!("{ANTHROPIC_API}/v1/models?limit=100{}", if after.is_empty() { String::new() } else { format!("&after_id={}", crate::files::encode_component(&after)) });
        let (status, root) = match get(app, &url, &headers, Duration::from_secs(180), "Connection error.").await {
            Err(error) if error.starts_with("The operation") => return Err("Claude가 제때 답하지 않았습니다.".into()),
            other => other?,
        };
        if !(200..300).contains(&status) {
            let message = message_of(&root, &["error", "message"]);
            return Err(format!("Claude HTTP {status}{}", if message.is_empty() { String::new() } else { format!(": {message}") }));
        }
        let page = root.get("data").and_then(Value::as_array).cloned().unwrap_or_default();
        for model in &page {
            if let Some(id) = model.get("id").filter(|v| truthy(v)) {
                let id = super::js_string(Some(id));
                if !list.contains(&id) {
                    list.push(id);
                }
            }
        }
        let last = root.get("last_id").and_then(Value::as_str).unwrap_or("");
        if root.get("has_more") == Some(&json!(false)) || page.is_empty() || last.is_empty() {
            return Ok(list);
        }
        after = last.to_string();
    }
}

/// Gemini's text models that can generate content, newest first.
async fn gemini_models(app: &App, key: &str) -> Result<Vec<String>, String> {
    static GEMINI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^gemini-(?:\d|hydrogen|flash)").unwrap());
    static OTHER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)image|tts|audio|live|embedding|robotics|computer-use|native|exp").unwrap());
    static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^gemini-(\d+(?:\.\d+)?)").unwrap());
    let mut names: Vec<String> = Vec::new();
    let mut token = String::new();
    loop {
        let url = format!("{GEMINI_API}/models?pageSize=1000{}", if token.is_empty() { String::new() } else { format!("&pageToken={}", crate::files::encode_component(&token)) });
        let (status, root) = get(app, &url, &[("x-goog-api-key", key.to_string())], Duration::from_secs(20), "fetch failed").await?;
        if !(200..300).contains(&status) {
            let message = message_of(&root, &["error", "message"]);
            return Err(if message.is_empty() { format!("Gemini HTTP {status}") } else { message });
        }
        for model in root.get("models").and_then(Value::as_array).into_iter().flatten() {
            let methods = model.get("supportedGenerationMethods").and_then(Value::as_array).cloned().unwrap_or_default();
            if methods.contains(&json!("generateContent")) {
                let name = super::js_string(model.get("name"));
                let name = name.strip_prefix("models/").unwrap_or(&name).to_string();
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
        token = root.get("nextPageToken").filter(|v| truthy(v)).map(|v| super::js_string(Some(v))).unwrap_or_default();
        if token.is_empty() {
            break;
        }
    }
    let mut list: Vec<String> = names.into_iter().filter(|n| GEMINI.is_match(n) && !OTHER.is_match(n)).collect();
    newest_first(&mut list, &NUMBER);
    Ok(list)
}

/// The newest stable Flash model.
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

/// saveSettings(): only the fields given change; a new key is checked (its models listed) before it is kept.
pub async fn save_settings(app: &App, change: &Map<String, Value>) -> Answer {
    let current = read(app);
    let mut next = current.clone();
    let has = |name: &str| change.contains_key(name);
    let given = |name: &str| change.get(name).unwrap_or(&Value::Null);
    let trimmed = |name: &str| js_trim(&text(given(name)));
    let listed = |next: &Map<String, Value>, list: &str, name: &str| next.get(list).and_then(Value::as_array).is_some_and(|l| l.contains(given(name)));
    let string_list = |list: &[String]| json!(list);
    if has("translateDownloads") {
        next.insert("translateDownloads".into(), json!(given("translateDownloads") == &json!(true)));
        next.insert("translateDownloadsChosen".into(), json!(true));
    }
    if given("jimakuTranslate").as_str().is_some_and(|v| ["off", "cloud", "local"].contains(&v)) {
        next.insert("jimakuTranslate".into(), given("jimakuTranslate").clone());
    }
    if has("gpuSmooth") {
        next.insert("gpuSmooth".into(), json!(smooth_level(given("gpuSmooth"))));
    }
    for name in ["prepareNextCloud", "dropCaptions"] {
        if has(name) {
            next.insert(name.into(), json!(given(name) == &json!(true)));
        }
    }
    if has("localGen") {
        next.insert("localGen".into(), Value::Object(local_gen(given("localGen"))));
    }
    for name in ["promptExtra", "promptRules"] {
        if has(name) {
            let value = trimmed(name);
            if value.encode_utf16().count() > 4000 {
                return Err("번역 프롬프트는 4000자까지 쓸 수 있습니다.".into());
            }
            next.insert(name.into(), json!(value));
        }
    }
    if given("cloud").as_str().is_some_and(|c| CLOUDS.iter().any(|(id, ..)| *id == c)) {
        next.insert("cloud".into(), given("cloud").clone());
    }
    if given("qwenRegion").as_str().is_some_and(|r| ["international", "china"].contains(&r)) {
        next.insert("qwenRegion".into(), given("qwenRegion").clone());
    }
    if has("openaiModel") && listed(&next, "openaiModels", "openaiModel") {
        next.insert("openaiModel".into(), given("openaiModel").clone());
    }
    if has("qwenModel") && (listed(&next, "qwenModels", "qwenModel") || next["qwenModels"].as_array().is_none_or(Vec::is_empty)) {
        next.insert("qwenModel".into(), json!(trimmed("qwenModel")));
    }
    for (name, list) in [("claudeModel", "claudeModels"), ("raonModel", "raonModels"), ("exaoneModel", "exaoneModels")] {
        if has(name) && listed(&next, list, name) {
            next.insert(name.into(), given(name).clone());
        }
    }
    let changed = |name: &str| has(name) && trimmed(name) != current[name].as_str().unwrap_or("");
    if changed("openaiKey") {
        let key = trimmed("openaiKey");
        next.insert("openaiKey".into(), json!(key));
        next.insert("openaiModels".into(), json!([]));
        next.insert("openaiModel".into(), json!(""));
        if !key.is_empty() {
            let models = openai_models(app, &key).await.map_err(|e| e.message)?;
            if models.is_empty() {
                return Err("이 키로 쓸 수 있는 OpenAI 모델이 없습니다.".into());
            }
            let model = models.iter().find(|id| id.ends_with("mini")).unwrap_or(&models[0]).clone();
            next.insert("openaiModels".into(), string_list(&models));
            next.insert("openaiModel".into(), json!(model));
        }
    }
    if changed("claudeKey") {
        let key = trimmed("claudeKey");
        next.insert("claudeKey".into(), json!(key));
        next.insert("claudeModels".into(), json!([]));
        next.insert("claudeModel".into(), json!(""));
        if !key.is_empty() {
            let models = claude_models(app, &key).await?;
            if models.is_empty() {
                return Err("이 키로 쓸 수 있는 Claude 모델이 없습니다.".into());
            }
            let model = if models.iter().any(|m| given("claudeModel") == &json!(m)) {
                given("claudeModel").clone()
            } else {
                json!(if models.iter().any(|m| m == "claude-opus-5-5") { "claude-opus-5-5".to_string() } else { models[0].clone() })
            };
            next.insert("claudeModels".into(), string_list(&models));
            next.insert("claudeModel".into(), model);
        }
    }
    if changed("raonKey") {
        let key = trimmed("raonKey");
        next.insert("raonKey".into(), json!(key));
        next.insert("raonModels".into(), json!([]));
        next.insert("raonModel".into(), json!(""));
        if !key.is_empty() {
            let models = raon_models(app, &key).await.map_err(|e| e.message)?;
            if models.is_empty() {
                return Err("이 키로 쓸 수 있는 Raon 모델이 없습니다.".into());
            }
            let model = if models.iter().any(|m| given("raonModel") == &json!(m)) {
                given("raonModel").clone()
            } else {
                json!(if models.iter().any(|m| m == "raon-1-mini") { "raon-1-mini".to_string() } else { models[0].clone() })
            };
            next.insert("raonModels".into(), string_list(&models));
            next.insert("raonModel".into(), model);
        }
    }
    if changed("exaoneKey") {
        let key = trimmed("exaoneKey");
        next.insert("exaoneKey".into(), json!(key));
        next.insert("exaoneModels".into(), json!([]));
        next.insert("exaoneModel".into(), json!(""));
        if !key.is_empty() {
            let models = cloud::exaone_models(app, &key).await?;
            let model = if models.iter().any(|m| given("exaoneModel") == &json!(m)) {
                given("exaoneModel").clone()
            } else {
                json!(if models.iter().any(|m| m == cloud::EXAONE_MODEL) { cloud::EXAONE_MODEL.to_string() } else { models[0].clone() })
            };
            next.insert("exaoneModels".into(), string_list(&models));
            next.insert("exaoneModel".into(), model);
        }
    }
    if changed("deeplKey") {
        let key = trimmed("deeplKey");
        next.insert("deeplKey".into(), json!(key));
        if !key.is_empty() {
            http(app, "DeepL", &format!("{}/usage", deepl_api(&key)), &[("Authorization", format!("DeepL-Auth-Key {key}"))]).await.map_err(|e| e.message)?;
        }
    }
    let region_changed = has("qwenRegion") && next["qwenRegion"] != current["qwenRegion"] && next["qwenKey"].as_str().is_some_and(|k| !k.is_empty());
    if changed("qwenKey") || region_changed {
        if has("qwenKey") {
            next.insert("qwenKey".into(), json!(trimmed("qwenKey")));
        }
        next.insert("qwenModels".into(), json!([]));
        next.insert("qwenModel".into(), json!(""));
        let key = next["qwenKey"].as_str().unwrap_or("").to_string();
        if !key.is_empty() {
            let region = next["qwenRegion"].as_str().unwrap_or("international").to_string();
            let models = match qwen_models(app, &key, &region).await {
                Ok(models) => models,
                Err(error) if error.status == 401 || error.status == 403 => {
                    return Err(format!("Qwen API 키를 확인하지 못했습니다. 키와 지역({})을 확인해 주세요.", if region == "china" { "중국" } else { "국제" }))
                }
                Err(error) => return Err(error.message),
            };
            if models.is_empty() {
                return Err("이 키로 쓸 수 있는 Qwen 모델이 없습니다.".into());
            }
            let model = if models.iter().any(|m| m == "qwen-plus") { "qwen-plus".to_string() } else { models.iter().find(|m| m.contains("plus")).unwrap_or(&models[0]).clone() };
            next.insert("qwenModels".into(), string_list(&models));
            next.insert("qwenModel".into(), json!(model));
        }
    }
    if has("localModel") {
        let model = if truthy(given("localModel")) { super::js_string(Some(given("localModel"))) } else { current["localModel"].as_str().unwrap_or("").to_string() };
        // A model picked (or added, or downloaded) brings its engine along.
        next.insert("localEngine".into(), json!(local::engine_of_id(app, &model)));
        next.insert("localModel".into(), json!(model));
    } else if let Some(engine) = given("localEngine").as_str().filter(|e| local::ENGINES.contains(e)) {
        // Another engine: its model on disk (or its default) becomes the one translating.
        let model = local::installed_model(app, current["localModel"].as_str().unwrap_or(""), engine);
        next.insert("localEngine".into(), json!(engine));
        next.insert("localModel".into(), json!(model));
    }
    if has("model") && listed(&next, "models", "model") {
        next.insert("model".into(), given("model").clone());
    }
    if changed("key") {
        let key = trimmed("key");
        next.insert("key".into(), json!(key));
        if key.is_empty() {
            next.insert("model".into(), json!(""));
            next.insert("models".into(), json!([]));
        } else {
            let models = gemini_models(app, &key).await?;
            if models.is_empty() {
                return Err("이 키로 쓸 수 있는 Gemini 모델이 없습니다.".into());
            }
            let model = if models.iter().any(|m| given("model") == &json!(m)) { given("model").clone() } else { json!(gemini_default(&models)) };
            next.insert("models".into(), string_list(&models));
            next.insert("model".into(), model);
        }
    }
    let file = app.config.user_data.join("translation.json");
    let gen = |settings: &Map<String, Value>, name: &str| settings.get("localGen").and_then(|g| g.get(name)).cloned();
    let smooth_changed = next.get("gpuSmooth") != current.get("gpuSmooth") || ["ctx", "threads"].iter().any(|n| gen(&next, n) != gen(&current, n));
    let mut to_save = next;
    for &field in API_KEY_FIELDS {
        if let Some(plain) = to_save.get(field).and_then(Value::as_str).map(str::to_string) {
            to_save.insert(field.into(), json!(app.seal_secret(&plain)));
        }
    }
    crate::files::write_atomic(&file, Value::Object(to_save).to_string()).map_err(|e| e.to_string())?;
    // The server keeps the settings it was started with: an idle one stops so the next translation starts it again.
    if smooth_changed {
        llama::stop_if_idle(app);
    }
    Ok(settings(app))
}
