// whisper.cpp on llama's ggml (libwhisperimpl.so), dlopened by whisper_jni.cpp. Four C functions:
// lw_init(model, device) -> session (device: "cpu", or the name of a ggml device such as "HTP0", "GPUOpenCL",
// "Vulkan0"; null when that device is not there or the model does not load), lw_transcribe(session, 16 kHz mono
// samples, threads) -> UTF-8 JSON [[t0, t1, "text"], ...] in seconds (null when it failed or was aborted),
// lw_abort(session), lw_free(session).
#include <android/log.h>
#include <atomic>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include "ggml.h"
#include "ggml-backend.h"
#include "whisper.h"

namespace {

struct Session {
    whisper_context * ctx = nullptr;
    std::atomic<bool> stop{false};
    std::string out;
};

void on_log(ggml_log_level level, const char * text, void *) {
    if (level == GGML_LOG_LEVEL_ERROR || level == GGML_LOG_LEVEL_WARN) {
        __android_log_print(level == GGML_LOG_LEVEL_ERROR ? ANDROID_LOG_ERROR : ANDROID_LOG_WARN, "LilacWhisper", "%s", text);
    }
}

// ggml stops the app on a failed assertion (a backend that cannot run an operation, ...): its message, which goes to
// stderr, is put in the log first, where WhisperService's "trying" mark lets the next start know what happened.
void on_ggml_abort(const char * message) {
    __android_log_print(ANDROID_LOG_FATAL, "LilacWhisper", "ggml abort: %s", message);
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

// Vulkan is not linked into libggml.so (as in llama_jni.cpp): loaded from the app's native library folder.
void load_vulkan() {
    static bool tried = false;
    if (tried) return;
    tried = true;
    const char * dir = getenv("LILAC_NATIVE_LIB_DIR");
    std::string path = dir && *dir ? std::string(dir) + "/libggml-vulkan.so" : "libggml-vulkan.so";
    if (!ggml_backend_load(path.c_str()) && path != "libggml-vulkan.so") ggml_backend_load("libggml-vulkan.so");
}

// whisper.cpp picks its GPU by its place among the GPU devices: the place of the one named `name`, or -1.
int gpu_index(const char * name) {
    int index = 0;
    for (size_t i = 0; i < ggml_backend_dev_count(); ++i) {
        ggml_backend_dev_t dev = ggml_backend_dev_get(i);
        enum ggml_backend_dev_type type = ggml_backend_dev_type(dev);
        if (type != GGML_BACKEND_DEVICE_TYPE_GPU && type != GGML_BACKEND_DEVICE_TYPE_IGPU) continue;
        if (strcmp(ggml_backend_dev_name(dev), name) == 0) return index;
        ++index;
    }
    return -1;
}

} // namespace

extern "C" __attribute__((visibility("default"))) void * lw_init(const char * model, const char * device) {
    whisper_log_set(on_log, nullptr);
    ggml_set_abort_callback(on_ggml_abort);
    whisper_context_params params = whisper_context_default_params();
    bool cpu = !device || !*device || strcmp(device, "cpu") == 0;
    if (cpu) {
        params.use_gpu = false;
    } else {
        if (strncmp(device, "Vulkan", 6) == 0) load_vulkan();
        int index = gpu_index(device);
        if (index < 0) {
            __android_log_print(ANDROID_LOG_WARN, "LilacWhisper", "no ggml device %s", device);
            return nullptr;
        }
        params.use_gpu = true;
        params.gpu_device = index;
    }
    whisper_context * ctx = whisper_init_from_file_with_params(model, params);
    if (!ctx) return nullptr;
    auto * session = new Session();
    session->ctx = ctx;
    return session;
}

extern "C" __attribute__((visibility("default"))) const char * lw_transcribe(void * handle, const float * data, int count, int threads, int * length) {
    auto * session = static_cast<Session *>(handle);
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
    int status = whisper_full(session->ctx, params, data, count);
    if (status != 0 || session->stop.load()) return nullptr;
    std::string & out = session->out;
    out = "[";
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
    *length = static_cast<int>(out.size());
    return out.data();
}

extern "C" __attribute__((visibility("default"))) void lw_abort(void * handle) {
    if (auto * session = static_cast<Session *>(handle)) session->stop = true;
}

extern "C" __attribute__((visibility("default"))) void lw_free(void * handle) {
    auto * session = static_cast<Session *>(handle);
    if (!session) return;
    whisper_free(session->ctx);
    delete session;
}

extern "C" __attribute__((visibility("default"))) void * lw_vad_init(const char * model, int threads) {
    whisper_log_set(on_log, nullptr);
    ggml_set_abort_callback(on_ggml_abort);
    whisper_vad_context_params params = whisper_vad_default_context_params();
    params.n_threads = threads > 0 ? threads : 2;
    params.use_gpu = false;
    return whisper_vad_init_from_file_with_params(model, params);
}

extern "C" __attribute__((visibility("default"))) int lw_vad_process(
    void * handle, const float * data, int count, float * out_probs, int max_probs) {
    auto * vctx = static_cast<whisper_vad_context *>(handle);
    if (!vctx || !data || count <= 0 || !out_probs || max_probs <= 0) return -1;
    if (!whisper_vad_detect_speech_no_reset(vctx, data, count)) return -1;
    int n = whisper_vad_n_probs(vctx);
    const float * probs = whisper_vad_probs(vctx);
    if (!probs || n <= 0) return 0;
    int copy_n = n < max_probs ? n : max_probs;
    memcpy(out_probs, probs, static_cast<size_t>(copy_n) * sizeof(float));
    return copy_n;
}

extern "C" __attribute__((visibility("default"))) void lw_vad_free(void * handle) {
    if (auto * vctx = static_cast<whisper_vad_context *>(handle)) {
        whisper_vad_free(vctx);
    }
}
