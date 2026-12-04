// Snapdragon picture path (Android only): on a phone with a Snapdragon (Adreno GPU), 설정 > 재생 gets a switch
// "Snapdragon GSR 사용". Off (the default) Anime4K works as it always has; on, this takes Anime4K's place in the player
// (window.LilacAnime4K becomes a front for whichever of the two is on, with the same interface, so player.js and
// video-cleanup.js work with it unchanged):
// - 업스케일: Qualcomm's Snapdragon Game Super Resolution 1 (SGSR, single pass, made for Adreno), ported to WebGL2.
//   Its shader is Copyright (c) 2023-2025 Qualcomm Innovation Center, Inc., BSD-3-Clause (snapdragon-gsr-LICENSE).
// - 프레임 보간: in-between frames made on the GPU from the latest video frames, at most 60 a second (on a 90/120 Hz
//   screen too), a little over one video frame late, on a smoothed video clock (so the motion is even however the
//   frames arrive). Motion is searched per 8×8 block (not per pixel): a coarse search at 1/16 scale, then for each
//   block a few candidates (the coarse vectors around it, its own vector from the frame before, none) refined by ±1
//   at 1/4 scale and to under a pixel by a parabola through the match costs, then a 3×3 median of the vectors.
//   Per pixel, the vectors of the four nearest blocks are each tried and weighted by how well the warped frames agree;
//   where none does (something uncovered) or no match was found (a cut), the frames fade from one to the other.
// On any other chip nothing here runs and Anime4K stays as it is.
(() => {
  'use strict';
  // --- Is this a Snapdragon? -------------------------------------------------------------------------------------
  const soc = window.__lilacSoc || {};
  let gpu = '';
  try {
    const probe = document.createElement('canvas').getContext('webgl2') || document.createElement('canvas').getContext('webgl');
    const info = probe?.getExtension('WEBGL_debug_renderer_info');
    gpu = String(info ? probe.getParameter(info.UNMASKED_RENDERER_WEBGL) : probe?.getParameter(probe.RENDERER) || '');
    probe?.getExtension('WEBGL_lose_context')?.loseContext();
  } catch { /* no WebGL: nothing to do here */ }
  const socText = `${soc.socManufacturer || ''} ${soc.socModel || ''} ${soc.hardware || ''}`;
  const snapdragon = /\b(qti|qualcomm|qcom|snapdragon)\b|\b(sm|sdm|msm)\d{3,4}/i.test(socText) || /adreno/i.test(gpu);
  if (!snapdragon) return;
  const chip = [/adreno[^,)]*/i.exec(gpu)?.[0]?.trim(), soc.socModel].filter(Boolean).join(' · ');

  // --- Settings ----------------------------------------------------------------------------------------------------
  const UPSCALE = { off: '끄기', gsr: 'GSR 업스케일', 'gsr-sharp': 'GSR · 더 선명하게' };
  const SHARPNESS = { gsr: { sharpness: 2.0, threshold: 8 / 255 }, 'gsr-sharp': { sharpness: 2.6, threshold: 4 / 255 } };
  const upscaleMode = () => Object.hasOwn(UPSCALE, localStorage.getItem('playerSdUpscale')) ? localStorage.getItem('playerSdUpscale') : 'off';
  const interpOn = () => localStorage.getItem('playerSdInterp') === 'true';
  const enabled = () => localStorage.getItem('playerSnapdragon') === 'true';
  const mode = () => !enabled() ? 'off' : upscaleMode() !== 'off' ? upscaleMode() : interpOn() ? 'interp' : 'off';
  // Anime4K (src/anime4k.js) is kept off while this is on: its mode is put aside and given back when this is turned off.
  const anime4k = window.LilacAnime4K;
  const ANIME4K_KEY = 'playerAnime4k', ASIDE_KEY = 'playerAnime4kBeforeSnapdragon';
  if (enabled() && (localStorage.getItem(ANIME4K_KEY) || 'off') !== 'off') {
    localStorage.setItem(ASIDE_KEY, localStorage.getItem(ANIME4K_KEY)); localStorage.setItem(ANIME4K_KEY, 'off');
  }

  // --- Shaders -----------------------------------------------------------------------------------------------------
  const VS = `#version 300 es
in vec2 p; out highp vec2 uv;
void main() { uv = p * 0.5 + 0.5; gl_Position = vec4(p, 0.0, 1.0); }`;
  // Copy (bilinear), for a picture not enlarged.
  const BLIT = `#version 300 es
precision mediump float; uniform sampler2D src; in highp vec2 uv; out vec4 o;
void main() { o = vec4(texture(src, uv).rgb, 1.0); }`;
  // Snapdragon GSR 1, mode RGBA (green as the luma): textureGather (not in GLSL ES 3.00) is four texelFetch with its
  // footprint order (x: (0,1), y: (1,1), z: (1,0), w: (0,0) from the base texel).
  const GSR = `#version 300 es
precision mediump float; precision highp int;
uniform highp vec4 ViewportInfo; uniform mediump sampler2D ps0; uniform float EdgeThreshold; uniform float EdgeSharpness;
in highp vec2 uv; out vec4 o;
float G(ivec2 c) { ivec2 s = textureSize(ps0, 0); return texelFetch(ps0, clamp(c, ivec2(0), s - 1), 0).g; }
vec4 gather4(ivec2 b) { return vec4(G(b + ivec2(0, 1)), G(b + ivec2(1, 1)), G(b + ivec2(1, 0)), G(b)); }
float fastLanczos2(float x) { float wA = x - 4.0; float wB = x * wA - wA; wA *= wA; return wB * wA; }
vec2 weightY(float dx, float dy, float c, float stdv) {
  float x = ((dx * dx) + (dy * dy)) * 0.55 + clamp(abs(c) * stdv, 0.0, 1.0);
  float w = fastLanczos2(x); return vec2(w, w * c);
}
void main() {
  vec4 color; color.xyz = textureLod(ps0, uv, 0.0).xyz;
  highp vec2 imgCoord = uv * ViewportInfo.zw + vec2(-0.5, 0.5);
  highp vec2 imgCoordPixel = floor(imgCoord);
  ivec2 b = ivec2(imgCoordPixel) - 1;
  vec2 pl = imgCoord - imgCoordPixel;
  vec4 left = gather4(b);
  float edgeVote = abs(left.z - left.y) + abs(color.g - left.y) + abs(color.g - left.z);
  if (edgeVote > EdgeThreshold) {
    vec4 right = gather4(b + ivec2(2, 0));
    vec4 upDown;
    upDown.xy = gather4(b + ivec2(1, -1)).wz;
    upDown.zw = gather4(b + ivec2(1, 1)).yx;
    float mean = (left.y + left.z + right.x + right.w) * 0.25;
    left -= vec4(mean); right -= vec4(mean); upDown -= vec4(mean);
    color.w = color.g - mean;
    float sum = abs(left.x) + abs(left.y) + abs(left.z) + abs(left.w) + abs(right.x) + abs(right.y) + abs(right.z) + abs(right.w)
      + abs(upDown.x) + abs(upDown.y) + abs(upDown.z) + abs(upDown.w);
    float stdv = 2.181818 / sum;
    vec2 aWY = weightY(pl.x, pl.y + 1.0, upDown.x, stdv);
    aWY += weightY(pl.x - 1.0, pl.y + 1.0, upDown.y, stdv);
    aWY += weightY(pl.x - 1.0, pl.y - 2.0, upDown.z, stdv);
    aWY += weightY(pl.x, pl.y - 2.0, upDown.w, stdv);
    aWY += weightY(pl.x + 1.0, pl.y - 1.0, left.x, stdv);
    aWY += weightY(pl.x, pl.y - 1.0, left.y, stdv);
    aWY += weightY(pl.x, pl.y, left.z, stdv);
    aWY += weightY(pl.x + 1.0, pl.y, left.w, stdv);
    aWY += weightY(pl.x - 1.0, pl.y - 1.0, right.x, stdv);
    aWY += weightY(pl.x - 2.0, pl.y - 1.0, right.y, stdv);
    aWY += weightY(pl.x - 2.0, pl.y, right.z, stdv);
    aWY += weightY(pl.x - 1.0, pl.y, right.w, stdv);
    float finalY = aWY.y / aWY.x;
    float maxY = max(max(left.y, left.z), max(right.x, right.w));
    float minY = min(min(left.y, left.z), min(right.x, right.w));
    finalY = clamp(EdgeSharpness * finalY, minY, maxY);
    float deltaY = clamp(finalY - color.w, -23.0 / 255.0, 23.0 / 255.0);
    color.xyz = clamp(color.xyz + deltaY, 0.0, 1.0);
  }
  o = vec4(color.xyz, 1.0);
}`;
  // Luma at a quarter of the size (a 4×4 box from four bilinear taps); from an RGB frame or from a luma level.
  const DOWN = `#version 300 es
precision mediump float; uniform sampler2D src; uniform vec2 srcTexel; uniform bool rgb; out vec4 o;
float L(vec2 at) { vec4 c = texture(src, at); return rgb ? dot(c.rgb, vec3(0.299, 0.587, 0.114)) : c.r; }
void main() {
  vec2 center = gl_FragCoord.xy * 4.0 * srcTexel;
  o = vec4(0.25 * (L(center + vec2(-1.0, -1.0) * srcTexel) + L(center + vec2(1.0, -1.0) * srcTexel)
    + L(center + vec2(-1.0, 1.0) * srcTexel) + L(center + vec2(1.0, 1.0) * srcTexel)), 0.0, 0.0, 1.0);
}`;
  // Luma at half the size (a 2×2 box: one bilinear tap between four pixels). The pyramid: frame → 1/2 → 1/4 (this
  // again) → 1/16 (DOWN).
  const DOWN2 = `#version 300 es
precision mediump float; uniform sampler2D src; uniform vec2 srcTexel; uniform bool rgb; out vec4 o;
void main() { vec4 c = texture(src, gl_FragCoord.xy * 2.0 * srcTexel); o = vec4(rgb ? dot(c.rgb, vec3(0.299, 0.587, 0.114)) : c.r, 0.0, 0.0, 1.0); }`;
  // Motion search. Offsets d are where the previous frame's content is: curr(p) ≈ prev(p + d). The match cost of a
  // window is its mean absolute luma difference, plus a little per pixel of offset so flat areas stay still.
  const SEARCH_COMMON = `#version 300 es
precision highp float; precision highp int;
uniform sampler2D prevL; uniform sampler2D currL; out vec4 o;
float C(ivec2 c) { ivec2 s = textureSize(currL, 0); return texelFetch(currL, clamp(c, ivec2(0), s - 1), 0).r; }
float P(ivec2 c) { ivec2 s = textureSize(prevL, 0); return texelFetch(prevL, clamp(c, ivec2(0), s - 1), 0).r; }`;
  // At 1/16 scale (one cell per 16×16 pixels): every offset within ±4 cells (±64 pixels), and ±1 around this cell's
  // vector from the frame before (a pan keeps going, however fast). 3×3 window.
  const SEARCH_COARSE = `${SEARCH_COMMON}
uniform sampler2D temporal; uniform bool useTemporal;
float cost(ivec2 p, ivec2 d) {
  float s = 0.0;
  for (int y = -1; y <= 1; y++) for (int x = -1; x <= 1; x++) s += abs(C(p + ivec2(x, y)) - P(p + d + ivec2(x, y)));
  return s / 9.0 + 0.0015 * float(abs(d.x) + abs(d.y));
}
void main() {
  ivec2 p = ivec2(gl_FragCoord.xy); ivec2 bv = ivec2(0); float best = cost(p, bv);
  for (int dy = -4; dy <= 4; dy++) for (int dx = -4; dx <= 4; dx++) { ivec2 d = ivec2(dx, dy); float s = cost(p, d); if (s < best) { best = s; bv = d; } }
  if (useTemporal) {
    ivec2 ts = textureSize(temporal, 0);
    ivec2 c = ivec2(round(texelFetch(temporal, clamp(p * 2, ivec2(0), ts - 1), 0).xy / 16.0));
    for (int dy = -1; dy <= 1; dy++) for (int dx = -1; dx <= 1; dx++) { ivec2 d = c + ivec2(dx, dy); float s = cost(p, d); if (s < best) { best = s; bv = d; } }
  }
  o = vec4(vec2(bv), best, 1.0);
}`;
  // Per 8×8 block (2×2 at 1/4 scale, matched over a 6×6 window around it): the best of the coarse vectors of its
  // cell and the four around it, its own vector from the frame before and none; then the 8 around it 2 steps away and
  // 1 step away (a coarse vector may be 8 pixels off, a step here is 4). Out: the offset in full-size pixels, its cost.
  const SEARCH_FINE = `${SEARCH_COMMON}
uniform sampler2D coarse; uniform sampler2D temporal; uniform bool useTemporal;
float diff(ivec2 q, ivec2 d) {
  float s = 0.0;
  for (int y = 0; y < 6; y++) for (int x = 0; x < 6; x++) s += abs(C(q + ivec2(x, y)) - P(q + d + ivec2(x, y)));
  return s / 36.0;
}
float cost(ivec2 q, ivec2 d) { return diff(q, d) + 0.001 * float(abs(d.x) + abs(d.y)); }
ivec2 V(ivec2 c) { ivec2 s = textureSize(coarse, 0); return ivec2(texelFetch(coarse, clamp(c, ivec2(0), s - 1), 0).xy) * 4; }
void main() {
  ivec2 b = ivec2(gl_FragCoord.xy), q = b * 2 - 2, cell = b / 2;
  ivec2 cand[6];
  cand[0] = V(cell); cand[1] = V(cell + ivec2(1, 0)); cand[2] = V(cell - ivec2(1, 0)); cand[3] = V(cell + ivec2(0, 1)); cand[4] = V(cell - ivec2(0, 1));
  ivec2 ts = textureSize(temporal, 0);
  cand[5] = useTemporal ? ivec2(round(texelFetch(temporal, clamp(b, ivec2(0), ts - 1), 0).xy / 4.0)) : ivec2(0);
  ivec2 bv = ivec2(0); float best = cost(q, bv);
  for (int i = 0; i < 6; i++) { float s = cost(q, cand[i]); if (s < best) { best = s; bv = cand[i]; } }
  // Refined from the best candidate and, apart, from this cell's coarse vector: a coarse vector a few pixels off
  // the motion may cost more than none at all, and only its own neighbourhood finds the motion.
  ivec2 alt = cand[0]; float altBest = cost(q, alt);
  for (int step = 2; step >= 1; step--) {
    ivec2 center = bv, altCenter = alt;
    for (int dy = -1; dy <= 1; dy++) for (int dx = -1; dx <= 1; dx++) {
      if (dx == 0 && dy == 0) continue;
      ivec2 d = center + ivec2(dx, dy) * step; float s = cost(q, d); if (s < best) { best = s; bv = d; }
      if (altCenter != center) { d = altCenter + ivec2(dx, dy) * step; s = cost(q, d); if (s < altBest) { altBest = s; alt = d; } }
    }
  }
  if (altBest < best) bv = alt;
  o = vec4(vec2(bv) * 4.0, diff(q, bv), 1.0);
}`;
  // At 1/2 scale, where the picture's detail is still there (at 1/4 a fine pattern matches in the wrong place): each
  // block's vector (after the median) ±1 there, matched over a 6×6 window, then the fraction of a step by the
  // equiangular line fit (the cost is an absolute difference, V-shaped), none where the match is already exact (a
  // still picture). Out: the offset in full-size pixels and its cost.
  const SEARCH_REFINE = `${SEARCH_COMMON}
uniform sampler2D field;
float diff(ivec2 h, ivec2 d) {
  float s = 0.0;
  for (int y = 0; y < 6; y++) for (int x = 0; x < 6; x++) s += abs(C(h + ivec2(x, y)) - P(h + d + ivec2(x, y)));
  return s / 36.0;
}
float vertex(float a, float b, float c) { float m = max(a, c) - b; return m > 1e-5 ? clamp(0.5 * (a - c) / m, -0.5, 0.5) : 0.0; }
void main() {
  ivec2 b = ivec2(gl_FragCoord.xy), h = b * 4 - 1;
  ivec2 center = ivec2(round(texelFetch(field, b, 0).xy / 2.0)), bv = center;
  float best = diff(h, bv);
  for (int dy = -1; dy <= 1; dy++) for (int dx = -1; dx <= 1; dx++) { if (dx == 0 && dy == 0) continue; ivec2 d = center + ivec2(dx, dy); float s = diff(h, d) + 0.0005; if (s < best) { best = s; bv = d; } }
  float here = diff(h, bv);
  vec2 sub = here < 0.003 ? vec2(0.0) : vec2(vertex(diff(h, bv - ivec2(1, 0)), here, diff(h, bv + ivec2(1, 0))), vertex(diff(h, bv - ivec2(0, 1)), here, diff(h, bv + ivec2(0, 1))));
  o = vec4((vec2(bv) + sub) * 2.0, here, 1.0);
}`;
  // The 3×3 median of the block vectors (each component): a stray block among its neighbours takes theirs.
  const MEDIAN = `#version 300 es
precision highp float; precision highp int;
uniform sampler2D raw; out vec4 o;
float median9(float v[9]) {
  for (int i = 0; i < 5; i++) { int m = i; for (int j = i + 1; j < 9; j++) if (v[j] < v[m]) m = j; float t = v[i]; v[i] = v[m]; v[m] = t; }
  return v[4];
}
void main() {
  ivec2 p = ivec2(gl_FragCoord.xy), s = textureSize(raw, 0); float xs[9]; float ys[9]; int k = 0;
  for (int dy = -1; dy <= 1; dy++) for (int dx = -1; dx <= 1; dx++) { vec4 f = texelFetch(raw, clamp(p + ivec2(dx, dy), ivec2(0), s - 1), 0); xs[k] = f.x; ys[k] = f.y; k++; }
  o = vec4(median9(xs), median9(ys), texelFetch(raw, p, 0).z, 1.0);
}`;
  // The frame at phase t between prev (0) and curr (1). Each pixel tries the vectors of the four blocks nearest it (not
  // one vector blended from them, which smears the edge of a moving thing over its background): with each, both frames
  // are warped to where things are at t, and the results are averaged, weighted by nearness and by how well the two
  // warped frames agree. Where none agrees (something uncovered or covered) the best one's frames fade from prev to curr
  // around the middle of the interval; where the blocks found no match (a cut, a flash) the real frames themselves do.
  // Fades rather than switches at t = 0.5: a switch pops, at 60 Hz, between the 24 Hz frames.
  const INTERP = `#version 300 es
precision highp float;
uniform sampler2D prevF; uniform sampler2D currF; uniform sampler2D field; uniform float t; uniform vec2 texel;
in highp vec2 uv; out vec4 o;
void main() {
  ivec2 size = textureSize(field, 0);
  vec2 p = uv / texel / 8.0 - 0.5, base = floor(p), w = p - base;
  vec3 sum = vec3(0.0), bestA = vec3(0.0), bestB = vec3(0.0); float total = 0.0, best = 1e9, err = 0.0;
  for (int i = 0; i < 4; i++) {
    ivec2 corner = ivec2(i & 1, i >> 1);
    vec4 f = texelFetch(field, clamp(ivec2(base) + corner, ivec2(0), size - 1), 0);
    float near = (corner.x == 1 ? w.x : 1.0 - w.x) * (corner.y == 1 ? w.y : 1.0 - w.y);
    vec2 motion = -f.xy * texel; // prev → curr
    vec3 a = texture(prevF, uv - t * motion).rgb, b = texture(currF, uv + (1.0 - t) * motion).rgb;
    float d = length(a - b), weight = (near + 0.001) * exp(-d * 16.0);
    sum += weight * mix(a, b, t); total += weight; err += near * f.z;
    if (d < best) { best = d; bestA = a; bestB = b; }
  }
  float side = smoothstep(0.3, 0.7, t);
  vec3 warped = mix(sum / total, mix(bestA, bestB, side), smoothstep(0.08, 0.22, best));
  vec3 nearest = mix(texture(prevF, uv).rgb, texture(currF, uv).rgb, side);
  o = vec4(mix(warped, nearest, smoothstep(0.06, 0.14, err)), 1.0);
}`;

  // --- State -------------------------------------------------------------------------------------------------------
  let video, stage, getAspect, notify, canvas = null, gl = null, programs = null, quad = null;
  let blocked = false, message = '', revision = 0, sourceKind = 'video', dimensions = null, floatTargets = false;
  // frames: { older, prev, curr and their media times, count, luma: {h, q, s: [prev, curr]}, coarse, raw, smooth,
  // field: [prev→curr, older→prev] (the block vectors; the older one is also a candidate for the next search), mid }
  let frames = null;
  let videoCallback = null, animation = null, lastPhase = -1;
  // Phase: where the picture shown is, from older (0) through prev (1) to curr (2, the newest frame itself).
  const NEWEST = 2;
  // The video's clock, as the screen sees it: each frame's media time against when it is shown, the error averaged
  // out (at 60 Hz a 24 fps video's frames are shown for 50 and 33 ms in turn, not 41.7). The picture follows it one
  // frame and LAG behind, so the frame it needs has always come, also when one is shown a little late.
  const clock = { offset: null, rate: 1, gaps: [], frame: 1 / 24 }, LAG = 0.016;
  function tune(mediaTime, shownAt) {
    const rate = video.playbackRate || 1, measured = mediaTime - shownAt / 1000 * rate;
    if (clock.offset == null || rate !== clock.rate || Math.abs(measured - clock.offset) > 0.15) { clock.offset = measured; clock.rate = rate; }
    else clock.offset += (measured - clock.offset) * 0.1;
  }
  function resetClock() { clock.offset = null; clock.gaps.length = 0; clock.frame = 1 / 24; }
  // Pacing: at most 60 in-between frames a second, whatever the screen's rate. Each display tick adds its time to a
  // budget and a frame is drawn when it holds 1/60 s (at 120 Hz every other tick, at 90 Hz two in three, at 60 Hz all).
  // Never two within 10 ms (one tick early at 120 Hz), however the budget stands.
  const FRAME_MS = 1000 / 60; let budget = 0, lastTick = 0, lastDraw = -Infinity;
  function accrue(now) {
    budget = Math.min(budget + (lastTick ? Math.min(now - lastTick, 100) : FRAME_MS), FRAME_MS * 2); lastTick = now;
    return budget >= FRAME_MS - 2.5 && now - lastDraw >= FRAME_MS * 0.6; // slack for a tick a little early (at 60 Hz every tick still draws)
  }
  function spend(now) { budget = Math.max(0, budget - FRAME_MS); lastDraw = now; }
  function resetPacing() { budget = 0; lastTick = 0; lastDraw = -Infinity; }
  const wantedSource = () => window.LilacCleanup?.active?.() ? 'cleanup' : 'video';
  const visible = () => document.body.classList.contains('player-mode');

  function syncUI() {
    document.querySelectorAll('[data-sd-upscale]').forEach(button => {
      const selected = button.dataset.sdUpscale === upscaleMode();
      button.classList.toggle('selected', selected); button.setAttribute('aria-pressed', String(selected));
    });
    const box = document.querySelector('#psSdInterp'); if (box) box.checked = interpOn();
    const on = enabled(), toggle = document.querySelector('#psSdEnable'); if (toggle) toggle.checked = on;
    document.querySelector('#psSdModes')?.closest('.ps-section')?.classList.toggle('hidden', !on);
    document.querySelector('#psAnime4kModes')?.closest('.ps-section')?.classList.toggle('hidden', on);
    const status = document.querySelector('#psSdStatus');
    if (status) status.textContent = message || (mode() === 'off' ? '원본 영상으로 재생합니다.' : '영상이 준비되면 적용합니다.');
  }

  function compile(fragment) {
    const make = (type, source) => {
      const shader = gl.createShader(type); gl.shaderSource(shader, source); gl.compileShader(shader);
      if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) throw new Error(gl.getShaderInfoLog(shader) || 'shader');
      return shader;
    };
    const program = gl.createProgram();
    gl.attachShader(program, make(gl.VERTEX_SHADER, VS)); gl.attachShader(program, make(gl.FRAGMENT_SHADER, fragment));
    gl.bindAttribLocation(program, 0, 'p'); gl.linkProgram(program);
    if (!gl.getProgramParameter(program, gl.LINK_STATUS)) throw new Error(gl.getProgramInfoLog(program) || 'link');
    const uniforms = {};
    for (let i = 0, n = gl.getProgramParameter(program, gl.ACTIVE_UNIFORMS); i < n; i++) { const name = gl.getActiveUniform(program, i).name; uniforms[name] = gl.getUniformLocation(program, name); }
    return { program, uniforms };
  }
  function texture(width, height, internal, format, type, filter) {
    const tex = gl.createTexture(); gl.bindTexture(gl.TEXTURE_2D, tex);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, filter); gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, filter);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE); gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    if (width) gl.texImage2D(gl.TEXTURE_2D, 0, internal, width, height, 0, format, type, null);
    const fbo = width ? gl.createFramebuffer() : null;
    if (fbo) { gl.bindFramebuffer(gl.FRAMEBUFFER, fbo); gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, tex, 0); gl.bindFramebuffer(gl.FRAMEBUFFER, null); }
    return { tex, fbo, width, height };
  }
  // One pass: program, its inputs ({uniform: texture} bound in order), other uniforms, and where it draws.
  function pass(name, inputs, values, target) {
    const { program, uniforms } = programs[name];
    gl.useProgram(program);
    Object.entries(inputs).forEach(([uniform, tex], unit) => { gl.activeTexture(gl.TEXTURE0 + unit); gl.bindTexture(gl.TEXTURE_2D, tex); gl.uniform1i(uniforms[uniform], unit); });
    for (const [uniform, value] of Object.entries(values)) {
      const at = uniforms[uniform]; if (!at) continue;
      if (typeof value === 'boolean') gl.uniform1i(at, value ? 1 : 0);
      else if (typeof value === 'number') gl.uniform1f(at, value);
      else if (value.length === 2) gl.uniform2fv(at, value); else gl.uniform4fv(at, value);
    }
    gl.bindFramebuffer(gl.FRAMEBUFFER, target ? target.fbo : null);
    gl.viewport(0, 0, target ? target.width : canvas.width, target ? target.height : canvas.height);
    gl.bindVertexArray(quad); gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
  }

  function release() {
    revision++;
    if (videoCallback != null) { try { video.cancelVideoFrameCallback(videoCallback); } catch { /* gone */ } videoCallback = null; }
    if (animation != null) { cancelAnimationFrame(animation); animation = null; }
    stage?.classList.remove('anime4k-active');
    const oldCanvas = canvas, oldGl = gl;
    canvas = null; gl = null; programs = null; frames = null; dimensions = null; lastPhase = -1; resetPacing(); resetClock();
    oldCanvas?.remove(); oldGl?.getExtension('WEBGL_lose_context')?.loseContext();
  }
  function fail(error) {
    console.warn('Snapdragon video:', error); blocked = true; release();
    message = 'Snapdragon 화질 향상을 적용할 수 없어 원본으로 재생합니다. 설정을 바꿔 다시 시도할 수 있어요.';
    syncUI(); notify?.('Snapdragon 화질 향상을 적용하지 못해 원본 영상으로 돌아왔어요.');
  }

  // The canvas's backing size: the shown size on the screen's pixels, at most twice the video and the GPU's limit;
  // with 업스케일 off, the video's own size.
  function backing() {
    const width = video.videoWidth, height = video.videoHeight;
    if (upscaleMode() === 'off' || !canvas) return [width, height];
    const max = Math.min(gl.getParameter(gl.MAX_TEXTURE_SIZE), gl.getParameter(gl.MAX_RENDERBUFFER_SIZE));
    const rect = canvas.getBoundingClientRect(), dpr = window.devicePixelRatio || 1;
    const scale = Math.min(2, max / width, max / height, Math.max(1, Math.min(rect.width * dpr / width, rect.height * dpr / height) || 1));
    return [Math.round(width * scale), Math.round(height * scale)];
  }
  function layout() {
    if (!canvas || !video.videoWidth) return;
    const width = stage.clientWidth, height = stage.clientHeight;
    const scale = Math.min(width / video.videoWidth, height / video.videoHeight);
    const original = getAspect() === 'original';
    const w = original ? video.videoWidth * scale : width, h = original ? video.videoHeight * scale : height;
    Object.assign(canvas.style, { width: `${w}px`, height: `${h}px`, left: `${(width - w) / 2}px`, top: `${(height - h) / 2}px` });
    const [bw, bh] = backing();
    if (canvas.width !== bw || canvas.height !== bh) { canvas.width = bw; canvas.height = bh; lastPhase = -1; if (video.paused) present(NEWEST); }
  }

  function create() {
    canvas = document.createElement('canvas'); canvas.className = 'anime4k-canvas snapdragon-canvas'; canvas.setAttribute('aria-hidden', 'true');
    stage.append(canvas);
    canvas.addEventListener('webglcontextlost', event => { event.preventDefault(); if (event.target === canvas) fail(new Error('WebGL context lost')); });
    gl = canvas.getContext('webgl2', { premultipliedAlpha: false, alpha: false, antialias: false, depth: false, stencil: false, preserveDrawingBuffer: true, powerPreference: 'high-performance' });
    if (!gl) throw new Error('WebGL2 unsupported');
    floatTargets = Boolean(gl.getExtension('EXT_color_buffer_float') || gl.getExtension('EXT_color_buffer_half_float'));
    programs = { blit: compile(BLIT), gsr: compile(GSR) };
    if (floatTargets) Object.assign(programs, { down: compile(DOWN), down2: compile(DOWN2), coarse: compile(SEARCH_COARSE), fine: compile(SEARCH_FINE), median: compile(MEDIAN), refine: compile(SEARCH_REFINE), interp: compile(INTERP) });
    quad = gl.createVertexArray(); gl.bindVertexArray(quad);
    const buffer = gl.createBuffer(); gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 1, -1, -1, 1, 1, 1]), gl.STATIC_DRAW);
    gl.enableVertexAttribArray(0); gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0);
    const width = video.videoWidth, height = video.videoHeight, rgba = [gl.RGBA8, gl.RGBA, gl.UNSIGNED_BYTE, gl.LINEAR];
    const qw = Math.max(1, Math.ceil(width / 4)), qh = Math.max(1, Math.ceil(height / 4)), sw = Math.max(1, Math.ceil(qw / 4)), sh = Math.max(1, Math.ceil(qh / 4));
    const hw = Math.max(1, Math.ceil(width / 2)), hh = Math.max(1, Math.ceil(height / 2)), bw = Math.max(1, Math.ceil(width / 8)), bh = Math.max(1, Math.ceil(height / 8));
    const r8 = (w, h) => texture(w, h, gl.R8, gl.RED, gl.UNSIGNED_BYTE, gl.LINEAR);
    const half = (w, h, filter) => texture(w, h, gl.RGBA16F, gl.RGBA, gl.HALF_FLOAT, filter);
    frames = {
      older: texture(0, 0, ...rgba), prev: texture(0, 0, ...rgba), curr: texture(0, 0, ...rgba), olderTime: null, prevTime: null, currTime: null, count: 0,
      luma: floatTargets ? { h: [r8(hw, hh), r8(hw, hh)], q: [r8(qw, qh), r8(qw, qh)], s: [r8(sw, sh), r8(sw, sh)] } : null,
      coarse: floatTargets ? half(sw, sh, gl.NEAREST) : null, raw: floatTargets ? half(bw, bh, gl.NEAREST) : null, smooth: floatTargets ? half(bw, bh, gl.NEAREST) : null,
      field: floatTargets ? [half(bw, bh, gl.LINEAR), half(bw, bh, gl.LINEAR)] : null,
      mid: texture(width, height, ...rgba), matched: false, matchedOld: false, hasField: false,
    };
    const cleaned = wantedSource() === 'cleanup' ? window.LilacCleanup.source() : null;
    sourceKind = cleaned ? 'cleanup' : 'video';
    dimensions = `${width}:${height}`;
    layout();
  }

  // A new video frame: it becomes curr (curr becomes prev, prev older), its luma pyramid is made and the motion from
  // prev searched. The vectors from older to prev stay (field[1]) for the picture a little behind.
  function take(mediaTime) {
    const source = sourceKind === 'cleanup' ? (window.LilacCleanup.render(), window.LilacCleanup.source()) : video;
    [frames.older, frames.prev, frames.curr] = [frames.prev, frames.curr, frames.older];
    gl.bindTexture(gl.TEXTURE_2D, frames.curr.tex);
    gl.pixelStorei(gl.UNPACK_FLIP_Y_WEBGL, true);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, gl.RGBA, gl.UNSIGNED_BYTE, source);
    gl.pixelStorei(gl.UNPACK_FLIP_Y_WEBGL, false);
    frames.olderTime = frames.prevTime; frames.prevTime = frames.currTime; frames.currTime = mediaTime; frames.count++;
    frames.matchedOld = frames.matched; frames.matched = false;
    if (!interpOn() || !floatTargets) return;
    const { h, q, s } = frames.luma;
    h.reverse(); q.reverse(); s.reverse(); // [0] prev, [1] curr
    pass('down2', { src: frames.curr.tex }, { srcTexel: [1 / video.videoWidth, 1 / video.videoHeight], rgb: true }, h[1]);
    pass('down2', { src: h[1].tex }, { srcTexel: [1 / h[1].width, 1 / h[1].height], rgb: false }, q[1]);
    pass('down', { src: q[1].tex }, { srcTexel: [1 / q[1].width, 1 / q[1].height], rgb: false }, s[1]);
    const gap = frames.prevTime == null ? Infinity : frames.currTime - frames.prevTime;
    if (frames.count >= 2 && gap > 0 && gap < 0.25) {
      clock.gaps.push(gap); if (clock.gaps.length > 9) clock.gaps.shift();
      clock.frame = [...clock.gaps].sort((x, y) => x - y)[clock.gaps.length >> 1];
      const last = frames.field[0], useTemporal = frames.hasField;
      pass('coarse', { prevL: s[0].tex, currL: s[1].tex, temporal: last.tex }, { useTemporal }, frames.coarse);
      pass('fine', { prevL: q[0].tex, currL: q[1].tex, coarse: frames.coarse.tex, temporal: last.tex }, { useTemporal }, frames.raw);
      pass('median', { raw: frames.raw.tex }, {}, frames.smooth);
      pass('refine', { prevL: h[0].tex, currL: h[1].tex, field: frames.smooth.tex }, {}, frames.field[1]);
      frames.field.reverse(); // [0]: this frame's vectors
      frames.matched = true; frames.hasField = true;
    } else frames.hasField = false;
  }

  // Draws the picture at phase s (NEWEST: the newest frame itself; 1 + t: t of the way from prev to curr; t: from
  // older to prev).
  function present(s) {
    if (!frames || frames.count === 0) return false;
    const behind = s < 1, t = behind ? s : s - 1;
    const a = behind ? frames.older : frames.prev, b = behind ? frames.prev : frames.curr;
    const matched = behind ? frames.matchedOld : frames.matched, field = frames.field?.[behind ? 1 : 0];
    let source = frames.curr;
    const up = upscaleMode(), enlarge = up !== 'off' && canvas.width > video.videoWidth;
    if (s < NEWEST && t > 0 && matched) {
      // Not enlarged: the in-between frame goes straight to the screen (the canvas is the video's size).
      const inputs = { prevF: a.tex, currF: b.tex, field: field.tex }, values = { t, texel: [1 / video.videoWidth, 1 / video.videoHeight] };
      if (!enlarge) { pass('interp', inputs, values, null); return shown(up); }
      pass('interp', inputs, values, frames.mid);
      source = frames.mid;
    } else if (s < NEWEST && frames.count >= 2 && interpOn()) source = t < 0.5 ? a : b;
    if (enlarge) {
      const { sharpness, threshold } = SHARPNESS[up];
      pass('gsr', { ps0: source.tex }, { ViewportInfo: [1 / video.videoWidth, 1 / video.videoHeight, video.videoWidth, video.videoHeight], EdgeSharpness: sharpness, EdgeThreshold: threshold }, null);
    } else pass('blit', { src: source.tex }, {}, null);
    return shown(up);
  }
  function shown(up) {
    if (gl.isContextLost()) throw new Error('Unable to render frame');
    stage.classList.add('anime4k-active');
    const parts = [up !== 'off' ? (canvas.width > video.videoWidth ? `${UPSCALE[up]} ${canvas.width} × ${canvas.height}` : '업스케일 (화면이 영상보다 작아 원본 크기)') : null,
      interpOn() ? (floatTargets ? '프레임 보간 켜짐 (최대 60fps)' : '프레임 보간은 이 GPU에서 쓸 수 없음') : null].filter(Boolean);
    const status = `Snapdragon${chip ? ` (${chip})` : ''} · ${parts.join(' · ')}`;
    if (message !== status) { message = status; syncUI(); }
    return true;
  }

  // The phase now: the media time one frame and LAG behind the clock, placed among the three frames.
  function phase(now) {
    if (!interpOn() || video.paused || clock.offset == null || !(frames?.count >= 2)) return NEWEST;
    const target = now / 1000 * clock.rate + clock.offset - clock.frame - LAG, { olderTime, prevTime, currTime } = frames;
    if (target >= currTime) return NEWEST;
    if (target >= prevTime) return 1 + (target - prevTime) / (currTime - prevTime);
    if (olderTime == null) return 1;
    return target >= olderTime ? (target - olderTime) / (prevTime - olderTime) : 0;
  }
  function onFrame(now, metadata) {
    videoCallback = null;
    try {
      if (!canvas) return;
      const mediaTime = metadata?.mediaTime ?? video.currentTime;
      tune(mediaTime, metadata?.expectedDisplayTime ?? now); take(mediaTime);
      // With 보간 the display loop (tick) shows it when the clock comes to it.
      if (!interpOn()) present(NEWEST);
      else { lastPhase = -1; animation ??= requestAnimationFrame(tick); }
      schedule();
    } catch (error) { fail(error); }
  }
  function tick(now) {
    animation = null;
    if (!canvas || blocked) return;
    try {
      const due = accrue(now), t = phase(now);
      if (Math.abs(t - lastPhase) > 0.004 && (due || t >= NEWEST)) { present(t); lastPhase = t; spend(now); }
      if (interpOn() && !video.paused && !video.ended) animation = requestAnimationFrame(tick);
    } catch (error) { fail(error); }
  }
  function schedule() {
    if (!canvas || videoCallback != null || video.paused || video.ended || !visible() || blocked || mode() === 'off') return;
    if (video.requestVideoFrameCallback) videoCallback = video.requestVideoFrameCallback(onFrame);
    else animation ??= requestAnimationFrame(now => { animation = null; onFrame(now, null); });
  }
  function refresh() {
    if (mode() === 'off' || blocked || !visible() || video.readyState < 2 || !video.videoWidth) return;
    try {
      if (canvas && (dimensions !== `${video.videoWidth}:${video.videoHeight}` || sourceKind !== wantedSource())) release();
      if (!canvas) { create(); take(video.currentTime); present(NEWEST); }
      schedule();
      if (interpOn() && !video.paused) animation ??= requestAnimationFrame(tick);
    } catch (error) { fail(error); }
  }
  // A seek or a pause: the frame on screen is taken anew and shown as it is.
  function still() {
    if (!canvas || blocked) return;
    try {
      if (frames) Object.assign(frames, { count: 0, matched: false, matchedOld: false, hasField: false, olderTime: null, prevTime: null, currTime: null });
      resetClock(); take(video.currentTime); present(NEWEST); lastPhase = NEWEST;
    } catch (error) { fail(error); }
  }

  function select(value) {
    if (!Object.hasOwn(UPSCALE, value)) return;
    localStorage.setItem('playerSdUpscale', value); changed();
  }
  function setEnabled(on) {
    if (on === enabled()) return;
    if (on) {
      const current = anime4k?.mode?.() || 'off';
      if (current !== 'off') { localStorage.setItem(ASIDE_KEY, current); anime4k.select('off'); }
      localStorage.setItem('playerSnapdragon', 'true');
      // Turned on for the first time: GSR and frame interpolation, as before this was a choice.
      if (localStorage.getItem('playerSdUpscale') == null) localStorage.setItem('playerSdUpscale', 'gsr');
      if (localStorage.getItem('playerSdInterp') == null) localStorage.setItem('playerSdInterp', 'true');
      changed();
    } else {
      localStorage.setItem('playerSnapdragon', 'false'); changed();
      const aside = localStorage.getItem(ASIDE_KEY); localStorage.removeItem(ASIDE_KEY);
      if (aside) anime4k?.select?.(aside); else anime4k?.syncUI?.();
    }
  }
  function setInterp(on) { localStorage.setItem('playerSdInterp', String(Boolean(on))); changed(); }
  function changed() { release(); blocked = false; message = ''; syncUI(); refresh(); window.LilacCleanup?.syncUI?.(); }
  function frame() {
    if (!canvas || blocked || mode() === 'off' || !frames?.count) return null;
    try { return present(phase(performance.now())) ? canvas : null; } catch (error) { fail(error); return null; }
  }

  // The switch is in 설정 > 재생. In the player's settings sheet, a section of its own takes Anime4K's place while it
  // is on (each of the two is hidden while the other is in use).
  function buildUI() {
    const playback = document.querySelector('[data-settings-pane="playback"]');
    if (playback) {
      const label = document.createElement('label'); label.className = 'setting-switch';
      label.innerHTML = `<span><b>Snapdragon GSR 사용</b><small>이 기기는 Snapdragon${chip ? ` (${chip})` : ''}이에요. 켜면 영상 화질 향상에 Anime4K 대신 Adreno GPU에 맞춘 Qualcomm Snapdragon GSR 업스케일과 프레임 보간을 씁니다. 끄면 기존 Anime4K를 씁니다. 세부 설정은 재생 중 플레이어 설정에서 바꿀 수 있어요.</small></span><input id="psSdEnable" type="checkbox">`;
      playback.append(label);
      label.querySelector('#psSdEnable').addEventListener('change', event => setEnabled(event.target.checked));
    }
    const anime4kSection = document.querySelector('#psAnime4kModes')?.closest('.ps-section');
    if (!anime4kSection) return;
    const section = document.createElement('section'); section.className = 'ps-section hidden';
    anime4kSection.before(section);
    section.innerHTML = `<p class="ps-group">Snapdragon GSR</p>
      <div id="psSdModes" class="ps-chips">${Object.entries(UPSCALE).map(([key, label]) => `<button type="button" data-sd-upscale="${key}">${label}</button>`).join('')}</div>
      <label class="ps-switch"><span><b>프레임 보간</b><small>24fps 애니 사이에 중간 프레임을 만들어 60fps로 부드럽게 보여줍니다</small></span><input id="psSdInterp" type="checkbox"></label>
      <small class="ps-note">이 기기는 Snapdragon${chip ? ` (${chip})` : ''}이라 Anime4K 대신 Adreno GPU에 맞춘 Qualcomm Snapdragon GSR로 확대하고, GPU 움직임 추정으로 프레임을 보간합니다. 보간된 화면은 한 프레임(약 0.04초) 늦게 나옵니다. 끊기거나 발열이 심하면 끄세요.</small>
      <small id="psSdStatus" class="ps-note" role="status" aria-live="polite"></small>`;
    section.querySelectorAll('[data-sd-upscale]').forEach(button => button.addEventListener('click', () => select(button.dataset.sdUpscale)));
    section.querySelector('#psSdInterp').addEventListener('change', event => setInterp(event.target.checked));
  }

  function init(options) {
    video = document.querySelector('#video'); stage = document.querySelector('#videoStage');
    getAspect = options.getAspect; notify = options.notify;
    buildUI();
    for (const event of ['loadeddata', 'playing', 'resize']) video.addEventListener(event, refresh);
    video.addEventListener('seeked', () => { still(); refresh(); });
    video.addEventListener('pause', () => { if (videoCallback != null) { try { video.cancelVideoFrameCallback(videoCallback); } catch { /* gone */ } videoCallback = null; } still(); });
    video.addEventListener('ended', still);
    video.addEventListener('emptied', () => { release(); blocked = false; message = ''; syncUI(); });
    new ResizeObserver(layout).observe(stage);
    new MutationObserver(() => { if (visible()) refresh(); else release(); }).observe(document.body, { attributes: true, attributeFilter: ['class'] });
    window.addEventListener('pagehide', release);
    syncUI(); refresh();
  }
  const running = () => Boolean(canvas) && !blocked;
  const reset = () => { if (!canvas) return; release(); refresh(); };
  // The front player.js and video-cleanup.js talk to: each call goes to whichever is on. Both are started (each keeps
  // itself idle while it is off: this through enabled(), Anime4K through its mode put aside as 'off').
  window.LilacAnime4K = {
    init(options) { init(options); anime4k?.init?.(options); },
    select(value) { if (enabled()) select(value); else anime4k?.select?.(value); },
    mode() { return enabled() ? mode() : anime4k?.mode?.() || 'off'; },
    frame() { return enabled() ? frame() : anime4k?.frame?.() || null; },
    layout() { layout(); anime4k?.layout?.(); },
    syncUI() { syncUI(); anime4k?.syncUI?.(); },
    running() { return enabled() ? running() : Boolean(anime4k?.running?.()); },
    reset() { if (enabled()) reset(); else anime4k?.reset?.(); },
    snapdragon: true
  };
})();
