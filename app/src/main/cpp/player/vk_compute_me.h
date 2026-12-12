#pragma once

#include <android/hardware_buffer.h>
#include <atomic>
#include <condition_variable>
#include <cstdint>
#include <deque>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

namespace lilac {

struct VkProbeInfo {
    bool available = false;
    bool asyncQueue = false;
    uint32_t apiMajor = 0;
    uint32_t apiMinor = 0;
    std::string deviceName;
};

struct VkSharedHandles {
    int videoW = 0;
    int videoH = 0;
    int hw = 0, hh = 0;
    int qw = 0, qh = 0;
    int sw = 0, sh = 0;
    int bw = 0, bh = 0;
    AHardwareBuffer* lumaH[2] = {};
    AHardwareBuffer* lumaQ[2] = {};
    AHardwareBuffer* lumaS[2] = {};
    AHardwareBuffer* slotColor[4] = {};
    AHardwareBuffer* slotFlowUp[4] = {};
    AHardwareBuffer* slotFlowFwdUp[4] = {};
};

struct VkMeJob {
    int prevLumaIdx = 0;
    int currLumaIdx = 0;
    int prevSlotId = 0;
    int currSlotId = 0;
    bool useTemporal = false;
    int maskLevel = 2;
    int glFenceFd = -1; // owned by job; closed by worker thread
    uint64_t generation = 0;
    std::atomic<uint64_t>* completedGen = nullptr;
};

// Headless asynchronous Vulkan Compute Motion Estimation backend.
// Dynamically loads libvulkan.so, imports AHardwareBuffer-backed luma/color/flow textures zero-copy,
// and executes all 13 ME/Confidence/JBU compute passes on a dedicated worker thread + Vulkan queue
// completely in parallel with GLES 3.2 VSync interpolation.
class VkComputeMe {
public:
    VkComputeMe();
    ~VkComputeMe();

    VkComputeMe(const VkComputeMe&) = delete;
    VkComputeMe& operator=(const VkComputeMe&) = delete;

    bool init();
    bool configureTargets(const VkSharedHandles& handles);
    void clearTargets();

    // Non-blocking: enqueues ME work onto the async Vulkan compute thread.
    // Returns false if Vulkan backend is not ready.
    bool submitJob(const VkMeJob& job);

    // Cancels pending queued jobs and waits for any currently executing GPU submission to finish.
    void flushAndWait();

    void release();

    bool isReady() const { return ready_ && targetsReady_; }
    const VkProbeInfo& probeInfo() const { return probe_; }

    // Atomically consumes accumulated async Vulkan ME timing stats.
    void consumeTiming(int& outJobs, int64_t& outTotalNs);

private:
    struct Impl;
    Impl* impl_ = nullptr;
    VkProbeInfo probe_;
    bool ready_ = false;
    bool targetsReady_ = false;

    std::mutex mutex_;
    std::condition_variable cv_;
    std::condition_variable idleCv_;
    std::deque<VkMeJob> queue_;
    std::thread worker_;
    bool stopWorker_ = false;
    bool busy_ = false;

    std::atomic<int> statJobs_{0};
    std::atomic<int64_t> statTotalNs_{0};

    void workerLoop();
    void executeJob(const VkMeJob& job);
};

} // namespace lilac
