#pragma once

#include <cstddef>
#include <cstdint>
#include <string>

namespace lilac {

// On-device RIFE 4.25 Lite inference engine powered by NCNN Vulkan FP16 + custom Warp compute shader.
// Runs 100% on Vulkan GPU (zero CPU fallback partitions).
class NcnnRife {
public:
    NcnnRife();
    ~NcnnRife();

    NcnnRife(const NcnnRife&) = delete;
    NcnnRife& operator=(const NcnnRife&) = delete;

    bool load(const std::string& paramPath, const std::string& binPath, std::string& outDeviceName, std::string& outErr);
    bool run(const uint8_t* inRgba2, size_t inBytes, uint8_t* outRgba, size_t outBytes, int w, int h);
    // UHD Flow-only extraction (rife-v4.6): writes w*h*4 floats (du0,dv0,du1,dv1 in UV units)
    // followed by w*h bytes (mask 0..255) into outFlowMask (total w*h*17 bytes).
    bool runFlow(const uint8_t* inRgba2, size_t inBytes, uint8_t* outFlowMask, size_t outBytes, int w, int h);
    void unload();

    bool isLoaded() const { return loaded_; }
    bool isVulkan() const { return usingVulkan_; }

private:
    struct Impl;
    Impl* impl_ = nullptr;
    bool loaded_ = false;
    bool usingVulkan_ = false;
};

} // namespace lilac
