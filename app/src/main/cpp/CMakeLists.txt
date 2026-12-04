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

# Whisper 음성 인식 (arm64-v8a, CPU): whisper.cpp with its own ggml linked in statically and every symbol but the
# JNI ones hidden, so it never mixes with llama's libggml*.so.
if(ANDROID_ABI STREQUAL "arm64-v8a")
    set(CMAKE_POSITION_INDEPENDENT_CODE ON)
    set(BUILD_SHARED_LIBS OFF CACHE BOOL "" FORCE)
    set(WHISPER_BUILD_TESTS OFF CACHE BOOL "" FORCE)
    set(WHISPER_BUILD_EXAMPLES OFF CACHE BOOL "" FORCE)
    set(WHISPER_BUILD_SERVER OFF CACHE BOOL "" FORCE)
    set(WHISPER_ALL_WARNINGS OFF CACHE BOOL "" FORCE)
    set(GGML_NATIVE OFF CACHE BOOL "" FORCE)
    set(GGML_OPENMP OFF CACHE BOOL "" FORCE)
    set(GGML_CPU_ARM_ARCH "armv8.2-a+dotprod+fp16" CACHE STRING "" FORCE)
    add_subdirectory("${CMAKE_CURRENT_SOURCE_DIR}/../../../../whisper-src/whisper.cpp-1.9.6" whisper EXCLUDE_FROM_ALL)
    add_library(whisperjni SHARED whisper_jni.cpp)
    target_link_options(whisperjni PRIVATE
        "-Wl,--version-script=${CMAKE_CURRENT_SOURCE_DIR}/whisper_jni.map"
        "-Wl,--exclude-libs,ALL"
    )
    target_link_libraries(whisperjni whisper ${log-lib})
endif()
