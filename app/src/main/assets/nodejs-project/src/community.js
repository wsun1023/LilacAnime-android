// 작품 상세 > 리뷰 · 평점 and 설정 > 커뮤니티 (main: anime:reviews, anime:summarize-reviews, anime:translate-review,
// anilist:*). Read only: AniList's score spread, how many finished or dropped the work, and its users' reviews (sorted,
// spoilers blurred until tapped, each translatable by 구글 번역, the top five summed up in three lines by the
// translation API), asked ahead as soon as anime:extras gives the work's AniList id (prefetch). With
// 커뮤니티 리뷰 게시글 표시 off, the scores and statuses stay and the reviews are not even asked for.
// AniList 계정 연동: an access token (browser login through lilacanime://anilist-callback, or pasted) kept encrypted by
// main; with 자동 기록 on, an episode watched past 완료로 볼 시청 위치 raises the work's progress on the user's list.
// Signed in, 리뷰 · 평점 starts with 내 AniList (favourite, list status, score 1-10), and the app's 찜 follows to
// AniList: 찜 marks the work favourite there, taking the 찜 away takes the mark off.
(() => {
  const REVIEWS_ON = 'communityReviewsEnabled';
  const reviewsOn = () => localStorage.getItem(REVIEWS_ON) !== 'false';
  const SORTS = [['RATING_DESC', '추천순'], ['CREATED_AT_DESC', '최신순'], ['SCORE_DESC', '높은 점수'], ['SCORE_ASC', '낮은 점수']];
  const STATUSES = [['COMPLETED', '완결', 'done'], ['CURRENT', '시청 중', 'watching'], ['PAUSED', '보류', 'paused'], ['DROPPED', '하차', 'dropped']];
  const LIST_STATUSES = [['PLANNING', '볼 예정'], ['CURRENT', '보는 중'], ['COMPLETED', '다 봄'], ['PAUSED', '보류'], ['DROPPED', '하차']];
  const LIST_NAMES = { ...Object.fromEntries(LIST_STATUSES), REPEATING: '다시 보는 중' };
  const count = n => Number(n || 0).toLocaleString('ko-KR');
  const percent = (part, whole) => whole ? Math.round(part / whole * 1000) / 10 : 0;
  const animeRequest = a => ({ provider: a.provider || '', id: a.id ?? null, mal_id: a.mal_id ?? null, title: a.title || '', title_english: a.title_english || '', title_japanese: a.title_japanese || '', romaji: a.romaji || '', type: a.type || '', year: a.year || '', anilistId: a.anilistId || null, malId: a.malId || null });
  const message = error => String(error?.message || error || '').replace(/^Error invoking remote method '[^']+': (?:Error: )?/, '').replace(/^IPC [^ ]+ (?:failed|HTTP \d+)$/, '잠시 후 다시 시도해 주세요.');
  const el = (tag, className, html) => { const node = document.createElement(tag); if (className) node.className = className; if (html != null) node.innerHTML = html; return node; };

  // ------------------------------------------------------------------------------------------- 리뷰 · 평점
  let view = { token: null }, prefetched = { token: null };

  // Asked as the work page opens (app.js' mountDetailExtras), alongside the extras and before the tab is opened: main
  // keeps the answer, and the tab shows it at once. One request: the scores come with the first page of reviews. The
  // tab appears as soon as the answer says AniList knows the work.
  function prefetch(anime, mediaId) {
    const token = openDetail.token, includeReviews = reviewsOn();
    const answer = window.lilac.animeReviews({ anime: animeRequest(anime), mediaId: mediaId || null, sort: 'RATING_DESC', page: 1, includeReviews });
    prefetched = { token, mediaId: mediaId || null, includeReviews, answer };
    answer.then(data => {
      if (!data || openDetail.token !== token) return;
      if (prefetched.token === token) prefetched.mediaId = prefetched.mediaId || data.anilistId || null;
      const tab = document.querySelector('#detailContent [data-detail-tab="reviews"]');
      tab?.classList.remove('hidden');
      tab?.closest('.detail-tabs')?.classList.remove('hidden');
    }).catch(() => {});
  }

  async function showReviews(anime, { force = false } = {}) {
    const block = document.getElementById('reviewBlock'), token = openDetail.token;
    if (!block || !anime) return;
    if (!force && view.token === token && view.ready) return;
    const ahead = prefetched.token === token ? prefetched : null;
    view = { token, anime, mediaId: ahead?.mediaId || null, sort: 'RATING_DESC', page: 1, ready: false, reviews: [] };
    block.innerHTML = '<p class="episode-loading">AniList 평점을 불러오는 중...</p>';
    try {
      const reuse = ahead && !force && ahead.includeReviews === reviewsOn();
      const data = await (reuse ? ahead.answer : window.lilac.animeReviews({ anime: animeRequest(anime), mediaId: view.mediaId, sort: view.sort, page: 1, includeReviews: reviewsOn() }));
      if (openDetail.token !== token) return;
      if (!data) { block.innerHTML = '<p class="episode-loading">AniList에서 이 작품을 찾지 못했어요.</p>'; return; }
      view.ready = true;
      view.mediaId = view.mediaId || data.anilistId || null;
      block.replaceChildren(myCard(), statsCard(data), ...(reviewsOn() ? [communityArea(data)] : []));
    } catch (error) {
      if (openDetail.token !== token) return;
      block.innerHTML = `<p class="episode-loading">평점을 불러오지 못했어요: ${escapeHtml(message(error))}</p>`;
      const retry = el('button', 'ghost review-retry', '다시 시도'); retry.type = 'button'; retry.onclick = () => showReviews(anime, { force: true }); block.append(retry);
    }
  }

  // 내 AniList: the signed-in user's favourite mark, list status and score for the work (a 1-10 tap is saved as 10-100,
  // whatever score format the account shows). Without an account, a way to connect one. Its heading folds it away
  // (the status and score stay in the heading, the favourite button too), and it stays folded for the next work.
  const MY_FOLDED = 'myAniListFolded';
  const myFolded = () => localStorage.getItem(MY_FOLDED) === 'true';
  function myCard() {
    const card = el('section', 'my-anilist'), token = view.token;
    if (!anilist.connected) {
      card.classList.add('signed-out');
      card.innerHTML = '<p>AniList에 연결하면 여기서 즐겨찾기·목록 담기·점수를 남길 수 있어요.</p><button type="button" class="ghost">연결하기</button>';
      card.querySelector('button').onclick = () => { document.getElementById('detailDialog')?.close(); switchView('settings'); window.showSettingsPane?.('community'); };
      return card;
    }
    let mine = null;
    const request = extra => ({ anime: animeRequest(view.anime), mediaId: view.mediaId, ...extra });
    const run = async (call, done) => {
      card.querySelectorAll('button').forEach(button => { button.disabled = true; });
      try {
        const next = await call();
        if (view.token !== token) return;
        draw(next);
        if (done) toast(done(next));
      } catch (error) {
        if (view.token !== token) return;
        toast(message(error));
        draw(mine);
      }
    };
    const draw = next => {
      mine = next;
      if (!next?.connected) {
        card.innerHTML = `<p>${next ? 'AniList 연결이 끊겼어요. 설정 > 커뮤니티에서 다시 연결해 주세요.' : '내 AniList 기록을 불러오지 못했어요.'}</p><button type="button" class="ghost">다시 시도</button>`;
        card.querySelector('button').onclick = () => run(() => window.lilac.anilistEntry(request()));
        return;
      }
      if (next.mediaId) view.mediaId = next.mediaId;
      const entry = next.entry, score = entry?.score ? entry.score / 10 : 0, filled = Math.round(score);
      const brief = [entry ? LIST_NAMES[entry.status] || entry.status : '목록에 없음', score ? `${score}점` : ''].filter(Boolean).join(' · ');
      card.classList.toggle('folded', myFolded());
      card.innerHTML = `<header><button type="button" class="my-toggle" aria-expanded="${!myFolded()}"><svg class="my-chevron" viewBox="0 0 24 24" aria-hidden="true"><path d="m6 9 6 6 6-6"/></svg><b>내 AniList</b><small class="my-brief">${escapeHtml(brief)}</small>${anilist.viewer?.name ? `<small class="my-name">${escapeHtml(anilist.viewer.name)}</small>` : ''}</button><button type="button" class="my-fav${next.isFavourite ? ' on' : ''}" aria-pressed="${next.isFavourite}">${next.isFavourite ? '♥' : '♡'} 즐겨찾기</button></header>
        <div class="my-row"><span>목록</span><div class="sort-chips my-status" role="radiogroup" aria-label="내 목록 상태">${LIST_STATUSES.map(([value, name]) => { const on = entry?.status === value || (value === 'CURRENT' && entry?.status === 'REPEATING'); return `<button type="button" role="radio" aria-checked="${on}" data-status="${value}" class="${on ? 'selected' : ''}">${name}</button>`; }).join('')}</div></div>
        <div class="my-row"><span>내 점수</span><div class="my-score" role="group" aria-label="내 점수 (1~10)">${Array.from({ length: 10 }, (_, i) => `<button type="button" data-score="${i + 1}" class="${i + 1 <= filled ? 'filled' : ''}" aria-label="${i + 1}점" aria-pressed="${i + 1 === filled}">${i + 1}</button>`).join('')}</div></div>
        <footer><small>${entry ? `${escapeHtml(LIST_NAMES[entry.status] || entry.status)} · ${entry.progress}${next.episodes ? `/${next.episodes}` : ''}화${score ? ` · ${score}점` : ''}` : '아직 내 목록에 없는 작품이에요.'}</small>${entry ? '<button type="button" class="my-remove">목록에서 빼기</button>' : ''}</footer>`;
      card.querySelector('.my-toggle').onclick = event => {
        const folded = card.classList.toggle('folded');
        localStorage.setItem(MY_FOLDED, String(folded));
        event.currentTarget.setAttribute('aria-expanded', String(!folded));
      };
      card.querySelector('.my-fav').onclick = () => run(() => window.lilac.anilistFavourite(request()), m => m.isFavourite ? 'AniList 즐겨찾기에 추가했어요.' : 'AniList 즐겨찾기에서 뺐어요.');
      card.querySelectorAll('[data-status]').forEach(button => button.onclick = () => {
        if (button.classList.contains('selected')) return;
        run(() => window.lilac.anilistSaveEntry(request({ status: button.dataset.status })), () => `AniList 목록에 '${LIST_NAMES[button.dataset.status]}'(으)로 담았어요.`);
      });
      card.querySelectorAll('[data-score]').forEach(button => button.onclick = () => {
        const value = Number(button.dataset.score), clear = value === filled;
        // A score for a work not on the list puts it there as 다 봄.
        run(() => window.lilac.anilistSaveEntry(request({ score: clear ? 0 : value * 10, ...(entry ? {} : { status: 'COMPLETED' }) })), () => clear ? '내 점수를 지웠어요.' : `${value}점을 남겼어요${entry ? '' : " (목록에 '다 봄'으로 담음)"}.`);
      });
      card.querySelector('.my-remove')?.addEventListener('click', async () => {
        if (!await askConfirm('AniList 내 목록에서 이 작품을 뺄까요? 진행 화수와 점수도 함께 지워집니다.', { title: '목록에서 빼기', ok: '빼기', danger: true })) return;
        run(() => window.lilac.anilistDeleteEntry(request()), () => 'AniList 목록에서 뺐어요.');
      });
    };
    view.drawMine = next => { if (view.token === token) draw(next); };
    card.innerHTML = '<p class="episode-loading">내 AniList 기록을 불러오는 중...</p>';
    run(() => window.lilac.anilistEntry(request()));
    return card;
  }

  // 점수 · 시청 통계: AniList's average, favourites, the 10-100 spread and the watch statuses (planning left out).
  function statsCard(data) {
    const card = el('section', 'review-stats');
    const scores = data.scores || [], most = Math.max(1, ...scores.map(s => s.amount || 0)), voters = scores.reduce((sum, s) => sum + (s.amount || 0), 0);
    const statuses = data.statuses || {}, watched = STATUSES.reduce((sum, [key]) => sum + (statuses[key] || 0), 0);
    card.innerHTML = `
      <div class="review-score-head">
        <div class="review-average">${data.averageScore != null ? `<b>${escapeHtml(String(data.averageScore))}</b><small>/ 100</small>` : '<b>-</b>'}<span>AniList 평균${data.meanScore != null ? ` · 단순 평균 ${escapeHtml(String(data.meanScore))}` : ''}</span></div>
        <div class="review-facts"><span>♥ 즐겨찾기 ${count(data.favourites)}</span><span>목록에 담은 사람 ${count(data.popularity)}</span>${voters ? `<span>점수 준 사람 ${count(voters)}</span>` : ''}</div>
      </div>
      <h3>점수 분포</h3>
      <div class="score-chart" role="img" aria-label="AniList 점수 분포">${scores.map(s => `<div class="score-col" title="${s.score}점 ${count(s.amount)}명"><i style="height:${Math.max(2, Math.round((s.amount || 0) / most * 100))}%"></i><span>${s.score}</span></div>`).join('')}</div>
      ${watched ? `<h3>완결률 · 하차율</h3>
      <div class="status-bar">${STATUSES.map(([key, , cls]) => statuses[key] ? `<i class="${cls}" style="width:${percent(statuses[key], watched)}%"></i>` : '').join('')}</div>
      <div class="status-legend">${STATUSES.map(([key, name, cls]) => `<span class="${cls}"><i></i>${name} ${percent(statuses[key] || 0, watched)}% <small>${count(statuses[key])}명</small></span>`).join('')}</div>
      <p class="status-summary">완결률 <b>${percent(statuses.COMPLETED || 0, watched)}%</b> · 하차율 <b>${percent(statuses.DROPPED || 0, watched)}%</b>${statuses.PLANNING ? ` · 볼 예정 ${count(statuses.PLANNING)}명` : ''}</p>` : ''}`;
    return card;
  }

  function communityArea(data) {
    const area = el('section', 'review-community');
    area.innerHTML = `<h3>커뮤니티 리뷰 <small>AniList${data.total ? ` · ${count(data.total)}개` : ''}</small></h3>
      <div class="review-ai"><button type="button" class="ghost review-ai-run">✨ AI로 리뷰 3줄 요약</button><div class="review-ai-result hidden"></div></div>
      <div class="sort-chips review-sorts" role="radiogroup" aria-label="리뷰 정렬">${SORTS.map(([value, name]) => `<button type="button" role="radio" data-sort="${value}" aria-checked="${value === view.sort}" class="${value === view.sort ? 'selected' : ''}">${name}</button>`).join('')}</div>
      <div class="review-list"></div>
      <button type="button" class="ghost load-more review-more hidden">더 불러오기</button>`;
    area.querySelector('.review-ai-run').onclick = event => summarize(event.currentTarget, area.querySelector('.review-ai-result'));
    area.querySelectorAll('[data-sort]').forEach(button => button.onclick = () => changeSort(area, button.dataset.sort));
    area.querySelector('.review-more').onclick = () => loadPage(area, view.page + 1);
    fillReviews(area, data, false);
    return area;
  }

  function fillReviews(area, data, append) {
    const list = area.querySelector('.review-list'), reviews = data.reviews || [];
    view.reviews = append ? [...view.reviews, ...reviews] : reviews;
    view.page = data.page || 1;
    if (!append) list.replaceChildren();
    if (!view.reviews.length) list.innerHTML = '<p class="episode-loading">아직 등록된 리뷰가 없어요.</p>';
    else list.append(...reviews.map(reviewCard));
    area.querySelector('.review-more').classList.toggle('hidden', !data.hasNext);
    area.querySelector('.review-ai').classList.toggle('hidden', !view.reviews.length);
  }

  async function loadPage(area, page) {
    const token = view.token, more = area.querySelector('.review-more');
    more.disabled = true; more.textContent = '불러오는 중...';
    try {
      const data = await window.lilac.animeReviews({ anime: animeRequest(view.anime), mediaId: view.mediaId, sort: view.sort, page, includeReviews: true });
      if (view.token !== token || !data) return;
      fillReviews(area, data, page > 1);
    } catch (error) { toast(`리뷰를 불러오지 못했어요: ${message(error)}`); }
    finally { more.disabled = false; more.textContent = '더 불러오기'; }
  }

  function changeSort(area, sort) {
    if (sort === view.sort) return;
    view.sort = sort;
    area.querySelectorAll('[data-sort]').forEach(button => { const on = button.dataset.sort === sort; button.classList.toggle('selected', on); button.setAttribute('aria-checked', String(on)); });
    area.querySelector('.review-list').innerHTML = '<p class="episode-loading">리뷰를 불러오는 중...</p>';
    loadPage(area, 1);
  }

  // A review's text: each segment as plain text (the page escapes it), spoilers blurred until tapped.
  function renderBody(body, segments) {
    body.replaceChildren(...segments.map(segment => {
      if (!segment.spoiler) return document.createTextNode(`${segment.text}\n`);
      const spoiler = el('span', 'review-spoiler'); spoiler.textContent = segment.text; spoiler.tabIndex = 0; spoiler.setAttribute('role', 'button'); spoiler.setAttribute('aria-label', '스포일러: 눌러서 보기'); spoiler.title = '스포일러 · 눌러서 보기';
      const reveal = event => { event.stopPropagation(); spoiler.classList.add('revealed'); spoiler.removeAttribute('role'); spoiler.removeAttribute('aria-label'); };
      spoiler.addEventListener('click', reveal); spoiler.addEventListener('keydown', event => { if (event.key === 'Enter' || event.key === ' ') { event.preventDefault(); reveal(event); } });
      return spoiler;
    }));
  }

  function reviewCard(review) {
    const card = el('article', 'review-card');
    const date = review.createdAt ? new Date(review.createdAt).toLocaleDateString('ko-KR', { year: 'numeric', month: 'short', day: 'numeric' }) : '';
    card.innerHTML = `<header><span class="review-avatar"></span><div><b>${escapeHtml(review.user || '익명')}</b><small>${escapeHtml(date)}</small></div>${review.score ? `<span class="review-score">${escapeHtml(String(review.score))}<small>/100</small></span>` : ''}</header>
      ${review.summary ? `<p class="review-summary"></p>` : ''}
      <div class="review-body clamped"></div>
      <footer><span class="review-likes" title="도움이 됐다고 한 사람">👍 ${count(review.rating)}${review.ratingAmount ? ` / ${count(review.ratingAmount)}` : ''}</span><button type="button" class="review-expand hidden">더 보기</button><button type="button" class="review-translate">한국어 번역</button><small class="review-engine hidden"></small>${review.url ? '<button type="button" class="review-open">AniList</button>' : ''}</footer>`;
    if (review.avatar) setBackgroundImage(card.querySelector('.review-avatar'), review.avatar);
    const summary = card.querySelector('.review-summary'), body = card.querySelector('.review-body'), expand = card.querySelector('.review-expand'), translateButton = card.querySelector('.review-translate'), engine = card.querySelector('.review-engine');
    let korean = null, showingKorean = false;
    const show = () => {
      const source = showingKorean && korean ? korean : { summary: review.summary, segments: review.body.map(s => s.text) };
      if (summary) summary.textContent = source.summary || review.summary;
      engine.textContent = showingKorean && korean ? 'Google 번역' : '';
      engine.classList.toggle('hidden', !engine.textContent);
      renderBody(body, review.body.map((segment, index) => ({ ...segment, text: source.segments[index] ?? segment.text })));
      requestAnimationFrame(() => { if (body.classList.contains('clamped')) expand.classList.toggle('hidden', body.scrollHeight <= body.clientHeight + 2); });
    };
    expand.onclick = () => { const open = body.classList.toggle('clamped') === false; expand.textContent = open ? '접기' : '더 보기'; };
    translateButton.onclick = async () => {
      if (korean) { showingKorean = !showingKorean; translateButton.textContent = showingKorean ? '원문 보기' : '한국어 번역'; show(); return; }
      translateButton.disabled = true; translateButton.textContent = '번역하는 중...';
      try {
        korean = await window.lilac.translateReview({ id: review.id, summary: review.summary, segments: review.body.map(s => s.text) });
        showingKorean = true; translateButton.textContent = '원문 보기'; show();
      } catch (error) { translateButton.textContent = '한국어 번역'; toast(message(error)); }
      finally { translateButton.disabled = false; }
    };
    card.querySelector('.review-open')?.addEventListener('click', () => window.lilac.openExternal(review.url));
    show();
    return card;
  }

  async function summarize(button, result) {
    const token = view.token;
    button.disabled = true; button.textContent = '리뷰를 요약하는 중...';
    try {
      const summary = await window.lilac.summarizeReviews({ anime: animeRequest(view.anime), mediaId: view.mediaId });
      if (view.token !== token) return;
      result.innerHTML = [['👍', '호평 포인트', summary.good], ['👎', '아쉬운 점', summary.bad], ['🎯', '추천 대상', summary.audience]].filter(([, , text]) => text).map(([icon, name, text]) => `<p><span aria-hidden="true">${icon}</span><b>${name}</b>${escapeHtml(text)}</p>`).join('') + `<small>추천 많은 리뷰 ${summary.count || ''}개를 번역 API로 요약했어요. 스포일러 구간은 빼고 읽었어요.</small>`;
      result.classList.remove('hidden'); button.classList.add('hidden');
    } catch (error) {
      if (view.token !== token) return;
      button.textContent = '✨ AI로 리뷰 3줄 요약'; toast(message(error));
    } finally { button.disabled = false; }
  }

  // ------------------------------------------------------------------------------------------- AniList 계정 연동
  let anilist = { connected: false, autoSync: true, threshold: 80, clientId: '', viewer: null, pending: 0 };

  function renderAniList() {
    const profile = document.getElementById('anilistProfile'), stateLine = document.getElementById('anilistState');
    if (!profile) return;
    const viewer = anilist.connected ? anilist.viewer : null;
    profile.classList.toggle('hidden', !viewer);
    if (viewer) {
      profile.innerHTML = `<span class="anilist-avatar"></span><b>${escapeHtml(viewer.name || 'AniList')}</b>`;
      if (viewer.avatar) setBackgroundImage(profile.querySelector('.anilist-avatar'), viewer.avatar);
    }
    stateLine.textContent = anilist.connected ? `${viewer?.name || 'AniList'} 계정으로 연결됨${anilist.pending ? ` · 보내지 못한 기록 ${anilist.pending}개는 다시 보냅니다` : ''}` : '연결되어 있지 않습니다.';
    const clientId = document.getElementById('anilistClientId');
    if (document.activeElement !== clientId) clientId.value = anilist.clientId || '';
    document.getElementById('anilistAutoSync').checked = anilist.autoSync !== false;
    document.getElementById('anilistThreshold').value = String(anilist.threshold || 80);
    document.querySelectorAll('#anilistThresholdChoices button').forEach(button => button.classList.toggle('selected', button.dataset.value === String(anilist.threshold || 80)));
    document.getElementById('anilistDisconnect').disabled = !anilist.connected;
  }

  async function refreshAniList() {
    if (typeof window.lilac.anilistStatus !== 'function') return;
    try { anilist = await window.lilac.anilistStatus() || anilist; } catch { /* kept as it was */ }
    renderAniList();
  }

  async function saveAniList(change) {
    try { anilist = await window.lilac.anilistSettings(change) || anilist; } catch (error) { toast(`저장하지 못했어요: ${message(error)}`); }
    renderAniList();
  }

  async function connectAniList(input) {
    try {
      anilist = await window.lilac.anilistConnect(input);
      renderAniList();
      toast(`AniList ${anilist.viewer?.name || ''} 계정을 연결했어요.`);
      return true;
    } catch (error) { toast(message(error)); return false; }
  }

  function bindSettings() {
    const reviews = document.getElementById('communityReviews');
    if (!reviews) return;
    reviews.checked = reviewsOn();
    reviews.onchange = event => {
      localStorage.setItem(REVIEWS_ON, String(event.target.checked));
      // An open work page shows the change at once when its 리뷰 · 평점 tab is the one in front.
      view.ready = false;
      const tab = document.querySelector('#detailContent [data-detail-tab="reviews"]');
      if (tab?.classList.contains('selected')) showReviews(openDetail.anime, { force: true });
    };
    document.getElementById('anilistLogin').onclick = async () => {
      const id = document.getElementById('anilistClientId').value.trim();
      if (!/^\d+$/.test(id)) { toast('AniList Client ID(숫자)를 먼저 넣어 주세요.'); document.getElementById('anilistClientId').focus(); return; }
      await saveAniList({ clientId: id });
      window.lilac.openExternal(`https://anilist.co/api/v2/oauth/authorize?client_id=${encodeURIComponent(id)}&response_type=token`);
      toast('브라우저에서 로그인하면 앱으로 돌아와 자동으로 연결됩니다.');
    };
    document.getElementById('anilistClientId').onchange = event => saveAniList({ clientId: event.target.value });
    document.getElementById('anilistConnect').onclick = async () => {
      const field = document.getElementById('anilistToken'), button = document.getElementById('anilistConnect');
      if (!field.value.trim()) { field.focus(); return; }
      button.disabled = true;
      if (await connectAniList(field.value)) field.value = '';
      button.disabled = false;
    };
    document.getElementById('anilistAutoSync').onchange = event => saveAniList({ autoSync: event.target.checked });
    document.getElementById('anilistThreshold').onchange = event => saveAniList({ threshold: Number(event.target.value) });
    document.querySelectorAll('#anilistThresholdChoices button').forEach(button => button.onclick = () => saveAniList({ threshold: Number(button.dataset.value) }));
    document.getElementById('anilistDisconnect').onclick = async () => {
      if (!await askConfirm('이 기기에서 AniList 계정 연결을 끊을까요? 저장한 토큰과 보내지 못한 기록을 지웁니다. AniList에 이미 기록된 내용은 그대로예요.', { title: 'AniList 연결 해제', ok: '연결 해제', danger: true })) return;
      try { anilist = await window.lilac.anilistDisconnect(); renderAniList(); toast('AniList 연결을 끊었어요.'); } catch (error) { toast(message(error)); }
    };
    document.querySelector('[data-settings-tab="community"]')?.addEventListener('click', refreshAniList);
    refreshAniList();
  }

  // The OAuth redirect (MainActivity: lilacanime://anilist-callback#access_token=…) hands the token here.
  window.__lilacAniListCallback = token => {
    connectAniList(String(token || '')).then(ok => { if (ok && typeof switchView === 'function') { switchView('settings'); window.showSettingsPane?.('community'); } });
    return true;
  };

  // 자동 기록: called as the history entry of the episode playing moves on; once per entry past the threshold.
  function onProgress(item) {
    if (!anilist.connected || anilist.autoSync === false || !item?.anime || item.anilistSynced) return;
    if (!(Number(item.progress) >= (anilist.threshold || 80)) || item.episode?.special) return;
    const episode = Number(item.episode?.number) || Number(String(item.name || '').match(/(\d+)\s*화/)?.[1]) || (/movie|극장/i.test(item.anime.type || '') ? 1 : 0);
    if (!episode) return;
    item.anilistSynced = true;
    window.lilac.anilistSyncEpisode({ anime: animeRequest(item.anime), episode }).then(result => {
      if (result?.ok) toast(`AniList에 ${result.progress}화 시청 완료를 기록했어요${result.status === 'COMPLETED' ? ' (완결)' : ''}`);
      else if (result?.queued) anilist.pending = (anilist.pending || 0) + 1;
    }).catch(() => { item.anilistSynced = false; });
  }

  // 찜 → AniList 즐겨찾기 (app.js' toggleLibrary): on with the 찜, off when it is taken away. Works AniList does not
  // know are passed over without a word.
  function onLibraryChange(anime, saved) {
    if (!anilist.connected || !anime) return;
    const sameWork = openDetail.anime && String(openDetail.anime.mal_id) === String(anime.mal_id) && view.token === openDetail.token;
    window.lilac.anilistSetFavourite({ anime: animeRequest(anime), mediaId: (sameWork && view.mediaId) || anime.anilistId || null, favourite: saved }).then(result => {
      if (!result?.mine?.connected) return;
      if (sameWork) view.drawMine?.(result.mine);
      if (result.changed) toast(saved ? 'AniList 즐겨찾기에도 추가했어요.' : 'AniList 즐겨찾기에서도 뺐어요.');
    }).catch(error => { if (!/찾지 못했습니다/.test(message(error))) toast(`AniList 즐겨찾기: ${message(error)}`); });
  }

  window.LilacCommunity = { showReviews, prefetch, onProgress, onLibraryChange, refreshAniList };
  bindSettings();
})();
