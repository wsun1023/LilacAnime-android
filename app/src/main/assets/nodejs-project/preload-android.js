(function () {
  'use strict';

  // Mark document as Android
  document.documentElement.classList.add('android');

  // Uncaught errors and rejected promises reach logcat (LilacWeb, error level) with where they came from.
  window.addEventListener('error', (e) => {
    if (e.target && e.target !== window) {
      const t = e.target;
      console.error('[load-error]', t.tagName, t.src || t.href || '');
      return;
    }
    console.error('[uncaught]', e.message, `${e.filename}:${e.lineno}:${e.colno}`, e.error && e.error.stack ? e.error.stack : '');
  }, true);
  window.addEventListener('unhandledrejection', (e) => {
    const r = e.reason;
    console.error('[unhandled-rejection]', r && r.stack ? r.stack : String(r));
  });
  window.addEventListener('securitypolicyviolation', (e) => {
    console.warn('[csp]', e.violatedDirective, e.blockedURI);
  });

  document.addEventListener('DOMContentLoaded', () => {
    const aiState = document.getElementById('localAiState');
    if (aiState) {
      aiState.textContent = '인터넷 없이 이 기기에서 번역합니다. 모델만 받으면 바로 쓸 수 있어요.';
    }
  });

  const listeners = new Map();

  function addListener(channel, callback) {
    if (typeof callback !== 'function') return;
    if (!listeners.has(channel)) listeners.set(channel, new Set());
    listeners.get(channel).add(callback);
  }

  // Connect to SSE event stream for push events from Node backend
  let es = null;
  function connectEvents() {
    try {
      es = new EventSource('/__lilac_events');
      es.onmessage = (e) => {
        try {
          const msg = JSON.parse(e.data);
          const set = listeners.get(msg.channel);
          if (set) {
            for (const cb of set) {
              try { cb(msg.value); } catch (err) { console.error('[lilac-event]', err); }
            }
          }
        } catch {}
      };
      es.onerror = () => {
        try { es.close(); } catch {}
        setTimeout(connectEvents, 1500);
      };
    } catch {
      setTimeout(connectEvents, 1500);
    }
  }
  connectEvents();

  async function invoke(channel, ...args) {
    const res = await fetch(`/__lilac_ipc/${encodeURIComponent(channel)}`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(args)
    });
    if (!res.ok) {
      throw new Error(`IPC ${channel} HTTP ${res.status}`);
    }
    const data = await res.json();
    if (!data.ok) {
      throw new Error(data.error || `IPC ${channel} failed`);
    }
    return data.result;
  }

  window.lilac = {
    season: () => invoke('anime:season'),
    weeklySchedule: (day) => invoke('anime:weekly-schedule', day),
    providerSchedule: (provider, day) => invoke('provider:schedule', provider, day),
    top: () => invoke('anime:top'),
    search: (query) => invoke('anime:search', query),
    detail: (id) => invoke('anime:detail', id),
    linkkfHome: (page = 1, limit = 20) => invoke('linkkf:home', page, limit),
    linkkfDetail: (id) => invoke('linkkf:detail', id),
    linkkfEpisodes: (id) => invoke('linkkf:episodes', id),
    linkkfResolve: (episode) => invoke('linkkf:resolve', episode),
    linkkfSchedule: () => invoke('linkkf:schedule'),
    linkkfSections: () => invoke('linkkf:sections'),
    linkkfFilterTags: () => invoke('linkkf:filter-tags'),
    linkkfFilter: (request) => invoke('linkkf:filter', request),
    linkkfSearch: (query) => invoke('linkkf:search', query),
    linkkfExtras: (anime) => invoke('linkkf:extras', anime),
    linkkfRecordView: (postId) => invoke('linkkf:record-view', postId),
    linkaniStatus: (verify = false) => invoke('linkani:status', { verify }),
    linkaniLogin: (payload) => invoke('linkani:login', payload),
    linkaniRegister: (payload) => invoke('linkani:register', payload),
    linkaniLogout: () => invoke('linkani:logout'),
    providerCatalog: (provider, query = '', offset = 0, sort = '') => invoke('provider:catalog', provider, query, offset, sort),
    catalogFacets: (provider) => invoke('catalog:facets', provider),
    catalogBrowse: (provider, request) => invoke('catalog:browse', provider, request),
    catalogUpdates: (provider, offset = 0) => invoke('catalog:updates', provider, offset),
    providerSeason: (provider) => invoke('provider:season', provider),
    providerAiring: (provider) => invoke('provider:airing', provider),
    moeniEpisodes: id => invoke('provider:moeni-episodes', id),
    providerDetail: (anime) => invoke('provider:detail', anime),
    libraryRefresh: (list) => invoke('library:refresh', list),
    animeExtras: (anime) => invoke('anime:extras', anime),
    animeForYou: (request) => invoke('anime:for-you', request),
    animeReviews: (request) => invoke('anime:reviews', request),
    summarizeReviews: (request) => invoke('anime:summarize-reviews', request),
    translateReview: (request) => invoke('anime:translate-review', request),
    anilistStatus: () => invoke('anilist:status'),
    anilistConnect: (token) => invoke('anilist:connect', token),
    anilistDisconnect: () => invoke('anilist:disconnect'),
    anilistSettings: (change) => invoke('anilist:settings', change),
    anilistSyncEpisode: (request) => invoke('anilist:sync-episode', request),
    anilistEntry: (request) => invoke('anilist:entry', request),
    anilistFavourite: (request) => invoke('anilist:favourite', request),
    anilistSetFavourite: (request) => invoke('anilist:set-favourite', request),
    anilistSaveEntry: (request) => invoke('anilist:save-entry', request),
    anilistDeleteEntry: (request) => invoke('anilist:delete-entry', request),
    providerResolve: (episode) => invoke('provider:resolve', episode),
    whisperStatus: () => invoke('whisper:status'),
    whisperSelect: (id) => invoke('whisper:select', id),
    whisperAccel: (id) => invoke('whisper:accel', id),
    whisperInstall: () => invoke('whisper:install'),
    whisperDownload: (id) => invoke('whisper:download', id),
    whisperRemove: (id) => invoke('whisper:remove', id),
    whisperTranscribe: (request) => invoke('whisper:transcribe', request),
    whisperCancel: () => invoke('whisper:cancel'),
    whisperJump: (seconds) => invoke('whisper:jump', seconds),
    onWhisperProgress: (callback) => addListener('whisper:progress', callback),
    providerSubtitleTracks: (episode) => invoke('provider:subtitle-tracks', episode),
    crossSiteSubtitleTracks: (episode, anime = null) => invoke('provider:cross-site-tracks', episode, anime),
    koreanSiteSubtitleTracks: (episode, anime = null) => invoke('provider:korean-site-tracks', episode, anime),
    coverData: (url) => invoke('cover:data', url),
    opEdSkip: (request) => invoke('oped:get', request),
    clearOpEd: (mode) => invoke('oped:clear', mode),
    onOpEdStatus: (callback) => addListener('oped:status', callback),
    downloadMedia: (url, name) => invoke('media:download', url, name),
    onDownloadProgress: (callback) => addListener('download:progress', callback),
    downloads: () => invoke('downloads:list'),
    desktopSettings: () => invoke('desktop:settings'),
    setTrayMode: (enabled) => invoke('desktop:tray', Boolean(enabled)),
    dpiStatus: () => invoke('dpi:status'),
    setDpiSettings: (options) => invoke('dpi:set', options || {}),
    testDpiProxy: (url) => invoke('dpi:test', url || ''),
    onDpiChanged: (callback) => addListener('dpi:changed', callback),
    addDownload: (request) => invoke('downloads:add', request),
    cancelDownload: (id) => invoke('downloads:cancel', id),
    controlDownloads: (action, ids) => invoke('downloads:group', action, ids),
    resumeDownload: (id) => invoke('downloads:resume', id),
    removeDownload: (id) => invoke('downloads:remove', id),
    playDownload: (id) => invoke('downloads:play', id),
    openDownloadsFolder: () => invoke('downloads:open-folder'),
    downloadRoot: () => invoke('downloads:root'),
    chooseDownloadRoot: () => invoke('downloads:choose-root'),
    resetDownloadRoot: () => invoke('downloads:reset-root'),
    clearDownloads: () => invoke('downloads:clear'),
    onDownloadsChanged: (callback) => addListener('downloads:changed', callback),
    findSubtitle: (source, title, episode, anime, options) => invoke('subtitle:find', source, title, episode, anime, options),
    anissiaMakers: (title, anime) => invoke('anissia:makers', title, anime),
    // 사용자 지정 블로그 (rust/src/ipc/subfind/blogs.rs): blogs Anissia does not list, searched as the "blog" source.
    subtitleBlogs: () => invoke('subtitle-blogs:list'),
    addSubtitleBlog: (address, name) => invoke('subtitle-blogs:add', address, name || ''),
    removeSubtitleBlog: url => invoke('subtitle-blogs:remove', url),
    updateSubtitleBlog: (url, address, name) => invoke('subtitle-blogs:update', url, address || '', name || ''),
    searchSubtitleBlogs: (title, episode, anime, options) => invoke('subtitle-blogs:search', title, episode, anime, options || {}),
    exportSubtitles: (request) => invoke('subtitle-export:run', request),
    noteSubtitleWork: (note) => invoke('subtitle-export:note', note),
    subtitleWorks: (request) => invoke('subtitle-export:works', request || {}),
    remoteSubtitle: (url, referer) => invoke('subtitle:remote', url, referer),
    savedSubtitles: (key) => invoke('subtitle-store:list', key),
    saveSubtitle: (key, entry) => invoke('subtitle-store:save', key, entry),
    removeSavedSubtitle: (key, id) => invoke('subtitle-store:remove', key, id),
    subtitleCacheUsage: () => invoke('subtitle-cache:usage'),
    cleanSubtitleCache: () => invoke('subtitle-cache:clean'),
    clearSubtitleCache: () => invoke('subtitle-cache:clear-all'),
    mpvStatus: () => Promise.resolve({ available: false, path: '' }),
    mpvPlay: () => Promise.resolve(false),
    setPlayerFullscreen: (enabled) => invoke('player:fullscreen', Boolean(enabled)),
    chooseVideo: async () => (await invoke('file:video'))?.url || null,
    chooseSubtitle: async () => (await invoke('file:subtitle'))?.url || null,
    chooseSubtitleDetails: (request) => invoke('file:subtitle', request || {}),
    setWindowTheme: (light) => invoke('window:theme', Boolean(light)),
    setWindowButtons: (mode) => invoke('window:buttons', String(mode || 'page')),
    updateState: () => invoke('update:state'),
    checkUpdate: () => invoke('update:check'),
    downloadUpdate: () => invoke('update:download'),
    installUpdate: () => invoke('update:install'),
    setAutoUpdate: (value) => invoke('update:auto', value),
    onUpdateState: (callback) => addListener('update:state', callback),
    tmdbKey: () => invoke('tmdb:get'),
    resolveTitles: (list) => invoke('titles:resolve', list),
    resetTitle: (anime) => invoke('titles:reset', anime),
    resetAllTitles: () => invoke('titles:reset-all'),
    animeOverview: (anime) => invoke('anime:overview', anime),
    animeArtwork: (anime) => invoke('anime:artwork', anime),
    titleVariants: (query) => invoke('titles:variants', query),
    catalogKoreanSearch: (provider, query) => invoke('catalog:search-korean', provider, query),
    catalogIndexState: () => invoke('catalog-index:state'),
    activateCatalog: (provider) => invoke('catalog:activate', provider),
    onCatalogIndexState: (callback) => addListener('catalog-index:state', callback),
    setTmdbKey: (key) => invoke('tmdb:set', key),
    geminiSettings: () => invoke('gemini:get'),
    setGeminiSettings: (value) => invoke('gemini:set', value),
    defaultTranslationRules: () => invoke('translation:default-rules'),
    translateSubtitle: (options) => invoke('subtitle:translate', options),
    jimakuList: (anime, episode, preferred = '') => invoke('jimaku:list', anime, episode, preferred),
    jimakuDownload: (file, anime, episode) => invoke('jimaku:download', file, anime, episode),
    episodeThumbnails: (anime) => invoke('episode:thumbnails', anime),
    localRuntimeStatus: () => invoke('localai:runtime-status'),
    localAiAccel: (id) => invoke('localai:accel', id),
    releaseLocalAi: () => invoke('localai:release'),
    installLocalRuntime: () => invoke('localai:runtime-install'),
    onLocalRuntimeProgress: (callback) => addListener('localai:runtime-progress', callback),
    installLocalModel: (id) => invoke('localai:install', id),
    cancelLocalModelInstall: (id) => invoke('localai:cancel-install', id),
    addLocalModelFile: (engine) => invoke('localai:add-file', engine),
    setLocalModelOptions: (id, options) => invoke('localai:model-options', id, options),
    removeLocalModel: (id) => invoke('localai:remove', id),
    onLocalModelProgress: (callback) => addListener('localai:progress', callback),
    cancelTranslation: (id) => invoke('subtitle:cancel', id),
    jumpTranslation: (id, seconds) => invoke('subtitle:jump', id, seconds),
    prepareEpisodeSubtitle: (options) => invoke('subtitle:prepare', options),
    syncPreparedSubtitle: (request) => invoke('subtitle:prepare-sync', request),
    prepareEpisodeStream: (episode) => invoke('provider:prepare', episode),
    useEpisodeStream: (episode, stream) => invoke('stream:use', episode, stream),
    castState: () => invoke('cast:state'),
    castChoose: () => invoke('cast:choose'),
    castLoad: (request) => invoke('cast:load', request),
    castControl: (request) => invoke('cast:control', request),
    castStats: () => invoke('cast:stats'),
    onCastEvent: (callback) => addListener('cast:event', callback),
    streamAlive: (url, headers) => invoke('stream:alive', url, headers),
    streamWarm: (url, at) => invoke('stream:warm', url, at),
    syncSubtitle: (request) => invoke('subtitle-sync:run', request),
    retimeSubtitle: (request) => invoke('subtitle-sync:retime', request),
    prepareSubtitleSync: () => invoke('subtitle-sync:prepare'),
    cancelSubtitleSync: () => invoke('subtitle-sync:cancel'),
    onSubtitleSyncStatus: (callback) => addListener('subtitle-sync:status', callback),
    onTranslateProgress: (callback) => addListener('translate:progress', callback),
    defaultSubtitleFont: async (choice, customPath) => {
      const res = await invoke('font:default', choice, customPath);
      if (!res) return null;
      if (res.url) {
        const resp = await fetch(res.url);
        if (!resp.ok) return null;
        return { name: res.name, family: res.family, data: new Uint8Array(await resp.arrayBuffer()) };
      }
      if (res.data && Array.isArray(res.data.data)) {
        return { name: res.name, family: res.family, data: new Uint8Array(res.data.data) };
      }
      return res;
    },
    resolveSubtitleFonts: (assPath, fonts) => invoke('font:resolve', assPath, fonts),
    fontLibrary: () => invoke('font:library'),
    addLibraryFont: () => invoke('font:library-add'),
    removeLibraryFont: (id) => invoke('font:library-remove', id),
    chooseFont: () => invoke('file:font'),
    updateNotes: () => invoke('update:notes'),
    openExternal: (url) => invoke('open:external', url),
    saveScreenshot: (request) => invoke('player:screenshot', request),
    // 만화·소설 (rust/src/read, rust/src/ext). A work is {ext, url, title, coverUrl, media}; a file's ext is "local".
    extRepos: () => invoke('ext:repos'),
    extRepoAdd: (url) => invoke('ext:repo-add', url),
    extRepoRemove: (url) => invoke('ext:repo-remove', url),
    extRepoRefresh: (url) => invoke('ext:repo-refresh', url || ''),
    extCatalog: () => invoke('ext:catalog'),
    extInstalled: () => invoke('ext:installed'),
    extInstall: (id, repo) => invoke('ext:install', id, repo || ''),
    extUninstall: (id) => invoke('ext:uninstall', id),
    extToggle: (id, on) => invoke('ext:toggle', id, Boolean(on)),
    extPrefs: (id) => invoke('ext:prefs-get', id),
    setExtPref: (id, key, value) => invoke('ext:prefs-set', id, key, value),
    extVerify: (url) => invoke('ext:verify', url),
    readPopular: (ext, page, filters) => invoke('read:popular', ext, page, filters || null),
    readLatest: (ext, page, filters) => invoke('read:latest', ext, page, filters || null),
    readSearch: (ext, query, page, filters) => invoke('read:search', ext, query, page, filters || null),
    readFilters: (ext) => invoke('read:filters', ext),
    readDetail: (work, mode) => mode ? invoke('read:detail', work, mode) : invoke('read:detail', work),
    readPages: (work, chapter) => invoke('read:pages', work, chapter),
    readChapter: (work, chapter, name) => invoke('read:chapter', work, chapter, name || ''),
    readImport: () => invoke('read:local-import'),
    readLocalRemove: (id) => invoke('read:local-remove', id),
    readLibrary: () => invoke('read:library'),
    readHistory: () => invoke('read:history'),
    readHistoryRemove: (id) => invoke('read:history-remove', id),
    readFavorite: (work, on) => invoke('read:favorite', work, Boolean(on)),
    readProgress: (work, at) => invoke('read:progress', work, at),
    readMark: (work, chapters, done) => invoke('read:mark', work, chapters, Boolean(done)),
    readAnilistLink: (work, id) => invoke('read:anilist-link', work, id || null),
    readDownloads: () => invoke('read:download-list'),
    readDownload: (work, chapters) => invoke('read:download-start', work, chapters),
    readDownloadCancel: (id, chapters) => invoke('read:download-cancel', id, chapters || []),
    readDownloadDelete: (id, chapters) => invoke('read:download-delete', id, chapters || []),
    onReadDownload: (callback) => addListener('read:download-progress', callback),
    readTranslate: (work, chapter, name, options) => invoke('read:translate-start', work, chapter, name || '', options || {}),
    readTranslateCancel: (work, chapter) => invoke('read:translate-cancel', work, chapter),
    readTranslation: (work, chapter) => invoke('read:translate-get', work, chapter),
    readTranslateClear: (work, chapter) => invoke('read:translate-clear', work, chapter || ''),
    onReadTranslate: (callback) => addListener('read:translate-progress', callback),
    anilistSearchManga: (query) => invoke('anilist:search-manga', query),
    syncStatus: () => invoke('device-sync:status'),
    syncConnect: (server, password) => invoke('device-sync:connect', server, password),
    syncDisconnect: () => invoke('device-sync:disconnect'),
    syncRequest: (method, pathname, body) => invoke('device-sync:request', method, pathname, body)
  };

  // Android hardware back button hook called from MainActivity
  window.__lilacDevice = {
    async call(action, payload = {}) {
      try {
        const res = await fetch('/__lilac_device', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ action, payload })
        });
        return await res.json();
      } catch {
        return null;
      }
    },
    getBrightness: () => window.__lilacDevice.call('brightness', {}),
    setBrightness: (value) => window.__lilacDevice.call('brightness', { value }),
    resetBrightness: () => window.__lilacDevice.call('brightness', { value: -1 }),
    getVolume: () => window.__lilacDevice.call('volume', {}),
    setVolume: (value) => window.__lilacDevice.call('volume', { value }),
    setReader: (enabled) => window.__lilacDevice.call('reader', { enabled: Boolean(enabled) }),
    setKeepScreenOn: (enabled) => window.__lilacDevice.call('keep-screen-on', { enabled: Boolean(enabled) })
  };

  window.__lilacAndroidBack = function () {
    const dialogs = document.querySelectorAll('dialog[open]');
    if (dialogs.length) {
      // A reader's own settings sheet closes before the reader does.
      const sheet = dialogs[dialogs.length - 1].querySelector('.reader-sheet:not([hidden])');
      if (sheet) { sheet.hidden = true; return true; }
      dialogs[dialogs.length - 1].close();
      return true;
    }
    const playerView = document.getElementById('playerView');
    if (playerView && playerView.classList.contains('active')) {
      const ps = document.getElementById('playerSettings');
      if (ps && ps.classList.contains('open')) {
        document.getElementById('closePlayerSettings')?.click();
        return true;
      }
      const ep = document.getElementById('episodePanel');
      if (ep && ep.classList.contains('open')) {
        document.getElementById('closeEpisodePanel')?.click();
        return true;
      }
      const immersive = document.getElementById('immersivePlayer');
      if (immersive && immersive.classList.contains('locked')) {
        document.getElementById('unlockPlayer')?.classList.remove('hidden');
        return true;
      }
      const backBtn = document.getElementById('playerBack');
      if (backBtn) {
        backBtn.click();
        return true;
      }
    }
    if (typeof window.closeSettingsDetail === 'function' && window.closeSettingsDetail()) return true;
    // 만화·소설: their other pages go back to their home; from there, as on 애니's home, out of the app.
    if (window.LilacReading?.back()) return true;
    const activeView = document.querySelector('.view.active');
    if (activeView?.id === 'readView') return false;
    if (activeView && activeView.id !== 'homeView') {
      const homeNav = document.querySelector('.nav[data-view="home"]');
      if (homeNav) {
        homeNav.click();
        return true;
      }
    }
    return false;
  };
})();
