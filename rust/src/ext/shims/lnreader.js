// What LNReader's plugins are written against: CommonJS with a short list of packages (`require` refuses any other), and
// the adapter the app calls them through. `__libs` are the packages' own sources, run when first asked for.
(function (global) {
  'use strict';
  const { host, later, request, Headers } = global.__kit, libs = global.__libs;
  delete global.__kit; delete global.__libs;
  const dom = (op, ...args) => host('dom', op, ...args);
  const lazy = make => { let value; return () => value ||= make(); };
  const umd = source => { const module = { exports: {} }; source.call(global, module, module.exports); return module.exports; };

  // cheerio's nodes of an earlier call are let go when the next one begins.
  let forget = () => { };
  const cheerio = lazy(() => { const exports = {}; libs.cheerio(exports, dom); forget = exports.forget; delete exports.forget; exports.default = { load: exports.load }; return exports; });
  const ENTITIES = { amp: '&', lt: '<', gt: '>', quot: '"', apos: "'", nbsp: '\u00a0', ndash: '\u2013', mdash: '\u2014', lsquo: '\u2018', rsquo: '\u2019', ldquo: '\u201c', rdquo: '\u201d', hellip: '\u2026', middot: '\u00b7', copy: '\u00a9' };
  const decodeHtml = text => {
    if (!text || text.indexOf('&') < 0) return text;
    let unknown = false;
    const out = text.replace(/&(#x[0-9a-fA-F]+|#\d+|[a-zA-Z][a-zA-Z0-9]+);/g, (all, body) => {
      if (body.charCodeAt(0) === 35) {
        const code = body.charCodeAt(1) === 120 || body.charCodeAt(1) === 88 ? parseInt(body.slice(2), 16) : parseInt(body.slice(1), 10);
        if (code >= 0 && code <= 0x10ffff) {
          try { return String.fromCodePoint(code); } catch { return all; }
        }
        return all;
      }
      const hit = ENTITIES[body] ?? ENTITIES[body.toLowerCase()];
      if (hit !== undefined) return hit;
      unknown = true;
      return all;
    });
    return unknown ? host('unescape', text) : out;
  };
  const htmlparser2 = lazy(() => { const exports = {}; libs.htmlparser2(exports, decodeHtml); exports.default = { Parser: exports.Parser }; return exports; });
  const plugins = { customParseFormat: lazy(() => umd(libs.customParseFormat)), relativeTime: lazy(() => umd(libs.relativeTime)) };
  const dayjs = lazy(() => { const dayjs = umd(libs.dayjs); dayjs.extend(plugins.customParseFormat()); dayjs.extend(plugins.relativeTime()); return dayjs; });

  class Response {
    constructor(answer) {
      this.status = answer.status; this.statusText = answer.reason; this.url = answer.url; this.redirected = answer.redirected;
      this.headers = new Headers(answer.headers); this.ok = this.status >= 200 && this.status <= 299;
      Object.defineProperty(this, '_body', { value: answer.body });
    }
    async text() { return this._body; }
    async json() { return JSON.parse(this._body); }
    async arrayBuffer() { return new TextEncoder().encode(this._body).buffer; }
    async blob() { throw new Error('blob() is not supported'); }
    clone() { return this; }
  }
  const send = (url, init = {}, options) => request(String(init.method || 'GET').toUpperCase(), typeof url === 'object' && url.url ? url.url : url, init.headers, init.body, { follow: init.redirect !== 'manual', ...options });
  const isChallenge = e => typeof e?.message === 'string' && e.message.startsWith('CLOUDFLARE_CHALLENGE ');
  const fetchApi = async (url, init) => new Response(await send(url, init || {}));
  const fetchText = async (url, init, encoding) => (await send(url, init || {}, { encoding: encoding || 'utf-8' })).body;
  const fetchFile = async (url, init) => { try { return (await send(url, init || {}, { base64: true })).body; } catch (e) { if (isChallenge(e)) throw e; return ''; } };
  global.fetch = fetchApi; global.Response = Response;

  const NovelStatus = { Unknown: 'Unknown', Ongoing: 'Ongoing', Completed: 'Completed', Licensed: 'Licensed', PublishingFinished: 'Publishing Finished', Cancelled: 'Cancelled', OnHiatus: 'On Hiatus', STUB: 'STUB', Inactive: 'Inactive' };
  const FilterTypes = { TextInput: 'Text', Picker: 'Picker', CheckboxGroup: 'Checkbox', Switch: 'Switch', ExcludableCheckboxGroup: 'XCheckbox' };
  const isUrlAbsolute = url => {
    if (!url) return false;
    if (url.indexOf('//') === 0) return true;
    if (url.indexOf('://') === -1 || url.indexOf('.') === -1 || url.indexOf('/') === -1) return false;
    if (url.indexOf(':') > url.indexOf('/')) return false;
    return url.indexOf('://') < url.indexOf('.');
  };
  const cover = 'data:image/svg+xml,' + encodeURIComponent('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 2 3"><rect width="2" height="3" fill="#333"/></svg>');

  // Kept values: {value, created, expires}. A setting never touched gives the plugin's own default.
  const settings = () => global.__extension?.pluginSettings || {};
  const storage = {
    get(key, raw) {
      const kept = host('prefGet', String(key));
      if (kept && kept.expires && Date.now() > kept.expires) storage.delete(key);
      else if (kept) return raw ? { ...kept, created: new Date(kept.created || 0), expires: kept.expires ? new Date(kept.expires) : undefined } : kept.value;
      const fallback = settings()[key]?.value;
      return fallback === undefined ? undefined : raw ? { created: new Date(), value: fallback } : fallback;
    },
    set(key, value, expires) { host('prefSet', String(key), { value: value === undefined ? null : value, created: Date.now(), ...(expires ? { expires: expires instanceof Date ? expires.getTime() : Number(expires) } : {}) }); },
    delete(key) { host('prefDelete', String(key)); },
    clearAll() { for (const key of storage.getAllKeys()) storage.delete(key); },
    getAllKeys() { return host('prefKeys'); },
  };
  const memStorage = () => {
    const map = new Map();
    return {
      get(key) { return map.get(String(key)); },
      set(key, value) { map.set(String(key), value); },
      delete(key) { map.delete(String(key)); },
      clearAll() { map.clear(); },
      getAllKeys() { return [...map.keys()]; },
    };
  };
  const local = memStorage(), session = memStorage();

  const packages = {
    'cheerio': cheerio, 'htmlparser2': htmlparser2, 'dayjs': dayjs,
    'dayjs/plugin/customParseFormat': plugins.customParseFormat, 'dayjs/plugin/relativeTime': plugins.relativeTime,
    'urlencode': () => { const encode = (text, label = 'utf-8') => host('urlencode', String(text), label), decode = (text, label = 'utf-8') => host('urldecode', String(text), label); return Object.assign(encode, { encode, decode, default: encode }); },
    '@libs/fetch': () => ({ fetchApi, fetchText, fetchFile }),
    '@libs/novelStatus': () => ({ NovelStatus }),
    '@libs/isAbsoluteUrl': () => ({ isUrlAbsolute }),
    '@libs/filterInputs': () => ({
      FilterTypes,
      isPickerValue: q => q.type === FilterTypes.Picker && typeof q.value === 'string',
      isCheckboxValue: q => q.type === FilterTypes.CheckboxGroup && Array.isArray(q.value),
      isSwitchValue: q => q.type === FilterTypes.Switch && typeof q.value === 'boolean',
      isTextValue: q => q.type === FilterTypes.TextInput && typeof q.value === 'string',
      isXCheckboxValue: q => q.type === FilterTypes.ExcludableCheckboxGroup && typeof q.value === 'object' && !Array.isArray(q.value),
    }),
    '@libs/defaultCover': () => ({ defaultCover: cover }),
    '@libs/storage': () => ({ storage, localStorage: local, sessionStorage: session }),
  };
  const require = name => {
    if (!Object.prototype.hasOwnProperty.call(packages, name)) throw new Error(`Module not allowed: ${name}`);
    return packages[name]();
  };
  const module = { exports: {} };
  Object.defineProperty(global, '__commonjs', { value: Object.freeze({ require, module }) });

  const filters = given => {
    const own = global.__extension.filters;
    if (!own) return given || undefined;
    return Object.fromEntries(Object.keys(own).map(key => [key, { type: own[key].type, value: given?.[key]?.value ?? own[key].value }]));
  };
  const popular = (page, latest, given) => global.__extension.popularNovels(page, { showLatestNovels: latest, filters: filters(given) });
  Object.defineProperty(global, '__adapter', { value: Object.freeze({
    fresh: () => forget(),
    headers: () => global.__extension.imageRequestInit?.headers ?? global.__extension.headers ?? {},
    popular: (page, given) => popular(page, false, given),
    latest: (page, given) => popular(page, true, given),
    search: (query, page) => global.__extension.searchNovels(query, page),
    detail: path => global.__extension.parseNovel(path),
    part: (path, page) => typeof global.__extension.parsePage === 'function' ? global.__extension.parsePage(path, page) : null,
    parts: (path, pages) => typeof global.__extension.parsePage === 'function'
      ? Promise.all((pages || []).map(page => Promise.resolve().then(() => global.__extension.parsePage(path, String(page))).catch(() => null)))
      : [],
    chapter: (_, path) => global.__extension.parseChapter(path),
    filters: () => global.__extension.filters ?? {},
    settings: () => Object.entries(settings()).map(([key, item]) => ({ key, ...item, current: storage.get(key) ?? null })),
    supportsLatest: () => true,
  }) });
})(globalThis);
