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
  const dedupPref = () => localStorage.getItem('playerSdDedup') === 'true';
  const dedupOn = () => interpOn() && dedupPref();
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
in vec2 p; uniform float flipY; out highp vec2 uv;
void main() { vec2 q = p * 0.5 + 0.5; uv = vec2(q.x, flipY > 0.5 ? 1.0 - q.y : q.y); gl_Position = vec4(p, 0.0, 1.0); }`;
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
float G(ivec2 c, ivec2 maxC) { return texelFetch(ps0, clamp(c, ivec2(0), maxC), 0).g; }
vec4 gather4(ivec2 b, ivec2 maxC) { return vec4(G(b + ivec2(0, 1), maxC), G(b + ivec2(1, 1), maxC), G(b + ivec2(1, 0), maxC), G(b, maxC)); }
float fastLanczos2(float x) { float wA = x - 4.0; float wB = x * wA - wA; wA *= wA; return wB * wA; }
vec2 weightY(float dx, float dy, float c, float stdv) {
  float x = ((dx * dx) + (dy * dy)) * 0.55 + clamp(abs(c) * stdv, 0.0, 1.0);
  float w = fastLanczos2(x); return vec2(w, w * c);
}
void main() {
  vec4 color; color.xyz = textureLod(ps0, uv, 0.0).xyz;
  ivec2 maxC = ivec2(ViewportInfo.zw) - 1;
  highp vec2 imgCoord = uv * ViewportInfo.zw + vec2(-0.5, 0.5);
  highp vec2 imgCoordPixel = floor(imgCoord);
  ivec2 b = ivec2(imgCoordPixel) - 1;
  vec2 pl = imgCoord - imgCoordPixel;
  vec4 left = gather4(b, maxC);
  float edgeVote = abs(left.z - left.y) + abs(color.g - left.y) + abs(color.g - left.z);
  if (edgeVote > EdgeThreshold) {
    vec4 right = gather4(b + ivec2(2, 0), maxC);
    vec4 upDown;
    upDown.xy = gather4(b + ivec2(1, -1), maxC).wz;
    upDown.zw = gather4(b + ivec2(1, 1), maxC).yx;
    float mean = (left.y + left.z + right.x + right.w) * 0.25;
    left -= vec4(mean); right -= vec4(mean); upDown -= vec4(mean);
    color.w = color.g - mean;
    float sum = abs(left.x) + abs(left.y) + abs(left.z) + abs(left.w) + abs(right.x) + abs(right.y) + abs(right.z) + abs(right.w)
      + abs(upDown.x) + abs(upDown.y) + abs(upDown.z) + abs(upDown.w);
    float stdv = 2.181818 / max(sum, 1e-4);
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
precision mediump float; uniform sampler2D src; uniform highp vec2 srcTexel; uniform bool rgb; out vec4 o;
float L(highp vec2 at) { vec4 c = texture(src, at); return rgb ? dot(c.rgb, vec3(0.299, 0.587, 0.114)) : c.r; }
void main() {
  highp vec2 center = gl_FragCoord.xy * 4.0 * srcTexel;
  o = vec4(0.25 * (L(center + vec2(-1.0, -1.0) * srcTexel) + L(center + vec2(1.0, -1.0) * srcTexel)
    + L(center + vec2(-1.0, 1.0) * srcTexel) + L(center + vec2(1.0, 1.0) * srcTexel)), 0.0, 0.0, 1.0);
}`;
  // Luma at half the size (a 2×2 box: one bilinear tap between four pixels). The pyramid: frame → 1/2 → 1/4 (this
  // again) → 1/16 (DOWN).
  const DOWN2 = `#version 300 es
precision mediump float; uniform sampler2D src; uniform highp vec2 srcTexel; uniform bool rgb; out vec4 o;
void main() { vec4 c = texture(src, gl_FragCoord.xy * 2.0 * srcTexel); o = vec4(rgb ? dot(c.rgb, vec3(0.299, 0.587, 0.114)) : c.r, 0.0, 0.0, 1.0); }`;
  // 4×4 tile diff summary on 1/16 luma (prev keyframe vs incoming frame) to detect repeated anime frames (12fps/8fps).
  // R = scaled tile mean diff (×4), G = scaled tile max diff (×2) so localized changes (mouths, blinks) are preserved.
  const DIFF_REDUCE = `#version 300 es
precision mediump float;
uniform sampler2D prevL; uniform sampler2D currL; out vec4 o;
void main() {
  highp vec2 tile = floor(gl_FragCoord.xy) * 0.25;
  float sum = 0.0, mx = 0.0;
  for (int y = 0; y < 6; y++) for (int x = 0; x < 6; x++) {
    highp vec2 uv = tile + (vec2(float(x), float(y)) + 0.5) * (0.25 / 6.0);
    float d = abs(texture(currL, uv).r - texture(prevL, uv).r);
    sum += d; mx = max(mx, d);
  }
  o = vec4(clamp(sum * (4.0 / 36.0), 0.0, 1.0), clamp(mx * 2.0, 0.0, 1.0), 0.0, 1.0);
}`;
  // Motion search (FP16 ALU on Adreno, hardware CLAMP_TO_EDGE via texture(), cached curr patch, static-block early exit).
  // Offsets d are where the previous frame's content is: curr(p) ≈ prev(p + d).
  const SEARCH_COMMON = `#version 300 es
precision mediump float; precision highp int;
uniform sampler2D prevL; uniform sampler2D currL; uniform highp vec2 invSize; out vec4 o;`;
  // At 1/16 scale (one cell per 16×16 pixels): 2-step hierarchical search (stride 2 over ±4, then ±1 around best) plus
  // the temporal vector. Static cells exit immediately after testing (0, 0).
  const SEARCH_COARSE = `${SEARCH_COMMON}
uniform sampler2D temporal; uniform ivec2 tempMax; uniform bool useTemporal;
float sad(highp vec2 p0, vec2 d, float c[9]) {
  float s = 0.0; int k = 0;
  for (int y = -1; y <= 1; y++) for (int x = -1; x <= 1; x++) {
    s += abs(c[k++] - texture(prevL, p0 + (d + vec2(float(x), float(y))) * invSize).r);
  }
  return s * (1.0 / 9.0);
}
float cost(highp vec2 p0, vec2 d, float c[9]) { return sad(p0, d, c) + 0.0015 * (abs(d.x) + abs(d.y)); }
void main() {
  highp vec2 p0 = gl_FragCoord.xy * invSize;
  float c[9]; int k = 0;
  for (int y = -1; y <= 1; y++) for (int x = -1; x <= 1; x++) c[k++] = texture(currL, p0 + vec2(float(x), float(y)) * invSize).r;
  float s0 = sad(p0, vec2(0.0), c);
  if (s0 < 0.006) { o = vec4(0.0, 0.0, s0, 1.0); return; }
  vec2 bv = vec2(0.0); float best = s0;
  for (int dy = -4; dy <= 4; dy += 2) for (int dx = -4; dx <= 4; dx += 2) {
    if (dx == 0 && dy == 0) continue;
    vec2 d = vec2(float(dx), float(dy)); float s = cost(p0, d, c);
    if (s < best) { best = s; bv = d; }
  }
  if (useTemporal) {
    vec2 tv = floor(texelFetch(temporal, clamp(ivec2(gl_FragCoord.xy) * 2, ivec2(0), tempMax), 0).xy * (1.0 / 16.0) + 0.5);
    if (abs(tv.x) + abs(tv.y) > 0.5) { float s = cost(p0, tv, c); if (s < best) { best = s; bv = tv; } }
  }
  vec2 center = bv;
  for (int dy = -1; dy <= 1; dy++) for (int dx = -1; dx <= 1; dx++) {
    if (dx == 0 && dy == 0) continue;
    vec2 d = center + vec2(float(dx), float(dy)); float s = cost(p0, d, c);
    if (s < best) { best = s; bv = d; }
  }
  o = vec4(bv, best, 1.0);
}`;
  // Per 8×8 block (2×2 at 1/4 scale, matched over an 8-tap checkerboard in its 4×4 neighbourhood): static blocks exit
  // early, deduplicated coarse/temporal candidates, then ±2 cross and ±1 8-neighbour refinement.
  const SEARCH_FINE = `${SEARCH_COMMON}
uniform sampler2D coarse; uniform ivec2 coarseMax; uniform sampler2D temporal; uniform ivec2 tempMax; uniform bool useTemporal;
const vec2 OFF8[8] = vec2[8](
  vec2(0.0, 0.0), vec2(2.0, 0.0), vec2(1.0, 1.0), vec2(3.0, 1.0),
  vec2(0.0, 2.0), vec2(2.0, 2.0), vec2(1.0, 3.0), vec2(3.0, 3.0)
);
float diff(highp vec2 q0, vec2 d, float c[8]) {
  float s = 0.0;
  for (int i = 0; i < 8; i++) s += abs(c[i] - texture(prevL, q0 + (d + OFF8[i]) * invSize).r);
  return s * 0.125;
}
vec2 V(ivec2 c) { return texelFetch(coarse, clamp(c, ivec2(0), coarseMax), 0).xy * 4.0; }
void main() {
  ivec2 b = ivec2(gl_FragCoord.xy), cell = b / 2;
  highp vec2 q0 = (vec2(b) * 2.0 - 0.5) * invSize;
  float c[8];
  for (int i = 0; i < 8; i++) c[i] = texture(currL, q0 + OFF8[i] * invSize).r;
  float d0 = diff(q0, vec2(0.0), c);
  if (d0 < 0.005) { o = vec4(0.0, 0.0, d0, 1.0); return; }
  vec2 cand[6];
  cand[0] = V(cell); cand[1] = V(cell + ivec2(1, 0)); cand[2] = V(cell - ivec2(1, 0));
  cand[3] = V(cell + ivec2(0, 1)); cand[4] = V(cell - ivec2(0, 1));
  cand[5] = useTemporal ? floor(texelFetch(temporal, clamp(b, ivec2(0), tempMax), 0).xy * 0.25 + 0.5) : vec2(0.0);
  vec2 bv = vec2(0.0), prevC = vec2(0.0); float bestDiff = d0, best = d0;
  for (int i = 0; i < 6; i++) {
    vec2 d = cand[i];
    if (abs(d.x) + abs(d.y) < 0.5) continue;
    if (i > 0 && (abs(d.x - cand[0].x) + abs(d.y - cand[0].y) < 0.5 || abs(d.x - prevC.x) + abs(d.y - prevC.y) < 0.5)) continue;
    prevC = d;
    float df = diff(q0, d, c), s = df + 0.001 * (abs(d.x) + abs(d.y));
    if (s < best) { best = s; bestDiff = df; bv = d; }
  }
  vec2 c2 = bv;
  for (int i = 0; i < 4; i++) {
    vec2 d = c2 + (i == 0 ? vec2(-2.0, 0.0) : i == 1 ? vec2(2.0, 0.0) : i == 2 ? vec2(0.0, -2.0) : vec2(0.0, 2.0));
    float df = diff(q0, d, c), s = df + 0.001 * (abs(d.x) + abs(d.y));
    if (s < best) { best = s; bestDiff = df; bv = d; }
  }
  vec2 c1 = bv;
  for (int dy = -1; dy <= 1; dy++) for (int dx = -1; dx <= 1; dx++) {
    if (dx == 0 && dy == 0) continue;
    vec2 d = c1 + vec2(float(dx), float(dy));
    float df = diff(q0, d, c), s = df + 0.001 * (abs(d.x) + abs(d.y));
    if (s < best) { best = s; bestDiff = df; bv = d; }
  }
  o = vec4(bv * 4.0, bestDiff, 1.0);
}`;
  // At 1/2 scale (4×4 block, 8-tap checkerboard): static/exact blocks exit early; otherwise 4-way cross search whose
  // costs feed the equiangular sub-pixel fit directly (zero redundant fetches when center wins, 3 extra if shifted).
  const SEARCH_REFINE = `${SEARCH_COMMON}
uniform sampler2D field;
const vec2 OFF8[8] = vec2[8](
  vec2(0.0, 0.0), vec2(2.0, 0.0), vec2(1.0, 1.0), vec2(3.0, 1.0),
  vec2(0.0, 2.0), vec2(2.0, 2.0), vec2(1.0, 3.0), vec2(3.0, 3.0)
);
float diff(highp vec2 h0, vec2 d, float c[8]) {
  float s = 0.0;
  for (int i = 0; i < 8; i++) s += abs(c[i] - texture(prevL, h0 + (d + OFF8[i]) * invSize).r);
  return s * 0.125;
}
float vertex(float a, float b, float c) { float m = max(a, c) - b; return m > 0.0005 ? clamp(0.5 * (a - c) / m, -0.5, 0.5) : 0.0; }
void main() {
  ivec2 b = ivec2(gl_FragCoord.xy);
  highp vec2 h0 = (vec2(b) * 4.0 + 0.5) * invSize;
  vec2 center = floor(texelFetch(field, b, 0).xy * 0.5 + 0.5);
  float c[8];
  for (int i = 0; i < 8; i++) c[i] = texture(currL, h0 + OFF8[i] * invSize).r;
  float d0 = diff(h0, center, c);
  if (d0 < 0.004) { o = vec4(center * 2.0, d0, 1.0); return; }
  float dL = diff(h0, center + vec2(-1.0, 0.0), c);
  float dR = diff(h0, center + vec2(1.0, 0.0), c);
  float dU = diff(h0, center + vec2(0.0, -1.0), c);
  float dD = diff(h0, center + vec2(0.0, 1.0), c);
  int win = 0; float best = d0;
  if (dL + 0.0005 < best) { best = dL + 0.0005; win = 1; }
  if (dR + 0.0005 < best) { best = dR + 0.0005; win = 2; }
  if (dU + 0.0005 < best) { best = dU + 0.0005; win = 3; }
  if (dD + 0.0005 < best) { best = dD + 0.0005; win = 4; }
  vec2 bv = center; float here = d0, cL = dL, cR = dR, cU = dU, cD = dD;
  if (win == 1) {
    bv = center + vec2(-1.0, 0.0); here = dL; cR = d0;
    cL = diff(h0, bv + vec2(-1.0, 0.0), c); cU = diff(h0, bv + vec2(0.0, -1.0), c); cD = diff(h0, bv + vec2(0.0, 1.0), c);
  } else if (win == 2) {
    bv = center + vec2(1.0, 0.0); here = dR; cL = d0;
    cR = diff(h0, bv + vec2(1.0, 0.0), c); cU = diff(h0, bv + vec2(0.0, -1.0), c); cD = diff(h0, bv + vec2(0.0, 1.0), c);
  } else if (win == 3) {
    bv = center + vec2(0.0, -1.0); here = dU; cD = d0;
    cU = diff(h0, bv + vec2(0.0, -1.0), c); cL = diff(h0, bv + vec2(-1.0, 0.0), c); cR = diff(h0, bv + vec2(1.0, 0.0), c);
  } else if (win == 4) {
    bv = center + vec2(0.0, 1.0); here = dD; cU = d0;
    cD = diff(h0, bv + vec2(0.0, 1.0), c); cL = diff(h0, bv + vec2(-1.0, 0.0), c); cR = diff(h0, bv + vec2(1.0, 0.0), c);
  }
  vec2 sub = here < 0.004 ? vec2(0.0) : vec2(vertex(cL, here, cR), vertex(cU, here, cD));
  o = vec4((bv + sub) * 2.0, here, 1.0);
}`;
  // The 3×3 median of the block vectors (each component): a stray block among its neighbours takes theirs.
  const MEDIAN = `#version 300 es
precision mediump float; precision highp int;
uniform sampler2D raw; uniform ivec2 rawMax; out vec4 o;
float median9(float v[9]) {
  for (int i = 0; i < 5; i++) { int m = i; for (int j = i + 1; j < 9; j++) if (v[j] < v[m]) m = j; float t = v[i]; v[i] = v[m]; v[m] = t; }
  return v[4];
}
void main() {
  ivec2 p = ivec2(gl_FragCoord.xy); float xs[9]; float ys[9]; int k = 0;
  for (int dy = -1; dy <= 1; dy++) for (int dx = -1; dx <= 1; dx++) { vec4 f = texelFetch(raw, clamp(p + ivec2(dx, dy), ivec2(0), rawMax), 0); xs[k] = f.x; ys[k] = f.y; k++; }
  o = vec4(median9(xs), median9(ys), texelFetch(raw, p, 0).z, 1.0);
}`;
  // The frame at phase t between prev (0) and curr (1). Static and coherent-motion regions take a 2-tap fast path;
  // motion boundaries evaluate all four nearest blocks with rational agreement weighting (no exp/sqrt) to prevent halos.
  const INTERP = `#version 300 es
precision mediump float; precision highp int;
uniform sampler2D prevF; uniform sampler2D currF; uniform sampler2D field;
uniform float t; uniform highp vec2 texel; uniform highp vec2 videoDiv8; uniform ivec2 fieldMax;
in highp vec2 uv; out vec4 o;
void main() {
  highp vec2 p = uv * videoDiv8 - 0.5, base = floor(p);
  vec2 w = vec2(p - base);
  ivec2 bi = ivec2(base);
  vec4 f0 = texelFetch(field, clamp(bi, ivec2(0), fieldMax), 0);
  vec4 f1 = texelFetch(field, clamp(bi + ivec2(1, 0), ivec2(0), fieldMax), 0);
  vec4 f2 = texelFetch(field, clamp(bi + ivec2(0, 1), ivec2(0), fieldMax), 0);
  vec4 f3 = texelFetch(field, clamp(bi + ivec2(1, 1), ivec2(0), fieldMax), 0);
  float w0 = (1.0 - w.x) * (1.0 - w.y), w1 = w.x * (1.0 - w.y), w2 = (1.0 - w.x) * w.y, w3 = w.x * w.y;
  float err = w0 * f0.z + w1 * f1.z + w2 * f2.z + w3 * f3.z;
  float side = smoothstep(0.3, 0.7, t), cut = smoothstep(0.06, 0.14, err);
  float mSum = abs(f0.x) + abs(f0.y) + abs(f1.x) + abs(f1.y) + abs(f2.x) + abs(f2.y) + abs(f3.x) + abs(f3.y);
  if (mSum < 0.1) {
    vec3 a = texture(prevF, uv).rgb, b = texture(currF, uv).rgb;
    float d = dot(abs(a - b), vec3(0.35, 0.5, 0.15));
    o = vec4(mix(a, b, mix(t, side, max(smoothstep(0.08, 0.22, d), cut))), 1.0);
    return;
  }
  vec2 vMin = min(min(f0.xy, f1.xy), min(f2.xy, f3.xy));
  vec2 vMax = max(max(f0.xy, f1.xy), max(f2.xy, f3.xy));
  if ((vMax.x - vMin.x) + (vMax.y - vMin.y) < 1.0) {
    highp vec2 motion = -(f0.xy * w0 + f1.xy * w1 + f2.xy * w2 + f3.xy * w3) * texel;
    vec3 a = texture(prevF, uv - t * motion).rgb, b = texture(currF, uv + (1.0 - t) * motion).rgb;
    float d = dot(abs(a - b), vec3(0.35, 0.5, 0.15));
    vec3 warped = mix(a, b, mix(t, side, smoothstep(0.08, 0.22, d)));
    if (cut > 0.001) warped = mix(warped, mix(texture(prevF, uv).rgb, texture(currF, uv).rgb, side), cut);
    o = vec4(warped, 1.0);
    return;
  }
  vec4 fs[4] = vec4[4](f0, f1, f2, f3);
  float ns[4] = float[4](w0, w1, w2, w3);
  vec3 sum = vec3(0.0), bestA = vec3(0.0), bestB = vec3(0.0); float total = 0.0, best = 100.0;
  for (int i = 0; i < 4; i++) {
    highp vec2 motion = -fs[i].xy * texel;
    vec3 a = texture(prevF, uv - t * motion).rgb, b = texture(currF, uv + (1.0 - t) * motion).rgb;
    float d = dot(abs(a - b), vec3(0.35, 0.5, 0.15));
    float weight = (ns[i] + 0.001) / (1.0 + d * d * 400.0);
    sum += weight * mix(a, b, t); total += weight;
    if (d < best) { best = d; bestA = a; bestB = b; }
  }
  vec3 warped = mix(sum / total, mix(bestA, bestB, side), smoothstep(0.08, 0.22, best));
  if (cut > 0.001) warped = mix(warped, mix(texture(prevF, uv).rgb, texture(currF, uv).rgb, side), cut);
  o = vec4(warped, 1.0);
}`;

  // --- State -------------------------------------------------------------------------------------------------------
  let video, stage, getAspect, notify, canvas = null, gl = null, programs = null, quad = null;
  let blocked = false, message = '', revision = 0, sourceKind = 'video', dimensions = null, floatTargets = false;
  // frames: ring of N keyframes (slots[0] oldest .. slots[N-1] newest; N=4 with dedup, 3 without), optional staging &
  // 4×4 diff buffer for duplicate-frame detection, luma pyramid [0]=last keyframe / [1]=incoming, motion targets, mid.
  let frames = null;
  let videoCallback = null, animation = null, lastPhase = -1;
  const MAX_DUP = 2; // skip at most 2 repeated frames (handles 12fps on-2s and 8fps on-3s without stalling long stills)
  const newestPhase = () => (frames ? frames.slots.length - 1 : 2);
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
  const nativeOn = () => Boolean(window.LilacNativePlayer?.active?.()) || document.body.classList.contains('native-player-active');
  const visible = () => document.body.classList.contains('player-mode') && !nativeOn();

  function syncUI() {
    document.querySelectorAll('[data-sd-upscale]').forEach(button => {
      const selected = button.dataset.sdUpscale === upscaleMode();
      button.classList.toggle('selected', selected); button.setAttribute('aria-pressed', String(selected));
    });
    const box = document.querySelector('#psSdInterp'); if (box) box.checked = interpOn();
    const dedup = document.querySelector('#psSdDedup'); if (dedup) dedup.checked = dedupPref();
    document.querySelector('#psSdDedupRow')?.classList.toggle('hidden', !interpOn());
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
  function texture(width, height, internal, format, type, filter, withFbo = true) {
    const tex = gl.createTexture(); gl.bindTexture(gl.TEXTURE_2D, tex);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, filter); gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, filter);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE); gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    if (width) gl.texImage2D(gl.TEXTURE_2D, 0, internal, width, height, 0, format, type, null);
    const fbo = width && withFbo ? gl.createFramebuffer() : null;
    if (fbo) { gl.bindFramebuffer(gl.FRAMEBUFFER, fbo); gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, tex, 0); gl.bindFramebuffer(gl.FRAMEBUFFER, null); }
    return { tex, fbo, width, height };
  }
  // One pass: program, its inputs ({uniform: texture} bound in order), other uniforms, and where it draws.
  function pass(name, inputs, values, target) {
    const { program, uniforms } = programs[name];
    gl.useProgram(program);
    if (uniforms.flipY != null) gl.uniform1f(uniforms.flipY, target ? 0 : 1);
    Object.entries(inputs).forEach(([uniform, tex], unit) => { gl.activeTexture(gl.TEXTURE0 + unit); gl.bindTexture(gl.TEXTURE_2D, tex); gl.uniform1i(uniforms[uniform], unit); });
    for (const [uniform, value] of Object.entries(values)) {
      const at = uniforms[uniform]; if (!at) continue;
      if (typeof value === 'boolean') gl.uniform1i(at, value ? 1 : 0);
      else if (typeof value === 'number') gl.uniform1f(at, value);
      else if (value instanceof Int32Array) gl.uniform2iv(at, value);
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
    if (canvas.width !== bw || canvas.height !== bh) { canvas.width = bw; canvas.height = bh; lastPhase = -1; if (video.paused) present(newestPhase()); }
  }

  function create() {
    canvas = document.createElement('canvas'); canvas.className = 'anime4k-canvas snapdragon-canvas'; canvas.setAttribute('aria-hidden', 'true');
    stage.append(canvas);
    canvas.addEventListener('webglcontextlost', event => { event.preventDefault(); if (event.target === canvas) fail(new Error('WebGL context lost')); });
    gl = canvas.getContext('webgl2', { premultipliedAlpha: false, alpha: false, antialias: false, depth: false, stencil: false, preserveDrawingBuffer: false, powerPreference: 'high-performance' });
    if (!gl) throw new Error('WebGL2 unsupported');
    floatTargets = Boolean(gl.getExtension('EXT_color_buffer_float') || gl.getExtension('EXT_color_buffer_half_float'));
    programs = { blit: compile(BLIT), gsr: compile(GSR) };
    if (floatTargets) Object.assign(programs, { down: compile(DOWN), down2: compile(DOWN2), diff: compile(DIFF_REDUCE), coarse: compile(SEARCH_COARSE), fine: compile(SEARCH_FINE), median: compile(MEDIAN), refine: compile(SEARCH_REFINE), interp: compile(INTERP) });
    quad = gl.createVertexArray(); gl.bindVertexArray(quad);
    const buffer = gl.createBuffer(); gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 1, -1, -1, 1, 1, 1]), gl.STATIC_DRAW);
    gl.enableVertexAttribArray(0); gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0);
    const width = video.videoWidth, height = video.videoHeight, rgba = [gl.RGBA8, gl.RGBA, gl.UNSIGNED_BYTE, gl.LINEAR];
    const qw = Math.max(1, Math.ceil(width / 4)), qh = Math.max(1, Math.ceil(height / 4)), sw = Math.max(1, Math.ceil(qw / 4)), sh = Math.max(1, Math.ceil(qh / 4));
    const hw = Math.max(1, Math.ceil(width / 2)), hh = Math.max(1, Math.ceil(height / 2)), bw = Math.max(1, Math.ceil(width / 8)), bh = Math.max(1, Math.ceil(height / 8));
    const r8 = (w, h) => texture(w, h, gl.R8, gl.RED, gl.UNSIGNED_BYTE, gl.LINEAR);
    const half = (w, h, filter) => texture(w, h, gl.RGBA16F, gl.RGBA, gl.HALF_FLOAT, filter);
    const useDedup = dedupOn() && floatTargets;
    const slotCount = useDedup ? 4 : 3;
    const slots = Array.from({ length: slotCount }, () => ({
      tex: texture(width, height, ...rgba, false),
      field: floatTargets ? half(bw, bh, gl.NEAREST) : null,
      time: null, matched: false,
    }));
    frames = {
      slots, staging: useDedup ? texture(width, height, ...rgba, false) : null,
      diff: useDedup ? texture(4, 4, gl.RGBA8, gl.RGBA, gl.UNSIGNED_BYTE, gl.NEAREST) : null,
      diffBuf: useDedup ? new Uint8Array(64) : null,
      count: 0, dupCount: 0, lastRawTime: null, hasField: false,
      luma: floatTargets ? { h: [r8(hw, hh), r8(hw, hh)], q: [r8(qw, qh), r8(qw, qh)], s: [r8(sw, sh), r8(sw, sh)] } : null,
      coarse: floatTargets ? half(sw, sh, gl.NEAREST) : null, raw: floatTargets ? half(bw, bh, gl.NEAREST) : null, smooth: floatTargets ? half(bw, bh, gl.NEAREST) : null,
      mid: upscaleMode() !== 'off' ? texture(width, height, ...rgba) : null,
      coarseMax: new Int32Array([sw - 1, sh - 1]), fieldMax: new Int32Array([bw - 1, bh - 1]),
      invS: [1 / sw, 1 / sh], invQ: [1 / qw, 1 / qh], invH: [1 / hw, 1 / hh],
      texel: [1 / width, 1 / height], videoDiv8: [width / 8, height / 8],
    };
    const cleaned = wantedSource() === 'cleanup' ? window.LilacCleanup.source() : null;
    sourceKind = cleaned ? 'cleanup' : 'video';
    dimensions = `${width}:${height}`;
    layout();
  }

  function upload(targetTex, source, sw, sh) {
    gl.bindTexture(gl.TEXTURE_2D, targetTex.tex);
    if (sw === targetTex.width && sh === targetTex.height) {
      gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, gl.RGBA, gl.UNSIGNED_BYTE, source);
    } else {
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, gl.RGBA, gl.UNSIGNED_BYTE, source);
      targetTex.width = sw; targetTex.height = sh;
    }
  }
  function isDuplicate(prevS, currS) {
    pass('diff', { prevL: prevS.tex, currL: currS.tex }, {}, frames.diff);
    gl.readPixels(0, 0, 4, 4, gl.RGBA, gl.UNSIGNED_BYTE, frames.diffBuf);
    let sumR = 0, maxG = 0;
    for (let i = 0; i < 64; i += 4) { sumR += frames.diffBuf[i]; if (frames.diffBuf[i + 1] > maxG) maxG = frames.diffBuf[i + 1]; }
    // R is mean*4 (uint8 1 ≈ 0.00098), G is max*2 (uint8 1 ≈ 0.00196): skips 2-comma repeats while keeping small lip/eye motion.
    return (sumR / 16) < 4.1 && maxG < 15.3;
  }

  // A new video frame: builds its luma pyramid; with anime dedup on, skips repeated frames (12fps/8fps) without running
  // motion search; otherwise commits it into the keyframe ring and computes motion from the previous keyframe.
  function take(mediaTime, force = false) {
    if (!force && frames.lastRawTime != null && mediaTime === frames.lastRawTime) return;
    const source = sourceKind === 'cleanup' ? (window.LilacCleanup.render(), window.LilacCleanup.source()) : video;
    const sw = source.videoWidth || source.width, sh = source.videoHeight || source.height;
    if (!sw || !sh) return;
    const rawGap = frames.lastRawTime == null ? Infinity : mediaTime - frames.lastRawTime;
    frames.lastRawTime = mediaTime;
    if (rawGap > 0 && rawGap < 0.25) {
      clock.gaps.push(rawGap); if (clock.gaps.length > 9) clock.gaps.shift();
      clock.frame = [...clock.gaps].sort((x, y) => x - y)[clock.gaps.length >> 1];
    }
    const { slots } = frames;
    const useDedup = Boolean(frames.staging);
    const dest = useDedup ? frames.staging : slots[0].tex;
    upload(dest, source, sw, sh);
    if (!interpOn() || !floatTargets) {
      const oldest = slots.shift();
      if (useDedup) { frames.staging = oldest.tex; oldest.tex = dest; }
      oldest.time = mediaTime; oldest.matched = false;
      slots.push(oldest);
      frames.count = Math.min(frames.count + 1, slots.length);
      frames.hasField = false;
      return;
    }
    const { h, q, s } = frames.luma;
    // [0] holds the latest committed keyframe's luma; [1] receives the incoming frame's luma.
    pass('down2', { src: dest.tex }, { srcTexel: frames.texel, rgb: true }, h[1]);
    pass('down2', { src: h[1].tex }, { srcTexel: frames.invH, rgb: false }, q[1]);
    pass('down', { src: q[1].tex }, { srcTexel: frames.invQ, rgb: false }, s[1]);
    if (useDedup && !force && frames.count >= 1 && frames.dupCount < MAX_DUP && rawGap > 0 && rawGap < 0.12 && isDuplicate(s[0], s[1])) {
      frames.dupCount++;
      return;
    }
    frames.dupCount = 0;
    const prevSlot = slots[slots.length - 1];
    const currSlot = slots.shift();
    if (useDedup) { frames.staging = currSlot.tex; currSlot.tex = dest; }
    currSlot.time = mediaTime; currSlot.matched = false;
    slots.push(currSlot);
    frames.count = Math.min(frames.count + 1, slots.length);
    const gap = prevSlot.time == null ? Infinity : currSlot.time - prevSlot.time;
    const maxGap = useDedup ? 0.30 : 0.25;
    if (frames.count >= 2 && gap > 0 && gap < maxGap) {
      const useTemporal = frames.hasField;
      pass('coarse', { prevL: s[0].tex, currL: s[1].tex, temporal: prevSlot.field.tex }, { invSize: frames.invS, tempMax: frames.fieldMax, useTemporal }, frames.coarse);
      pass('fine', { prevL: q[0].tex, currL: q[1].tex, coarse: frames.coarse.tex, temporal: prevSlot.field.tex }, { invSize: frames.invQ, coarseMax: frames.coarseMax, tempMax: frames.fieldMax, useTemporal }, frames.raw);
      pass('median', { raw: frames.raw.tex }, { rawMax: frames.fieldMax }, frames.smooth);
      pass('refine', { prevL: h[0].tex, currL: h[1].tex, field: frames.smooth.tex }, { invSize: frames.invH }, currSlot.field);
      currSlot.matched = true; frames.hasField = true;
    } else frames.hasField = false;
    h.reverse(); q.reverse(); s.reverse(); // [0] is now this committed keyframe
  }

  // Draws the picture at phase s (0..N-1 across frames.slots; newestPhase() is the newest keyframe itself).
  function present(s) {
    if (!frames || frames.count === 0) return false;
    const { slots } = frames, last = slots.length - 1;
    let source = slots[last].tex;
    const up = upscaleMode(), enlarge = up !== 'off' && canvas.width > video.videoWidth;
    if (s < last && frames.count >= 2) {
      const idx = Math.max(slots.length - frames.count, Math.min(last - 1, Math.floor(s)));
      const t = Math.max(0, Math.min(1, s - idx));
      const a = slots[idx], b = slots[idx + 1];
      if (t > 0.01 && t < 0.99 && b.matched) {
        const inputs = { prevF: a.tex.tex, currF: b.tex.tex, field: b.field.tex };
        const values = { t, texel: frames.texel, videoDiv8: frames.videoDiv8, fieldMax: frames.fieldMax };
        if (!enlarge) { pass('interp', inputs, values, null); return shown(up); }
        pass('interp', inputs, values, frames.mid);
        source = frames.mid;
      } else if (interpOn()) source = t < 0.5 ? a.tex : b.tex;
    }
    if (enlarge) {
      const { sharpness, threshold } = SHARPNESS[up];
      pass('gsr', { ps0: source.tex }, { ViewportInfo: [frames.texel[0], frames.texel[1], video.videoWidth, video.videoHeight], EdgeSharpness: sharpness, EdgeThreshold: threshold }, null);
    } else pass('blit', { src: source.tex }, {}, null);
    return shown(up);
  }
  function shown(up) {
    if (gl.isContextLost()) throw new Error('Unable to render frame');
    stage.classList.add('anime4k-active');
    const parts = [up !== 'off' ? (canvas.width > video.videoWidth ? `${UPSCALE[up]} ${canvas.width} × ${canvas.height}` : '업스케일 (화면이 영상보다 작아 원본 크기)') : null,
      interpOn() ? (floatTargets ? (dedupOn() ? '프레임 보간 켜짐 (애니 끊김 보정 · 최대 60fps)' : '프레임 보간 켜짐 (최대 60fps)') : '프레임 보간은 이 GPU에서 쓸 수 없음') : null].filter(Boolean);
    const status = `Snapdragon${chip ? ` (${chip})` : ''} · ${parts.join(' · ')}`;
    if (message !== status) { message = status; syncUI(); }
    return true;
  }

  // The phase now: the media time behind the clock (1 frame + LAG normally; 2 frames + LAG with anime dedup so 12fps
  // intervals always have their next keyframe ready), placed among the committed keyframes.
  function phase(now) {
    const last = newestPhase();
    if (!interpOn() || video.paused || clock.offset == null || !(frames?.count >= 2)) return last;
    const { slots } = frames, first = slots.length - frames.count;
    const delay = (frames.staging ? 2 : 1) * clock.frame + LAG;
    const target = now / 1000 * clock.rate + clock.offset - delay;
    if (target >= slots[last].time) return last;
    for (let i = last - 1; i >= first; i--) {
      if (target >= slots[i].time) {
        const span = slots[i + 1].time - slots[i].time;
        return span > 0 ? i + (target - slots[i].time) / span : i + 1;
      }
    }
    return first;
  }
  function onFrame(now, metadata) {
    videoCallback = null;
    try {
      if (!canvas) return;
      if (dimensions !== `${video.videoWidth}:${video.videoHeight}`) { release(); refresh(); return; }
      const mediaTime = metadata?.mediaTime ?? video.currentTime;
      tune(mediaTime, metadata?.expectedDisplayTime ?? now); take(mediaTime);
      // With 보간 the display loop (tick) shows it when the clock comes to it.
      if (!interpOn()) present(newestPhase());
      else { lastPhase = -1; animation ??= requestAnimationFrame(tick); }
      schedule();
    } catch (error) { fail(error); }
  }
  function tick(now) {
    animation = null;
    if (!canvas || blocked) return;
    try {
      const due = accrue(now), t = phase(now), last = newestPhase();
      if (Math.abs(t - lastPhase) > 0.004 && (due || t >= last)) { present(t); lastPhase = t; spend(now); }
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
      if (!canvas) { create(); take(video.currentTime, true); present(newestPhase()); }
      schedule();
      if (interpOn() && !video.paused) animation ??= requestAnimationFrame(tick);
    } catch (error) { fail(error); }
  }
  // A seek or a pause: the frame on screen is taken anew and shown as it is.
  function still() {
    if (!canvas || blocked || !visible()) return;
    try {
      if (frames) {
        frames.count = 0; frames.dupCount = 0; frames.lastRawTime = null; frames.hasField = false;
        for (const slot of frames.slots) { slot.time = null; slot.matched = false; }
      }
      resetClock(); take(video.currentTime, true); present(newestPhase()); lastPhase = newestPhase();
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
      // Turned on for the first time: GSR upscale on, frame interpolation off by default.
      if (localStorage.getItem('playerSdUpscale') == null) localStorage.setItem('playerSdUpscale', 'gsr');
      if (localStorage.getItem('playerSdInterp') == null) localStorage.setItem('playerSdInterp', 'false');
      changed();
    } else {
      localStorage.setItem('playerSnapdragon', 'false'); changed();
      const aside = localStorage.getItem(ASIDE_KEY); localStorage.removeItem(ASIDE_KEY);
      if (aside) anime4k?.select?.(aside); else anime4k?.syncUI?.();
    }
  }
  function setInterp(on) { localStorage.setItem('playerSdInterp', String(Boolean(on))); changed(); }
  function setDedup(on) { localStorage.setItem('playerSdDedup', String(Boolean(on))); changed(); }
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
      <label id="psSdDedupRow" class="ps-switch hidden"><span><b>애니 끊김 보정</b><small>같은 그림이 반복되는 장면(12fps 작화)도 뚝뚝 끊기지 않게 부드럽게 이어줍니다. 화면이 약 0.1초 늦게 나올 수 있어요.</small></span><input id="psSdDedup" type="checkbox"></label>
      <small class="ps-note">이 기기는 Snapdragon${chip ? ` (${chip})` : ''}이라 Anime4K 대신 Adreno GPU에 맞춘 Qualcomm Snapdragon GSR로 확대하고, GPU 움직임 추정으로 프레임을 보간합니다. 보간된 화면은 한 프레임(약 0.04초) 늦게 나옵니다. 끊기거나 발열이 심하면 끄세요.</small>
      <small id="psSdStatus" class="ps-note" role="status" aria-live="polite"></small>`;
    section.querySelectorAll('[data-sd-upscale]').forEach(button => button.addEventListener('click', () => select(button.dataset.sdUpscale)));
    section.querySelector('#psSdInterp').addEventListener('change', event => setInterp(event.target.checked));
    section.querySelector('#psSdDedup').addEventListener('change', event => setDedup(event.target.checked));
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
