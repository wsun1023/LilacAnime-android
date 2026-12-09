// OTT layout helpers: the header turns solid once the page scrolls (it sits clear over the home hero until then),
// and each home row (but the ranked chart) gets previous / next buttons that page it sideways, shown only where there is more to see.
(() => {
  const main = document.querySelector('main');
  const syncHeader = () => {
    document.body.classList.toggle('ott-scrolled', main.scrollTop > 12);
    document.body.classList.toggle('ott-home', document.querySelector('#homeView').classList.contains('active'));
  };
  main.addEventListener('scroll', syncHeader, { passive: true });
  new MutationObserver(syncHeader).observe(document.querySelector('#homeView'), { attributes: true, attributeFilter: ['class'] });
  syncHeader();

  const arrow = (side, label, path) => {
    const button = document.createElement('button');
    button.type = 'button';
    button.className = `rail-arrow ${side}`;
    button.setAttribute('aria-label', label);
    button.innerHTML = `<svg viewBox="0 0 24 24" aria-hidden="true"><path d="${path}"/></svg>`;
    return button;
  };
  document.querySelectorAll('#homeView :is(.poster-rail, .continue-rail):not(#topRail)').forEach(rail => {
    const wrap = document.createElement('div');
    wrap.className = 'rail-wrap';
    rail.before(wrap);
    const prev = arrow('prev', '이전', 'm15 5-7 7 7 7'), next = arrow('next', '다음', 'm9 5 7 7-7 7');
    wrap.append(prev, rail, next);
    const sync = () => {
      prev.hidden = rail.scrollLeft < 8;
      next.hidden = rail.scrollLeft + rail.clientWidth >= rail.scrollWidth - 8;
    };
    const page = direction => rail.scrollBy({ left: direction * rail.clientWidth * .82, behavior: 'smooth' });
    prev.onclick = () => page(-1);
    next.onclick = () => page(1);
    rail.addEventListener('scroll', sync, { passive: true });
    new ResizeObserver(sync).observe(rail);
    new MutationObserver(sync).observe(rail, { childList: true });
    sync();
  });

  // Settings: one category at a time; the last one comes back next time. Wide screens keep the list on the left and the
  // category beside it. Phones (860px and under, android-mobile.css) show the list first and each category on its own
  // screen under a back header: #settingsView.settings-detail.
  const settingsView = document.getElementById('settingsView');
  const tabs = [...document.querySelectorAll('[data-settings-tab]')], panes = [...document.querySelectorAll('[data-settings-pane]')];
  const phone = window.matchMedia('(max-width: 860px)');
  let listScrollTop = 0;
  // A category opened from another one's screen (e.g. 로컬 AI from 자막 자동 번역): back goes there first, where it was.
  let backTo = null;
  const showSettingsPane = name => {
    if (!panes.some(pane => pane.dataset.settingsPane === name)) name = 'general';
    tabs.forEach(tab => { const on = tab.dataset.settingsTab === name; tab.classList.toggle('selected', on); tab.setAttribute('aria-selected', String(on)); });
    panes.forEach(pane => { pane.hidden = pane.dataset.settingsPane !== name; });
    const tab = tabs.find(t => t.dataset.settingsTab === name), title = document.getElementById('settingsDetailTitle');
    if (tab && title) title.textContent = (tab.querySelector('b') || tab).textContent.trim();
    try { localStorage.setItem('settingsTab', name); } catch {}
  };
  const openSettingsDetail = (name, from) => {
    backTo = from && settingsView?.classList.contains('settings-detail') ? { name: from, top: main.scrollTop } : null;
    if (settingsView && !settingsView.classList.contains('settings-detail')) listScrollTop = main.scrollTop;
    showSettingsPane(name);
    settingsView?.classList.add('settings-detail');
  };
  const closeSettingsDetail = () => {
    if (!settingsView?.classList.contains('settings-detail')) return false;
    if (backTo) { const { name, top } = backTo; backTo = null; showSettingsPane(name); main.scrollTo({ top }); return true; }
    settingsView.classList.remove('settings-detail');
    if (phone.matches) main.scrollTo({ top: listScrollTop });
    return true;
  };
  tabs.forEach(tab => tab.addEventListener('click', () => { openSettingsDetail(tab.dataset.settingsTab); main.scrollTo({ top: 0 }); }));
  document.querySelector('.settings-back')?.addEventListener('click', closeSettingsDetail);
  // 하단 메뉴의 설정은 언제나 목록부터 연다.
  document.querySelector('.nav[data-view="settings"]')?.addEventListener('click', () => { settingsView?.classList.remove('settings-detail'); listScrollTop = 0; backTo = null; });
  let savedTab = 'general';
  try { savedTab = localStorage.getItem('settingsTab') || savedTab; } catch {}
  showSettingsPane(savedTab);
  // Other screens that send people to one category (e.g. 재생 from the source notice) land on its own screen.
  window.showSettingsPane = openSettingsDetail;
  // Android back key: from a category's screen back to the list.
  window.closeSettingsDetail = () => phone.matches && settingsView?.classList.contains('active') ? closeSettingsDetail() : false;
})();
