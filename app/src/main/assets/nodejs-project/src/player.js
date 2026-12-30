// Android PlayerScreen port: in-player settings menu, previous/next episode buttons, screen lock,
// OP/ED auto skip, autoplay toggle and remote-style (TV) keyboard control. Loaded after app.js and
// shares its globals ($, currentPlaybackContext, hlsPlayer, ...).

// Android PlayerSettings defaults: autoPlay, showChapterSkipButton, autoSkip and vttStyleEnabled are on.
function playerFlag(key, fallback = true) { const value = localStorage.getItem(key); return value === null ? fallback : value !== 'false'; }
let playerLocked = false, unlockTimer = null, usingKeyboard = false;
// Focus is only moved into menus for keyboard/remote users; mouse users would just see a stray focus ring.
window.addEventListener('keydown', () => { usingKeyboard = true; }, true);
window.addEventListener('pointerdown', () => { usingKeyboard = false; }, true);
// A control focused by a click keeps the keys for the player (GitHub issue #17): the arrows move between controls only
// after the focus got there by keyboard or remote.
let focusByPointer = false;
window.addEventListener('focusin', () => { focusByPointer = !usingKeyboard; }, true);
const autoSkipState = { enteredKey: null, enteredAt: 0, pausedAt: null, skippedKey: null, manualSeekTime: null };

const PLAYER_ASPECTS = { original: 0, '16:9': 16 / 9, '21:9': 21 / 9, '4:3': 4 / 3, fill: 0 };
function playerAspect() {
  const value = localStorage.getItem('playerAspect') || 'original';
  return Object.hasOwn(PLAYER_ASPECTS, value) ? value : 'original';
}
function applyPlayerAspect() {
  const player = $('#immersivePlayer'), stage = $('#videoStage'), aspect = playerAspect();
  const ratio = PLAYER_ASPECTS[aspect], width = player.clientWidth, height = player.clientHeight;
  const fittedWidth = ratio ? Math.min(width, height * ratio) : width;
  const fittedHeight = ratio ? fittedWidth / ratio : height;
  stage.style.width = `${fittedWidth}px`; stage.style.height = `${fittedHeight}px`;
  stage.style.left = `${(width - fittedWidth) / 2}px`; stage.style.top = `${(height - fittedHeight) / 2}px`;
  $('#video').style.objectFit = aspect === 'original' ? 'contain' : 'fill';
  $$('#psAspects button').forEach(button => { const selected = button.dataset.aspect === aspect; button.classList.toggle('selected', selected); button.setAttribute('aria-pressed', String(selected)); });
  window.LilacAss?.resize();
  window.LilacAnime4K?.layout(); window.LilacCleanup?.layout();
  window.LilacNativePlayer?.setAspect?.(aspect);
}
new ResizeObserver(applyPlayerAspect).observe($('#immersivePlayer'));
$('#video').addEventListener('loadedmetadata', applyPlayerAspect);

// Either sheet, 설정 or 회차 (episode panel), keeps the controls up and closes on Esc or a click on the picture.
const openPlayerSheet = () => [$('#playerSettings'), $('#episodePanel')].find(sheet => sheet.classList.contains('open')) || null;
function playerSettingsOpen() { return Boolean(openPlayerSheet()); }
// The sheet is split into 재생 / 자막 / 자막 모양; the tab used last opens next time.
function showPlayerSettingsTab(name) {
  if (!$(`[data-ps-pane="${name}"]`)) name = 'play';
  $$('[data-ps-tab]').forEach(button => { const on = button.dataset.psTab === name; button.classList.toggle('selected', on); button.setAttribute('aria-selected', String(on)); });
  $$('[data-ps-pane]').forEach(pane => pane.classList.toggle('hidden', pane.dataset.psPane !== name));
  $('#playerSettings .ps-body').scrollTop = 0;
  try { localStorage.setItem('playerSettingsTab', name); } catch { /* the tab is only a convenience */ }
}
$$('[data-ps-tab]').forEach(button => button.onclick = () => showPlayerSettingsTab(button.dataset.psTab));
showPlayerSettingsTab((() => { try { return localStorage.getItem('playerSettingsTab'); } catch { return null; } })() || 'play');
function openPlayerSettings(open, focusSection = null) {
  if (open) finishSpaceHold(false);
  openEpisodePanel(false, false);
  const panel = $('#playerSettings');
  panel.classList.toggle('open', open); panel.setAttribute('aria-hidden', String(!open));
  $('#playerSettingsButton').setAttribute('aria-expanded', String(open));
  if (open) {
    syncPlayerSettingsUI();
    const focusPane = focusSection?.closest('[data-ps-pane]'); if (focusPane) showPlayerSettingsTab(focusPane.dataset.psPane);
    if (focusSection) focusSection.scrollIntoView({ block: 'start' });
    if (usingKeyboard) (focusSection?.querySelector('input,button') || panel.querySelector('.ps-tabs button.selected'))?.focus({ preventScroll: true });
  }
  showPlayerControls();
}

// Mirrors the settings page so both edit the same stored values.
function syncPlayerSettingsUI() {
  window.LilacAnime4K?.syncUI(); window.LilacCleanup?.syncUI();
  $('#psAutoPlay').checked = playerFlag('playerAutoPlay');
  $('#psSkipButton').checked = playerFlag('playerSkipButton');
  $('#psAutoSkip').checked = playerFlag('playerAutoSkip', false);
  $('#assEffectsHint').textContent = assEffectsEnabled() ? '노래 가사·간판 번역 등의 위치·색·움직임을 그대로 보여 줍니다' : '효과를 줄여 가볍게 보여 줍니다 (영상이 버벅일 때)';
  const source = localStorage.getItem('subtitleSource') || 'reanime';
  $$('#psSubtitleSources button').forEach(button => button.classList.toggle('selected', button.dataset.source === activeSubtitleSource()));
  const size = Number(localStorage.getItem('subtitleSize') || 100), position = Number(localStorage.getItem('subtitlePosition') || 15), outline = Number(localStorage.getItem('vttOutline') || 2), sync = Number(localStorage.getItem('subtitleSync') || 0);
  $('#psSubtitleSize').value = String(size); $('#psSizeLabel').textContent = `${size}%`;
  $('#psSubtitleLineHeight').value = String(subtitleLineHeight() || 160); $('#psLineHeightLabel').textContent = lineHeightLabel(subtitleLineHeight());
  $('#psSubtitlePosition').value = String(position); $('#psPositionLabel').textContent = `${position}%`;
  $('#psVttOutline').value = String(outline); $('#psOutlineLabel').textContent = `${outline.toFixed(1)}px`;
  $('#psSyncLabel').textContent = sync ? `${sync > 0 ? '+' : ''}${(sync / 1000).toFixed(2)}초 (${sync > 0 ? '늦게' : '빠르게'})` : '0초';
  $('#psSubtitleSync').value = String(sync);
  $('#psVttStyle').checked = playerFlag('vttStyle');
  $('#psVttBold').checked = localStorage.getItem('vttBold') !== 'false';
  const fontFile = localStorage.getItem('subtitleFontPath') || '';
  $('#psFontName').textContent = fontFile ? fontFile.split(/[\\/]/).pop() : '기본 글꼴 사용 중';
  const speed = $('#video').playbackRate || 1;
  $('#psSpeedLabel').textContent = `${speed.toFixed(2)}x`;
  $$('#psSpeeds button').forEach(button => button.classList.toggle('selected', Number(button.dataset.speed) === speed));
  const seconds = Number(localStorage.getItem('seekSeconds') || 10);
  $('#psSeekLabel').textContent = `${seconds}초`; $('#psSeekSeconds').value = String(seconds);
  $$('#psSeekSteps button').forEach(button => button.classList.toggle('selected', Number(button.dataset.seek) === seconds));
  renderQualityChoices();
  renderVideoServers();
  renderDiscoveredFonts();
  loadAnissiaMakers();
  loadBlogSubtitles();
}

// Android "발견된 ASS 폰트": fonts shipped with the current Kairan/Csora/Anissia subtitle. The chosen one becomes the
// subtitle font (VTT text and the ASS fallback), like a custom font file; all of them stay available to the ASS script.
// A Windows path ("/C:/…" in the URL) gets its drive back and backslashes; on macOS and Linux the path stays as it is
// (turned into "\Users\…" there, the font was never found).
function fontPathOf(url) { try { const file = decodeURIComponent(new URL(url).pathname); return /^\/[A-Za-z]:/.test(file) ? file.slice(1).replace(/\//g, '\\') : file; } catch { return ''; } }
function renderDiscoveredFonts() {
  const fonts = [...new Set(currentSubtitle?.fonts || [])].map(url => ({ url, path: fontPathOf(url) })).filter(font => font.path);
  $('#psDiscoveredFonts').classList.toggle('hidden', !fonts.length);
  if (!fonts.length) { $('#psFontChips').replaceChildren(); return; }
  const chosen = localStorage.getItem('subtitleFontPath') || '', inList = fonts.some(font => font.path === chosen);
  const choose = path => { if (path) localStorage.setItem('subtitleFontPath', path); else localStorage.removeItem('subtitleFontPath'); subtitleFontChanged(); renderDiscoveredFonts(); syncPlayerSettingsUI(); };
  const chip = (label, path, selected) => { const button = document.createElement('button'); button.type = 'button'; button.textContent = label; button.classList.toggle('selected', selected); button.onclick = () => choose(path); return button; };
  $('#psFontChips').replaceChildren(chip('기본', '', !inList), ...fonts.map(font => chip(font.path.split(/[\\/]/).pop().replace(/\.(ttf|otf|ttc|woff2?)$/i, ''), font.path, font.path === chosen)));
}

// Anissia makers of the playing anime: fansubs are timed for different releases, so another maker's subtitle
// may match the video better. Shown while Anissia is the chosen source or the playing subtitle; loaded once
// per title. Makers on blogs that cannot be read are shown disabled.
let anissiaMakerKey = null, anissiaMakerData = null;
const anissiaChosen = () => openSheet() === 'anissia';
async function loadAnissiaMakers() {
  const title = $('#skipTitle').value.trim(), box = $('#anissiaMakers');
  if (!title || !anissiaChosen()) { box.classList.add('hidden'); return; }
  const key = `${title}|${currentPlaybackContext.anime?.id || ''}`;
  if (anissiaMakerKey !== key) {
    anissiaMakerKey = key; anissiaMakerData = null;
    box.classList.remove('hidden'); $('#anissiaMakerState').textContent = '불러오는 중…'; $('#anissiaMakerList').replaceChildren();
    const data = await window.lilac.anissiaMakers(title, subtitleSearchAnime()).catch(() => null);
    if (anissiaMakerKey !== key) return;
    anissiaMakerData = data || { makers: [] };
  }
  renderAnissiaMakers();
}
function renderAnissiaMakers() {
  const box = $('#anissiaMakers'), makers = anissiaMakerData?.makers || [];
  if (!anissiaMakerData) return;
  box.classList.toggle('hidden', !makers.length || !anissiaChosen());
  $('#anissiaMakerState').textContent = makers.length ? `${makers.length}명` : '';
  const current = currentSubtitle?.source === 'anissia' ? currentSubtitle.label : '';
  $('#anissiaMakerList').replaceChildren(...makers.map(maker => {
    const button = document.createElement('button'); button.type = 'button';
    const reason = maker.support === 'own-source' ? 'Kairan/Csora 소스에서 선택' : maker.support === 'unsupported' ? '지원하지 않는 블로그' : '';
    button.textContent = maker.name; button.title = reason || `${maker.episode}화까지`;
    button.disabled = maker.support !== 'ok'; button.classList.toggle('selected', current.includes(`· ${maker.name} `));
    button.onclick = () => selectAnissiaMaker(maker.name);
    return button;
  }));
}
async function selectAnissiaMaker(name) {
  const title = $('#skipTitle').value.trim(), episode = Number($('#skipEpisode').value) || 1, requestId = playbackRequestId, searchId = ++subtitleSearchId;
  const current = () => requestId === playbackRequestId && searchId === subtitleSearchId;
  $('#subtitleState').textContent = `Anissia · ${name} 자막을 찾는 중...`;
  try {
    const result = await window.lilac.findSubtitle('anissia', title, episode, subtitleSearchAnime(), { maker: name, interactive: true });
    if (!current()) return;
    currentSubtitlePath = result.path; attachSubtitle(result.url, communityLabel('anissia', result), { path: result.path, assUrl: result.assUrl, assPath: result.assPath, fonts: result.fonts, source: 'anissia' });
    renderAnissiaMakers();
  } catch (error) { if (current()) $('#subtitleState').textContent = ipcMessage(error) || `${name}의 ${episode}화 자막을 찾지 못했습니다.`; }
}

// 사용자 지정 블로그 (rust/src/ipc/subfind/blogs.rs): Korean subtitle blogs Anissia does not list, searched for every work
// after the built-in sources. Shown while 블로그 is the chosen source or the playing subtitle; pressing one lists this
// episode's posts there, ✕ takes it off the list, and the form adds one and lists its posts at once.
let blogSubtitleList = null;
const blogChosen = () => openSheet() === 'blog';
async function loadBlogSubtitles(force = false) {
  if (!blogChosen()) { $('#blogSubtitles').classList.add('hidden'); return; }
  if (force || !blogSubtitleList) blogSubtitleList = (await window.lilac.subtitleBlogs().catch(() => null))?.blogs || [];
  renderBlogSubtitles();
}
function renderBlogSubtitles() {
  renderSettingsBlogs();
  $('#blogSubtitles').classList.toggle('hidden', !blogChosen());
  if (!blogChosen() || !blogSubtitleList) return;
  $('#blogSubtitleState').textContent = blogSubtitleList.length ? `${blogSubtitleList.length}개` : '';
  renderBlogResults();
  const current = currentSubtitle?.source === 'blog' ? currentSubtitle.label : '';
  $('#blogSubtitleList').replaceChildren(...blogSubtitleList.map(blog => {
    const item = document.createElement('span'); item.className = 'blog-item';
    const pick = document.createElement('button'); pick.type = 'button'; pick.textContent = blog.name; pick.title = blog.url;
    pick.classList.toggle('selected', current === communityLabel('blog', { maker: blog.name })); pick.onclick = () => searchBlogSubtitles(blog.url, blog.name, true);
    const remove = document.createElement('button'); remove.type = 'button'; remove.className = 'blog-remove'; remove.textContent = '✕';
    remove.setAttribute('aria-label', `${blog.name} 블로그 지우기`); remove.onclick = () => removeSubtitleBlog(blog);
    item.append(pick, remove);
    return item;
  }));
}
// 찾은 자막: the episode's posts on the saved blogs (or the one pressed), listed like Jimaku's files, best first; nothing
// is downloaded until one is put on. The best is put on at once when asked (a blog pressed, one added, or no blog
// subtitle saved for the episode); pressing another post switches to it.
const blogEpisodeKey = () => `${$('#skipTitle').value.trim()}|${Number($('#skipEpisode').value) || 1}|`;
async function searchBlogSubtitles(address = '', name = '', autoPick = true) {
  const context = currentPlaybackContext, title = $('#skipTitle').value.trim(), episode = Number($('#skipEpisode').value) || 1;
  const requestId = playbackRequestId, searchId = ++subtitleSearchId, key = blogEpisodeKey() + address;
  const current = () => requestId === playbackRequestId && searchId === subtitleSearchId;
  context.sheetSource = 'blog'; pressSubtitleSource('blog');
  context.blogResults = { key, items: null, error: '' }; renderSubtitleSheet();
  $('#subtitleState').textContent = name ? `${name}에서 ${episode}화 자막을 찾는 중...` : `사용자 지정 블로그에서 ${episode}화 자막을 찾는 중...`;
  try {
    const found = await window.lilac.searchSubtitleBlogs(title, episode, subtitleSearchAnime(), address ? { blog: address } : {});
    if (!current()) return;
    const items = found?.items || [];
    context.blogResults = { key, items, error: '' }; renderBlogSubtitles();
    $('#subtitleState').textContent = `블로그에서 ${episode}화 자막 ${items.length}개를 찾았어요.`;
    if (autoPick && items.length) await pickBlogResult(items[0], searchId);
  } catch (error) {
    if (!current()) return;
    context.blogResults = { key, items: [], error: ipcMessage(error) || `${episode}화 자막을 찾지 못했습니다.` };
    renderBlogSubtitles(); $('#subtitleState').textContent = context.blogResults.error;
  }
}
async function pickBlogResult(item, searchId = ++subtitleSearchId) {
  const context = currentPlaybackContext, episode = Number($('#skipEpisode').value) || 1, requestId = playbackRequestId;
  const current = () => requestId === playbackRequestId && searchId === subtitleSearchId;
  $('#subtitleState').textContent = `${item.name} 자막을 받는 중...`;
  try {
    const result = item.result || await window.lilac.findSubtitle('blog', item.searchTitle, episode, subtitleSearchAnime(), { blog: item.blog, post: item.post, interactive: true });
    if (!current()) return;
    context.blogPost = item.post; currentSubtitlePath = result.path;
    attachSubtitle(result.url, communityLabel('blog', result), { path: result.path, assUrl: result.assUrl, assPath: result.assPath, fonts: result.fonts, source: 'blog' });
    renderBlogSubtitles();
  } catch (error) { if (current()) $('#subtitleState').textContent = `${item.name}: ${ipcMessage(error) || '자막을 받지 못했습니다.'}`; }
}
function renderBlogResults() {
  const context = currentPlaybackContext, results = context.blogResults?.key?.startsWith(blogEpisodeKey()) ? context.blogResults : null;
  $('#blogResults').classList.toggle('hidden', !results);
  if (!results) { $('#blogResultList').replaceChildren(); return; }
  const items = results.items || [];
  $('#blogResultState').textContent = results.error || (!results.items ? '찾는 중…' : `${items.length}개`);
  const playing = currentSubtitle?.source === 'blog' ? context.blogPost : null;
  $('#blogResultList').replaceChildren(...items.map(item => {
    const button = document.createElement('button'), selected = !!playing && item.post === playing;
    button.type = 'button'; button.className = `track-option${selected ? ' selected' : ''}`; button.setAttribute('aria-pressed', String(selected)); button.title = item.post;
    const name = document.createElement('span'); name.textContent = item.title || item.post;
    const note = document.createElement('small'); note.textContent = [item.name, item.bundle ? '여러 화 묶음' : '', item.result ? '그림 속 파일' : ''].filter(Boolean).join(' · ');
    button.append(name, note); button.onclick = () => pickBlogResult(item);
    return button;
  }));
}
async function removeSubtitleBlog(blog) {
  try {
    blogSubtitleList = (await window.lilac.removeSubtitleBlog(blog.url)).blogs || []; renderBlogSubtitles();
    toast(`${blog.name} 블로그를 목록에서 지웠어요.`); $('#settingsBlogState').textContent = `${blog.name} 블로그를 지웠어요.`;
  } catch (error) { toast(ipcMessage(error)); }
}
// 설정 > 자막 > 블로그 관리 (사용자 지정 블로그, a screen of its own reached from 자막 like 공용 폰트 보관함): the same list, added to, renamed, moved to another address and taken from without
// searching anything. 수정 turns a row into its name and address, saved in its place.
let editingBlogUrl = null;
function blogEditRow(blog) {
  const row = document.createElement('form'); row.className = 'blog-setting-row blog-setting-edit';
  const field = (label, value, placeholder, url) => {
    const input = document.createElement('input'); input.type = 'text'; input.value = value; input.placeholder = placeholder; input.setAttribute('aria-label', label);
    input.autocomplete = 'off'; input.spellcheck = false; if (url) { input.inputMode = 'url'; input.autocapitalize = 'off'; }
    return input;
  };
  const name = field('블로그 이름', blog.name, '블로그 이름'), address = field('블로그 주소', blog.url, '블로그 주소', true);
  const fields = document.createElement('span'); fields.className = 'blog-setting-fields'; fields.append(name, address);
  const save = document.createElement('button'); save.type = 'submit'; save.textContent = '저장';
  const cancel = document.createElement('button'); cancel.type = 'button'; cancel.textContent = '취소';
  cancel.onclick = () => { editingBlogUrl = null; renderSettingsBlogs(); };
  row.onsubmit = async event => {
    event.preventDefault(); save.disabled = true;
    try {
      const updated = await window.lilac.updateSubtitleBlog(blog.url, address.value.trim(), name.value.trim());
      blogSubtitleList = updated.blogs || []; editingBlogUrl = null; renderBlogSubtitles();
      $('#settingsBlogState').textContent = `${updated.blog.name} 블로그를 고쳤어요.`;
    } catch (error) { $('#settingsBlogState').textContent = ipcMessage(error); save.disabled = false; }
  };
  row.onkeydown = event => { if (event.key === 'Escape') cancel.onclick(); };
  const buttons = document.createElement('span'); buttons.className = 'blog-setting-buttons'; buttons.append(save, cancel);
  row.append(fields, buttons);
  return row;
}
function renderSettingsBlogs() {
  const list = blogSubtitleList || [];
  $('#settingsBlogCount').textContent = `${list.length}개`; $('#settingsBlogSummary').textContent = `${list.length}개`;
  if (editingBlogUrl && !list.some(blog => blog.url === editingBlogUrl)) editingBlogUrl = null;
  $('#settingsBlogList').replaceChildren(...list.map(blog => {
    if (blog.url === editingBlogUrl) return blogEditRow(blog);
    const row = document.createElement('div'); row.className = 'blog-setting-row';
    const text = document.createElement('span'); text.className = 'blog-setting-name';
    const name = document.createElement('b'); name.textContent = blog.name;
    const url = document.createElement('small'); url.textContent = blog.url.replace(/^https?:\/\//, '').replace(/\/$/, '');
    text.append(name, url);
    const change = document.createElement('button'); change.type = 'button'; change.textContent = '수정';
    change.setAttribute('aria-label', `${blog.name} 블로그 이름·주소 고치기`);
    change.onclick = () => { editingBlogUrl = blog.url; renderSettingsBlogs(); $('#settingsBlogList .blog-setting-edit input')?.focus(); };
    const drop = document.createElement('button'); drop.type = 'button'; drop.textContent = '지우기';
    drop.setAttribute('aria-label', `${blog.name} 블로그 지우기`); drop.onclick = () => removeSubtitleBlog(blog);
    const buttons = document.createElement('span'); buttons.className = 'blog-setting-buttons'; buttons.append(change, drop);
    row.append(text, buttons);
    return row;
  }));
}
async function refreshSettingsBlogs() { blogSubtitleList = (await window.lilac.subtitleBlogs().catch(() => null))?.blogs || blogSubtitleList || []; renderBlogSubtitles(); }
$('#settingsBlogForm').onsubmit = async event => {
  event.preventDefault();
  const input = $('#settingsBlogUrl'), nameInput = $('#settingsBlogName'), button = $('#settingsBlogForm button'), address = input.value.trim();
  if (!address) { input.focus(); return; }
  button.disabled = true;
  try {
    const added = await window.lilac.addSubtitleBlog(address, nameInput.value.trim());
    blogSubtitleList = added.blogs || []; input.value = ''; nameInput.value = ''; renderBlogSubtitles();
    $('#settingsBlogState').textContent = `${added.blog.name} 블로그를 넣었어요. 다음 자막 찾기부터 이 블로그도 찾아요.`;
  } catch (error) { $('#settingsBlogState').textContent = ipcMessage(error); }
  finally { button.disabled = false; }
};
$$('[data-settings-tab="subtitle"]').forEach(tab => tab.addEventListener('click', refreshSettingsBlogs));
const SETTINGS_BLOG_HELP = $('#settingsBlogState').textContent;
$('#openSubtitleBlogs').onclick = () => {
  window.showSettingsPane?.('blogs', 'subtitle'); $('#settingsBlogState').textContent = SETTINGS_BLOG_HELP;
  const title = $('#settingsDetailTitle'); if (title) title.textContent = '사용자 지정 블로그';
  document.querySelector('main')?.scrollTo({ top: 0 }); refreshSettingsBlogs();
};
refreshSettingsBlogs();
$('#blogSubtitleForm').onsubmit = async event => {
  event.preventDefault();
  const input = $('#blogSubtitleUrl'), address = input.value.trim();
  if (!address) { input.focus(); return; }
  try {
    const added = await window.lilac.addSubtitleBlog(address);
    blogSubtitleList = added.blogs || []; input.value = ''; renderBlogSubtitles();
    searchBlogSubtitles(added.search, added.blog.name, true);
  } catch (error) { toast(ipcMessage(error)); }
};

// Writes one subtitle setting and keeps the settings page controls in step.
function setSubtitleSetting(key, value) {
  localStorage.setItem(key, String(value));
  const page = { subtitleSize: ['#subtitleSize', '#subtitleSizeLabel', v => `${v}%`], subtitleLineHeight: ['#subtitleLineHeight', '#subtitleLineHeightLabel', lineHeightLabel], subtitlePosition: ['#subtitlePosition', '#positionLabel', v => `${v}%`], vttOutline: ['#vttOutline', '#outlineLabel', v => Number(v).toFixed(1)], subtitleSync: ['#subtitleSync', '#subtitleSyncLabel', v => `${v} ms`] }[key];
  if (page) { const [input, label, format] = page; if ($(input)) $(input).value = String(value); if ($(label)) $(label).textContent = format(value); }
  if (key === 'vttBold' && $('#vttBold')) $('#vttBold').checked = Boolean(value);
  syncPlayerSettingsUI();
}
function setSubtitleSync(value) {
  if (String(value).trim() === '' || !Number.isFinite(Number(value))) return false;
  const milliseconds = Math.round(Number(value));
  setSubtitleSetting('subtitleSync', milliseconds);
  window.LilacAss?.setOffset(milliseconds); applyVttLayout(); scheduleCastSubtitleRefresh(true);
  return true;
}

// VTT placement and sync. Android moves the cue baseline up by "자막 위치" percent and shifts every cue by the
// sync offset; the original cue times are kept so repeated changes do not accumulate.
// Android's mpv placement: sub-pos = 100 − 자막 위치 (kept within 55–97), and mpv's 22-pixel bottom margin on a
// 720-line screen below that. Returns the cue's bottom edge in percent of the video height.
function vttBaseline() {
  const position = Number(localStorage.getItem('subtitlePosition') || 15);
  return Math.min(97, Math.max(55, Math.round(100 - position))) - 22 / 720 * 100;
}
// Cues sit on one line (below, or at the top for captions tagged {\an8}), so cues overlapping in time were drawn on
// top of each other (an ASS file's lines turned into VTT, a translation of one). They are flattened once, before any
// sync offset: each stretch of time gets one cue with all lines active then, the earlier line first.
function flattenVttCues(track) {
  if (track.lilacFlat || !track.cues.length) return; track.lilacFlat = true;
  setVttCues(track, flatVttLines([...track.cues].map(cue => ({ start: cue.startTime, end: cue.endTime, text: cue.text }))));
}
// lines: [{start, end, text}] → [{start, end, text, top}] as they are shown.
function flatVttLines(lines) {
  // ASS override tags left in SRT / VTT text (Jimaku files have {\an8} on captions, translations keep them) are not
  // shown: {\an7} {\an8} {\an9} put the cue at the top of the picture, the others are dropped.
  const list = lines.map(({ start, end, text }) => text.includes('{\\')
    ? { start, end, top: /\{\\an[789]\}/.test(text), text: text.replace(/\{\\[^}]*\}/g, '').replace(/^[ \t]+|[ \t]+$/gm, '').trim() }
    : { start, end, top: false, text }).sort((a, b) => a.start - b.start || a.end - b.end);
  // Cues overlapping in time are merged, the top ones and the bottom ones each among themselves.
  const merge = group => {
    const times = [...new Set(group.flatMap(cue => [cue.start, cue.end]))].sort((a, b) => a - b), flat = [];
    for (let i = 0; i < times.length - 1; i++) {
      const start = times[i], stop = times[i + 1], lines = [];
      for (const cue of group) { if (cue.start > start + 1e-6) break; if (cue.end > start + 1e-6 && !lines.includes(cue.text)) lines.push(cue.text); }
      if (!lines.length) continue;
      const text = lines.join('\n'), last = flat[flat.length - 1];
      if (last && last.text === text && Math.abs(last.end - start) < 1e-6) last.end = stop; else flat.push({ start, end: stop, text });
    }
    return flat;
  };
  const overlaps = group => { let end = -1; for (const cue of group) { if (cue.start < end - 0.001) return true; end = Math.max(end, cue.end); } return false; };
  const groups = [list.filter(cue => !cue.top), list.filter(cue => cue.top)];
  if (!groups.some(overlaps)) return list;
  return groups.flatMap((group, top) => merge(group).map(item => ({ ...item, top: Boolean(top) })));
}
// Puts these lines on the track, touching only the cues that differ: a cue that stays (the one on screen while lines
// of a translation come in) is not removed and drawn again. Cues are matched by their times before the sync offset.
function setVttCues(track, lines) {
  const key = (start, end, top, text) => `${start}|${end}|${top ? 1 : 0}|${text}`, wanted = new Map();
  for (const line of lines) if (line.text) wanted.set(key(line.start, line.end, line.top, line.text), line);
  for (const cue of [...track.cues]) { const at = key(cue.lilacStart ?? cue.startTime, cue.lilacEnd ?? cue.endTime, cue.lilacTop, cue.text); if (wanted.has(at)) wanted.delete(at); else track.removeCue(cue); }
  for (const line of wanted.values()) { const cue = new VTTCue(line.start, line.end, line.text); cue.lilacTop = line.top; track.addCue(cue); }
}
function applyVttLayout() {
  const track = $('#video').textTracks[0]; if (!track?.cues) return;
  flattenVttCues(track);
  const line = vttBaseline(), offset = Number(localStorage.getItem('subtitleSync') || 0) / 1000;
  // A subtitle synced while its translation comes in on its cues is shown moved by that fix (see runSubtitleSync).
  // By segments, a cue moves by the shift of the segment its start is in.
  const fix = typeof currentSubtitle !== 'undefined' && currentSubtitle?.timeFix;
  const shiftFor = start => { let shift = fix.segments[0].shift; for (const segment of fix.segments) { if (segment.from <= start + 1e-6) shift = segment.shift; else break; } return shift; };
  const at = (time, start) => !fix ? time : fix.segments?.length > 1 ? time + shiftFor(start) : time * fix.scale + fix.offset;
  for (const cue of track.cues) {
    if (cue.lilacStart === undefined) { cue.lilacStart = cue.startTime; cue.lilacEnd = cue.endTime; }
    cue.startTime = Math.max(0, at(cue.lilacStart, cue.lilacStart) + offset); cue.endTime = Math.max(0, at(cue.lilacEnd, cue.lilacStart) + offset);
    // Top cues (captions, signs) keep a small margin from the top; the rest sit on the subtitle line.
    cue.snapToLines = false; cue.line = cue.lilacTop ? 5 : line; cue.lineAlign = cue.lilacTop ? 'start' : 'end';
    // Chromium translates percentage-positioned cues horizontally again when size < 100,
    // shifting a 90% cue 4.5% to the left. Keep the box full-width; CSS supplies safe text margins.
    cue.size = 100; cue.position = 50; cue.positionAlign = 'center'; cue.align = 'center';
  }
  scheduleCastSubtitleRefresh(false);
  window.LilacNativePlayer?.refreshSubtitles?.();
}

// Android subtitle source chips: switch to that source's subtitle for this episode. A chip whose subtitle was not found
// goes dark again (the one on screen is lit); a chip with a list to pick from (Jimaku, Re:Anime tracks, Anissia makers)
// stays lit while its list is open.
async function selectSubtitleSource(source) {
  await switchSubtitleSource(source);
  const context = currentPlaybackContext;
  if (context.pressedSource === source && context.pressedFor === currentSubtitle && !['jimaku', 'reanime', 'anissia', 'blog'].includes(source)) { context.pressedSource = null; renderSubtitleSheet(); }
}
// Each chip press or Anissia maker pick starts a new search: a slower earlier search (Kairan, then Csora at once) must
// not put its subtitle over the one asked for last.
let subtitleSearchId = 0;
async function switchSubtitleSource(source) {
  ++subtitleSearchId;
  // Jimaku is picked by hand per episode (a list of files), so it is not kept as the default source.
  if (source === 'jimaku') { openJimaku(); return; }
  // Whisper: the episode's speech recognized on this PC (src/whisper.js); pressed while it runs, it stops.
  if (source === 'whisper') { currentPlaybackContext.sheetSource = null; startWhisper(true); return; }
  // AI 번역: the episode's machine translation, else one made now from the best source (Jimaku, then the site's Japanese
  // and English tracks), with the side 자막 자동 번역 picks or whichever is set up; the series goes on in it. Not kept as
  // the default source (each episode's translation is looked for first anyway).
  if (source === 'ai') {
    const key = subtitleStoreKey(), requestId = playbackRequestId; currentPlaybackContext.sheetSource = null; pressSubtitleSource('ai'); preferAiSubtitle(true); renderSubtitleSheet();
    const translated = (key ? await window.lilac.savedSubtitles(key).catch(() => []) : []).find(item => item.source === 'gemini');
    if (translated) { applySavedSubtitle(translated); return; }
    translationSettings = await window.lilac.geminiSettings().catch(() => translationSettings);
    const provider = autoTranslateProvider() || autoProvider();
    if (!provider) { toast('설정 > 자막 자동 번역에서 번역 API 키나 로컬 AI 모델을 먼저 준비해 주세요.'); return; }
    if (!await autoTranslate(() => requestId !== playbackRequestId, true, provider) && requestId === playbackRequestId) $('#subtitleState').textContent = '번역할 자막(Jimaku, 일본어·영어 트랙)이 없습니다.';
    return;
  }
  // The list of a source with several to pick from opens under the chips.
  currentPlaybackContext.sheetSource = ['reanime', 'anissia', 'blog'].includes(source) ? source : null; pressSubtitleSource(source); renderSubtitleSheet();
  if (KOREAN_SOURCES.includes(source)) preferAiSubtitle(false); // back to a Korean subtitle (see prefersAiSubtitle)
  localStorage.setItem('subtitleSource', source);
  if ($('#subtitleSource')) { $('#subtitleSource').value = settingsSubtitleSource(); syncSettingChoices(); }
  syncPlayerSettingsUI();
  const key = subtitleStoreKey(), saved = key ? await window.lilac.savedSubtitles(key).catch(() => []) : [], requestId = playbackRequestId;
  // Re:Anime / Miruro: the site's own subtitle, never a machine translation (that is the AI 번역 chip): its Korean track,
  // else its best other track (Japanese, then the English dialogue), the rest listed under the chip. Pressing it ends a
  // series watched in machine translation (see prefersAiSubtitle), so its next episodes open with the site's track too.
  if (source === 'reanime') {
    preferAiSubtitle(false);
    const tracks = currentPlaybackContext.subtitleTracks || [], korean = tracks.find(isKoreanTrack);
    if (korean) { selectSubtitleTrack(korean); return; }
    const track = translationSourceTrack() || tracks[0];
    if (track) selectSubtitleTrack(track); else $('#subtitleState').textContent = `${trackSourceLabel()} 자막 트랙이 없습니다.`;
    return;
  }
  const entry = saved.find(item => item.source === source);
  // 블로그: every saved blog's posts for the episode, listed (the form is what to use while none is added). A blog
  // subtitle saved for the episode goes on meanwhile and stays; else the best found does.
  if (source === 'blog') {
    if (entry) applySavedSubtitle(entry);
    await loadBlogSubtitles();
    if (!blogSubtitleList?.length) { $('#subtitleState').textContent = '자막을 올리는 블로그 주소를 넣어 주세요.'; $('#blogSubtitleUrl').focus(); return; }
    const results = currentPlaybackContext.blogResults;
    if (results?.key === blogEpisodeKey() && results.items?.length) { renderBlogSubtitles(); return; }
    await searchBlogSubtitles('', '', !entry);
    return;
  }
  if (entry) { applySavedSubtitle(entry); return; }
  if (source === 'kairan' || source === 'csora' || source === 'anissia' || source === 'aniall') {
    const title = $('#skipTitle').value.trim(), episode = Number($('#skipEpisode').value) || 1, requestId = playbackRequestId, searchId = subtitleSearchId;
    const current = () => requestId === playbackRequestId && searchId === subtitleSearchId;
    $('#subtitleState').textContent = `${SUBTITLE_SOURCE_LABELS[source]} 자막을 찾는 중...`;
    try { const result = await window.lilac.findSubtitle(source, title, episode, subtitleSearchAnime(), { interactive: true }); if (!current()) return; currentSubtitlePath = result.path; attachSubtitle(result.url, communityLabel(source, result), { path: result.path, assUrl: result.assUrl, assPath: result.assPath, fonts: result.fonts, source }); }
    catch (error) { if (current()) $('#subtitleState').textContent = ipcMessage(error) || `${SUBTITLE_SOURCE_LABELS[source]} 자막을 찾지 못했습니다.`; }
    return;
  }
  const own = currentPlaybackContext.streamSubtitle;
  if (source === 'linkkf' && own) { attachSubtitle(own.src, own.label, { ...own.options, saved: true }); return; }
  if (source === 'user') { $('#openSubtitle').click(); return; }
  $('#subtitleState').textContent = '이 소스로 저장된 자막이 없습니다.';
}

// Quality: the HLS variants of the current stream (Android lists the parsed stream qualities).
function qualityLabel(level) { return level?.height ? `${level.height}p` : level?.bitrate ? `${Math.round(level.bitrate / 1000)}kbps` : '화질'; }
function applyDefaultQuality() {
  if (!hlsPlayer?.levels?.length) return;
  const wanted = parseInt(localStorage.getItem('defaultQuality') || '1080p', 10);
  if (!wanted) { hlsPlayer.currentLevel = -1; return; }
  const levels = hlsPlayer.levels.map((level, index) => ({ index, height: level.height || 0 }));
  const exact = levels.find(level => level.height === wanted);
  const below = levels.filter(level => level.height && level.height <= wanted).sort((a, b) => b.height - a.height)[0];
  const choice = exact || below;
  if (choice) hlsPlayer.currentLevel = choice.index;
}
// Animenosub / Miruro video servers ("SUB - Moon", "RAW - anikoto HD-2"…). 자동 = RAW under a Korean subtitle, else SUB;
// a picked server is kept for later episodes of that source. Changing it reloads the episode at the same point.
// Servers are grouped by kind (Miruro offers a dozen): 자동 and one chip per kind, and the servers of one kind under
// them, first the kind playing now. Names lose the kind prefix ("SUB - animepahe animepahe" -> animepahe).
const SERVER_KINDS = { sub: ['SUB · 영어 자막', '영어 자막이 영상에 박혀 있어요. 한국어 자막을 입히면 겹쳐 보여요.'], soft: ['SOFT · 자막 따로', '자막 없는 영상에 자막을 따로 입혀요. 자막 트랙을 바꾸거나 한국어로 번역할 수 있어요.'], raw: ['RAW · 자막 없음', '자막이 없는 원본이에요. 한국어 자막을 입혀 보기에 좋아요.'], dub: ['DUB · 영어 더빙', '영어 더빙이에요.'] };
let openServerKind = '';
const serverKind = server => String(server.kind || server.label.split(/\s*-\s*/)[0] || '').toLowerCase();
function serverName(server) {
  const name = server.label.replace(/^[A-Za-z]+\s*-\s*/, ''), words = name.split(/\s+/);
  return words.length === 2 && words[0].toLowerCase() === words[1].toLowerCase() ? words[0] : name;
}
function renderVideoServers() {
  const servers = currentPlaybackContext.videoServers || [], box = $('#psServers'), list = $('#psServerList');
  box.classList.toggle('hidden', servers.length < 2); if (servers.length < 2) { list.replaceChildren(); return; }
  const picked = localStorage.getItem(videoServerKey(currentPlaybackContext.episode?.provider)) || '', playing = currentPlaybackContext.videoServer || '';
  const kinds = [...new Set(servers.map(serverKind))].sort((a, b) => Object.keys(SERVER_KINDS).indexOf(a) - Object.keys(SERVER_KINDS).indexOf(b));
  if (!kinds.includes(openServerKind)) openServerKind = serverKind(servers.find(server => server.label === playing) || servers[0]);
  $('#psServerNote').textContent = `재생 중: ${playing || '-'}`;
  const chip = (text, className, onclick) => { const button = document.createElement('button'); button.type = 'button'; button.textContent = text; button.className = className; button.onclick = onclick; return button; };
  const kindRow = document.createElement('div'); kindRow.className = 'ps-chips ps-server-kinds';
  kindRow.append(chip('자동 (추천)', picked ? '' : 'selected', () => selectVideoServer('')),
    ...kinds.map(kind => { const button = chip(SERVER_KINDS[kind]?.[0] || kind.toUpperCase(), kind === openServerKind ? 'open' : '', () => { openServerKind = kind; renderVideoServers(); }); button.setAttribute('aria-expanded', String(kind === openServerKind)); return button; }));
  const group = document.createElement('div'); group.className = 'ps-chips ps-server-group';
  group.append(...servers.filter(server => serverKind(server) === openServerKind).map(server => { const button = chip(serverName(server), [server.label === picked ? 'selected' : '', server.label === playing ? 'playing' : ''].join(' ').trim(), () => selectVideoServer(server.label)); button.title = server.label; return button; }));
  const note = document.createElement('small'); note.className = 'ps-note'; note.textContent = SERVER_KINDS[openServerKind]?.[1] || '';
  list.replaceChildren(kindRow, group, note);
}
function selectVideoServer(label) {
  const context = currentPlaybackContext, video = $('#video'), episode = context.episode, key = videoServerKey(episode?.provider);
  if (label) localStorage.setItem(key, label); else localStorage.removeItem(key);
  if (!episode || (label && label === context.videoServer)) { renderVideoServers(); return; }
  const duration = playbackDuration(), resumeProgress = duration ? Math.min(94, video.currentTime / duration * 100) : 0, title = context.subtitleTitle || $('#skipTitle').value.trim();
  const { videoServers, videoServer, resolving, currentUrl, miruroFailedServers, ...keep } = context;
  resolveIntoPlayer(() => window.lilac.providerResolve(episode), `${title} · ${episodeTitle(episode)}`, { ...keep, resumeProgress }, title, Number($('#skipEpisode').value) || episode.number || 1);
}

// A connected playlist is not proof that its segments will keep arriving. If a Miruro
// stream stops making progress while playing, try another server at the same position.
let miruroStall = { context: null, position: 0, since: 0 }, miruroSwitching = false;
async function recoverMiruroServer() {
  const context=currentPlaybackContext,video=$('#video');
  if(miruroSwitching||context.episode?.provider!=='miruro'||context.offline||context.resolving||!context.videoServer)return false;
  const failed=[...new Set([...(context.miruroFailedServers||[]),context.videoServer])];
  const dubbed=(context.videoServers||[]).find(server=>server.label===context.videoServer)?.kind==='dub';
  if(failed.length>2||!(context.videoServers||[]).some(server=>!failed.includes(server.label)&&(server.kind==='dub')===dubbed))return false;
  const duration=playbackDuration(),resumeProgress=duration?Math.min(94,video.currentTime/duration*100):0,title=context.subtitleTitle||$('#skipTitle').value.trim();
  const {videoServers,videoServer,resolving,currentUrl,...keep}=context;
  miruroSwitching=true;$('#downloadStatus').textContent='영상 서버가 느려 다른 서버로 연결하는 중...';
  try{await resolveIntoPlayer(()=>window.lilac.providerResolve(context.episode),`${title} · ${episodeTitle(context.episode)}`,{...keep,miruroFailedServers:failed,resumeProgress,resumeSeconds:video.currentTime},title,context.episode.number||1);return true}
  finally{miruroSwitching=false;miruroStall={context:null,position:0,since:0}}
}
setInterval(()=>{
  const context=currentPlaybackContext,video=$('#video'),now=Date.now();
  if(context!==miruroStall.context||video.paused||video.seeking||video.ended||context.resolving||context.offline||context.episode?.provider!=='miruro'||!$('#playerView').classList.contains('active')){
    miruroStall={context,position:video.currentTime,since:now};return;
  }
  if(Math.abs(video.currentTime-miruroStall.position)>.1){miruroStall.position=video.currentTime;miruroStall.since=now;return}
  if(video.readyState<3&&now-miruroStall.since>=15000){miruroStall.since=now;recoverMiruroServer().catch(()=>{})}
},1000);

function renderQualityChoices() {
  const nativeOn = Boolean(window.LilacNativePlayer?.active?.());
  const nativeState = nativeOn ? window.LilacNativePlayer.qualityState() : null;
  const levels = nativeOn ? (nativeState?.levels || []) : (hlsPlayer?.levels || []), box = $('#psQuality'), list = $('#psQualityList');
  box.classList.toggle('hidden', levels.length < 2); if (levels.length < 2) { list.replaceChildren(); return; }
  const current = nativeOn ? (nativeState?.manualLevel ?? -1) : (hlsPlayer.manualLevel ?? hlsPlayer.currentLevel);
  const autoOn = nativeOn ? current === -1 : hlsPlayer.autoLevelEnabled;
  const options = [{ index: -1, label: 'Auto' }, ...levels.map((level, index) => ({ index: nativeOn ? level.index : index, label: qualityLabel(level), height: level.height || 0 })).sort((a, b) => b.height - a.height)];
  list.replaceChildren(...options.map(option => {
    const button = document.createElement('button'); button.type = 'button'; button.textContent = option.label;
    button.classList.toggle('selected', option.index === current || (option.index === -1 && autoOn));
    button.onclick = () => {
      if (nativeOn) window.LilacNativePlayer.setQuality(option.index);
      else hlsPlayer.currentLevel = option.index;
      localStorage.setItem('defaultQuality', option.index === -1 ? 'Auto' : option.label);
      if ($('#defaultQuality') && [...$('#defaultQuality').options].some(item => item.value === localStorage.getItem('defaultQuality'))) { $('#defaultQuality').value = localStorage.getItem('defaultQuality'); syncSettingChoices(); }
      renderQualityChoices();
    };
    return button;
  }));
}

// Previous / next episode (Android switchEpisode). Autoplay uses the same path.
// The playing episode in the list: by its own address first (url, Linkkf token, id), so a sub and a dub of one number stay
// apart, then by number (Linkkf episodes saved before they had one are numbered by name).
function episodeIndex(episodes, current) {
  const list = episodes || [], ref = current ? episodeRef(current) : '', number = episodeNumberOf(current);
  const index = ref ? list.findIndex(ep => episodeRef(ep) === ref) : -1;
  return index >= 0 || number == null ? index : list.findIndex(ep => episodeNumberOf(ep) === number && !ep.dub === !current.dub);
}
// Lists with a sub and a dub of each number (Animenosub) step to the next episode of the same kind.
function siblingEpisode(step) {
  const list = currentPlaybackContext.seriesEpisodes || [], current = currentPlaybackContext.episode, index = episodeIndex(list, current);
  if (index < 0) return null;
  for (let i = index + step; i >= 0 && i < list.length; i += step) if (!list[i].dub === !current.dub) return list[i];
  return null;
}
function updateEpisodeButtons() {
  $('#previousEpisode').disabled = !siblingEpisode(-1); $('#nextEpisode').disabled = !siblingEpisode(1);
  $('#episodeListButton').classList.toggle('hidden', (currentPlaybackContext.seriesEpisodes || []).length < 2);
  if (episodePanelOpen()) renderEpisodePanel();
}

// 회차 목록 (Wavve's 에피소드 panel): every episode of the work, to jump to any of them from the player, and from a card
// of 이어서 보기 on the home page (see openContinueEpisodes) without opening the work's page. Each row has how far it was
// watched (시청 기록); the order (첫회부터 / 최신회부터) is remembered for both.
const episodeHistoryProgress = ep => { const ref = episodeRef(ep); return Number(state.history.find(item => item.episode && episodeRef(item.episode) === ref)?.progress) || 0; };
const episodesNewestFirst = () => { try { return localStorage.getItem('episodePickerNewestFirst') === 'true'; } catch { return false; } };
// Pictures for the episodes the source gives none (AniList's or Kitsu's, by the work; see episodeThumbnails in main.cjs): asked
// once a work, the list drawn again (where it was scrolled to) when they come.
const episodeThumbs = new Map();
function episodeThumbsFor(anime) {
  const key = `${anime.provider}|${anime.id ?? anime.mal_id}`;
  if (!episodeThumbs.has(key)) {
    const entry = { map: null }, fields = ['provider', 'id', 'mal_id', 'anilistId', 'malId', 'title', 'title_english', 'title_japanese', 'romaji'];
    entry.promise = window.lilac.episodeThumbnails(Object.fromEntries(fields.map(field => [field, anime[field] ?? null]))).catch(() => ({})).then(map => { entry.map = map || {}; return entry.map; });
    episodeThumbs.set(key, entry);
  }
  return episodeThumbs.get(key);
}
// current: the episode playing (not picked again), or with pickCurrent the one last watched (picked to resume it).
function renderEpisodePicks(list, options) {
  const { episodes, current, onPick, anime, currentLabel = '재생 중', pickCurrent = false, refresh = false } = options;
  const playing = current ? episodeIndex(episodes, current) : -1, order = episodes.map((_, i) => i), scroll = list.scrollTop;
  const thumbs = anime && episodes.some(ep => !/^https?:/.test(ep.thumbnail || '')) ? episodeThumbsFor(anime) : null, token = list.dataset.thumbToken = String(Math.random());
  if (thumbs && !thumbs.map) thumbs.promise.then(map => { if (list.isConnected && list.dataset.thumbToken === token && Object.keys(map).length) renderEpisodePicks(list, { ...options, refresh: true }); });
  if (episodesNewestFirst()) order.reverse();
  list.replaceChildren(...order.map(i => {
    const ep = episodes[i], button = document.createElement('button'), progress = Math.min(100, episodeHistoryProgress(ep));
    const title = ep.title && ep.title !== `Episode ${ep.number}` ? ep.title : '', saved = jobByRef(episodeRef(ep))?.status === 'completed';
    const meta = [i === playing ? currentLabel : '', ep.dub ? '더빙' : '', ep.airedDate ? ep.airedDate.split('T')[0] : '', saved ? '저장됨' : '', ep.playable === false ? '재생 불가' : ''].filter(Boolean).join(' · ');
    button.type = 'button'; button.className = `episode-pick${i === playing ? ' current' : ''}`; button.disabled = ep.playable === false || (i === playing && !pickCurrent);
    // With a picture (Re:Anime) the row is the picture, its number and title beside it, the watched part under the picture.
    const bar = progress > 0 ? `<span class="episode-pick-progress"><i style="width:${progress}%"></i></span>` : '', thumb = /^https?:/.test(ep.thumbnail || '') ? ep.thumbnail : thumbs?.map?.[episodeNumberOf(ep)] || '';
    button.innerHTML = `${thumb ? `<span class="episode-pick-thumb">${bar}</span>` : ''}${thumb ? '' : `<span class="episode-pick-number">${escapeHtml(episodeTitle(ep))}</span>`}<span class="episode-pick-copy">${thumb ? `<b>${escapeHtml(title || episodeTitle(ep))}</b><small>${escapeHtml([title ? episodeTitle(ep) : '', meta].filter(Boolean).join(' · '))}</small>` : `${title ? `<b>${escapeHtml(title)}</b>` : ''}${meta ? `<small>${escapeHtml(meta)}</small>` : ''}`}</span>${thumb ? '' : bar}`;
    if (thumb) { button.classList.add('with-thumb'); setBackgroundImage(button.querySelector('.episode-pick-thumb'), thumb); }
    button.onclick = () => onPick(ep);
    return button;
  }));
  if (refresh) list.scrollTop = scroll; else list.querySelector('.current')?.scrollIntoView({ block: 'center' });
}
function setEpisodeOrderButtons() { $$('.episode-order').forEach(button => { button.textContent = episodesNewestFirst() ? '최신회부터' : '첫회부터'; }); }
$$('.episode-order').forEach(button => button.onclick = () => {
  try { localStorage.setItem('episodePickerNewestFirst', String(!episodesNewestFirst())); } catch { /* the order is only a convenience */ }
  setEpisodeOrderButtons(); if (episodePanelOpen()) renderEpisodePanel(); if ($('#episodeSheet').open) renderContinueEpisodes();
});
setEpisodeOrderButtons();
function episodePanelOpen() { return $('#episodePanel').classList.contains('open'); }
function renderEpisodePanel() {
  const episodes = currentPlaybackContext.seriesEpisodes || [];
  $('#episodePanelCount').textContent = `${currentPlaybackContext.subtitleTitle || ''}${episodes.length ? ` · ${episodes.length}화` : ''}`;
  renderEpisodePicks($('#episodePanelList'), { episodes, current: currentPlaybackContext.episode, anime: currentPlaybackContext.anime, onPick: episode => { openEpisodePanel(false); playSiblingEpisode(episode); } });
}
function openEpisodePanel(open, controls = true) {
  const panel = $('#episodePanel'); if (!open && !episodePanelOpen()) return;
  if (open) { finishSpaceHold(false); openPlayerSettings(false); }
  panel.classList.toggle('open', open); panel.setAttribute('aria-hidden', String(!open));
  $('#episodeListButton').setAttribute('aria-expanded', String(open));
  if (open) { renderEpisodePanel(); if (usingKeyboard) ($('#episodePanelList .current') || $('#episodePanelList button:not(:disabled)'))?.focus({ preventScroll: true }); }
  if (controls) showPlayerControls();
}
$('#episodeListButton').onclick = () => openEpisodePanel(!episodePanelOpen());
$('#closeEpisodePanel').onclick = () => { openEpisodePanel(false); $('#episodeListButton').focus(); };
$('#episodePanel').addEventListener('pointerdown', event => event.stopPropagation());
async function playSiblingEpisode(episode) {
  if (!episode) return;
  const episodes = currentPlaybackContext.seriesEpisodes || [], title = currentPlaybackContext.subtitleTitle || $('#playerTitle').textContent.split(' · ')[0];
  const context = { episode, subtitleTitle: title, image: currentPlaybackContext.image || '', seriesEpisodes: episodes, comparisonEpisodes: nearbyEpisodes(episodes, episode), resolveKind: currentPlaybackContext.resolveKind, anime: currentPlaybackContext.anime };
  $('#downloadStatus').textContent = `${episodeTitle(episode)}를 준비하는 중...`;
  await resolveIntoPlayer(() => context.resolveKind === 'linkkf' ? window.lilac.linkkfResolve(episode) : window.lilac.providerResolve(episode), `${title} · ${episodeTitle(episode)}`, context, title, episodeNumberOf(episode) || 1);
}

// Explicit seeks let the viewer watch the destination segment until they leave it.
function seekPlayer(time) {
  if (!Number.isFinite(time)) return;
  autoSkipState.manualSeekTime = time;
  $('#video').currentTime = time;
}
// ← / → and 0-9 say where they went with a small hint at that side of the picture (presses in a row add up: +30초)
// instead of bringing up the whole control bar over the episode.
let seekHint = null;
function showSeekHint(seconds, time) {
  const el = $('#playerSeekHint'); if (!el) return;
  const now = Date.now(), side = seconds == null ? 'jump' : seconds < 0 ? 'back' : 'forward';
  const total = side !== 'jump' && seekHint?.side === side && now - seekHint.at < 1000 ? seekHint.total + seconds : seconds;
  clearTimeout(seekHint?.timer);
  el.replaceChildren(...(side === 'jump' ? [] : [Object.assign(document.createElement('b'), { textContent: `${total > 0 ? '+' : '−'}${Math.abs(total)}초` })]), Object.assign(document.createElement('span'), { textContent: formatTime(time) }));
  el.className = `player-seek-hint ${side}`; void el.offsetWidth; el.classList.add('show');
  seekHint = { side, total, at: now, timer: setTimeout(() => { el.classList.remove('show'); seekHint = null; }, 800) };
}
function resetAutoSkipState() {
  Object.assign(autoSkipState, { enteredKey: null, enteredAt: 0, pausedAt: null, skippedKey: null, manualSeekTime: null });
}

function pauseAutoSkipClock() {
  if (autoSkipState.enteredKey !== null && autoSkipState.pausedAt == null) autoSkipState.pausedAt = Date.now();
}
function resumeAutoSkipClock() {
  if (autoSkipState.pausedAt != null) {
    autoSkipState.enteredAt += Date.now() - autoSkipState.pausedAt;
    autoSkipState.pausedAt = null;
  }
}

// The skip pill stays visible for 2.5 s, excluding time spent paused.
function updateSkipState(video) {
  const showButton = playerFlag('playerSkipButton');
  $('#skipNow').classList.toggle('hidden', !activeSkip || !showButton);
  if (!activeSkip) { autoSkipState.enteredKey = null; autoSkipState.pausedAt = null; autoSkipState.skippedKey = null; autoSkipState.manualSeekTime = null; return; }
  if (autoSkipState.enteredKey !== activeSkipKey) { autoSkipState.enteredKey = activeSkipKey; autoSkipState.enteredAt = Date.now(); autoSkipState.pausedAt = video.paused ? Date.now() : null; autoSkipState.skippedKey = null; }
  const manualTime = autoSkipState.manualSeekTime;
  const manuallyEntered = manualTime !== null && manualTime >= activeSkip.startTime && manualTime < activeSkip.endTime;
  if (!manuallyEntered) autoSkipState.manualSeekTime = null;
  if (!video.paused && !manuallyEntered && playerFlag('playerAutoSkip', false) && autoSkipState.skippedKey !== activeSkipKey && Date.now() - autoSkipState.enteredAt >= 2500 && activeSkip.endTime > video.currentTime) {
    autoSkipState.skippedKey = activeSkipKey; video.currentTime = activeSkip.endTime;
  }
}

function setPlayerLocked(locked) {
  if (locked) finishSpaceHold(false);
  playerLocked = locked; clearTimeout(unlockTimer);
  $('#immersivePlayer').classList.toggle('locked', locked);
  $('#unlockPlayer').classList.add('hidden');
  if (locked) { openPlayerSettings(false); $('#immersivePlayer').classList.remove('controls-visible'); $('#video').focus?.(); }
  else showPlayerControls();
}
function flashUnlockButton() { $('#unlockPlayer').classList.remove('hidden'); clearTimeout(unlockTimer); unlockTimer = setTimeout(() => $('#unlockPlayer').classList.add('hidden'), 3000); }

function setPlayerWindowed() { $('#immersivePlayer').classList.toggle('windowed', !playerWindowFullscreen); }
// The window's minimize / maximize / close buttons follow the player's controls while it plays in a window: shown with
// them (white, on the video) and hidden with them; on a locked screen they come with the unlock button (a click shows
// it for a few seconds). Anywhere else they are the theme's.
let windowButtonsMode = '';
function syncWindowButtons() {
  const player = $('#immersivePlayer'), inPlayer = document.body.classList.contains('player-mode') && player.classList.contains('windowed');
  // Off the player, a dark page shows them clear over the OTT header and hero.
  const mode = !inPlayer ? (document.body.classList.contains('light') ? 'page' : 'player') : (player.classList.contains('locked') ? !$('#unlockPlayer').classList.contains('hidden') : player.classList.contains('controls-visible')) ? 'player' : 'hidden';
  if (mode !== windowButtonsMode) { windowButtonsMode = mode; window.lilac.setWindowButtons?.(mode); }
}
new MutationObserver(syncWindowButtons).observe($('#immersivePlayer'), { attributes: true, attributeFilter: ['class'] });
new MutationObserver(syncWindowButtons).observe(document.body, { attributes: true, attributeFilter: ['class'] });
new MutationObserver(syncWindowButtons).observe($('#unlockPlayer'), { attributes: true, attributeFilter: ['class'] });
// Only a click brings the controls (and with them the window buttons) back; moving the mouse does not. While they are
// shown, a pointer moving over them (not over the bare video) keeps them from hiding under it. The cursor itself shows
// whenever the mouse moves and hides after two still seconds, controls or not. Only real movement counts: some mice
// report a move without moving.
let lastPointer = '', cursorTimer = null;
$('#immersivePlayer').addEventListener('mousemove', event => {
  const at = `${event.screenX},${event.screenY}`; if (at === lastPointer) return; lastPointer = at;
  const player = $('#immersivePlayer');
  player.classList.add('cursor-visible'); clearTimeout(cursorTimer); cursorTimer = setTimeout(() => player.classList.remove('cursor-visible'), 2000);
  if (!playerLocked && event.target !== $('#video') && player.classList.contains('controls-visible')) showPlayerControls();
}, { passive: true });

// --- Seek bar preview -----------------------------------------------------------------------
// The picture at the place under the pointer on the seek bar, above it with its time. A second, muted video reads the
// episode: a stream through its own hls.js at the lowest quality, loading only the segment it is moved to (the proxy
// serves those behind the player and fetches nothing ahead for them, see flix-proxy.cjs). Each picture is kept by its
// 5-second slot, so going back over the bar shows it at once. A new source starts over.
const SEEK_PREVIEW_SLOT = 5, SEEK_PREVIEW_W = 384, SEEK_PREVIEW_H = 216;
const seekPreview = { video: null, hls: null, loading: false, source: '', frames: new Map(), kept: 0, wanted: null, timer: 0, box: null, filling: false };
function seekPreviewBox() {
  if (seekPreview.box) return seekPreview.box;
  const box = document.createElement('div'); box.className = 'seek-preview'; box.setAttribute('aria-hidden', 'true');
  box.innerHTML = `<canvas width="${SEEK_PREVIEW_W}" height="${SEEK_PREVIEW_H}"></canvas><span></span>`;
  $('#playerSeek').before(box);
  return seekPreview.box = box;
}
// The address the player is reading: hls.js's playlist, or a plain file (not a blob, which only the player can read).
function seekPreviewSource() {
  if (hlsPlayer) return hlsPlayer.url || '';
  const src = $('#video').currentSrc || '';
  return src.startsWith('blob:') ? '' : src;
}
function resetSeekPreview() {
  clearTimeout(seekPreview.timer); seekPreview.hls?.destroy(); seekPreview.hls = null; seekPreview.loading = false;
  if (seekPreview.video) { seekPreview.video.removeAttribute('src'); seekPreview.video.load(); }
  seekPreview.source = ''; seekPreview.frames.clear(); seekPreview.wanted = null;
}
function seekPreviewVideo(source) {
  if (seekPreview.source === source && seekPreview.video) return seekPreview.video;
  // The slot the pointer rests on stays wanted: the first picture of a new source was kept but never shown (black box).
  const wanted = seekPreview.wanted;
  resetSeekPreview(); seekPreview.source = source; seekPreview.wanted = wanted;
  const video = seekPreview.video ||= Object.assign(document.createElement('video'), { muted: true, preload: 'auto', playsInline: true });
  // Its first picture comes without a seek when asked at 0 s.
  video.onseeked = video.onloadeddata = () => keepSeekPreviewFrame(video);
  if (hlsPlayer && window.Hls?.isSupported()) {
    const hls = seekPreview.hls = new Hls({
      enableWorker: true, autoStartLoad: false, startLevel: 0, maxBufferLength: 2, maxMaxBufferLength: 4, backBufferLength: 0, maxBufferSize: 8 * 1024 * 1024,
      xhrSetup: (xhr, url) => { if (/^http:\/\/127\.0\.0\.1:\d+\/__flix\//i.test(url)) xhr.open('GET', `${url}${url.includes('?') ? '&' : '?'}lilac-preview=1`, true); },
    });
    hls.on(Hls.Events.MANIFEST_PARSED, () => { hls.autoLevelCapping = 0; startSeekPreviewLoad(); });
    hls.loadSource(source); hls.attachMedia(video);
  } else video.src = source;
  return video;
}
// Loading starts at the slot asked for once the playlist is read: asked before, hls.js loads the episode's first segment
// ahead of it (on Re:Anime a second segment fetch, about 2.5 s).
function startSeekPreviewLoad() {
  const hls = seekPreview.hls;
  if (!hls || seekPreview.loading || seekPreview.wanted == null || !hls.levels?.length) return;
  seekPreview.loading = true; hls.startLoad(Math.min(seekPreview.wanted * SEEK_PREVIEW_SLOT, Math.max(0, playbackDuration() - 0.5)));
}
// The picture just sought to, letterboxed into its slot's canvas (shown as is; a picture from another site can still be
// drawn, only not read back).
function keepSeekPreviewFrame(video) {
  if (!video.videoWidth) return;
  const slot = Math.round(video.currentTime / SEEK_PREVIEW_SLOT), canvas = document.createElement('canvas');
  canvas.width = SEEK_PREVIEW_W; canvas.height = SEEK_PREVIEW_H;
  const ctx = canvas.getContext('2d'), scale = Math.min(SEEK_PREVIEW_W / video.videoWidth, SEEK_PREVIEW_H / video.videoHeight);
  const width = video.videoWidth * scale, height = video.videoHeight * scale;
  ctx.fillStyle = '#000'; ctx.fillRect(0, 0, SEEK_PREVIEW_W, SEEK_PREVIEW_H);
  try { ctx.drawImage(video, (SEEK_PREVIEW_W - width) / 2, (SEEK_PREVIEW_H - height) / 2, width, height); } catch { return; }
  seekPreview.frames.set(slot, canvas); seekPreview.kept++;
  if (seekPreview.frames.size > 600) seekPreview.frames.delete(seekPreview.frames.keys().next().value);
  if (slot === seekPreview.wanted) paintSeekPreview(canvas);
}
function paintSeekPreview(frame) {
  const canvas = seekPreviewBox().querySelector('canvas'), ctx = canvas.getContext('2d');
  ctx.fillStyle = '#000'; ctx.fillRect(0, 0, canvas.width, canvas.height);
  if (frame) ctx.drawImage(frame, 0, 0);
}
function showSeekPreview(event) {
  const seek = $('#playerSeek'), rect = seek.getBoundingClientRect(), duration = playbackDuration(), box = seekPreviewBox();
  if (!duration || !rect.width || playerLocked) { box.classList.remove('show'); return; }
  const ratio = Math.min(1, Math.max(0, (event.clientX - rect.left) / rect.width)), time = ratio * duration;
  const half = SEEK_PREVIEW_W / 4 + 4; // the box is drawn at half its canvas size
  box.style.left = `${seek.offsetLeft + Math.min(rect.width - half, Math.max(half, ratio * rect.width))}px`;
  box.querySelector('span').textContent = formatTime(time);
  box.classList.add('show');
  const source = seekPreviewSource();
  box.classList.toggle('no-frame', !source);
  if (!source) return;
  if (source !== seekPreview.source) resetSeekPreview();
  const slot = Math.round(time / SEEK_PREVIEW_SLOT);
  if (slot === seekPreview.wanted) return;
  seekPreview.wanted = slot;
  const kept = seekPreview.frames.get(slot);
  paintSeekPreview(kept || nearSeekPreviewFrame(slot));
  clearTimeout(seekPreview.timer);
  // Asked for only once the pointer rests a moment, so sweeping across the bar loads nothing on the way.
  if (!kept) seekPreview.timer = setTimeout(() => {
    const video = seekPreviewVideo(source);
    startSeekPreviewLoad();
    video.currentTime = Math.min(slot * SEEK_PREVIEW_SLOT, Math.max(0, duration - 0.5));
  }, 120);
}
// The playlist is read as soon as the pointer reaches the bar, before it rests anywhere.
$('#playerSeek').addEventListener('pointerenter', () => {
  const source = seekPreviewSource();
  if (!source || playerLocked || !playbackDuration()) return;
  if (source !== seekPreview.source) resetSeekPreview();
  seekPreviewVideo(source);
});
$('#playerSeek').addEventListener('pointermove', showSeekPreview);
// Pictures filled in ahead, so a hover shows one at once: every 30 s of the episode, the wide steps first (every 4 min,
// then 2, 1, ½), one at a time and only while the player has 15 s of its own stream ahead (or is paused) and the pointer
// is not on the bar. A hover shows the nearest one until its own picture comes. About 50 lowest-quality segments an
// episode (Re:Anime: 15 MB).
const SEEK_PREVIEW_FILL = 30;
function nearSeekPreviewFrame(slot) {
  for (let step = 1; step <= SEEK_PREVIEW_FILL / SEEK_PREVIEW_SLOT / 2; step++) {
    const near = seekPreview.frames.get(slot - step) || seekPreview.frames.get(slot + step);
    if (near) return near;
  }
  return null;
}
function seekPreviewFillOrder(duration) {
  const slots = new Set();
  for (const step of [240, 120, 60, SEEK_PREVIEW_FILL]) for (let at = 0; at < duration - 1; at += step) slots.add(Math.round(at / SEEK_PREVIEW_SLOT));
  return [...slots];
}
function playerAhead() {
  const video = $('#video'), now = video.currentTime;
  for (let i = 0; i < video.buffered.length; i++) if (video.buffered.start(i) <= now + 0.5 && video.buffered.end(i) > now) return video.buffered.end(i) - now;
  return 0;
}
async function fillSeekPreview() {
  const source = seekPreviewSource(), duration = playbackDuration();
  if (seekPreview.filling || !source || !Number.isFinite(duration) || !duration) return;
  // Not for FlixCloud (Re:Anime): its CDN blocks the device for many minutes after a burst of requests, and the filling
  // asks for some 200 segments a minute. A hover there still loads the picture it rests on.
  if (/^http:\/\/127\.0\.0\.1:\d+\/__flix\//i.test(source)) return;
  seekPreview.filling = true;
  // Only this episode, while its player is open (leaving it stops the filling; playing again starts it over).
  const current = () => document.body.classList.contains('player-mode') && seekPreviewSource() === source && (!seekPreview.source || seekPreview.source === source);
  const until = async (done, ms) => { for (const end = Date.now() + ms; !done() && Date.now() < end;) await new Promise(resolve => setTimeout(resolve, 250)); };
  try {
    const queue = seekPreviewFillOrder(duration);
    while (queue.length) {
      await until(() => !current() || seekPreview.wanted == null && ($('#video').paused || playerAhead() >= 15), Infinity);
      if (!current()) return;
      const slot = queue.shift();
      if (seekPreview.frames.has(slot)) continue;
      const video = seekPreviewVideo(source), hls = seekPreview.hls, kept = seekPreview.kept, at = Math.min(slot * SEEK_PREVIEW_SLOT, Math.max(0, duration - 0.5));
      if (hls) {
        await until(() => hls.levels?.length || seekPreview.hls !== hls, 15000);
        if (seekPreview.hls !== hls || !hls.levels?.length) return;
        if (seekPreview.wanted != null) { queue.push(slot); continue; }
        hls.stopLoad(); hls.startLoad(at); seekPreview.loading = true;
      }
      video.currentTime = at;
      await until(() => seekPreview.kept !== kept || seekPreview.wanted != null || !current(), 20000);
      // A hover took the preview over: this one comes again at the end. Otherwise nothing more is loaded around it, and a
      // hover starts loading where it rests.
      if (seekPreview.wanted != null) { if (seekPreview.kept === kept) queue.push(slot); continue; }
      if (hls && seekPreview.hls === hls) { hls.stopLoad(); seekPreview.loading = false; }
    }
  } finally { seekPreview.filling = false; }
}
$('#video').addEventListener('playing', () => setTimeout(fillSeekPreview, 5000));
$('#playerSeek').addEventListener('pointerleave', () => { clearTimeout(seekPreview.timer); seekPreview.wanted = null; seekPreview.box?.classList.remove('show'); });
$('#playerBack').addEventListener('click', resetSeekPreview);

// --- Picture-in-picture ---------------------------------------------------------------------
// Chromium's picture-in-picture window shows a bare <video>: caption tracks and the libass canvas stay behind.
// So each frame is composed on a canvas (the picture, then the ASS canvas or the active VTT cues), streamed
// into a hidden video, and that video goes into picture-in-picture. Its play/pause and the real video's
// follow each other; the media session buttons (previous/next episode, seek) work there too.
const pip = { video: null, canvas: null, timer: 0 };
function pipSourceVideo() {
  if (pip.video) return pip.video;
  const video = document.createElement('video'), real = $('#video');
  video.className = 'pip-source'; video.muted = true; video.playsInline = true;
  video.addEventListener('pause', () => { if (document.pictureInPictureElement === video && !real.paused) real.pause(); });
  video.addEventListener('play', () => { if (document.pictureInPictureElement === video && real.paused) real.play().catch(() => {}); });
  video.addEventListener('leavepictureinpicture', stopPictureInPicture);
  real.addEventListener('pause', () => { if (document.pictureInPictureElement === video) video.pause(); });
  real.addEventListener('play', () => { if (document.pictureInPictureElement === video) video.play().catch(() => {}); });
  document.body.append(video);
  return pip.video = video;
}
function vttLines(ctx, text, maxWidth) {
  // Character references as the player shows them (&#39; and &quot; too, which SRT files carry).
  const char = code => { try { return String.fromCodePoint(code); } catch { return ''; } };
  const plain = text.replace(/<[^>]*>/g, '').replace(/&nbsp;/g, ' ').replace(/&lt;/g, '<').replace(/&gt;/g, '>').replace(/&quot;/g, '"').replace(/&apos;/g, "'").replace(/&lrm;|&rlm;/g, '')
    .replace(/&#x([0-9a-f]+);/gi, (_, hex) => char(parseInt(hex, 16))).replace(/&#(\d+);/g, (_, dec) => char(Number(dec))).replace(/&amp;/g, '&');
  return plain.split(/\r?\n/).flatMap(line => {
    const words = line.split(' '), lines = [];
    let current = '';
    for (const word of words) {
      const next = current ? `${current} ${word}` : word;
      if (ctx.measureText(next).width <= maxWidth) { current = next; continue; }
      if (current) { lines.push(current); current = ''; }
      // Long words and Japanese lines without spaces also need to fit.
      for (const character of word) {
        if (current && ctx.measureText(current + character).width > maxWidth) { lines.push(current); current = ''; }
        current += character;
      }
    }
    return current ? [...lines, current] : lines;
  });
}
// VTT cues drawn the way the player styles them: size, bold, outline and the raised baseline of "자막 위치".
function drawPipCues(ctx, width, height, video) {
  const track = video.textTracks[0], cues = track?.activeCues ? [...track.activeCues] : [];
  if (!cues.length) return;
  const size = Number(localStorage.getItem('subtitleSize') || 100) / 100, bold = localStorage.getItem('vttBold') !== 'false';
  const outline = Math.max(0, Number(localStorage.getItem('vttOutline') ?? 2)) * height / 720;
  const fontSize = Math.round(height * 0.05 * SUBTITLE_SIZE_BASE_SCALE * size), lineHeight = fontSize * (subtitleLineHeight() / 100 || 1.25);
  ctx.font = `${bold ? 700 : 400} ${fontSize}px LilacSubtitle, 'Malgun Gothic', sans-serif`;
  ctx.textAlign = 'center'; ctx.textBaseline = 'bottom'; ctx.lineJoin = 'round';
  const lines = cues.flatMap(cue => vttLines(ctx, cue.text || '', width * 0.9));
  let y = height * vttBaseline() / 100 - (lines.length - 1) * lineHeight;
  for (const line of lines) {
    if (outline) { ctx.lineWidth = outline * 2; ctx.strokeStyle = '#000'; ctx.strokeText(line, width / 2, y); }
    ctx.fillStyle = '#fff'; ctx.fillText(line, width / 2, y);
    y += lineHeight;
  }
}
function drawPipFrame() {
  const video = $('#video'), canvas = pip.canvas, ctx = canvas.getContext('2d');
  const sourceWidth = video.videoWidth || 1280, sourceHeight = video.videoHeight || 720;
  const aspect = playerAspect(), player = $('#immersivePlayer');
  const ratio = PLAYER_ASPECTS[aspect] || (aspect === 'fill' && player.clientHeight ? player.clientWidth / player.clientHeight : sourceWidth / sourceHeight);
  const width = Math.min(sourceWidth, 1280), height = Math.max(1, Math.round(width / ratio));
  if (canvas.width !== width || canvas.height !== height) { canvas.width = width; canvas.height = height; }
  ctx.fillStyle = '#000'; ctx.fillRect(0, 0, width, height);
  if (video.readyState >= 2) ctx.drawImage(window.LilacAnime4K?.frame() || window.LilacCleanup?.frame() || video, 0, 0, width, height);
  if (!$('#subtitleEnabled')?.checked) return;
  if (currentSubtitle?.assRendering) { const ass = window.LilacAss?.frame(video); if (ass?.width) ctx.drawImage(ass, 0, 0, width, height); }
  else drawPipCues(ctx, width, height, video);
}
function stopPictureInPicture() {
  clearInterval(pip.timer); pip.timer = 0;
  if (pip.video) { pip.video.srcObject?.getTracks().forEach(track => track.stop()); pip.video.srcObject = null; }
  $('#miniPlayer').classList.remove('active');
}
async function togglePictureInPicture() {
  if (document.pictureInPictureElement) { await document.exitPictureInPicture().catch(() => {}); return; }
  const real = $('#video');
  if (real.readyState < 2) { toast('먼저 영상을 재생하세요.'); return; }
  const video = pipSourceVideo();
  pip.canvas ||= document.createElement('canvas');
  drawPipFrame();
  // A timer rather than animation frames: those stop while the app window is minimized.
  clearInterval(pip.timer); pip.timer = setInterval(drawPipFrame, 1000 / 30);
  video.srcObject = pip.canvas.captureStream(30);
  try {
    await video.play();
    await video.requestPictureInPicture();
    if (real.paused) video.pause();
    $('#miniPlayer').classList.add('active');
  } catch (error) { stopPictureInPicture(); toast(`PIP를 열지 못했습니다: ${error.message}`); }
}

// --- Media controls (Android MediaSession) ---------------------------------------------------
// Windows shows these in the media flyout, on the lock screen and on hardware media keys.
function updateMediaSession() {
  if (!('mediaSession' in navigator)) return;
  const episode = currentPlaybackContext.episode, title = $('#playerTitle').textContent;
  const image = currentPlaybackContext.image || currentPlaybackContext.anime?.images?.webp?.large_image_url || '';
  navigator.mediaSession.metadata = new MediaMetadata({ title: episode ? `${episodeTitle(episode)}` : title, artist: currentPlaybackContext.subtitleTitle || title.split(' · ')[0], album: 'LilacAnime', artwork: /^https?:/i.test(image) ? [{ src: image, sizes: '512x512' }] : [] });
  navigator.mediaSession.setActionHandler('previoustrack', siblingEpisode(-1) ? () => playSiblingEpisode(siblingEpisode(-1)) : null);
  navigator.mediaSession.setActionHandler('nexttrack', siblingEpisode(1) ? () => playSiblingEpisode(siblingEpisode(1)) : null);
}
function updateMediaPosition() {
  const video = $('#video'), duration = playbackDuration();
  if (!('mediaSession' in navigator) || !duration || !Number.isFinite(video.currentTime)) return;
  try { navigator.mediaSession.setPositionState({ duration, position: Math.min(video.currentTime, duration), playbackRate: video.playbackRate || 1 }); } catch { /* duration not known yet */ }
}
if ('mediaSession' in navigator) {
  const video = $('#video'), seconds = () => Number(localStorage.getItem('seekSeconds') || 10);
  navigator.mediaSession.setActionHandler('play', () => video.play());
  navigator.mediaSession.setActionHandler('pause', () => video.pause());
  navigator.mediaSession.setActionHandler('stop', () => video.pause());
  navigator.mediaSession.setActionHandler('seekbackward', details => { seekPlayer(Math.max(0, video.currentTime - (details.seekOffset || seconds()))); });
  navigator.mediaSession.setActionHandler('seekforward', details => { seekPlayer(Math.min(video.duration || Infinity, video.currentTime + (details.seekOffset || seconds()))); });
  navigator.mediaSession.setActionHandler('seekto', details => { if (Number.isFinite(details.seekTime)) seekPlayer(details.seekTime); });
  video.addEventListener('playing', () => { navigator.mediaSession.playbackState = 'playing'; updateMediaSession(); updateMediaPosition(); });
  video.addEventListener('pause', () => { navigator.mediaSession.playbackState = 'paused'; updateMediaPosition(); });
  video.addEventListener('durationchange', updateMediaPosition);
  video.addEventListener('seeked', updateMediaPosition);
  video.addEventListener('ratechange', updateMediaPosition);
}

// --- TV / remote-style keyboard control -------------------------------------------------------
// Arrow keys move focus to the nearest visible control in that direction; Enter activates it.
function focusableIn(root) {
  return [...root.querySelectorAll('button:not(:disabled), [href], input:not([type=hidden]):not([disabled]), select:not([disabled]), [tabindex]:not([tabindex="-1"])')]
    .filter(el => { const rect = el.getBoundingClientRect(), style = getComputedStyle(el); return rect.width > 0 && rect.height > 0 && style.visibility !== 'hidden' && !el.closest('[aria-hidden="true"], .hidden, .player-utilities') && Number(style.opacity) > .05; });
}
function moveFocus(direction, root = document.body) {
  const current = document.activeElement && document.activeElement !== document.body ? document.activeElement : null;
  const items = focusableIn(root); if (!items.length) return false;
  if (!current || !root.contains(current)) {
    // Start in the visible page's content rather than the navigation bar.
    const first = items.find(item => item.closest('.view.active, dialog[open], .player-settings.open')) || items[0];
    first.focus(); first.scrollIntoView({ block: 'nearest' }); return true;
  }
  const from = current.getBoundingClientRect(), cx = from.left + from.width / 2, cy = from.top + from.height / 2;
  let best = null, bestScore = Infinity;
  for (const item of items) {
    if (item === current) continue;
    const rect = item.getBoundingClientRect(), x = rect.left + rect.width / 2, y = rect.top + rect.height / 2, dx = x - cx, dy = y - cy;
    const forward = direction === 'left' ? -dx : direction === 'right' ? dx : direction === 'up' ? -dy : dy;
    const side = direction === 'left' || direction === 'right' ? Math.abs(dy) : Math.abs(dx);
    if (forward <= 1) continue;
    const score = forward + side * 2;
    if (score < bestScore) { bestScore = score; best = item; }
  }
  if (!best) return false;
  best.focus(); best.scrollIntoView({ block: 'nearest', inline: 'nearest' }); return true;
}

// Delay the short-press action until release so a hold never pauses the video first.
let spaceHold = null, heldMouseClick = null;
function startSpeedHold(source, pointer = null) {
  if (spaceHold) return;
  const video = $('#video'), hold = { source, pointer, boosted: false, rate: video.playbackRate, timer: null };
  spaceHold = hold;
  hold.timer = setTimeout(() => {
    if (spaceHold !== hold || video.paused || video.ended || playerLocked || playerSettingsOpen() || !document.body.classList.contains('player-mode')) return;
    hold.boosted = true; video.playbackRate = 2;
    $('#playerSpeedBoost').classList.remove('hidden');
  }, 400);
}
function startSpaceHold(event) {
  event.preventDefault();
  if (!event.repeat) startSpeedHold('keyboard');
}
function finishSpaceHold(toggle = false) {
  const hold = spaceHold; if (!hold) return;
  spaceHold = null; clearTimeout(hold.timer);
  const video = $('#video');
  $('#playerSpeedBoost').classList.add('hidden');
  if (hold.source === 'mouse') {
    heldMouseClick = hold.boosted ? { pointerId: hold.pointer.id, until: Date.now() + 1000 } : null;
    if (hold.pointer.target.hasPointerCapture?.(hold.pointer.id)) hold.pointer.target.releasePointerCapture(hold.pointer.id);
  }
  if (hold.boosted) {
    // A speed selected during a hold takes precedence over the temporary boost.
    if (video.playbackRate === 2) video.playbackRate = hold.rate;
  } else if (toggle && hold.source === 'keyboard' && !playerLocked && document.body.classList.contains('player-mode')) {
    video.paused ? video.play().catch(() => {}) : video.pause(); showPlayerControls();
  }
}
window.addEventListener('keyup', event => {
  if ((event.code === 'Space' || event.key === ' ') && spaceHold?.source === 'keyboard') { event.preventDefault(); finishSpaceHold(true); }
});
$('#immersivePlayer').addEventListener('pointerdown', event => {
  if (event.pointerType !== 'mouse' || event.button !== 0 || event.isPrimary === false) return;
  // A new click always retains its normal action, even just after a cancelled hold.
  heldMouseClick = null;
  if (spaceHold || playerLocked || playerSettingsOpen() || !document.body.classList.contains('player-mode')) return;
  const video = $('#video');
  if (video.paused || video.ended || ![video, $('#videoStage'), $('#immersivePlayer')].includes(event.target)) return;
  startSpeedHold('mouse', { id: event.pointerId, target: event.target });
  // Capture releases outside the picture too; buttons and settings never enter this path.
  event.target.setPointerCapture?.(event.pointerId);
});
function finishMouseHold(event) {
  if (spaceHold?.source === 'mouse' && event.pointerId === spaceHold.pointer.id) finishSpaceHold(false);
}
window.addEventListener('pointerup', finishMouseHold, true);
window.addEventListener('pointercancel', finishMouseHold, true);
$('#immersivePlayer').addEventListener('lostpointercapture', finishMouseHold);
window.addEventListener('pointermove', event => {
  if (spaceHold?.source === 'mouse' && event.buttons != null && !(event.buttons & 1)) finishMouseHold(event);
}, true);
$('#immersivePlayer').addEventListener('click', event => {
  if (!heldMouseClick || Date.now() > heldMouseClick.until || event.detail === 0 || event.button !== 0) return;
  if (event.pointerId != null && event.pointerId !== heldMouseClick.pointerId) return;
  heldMouseClick = null; event.preventDefault(); event.stopImmediatePropagation();
}, true);
window.addEventListener('blur', () => finishSpaceHold(false));
document.addEventListener('visibilitychange', () => { if (document.hidden) finishSpaceHold(false); });
for (const name of ['pause', 'ended', 'emptied', 'loadstart']) $('#video').addEventListener(name, () => finishSpaceHold(false));

function handlePlayerKey(event) {
  const video = $('#video'), key = event.key, player = $('#immersivePlayer');
  if (playerLocked) { event.preventDefault(); flashUnlockButton(); return; }
  const focusInPlayer = player.contains(document.activeElement) && document.activeElement !== video && !focusByPointer;
  const typing = document.activeElement?.isContentEditable || ['INPUT', 'TEXTAREA', 'SELECT'].includes(document.activeElement?.tagName) && !['checkbox', 'range'].includes(document.activeElement?.type);
  if (key === 'Escape' || key === 'BrowserBack' || key === 'GoBack') {
    finishSpaceHold(false);
    event.preventDefault();
    // Esc steps back one level: the settings sheet, then full screen (to the window), then out of the player. The mouse's
    // back button goes straight out.
    if (playerSettingsOpen()) { const button = episodePanelOpen() ? $('#episodeListButton') : $('#playerSettingsButton'); openPlayerSettings(false); button.focus(); }
    else if (document.fullscreenElement) document.exitFullscreen();
    else if (key === 'Escape' && playerWindowFullscreen) $('#fullscreenPlayer').click();
    else $('#playerBack').click();
    return;
  }
  if (typing) return;
  const controlsShown = player.classList.contains('controls-visible');
  const arrow = { ArrowLeft: 'left', ArrowRight: 'right', ArrowUp: 'up', ArrowDown: 'down' }[key];
  if (arrow && focusInPlayer && (controlsShown || playerSettingsOpen())) {
    // Range inputs keep their own left/right handling.
    if (document.activeElement?.type === 'range' && (arrow === 'left' || arrow === 'right')) { showPlayerControls(); return; }
    event.preventDefault(); moveFocus(arrow, openPlayerSheet() || player); showPlayerControls(); return;
  }
  if (arrow === 'left' || arrow === 'right') {
    event.preventDefault();
    const seconds = Number(localStorage.getItem('seekSeconds') || 10) * (arrow === 'left' ? -1 : 1);
    const target = Math.min(video.duration || Infinity, Math.max(0, video.currentTime + seconds));
    seekPlayer(target); showSeekHint(seconds, target); return;
  }
  // Up / down: the volume by 5 % (설정 > 재생), or into the controls for a remote.
  if (arrow && playerFlag('arrowVolume')) {
    event.preventDefault();
    const level = Math.round(Math.max(0, Math.min(1, (video.muted ? 0 : video.volume) + (arrow === 'up' ? .05 : -.05))) * 100);
    const slider = $('#playerVolume'); slider.value = String(level); slider.dispatchEvent(new Event('input'));
    toast(level ? `볼륨 ${level}%` : '음소거'); return;
  }
  if (arrow) { event.preventDefault(); showPlayerControls(); $('#togglePlayer').focus(); return; }
  if (event.code === 'Space' || key === ' ') {
    if (event.ctrlKey || event.altKey || event.metaKey || event.isComposing) return;
    // Settings controls keep their normal keyboard activation.
    if (playerSettingsOpen() || document.activeElement?.matches('input, select, textarea, [contenteditable]')) return;
    startSpaceHold(event); return;
  }
  if (key === 'MediaPlayPause' || ((key === 'Enter') && !focusInPlayer)) { event.preventDefault(); if (!event.repeat) { video.paused ? video.play() : video.pause(); showPlayerControls(); } return; }
  // Letter keys by where they are on the keyboard (event.code), not the character: with the Korean input on, C gives
  // 'ㅊ' and F 'ㄹ', and the shortcuts did nothing.
  const letter = event.ctrlKey || event.altKey || event.metaKey ? '' : /^Key[A-Z]$/.test(event.code) ? event.code.slice(3).toLowerCase() : /^(?:Digit|Numpad)[0-9]$/.test(event.code) ? event.code.slice(-1) : event.code === 'BracketLeft' ? '[' : event.code === 'BracketRight' ? ']' : key.toLowerCase();
  if (letter === 'f') { $('#fullscreenPlayer').click(); showPlayerControls(); return; }
  if (letter === 'm') { $('#mutePlayer').click(); showPlayerControls(); return; }
  // C: subtitles on / off; Z / X: subtitles half a second earlier / later (the 자막 싱크 setting); S: skip the opening or
  // ending on screen; P: screenshot; 0-9: to that tenth of the episode; [ / ]: slower / faster. Each says what it did.
  if (letter === 'c') { const box = $('#subtitleEnabled'); box.checked = !box.checked; box.dispatchEvent(new Event('change')); toast(box.checked ? '자막을 켰어요' : '자막을 껐어요'); return; }
  if (letter === 'z' || letter === 'x') {
    const next = Number(localStorage.getItem('subtitleSync') || 0) + (letter === 'z' ? -500 : 500);
    setSubtitleSync(next);
    toast(`자막 싱크 ${next > 0 ? '+' : ''}${(next / 1000).toFixed(1)}초 (${next < 0 ? '자막이 빨리 나옴' : next > 0 ? '자막이 늦게 나옴' : '원래대로'})`); return;
  }
  if (letter === 'p') { takeScreenshot(); return; }
  if (letter === 's') { const skip = $('#skipNow'); if (skip && !skip.classList.contains('hidden')) skip.click(); else toast('지금은 건너뛸 OP/ED 구간이 아니에요'); return; }
  if (/^[0-9]$/.test(letter) && video.duration) { const target = video.duration * Number(letter) / 10; seekPlayer(target); showSeekHint(null, target); return; }
  if (letter === '[' || letter === ']') {
    finishSpaceHold(false);
    const at = SPEED_OPTIONS.indexOf(video.playbackRate), next = SPEED_OPTIONS[Math.max(0, Math.min(SPEED_OPTIONS.length - 1, (at < 0 ? SPEED_OPTIONS.indexOf(1) : at) + (letter === ']' ? 1 : -1)))];
    video.playbackRate = next; $('#speed').value = String(next); if (playerSettingsOpen()) syncPlayerSettingsUI(); toast(`재생 속도 ${next.toFixed(2)}x`); return;
  }
  if (key === 'MediaTrackNext' || key === 'PageDown') { event.preventDefault(); playSiblingEpisode(siblingEpisode(1)); return; }
  if (key === 'MediaTrackPrevious' || key === 'PageUp') { event.preventDefault(); playSiblingEpisode(siblingEpisode(-1)); return; }
  // Any other key brings the controls up, but not the Windows key, Alt / Ctrl / Shift on their own or a system shortcut
  // held with them (Alt+Tab, Win+D): leaving the window should not put the bar over the picture.
  if (['Meta', 'OS', 'Alt', 'AltGraph', 'Control', 'Shift', 'CapsLock', 'Process', 'Unidentified'].includes(key) || event.altKey || event.metaKey || event.ctrlKey) return;
  showPlayerControls();
}

// 스크린샷 (P, the camera button): the frame on screen at the video's own size (1920×1080 for a 1080p episode, not the
// window's), without subtitles or controls, as a PNG in 사진\LilacAnime named after the episode and the time in it.
// A video the page may not read (another site's file without CORS) is taken from the window instead, with the
// controls and subtitles hidden for that moment: the picture as large as the player shows it.
async function takeScreenshot() {
  const video = $('#video');
  if (!video.videoWidth || video.readyState < 2) { toast('영상이 나온 뒤에 찍을 수 있어요'); return; }
  const time = typeof formatTime === 'function' ? formatTime(video.currentTime).replace(/:/g, '-') : String(Math.floor(video.currentTime));
  const name = `${($('#playerTitle').textContent || 'LilacAnime').trim()} ${time}`;
  let data = '';
  try {
    const source = window.LilacAnime4K?.frame() || window.LilacCleanup?.frame() || video;
    const canvas = document.createElement('canvas'); canvas.width = source.width || video.videoWidth; canvas.height = source.height || video.videoHeight;
    canvas.getContext('2d').drawImage(source, 0, 0, canvas.width, canvas.height); data = canvas.toDataURL('image/png');
  } catch { /* a tainted canvas: taken from the window below */ }
  let rect = null; const player = $('#immersivePlayer'), shown = [];
  if (!data) {
    // Where the picture is inside the video box (letterboxed by object-fit: contain).
    const box = video.getBoundingClientRect(), scale = video.style.objectFit === 'fill' ? null : Math.min(box.width / video.videoWidth, box.height / video.videoHeight);
    const width = scale ? video.videoWidth * scale : box.width, height = scale ? video.videoHeight * scale : box.height;
    rect = { x: box.left + (box.width - width) / 2, y: box.top + (box.height - height) / 2, width, height };
    for (const track of video.textTracks) if (track.mode === 'showing') { shown.push(track); track.mode = 'hidden'; }
    player.classList.add('capturing');
    await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
  }
  try {
    await window.lilac.saveScreenshot({ data, rect, name });
    toast(`스크린샷을 저장했어요 (사진 > LilacAnime${data ? `, ${video.videoWidth}×${video.videoHeight}` : ''})`);
  } catch (error) { toast(`스크린샷을 저장하지 못했어요: ${String(error?.message || error).replace(/^Error invoking remote method '[^']+': (?:Error: )?/, '')}`); }
  finally { player.classList.remove('capturing'); for (const track of shown) track.mode = 'showing'; }
}

// Outside the player the same keys drive focus between cards, tabs and buttons.
function handleAppKey(event) {
  const active = document.activeElement, tag = active?.tagName;
  const dialog = $('#detailDialog').open ? $('#detailDialog') : null;
  const arrow = { ArrowLeft: 'left', ArrowRight: 'right', ArrowUp: 'up', ArrowDown: 'down' }[event.key];
  // Text fields keep left/right for the caret; up/down still leave them.
  if (['INPUT', 'TEXTAREA', 'SELECT'].includes(tag) && !['checkbox', 'radio', 'range', 'button'].includes(active.type)) {
    if ((arrow === 'up' || arrow === 'down') && tag !== 'TEXTAREA' && moveFocus(arrow, dialog || document.body)) event.preventDefault();
    return;
  }
  if (arrow) { if (active?.type === 'range' && (arrow === 'left' || arrow === 'right')) return; if (moveFocus(arrow, dialog || document.body)) event.preventDefault(); return; }
  if (event.key === 'Enter' && active && active !== document.body && active.matches('[data-remote-card]')) { event.preventDefault(); active.click(); return; }
  if ((event.key === 'Escape' || event.key === 'BrowserBack' || event.key === 'GoBack') && dialog) { event.preventDefault(); dialog.close(); }
}

window.addEventListener('keydown', event => {
  if (event.defaultPrevented) return;
  if (document.body.classList.contains('player-mode')) handlePlayerKey(event); else handleAppKey(event);
});

// Cards are plain elements; make them reachable with a remote and announce them as buttons.
function makeRemoteFocusable(root = document) {
  root.querySelectorAll('.anime-card, .continue-card, .history-card, .download-card, .episode-row, .schedule-card, article[data-id]').forEach(el => {
    if (el.hasAttribute('data-remote-card')) return;
    el.setAttribute('data-remote-card', ''); if (!el.hasAttribute('tabindex')) el.tabIndex = 0;
  });
}
new MutationObserver(records => { for (const record of records) for (const node of record.addedNodes) if (node.nodeType === 1) makeRemoteFocusable(node.parentElement || node); }).observe(document.body, { childList: true, subtree: true });
makeRemoteFocusable();

// --- wiring ------------------------------------------------------------------------------------
$('#video').addEventListener('pause', pauseAutoSkipClock);
$('#video').addEventListener('play', resumeAutoSkipClock);
$('#playerSettingsButton').onclick = () => openPlayerSettings(!playerSettingsOpen());
// Chromecast 전송: the Cast layer's state (CastManager.kt through cast:event) and the episode sent from its position,
// with the subtitle as it is on screen: the track's cues (synced, flattened, translated so far) as WebVTT. The receiver
// reads a text track once, so a changed subtitle is sent by loading the episode again where the TV is (at most once a
// minute while a translation comes in; soon after a sync fix or another subtitle).
// While an episode plays on the TV the player follows it: #video keeps its src but stays paused and stops loading, and
// its currentTime / paused / play() / pause() are the TV's, so the controls, the seek bar, OP/ED skip and the history
// work unchanged (timeupdate, play, pause and ended are sent from the TV's status). The next episode the player loads
// goes to the TV too; when casting ends the phone plays on from where the TV was.
// var: applyVttLayout (above) may run before this line does.
var cast = { state: 'unavailable', device: '', loadedSrc: null, remoteUrl: '', position: 0, rate: 1, sentVtt: '', refreshTimer: null, refreshedAt: 0, follow: false, player: 'idle', idleReason: '', pendingPosition: null, seekTimer: null, seekUntil: 0, sendingSrc: null, native: null, retriedAt: 0 };
const castTime = seconds => {
  const ms = Math.max(0, Math.round(seconds * 1000)), pad = (n, w = 2) => String(n).padStart(w, '0');
  return `${pad(Math.floor(ms / 3600000))}:${pad(Math.floor(ms / 60000) % 60)}:${pad(Math.floor(ms / 1000) % 60)}.${pad(ms % 1000, 3)}`;
};
function castSubtitle() {
  const track = $('#video').textTracks[0];
  if (!currentSubtitle || !track?.cues?.length) return null;
  const cues = [...track.cues].filter(cue => cue.text.trim() && cue.endTime > cue.startTime).sort((a, b) => a.startTime - b.startTime);
  const vtt = `WEBVTT\n\n${cues.map(cue => `${castTime(cue.startTime)} --> ${castTime(cue.endTime)}${cue.lilacTop ? ' line:5% align:center' : ''}\n${cue.text.replace(/\n{2,}/g, '\n').replace(/-->/g, '→')}`).join('\n\n')}\n`;
  return {
    vtt, label: currentSubtitle.label || '자막', enabled: $('#subtitleEnabled').checked,
    style: { size: Number(localStorage.getItem('subtitleSize') || 100), bold: localStorage.getItem('vttBold') !== 'false', outline: Number(localStorage.getItem('vttOutline') ?? 2) },
  };
}
function castFollowing() {
  return cast?.state === 'connected' && cast.follow;
}
function castingThis() {
  return castFollowing() && cast.loadedSrc && cast.loadedSrc === currentPlaybackContext?.currentUrl;
}
const castControl = request => window.lilac.castControl(request).catch(() => {});
function scheduleCastSubtitleRefresh(soon) {
  if (!castingThis()) return;
  soon = soon || !cast.sentVtt;
  const wait = soon ? 1500 : Math.max(15000, 60000 - (Date.now() - cast.refreshedAt));
  if (cast.refreshTimer && !soon) return;
  clearTimeout(cast.refreshTimer);
  cast.refreshTimer = setTimeout(refreshCastSubtitle, wait);
}
async function refreshCastSubtitle() {
  cast.refreshTimer = null;
  const subtitle = castSubtitle();
  if (!castingThis() || !subtitle || subtitle.vtt === cast.sentVtt) return;
  cast.refreshedAt = Date.now();
  await sendToCast({ position: cast.position, rate: cast.rate, refresh: true }, subtitle).catch(() => {});
}
async function sendToCast(request, subtitle = castSubtitle()) {
  const src = currentPlaybackContext?.currentUrl;
  cast.sentVtt = subtitle?.vtt || '';
  const result = await window.lilac.castLoad({ src, hls: Boolean(hlsPlayer), title: $('#playerTitle').textContent, subtitle, ...request });
  if (result?.url) cast.remoteUrl = result.url;
  return result;
}
function castScreenActive() {
  return castFollowing() || (cast?.state === 'connecting' && document.body.classList.contains('player-mode'));
}
function closeCastPopovers() {
  $('#castVolPopover')?.classList.add('hidden');
  $('#castSpeedPopover')?.classList.add('hidden');
  $('#castVolBtn')?.classList.remove('active');
  $('#castSpeedBtn')?.classList.remove('active');
}
function syncCastTime() {
  const seek = $('#castSeek');
  if (!seek) return;
  const pos = castingThis() ? cast.position : ($('#video')?.currentTime || 0);
  const dur = playbackDuration();
  if (!cast.scrubbing) {
    const val = dur ? Math.round(Math.min(1, Math.max(0, pos / dur)) * 1000) : 0;
    seek.value = String(val);
    seek.style.setProperty('--seek', `${val / 10}%`);
  }
  $('#castCurrentTime').textContent = formatTime(pos);
  $('#castDuration').textContent = formatTime(dur);
}
function syncCastScreen() {
  if (!$('#castOverlay')) return;
  const ctx = currentPlaybackContext || {};
  const fullTitle = $('#playerTitle')?.textContent || '';
  const parts = fullTitle.split(' · ');
  const seriesTitle = ctx.anime ? titleOf(ctx.anime) : (ctx.subtitleTitle || parts[0] || '재생 준비 중');
  const epSub = ctx.episode ? episodeTitle(ctx.episode) : parts.slice(1).join(' · ');
  $('#castTitle').textContent = seriesTitle;
  $('#castSubtitle').textContent = epSub;

  const posterUrl = ctx.image || (ctx.anime ? imageOf(ctx.anime) : '') || '';
  const wrap = $('#castPosterWrap');
  if (wrap) {
    wrap.classList.toggle('no-poster', !posterUrl);
    if (posterUrl && cast.posterUrl !== posterUrl) {
      cast.posterUrl = posterUrl;
      setImageSource($('#castPoster'), posterUrl);
    } else if (!posterUrl) {
      cast.posterUrl = '';
      $('#castPoster').removeAttribute('src');
    }
  }

  const dev = cast.device || 'TV';
  let statusText = `${dev}에서 재생 중입니다`;
  if (cast.state === 'connecting' || cast.player === 'buffering') statusText = `${dev}로 연결 중입니다`;
  else if (cast.player === 'paused') statusText = `${dev}에서 일시정지됨`;
  else if (!cast.device && cast.player !== 'playing') statusText = 'TV에서 재생 중';
  $('#castStatus').textContent = statusText;

  const subBtn = $('#castSubBtn');
  if (subBtn) subBtn.classList.toggle('active', Boolean($('#subtitleEnabled')?.checked));
  const epBtn = $('#castEpBtn');
  if (epBtn) epBtn.disabled = !(ctx.seriesEpisodes?.length);
  const nextBtn = $('#castNextBtn');
  if (nextBtn) nextBtn.disabled = !siblingEpisode(1);

  const rate = Number(cast.rate || $('#video')?.playbackRate || 1);
  $$('[data-cast-speed]').forEach(btn => btn.classList.toggle('selected', Math.abs(Number(btn.dataset.castSpeed) - rate) < 0.01));
  const speedOpen = !$('#castSpeedPopover')?.classList.contains('hidden');
  $('#castSpeedBtn')?.classList.toggle('active', speedOpen || Math.abs(rate - 1) > 0.01);

  const sec = Number(localStorage.getItem('seekSeconds') || 10);
  const rew = $('#castRewind'), fwd = $('#castForward');
  if (rew) { rew.querySelector('.cast-skip-num').textContent = String(sec); rew.setAttribute('aria-label', `${sec}초 뒤로`); }
  if (fwd) { fwd.querySelector('.cast-skip-num').textContent = String(sec); fwd.setAttribute('aria-label', `${sec}초 앞으로`); }

  const playing = $('#immersivePlayer').classList.contains('is-playing');
  $('#castPlayPause')?.setAttribute('aria-label', playing ? '일시정지' : '재생');
  syncCastTime();
}
function showCastOverlay() {
  const active = castScreenActive();
  const prev = Boolean(cast.screenActive);
  cast.screenActive = active;
  $('#immersivePlayer').classList.toggle('casting', active);
  if (active) {
    $('#playerEmpty').classList.add('hidden');
    syncCastScreen();
    if (!prev) {
      closeCastPopovers();
      window.lilac.setPlayerFullscreen?.(false);
    }
  } else if (prev) {
    closeCastPopovers();
    if (document.body.classList.contains('player-mode')) {
      window.lilac.setPlayerFullscreen?.(playerWindowFullscreen);
    }
  }
}
// The phone takes the episode back where the TV was (casting stopped, the TV disconnected).
function stopFollowing(message) {
  if (!cast.follow) return;
  const mine = cast.loadedSrc && cast.loadedSrc === currentPlaybackContext?.currentUrl, position = cast.position;
  Object.assign(cast, { follow: false, player: 'idle', pendingPosition: null, sendingSrc: null });
  clearTimeout(cast.refreshTimer); cast.refreshTimer = null; clearTimeout(cast.seekTimer);
  showCastOverlay();
  if (!mine) { if (message) toast(message); return; }
  cast.native.setTime(position);
  hlsPlayer?.startLoad(position);
  if (document.body.classList.contains('player-mode')) cast.native.play().catch(() => {});
  toast(message);
}
// An episode resolved again (a stream address that ran out) goes back to the TV from position: the player follows the TV, so the episode it loads is sent there (loadedmetadata below).
function replayEpisode(saved, position) {
  const episode = saved.episode, episodes = saved.seriesEpisodes || [], title = saved.subtitleTitle || $('#playerTitle').textContent.split(' · ')[0];
  const context = { episode, subtitleTitle: title, image: saved.image || '', seriesEpisodes: episodes, comparisonEpisodes: nearbyEpisodes(episodes, episode), resolveKind: saved.resolveKind, anime: saved.anime, resumeSeconds: position > 0 ? position : undefined };
  return resolveIntoPlayer(() => context.resolveKind === 'linkkf' ? window.lilac.linkkfResolve(episode) : window.lilac.providerResolve(episode), `${title} · ${episodeTitle(episode)}`, context, title, episodeNumberOf(episode) || 1)
    .catch(() => {}).finally(() => { if (!currentPlaybackContext?.currentUrl) stopFollowing(''); });
}
// The TV could not play the episode: never reached the phone (another network, AP isolation, a VPN), or the stream
// stopped working (an address that ran out: resolved again once a minute at most).
const CAST_WIFI_HELP = 'TV가 폰에 접속하지 못했습니다. 폰과 TV가 같은 Wi-Fi인지, VPN·게스트 Wi-Fi가 아닌지 확인하세요';
async function castFailed() {
  const stats = await window.lilac.castStats?.().catch(() => null);
  if (stats && !stats.hits) return void (cast.follow ? stopFollowing(CAST_WIFI_HELP) : toast(CAST_WIFI_HELP));
  if (!castingThis()) return;
  const context = currentPlaybackContext;
  if (context?.episode && !context.offline && Date.now() - cast.retriedAt > 60000) {
    cast.retriedAt = Date.now();
    toast('TV 재생이 끊겨 영상 주소를 다시 받아옵니다');
    return void replayEpisode(context, cast.position);
  }
  stopFollowing('TV에서 재생하지 못해 폰에서 이어서 재생합니다');
}
function castSeek(value) {
  const time = Math.max(0, Number(value) || 0);
  cast.position = time; cast.seekUntil = Date.now() + 2500;
  clearTimeout(cast.seekTimer);
  cast.seekTimer = setTimeout(() => castControl({ action: 'seek', position: time }), 200);
  setTimeout(() => $('#video').dispatchEvent(new Event('timeupdate')), 0);
}
(() => {
  const video = $('#video'), proto = HTMLMediaElement.prototype;
  const time = Object.getOwnPropertyDescriptor(proto, 'currentTime'), paused = Object.getOwnPropertyDescriptor(proto, 'paused');
  const nativePlay = proto.play, nativePause = proto.pause;
  cast.native = { setTime: t => time.set.call(video, t), play: () => nativePlay.call(video), pause: () => nativePause.call(video) };
  Object.defineProperty(video, 'currentTime', {
    configurable: true,
    get() { return castingThis() ? cast.position : time.get.call(video); },
    set(value) {
      if (castingThis()) return castSeek(value);
      if (castFollowing()) cast.pendingPosition = Number(value) || 0;
      time.set.call(video, value);
    },
  });
  Object.defineProperty(video, 'paused', { configurable: true, get() { return castingThis() ? !['playing', 'buffering'].includes(cast.player) : paused.get.call(video); } });
  video.play = function () {
    if (!castFollowing()) return nativePlay.call(video);
    if (castingThis()) {
      if (cast.player === 'idle' && cast.idleReason === 'finished') sendToCast({ position: 0, rate: video.playbackRate || 1 }).catch(() => {});
      else if (Date.now() > (cast.restoringUntil || 0)) castControl({ action: 'play' });
    }
    return Promise.resolve();
  };
  video.pause = function () {
    if (castingThis()) castControl({ action: 'pause' });
    return nativePause.call(video);
  };
})();
// The episode on the TV is kept, so a page loaded again while it plays there (the app reopened, its screen recreated)
// takes it back without sending it to the TV again: the TV's media is told by its address on the LAN gateway.
const CAST_RESUME_KEY = 'castResume';
function rememberCast(event) {
  try {
    const { resolving, ...context } = currentPlaybackContext || {};
    // Work in progress (jimakuListing and such: promises) is left out: it would come back as {}.
    const data = { src: cast.loadedSrc, url: event.url || cast.remoteUrl, name: $('#playerTitle').textContent, context };
    localStorage.setItem(CAST_RESUME_KEY, JSON.stringify(data, (key, value) => typeof value?.then === 'function' ? undefined : value));
  } catch {}
}
function restoreCast(media) {
  if (cast.follow || currentPlaybackContext?.currentUrl || currentPlaybackContext?.resolving || !media?.url) return false;
  let saved = null;
  try { saved = JSON.parse(localStorage.getItem(CAST_RESUME_KEY) || 'null'); } catch {}
  if (!saved?.src || saved.url !== media.url) return false;
  Object.assign(cast, { loadedSrc: saved.src, remoteUrl: saved.url, follow: true, position: media.position || 0, duration: media.duration > 0 ? media.duration : 0, rate: media.rate || 1, player: media.playerState || 'idle', restoringUntil: Date.now() + 8000 });
  try {
    closeDetailForPlayer();
    play(saved.src, saved.name, { ...saved.context, resumeSeconds: undefined });
  } catch (error) { console.warn('[cast] restore', error?.message); }
  // play() set the history's resume point: applied now it would send the TV back there.
  pendingResumeSeconds = null; pendingResumeProgress = 0;
  cast.native.pause(); hlsPlayer?.stopLoad();
  hlsPlayer?.once(window.Hls.Events.MANIFEST_PARSED, () => hlsPlayer?.stopLoad());
  $('#playerTitle').textContent = saved.name;
  try { updatePlayerTitle(); } catch {}
  showCastOverlay();
  // The controls show the TV's state: play() above left them as a fresh episode's (paused).
  setTimeout(() => {
    if (!castingThis()) return;
    const video = $('#video');
    if (['playing', 'buffering'].includes(cast.player)) { video.dispatchEvent(new Event('play')); video.dispatchEvent(new Event('playing')); }
    video.dispatchEvent(new Event('timeupdate'));
  }, 0);
  return true;
}
function applyCastState(next) {
  const state = next?.state || 'unavailable';
  if (state !== 'connected') stopFollowing('TV 연결이 끊겨 폰에서 이어서 재생합니다');
  Object.assign(cast, { state, device: next?.device || '' });
  if (cast.state !== 'connected') cast.loadedSrc = null;
  const button = $('#castButton'), connected = cast.state === 'connected';
  button.classList.toggle('connected', connected);
  button.classList.toggle('connecting', cast.state === 'connecting');
  const label = connected ? `TV 연결됨${cast.device ? `: ${cast.device}` : ''}` : 'TV로 보내기';
  button.setAttribute('aria-label', label); button.title = label;
  showCastOverlay();
  if (connected) restoreCast(next?.media);
}
// The TV's player state as the events #video would have sent.
function applyCastStatus(event) {
  const was = cast.player, now = event.playerState || 'idle', video = $('#video');
  if (event.duration > 0) cast.duration = event.duration;
  if (event.rate) cast.rate = event.rate;
  if (now !== 'idle' && Number.isFinite(event.position) && Date.now() > cast.seekUntil) cast.position = event.position;
  cast.idleReason = event.idleReason || '';
  if (!castingThis() || (event.url && cast.remoteUrl && event.url !== cast.remoteUrl)) return;
  cast.player = now;
  if (now === 'playing' && was !== 'playing') { video.dispatchEvent(new Event('play')); video.dispatchEvent(new Event('playing')); }
  else if (now === 'paused' && was !== 'paused') video.dispatchEvent(new Event('pause'));
  else if (now === 'idle' && was !== 'idle' && cast.idleReason === 'finished') video.dispatchEvent(new Event('ended'));
  else if (now === 'idle' && was !== 'idle' && cast.idleReason === 'error') castFailed();
  syncCastScreen();
}
window.lilac.onCastEvent?.(event => {
  if (event?.type === 'state') applyCastState(event);
  else if (event?.type === 'loaded') {
    if (!event.ok) { cast.sendingSrc = null; return void castFailed(); }
    cast.loadedSrc = event.src || null; cast.sendingSrc = null;
    if (event.url) cast.remoteUrl = event.url;
    if (cast.loadedSrc && cast.loadedSrc === currentPlaybackContext?.currentUrl) {
      if (!event.refresh) cast.player = 'buffering';
      cast.follow = true; window.LilacNativePlayer?.stop?.(); cast.native.pause(); hlsPlayer?.stopLoad();
      rememberCast(event);
    }
    showCastOverlay();
    if (!event.refresh) toast(`TV에서 재생 중${cast.device ? ` · ${cast.device}` : ''}`);
  } else if (event?.type === 'progress') {
    if (event.duration > 0) cast.duration = event.duration;
    if (Date.now() > cast.seekUntil) cast.position = event.position || 0;
    if (castingThis()) $('#video').dispatchEvent(new Event('timeupdate'));
  } else if (event?.type === 'status') applyCastStatus(event);
  else if (event?.type === 'ended') {
    if (cast.follow) stopFollowing('TV 전송이 끝나 폰에서 이어서 재생합니다'); else toast('TV 연결이 끊겼습니다');
    cast.loadedSrc = null;
    localStorage.removeItem(CAST_RESUME_KEY);
  } else if (event?.type === 'open') {
    // A Cast notification was tapped: back to the player showing the episode on the TV.
    if (!castingThis()) return void window.lilac.castState?.().then(next => { if (next?.state === 'connected') restoreCast(next.media); }).catch(() => {});
    if (!document.body.classList.contains('player-mode')) { closeDetailForPlayer(); enterPlayer(); }
    showCastOverlay();
  } else if (event?.type === 'error' && !castingThis()) toast(`TV에서 재생하지 못했습니다${event.message ? ` (${event.message})` : ''}`);
});
window.lilac.castState?.().then(applyCastState, () => applyCastState(null));
// Another episode loaded while following the TV goes to the TV, from the place the player would have resumed at.
$('#video').addEventListener('loadedmetadata', () => {
  const src = currentPlaybackContext?.currentUrl;
  if (!castFollowing() || castingThis() || !src || cast.sendingSrc === src) return;
  cast.sendingSrc = src; cast.native.pause(); hlsPlayer?.stopLoad(); showCastOverlay();
  setTimeout(() => {
    const position = cast.pendingPosition ?? 0; cast.pendingPosition = null;
    sendToCast({ position, rate: $('#video').playbackRate || 1 }).catch(error => { cast.sendingSrc = null; toast(`TV 전송 실패: ${error?.message || error}`); });
  }, 0);
});
$('#video').addEventListener('waiting', () => { if (castFollowing()) $('#playerEmpty').classList.add('hidden'); });
$('#video').addEventListener('ratechange', () => { if (castingThis()) castControl({ action: 'rate', rate: $('#video').playbackRate || 1 }); });
$('#castButton').onclick = async () => {
  const video = $('#video'), src = currentPlaybackContext?.currentUrl;
  try {
    if (cast.state === 'connected' && (!src || cast.loadedSrc === src)) return void await window.lilac.castChoose();
    if (!src) return toast('재생 중인 영상이 없습니다.');
    await sendToCast({ position: video.currentTime || 0, rate: video.playbackRate || 1 });
  } catch (error) { toast(`TV 전송 실패: ${error?.message || error}`); }
};
$('#subtitleEnabled').addEventListener('change', event => {
  if (castingThis()) castControl({ action: 'subtitles', enabled: event.target.checked });
  syncCastScreen();
});
(() => {
  const overlay = $('#castOverlay');
  if (!overlay) return;
  const syncVolUI = ratio => {
    const clamped = Math.max(0, Math.min(1, Number(ratio) || 0));
    const pct = Math.round(clamped * 100);
    if (clamped > 0) cast.lastVol = clamped;
    $('#castVolSlider').value = String(pct);
    $('#castVolValue').textContent = `${pct}%`;
    $('#castMuteBtn').classList.toggle('muted', pct === 0);
  };
  $('#castClose').onclick = () => $('#playerBack').click();
  $('#castDeviceBtn').onclick = () => $('#castButton').click();
  $('#castSubBtn').onclick = () => { closeCastPopovers(); showPlayerSettingsTab('subtitle'); openPlayerSettings(true); };
  $('#castEpBtn').onclick = () => { closeCastPopovers(); openEpisodePanel(true); };
  $('#castNextBtn').onclick = () => { closeCastPopovers(); $('#nextEpisode').click(); };
  $('#castRewind').onclick = () => $('#rewindPlayer').click();
  $('#castForward').onclick = () => $('#forwardPlayer').click();
  $('#castPlayPause').onclick = () => $('#togglePlayer').click();
  $('#castVolBtn').onclick = async e => {
    e.stopPropagation();
    const pop = $('#castVolPopover'), opening = pop.classList.contains('hidden');
    closeCastPopovers();
    if (!opening) return;
    pop.classList.remove('hidden');
    $('#castVolBtn').classList.add('active');
    try {
      const res = await window.__lilacDevice?.getVolume?.();
      if (res && typeof res.volume === 'number' && Number.isFinite(res.volume)) syncVolUI(res.volume);
    } catch {}
  };
  $('#castVolSlider').oninput = e => {
    const val = Number(e.target.value) / 100;
    syncVolUI(val);
    window.__lilacDevice?.setVolume?.(val).catch?.(() => {});
  };
  $('#castMuteBtn').onclick = () => {
    const cur = Number($('#castVolSlider').value) / 100;
    const next = cur > 0 ? 0 : (cast.lastVol || 0.5);
    syncVolUI(next);
    window.__lilacDevice?.setVolume?.(next).catch?.(() => {});
  };
  $('#castSpeedBtn').onclick = e => {
    e.stopPropagation();
    const pop = $('#castSpeedPopover'), opening = pop.classList.contains('hidden');
    closeCastPopovers();
    if (!opening) return;
    pop.classList.remove('hidden');
    syncCastScreen();
  };
  $$('[data-cast-speed]').forEach(btn => btn.onclick = () => {
    const speed = Number(btn.dataset.castSpeed) || 1;
    const video = $('#video');
    video.playbackRate = speed;
    $('#speed').value = String(speed);
    localStorage.setItem('defaultSpeed', String(speed));
    cast.rate = speed;
    syncPlayerSettingsUI();
    closeCastPopovers();
    syncCastScreen();
  });
  const seek = $('#castSeek');
  seek.addEventListener('pointerdown', () => { cast.scrubbing = true; });
  ['pointerup', 'pointercancel', 'change'].forEach(ev => seek.addEventListener(ev, () => { cast.scrubbing = false; }));
  seek.oninput = e => {
    const val = Number(e.target.value);
    e.target.style.setProperty('--seek', `${val / 10}%`);
    const dur = playbackDuration();
    if (dur) {
      const target = dur * val / 1000;
      $('#castCurrentTime').textContent = formatTime(target);
      seekPlayer(target);
    }
  };
  overlay.addEventListener('click', e => {
    if (!e.target.closest('.cast-popover, #castVolBtn, #castSpeedBtn')) closeCastPopovers();
    if (playerSettingsOpen() && !e.target.closest('#castSubBtn, #castEpBtn')) openPlayerSettings(false);
  });
  $('#video').addEventListener('timeupdate', () => { if (cast.screenActive) syncCastTime(); });
  ['play', 'playing', 'pause', 'ratechange', 'loadedmetadata'].forEach(ev => {
    $('#video').addEventListener(ev, () => { if (cast.screenActive) syncCastScreen(); });
  });
})();
$('#closePlayerSettings').onclick = () => { openPlayerSettings(false); $('#playerSettingsButton').focus(); };
$('#psAutoPlay').onchange = event => localStorage.setItem('playerAutoPlay', String(event.target.checked));
$('#psSkipButton').onchange = event => { localStorage.setItem('playerSkipButton', String(event.target.checked)); updateSkipState($('#video')); };
$('#psAutoSkip').onchange = event => localStorage.setItem('playerAutoSkip', String(event.target.checked));
// 뒤로/앞으로 이동: the same setting as 설정 > 재생 (1–120 seconds), kept in step with that page.
function setSeekSeconds(value) {
  const seconds = Math.min(120, Math.max(1, Math.round(Number(value)) || 10));
  localStorage.setItem('seekSeconds', String(seconds));
  if ($('#seekSeconds')) $('#seekSeconds').value = String(seconds);
  syncPlayerSettingsUI();
  if (cast.screenActive) syncCastScreen();
}
$$('#psSeekSteps button').forEach(button => button.onclick = () => setSeekSeconds(button.dataset.seek));
$('#psSeekSeconds').onchange = event => setSeekSeconds(event.target.value);
$$('#psSubtitleSources button').forEach(button => button.onclick = () => selectSubtitleSource(button.dataset.source));
$('#psSubtitleSync').onchange = event => { setSubtitleSync(event.target.value); syncPlayerSettingsUI(); };
$('#psSubtitleSize').oninput = event => { setSubtitleSetting('subtitleSize', event.target.value); applyCueStyle(); window.LilacAss?.setScale(assFontScale()); };
$('#psSubtitleLineHeight').oninput = event => { setSubtitleSetting('subtitleLineHeight', event.target.value); renderCueStyle(); };
$('#psLineHeightReset').onclick = () => { setSubtitleSetting('subtitleLineHeight', 0); renderCueStyle(); };
$('#psSubtitlePosition').oninput = event => { setSubtitleSetting('subtitlePosition', event.target.value); applyVttLayout(); };
$$('[data-ps-sync]').forEach(button => button.onclick = () => {
  const delta = Number(button.dataset.psSync), current = Number(localStorage.getItem('subtitleSync') || 0);
  setSubtitleSync(delta === 0 ? 0 : current + delta);
});
$('#psVttStyle').onchange = event => { localStorage.setItem('vttStyle', String(event.target.checked)); applyCueStyle(); };
$('#psVttBold').onchange = event => { setSubtitleSetting('vttBold', event.target.checked); applyCueStyle(); };
$('#psVttOutline').oninput = event => { setSubtitleSetting('vttOutline', event.target.value); applyCueStyle(); };
$('#psChooseFont').onclick = () => $('#chooseSubtitleFont').click();
$$('#psSpeeds button').forEach(button => button.onclick = () => {
  finishSpaceHold(false);
  const speed = Number(button.dataset.speed), video = $('#video');
  video.playbackRate = speed; $('#speed').value = String(speed); localStorage.setItem('defaultSpeed', String(speed));
  const index = SPEED_OPTIONS.indexOf(speed); if (index >= 0 && $('#defaultSpeed')) { $('#defaultSpeed').value = String(index); $('#speedLabel').textContent = `${speed.toFixed(2)}x`; }
  syncPlayerSettingsUI();
});
$('#previousEpisode').onclick = () => playSiblingEpisode(siblingEpisode(-1));
$('#nextEpisode').onclick = () => playSiblingEpisode(siblingEpisode(1));
$('#lockPlayer').onclick = () => setPlayerLocked(true);
$('#playerBack').addEventListener('click', () => { if (document.pictureInPictureElement) document.exitPictureInPicture().catch(() => {}); if ('mediaSession' in navigator) { navigator.mediaSession.metadata = null; navigator.mediaSession.playbackState = 'none'; } });
$('#playerBack').addEventListener('click', () => finishSpaceHold(false));
$$('#psAspects button').forEach(button => button.onclick = () => { localStorage.setItem('playerAspect', button.dataset.aspect); applyPlayerAspect(); });
$('#unlockPlayer').onclick = event => { event.stopPropagation(); setPlayerLocked(false); };
// Settings stay open while the pointer is on them; a click on the video closes them (Android dropdown).
$('#playerSettings').addEventListener('pointerdown', event => event.stopPropagation());
$('#video').addEventListener('ratechange', () => { if (playerSettingsOpen()) syncPlayerSettingsUI(); });
window.LilacCleanup?.init({ getAspect: playerAspect, notify: toast });
window.LilacAnime4K?.init({ getAspect: playerAspect, notify: toast });
syncPlayerSettingsUI();
applyPlayerAspect();
// 자막 파일 저장: the subtitle on screen (with the fonts its ASS uses) to the phone's Download/LilacAnime/자막 folder or
// the share menu (Drive's "Drive에 저장"). Several episodes at once: 설정 > 자막 > 자막 저장.
const exportTitle = () => currentPlaybackContext.subtitleTitle || $('#playerTitle').textContent.split(' · ')[0] || '';
const exportEpisodeNumber = episode => episodeNumberOf(episode) ?? String(episode?.name || '');
function exportSkipped(skipped) {
  const parts = [];
  if (skipped?.partial?.length) parts.push(`번역 미완료 ${skipped.partial.length}개`);
  if (skipped?.missing?.length) parts.push(`자막 없음 ${skipped.missing.length}개`);
  return parts.join(', ');
}
function exportDone(result, share) {
  const skipped = exportSkipped(result.skipped);
  if (share) toast(`공유 메뉴에서 'Drive에 저장'을 고르면 드라이브에 올라가요.${skipped ? ` (건너뜀: ${skipped})` : ''}`);
  else toast(`${String(result.where || '').replace(/^Download\//, '다운로드/')} 폴더에 저장했어요.${skipped ? ` (건너뜀: ${skipped})` : ''}`);
}
let exportBusy = false;
async function runSubtitleExport(request, share) {
  if (exportBusy) return;
  exportBusy = true;
  try { exportDone(await window.lilac.exportSubtitles({ ...request, target: share ? 'share' : 'device', timeZone: -new Date().getTimezoneOffset() }), share); }
  catch (error) { toast(ipcMessage(error)); }
  finally { exportBusy = false; }
}
async function exportCurrentSubtitle(share) {
  const subtitle = currentSubtitle;
  if (!subtitle?.path) { toast('지금 적용된 자막이 없어요.'); return; }
  const current = { path: subtitle.path, assPath: subtitle.assPath || null, fonts: subtitle.fonts || [], label: subtitle.label || '', source: subtitle.source || '' };
  await runSubtitleExport({ title: exportTitle(), number: exportEpisodeNumber(currentPlaybackContext.episode), current }, share);
}
$('#exportSubtitleDevice').onclick = () => exportCurrentSubtitle(false);
$('#exportSubtitleShare').onclick = () => exportCurrentSubtitle(true);
// 설정 > 자막 > 자막 저장: the kept subtitles as work cards (poster, title); 저장 / 공유 open a picker of its episodes.
let subtitleSaveWorks = [];
function historyWorkNotes() {
  return (state.history || []).filter(item => item.episode).map(item => {
    const title = item.subtitleTitle || String(item.name || '').split(' · ')[0];
    return { work: { id: String(item.anime?.mal_id || item.anime?.id || title), title, image: historyImage(item) || '' }, episodes: [{ key: episodeRef(item.episode), number: episodeNumberOf(item.episode) ?? String(item.episode?.name || ''), name: episodeTitle(item.episode) }] };
  });
}
const subtitleSaveEpisodeName = episode => episode.name || (episode.number !== null && episode.number !== '' ? `${episode.number}화` : '회차 모름');
// The search: the title's words without spaces or case, any part of it ("모브 2기", "모브2").
const subtitleSaveKey = value => String(value || '').toLowerCase().replace(/\s+/g, '');
function renderSubtitleSaves() {
  const list = $('#subtitleSavesList'); list.replaceChildren();
  const query = subtitleSaveKey($('#subtitleSavesSearch').value);
  const shown = query ? subtitleSaveWorks.filter(work => subtitleSaveKey(work.title || '작품을 모르는 자막').includes(query)) : subtitleSaveWorks;
  $('#subtitleSavesState').textContent = !subtitleSaveWorks.length ? '저장된 자막이 없어요. 재생 중 자막을 켜면 여기에 모여요.' : query ? (shown.length ? `${subtitleSaveWorks.length}개 작품 중 ${shown.length}개` : '찾는 작품이 없어요.') : `${subtitleSaveWorks.length}개 작품`;
  for (const work of shown) {
    const card = document.createElement('button'); card.type = 'button'; card.className = 'subtitle-save-work';
    const name = document.createElement('b'); name.className = 'subtitle-save-name'; name.textContent = work.title || '작품을 모르는 자막'; name.title = name.textContent;
    // No poster (or one that does not load): the title's first letter.
    const blank = () => { const box = document.createElement('div'); box.className = 'subtitle-save-thumb blank'; box.textContent = [...name.textContent][0] || '?'; return box; };
    let thumb = blank();
    if (work.image) { thumb = document.createElement('img'); thumb.className = 'subtitle-save-thumb'; thumb.alt = ''; thumb.loading = 'lazy'; thumb.src = work.image; thumb.onerror = () => thumb.replaceWith(blank()); }
    const count = document.createElement('small'); count.className = 'subtitle-save-count'; count.textContent = `자막 ${work.episodes.length}화`;
    card.setAttribute('aria-label', `${name.textContent} · 자막 ${work.episodes.length}화 · 회차 골라 저장`);
    card.onclick = () => pickSubtitleSaveEpisodes(work);
    card.append(thumb, name, count); list.append(card);
  }
}
// The picker: every finished episode ticked, unfinished translations shown but not pickable; 저장 or 공유.
function pickSubtitleSaveEpisodes(work) {
  const dialog = $('#subtitleSaveDialog'), list = $('#subtitleSaveEpisodes'), all = $('#subtitleSaveAll'), ok = $('#subtitleSaveOk'), share = $('#subtitleSaveShare'), remove = $('#subtitleSaveDelete');
  const ready = work.episodes.filter(episode => !episode.partial), picked = new Set(ready.map(episode => episode.key));
  $('#subtitleSaveTitle').textContent = work.title || '작품을 모르는 자막';
  const update = () => {
    all.checked = ready.length > 0 && picked.size === ready.length; all.indeterminate = picked.size > 0 && picked.size < ready.length; all.disabled = !ready.length;
    list.querySelectorAll('input').forEach(box => { box.checked = picked.has(box.value); });
    ok.disabled = share.disabled = remove.disabled = !picked.size;
    $('#subtitleSaveSummary').textContent = !picked.size ? '저장할 회차를 골라 주세요.' : picked.size === 1 ? '1개 회차 · 자막 파일 하나로 저장해요' : `${picked.size}개 회차 · ZIP 하나로 묶어요`;
  };
  list.replaceChildren(...work.episodes.map(episode => {
    const label = document.createElement('label'); if (episode.partial) label.className = 'partial';
    const box = document.createElement('input'); box.type = 'checkbox'; box.value = episode.key; box.disabled = episode.partial;
    box.onchange = () => { box.checked ? picked.add(episode.key) : picked.delete(episode.key); update(); };
    const text = document.createElement('span'), what = document.createElement('small');
    what.textContent = episode.partial ? '번역이 끝나지 않음' : (episode.label || episode.source || '');
    text.append(document.createTextNode(subtitleSaveEpisodeName(episode)), what); label.append(box, text);
    return label;
  }));
  all.onchange = () => { picked.clear(); if (all.checked) ready.forEach(episode => picked.add(episode.key)); update(); };
  $('#subtitleSaveCancel').onclick = () => dialog.close();
  const go = toShare => {
    const episodes = work.episodes.filter(episode => picked.has(episode.key)).map(episode => ({ key: episode.key, number: episode.number ?? episode.name }));
    dialog.close();
    if (episodes.length) runSubtitleExport({ title: work.title || '자막', episodes }, toShare);
  };
  ok.onclick = () => go(false); share.onclick = () => go(true);
  // 삭제: the picked episodes' kept subtitles (and the files the app downloaded for them) go, after a confirm.
  remove.onclick = async () => {
    const keys = [...picked];
    if (!keys.length || !await askConfirm(`${work.title || '이 작품'}의 자막 ${keys.length}개 회차를 삭제할까요? 되돌릴 수 없어요.`, { title: '자막 삭제', ok: '삭제', danger: true })) return;
    dialog.close();
    let failed = 0;
    for (const key of keys) {
      try { for (const entry of await window.lilac.savedSubtitles(key) || []) await window.lilac.removeSavedSubtitle(key, entry.id); }
      catch { failed++; }
    }
    toast(failed ? `${keys.length - failed}개 회차를 삭제했어요. ${failed}개는 지우지 못했어요.` : `${keys.length}개 회차 자막을 삭제했어요.`);
    loadSubtitleSaves();
  };
  update(); dialog.showModal(); list.scrollTop = 0;
}
async function loadSubtitleSaves() {
  $('#subtitleSavesState').textContent = '저장된 자막을 모으는 중...';
  try { subtitleSaveWorks = await window.lilac.subtitleWorks({ notes: historyWorkNotes() }) || []; }
  catch (error) { $('#subtitleSavesState').textContent = ipcMessage(error); return; }
  renderSubtitleSaves();
}
$('#subtitleSavesSearch').oninput = () => renderSubtitleSaves();
// The field goes beside the magnifier pressed: the phone's top bar, or the page's heading on a wide screen.
function openSubtitleSavesSearch(open, button) {
  const input = $('#subtitleSavesSearch'), head = document.querySelector('.settings-detail-head');
  if (open && button) button.before(input);
  input.hidden = !open; head?.classList.toggle('searching', open && head.contains(input));
  document.querySelectorAll('[data-search-toggle]').forEach(toggle => { toggle.setAttribute('aria-expanded', String(open)); toggle.setAttribute('aria-label', open ? '검색 닫기' : '작품 검색'); });
  if (open) input.focus();
  else if (input.value) { input.value = ''; renderSubtitleSaves(); }
}
document.querySelectorAll('[data-search-toggle]').forEach(button => { button.onclick = () => openSubtitleSavesSearch($('#subtitleSavesSearch').hidden, button); });
$('#subtitleSavesSearch').onkeydown = event => { if (event.key === 'Escape') { event.preventDefault(); openSubtitleSavesSearch(false); } };
document.querySelector('.settings-back')?.addEventListener('click', () => openSubtitleSavesSearch(false));
// Leaving 자막 관리 any other way (Android back, another category, the bottom bar) closes the search too, so its field
// does not stay in the top bar over another settings screen.
{
  const pane = document.querySelector('[data-settings-pane="subtitle-saves"]'), view = $('#settingsView');
  const leave = () => { if (!$('#subtitleSavesSearch').hidden && (pane?.hidden || !view?.classList.contains('settings-detail') || !view?.classList.contains('active'))) openSubtitleSavesSearch(false); };
  if (pane) new MutationObserver(leave).observe(pane, { attributes: true, attributeFilter: ['hidden'] });
  if (view) new MutationObserver(leave).observe(view, { attributes: true, attributeFilter: ['class'] });
}
$('#openSubtitleSaves').onclick = () => {
  openSubtitleSavesSearch(false);
  window.showSettingsPane?.('subtitle-saves', 'subtitle');
  const title = $('#settingsDetailTitle'); if (title) title.textContent = '자막 관리';
  document.querySelector('main')?.scrollTo({ top: 0 }); loadSubtitleSaves();
};
