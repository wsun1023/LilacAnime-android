#include "ncnn_rife.h"
#include "ncnn_warp_shaders.h"

#include <android/log.h>
#include <algorithm>
#include <cmath>
#include <ctime>
#include <vector>

#include "gpu.h"
#include "layer.h"
#include "mat.h"
#include "net.h"
#include "pipeline.h"

#define LOG_TAG "LilacAiInterp"
#define LOGI(...) __android_log_print(ANDROID_LOG_INFO, LOG_TAG, __VA_ARGS__)
#define LOGW(...) __android_log_print(ANDROID_LOG_WARN, LOG_TAG, __VA_ARGS__)
#define LOGE(...) __android_log_print(ANDROID_LOG_ERROR, LOG_TAG, __VA_ARGS__)

namespace lilac {

namespace {

int64_t steadyNowNs() {
    timespec ts{};
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return static_cast<int64_t>(ts.tv_sec) * 1000000000LL + ts.tv_nsec;
}

// Custom RIFE Warp layer (MIT, from nihui/rife-ncnn-vulkan) with native Vulkan pack1/pack4/pack8 shaders.
class RifeWarpLayer : public ncnn::Layer {
public:
    RifeWarpLayer() {
        support_vulkan = true;
    }

    int create_pipeline(const ncnn::Option& opt) override {
        if (!vkdev) return 0;
        std::vector<ncnn::vk_specialization_type> specializations;

        // pack1
        {
            static std::vector<uint32_t> spirv;
            static ncnn::Mutex lock;
            {
                ncnn::MutexLockGuard guard(lock);
                if (spirv.empty()) {
                    ncnn::compile_spirv_module(warp_comp_data, sizeof(warp_comp_data), opt, spirv);
                }
            }
            if (!spirv.empty()) {
                pipelineWarp_ = new ncnn::Pipeline(vkdev);
                pipelineWarp_->set_optimal_local_size_xyz();
                pipelineWarp_->create(spirv.data(), spirv.size() * 4, specializations);
            } else {
                LOGW("Failed to compile warp.comp SPIR-V");
            }
        }

        // pack4
        {
            static std::vector<uint32_t> spirv;
            static ncnn::Mutex lock;
            {
                ncnn::MutexLockGuard guard(lock);
                if (spirv.empty()) {
                    ncnn::compile_spirv_module(warp_pack4_comp_data, sizeof(warp_pack4_comp_data), opt, spirv);
                }
            }
            if (!spirv.empty()) {
                pipelineWarpPack4_ = new ncnn::Pipeline(vkdev);
                pipelineWarpPack4_->set_optimal_local_size_xyz();
                pipelineWarpPack4_->create(spirv.data(), spirv.size() * 4, specializations);
            } else {
                LOGW("Failed to compile warp_pack4.comp SPIR-V");
            }
        }
        return 0;
    }

    int destroy_pipeline(const ncnn::Option&) override {
        delete pipelineWarp_; pipelineWarp_ = nullptr;
        delete pipelineWarpPack4_; pipelineWarpPack4_ = nullptr;
        delete pipelineWarpPack8_; pipelineWarpPack8_ = nullptr;
        return 0;
    }

    int forward(const std::vector<ncnn::Mat>& bottom_blobs, std::vector<ncnn::Mat>& top_blobs,
                const ncnn::Option& opt) const override {
        const ncnn::Mat& image_blob = bottom_blobs[0];
        const ncnn::Mat& flow_blob = bottom_blobs[1];
        const int w = image_blob.w;
        const int h = image_blob.h;
        const int channels = image_blob.c;

        ncnn::Mat& top_blob = top_blobs[0];
        top_blob.create(w, h, channels);
        if (top_blob.empty()) return -100;

        for (int q = 0; q < channels; q++) {
            float* outptr = top_blob.channel(q);
            const ncnn::Mat image = image_blob.channel(q);
            const float* fxptr = flow_blob.channel(0);
            const float* fyptr = flow_blob.channel(1);
            for (int y = 0; y < h; y++) {
                for (int x = 0; x < w; x++) {
                    const float sx = x + fxptr[0];
                    const float sy = y + fyptr[0];
                    int x0 = std::clamp(static_cast<int>(std::floor(sx)), 0, w - 1);
                    int y0 = std::clamp(static_cast<int>(std::floor(sy)), 0, h - 1);
                    int x1 = std::clamp(x0 + 1, 0, w - 1);
                    int y1 = std::clamp(y0 + 1, 0, h - 1);
                    const float alpha = sx - std::floor(sx);
                    const float beta = sy - std::floor(sy);
                    const float v0 = image.row(y0)[x0];
                    const float v1 = image.row(y0)[x1];
                    const float v2 = image.row(y1)[x0];
                    const float v3 = image.row(y1)[x1];
                    const float v4 = v0 * (1.0f - alpha) + v1 * alpha;
                    const float v5 = v2 * (1.0f - alpha) + v3 * alpha;
                    outptr[0] = v4 * (1.0f - beta) + v5 * beta;
                    outptr++;
                    fxptr++;
                    fyptr++;
                }
            }
        }
        return 0;
    }

    int forward(const std::vector<ncnn::VkMat>& bottom_blobs, std::vector<ncnn::VkMat>& top_blobs,
                ncnn::VkCompute& cmd, const ncnn::Option& opt) const override {
        const ncnn::VkMat& image_blob = bottom_blobs[0];
        const ncnn::VkMat& flow_blob = bottom_blobs[1];
        const int w = image_blob.w;
        const int h = image_blob.h;
        const int channels = image_blob.c;
        const size_t elemsize = image_blob.elemsize;
        const int elempack = image_blob.elempack;

        ncnn::VkMat& top_blob = top_blobs[0];
        top_blob.create(w, h, channels, elemsize, elempack, opt.blob_vkallocator);
        if (top_blob.empty()) return -100;

        std::vector<ncnn::VkMat> bindings(3);
        bindings[0] = image_blob;
        bindings[1] = flow_blob;
        bindings[2] = top_blob;

        std::vector<ncnn::vk_constant_type> constants(4);
        constants[0].i = top_blob.w;
        constants[1].i = top_blob.h;
        constants[2].i = top_blob.c;
        constants[3].i = top_blob.cstep;

        if (elempack == 8 && pipelineWarpPack8_) {
            cmd.record_pipeline(pipelineWarpPack8_, bindings, constants, top_blob);
        } else if (elempack == 4 && pipelineWarpPack4_) {
            cmd.record_pipeline(pipelineWarpPack4_, bindings, constants, top_blob);
        } else if (pipelineWarp_) {
            cmd.record_pipeline(pipelineWarp_, bindings, constants, top_blob);
        } else {
            return -100;
        }
        return 0;
    }

private:
    ncnn::Pipeline* pipelineWarp_ = nullptr;
    ncnn::Pipeline* pipelineWarpPack4_ = nullptr;
    ncnn::Pipeline* pipelineWarpPack8_ = nullptr;
};

DEFINE_LAYER_CREATOR(RifeWarpLayer)

} // namespace

struct NcnnRife::Impl {
    ncnn::Net net;
    ncnn::VulkanDevice* vkdev = nullptr;
    ncnn::VkAllocator* blobAllocator = nullptr;
    ncnn::VkAllocator* stagingAllocator = nullptr;
    ncnn::Mat timestepMat;
    int tsW = 0;
    int tsH = 0;
    bool gpuInstanceCreated = false;
};

NcnnRife::NcnnRife() : impl_(new Impl()) {}

NcnnRife::~NcnnRife() {
    unload();
    delete impl_;
    impl_ = nullptr;
}

bool NcnnRife::load(const std::string& paramPath, const std::string& binPath,
                    std::string& outDeviceName, std::string& outErr) {
    unload();
    const int64_t t0 = steadyNowNs();

    if (ncnn::create_gpu_instance() == 0) {
        impl_->gpuInstanceCreated = true;
    }
    const int gpuCount = ncnn::get_gpu_count();
    if (gpuCount <= 0) {
        outErr = "Vulkan GPU를 찾을 수 없습니다";
        unload();
        return false;
    }

    const int gpuIdx = ncnn::get_default_gpu_index();
    impl_->vkdev = ncnn::get_gpu_device(gpuIdx);
    if (!impl_->vkdev) {
        outErr = "Vulkan GPU 디바이스 초기화 실패";
        unload();
        return false;
    }

    impl_->blobAllocator = impl_->vkdev->acquire_blob_allocator();
    impl_->stagingAllocator = impl_->vkdev->acquire_staging_allocator();

    impl_->net.opt.use_vulkan_compute = true;
    impl_->net.opt.use_fp16_packed = true;
    impl_->net.opt.use_fp16_storage = true;
    impl_->net.opt.use_fp16_arithmetic = true;
    impl_->net.opt.use_int8_storage = false;
    impl_->net.opt.use_packing_layout = true;
    impl_->net.opt.blob_vkallocator = impl_->blobAllocator;
    impl_->net.opt.workspace_vkallocator = impl_->blobAllocator;
    impl_->net.opt.staging_vkallocator = impl_->stagingAllocator;
    impl_->net.set_vulkan_device(impl_->vkdev);
    impl_->net.register_custom_layer("rife.Warp", RifeWarpLayer_layer_creator);

    if (impl_->net.load_param(paramPath.c_str()) != 0) {
        outErr = "flownet.param 로드 실패";
        unload();
        return false;
    }
    if (impl_->net.load_model(binPath.c_str()) != 0) {
        outErr = "flownet.bin 로드 실패";
        unload();
        return false;
    }

    outDeviceName = impl_->vkdev->info.device_name();
    usingVulkan_ = true;
    loaded_ = true;
    const double loadMs = (steadyNowNs() - t0) * 1e-6;
    LOGI("AI interp ready: backend=vulkan (ncnn), gpu=%s, loadMs=%.1f", outDeviceName.c_str(), loadMs);
    return true;
}

bool NcnnRife::run(const uint8_t* inRgba2, size_t inBytes, uint8_t* outRgba, size_t outBytes, int w, int h) {
    if (!loaded_ || !inRgba2 || !outRgba || w <= 0 || h <= 0) return false;
    const size_t frameBytes = static_cast<size_t>(w) * static_cast<size_t>(h) * 4u;
    if (inBytes < frameBytes * 2u || outBytes < frameBytes) return false;

    static const float kNormIn[3] = {1.0f / 255.0f, 1.0f / 255.0f, 1.0f / 255.0f};
    static const float kNormOut[3] = {255.0f, 255.0f, 255.0f};

    // NEON-accelerated RGBA8 -> CHW float32 [0..1]
    ncnn::Mat in0 = ncnn::Mat::from_pixels(inRgba2, ncnn::Mat::PIXEL_RGBA2RGB, w, h);
    ncnn::Mat in1 = ncnn::Mat::from_pixels(inRgba2 + frameBytes, ncnn::Mat::PIXEL_RGBA2RGB, w, h);
    if (in0.empty() || in1.empty()) return false;
    in0.substract_mean_normalize(nullptr, kNormIn);
    in1.substract_mean_normalize(nullptr, kNormIn);

    if (impl_->tsW != w || impl_->tsH != h || impl_->timestepMat.empty()) {
        impl_->timestepMat.create(w, h, 1);
        impl_->timestepMat.fill(0.5f);
        impl_->tsW = w;
        impl_->tsH = h;
    }

    ncnn::Extractor ex = impl_->net.create_extractor();
    ex.set_blob_vkallocator(impl_->blobAllocator);
    ex.set_workspace_vkallocator(impl_->blobAllocator);
    ex.set_staging_vkallocator(impl_->stagingAllocator);

    if (ex.input("in0", in0) != 0 || ex.input("in1", in1) != 0 || ex.input("in2", impl_->timestepMat) != 0) {
        LOGW("ncnn extractor input failed");
        return false;
    }

    ncnn::Mat out;
    if (ex.extract("out0", out) != 0 || out.w != w || out.h != h || out.c < 3) {
        LOGW("ncnn extractor extract failed (out=%dx%dx%d)", out.w, out.h, out.c);
        return false;
    }

    // NEON-accelerated CHW float32 [0..1] -> RGBA8
    out.substract_mean_normalize(nullptr, kNormOut);
    out.to_pixels(outRgba, ncnn::Mat::PIXEL_RGB2RGBA);
    return true;
}

bool NcnnRife::runFlow(const uint8_t* inRgba2, size_t inBytes, uint8_t* outFlowMask, size_t outBytes, int w, int h) {
    if (!loaded_ || !inRgba2 || !outFlowMask || w <= 0 || h <= 0) return false;
    const size_t pixels = static_cast<size_t>(w) * static_cast<size_t>(h);
    const size_t frameBytes = pixels * 4u;
    const size_t needOutBytes = pixels * 17u; // 16B RGBA32F flow + 1B R8 mask
    if (inBytes < frameBytes * 2u || outBytes < needOutBytes) return false;

    // Fast 16x12 CPU luma scene-cut check (~2us): on hard scene cuts, skip NCNN inference
    // completely and signal hard-snap via NaN sentinel in flow[0] (zero ghosting + saves GPU).
    {
        const uint8_t* p0 = inRgba2;
        const uint8_t* p1 = inRgba2 + frameBytes;
        float diffSum = 0.0f;
        int samples = 0;
        for (int gy = 0; gy < 12; gy++) {
            const int y = ((gy * 2 + 1) * h) / 24;
            for (int gx = 0; gx < 16; gx++) {
                const int x = ((gx * 2 + 1) * w) / 32;
                const size_t off = (static_cast<size_t>(y) * static_cast<size_t>(w) + static_cast<size_t>(x)) * 4u;
                const float y0 = 0.299f * p0[off] + 0.587f * p0[off + 1] + 0.114f * p0[off + 2];
                const float y1 = 0.299f * p1[off] + 0.587f * p1[off + 1] + 0.114f * p1[off + 2];
                diffSum += std::fabs(y0 - y1);
                samples++;
            }
        }
        const float meanDiff = diffSum / (static_cast<float>(samples) * 255.0f);
        if (meanDiff > 0.145f) {
            reinterpret_cast<float*>(outFlowMask)[0] = std::nanf("");
            return true;
        }
    }

    static const float kNormIn[3] = {1.0f / 255.0f, 1.0f / 255.0f, 1.0f / 255.0f};

    ncnn::Mat in0 = ncnn::Mat::from_pixels(inRgba2, ncnn::Mat::PIXEL_RGBA2RGB, w, h);
    ncnn::Mat in1 = ncnn::Mat::from_pixels(inRgba2 + frameBytes, ncnn::Mat::PIXEL_RGBA2RGB, w, h);
    if (in0.empty() || in1.empty()) return false;
    in0.substract_mean_normalize(nullptr, kNormIn);
    in1.substract_mean_normalize(nullptr, kNormIn);

    if (impl_->tsW != w || impl_->tsH != h || impl_->timestepMat.empty()) {
        impl_->timestepMat.create(w, h, 1);
        impl_->timestepMat.fill(0.5f);
        impl_->tsW = w;
        impl_->tsH = h;
    }

    ncnn::Extractor ex = impl_->net.create_extractor();
    ex.set_blob_vkallocator(impl_->blobAllocator);
    ex.set_workspace_vkallocator(impl_->blobAllocator);
    ex.set_staging_vkallocator(impl_->stagingAllocator);

    if (ex.input("in0", in0) != 0 || ex.input("in1", in1) != 0 || ex.input("in2", impl_->timestepMat) != 0) {
        LOGW("ncnn extractor input failed");
        return false;
    }

    // rife-v4.6 final 4-channel flow (fx0, fy0, fx1, fy1) and 1-channel sigmoid mask (0..1)
    ncnn::Mat flowMat;
    ncnn::Mat maskMat;
    if (ex.extract("327", flowMat) != 0 || ex.extract("332", maskMat) != 0 ||
        flowMat.w != w || flowMat.h != h || flowMat.c < 4 ||
        maskMat.w != w || maskMat.h != h || maskMat.c < 1) {
        LOGW("ncnn flow extract failed (flow=%dx%dx%d, mask=%dx%dx%d)",
             flowMat.w, flowMat.h, flowMat.c, maskMat.w, maskMat.h, maskMat.c);
        return false;
    }

    const float invW = 1.0f / static_cast<float>(w);
    const float invH = 1.0f / static_cast<float>(h);
    const float* fx0 = flowMat.channel(0);
    const float* fy0 = flowMat.channel(1);
    const float* fx1 = flowMat.channel(2);
    const float* fy1 = flowMat.channel(3);
    const float* msk = maskMat.channel(0);

    auto* dstFlow = reinterpret_cast<float*>(outFlowMask);
    uint8_t* dstMask = outFlowMask + pixels * 16u;
    for (size_t i = 0; i < pixels; i++) {
        dstFlow[i * 4u + 0u] = fx0[i] * invW;
        dstFlow[i * 4u + 1u] = fy0[i] * invH;
        dstFlow[i * 4u + 2u] = fx1[i] * invW;
        dstFlow[i * 4u + 3u] = fy1[i] * invH;
        const float m = std::clamp(msk[i], 0.0f, 1.0f);
        dstMask[i] = static_cast<uint8_t>(m * 255.0f + 0.5f);
    }
    return true;
}

void NcnnRife::unload() {
    loaded_ = false;
    usingVulkan_ = false;
    if (!impl_) return;
    impl_->net.clear();
    impl_->timestepMat.release();
    impl_->tsW = impl_->tsH = 0;
    if (impl_->vkdev) {
        if (impl_->blobAllocator) {
            impl_->vkdev->reclaim_blob_allocator(impl_->blobAllocator);
            impl_->blobAllocator = nullptr;
        }
        if (impl_->stagingAllocator) {
            impl_->vkdev->reclaim_staging_allocator(impl_->stagingAllocator);
            impl_->stagingAllocator = nullptr;
        }
        impl_->vkdev = nullptr;
    }
    if (impl_->gpuInstanceCreated) {
        ncnn::destroy_gpu_instance();
        impl_->gpuInstanceCreated = false;
    }
}

} // namespace lilac
