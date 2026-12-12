// Renders ASS/SSA subtitles with libass (JASSUB) over the player video, like the Android
// mpv engine: original position, colors, effects and fonts are preserved.
import JASSUB from './vendor/jassub/jassub.js';

let instance = null;
let fontUrl = null;
// Every attach/destroy bumps this. An attach that finishes after a newer call (a new episode, another
// subtitle, clearing) throws its instance away instead of leaving the old subtitle on screen.
let generation = 0;
// 자막 크기 (GitHub issue #27), like mpv's sub-scale with sub-ass-override=scale on Android: every style's font size,
// outline and shadow times the setting. The file's own styles are kept to scale from, so changes never add up.
let scale = 1, baseStyles = null;

// The height libass draws at: the video's own (a 720p stream's subtitles at 720), never under 720 nor over 1080.
// JASSUB's own choice is the screen's full height (1440~1600 px on QHD phones and tablets): every changed frame of an
// animated sign, a karaoke line or a blurred border then cost up to four times the pixels, for text sharper than the
// picture under it, and the phone ran hot.
const MIN_RENDER_HEIGHT = 720, MAX_RENDER_HEIGHT = 1080;
const renderHeightFor = video => Math.max(MIN_RENDER_HEIGHT, Math.min(MAX_RENDER_HEIGHT, video.videoHeight || MAX_RENDER_HEIGHT));

async function release(active, url) {
  if (url) URL.revokeObjectURL(url);
  if (active) { try { await active.destroy(); } catch { /* already gone */ } }
}

async function destroy() {
  generation++;
  const active = instance, url = fontUrl;
  instance = null; fontUrl = null; baseStyles = null;
  await release(active, url);
}

// fonts: font file URLs shipped with the subtitle (e.g. from a fansub ZIP).
// defaultFont: { family, data } of the 기본 자막 폰트. It becomes libass' fallback for styles
// whose font is not installed, which also supplies Hangul glyphs. libass matches the fallback
// by its real family name, and the font has to be handed over as a URL (a blob), not raw bytes.
// fontAliases: {lowercased name: {family, url}} for Windows fonts the file names but no ZIP ships (맑은 고딕, 바탕…).
// libass finds a font only by its own names, so the file is handed over with those names changed to the phone font's.
async function aliasedContent(subUrl, aliases) {
  const response = await fetch(subUrl);
  if (!response.ok) throw new Error(`subtitle ${response.status}`);
  const swap = name => {
    const alias = aliases[name.trim().replace(/^@/, '').trim().toLowerCase()];
    return alias ? `${name.trim().startsWith('@') ? '@' : ''}${alias.family}` : name;
  };
  let styles = false, column = 1;
  return (await response.text()).split(/\r?\n/).map(line => {
    const trimmed = line.trim();
    if (trimmed.startsWith('[')) { styles = /styles/i.test(trimmed); column = 1; return line; }
    if (styles && /^Format:/i.test(trimmed)) {
      const at = trimmed.slice(7).split(',').findIndex(field => field.trim().toLowerCase() === 'fontname');
      column = at < 0 ? 1 : at;
      return line;
    }
    if (styles && /^Style:/.test(trimmed)) {
      const head = line.slice(0, line.indexOf(':') + 1), fields = line.slice(head.length).split(',');
      if (fields.length > column) fields[column] = swap(fields[column]);
      line = head + fields.join(',');
    }
    return line.replace(/\\fn([^\\}]*)/g, (whole, name) => name.trim() ? `\\fn${swap(name)}` : whole);
  }).join('\n');
}

async function attach(video, { subUrl, fonts = [], fontAliases = {}, defaultFont = null, offsetMs = 0, visible = true, fontScale = 1 } = {}) {
  await destroy();
  const token = generation;
  const options = { video, subUrl, fonts: [...fonts], queryFonts: 'local', maxRenderHeight: renderHeightFor(video) };
  let url = null, family = '';
  if (defaultFont?.data && defaultFont.family) {
    url = URL.createObjectURL(new Blob([defaultFont.data], { type: 'font/ttf' }));
    family = defaultFont.family.trim().toLowerCase();
    options.availableFonts = { [family]: url };
    options.defaultFont = family;
  }
  const aliases = Object.values(fontAliases || {});
  if (aliases.length) {
    try {
      options.subContent = await aliasedContent(subUrl, fontAliases);
      delete options.subUrl;
      // The phone font that is already the 기본 자막 폰트 is loaded once, by name.
      for (const alias of aliases) if (alias.family.trim().toLowerCase() !== family && !options.fonts.includes(alias.url)) options.fonts.push(alias.url);
    } catch { /* drawn with the 기본 자막 폰트, as before */ }
    if (token !== generation) { await release(null, url); return false; }
  }
  const created = new JASSUB(options);
  // JASSUB assumes object-fit: contain; stretched video uses the entire element.
  const originalBounds = created._getElementBoundingBox.bind(created);
  created._getElementBoundingBox = (element, width, height) => element === video && video.style.objectFit === 'fill'
    ? { x: element.offsetLeft, y: element.offsetTop, width: element.clientWidth, height: element.clientHeight }
    : originalBounds(element, width, height);
  // The cap follows the video: a new stream (another quality) can have another height.
  const originalSize = created._computeRenderSize.bind(created);
  created._computeRenderSize = (width, height) => { created.maxRenderHeight = renderHeightFor(video); return originalSize(width, height); };
  instance = created; fontUrl = url;
  try { await created.ready; if (token === generation) await created.resize(); } catch (error) { if (token === generation) { instance = null; fontUrl = null; } await release(created, url); throw error; }
  if (token !== generation) { await release(created, url); return false; }
  setOffset(offsetMs);
  setVisible(visible);
  await setScale(fontScale);
  if (window.LilacNativePlayer?.active?.() && video.videoWidth && video.videoHeight) {
    renderAt(video.currentTime, video.videoWidth, video.videoHeight, true);
  }
  return true;
}

async function setScale(value = 1) {
  scale = Number(value) > 0 ? Number(value) : 1;
  const active = instance;
  if (!active?.renderer) return;
  try {
    if (!baseStyles) { if (scale === 1) return; baseStyles = await active.renderer.getStyles(); }
    if (instance !== active) return;
    await Promise.all(baseStyles.map((style, index) => active.renderer.setStyle({ ...style, FontSize: style.FontSize * scale,
      Outline: style.Outline * scale, Shadow: style.Shadow * scale }, index)));
    if (instance === active) await active.resize(true);
  } catch { /* the file's own sizes stay */ }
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
