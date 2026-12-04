// JNI door to whisper.cpp (CPU, linked in statically with its own ggml) for WhisperNative.kt.
// init(model, threads) -> handle, transcribe(handle, 16 kHz mono samples, threads) -> UTF-8 JSON [[t0, t1, "text"], ...]
// with t0/t1 in seconds (null when it failed or was aborted), abort(handle), free(handle).
#include <jni.h>
#include <android/log.h>
#include <atomic>
#include <cstdio>
#include <string>
#include "whisper.h"

namespace {

struct Session {
    whisper_context * ctx = nullptr;
    std::atomic<bool> stop{false};
};

void on_log(ggml_log_level level, const char * text, void *) {
    if (level == GGML_LOG_LEVEL_ERROR || level == GGML_LOG_LEVEL_WARN) {
        __android_log_print(level == GGML_LOG_LEVEL_ERROR ? ANDROID_LOG_ERROR : ANDROID_LOG_WARN, "LilacWhisper", "%s", text);
    }
}

bool should_abort(void * data) {
    return static_cast<Session *>(data)->stop.load();
}

void quote(std::string & out, const char * text) {
    out += '"';
    for (const unsigned char * p = reinterpret_cast<const unsigned char *>(text); *p; ++p) {
        switch (*p) {
            case '"': out += "\\\""; break;
            case '\\': out += "\\\\"; break;
            case '\n': out += "\\n"; break;
            case '\r': out += "\\r"; break;
            case '\t': out += "\\t"; break;
            default:
                if (*p < 0x20) {
                    char buf[8];
                    snprintf(buf, sizeof buf, "\\u%04x", *p);
                    out += buf;
                } else {
                    out += static_cast<char>(*p);
                }
        }
    }
    out += '"';
}

} // namespace

extern "C" JNIEXPORT jlong JNICALL
Java_com_lilac_anime_android_WhisperNative_init(JNIEnv * env, jclass, jstring model) {
    whisper_log_set(on_log, nullptr);
    const char * path = env->GetStringUTFChars(model, nullptr);
    whisper_context_params params = whisper_context_default_params();
    params.use_gpu = false;
    whisper_context * ctx = whisper_init_from_file_with_params(path, params);
    env->ReleaseStringUTFChars(model, path);
    if (!ctx) return 0;
    auto * session = new Session();
    session->ctx = ctx;
    return reinterpret_cast<jlong>(session);
}

extern "C" JNIEXPORT jbyteArray JNICALL
Java_com_lilac_anime_android_WhisperNative_transcribe(JNIEnv * env, jclass, jlong handle, jfloatArray samples, jint threads) {
    auto * session = reinterpret_cast<Session *>(handle);
    if (!session) return nullptr;
    session->stop = false;
    whisper_full_params params = whisper_full_default_params(WHISPER_SAMPLING_GREEDY);
    params.n_threads = threads > 0 ? threads : 4;
    params.language = "ja";
    params.detect_language = false;
    params.no_context = true;
    params.temperature = 0.0f;
    params.print_progress = false;
    params.print_realtime = false;
    params.print_special = false;
    params.print_timestamps = false;
    params.abort_callback = should_abort;
    params.abort_callback_user_data = session;
    jsize count = env->GetArrayLength(samples);
    jfloat * data = env->GetFloatArrayElements(samples, nullptr);
    int status = whisper_full(session->ctx, params, data, count);
    env->ReleaseFloatArrayElements(samples, data, JNI_ABORT);
    if (status != 0 || session->stop.load()) return nullptr;
    std::string out = "[";
    int segments = whisper_full_n_segments(session->ctx);
    for (int i = 0; i < segments; ++i) {
        char times[64];
        snprintf(times, sizeof times, "%s[%.2f,%.2f,", i ? "," : "",
                 whisper_full_get_segment_t0(session->ctx, i) / 100.0, whisper_full_get_segment_t1(session->ctx, i) / 100.0);
        out += times;
        quote(out, whisper_full_get_segment_text(session->ctx, i));
        out += ']';
    }
    out += ']';
    jbyteArray result = env->NewByteArray(static_cast<jsize>(out.size()));
    env->SetByteArrayRegion(result, 0, static_cast<jsize>(out.size()), reinterpret_cast<const jbyte *>(out.data()));
    return result;
}

extern "C" JNIEXPORT void JNICALL
Java_com_lilac_anime_android_WhisperNative_abort(JNIEnv *, jclass, jlong handle) {
    if (auto * session = reinterpret_cast<Session *>(handle)) session->stop = true;
}

extern "C" JNIEXPORT void JNICALL
Java_com_lilac_anime_android_WhisperNative_free(JNIEnv *, jclass, jlong handle) {
    auto * session = reinterpret_cast<Session *>(handle);
    if (!session) return;
    whisper_free(session->ctx);
    delete session;
}
