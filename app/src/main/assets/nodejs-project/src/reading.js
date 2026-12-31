// 만화·소설: the 애니 | 만화 | 소설 switch and what the tab bar's 홈·전체·검색·보관함 show while one of the last two is on
// (#readView), a work's page (#readDetail) and 설정 > 확장. The readers are reader-manga.js and reader-novel.js; everything
// asked here is answered by rust/src/read and rust/src/ext (window.lilac.read*, ext*).
(() => {
  'use strict';
  const api = window.lilac;
  if (!api?.readLibrary) return;
  const h = (tag, props = {}, ...children) => {
    const node = document.createElement(tag);
    for (const [name, value] of Object.entries(props)) {
      if (value === undefined || value === null) continue;
      if (name === 'class') node.className = value;
      else if (name === 'dataset') Object.assign(node.dataset, value);
      else if (name.startsWith('on')) node[name] = value;
      else if (name in node && name !== 'list') node[name] = value;
      else node.setAttribute(name, value);
    }
    node.append(...children.flat().filter(child => child !== null && child !== undefined && child !== false));
    return node;
  };
  const icon = path => { const span = h('i', { class: 'read-icon', ariaHidden: 'true' }); span.innerHTML = `<svg viewBox="0 0 24 24"><path d="${path}"/></svg>`; return span; };
  const message = error => String(error?.message || error || '알 수 없는 오류').replace(/^Error:\s*/, '');
  const NAMES = { manga: '만화', novel: '소설' };
  const STATUS = { ongoing: '연재 중', completed: '완결', hiatus: '휴재', canceled: '연재 중단' };

  // ---- toast and errors: a dialog covers the page's own toast ------------------------------------------------------
  const notify = text => {
    const open = [...document.querySelectorAll('dialog[open]')].pop();
    if (!open) return toast(text);
    open.querySelector(':scope > .read-toast')?.remove();
    const el = h('div', { class: 'read-toast', role: 'status' }, text);
    open.append(el);
    setTimeout(() => el.remove(), 2600);
  };
  /** What went wrong, with a way on: again, or the site's own check in a window (never passed for the person). */
  const errorBox = (error, retry) => {
    const text = message(error), challenge = text.match(/CLOUDFLARE_CHALLENGE\s+(\S+)/);
    const box = h('div', { class: 'read-error', role: 'alert' }, h('p', {}, challenge ? '이 사이트가 사람인지 확인하고 있어요. 브라우저 창에서 직접 확인하면 이어서 볼 수 있어요.' : text));
    const row = h('div', { class: 'read-error-actions' });
    if (challenge) row.append(h('button', { type: 'button', class: 'primary', onclick: async event => {
      event.target.disabled = true;
      try {
        const answer = await api.extVerify(challenge[1]);
        if (!answer?.ok) notify('확인을 마치지 못했어요. 그래도 다시 시도해 볼게요.');
        retry?.();
      } catch (e) { notify(message(e)); event.target.disabled = false; }
    } }, '브라우저에서 인증'));
    if (retry) row.append(h('button', { type: 'button', class: 'ghost', onclick: () => retry() }, '다시 시도'));
    box.append(row);
    return box;
  };

  // ---- pictures ----------------------------------------------------------------------------------------------------
  // The app's server has six connections to this page in all: pictures take four at most (leaving SSE and IPC free).
  const queue = [];
  let busy = 0;
  const pump = () => {
    while (busy < 4 && queue.length) {
      let best = 0;
      for (let i = 1; i < queue.length; i++) if (queue[i].rank() < queue[best].rank()) best = i;
      const job = queue.splice(best, 1)[0];
      if (job.dropped) continue;
      busy++;
      job.started = true;
      const { img } = job;
      const end = ok => {
        if (job.ended) return;
        job.ended = true;
        busy--;
        img.removeEventListener('load', job.onload);
        img.removeEventListener('error', job.onerror);
        if (!job.dropped) job.done?.(ok);
        pump();
      };
      job.end = end;
      job.onload = () => end(true);
      job.onerror = () => end(false);
      img.addEventListener('load', job.onload);
      img.addEventListener('error', job.onerror);
      img.src = job.src;
      if (img.complete && img.naturalWidth) end(true);
    }
  };
  /** Loads `src` into `img` when it is its turn (the lowest `rank` first); the function given back lets go of it. */
  const loadPicture = (img, src, { rank = () => 1000, done } = {}) => {
    const job = { img, src, rank, done };
    queue.push(job);
    pump();
    return () => {
      if (job.dropped) return;
      job.dropped = true;
      const at = queue.indexOf(job);
      if (at >= 0) queue.splice(at, 1);
      if (job.started) { img.removeAttribute('src'); job.end?.(false); }
    };
  };
  const covers = new IntersectionObserver(entries => {
    for (const entry of entries) {
      if (!entry.isIntersecting) continue;
      covers.unobserve(entry.target);
      const img = entry.target;
      loadPicture(img, img.dataset.cover, { done: ok => { if (ok) img.classList.add('shown'); else img.remove(); } });
    }
  }, { rootMargin: '300px' });
  const cover = (src, title) => {
    const box = h('div', { class: 'read-cover' }, h('span', { ariaHidden: 'true' }, title || ''));
    if (src) {
      const img = h('img', { alt: '', draggable: false, decoding: 'async', dataset: { cover: src } });
      box.append(img);
      covers.observe(img);
    }
    return box;
  };

  // ---- state -------------------------------------------------------------------------------------------------------
  let media = 'anime', page = 'home', installed = [], shownFor = '';
  const asked = {};
  const saved = name => { try { return localStorage.getItem(name) || ''; } catch { return ''; } };
  const save = (name, value) => { try { localStorage.setItem(name, value); } catch { } };
  /** A newer request of the same kind makes an older one's answer nobody's. */
  const turn = name => { const mine = (asked[name] = (asked[name] || 0) + 1); return () => asked[name] === mine; };
  const sources = () => installed.filter(e => e.media === media && e.enabled !== false);
  const refOf = work => ({ ext: work.ext, url: work.url, title: work.title, coverUrl: work.coverUrl || '', media: work.media || media, author: work.author || '' });
  const loadInstalled = async () => { try { installed = await api.extInstalled() || []; } catch { } return installed; };

  const view = document.getElementById('readView'), body = h('div', { class: 'read-body' });
  view.append(body);

  // ---- 애니 | 만화 | 소설 (홈 탭을 길게 눌러 전환) ------------------------------------------------------------------
  const MEDIA_MODES = [
    { value: 'anime', name: '애니', desc: '애니메이션 · 방영작 · 시청 기록', path: 'M4 5h16a1 1 0 0 1 1 1v10a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1V6a1 1 0 0 1 1-1Zm6 3.5 5 2.5-5 2.5v-5ZM8 20h8' },
    { value: 'manga', name: '만화', desc: '만화 · 웹툰 · CBZ/CBR', path: 'M4 5.5A1.5 1.5 0 0 1 5.5 4H11v16H5.5A1.5 1.5 0 0 1 4 18.5v-13ZM13 4h5.5A1.5 1.5 0 0 1 20 5.5v13a1.5 1.5 0 0 1-1.5 1.5H13V4Z' },
    { value: 'novel', name: '소설', desc: '웹소설 · 라이트노벨 · EPUB/TXT', path: 'M4 5.5A2.5 2.5 0 0 1 6.5 3H20v17H6.5A2.5 2.5 0 0 0 4 22V5.5ZM4 19.5A2.5 2.5 0 0 1 6.5 17H20M8 8h8M8 12h6' },
  ];
  const MEDIA_LABELS = { anime: '애니', manga: '만화', novel: '소설' };
  const topSearch = document.getElementById('globalSearch'), searchHint = topSearch?.placeholder;
  const homeNav = document.querySelector('.sidebar .nav[data-view="home"]');
  // A wide screen's search box is above every page: it searches the kind that is on.
  topSearch?.addEventListener('keydown', event => {
    if (event.key !== 'Enter' || event.isComposing || media === 'anime' || !topSearch.value.trim()) return;
    event.stopImmediatePropagation();
    save(`readQuery:${media}`, topSearch.value.trim());
    shownFor = '';
    route('search').then(() => body.querySelector('.read-search button')?.click());
  }, true);

  let pickerDialog = null, pickerOpenedAt = 0;
  const syncMediaUI = () => {
    document.body.dataset.media = media;
    if (topSearch) topSearch.placeholder = NAMES[media] ? `${NAMES[media]} 제목을 검색해 보세요` : searchHint;
    if (homeNav) {
      const label = `홈 · ${MEDIA_LABELS[media] || '애니'} (길게 눌러 전환)`;
      homeNav.title = label;
      homeNav.setAttribute('aria-label', label);
    }
    if (pickerDialog) {
      pickerDialog.querySelectorAll('.media-picker-option').forEach(btn => {
        const on = btn.dataset.media === media;
        btn.classList.toggle('selected', on);
        btn.setAttribute('aria-checked', String(on));
      });
    }
  };
  const choose = value => {
    const activeId = document.querySelector('.view.active')?.id || 'homeView';
    const from = activeId === 'readView' ? page : activeId.replace(/View$/, '');
    const same = media === value;
    media = value;
    save('mediaKind', value);
    syncMediaUI();
    const to = ['home', 'all', 'search', 'library'].includes(from) ? from : 'home';
    if (same && ((value === 'anime' && activeId === `${to}View`) || (value !== 'anime' && activeId === 'readView' && page === to))) return;
    if (value === 'anime') switchView(to); else route(to);
  };
  const openMediaPicker = () => {
    if (!pickerDialog) {
      pickerDialog = h('dialog', { class: 'media-picker-dialog', ariaLabel: '콘텐츠 전환' },
        h('div', { class: 'media-picker-head' },
          h('h2', {}, '콘텐츠 전환'),
          h('button', { type: 'button', class: 'media-picker-close', ariaLabel: '닫기', onclick: () => pickerDialog.close() }, icon('M6 6l12 12M18 6 6 18'))),
        h('div', { class: 'media-picker-list', role: 'radiogroup', ariaLabel: '콘텐츠 종류' },
          ...MEDIA_MODES.map(item => h('button', {
            type: 'button',
            role: 'radio',
            class: 'media-picker-option', ariaDescription: item.desc,
            dataset: { media: item.value },
            onclick: () => { pickerDialog.close(); choose(item.value); },
          },
            h('span', { class: 'media-picker-icon', ariaHidden: 'true' }, icon(item.path)),
            h('b', {}, item.name),
            h('span', { class: 'media-picker-check', ariaHidden: 'true' }, icon('m5 12 5 5 9-9'))))),
        h('p', { class: 'media-picker-hint' }, '홈 탭을 길게 눌러 콘텐츠를 전환할 수 있어요.'));
      pickerDialog.addEventListener('click', event => {
        if (event.target === pickerDialog && performance.now() - pickerOpenedAt > 350) pickerDialog.close();
      });
      document.body.append(pickerDialog);
    }
    syncMediaUI();
    if (!pickerDialog.open) {
      pickerOpenedAt = performance.now();
      pickerDialog.showModal();
      pickerDialog.querySelector('.media-picker-option.selected')?.focus({ preventScroll: true });
    }
  };
  window.addEventListener('lilac-home-longpress', openMediaPicker);
  // Desktop / non-Android fallback: long-press or right-click on 홈 opens the same picker.
  if (homeNav && !document.documentElement.classList.contains('android')) {
    let holdTimer = 0, startX = 0, startY = 0, swallowNextClick = false;
    const cancelHold = () => { if (holdTimer) { clearTimeout(holdTimer); holdTimer = 0; } };
    homeNav.addEventListener('contextmenu', event => { event.preventDefault(); openMediaPicker(); });
    homeNav.addEventListener('pointerdown', event => {
      if (event.button > 0 || !event.isPrimary) return;
      swallowNextClick = false;
      startX = event.clientX; startY = event.clientY;
      cancelHold();
      holdTimer = setTimeout(() => { holdTimer = 0; swallowNextClick = true; openMediaPicker(); }, 420);
    });
    homeNav.addEventListener('pointermove', event => {
      if (holdTimer && Math.hypot(event.clientX - startX, event.clientY - startY) >= 10) cancelHold();
    });
    homeNav.addEventListener('pointerup', cancelHold);
    homeNav.addEventListener('pointercancel', cancelHold);
    homeNav.addEventListener('pointerleave', cancelHold);
    homeNav.addEventListener('click', event => {
      if (!swallowNextClick) return;
      swallowNextClick = false;
      event.stopImmediatePropagation();
      event.preventDefault();
    }, true);
  }

  const route = async name => {
    const wasRead = view.classList.contains('active');
    const again = wasRead && page === name && shownFor === media;
    page = name;
    switchView('read');
    document.querySelectorAll('.nav').forEach(nav => nav.classList.toggle('active', nav.dataset.view === name));
    if (again && name !== 'library' && name !== 'home') return;
    if (wasRead && !again) { const main = document.querySelector('main'); if (main) main.scrollTop = 0; }
    shownFor = media;
    const mine = turn('route');
    if (!body.childElementCount) body.append(h('p', { class: 'read-note' }, '불러오는 중…'));
    await loadInstalled();
    if (!mine()) return;
    ({ home: showHome, all: showBrowse, search: showSearch, library: showLibrary })[name]();
  };
  // The tab bar asks for this kind's pages while it is on. (Capture: before app.js' own handler.)
  document.querySelector('.sidebar nav').addEventListener('click', event => {
    const nav = event.target.closest('.nav');
    if (!nav || media === 'anime' || nav.dataset.view === 'settings') return;
    event.stopPropagation();
    route(nav.dataset.view);
  }, true);

  // ---- cards -------------------------------------------------------------------------------------------------------
  const card = (work, note) => h('button', { type: 'button', class: 'read-card', onclick: () => openDetail(work) },
    cover(work.cover, work.title), h('b', {}, work.title || '제목 없음'), note ? h('small', {}, note) : null,
    work.favorite ? h('i', { class: 'read-badge', ariaLabel: '찜한 작품' }, '♥') : null);
  const rail = (title, ...actions) => {
    const list = h('div', { class: 'read-rail' });
    return { list, section: h('section', { class: 'read-section' }, h('div', { class: 'read-section-head' }, h('h2', {}, title), ...actions), list) };
  };
  const skeletons = count => Array.from({ length: count }, () => h('div', { class: 'read-card read-skeleton', ariaHidden: 'true' }, h('div', { class: 'read-cover' }), h('b', {}, ' ')));
  const place = work => {
    const last = work.last, at = work.lastProgress || {};
    if (!last) return '';
    const where = at.done ? '다 읽음' : work.media === 'novel' ? `${Math.round(at.percent || 0)}%` : at.total ? `${(at.page || 0) + 1}/${at.total}쪽` : '';
    return [last.name, where].filter(Boolean).join(' · ');
  };
  const importButton = () => h('button', { type: 'button', class: 'ghost', onclick: importFile }, media === 'novel' ? 'EPUB·TXT 열기' : 'CBZ·CBR·CB7 열기');
  const importFile = async event => {
    const button = event?.currentTarget;
    if (button) button.disabled = true;
    try {
      const work = await api.readImport();
      if (!work) return;
      notify(`${work.title} 파일을 추가했어요.`);
      if (work.media !== media) { media = work.media; save('mediaKind', media); syncMediaUI(); }
      if (view.classList.contains('active')) route(page);
      openDetail(work);
    } catch (error) { notify(message(error)); } finally { if (button) button.disabled = false; }
  };
  const empty = () => h('div', { class: 'read-empty' },
    h('h2', {}, `${NAMES[media]}를 읽을 준비를 해 볼까요?`.replace('소설를', '소설을')),
    h('p', {}, media === 'novel' ? '가지고 있는 EPUB·TXT 파일을 열거나, 확장 저장소를 추가해 온라인 소스를 쓸 수 있어요.' : '가지고 있는 CBZ·CBR·CB7 파일을 열거나, 확장 저장소를 추가해 온라인 소스를 쓸 수 있어요.'),
    h('div', { class: 'read-error-actions' }, importButton(), h('button', { type: 'button', class: 'primary', onclick: openExtensions }, '확장 설정')));
  const openExtensions = () => {
    document.querySelectorAll('dialog[open]').forEach(d => d.close());
    if (NAMES[media]) find.media = media;
    switchView('settings');
    window.showSettingsPane?.('extensions');
    showExtensions();
  };

  // ---- 홈 -----------------------------------------------------------------------------------------------------------
  const nearby = new IntersectionObserver(entries => {
    for (const entry of entries) if (entry.isIntersecting) { nearby.unobserve(entry.target); entry.target.load?.(); }
  }, { rootMargin: '400px' });
  const showHome = async () => {
    const kind = media, mine = turn('page');
    const [history, library] = await Promise.all([api.readHistory().catch(() => []), api.readLibrary().catch(() => [])]);
    if (!mine() || media !== kind) return;
    const parts = [], read = history.filter(w => w.media === kind && w.last), own = library.filter(w => w.media === kind);
    if (read.length) {
      const { section, list } = rail('이어서 읽기');
      list.append(...read.slice(0, 20).map(work => card(work, place(work))));
      parts.push(section);
    }
    if (own.length) {
      const { section, list } = rail(`${NAMES[kind]} 보관함`, h('button', { type: 'button', class: 'text-btn', onclick: () => route('library') }, '전체 보기 →'));
      list.append(...own.slice(0, 20).map(work => card(work, work.source)));
      parts.push(section);
    }
    for (const source of sources()) {
      const { section, list } = rail(source.name, h('button', { type: 'button', class: 'text-btn', onclick: () => { save(`readSource:${kind}`, source.id); shownFor = ''; route('all'); } }, '더 보기 →'));
      list.append(...skeletons(6));
      section.load = async () => {
        try {
          const found = await api.readPopular(source.id, 1);
          if (!mine()) return;
          list.replaceChildren(...found.items.slice(0, 24).map(work => card({ ...work, media: kind })));
          if (!found.items.length) list.replaceChildren(h('p', { class: 'read-note' }, '보여 줄 작품이 없어요.'));
        } catch (error) { if (mine()) list.replaceChildren(errorBox(error, () => { list.replaceChildren(...skeletons(6)); section.load(); })); }
      };
      parts.push(section);
      nearby.observe(section);
    }
    if (!sources().length) parts.push(empty()); else parts.push(h('div', { class: 'read-foot' }, importButton()));
    body.replaceChildren(h('div', { class: 'page-head' }, h('h1', {}, NAMES[kind])), ...parts);
  };

  // ---- a source's filters: both kinds of extension, as one form ----------------------------------------------------
  /** Mangayomi: a list whose items keep their own `state`; LNReader: {key: {type, label, value, options}}. */
  const filterForm = (given, change) => {
    const form = h('div', { class: 'read-filters' });
    const select = (label, options, index, set) => h('label', {}, label, h('select', { onchange: event => { set(event.target.selectedIndex); change(); } }, ...options.map((name, i) => h('option', { selected: i === index }, name))));
    const check = (label, on, set, three) => {
      // Three states: off, on, left out.
      const states = three ? [0, 1, 2] : [false, true];
      let at = Math.max(0, states.indexOf(on));
      const button = h('button', { type: 'button', class: 'read-tag', ariaPressed: String(Boolean(at)) }, label);
      const paint = () => { button.dataset.state = at === 2 ? 'out' : at ? 'in' : ''; button.setAttribute('aria-pressed', String(Boolean(at))); };
      button.onclick = () => { at = (at + 1) % states.length; set(states[at]); paint(); change(); };
      paint();
      return button;
    };
    const input = (label, value, set) => h('label', {}, label, h('input', { type: 'text', value: value || '', onchange: event => { set(event.target.value); change(); } }));
    const group = (label, items) => h('details', {}, h('summary', {}, label), h('div', { class: 'read-tags' }, ...items));
    if (Array.isArray(given)) {
      const one = f => {
        const type = f.type_name || f.type;
        if (/Header/i.test(type)) return h('b', {}, f.name);
        if (/Separator/i.test(type)) return h('hr');
        if (/^SelectFilter/i.test(type)) return select(f.name, f.values.map(v => v.name), Number(f.state) || 0, i => { f.state = i; });
        if (/^SortFilter/i.test(type)) {
          f.state = f.state && typeof f.state === 'object' ? f.state : { index: 0, ascending: false };
          return h('div', { class: 'read-sort' }, select(f.name, f.values.map(v => v.name), f.state.index || 0, i => { f.state.index = i; }), check('오름차순', Boolean(f.state.ascending), v => { f.state.ascending = v; }));
        }
        if (/^TextFilter/i.test(type)) return input(f.name, typeof f.state === 'string' ? f.state : '', v => { f.state = v; });
        if (/^GroupFilter/i.test(type)) return group(f.name, (f.state || []).map(one));
        if (/^TriState/i.test(type)) return check(f.name, Number(f.state) || 0, v => { f.state = v; }, true);
        if (/^CheckBox/i.test(type)) return check(f.name, Boolean(f.state), v => { f.state = v; });
        return null;
      };
      form.append(...given.map(one).filter(Boolean));
    } else for (const f of Object.values(given || {})) {
      const options = f.options || [];
      if (f.type === 'Picker') form.append(select(f.label, options.map(o => o.label), Math.max(0, options.findIndex(o => o.value === f.value)), i => { f.value = options[i].value; }));
      else if (f.type === 'Switch') form.append(check(f.label, Boolean(f.value), v => { f.value = v; }));
      else if (f.type === 'Text') form.append(input(f.label, f.value, v => { f.value = v; }));
      else if (f.type === 'Checkbox') { f.value = Array.isArray(f.value) ? f.value : []; form.append(group(f.label, options.map(o => check(o.label, f.value.includes(o.value), on => { f.value = f.value.filter(v => v !== o.value); if (on) f.value.push(o.value); })))); }
      else if (f.type === 'XCheckbox') {
        f.value = { include: f.value?.include || [], exclude: f.value?.exclude || [] };
        form.append(group(f.label, options.map(o => check(o.label, f.value.include.includes(o.value) ? 1 : f.value.exclude.includes(o.value) ? 2 : 0, state => {
          for (const side of ['include', 'exclude']) f.value[side] = f.value[side].filter(v => v !== o.value);
          if (state) f.value[state === 1 ? 'include' : 'exclude'].push(o.value);
        }, true))));
      }
    }
    return form;
  };

  // ---- 전체: one source's works --------------------------------------------------------------------------------------
  const sourceSelect = (id, change) => h('select', { ariaLabel: '소스', class: 'read-source', onchange: event => change(event.target.value) }, ...sources().map(s => h('option', { value: s.id, selected: s.id === id }, `${s.name}${s.lang ? ` (${s.lang})` : ''}`)));
  const showBrowse = () => {
    const kind = media;
    turn('page');
    if (!sources().length) return void body.replaceChildren(h('div', { class: 'page-head' }, h('h1', {}, `전체 ${NAMES[kind]}`)), empty());
    const kept = saved(`readSource:${kind}`), source = sources().find(s => s.id === kept) || sources()[0];
    let tabKind = 'popular', number = 0, filters = null, query = '', loading = false;
    const grid = h('div', { class: 'read-grid' }), status = h('div', { class: 'read-status' }), more = h('button', { type: 'button', class: 'ghost load-more', hidden: true, onclick: () => load() }, '더 불러오기');
    const panel = h('div', { class: 'read-filter-panel', hidden: true });
    const load = async fresh => {
      if (loading && !fresh) return;
      const mine = turn('browse');
      loading = true;
      if (fresh) { number = 0; grid.replaceChildren(...skeletons(9)); more.hidden = true; }
      status.replaceChildren();
      more.disabled = true;
      try {
        const next = number + 1;
        const found = query || (tabKind === 'search') ? await api.readSearch(source.id, query, next, filters) : await (tabKind === 'latest' ? api.readLatest : api.readPopular)(source.id, next, tabKind === 'popular' ? filters : null);
        if (!mine()) return;
        number = next;
        if (fresh) grid.replaceChildren();
        const known = new Set([...grid.children].map(c => c.dataset.url));
        const items = found.items.filter(w => !known.has(w.url));
        for (const work of items) { const c = card({ ...work, media: kind }); c.dataset.url = work.url; grid.append(c); }
        more.hidden = !found.hasNext || !items.length;
        if (!grid.childElementCount) status.append(h('p', { class: 'read-note' }, '조건에 맞는 작품이 없어요.'));
      } catch (error) {
        if (!mine()) return;
        if (fresh) grid.replaceChildren();
        status.append(errorBox(error, () => load(fresh)));
      } finally { if (mine()) { loading = false; more.disabled = false; } }
    };
    const chips = h('div', { class: 'sort-chips', role: 'radiogroup', ariaLabel: '정렬' });
    const chip = (value, name) => h('button', { type: 'button', role: 'radio', class: tabKind === value ? 'selected' : '', ariaChecked: String(tabKind === value), onclick: event => {
      tabKind = value; query = '';
      for (const b of chips.children) { const on = b === event.currentTarget; b.classList.toggle('selected', on); b.setAttribute('aria-checked', String(on)); }
      load(true);
    } }, name);
    chips.append(chip('popular', '인기'), chip('latest', '최신'));
    const filterButton = h('button', { type: 'button', class: 'ghost', hidden: true, ariaExpanded: 'false', onclick: () => { panel.hidden = !panel.hidden; filterButton.setAttribute('aria-expanded', String(!panel.hidden)); } }, '필터');
    const mine = turn('filters');
    api.readFilters(source.id).then(answer => {
      if (!mine()) return;
      if (!answer.latest) chips.children[1].hidden = true;
      const given = answer.filters, some = Array.isArray(given) ? given.length : Object.keys(given || {}).length;
      if (!some) return;
      filterButton.hidden = false;
      const fill = () => { const values = structuredClone(given); panel.replaceChildren(filterForm(values, () => { filters = values; }), h('div', { class: 'read-error-actions' }, h('button', { type: 'button', class: 'ghost', onclick: () => { filters = null; fill(); load(true); } }, '초기화'), h('button', { type: 'button', class: 'primary', onclick: () => { filters = values; if (tabKind === 'latest') chips.children[0].click(); else load(true); panel.hidden = true; filterButton.setAttribute('aria-expanded', 'false'); } }, '필터 적용'))); };
      fill();
    }).catch(() => { });
    body.replaceChildren(h('div', { class: 'page-head' }, h('h1', {}, `전체 ${NAMES[kind]}`)),
      h('div', { class: 'read-tools' }, sourceSelect(source.id, id => { save(`readSource:${kind}`, id); showBrowse(); }), chips, filterButton), panel, grid, status, more);
    load(true);
  };

  // ---- 검색: every source at once -----------------------------------------------------------------------------------
  const showSearch = () => {
    const kind = media;
    turn('page');
    const results = h('div');
    const input = h('input', { type: 'search', placeholder: `${NAMES[kind]} 제목 입력`, value: saved(`readQuery:${kind}`), ariaLabel: `${NAMES[kind]} 검색`, enterKeyHint: 'search' });
    const run = async () => {
      const query = input.value.trim(), mine = turn('search');
      if (!query) return;
      input.blur();
      save(`readQuery:${kind}`, query);
      const own = (await api.readLibrary().catch(() => [])).filter(w => w.media === kind && (w.title || '').toLowerCase().includes(query.toLowerCase()));
      if (!mine()) return;
      results.replaceChildren();
      if (own.length) { const { section, list } = rail(`${NAMES[kind]} 보관함`); list.append(...own.map(w => card(w, w.source))); results.append(section); }
      for (const source of sources()) {
        const { section, list } = rail(source.name);
        const search = async () => {
          list.replaceChildren(...skeletons(5));
          try {
            const found = await api.readSearch(source.id, query, 1);
            if (!mine()) return;
            list.replaceChildren(...found.items.slice(0, 40).map(work => card({ ...work, media: kind })));
            if (!found.items.length) { list.replaceChildren(h('p', { class: 'read-note' }, '검색 결과가 없어요.')); results.append(section); }
          } catch (error) { if (mine()) { list.replaceChildren(errorBox(error, search)); results.append(section); } }
        };
        results.append(section);
        search();
      }
    };
    input.addEventListener('keydown', event => { if (event.key === 'Enter' && !event.isComposing) run(); });
    body.replaceChildren(h('div', { class: 'page-head' }, h('h1', {}, `${NAMES[kind]} 검색`), h('p', {}, `설치한 ${NAMES[kind]} 확장을 한 번에 검색해요.`)),
      h('div', { class: 'read-search' }, input, h('button', { type: 'button', class: 'primary', onclick: run }, '검색')), results);
    if (!sources().length) results.append(empty());
  };

  // ---- 보관함 --------------------------------------------------------------------------------------------------------
  const DOWNLOAD_STATUS = { queued: '대기 중', downloading: '받는 중', done: '받음', error: '실패' };
  const size = bytes => bytes >= 1 << 30 ? `${(bytes / (1 << 30)).toFixed(1)}GB` : bytes >= 1 << 20 ? `${Math.round(bytes / (1 << 20))}MB` : `${Math.ceil((bytes || 0) / 1024)}KB`;
  let downloads = [];
  const showLibrary = async () => {
    const kind = media, mine = turn('page');
    const [library, history, list] = await Promise.all([api.readLibrary().catch(() => []), api.readHistory().catch(() => []), api.readDownloads().catch(() => [])]);
    if (!mine() || media !== kind) return;
    downloads = list;
    const own = library.filter(w => w.media === kind), read = history.filter(w => w.media === kind), kept = downloads.filter(d => d.media === kind);
    const savedTab = saved(`readLibraryTab:${kind}`) || saved('readLibraryTab');
    const tab = ['saved', 'history', 'downloads'].includes(savedTab) ? savedTab : 'saved';
    const panel = h('div');
    const tabs = h('div', { class: 'library-tabs', role: 'tablist' }, ...[['saved', '찜·내 파일', own.length], ['history', '읽은 기록', read.length], ['downloads', '다운로드', kept.filter(d => d.status === 'done').length]].map(([value, name, count]) =>
      h('button', { type: 'button', role: 'tab', class: tab === value ? 'selected' : '', ariaSelected: String(tab === value), onclick: () => { save(`readLibraryTab:${kind}`, value); showLibrary(); } }, `${name} `, h('span', {}, String(count)))));
    if (tab === 'saved') {
      own.sort((a, b) => (b.favoriteAt || b.addedAt || 0) - (a.favoriteAt || a.addedAt || 0));
      panel.append(h('div', { class: 'read-foot' }, importButton()), own.length ? h('div', { class: 'read-grid' }, ...own.map(w => card(w, place(w) || w.source))) : h('p', { class: 'read-note' }, `찜한 ${NAMES[kind]}와 추가한 파일이 여기에 모여요.`.replace('소설와', '소설과')));
    } else if (tab === 'history') {
      panel.append(read.length ? h('div', { class: 'read-list' }, ...read.map(work => h('div', { class: 'read-row' }, h('button', { type: 'button', class: 'read-row-main', onclick: () => openDetail(work) }, cover(work.cover, ''), h('span', {}, h('b', {}, work.title), h('small', {}, place(work)), h('small', {}, [work.source, when(work.readAt)].filter(Boolean).join(' · ')))),
        h('button', { type: 'button', class: 'text-btn', onclick: async () => { if (await askConfirm(`${work.title}의 읽은 기록을 지울까요?`, { title: '기록 삭제', ok: '삭제', danger: true })) { await api.readHistoryRemove(work.id).catch(e => notify(message(e))); showLibrary(); } } }, '삭제')))) : h('p', { class: 'read-note' }, `읽은 ${NAMES[kind]}가 여기에 남아요.`.replace('소설가', '소설이')));
    } else {
      const works = new Map();
      for (const item of kept) { if (!works.has(item.work)) works.set(item.work, []); works.get(item.work).push(item); }
      panel.append(works.size ? h('div', { class: 'read-list' }, ...[...works.values()].map(downloadGroup)) : h('p', { class: 'read-note' }, '받은 회차는 인터넷 없이 읽을 수 있어요. 작품 화면에서 회차를 받아 보세요.'));
    }
    body.replaceChildren(h('div', { class: 'page-head' }, h('h1', {}, `${NAMES[kind]} 보관함`), h('p', {}, `찜한 ${NAMES[kind]}, 읽은 기록, 받은 회차를 한곳에서 관리하세요.`)), tabs, panel);
  };
  const downloadLine = item => h('div', { class: 'read-download', dataset: { chapter: item.chapter } }, h('span', {}, item.name || item.chapter), h('small', {}, downloadText(item)),
    h('button', { type: 'button', class: 'text-btn', onclick: async () => { await api.readDownloadDelete(item.work, [item.chapter]).catch(e => notify(message(e))); showLibrary(); } }, item.status === 'done' ? '삭제' : '취소'));
  const downloadText = item => item.status === 'done' ? size(item.size) : item.status === 'error' ? `실패 · ${item.error || ''}` : item.status === 'downloading' && item.total ? `${item.done}/${item.total}` : DOWNLOAD_STATUS[item.status] || '';
  const downloadGroup = items => {
    const first = items[0], work = { ext: first.ext, url: first.url, title: first.title, coverUrl: first.coverUrl, media: first.media }, failed = items.filter(i => i.status === 'error');
    return h('details', { class: 'read-download-group', dataset: { work: first.work } },
      h('summary', {}, h('b', {}, first.title), h('small', {}, `${items.filter(i => i.status === 'done').length}/${items.length}화 · ${size(items.reduce((sum, i) => sum + (i.size || 0), 0))}`)),
      h('div', { class: 'read-error-actions' }, h('button', { type: 'button', class: 'ghost', onclick: () => openDetail(work) }, '작품 보기'),
        failed.length ? h('button', { type: 'button', class: 'ghost', onclick: async () => { await api.readDownload(work, failed.map(i => ({ url: i.chapter, name: i.name, number: i.number }))).catch(e => notify(message(e))); showLibrary(); } }, '실패한 회차 다시 받기') : null,
        h('button', { type: 'button', class: 'ghost danger-text', onclick: async () => { if (await askConfirm(`${first.title}의 받은 회차 ${items.length}개를 모두 지울까요?`, { title: '다운로드 삭제', ok: '전체 삭제', danger: true })) { await api.readDownloadDelete(first.work, []).catch(e => notify(message(e))); showLibrary(); } } }, '모두 삭제')),
      ...items.map(downloadLine));
  };
  const when = at => at ? new Date(at).toLocaleDateString('ko-KR', { month: 'long', day: 'numeric' }) : '';
  api.onReadDownload(item => {
    const line = [...body.querySelectorAll('.read-download-group')].find(g => g.dataset.work === item.work)?.querySelector(`.read-download[data-chapter="${CSS.escape(item.chapter)}"]`);
    if (line) line.querySelector('small').textContent = downloadText(item);
    if (current?.id === item.work) { const chapter = current.chapters.find(c => c.url === item.chapter); if (chapter) { chapter.download = item.status; chapter.downloadText = downloadText(item); paintChapter(item.chapter); } }
  });

  // ---- 작품 화면 ----------------------------------------------------------------------------------------------------
  const dialog = document.getElementById('readDetail'), content = h('div', { class: 'read-detail-body' });
  dialog.append(h('button', { type: 'button', class: 'dialog-close', ariaLabel: '닫기', onclick: () => dialog.close() }, icon('M6 6l12 12M18 6 6 18')), content);
  let current = null, picked = null, newest = saved('readChapterOrder') !== 'old';
  dialog.addEventListener('close', () => { turn('detail'); current = null; picked = null; if (view.classList.contains('active') && (page === 'home' || page === 'library')) route(page); });

  const openDetail = async (work, force = false) => {
    const mine = turn('detail');
    const req = { ext: work.ext, url: work.url, title: work.title, coverUrl: work.coverUrl, media: work.media };
    picked = null;
    if (!force || !current || current.url !== work.url || current.ext !== work.ext) {
      content.replaceChildren(h('div', { class: 'read-hero' }, cover(work.cover, work.title), h('div', {}, h('h1', {}, work.title || ''), h('p', { class: 'read-note' }, '작품 정보를 불러오는 중…'))));
      if (!dialog.open) dialog.showModal();
      content.scrollTop = 0;
    } else {
      current.refreshing = true;
      paintDetail();
    }
    try {
      const detail = await api.readDetail(req, force ? 'fresh' : 'cached');
      if (!mine()) return;
      current = detail;
      paintDetail();
      if (detail.refreshing) {
        api.readDetail(req, 'fresh').then(fresh => {
          if (!mine()) return;
          const same = current && current.chapters.length === fresh.chapters.length
            && current.chapters[0]?.url === fresh.chapters[0]?.url
            && current.chapters.at(-1)?.url === fresh.chapters.at(-1)?.url
            && current.title === fresh.title && current.status === fresh.status && !current.stale && !fresh.stale;
          current = fresh;
          if (same) {
            const btn = content.querySelector('.read-refresh-btn');
            if (btn) { btn.disabled = false; btn.textContent = '새로고침'; }
          } else {
            paintDetail();
          }
        }).catch(() => {
          if (!mine() || !current) return;
          current.refreshing = false;
          const btn = content.querySelector('.read-refresh-btn');
          if (btn) { btn.disabled = false; btn.textContent = '새로고침'; }
        });
      }
    } catch (error) { if (mine()) content.replaceChildren(h('div', { class: 'read-hero' }, cover(work.cover, work.title), h('div', {}, h('h1', {}, work.title || ''))), errorBox(error, () => openDetail(work, true))); }
  };
  const chapterRow = chapter => {
    const at = chapter.progress, novel = current.media === 'novel';
    const place = at?.done ? '다 읽음' : at ? novel ? `${Math.round(at.percent || 0)}%` : at.total ? `${(at.page || 0) + 1}/${at.total}쪽` : '' : '';
    const details = [chapter.date ? new Date(chapter.date).toLocaleDateString('ko-KR') : '', chapter.scanlator, place, chapter.download ? chapter.downloadText && chapter.download !== 'done' ? chapter.downloadText : DOWNLOAD_STATUS[chapter.download] : ''].filter(Boolean).join(' · ');
    return h('button', { type: 'button', class: `read-chapter${at?.done ? ' done' : ''}`, dataset: { url: chapter.url }, ariaPressed: picked ? String(picked.has(chapter.url)) : undefined, onclick: () => {
      if (!picked) return openChapter(chapter);
      if (!picked.delete(chapter.url)) picked.add(chapter.url);
      paintChapter(chapter.url);
      paintPicked();
    } }, h('span', {}, chapter.name), details ? h('small', {}, details) : null);
  };
  const paintChapter = url => {
    const row = content.querySelector(`.read-chapter[data-url="${CSS.escape(url)}"]`), chapter = current?.chapters.find(c => c.url === url);
    if (row && chapter) row.replaceWith(chapterRow(chapter));
  };
  let pickedBar = null;
  const paintPicked = () => { if (pickedBar && picked) pickedBar.querySelector('span').textContent = `${picked.size}개 선택`; };
  const act = async (work, done) => { try { await work(); done?.(); } catch (error) { notify(message(error)); } };
  const paintDetail = () => {
    const d = current, ref = refOf(d), local = d.ext === 'local';
    const next = nextChapter();
    const read = h('button', { type: 'button', class: 'primary', disabled: !next, onclick: () => openChapter(next) }, next ? d.last ? `이어 읽기 · ${next.name}` : '처음부터 읽기' : '읽을 회차가 없어요');
    const heart = h('button', { type: 'button', class: 'ghost', ariaPressed: String(d.favorite), onclick: () => act(() => api.readFavorite(ref, !d.favorite), () => {
      d.favorite = !d.favorite; paintDetail();
      if (d.anilistId) api.anilistSetFavourite({ mediaType: 'MANGA', mediaId: d.anilistId, favourite: d.favorite }).catch(() => { });
    }) }, d.favorite ? '♥ 찜함' : '♡ 찜');
    const list = h('div', { class: 'read-chapters' });
    const order = () => (newest ? d.chapters : [...d.chapters].reverse());
    // Long lists come in parts, so a work of thousands of chapters opens at once.
    let shown = 0;
    const tail = h('div', { class: 'read-tail' });
    tail.load = () => { const part = order().slice(shown, shown + 150); shown += part.length; list.append(...part.map(chapterRow)); if (shown < d.chapters.length) { list.append(tail); nearby.observe(tail); } };
    pickedBar = picked ? h('div', { class: 'read-picked' }, h('span', {}, `${picked.size}개 선택`),
      h('button', { type: 'button', class: 'text-btn', onclick: () => { picked = picked.size === d.chapters.length ? new Set() : new Set(d.chapters.map(c => c.url)); paintDetail(); } }, '전체'),
      local ? null : h('button', { type: 'button', class: 'text-btn', onclick: () => act(async () => {
        const chosen = d.chapters.filter(c => picked.has(c.url)).reverse();
        const items = await api.readDownload(ref, chosen.map(c => ({ url: c.url, name: c.name, number: c.number })));
        for (const c of d.chapters) c.download = items.find(i => i.work === d.id && i.chapter === c.url)?.status || null;
      }, () => { notify('다운로드 목록에 넣었어요.'); picked = null; paintDetail(); }) }, '받기'),
      ...[[true, '읽음'], [false, '안 읽음']].map(([done, name]) => h('button', { type: 'button', class: 'text-btn', onclick: () => act(() => api.readMark(ref, [...picked], done), () => { for (const c of d.chapters) if (picked.has(c.url)) c.progress = done ? { ...c.progress, done: true } : null; picked = null; paintDetail(); }) }, name)),
      h('button', { type: 'button', class: 'text-btn', onclick: () => { picked = null; paintDetail(); } }, '취소')) : null;
    const scroll = content.scrollTop;
    content.replaceChildren(
      h('div', { class: 'read-hero' }, cover(d.cover, d.title), h('div', {}, h('h1', {}, d.title), h('p', {}, [d.author, d.artist && d.artist !== d.author ? d.artist : '', STATUS[d.status], d.source].filter(Boolean).join(' · ')), h('div', { class: 'read-actions' }, read, heart))),
      d.stale ? h('div', { class: 'read-stale' }, h('p', {}, '소스에 연결하지 못해 저장해 둔 정보를 보여 줘요.'), errorBox(d.stale, () => openDetail(d, true))) : '',
      h('div', { class: 'read-actions read-more-actions' },
        d.link ? h('button', { type: 'button', class: 'text-btn', onclick: () => api.openExternal(d.link) }, '원본 보기') : null,
        h('button', { type: 'button', class: 'text-btn', onclick: () => linkAniList() }, d.anilistId ? 'AniList 연결됨' : 'AniList 연결'),
        local ? h('button', { type: 'button', class: 'text-btn danger-text', onclick: async () => { if (await askConfirm(`${d.title} 파일을 앱에서 지울까요? 원래 파일은 그대로 있어요.`, { title: '파일 삭제', ok: '삭제', danger: true })) act(() => api.readLocalRemove(d.id), () => { dialog.close(); notify('파일을 지웠어요.'); }); } }, '파일 삭제') : null),
      d.genres?.length ? h('div', { class: 'read-genres' }, ...d.genres.map(g => h('span', {}, g))) : '',
      d.description ? h('details', { class: 'read-description', open: d.description.length < 160 }, h('summary', {}, '줄거리'), h('p', {}, plain(d.description))) : '',
      h('div', { class: 'read-section-head' }, h('h2', {}, `회차 ${d.chapters.length}`), h('span', {},
        local ? null : h('button', { type: 'button', class: 'text-btn read-refresh-btn', disabled: Boolean(d.refreshing), onclick: () => openDetail(d, true) }, d.refreshing ? '확인 중…' : '새로고침'),
        h('button', { type: 'button', class: 'text-btn', onclick: () => { newest = !newest; save('readChapterOrder', newest ? 'new' : 'old'); paintDetail(); } }, newest ? '최신순' : '처음순'),
        h('button', { type: 'button', class: 'text-btn', onclick: () => { picked = picked ? null : new Set(); paintDetail(); } }, '선택'))),
      ...(pickedBar ? [pickedBar] : []), list);
    tail.load();
    content.scrollTop = scroll;
  };
  const plain = text => new DOMParser().parseFromString(String(text).replace(/<br\s*\/?>|<\/p>/gi, '\n'), 'text/html').body.textContent.trim();
  /** Where to go on: the chapter left off at, or the one after it when that was finished. */
  const nextChapter = () => {
    const list = current.chapters, at = list.findIndex(c => c.url === current.last?.url);
    if (at < 0) return list[list.length - 1] || null;
    return list[at].progress?.done && at > 0 ? list[at - 1] : list[at];
  };

  // ---- AniList: the user picks which work it is --------------------------------------------------------------------
  const linkAniList = async () => {
    const d = current, ref = refOf(d);
    const status = await api.anilistStatus().catch(() => null);
    if (!status?.connected) return notify('설정 > 커뮤니티에서 AniList 계정을 먼저 연결해 주세요.');
    const list = h('div', { class: 'read-list' }), input = h('input', { type: 'search', value: d.title, ariaLabel: 'AniList에서 찾을 제목' });
    const box = h('dialog', { class: 'read-sheet' });
    const done = async id => act(() => api.readAnilistLink(ref, id), () => { d.anilistId = id; box.close(); paintDetail(); notify(id ? '다 읽은 회차를 AniList에 기록할게요.' : 'AniList 연결을 풀었어요.'); });
    const run = async () => {
      list.replaceChildren(h('p', { class: 'read-note' }, '찾는 중…'));
      try {
        const found = await api.anilistSearchManga(input.value);
        list.replaceChildren(...found.map(m => h('button', { type: 'button', class: 'read-row read-row-main', ariaPressed: String(m.id === d.anilistId), onclick: () => done(m.id) }, h('span', {}, h('b', {}, m.title || m.native), h('small', {}, [m.native, m.format === 'NOVEL' ? '소설' : '만화', m.year, m.chapters && `${m.chapters}화`].filter(Boolean).join(' · '))))));
        if (!found.length) list.append(h('p', { class: 'read-note' }, '찾은 작품이 없어요. 영어나 원제로 찾아 보세요.'));
      } catch (error) { list.replaceChildren(errorBox(error, run)); }
    };
    input.addEventListener('keydown', event => { if (event.key === 'Enter' && !event.isComposing) run(); });
    box.append(h('h2', {}, 'AniList 작품 고르기'), h('div', { class: 'read-search' }, input, h('button', { type: 'button', class: 'primary', onclick: run }, '검색')), list,
      h('div', { class: 'read-error-actions' }, d.anilistId ? h('button', { type: 'button', class: 'ghost', onclick: () => done(null) }, '연결 풀기') : null, h('button', { type: 'button', class: 'ghost', onclick: () => box.close() }, '닫기')));
    box.addEventListener('close', () => box.remove());
    document.body.append(box);
    box.showModal();
    run();
  };

  // ---- reading -----------------------------------------------------------------------------------------------------
  const openChapter = chapter => {
    if (!chapter || !current) return;
    const d = current, ref = refOf(d), reader = d.media === 'novel' ? window.LilacNovelReader : window.LilacMangaReader;
    reader.open({
      work: ref, id: d.id, title: d.title, genres: d.genres, chapters: d.chapters, chapter,
      onProgress: async (which, at) => {
        const before = which.progress?.done;
        which.progress = { ...at, done: at.done || before };
        d.last = { url: which.url, name: which.name, number: which.number };
        try { await api.readProgress(ref, { chapter: which.url, name: which.name, number: which.number, ...at }); } catch (error) { console.warn('[read] progress', error); }
        if (at.done && !before && d.anilistId && Number(which.number) >= 1) api.anilistSyncEpisode({ mediaType: 'MANGA', mediaId: d.anilistId, episode: Math.floor(which.number) }).catch(() => { });
      },
      onClose: () => { if (current === d && dialog.open) paintDetail(); },
    });
  };

  // ---- 설정 > 확장 --------------------------------------------------------------------------------------------------
  const pane = document.getElementById('extensionSettings');
  const LANGS = { all: '여러 언어', ko: '한국어', en: '영어', ja: '일본어', zh: '중국어', es: '스페인어', fr: '프랑스어', de: '독일어', it: '이탈리아어', pt: '포르투갈어', 'pt-br': '포르투갈어(브라질)', ru: '러시아어', id: '인도네시아어', vi: '베트남어', th: '태국어', tr: '튀르키예어', ar: '아랍어', pl: '폴란드어' };
  // LNReader writes a language's own name, Mangayomi its code.
  const LANG_CODES = { korean: 'ko', '조선말, 한국어': 'ko', '한국어': 'ko', english: 'en', japanese: 'ja', '日本語': 'ja', chinese: 'zh', '中文, 汉语, 漢語': 'zh', spanish: 'es', 'español': 'es', french: 'fr', 'français': 'fr', portuguese: 'pt', 'português': 'pt', russian: 'ru', 'русский': 'ru', indonesian: 'id', 'bahasa indonesia': 'id', vietnamese: 'vi', 'tiếng việt': 'vi', thai: 'th', 'ไทย': 'th', turkish: 'tr', 'türkçe': 'tr', arabic: 'ar', 'العربية': 'ar', '‎العربية': 'ar', polish: 'pl', polski: 'pl', multi: 'all' };
  const langOf = lang => { const key = String(lang || '').trim().toLowerCase(); return LANG_CODES[key] || key; };
  const extIcon = e => h('span', { class: 'ext-icon', ariaHidden: 'true' }, (e.name || '?').slice(0, 1));
  let catalog = null;
  const find = { text: '', lang: saved('extLang') || '', media: '', nsfw: saved('extNsfw') === '1' };
  const extInfo = e => [NAMES[e.media], LANGS[langOf(e.lang)] || e.lang, `v${e.version}`, e.kind === 'lnreader' ? 'LNReader' : 'Mangayomi', e.nsfw ? '성인' : '', e.cloudflare ? 'Cloudflare' : ''].filter(Boolean).join(' · ');
  const showExtensions = async () => {
    if (!pane) return;
    const mine = turn('extensions');
    const [repos, list, all] = await Promise.all([api.extRepos().catch(() => []), loadInstalled(), api.extCatalog().catch(() => [])]);
    if (!mine()) return;
    catalog = all;
    const address = h('input', { type: 'url', inputMode: 'url', autocomplete: 'off', spellcheck: false, placeholder: 'https://…/index.json', ariaLabel: '저장소 주소' });
    const state = h('p', { role: 'status' });
    const add = h('form', { class: 'tmdb-row', onsubmit: async event => {
      event.preventDefault();
      const button = add.querySelector('button');
      button.disabled = true;
      state.textContent = '저장소를 확인하는 중…';
      try { await api.extRepoAdd(address.value); await showExtensions(); toast('저장소를 추가했어요.'); } catch (error) { state.textContent = message(error); button.disabled = false; }
    } }, address, h('button', { type: 'submit' }, '추가'));
    const repoRow = repo => h('div', { class: 'ext-row' }, h('span', {}, h('b', {}, repo.kind === 'lnreader' ? 'LNReader' : 'Mangayomi', ` · ${repo.count}개`), h('small', {}, repo.url), repo.error ? h('small', { class: 'danger-text' }, repo.error) : null),
      h('button', { type: 'button', class: 'text-btn', onclick: async event => { event.target.disabled = true; await api.extRepoRefresh(repo.url).catch(e => toast(message(e))); showExtensions(); } }, '새로고침'),
      h('button', { type: 'button', class: 'text-btn danger-text', onclick: async () => { if (await askConfirm('이 저장소를 목록에서 뺄까요? 이미 설치한 확장은 남아요.', { title: '저장소 제거', ok: '제거', danger: true })) { await api.extRepoRemove(repo.url).catch(e => toast(message(e))); showExtensions(); } } }, '제거'));
    const install = async (e, button) => {
      button.disabled = true;
      button.textContent = '설치 중…';
      try { await api.extInstall(e.id, e.repo); toast(`${e.name} 확장을 설치했어요.`); shownFor = ''; } catch (error) { toast(message(error)); }
      showExtensions();
    };
    const ownRow = e => h('div', { class: 'ext-row' }, extIcon(e), h('span', {}, h('b', {}, e.name), h('small', {}, extInfo(e))),
      e.update ? h('button', { type: 'button', class: 'primary', onclick: event => install(e, event.target) }, '업데이트') : null,
      h('button', { type: 'button', class: 'text-btn', onclick: () => showPrefs(e) }, '설정'),
      h('button', { type: 'button', class: 'text-btn danger-text', onclick: async () => { if (await askConfirm(`${e.name} 확장을 제거할까요? 확장 설정도 함께 지워지고, 읽은 기록과 받은 회차는 남아요.`, { title: '확장 제거', ok: '제거', danger: true })) { await api.extUninstall(e.id).catch(x => toast(message(x))); shownFor = ''; showExtensions(); } } }, '제거'),
      h('input', { type: 'checkbox', checked: e.enabled !== false, ariaLabel: `${e.name} 사용`, onchange: event => api.extToggle(e.id, event.target.checked).then(() => { shownFor = ''; }).catch(x => toast(message(x))) }));
    const results = h('div', { class: 'ext-list' });
    const langs = [...new Set(catalog.map(e => langOf(e.lang)))].sort((a, b) => (b === 'ko') - (a === 'ko') || (LANGS[a] || a).localeCompare(LANGS[b] || b, 'ko'));
    let most = 60;
    const paint = () => {
      const words = find.text.trim().toLowerCase();
      const found = catalog.filter(e => !e.installed && (find.nsfw || !e.nsfw) && (!find.lang || langOf(e.lang) === find.lang) && (!find.media || e.media === find.media) && (!words || `${e.name} ${e.site}`.toLowerCase().includes(words)))
        .sort((a, b) => Boolean(a.unsupported) - Boolean(b.unsupported));
      results.replaceChildren(...found.slice(0, most).map(e => h('div', { class: `ext-row${e.unsupported ? ' unsupported' : ''}` }, extIcon(e), h('span', {}, h('b', {}, e.name), h('small', {}, extInfo(e))),
        e.unsupported ? h('small', {}, e.unsupported) : h('button', { type: 'button', class: 'ghost', onclick: event => install(e, event.target) }, '설치'))),
        found.length > most ? h('button', { type: 'button', class: 'ghost', onclick: () => { most += 100; paint(); } }, `더 보기 (${found.length - most}개)`) : '',
        found.length ? '' : h('p', { class: 'read-note' }, catalog.length ? '조건에 맞는 확장이 없어요.' : '저장소를 추가하면 설치할 수 있는 확장이 여기에 나와요.'));
    };
    const filterRow = h('div', { class: 'ext-filters' },
      h('input', { type: 'search', placeholder: '확장 이름 검색', value: find.text, ariaLabel: '확장 검색', oninput: event => { find.text = event.target.value; most = 60; paint(); } }),
      h('select', { ariaLabel: '언어', onchange: event => { find.lang = event.target.value; save('extLang', find.lang); most = 60; paint(); } }, h('option', { value: '' }, '모든 언어'), ...langs.map(l => h('option', { value: l, selected: l === find.lang }, LANGS[l] || l))),
      h('select', { ariaLabel: '종류', onchange: event => { find.media = event.target.value; most = 60; paint(); } }, ...[['', '만화·소설'], ['manga', '만화'], ['novel', '소설']].map(([value, name]) => h('option', { value, selected: value === find.media }, name))));
    pane.replaceChildren(
      h('div', { class: 'setting-block' }, h('b', {}, `저장소 ${repos.length ? `(${repos.length})` : ''}`), add, state, ...repos.map(repoRow),
        h('p', {}, 'Mangayomi(JavaScript)와 LNReader 저장소의 주소를 직접 추가해요. 확장은 앱과 분리된 공간에서 실행되지만, 믿을 수 있는 저장소만 추가해 주세요.')),
      h('div', { class: 'setting-block' }, h('b', {}, `설치한 확장 (${list.length})`), ...(list.length ? list.map(ownRow) : [h('p', {}, '아직 설치한 확장이 없어요.')])),
      h('div', { class: 'setting-block' }, h('b', {}, '확장 찾기'), filterRow, h('label', { class: 'ext-nsfw' }, h('input', { type: 'checkbox', checked: find.nsfw, onchange: event => { find.nsfw = event.target.checked; save('extNsfw', find.nsfw ? '1' : ''); paint(); } }), ' 성인 확장도 보기'), results));
    paint();
  };
  const showPrefs = async e => {
    const box = h('dialog', { class: 'read-sheet' }), list = h('div', { class: 'read-prefs' }, h('p', { class: 'read-note' }, '불러오는 중…'));
    box.append(h('h2', {}, `${e.name} 설정`), list, h('div', { class: 'read-error-actions' }, h('button', { type: 'button', class: 'primary', onclick: () => box.close() }, '닫기')));
    box.addEventListener('close', () => { box.remove(); shownFor = ''; });
    document.body.append(box);
    box.showModal();
    const load = async () => {
      try {
        const prefs = await api.extPrefs(e.id);
        const set = (p, value) => api.setExtPref(e.id, p.key, value).catch(error => notify(message(error)));
        list.replaceChildren(...prefs.map(p => {
          const text = h('span', {}, h('b', {}, p.title), p.summary ? h('small', {}, p.summary) : null);
          if (p.type === 'switch') return h('label', { class: 'read-pref' }, text, h('input', { type: 'checkbox', checked: Boolean(p.value), onchange: event => set(p, event.target.checked) }));
          if (p.type === 'list') return h('label', { class: 'read-pref column' }, text, h('select', { onchange: event => set(p, event.target.value) }, ...p.options.map(o => h('option', { value: o.value, selected: o.value === String(p.value ?? '') }, o.label))));
          if (p.type === 'multi') { const on = new Set(Array.isArray(p.value) ? p.value.map(String) : []); return h('div', { class: 'read-pref column' }, text, h('div', { class: 'read-tags' }, ...p.options.map(o => h('button', { type: 'button', class: 'read-tag', dataset: { state: on.has(o.value) ? 'in' : '' }, ariaPressed: String(on.has(o.value)), onclick: event => { if (!on.delete(o.value)) on.add(o.value); event.target.dataset.state = on.has(o.value) ? 'in' : ''; event.target.setAttribute('aria-pressed', String(on.has(o.value))); set(p, [...on]); } }, o.label)))); }
          return h('label', { class: 'read-pref column' }, text, h('input', { type: 'text', value: p.value ?? '', onchange: event => set(p, event.target.value) }));
        }));
        if (!prefs.length) list.replaceChildren(h('p', { class: 'read-note' }, '이 확장에는 설정이 없어요.'));
      } catch (error) { list.replaceChildren(errorBox(error, load)); }
    };
    load();
  };
  if (pane) new MutationObserver(() => { if (!pane.closest('[data-settings-pane]').hidden && !pane.childElementCount) showExtensions(); }).observe(pane.closest('[data-settings-pane]'), { attributes: true, attributeFilter: ['hidden'] });
  document.querySelector('[data-settings-tab="extensions"]')?.addEventListener('click', showExtensions);
  if (pane && !pane.closest('[data-settings-pane]').hidden) showExtensions();

  window.LilacReading = { h, icon, notify, message, errorBox, loadPicture, route, openDetail, openMediaPicker, back: () => { if (!view.classList.contains('active') || page === 'home') return false; route('home'); return true; } };

  // The kind left on last time comes back on whichever start view (홈·전체·보관함) is configured.
  const before = saved('mediaKind');
  if (NAMES[before]) media = before;
  syncMediaUI();
  if (media !== 'anime') {
    const start = typeof startView === 'function' ? startView() : 'home';
    route(['home', 'all', 'search', 'library'].includes(start) ? start : 'home');
  }
})();
