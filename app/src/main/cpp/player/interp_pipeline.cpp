#include "interp_pipeline.h"
#include "gles_shaders.h"

#include <android/log.h>
#include <algorithm>
#include <cmath>
#include <cstring>
#include <ctime>
#include <vector>

#define LOG_TAG "LilacGlInterp"
#define LOGI(...) __android_log_print(ANDROID_LOG_INFO, LOG_TAG, __VA_ARGS__)
#define LOGW(...) __android_log_print(ANDROID_LOG_WARN, LOG_TAG, __VA_ARGS__)
#define LOGE(...) __android_log_print(ANDROID_LOG_ERROR, LOG_TAG, __VA_ARGS__)

namespace lilac {

namespace {

PFNEGLGETNATIVECLIENTBUFFERANDROIDPROC pEglGetNativeClientBuffer = nullptr;
PFNEGLCREATEIMAGEKHRPROC pEglCreateImageKHR = nullptr;
PFNEGLDESTROYIMAGEKHRPROC pEglDestroyImageKHR = nullptr;
PFNGLEGLIMAGETARGETTEXTURE2DOESPROC pGlEglImageTargetTexture2DOES = nullptr;
PFNEGLCREATESYNCKHRPROC pEglCreateSyncKHR = nullptr;
PFNEGLDESTROYSYNCKHRPROC pEglDestroySyncKHR = nullptr;
PFNEGLDUPNATIVEFENCEFDANDROIDPROC pEglDupNativeFenceFD = nullptr;
bool eglExtLoaded = false;

void loadEglInteropExts() {
    if (eglExtLoaded) return;
    eglExtLoaded = true;
    pEglGetNativeClientBuffer = reinterpret_cast<PFNEGLGETNATIVECLIENTBUFFERANDROIDPROC>(
        eglGetProcAddress("eglGetNativeClientBufferANDROID"));
    pEglCreateImageKHR = reinterpret_cast<PFNEGLCREATEIMAGEKHRPROC>(
        eglGetProcAddress("eglCreateImageKHR"));
    pEglDestroyImageKHR = reinterpret_cast<PFNEGLDESTROYIMAGEKHRPROC>(
        eglGetProcAddress("eglDestroyImageKHR"));
    pGlEglImageTargetTexture2DOES = reinterpret_cast<PFNGLEGLIMAGETARGETTEXTURE2DOESPROC>(
        eglGetProcAddress("glEGLImageTargetTexture2DOES"));
    pEglCreateSyncKHR = reinterpret_cast<PFNEGLCREATESYNCKHRPROC>(
        eglGetProcAddress("eglCreateSyncKHR"));
    pEglDestroySyncKHR = reinterpret_cast<PFNEGLDESTROYSYNCKHRPROC>(
        eglGetProcAddress("eglDestroySyncKHR"));
    pEglDupNativeFenceFD = reinterpret_cast<PFNEGLDUPNATIVEFENCEFDANDROIDPROC>(
        eglGetProcAddress("eglDupNativeFenceFDANDROID"));
}

bool hasAhbEglInterop() {
    return pEglGetNativeClientBuffer && pEglCreateImageKHR &&
           pEglDestroyImageKHR && pGlEglImageTargetTexture2DOES;
}

int64_t steadyNowNs() {
    timespec ts{};
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return static_cast<int64_t>(ts.tv_sec) * 1000000000LL + ts.tv_nsec;
}

GLuint compileStage(GLenum type, const char* src, std::string& err) {
    GLuint sh = glCreateShader(type);
    if (!sh) { err = "glCreateShader failed"; return 0; }
    glShaderSource(sh, 1, &src, nullptr);
    glCompileShader(sh);
    GLint ok = 0;
    glGetShaderiv(sh, GL_COMPILE_STATUS, &ok);
    if (!ok) {
        GLint len = 0;
        glGetShaderiv(sh, GL_INFO_LOG_LENGTH, &len);
        std::string log(len > 0 ? len : 1, '\0');
        if (len > 0) glGetShaderInfoLog(sh, len, nullptr, log.data());
        err = log;
        glDeleteShader(sh);
        return 0;
    }
    return sh;
}

GLuint linkGraphic(const char* vsSrc, const char* fsSrc, std::string& err) {
    GLuint vs = compileStage(GL_VERTEX_SHADER, vsSrc, err);
    if (!vs) return 0;
    GLuint fs = compileStage(GL_FRAGMENT_SHADER, fsSrc, err);
    if (!fs) { glDeleteShader(vs); return 0; }
    GLuint prog = glCreateProgram();
    glAttachShader(prog, vs);
    glAttachShader(prog, fs);
    glBindAttribLocation(prog, 0, "aPos");
    glBindAttribLocation(prog, 1, "aTex");
    glLinkProgram(prog);
    glDeleteShader(vs);
    glDeleteShader(fs);
    GLint ok = 0;
    glGetProgramiv(prog, GL_LINK_STATUS, &ok);
    if (!ok) {
        GLint len = 0;
        glGetProgramiv(prog, GL_INFO_LOG_LENGTH, &len);
        std::string log(len > 0 ? len : 1, '\0');
        if (len > 0) glGetProgramInfoLog(prog, len, nullptr, log.data());
        err = log;
        glDeleteProgram(prog);
        return 0;
    }
    return prog;
}

GLuint linkCompute(const char* csSrc, std::string& err) {
    GLuint cs = compileStage(GL_COMPUTE_SHADER, csSrc, err);
    if (!cs) return 0;
    GLuint prog = glCreateProgram();
    glAttachShader(prog, cs);
    glLinkProgram(prog);
    glDeleteShader(cs);
    GLint ok = 0;
    glGetProgramiv(prog, GL_LINK_STATUS, &ok);
    if (!ok) {
        GLint len = 0;
        glGetProgramiv(prog, GL_INFO_LOG_LENGTH, &len);
        std::string log(len > 0 ? len : 1, '\0');
        if (len > 0) glGetProgramInfoLog(prog, len, nullptr, log.data());
        err = log;
        glDeleteProgram(prog);
        return 0;
    }
    return prog;
}

inline GLuint divUp(int n, int d) {
    return static_cast<GLuint>((n + d - 1) / d);
}

} // namespace

InterpPipeline::~InterpPipeline() {
    release();
}

bool InterpPipeline::init(bool computeSupported, GLuint sharedQuadVbo, EGLDisplay eglDisplay) {
    if (initialized_) return true;
    quadVbo_ = sharedQuadVbo;
    eglDisplay_ = eglDisplay;
    loadEglInteropExts();
    for (int i = 0; i < kMaxSlots; i++) {
        slots_[i].slotId = i;
        slotCompletedGen_[i].store(0, std::memory_order_relaxed);
    }
    if (!compilePrograms(computeSupported)) {
        release();
        return false;
    }
    if (computeReady_) {
        glGenBuffers(1, &diffSsbo_);
        glBindBuffer(GL_SHADER_STORAGE_BUFFER, diffSsbo_);
        const float zeros[2] = {0.0f, 0.0f};
        glBufferData(GL_SHADER_STORAGE_BUFFER, sizeof(zeros), zeros, GL_DYNAMIC_READ);
        glBindBuffer(GL_SHADER_STORAGE_BUFFER, 0);
    }
    if (computeReady_ && eglDisplay_ != EGL_NO_DISPLAY && hasAhbEglInterop()) {
        vkReady_ = vkMe_.init();
    }
    initialized_ = true;
    LOGI("InterpPipeline ready: compute=%d, vkMe=%d, gsrGather=%d",
         computeReady_ ? 1 : 0, vkReady_ ? 1 : 0, gsrHardwareGather_ ? 1 : 0);
    return true;
}

bool InterpPipeline::compilePrograms(bool computeSupported) {
    std::string err;

    progOes_ = linkGraphic(shaders::kVsOes300, shaders::kFsOes300, err);
    if (!progOes_) {
        LOGW("OES ESSL300 failed (%s), falling back to ESSL100", err.c_str());
        progOes_ = linkGraphic(shaders::kVsOes100, shaders::kFsOes100, err);
    }
    if (!progOes_) { LOGE("OES shader failed: %s", err.c_str()); return false; }

    progBlit_ = linkGraphic(shaders::kVsQuad300, shaders::kFsBlit300, err);
    progDownBox_ = linkGraphic(shaders::kVsQuad300, shaders::kFsDownBox300, err);
    progDown2_ = linkGraphic(shaders::kVsQuad300, shaders::kFsDown2, err);
    progDown4_ = linkGraphic(shaders::kVsQuad300, shaders::kFsDown4, err);
    progInterp_ = linkGraphic(shaders::kVsQuad300, shaders::kFsInterp300, err);
    progRifeUhd_ = linkGraphic(shaders::kVsQuad300, shaders::kFsRifeUhd300, err);
    if (!progBlit_ || !progDownBox_ || !progDown2_ || !progDown4_ || !progInterp_ || !progRifeUhd_) {
        LOGE("Core fragment shader failed: %s", err.c_str());
        return false;
    }

    if (computeSupported) {
        progGsr_ = linkGraphic(shaders::kVsQuad310, shaders::kFsGsr310, err);
        if (progGsr_) {
            gsrHardwareGather_ = true;
        } else {
            LOGW("SGSR 310 hardware gather failed (%s), falling back to 300", err.c_str());
        }
    }
    if (!progGsr_) {
        progGsr_ = linkGraphic(shaders::kVsQuad300, shaders::kFsGsr300, err);
        gsrHardwareGather_ = false;
    }
    if (!progGsr_) {
        LOGE("SGSR shader failed: %s", err.c_str());
        return false;
    }

    progCleanupWm_ = linkGraphic(shaders::kVsQuad300, shaders::kFsCleanupWatermark300, err);
    progCleanupText_ = linkGraphic(shaders::kVsQuad300, shaders::kFsCleanupText300, err);
    progCleanupDilate_ = linkGraphic(shaders::kVsQuad300, shaders::kFsCleanupDilate300, err);
    progCleanupFill_ = linkGraphic(shaders::kVsQuad300, shaders::kFsCleanupFill300, err);
    if (!progCleanupWm_ || !progCleanupText_ || !progCleanupDilate_ || !progCleanupFill_) {
        LOGW("Cleanup shader failed (%s); native cleanup disabled", err.c_str());
        auto del = [](GLuint& p) { if (p) { glDeleteProgram(p); p = 0; } };
        del(progCleanupWm_); del(progCleanupText_); del(progCleanupDilate_); del(progCleanupFill_);
    }

    if (computeSupported) {
        progCsDiff_ = linkCompute(shaders::kCsDiffReduce, err);
        if (!progCsDiff_) LOGW("CS_DIFF failed: %s", err.c_str());
        progCsCoarse_ = progCsDiff_ ? linkCompute(shaders::kCsCoarse, err) : 0;
        if (progCsDiff_ && !progCsCoarse_) LOGW("CS_COARSE failed: %s", err.c_str());
        progCsFine_ = progCsCoarse_ ? linkCompute(shaders::kCsFine, err) : 0;
        if (progCsCoarse_ && !progCsFine_) LOGW("CS_FINE failed: %s", err.c_str());
        progCsMedian_ = progCsFine_ ? linkCompute(shaders::kCsMedian, err) : 0;
        if (progCsFine_ && !progCsMedian_) LOGW("CS_MEDIAN failed: %s", err.c_str());
        progCsRefine_ = progCsMedian_ ? linkCompute(shaders::kCsRefine, err) : 0;
        if (progCsMedian_ && !progCsRefine_) LOGW("CS_REFINE failed: %s", err.c_str());
        progCsConf_ = progCsRefine_ ? linkCompute(shaders::kCsConfidence, err) : 0;
        if (progCsRefine_ && !progCsConf_) LOGW("CS_CONF failed: %s", err.c_str());
        progCsJbu_ = progCsConf_ ? linkCompute(shaders::kCsFlowJbu, err) : 0;
        if (progCsConf_ && !progCsJbu_) LOGW("CS_JBU failed: %s", err.c_str());
        computeReady_ = (progCsDiff_ && progCsCoarse_ && progCsFine_ && progCsMedian_ && progCsRefine_ && progCsConf_ && progCsJbu_);
        if (!computeReady_) {
            if (progCsDiff_) { glDeleteProgram(progCsDiff_); progCsDiff_ = 0; }
            if (progCsCoarse_) { glDeleteProgram(progCsCoarse_); progCsCoarse_ = 0; }
            if (progCsFine_) { glDeleteProgram(progCsFine_); progCsFine_ = 0; }
            if (progCsMedian_) { glDeleteProgram(progCsMedian_); progCsMedian_ = 0; }
            if (progCsRefine_) { glDeleteProgram(progCsRefine_); progCsRefine_ = 0; }
            if (progCsConf_) { glDeleteProgram(progCsConf_); progCsConf_ = 0; }
            if (progCsJbu_) { glDeleteProgram(progCsJbu_); progCsJbu_ = 0; }
        }
    }

    // Cache uniform locations
    locOesPos_ = glGetAttribLocation(progOes_, "aPos");
    locOesTex_ = glGetAttribLocation(progOes_, "aTex");
    locOesMat_ = glGetUniformLocation(progOes_, "uStMatrix");
    locOesSamp_ = glGetUniformLocation(progOes_, "uVideoTex");

    locBlitSamp_ = glGetUniformLocation(progBlit_, "src");
    locDownBoxSamp_ = glGetUniformLocation(progDownBox_, "src");
    locDownBoxStep_ = glGetUniformLocation(progDownBox_, "uStep");

    locDown2Src_ = glGetUniformLocation(progDown2_, "src");
    locDown2Texel_ = glGetUniformLocation(progDown2_, "srcTexel");
    locDown2Rgb_ = glGetUniformLocation(progDown2_, "rgb");

    locDown4Src_ = glGetUniformLocation(progDown4_, "src");
    locDown4Texel_ = glGetUniformLocation(progDown4_, "srcTexel");

    locInterpPrev_ = glGetUniformLocation(progInterp_, "prevF");
    locInterpCurr_ = glGetUniformLocation(progInterp_, "currF");
    locInterpFlowBwdUp_ = glGetUniformLocation(progInterp_, "flowBwdUp");
    locInterpFlowFwdUp_ = glGetUniformLocation(progInterp_, "flowFwdUp");
    locInterpT_ = glGetUniformLocation(progInterp_, "t");
    locInterpTexel_ = glGetUniformLocation(progInterp_, "texel");
    locInterpMaskP1_ = glGetUniformLocation(progInterp_, "uMaskP1");
    locInterpMaskP2_ = glGetUniformLocation(progInterp_, "uMaskP2");

    locRifePrev_ = glGetUniformLocation(progRifeUhd_, "prevF");
    locRifeCurr_ = glGetUniformLocation(progRifeUhd_, "currF");
    locRifeFlow_ = glGetUniformLocation(progRifeUhd_, "aiFlow");
    locRifeMask_ = glGetUniformLocation(progRifeUhd_, "aiMask");
    locRifeT_ = glGetUniformLocation(progRifeUhd_, "t");
    locRifeTexel_ = glGetUniformLocation(progRifeUhd_, "texel");

    locGsrVp_ = glGetUniformLocation(progGsr_, "ViewportInfo");
    locGsrSamp_ = glGetUniformLocation(progGsr_, "ps0");
    locGsrThresh_ = glGetUniformLocation(progGsr_, "EdgeThreshold");
    locGsrSharp_ = glGetUniformLocation(progGsr_, "EdgeSharpness");

    if (progCleanupWm_) {
        locWmSrc_ = glGetUniformLocation(progCleanupWm_, "uSrc");
        locWmMask_ = glGetUniformLocation(progCleanupWm_, "uMask");
        locWmSize_ = glGetUniformLocation(progCleanupWm_, "uSize");
        locWmRects_ = glGetUniformLocation(progCleanupWm_, "uRects");
        locWmCount_ = glGetUniformLocation(progCleanupWm_, "uRectCount");
        locWmMode_ = glGetUniformLocation(progCleanupWm_, "uMode");
        locWmBox_ = glGetUniformLocation(progCleanupWm_, "uMaskBox");
        locWmPreview_ = glGetUniformLocation(progCleanupWm_, "uPreview");

        locTxtSrc_ = glGetUniformLocation(progCleanupText_, "uSrc");
        locTxtSize_ = glGetUniformLocation(progCleanupText_, "uSize");
        locTxtRects_ = glGetUniformLocation(progCleanupText_, "uRects");
        locTxtCount_ = glGetUniformLocation(progCleanupText_, "uRectCount");

        locDilText_ = glGetUniformLocation(progCleanupDilate_, "uText");
        locDilSize_ = glGetUniformLocation(progCleanupDilate_, "uSize");
        locDilRects_ = glGetUniformLocation(progCleanupDilate_, "uRects");
        locDilCount_ = glGetUniformLocation(progCleanupDilate_, "uRectCount");

        locFillSrc_ = glGetUniformLocation(progCleanupFill_, "uSrc");
        locFillText_ = glGetUniformLocation(progCleanupFill_, "uText");
        locFillSize_ = glGetUniformLocation(progCleanupFill_, "uSize");
        locFillRects_ = glGetUniformLocation(progCleanupFill_, "uRects");
        locFillCount_ = glGetUniformLocation(progCleanupFill_, "uRectCount");
        locFillPreview_ = glGetUniformLocation(progCleanupFill_, "uPreview");
    }

    if (computeReady_) {
        locDiffPrev_ = glGetUniformLocation(progCsDiff_, "prevL");
        locDiffCurr_ = glGetUniformLocation(progCsDiff_, "currL");

        locCoarsePrev_ = glGetUniformLocation(progCsCoarse_, "prevL");
        locCoarseCurr_ = glGetUniformLocation(progCsCoarse_, "currL");
        locCoarseTemp_ = glGetUniformLocation(progCsCoarse_, "temporal");
        locCoarseInv_ = glGetUniformLocation(progCsCoarse_, "invSize");
        locCoarseOut_ = glGetUniformLocation(progCsCoarse_, "outSize");
        locCoarseTMax_ = glGetUniformLocation(progCsCoarse_, "tempMax");
        locCoarseUseT_ = glGetUniformLocation(progCsCoarse_, "useTemporal");

        locFinePrev_ = glGetUniformLocation(progCsFine_, "prevL");
        locFineCurr_ = glGetUniformLocation(progCsFine_, "currL");
        locFineCoarse_ = glGetUniformLocation(progCsFine_, "coarse");
        locFineTemp_ = glGetUniformLocation(progCsFine_, "temporal");
        locFineInv_ = glGetUniformLocation(progCsFine_, "invSize");
        locFineQMax_ = glGetUniformLocation(progCsFine_, "qMax");
        locFineOut_ = glGetUniformLocation(progCsFine_, "outSize");
        locFineCMax_ = glGetUniformLocation(progCsFine_, "coarseMax");
        locFineTMax_ = glGetUniformLocation(progCsFine_, "tempMax");
        locFineUseT_ = glGetUniformLocation(progCsFine_, "useTemporal");

        locMedRaw_ = glGetUniformLocation(progCsMedian_, "rawField");
        locMedMax_ = glGetUniformLocation(progCsMedian_, "rawMax");

        locRefPrev_ = glGetUniformLocation(progCsRefine_, "prevL");
        locRefCurr_ = glGetUniformLocation(progCsRefine_, "currL");
        locRefField_ = glGetUniformLocation(progCsRefine_, "field");
        locRefInv_ = glGetUniformLocation(progCsRefine_, "invSize");
        locRefOut_ = glGetUniformLocation(progCsRefine_, "outSize");

        locConfPri_ = glGetUniformLocation(progCsConf_, "fieldPrimary");
        locConfOth_ = glGetUniformLocation(progCsConf_, "fieldOther");
        locConfOut_ = glGetUniformLocation(progCsConf_, "outSize");
        locConfFwd_ = glGetUniformLocation(progCsConf_, "isForward");
        locConfP1_ = glGetUniformLocation(progCsConf_, "uConfP1");
        locConfP2_ = glGetUniformLocation(progCsConf_, "uConfP2");

        locJbuFlow_ = glGetUniformLocation(progCsJbu_, "flowIn");
        locJbuColor_ = glGetUniformLocation(progCsJbu_, "guideColor");
        locJbuInvOut_ = glGetUniformLocation(progCsJbu_, "invOutSize");
        locJbuOut_ = glGetUniformLocation(progCsJbu_, "outSize");
        locJbuInMax_ = glGetUniformLocation(progCsJbu_, "inMax");
    }

    return true;
}

InterpPipeline::TexFbo InterpPipeline::createTexFbo(
    int w, int h, GLenum internalFmt, GLenum fmt, GLenum type, GLenum filter) {
    TexFbo out{};
    out.w = w;
    out.h = h;
    glGenTextures(1, &out.tex);
    glBindTexture(GL_TEXTURE_2D, out.tex);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, filter);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, filter);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
    glTexImage2D(GL_TEXTURE_2D, 0, internalFmt, w, h, 0, fmt, type, nullptr);
    glGenFramebuffers(1, &out.fbo);
    glBindFramebuffer(GL_FRAMEBUFFER, out.fbo);
    glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, out.tex, 0);
    glBindFramebuffer(GL_FRAMEBUFFER, 0);
    glBindTexture(GL_TEXTURE_2D, 0);
    return out;
}

GLuint InterpPipeline::createStorageTex(int w, int h, GLenum internalFmt, GLenum filter) {
    GLuint tex = 0;
    glGenTextures(1, &tex);
    glBindTexture(GL_TEXTURE_2D, tex);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, filter);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, filter);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
    glTexStorage2D(GL_TEXTURE_2D, 1, internalFmt, w, h);
    glBindTexture(GL_TEXTURE_2D, 0);
    return tex;
}

void InterpPipeline::destroyTexFbo(TexFbo& t) {
    if (t.fbo) { glDeleteFramebuffers(1, &t.fbo); t.fbo = 0; }
    if (t.tex) { glDeleteTextures(1, &t.tex); t.tex = 0; }
    if (t.eglImg != EGL_NO_IMAGE_KHR && eglDisplay_ != EGL_NO_DISPLAY && pEglDestroyImageKHR) {
        pEglDestroyImageKHR(eglDisplay_, t.eglImg);
        t.eglImg = EGL_NO_IMAGE_KHR;
    }
    if (t.ahb) {
        AHardwareBuffer_release(t.ahb);
        t.ahb = nullptr;
    }
    t.w = t.h = 0;
}

void InterpPipeline::destroyAhbTex(AhbTex& t) {
    if (t.tex) { glDeleteTextures(1, &t.tex); t.tex = 0; }
    if (t.eglImg != EGL_NO_IMAGE_KHR && eglDisplay_ != EGL_NO_DISPLAY && pEglDestroyImageKHR) {
        pEglDestroyImageKHR(eglDisplay_, t.eglImg);
        t.eglImg = EGL_NO_IMAGE_KHR;
    }
    if (t.ahb) {
        AHardwareBuffer_release(t.ahb);
        t.ahb = nullptr;
    }
}

InterpPipeline::TexFbo InterpPipeline::createAhbTexFbo(int w, int h, GLenum filter) {
    TexFbo out{};
    if (!hasAhbEglInterop() || eglDisplay_ == EGL_NO_DISPLAY) return out;
    AHardwareBuffer_Desc desc{};
    desc.width = static_cast<uint32_t>(w);
    desc.height = static_cast<uint32_t>(h);
    desc.layers = 1;
    desc.format = AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM;
    desc.usage = AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE | AHARDWAREBUFFER_USAGE_GPU_COLOR_OUTPUT;
    if (AHardwareBuffer_allocate(&desc, &out.ahb) != 0 || !out.ahb) return out;

    EGLClientBuffer clientBuf = pEglGetNativeClientBuffer(out.ahb);
    const EGLint imgAttribs[] = {EGL_IMAGE_PRESERVED_KHR, EGL_TRUE, EGL_NONE};
    out.eglImg = pEglCreateImageKHR(eglDisplay_, EGL_NO_CONTEXT, EGL_NATIVE_BUFFER_ANDROID, clientBuf, imgAttribs);
    if (out.eglImg == EGL_NO_IMAGE_KHR) {
        destroyTexFbo(out);
        return out;
    }

    glGenTextures(1, &out.tex);
    glBindTexture(GL_TEXTURE_2D, out.tex);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, filter);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, filter);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
    pGlEglImageTargetTexture2DOES(GL_TEXTURE_2D, out.eglImg);

    glGenFramebuffers(1, &out.fbo);
    glBindFramebuffer(GL_FRAMEBUFFER, out.fbo);
    glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, out.tex, 0);
    const GLenum status = glCheckFramebufferStatus(GL_FRAMEBUFFER);
    glBindFramebuffer(GL_FRAMEBUFFER, 0);
    glBindTexture(GL_TEXTURE_2D, 0);
    if (status != GL_FRAMEBUFFER_COMPLETE) {
        LOGW("AHB FBO incomplete (0x%x) for %dx%d", status, w, h);
        destroyTexFbo(out);
        return out;
    }
    out.w = w;
    out.h = h;
    return out;
}

InterpPipeline::AhbTex InterpPipeline::createAhbFlowTex(int w, int h) {
    AhbTex out{};
    if (!hasAhbEglInterop() || eglDisplay_ == EGL_NO_DISPLAY) return out;
    AHardwareBuffer_Desc desc{};
    desc.width = static_cast<uint32_t>(w);
    desc.height = static_cast<uint32_t>(h);
    desc.layers = 1;
    desc.format = AHARDWAREBUFFER_FORMAT_R16G16B16A16_FLOAT;
    desc.usage = AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE | AHARDWAREBUFFER_USAGE_GPU_COLOR_OUTPUT;
    if (AHardwareBuffer_allocate(&desc, &out.ahb) != 0 || !out.ahb) return out;

    EGLClientBuffer clientBuf = pEglGetNativeClientBuffer(out.ahb);
    const EGLint imgAttribs[] = {EGL_IMAGE_PRESERVED_KHR, EGL_TRUE, EGL_NONE};
    out.eglImg = pEglCreateImageKHR(eglDisplay_, EGL_NO_CONTEXT, EGL_NATIVE_BUFFER_ANDROID, clientBuf, imgAttribs);
    if (out.eglImg == EGL_NO_IMAGE_KHR) {
        destroyAhbTex(out);
        return out;
    }

    glGenTextures(1, &out.tex);
    glBindTexture(GL_TEXTURE_2D, out.tex);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
    pGlEglImageTargetTexture2DOES(GL_TEXTURE_2D, out.eglImg);
    glBindTexture(GL_TEXTURE_2D, 0);
    return out;
}

int InterpPipeline::createGlFenceFd() {
    if (eglDisplay_ != EGL_NO_DISPLAY && pEglCreateSyncKHR && pEglDestroySyncKHR && pEglDupNativeFenceFD) {
        EGLSyncKHR sync = pEglCreateSyncKHR(eglDisplay_, EGL_SYNC_NATIVE_FENCE_ANDROID, nullptr);
        if (sync != EGL_NO_SYNC_KHR) {
            glFlush();
            int fd = pEglDupNativeFenceFD(eglDisplay_, sync);
            pEglDestroySyncKHR(eglDisplay_, sync);
            if (fd >= 0) return fd;
        }
    }
    glFinish();
    return -1;
}

void InterpPipeline::freeAiTargets() {
    if (aiFence_) { glDeleteSync(aiFence_); aiFence_ = nullptr; }
    if (aiPbo_) { glDeleteBuffers(1, &aiPbo_); aiPbo_ = 0; }
    if (aiOutTex_) { glDeleteTextures(1, &aiOutTex_); aiOutTex_ = 0; }
    for (int i = 0; i < 2; i++) {
        destroyTexFbo(aiIn_[i]);
        if (aiTmpField_[i]) { glDeleteTextures(1, &aiTmpField_[i]); aiTmpField_[i] = 0; }
    }
    for (int i = 0; i < 3; i++) {
        destroyTexFbo(aiPyr_[i].h);
        destroyTexFbo(aiPyr_[i].q);
        destroyTexFbo(aiPyr_[i].s);
    }
    for (auto& slot : slots_) {
        if (slot.aiFlowTex) { glDeleteTextures(1, &slot.aiFlowTex); slot.aiFlowTex = 0; }
        if (slot.aiMaskTex) { glDeleteTextures(1, &slot.aiMaskTex); slot.aiMaskTex = 0; }
        slot.aiReady = false;
        slot.aiSceneCut = false;
        slot.aiJobId = 0;
    }
    aiInW_ = aiInH_ = 0;
    aiState_ = 0;
    aiPending_ = false;
    aiHealthyStreak_ = 0;
    aiJobId_ = 0;
    aiUploadScratch_.clear();
}

void InterpPipeline::ensureAiTargets() {
    if (videoW_ <= 0 || videoH_ <= 0 || opts_.aiMode <= 0) return;
    const int reqW = std::max(64, opts_.aiInW);
    const int reqH = std::max(64, opts_.aiInH);
    if (aiInW_ != reqW || aiInH_ != reqH) {
        if (aiFence_) { glDeleteSync(aiFence_); aiFence_ = nullptr; }
        if (aiPbo_) { glDeleteBuffers(1, &aiPbo_); aiPbo_ = 0; }
        for (int i = 0; i < 2; i++) destroyTexFbo(aiIn_[i]);
        for (auto& slot : slots_) {
            if (slot.aiFlowTex) { glDeleteTextures(1, &slot.aiFlowTex); slot.aiFlowTex = 0; }
            if (slot.aiMaskTex) { glDeleteTextures(1, &slot.aiMaskTex); slot.aiMaskTex = 0; }
            slot.aiReady = false;
            slot.aiJobId = 0;
        }
        aiInW_ = reqW;
        aiInH_ = reqH;
        aiState_ = 0;
        aiPending_ = false;
        aiJobId_ = 0;
        for (int i = 0; i < 2; i++) {
            aiIn_[i] = createTexFbo(aiInW_, aiInH_, GL_RGBA8, GL_RGBA, GL_UNSIGNED_BYTE, GL_LINEAR);
        }
        glGenBuffers(1, &aiPbo_);
        glBindBuffer(GL_PIXEL_PACK_BUFFER, aiPbo_);
        glBufferData(GL_PIXEL_PACK_BUFFER, static_cast<GLsizeiptr>(aiInW_) * aiInH_ * 4 * 2, nullptr, GL_STREAM_READ);
        glBindBuffer(GL_PIXEL_PACK_BUFFER, 0);

        for (auto& slot : slots_) {
            glGenTextures(1, &slot.aiFlowTex);
            glBindTexture(GL_TEXTURE_2D, slot.aiFlowTex);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
            glTexImage2D(GL_TEXTURE_2D, 0, GL_RGBA16F, aiInW_, aiInH_, 0, GL_RGBA, GL_FLOAT, nullptr);

            glGenTextures(1, &slot.aiMaskTex);
            glBindTexture(GL_TEXTURE_2D, slot.aiMaskTex);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
            glTexImage2D(GL_TEXTURE_2D, 0, GL_R8, aiInW_, aiInH_, 0, GL_RED, GL_UNSIGNED_BYTE, nullptr);
        }
        glBindTexture(GL_TEXTURE_2D, 0);
    }
}

void InterpPipeline::setAiOptions(int mode, int inW, int inH, bool gsr) {
    const int clampedMode = std::clamp(mode, 0, 2);
    const bool changed = (opts_.aiMode != clampedMode) || (opts_.aiInW != inW) || (opts_.aiInH != inH);
    opts_.aiMode = clampedMode;
    if (inW > 0 && inH > 0) {
        opts_.aiInW = inW;
        opts_.aiInH = inH;
    }
    opts_.aiGsr = gsr;
    if (changed) {
        if (aiFence_) { glDeleteSync(aiFence_); aiFence_ = nullptr; }
        aiState_ = 0;
        aiPending_ = false;
        aiHealthyStreak_ = 0;
        aiJobId_ = 0;
        for (auto& slot : slots_) {
            slot.aiReady = false;
            slot.aiSceneCut = false;
            slot.aiJobId = 0;
        }
        if (opts_.aiMode == 0) {
            freeAiTargets();
        }
        lastPresentedPhase_ = -1.0;
    }
}

void InterpPipeline::freeVideoTargets() {
    freeAiTargets();
    vkMe_.clearTargets();
    for (int i = 0; i < kMaxSlots; i++) {
        auto& slot = slots_[i];
        slot.slotId = i;
        destroyTexFbo(slot.color);
        if (slot.fieldTex) { glDeleteTextures(1, &slot.fieldTex); slot.fieldTex = 0; }
        if (slot.fieldFwdTex) { glDeleteTextures(1, &slot.fieldFwdTex); slot.fieldFwdTex = 0; }
        if (slot.flowUpTex) { glDeleteTextures(1, &slot.flowUpTex); slot.flowUpTex = 0; }
        if (slot.flowFwdUpTex) { glDeleteTextures(1, &slot.flowFwdUpTex); slot.flowFwdUpTex = 0; }
        destroyAhbTex(slot.vkFlowUp);
        destroyAhbTex(slot.vkFlowFwdUp);
        slot.mediaTime = 0.0;
        slot.matched = false;
        slot.matchedByVk = false;
        slot.expectedGen = 0;
        slotCompletedGen_[i].store(0, std::memory_order_relaxed);
    }
    destroyTexFbo(staging_);
    destroyTexFbo(mid_);
    destroyTexFbo(cleanupA_);
    destroyTexFbo(cleanupText_);
    destroyTexFbo(cleanupWide_);
    for (int i = 0; i < 2; i++) {
        destroyTexFbo(lumaH_[i]);
        destroyTexFbo(lumaQ_[i]);
        destroyTexFbo(lumaS_[i]);
    }
    if (coarseTex_) { glDeleteTextures(1, &coarseTex_); coarseTex_ = 0; }
    if (rawTex_) { glDeleteTextures(1, &rawTex_); rawTex_ = 0; }
    if (smoothTex_) { glDeleteTextures(1, &smoothTex_); smoothTex_ = 0; }
    videoW_ = videoH_ = 0;
    reset();
}

void InterpPipeline::allocateForVideo(int w, int h) {
    if (w <= 0 || h <= 0) return;
    if (w == videoW_ && h == videoH_) return;
    freeVideoTargets();

    videoW_ = w;
    videoH_ = h;
    hw_ = std::max(1, (w + 1) / 2);
    hh_ = std::max(1, (h + 1) / 2);
    qw_ = std::max(1, (w + 3) / 4);
    qh_ = std::max(1, (h + 3) / 4);
    sw_ = std::max(1, (qw_ + 3) / 4);
    sh_ = std::max(1, (qh_ + 3) / 4);
    bw_ = std::max(1, (w + 7) / 8);
    bh_ = std::max(1, (h + 7) / 8);

    staging_ = createTexFbo(w, h, GL_RGBA8, GL_RGBA, GL_UNSIGNED_BYTE, GL_LINEAR);

    bool ahbOk = vkReady_;
    if (ahbOk) {
        VkSharedHandles sh{};
        sh.videoW = w; sh.videoH = h;
        sh.hw = hw_; sh.hh = hh_;
        sh.qw = qw_; sh.qh = qh_;
        sh.sw = sw_; sh.sh = sh_;
        sh.bw = bw_; sh.bh = bh_;

        for (int i = 0; i < 2 && ahbOk; i++) {
            lumaH_[i] = createAhbTexFbo(hw_, hh_, GL_LINEAR);
            lumaQ_[i] = createAhbTexFbo(qw_, qh_, GL_LINEAR);
            lumaS_[i] = createAhbTexFbo(sw_, sh_, GL_LINEAR);
            ahbOk = (lumaH_[i].ahb && lumaQ_[i].ahb && lumaS_[i].ahb);
            sh.lumaH[i] = lumaH_[i].ahb;
            sh.lumaQ[i] = lumaQ_[i].ahb;
            sh.lumaS[i] = lumaS_[i].ahb;
        }
        for (int i = 0; i < kMaxSlots && ahbOk; i++) {
            slots_[i].slotId = i;
            slots_[i].color = createAhbTexFbo(w, h, GL_LINEAR);
            slots_[i].vkFlowUp = createAhbFlowTex(qw_, qh_);
            slots_[i].vkFlowFwdUp = createAhbFlowTex(qw_, qh_);
            ahbOk = (slots_[i].color.ahb && slots_[i].vkFlowUp.ahb && slots_[i].vkFlowFwdUp.ahb);
            sh.slotColor[i] = slots_[i].color.ahb;
            sh.slotFlowUp[i] = slots_[i].vkFlowUp.ahb;
            sh.slotFlowFwdUp[i] = slots_[i].vkFlowFwdUp.ahb;
        }
        if (ahbOk) {
            ahbOk = vkMe_.configureTargets(sh);
        }
        if (!ahbOk) {
            LOGW("AHB/Vulkan target setup failed; falling back to GLES-only textures");
            vkMe_.clearTargets();
            for (int i = 0; i < 2; i++) {
                destroyTexFbo(lumaH_[i]);
                destroyTexFbo(lumaQ_[i]);
                destroyTexFbo(lumaS_[i]);
            }
            for (int i = 0; i < kMaxSlots; i++) {
                destroyTexFbo(slots_[i].color);
                destroyAhbTex(slots_[i].vkFlowUp);
                destroyAhbTex(slots_[i].vkFlowFwdUp);
            }
        }
    }

    for (int i = 0; i < kMaxSlots; i++) {
        auto& slot = slots_[i];
        slot.slotId = i;
        if (!slot.color.tex) {
            slot.color = createTexFbo(w, h, GL_RGBA8, GL_RGBA, GL_UNSIGNED_BYTE, GL_LINEAR);
        }
        if (computeReady_) {
            slot.fieldTex = createStorageTex(bw_, bh_, GL_RGBA16F, GL_NEAREST);
            slot.fieldFwdTex = createStorageTex(bw_, bh_, GL_RGBA16F, GL_NEAREST);
            slot.flowUpTex = createStorageTex(qw_, qh_, GL_RGBA16F, GL_LINEAR);
            slot.flowFwdUpTex = createStorageTex(qw_, qh_, GL_RGBA16F, GL_LINEAR);
        }
        slot.mediaTime = 0.0;
        slot.matched = false;
        slot.matchedByVk = false;
        slot.expectedGen = 0;
    }
    if (computeReady_) {
        for (int i = 0; i < 2; i++) {
            if (!lumaH_[i].tex) lumaH_[i] = createTexFbo(hw_, hh_, GL_R8, GL_RED, GL_UNSIGNED_BYTE, GL_LINEAR);
            if (!lumaQ_[i].tex) lumaQ_[i] = createTexFbo(qw_, qh_, GL_R8, GL_RED, GL_UNSIGNED_BYTE, GL_LINEAR);
            if (!lumaS_[i].tex) lumaS_[i] = createTexFbo(sw_, sh_, GL_R8, GL_RED, GL_UNSIGNED_BYTE, GL_LINEAR);
        }
        coarseTex_ = createStorageTex(sw_, sh_, GL_RGBA16F, GL_NEAREST);
        rawTex_ = createStorageTex(bw_, bh_, GL_RGBA16F, GL_NEAREST);
        smoothTex_ = createStorageTex(bw_, bh_, GL_RGBA16F, GL_NEAREST);
    }
    if (opts_.upscaleMode != 0) {
        ensureMidTarget();
    }
    LOGI("Allocated video targets %dx%d (blocks=%dx%d, coarse=%dx%d, vkAhb=%d)",
         w, h, bw_, bh_, sw_, sh_, ahbOk ? 1 : 0);
}

void InterpPipeline::ensureMidTarget() {
    if (videoW_ > 0 && videoH_ > 0 && mid_.tex == 0) {
        mid_ = createTexFbo(videoW_, videoH_, GL_RGBA8, GL_RGBA, GL_UNSIGNED_BYTE, GL_LINEAR);
    }
}

void InterpPipeline::ensureCleanupTargets() {
    if (videoW_ <= 0 || videoH_ <= 0) return;
    if (cleanupA_.tex == 0) {
        cleanupA_ = createTexFbo(videoW_, videoH_, GL_RGBA8, GL_RGBA, GL_UNSIGNED_BYTE, GL_LINEAR);
    }
    if (cleanup_.eraseEnabled && cleanup_.eraseRectCount > 0) {
        if (cleanupText_.tex == 0) {
            cleanupText_ = createTexFbo(hw_, hh_, GL_R8, GL_RED, GL_UNSIGNED_BYTE, GL_LINEAR);
        }
        if (cleanupWide_.tex == 0) {
            cleanupWide_ = createTexFbo(hw_, hh_, GL_R8, GL_RED, GL_UNSIGNED_BYTE, GL_LINEAR);
        }
    }
}

void InterpPipeline::setCleanupConfig(const CleanupConfig& cfg) {
    const bool keepMask = cleanup_.hasMaskTex;
    const float prevBox[4] = {cleanup_.maskBox[0], cleanup_.maskBox[1], cleanup_.maskBox[2], cleanup_.maskBox[3]};
    cleanup_ = cfg;
    cleanup_.hasMaskTex = keepMask;
    std::memcpy(cleanup_.maskBox, prevBox, sizeof(prevBox));
    lastPresentedPhase_ = -1.0;
}

void InterpPipeline::setCleanupMask(int w, int h, const float box[4], const uint8_t* rgba, size_t len) {
    if (w <= 0 || h <= 0 || !rgba || len < static_cast<size_t>(w) * static_cast<size_t>(h) * 4u) {
        cleanup_.hasMaskTex = false;
        if (cleanupMaskTex_) {
            glDeleteTextures(1, &cleanupMaskTex_);
            cleanupMaskTex_ = 0;
        }
        lastPresentedPhase_ = -1.0;
        return;
    }
    if (!cleanupMaskTex_) {
        glGenTextures(1, &cleanupMaskTex_);
    }
    glBindTexture(GL_TEXTURE_2D, cleanupMaskTex_);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
    glPixelStorei(GL_UNPACK_ALIGNMENT, 1);
    glTexImage2D(GL_TEXTURE_2D, 0, GL_RGBA8, w, h, 0, GL_RGBA, GL_UNSIGNED_BYTE, rgba);
    glPixelStorei(GL_UNPACK_ALIGNMENT, 4);
    glBindTexture(GL_TEXTURE_2D, 0);
    std::memcpy(cleanup_.maskBox, box, 4 * sizeof(float));
    cleanup_.hasMaskTex = true;
    lastPresentedPhase_ = -1.0;
    LOGI("Uploaded native watermark mask %dx%d (box=%.3f,%.3f %.3fx%.3f)",
         w, h, box[0], box[1], box[2], box[3]);
}

void InterpPipeline::applyCleanup(TexFbo& target) {
    if (!progCleanupWm_ || videoW_ <= 0 || videoH_ <= 0) return;
    const bool doWm = (cleanup_.wmMode == 1 && cleanup_.hasMaskTex && cleanupMaskTex_ != 0) ||
                      (cleanup_.wmMode == 2 && cleanup_.wmRectCount > 0);
    const bool doErase = cleanup_.eraseEnabled && cleanup_.eraseRectCount > 0;
    if (!doWm && !doErase) return;

    ensureCleanupTargets();
    const float fw = static_cast<float>(videoW_);
    const float fh = static_cast<float>(videoH_);

    if (doWm) {
        const TexFbo& wmDst = doErase ? cleanupA_ : target;
        glBindFramebuffer(GL_FRAMEBUFFER, wmDst.fbo);
        glUseProgram(progCleanupWm_);
        glActiveTexture(GL_TEXTURE0); glBindTexture(GL_TEXTURE_2D, staging_.tex); glUniform1i(locWmSrc_, 0);
        glActiveTexture(GL_TEXTURE1); glBindTexture(GL_TEXTURE_2D, cleanupMaskTex_); glUniform1i(locWmMask_, 1);
        glUniform2f(locWmSize_, fw, fh);
        glUniform4fv(locWmRects_, 4, cleanup_.wmRects);
        glUniform1i(locWmCount_, cleanup_.wmRectCount);
        glUniform1i(locWmMode_, cleanup_.wmMode);
        glUniform4fv(locWmBox_, 1, cleanup_.maskBox);
        glUniform1i(locWmPreview_, cleanup_.preview ? 1 : 0);
        drawQuad(progCleanupWm_, videoW_, videoH_);
        if (!doErase) {
            glBindFramebuffer(GL_FRAMEBUFFER, 0);
            return;
        }
    }

    if (doErase) {
        const TexFbo& src = doWm ? cleanupA_ : staging_;

        // Pass 1: half-res text stroke detection
        glBindFramebuffer(GL_FRAMEBUFFER, cleanupText_.fbo);
        glUseProgram(progCleanupText_);
        glActiveTexture(GL_TEXTURE0); glBindTexture(GL_TEXTURE_2D, src.tex); glUniform1i(locTxtSrc_, 0);
        glUniform2f(locTxtSize_, fw, fh);
        glUniform4fv(locTxtRects_, 4, cleanup_.eraseRects);
        glUniform1i(locTxtCount_, cleanup_.eraseRectCount);
        drawQuad(progCleanupText_, cleanupText_.w, cleanupText_.h);

        // Pass 2: half-res stroke dilation
        glBindFramebuffer(GL_FRAMEBUFFER, cleanupWide_.fbo);
        glUseProgram(progCleanupDilate_);
        glActiveTexture(GL_TEXTURE0); glBindTexture(GL_TEXTURE_2D, cleanupText_.tex); glUniform1i(locDilText_, 0);
        glUniform2f(locDilSize_, fw, fh);
        glUniform4fv(locDilRects_, 4, cleanup_.eraseRects);
        glUniform1i(locDilCount_, cleanup_.eraseRectCount);
        drawQuad(progCleanupDilate_, cleanupWide_.w, cleanupWide_.h);

        // Pass 3: full-res surrounding-color fill directly into target
        glBindFramebuffer(GL_FRAMEBUFFER, target.fbo);
        glUseProgram(progCleanupFill_);
        glActiveTexture(GL_TEXTURE0); glBindTexture(GL_TEXTURE_2D, src.tex); glUniform1i(locFillSrc_, 0);
        glActiveTexture(GL_TEXTURE1); glBindTexture(GL_TEXTURE_2D, cleanupWide_.tex); glUniform1i(locFillText_, 1);
        glUniform2f(locFillSize_, fw, fh);
        glUniform4fv(locFillRects_, 4, cleanup_.eraseRects);
        glUniform1i(locFillCount_, cleanup_.eraseRectCount);
        glUniform1i(locFillPreview_, cleanup_.preview ? 1 : 0);
        drawQuad(progCleanupFill_, videoW_, videoH_);
    }
    glBindFramebuffer(GL_FRAMEBUFFER, 0);
}

void InterpPipeline::setOptions(const InterpOptions& opts) {
    const bool dedupChanged = (opts_.dedup != opts.dedup);
    const bool interpChanged = ((opts_.targetFps > 0) != (opts.targetFps > 0));
    opts_ = opts;
    if (opts_.upscaleMode != 0 && videoW_ > 0) {
        ensureMidTarget();
    }
    if (dedupChanged || interpChanged) {
        lastPresentedPhase_ = -1.0;
        dupCount_ = 0;
        hasField_ = false;
    }
}

void InterpPipeline::reset() {
    vkMe_.flushAndWait();
    if (aiFence_) { glDeleteSync(aiFence_); aiFence_ = nullptr; }
    aiState_ = 0;
    aiPending_ = false;
    aiHealthyStreak_ = 0;
    aiJobId_ = 0;
    keyframeCount_ = 0;
    lumaCurrIdx_ = 0;
    dupCount_ = 0;
    hasField_ = false;
    hasLastRawTime_ = false;
    lastRawTime_ = 0.0;
    lastPresentedPhase_ = -1.0;
    clockValid_ = false;
    clockOffset_ = 0.0;
    clockRate_ = 1.0f;
    frameInterval_ = 1.0 / 24.0;
    rawGaps_.clear();
    for (int i = 0; i < kMaxSlots; i++) {
        slots_[i].mediaTime = 0.0;
        slots_[i].matched = false;
        slots_[i].matchedByVk = false;
        slots_[i].expectedGen = 0;
        slots_[i].aiReady = false;
        slots_[i].aiSceneCut = false;
        slots_[i].aiJobId = 0;
        slotCompletedGen_[i].store(0, std::memory_order_relaxed);
    }
}

void InterpPipeline::drawQuad(GLuint prog, int w, int h) {
    glUseProgram(prog);
    glViewport(0, 0, w, h);
    glBindBuffer(GL_ARRAY_BUFFER, quadVbo_);
    glEnableVertexAttribArray(0);
    glVertexAttribPointer(0, 2, GL_FLOAT, GL_FALSE, 4 * sizeof(float), reinterpret_cast<const void*>(0));
    glDrawArrays(GL_TRIANGLE_STRIP, 0, 4);
    glDisableVertexAttribArray(0);
    glBindBuffer(GL_ARRAY_BUFFER, 0);
}

void InterpPipeline::renderOesToFbo(GLuint oesTex, const float stMatrix[16], const TexFbo& dst) {
    glBindFramebuffer(GL_FRAMEBUFFER, dst.fbo);
    glViewport(0, 0, dst.w, dst.h);
    glUseProgram(progOes_);
    glActiveTexture(GL_TEXTURE0);
    glBindTexture(GL_TEXTURE_EXTERNAL_OES, oesTex);
    glUniform1i(locOesSamp_, 0);
    glUniformMatrix4fv(locOesMat_, 1, GL_FALSE, stMatrix);

    glBindBuffer(GL_ARRAY_BUFFER, quadVbo_);
    glEnableVertexAttribArray(static_cast<GLuint>(locOesPos_));
    glVertexAttribPointer(static_cast<GLuint>(locOesPos_), 2, GL_FLOAT, GL_FALSE, 4 * sizeof(float),
                          reinterpret_cast<const void*>(0));
    glEnableVertexAttribArray(static_cast<GLuint>(locOesTex_));
    glVertexAttribPointer(static_cast<GLuint>(locOesTex_), 2, GL_FLOAT, GL_FALSE, 4 * sizeof(float),
                          reinterpret_cast<const void*>(2 * sizeof(float)));
    glDrawArrays(GL_TRIANGLE_STRIP, 0, 4);
    glDisableVertexAttribArray(static_cast<GLuint>(locOesPos_));
    glDisableVertexAttribArray(static_cast<GLuint>(locOesTex_));
    glBindBuffer(GL_ARRAY_BUFFER, 0);
    glBindTexture(GL_TEXTURE_EXTERNAL_OES, 0);
    glBindFramebuffer(GL_FRAMEBUFFER, 0);
}

void InterpPipeline::buildLumaPyramidInto(const TexFbo& srcColor, LumaPyr& dst) {
    // 1/2 luma from RGB
    glBindFramebuffer(GL_FRAMEBUFFER, dst.h.fbo);
    glUseProgram(progDown2_);
    glActiveTexture(GL_TEXTURE0);
    glBindTexture(GL_TEXTURE_2D, srcColor.tex);
    glUniform1i(locDown2Src_, 0);
    glUniform2f(locDown2Texel_, 1.0f / static_cast<float>(srcColor.w), 1.0f / static_cast<float>(srcColor.h));
    glUniform1i(locDown2Rgb_, 1);
    drawQuad(progDown2_, dst.h.w, dst.h.h);

    // 1/4 luma from 1/2 luma
    glBindFramebuffer(GL_FRAMEBUFFER, dst.q.fbo);
    glUseProgram(progDown2_);
    glActiveTexture(GL_TEXTURE0);
    glBindTexture(GL_TEXTURE_2D, dst.h.tex);
    glUniform1i(locDown2Src_, 0);
    glUniform2f(locDown2Texel_, 1.0f / static_cast<float>(hw_), 1.0f / static_cast<float>(hh_));
    glUniform1i(locDown2Rgb_, 0);
    drawQuad(progDown2_, dst.q.w, dst.q.h);

    // 1/16 luma from 1/4 luma
    glBindFramebuffer(GL_FRAMEBUFFER, dst.s.fbo);
    glUseProgram(progDown4_);
    glActiveTexture(GL_TEXTURE0);
    glBindTexture(GL_TEXTURE_2D, dst.q.tex);
    glUniform1i(locDown4Src_, 0);
    glUniform2f(locDown4Texel_, 1.0f / static_cast<float>(qw_), 1.0f / static_cast<float>(qh_));
    drawQuad(progDown4_, dst.s.w, dst.s.h);

    glBindFramebuffer(GL_FRAMEBUFFER, 0);
}

void InterpPipeline::buildLumaPyramid(const TexFbo& srcColor, int dstIdx) {
    LumaPyr dst{lumaH_[dstIdx], lumaQ_[dstIdx], lumaS_[dstIdx]};
    buildLumaPyramidInto(srcColor, dst);
}

void InterpPipeline::runDiffReducePyr(const LumaPyr& prev, const LumaPyr& curr) {
    glUseProgram(progCsDiff_);
    glActiveTexture(GL_TEXTURE0); glBindTexture(GL_TEXTURE_2D, prev.s.tex); glUniform1i(locDiffPrev_, 0);
    glActiveTexture(GL_TEXTURE1); glBindTexture(GL_TEXTURE_2D, curr.s.tex); glUniform1i(locDiffCurr_, 1);
    glBindBufferBase(GL_SHADER_STORAGE_BUFFER, 0, diffSsbo_);
    glDispatchCompute(1, 1, 1);
    glMemoryBarrier(GL_SHADER_STORAGE_BARRIER_BIT);
}

bool InterpPipeline::isDuplicateFrame(int prevIdx, int currIdx) {
    glUseProgram(progCsDiff_);
    glActiveTexture(GL_TEXTURE0);
    glBindTexture(GL_TEXTURE_2D, lumaS_[prevIdx].tex);
    glUniform1i(locDiffPrev_, 0);
    glActiveTexture(GL_TEXTURE1);
    glBindTexture(GL_TEXTURE_2D, lumaS_[currIdx].tex);
    glUniform1i(locDiffCurr_, 1);
    glBindBufferBase(GL_SHADER_STORAGE_BUFFER, 0, diffSsbo_);
    glDispatchCompute(1, 1, 1);
    glMemoryBarrier(GL_BUFFER_UPDATE_BARRIER_BIT);

    glBindBuffer(GL_SHADER_STORAGE_BUFFER, diffSsbo_);
    const auto* ptr = static_cast<const float*>(
        glMapBufferRange(GL_SHADER_STORAGE_BUFFER, 0, 2 * sizeof(float), GL_MAP_READ_BIT));
    bool dup = false;
    if (ptr) {
        const float meanDiff = ptr[0];
        const float maxDiff = ptr[1];
        // Same thresholds as validated Stage 1 WebGL2 dedup: skips repeated 2s/3s anime frames while keeping small lip/eye motion.
        dup = (meanDiff < 0.0040f && maxDiff < 0.030f);
        glUnmapBuffer(GL_SHADER_STORAGE_BUFFER);
    }
    glBindBuffer(GL_SHADER_STORAGE_BUFFER, 0);
    return dup;
}

void InterpPipeline::runMotionEstimationPyr(
    const LumaPyr& prev, const LumaPyr& curr, GLuint temporalFieldTex, GLuint outFieldTex, bool useTemporal) {
    // Always bind diffSsbo at binding 1 so Coarse/Fine/Refine abort cleanly on GPU during global scene cuts.
    glBindBufferBase(GL_SHADER_STORAGE_BUFFER, 1, diffSsbo_);

    // 1. Coarse (1/16)
    glUseProgram(progCsCoarse_);
    glActiveTexture(GL_TEXTURE0); glBindTexture(GL_TEXTURE_2D, prev.s.tex); glUniform1i(locCoarsePrev_, 0);
    glActiveTexture(GL_TEXTURE1); glBindTexture(GL_TEXTURE_2D, curr.s.tex); glUniform1i(locCoarseCurr_, 1);
    glActiveTexture(GL_TEXTURE2); glBindTexture(GL_TEXTURE_2D, temporalFieldTex); glUniform1i(locCoarseTemp_, 2);
    glUniform2f(locCoarseInv_, 1.0f / static_cast<float>(sw_), 1.0f / static_cast<float>(sh_));
    glUniform2i(locCoarseOut_, sw_, sh_);
    glUniform2i(locCoarseTMax_, bw_ - 1, bh_ - 1);
    glUniform1i(locCoarseUseT_, useTemporal ? 1 : 0);
    glBindImageTexture(0, coarseTex_, 0, GL_FALSE, 0, GL_WRITE_ONLY, GL_RGBA16F);
    glDispatchCompute(divUp(sw_, 8), divUp(sh_, 8), 1);
    glMemoryBarrier(GL_TEXTURE_FETCH_BARRIER_BIT);

    // 2. Fine (1/8 blocks on 1/4 luma with shared-memory currL tile)
    glUseProgram(progCsFine_);
    glActiveTexture(GL_TEXTURE0); glBindTexture(GL_TEXTURE_2D, prev.q.tex); glUniform1i(locFinePrev_, 0);
    glActiveTexture(GL_TEXTURE1); glBindTexture(GL_TEXTURE_2D, curr.q.tex); glUniform1i(locFineCurr_, 1);
    glActiveTexture(GL_TEXTURE2); glBindTexture(GL_TEXTURE_2D, coarseTex_); glUniform1i(locFineCoarse_, 2);
    glActiveTexture(GL_TEXTURE3); glBindTexture(GL_TEXTURE_2D, temporalFieldTex); glUniform1i(locFineTemp_, 3);
    glUniform2f(locFineInv_, 1.0f / static_cast<float>(qw_), 1.0f / static_cast<float>(qh_));
    glUniform2i(locFineQMax_, qw_ - 1, qh_ - 1);
    glUniform2i(locFineOut_, bw_, bh_);
    glUniform2i(locFineCMax_, sw_ - 1, sh_ - 1);
    glUniform2i(locFineTMax_, bw_ - 1, bh_ - 1);
    glUniform1i(locFineUseT_, useTemporal ? 1 : 0);
    glBindImageTexture(0, rawTex_, 0, GL_FALSE, 0, GL_WRITE_ONLY, GL_RGBA16F);
    glDispatchCompute(divUp(bw_, 8), divUp(bh_, 8), 1);
    glMemoryBarrier(GL_TEXTURE_FETCH_BARRIER_BIT);

    // 3. Median (3x3 shared-memory filter)
    glUseProgram(progCsMedian_);
    glActiveTexture(GL_TEXTURE0); glBindTexture(GL_TEXTURE_2D, rawTex_); glUniform1i(locMedRaw_, 0);
    glUniform2i(locMedMax_, bw_ - 1, bh_ - 1);
    glBindImageTexture(0, smoothTex_, 0, GL_FALSE, 0, GL_WRITE_ONLY, GL_RGBA16F);
    glDispatchCompute(divUp(bw_, 8), divUp(bh_, 8), 1);
    glMemoryBarrier(GL_TEXTURE_FETCH_BARRIER_BIT);

    // 4. Refine (1/2 scale dense 4x4 sub-pixel fit -> rawTex_)
    glUseProgram(progCsRefine_);
    glActiveTexture(GL_TEXTURE0); glBindTexture(GL_TEXTURE_2D, prev.h.tex); glUniform1i(locRefPrev_, 0);
    glActiveTexture(GL_TEXTURE1); glBindTexture(GL_TEXTURE_2D, curr.h.tex); glUniform1i(locRefCurr_, 1);
    glActiveTexture(GL_TEXTURE2); glBindTexture(GL_TEXTURE_2D, smoothTex_); glUniform1i(locRefField_, 2);
    glUniform2f(locRefInv_, 1.0f / static_cast<float>(hw_), 1.0f / static_cast<float>(hh_));
    glUniform2i(locRefOut_, bw_, bh_);
    glBindImageTexture(0, rawTex_, 0, GL_FALSE, 0, GL_WRITE_ONLY, GL_RGBA16F);
    glDispatchCompute(divUp(bw_, 8), divUp(bh_, 8), 1);
    glMemoryBarrier(GL_TEXTURE_FETCH_BARRIER_BIT);

    // 5. Post-refine 3x3 median -> outFieldTex (eliminates stray 8x8 outlier blocks)
    glUseProgram(progCsMedian_);
    glActiveTexture(GL_TEXTURE0); glBindTexture(GL_TEXTURE_2D, rawTex_); glUniform1i(locMedRaw_, 0);
    glUniform2i(locMedMax_, bw_ - 1, bh_ - 1);
    glBindImageTexture(0, outFieldTex, 0, GL_FALSE, 0, GL_WRITE_ONLY, GL_RGBA16F);
    glDispatchCompute(divUp(bw_, 8), divUp(bh_, 8), 1);
    glMemoryBarrier(GL_TEXTURE_FETCH_BARRIER_BIT);
}

void InterpPipeline::runMotionEstimation(
    int prevIdx, int currIdx, GLuint temporalFieldTex, GLuint outFieldTex, bool useTemporal) {
    LumaPyr p{lumaH_[prevIdx], lumaQ_[prevIdx], lumaS_[prevIdx]};
    LumaPyr c{lumaH_[currIdx], lumaQ_[currIdx], lumaS_[currIdx]};
    runMotionEstimationPyr(p, c, temporalFieldTex, outFieldTex, useTemporal);
}

void InterpPipeline::buildEdgeAlignedFlow(
    GLuint guideColorTex, GLuint primaryFieldTex, GLuint otherFieldTex, bool isForward, GLuint outFlowUpTex) {
    // Masking strength presets (0=off/max smooth, 1=weak, 2=normal, 3=strong)
    float errLo, errHi, fbLo, fbHi, spLo, spHi, fbFloor, spFloor;
    switch (opts_.maskLevel) {
        case 0: // off (only mask severe scene cuts / catastrophic failures)
            errLo = 0.090f; errHi = 0.220f; fbLo = 6.0f; fbHi = 18.0f;
            spLo = 10.0f; spHi = 28.0f; fbFloor = 0.78f; spFloor = 0.82f;
            break;
        case 1: // weak
            errLo = 0.040f; errHi = 0.130f; fbLo = 3.0f; fbHi = 10.0f;
            spLo = 6.0f; spHi = 18.0f; fbFloor = 0.45f; spFloor = 0.55f;
            break;
        case 3: // strong
            errLo = 0.014f; errHi = 0.055f; fbLo = 1.0f; fbHi = 4.0f;
            spLo = 2.0f; spHi = 7.5f; fbFloor = 0.05f; spFloor = 0.15f;
            break;
        default: // 2: normal
            errLo = 0.022f; errHi = 0.085f; fbLo = 1.5f; fbHi = 6.5f;
            spLo = 3.5f; spHi = 12.0f; fbFloor = 0.20f; spFloor = 0.35f;
            break;
    }

    // Pass A: Confidence + occlusion bias at 1/8 res -> smoothTex_
    glBindBufferBase(GL_SHADER_STORAGE_BUFFER, 1, diffSsbo_);
    glUseProgram(progCsConf_);
    glActiveTexture(GL_TEXTURE0); glBindTexture(GL_TEXTURE_2D, primaryFieldTex); glUniform1i(locConfPri_, 0);
    glActiveTexture(GL_TEXTURE1); glBindTexture(GL_TEXTURE_2D, otherFieldTex); glUniform1i(locConfOth_, 1);
    glUniform2i(locConfOut_, bw_, bh_);
    glUniform1i(locConfFwd_, isForward ? 1 : 0);
    glUniform4f(locConfP1_, errLo, errHi, fbLo, fbHi);
    glUniform4f(locConfP2_, spLo, spHi, fbFloor, spFloor);
    glBindImageTexture(0, smoothTex_, 0, GL_FALSE, 0, GL_WRITE_ONLY, GL_RGBA16F);
    glDispatchCompute(divUp(bw_, 8), divUp(bh_, 8), 1);
    glMemoryBarrier(GL_TEXTURE_FETCH_BARRIER_BIT);

    // Pass B: RGB Color-Guided Joint Bilateral Upsampling (1/8 -> 1/4 res) -> outFlowUpTex (GL_LINEAR)
    glUseProgram(progCsJbu_);
    glActiveTexture(GL_TEXTURE0); glBindTexture(GL_TEXTURE_2D, smoothTex_); glUniform1i(locJbuFlow_, 0);
    glActiveTexture(GL_TEXTURE1); glBindTexture(GL_TEXTURE_2D, guideColorTex); glUniform1i(locJbuColor_, 1);
    glUniform2f(locJbuInvOut_, 1.0f / static_cast<float>(qw_), 1.0f / static_cast<float>(qh_));
    glUniform2i(locJbuOut_, qw_, qh_);
    glUniform2i(locJbuInMax_, bw_ - 1, bh_ - 1);
    glBindImageTexture(0, outFlowUpTex, 0, GL_FALSE, 0, GL_WRITE_ONLY, GL_RGBA16F);
    glDispatchCompute(divUp(qw_, 8), divUp(qh_, 8), 1);
    glMemoryBarrier(GL_TEXTURE_FETCH_BARRIER_BIT);
}

void InterpPipeline::tuneClock(double mediaTimeSec, int64_t nowNs, float rate) {
    // SurfaceTexture.getTimestamp() from MediaCodecVideoRenderer is already in wall-clock display time
    // (scaled by playbackRate), so clockOffset tracks mediaTimeSec - nowSec directly at any playback speed.
    const double measured = mediaTimeSec - (static_cast<double>(nowNs) * 1e-9);
    if (!clockValid_ || std::fabs(rate - clockRate_) > 1e-3f || std::fabs(measured - clockOffset_) > 0.15) {
        clockOffset_ = measured;
        clockRate_ = rate;
        clockValid_ = true;
    } else {
        clockOffset_ += (measured - clockOffset_) * 0.025;
    }
}

bool InterpPipeline::takeFrame(
    GLuint oesTex, const float stMatrix[16], int videoW, int videoH,
    double mediaTimeSec, int64_t nowNs, float playbackRate) {
    if (!initialized_ || videoW <= 0 || videoH <= 0) return false;
    allocateForVideo(videoW, videoH);

    const int64_t tStart = steadyNowNs();
    stats_.rawFrames++;

    tuneClock(mediaTimeSec, nowNs, playbackRate);

    double rawGap = 1e9;
    if (hasLastRawTime_) {
        rawGap = mediaTimeSec - lastRawTime_;
    }
    if (hasLastRawTime_ && (rawGap < -0.05 || rawGap > 0.5)) {
        // Seek or discontinuity detected: clear stale keyframe history cleanly.
        reset();
        tuneClock(mediaTimeSec, nowNs, playbackRate);
        rawGap = 1e9;
    }
    hasLastRawTime_ = true;
    lastRawTime_ = mediaTimeSec;

    if (rawGap > 0.005 && rawGap < 0.25) {
        rawGaps_.push_back(rawGap);
        if (rawGaps_.size() > 9) rawGaps_.pop_front();
        std::vector<double> sorted(rawGaps_.begin(), rawGaps_.end());
        std::sort(sorted.begin(), sorted.end());
        frameInterval_ = sorted[sorted.size() / 2];
    }

    const bool doInterp = (opts_.targetFps > 0) && computeReady_;
    const int nSlots = activeSlotCount();
    const int lastIdx = nSlots - 1;
    const bool useVk = doInterp && useVulkanNow();

    // Rotate oldest slot to the newest position without swapping AHB color handles.
    KeyframeSlot oldest = slots_[0];
    if (useVk && oldest.expectedGen > 0 &&
        slotCompletedGen_[oldest.slotId].load(std::memory_order_acquire) != oldest.expectedGen) {
        vkMe_.flushAndWait();
    }
    for (int i = 0; i < lastIdx; i++) slots_[i] = slots_[i + 1];
    oldest.mediaTime = mediaTimeSec;
    oldest.matched = false;
    oldest.matchedByVk = false;
    oldest.expectedGen = 0;
    oldest.aiReady = false;
    oldest.aiSceneCut = false;
    oldest.aiJobId = 0;
    slots_[lastIdx] = oldest;
    keyframeCount_ = std::min(keyframeCount_ + 1, nSlots);

    KeyframeSlot& currSlot = slots_[lastIdx];

    // Pass 0: zero-copy OES -> currSlot.color (+ optional native watermark / burned-in subtitle cleanup)
    if (isCleanupActive()) {
        renderOesToFbo(oesTex, stMatrix, staging_);
        applyCleanup(currSlot.color);
    } else {
        renderOesToFbo(oesTex, stMatrix, currSlot.color);
    }

    if (!doInterp) {
        hasField_ = false;
        lastPresentedPhase_ = -1.0;
        stats_.totalMeNs += (steadyNowNs() - tStart);
        return true;
    }

    const int prevIdx = 1 - lumaCurrIdx_;
    const bool skipFallbackMe = (opts_.aiMode > 0 && aiHealthyStreak_ >= 4);
    if (!skipFallbackMe) {
        buildLumaPyramid(currSlot.color, lumaCurrIdx_);
    }

    const KeyframeSlot& prevSlot = slots_[lastIdx - 1];
    const double gap = (keyframeCount_ >= 2) ? (currSlot.mediaTime - prevSlot.mediaTime) : 1e9;
    const double maxGap = opts_.dedup ? 0.30 : 0.25;

    if (keyframeCount_ >= 2 && gap > 0.0 && gap < maxGap) {
        if (!skipFallbackMe) {
            if (useVk) {
                // Asynchronous Vulkan Compute Queue ME: non-blocking submit with GLES native fence!
                const int fenceFd = createGlFenceFd();
                const uint64_t gen = ++meGenCounter_;
                currSlot.expectedGen = gen;
                currSlot.matchedByVk = true;
                VkMeJob job{};
                job.prevLumaIdx = prevIdx;
                job.currLumaIdx = lumaCurrIdx_;
                job.prevSlotId = prevSlot.slotId;
                job.currSlotId = currSlot.slotId;
                job.useTemporal = hasField_;
                job.maskLevel = opts_.maskLevel;
                job.glFenceFd = fenceFd;
                job.generation = gen;
                job.completedGen = &slotCompletedGen_[currSlot.slotId];
                if (vkMe_.submitJob(job)) {
                    hasField_ = true;
                } else {
                    currSlot.matchedByVk = false;
                    currSlot.expectedGen = 0;
                }
            }
            if (!currSlot.matchedByVk) {
                // GLES 3.2 Compute fallback path
                glUseProgram(progCsDiff_);
                glActiveTexture(GL_TEXTURE0); glBindTexture(GL_TEXTURE_2D, lumaS_[prevIdx].tex); glUniform1i(locDiffPrev_, 0);
                glActiveTexture(GL_TEXTURE1); glBindTexture(GL_TEXTURE_2D, lumaS_[lumaCurrIdx_].tex); glUniform1i(locDiffCurr_, 1);
                glBindBufferBase(GL_SHADER_STORAGE_BUFFER, 0, diffSsbo_);
                glDispatchCompute(1, 1, 1);
                glMemoryBarrier(GL_SHADER_STORAGE_BARRIER_BIT);

                runMotionEstimation(prevIdx, lumaCurrIdx_, prevSlot.fieldTex, currSlot.fieldTex, hasField_);
                runMotionEstimation(lumaCurrIdx_, prevIdx, prevSlot.fieldFwdTex, currSlot.fieldFwdTex, hasField_);
                buildEdgeAlignedFlow(currSlot.color.tex, currSlot.fieldTex, currSlot.fieldFwdTex, false, currSlot.flowUpTex);
                buildEdgeAlignedFlow(prevSlot.color.tex, currSlot.fieldFwdTex, currSlot.fieldTex, true, currSlot.flowFwdUpTex);
                currSlot.matched = true;
                hasField_ = true;
            }
        } else {
            hasField_ = false;
        }

        // Kick off non-blocking async PBO readback for on-device AI flow generation (queue 1 pending if busy)
        if (opts_.aiMode > 0) {
            if (aiState_ == 0) {
                kickAiReadback(prevSlot, currSlot);
            } else {
                if (aiPending_) {
                    stats_.aiDropped++;
                    aiHealthyStreak_ = 0;
                }
                aiPending_ = true;
            }
        }
    } else {
        hasField_ = false;
    }

    lumaCurrIdx_ = prevIdx;
    lastPresentedPhase_ = -1.0;
    stats_.totalMeNs += (steadyNowNs() - tStart);
    return keyframeCount_ == 1;
}

void InterpPipeline::kickAiReadback(const KeyframeSlot& prevSlot, KeyframeSlot& currSlot) {
    ensureAiTargets();
    if (!aiPbo_ || !aiIn_[0].fbo || !aiIn_[1].fbo) return;
    renderDownBoxToFbo(prevSlot.color.tex, aiIn_[0].fbo, aiInW_, aiInH_);
    renderDownBoxToFbo(currSlot.color.tex, aiIn_[1].fbo, aiInW_, aiInH_);
    glBindBuffer(GL_PIXEL_PACK_BUFFER, aiPbo_);
    glBindFramebuffer(GL_FRAMEBUFFER, aiIn_[0].fbo);
    glReadPixels(0, 0, aiInW_, aiInH_, GL_RGBA, GL_UNSIGNED_BYTE, reinterpret_cast<void*>(0));
    glBindFramebuffer(GL_FRAMEBUFFER, aiIn_[1].fbo);
    glReadPixels(0, 0, aiInW_, aiInH_, GL_RGBA, GL_UNSIGNED_BYTE,
                 reinterpret_cast<void*>(static_cast<uintptr_t>(aiInW_) * aiInH_ * 4));
    glBindFramebuffer(GL_FRAMEBUFFER, 0);
    glBindBuffer(GL_PIXEL_PACK_BUFFER, 0);
    if (aiFence_) glDeleteSync(aiFence_);
    aiFence_ = glFenceSync(GL_SYNC_GPU_COMMANDS_COMPLETE, 0);
    glFlush();
    aiState_ = 1;
    aiPending_ = false;
    aiJobId_ = ++aiJobCounter_;
    currSlot.aiJobId = aiJobId_;
}

uint64_t InterpPipeline::aiPollJob(uint8_t* dstRgba2, size_t maxBytes) {
    if (aiState_ != 1 || !aiFence_ || !aiPbo_ || !dstRgba2 || aiInW_ <= 0 || aiInH_ <= 0) return 0;
    const size_t totalBytes = static_cast<size_t>(aiInW_) * aiInH_ * 4 * 2;
    if (maxBytes < totalBytes) return 0;

    const GLenum waitRes = glClientWaitSync(aiFence_, 0, 0);
    if (waitRes == GL_TIMEOUT_EXPIRED) return 0;
    glDeleteSync(aiFence_);
    aiFence_ = nullptr;
    if (waitRes == GL_WAIT_FAILED) {
        aiState_ = 0;
        return 0;
    }

    glBindBuffer(GL_PIXEL_PACK_BUFFER, aiPbo_);
    const void* src = glMapBufferRange(GL_PIXEL_PACK_BUFFER, 0, static_cast<GLsizeiptr>(totalBytes), GL_MAP_READ_BIT);
    if (!src) {
        glBindBuffer(GL_PIXEL_PACK_BUFFER, 0);
        aiState_ = 0;
        return 0;
    }
    std::memcpy(dstRgba2, src, totalBytes);
    glUnmapBuffer(GL_PIXEL_PACK_BUFFER);
    glBindBuffer(GL_PIXEL_PACK_BUFFER, 0);
    aiState_ = 2;
    return aiJobId_;
}

void InterpPipeline::aiSubmitResult(uint64_t jobId, const uint8_t* srcFlowMask, size_t numBytes) {
    if (aiState_ == 2 && jobId == aiJobId_) {
        aiState_ = 0;
    }
    if (!srcFlowMask || jobId == 0 || opts_.aiMode <= 0 || aiInW_ <= 0 || aiInH_ <= 0) return;
    const size_t pixels = static_cast<size_t>(aiInW_) * static_cast<size_t>(aiInH_);
    const size_t needBytes = pixels * 17u; // 16B RGBA32F flow + 1B R8 mask
    if (numBytes < needBytes) return;

    const int nSlots = activeSlotCount();
    int matchIdx = -1;
    for (int i = 1; i < nSlots; i++) {
        if (slots_[i].aiJobId == jobId) {
            matchIdx = i;
            break;
        }
    }
    if (matchIdx < 1) return; // stale or evicted slot

    KeyframeSlot& currSlot = slots_[matchIdx];
    if (!currSlot.aiFlowTex || !currSlot.aiMaskTex) return;

    const bool isSceneCut = std::isnan(reinterpret_cast<const float*>(srcFlowMask)[0]);
    if (isSceneCut) {
        currSlot.aiSceneCut = true;
    } else {
        currSlot.aiSceneCut = false;
        // Upload normalized bidirectional UV flow (du0,dv0,du1,dv1) -> RGBA16F
        glBindTexture(GL_TEXTURE_2D, currSlot.aiFlowTex);
        glPixelStorei(GL_UNPACK_ALIGNMENT, 4);
        glTexSubImage2D(GL_TEXTURE_2D, 0, 0, 0, aiInW_, aiInH_, GL_RGBA, GL_FLOAT, srcFlowMask);

        // Upload learned occlusion/blend mask (0..255) -> R8
        glBindTexture(GL_TEXTURE_2D, currSlot.aiMaskTex);
        glPixelStorei(GL_UNPACK_ALIGNMENT, 1);
        glTexSubImage2D(GL_TEXTURE_2D, 0, 0, 0, aiInW_, aiInH_, GL_RED, GL_UNSIGNED_BYTE, srcFlowMask + pixels * 16u);
        glPixelStorei(GL_UNPACK_ALIGNMENT, 4);
        glBindTexture(GL_TEXTURE_2D, 0);
    }

    currSlot.aiReady = true;
    stats_.aiJobsDone++;
    if (aiHealthyStreak_ < 100) aiHealthyStreak_++;

    // Immediately kick off queued latest keyframe pair so 0 frames drop when inference finishes near frame boundary
    if (aiState_ == 0 && aiPending_ && opts_.aiMode > 0 && keyframeCount_ >= 2) {
        const int lastIdx = nSlots - 1;
        KeyframeSlot& latest = slots_[lastIdx];
        if (!latest.aiReady && latest.aiJobId == 0) {
            kickAiReadback(slots_[lastIdx - 1], latest);
        } else {
            aiPending_ = false;
        }
    }
}

double InterpPipeline::computePhase(int64_t nowNs, float /*rate*/, bool playing) const {
    const int nSlots = activeSlotCount();
    const int last = nSlots - 1;
    if (opts_.targetFps <= 0 || !computeReady_ || !playing || !clockValid_ || keyframeCount_ < 2) {
        return static_cast<double>(last);
    }
    const int first = nSlots - keyframeCount_;
    // Extra headroom (2.0 frames with AI, 2.5 frames with dedup, 1.0 frame otherwise + 22ms jitter margin)
    const double lagFrames = (opts_.aiMode > 0) ? 2.0 : (opts_.dedup ? 2.5 : 1.0);
    constexpr double kLagSec = 0.022;
    const double target = (static_cast<double>(nowNs) * 1e-9)
                        + clockOffset_ - (lagFrames * frameInterval_ + kLagSec);

    if (target >= slots_[last].mediaTime) return static_cast<double>(last);
    if (target <= slots_[first].mediaTime) return static_cast<double>(first);

    for (int i = last - 1; i >= first; i--) {
        if (target >= slots_[i].mediaTime) {
            const double span = slots_[i + 1].mediaTime - slots_[i].mediaTime;
            if (span > 1e-5) {
                return static_cast<double>(i) + std::clamp((target - slots_[i].mediaTime) / span, 0.0, 1.0);
            }
            return static_cast<double>(i + 1);
        }
    }
    return static_cast<double>(first);
}

void InterpPipeline::renderInterp(
    GLuint prevTex, GLuint currTex, GLuint flowBwdUpTex, GLuint flowFwdUpTex, float t,
    GLuint targetFbo, int vx, int vy, int vw, int vh) {
    float relDLo, relDHi, relELo, relEHi, maskFloor, maskLo, maskHi, cutThresh;
    switch (opts_.maskLevel) {
        case 0: // off
            relDLo = 0.180f; relDHi = 0.340f; relELo = 8.0f; relEHi = 22.0f;
            maskFloor = 0.65f; maskLo = 0.05f; maskHi = 0.35f; cutThresh = 0.02f;
            break;
        case 1: // weak
            relDLo = 0.100f; relDHi = 0.230f; relELo = 4.5f; relEHi = 14.0f;
            maskFloor = 0.35f; maskLo = 0.15f; maskHi = 0.58f; cutThresh = 0.03f;
            break;
        case 3: // strong
            relDLo = 0.038f; relDHi = 0.100f; relELo = 1.5f; relEHi = 6.0f;
            maskFloor = 0.03f; maskLo = 0.38f; maskHi = 0.82f; cutThresh = 0.06f;
            break;
        default: // 2: normal
            relDLo = 0.060f; relDHi = 0.150f; relELo = 2.5f; relEHi = 10.0f;
            maskFloor = 0.15f; maskLo = 0.28f; maskHi = 0.72f; cutThresh = 0.04f;
            break;
    }

    glBindFramebuffer(GL_FRAMEBUFFER, targetFbo);
    glUseProgram(progInterp_);
    glActiveTexture(GL_TEXTURE0); glBindTexture(GL_TEXTURE_2D, prevTex); glUniform1i(locInterpPrev_, 0);
    glActiveTexture(GL_TEXTURE1); glBindTexture(GL_TEXTURE_2D, currTex); glUniform1i(locInterpCurr_, 1);
    glActiveTexture(GL_TEXTURE2); glBindTexture(GL_TEXTURE_2D, flowBwdUpTex); glUniform1i(locInterpFlowBwdUp_, 2);
    glActiveTexture(GL_TEXTURE3); glBindTexture(GL_TEXTURE_2D, flowFwdUpTex); glUniform1i(locInterpFlowFwdUp_, 3);
    glUniform1f(locInterpT_, t);
    glUniform2f(locInterpTexel_, 1.0f / static_cast<float>(videoW_), 1.0f / static_cast<float>(videoH_));
    glUniform4f(locInterpMaskP1_, relDLo, relDHi, relELo, relEHi);
    glUniform4f(locInterpMaskP2_, maskFloor, maskLo, maskHi, cutThresh);

    glViewport(vx, vy, vw, vh);
    glBindBuffer(GL_ARRAY_BUFFER, quadVbo_);
    glEnableVertexAttribArray(0);
    glVertexAttribPointer(0, 2, GL_FLOAT, GL_FALSE, 4 * sizeof(float), reinterpret_cast<const void*>(0));
    glDrawArrays(GL_TRIANGLE_STRIP, 0, 4);
    glDisableVertexAttribArray(0);
    glBindBuffer(GL_ARRAY_BUFFER, 0);
}

void InterpPipeline::renderRifeUhd(
    GLuint prevTex, GLuint currTex, GLuint aiFlowTex, GLuint aiMaskTex, float t,
    GLuint targetFbo, int vx, int vy, int vw, int vh) {
    glBindFramebuffer(GL_FRAMEBUFFER, targetFbo);
    glUseProgram(progRifeUhd_);
    glActiveTexture(GL_TEXTURE0); glBindTexture(GL_TEXTURE_2D, prevTex); glUniform1i(locRifePrev_, 0);
    glActiveTexture(GL_TEXTURE1); glBindTexture(GL_TEXTURE_2D, currTex); glUniform1i(locRifeCurr_, 1);
    glActiveTexture(GL_TEXTURE2); glBindTexture(GL_TEXTURE_2D, aiFlowTex); glUniform1i(locRifeFlow_, 2);
    glActiveTexture(GL_TEXTURE3); glBindTexture(GL_TEXTURE_2D, aiMaskTex); glUniform1i(locRifeMask_, 3);
    glUniform1f(locRifeT_, t);
    glUniform2f(locRifeTexel_, 1.0f / static_cast<float>(videoW_), 1.0f / static_cast<float>(videoH_));

    glViewport(vx, vy, vw, vh);
    glBindBuffer(GL_ARRAY_BUFFER, quadVbo_);
    glEnableVertexAttribArray(0);
    glVertexAttribPointer(0, 2, GL_FLOAT, GL_FALSE, 4 * sizeof(float), reinterpret_cast<const void*>(0));
    glDrawArrays(GL_TRIANGLE_STRIP, 0, 4);
    glDisableVertexAttribArray(0);
    glBindBuffer(GL_ARRAY_BUFFER, 0);
}

void InterpPipeline::renderGsr(
    GLuint srcTex, int srcW, int srcH, GLuint targetFbo, int vx, int vy, int vw, int vh) {
    glBindFramebuffer(GL_FRAMEBUFFER, targetFbo);
    glUseProgram(progGsr_);
    glActiveTexture(GL_TEXTURE0);
    glBindTexture(GL_TEXTURE_2D, srcTex);
    glUniform1i(locGsrSamp_, 0);
    glUniform4f(locGsrVp_,
                1.0f / static_cast<float>(srcW), 1.0f / static_cast<float>(srcH),
                static_cast<float>(srcW), static_cast<float>(srcH));
    const float sharp = (opts_.upscaleMode == 2) ? 1.95f : 1.45f;
    const float thresh = (opts_.upscaleMode == 2) ? (10.0f / 255.0f) : (16.0f / 255.0f);
    glUniform1f(locGsrSharp_, sharp);
    glUniform1f(locGsrThresh_, thresh);

    glViewport(vx, vy, vw, vh);
    glBindBuffer(GL_ARRAY_BUFFER, quadVbo_);
    glEnableVertexAttribArray(0);
    glVertexAttribPointer(0, 2, GL_FLOAT, GL_FALSE, 4 * sizeof(float), reinterpret_cast<const void*>(0));
    glDrawArrays(GL_TRIANGLE_STRIP, 0, 4);
    glDisableVertexAttribArray(0);
    glBindBuffer(GL_ARRAY_BUFFER, 0);
}

void InterpPipeline::renderBlitToFbo(GLuint srcTex, GLuint targetFbo, int vx, int vy, int vw, int vh) {
    glBindFramebuffer(GL_FRAMEBUFFER, targetFbo);
    glUseProgram(progBlit_);
    glActiveTexture(GL_TEXTURE0);
    glBindTexture(GL_TEXTURE_2D, srcTex);
    glUniform1i(locBlitSamp_, 0);

    glViewport(vx, vy, vw, vh);
    glBindBuffer(GL_ARRAY_BUFFER, quadVbo_);
    glEnableVertexAttribArray(0);
    glVertexAttribPointer(0, 2, GL_FLOAT, GL_FALSE, 4 * sizeof(float), reinterpret_cast<const void*>(0));
    glDrawArrays(GL_TRIANGLE_STRIP, 0, 4);
    glDisableVertexAttribArray(0);
    glBindBuffer(GL_ARRAY_BUFFER, 0);
}

void InterpPipeline::renderBlit(GLuint srcTex, int vx, int vy, int vw, int vh) {
    renderBlitToFbo(srcTex, 0, vx, vy, vw, vh);
}

void InterpPipeline::renderDownBoxToFbo(GLuint srcTex, GLuint targetFbo, int dstW, int dstH) {
    glBindFramebuffer(GL_FRAMEBUFFER, targetFbo);
    glUseProgram(progDownBox_);
    glActiveTexture(GL_TEXTURE0);
    glBindTexture(GL_TEXTURE_2D, srcTex);
    glUniform1i(locDownBoxSamp_, 0);
    glUniform2f(locDownBoxStep_, 0.25f / static_cast<float>(dstW), 0.25f / static_cast<float>(dstH));
    drawQuad(progDownBox_, dstW, dstH);
}

bool InterpPipeline::present(
    int64_t nowNs, float playbackRate, bool playing,
    int surfaceW, int surfaceH, int vx, int vy, int vw, int vh, bool forceDraw) {
    if (!initialized_ || keyframeCount_ <= 0 || vw <= 0 || vh <= 0) return false;

    const int nSlots = activeSlotCount();
    const int last = nSlots - 1;
    const double phase = computePhase(nowNs, playbackRate, playing);

    if (!forceDraw && lastPresentedPhase_ >= 0.0 && std::fabs(phase - lastPresentedPhase_) < 0.002) {
        return false;
    }

    const int64_t tStart = steadyNowNs();

    // Clear black bars around video viewport on default framebuffer.
    glBindFramebuffer(GL_FRAMEBUFFER, 0);
    glViewport(0, 0, surfaceW, surfaceH);
    glClearColor(0.0f, 0.0f, 0.0f, 1.0f);
    glClear(GL_COLOR_BUFFER_BIT);

    const bool useGsr = (opts_.upscaleMode != 0) && (vw > videoW_ || vh > videoH_);
    bool skipFinalGsr = false;
    GLuint sourceTex = slots_[last].color.tex;

    if (phase < static_cast<double>(last) && keyframeCount_ >= 2 && opts_.targetFps > 0 && computeReady_) {
        const int first = nSlots - keyframeCount_;
        const int idx = std::clamp(static_cast<int>(std::floor(phase)), first, last - 1);
        const float t = static_cast<float>(std::clamp(phase - static_cast<double>(idx), 0.0, 1.0));
        const KeyframeSlot& a = slots_[idx];
        const KeyframeSlot& b = slots_[idx + 1];

        const bool vkDone = b.matchedByVk && b.expectedGen > 0 &&
            (slotCompletedGen_[b.slotId].load(std::memory_order_acquire) == b.expectedGen);
        const bool isMatched = vkDone || b.matched;
        const GLuint flowBwd = vkDone ? b.vkFlowUp.tex : b.flowUpTex;
        const GLuint flowFwd = vkDone ? b.vkFlowFwdUp.tex : b.flowFwdUpTex;

        if (opts_.aiMode > 0 && b.aiReady) {
            if (b.aiSceneCut) {
                // Hard scene cut: crisp single original frame, zero ghosting
                sourceTex = (t < 0.5f) ? a.color.tex : b.color.tex;
            } else if (t > 0.01f && t < 0.99f && b.aiFlowTex && b.aiMaskTex) {
                if (!useGsr) {
                    renderRifeUhd(a.color.tex, b.color.tex, b.aiFlowTex, b.aiMaskTex, t, 0, vx, vy, vw, vh);
                    lastPresentedPhase_ = phase;
                    stats_.interpDraws++;
                    stats_.totalDrawNs += (steadyNowNs() - tStart);
                    return true;
                }
                ensureMidTarget();
                renderRifeUhd(a.color.tex, b.color.tex, b.aiFlowTex, b.aiMaskTex, t, mid_.fbo, 0, 0, videoW_, videoH_);
                sourceTex = mid_.tex;
            } else {
                sourceTex = (t < 0.5f) ? a.color.tex : b.color.tex;
            }
        } else if (t > 0.01f && t < 0.99f && isMatched && flowBwd && flowFwd) {
            if (!useGsr) {
                renderInterp(a.color.tex, b.color.tex, flowBwd, flowFwd, t, 0, vx, vy, vw, vh);
                lastPresentedPhase_ = phase;
                stats_.interpDraws++;
                stats_.totalDrawNs += (steadyNowNs() - tStart);
                return true;
            }
            ensureMidTarget();
            renderInterp(a.color.tex, b.color.tex, flowBwd, flowFwd, t, mid_.fbo, 0, 0, videoW_, videoH_);
            sourceTex = mid_.tex;
        } else {
            sourceTex = (t < 0.5f) ? a.color.tex : b.color.tex;
        }
    }

    if (useGsr && !skipFinalGsr) {
        renderGsr(sourceTex, videoW_, videoH_, 0, vx, vy, vw, vh);
    } else {
        renderBlit(sourceTex, vx, vy, vw, vh);
    }

    lastPresentedPhase_ = phase;
    stats_.interpDraws++;
    stats_.totalDrawNs += (steadyNowNs() - tStart);
    return true;
}

PipelineStats InterpPipeline::consumeStats() {
    PipelineStats out = stats_;
    out.usingCompute = computeReady_;
    out.usingVulkan = useVulkanNow();
    out.usingHardwareGather = gsrHardwareGather_;
    vkMe_.consumeTiming(out.vkMeJobs, out.vkMeNs);
    stats_ = PipelineStats{};
    return out;
}

void InterpPipeline::release() {
    freeVideoTargets();
    vkMe_.release();
    vkReady_ = false;
    if (cleanupMaskTex_) { glDeleteTextures(1, &cleanupMaskTex_); cleanupMaskTex_ = 0; }
    cleanup_.hasMaskTex = false;
    if (diffSsbo_) { glDeleteBuffers(1, &diffSsbo_); diffSsbo_ = 0; }
    auto del = [](GLuint& p) { if (p) { glDeleteProgram(p); p = 0; } };
    del(progOes_);
    del(progBlit_);
    del(progDownBox_);
    del(progDown2_);
    del(progDown4_);
    del(progInterp_);
    del(progRifeUhd_);
    del(progGsr_);
    del(progCleanupWm_);
    del(progCleanupText_);
    del(progCleanupDilate_);
    del(progCleanupFill_);
    del(progCsDiff_);
    del(progCsCoarse_);
    del(progCsFine_);
    del(progCsMedian_);
    del(progCsRefine_);
    del(progCsConf_);
    del(progCsJbu_);
    initialized_ = false;
    computeReady_ = false;
}

} // namespace lilac
