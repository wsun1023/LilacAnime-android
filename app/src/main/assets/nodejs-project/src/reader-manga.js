// 만화 리더: a full-screen dialog over the work's page. 웹툰 (one long strip), 오른쪽으로 / 왼쪽으로 넘기기 (one page at a
// time). Only the pictures near the one being read are kept in the page (AHEAD on either side); the others leave their
// measured shape behind, so a chapter of hundreds of tall pictures scrolls without filling the memory.
// Middle tap: the bars. Side taps and swipes turn the page. Double tap in the middle and pinch zoom.
(() => {
  'use strict';
  const kit = window.LilacReading, api = window.lilac;
  if (!kit) return;
  const { h, icon, notify, message, errorBox, loadPicture } = kit;
  const MAX_ZOOM = 4;
  const MODES = [['webtoon', '웹툰', '세로로 이어 보기'], ['ltr', '왼쪽 → 오른쪽', '한 쪽씩'], ['rtl', '오른쪽 → 왼쪽', '일본 만화처럼']];
  const saved = (name, other) => { try { return localStorage.getItem(name) ?? other; } catch { return other; } };
  const save = (name, value) => { try { localStorage.setItem(name, value); } catch { } };
  const clamp = (value, low, high) => Math.min(high, Math.max(low, value));

  const root = h('dialog', { class: 'reader manga-reader', ariaLabel: '만화 리더' });
  const stage = h('div', { class: 'manga-stage', tabIndex: 0 });
  const title = h('span', { class: 'reader-title' }), count = h('output', { class: 'reader-count' });
  const slider = h('input', { type: 'range', min: 0, value: 0, step: 1, ariaLabel: '쪽' });
  const before = h('button', { type: 'button', class: 'reader-step', onclick: () => step(-1) }, '이전 화');
  const after = h('button', { type: 'button', class: 'reader-step', onclick: () => step(1) }, '다음 화');
  const sheet = h('div', { class: 'reader-sheet', hidden: true });
  const top = h('div', { class: 'reader-bar reader-top' }, h('button', { type: 'button', class: 'reader-icon', ariaLabel: '닫기', onclick: () => root.close() }, icon('M19 12H5m6-6-6 6 6 6')), title,
    h('button', { type: 'button', class: 'reader-icon', ariaLabel: '보기 설정', onclick: () => { sheet.hidden = !sheet.hidden; if (!sheet.hidden) paintSheet(); } }, icon('M4 7h10M18 7h2M4 17h2M10 17h10M16 5v4M8 15v4')));
  const bottom = h('div', { class: 'reader-bar reader-bottom' }, before, h('div', { class: 'reader-seek' }, slider, count), after);
  root.append(stage, top, bottom, sheet);
  document.body.append(root);

  let ctx = null, chapter = null, pages = [], slots = [], mode = 'webtoon', at = 0, asked = 0, saving = 0, refreshed = 0, ended = false;
  let zoom = 1, panX = 0, panY = 0;
  const prefetched = new Map();
  const strip = () => mode === 'webtoon';
  const behind = () => (strip() ? 4 : 3);
  const ahead = () => (strip() ? 8 : 5);
  const bars = on => { root.classList.toggle('bars', on); if (!on) sheet.hidden = true; };

  // ---- chapters ----------------------------------------------------------------------------------------------------
  const open = context => {
    ctx = context;
    mode = saved(`mangaMode:${ctx.id}`, saved('mangaMode', 'webtoon'));
    root.showModal();
    window.lilac.setReader?.(true);
    window.lilac.setKeepScreenOn?.(true);
    bars(true);
    load(ctx.chapter);
  };
  /** The chapters are newest first: the next one is before this one in the list. */
  const near = by => ctx.chapters[ctx.chapters.indexOf(chapter) - by] || null;
  const step = by => { const next = near(by); if (next) { flush(); load(next, by < 0 ? 'end' : 'start'); } else notify(by > 0 ? '마지막 회차예요.' : '첫 회차예요.'); };
  const load = async (which, where) => {
    const mine = ++asked;
    clear();
    chapter = which;
    pages = [];
    title.replaceChildren(h('b', {}, ctx.title), h('small', {}, which.name || ''));
    count.textContent = '';
    before.disabled = !near(-1);
    after.disabled = !near(1);
    stage.replaceChildren(h('p', { class: 'reader-note' }, '불러오는 중…'));
    try {
      const cached = prefetched.get(which.url);
      prefetched.delete(which.url);
      const answer = (cached ? await cached : null) || await api.readPages(ctx.work, which.url);
      if (mine !== asked) return;
      pages = answer.pages || [];
      if (!pages.length) throw new Error('이 회차에는 그림이 없어요.');
      const kept = which.progress;
      ended = false;
      build(where === 'end' ? pages.length - 1 : where === 'start' || !kept || kept.done ? 0 : clamp(kept.page || 0, 0, pages.length - 1));
      touchProgress();
    } catch (error) { if (mine === asked) { stage.replaceChildren(errorBox(error, () => load(which, where))); bars(true); } }
  };
  const clear = () => {
    for (const slot of slots) slot.drop?.();
    slots = [];
    overEnd = false;
    resetZoom();
  };

  // ---- pictures ----------------------------------------------------------------------------------------------------
  let shape = 1.45; // height / width of the last picture measured: what the ones not seen yet are taken to be
  const build = start => {
    clear();
    at = start;
    stage.className = `manga-stage ${mode}`;
    slider.max = String(pages.length - 1);
    slider.dir = mode === 'rtl' ? 'rtl' : 'ltr';
    slots = pages.map((_, index) => ({ index, ratio: 0, el: h('div', { class: 'manga-page', dataset: { page: index } }) }));
    for (const slot of slots) slot.el.style.setProperty('--shape', String(1 / shape));
    const next = near(1);
    const end = h('div', { class: 'manga-end' }, h('p', {}, `${chapter.name || ''} 끝`), next ? h('button', { type: 'button', class: 'primary', onclick: () => step(1) }, `다음 · ${next.name}`) : h('p', { class: 'reader-note' }, '마지막 회차예요.'), h('button', { type: 'button', class: 'ghost', onclick: () => root.close() }, '작품으로'));
    if (strip()) {
      const roll = h('div', { class: 'manga-roll' }, ...slots.map(s => s.el), end);
      stage.replaceChildren(roll);
      stage.classList.toggle('gaps', saved('mangaGap', '') === '1');
      stage.scrollTop = slots[at].el.offsetTop;
    } else {
      stage.replaceChildren(...slots.map(s => s.el), end);
      endSlide = end;
      place();
    }
    around();
    paint();
  };
  let endSlide = null;
  const warmNext = () => {
    if (!slots.length || !ctx) return;
    const next = near(1);
    if (!next || prefetched.has(next.url)) return;
    const remaining = slots.length - 1 - at;
    if (remaining > 5 && (at + 1) / slots.length < 0.7) return;
    const work = ctx.work, url = next.url;
    prefetched.set(url, api.readPages(work, url).catch(() => { prefetched.delete(url); return null; }));
  };
  const around = () => {
    const low = Math.max(0, at - behind()), high = Math.min(slots.length - 1, at + ahead());
    for (const slot of slots) if (slot.index < low || slot.index > high) { slot.drop?.(); slot.drop = null; }
    for (let i = low; i <= high; i++) if (!slots[i].drop) fetchPage(slots[i]);
    warmNext();
  };
  const fetchPage = slot => {
    const img = h('img', { alt: `${slot.index + 1}쪽`, draggable: false, decoding: 'async' });
    slot.el.classList.add('waiting');
    slot.el.replaceChildren(img);
    const mine = asked;
    let drop = null; // a picture kept by the browser may be there at once, before loadPicture() answers
    const release = () => { drop?.(); slot.el.classList.remove('waiting'); slot.el.replaceChildren(); };
    slot.drop = release;
    drop = loadPicture(img, pages[slot.index], {
      // What is being read first, then on ahead, then back.
      rank: () => { const far = slot.index - at; return far >= 0 ? far : -far * 2 + .5; },
      done: ok => {
        if (mine !== asked || slot.drop !== release) return;
        if (!ok) return failed(slot);
        slot.el.classList.remove('waiting');
        shape = clamp(img.naturalHeight / img.naturalWidth, .2, 20);
        if (!slot.ratio) { slot.ratio = shape; slot.el.style.setProperty('--shape', String(1 / shape)); }
        if (slot.index > at && slot.index <= at + 3) img.decode?.().catch(() => { });
      },
    });
  };
  /** A picture's address is forgotten after a while: the pages are asked for again, once in ten seconds at most. */
  const failed = async slot => {
    slot.el.classList.remove('waiting');
    const again = () => { slot.drop?.(); slot.drop = null; fetchPage(slot); };
    if (Date.now() - refreshed > 10000) {
      refreshed = Date.now();
      const mine = asked;
      try {
        const answer = await api.readPages(ctx.work, chapter.url);
        if (mine !== asked) return;
        if (answer.pages?.length === pages.length) pages = answer.pages;
        return again();
      } catch { if (mine !== asked) return; }
    }
    slot.el.replaceChildren(h('div', { class: 'manga-failed' }, h('p', {}, `${slot.index + 1}쪽을 불러오지 못했어요.`), h('button', { type: 'button', class: 'ghost', onclick: event => { event.stopPropagation(); refreshed = 0; again(); } }, '다시 시도')));
  };

  // ---- where it is -------------------------------------------------------------------------------------------------
  const paint = () => {
    slider.value = String(Math.min(at, slots.length - 1));
    slider.style.setProperty('--at', `${slots.length > 1 ? at / (slots.length - 1) * 100 : 100}%`);
    count.textContent = `${Math.min(at + 1, slots.length)} / ${slots.length}`;
  };
  const touchProgress = () => { clearTimeout(saving); saving = setTimeout(flush, 900); };
  const flush = () => {
    clearTimeout(saving);
    saving = 0;
    if (!chapter || !slots.length) return;
    const page = Math.min(at, slots.length - 1), done = ended || page >= slots.length - 1;
    ctx.onProgress(chapter, { page, total: slots.length, percent: Math.round((page + 1) / slots.length * 100), done });
  };
  const seen = (index, over = false) => {
    if (over) ended = true;
    if (index === at) return;
    at = index;
    around();
    paint();
    touchProgress();
  };
  let frame = 0;
  stage.addEventListener('scroll', () => {
    if (!strip() || frame || !slots.length) return;
    frame = requestAnimationFrame(() => {
      frame = 0;
      if (!slots.length || !strip()) return;
      const middle = stage.scrollTop + stage.clientHeight / 2;
      let low = 0, high = slots.length - 1;
      while (low < high) { const mid = (low + high + 1) >> 1; if (slots[mid].el.offsetTop <= middle) low = mid; else high = mid - 1; }
      seen(low, stage.scrollTop + stage.clientHeight >= stage.scrollHeight - 40);
    });
  }, { passive: true });
  slider.addEventListener('input', () => { count.textContent = `${Number(slider.value) + 1} / ${slots.length}`; });
  slider.addEventListener('change', () => go(Number(slider.value)));
  const go = index => {
    index = clamp(index, 0, slots.length - 1);
    if (strip()) { stage.scrollTop = slots[index].el.offsetTop; seen(index); } else { resetZoom(); overEnd = false; seen(index); place(); }
  };

  // ---- one page at a time ------------------------------------------------------------------------------------------
  const sign = () => (mode === 'rtl' ? -1 : 1);
  /** Puts the pages beside each other, `drag` pixels off; the end's card is one more page. */
  const place = (drag = 0, moving = false) => {
    if (strip()) return;
    const width = stage.clientWidth, here = overEnd ? slots.length : at;
    [...slots.map(s => s.el), endSlide].forEach((el, index) => {
      const far = index - here;
      el.hidden = Math.abs(far) > 1;
      el.style.transition = moving ? 'none' : '';
      el.style.transform = `translateX(${far * sign() * width + drag}px)`;
    });
  };
  let overEnd = false;
  const turn = by => {
    resetZoom();
    if (by > 0 && overEnd) return step(1);
    if (by > 0 && at >= slots.length - 1) { overEnd = true; ended = true; touchProgress(); return place(); }
    if (by < 0 && overEnd) { overEnd = false; return place(); }
    if (by < 0 && at === 0) return near(-1) ? step(-1) : place();
    seen(at + by);
    place();
  };

  // ---- fingers -----------------------------------------------------------------------------------------------------
  const target = () => (strip() ? stage.querySelector('.manga-roll') : slots[at]?.el.querySelector('img'));
  const resetZoom = () => { zoom = 1; panX = panY = 0; stage.classList.remove('zoomed'); const el = target(); if (el) { el.style.transform = ''; el.style.width = ''; } };
  /** The strip grows in width (its own scrolling then moves over it); a page is scaled in place. */
  const zoomTo = (value, x, y) => {
    const next = clamp(value, 1, MAX_ZOOM), el = target();
    if (!el) return;
    if (strip()) {
      const left = (stage.scrollLeft + x) / zoom, up = (stage.scrollTop + y) / zoom;
      zoom = next;
      el.style.width = zoom === 1 ? '' : `${zoom * 100}%`;
      stage.scrollLeft = left * zoom - x;
      stage.scrollTop = up * zoom - y;
    } else {
      const cx = x - stage.clientWidth / 2, cy = y - stage.clientHeight / 2;
      panX = cx - (cx - panX) * next / zoom;
      panY = cy - (cy - panY) * next / zoom;
      zoom = next;
      pan(0, 0);
    }
    stage.classList.toggle('zoomed', zoom > 1);
  };
  const pan = (dx, dy) => {
    const el = target();
    if (!el) return;
    const wide = Math.max(0, (el.clientWidth * zoom - stage.clientWidth) / 2), tall = Math.max(0, (el.clientHeight * zoom - stage.clientHeight) / 2);
    panX = clamp(panX + dx, -wide, wide);
    panY = clamp(panY + dy, -tall, tall);
    el.style.transform = zoom === 1 ? '' : `translate(${panX}px,${panY}px) scale(${zoom})`;
  };
  const fingers = new Map();
  let start = null, pinch = null, lastTap = null, tapTimer = 0;
  const spot = event => { const box = stage.getBoundingClientRect(); return { x: event.clientX - box.left, y: event.clientY - box.top }; };
  stage.addEventListener('pointerdown', event => {
    if (event.target.closest('button') || event.button) return;
    fingers.set(event.pointerId, spot(event));
    if (fingers.size === 1) start = { ...spot(event), time: Date.now(), moved: false, scroll: stage.scrollTop };
    if (fingers.size === 2) { const [a, b] = [...fingers.values()]; pinch = { far: Math.hypot(a.x - b.x, a.y - b.y) || 1, zoom }; if (start) start.moved = true; if (!strip()) place(); }
    if (!strip()) try { stage.setPointerCapture(event.pointerId); } catch { }
  });
  stage.addEventListener('pointermove', event => {
    const old = fingers.get(event.pointerId);
    if (!old) return;
    const now = spot(event);
    fingers.set(event.pointerId, now);
    if (pinch && fingers.size === 2) {
      if (strip()) return; // the touch events below, which can hold the page's own scrolling
      const [a, b] = [...fingers.values()];
      zoomTo(pinch.zoom * Math.hypot(a.x - b.x, a.y - b.y) / pinch.far, (a.x + b.x) / 2, (a.y + b.y) / 2);
    } else if (start) {
      if (Math.hypot(now.x - start.x, now.y - start.y) > 10) start.moved = true;
      if (strip() || !start.moved) return;
      if (zoom > 1) pan(now.x - old.x, now.y - old.y); else place(now.x - start.x, true);
    }
  });
  const lift = event => {
    if (!fingers.delete(event.pointerId)) return;
    if (pinch) { if (fingers.size < 2) pinch = null; if (!fingers.size) start = null; return; }
    if (!start) return;
    const now = spot(event), from = start, dx = now.x - from.x;
    start = null;
    if (event.type === 'pointercancel') { if (!strip() && zoom === 1) place(); return; }
    if (from.moved) {
      if (strip() || zoom > 1) return;
      if (Math.abs(dx) > stage.clientWidth * .18 || (Math.abs(dx) > 30 && Date.now() - from.time < 260)) turn(dx * sign() < 0 ? 1 : -1); else place();
      return;
    }
    if (Date.now() - from.time > 500 || Math.abs(stage.scrollTop - from.scroll) > 4) return;
    // The sides turn the page at once, however fast they are tapped; a double tap in the middle zooms.
    const third = stage.clientWidth / 3;
    if (zoom === 1 && (now.x < third || now.x > third * 2)) { lastTap = null; return tap(now); }
    if (lastTap && Date.now() - lastTap.time < 280 && Math.hypot(lastTap.x - now.x, lastTap.y - now.y) < 40) {
      clearTimeout(tapTimer);
      lastTap = null;
      return zoomTo(zoom > 1 ? 1 : 2.2, now.x, now.y);
    }
    lastTap = { ...now, time: Date.now() };
    clearTimeout(tapTimer);
    tapTimer = setTimeout(() => tap(now), 285);
  };
  stage.addEventListener('pointerup', lift);
  stage.addEventListener('pointercancel', lift);
  stage.addEventListener('touchmove', event => {
    if (event.touches.length !== 2 || !strip()) return;
    event.preventDefault();
    const [a, b] = event.touches, box = stage.getBoundingClientRect(), far = Math.hypot(a.clientX - b.clientX, a.clientY - b.clientY);
    pinch ||= { far, zoom };
    zoomTo(pinch.zoom * far / pinch.far, (a.clientX + b.clientX) / 2 - box.left, (a.clientY + b.clientY) / 2 - box.top);
  }, { passive: false });
  stage.addEventListener('touchend', event => { if (event.touches.length < 2 && strip()) pinch = null; });
  const tap = ({ x }) => {
    if (!root.open || !slots.length) return;
    const third = stage.clientWidth / 3;
    if (!sheet.hidden) return void (sheet.hidden = true);
    if (zoom > 1 || (x > third && x < third * 2)) return bars(!root.classList.contains('bars'));
    const forward = (x > third * 2) === (mode !== 'rtl');
    if (strip()) stage.scrollBy({ top: (forward ? 1 : -1) * stage.clientHeight * .85, behavior: 'smooth' }); else turn(forward ? 1 : -1);
  };
  root.addEventListener('keydown', event => {
    if (event.target === slider || !slots.length) return;
    const by = { ArrowRight: mode === 'rtl' ? -1 : 1, ArrowLeft: mode === 'rtl' ? 1 : -1, PageDown: 1, PageUp: -1, ' ': 1 }[event.key];
    if (!by || event.target.closest('button')) return;
    event.preventDefault();
    if (strip()) stage.scrollBy({ top: by * stage.clientHeight * .85, behavior: 'smooth' }); else turn(by);
  });

  // ---- settings ----------------------------------------------------------------------------------------------------
  const paintSheet = () => {
    const change = () => { flush(); build(Math.min(at, slots.length - 1)); paintSheet(); };
    sheet.replaceChildren(h('b', {}, '보기 방식'), h('div', { class: 'reader-choices', role: 'radiogroup', ariaLabel: '보기 방식' }, ...MODES.map(([value, name, note]) => h('button', { type: 'button', role: 'radio', ariaChecked: String(mode === value), class: mode === value ? 'selected' : '', onclick: () => {
      mode = value;
      save('mangaMode', value);
      save(`mangaMode:${ctx.id}`, value);
      if (slots.length) change(); else paintSheet();
    } }, name, h('small', {}, note)))),
    strip() ? h('label', { class: 'reader-check' }, '쪽 사이 띄우기', h('input', { type: 'checkbox', checked: saved('mangaGap', '') === '1', onchange: event => { save('mangaGap', event.target.checked ? '1' : ''); if (slots.length) change(); } })) : '');
  };

  addEventListener('resize', () => { if (!root.open || !slots.length) return; if (strip()) { const el = slots[at].el; requestAnimationFrame(() => { stage.scrollTop = el.offsetTop; }); } else place(); });
  document.addEventListener('visibilitychange', () => { if (document.hidden && root.open) flush(); });
  root.addEventListener('close', () => {
    asked++;
    flush();
    clearTimeout(tapTimer);
    clear();
    prefetched.clear();
    stage.replaceChildren();
    sheet.hidden = true;
    fingers.clear();
    window.lilac.setReader?.(false);
    window.lilac.setKeepScreenOn?.(false);
    const done = ctx?.onClose;
    ctx = chapter = null;
    done?.();
  });
  window.LilacMangaReader = { open };
})();
