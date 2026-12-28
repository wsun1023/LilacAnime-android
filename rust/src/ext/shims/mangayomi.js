// The names Mangayomi's JavaScript sources are written against (MProvider, Client, Document, SharedPreferences, ...),
// and the adapter the app calls them through. `__source` is the source's own entry of its repository.
(function (global) {
  'use strict';
  const { host, later, request, headerMap } = global.__kit, source = global.__source;
  delete global.__kit; delete global.__source;
  const dom = (op, ...args) => host('dom', op, ...args);
  const text = value => value === null || value === undefined ? '' : value;
  const wrap = handles => (handles || []).map(handle => new Element(handle));

  // A missing element is an Element without a node: reading it gives '' and [], as Mangayomi does.
  class Element {
    constructor(key) { this.key = key ?? null; }
    get text() { return text(dom('text', this.key)); }
    get outerHtml() { return text(dom('outer', this.key)); }
    get innerHtml() { return text(dom('inner', this.key)); }
    get html() { return this.outerHtml; }
    get className() { return this.attr('class'); }
    get localName() { return text(dom('tag', this.key)); }
    get namespaceUri() { return text(dom('namespace', this.key)); }
    get getSrc() { return text(dom('firstAttr', this.key, 'src')); }
    get getImg() { return text(dom('styleUrl', this.key)); }
    get getHref() { return text(dom('firstAttr', this.key, 'href')); }
    get getDataSrc() { return text(dom('firstAttr', this.key, 'data-src')); }
    get previousElementSibling() { return new Element(dom('prev', this.key)); }
    get nextElementSibling() { return new Element(dom('next', this.key)); }
    get parent() { return new Element(dom('parent', this.key)); }
    get children() { return wrap(dom('children', this.key)); }
    getElementsByTagName(name) { return this.select(String(name)); }
    getElementsByClassName(name) { return this.select(String(name).trim().split(/\s+/).map(c => '.' + c).join('')); }
    getElementById(id) { return this.selectFirst(`[id="${String(id).replace(/["\\]/g, '\\$&')}"]`); }
    attr(name) { return text(dom('attr', this.key, String(name))); }
    hasAttr(name) { return dom('attr', this.key, String(name)) !== null; }
    select(selector) { return wrap(dom('select', this.key, String(selector))); }
    selectFirst(selector) { return new Element(dom('selectFirst', this.key, String(selector))); }
    xpath(path) { return dom('xpath', this.key, String(path)) || []; }
    xpathFirst(path) { return text(this.xpath(path)[0]); }
    remove() { dom('remove', this.key); }
  }
  class Document extends Element {
    constructor(html) { super(dom('parse', String(text(html)), true)); }
    get body() { return this.selectFirst('body'); }
    get head() { return this.selectFirst('head'); }
    get documentElement() { return new Element(dom('documentElement', this.key)); }
  }

  class Client {
    constructor(reqcopyWith) { this.reqcopyWith = reqcopyWith; }
    async _send(method, url, headers, body) {
      const options = this.reqcopyWith || {};
      const answer = await request(method, url, headers, body, { follow: options.followRedirects !== false, maxRedirects: options.maxRedirects });
      return {
        body: answer.body, headers: answer.headers, isRedirect: answer.redirected, persistentConnection: true, reasonPhrase: answer.reason, statusCode: answer.status,
        request: { url: answer.url, method, headers: headerMap(headers), followRedirects: options.followRedirects !== false, maxRedirects: options.maxRedirects ?? 5 },
      };
    }
    head(url, headers) { return this._send('HEAD', url, headers); }
    get(url, headers) { return this._send('GET', url, headers); }
    post(url, headers, body) { return this._send('POST', url, headers, body); }
    put(url, headers, body) { return this._send('PUT', url, headers, body); }
    delete(url, headers, body) { return this._send('DELETE', url, headers, body); }
    patch(url, headers, body) { return this._send('PATCH', url, headers, body); }
  }

  // A setting's value in the shape its kind has: {listPreference: {valueIndex, entryValues}} → the chosen value.
  const defaultOf = item => {
    if (item.listPreference) return item.listPreference.entryValues?.[item.listPreference.valueIndex ?? 0] ?? '';
    if (item.multiSelectListPreference) return item.multiSelectListPreference.values ?? [];
    if (item.checkBoxPreference) return !!item.checkBoxPreference.value;
    if (item.switchPreferenceCompat) return !!item.switchPreferenceCompat.value;
    if (item.editTextPreference) return item.editTextPreference.value ?? '';
    return null;
  };
  const settings = () => { try { return global.__extension?.getSourcePreferences?.() || []; } catch { return []; } };
  class SharedPreferences {
    get(key) {
      const kept = host('prefGet', String(key));
      if (kept !== null) return kept;
      const item = settings().find(item => item.key === key);
      return item ? defaultOf(item) : null;
    }
    getString(key, fallback) { return host('prefGet', String(key)) ?? fallback ?? ''; }
    setString(key, value) { host('prefSet', String(key), value === undefined ? null : value); }
  }

  const missing = name => { throw new Error(`${name} not implemented`); };
  class MProvider {
    get source() { return JSON.parse(JSON.stringify(source)); }
    get supportsLatest() { return missing('supportsLatest'); }
    getHeaders(url) { return missing('getHeaders'); }
    async getPopular(page) { return missing('getPopular'); }
    async getLatestUpdates(page) { return missing('getLatestUpdates'); }
    async search(query, page, filters) { return missing('search'); }
    async getDetail(url) { return missing('getDetail'); }
    async getPageList(url) { return missing('getPageList'); }
    async getVideoList(url) { return missing('getVideoList'); }
    async getHtmlContent(name, url) { return missing('getHtmlContent'); }
    async cleanHtmlContent(html) { return missing('cleanHtmlContent'); }
    getFilterList() { return missing('getFilterList'); }
    getSourcePreferences() { return missing('getSourcePreferences'); }
  }

  Object.assign(global, {
    Element, Document, Client, SharedPreferences, MProvider,
    cryptoHandler: (value, iv, key, encrypt) => host('cryptoHandler', text(value), text(iv), text(key), !!encrypt),
    encryptAESCryptoJS: (value, passphrase) => host('encryptAESCryptoJS', text(value), text(passphrase)),
    decryptAESCryptoJS: (value, passphrase) => host('decryptAESCryptoJS', text(value), text(passphrase)),
    decryptAESGCM: (value, key, iv, tag = '') => host('decryptAESGCM', text(value), text(key), text(iv), text(tag)),
    deobfuscateJsPassword: value => host('deobfuscateJsPassword', text(value)),
    unpackJs: value => host('unpackJs', text(value)),
    unpackJsAndCombine: value => host('unpackJs', text(value)),
    parseDates: (values, format, locale) => host('parseDates', (Array.isArray(values) ? values : [values]).map(text), text(format), text(locale)),
    evaluateJavascriptViaWebview: (url, headers, scripts, time = 30) => later('webview', { url: String(url), headers: headerMap(headers), scripts: [].concat(scripts || []).map(String), time }),
    parseEpub: async (name, url, headers) => { const book = await later('epub', { url: String(url), headers: headerMap(headers) }); return { title: book.title, author: book.author, chapters: book.chapters }; },
    parseEpubChapter: (name, url, headers, chapter) => later('epub', { url: String(url), headers: headerMap(headers), chapter: String(chapter) }),
    jsonStringify: async fn => JSON.stringify(await fn()),
  });

  // Mangayomi's own classes and functions are written over sendMessage(channel, JSON of the arguments), and some sources
  // call it themselves. The channels answer with what is above and nothing more; requests and books answer as JSON text.
  const { evaluateJavascriptViaWebview, parseEpub, parseEpubChapter } = global, preferences = new SharedPreferences();
  const channels = {
    log: message => { global.console.log(message); return null; },
    get: key => preferences.get(key),
    getString: (key, fallback) => preferences.getString(key, fallback),
    setString: (key, value) => preferences.setString(key, value),
    evaluateJavascriptViaWebview: (url, headers, scripts, time) => evaluateJavascriptViaWebview(url, headers, scripts, time ?? 30),
    // The first argument is the name of the book, which the answer does not depend on.
    parseEpub: async (_, url, headers) => JSON.stringify(await parseEpub('', url, headers)),
    parseEpubChapter: (_, url, headers, chapter) => parseEpubChapter('', url, headers, chapter),
  };
  for (const name of ['cryptoHandler', 'encryptAESCryptoJS', 'decryptAESCryptoJS', 'decryptAESGCM', 'deobfuscateJsPassword', 'unpackJs', 'unpackJsAndCombine', 'parseDates']) channels[name] = global[name];
  for (const method of ['head', 'get', 'post', 'put', 'delete', 'patch']) {
    channels[`http_${method}`] = async (_, options, url, headers, body) => JSON.stringify(await new Client(options)._send(method.toUpperCase(), url, headers, body));
  }
  global.sendMessage = (channel, message) => {
    if (!Object.hasOwn(channels, channel)) throw new Error(`sendMessage: ${channel} 채널은 지원하지 않아요`);
    const args = typeof message === 'string' ? JSON.parse(message) : message;
    return channels[channel](...(Array.isArray(args) ? args : []));
  };

  const has = name => typeof global.__extension[name] === 'function' && global.__extension[name] !== MProvider.prototype[name];
  const quiet = (fn, fallback) => { try { return fn() ?? fallback; } catch { return fallback; } };
  Object.defineProperty(global, '__adapter', { value: Object.freeze({
    headers: url => quiet(() => headerMap(global.__extension.getHeaders(url)), {}),
    popular: page => global.__extension.getPopular(page),
    latest: page => global.__extension.getLatestUpdates(page),
    search: (query, page, filters) => global.__extension.search(query, page, filters?.length ? filters : quiet(() => global.__extension.getFilterList(), [])),
    detail: url => global.__extension.getDetail(url),
    pages: url => global.__extension.getPageList(url),
    async chapter(name, url) {
      const html = await global.__extension.getHtmlContent(name, url);
      if (!has('cleanHtmlContent')) return html;
      try {
        const cleaned = await global.__extension.cleanHtmlContent(html);
        return typeof cleaned === 'string' && cleaned.trim() ? cleaned : html;
      } catch {
        return html;
      }
    },
    filters: () => quiet(() => global.__extension.getFilterList(), []),
    settings: () => settings().map(item => ({ ...item, current: host('prefGet', String(item.key)) ?? defaultOf(item) })),
    supportsLatest: () => quiet(() => global.__extension.supportsLatest !== false, true),
  }) });
})(globalThis);
