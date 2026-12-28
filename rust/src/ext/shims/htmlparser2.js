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
  const isSpace = c => c === 32 || c === 9 || c === 10 || c === 13 || c === 12;
  const isAlpha = c => (c >= 65 && c <= 90) || (c >= 97 && c <= 122);
  // Case-insensitive search for </tag followed by whitespace, '>', or '/', without slicing the whole buffer.
  const findRawEnd = (text, from, tag) => {
    const len = tag.length;
    let i = text.indexOf('</', from);
    while (i >= 0) {
      const after = i + 2 + len;
      if (after < text.length) {
        const next = text.charCodeAt(after);
        if ((next === 62 || next === 47 || isSpace(next)) && text.slice(i + 2, after).toLowerCase() === tag) return i;
      }
      i = text.indexOf('</', i + 2);
    }
    return -1;
  };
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
      if (source && !(source.length === 1 && source.charCodeAt(0) === 47)) {
        for (const found of source.matchAll(ATTRIBUTE)) {
          const key = this.options.lowerCaseAttributeNames === false || this.options.xmlMode ? found[1] : found[1].toLowerCase(), value = decode(found[2] ?? found[3] ?? found[4] ?? '');
          if (!(key in attributes)) attributes[key] = value;
          this.cbs.onattribute?.(key, value, found[2] !== undefined ? '"' : found[3] !== undefined ? "'" : null);
        }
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
      const len = text.length;
      let at = 0;
      while (at < len) {
        if (this.raw) {
          const end = findRawEnd(text, at, this.raw);
          if (end < 0) { if (last) { this._text(text.slice(at)); at = len; } break; }
          this._text(text.slice(at, end)); at = end; this.raw = '';
        }
        const open = text.indexOf('<', at);
        if (open < 0) {
          if (last) { this._text(text.slice(at)); at = len; break; }
          const tailFrom = Math.max(at, len - 32);
          const cut = text.slice(tailFrom).search(/&[^;\s]{0,30}$/);
          const end = cut < 0 ? len : tailFrom + cut;
          this._text(text.slice(at, end));
          at = end;
          break;
        }
        if (open > at) { this._text(text.slice(at, open)); at = open; }
        if (at + 1 >= len) { if (!last) break; this._text('<'); at++; continue; }
        const c1 = text.charCodeAt(at + 1);
        if (c1 === 33) {
          if (text.startsWith('<!--', at)) {
            const end = text.indexOf('-->', at + 4);
            if (end < 0 && !last) break;
            this.cbs.oncomment?.(text.slice(at + 4, end < 0 ? len : end)); this.cbs.oncommentend?.();
            at = end < 0 ? len : end + 3; continue;
          }
          if (!last && len - at < 4 && '<!--'.startsWith(text.slice(at))) break;
          const end = text.indexOf('>', at + 2);
          if (end < 0 && !last) break;
          const body = text.slice(at + 1, end < 0 ? len : end);
          this.cbs.onprocessinginstruction?.(body.split(/\s/)[0].toLowerCase(), body);
          at = end < 0 ? len : end + 1; continue;
        }
        if (c1 === 63) {
          const end = text.indexOf('>', at + 2);
          if (end < 0 && !last) break;
          const body = text.slice(at + 1, end < 0 ? len : end);
          this.cbs.onprocessinginstruction?.(body.split(/\s/)[0].toLowerCase(), body);
          at = end < 0 ? len : end + 1; continue;
        }
        let pos = at + 1;
        const closing = c1 === 47;
        if (closing) {
          pos++;
          if (pos >= len) { if (!last) break; this._text('<'); at++; continue; }
        }
        if (!isAlpha(text.charCodeAt(pos))) { this._text('<'); at++; continue; }
        const nameStart = pos;
        while (pos < len) {
          const c = text.charCodeAt(pos);
          if (c === 62 || c === 47 || isSpace(c)) break;
          pos++;
        }
        const rawName = text.slice(nameStart, pos);
        const attrStart = pos;
        // The tag's end is the first ">" outside a quoted attribute value.
        let quote = 0, expectValue = false;
        while (pos < len) {
          const c = text.charCodeAt(pos);
          if (quote) {
            if (c === quote) quote = 0;
          } else if (c === 62) {
            break;
          } else if ((c === 34 || c === 39) && expectValue) {
            quote = c;
            expectValue = false;
          } else if (c === 61) {
            expectValue = true;
          } else if (!isSpace(c)) {
            expectValue = false;
          }
          pos++;
        }
        if (pos >= len) {
          if (!last) break;
          if (quote) {
            const fallback = text.indexOf('>', attrStart);
            if (fallback >= 0) pos = fallback;
            else { this._text('<'); at++; continue; }
          } else {
            this._text(text.slice(at));
            at = len;
            break;
          }
        }
        const attrs = text.slice(attrStart, pos);
        at = pos + 1;
        const name = this.options.lowerCaseTags === false || this.options.xmlMode ? rawName : rawName.toLowerCase();
        if (closing) this._close(name);
        else {
          let closed = false;
          for (let i = attrs.length - 1; i >= 0; i--) {
            const c = attrs.charCodeAt(i);
            if (isSpace(c)) continue;
            closed = c === 47;
            break;
          }
          this._open(name, attrs, closed);
        }
      }
      this.buffer = at === len ? '' : text.slice(at);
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
