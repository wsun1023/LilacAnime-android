#pragma once

#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <GLES3/gl32.h>
#include <GLES2/gl2ext.h>
#include <android/hardware_buffer.h>

#include "vk_compute_me.h"

#include <array>
#include <atomic>
#include <cstdint>
#include <deque>
#include <string>
#include <vector>

namespace lilac {

struct InterpOptions {
    // 0 = off (original fps), 60 / 90 / 120 = target interpolated fps
    int targetFps = 60;
    bool dedup = false;
    // 0 = off, 1 = gsr, 2 = gsr-sharp
    int upscaleMode = 0;
    // 0 = off (max smoothness), 1 = weak, 2 = normal, 3 = strong (least smearing/ghosting)
    int maskLevel = 2;
    // true = prefer async Vulkan Compute ME queue when available; false = force GLES 3.2 Compute
    bool useVulkan = true;
    // 0 = off, 1 = hybrid (AI t=0.5 + GLES/Vulkan sub-frames), 2 = AI-only (48fps)
    int aiMode = 0;
    int aiInW = 640;
    int aiInH = 384;
    bool aiGsr = true;
};

struct CleanupConfig {
    // 0 = off, 1 = inverse-alpha mask, 2 = delogo regions
    int wmMode = 0;
    bool eraseEnabled = false;
    bool preview = false;
    int wmRectCount = 0;
    float wmRects[16] = {};
    int eraseRectCount = 0;
    float eraseRects[16] = {};
    float maskBox[4] = {0.0f, 0.0f, 1.0f, 1.0f};
    bool hasMaskTex = false;
};

struct PipelineStats {
    int rawFrames = 0;
    int dedupSkipped = 0;
    int interpDraws = 0;
    int64_t totalMeNs = 0;
    int64_t totalDrawNs = 0;
    int vkMeJobs = 0;
    int64_t vkMeNs = 0;
    int aiJobsDone = 0;
    int aiDropped = 0;
    bool usingCompute = false;
    bool usingVulkan = false;
    bool usingHardwareGather = false;
};

class InterpPipeline {
public:
    InterpPipeline() = default;
    ~InterpPipeline();

    InterpPipeline(const InterpPipeline&) = delete;
    InterpPipeline& operator=(const InterpPipeline&) = delete;

    bool init(bool computeSupported, GLuint sharedQuadVbo, EGLDisplay eglDisplay);
    void setOptions(const InterpOptions& opts);
    void setAiOptions(int mode, int inW, int inH, bool gsr);
    void setCleanupConfig(const CleanupConfig& cfg);
    void setCleanupMask(int w, int h, const float box[4], const uint8_t* rgba, size_t len);
    const InterpOptions& options() const { return opts_; }

    // Async AI frame interpolation PBO readback / result upload (called on GL thread).
    // aiPollJob returns >0 jobId when 2 tightly packed RGBA8 frames have been written into dstRgba2.
    uint64_t aiPollJob(uint8_t* dstRgba2, size_t maxBytes);
    void aiSubmitResult(uint64_t jobId, const uint8_t* srcRgba, size_t numBytes);

    // Call on seek / episode switch to drop stale keyframes and reset the clock.
    void reset();

    // Processes a newly decoded OES video frame. Returns true if the caller should present immediately
    // (i.e., when interpolation is off, or when this is the very first frame).
    bool takeFrame(GLuint oesTex, const float stMatrix[16], int videoW, int videoH,
                   double mediaTimeSec, int64_t nowNs, float playbackRate);

    // Presents the interpolated (or newest) frame for the given VSync timestamp.
    // Returns true if a frame was rendered to the default framebuffer (caller should eglSwapBuffers).
    bool present(int64_t nowNs, float playbackRate, bool playing,
                 int surfaceW, int surfaceH, int vx, int vy, int vw, int vh,
                 bool forceDraw);

    bool hasAnyFrame() const { return keyframeCount_ > 0; }
    bool isCleanupActive() const {
        return (cleanup_.wmMode == 1 && cleanup_.hasMaskTex) ||
               (cleanup_.wmMode == 2 && cleanup_.wmRectCount > 0) ||
               (cleanup_.eraseEnabled && cleanup_.eraseRectCount > 0);
    }
    bool isPassthroughOnly() const { return opts_.targetFps <= 0 && opts_.upscaleMode == 0 && !isCleanupActive(); }
    bool computeReady() const { return computeReady_; }
    bool vulkanReady() const { return vkReady_; }
    const VkProbeInfo& vkProbeInfo() const { return vkMe_.probeInfo(); }

    PipelineStats consumeStats();
    void release();

private:
    struct TexFbo {
        GLuint tex = 0;
        GLuint fbo = 0;
        int w = 0;
        int h = 0;
        AHardwareBuffer* ahb = nullptr;
        EGLImageKHR eglImg = EGL_NO_IMAGE_KHR;
    };

    struct AhbTex {
        GLuint tex = 0;
        AHardwareBuffer* ahb = nullptr;
        EGLImageKHR eglImg = EGL_NO_IMAGE_KHR;
    };

    struct LumaPyr {
        TexFbo h;
        TexFbo q;
        TexFbo s;
    };

    struct KeyframeSlot {
        int slotId = 0;
        TexFbo color;
        GLuint fieldTex = 0;       // backward field (curr -> prev, 1/8 res RGBA16F)
        GLuint fieldFwdTex = 0;    // forward field (prev -> curr, 1/8 res RGBA16F)
        GLuint flowUpTex = 0;      // GLES JBU backward flow (t=1 grid, 1/4 res RGBA16F GL_LINEAR)
        GLuint flowFwdUpTex = 0;   // GLES JBU forward flow (t=0 grid, 1/4 res RGBA16F GL_LINEAR)
        AhbTex vkFlowUp;           // Vulkan AHB zero-copy backward flow (t=1 grid, 1/4 res RGBA16F GL_LINEAR)
        AhbTex vkFlowFwdUp;        // Vulkan AHB zero-copy forward flow (t=0 grid, 1/4 res RGBA16F GL_LINEAR)
        GLuint aiFlowTex = 0;      // RIFE UHD bidirectional flow (du0,dv0,du1,dv1) RGBA16F GL_LINEAR at aiInW_ x aiInH_
        GLuint aiMaskTex = 0;      // RIFE UHD learned occlusion/blend mask R8 GL_LINEAR at aiInW_ x aiInH_
        bool aiReady = false;
        bool aiSceneCut = false;
        uint64_t aiJobId = 0;
        double mediaTime = 0.0;
        bool matched = false;
        bool matchedByVk = false;
        uint64_t expectedGen = 0;
    };

    static constexpr int kMaxSlots = 4;
    static constexpr int kMaxDupSkip = 2;

    bool compilePrograms(bool computeSupported);
    void allocateForVideo(int w, int h);
    void freeVideoTargets();
    void ensureMidTarget();
    void ensureCleanupTargets();
    void ensureAiTargets();
    void freeAiTargets();
    void kickAiReadback(const KeyframeSlot& prevSlot, KeyframeSlot& currSlot);
    void applyCleanup(TexFbo& target);

    TexFbo createTexFbo(int w, int h, GLenum internalFmt, GLenum fmt, GLenum type, GLenum filter);
    TexFbo createAhbTexFbo(int w, int h, GLenum filter);
    AhbTex createAhbFlowTex(int w, int h);
    void destroyAhbTex(AhbTex& t);
    GLuint createStorageTex(int w, int h, GLenum internalFmt, GLenum filter);
    void destroyTexFbo(TexFbo& t);
    int createGlFenceFd();
    bool useVulkanNow() const { return opts_.useVulkan && vkReady_ && vkMe_.isReady(); }

    void drawQuad(GLuint prog, int w, int h);
    void renderOesToFbo(GLuint oesTex, const float stMatrix[16], const TexFbo& dst);
    void buildLumaPyramid(const TexFbo& srcColor, int dstIdx);
    void buildLumaPyramidInto(const TexFbo& srcColor, LumaPyr& dst);
    bool isDuplicateFrame(int prevIdx, int currIdx);
    void runDiffReducePyr(const LumaPyr& prev, const LumaPyr& curr);
    void runMotionEstimation(int prevIdx, int currIdx, GLuint temporalFieldTex, GLuint outFieldTex, bool useTemporal);
    void runMotionEstimationPyr(const LumaPyr& prev, const LumaPyr& curr, GLuint temporalFieldTex, GLuint outFieldTex, bool useTemporal);
    void buildEdgeAlignedFlow(GLuint guideColorTex, GLuint primaryFieldTex, GLuint otherFieldTex, bool isForward, GLuint outFlowUpTex);
    void renderInterp(GLuint prevTex, GLuint currTex, GLuint flowBwdUpTex, GLuint flowFwdUpTex, float t, GLuint targetFbo, int vx, int vy, int vw, int vh);
    void renderRifeUhd(GLuint prevTex, GLuint currTex, GLuint aiFlowTex, GLuint aiMaskTex, float t, GLuint targetFbo, int vx, int vy, int vw, int vh);
    void renderGsr(GLuint srcTex, int srcW, int srcH, GLuint targetFbo, int vx, int vy, int vw, int vh);
    void renderBlit(GLuint srcTex, int vx, int vy, int vw, int vh);
    void renderBlitToFbo(GLuint srcTex, GLuint targetFbo, int vx, int vy, int vw, int vh);
    void renderDownBoxToFbo(GLuint srcTex, GLuint targetFbo, int dstW, int dstH);

    void tuneClock(double mediaTimeSec, int64_t nowNs, float rate);
    double computePhase(int64_t nowNs, float rate, bool playing) const;
    int activeSlotCount() const { return ((opts_.dedup || opts_.aiMode > 0) && computeReady_ && opts_.targetFps > 0) ? 4 : 3; }

    GLuint quadVbo_ = 0;
    EGLDisplay eglDisplay_ = EGL_NO_DISPLAY;
    bool initialized_ = false;
    bool computeReady_ = false;
    bool vkReady_ = false;
    bool gsrHardwareGather_ = false;
    InterpOptions opts_;
    VkComputeMe vkMe_;
    std::array<std::atomic<uint64_t>, kMaxSlots> slotCompletedGen_{};
    uint64_t meGenCounter_ = 0;

    // Fragment programs
    GLuint progOes_ = 0;
    GLuint progBlit_ = 0;
    GLuint progDownBox_ = 0;
    GLuint progDown2_ = 0;
    GLuint progDown4_ = 0;
    GLuint progInterp_ = 0;
    GLuint progRifeUhd_ = 0;
    GLuint progGsr_ = 0;
    GLuint progCleanupWm_ = 0;
    GLuint progCleanupText_ = 0;
    GLuint progCleanupDilate_ = 0;
    GLuint progCleanupFill_ = 0;

    // Compute programs (GLES 3.1/3.2)
    GLuint progCsDiff_ = 0;
    GLuint progCsCoarse_ = 0;
    GLuint progCsFine_ = 0;
    GLuint progCsMedian_ = 0;
    GLuint progCsRefine_ = 0;
    GLuint progCsConf_ = 0;
    GLuint progCsJbu_ = 0;

    // Uniform locations (cached once at init)
    GLint locOesPos_ = -1, locOesTex_ = -1, locOesMat_ = -1, locOesSamp_ = -1;
    GLint locBlitSamp_ = -1;
    GLint locDownBoxSamp_ = -1, locDownBoxStep_ = -1;
    GLint locDown2Src_ = -1, locDown2Texel_ = -1, locDown2Rgb_ = -1;
    GLint locDown4Src_ = -1, locDown4Texel_ = -1;
    GLint locInterpPrev_ = -1, locInterpCurr_ = -1, locInterpFlowBwdUp_ = -1, locInterpFlowFwdUp_ = -1;
    GLint locInterpT_ = -1, locInterpTexel_ = -1, locInterpMaskP1_ = -1, locInterpMaskP2_ = -1;
    GLint locRifePrev_ = -1, locRifeCurr_ = -1, locRifeFlow_ = -1, locRifeMask_ = -1, locRifeT_ = -1, locRifeTexel_ = -1;
    GLint locGsrVp_ = -1, locGsrSamp_ = -1, locGsrThresh_ = -1, locGsrSharp_ = -1;

    GLint locWmSrc_ = -1, locWmMask_ = -1, locWmSize_ = -1, locWmRects_ = -1, locWmCount_ = -1;
    GLint locWmMode_ = -1, locWmBox_ = -1, locWmPreview_ = -1;
    GLint locTxtSrc_ = -1, locTxtSize_ = -1, locTxtRects_ = -1, locTxtCount_ = -1;
    GLint locDilText_ = -1, locDilSize_ = -1, locDilRects_ = -1, locDilCount_ = -1;
    GLint locFillSrc_ = -1, locFillText_ = -1, locFillSize_ = -1, locFillRects_ = -1, locFillCount_ = -1, locFillPreview_ = -1;

    GLint locDiffPrev_ = -1, locDiffCurr_ = -1;
    GLint locCoarsePrev_ = -1, locCoarseCurr_ = -1, locCoarseTemp_ = -1;
    GLint locCoarseInv_ = -1, locCoarseOut_ = -1, locCoarseTMax_ = -1, locCoarseUseT_ = -1;
    GLint locFinePrev_ = -1, locFineCurr_ = -1, locFineCoarse_ = -1, locFineTemp_ = -1;
    GLint locFineInv_ = -1, locFineQMax_ = -1, locFineOut_ = -1, locFineCMax_ = -1, locFineTMax_ = -1, locFineUseT_ = -1;
    GLint locMedRaw_ = -1, locMedMax_ = -1;
    GLint locRefPrev_ = -1, locRefCurr_ = -1, locRefField_ = -1, locRefInv_ = -1, locRefOut_ = -1;
    GLint locConfPri_ = -1, locConfOth_ = -1, locConfOut_ = -1, locConfFwd_ = -1, locConfP1_ = -1, locConfP2_ = -1;
    GLint locJbuFlow_ = -1, locJbuColor_ = -1, locJbuInvOut_ = -1, locJbuOut_ = -1, locJbuInMax_ = -1;

    // Video-size-dependent GPU resources
    int videoW_ = 0, videoH_ = 0;
    int hw_ = 0, hh_ = 0, qw_ = 0, qh_ = 0, sw_ = 0, sh_ = 0, bw_ = 0, bh_ = 0;
    std::array<KeyframeSlot, kMaxSlots> slots_;
    TexFbo staging_;
    TexFbo mid_;
    TexFbo cleanupA_;
    TexFbo cleanupText_;
    TexFbo cleanupWide_;
    GLuint cleanupMaskTex_ = 0;
    CleanupConfig cleanup_;

    // AI interpolation GPU resources (allocated lazily when opts_.aiMode > 0)
    int aiInW_ = 0, aiInH_ = 0;
    TexFbo aiIn_[2];
    GLuint aiPbo_ = 0;
    GLsync aiFence_ = nullptr;
    GLuint aiOutTex_ = 0;
    LumaPyr aiPyr_[3];
    GLuint aiTmpField_[2] = {};
    std::vector<uint8_t> aiUploadScratch_;
    int aiState_ = 0; // 0=idle, 1=pbo-readback, 2=inferring
    bool aiPending_ = false;
    int aiHealthyStreak_ = 0; // consecutive AI jobs done without drop; >= 4 skips redundant fallback ME
    uint64_t aiJobCounter_ = 0;
    uint64_t aiJobId_ = 0;
    TexFbo lumaH_[2];
    TexFbo lumaQ_[2];
    TexFbo lumaS_[2];
    GLuint coarseTex_ = 0;
    GLuint rawTex_ = 0;
    GLuint smoothTex_ = 0;
    GLuint diffSsbo_ = 0;

    // Ring & clock state
    int keyframeCount_ = 0;
    int lumaCurrIdx_ = 0; // 1 - lumaCurrIdx_ holds latest committed keyframe's luma
    int dupCount_ = 0;
    bool hasField_ = false;
    bool hasLastRawTime_ = false;
    double lastRawTime_ = 0.0;
    double lastPresentedPhase_ = -1.0;

    bool clockValid_ = false;
    double clockOffset_ = 0.0;
    float clockRate_ = 1.0f;
    double frameInterval_ = 1.0 / 24.0;
    std::deque<double> rawGaps_;

    // Windowed stats
    PipelineStats stats_;
};

} // namespace lilac
