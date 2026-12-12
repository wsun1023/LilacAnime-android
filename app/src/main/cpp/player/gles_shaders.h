#pragma once

namespace lilac {
namespace shaders {

// Fullscreen quad vertex shader (standard GL orientation: uv=(0,0) bottom-left, (1,1) top-right).
constexpr const char* kVsQuad300 = R"(#version 300 es
layout(location = 0) in vec2 aPos;
out highp vec2 uv;
void main() {
    uv = aPos * 0.5 + 0.5;
    gl_Position = vec4(aPos, 0.0, 1.0);
}
)";

// OES video texture vertex shader (applies SurfaceTexture uStMatrix so output is right-side-up in GL space).
constexpr const char* kVsOes300 = R"(#version 300 es
layout(location = 0) in vec2 aPos;
layout(location = 1) in vec2 aTex;
uniform mat4 uStMatrix;
out highp vec2 uv;
void main() {
    uv = (uStMatrix * vec4(aTex, 0.0, 1.0)).xy;
    gl_Position = vec4(aPos, 0.0, 1.0);
}
)";

constexpr const char* kFsOes300 = R"(#version 300 es
#extension GL_OES_EGL_image_external_essl3 : require
precision mediump float;
uniform samplerExternalOES uVideoTex;
in highp vec2 uv;
out vec4 o;
void main() {
    o = vec4(texture(uVideoTex, uv).rgb, 1.0);
}
)";

constexpr const char* kVsOes100 = R"(#version 100
attribute vec2 aPos;
attribute vec2 aTex;
uniform mat4 uStMatrix;
varying vec2 uv;
void main() {
    uv = (uStMatrix * vec4(aTex, 0.0, 1.0)).xy;
    gl_Position = vec4(aPos, 0.0, 1.0);
}
)";

constexpr const char* kFsOes100 = R"(#version 100
#extension GL_OES_EGL_image_external : require
precision mediump float;
uniform samplerExternalOES uVideoTex;
varying vec2 uv;
void main() {
    gl_FragColor = vec4(texture2D(uVideoTex, uv).rgb, 1.0);
}
)";

constexpr const char* kFsBlit300 = R"(#version 300 es
precision mediump float;
uniform sampler2D src;
in highp vec2 uv;
out vec4 o;
void main() {
    o = vec4(texture(src, uv).rgb, 1.0);
}
)";

// 4-tap bilinear box downsampler (16-texel area average) to prevent moire/aliasing
// when shrinking 1080p anime lineart/patterns to 384p/540p for on-device AI inference.
constexpr const char* kFsDownBox300 = R"(#version 300 es
precision mediump float;
uniform sampler2D src;
uniform highp vec2 uStep;
in highp vec2 uv;
out vec4 o;
void main() {
    vec3 s = texture(src, uv + vec2(-uStep.x, -uStep.y)).rgb
           + texture(src, uv + vec2( uStep.x, -uStep.y)).rgb
           + texture(src, uv + vec2(-uStep.x,  uStep.y)).rgb
           + texture(src, uv + vec2( uStep.x,  uStep.y)).rgb;
    o = vec4(s * 0.25, 1.0);
}
)";

// 2x2 box downsample to R8 luma (single hardware bilinear tap).
constexpr const char* kFsDown2 = R"(#version 300 es
precision mediump float;
uniform sampler2D src;
uniform highp vec2 srcTexel;
uniform int rgb;
out vec4 o;
void main() {
    vec4 c = texture(src, gl_FragCoord.xy * 2.0 * srcTexel);
    o = vec4(rgb != 0 ? dot(c.rgb, vec3(0.299, 0.587, 0.114)) : c.r, 0.0, 0.0, 1.0);
}
)";

// 4x4 box downsample to R8 luma (four hardware bilinear taps).
constexpr const char* kFsDown4 = R"(#version 300 es
precision mediump float;
uniform sampler2D src;
uniform highp vec2 srcTexel;
out vec4 o;
void main() {
    highp vec2 center = gl_FragCoord.xy * 4.0 * srcTexel;
    float s = texture(src, center + vec2(-1.0, -1.0) * srcTexel).r
            + texture(src, center + vec2( 1.0, -1.0) * srcTexel).r
            + texture(src, center + vec2(-1.0,  1.0) * srcTexel).r
            + texture(src, center + vec2( 1.0,  1.0) * srcTexel).r;
    o = vec4(0.25 * s, 0.0, 0.0, 1.0);
}
)";

// --- GLES 3.1/3.2 Compute Shaders (Bidirectional dense 4x4 ME + scene-cut & dedup reduction) ---

// Single 4x4 workgroup reducing 1/16 luma diff across 16 tiles (6x6 taps/tile = 576 taps).
// Writes result[0] = overall mean diff, result[1] = max single-tap diff.
constexpr const char* kCsDiffReduce = R"(#version 310 es
layout(local_size_x = 4, local_size_y = 4) in;
precision mediump float;
uniform sampler2D prevL;
uniform sampler2D currL;
layout(std430, binding = 0) writeonly buffer DiffOut {
    float result[2];
};
shared float sMean[16];
shared float sMax[16];
void main() {
    uint tid = gl_LocalInvocationIndex;
    highp vec2 tile = vec2(gl_LocalInvocationID.xy) * 0.25;
    float sum = 0.0;
    float mx = 0.0;
    for (int y = 0; y < 6; y++) {
        for (int x = 0; x < 6; x++) {
            highp vec2 uv = tile + (vec2(float(x), float(y)) + 0.5) * (0.25 / 6.0);
            float d = abs(textureLod(currL, uv, 0.0).r - textureLod(prevL, uv, 0.0).r);
            sum += d;
            mx = max(mx, d);
        }
    }
    sMean[tid] = sum * (1.0 / 36.0);
    sMax[tid] = mx;
    barrier();
    if (tid == 0u) {
        float totalMean = 0.0;
        float totalMax = 0.0;
        for (int i = 0; i < 16; i++) {
            totalMean += sMean[i];
            totalMax = max(totalMax, sMax[i]);
        }
        result[0] = totalMean * (1.0 / 16.0);
        result[1] = totalMax;
    }
}
)";

// 1/16 scale coarse motion search (one cell per 16x16 video pixels).
// Wider +-6 range (+-96px) for fast anime pans + static early exit + GPU scene-cut abort.
constexpr const char* kCsCoarse = R"(#version 310 es
layout(local_size_x = 8, local_size_y = 8) in;
precision mediump float;
precision highp int;
uniform sampler2D prevL;
uniform sampler2D currL;
uniform sampler2D temporal;
uniform highp vec2 invSize;
uniform ivec2 outSize;
uniform ivec2 tempMax;
uniform int useTemporal;
layout(std430, binding = 1) readonly buffer DiffIn {
    float diffRes[2];
};
layout(rgba16f, binding = 0) writeonly uniform mediump image2D outCoarse;

float sad(highp vec2 p0, vec2 d, float c[9]) {
    float s = 0.0;
    int k = 0;
    for (int y = -1; y <= 1; y++) {
        for (int x = -1; x <= 1; x++) {
            s += abs(c[k++] - textureLod(prevL, p0 + (d + vec2(float(x), float(y))) * invSize, 0.0).r);
        }
    }
    return s * (1.0 / 9.0);
}

float cost(highp vec2 p0, vec2 d, float c[9]) {
    return sad(p0, d, c) + 0.0012 * (abs(d.x) + abs(d.y));
}

void main() {
    ivec2 coord = ivec2(gl_GlobalInvocationID.xy);
    if (coord.x >= outSize.x || coord.y >= outSize.y) return;

    if (diffRes[0] > 0.13) {
        imageStore(outCoarse, coord, vec4(0.0, 0.0, 1.0, 1.0));
        return;
    }

    highp vec2 p0 = (vec2(coord) + 0.5) * invSize;
    float c[9];
    int k = 0;
    for (int y = -1; y <= 1; y++) {
        for (int x = -1; x <= 1; x++) {
            c[k++] = textureLod(currL, p0 + vec2(float(x), float(y)) * invSize, 0.0).r;
        }
    }

    float s0 = sad(p0, vec2(0.0), c);
    if (s0 < 0.005) {
        imageStore(outCoarse, coord, vec4(0.0, 0.0, s0, 1.0));
        return;
    }

    vec2 bv = vec2(0.0);
    float best = s0;
    for (int dy = -6; dy <= 6; dy += 2) {
        for (int dx = -6; dx <= 6; dx += 2) {
            if (dx == 0 && dy == 0) continue;
            vec2 d = vec2(float(dx), float(dy));
            float s = cost(p0, d, c);
            if (s < best) { best = s; bv = d; }
        }
    }
    if (useTemporal != 0) {
        vec2 tv = floor(texelFetch(temporal, clamp(coord * 2, ivec2(0), tempMax), 0).xy * (1.0 / 16.0) + 0.5);
        if (abs(tv.x) + abs(tv.y) > 0.5) {
            float s = cost(p0, tv, c);
            if (s < best) { best = s; bv = tv; }
        }
    }
    vec2 center = bv;
    for (int dy = -1; dy <= 1; dy++) {
        for (int dx = -1; dx <= 1; dx++) {
            if (dx == 0 && dy == 0) continue;
            vec2 d = center + vec2(float(dx), float(dy));
            float s = cost(p0, d, c);
            if (s < best) { best = s; bv = d; }
        }
    }
    imageStore(outCoarse, coord, vec4(bv, best, 1.0));
}
)";

// 1/8 scale block motion search with DENSE 4x4 (16-tap) matching from shared-memory currL tile (18x18)
// so thin 1-2px anime black ink lines are never skipped between checkerboard taps.
constexpr const char* kCsFine = R"(#version 310 es
layout(local_size_x = 8, local_size_y = 8) in;
precision mediump float;
precision highp int;
uniform sampler2D prevL;
uniform sampler2D currL;
uniform sampler2D coarse;
uniform sampler2D temporal;
uniform highp vec2 invSize;
uniform ivec2 qMax;
uniform ivec2 outSize;
uniform ivec2 coarseMax;
uniform ivec2 tempMax;
uniform int useTemporal;
layout(std430, binding = 1) readonly buffer DiffIn {
    float diffRes[2];
};
layout(rgba16f, binding = 0) writeonly uniform mediump image2D outRaw;

shared float sCurr[18][18];

float diff16(highp vec2 q0, vec2 d, float c[16]) {
    float s = 0.0;
    int k = 0;
    for (int y = 0; y < 4; y++) {
        for (int x = 0; x < 4; x++) {
            s += abs(c[k++] - textureLod(prevL, q0 + (d + vec2(float(x), float(y))) * invSize, 0.0).r);
        }
    }
    return s * 0.0625;
}

vec2 V(ivec2 c) {
    return texelFetch(coarse, clamp(c, ivec2(0), coarseMax), 0).xy * 4.0;
}

void main() {
    ivec2 tileOrigin = ivec2(gl_WorkGroupID.xy) * 16 - ivec2(1);
    for (int idx = int(gl_LocalInvocationIndex); idx < 324; idx += 64) {
        int sy = idx / 18;
        int sx = idx - sy * 18;
        ivec2 tc = clamp(tileOrigin + ivec2(sx, sy), ivec2(0), qMax);
        sCurr[sy][sx] = texelFetch(currL, tc, 0).r;
    }
    barrier();

    ivec2 b = ivec2(gl_GlobalInvocationID.xy);
    if (b.x >= outSize.x || b.y >= outSize.y) return;

    if (diffRes[0] > 0.13) {
        imageStore(outRaw, b, vec4(0.0, 0.0, 1.0, 1.0));
        return;
    }

    ivec2 locBase = ivec2(gl_LocalInvocationID.xy) * 2;
    float c[16];
    int k = 0;
    for (int y = 0; y < 4; y++) {
        for (int x = 0; x < 4; x++) {
            c[k++] = sCurr[locBase.y + y][locBase.x + x];
        }
    }

    highp vec2 q0 = (vec2(b) * 2.0 - 0.5) * invSize;
    float d0 = diff16(q0, vec2(0.0), c);
    if (d0 < 0.004) {
        imageStore(outRaw, b, vec4(0.0, 0.0, d0, 1.0));
        return;
    }

    ivec2 cell = b / 2;
    vec2 cand[6];
    cand[0] = V(cell);
    cand[1] = V(cell + ivec2(1, 0));
    cand[2] = V(cell - ivec2(1, 0));
    cand[3] = V(cell + ivec2(0, 1));
    cand[4] = V(cell - ivec2(0, 1));
    cand[5] = (useTemporal != 0)
        ? floor(texelFetch(temporal, clamp(b, ivec2(0), tempMax), 0).xy * 0.25 + 0.5)
        : vec2(0.0);

    vec2 bv = vec2(0.0);
    vec2 prevC = vec2(0.0);
    float bestDiff = d0;
    float best = d0;
    for (int i = 0; i < 6; i++) {
        vec2 d = cand[i];
        if (abs(d.x) + abs(d.y) < 0.5) continue;
        if (i > 0 && (abs(d.x - cand[0].x) + abs(d.y - cand[0].y) < 0.5 ||
                      abs(d.x - prevC.x) + abs(d.y - prevC.y) < 0.5)) continue;
        prevC = d;
        float df = diff16(q0, d, c);
        float s = df + 0.0008 * (abs(d.x) + abs(d.y));
        if (s < best) { best = s; bestDiff = df; bv = d; }
    }

    vec2 c2 = bv;
    for (int i = 0; i < 4; i++) {
        vec2 d = c2 + (i == 0 ? vec2(-2.0, 0.0) : i == 1 ? vec2(2.0, 0.0) : i == 2 ? vec2(0.0, -2.0) : vec2(0.0, 2.0));
        float df = diff16(q0, d, c);
        float s = df + 0.0008 * (abs(d.x) + abs(d.y));
        if (s < best) { best = s; bestDiff = df; bv = d; }
    }

    vec2 c1 = bv;
    for (int dy = -1; dy <= 1; dy++) {
        for (int dx = -1; dx <= 1; dx++) {
            if (dx == 0 && dy == 0) continue;
            vec2 d = c1 + vec2(float(dx), float(dy));
            float df = diff16(q0, d, c);
            float s = df + 0.0008 * (abs(d.x) + abs(d.y));
            if (s < best) { best = s; bestDiff = df; bv = d; }
        }
    }

    imageStore(outRaw, b, vec4(bv * 4.0, bestDiff, 1.0));
}
)";

// 3x3 median filter over block motion vectors using shared memory (10x10 tile).
// Used both before and after sub-pixel refine to eliminate stray outlier 8x8 blocks.
constexpr const char* kCsMedian = R"(#version 310 es
layout(local_size_x = 8, local_size_y = 8) in;
precision mediump float;
precision highp int;
uniform sampler2D rawField;
uniform ivec2 rawMax;
layout(rgba16f, binding = 0) writeonly uniform mediump image2D outSmooth;

shared vec2 sVec[10][10];

float median9(float v[9]) {
    for (int i = 0; i < 5; i++) {
        int m = i;
        for (int j = i + 1; j < 9; j++) {
            if (v[j] < v[m]) m = j;
        }
        float t = v[i];
        v[i] = v[m];
        v[m] = t;
    }
    return v[4];
}

void main() {
    ivec2 tileOrigin = ivec2(gl_WorkGroupID.xy) * 8 - ivec2(1);
    for (int idx = int(gl_LocalInvocationIndex); idx < 100; idx += 64) {
        int sy = idx / 10;
        int sx = idx - sy * 10;
        ivec2 tc = clamp(tileOrigin + ivec2(sx, sy), ivec2(0), rawMax);
        sVec[sy][sx] = texelFetch(rawField, tc, 0).xy;
    }
    barrier();

    ivec2 p = ivec2(gl_GlobalInvocationID.xy);
    if (p.x > rawMax.x || p.y > rawMax.y) return;

    ivec2 lc = ivec2(gl_LocalInvocationID.xy) + ivec2(1);
    float xs[9];
    float ys[9];
    int k = 0;
    for (int dy = -1; dy <= 1; dy++) {
        for (int dx = -1; dx <= 1; dx++) {
            vec2 v = sVec[lc.y + dy][lc.x + dx];
            xs[k] = v.x;
            ys[k] = v.y;
            k++;
        }
    }
    float err = texelFetch(rawField, p, 0).z;
    imageStore(outSmooth, p, vec4(median9(xs), median9(ys), err, 1.0));
}
)";

// 1/2 scale sub-pixel refinement with DENSE 4x4 (16-tap) matching + equiangular sub-pixel vertex fit.
constexpr const char* kCsRefine = R"(#version 310 es
layout(local_size_x = 8, local_size_y = 8) in;
precision mediump float;
precision highp int;
uniform sampler2D prevL;
uniform sampler2D currL;
uniform sampler2D field;
uniform highp vec2 invSize;
uniform ivec2 outSize;
layout(std430, binding = 1) readonly buffer DiffIn {
    float diffRes[2];
};
layout(rgba16f, binding = 0) writeonly uniform mediump image2D outField;

float diff16(highp vec2 h0, vec2 d, float c[16]) {
    float s = 0.0;
    int k = 0;
    for (int y = 0; y < 4; y++) {
        for (int x = 0; x < 4; x++) {
            s += abs(c[k++] - textureLod(prevL, h0 + (d + vec2(float(x), float(y))) * invSize, 0.0).r);
        }
    }
    return s * 0.0625;
}

float vertex(float a, float b, float c) {
    float m = max(a, c) - b;
    return m > 0.0005 ? clamp(0.5 * (a - c) / m, -0.5, 0.5) : 0.0;
}

void main() {
    ivec2 b = ivec2(gl_GlobalInvocationID.xy);
    if (b.x >= outSize.x || b.y >= outSize.y) return;

    if (diffRes[0] > 0.13) {
        imageStore(outField, b, vec4(0.0, 0.0, 1.0, 1.0));
        return;
    }

    highp vec2 h0 = (vec2(b) * 4.0 + 0.5) * invSize;
    vec2 center = floor(texelFetch(field, b, 0).xy * 0.5 + 0.5);
    float c[16];
    int k = 0;
    for (int y = 0; y < 4; y++) {
        for (int x = 0; x < 4; x++) {
            c[k++] = textureLod(currL, h0 + vec2(float(x), float(y)) * invSize, 0.0).r;
        }
    }

    float d0 = diff16(h0, center, c);
    if (d0 < 0.003) {
        imageStore(outField, b, vec4(center * 2.0, d0, 1.0));
        return;
    }

    float dL = diff16(h0, center + vec2(-1.0, 0.0), c);
    float dR = diff16(h0, center + vec2( 1.0, 0.0), c);
    float dU = diff16(h0, center + vec2( 0.0,-1.0), c);
    float dD = diff16(h0, center + vec2( 0.0, 1.0), c);

    int win = 0;
    float best = d0;
    if (dL + 0.0005 < best) { best = dL + 0.0005; win = 1; }
    if (dR + 0.0005 < best) { best = dR + 0.0005; win = 2; }
    if (dU + 0.0005 < best) { best = dU + 0.0005; win = 3; }
    if (dD + 0.0005 < best) { best = dD + 0.0005; win = 4; }

    vec2 bv = center;
    float here = d0, cL = dL, cR = dR, cU = dU, cD = dD;
    if (win == 1) {
        bv = center + vec2(-1.0, 0.0); here = dL; cR = d0;
        cL = diff16(h0, bv + vec2(-1.0, 0.0), c);
        cU = diff16(h0, bv + vec2( 0.0,-1.0), c);
        cD = diff16(h0, bv + vec2( 0.0, 1.0), c);
    } else if (win == 2) {
        bv = center + vec2( 1.0, 0.0); here = dR; cL = d0;
        cR = diff16(h0, bv + vec2( 1.0, 0.0), c);
        cU = diff16(h0, bv + vec2( 0.0,-1.0), c);
        cD = diff16(h0, bv + vec2( 0.0, 1.0), c);
    } else if (win == 3) {
        bv = center + vec2( 0.0,-1.0); here = dU; cD = d0;
        cU = diff16(h0, bv + vec2( 0.0,-1.0), c);
        cL = diff16(h0, bv + vec2(-1.0, 0.0), c);
        cR = diff16(h0, bv + vec2( 1.0, 0.0), c);
    } else if (win == 4) {
        bv = center + vec2( 0.0, 1.0); here = dD; cU = d0;
        cD = diff16(h0, bv + vec2( 0.0, 1.0), c);
        cL = diff16(h0, bv + vec2(-1.0, 0.0), c);
        cR = diff16(h0, bv + vec2( 1.0, 0.0), c);
    }

    vec2 sub = here < 0.003 ? vec2(0.0) : vec2(vertex(cL, here, cR), vertex(cU, here, cD));
    imageStore(outField, b, vec4((bv + sub) * 2.0, here, 1.0));
}
)";

// Computes per-block (1/8 res) clean velocity (prev -> curr), SVP-style artifact-masking confidence,
// and occlusion bias. When isForward == 0, primary is fieldBwd (curr->prev, v = -xy) checked against fieldFwd;
// when isForward != 0, primary is fieldFwd (prev->curr, v = +xy) checked against fieldBwd.
constexpr const char* kCsConfidence = R"(#version 310 es
layout(local_size_x = 8, local_size_y = 8) in;
precision mediump float;
precision highp int;
uniform sampler2D fieldPrimary;
uniform sampler2D fieldOther;
uniform ivec2 outSize;
uniform int isForward;
// uConfP1 = (errLo, errHi, fbLo, fbHi), uConfP2 = (spLo, spHi, fbFloor, spFloor)
uniform vec4 uConfP1;
uniform vec4 uConfP2;
layout(std430, binding = 1) readonly buffer DiffIn {
    float diffRes[2];
};
layout(rgba16f, binding = 0) writeonly uniform mediump image2D outConf;

void main() {
    ivec2 b = ivec2(gl_GlobalInvocationID.xy);
    if (b.x >= outSize.x || b.y >= outSize.y) return;

    if (diffRes[0] > 0.13) {
        imageStore(outConf, b, vec4(0.0, 0.0, 0.0, 0.0));
        return;
    }

    ivec2 maxB = outSize - 1;
    vec4 pri = texelFetch(fieldPrimary, b, 0);
    // Normalize velocity to prev -> curr in full-res pixels
    float signP = (isForward != 0) ? 1.0 : -1.0;
    vec2 v = pri.xy * signP;
    float errPri = pri.z;

    // Project block to the opposite frame and verify forward-backward consistency
    ivec2 otherBlock = clamp(ivec2(floor(vec2(b) + v * (signP * 0.125) + 0.5)), ivec2(0), maxB);
    vec4 oth = texelFetch(fieldOther, otherBlock, 0);
    vec2 vOther = oth.xy * (-signP);
    float errOth = oth.z;
    float fbErr = length(v - vOther);

    // Spatial coherence among 3x3 neighbors
    vec2 vAvg = vec2(0.0);
    for (int dy = -1; dy <= 1; dy++) {
        for (int dx = -1; dx <= 1; dx++) {
            vAvg += texelFetch(fieldPrimary, clamp(b + ivec2(dx, dy), ivec2(0), maxB), 0).xy * signP;
        }
    }
    vAvg *= (1.0 / 9.0);
    float spatialDev = length(v - vAvg);

    float cErr = 1.0 - smoothstep(uConfP1.x, uConfP1.y, errPri);
    float cFb = 1.0 - smoothstep(uConfP1.z, uConfP1.w, fbErr);
    float cSp = 1.0 - smoothstep(uConfP2.x, uConfP2.y, spatialDev);
    float conf = cErr * mix(uConfP2.z, 1.0, cFb) * mix(uConfP2.w, 1.0, cSp);

    // Occlusion bias in [-1, 1]: +1 prefers curr (b), -1 prefers prev (a).
    float errBwd = (isForward != 0) ? errOth : errPri;
    float errFwd = (isForward != 0) ? errPri : errOth;
    float occBias = clamp((errBwd - errFwd) * 10.0, -1.0, 1.0);
    imageStore(outConf, b, vec4(v, conf, occBias));
}
)";

// RGB Color-Guided Joint Bilateral Upsampling (1/8 -> 1/4 res, 4x4px granularity).
// Uses full RGB color from the video texture so motion vectors stop cleanly at both black ink outlines
// and isoluminant anime color boundaries (e.g., red hair over green foliage).
constexpr const char* kCsFlowJbu = R"(#version 310 es
layout(local_size_x = 8, local_size_y = 8) in;
precision mediump float;
precision highp int;
uniform sampler2D flowIn;
uniform sampler2D guideColor;
uniform highp vec2 invOutSize;
uniform ivec2 outSize;
uniform ivec2 inMax;
layout(rgba16f, binding = 0) writeonly uniform mediump image2D outFlow;

void main() {
    ivec2 q = ivec2(gl_GlobalInvocationID.xy);
    if (q.x >= outSize.x || q.y >= outSize.y) return;

    highp vec2 qUv = (vec2(q) + 0.5) * invOutSize;
    vec3 centerC = textureLod(guideColor, qUv, 0.0).rgb;
    vec2 inPos = (vec2(q) + 0.5) * 0.5 - 0.5;
    ivec2 base = ivec2(floor(inPos + 0.5));

    vec2 vSum = vec2(0.0);
    float cSum = 0.0;
    float oSum = 0.0;
    float wSum = 0.0;

    for (int dy = -1; dy <= 1; dy++) {
        for (int dx = -1; dx <= 1; dx++) {
            ivec2 nb = clamp(base + ivec2(dx, dy), ivec2(0), inMax);
            vec4 f = texelFetch(flowIn, nb, 0);
            highp vec2 nbUv = (vec2(nb) * 2.0 + 1.0) * invOutSize;
            vec3 nbC = textureLod(guideColor, nbUv, 0.0).rgb;

            vec2 dp = vec2(nb) - inPos;
            float wSpatial = exp(-0.45 * dot(dp, dp));
            vec3 dc = centerC - nbC;
            float wRange = exp(-55.0 * dot(dc, dc));
            float w = wSpatial * wRange * (0.12 + f.z);

            vSum += w * f.xy;
            cSum += w * f.z;
            oSum += w * f.w;
            wSum += w;
        }
    }

    if (wSum > 1e-5) {
        float invW = 1.0 / wSum;
        imageStore(outFlow, q, vec4(vSum * invW, cSum * invW, oSum * invW));
    } else {
        imageStore(outFlow, q, texelFetch(flowIn, clamp(base, ivec2(0), inMax), 0));
    }
}
)";

// --- Bidirectional Midpoint Self-Consistent Interpolation + SVP Artifact Masking ---
// Samples BOTH flowBwdUp (t=1 grid) and flowFwdUp (t=0 grid):
// - Uniform / smooth motion (vBwd ??vFwd): ultra-fast single-vector warp (2 frame fetches).
// - Moving-object boundaries (leading & trailing edges): evaluates temporal self-consistency of both
//   vBwd and vFwd at midpoint t so the moving character is cleanly tracked on BOTH leading & trailing edges
//   while empty background ahead/behind never gets pulled into a halo.
constexpr const char* kFsInterp300 = R"(#version 300 es
precision mediump float;
uniform sampler2D prevF;
uniform sampler2D currF;
uniform sampler2D flowBwdUp;
uniform sampler2D flowFwdUp;
uniform float t;
uniform highp vec2 texel;
// uMaskP1 = (relDLo, relDHi, relELo, relEHi), uMaskP2 = (maskFloor, maskLo, maskHi, cutThresh)
uniform vec4 uMaskP1;
uniform vec4 uMaskP2;
in highp vec2 uv;
out vec4 o;

float colDiff(vec3 a, vec3 b) {
    vec3 d = abs(a - b);
    return max(max(d.r, d.g), d.b) * 0.55 + dot(d, vec3(0.30, 0.55, 0.15)) * 0.45;
}

// 5-tap hardware-bilinear Catmull-Rom bicubic sampling with anti-ringing clamp.
// Eliminates 24Hz bilinear blur-pulsing on fine anime lineart and dense repeating textures.
vec3 sampleCatmullRom5(sampler2D tex, highp vec2 pUv) {
    highp vec2 texSize = 1.0 / texel;
    highp vec2 samplePos = pUv * texSize;
    highp vec2 texPos1 = floor(samplePos - 0.5) + 0.5;
    vec2 f = vec2(samplePos - texPos1);
    vec2 f2 = f * f;
    vec2 f3 = f2 * f;

    vec2 w0 = f * (-0.5 + f * (1.0 - 0.5 * f));
    vec2 w1 = 1.0 + f2 * (-2.5 + 1.5 * f);
    vec2 w2 = f * (0.5 + f * (2.0 - 1.5 * f));
    vec2 w3 = f2 * (-0.5 + 0.5 * f);

    vec2 w12 = w1 + w2;
    vec2 offset12 = w2 / max(w12, vec2(1e-5));

    highp vec2 texPos0  = (texPos1 - 1.0) * texel;
    highp vec2 texPos3  = (texPos1 + 2.0) * texel;
    highp vec2 texPos12 = (texPos1 + offset12) * texel;

    vec3 c0 = texture(tex, vec2(texPos12.x, texPos0.y)).rgb;
    vec3 c1 = texture(tex, vec2(texPos0.x,  texPos12.y)).rgb;
    vec3 c2 = texture(tex, vec2(texPos12.x, texPos12.y)).rgb;
    vec3 c3 = texture(tex, vec2(texPos3.x,  texPos12.y)).rgb;
    vec3 c4 = texture(tex, vec2(texPos12.x, texPos3.y)).rgb;

    float sw0 = w12.x * w0.y;
    float sw1 = w0.x  * w12.y;
    float sw2 = w12.x * w12.y;
    float sw3 = w3.x  * w12.y;
    float sw4 = w12.x * w3.y;

    vec3 res = (c0 * sw0 + c1 * sw1 + c2 * sw2 + c3 * sw3 + c4 * sw4)
             / (sw0 + sw1 + sw2 + sw3 + sw4);
    vec3 lo = min(c2, min(min(c0, c1), min(c3, c4)));
    vec3 hi = max(c2, max(max(c0, c1), max(c3, c4)));
    return clamp(res, lo, hi);
}

vec3 warpSingleOrBlend(vec2 vPix, float occBias, float crispSide, out float outD) {
    highp vec2 motion = vPix * texel;
    vec3 a = sampleCatmullRom5(prevF, uv - t * motion);
    vec3 b = sampleCatmullRom5(currF, uv + (1.0 - t) * motion);
    float d = colDiff(a, b);
    outD = d;
    // Blend a and b smoothly across normal subpixel resampling differences (d < 0.12) so dense
    // repetitive anime patterns (roof tiles, lattices) never shimmer/buzz during pans; collapse
    // strictly to a single sharp warped frame on genuine occlusions (d > 0.12, zero ghosting).
    float mismatch = smoothstep(0.045, 0.120, d);
    float occTarget = (abs(occBias) > 0.25) ? step(0.0, occBias) : crispSide;
    float w = mix(t, occTarget, mismatch);
    return mix(a, b, w);
}

void main() {
    vec4 fb = texture(flowBwdUp, uv);
    vec4 ff = texture(flowFwdUp, uv);

    // Pure 0.0 or 1.0 switch (no 0.43..0.57 cross-fade) so fallback/occluded pixels NEVER double-expose at t=0.5.
    float crispSide = step(0.5, t);
    float maxConf = max(fb.z, ff.z);

    // Scene cut or zero-confidence region: crisp single original frame, zero ghosting & zero warping.
    if (maxConf < uMaskP2.w) {
        o = vec4(crispSide < 0.5 ? texture(prevF, uv).rgb : texture(currF, uv).rgb, 1.0);
        return;
    }

    vec2 vB = fb.xy;
    vec2 vF = ff.xy;

    // Static fast path
    if (abs(vB.x) + abs(vB.y) + abs(vF.x) + abs(vF.y) < 0.25) {
        vec3 rawA = texture(prevF, uv).rgb;
        vec3 rawB = texture(currF, uv).rgb;
        float d = colDiff(rawA, rawB);
        float w = mix(t, crispSide, smoothstep(0.045, 0.120, d));
        o = vec4(mix(rawA, rawB, w), 1.0);
        return;
    }

    // Coherent motion fast path (both t=0 and t=1 flow grids agree within 1.5px, e.g. camera pan).
    // NEVER scale vMid down by conf (vScale * v): partial velocity scaling stretches neighboring 8x8 blocks
    // at different speeds and makes repetitive textures (roof tiles, lattices) ripple/shimmer at 24Hz.
    if (length(vB - vF) < 1.5) {
        float conf = mix(ff.z, fb.z, t);
        float occ = mix(ff.w, fb.w, t);
        if (conf < uMaskP2.w) {
            o = vec4(crispSide < 0.5 ? texture(prevF, uv).rgb : texture(currF, uv).rgb, 1.0);
            return;
        }
        vec2 vMid = mix(vF, vB, t);
        float d = 0.0;
        vec3 warped = warpSingleOrBlend(vMid, occ, crispSide, d);
        o = vec4(warped, 1.0);
        return;
    }

    // Moving object boundary (leading/trailing edge where t=0 and t=1 flow grids differ):
    // Evaluate temporal self-consistency of both vB (from t=1) and vF (from t=0) at midpoint t.
    highp vec2 mB = vB * texel;
    vec3 aB = sampleCatmullRom5(prevF, uv - t * mB);
    vec3 bB = sampleCatmullRom5(currF, uv + (1.0 - t) * mB);
    float dB = colDiff(aB, bB);
    vec2 chkB1 = texture(flowBwdUp, uv + (1.0 - t) * mB).xy;
    vec2 chkB0 = texture(flowFwdUp, uv - t * mB).xy;
    float errB = length(chkB1 - vB) + length(chkB0 - vB);
    float wB = (0.05 + fb.z) * exp(-dB * 26.0 - errB * 0.25);

    highp vec2 mF = vF * texel;
    vec3 aF = sampleCatmullRom5(prevF, uv - t * mF);
    vec3 bF = sampleCatmullRom5(currF, uv + (1.0 - t) * mF);
    float dF = colDiff(aF, bF);
    vec2 chkF0 = texture(flowFwdUp, uv - t * mF).xy;
    vec2 chkF1 = texture(flowBwdUp, uv + (1.0 - t) * mF).xy;
    float errF = length(chkF0 - vF) + length(chkF1 - vF);
    float wF = (0.05 + ff.z) * exp(-dF * 26.0 - errF * 0.25);

    // Pick the single temporally self-consistent side cleanly (narrow transition avoids overlaying vF and vB).
    float pickB = wB / max(wB + wF, 1e-5);
    float sharpPick = smoothstep(0.42, 0.58, pickB);

    float winConf = mix(ff.z, fb.z, sharpPick);
    float winErr = mix(errF, errB, sharpPick);
    float winD = mix(dF, dB, sharpPick);
    float relE = 1.0 - smoothstep(uMaskP1.z, uMaskP1.w, winErr);
    float relD = 1.0 - smoothstep(uMaskP1.x, uMaskP1.y, winD);
    float mask = clamp(winConf * mix(uMaskP2.x, 1.0, relD) * mix(max(uMaskP2.x, 0.12), 1.0, relE), 0.0, 1.0);

    // Narrow smooth fallback transition prevents 1-pixel binary shimmering cliffs on moving edges.
    float useWarp = smoothstep(uMaskP2.y - 0.04, uMaskP2.y + 0.04, mask);
    if (useWarp < 0.01) {
        o = vec4(crispSide < 0.5 ? texture(prevF, uv).rgb : texture(currF, uv).rgb, 1.0);
        return;
    }

    float occB = (abs(fb.w) > 0.25) ? step(0.0, fb.w) : crispSide;
    vec3 colB = mix(aB, bB, mix(t, occB, smoothstep(0.045, 0.120, dB)));
    float occF = (abs(ff.w) > 0.25) ? step(0.0, ff.w) : crispSide;
    vec3 colF = mix(aF, bF, mix(t, occF, smoothstep(0.045, 0.120, dF)));
    vec3 warped = mix(colF, colB, sharpPick);

    if (useWarp < 0.99) {
        vec3 crispCol = crispSide < 0.5 ? texture(prevF, uv).rgb : texture(currF, uv).rgb;
        o = vec4(mix(crispCol, warped, useWarp), 1.0);
    } else {
        o = vec4(warped, 1.0);
    }
}
)";

// --- RIFE 4.6 UHD Flow-Only Direct 1080p Warping ---
// Uses RIFE's neural bidirectional optical flow (du0, dv0, du1, dv1) + learned occlusion mask
// to warp the FULL native 1080p prevF/currF textures directly at any t in (0, 1) with
// anti-ringing 5-tap Catmull-Rom sampling. Zero low-res RGB blur, zero hybrid ME overhead.
constexpr const char* kFsRifeUhd300 = R"(#version 300 es
precision mediump float;
uniform sampler2D prevF;
uniform sampler2D currF;
uniform sampler2D aiFlow;
uniform sampler2D aiMask;
uniform float t;
uniform highp vec2 texel;
in highp vec2 uv;
out vec4 o;

vec3 sampleCatmullRom5(sampler2D tex, highp vec2 pUv) {
    highp vec2 texSize = 1.0 / texel;
    highp vec2 samplePos = pUv * texSize;
    highp vec2 texPos1 = floor(samplePos - 0.5) + 0.5;
    vec2 f = vec2(samplePos - texPos1);
    vec2 f2 = f * f;
    vec2 f3 = f2 * f;

    vec2 w0 = f * (-0.5 + f * (1.0 - 0.5 * f));
    vec2 w1 = 1.0 + f2 * (-2.5 + 1.5 * f);
    vec2 w2 = f * (0.5 + f * (2.0 - 1.5 * f));
    vec2 w3 = f2 * (-0.5 + 0.5 * f);

    vec2 w12 = w1 + w2;
    vec2 offset12 = w2 / max(w12, vec2(1e-5));

    highp vec2 texPos0  = (texPos1 - 1.0) * texel;
    highp vec2 texPos3  = (texPos1 + 2.0) * texel;
    highp vec2 texPos12 = (texPos1 + offset12) * texel;

    vec3 c0 = texture(tex, vec2(texPos12.x, texPos0.y)).rgb;
    vec3 c1 = texture(tex, vec2(texPos0.x,  texPos12.y)).rgb;
    vec3 c2 = texture(tex, vec2(texPos12.x, texPos12.y)).rgb;
    vec3 c3 = texture(tex, vec2(texPos3.x,  texPos12.y)).rgb;
    vec3 c4 = texture(tex, vec2(texPos12.x, texPos3.y)).rgb;

    float sw0 = w12.x * w0.y;
    float sw1 = w0.x  * w12.y;
    float sw2 = w12.x * w12.y;
    float sw3 = w3.x  * w12.y;
    float sw4 = w12.x * w3.y;

    vec3 res = (c0 * sw0 + c1 * sw1 + c2 * sw2 + c3 * sw3 + c4 * sw4)
             / (sw0 + sw1 + sw2 + sw3 + sw4);
    vec3 lo = min(c2, min(min(c0, c1), min(c3, c4)));
    vec3 hi = max(c2, max(max(c0, c1), max(c3, c4)));
    return clamp(res, lo, hi);
}

void main() {
    highp vec4 fl = texture(aiFlow, uv);
    float mask = texture(aiMask, uv).r;

    highp vec2 uv0 = clamp(uv + fl.xy * (t * 2.0), vec2(0.0), vec2(1.0));
    highp vec2 uv1 = clamp(uv + fl.zw * ((1.0 - t) * 2.0), vec2(0.0), vec2(1.0));

    vec3 a = sampleCatmullRom5(prevF, uv0);
    vec3 b = sampleCatmullRom5(currF, uv1);

    float wPrev = (t < 0.5)
        ? mix(1.0, mask, t * 2.0)
        : mix(mask, 0.0, (t - 0.5) * 2.0);
    o = vec4(mix(b, a, wPrev), 1.0);
}
)";

// --- Qualcomm Snapdragon GSR 1 (SGSR, BSD-3-Clause) using native GLES 3.1+ hardware textureGather ---
constexpr const char* kVsQuad310 = R"(#version 310 es
layout(location = 0) in vec2 aPos;
out highp vec2 uv;
void main() {
    uv = aPos * 0.5 + 0.5;
    gl_Position = vec4(aPos, 0.0, 1.0);
}
)";

constexpr const char* kFsGsr310 = R"(#version 310 es
precision mediump float;
precision highp int;
uniform highp vec4 ViewportInfo;
uniform mediump sampler2D ps0;
uniform float EdgeThreshold;
uniform float EdgeSharpness;
in highp vec2 uv;
out vec4 o;
vec4 gather4(ivec2 b) {
    return textureGather(ps0, (vec2(b) + 1.0) * ViewportInfo.xy, 1);
}
float fastLanczos2(float x) {
    float wA = x - 4.0;
    float wB = x * wA - wA;
    wA *= wA;
    return wB * wA;
}
vec2 weightY(float dx, float dy, float c, float stdv) {
    float x = ((dx * dx) + (dy * dy)) * 0.55 + clamp(abs(c) * stdv, 0.0, 1.0);
    float w = fastLanczos2(x);
    return vec2(w, w * c);
}
void main() {
    vec4 color;
    color.xyz = textureLod(ps0, uv, 0.0).xyz;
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
        upDown.zw = gather4(b + ivec2(1,  1)).yx;
        float mean = (left.y + left.z + right.x + right.w) * 0.25;
        left -= vec4(mean); right -= vec4(mean); upDown -= vec4(mean);
        color.w = color.g - mean;
        float sum = abs(left.x) + abs(left.y) + abs(left.z) + abs(left.w)
                  + abs(right.x) + abs(right.y) + abs(right.z) + abs(right.w)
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
        float deltaY = clamp(finalY - color.w, -15.0 / 255.0, 15.0 / 255.0);
        color.xyz = clamp(color.xyz + deltaY, 0.0, 1.0);
    }
    o = vec4(color.xyz, 1.0);
}
)";

// GLES 3.0 fallback SGSR (emulated gather via texelFetch).
constexpr const char* kFsGsr300 = R"(#version 300 es
precision mediump float;
precision highp int;
uniform highp vec4 ViewportInfo;
uniform mediump sampler2D ps0;
uniform float EdgeThreshold;
uniform float EdgeSharpness;
in highp vec2 uv;
out vec4 o;
float G(ivec2 c, ivec2 maxC) { return texelFetch(ps0, clamp(c, ivec2(0), maxC), 0).g; }
vec4 gather4(ivec2 b, ivec2 maxC) {
    return vec4(G(b + ivec2(0, 1), maxC), G(b + ivec2(1, 1), maxC), G(b + ivec2(1, 0), maxC), G(b, maxC));
}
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
        upDown.zw = gather4(b + ivec2(1,  1), maxC).yx;
        float mean = (left.y + left.z + right.x + right.w) * 0.25;
        left -= vec4(mean); right -= vec4(mean); upDown -= vec4(mean);
        color.w = color.g - mean;
        float sum = abs(left.x) + abs(left.y) + abs(left.z) + abs(left.w)
                  + abs(right.x) + abs(right.y) + abs(right.z) + abs(right.w)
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
        float deltaY = clamp(finalY - color.w, -15.0 / 255.0, 15.0 / 255.0);
        color.xyz = clamp(color.xyz + deltaY, 0.0, 1.0);
    }
    o = vec4(color.xyz, 1.0);
}
)";

// --- Native Video Cleanup (Watermark inverse-alpha / delogo + Burned-in Subtitle Erase) ---
// Ported from src/video-cleanup.js. All rect/mask coordinates are top-down (y=0 top, y=1 bottom),
// while GL texture uv has y=0 bottom; helper gUv(q) converts top-down picture coords to GL texture uv.
constexpr const char* kFsCleanupWatermark300 = R"(#version 300 es
precision highp float;
in highp vec2 uv;
out vec4 o;
uniform sampler2D uSrc;
uniform sampler2D uMask;
uniform vec2 uSize;
uniform vec4 uRects[4];
uniform int uRectCount;
uniform int uMode;
uniform vec4 uMaskBox;
uniform int uPreview;

vec2 gUv(vec2 q) { return vec2(q.x, 1.0 - q.y); }
bool inRect(vec2 p, vec4 r) { return p.x >= r.x && p.x <= r.x + r.z && p.y >= r.y && p.y <= r.y + r.w; }

vec3 delogo(vec2 p, vec4 r) {
    vec2 px = 2.0 / uSize;
    float x0 = r.x - px.x, x1 = r.x + r.z + px.x, y0 = r.y - px.y, y1 = r.y + r.w + px.y;
    vec3 L = texture(uSrc, gUv(vec2(x0, p.y))).rgb;
    vec3 R = texture(uSrc, gUv(vec2(x1, p.y))).rgb;
    vec3 T = texture(uSrc, gUv(vec2(p.x, y0))).rgb;
    vec3 B = texture(uSrc, gUv(vec2(p.x, y1))).rgb;
    vec4 w = 1.0 / max(vec4(p.x - x0, x1 - p.x, p.y - y0, y1 - p.y), vec4(1e-4));
    return (L * w.x + R * w.y + T * w.z + B * w.w) / (w.x + w.y + w.z + w.w);
}

void main() {
    vec2 p = vec2(uv.x, 1.0 - uv.y);
    vec4 c = texture(uSrc, uv);
    if (uMode == 1) {
        vec2 muv = (p - uMaskBox.xy) / max(uMaskBox.zw, vec2(1e-5));
        if (muv.x >= 0.0 && muv.y >= 0.0 && muv.x <= 1.0 && muv.y <= 1.0) {
            vec4 m = texture(uMask, muv);
            c.rgb = uPreview == 1
                ? mix(c.rgb, vec3(1.0, 0.0, 0.0), clamp(m.a * 8.0, 0.0, 1.0))
                : clamp((c.rgb - m.rgb) / max(1.0 - m.a, 0.05), 0.0, 1.0);
        }
    } else if (uMode == 2) {
        for (int i = 0; i < 4; i++) {
            if (i >= uRectCount) break;
            if (inRect(p, uRects[i])) {
                c.rgb = uPreview == 1 ? mix(c.rgb, vec3(1.0, 0.0, 0.0), 0.5) : delogo(p, uRects[i]);
            }
        }
    }
    o = vec4(c.rgb, 1.0);
}
)";

constexpr const char* kFsCleanupText300 = R"(#version 300 es
precision highp float;
in highp vec2 uv;
out vec4 o;
uniform sampler2D uSrc;
uniform vec2 uSize;
uniform vec4 uRects[4];
uniform int uRectCount;

vec2 gUv(vec2 q) { return vec2(q.x, 1.0 - q.y); }
bool inRect(vec2 p, vec4 r) { return p.x >= r.x && p.x <= r.x + r.z && p.y >= r.y && p.y <= r.y + r.w; }
bool inBand(vec2 p) {
    for (int i = 0; i < 4; i++) {
        if (i >= uRectCount) break;
        if (inRect(p, uRects[i])) return true;
    }
    return false;
}
float lum(vec3 c) { return dot(c, vec3(0.299, 0.587, 0.114)); }

void main() {
    vec2 p = vec2(uv.x, 1.0 - uv.y);
    if (!inBand(p)) { o = vec4(0.0); return; }
    float s = max(uSize.y / 1080.0, 0.5);
    vec2 pt = 1.0 / uSize;
    float l = lum(texture(uSrc, uv).rgb);
    bool bright = l > 0.72, dark = l < 0.24;
    if (!bright && !dark) { o = vec4(0.0); return; }
    bool nearBright = false, nearDark = false;
    for (int i = 0; i < 8; i++) {
        float a = 0.7853982 * float(i);
        vec2 d = vec2(cos(a), sin(a)) * pt;
        float l1 = lum(texture(uSrc, gUv(p + d * (3.0 * s))).rgb);
        float l2 = lum(texture(uSrc, gUv(p + d * (6.0 * s))).rgb);
        if (bright) nearDark = nearDark || l1 < 0.24 || l2 < 0.24;
        if (dark) nearBright = nearBright || l1 > 0.72 || l2 > 0.72;
    }
    float m = ((bright && nearDark) || (dark && nearBright)) ? 1.0 : 0.0;
    o = vec4(m, 0.0, 0.0, 1.0);
}
)";

constexpr const char* kFsCleanupDilate300 = R"(#version 300 es
precision highp float;
in highp vec2 uv;
out vec4 o;
uniform sampler2D uText;
uniform vec2 uSize;
uniform vec4 uRects[4];
uniform int uRectCount;

vec2 gUv(vec2 q) { return vec2(q.x, 1.0 - q.y); }
bool inRect(vec2 p, vec4 r) { return p.x >= r.x && p.x <= r.x + r.z && p.y >= r.y && p.y <= r.y + r.w; }
bool inBand(vec2 p) {
    for (int i = 0; i < 4; i++) {
        if (i >= uRectCount) break;
        if (inRect(p, uRects[i])) return true;
    }
    return false;
}

void main() {
    vec2 p = vec2(uv.x, 1.0 - uv.y);
    if (!inBand(p)) { o = vec4(0.0); return; }
    float s = max(uSize.y / 1080.0, 0.5);
    vec2 pt = 1.0 / uSize;
    float m = texture(uText, uv).r;
    for (int i = 0; i < 8; i++) {
        float a = 0.7853982 * float(i);
        vec2 d = vec2(cos(a), sin(a)) * pt;
        m = max(m, texture(uText, gUv(p + d * (2.0 * s))).r);
        m = max(m, texture(uText, gUv(p + d * (4.0 * s))).r);
    }
    o = vec4(m, 0.0, 0.0, 1.0);
}
)";

constexpr const char* kFsCleanupFill300 = R"(#version 300 es
precision highp float;
in highp vec2 uv;
out vec4 o;
uniform sampler2D uSrc;
uniform sampler2D uText;
uniform vec2 uSize;
uniform vec4 uRects[4];
uniform int uRectCount;
uniform int uPreview;

vec2 gUv(vec2 q) { return vec2(q.x, 1.0 - q.y); }
bool inRect(vec2 p, vec4 r) { return p.x >= r.x && p.x <= r.x + r.z && p.y >= r.y && p.y <= r.y + r.w; }
bool inBand(vec2 p) {
    for (int i = 0; i < 4; i++) {
        if (i >= uRectCount) break;
        if (inRect(p, uRects[i])) return true;
    }
    return false;
}

void main() {
    vec2 p = vec2(uv.x, 1.0 - uv.y);
    vec4 c = texture(uSrc, uv);
    if (!inBand(p) || texture(uText, uv).r < 0.5) { o = vec4(c.rgb, 1.0); return; }
    if (uPreview == 1) { o = vec4(mix(c.rgb, vec3(0.0, 0.6, 1.0), 0.7), 1.0); return; }
    float s = max(uSize.y / 1080.0, 0.5);
    vec2 pt = 1.0 / uSize;
    vec3 acc = vec3(0.0);
    float cnt = 0.0;
    for (int ring = 0; ring < 7; ring++) {
        float r = (5.0 + 5.0 * float(ring)) * s;
        for (int k = 0; k < 12; k++) {
            float a = 0.5235988 * float(k) + 0.45 * float(ring);
            vec2 q = clamp(p + vec2(cos(a), sin(a)) * r * pt, vec2(0.0), vec2(1.0));
            vec2 quv = gUv(q);
            if (texture(uText, quv).r < 0.5) {
                acc += texture(uSrc, quv).rgb;
                cnt += 1.0;
            }
        }
        if (cnt >= 8.0) break;
    }
    o = vec4(cnt < 1.0 ? c.rgb : acc / cnt, 1.0);
}
)";

} // namespace shaders
} // namespace lilac
