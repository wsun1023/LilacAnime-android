#pragma once

#include "interp_pipeline.h"

#include <EGL/egl.h>
#include <GLES3/gl32.h>
#include <GLES2/gl2ext.h>
#include <android/native_window.h>

#include <cstdint>
#include <string>

namespace lilac {

struct GlProbeInfo {
    int glesMajor = 0;
    int glesMinor = 0;
    bool computeSupported = false;
    bool interpComputeReady = false;
    bool vulkanComputeReady = false;
    bool vulkanAsyncQueue = false;
    std::string vkDevice;
    std::string renderer;
    std::string version;
    std::string lastError;
};

// Dedicated-thread EGL / OpenGL ES 3.2 renderer (Phase 2~3: Compute ME + 60/90/120fps interp + SGSR).
// Keeps the EGLContext + OES texture alive on a 1x1 pbuffer so SurfaceView recreation
// (rotation, fullscreen, app resume) never invalidates ExoPlayer's SurfaceTexture.
class EglRenderer {
public:
    EglRenderer() = default;
    ~EglRenderer();

    EglRenderer(const EglRenderer&) = delete;
    EglRenderer& operator=(const EglRenderer&) = delete;

    bool initContext();
    bool setWindow(ANativeWindow* window, int width, int height);
    void resize(int width, int height);
    void setVideoInfo(int videoWidth, int videoHeight, int aspectMode);
    void setOptions(int targetFps, bool dedup, int upscaleMode, int maskLevel, bool useVulkan);
    void setAiOptions(int mode, int inW, int inH, bool gsr);
    void setCleanupConfig(const CleanupConfig& cfg);
    void setCleanupMask(int w, int h, const float box[4], const uint8_t* rgba, size_t len);
    void resetPipeline();

    uint64_t aiPollJob(uint8_t* dstRgba2, size_t maxBytes);
    void aiSubmitResult(uint64_t jobId, const uint8_t* srcRgba, size_t numBytes);

    // Processes a decoded OES frame (runs Compute ME when interpolation is active).
    // Returns true if a frame was presented to the window surface during this call.
    bool onVideoFrame(const float stMatrix[16], double mediaTimeSec, int64_t nowNs, float playbackRate);

    // Presents an interpolated/upscaled frame at the given VSync timestamp.
    // Returns true if eglSwapBuffers succeeded for a newly drawn frame.
    bool onVsync(int64_t frameTimeNs, float playbackRate, bool playing, bool forceDraw);

    // Legacy passthrough helper (used when interp=0 & upscale=0, e.g. redrawing on resize).
    bool renderPassthrough(const float stMatrix[16], int64_t presentationTimeNs);

    std::string consumeStatsJson();
    void release();

    GLuint oesTextureId() const { return oesTex_; }
    const GlProbeInfo& probeInfo() const { return probe_; }

private:
    using PresentationTimeFn = EGLBoolean (*)(EGLDisplay, EGLSurface, khronos_stime_nanoseconds_t);

    bool makeCurrent(EGLSurface surface);
    bool buildPassthroughProgram();
    void destroyWindowSurface();
    void computeViewport(int& vx, int& vy, int& vw, int& vh) const;
    bool swapWithTime(int64_t presentationTimeNs);

    EGLDisplay display_ = EGL_NO_DISPLAY;
    EGLConfig config_ = nullptr;
    EGLContext context_ = EGL_NO_CONTEXT;
    EGLSurface pbufferSurface_ = EGL_NO_SURFACE;
    EGLSurface windowSurface_ = EGL_NO_SURFACE;
    ANativeWindow* window_ = nullptr;
    PresentationTimeFn presentationTimeFn_ = nullptr;

    GLuint oesTex_ = 0;
    GLuint program_ = 0;
    GLuint vbo_ = 0;
    GLint locPos_ = -1;
    GLint locTex_ = -1;
    GLint locStMatrix_ = -1;
    GLint locSampler_ = -1;

    int surfaceW_ = 0;
    int surfaceH_ = 0;
    int videoW_ = 0;
    int videoH_ = 0;
    // 0: original (contain), 1: fill, 2: 16:9, 3: 21:9, 4: 4:3
    int aspectMode_ = 0;

    int passthroughDraws_ = 0;
    int64_t passthroughNs_ = 0;

    InterpPipeline pipeline_;
    GlProbeInfo probe_;
};

} // namespace lilac
