cmake_minimum_required(VERSION 3.22.1)
project("lilacnative")

find_library(log-lib log)

# JNI runner for embedded llama.cpp (Snapdragon Hexagon NPU + Adreno OpenCL + ARM64 CPU)
add_library(lilacllama SHARED llama_jni.cpp)
target_link_libraries(lilacllama
    ${log-lib}
    dl
)

# Safe runtime OpenCL proxy for arm64-v8a (loaded by libggml-opencl.so)
if(ANDROID_ABI STREQUAL "arm64-v8a")
    add_library(oclpxy SHARED opencl_proxy.cpp)
    target_link_options(oclpxy PRIVATE
        "-Wl,--version-script=${CMAKE_CURRENT_SOURCE_DIR}/opencl_proxy.map"
    )
    target_link_libraries(oclpxy
        ${log-lib}
        dl
    )
endif()

# Whisper 음성 인식 (arm64-v8a): whisper.cpp 1.9.6 built against llama's ggml (b12952 headers in
# whisper-src/ggml-b12952) and linked to the same prebuilt libggml*.so, so it gets the CPU, Adreno OpenCL and
# Hexagon NPU backends (Vulkan loaded on demand). libwhisperimpl.so holds whisper and its four lw_* functions;
# libwhisperjni.so (Java_* only, no ggml) dlopens it when a model is loaded and dlcloses it when it is freed, after
# setting the backends' environment.
if(ANDROID_ABI STREQUAL "arm64-v8a")
    set(WHISPER_SRC "${CMAKE_CURRENT_SOURCE_DIR}/../../../../whisper-src/whisper.cpp-1.9.6")
    set(GGML_INCLUDE "${CMAKE_CURRENT_SOURCE_DIR}/../../../../whisper-src/ggml-b12952/include")
    set(GGML_LIBS "${CMAKE_CURRENT_SOURCE_DIR}/../jniLibs/${ANDROID_ABI}")
    add_library(lw_ggml SHARED IMPORTED)
    set_target_properties(lw_ggml PROPERTIES IMPORTED_LOCATION "${GGML_LIBS}/libggml.so")
    add_library(lw_ggml_base SHARED IMPORTED)
    set_target_properties(lw_ggml_base PROPERTIES IMPORTED_LOCATION "${GGML_LIBS}/libggml-base.so")

    add_library(whisperimpl SHARED
        whisper_impl.cpp
        "${WHISPER_SRC}/src/whisper.cpp"
        "${WHISPER_SRC}/src/aneforge/whisper-aneforge.cpp")
    target_include_directories(whisperimpl PRIVATE "${WHISPER_SRC}/include" "${WHISPER_SRC}/src" "${GGML_INCLUDE}")
    target_compile_definitions(whisperimpl PRIVATE WHISPER_VERSION="1.9.6")
    target_compile_options(whisperimpl PRIVATE -O3)
    target_link_options(whisperimpl PRIVATE "-Wl,--version-script=${CMAKE_CURRENT_SOURCE_DIR}/whisper_impl.map")
    target_link_libraries(whisperimpl lw_ggml lw_ggml_base ${log-lib} dl)

    add_library(whisperjni SHARED whisper_jni.cpp)
    target_link_options(whisperjni PRIVATE "-Wl,--version-script=${CMAKE_CURRENT_SOURCE_DIR}/whisper_jni.map")
    target_link_libraries(whisperjni ${log-lib} dl)
endif()

# Native EGL / OpenGL ES 3.2 + Async Vulkan Compute + NCNN Vulkan RIFE AI renderer
find_library(egl-lib EGL)
find_library(gles3-lib GLESv3)
find_library(android-lib android)

set(NCNN_DIR "${CMAKE_CURRENT_SOURCE_DIR}/third_party/ncnn")
set(ncnn_DIR "${NCNN_DIR}/lib/cmake/ncnn")
find_package(ncnn REQUIRED)

add_library(lilacglplayer SHARED
    player/egl_renderer.cpp
    player/interp_pipeline.cpp
    player/vk_compute_me.cpp
    player/ncnn_rife.cpp
    player/jni_bridge.cpp
)
target_include_directories(lilacglplayer PRIVATE
    "${CMAKE_CURRENT_SOURCE_DIR}/player"
    "${NCNN_DIR}/include/ncnn"
)
target_compile_options(lilacglplayer PRIVATE -O2 -Wall)
target_link_libraries(lilacglplayer
    ncnn
    ${egl-lib}
    ${gles3-lib}
    ${android-lib}
    ${log-lib}
    dl
)
