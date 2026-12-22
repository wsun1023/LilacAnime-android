// `require("htmlparser2").Parser` for LNReader's plugins: the callbacks of the npm package (onopentag, ontext, onclosetag,
// onattribute, ...) over a small tokenizer of our own, with its rules for void and implicitly closed elements.
(function (exports, decode) {
  'use strict';
  const VOID = new Set('area,base,basefont,br,col,command,embed,frame,hr,img,input,isindex,keygen,link,meta,param,source,track,wbr'.split(','));
  const RAW = new Set(['script', 'style', 'title', 'textarea']);
  const block = 'address,article,aside,blockquote,details,div,dl,fieldset,figcaption,figure,footer,form,h1,h2,h3,h4,h5,h6,header,hr,main,nav,ol,p,pre,section,table,ul'.split(',');
  const CLOSES = { li: ['li'], dt: ['dd', 'dt'], dd: ['dd', 'dt'], tr: ['tr', 'th', 'td'], th: ['th', 'td'], td: ['thead', 'th', 'td'], option: ['option'], optgroup: ['optgroup', 'option'], body: ['head', 'link', 'script'], tbody: ['thead', 'tbody'], tfoot: ['thead', 'tbody'] };
  for (const name of block) CLOSES[name] = [...(CLOSES[name] || []), 'p'];
  const ATTRIBUTE = /([^\s"'<>/=]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>`]+)))?/g;
  class Parser {
    constructor(handler, options = {}) { this.cbs = handler || {}; this.options = options; this.reset(); }
    reset() { this.buffer = ''; this.stack = []; this.raw = ''; this.ended = false; this.cbs.onparserinit?.(this); }
    isVoidElement(name) { return !this.options.xmlMode && VOID.has(name); }
    _text(text) { if (text) this.cbs.ontext?.(this.options.decodeEntities === false || this.raw === 'script' || this.raw === 'style' ? text : decode(text)); }
    _pop(implied) { const name = this.stack.pop(); this.cbs.onclosetag?.(name, implied); }
    _open(name, source, closed) {
      if (!this.options.xmlMode) for (const closes = CLOSES[name]; closes && this.stack.length && closes.includes(this.stack[this.stack.length - 1]);) this._pop(true);
      const attributes = {};
      this.cbs.onopentagname?.(name);
      for (const found of source.matchAll(ATTRIBUTE)) {
        const key = this.options.lowerCaseAttributeNames === false || this.options.xmlMode ? found[1] : found[1].toLowerCase(), value = decode(found[2] ?? found[3] ?? found[4] ?? '');
        if (!(key in attributes)) attributes[key] = value;
        this.cbs.onattribute?.(key, value, found[2] !== undefined ? '"' : found[3] !== undefined ? "'" : null);
      }
      this.cbs.onopentag?.(name, attributes, false);
      if (this.isVoidElement(name) || (closed && (this.options.xmlMode || this.options.recognizeSelfClosing))) this.cbs.onclosetag?.(name, true);
      else { this.stack.push(name); if (!this.options.xmlMode && RAW.has(name)) this.raw = name; }
    }
    _close(name) {
      const at = this.stack.lastIndexOf(name);
      if (at < 0) { if (name === 'p') { this._open('p', '', false); this._pop(true); } else if (name === 'br') { this.cbs.onopentagname?.('br'); this.cbs.onopentag?.('br', {}, true); this.cbs.onclosetag?.('br', false); } return; }
      while (this.stack.length > at + 1) this._pop(true);
      this._pop(false);
    }
    write(chunk) { this.buffer += String(chunk); this._run(false); }
    _run(last) {
      const text = this.buffer;
      let at = 0;
      while (at < text.length) {
        if (this.raw) {
          const end = text.slice(at).search(new RegExp(`</${this.raw}[\\s>/]`, 'i'));
          if (end < 0) { if (last) { this._text(text.slice(at)); at = text.length; } break; }
          this._text(text.slice(at, at + end)); at += end; this.raw = '';
        }
        const open = text.indexOf('<', at);
        if (open < 0) { const rest = text.slice(at), cut = last ? -1 : rest.search(/&[^;\s]{0,30}$/); this._text(cut < 0 ? rest : rest.slice(0, cut)); at = cut < 0 ? text.length : at + cut; break; }
        if (open > at) { this._text(text.slice(at, open)); at = open; }
        const rest = text.slice(at, at + 9);
        if (rest.startsWith('<!--')) {
          const end = text.indexOf('-->', at + 4);
          if (end < 0 && !last) break;
          this.cbs.oncomment?.(text.slice(at + 4, end < 0 ? text.length : end)); this.cbs.oncommentend?.();
          at = end < 0 ? text.length : end + 3; continue;
        }
        if (/^<[!?]/.test(rest)) {
          const end = text.indexOf('>', at);
          if (end < 0 && !last) break;
          const body = text.slice(at + 1, end < 0 ? text.length : end);
          this.cbs.onprocessinginstruction?.(body.split(/\s/)[0].toLowerCase(), body);
          at = end < 0 ? text.length : end + 1; continue;
        }
        if (!/^<\/?[a-zA-Z]/.test(rest)) { if (rest.length < 3 && !last) break; this._text('<'); at++; continue; }
        // The tag's end is the first ">" outside a quoted value.
        const tag = /^<(\/?)([a-zA-Z][^\s/>]*)((?:"[^"]*"|'[^']*'|[^"'>])*)>/.exec(text.slice(at));
        if (!tag) { if (!last) break; at = text.length; break; }
        at += tag[0].length;
        const name = this.options.lowerCaseTags === false || this.options.xmlMode ? tag[2] : tag[2].toLowerCase();
        if (tag[1]) this._close(name); else this._open(name, tag[3], /\/\s*$/.test(tag[3]));
      }
      this.buffer = text.slice(at);
    }
    end(chunk) {
      if (this.ended) return;
      if (chunk) this.buffer += String(chunk);
      this._run(true); this.ended = true;
      while (this.stack.length) this._pop(true);
      this.cbs.onend?.();
    }
    parseChunk(chunk) { this.write(chunk); }
    done(chunk) { this.end(chunk); }
    parseComplete(data) { this.reset(); this.end(data); }
    pause() { } resume() { }
  }
  exports.Parser = Parser;
})
