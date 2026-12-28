// What both kinds of extension find around them: QuickJS itself has no web API, so the parts they use are made here over
// `__sync` (answers at once) and `__start` (answers later, through `settle`). An extension has nothing else: no page, no
// files, no app address.
(function (global) {
  'use strict';
  const sync = global.__sync, start = global.__start;
  delete global.__sync; delete global.__start;
  const host = (name, ...args) => {
    const answer = JSON.parse(sync(name, JSON.stringify(args)));
    if (answer.error !== undefined) throw new Error(answer.error);
    return answer.ok;
  };
  const waiting = new Map();
  const later = (name, ...args) => new Promise((resolve, reject) => {
    const id = start(name, JSON.stringify(args));
    waiting.set(id, { resolve, reject });
  });

  // --- the calls the app makes ---
  let outcome = null;
  const plain = error => {
    if (error === null || error === undefined) return '알 수 없는 오류';
    if (typeof error === 'object' && error.message !== undefined) return String(error.message) || String(error);
    return String(error);
  };
  const runner = {
    settle(id, ok, json) {
      const wait = waiting.get(id);
      if (!wait) return;
      waiting.delete(id);
      if (ok) wait.resolve(JSON.parse(json)); else wait.reject(new Error(JSON.parse(json)));
    },
    call(name, json) {
      outcome = null; waiting.clear(); timers.clear();
      let result;
      global.__adapter.fresh?.();
      try { result = global.__adapter[name](...JSON.parse(json)); } catch (error) { outcome = { error: plain(error) }; return; }
      Promise.resolve(result).then(value => { outcome = { ok: value === undefined ? null : value }; }, error => { outcome = { error: plain(error) }; });
    },
    outcome() { return outcome === null ? undefined : JSON.stringify(outcome); },
  };
  Object.defineProperty(global, '__runner', { value: Object.freeze(runner) });

  // --- timers ---
  const timers = new Set();
  let timerId = 0;
  const timer = (fn, ms, args, repeat) => {
    const id = ++timerId;
    timers.add(id);
    const wait = () => later('sleep', Math.max(0, Number(ms) || 0)).then(() => {
      if (!timers.has(id)) return;
      if (repeat) wait(); else timers.delete(id);
      fn(...args);
    });
    wait().catch(() => {});
    return id;
  };
  global.setTimeout = (fn, ms, ...args) => timer(fn, ms, args, false);
  global.setInterval = (fn, ms, ...args) => timer(fn, Math.max(10, Number(ms) || 0), args, true);
  global.clearTimeout = global.clearInterval = id => { timers.delete(id); };
  global.queueMicrotask = global.queueMicrotask || (fn => { Promise.resolve().then(fn); });

  // --- console ---
  const write = (...parts) => { try { host('log', parts.map(p => typeof p === 'object' ? JSON.stringify(p) : String(p)).join(' ').slice(0, 2000)); } catch { } };
  global.console = { log: write, info: write, warn: write, error: write, debug: write, trace: write };

  // --- text and bytes ---
  global.btoa = text => {
    text = String(text);
    for (let i = 0; i < text.length; i++) if (text.charCodeAt(i) > 255) throw new Error('btoa: character out of range');
    return host('btoa', Array.from(text, c => c.charCodeAt(0)));
  };
  global.atob = text => host('atob', String(text)).map(b => String.fromCharCode(b)).join('');
  global.TextEncoder = class TextEncoder {
    get encoding() { return 'utf-8'; }
    encode(text = '') { return Uint8Array.from(host('utf8', String(text))); }
  };
  global.TextDecoder = class TextDecoder {
    constructor(label = 'utf-8') { this.encoding = String(label).toLowerCase(); }
    decode(data) { return data ? host('decode', Array.from(data instanceof ArrayBuffer ? new Uint8Array(data) : new Uint8Array(data.buffer, data.byteOffset, data.byteLength)), this.encoding) : ''; }
  };

  // --- addresses (read by Rust's url crate, as a browser reads them) ---
  const encodeQuery = text => encodeURIComponent(text).replace(/%20/g, '+').replace(/[!'()~]/g, c => '%' + c.charCodeAt(0).toString(16).toUpperCase());
  const decodeQuery = text => { text = text.replace(/\+/g, ' '); try { return decodeURIComponent(text); } catch { return text; } };
  class URLSearchParams {
    #list = []; #changed = null;
    constructor(init = '') {
      if (typeof init === 'string') {
        for (const part of init.replace(/^\?/, '').split('&')) if (part) { const at = part.indexOf('='); this.#list.push(at < 0 ? [decodeQuery(part), ''] : [decodeQuery(part.slice(0, at)), decodeQuery(part.slice(at + 1))]); }
      } else if (init && typeof init[Symbol.iterator] === 'function') for (const [key, value] of init) this.#list.push([String(key), String(value)]);
      else if (init) for (const key of Object.keys(init)) this.#list.push([key, String(init[key])]);
    }
    static bind(params, changed) { params.#changed = changed; return params; }
    #note() { if (this.#changed) this.#changed(this.toString()); }
    get size() { return this.#list.length; }
    append(key, value) { this.#list.push([String(key), String(value)]); this.#note(); }
    delete(key) { this.#list = this.#list.filter(([k]) => k !== String(key)); this.#note(); }
    get(key) { const found = this.#list.find(([k]) => k === String(key)); return found ? found[1] : null; }
    getAll(key) { return this.#list.filter(([k]) => k === String(key)).map(([, v]) => v); }
    has(key) { return this.#list.some(([k]) => k === String(key)); }
    set(key, value) {
      const at = this.#list.findIndex(([k]) => k === String(key));
      if (at < 0) this.#list.push([String(key), String(value)]);
      else { this.#list[at] = [String(key), String(value)]; this.#list = this.#list.filter(([k], i) => i <= at || k !== String(key)); }
      this.#note();
    }
    sort() { this.#list.sort((a, b) => a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0); this.#note(); }
    forEach(fn, self) { for (const [key, value] of [...this.#list]) fn.call(self, value, key, this); }
    *entries() { yield* this.#list.map(pair => [...pair]); }
    *keys() { for (const [key] of this.#list) yield key; }
    *values() { for (const [, value] of this.#list) yield value; }
    [Symbol.iterator]() { return this.entries(); }
    toString() { return this.#list.map(([k, v]) => `${encodeQuery(k)}=${encodeQuery(v)}`).join('&'); }
  }
  class URL {
    #parts; #params = null;
    constructor(url, base) {
      this.#parts = host('url', String(url), base === undefined ? null : String(base));
      if (!this.#parts) throw new TypeError(`Invalid URL: ${url}`);
    }
    static canParse(url, base) { return !!host('url', String(url), base === undefined ? null : String(base)); }
    #set(name, value) { this.#parts = host('urlSet', this.#parts.href, name, String(value)) || this.#parts; if (name !== 'search') this.#params = null; }
    get searchParams() { return this.#params ||= URLSearchParams.bind(new URLSearchParams(this.search), text => this.#set('search', text)); }
    toString() { return this.href; }
    toJSON() { return this.href; }
    static {
      for (const name of ['href', 'protocol', 'username', 'password', 'host', 'hostname', 'port', 'pathname', 'search', 'hash']) {
        Object.defineProperty(URL.prototype, name, { get() { return this.#parts[name]; }, set(value) { this.#set(name, value); if (name === 'search') this.#params = null; }, configurable: true });
      }
      Object.defineProperty(URL.prototype, 'origin', { get() { return this.#parts.origin; }, configurable: true });
    }
  }
  global.URL = URL; global.URLSearchParams = URLSearchParams;

  // --- requests ---
  class FormData {
    constructor() { this._data = []; }
    append(key, value) { this._data.push([String(key), String(value)]); }
    set(key, value) { this.delete(key); this.append(key, value); }
    delete(key) { this._data = this._data.filter(([k]) => k !== String(key)); }
    get(key) { const found = this._data.find(([k]) => k === String(key)); return found ? found[1] : null; }
    has(key) { return this._data.some(([k]) => k === String(key)); }
    entries() { return this._data[Symbol.iterator](); }
    [Symbol.iterator]() { return this.entries(); }
  }
  class Headers {
    constructor(init) {
      this._map = new Map();
      if (init instanceof Headers) init.forEach((v, k) => this._map.set(k, v));
      else if (Array.isArray(init)) init.forEach(([k, v]) => this.append(k, v));
      else if (init) for (const key of Object.keys(init)) this.set(key, init[key]);
    }
    append(key, value) { const k = String(key).toLowerCase(); this._map.set(k, this._map.has(k) ? `${this._map.get(k)}, ${value}` : String(value)); }
    set(key, value) { this._map.set(String(key).toLowerCase(), String(value)); }
    get(key) { const value = this._map.get(String(key).toLowerCase()); return value === undefined ? null : value; }
    has(key) { return this._map.has(String(key).toLowerCase()); }
    delete(key) { this._map.delete(String(key).toLowerCase()); }
    forEach(fn) { this._map.forEach((value, key) => fn(value, key, this)); }
    entries() { return this._map.entries(); }
    keys() { return this._map.keys(); }
    values() { return this._map.values(); }
    [Symbol.iterator]() { return this.entries(); }
    toJSON() { return Object.fromEntries(this._map); }
  }
  global.FormData = FormData; global.Headers = Headers;
  const headerMap = headers => {
    if (!headers) return {};
    const all = headers instanceof Headers ? headers.toJSON() : Array.isArray(headers) ? Object.fromEntries(headers) : headers, out = {};
    for (const key of Object.keys(all)) if (all[key] !== undefined && all[key] !== null) out[key] = String(all[key]);
    return out;
  };
  // A body as the text that is sent, and the content type it brings when the headers name none.
  const bodyText = (body, headers) => {
    let key = Object.keys(headers).find(k => k.toLowerCase() === 'content-type');
    const type = key ? headers[key].toLowerCase() : '';
    const form = pairs => { if (!key) headers['content-type'] = 'application/x-www-form-urlencoded; charset=UTF-8'; return new URLSearchParams(pairs).toString(); };
    if (body === undefined || body === null) return null;
    if (typeof body === 'string') return body;
    if (body instanceof URLSearchParams) { if (!key) headers['content-type'] = 'application/x-www-form-urlencoded; charset=UTF-8'; return body.toString(); }
    if (body instanceof FormData) { if (type.startsWith('multipart/')) { delete headers[key]; key = undefined; } return form(body._data); }
    if (typeof body !== 'object') return String(body);
    if (type.includes('application/json')) return JSON.stringify(body);
    return form(Object.keys(body).map(k => [k, typeof body[k] === 'object' ? JSON.stringify(body[k]) : body[k]]));
  };
  const request = (method, url, headers, body, options = {}) => {
    const sent = headerMap(headers), text = bodyText(body, sent);
    return later('http', { method, url: String(url), headers: sent, body: text, ...options });
  };

  // --- the string helpers Mangayomi's sources use ---
  const helpers = {
    substringAfter(pattern) { const at = this.indexOf(pattern); return at < 0 ? String(this) : this.substring(at + pattern.length); },
    substringAfterLast(pattern) { return this.split(pattern).pop(); },
    substringBefore(pattern) { const at = this.indexOf(pattern); return at < 0 ? String(this) : this.substring(0, at); },
    substringBeforeLast(pattern) { const at = this.lastIndexOf(pattern); return at < 0 ? String(this) : this.substring(0, at); },
    substringBetween(left, right) { const from = this.indexOf(left); if (from < 0) return ''; const start = from + left.length, end = this.indexOf(right, start); return end < 0 ? '' : this.substring(start, end); },
  };
  for (const name of Object.keys(helpers)) Object.defineProperty(String.prototype, name, { value: helpers[name], writable: true, configurable: true });

  global.window = global.self = global.global = global;
  // Handed to the adapter's script, which takes it away before the extension's own code runs.
  global.__kit = { host, later, request, headerMap, Headers };
})(globalThis);
