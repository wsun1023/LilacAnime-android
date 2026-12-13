// JNI door to whisper.cpp for WhisperNative.kt. whisper.cpp itself is in libwhisperimpl.so (see whisper_impl.cpp),
// on llama's libggml*.so: it is dlopened by the first init, after the backends' environment (Hexagon, OpenCL) is set,
// since ggml reads it once when its devices are first listed, and dlclosed when the last session is freed.
// init(model, device, envKeys, envValues) -> handle (0 when it failed), transcribe(handle, 16 kHz mono samples,
// threads) -> UTF-8 JSON [[t0, t1, "text"], ...] with t0/t1 in seconds (null when it failed or was aborted),
// abort(handle), free(handle).
#include <jni.h>
#include <android/log.h>
#include <dlfcn.h>
#include <cstdlib>
#include <mutex>
#include <vector>

namespace {

using InitFn = void * (*)(const char *, const char *);
using TranscribeFn = const char * (*)(void *, const float *, int, int, int *);
using HandleFn = void (*)(void *);
using VadInitFn = void * (*)(const char *, int);
using VadProcessFn = int (*)(void *, const float *, int, float *, int);

std::mutex lock;
void * lib = nullptr;
int sessions = 0;
InitFn lw_init = nullptr;
TranscribeFn lw_transcribe = nullptr;
HandleFn lw_abort = nullptr;
HandleFn lw_free = nullptr;
VadInitFn lw_vad_init = nullptr;
VadProcessFn lw_vad_process = nullptr;
HandleFn lw_vad_free = nullptr;

bool open_lib() {
    if (lib) return true;
    lib = dlopen("libwhisperimpl.so", RTLD_NOW | RTLD_LOCAL);
    if (!lib) {
        const char * err = dlerror();
        __android_log_print(ANDROID_LOG_ERROR, "LilacWhisper", "dlopen(libwhisperimpl.so): %s", err ? err : "?");
        return false;
    }
    lw_init = reinterpret_cast<InitFn>(dlsym(lib, "lw_init"));
    lw_transcribe = reinterpret_cast<TranscribeFn>(dlsym(lib, "lw_transcribe"));
    lw_abort = reinterpret_cast<HandleFn>(dlsym(lib, "lw_abort"));
    lw_free = reinterpret_cast<HandleFn>(dlsym(lib, "lw_free"));
    lw_vad_init = reinterpret_cast<VadInitFn>(dlsym(lib, "lw_vad_init"));
    lw_vad_process = reinterpret_cast<VadProcessFn>(dlsym(lib, "lw_vad_process"));
    lw_vad_free = reinterpret_cast<HandleFn>(dlsym(lib, "lw_vad_free"));
    if (lw_init && lw_transcribe && lw_abort && lw_free) return true;
    __android_log_print(ANDROID_LOG_ERROR, "LilacWhisper", "libwhisperimpl.so is missing lw_* functions");
    dlclose(lib);
    lib = nullptr;
    return false;
}

void close_lib_if_unused() {
    if (lib && sessions == 0) {
        dlclose(lib);
        lib = nullptr;
    }
}

void set_env(JNIEnv * env, jobjectArray keys, jobjectArray values) {
    if (!keys || !values) return;
    jsize count = env->GetArrayLength(keys) < env->GetArrayLength(values) ? env->GetArrayLength(keys) : env->GetArrayLength(values);
    for (jsize i = 0; i < count; ++i) {
        auto key = static_cast<jstring>(env->GetObjectArrayElement(keys, i));
        auto value = static_cast<jstring>(env->GetObjectArrayElement(values, i));
        if (key && value) {
            const char * k = env->GetStringUTFChars(key, nullptr);
            const char * v = env->GetStringUTFChars(value, nullptr);
            if (k && v) {
                if (*v) setenv(k, v, 1); else unsetenv(k);
            }
            if (k) env->ReleaseStringUTFChars(key, k);
            if (v) env->ReleaseStringUTFChars(value, v);
        }
        if (key) env->DeleteLocalRef(key);
        if (value) env->DeleteLocalRef(value);
    }
}

} // namespace

extern "C" JNIEXPORT jlong JNICALL
Java_com_lilac_anime_android_WhisperNative_init(JNIEnv * env, jclass, jstring model, jstring device, jobjectArray envKeys, jobjectArray envValues) {
    std::lock_guard<std::mutex> guard(lock);
    if (!lib) set_env(env, envKeys, envValues);
    if (!open_lib()) return 0;
    const char * path = env->GetStringUTFChars(model, nullptr);
    const char * dev = device ? env->GetStringUTFChars(device, nullptr) : nullptr;
    void * session = lw_init(path, dev ? dev : "cpu");
    env->ReleaseStringUTFChars(model, path);
    if (dev) env->ReleaseStringUTFChars(device, dev);
    if (!session) {
        close_lib_if_unused();
        return 0;
    }
    ++sessions;
    return reinterpret_cast<jlong>(session);
}

extern "C" JNIEXPORT jbyteArray JNICALL
Java_com_lilac_anime_android_WhisperNative_transcribe(JNIEnv * env, jclass, jlong handle, jfloatArray samples, jint threads) {
    if (!handle || !lw_transcribe) return nullptr;
    jsize count = env->GetArrayLength(samples);
    jfloat * data = env->GetFloatArrayElements(samples, nullptr);
    int length = 0;
    const char * out = lw_transcribe(reinterpret_cast<void *>(handle), data, count, threads, &length);
    env->ReleaseFloatArrayElements(samples, data, JNI_ABORT);
    if (!out) return nullptr;
    jbyteArray result = env->NewByteArray(length);
    env->SetByteArrayRegion(result, 0, length, reinterpret_cast<const jbyte *>(out));
    return result;
}

extern "C" JNIEXPORT void JNICALL
Java_com_lilac_anime_android_WhisperNative_abort(JNIEnv *, jclass, jlong handle) {
    if (handle && lw_abort) lw_abort(reinterpret_cast<void *>(handle));
}

extern "C" JNIEXPORT void JNICALL
Java_com_lilac_anime_android_WhisperNative_free(JNIEnv *, jclass, jlong handle) {
    std::lock_guard<std::mutex> guard(lock);
    if (!handle || !lw_free) return;
    lw_free(reinterpret_cast<void *>(handle));
    --sessions;
    close_lib_if_unused();
}

extern "C" JNIEXPORT jlong JNICALL
Java_com_lilac_anime_android_WhisperNative_vadInit(JNIEnv * env, jclass, jstring model, jint threads) {
    std::lock_guard<std::mutex> guard(lock);
    if (!open_lib()) return 0;
    if (!lw_vad_init || !lw_vad_process || !lw_vad_free) {
        close_lib_if_unused();
        return 0;
    }
    const char * path = env->GetStringUTFChars(model, nullptr);
    void * vctx = lw_vad_init(path, threads);
    env->ReleaseStringUTFChars(model, path);
    if (!vctx) {
        close_lib_if_unused();
        return 0;
    }
    ++sessions;
    return reinterpret_cast<jlong>(vctx);
}

extern "C" JNIEXPORT jfloatArray JNICALL
Java_com_lilac_anime_android_WhisperNative_vadProcess(JNIEnv * env, jclass, jlong handle, jfloatArray samples, jint count) {
    if (!handle || !lw_vad_process || !samples || count <= 0) return nullptr;
    jsize arrLen = env->GetArrayLength(samples);
    int n = count < arrLen ? count : arrLen;
    if (n <= 0) return nullptr;
    int maxProbs = (n / 512) + 8;
    std::vector<float> probs(static_cast<size_t>(maxProbs));
    jfloat * data = env->GetFloatArrayElements(samples, nullptr);
    int got = lw_vad_process(reinterpret_cast<void *>(handle), data, n, probs.data(), maxProbs);
    env->ReleaseFloatArrayElements(samples, data, JNI_ABORT);
    if (got < 0) return nullptr;
    jfloatArray out = env->NewFloatArray(got);
    if (out && got > 0) env->SetFloatArrayRegion(out, 0, got, probs.data());
    return out;
}

extern "C" JNIEXPORT void JNICALL
Java_com_lilac_anime_android_WhisperNative_vadFree(JNIEnv *, jclass, jlong handle) {
    std::lock_guard<std::mutex> guard(lock);
    if (!handle || !lw_vad_free) return;
    lw_vad_free(reinterpret_cast<void *>(handle));
    --sessions;
    close_lib_if_unused();
}
