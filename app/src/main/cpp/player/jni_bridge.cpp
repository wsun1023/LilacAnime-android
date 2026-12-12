#include "egl_renderer.h"
#include "ncnn_rife.h"

#include <android/native_window_jni.h>
#include <jni.h>
#include <sstream>

namespace {

lilac::EglRenderer* fromHandle(jlong handle) {
    return reinterpret_cast<lilac::EglRenderer*>(handle);
}

std::string jsonEscape(const std::string& input) {
    std::string out;
    out.reserve(input.size() + 8);
    for (char c : input) {
        switch (c) {
            case '"': out += "\\\""; break;
            case '\\': out += "\\\\"; break;
            case '\n': out += "\\n"; break;
            case '\r': out += "\\r"; break;
            case '\t': out += "\\t"; break;
            default:
                if (static_cast<unsigned char>(c) >= 0x20) out.push_back(c);
                break;
        }
    }
    return out;
}

} // namespace

extern "C" {

JNIEXPORT jlong JNICALL
Java_com_lilac_anime_android_player_NativeGlBridge_nativeCreate(JNIEnv*, jclass) {
    auto* renderer = new lilac::EglRenderer();
    if (!renderer->initContext()) {
        delete renderer;
        return 0;
    }
    return reinterpret_cast<jlong>(renderer);
}

JNIEXPORT jint JNICALL
Java_com_lilac_anime_android_player_NativeGlBridge_nativeGetOesTextureId(JNIEnv*, jclass, jlong handle) {
    auto* renderer = fromHandle(handle);
    return renderer ? static_cast<jint>(renderer->oesTextureId()) : 0;
}

JNIEXPORT jstring JNICALL
Java_com_lilac_anime_android_player_NativeGlBridge_nativeProbeJson(JNIEnv* env, jclass, jlong handle) {
    auto* renderer = fromHandle(handle);
    if (!renderer) {
        return env->NewStringUTF("{\"ok\":false}");
    }
    const auto& info = renderer->probeInfo();
    std::ostringstream ss;
    ss << "{\"ok\":true"
       << ",\"glesMajor\":" << info.glesMajor
       << ",\"glesMinor\":" << info.glesMinor
       << ",\"computeSupported\":" << (info.computeSupported ? "true" : "false")
       << ",\"interpComputeReady\":" << (info.interpComputeReady ? "true" : "false")
       << ",\"vulkanComputeReady\":" << (info.vulkanComputeReady ? "true" : "false")
       << ",\"vulkanAsyncQueue\":" << (info.vulkanAsyncQueue ? "true" : "false")
       << ",\"vkDevice\":\"" << jsonEscape(info.vkDevice) << "\""
       << ",\"renderer\":\"" << jsonEscape(info.renderer) << "\""
       << ",\"version\":\"" << jsonEscape(info.version) << "\""
       << "}";
    return env->NewStringUTF(ss.str().c_str());
}

JNIEXPORT jboolean JNICALL
Java_com_lilac_anime_android_player_NativeGlBridge_nativeSetSurface(
    JNIEnv* env, jclass, jlong handle, jobject surface, jint width, jint height) {
    auto* renderer = fromHandle(handle);
    if (!renderer) return JNI_FALSE;
    ANativeWindow* window = surface ? ANativeWindow_fromSurface(env, surface) : nullptr;
    return renderer->setWindow(window, width, height) ? JNI_TRUE : JNI_FALSE;
}

JNIEXPORT void JNICALL
Java_com_lilac_anime_android_player_NativeGlBridge_nativeResize(
    JNIEnv*, jclass, jlong handle, jint width, jint height) {
    auto* renderer = fromHandle(handle);
    if (renderer) renderer->resize(width, height);
}

JNIEXPORT void JNICALL
Java_com_lilac_anime_android_player_NativeGlBridge_nativeSetVideoInfo(
    JNIEnv*, jclass, jlong handle, jint videoWidth, jint videoHeight, jint aspectMode) {
    auto* renderer = fromHandle(handle);
    if (renderer) renderer->setVideoInfo(videoWidth, videoHeight, aspectMode);
}

JNIEXPORT void JNICALL
Java_com_lilac_anime_android_player_NativeGlBridge_nativeSetOptions(
    JNIEnv*, jclass, jlong handle, jint targetFps, jboolean dedup, jint upscaleMode, jint maskLevel, jboolean useVulkan) {
    auto* renderer = fromHandle(handle);
    if (renderer) renderer->setOptions(targetFps, dedup == JNI_TRUE, upscaleMode, maskLevel, useVulkan == JNI_TRUE);
}

JNIEXPORT void JNICALL
Java_com_lilac_anime_android_player_NativeGlBridge_nativeSetAiOptions(
    JNIEnv*, jclass, jlong handle, jint mode, jint inW, jint inH, jboolean gsr) {
    auto* renderer = fromHandle(handle);
    if (renderer) renderer->setAiOptions(mode, inW, inH, gsr == JNI_TRUE);
}

JNIEXPORT jlong JNICALL
Java_com_lilac_anime_android_player_NativeGlBridge_nativeAiPollJob(
    JNIEnv* env, jclass, jlong handle, jobject inBuf) {
    auto* renderer = fromHandle(handle);
    if (!renderer || !inBuf) return 0;
    auto* ptr = static_cast<uint8_t*>(env->GetDirectBufferAddress(inBuf));
    const jlong capBytes = env->GetDirectBufferCapacity(inBuf);
    if (!ptr || capBytes <= 0) return 0;
    return static_cast<jlong>(renderer->aiPollJob(ptr, static_cast<size_t>(capBytes)));
}

JNIEXPORT void JNICALL
Java_com_lilac_anime_android_player_NativeGlBridge_nativeAiSubmitResult(
    JNIEnv* env, jclass, jlong handle, jlong jobId, jobject outBuf) {
    auto* renderer = fromHandle(handle);
    if (!renderer || jobId <= 0) return;
    if (!outBuf) {
        renderer->aiSubmitResult(static_cast<uint64_t>(jobId), nullptr, 0);
        return;
    }
    const auto* ptr = static_cast<const uint8_t*>(env->GetDirectBufferAddress(outBuf));
    const jlong capBytes = env->GetDirectBufferCapacity(outBuf);
    if (!ptr || capBytes <= 0) {
        renderer->aiSubmitResult(static_cast<uint64_t>(jobId), nullptr, 0);
        return;
    }
    renderer->aiSubmitResult(static_cast<uint64_t>(jobId), ptr, static_cast<size_t>(capBytes));
}

JNIEXPORT void JNICALL
Java_com_lilac_anime_android_player_NativeGlBridge_nativeSetCleanupConfig(
    JNIEnv* env, jclass, jlong handle,
    jint wmMode, jboolean eraseEnabled, jboolean preview,
    jfloatArray wmRectsArr, jint wmRectCount,
    jfloatArray eraseRectsArr, jint eraseRectCount) {
    auto* renderer = fromHandle(handle);
    if (!renderer) return;
    lilac::CleanupConfig cfg;
    cfg.wmMode = wmMode;
    cfg.eraseEnabled = (eraseEnabled == JNI_TRUE);
    cfg.preview = (preview == JNI_TRUE);
    cfg.wmRectCount = std::max(0, std::min(4, static_cast<int>(wmRectCount)));
    cfg.eraseRectCount = std::max(0, std::min(4, static_cast<int>(eraseRectCount)));
    if (wmRectsArr && cfg.wmRectCount > 0) {
        const jsize n = std::min(env->GetArrayLength(wmRectsArr), cfg.wmRectCount * 4);
        env->GetFloatArrayRegion(wmRectsArr, 0, n, cfg.wmRects);
    }
    if (eraseRectsArr && cfg.eraseRectCount > 0) {
        const jsize n = std::min(env->GetArrayLength(eraseRectsArr), cfg.eraseRectCount * 4);
        env->GetFloatArrayRegion(eraseRectsArr, 0, n, cfg.eraseRects);
    }
    renderer->setCleanupConfig(cfg);
}

JNIEXPORT void JNICALL
Java_com_lilac_anime_android_player_NativeGlBridge_nativeSetCleanupMask(
    JNIEnv* env, jclass, jlong handle,
    jint width, jint height,
    jfloat originX, jfloat originY, jfloat extentX, jfloat extentY,
    jbyteArray rgbaArr) {
    auto* renderer = fromHandle(handle);
    if (!renderer) return;
    const float box[4] = {originX, originY, extentX, extentY};
    if (!rgbaArr || width <= 0 || height <= 0) {
        renderer->setCleanupMask(0, 0, box, nullptr, 0);
        return;
    }
    const jsize len = env->GetArrayLength(rgbaArr);
    jbyte* ptr = env->GetByteArrayElements(rgbaArr, nullptr);
    if (ptr) {
        renderer->setCleanupMask(width, height, box, reinterpret_cast<const uint8_t*>(ptr),
                                 static_cast<size_t>(len));
        env->ReleaseByteArrayElements(rgbaArr, ptr, JNI_ABORT);
    }
}

JNIEXPORT void JNICALL
Java_com_lilac_anime_android_player_NativeGlBridge_nativeResetPipeline(JNIEnv*, jclass, jlong handle) {
    auto* renderer = fromHandle(handle);
    if (renderer) renderer->resetPipeline();
}

JNIEXPORT jboolean JNICALL
Java_com_lilac_anime_android_player_NativeGlBridge_nativeOnVideoFrame(
    JNIEnv* env, jclass, jlong handle, jfloatArray stMatrixArr,
    jdouble mediaTimeSec, jlong nowNs, jfloat playbackRate) {
    auto* renderer = fromHandle(handle);
    if (!renderer || !stMatrixArr) return JNI_FALSE;
    float mat[16];
    env->GetFloatArrayRegion(stMatrixArr, 0, 16, mat);
    return renderer->onVideoFrame(mat, mediaTimeSec, nowNs, playbackRate) ? JNI_TRUE : JNI_FALSE;
}

JNIEXPORT jboolean JNICALL
Java_com_lilac_anime_android_player_NativeGlBridge_nativeOnVsync(
    JNIEnv*, jclass, jlong handle, jlong frameTimeNs, jfloat playbackRate, jboolean playing, jboolean forceDraw) {
    auto* renderer = fromHandle(handle);
    if (!renderer) return JNI_FALSE;
    return renderer->onVsync(frameTimeNs, playbackRate, playing == JNI_TRUE, forceDraw == JNI_TRUE)
        ? JNI_TRUE : JNI_FALSE;
}

JNIEXPORT jboolean JNICALL
Java_com_lilac_anime_android_player_NativeGlBridge_nativeRenderPassthrough(
    JNIEnv* env, jclass, jlong handle, jfloatArray stMatrixArr, jlong presentationTimeNs) {
    auto* renderer = fromHandle(handle);
    if (!renderer || !stMatrixArr) return JNI_FALSE;
    float mat[16];
    env->GetFloatArrayRegion(stMatrixArr, 0, 16, mat);
    return renderer->renderPassthrough(mat, presentationTimeNs) ? JNI_TRUE : JNI_FALSE;
}

JNIEXPORT jstring JNICALL
Java_com_lilac_anime_android_player_NativeGlBridge_nativeConsumeStatsJson(JNIEnv* env, jclass, jlong handle) {
    auto* renderer = fromHandle(handle);
    if (!renderer) return env->NewStringUTF("{}");
    std::string out = renderer->consumeStatsJson();
    return env->NewStringUTF(out.c_str());
}

JNIEXPORT void JNICALL
Java_com_lilac_anime_android_player_NativeGlBridge_nativeDestroy(JNIEnv*, jclass, jlong handle) {
    auto* renderer = fromHandle(handle);
    delete renderer;
}

JNIEXPORT jlong JNICALL
Java_com_lilac_anime_android_player_NativeGlBridge_nativeNcnnRifeCreate(
    JNIEnv* env, jclass, jstring paramPathJ, jstring binPathJ) {
    if (!paramPathJ || !binPathJ) return 0;
    const char* pStr = env->GetStringUTFChars(paramPathJ, nullptr);
    const char* bStr = env->GetStringUTFChars(binPathJ, nullptr);
    std::string paramPath(pStr ? pStr : "");
    std::string binPath(bStr ? bStr : "");
    if (pStr) env->ReleaseStringUTFChars(paramPathJ, pStr);
    if (bStr) env->ReleaseStringUTFChars(binPathJ, bStr);

    auto* rife = new lilac::NcnnRife();
    std::string devName, err;
    if (!rife->load(paramPath, binPath, devName, err)) {
        delete rife;
        return 0;
    }
    return reinterpret_cast<jlong>(rife);
}

JNIEXPORT jboolean JNICALL
Java_com_lilac_anime_android_player_NativeGlBridge_nativeNcnnRifeRun(
    JNIEnv* env, jclass, jlong rifeHandle, jobject inBuf, jobject outBuf, jint w, jint h) {
    auto* rife = reinterpret_cast<lilac::NcnnRife*>(rifeHandle);
    if (!rife || !inBuf || !outBuf || w <= 0 || h <= 0) return JNI_FALSE;
    const auto* inPtr = static_cast<const uint8_t*>(env->GetDirectBufferAddress(inBuf));
    auto* outPtr = static_cast<uint8_t*>(env->GetDirectBufferAddress(outBuf));
    const jlong inBytes = env->GetDirectBufferCapacity(inBuf);
    const jlong outBytes = env->GetDirectBufferCapacity(outBuf);
    if (!inPtr || !outPtr || inBytes <= 0 || outBytes <= 0) return JNI_FALSE;
    const bool ok = rife->runFlow(inPtr, static_cast<size_t>(inBytes),
                                  outPtr, static_cast<size_t>(outBytes), w, h);
    return ok ? JNI_TRUE : JNI_FALSE;
}

JNIEXPORT void JNICALL
Java_com_lilac_anime_android_player_NativeGlBridge_nativeNcnnRifeDestroy(JNIEnv*, jclass, jlong rifeHandle) {
    auto* rife = reinterpret_cast<lilac::NcnnRife*>(rifeHandle);
    delete rife;
}

} // extern "C"
