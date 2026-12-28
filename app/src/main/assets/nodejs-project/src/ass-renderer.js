// Renders ASS/SSA subtitles with libass (JASSUB) over the player video, like the Android
// mpv engine: original position, colors, effects and fonts are preserved.
import JASSUB from './vendor/jassub/jassub.js';

let instance = null;
let fontUrl = null;
// Every attach/destroy bumps this. An attach that finishes after a newer call (a new episode, another
// subtitle, clearing) throws its instance away instead of leaving the old subtitle on screen.
let generation = 0;
// 자막 크기 (GitHub issue #27), like mpv's sub-scale with sub-ass-override=scale on Android: every style's font size,
// outline and shadow (plus inline \fs / \bord / \shad overrides) times the setting. Scripts authored with tiny fonts
// relative to PlayResY (e.g. 20px on 1920x1080 or missing PlayResY) are also lifted to a readable minimum ratio.
let scale = 1, autoScale = 1, hasInlineScaleTags = false;
let baseDataPromise = null, scaleGeneration = 0;

// Minimum dialogue FontSize / PlayResY ratio (~56px at 1080p, ~37px at 720p, ~19px at 360p, ~15px at 288p),
// matching VTT's 5% base height with a slight allowance for CJK ascent/descent metrics in libass. Normal fansubs
// (55~72 on 1080p, 38~50 on 720p, 20~26 on 360p) stay at autoScale = 1.
const MIN_DIALOGUE_RATIO = 0.052;
const MAX_AUTO_SCALE = 4;
const FALLBACK_STYLE = { fontSize: 18, scaleY: 100 };
const INLINE_SCALE_TAG_RE = /\\(fs|[xy]?bord|[xy]?shad)([+-]?)(\d+(?:\.\d+)?|\.\d+)/gi;

// The height libass draws at: the video's own (a 720p stream's subtitles at 720), never under 720 nor over 1080.
// JASSUB's own choice is the screen's full height (1440~1600 px on QHD phones and tablets): every changed frame of an
// animated sign, a karaoke line or a blurred border then cost up to four times the pixels, for text sharper than the
// picture under it, and the phone ran hot.
const MIN_RENDER_HEIGHT = 720, MAX_RENDER_HEIGHT = 1080;
const renderHeightFor = video => Math.max(MIN_RENDER_HEIGHT, Math.min(MAX_RENDER_HEIGHT, video.videoHeight || MAX_RENDER_HEIGHT));

const formatAssNumber = value => String(Number(value.toFixed(2)));
const normalizeStyleKey = name => String(name || '').trim().replace(/^\*/, '').toLowerCase();

function parseAssTime(value) {
  const match = /^\s*(\d+):(\d{1,2}):(\d{1,2})(?:\.(\d+))?\s*$/.exec(String(value || ''));
  if (!match) return NaN;
  const fraction = match[4] ? Number(`0.${match[4]}`) : 0;
  return Number(match[1]) * 3600 + Number(match[2]) * 60 + Number(match[3]) + fraction;
}

function weightedMedian(samples) {
  let total = 0;
  const valid = [];
  for (const sample of samples) {
    if (sample.ratio > 0 && Number.isFinite(sample.ratio) && sample.weight > 0) {
      valid.push(sample);
      total += sample.weight;
    }
  }
  if (!valid.length || total <= 0) return 0;
  valid.sort((a, b) => a.ratio - b.ratio);
  let acc = 0;
  const half = total / 2;
  for (const sample of valid) {
    acc += sample.weight;
    if (acc >= half) return sample.ratio;
  }
  return valid[valid.length - 1].ratio;
}

function isDrawingEvent(text) {
  return /\{[^}]*\\p[1-9]/i.test(text);
}

function hasScalableInlineTag(text) {
  if (!text || !text.includes('{') || isDrawingEvent(text)) return false;
  const blocks = text.match(/\{[^}]*\}/g);
  if (!blocks) return false;
  return blocks.some(block => {
    INLINE_SCALE_TAG_RE.lastIndex = 0;
    let match;
    while ((match = INLINE_SCALE_TAG_RE.exec(block)) !== null) {
      if (Number(match[3]) > 0) return true;
    }
    return false;
  });
}

function scaleEventText(text, factor) {
  if (!text || factor === 1 || !text.includes('{') || isDrawingEvent(text)) return text;
  return text.replace(/\{[^}]*\}/g, block => block.replace(INLINE_SCALE_TAG_RE, (whole, tag, sign, num) => {
    const value = Number(num);
    if (!Number.isFinite(value) || value === 0) return whole;
    return `\\${tag}${sign}${formatAssNumber(value * factor)}`;
  }));
}

function dialogueFontSamples(text, eventStyle, stylesMap, duration) {
  if (!text) return [];
  const samples = [];
  let style = eventStyle;
  let fs = style.fontSize;
  let scaleY = style.scaleY;
  let drawing = false;
  let lastIndex = 0;
  const blockRe = /\{[^}]*\}/g;
  const tagRe = /\\(fscx|fscy|fsp|fs|pos|pbo|p|r)([^\\}]*)/gi;

  const pushChunk = chunk => {
    if (drawing || !chunk) return;
    const visible = chunk.replace(/\\[Nnh]/g, '').replace(/\s+/g, '');
    if (!visible.length || !(fs > 0) || !(scaleY > 0)) return;
    samples.push({ size: fs * (scaleY / 100), weight: duration * Math.min(40, visible.length) });
  };

  let match;
  while ((match = blockRe.exec(text)) !== null) {
    if (match.index > lastIndex) pushChunk(text.slice(lastIndex, match.index));
    // Ignore \t(...) animation targets when estimating the line's baseline font size.
    const staticBlock = match[0].slice(1, -1).replace(/\\t\([^)]*\)/gi, '');
    tagRe.lastIndex = 0;
    let tagMatch;
    while ((tagMatch = tagRe.exec(staticBlock)) !== null) {
      const tag = tagMatch[1].toLowerCase(), rawVal = tagMatch[2].trim();
      if (tag === 'p') {
        const level = /^(\d+)/.exec(rawVal);
        if (level) drawing = Number(level[1]) > 0;
      } else if (tag === 'r') {
        const key = normalizeStyleKey(rawVal);
        style = (key && stylesMap.get(key)) || eventStyle;
        fs = style.fontSize;
        scaleY = style.scaleY;
      } else if (tag === 'fs') {
        const rel = /^([+-])(\d+(?:\.\d+)?|\.\d+)/.exec(rawVal);
        if (rel) {
          fs = Math.max(1, fs + Number(rel[1] + rel[2]));
        } else {
          const abs = /^(\d+(?:\.\d+)?|\.\d+)/.exec(rawVal);
          const parsed = abs ? Number(abs[1]) : 0;
          fs = parsed > 0 ? parsed : style.fontSize;
        }
      } else if (tag === 'fscy') {
        const abs = /^(\d+(?:\.\d+)?|\.\d+)/.exec(rawVal);
        const parsed = abs ? Number(abs[1]) : 0;
        scaleY = parsed > 0 ? parsed : style.scaleY;
      }
    }
    lastIndex = blockRe.lastIndex;
  }
  if (lastIndex < text.length) pushChunk(text.slice(lastIndex));
  return samples;
}

// Prepares raw ASS/SSA text: applies Windows font aliases (when given), fills in a missing PlayResY when PlayResX
// is set (libass otherwise assumes 4:3, shrinking 16:9 scripts to 75%), and measures dialogue font ratio to compute
// an automatic minimum-readability floor multiplier.
function prepareAssScript(rawText, { fontAliases = {}, videoWidth = 0, videoHeight = 0 } = {}) {
  const hasAliases = Boolean(fontAliases && Object.keys(fontAliases).length);
  const swap = name => {
    const alias = fontAliases[name.trim().replace(/^@/, '').trim().toLowerCase()];
    return alias ? `${name.trim().startsWith('@') ? '@' : ''}${alias.family}` : name;
  };
  const lines = String(rawText || '').replace(/^\uFEFF/, '').split(/\r?\n/);
  let section = '';
  let playResX = 0, playResY = 0, playResXLine = -1, playResYLine = -1;
  let styleCols = { name: 0, fontname: 1, fontsize: 2, scaley: 12 };
  let eventCols = { start: 1, end: 2, style: 3, text: 9, count: 10 };
  const stylesMap = new Map();
  const plainSamples = [], posSamples = [];
  let plainLines = 0, inlineScaleFound = false;

  const outLines = lines.map((line, lineIndex) => {
    const trimmed = line.trim();
    if (trimmed.startsWith('[')) {
      const lower = trimmed.toLowerCase();
      if (lower.startsWith('[script info]')) section = 'info';
      else if (lower.includes('styles')) {
        section = 'styles';
        styleCols = lower.includes('v4+')
          ? { name: 0, fontname: 1, fontsize: 2, scaley: 12 }
          : { name: 0, fontname: 1, fontsize: 2, scaley: -1 };
      } else if (lower.startsWith('[events]')) {
        section = 'events';
        eventCols = { start: 1, end: 2, style: 3, text: 9, count: 10 };
      } else {
        section = '';
      }
      return line;
    }
    if (section === 'info') {
      const resX = /^PlayResX\s*:\s*([\d.]+)/i.exec(trimmed);
      if (resX) { playResX = Number(resX[1]) || 0; playResXLine = lineIndex; }
      const resY = /^PlayResY\s*:\s*([\d.]+)/i.exec(trimmed);
      if (resY) { playResY = Number(resY[1]) || 0; playResYLine = lineIndex; }
      return line;
    }
    if (section === 'styles') {
      if (/^Format:/i.test(trimmed)) {
        const fields = trimmed.slice(7).split(',').map(f => f.trim().toLowerCase());
        const find = name => fields.indexOf(name);
        styleCols = {
          name: find('name') >= 0 ? find('name') : 0,
          fontname: find('fontname') >= 0 ? find('fontname') : 1,
          fontsize: find('fontsize') >= 0 ? find('fontsize') : 2,
          scaley: find('scaley'),
        };
        return line;
      }
      if (/^Style:/i.test(trimmed)) {
        const head = line.slice(0, line.indexOf(':') + 1);
        const fields = line.slice(head.length).split(',');
        const nameKey = normalizeStyleKey(fields[styleCols.name]);
        const fontSize = Number(fields[styleCols.fontsize]);
        const rawScaleY = styleCols.scaley >= 0 ? Number(fields[styleCols.scaley]) : 100;
        if (nameKey && fontSize > 0) {
          stylesMap.set(nameKey, { fontSize, scaleY: rawScaleY > 0 ? rawScaleY : 100 });
        }
        if (hasAliases && fields.length > styleCols.fontname) {
          fields[styleCols.fontname] = swap(fields[styleCols.fontname]);
          return head + fields.join(',');
        }
      }
      return line;
    }
    if (section === 'events') {
      if (/^Format:/i.test(trimmed)) {
        const fields = trimmed.slice(7).split(',').map(f => f.trim().toLowerCase());
        const find = name => fields.indexOf(name);
        eventCols = {
          start: find('start') >= 0 ? find('start') : 1,
          end: find('end') >= 0 ? find('end') : 2,
          style: find('style') >= 0 ? find('style') : 3,
          text: find('text') >= 0 ? find('text') : fields.length - 1,
          count: fields.length,
        };
        return line;
      }
      if (/^Dialogue:/i.test(trimmed)) {
        const head = line.slice(0, line.indexOf(':') + 1);
        const rest = line.slice(head.length);
        const rawFields = rest.split(',');
        if (rawFields.length >= eventCols.count && eventCols.text >= 0) {
          const text = rawFields.slice(eventCols.text).join(',');
          if (!inlineScaleFound && hasScalableInlineTag(text)) inlineScaleFound = true;
          const start = parseAssTime(rawFields[eventCols.start]);
          const end = parseAssTime(rawFields[eventCols.end]);
          const duration = Number.isFinite(start) && Number.isFinite(end) && end > start
            ? Math.min(30, Math.max(0.1, end - start))
            : 1;
          const styleKey = normalizeStyleKey(rawFields[eventCols.style]);
          const eventStyle = stylesMap.get(styleKey) || FALLBACK_STYLE;
          const lineSamples = dialogueFontSamples(text, eventStyle, stylesMap, duration);
          if (lineSamples.length) {
            if (/\{[^}]*\\(?:pos|move)\(/i.test(text)) {
              posSamples.push(...lineSamples);
            } else {
              plainLines++;
              plainSamples.push(...lineSamples);
            }
          }
        }
      }
      if (hasAliases && line.includes('{')) {
        return line.replace(/\{[^}]*\}/g, block => block.replace(/\\fn([^\\}]*)/gi, (whole, name) => name.trim() ? `\\fn${swap(name)}` : whole));
      }
      return line;
    }
    return line;
  });

  // If PlayResX is specified without PlayResY, libass assumes 4:3 (PlayResX * 3/4), making 16:9 scripts 25% smaller.
  let effectivePlayResY = playResY;
  if (playResX > 0 && !(playResY > 0)) {
    const inferredY = videoWidth > 0 && videoHeight > 0
      ? Math.round(playResX * videoHeight / videoWidth)
      : (playResX >= 1280 ? Math.round(playResX * 9 / 16) : Math.round(playResX * 3 / 4));
    if (inferredY > 0) {
      effectivePlayResY = inferredY;
      if (playResYLine >= 0) outLines[playResYLine] = `PlayResY: ${inferredY}`;
      else if (playResXLine >= 0) outLines.splice(playResXLine + 1, 0, `PlayResY: ${inferredY}`);
    }
  }
  if (!(effectivePlayResY > 0)) effectivePlayResY = 288;

  let samples = [];
  if (plainLines >= 3 || (plainSamples.length > 0 && posSamples.length === 0)) {
    samples = plainSamples;
  } else if (plainSamples.length > 0 || posSamples.length > 0) {
    samples = [...plainSamples, ...posSamples];
  } else if (stylesMap.size > 0) {
    const def = stylesMap.get('default');
    if (def) samples = [{ size: def.fontSize * (def.scaleY / 100), weight: 1 }];
    else samples = [...stylesMap.values()].map(s => ({ size: s.fontSize * (s.scaleY / 100), weight: 1 }));
  }

  const medianRatio = weightedMedian(samples.map(s => ({ ratio: s.size / effectivePlayResY, weight: s.weight })));
  const computedAutoScale = medianRatio > 0 && medianRatio < MIN_DIALOGUE_RATIO
    ? Math.min(MAX_AUTO_SCALE, MIN_DIALOGUE_RATIO / medianRatio)
    : 1;

  return { content: outLines.join('\n'), autoScale: computedAutoScale, hasInlineScaleTags: inlineScaleFound };
}

async function release(active, url) {
  if (url) URL.revokeObjectURL(url);
  if (active) { try { await active.destroy(); } catch { /* already gone */ } }
}

async function destroy() {
  generation++;
  scaleGeneration++;
  const active = instance, url = fontUrl;
  instance = null; fontUrl = null; autoScale = 1; hasInlineScaleTags = false; baseDataPromise = null;
  await release(active, url);
}

// fonts: font file URLs shipped with the subtitle (e.g. from a fansub ZIP).
// defaultFont: { family, data } of the 기본 자막 폰트. It becomes libass' fallback for styles
// whose font is not installed, which also supplies Hangul glyphs. libass matches the fallback
// by its real family name, and the font has to be handed over as a URL (a blob), not raw bytes.
// fontAliases: {lowercased name: {family, url}} for Windows fonts the file names but no ZIP ships (맑은 고딕, 바탕…).
// libass finds a font only by its own names, so the file is handed over with those names changed to the phone font's.
async function attach(video, { subUrl, fonts = [], fontAliases = {}, defaultFont = null, offsetMs = 0, visible = true, fontScale = 1 } = {}) {
  await destroy();
  const token = generation;
  scale = Number(fontScale) > 0 ? Number(fontScale) : 1;
  const options = { video, subUrl, fonts: [...fonts], queryFonts: 'local', maxRenderHeight: renderHeightFor(video) };
  let url = null, family = '';
  if (defaultFont?.data && defaultFont.family) {
    url = URL.createObjectURL(new Blob([defaultFont.data], { type: 'font/ttf' }));
    family = defaultFont.family.trim().toLowerCase();
    options.availableFonts = { [family]: url };
    options.defaultFont = family;
    options.fonts.push(url);
  }
  const aliases = Object.values(fontAliases || {});
  let preparedAutoScale = 1, preparedInlineTags = false;
  try {
    const response = await fetch(subUrl);
    if (!response.ok) throw new Error(`subtitle ${response.status}`);
    const prepared = prepareAssScript(await response.text(), {
      fontAliases,
      videoWidth: video?.videoWidth || 0,
      videoHeight: video?.videoHeight || 0,
    });
    if (token !== generation) { await release(null, url); return false; }
    options.subContent = prepared.content;
    delete options.subUrl;
    preparedAutoScale = prepared.autoScale;
    preparedInlineTags = prepared.hasInlineScaleTags;
    // The phone font that is already the 기본 자막 폰트 is loaded once, by name.
    for (const alias of aliases) if (alias.family.trim().toLowerCase() !== family && !options.fonts.includes(alias.url)) options.fonts.push(alias.url);
  } catch { /* fall back to raw subUrl if local fetch fails */ }
  if (token !== generation) { await release(null, url); return false; }

  const created = new JASSUB(options);
  // JASSUB assumes object-fit: contain and positive video dimensions; guard zero-size before metadata loads and stretched fill.
  const originalBounds = created._getElementBoundingBox.bind(created);
  created._getElementBoundingBox = (element, width, height) => element === video && (!width || !height || video.style.objectFit === 'fill')
    ? { x: element.offsetLeft, y: element.offsetTop, width: element.clientWidth, height: element.clientHeight }
    : originalBounds(element, width, height);
  // The cap follows the video: a new stream (another quality) can have another height.
  const originalSize = created._computeRenderSize.bind(created);
  created._computeRenderSize = (width, height) => { created.maxRenderHeight = renderHeightFor(video); return originalSize(width, height); };
  instance = created; fontUrl = url; autoScale = preparedAutoScale; hasInlineScaleTags = preparedInlineTags;
  try { await created.ready; if (token === generation) await created.resize(); } catch (error) { if (token === generation) { instance = null; fontUrl = null; autoScale = 1; hasInlineScaleTags = false; } await release(created, url); throw error; }
  if (token !== generation) { await release(created, url); return false; }
  setOffset(offsetMs);
  setVisible(visible);
  await setScale(scale);
  if (token !== generation) return false;
  if ((window.LilacNativePlayer?.active?.() || video.paused) && video.videoWidth && video.videoHeight) {
    renderAt(video.currentTime, video.videoWidth, video.videoHeight, true);
  }
  return true;
}

async function setScale(value = 1) {
  scale = Number(value) > 0 ? Number(value) : 1;
  const active = instance;
  if (!active?.renderer) return;
  const totalScale = scale * autoScale;
  const myGen = ++scaleGeneration;
  try {
    if (!baseDataPromise) {
      if (totalScale === 1) return;
      baseDataPromise = (async () => {
        const styles = await active.renderer.getStyles();
        let events = [];
        if (hasInlineScaleTags) {
          const allEvents = await active.renderer.getEvents();
          events = allEvents
            .map((event, index) => ({ event, index }))
            .filter(({ event }) => event?.Text && hasScalableInlineTag(event.Text));
        }
        return { styles, events };
      })();
    }
    const { styles, events } = await baseDataPromise;
    if (instance !== active || myGen !== scaleGeneration) return;
    const updates = styles.map((style, index) => active.renderer.setStyle({
      ...style,
      FontSize: style.FontSize * totalScale,
      Outline: style.Outline * totalScale,
      Shadow: style.Shadow * totalScale,
    }, index));
    for (const { event, index } of events) {
      updates.push(active.renderer.setEvent({
        ...event,
        Text: scaleEventText(event.Text, totalScale),
      }, index));
    }
    await Promise.all(updates);
    if (instance === active && myGen === scaleGeneration) await active.resize(true);
  } catch {
    if (instance === active) baseDataPromise = null;
  }
}

function setVisible(visible) {
  const canvas = instance?._canvas;
  if (canvas) canvas.style.visibility = visible ? 'visible' : 'hidden';
  if (visible && window.LilacNativePlayer?.active?.() && instance?._lastDemandTime) {
    instance._demandRender(true).catch(() => {});
  }
}

// Positive offset delays the subtitles, matching the VTT sync setting.
function setOffset(offsetMs) {
  if (instance) {
    instance.timeOffset = -(Number(offsetMs) || 0) / 1000;
    if (window.LilacNativePlayer?.active?.() && instance._lastDemandTime) {
      instance._demandRender(true).catch(() => {});
    }
  }
}

// Drives libass rendering when the native ExoPlayer+GLES player is active (HTML <video> has no stream,
// so requestVideoFrameCallback does not tick on its own).
function renderAt(mediaTime, width, height, force = false) {
  if (!instance?.renderer || !width || !height) return;
  if (instance._canvas && instance._canvas.style.visibility === 'hidden') return;
  instance.manualRender({ mediaTime, width, height, expectedDisplayTime: performance.now() }, force).catch(() => {});
}

// The libass canvas at the video's current time, for the picture-in-picture composer. libass renders on video
// frame callbacks, which stop while the app window is minimized, so a stale frame is rendered here instead.
function frame(video) {
  if (!instance?._canvas || instance._canvas.style.visibility === 'hidden') return null;
  const last = instance._lastDemandTime?.mediaTime;
  if (video.videoWidth && (last === undefined || Math.abs(last - video.currentTime) > 0.25)) instance.manualRender({ mediaTime: video.currentTime, width: video.videoWidth, height: video.videoHeight, expectedDisplayTime: performance.now() }).catch(() => {});
  return instance._canvas;
}

function resize() { const active = instance; active?.ready.then(() => { if (instance === active) return active.resize(); }).catch(() => {}); }
window.LilacAss = { attach, destroy, setVisible, setOffset, setScale, renderAt, frame, resize, get active() { return Boolean(instance); } };
window.dispatchEvent(new Event('lilac-ass-ready'));
