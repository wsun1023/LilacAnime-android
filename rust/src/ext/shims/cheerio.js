// `require("cheerio")` for LNReader's plugins: cheerio's `$` over the pages Rust keeps (dom.rs). Only what plugins use of
// it: finding, walking, reading and simple changes.
(function (exports, dom) {
  'use strict';
  const known = new Map();
  const node = handle => {
    if (handle === null || handle === undefined) return null;
    let found = known.get(handle);
    if (!found) known.set(handle, found = new Node(handle));
    return found;
  };
  const list = handles => (handles || []).map(node);
  class Node {
    constructor(handle) { Object.defineProperty(this, '_h', { value: handle }); }
    get type() { return dom('kind', this._h); }
    get name() { return dom('tag', this._h); }
    get tagName() { return this.name; }
    get nodeType() { return { text: 3, comment: 8, root: 9 }[this.type] || 1; }
    get attribs() { return dom('attrs', this._h) || {}; }
    get data() { return dom('data', this._h); }
    get nodeValue() { return this.data; }
    get children() { return list(dom('contents', this._h)); }
    get childNodes() { return this.children; }
    get firstChild() { return this.children[0] || null; }
    get lastChild() { return this.children.at(-1) || null; }
    get parent() { return node(dom('parent', this._h)); }
    get parentNode() { return this.parent; }
    get next() { return node(dom('nextNode', this._h)); }
    get nextSibling() { return this.next; }
    get prev() { return node(dom('prevNode', this._h)); }
    get previousSibling() { return this.prev; }
  }
  const unique = nodes => [...new Set(nodes.filter(Boolean))];
  const isTag = item => item instanceof Node && dom('tag', item._h) !== null;
  const walk = (item, op) => { const out = []; for (let at = node(dom(op, item._h)); at; at = node(dom(op, at._h))) out.push(at); return out; };
  const contents = html => list(dom('contents', dom('parse', String(html), false)));

  class Cheerio {
    constructor(items, before) {
      items.forEach((item, i) => { this[i] = item; });
      Object.defineProperty(this, 'length', { value: items.length, writable: true });
      Object.defineProperty(this, 'prevObject', { value: before || null });
    }
    get _nodes() { return this.toArray().filter(item => item instanceof Node); }
    _with(nodes) { return new Cheerio(unique(nodes), this); }
    _only(nodes, selector) { nodes = unique(nodes); return new Cheerio(selector === undefined ? nodes : nodes.filter(n => test(n, selector)), this); }
    [Symbol.iterator]() { return this.toArray()[Symbol.iterator](); }
    toArray() { return Array.from({ length: this.length }, (_, i) => this[i]); }
    get(index) { return index === undefined ? this.toArray() : this[index < 0 ? this.length + index : index]; }
    eq(index) { const item = this.get(Number(index)); return new Cheerio(item === undefined ? [] : [item], this); }
    first() { return this.eq(0); }
    last() { return this.eq(-1); }
    slice(from, to) { return new Cheerio(this.toArray().slice(from, to), this); }
    end() { return this.prevObject || new Cheerio([]); }
    add(other, context) { return this._with([...this.toArray(), ...make(other, context).toArray()]); }
    index(target) { if (target === undefined) return this[0] ? walk(this[0], 'prev').length : -1; const wanted = target instanceof Cheerio ? target[0] : target; return this.toArray().indexOf(wanted); }

    find(selector) {
      if (selector instanceof Cheerio || selector instanceof Node) { const inside = make(selector).toArray(); return this._with(inside.filter(n => this._nodes.some(own => n !== own && walk(n, 'parent').includes(own)))); }
      return this._with(this._nodes.flatMap(n => list(dom('select', n._h, String(selector)))));
    }
    children(selector) { return this._only(this._nodes.flatMap(n => list(dom('children', n._h))), selector); }
    contents() { return this._with(this._nodes.flatMap(n => list(dom('contents', n._h)))); }
    parent(selector) { return this._only(this._nodes.map(n => node(dom('parent', n._h))), selector); }
    parents(selector) { return this._only(this._nodes.flatMap(n => walk(n, 'parent')), selector); }
    parentsUntil(selector) { return this._with(this._nodes.flatMap(n => { const all = walk(n, 'parent'), at = all.findIndex(p => test(p, selector)); return at < 0 ? all : all.slice(0, at); })); }
    closest(selector) { return this._with(this._nodes.map(n => [n, ...walk(n, 'parent')].find(p => test(p, selector)))); }
    next(selector) { return this._only(this._nodes.map(n => node(dom('next', n._h))), selector); }
    nextAll(selector) { return this._only(this._nodes.flatMap(n => walk(n, 'next')), selector); }
    nextUntil(selector) { return this._with(this._nodes.flatMap(n => { const all = walk(n, 'next'), at = all.findIndex(p => test(p, selector)); return at < 0 ? all : all.slice(0, at); })); }
    prev(selector) { return this._only(this._nodes.map(n => node(dom('prev', n._h))), selector); }
    prevAll(selector) { return this._only(this._nodes.flatMap(n => walk(n, 'prev')), selector); }
    siblings(selector) { return this._only(this._nodes.flatMap(n => [...walk(n, 'prev').reverse(), ...walk(n, 'next')]), selector); }

    each(fn) { for (let i = 0; i < this.length; i++) if (fn.call(this[i], i, this[i]) === false) break; return this; }
    map(fn) { return new Cheerio(this.toArray().flatMap((item, i) => { const value = fn.call(item, i, item); return value === null || value === undefined ? [] : value instanceof Cheerio ? value.toArray() : value; }), this); }
    filter(match) { return new Cheerio(typeof match === 'string' ? positional(this, match) : this.toArray().filter((item, i) => typeof match === 'function' ? match.call(item, i, item) : make(match).toArray().includes(item)), this); }
    not(match) { const out = this.filter(match).toArray(); return new Cheerio(this.toArray().filter(item => !out.includes(item)), this); }
    is(match) { return this.filter(match).length > 0; }
    has(match) { return new Cheerio(this._nodes.filter(n => new Cheerio([n]).find(match).length), this); }

    text(value) {
      if (value === undefined) return this.toArray().map(item => item instanceof Node ? dom('text', item._h) ?? '' : String(item)).join('');
      this._nodes.forEach((n, i) => dom('setText', n._h, String(typeof value === 'function' ? value.call(n, i, dom('text', n._h)) : value))); return this;
    }
    html(value) {
      if (value === undefined) return this[0] instanceof Node ? dom('inner', this[0]._h) : null;
      this._nodes.forEach(n => dom('insert', n._h, markup(value), 'inner')); return this;
    }
    toString() { return this._nodes.map(n => dom('outer', n._h)).join(''); }
    attr(name, value) {
      if (name && typeof name === 'object') { for (const key of Object.keys(name)) this.attr(key, name[key]); return this; }
      if (value === undefined) return !isTag(this[0]) ? undefined : name === undefined ? this[0].attribs : dom('attr', this[0]._h, String(name)) ?? undefined;
      this._nodes.forEach((n, i) => dom('setAttr', n._h, String(name), value === null ? null : String(typeof value === 'function' ? value.call(n, i, dom('attr', n._h, String(name)) ?? undefined) : value))); return this;
    }
    prop(name, value) {
      if (value !== undefined) return this.attr(name, value);
      if (!isTag(this[0])) return undefined;
      if (name === 'tagName' || name === 'nodeName') return this[0].name.toUpperCase();
      if (name === 'outerHTML') return dom('outer', this[0]._h);
      if (name === 'innerHTML') return this.html();
      if (['checked', 'selected', 'disabled'].includes(name)) return this.attr(name) !== undefined;
      return this.attr(name);
    }
    val(value) {
      if (value !== undefined) return this.attr('value', value);
      if (!isTag(this[0])) return undefined;
      if (this[0].name === 'textarea') return this.text();
      if (this[0].name === 'select') { const chosen = this.find('option:checked'); return (chosen.length ? chosen : this.find('option')).first().val(); }
      return this.attr('value') ?? (this[0].name === 'option' ? this.text() : undefined);
    }
    data(name) {
      if (!isTag(this[0])) return undefined;
      const read = value => { if (value === undefined) return undefined; try { return /^(?:true|false|null|-?\d+(?:\.\d+)?|[[{].*[\]}])$/s.test(value) ? JSON.parse(value) : value; } catch { return value; } };
      if (name !== undefined) return read(this.attr('data-' + String(name).replace(/[A-Z]/g, c => '-' + c.toLowerCase())));
      return Object.fromEntries(Object.entries(this[0].attribs).filter(([k]) => k.startsWith('data-')).map(([k, v]) => [k.slice(5).replace(/-([a-z])/g, (_, c) => c.toUpperCase()), read(v)]));
    }
    css(name) { const found = new RegExp(`(?:^|;)\\s*${name}\\s*:\\s*([^;]+)`, 'i').exec(this.attr('style') || ''); return found ? found[1].trim() : undefined; }
    removeAttr(name) { String(name).split(/\s+/).forEach(key => this._nodes.forEach(n => dom('setAttr', n._h, key, null))); return this; }
    _classes(change) { this._nodes.forEach(n => { const now = new Set((dom('attr', n._h, 'class') || '').split(/\s+/).filter(Boolean)); change(now); dom('setAttr', n._h, 'class', [...now].join(' ')); }); return this; }
    hasClass(name) { return this._nodes.some(n => (dom('attr', n._h, 'class') || '').split(/\s+/).includes(name)); }
    addClass(names) { return this._classes(now => String(names).split(/\s+/).forEach(c => c && now.add(c))); }
    removeClass(names) { return this._classes(now => names === undefined ? now.clear() : String(names).split(/\s+/).forEach(c => now.delete(c))); }
    toggleClass(names) { return this._classes(now => String(names).split(/\s+/).forEach(c => { if (!now.delete(c)) now.add(c); })); }

    remove(selector) { (selector === undefined ? this : this.filter(selector))._nodes.forEach(n => dom('remove', n._h)); return this; }
    empty() { this._nodes.forEach(n => dom('insert', n._h, '', 'inner')); return this; }
    _insert(items, place) { const html = items.flat().map(item => markup(item, true)).join(''); this._nodes.forEach(n => dom('insert', n._h, html, place)); return this; }
    append(...items) { return this._insert(items, 'append'); }
    prepend(...items) { return this._insert(items, 'prepend'); }
    before(...items) { return this._insert(items, 'before'); }
    after(...items) { return this._insert(items, 'after'); }
    replaceWith(item) { this._nodes.forEach((n, i) => dom('insert', n._h, markup(typeof item === 'function' ? item.call(n, i, n) : item), 'replace')); return this; }
    wrap(html) { this._nodes.forEach(n => { const outer = dom('outer', n._h), at = String(html).indexOf('</'); dom('insert', n._h, at < 0 ? html + outer : html.slice(0, at) + outer + html.slice(at), 'replace'); }); return this; }
    unwrap() { this.parent()._nodes.forEach(n => dom('insert', n._h, dom('inner', n._h), 'replace')); return this; }
    clone() { return new Cheerio(this._nodes.flatMap(n => contents(dom('outer', n._h))), this); }
  }
  // What is put in, as HTML; an element of the page is moved: it leaves where it was.
  const markup = (item, move) => {
    if (item === null || item === undefined) return '';
    const nodes = item instanceof Cheerio ? item._nodes : item instanceof Node ? [item] : null;
    if (!nodes) return String(item);
    const html = nodes.map(n => dom('outer', n._h)).join('');
    if (move) nodes.forEach(n => dom('remove', n._h));
    return html;
  };
  const test = (item, match) => {
    if (match === undefined) return true;
    if (typeof match === 'function') return match.call(item, 0, item);
    if (typeof match !== 'string') return make(match).toArray().includes(item);
    return isTag(item) && !!dom('matches', item._h, match);
  };
  // .filter(':first') and the like count within the set itself.
  const positional = (set, selector) => {
    const found = /^(.*?):(first|last|even|odd|eq\((-?\d+)\))$/.exec(selector);
    const items = found && found[1] ? set._nodes.filter(n => test(n, found[1])) : set._nodes;
    if (!found) return items.filter(n => test(n, selector));
    const at = found[2] === 'first' ? 0 : found[2] === 'last' ? -1 : Number(found[3]);
    return found[2] === 'even' || found[2] === 'odd' ? items.filter((_, i) => i % 2 === (found[2] === 'odd' ? 1 : 0)) : [items.at(at)].filter(Boolean);
  };
  let make = item => item instanceof Cheerio ? item : new Cheerio(item instanceof Node ? [item] : Array.isArray(item) ? item : item === null || item === undefined ? [] : [item]);

  const load = (html, options, isDocument = true) => {
    const root = node(typeof html === 'string' || !html ? dom('parse', String(html || ''), isDocument !== false) : dom('parse', markup(html), isDocument !== false));
    const top = new Cheerio([root]);
    const $ = (selector, context) => {
      if (typeof selector !== 'string') return make(selector);
      if (/^\s*</.test(selector)) return new Cheerio(contents(selector));
      if (!selector.trim()) return new Cheerio([]);
      return (context === undefined ? top : typeof context === 'string' ? top.find(context) : make(context)).find(selector);
    };
    $.root = () => top;
    $.html = item => item === undefined ? dom(isDocument === false ? 'inner' : 'outer', root._h) : typeof item === 'string' ? $(item).toString() : make(item).toString();
    $.text = items => items === undefined ? top.text() : make(items).text();
    $.contains = (outer, inner) => walk(inner, 'parent').includes(outer);
    $.parseHTML = text => contents(text);
    $.load = load;
    return $;
  };
  exports.load = load;
  exports.forget = () => known.clear();
})
