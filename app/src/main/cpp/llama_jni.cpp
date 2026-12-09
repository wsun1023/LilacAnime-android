// JNI bridge for running llama.cpp (Snapdragon Hexagon NPU + Adreno OpenCL + Vulkan GPU for Exynos/ARM64 + ARM64 CPU)
// inside the isolated Android :localai service process.

#include <jni.h>
#include <android/log.h>
#include <dlfcn.h>
#include <fcntl.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <unistd.h>

#include <atomic>
#include <cstdio>
#include <string>
#include <thread>
#include <vector>

#define LOG_TAG "LilacLlama"
#define LOGI(...) __android_log_print(ANDROID_LOG_INFO, LOG_TAG, __VA_ARGS__)
#define LOGE(...) __android_log_print(ANDROID_LOG_ERROR, LOG_TAG, __VA_ARGS__)

namespace {

using LlamaServerMainFn = int (*)(int, char**);
using LlamaServerTerminateFn = void (*)();

std::atomic<void*> g_server_handle{nullptr};

bool probe_dlopen(const char* const* candidates, size_t count, const char* required_sym, std::string& matched) {
    for (size_t i = 0; i < count; ++i) {
        void* h = dlopen(candidates[i], RTLD_LAZY | RTLD_LOCAL);
        if (h) {
            bool ok = !required_sym || dlsym(h, required_sym) != nullptr;
            dlclose(h);
            if (ok) {
                matched = candidates[i];
                return true;
            }
        }
    }
    return false;
}

} // namespace

extern "C" {

JNIEXPORT jboolean JNICALL
Java_com_lilac_anime_android_LlamaNative_nativeIsArm64(JNIEnv*, jclass) {
#if defined(__aarch64__)
    return JNI_TRUE;
#else
    return JNI_FALSE;
#endif
}

JNIEXPORT jboolean JNICALL
Java_com_lilac_anime_android_LlamaNative_nativeHasOpenCL(JNIEnv*, jclass) {
#if defined(__aarch64__)
    static const char* const candidates[] = {
        "libOpenCL.so",
        "/vendor/lib64/libOpenCL.so",
        "/system/vendor/lib64/libOpenCL.so",
        "libOpenCL_adreno.so",
        "/vendor/lib64/libOpenCL_adreno.so",
        "libOpenCL-pixel.so",
        "libOpenCL-car.so",
    };
    std::string matched;
    return probe_dlopen(candidates, sizeof(candidates) / sizeof(candidates[0]), "clGetPlatformIDs", matched)
        ? JNI_TRUE : JNI_FALSE;
#else
    return JNI_FALSE;
#endif
}

JNIEXPORT jboolean JNICALL
Java_com_lilac_anime_android_LlamaNative_nativeHasVulkan(JNIEnv*, jclass) {
#if defined(__aarch64__)
    void* h = dlopen("libvulkan.so", RTLD_LAZY | RTLD_LOCAL);
    if (!h) {
        return JNI_FALSE;
    }
    bool ok = dlsym(h, "vkCreateInstance") != nullptr &&
              dlsym(h, "vkGetPhysicalDeviceFeatures2") != nullptr;
    dlclose(h);
    return ok ? JNI_TRUE : JNI_FALSE;
#else
    return JNI_FALSE;
#endif
}

JNIEXPORT jboolean JNICALL
Java_com_lilac_anime_android_LlamaNative_nativeHasHexagon(JNIEnv*, jclass) {
#if defined(__aarch64__)
    static const char* const candidates[] = {
        "libcdsprpc.so",
        "/vendor/lib64/libcdsprpc.so",
        "/system/vendor/lib64/libcdsprpc.so",
    };
    std::string matched;
    return probe_dlopen(candidates, sizeof(candidates) / sizeof(candidates[0]), "remote_session_control", matched)
        ? JNI_TRUE : JNI_FALSE;
#else
    return JNI_FALSE;
#endif
}

JNIEXPORT jboolean JNICALL
Java_com_lilac_anime_android_LlamaNative_nativeHasExynosEnn(JNIEnv*, jclass) {
#if defined(__aarch64__)
    static const char* const candidates[] = {
        "libenn_public_api_cpp.so",
        "libenn_public_api_ndk.so",
        "/vendor/lib64/libenn_public_api_cpp.so",
        "/vendor/lib64/libenn_public_api_ndk.so",
    };
    std::string matched;
    return probe_dlopen(candidates, sizeof(candidates) / sizeof(candidates[0]), nullptr, matched)
        ? JNI_TRUE : JNI_FALSE;
#else
    return JNI_FALSE;
#endif
}

// Whether any of these system libraries loads here (MediaTek NeuroPilot, Google Tensor Edge TPU, ...).
JNIEXPORT jboolean JNICALL
Java_com_lilac_anime_android_LlamaNative_nativeCanLoadAny(JNIEnv* env, jclass, jobjectArray names) {
#if defined(__aarch64__)
    const jsize count = names ? env->GetArrayLength(names) : 0;
    for (jsize i = 0; i < count; ++i) {
        auto name = static_cast<jstring>(env->GetObjectArrayElement(names, i));
        if (!name) continue;
        const char* chars = env->GetStringUTFChars(name, nullptr);
        void* h = chars ? dlopen(chars, RTLD_LAZY | RTLD_LOCAL) : nullptr;
        if (chars) env->ReleaseStringUTFChars(name, chars);
        env->DeleteLocalRef(name);
        if (h) {
            dlclose(h);
            return JNI_TRUE;
        }
    }
#endif
    return JNI_FALSE;
}

JNIEXPORT jint JNICALL
Java_com_lilac_anime_android_LlamaNative_nativeRunServer(
    JNIEnv* env,
    jclass,
    jobjectArray jArgs,
    jobjectArray jEnvKeys,
    jobjectArray jEnvVals,
    jstring jLogPath
) {
#if !defined(__aarch64__)
    LOGE("Local AI llama.cpp requires arm64-v8a");
    return -101;
#else
    // Apply environment variables BEFORE dlopen() so ggml-hexagon and ggml-opencl pick them up on init.
    if (jEnvKeys && jEnvVals) {
        jsize nEnv = env->GetArrayLength(jEnvKeys);
        jsize nVal = env->GetArrayLength(jEnvVals);
        jsize count = nEnv < nVal ? nEnv : nVal;
        for (jsize i = 0; i < count; ++i) {
            auto jk = static_cast<jstring>(env->GetObjectArrayElement(jEnvKeys, i));
            auto jv = static_cast<jstring>(env->GetObjectArrayElement(jEnvVals, i));
            if (jk && jv) {
                const char* ck = env->GetStringUTFChars(jk, nullptr);
                const char* cv = env->GetStringUTFChars(jv, nullptr);
                if (ck && cv) {
                    if (cv[0] == '\0') {
                        unsetenv(ck);
                    } else {
                        setenv(ck, cv, 1);
                    }
                }
                if (ck) env->ReleaseStringUTFChars(jk, ck);
                if (cv) env->ReleaseStringUTFChars(jv, cv);
            }
            if (jk) env->DeleteLocalRef(jk);
            if (jv) env->DeleteLocalRef(jv);
        }
    }

    // LILAC_THREAD_NICE: this thread's nice value, which every thread llama-server starts from it inherits (Linux
    // threads take their creator's), so the app's screen and video player go before the translation on the CPU.
    // Below 10, so the threads stay out of Android's background group (the little cores only).
    const char* nice = getenv("LILAC_THREAD_NICE");
    if (nice && nice[0] != '\0') {
        int value = atoi(nice);
        if (value > 0 && value < 10 && setpriority(PRIO_PROCESS, static_cast<id_t>(gettid()), value) != 0) {
            LOGE("setpriority(%d) failed", value);
        }
    }

    std::string logPath;
    if (jLogPath) {
        const char* p = env->GetStringUTFChars(jLogPath, nullptr);
        if (p) {
            logPath = p;
            env->ReleaseStringUTFChars(jLogPath, p);
        }
    }

    std::vector<std::string> argStorage;
    if (jArgs) {
        jsize argc = env->GetArrayLength(jArgs);
        argStorage.reserve(static_cast<size_t>(argc));
        for (jsize i = 0; i < argc; ++i) {
            auto ja = static_cast<jstring>(env->GetObjectArrayElement(jArgs, i));
            if (ja) {
                const char* ca = env->GetStringUTFChars(ja, nullptr);
                argStorage.emplace_back(ca ? ca : "");
                if (ca) env->ReleaseStringUTFChars(ja, ca);
                env->DeleteLocalRef(ja);
            }
        }
    }
    if (argStorage.empty()) {
        argStorage.emplace_back("llama-server");
    }

    // Redirect stdout and stderr into a pipe so we simultaneously write to logPath and logcat.
    int pipeFds[2] = {-1, -1};
    int logFd = -1;
    int savedOut = -1;
    int savedErr = -1;
    std::thread readerThread;
    if (!logPath.empty()) {
        logFd = open(logPath.c_str(), O_WRONLY | O_CREAT | O_TRUNC, 0644);
    }
    if (pipe(pipeFds) == 0) {
        savedOut = dup(STDOUT_FILENO);
        savedErr = dup(STDERR_FILENO);
        dup2(pipeFds[1], STDOUT_FILENO);
        dup2(pipeFds[1], STDERR_FILENO);
        close(pipeFds[1]);
        pipeFds[1] = -1;
        setvbuf(stdout, nullptr, _IONBF, 0);
        setvbuf(stderr, nullptr, _IONBF, 0);
        int readFd = pipeFds[0];
        readerThread = std::thread([readFd, logFd]() {
            char buf[4096];
            std::string pending;
            ssize_t n;
            while ((n = read(readFd, buf, sizeof(buf))) > 0) {
                if (logFd >= 0) {
                    ssize_t off = 0;
                    while (off < n) {
                        ssize_t w = write(logFd, buf + off, static_cast<size_t>(n - off));
                        if (w <= 0) break;
                        off += w;
                    }
                }
                pending.append(buf, static_cast<size_t>(n));
                size_t pos;
                while ((pos = pending.find('\n')) != std::string::npos) {
                    std::string line = pending.substr(0, pos);
                    pending.erase(0, pos + 1);
                    if (!line.empty()) {
                        LOGI("%s", line.c_str());
                    }
                }
                if (pending.size() > 2048) {
                    LOGI("%s", pending.c_str());
                    pending.clear();
                }
            }
            if (!pending.empty()) {
                LOGI("%s", pending.c_str());
            }
            close(readFd);
            if (logFd >= 0) close(logFd);
        });
    } else if (logFd >= 0) {
        close(logFd);
    }

    auto finishLogs = [&]() {
        fflush(stdout);
        fflush(stderr);
        if (savedOut >= 0) {
            dup2(savedOut, STDOUT_FILENO);
            close(savedOut);
            savedOut = -1;
        }
        if (savedErr >= 0) {
            dup2(savedErr, STDERR_FILENO);
            close(savedErr);
            savedErr = -1;
        }
        if (readerThread.joinable()) readerThread.join();
    };

    void* handle = dlopen("libllama-server-impl.so", RTLD_NOW | RTLD_LOCAL);
    if (!handle) {
        const char* err = dlerror();
        fprintf(stderr, "E dlopen(libllama-server-impl.so) failed: %s\n", err ? err : "unknown");
        finishLogs();
        return -102;
    }
    g_server_handle.store(handle);

    const char* loadVulkan = getenv("LILAC_LOAD_VULKAN");
    if (loadVulkan && loadVulkan[0] == '1') {
        using BackendLoadFn = void* (*)(const char*);
        void* ggmlHandle = dlopen("libggml.so", RTLD_NOW | RTLD_NOLOAD);
        if (!ggmlHandle) {
            ggmlHandle = dlopen("libggml.so", RTLD_NOW | RTLD_LOCAL);
        }
        auto loadFn = ggmlHandle ? reinterpret_cast<BackendLoadFn>(dlsym(ggmlHandle, "ggml_backend_load")) : nullptr;
        if (!loadFn) {
            fprintf(stderr, "E dlsym(ggml_backend_load) failed while loading Vulkan backend\n");
        } else {
            const char* nativeDir = getenv("LILAC_NATIVE_LIB_DIR");
            std::string vkPath = (nativeDir && nativeDir[0] != '\0')
                ? (std::string(nativeDir) + "/libggml-vulkan.so")
                : std::string("libggml-vulkan.so");
            void* reg = loadFn(vkPath.c_str());
            if (!reg && vkPath != "libggml-vulkan.so") {
                reg = loadFn("libggml-vulkan.so");
            }
            if (reg) {
                fprintf(stderr, "I loaded dynamic Vulkan backend (%s)\n", vkPath.c_str());
            } else {
                fprintf(stderr, "E ggml_backend_load(%s) failed\n", vkPath.c_str());
            }
        }
    }

    auto mainFn = reinterpret_cast<LlamaServerMainFn>(dlsym(handle, "_Z12llama_serveriPPc"));
    if (!mainFn) {
        const char* err = dlerror();
        fprintf(stderr, "E dlsym(_Z12llama_serveriPPc) failed: %s\n", err ? err : "unknown");
        finishLogs();
        return -103;
    }

    std::vector<char*> argv;
    argv.reserve(argStorage.size() + 1);
    for (auto& s : argStorage) {
        argv.push_back(s.data());
    }
    argv.push_back(nullptr);

    int exitCode = mainFn(static_cast<int>(argStorage.size()), argv.data());
    finishLogs();
    return exitCode;
#endif
}

JNIEXPORT void JNICALL
Java_com_lilac_anime_android_LlamaNative_nativeTerminateServer(JNIEnv*, jclass) {
#if defined(__aarch64__)
    void* handle = g_server_handle.load();
    if (handle) {
        auto termFn = reinterpret_cast<LlamaServerTerminateFn>(dlsym(handle, "_Z22llama_server_terminatev"));
        if (termFn) {
            termFn();
        }
    }
#endif
}

} // extern "C"
