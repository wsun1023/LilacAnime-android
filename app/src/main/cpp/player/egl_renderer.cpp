#include "egl_renderer.h"
#include "gles_shaders.h"

#include <android/log.h>
#include <algorithm>
#include <cmath>
#include <cstring>
#include <ctime>
#include <iomanip>
#include <sstream>

#define LOG_TAG "LilacGlPlayer"
#define LOGI(...) __android_log_print(ANDROID_LOG_INFO, LOG_TAG, __VA_ARGS__)
#define LOGW(...) __android_log_print(ANDROID_LOG_WARN, LOG_TAG, __VA_ARGS__)
#define LOGE(...) __android_log_print(ANDROID_LOG_ERROR, LOG_TAG, __VA_ARGS__)

namespace lilac {

namespace {

int64_t monotonicNs() {
    timespec ts{};
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return static_cast<int64_t>(ts.tv_sec) * 1000000000LL + ts.tv_nsec;
}

// Interleaved triangle strip: (x, y, u, v)
constexpr float kQuadVertices[] = {
    -1.0f, -1.0f, 0.0f, 0.0f,
     1.0f, -1.0f, 1.0f, 0.0f,
    -1.0f,  1.0f, 0.0f, 1.0f,
     1.0f,  1.0f, 1.0f, 1.0f,
};

GLuint compileShader(GLenum type, const char* source, std::string& outErr) {
    GLuint shader = glCreateShader(type);
    if (!shader) {
        outErr = "glCreateShader failed";
        return 0;
    }
    glShaderSource(shader, 1, &source, nullptr);
    glCompileShader(shader);
    GLint compiled = 0;
    glGetShaderiv(shader, GL_COMPILE_STATUS, &compiled);
    if (!compiled) {
        GLint len = 0;
        glGetShaderiv(shader, GL_INFO_LOG_LENGTH, &len);
        std::string log(len > 0 ? len : 1, '\0');
        if (len > 0) glGetShaderInfoLog(shader, len, nullptr, log.data());
        outErr = log;
        glDeleteShader(shader);
        return 0;
    }
    return shader;
}

GLuint linkProgram(const char* vsSrc, const char* fsSrc, std::string& outErr) {
    GLuint vs = compileShader(GL_VERTEX_SHADER, vsSrc, outErr);
    if (!vs) return 0;
    GLuint fs = compileShader(GL_FRAGMENT_SHADER, fsSrc, outErr);
    if (!fs) {
        glDeleteShader(vs);
        return 0;
    }
    GLuint prog = glCreateProgram();
    glAttachShader(prog, vs);
    glAttachShader(prog, fs);
    glBindAttribLocation(prog, 0, "aPos");
    glBindAttribLocation(prog, 1, "aTex");
    glLinkProgram(prog);
    glDeleteShader(vs);
    glDeleteShader(fs);

    GLint linked = 0;
    glGetProgramiv(prog, GL_LINK_STATUS, &linked);
    if (!linked) {
        GLint len = 0;
        glGetProgramiv(prog, GL_INFO_LOG_LENGTH, &len);
        std::string log(len > 0 ? len : 1, '\0');
        if (len > 0) glGetProgramInfoLog(prog, len, nullptr, log.data());
        outErr = log;
        glDeleteProgram(prog);
        return 0;
    }
    return prog;
}

} // namespace

EglRenderer::~EglRenderer() {
    release();
}

bool EglRenderer::makeCurrent(EGLSurface surface) {
    if (display_ == EGL_NO_DISPLAY || context_ == EGL_NO_CONTEXT || surface == EGL_NO_SURFACE) {
        return false;
    }
    if (!eglMakeCurrent(display_, surface, surface, context_)) {
        LOGE("eglMakeCurrent failed: 0x%x", eglGetError());
        return false;
    }
    return true;
}

bool EglRenderer::initContext() {
    if (context_ != EGL_NO_CONTEXT) {
        return true;
    }

    display_ = eglGetDisplay(EGL_DEFAULT_DISPLAY);
    if (display_ == EGL_NO_DISPLAY) {
        probe_.lastError = "eglGetDisplay failed";
        LOGE("%s", probe_.lastError.c_str());
        return false;
    }

    EGLint major = 0, minor = 0;
    if (!eglInitialize(display_, &major, &minor)) {
        probe_.lastError = "eglInitialize failed";
        LOGE("%s", probe_.lastError.c_str());
        return false;
    }

    const EGLint configAttribs[] = {
        EGL_RED_SIZE, 8,
        EGL_GREEN_SIZE, 8,
        EGL_BLUE_SIZE, 8,
        EGL_ALPHA_SIZE, 8,
        EGL_SURFACE_TYPE, EGL_WINDOW_BIT | EGL_PBUFFER_BIT,
        EGL_RENDERABLE_TYPE, EGL_OPENGL_ES3_BIT,
        EGL_NONE
    };
    EGLint numConfigs = 0;
    if (!eglChooseConfig(display_, configAttribs, &config_, 1, &numConfigs) || numConfigs < 1) {
        probe_.lastError = "eglChooseConfig(GLES3) failed";
        LOGE("%s", probe_.lastError.c_str());
        release();
        return false;
    }

    const int versions[][2] = { {3, 2}, {3, 1}, {3, 0} };
    for (const auto& v : versions) {
        const EGLint ctxAttribs[] = {
            EGL_CONTEXT_MAJOR_VERSION, v[0],
            EGL_CONTEXT_MINOR_VERSION, v[1],
            EGL_NONE
        };
        context_ = eglCreateContext(display_, config_, EGL_NO_CONTEXT, ctxAttribs);
        if (context_ != EGL_NO_CONTEXT) {
            break;
        }
    }
    if (context_ == EGL_NO_CONTEXT) {
        probe_.lastError = "eglCreateContext failed";
        LOGE("%s", probe_.lastError.c_str());
        release();
        return false;
    }

    const EGLint pbufferAttribs[] = {
        EGL_WIDTH, 1,
        EGL_HEIGHT, 1,
        EGL_NONE
    };
    pbufferSurface_ = eglCreatePbufferSurface(display_, config_, pbufferAttribs);
    if (pbufferSurface_ == EGL_NO_SURFACE) {
        probe_.lastError = "eglCreatePbufferSurface failed";
        LOGE("%s", probe_.lastError.c_str());
        release();
        return false;
    }

    if (!makeCurrent(pbufferSurface_)) {
        probe_.lastError = "eglMakeCurrent(pbuffer) failed";
        release();
        return false;
    }

    presentationTimeFn_ = reinterpret_cast<PresentationTimeFn>(
        eglGetProcAddress("eglPresentationTimeANDROID"));

    GLint glMajor = 0, glMinor = 0;
    glGetIntegerv(GL_MAJOR_VERSION, &glMajor);
    glGetIntegerv(GL_MINOR_VERSION, &glMinor);
    probe_.glesMajor = glMajor;
    probe_.glesMinor = glMinor;
    const char* rend = reinterpret_cast<const char*>(glGetString(GL_RENDERER));
    const char* ver = reinterpret_cast<const char*>(glGetString(GL_VERSION));
    probe_.renderer = rend ? rend : "";
    probe_.version = ver ? ver : "";
    probe_.computeSupported = (glMajor > 3) || (glMajor == 3 && glMinor >= 1);
    if (probe_.computeSupported) {
        GLint maxInv = 0;
        glGetIntegerv(GL_MAX_COMPUTE_WORK_GROUP_INVOCATIONS, &maxInv);
        if (maxInv < 64) {
            probe_.computeSupported = false;
        }
    }

    if (!buildPassthroughProgram()) {
        release();
        return false;
    }

    glGenTextures(1, &oesTex_);
    glBindTexture(GL_TEXTURE_EXTERNAL_OES, oesTex_);
    glTexParameteri(GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
    glTexParameteri(GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
    glTexParameteri(GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
    glTexParameteri(GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
    glBindTexture(GL_TEXTURE_EXTERNAL_OES, 0);

    glGenBuffers(1, &vbo_);
    glBindBuffer(GL_ARRAY_BUFFER, vbo_);
    glBufferData(GL_ARRAY_BUFFER, sizeof(kQuadVertices), kQuadVertices, GL_STATIC_DRAW);
    glBindBuffer(GL_ARRAY_BUFFER, 0);

    glDisable(GL_DEPTH_TEST);
    glDisable(GL_STENCIL_TEST);
    glDisable(GL_BLEND);

    if (pipeline_.init(probe_.computeSupported, vbo_, display_)) {
        probe_.interpComputeReady = pipeline_.computeReady();
        probe_.vulkanComputeReady = pipeline_.vulkanReady();
        probe_.vulkanAsyncQueue = pipeline_.vkProbeInfo().asyncQueue;
        probe_.vkDevice = pipeline_.vkProbeInfo().deviceName;
    } else {
        LOGW("InterpPipeline init failed; falling back to passthrough only");
        probe_.interpComputeReady = false;
    }

    LOGI("Initialized EGL context: GLES %d.%d (compute=%d, interp=%d, vkMe=%d, vkAsync=%d), renderer=%s",
         probe_.glesMajor, probe_.glesMinor, probe_.computeSupported ? 1 : 0,
         probe_.interpComputeReady ? 1 : 0, probe_.vulkanComputeReady ? 1 : 0,
         probe_.vulkanAsyncQueue ? 1 : 0, probe_.renderer.c_str());
    return true;
}

bool EglRenderer::buildPassthroughProgram() {
    std::string err;
    program_ = linkProgram(shaders::kVsOes300, shaders::kFsOes300, err);
    if (!program_) {
        LOGW("ESSL 300 OES shader failed (%s), falling back to ESSL 100", err.c_str());
        program_ = linkProgram(shaders::kVsOes100, shaders::kFsOes100, err);
    }
    if (!program_) {
        probe_.lastError = "OES shader link failed: " + err;
        LOGE("%s", probe_.lastError.c_str());
        return false;
    }
    locPos_ = glGetAttribLocation(program_, "aPos");
    locTex_ = glGetAttribLocation(program_, "aTex");
    locStMatrix_ = glGetUniformLocation(program_, "uStMatrix");
    locSampler_ = glGetUniformLocation(program_, "uVideoTex");
    return true;
}

void EglRenderer::destroyWindowSurface() {
    if (display_ != EGL_NO_DISPLAY && pbufferSurface_ != EGL_NO_SURFACE && context_ != EGL_NO_CONTEXT) {
        eglMakeCurrent(display_, pbufferSurface_, pbufferSurface_, context_);
    }
    if (windowSurface_ != EGL_NO_SURFACE) {
        eglDestroySurface(display_, windowSurface_);
        windowSurface_ = EGL_NO_SURFACE;
    }
    if (window_) {
        ANativeWindow_release(window_);
        window_ = nullptr;
    }
    surfaceW_ = 0;
    surfaceH_ = 0;
}

bool EglRenderer::setWindow(ANativeWindow* window, int width, int height) {
    if (context_ == EGL_NO_CONTEXT) {
        if (window) ANativeWindow_release(window);
        return false;
    }

    destroyWindowSurface();

    if (!window) {
        return true;
    }

    window_ = window;
    windowSurface_ = eglCreateWindowSurface(display_, config_, window_, nullptr);
    if (windowSurface_ == EGL_NO_SURFACE) {
        LOGE("eglCreateWindowSurface failed: 0x%x", eglGetError());
        ANativeWindow_release(window_);
        window_ = nullptr;
        return false;
    }

    if (!makeCurrent(windowSurface_)) {
        destroyWindowSurface();
        return false;
    }

    eglSwapInterval(display_, 1);
    surfaceW_ = width > 0 ? width : ANativeWindow_getWidth(window_);
    surfaceH_ = height > 0 ? height : ANativeWindow_getHeight(window_);

    glViewport(0, 0, surfaceW_, surfaceH_);
    glClearColor(0.0f, 0.0f, 0.0f, 1.0f);
    glClear(GL_COLOR_BUFFER_BIT);
    eglSwapBuffers(display_, windowSurface_);
    return true;
}

void EglRenderer::resize(int width, int height) {
    surfaceW_ = width;
    surfaceH_ = height;
}

void EglRenderer::setVideoInfo(int videoWidth, int videoHeight, int aspectMode) {
    if (videoWidth > 0) videoW_ = videoWidth;
    if (videoHeight > 0) videoH_ = videoHeight;
    aspectMode_ = aspectMode;
}

void EglRenderer::setOptions(int targetFps, bool dedup, int upscaleMode, int maskLevel, bool useVulkan) {
    InterpOptions opts = pipeline_.options();
    opts.targetFps = std::max(0, targetFps);
    opts.dedup = dedup;
    opts.upscaleMode = std::clamp(upscaleMode, 0, 2);
    opts.maskLevel = std::clamp(maskLevel, 0, 3);
    opts.useVulkan = useVulkan;
    pipeline_.setOptions(opts);
}

void EglRenderer::setAiOptions(int mode, int inW, int inH, bool gsr) {
    if (context_ != EGL_NO_CONTEXT) {
        EGLSurface targetSurf = (windowSurface_ != EGL_NO_SURFACE) ? windowSurface_ : pbufferSurface_;
        makeCurrent(targetSurf);
    }
    pipeline_.setAiOptions(mode, inW, inH, gsr);
}

uint64_t EglRenderer::aiPollJob(uint8_t* dstRgba2, size_t maxBytes) {
    if (context_ == EGL_NO_CONTEXT) return 0;
    EGLSurface targetSurf = (windowSurface_ != EGL_NO_SURFACE) ? windowSurface_ : pbufferSurface_;
    if (!makeCurrent(targetSurf)) return 0;
    return pipeline_.aiPollJob(dstRgba2, maxBytes);
}

void EglRenderer::aiSubmitResult(uint64_t jobId, const uint8_t* srcRgba, size_t numBytes) {
    if (context_ == EGL_NO_CONTEXT) return;
    EGLSurface targetSurf = (windowSurface_ != EGL_NO_SURFACE) ? windowSurface_ : pbufferSurface_;
    if (!makeCurrent(targetSurf)) return;
    pipeline_.aiSubmitResult(jobId, srcRgba, numBytes);
}

void EglRenderer::setCleanupConfig(const CleanupConfig& cfg) {
    pipeline_.setCleanupConfig(cfg);
}

void EglRenderer::setCleanupMask(int w, int h, const float box[4], const uint8_t* rgba, size_t len) {
    if (context_ == EGL_NO_CONTEXT) return;
    EGLSurface targetSurf = (windowSurface_ != EGL_NO_SURFACE) ? windowSurface_ : pbufferSurface_;
    if (!makeCurrent(targetSurf)) return;
    pipeline_.setCleanupMask(w, h, box, rgba, len);
}

void EglRenderer::resetPipeline() {
    pipeline_.reset();
}

void EglRenderer::computeViewport(int& vx, int& vy, int& vw, int& vh) const {
    if (surfaceW_ <= 0 || surfaceH_ <= 0) {
        vx = vy = vw = vh = 0;
        return;
    }
    if (aspectMode_ == 1) {
        vx = 0;
        vy = 0;
        vw = surfaceW_;
        vh = surfaceH_;
        return;
    }

    double targetRatio = 0.0;
    switch (aspectMode_) {
        case 2: targetRatio = 16.0 / 9.0; break;
        case 3: targetRatio = 21.0 / 9.0; break;
        case 4: targetRatio = 4.0 / 3.0; break;
        default:
            targetRatio = (videoW_ > 0 && videoH_ > 0)
                ? static_cast<double>(videoW_) / static_cast<double>(videoH_)
                : static_cast<double>(surfaceW_) / static_cast<double>(surfaceH_);
            break;
    }

    const double surfRatio = static_cast<double>(surfaceW_) / static_cast<double>(surfaceH_);
    if (targetRatio > surfRatio) {
        vw = surfaceW_;
        vh = std::max(1, static_cast<int>(std::lround(surfaceW_ / targetRatio)));
    } else {
        vh = surfaceH_;
        vw = std::max(1, static_cast<int>(std::lround(surfaceH_ * targetRatio)));
    }
    vx = (surfaceW_ - vw) / 2;
    vy = (surfaceH_ - vh) / 2;
}

bool EglRenderer::swapWithTime(int64_t presentationTimeNs) {
    if (presentationTimeFn_ && presentationTimeNs > 0) {
        presentationTimeFn_(display_, windowSurface_, presentationTimeNs);
    }
    if (!eglSwapBuffers(display_, windowSurface_)) {
        EGLint err = eglGetError();
        LOGW("eglSwapBuffers failed: 0x%x", err);
        return false;
    }
    return true;
}

bool EglRenderer::onVideoFrame(const float stMatrix[16], double mediaTimeSec, int64_t nowNs, float playbackRate) {
    if (context_ == EGL_NO_CONTEXT) return false;

    // Pure passthrough fast path when both interpolation and GSR upscale are disabled.
    if (pipeline_.isPassthroughOnly() || videoW_ <= 0 || videoH_ <= 0) {
        return renderPassthrough(stMatrix, 0L);
    }

    EGLSurface targetSurf = (windowSurface_ != EGL_NO_SURFACE) ? windowSurface_ : pbufferSurface_;
    if (!makeCurrent(targetSurf)) return false;

    const bool drawImmediately = pipeline_.takeFrame(
        oesTex_, stMatrix, videoW_, videoH_, mediaTimeSec, nowNs, playbackRate);

    if (drawImmediately && windowSurface_ != EGL_NO_SURFACE) {
        return onVsync(nowNs, playbackRate, true, true);
    }
    return false;
}

bool EglRenderer::onVsync(int64_t frameTimeNs, float playbackRate, bool playing, bool forceDraw) {
    if (windowSurface_ == EGL_NO_SURFACE) return false;
    if (pipeline_.isPassthroughOnly() || !pipeline_.hasAnyFrame()) return false;
    if (!makeCurrent(windowSurface_)) return false;

    int vx = 0, vy = 0, vw = 0, vh = 0;
    computeViewport(vx, vy, vw, vh);
    if (vw <= 0 || vh <= 0) return false;

    const bool drew = pipeline_.present(
        frameTimeNs, playbackRate, playing, surfaceW_, surfaceH_, vx, vy, vw, vh, forceDraw);
    if (!drew) return false;

    // Pass 0L so SurfaceFlinger presents smoothly on the next VSync instead of stalling on a past frameTimeNs.
    return swapWithTime(0L);
}

bool EglRenderer::renderPassthrough(const float stMatrix[16], int64_t presentationTimeNs) {
    if (windowSurface_ == EGL_NO_SURFACE || program_ == 0) {
        return false;
    }
    if (!makeCurrent(windowSurface_)) {
        return false;
    }

    int vx = 0, vy = 0, vw = 0, vh = 0;
    computeViewport(vx, vy, vw, vh);
    if (vw <= 0 || vh <= 0) {
        return false;
    }

    const int64_t tStart = monotonicNs();

    glBindFramebuffer(GL_FRAMEBUFFER, 0);
    glViewport(0, 0, surfaceW_, surfaceH_);
    glClearColor(0.0f, 0.0f, 0.0f, 1.0f);
    glClear(GL_COLOR_BUFFER_BIT);

    glViewport(vx, vy, vw, vh);
    glUseProgram(program_);

    glActiveTexture(GL_TEXTURE0);
    glBindTexture(GL_TEXTURE_EXTERNAL_OES, oesTex_);
    glUniform1i(locSampler_, 0);
    glUniformMatrix4fv(locStMatrix_, 1, GL_FALSE, stMatrix);

    glBindBuffer(GL_ARRAY_BUFFER, vbo_);
    glEnableVertexAttribArray(static_cast<GLuint>(locPos_));
    glVertexAttribPointer(static_cast<GLuint>(locPos_), 2, GL_FLOAT, GL_FALSE, 4 * sizeof(float),
                          reinterpret_cast<const void*>(0));
    glEnableVertexAttribArray(static_cast<GLuint>(locTex_));
    glVertexAttribPointer(static_cast<GLuint>(locTex_), 2, GL_FLOAT, GL_FALSE, 4 * sizeof(float),
                          reinterpret_cast<const void*>(2 * sizeof(float)));

    glDrawArrays(GL_TRIANGLE_STRIP, 0, 4);

    glDisableVertexAttribArray(static_cast<GLuint>(locPos_));
    glDisableVertexAttribArray(static_cast<GLuint>(locTex_));
    glBindBuffer(GL_ARRAY_BUFFER, 0);
    glBindTexture(GL_TEXTURE_EXTERNAL_OES, 0);

    const bool ok = swapWithTime(presentationTimeNs);
    if (ok) {
        passthroughDraws_++;
        passthroughNs_ += (monotonicNs() - tStart);
    }
    return ok;
}

std::string EglRenderer::consumeStatsJson() {
    const PipelineStats s = pipeline_.consumeStats();
    const int pDraws = passthroughDraws_;
    const int64_t pNs = passthroughNs_;
    passthroughDraws_ = 0;
    passthroughNs_ = 0;

    const int totalDraws = s.interpDraws + pDraws;
    const double avgMeMs = s.usingVulkan
        ? (s.vkMeJobs > 0 ? (static_cast<double>(s.vkMeNs) / s.vkMeJobs) * 1e-6 : 0.0)
        : (s.rawFrames > 0 ? (static_cast<double>(s.totalMeNs) / s.rawFrames) * 1e-6 : 0.0);
    const double avgGlTakeMs = s.rawFrames > 0 ? (static_cast<double>(s.totalMeNs) / s.rawFrames) * 1e-6 : 0.0;
    const double avgDrawMs = totalDraws > 0 ? (static_cast<double>(s.totalDrawNs + pNs) / totalDraws) * 1e-6 : 0.0;
    const int dedupPct = s.rawFrames > 0 ? static_cast<int>(std::lround(100.0 * s.dedupSkipped / s.rawFrames)) : 0;

    std::ostringstream ss;
    ss << std::fixed << std::setprecision(2)
       << "{\"rawFrames\":" << s.rawFrames
       << ",\"dedupSkipped\":" << s.dedupSkipped
       << ",\"dedupPct\":" << dedupPct
       << ",\"draws\":" << totalDraws
       << ",\"meMs\":" << avgMeMs
       << ",\"glTakeMs\":" << avgGlTakeMs
       << ",\"drawMs\":" << avgDrawMs
       << ",\"compute\":" << (s.usingCompute ? "true" : "false")
       << ",\"vulkan\":" << (s.usingVulkan ? "true" : "false")
       << ",\"gather\":" << (s.usingHardwareGather ? "true" : "false")
       << ",\"aiJobs\":" << s.aiJobsDone
       << ",\"aiDropped\":" << s.aiDropped
       << "}";
    return ss.str();
}

void EglRenderer::release() {
    destroyWindowSurface();

    if (display_ != EGL_NO_DISPLAY && context_ != EGL_NO_CONTEXT && pbufferSurface_ != EGL_NO_SURFACE) {
        eglMakeCurrent(display_, pbufferSurface_, pbufferSurface_, context_);
        pipeline_.release();
        if (vbo_) { glDeleteBuffers(1, &vbo_); vbo_ = 0; }
        if (oesTex_) { glDeleteTextures(1, &oesTex_); oesTex_ = 0; }
        if (program_) { glDeleteProgram(program_); program_ = 0; }
        eglMakeCurrent(display_, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
    }

    if (pbufferSurface_ != EGL_NO_SURFACE) {
        eglDestroySurface(display_, pbufferSurface_);
        pbufferSurface_ = EGL_NO_SURFACE;
    }
    if (context_ != EGL_NO_CONTEXT) {
        eglDestroyContext(display_, context_);
        context_ = EGL_NO_CONTEXT;
    }
    if (display_ != EGL_NO_DISPLAY) {
        eglTerminate(display_);
        display_ = EGL_NO_DISPLAY;
    }
    config_ = nullptr;
    presentationTimeFn_ = nullptr;
}

} // namespace lilac
