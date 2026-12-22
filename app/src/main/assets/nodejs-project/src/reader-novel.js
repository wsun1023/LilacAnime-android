// 소설 리더: a full-screen dialog over the work's page. The chapter's HTML comes cleaned from rust/src/read/sanitize.rs,
// each paragraph with its number (data-pid): the reading position and the translation go by it. 스크롤 or 쪽 넘김 (CSS
// columns), the shared font library, and 원문 · 번역문 · 병렬.
(() => {
  'use strict';
  const kit = window.LilacReading, api = window.lilac;
  if (!kit) return;
  const { h, icon, notify, message, errorBox } = kit;
  const THEMES = [['light', '라이트'], ['sepia', '세피아'], ['dark', '다크'], ['amoled', 'AMOLED']];
  const VIEWS = [['original', '원문'], ['translated', '번역문'], ['both', '병렬']];
  const DEFAULTS = { theme: '', size: 18, line: 1.8, gap: 0.9, margin: 20, font: '', paged: false, view: 'original' };
  const clamp = (value, low, high) => Math.min(high, Math.max(low, value));
  let look = { ...DEFAULTS };
  try { look = { ...DEFAULTS, ...JSON.parse(localStorage.getItem('novelLook') || '{}') }; } catch { }
  const keep = () => { try { localStorage.setItem('novelLook', JSON.stringify(look)); } catch { } };

  const root = h('dialog', { class: 'reader novel-reader', ariaLabel: '소설 리더' });
  const stage = h('div', { class: 'novel-stage', tabIndex: 0 });
  const title = h('span', { class: 'reader-title' }), count = h('output', { class: 'reader-count' });
  const slider = h('input', { type: 'range', min: 0, max: 1000, value: 0, ariaLabel: '읽은 위치' });
  const before = h('button', { type: 'button', class: 'reader-step', onclick: () => step(-1) }, '이전 화');
  const after = h('button', { type: 'button', class: 'reader-step', onclick: () => step(1) }, '다음 화');
  const sheet = h('div', { class: 'reader-sheet', hidden: true });
  const views = h('div', { class: 'reader-choices novel-views', role: 'radiogroup', ariaLabel: '보여 줄 글' });
  const work = h('div', { class: 'novel-work', role: 'status', hidden: true });
  const top = h('div', { class: 'reader-bar reader-top' }, h('button', { type: 'button', class: 'reader-icon', ariaLabel: '닫기', onclick: () => root.close() }, icon('M19 12H5m6-6-6 6 6 6')), title,
    h('button', { type: 'button', class: 'reader-icon', ariaLabel: '보기 설정', onclick: () => { sheet.hidden = !sheet.hidden; if (!sheet.hidden) paintSheet(); } }, icon('M4 18 9 6l5 12M6 14h6M16 18l2.5-6 2.5 6M17 16h3')));
  const bottom = h('div', { class: 'reader-bar reader-bottom novel-bottom' }, views, h('div', { class: 'novel-steps' }, before, h('div', { class: 'reader-seek' }, slider, count), after));
  root.append(stage, top, bottom, work, sheet);
  document.body.append(root);

  let ctx = null, chapter = null, text = null, article = null, asked = 0, saving = 0, column = 0, columns = 1, ready = false;
  /** The chapters being translated, by the id their progress comes under: {work, chapter}. */
  let running = null;
  const bars = on => { root.classList.toggle('bars', on); if (!on) sheet.hidden = true; };

  // ---- chapters ----------------------------------------------------------------------------------------------------
  const open = context => {
    ctx = context;
    root.showModal();
    window.lilac.setReader?.(true);
    window.lilac.setKeepScreenOn?.(true);
    dress();
    bars(true);
    load(ctx.chapter);
  };
  const near = by => ctx.chapters[ctx.chapters.indexOf(chapter) - by] || null;
  const step = by => { const next = near(by); if (next) { flush(); load(next, by < 0 ? 'end' : 'start'); } else notify(by > 0 ? '마지막 회차예요.' : '첫 회차예요.'); };
  const load = async (which, where) => {
    const mine = ++asked;
    chapter = which;
    text = article = anchor = null;
    ready = false;
    title.replaceChildren(h('b', {}, ctx.title), h('small', {}, which.name || ''));
    count.textContent = '';
    before.disabled = !near(-1);
    after.disabled = !near(1);
    work.hidden = true;
    stage.replaceChildren(h('p', { class: 'reader-note' }, '불러오는 중…'));
    try {
      const answer = await api.readChapter(ctx.work, which.url, which.name);
      if (mine !== asked) return;
      text = answer;
      build();
      const kept = which.progress;
      const to = where === 'end' ? Infinity : where === 'start' || !kept || kept.done ? 0 : kept.page || 0;
      await document.fonts?.ready;
      if (mine !== asked) return;
      layout();
      toParagraph(to);
      ready = true;
      paint();
      touchProgress();
    } catch (error) { if (mine === asked) { stage.replaceChildren(errorBox(error, () => load(which, where))); bars(true); } }
  };
  const build = () => {
    article = h('article', { class: 'novel-text' });
    article.innerHTML = text.html; // cleaned by the app's server: no scripts, no handlers, pictures through the app only
    const next = near(1);
    article.append(h('div', { class: 'novel-end' }, h('p', {}, `${chapter.name || ''} 끝`), next ? h('button', { type: 'button', class: 'primary', onclick: () => step(1) }, `다음 · ${next.name}`) : h('p', { class: 'reader-note' }, '마지막 회차예요.')));
    stage.replaceChildren(article);
    if (text.translation && text.translation.hash === text.hash) show(text.translation.lines);
    paintViews();
  };

  // ---- 번역 --------------------------------------------------------------------------------------------------------
  const translated = () => Boolean(article?.querySelector('.novel-tr'));
  const show = lines => {
    if (!article) return;
    for (const [pid, line] of Object.entries(lines || {})) {
      const original = article.querySelector(`[data-pid="${CSS.escape(pid)}"]`);
      if (!original || !line) continue;
      let own = original.nextElementSibling;
      if (!own?.classList.contains('novel-tr')) { own = document.createElement(original.tagName); own.className = 'novel-tr'; own.lang = 'ko'; original.after(own); original.classList.add('has-tr'); }
      own.textContent = line;
    }
  };
  const paintViews = () => {
    if (article) article.dataset.view = translated() ? look.view : 'original';
    views.replaceChildren(...VIEWS.map(([value, name]) => {
      const on = (article?.dataset.view || 'original') === value;
      return h('button', { type: 'button', role: 'radio', ariaChecked: String(on), class: on ? 'selected' : '', onclick: () => choose(value) }, name);
    }), running && running.chapter === chapter?.url && running.work === ctx?.id ? h('button', { type: 'button', onclick: stop }, '번역 멈춤') : translated() ? h('button', { type: 'button', onclick: () => translate(true) }, '다시 번역') : h('button', { type: 'button', onclick: () => { look.view = look.view === 'original' ? 'translated' : look.view; keep(); translate(false); } }, 'AI 번역'));
  };
  const choose = value => {
    look.view = value;
    keep();
    if (value !== 'original' && !translated()) return translate(false);
    keepPlace(paintViews);
  };
  const translate = async fresh => {
    if (!article || !text) return;
    if (running) return notify('다른 회차를 번역하고 있어요.');
    const mine = asked, job = running = { work: ctx.id, chapter: chapter.url, ref: ctx.work };
    work.hidden = false;
    work.textContent = '번역 준비 중…';
    paintViews();
    try {
      const result = await api.readTranslate(ctx.work, chapter.url, chapter.name, { fresh });
      if (mine === asked && result) {
        text.translation = result;
        keepPlace(() => show(result.lines));
        if (result.failed) notify(`${result.failed}개 문단은 번역하지 못했어요. 다시 번역하면 이어서 해요.`); else if (result.note) notify(String(result.note));
      }
    } catch (error) { if (root.open) notify(message(error)); } finally {
      if (running === job) running = null;
      if (mine === asked) work.hidden = true;
      if (root.open) keepPlace(paintViews);
    }
  };
  const stop = () => { if (running) api.readTranslateCancel(running.ref, running.chapter).catch(error => notify(message(error))); };
  api.onReadTranslate(progress => {
    if (!running || !root.open || running.work !== ctx?.id || running.chapter !== chapter?.url || !String(progress.id || '').startsWith(`${running.work}/`)) return;
    work.hidden = false;
    work.textContent = progress.total ? `번역 중 ${progress.done}/${progress.total}` : progress.status || '번역 중…';
    if (progress.lines && Object.keys(progress.lines).length) keepPlace(() => { show(progress.lines); paintViews(); });
  });

  // ---- where it is -------------------------------------------------------------------------------------------------
  const pageWidth = () => stage.clientWidth;
  /** The column a place of the text is in, by its distance from the text's own start (which the turning moves as well). */
  const columnOf = x => Math.floor((x - article.getBoundingClientRect().left) / pageWidth() + .01);
  /** The paragraph at the top of the screen. */
  const paragraph = () => {
    const box = stage.getBoundingClientRect();
    let found = 0;
    for (const el of article.querySelectorAll('[data-pid], .novel-tr')) {
      const own = el.getClientRects()[0];
      if (!own) continue;
      const pid = Number(el.dataset.pid ?? el.previousElementSibling?.dataset.pid ?? found);
      if (look.paged ? columnOf(own.left) > column : own.top > box.top + 40) break;
      found = pid;
      // One that begins on this page rather than the end of the last page's: going back to it stays on this page.
      if (look.paged && columnOf(own.left) === column) break;
      if (!look.paged && el.getBoundingClientRect().bottom > box.top + 40) break;
    }
    return found;
  };
  /** The paragraph the reader is held at while the look changes: found once, and again only after the person moves, so
   *  that changes one after another do not each slip back to the start of their page. */
  let anchor = null, settled = -1;
  const held = () => anchor ??= paragraph();
  const part = pid => { const el = article.querySelector(`[data-pid="${pid}"]`); return el && (el.getClientRects().length ? el : el.nextElementSibling); };
  const toParagraph = pid => {
    if (pid === Infinity) return look.paged ? toColumn(columns - 1) : void (stage.scrollTop = stage.scrollHeight);
    const el = pid > 0 ? part(pid) : null, own = el?.getClientRects()[0];
    if (!own) return look.paged ? toColumn(0) : void (stage.scrollTop = 0);
    const box = stage.getBoundingClientRect();
    if (look.paged) toColumn(columnOf(own.left)); else stage.scrollTop += own.top - box.top - 30;
  };
  /** Runs `change` with the paragraph being read staying where it is. */
  const keepPlace = change => { if (!article) return change(); const here = held(); change(); layout(); if (here || look.paged) toParagraph(here); settled = stage.scrollTop; paint(); };
  const share = () => {
    if (!article) return 0;
    if (look.paged) return columns > 1 ? column / (columns - 1) : 1;
    const long = stage.scrollHeight - stage.clientHeight;
    return long > 4 ? clamp(stage.scrollTop / long, 0, 1) : 1;
  };
  const paint = () => {
    const at = share();
    slider.value = String(Math.round(at * 1000));
    slider.style.setProperty('--at', `${at * 100}%`);
    count.textContent = look.paged ? `${column + 1} / ${columns}` : `${Math.round(at * 100)}%`;
  };
  const touchProgress = () => { clearTimeout(saving); saving = setTimeout(flush, 900); };
  const flush = () => {
    clearTimeout(saving);
    saving = 0;
    if (!ready || !article || !chapter) return;
    const at = share();
    ctx.onProgress(chapter, { page: anchor ?? paragraph(), total: text.count, percent: Math.round(at * 100), done: at > .985 });
  };
  let frame = 0;
  stage.addEventListener('scroll', () => { if (look.paged || frame) return; frame = requestAnimationFrame(() => { frame = 0; if (article && ready && !look.paged) { if (Math.abs(stage.scrollTop - settled) > 2) anchor = null; paint(); touchProgress(); } }); }, { passive: true });
  slider.addEventListener('input', () => {
    if (!article) return;
    const at = Number(slider.value) / 1000;
    anchor = null;
    if (look.paged) toColumn(Math.round(at * (columns - 1))); else stage.scrollTop = at * (stage.scrollHeight - stage.clientHeight);
    paint();
    touchProgress();
  });

  // ---- 쪽 넘김 ------------------------------------------------------------------------------------------------------
  const layout = () => {
    if (!article) return;
    stage.classList.toggle('paged', look.paged);
    article.style.transition = 'none';
    article.style.transform = '';
    if (!look.paged) { article.style.columnWidth = article.style.columnGap = ''; return; }
    stage.scrollTop = 0;
    article.style.columnWidth = `${Math.max(120, pageWidth() - look.margin * 2)}px`;
    article.style.columnGap = `${look.margin * 2}px`;
    columns = Math.max(1, Math.round((article.scrollWidth + look.margin) / pageWidth()));
    column = clamp(column, 0, columns - 1);
    article.style.transform = `translateX(${-column * pageWidth()}px)`;
  };
  const toColumn = index => { column = clamp(index, 0, columns - 1); article.style.transform = `translateX(${-column * pageWidth()}px)`; };
  const turn = by => {
    if (!article) return;
    if (!look.paged) return stage.scrollBy({ top: by * (stage.clientHeight - 60), behavior: 'smooth' });
    if (column + by >= columns) return step(1);
    if (column + by < 0) return near(-1) ? step(-1) : undefined;
    anchor = null;
    article.style.transition = ''; // only a turned page slides
    toColumn(column + by);
    paint();
    touchProgress();
  };
  let start = null;
  stage.addEventListener('pointerdown', event => { start = event.button || event.target.closest('button,a') ? null : { x: event.clientX, y: event.clientY, time: Date.now(), scroll: stage.scrollTop }; });
  stage.addEventListener('pointercancel', () => { start = null; });
  stage.addEventListener('pointerup', event => {
    if (!start || !article) return;
    const from = start, dx = event.clientX - from.x, dy = event.clientY - from.y;
    start = null;
    if (look.paged && Math.abs(dx) > 40 && Math.abs(dx) > Math.abs(dy)) return turn(dx < 0 ? 1 : -1);
    if (Math.hypot(dx, dy) > 10 || Date.now() - from.time > 500 || Math.abs(stage.scrollTop - from.scroll) > 4 || String(getSelection())) return;
    if (!sheet.hidden) return void (sheet.hidden = true);
    const third = stage.clientWidth / 3, x = event.clientX - stage.getBoundingClientRect().left;
    if (!look.paged || (x > third && x < third * 2)) bars(!root.classList.contains('bars')); else turn(x > third ? 1 : -1);
  });
  root.addEventListener('keydown', event => {
    const by = { ArrowRight: 1, ArrowLeft: -1, PageDown: 1, PageUp: -1, ' ': 1 }[event.key];
    if (!by || event.target.closest('button,input,select')) return;
    event.preventDefault();
    turn(by);
  });

  // ---- 보기 설정 ----------------------------------------------------------------------------------------------------
  const loaded = new Map();
  let fonts = null;
  const wear = async () => {
    const id = look.font;
    stage.style.fontFamily = '';
    if (!id) return;
    try {
      if (!loaded.has(id)) {
        fonts ||= await api.fontLibrary() || [];
        const font = fonts.find(f => f.id === id);
        if (!font) return;
        const answer = await fetch(font.url);
        if (!answer.ok) throw new Error('폰트를 읽지 못했어요.');
        const face = new FontFace(`LilacNovel${loaded.size}`, await answer.arrayBuffer());
        await face.load();
        document.fonts.add(face);
        loaded.set(id, face.family);
      }
      if (look.font === id) stage.style.fontFamily = `${loaded.get(id)}, Pretendard, sans-serif`;
    } catch (error) { notify(message(error)); }
  };
  const dress = () => {
    root.dataset.theme = look.theme || (document.body.classList.contains('light') ? 'light' : 'dark');
    for (const [name, value] of [['--novel-size', `${look.size}px`], ['--novel-line', look.line], ['--novel-gap', `${look.gap}em`], ['--novel-margin', `${look.margin}px`]]) root.style.setProperty(name, value);
    return wear();
  };
  const set = (name, value) => { const here = article ? held() : 0; look[name] = value; keep(); dress().then(() => { if (!article) return; layout(); toParagraph(here); settled = stage.scrollTop; paint(); }); };
  const range = (name, label, low, high, by, show) => {
    const out = h('output', {}, show(look[name]));
    return h('label', { class: 'reader-range' }, h('span', {}, label), h('input', { type: 'range', min: low, max: high, step: by, value: look[name], oninput: event => { const value = Number(event.target.value); out.textContent = show(value); set(name, value); } }), out);
  };
  const choices = (label, list, now, pick) => h('div', { class: 'reader-choices', role: 'radiogroup', ariaLabel: label }, ...list.map(([value, name]) => h('button', { type: 'button', role: 'radio', ariaChecked: String(now === value), class: now === value ? 'selected' : '', dataset: { value }, onclick: () => { pick(value); paintSheet(); } }, name)));
  const paintSheet = async () => {
    const fontSelect = h('select', { ariaLabel: '글꼴', onchange: event => set('font', event.target.value) }, h('option', { value: '' }, '기본 글꼴'));
    sheet.replaceChildren(h('b', {}, '배경'), choices('배경', THEMES, root.dataset.theme, value => set('theme', value)),
      h('b', {}, '넘기는 방식'), choices('넘기는 방식', [[false, '스크롤'], [true, '쪽 넘김']], look.paged, value => set('paged', value)),
      h('b', {}, '글자'), fontSelect,
      range('size', '크기', 12, 34, 1, v => `${v}`), range('line', '줄 간격', 1.2, 2.8, .1, v => v.toFixed(1)), range('gap', '문단 간격', 0, 2.5, .1, v => v.toFixed(1)), range('margin', '좌우 여백', 8, 72, 4, v => `${v}`));
    try {
      fonts = await api.fontLibrary() || [];
      fontSelect.append(...fonts.map(f => h('option', { value: f.id, selected: f.id === look.font }, f.name)));
    } catch { }
  };

  addEventListener('resize', () => { if (root.open && article && ready && look.paged) { const here = held(); layout(); toParagraph(here); paint(); } });
  document.addEventListener('visibilitychange', () => { if (document.hidden && root.open) flush(); });
  root.addEventListener('close', () => {
    asked++;
    flush();
    ready = false;
    stage.replaceChildren();
    article = text = null;
    work.hidden = sheet.hidden = true;
    window.lilac.setReader?.(false);
    window.lilac.setKeepScreenOn?.(false);
    const done = ctx?.onClose;
    ctx = chapter = null;
    done?.();
  });
  window.LilacNovelReader = { open };
})();
