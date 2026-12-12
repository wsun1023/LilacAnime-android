#define VK_NO_PROTOTYPES
#define VK_USE_PLATFORM_ANDROID_KHR
#include <vulkan/vulkan.h>
#include <vulkan/vulkan_android.h>

#include "vk_compute_me.h"
#include "vk_shaders_spv.h"

#include <android/log.h>
#include <dlfcn.h>
#include <poll.h>
#include <unistd.h>

#include <algorithm>
#include <cstring>
#include <ctime>

#define LOG_TAG "LilacVkMe"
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

inline uint32_t divUp(int n, int d) {
    return static_cast<uint32_t>((n + d - 1) / d);
}

struct VkImg {
    VkImage image = VK_NULL_HANDLE;
    VkDeviceMemory memory = VK_NULL_HANDLE;
    VkImageView view = VK_NULL_HANDLE;
    bool external = false;
    bool initialized = false;
};

struct VkPipe {
    VkDescriptorSetLayout dsl = VK_NULL_HANDLE;
    VkPipelineLayout layout = VK_NULL_HANDLE;
    VkPipeline pipeline = VK_NULL_HANDLE;
};

struct PcCoarse {
    float invX, invY;
    int32_t outW, outH;
    int32_t tempMaxX, tempMaxY;
    int32_t useTemporal, pad;
};
struct PcFine {
    float invX, invY;
    int32_t qMaxX, qMaxY;
    int32_t outW, outH;
    int32_t coarseMaxX, coarseMaxY;
    int32_t tempMaxX, tempMaxY;
    int32_t useTemporal, pad;
};
struct PcMedian {
    int32_t rawMaxX, rawMaxY;
};
struct PcRefine {
    float invX, invY;
    int32_t outW, outH;
};
struct PcConf {
    float p1[4];
    float p2[4];
    int32_t outW, outH;
    int32_t isForward, pad;
};
struct PcJbu {
    float invOutX, invOutY;
    int32_t outW, outH;
    int32_t inMaxX, inMaxY;
};

// Descriptor set indices in the 15-pass ME sequence
enum PassIdx {
    kPassDiff = 0,
    kPassBwdCoarse,
    kPassBwdFine,
    kPassBwdMed1,
    kPassBwdRef,
    kPassBwdMed2,
    kPassFwdCoarse,
    kPassFwdFine,
    kPassFwdMed1,
    kPassFwdRef,
    kPassFwdMed2,
    kPassConfBwd,
    kPassJbuBwd,
    kPassConfFwd,
    kPassJbuFwd,
    kPassCount
};

} // namespace

struct VkComputeMe::Impl {
    void* lib = nullptr;
    PFN_vkGetInstanceProcAddr pGetInstanceProcAddr = nullptr;
    PFN_vkCreateInstance pCreateInstance = nullptr;
    PFN_vkDestroyInstance pDestroyInstance = nullptr;
    PFN_vkEnumeratePhysicalDevices pEnumeratePhysicalDevices = nullptr;
    PFN_vkGetPhysicalDeviceProperties pGetPhysicalDeviceProperties = nullptr;
    PFN_vkGetPhysicalDeviceMemoryProperties pGetPhysicalDeviceMemoryProperties = nullptr;
    PFN_vkGetPhysicalDeviceQueueFamilyProperties pGetPhysicalDeviceQueueFamilyProperties = nullptr;
    PFN_vkEnumerateDeviceExtensionProperties pEnumerateDeviceExtensionProperties = nullptr;
    PFN_vkCreateDevice pCreateDevice = nullptr;
    PFN_vkGetDeviceProcAddr pGetDeviceProcAddr = nullptr;

    PFN_vkDestroyDevice pDestroyDevice = nullptr;
    PFN_vkGetDeviceQueue pGetDeviceQueue = nullptr;
    PFN_vkCreateCommandPool pCreateCommandPool = nullptr;
    PFN_vkDestroyCommandPool pDestroyCommandPool = nullptr;
    PFN_vkAllocateCommandBuffers pAllocateCommandBuffers = nullptr;
    PFN_vkBeginCommandBuffer pBeginCommandBuffer = nullptr;
    PFN_vkEndCommandBuffer pEndCommandBuffer = nullptr;
    PFN_vkResetCommandBuffer pResetCommandBuffer = nullptr;
    PFN_vkQueueSubmit pQueueSubmit = nullptr;
    PFN_vkQueueWaitIdle pQueueWaitIdle = nullptr;
    PFN_vkCreateFence pCreateFence = nullptr;
    PFN_vkDestroyFence pDestroyFence = nullptr;
    PFN_vkWaitForFences pWaitForFences = nullptr;
    PFN_vkResetFences pResetFences = nullptr;
    PFN_vkCreateShaderModule pCreateShaderModule = nullptr;
    PFN_vkDestroyShaderModule pDestroyShaderModule = nullptr;
    PFN_vkCreateDescriptorSetLayout pCreateDescriptorSetLayout = nullptr;
    PFN_vkDestroyDescriptorSetLayout pDestroyDescriptorSetLayout = nullptr;
    PFN_vkCreatePipelineLayout pCreatePipelineLayout = nullptr;
    PFN_vkDestroyPipelineLayout pDestroyPipelineLayout = nullptr;
    PFN_vkCreateComputePipelines pCreateComputePipelines = nullptr;
    PFN_vkDestroyPipeline pDestroyPipeline = nullptr;
    PFN_vkCreateDescriptorPool pCreateDescriptorPool = nullptr;
    PFN_vkDestroyDescriptorPool pDestroyDescriptorPool = nullptr;
    PFN_vkAllocateDescriptorSets pAllocateDescriptorSets = nullptr;
    PFN_vkUpdateDescriptorSets pUpdateDescriptorSets = nullptr;
    PFN_vkCreateSampler pCreateSampler = nullptr;
    PFN_vkDestroySampler pDestroySampler = nullptr;
    PFN_vkCreateImage pCreateImage = nullptr;
    PFN_vkDestroyImage pDestroyImage = nullptr;
    PFN_vkGetImageMemoryRequirements pGetImageMemoryRequirements = nullptr;
    PFN_vkBindImageMemory pBindImageMemory = nullptr;
    PFN_vkCreateImageView pCreateImageView = nullptr;
    PFN_vkDestroyImageView pDestroyImageView = nullptr;
    PFN_vkCreateBuffer pCreateBuffer = nullptr;
    PFN_vkDestroyBuffer pDestroyBuffer = nullptr;
    PFN_vkGetBufferMemoryRequirements pGetBufferMemoryRequirements = nullptr;
    PFN_vkBindBufferMemory pBindBufferMemory = nullptr;
    PFN_vkAllocateMemory pAllocateMemory = nullptr;
    PFN_vkFreeMemory pFreeMemory = nullptr;
    PFN_vkCmdBindPipeline pCmdBindPipeline = nullptr;
    PFN_vkCmdBindDescriptorSets pCmdBindDescriptorSets = nullptr;
    PFN_vkCmdPushConstants pCmdPushConstants = nullptr;
    PFN_vkCmdDispatch pCmdDispatch = nullptr;
    PFN_vkCmdPipelineBarrier pCmdPipelineBarrier = nullptr;
    PFN_vkGetAndroidHardwareBufferPropertiesANDROID pGetAhbProps = nullptr;

    VkInstance instance = VK_NULL_HANDLE;
    VkPhysicalDevice physDevice = VK_NULL_HANDLE;
    VkPhysicalDeviceMemoryProperties memProps{};
    VkDevice device = VK_NULL_HANDLE;
    uint32_t queueFamily = 0;
    VkQueue queue = VK_NULL_HANDLE;
    VkCommandPool cmdPool = VK_NULL_HANDLE;
    VkCommandBuffer cmdBuf = VK_NULL_HANDLE;
    VkFence fence = VK_NULL_HANDLE;
    VkSampler samplerLinear = VK_NULL_HANDLE;
    VkSampler samplerNearest = VK_NULL_HANDLE;

    VkPipe pipeDiff, pipeCoarse, pipeFine, pipeMedian, pipeRefine, pipeConf, pipeJbu;
    VkDescriptorPool descPool = VK_NULL_HANDLE;
    VkDescriptorSet descSets[kPassCount] = {};

    VkBuffer diffBuf = VK_NULL_HANDLE;
    VkDeviceMemory diffMem = VK_NULL_HANDLE;

    int videoW = 0, videoH = 0;
    int hw = 0, hh = 0, qw = 0, qh = 0, sw = 0, sh = 0, bw = 0, bh = 0;

    VkImg lumaH[2];
    VkImg lumaQ[2];
    VkImg lumaS[2];
    VkImg slotColor[4];
    VkImg slotFlowUp[4];
    VkImg slotFlowFwdUp[4];

    VkImg coarseImg;
    VkImg rawImg;
    VkImg smoothImg;
    VkImg fieldBwd[4];
    VkImg fieldFwd[4];

    uint32_t findMemType(uint32_t typeBits, VkMemoryPropertyFlags props) const {
        for (uint32_t i = 0; i < memProps.memoryTypeCount; i++) {
            if ((typeBits & (1u << i)) && ((memProps.memoryTypes[i].propertyFlags & props) == props)) {
                return i;
            }
        }
        for (uint32_t i = 0; i < memProps.memoryTypeCount; i++) {
            if (typeBits & (1u << i)) return i;
        }
        return UINT32_MAX;
    }

    void destroyImg(VkImg& img) {
        if (img.view) { pDestroyImageView(device, img.view, nullptr); img.view = VK_NULL_HANDLE; }
        if (img.image) { pDestroyImage(device, img.image, nullptr); img.image = VK_NULL_HANDLE; }
        if (img.memory) { pFreeMemory(device, img.memory, nullptr); img.memory = VK_NULL_HANDLE; }
        img.external = false;
        img.initialized = false;
    }

    void destroyPipe(VkPipe& p) {
        if (p.pipeline) { pDestroyPipeline(device, p.pipeline, nullptr); p.pipeline = VK_NULL_HANDLE; }
        if (p.layout) { pDestroyPipelineLayout(device, p.layout, nullptr); p.layout = VK_NULL_HANDLE; }
        if (p.dsl) { pDestroyDescriptorSetLayout(device, p.dsl, nullptr); p.dsl = VK_NULL_HANDLE; }
    }

    bool createLocalImg(VkImg& out, int w, int h, VkFormat fmt, VkImageUsageFlags usage) {
        VkImageCreateInfo ici{VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO};
        ici.imageType = VK_IMAGE_TYPE_2D;
        ici.format = fmt;
        ici.extent = {static_cast<uint32_t>(w), static_cast<uint32_t>(h), 1};
        ici.mipLevels = 1;
        ici.arrayLayers = 1;
        ici.samples = VK_SAMPLE_COUNT_1_BIT;
        ici.tiling = VK_IMAGE_TILING_OPTIMAL;
        ici.usage = usage;
        ici.sharingMode = VK_SHARING_MODE_EXCLUSIVE;
        ici.initialLayout = VK_IMAGE_LAYOUT_UNDEFINED;
        if (pCreateImage(device, &ici, nullptr, &out.image) != VK_SUCCESS) return false;

        VkMemoryRequirements mr{};
        pGetImageMemoryRequirements(device, out.image, &mr);
        uint32_t memIdx = findMemType(mr.memoryTypeBits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT);
        if (memIdx == UINT32_MAX) { destroyImg(out); return false; }

        VkMemoryAllocateInfo mai{VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO};
        mai.allocationSize = mr.size;
        mai.memoryTypeIndex = memIdx;
        if (pAllocateMemory(device, &mai, nullptr, &out.memory) != VK_SUCCESS) { destroyImg(out); return false; }
        if (pBindImageMemory(device, out.image, out.memory, 0) != VK_SUCCESS) { destroyImg(out); return false; }

        VkImageViewCreateInfo vci{VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO};
        vci.image = out.image;
        vci.viewType = VK_IMAGE_VIEW_TYPE_2D;
        vci.format = fmt;
        vci.subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1};
        if (pCreateImageView(device, &vci, nullptr, &out.view) != VK_SUCCESS) { destroyImg(out); return false; }
        out.external = false;
        out.initialized = false;
        return true;
    }

    bool importAhbImg(VkImg& out, AHardwareBuffer* ahb, int w, int h, VkFormat fmt, VkImageUsageFlags usage) {
        if (!ahb) return false;
        VkAndroidHardwareBufferFormatPropertiesANDROID fmtProps{
            VK_STRUCTURE_TYPE_ANDROID_HARDWARE_BUFFER_FORMAT_PROPERTIES_ANDROID};
        VkAndroidHardwareBufferPropertiesANDROID ahbProps{
            VK_STRUCTURE_TYPE_ANDROID_HARDWARE_BUFFER_PROPERTIES_ANDROID};
        ahbProps.pNext = &fmtProps;
        if (pGetAhbProps(device, ahb, &ahbProps) != VK_SUCCESS) {
            LOGE("vkGetAndroidHardwareBufferPropertiesANDROID failed");
            return false;
        }
        VkFormat actualFmt = (fmtProps.format != VK_FORMAT_UNDEFINED) ? fmtProps.format : fmt;

        VkExternalMemoryImageCreateInfo emi{VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO};
        emi.handleTypes = VK_EXTERNAL_MEMORY_HANDLE_TYPE_ANDROID_HARDWARE_BUFFER_BIT_ANDROID;

        VkImageCreateInfo ici{VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO};
        ici.pNext = &emi;
        ici.imageType = VK_IMAGE_TYPE_2D;
        ici.format = actualFmt;
        ici.extent = {static_cast<uint32_t>(w), static_cast<uint32_t>(h), 1};
        ici.mipLevels = 1;
        ici.arrayLayers = 1;
        ici.samples = VK_SAMPLE_COUNT_1_BIT;
        ici.tiling = VK_IMAGE_TILING_OPTIMAL;
        ici.usage = usage;
        ici.sharingMode = VK_SHARING_MODE_EXCLUSIVE;
        ici.initialLayout = VK_IMAGE_LAYOUT_UNDEFINED;
        if (pCreateImage(device, &ici, nullptr, &out.image) != VK_SUCCESS) {
            LOGE("vkCreateImage(AHB %dx%d fmt=%d) failed", w, h, static_cast<int>(actualFmt));
            return false;
        }

        uint32_t memIdx = findMemType(ahbProps.memoryTypeBits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT);
        if (memIdx == UINT32_MAX) { destroyImg(out); return false; }

        VkImportAndroidHardwareBufferInfoANDROID importInfo{
            VK_STRUCTURE_TYPE_IMPORT_ANDROID_HARDWARE_BUFFER_INFO_ANDROID};
        importInfo.buffer = ahb;

        VkMemoryDedicatedAllocateInfo dedInfo{VK_STRUCTURE_TYPE_MEMORY_DEDICATED_ALLOCATE_INFO};
        dedInfo.pNext = &importInfo;
        dedInfo.image = out.image;

        VkMemoryAllocateInfo mai{VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO};
        mai.pNext = &dedInfo;
        mai.allocationSize = ahbProps.allocationSize;
        mai.memoryTypeIndex = memIdx;
        if (pAllocateMemory(device, &mai, nullptr, &out.memory) != VK_SUCCESS) {
            LOGE("vkAllocateMemory(AHB %dx%d) failed", w, h);
            destroyImg(out);
            return false;
        }
        if (pBindImageMemory(device, out.image, out.memory, 0) != VK_SUCCESS) {
            destroyImg(out);
            return false;
        }

        VkImageViewCreateInfo vci{VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO};
        vci.image = out.image;
        vci.viewType = VK_IMAGE_VIEW_TYPE_2D;
        vci.format = actualFmt;
        vci.subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1};
        if (pCreateImageView(device, &vci, nullptr, &out.view) != VK_SUCCESS) {
            destroyImg(out);
            return false;
        }
        out.external = true;
        out.initialized = true;
        return true;
    }

    bool buildPipe(VkPipe& out, const uint32_t* spv, size_t spvBytes,
                   const std::vector<VkDescriptorSetLayoutBinding>& bindings, uint32_t pcSize) {
        VkDescriptorSetLayoutCreateInfo dslCi{VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO};
        dslCi.bindingCount = static_cast<uint32_t>(bindings.size());
        dslCi.pBindings = bindings.data();
        if (pCreateDescriptorSetLayout(device, &dslCi, nullptr, &out.dsl) != VK_SUCCESS) return false;

        VkPushConstantRange pcr{VK_SHADER_STAGE_COMPUTE_BIT, 0, pcSize};
        VkPipelineLayoutCreateInfo plCi{VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO};
        plCi.setLayoutCount = 1;
        plCi.pSetLayouts = &out.dsl;
        if (pcSize > 0) {
            plCi.pushConstantRangeCount = 1;
            plCi.pPushConstantRanges = &pcr;
        }
        if (pCreatePipelineLayout(device, &plCi, nullptr, &out.layout) != VK_SUCCESS) { destroyPipe(out); return false; }

        VkShaderModuleCreateInfo smCi{VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO};
        smCi.codeSize = spvBytes;
        smCi.pCode = spv;
        VkShaderModule sm = VK_NULL_HANDLE;
        if (pCreateShaderModule(device, &smCi, nullptr, &sm) != VK_SUCCESS) { destroyPipe(out); return false; }

        VkComputePipelineCreateInfo cpCi{VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO};
        cpCi.stage.sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO;
        cpCi.stage.stage = VK_SHADER_STAGE_COMPUTE_BIT;
        cpCi.stage.module = sm;
        cpCi.stage.pName = "main";
        cpCi.layout = out.layout;
        VkResult r = pCreateComputePipelines(device, VK_NULL_HANDLE, 1, &cpCi, nullptr, &out.pipeline);
        pDestroyShaderModule(device, sm, nullptr);
        if (r != VK_SUCCESS) { destroyPipe(out); return false; }
        return true;
    }

    void barrierImg(VkImage img, VkImageLayout oldL, VkImageLayout newL,
                    VkAccessFlags srcA, VkAccessFlags dstA,
                    VkPipelineStageFlags srcS, VkPipelineStageFlags dstS) {
        VkImageMemoryBarrier b{VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER};
        b.srcAccessMask = srcA;
        b.dstAccessMask = dstA;
        b.oldLayout = oldL;
        b.newLayout = newL;
        b.srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED;
        b.dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED;
        b.image = img;
        b.subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1};
        pCmdPipelineBarrier(cmdBuf, srcS, dstS, 0, 0, nullptr, 0, nullptr, 1, &b);
    }

    void barrierBuf(VkBuffer buf, VkAccessFlags srcA, VkAccessFlags dstA) {
        VkBufferMemoryBarrier b{VK_STRUCTURE_TYPE_BUFFER_MEMORY_BARRIER};
        b.srcAccessMask = srcA;
        b.dstAccessMask = dstA;
        b.srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED;
        b.dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED;
        b.buffer = buf;
        b.offset = 0;
        b.size = VK_WHOLE_SIZE;
        pCmdPipelineBarrier(cmdBuf, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,
                            0, 0, nullptr, 1, &b, 0, nullptr);
    }

    void writeImgDesc(VkWriteDescriptorSet& w, VkDescriptorSet set, uint32_t binding,
                      VkDescriptorType type, VkDescriptorImageInfo* info) {
        w = {VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET};
        w.dstSet = set;
        w.dstBinding = binding;
        w.descriptorCount = 1;
        w.descriptorType = type;
        w.pImageInfo = info;
    }

    void writeBufDesc(VkWriteDescriptorSet& w, VkDescriptorSet set, uint32_t binding,
                      VkDescriptorBufferInfo* info) {
        w = {VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET};
        w.dstSet = set;
        w.dstBinding = binding;
        w.descriptorCount = 1;
        w.descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER;
        w.pBufferInfo = info;
    }

    void clearTargetImages() {
        for (int i = 0; i < 2; i++) {
            destroyImg(lumaH[i]);
            destroyImg(lumaQ[i]);
            destroyImg(lumaS[i]);
        }
        for (int i = 0; i < 4; i++) {
            destroyImg(slotColor[i]);
            destroyImg(slotFlowUp[i]);
            destroyImg(slotFlowFwdUp[i]);
            destroyImg(fieldBwd[i]);
            destroyImg(fieldFwd[i]);
        }
        destroyImg(coarseImg);
        destroyImg(rawImg);
        destroyImg(smoothImg);
        videoW = videoH = 0;
    }
};

VkComputeMe::VkComputeMe() = default;

VkComputeMe::~VkComputeMe() {
    release();
}

bool VkComputeMe::init() {
    if (ready_) return true;
    impl_ = new Impl();

    impl_->lib = dlopen("libvulkan.so", RTLD_NOW | RTLD_LOCAL);
    if (!impl_->lib) {
        LOGW("libvulkan.so not available");
        release();
        return false;
    }
    impl_->pGetInstanceProcAddr = reinterpret_cast<PFN_vkGetInstanceProcAddr>(
        dlsym(impl_->lib, "vkGetInstanceProcAddr"));
    if (!impl_->pGetInstanceProcAddr) {
        release();
        return false;
    }

    #define LOAD_GLOBAL(name) impl_->p##name = reinterpret_cast<PFN_vk##name>(impl_->pGetInstanceProcAddr(nullptr, "vk" #name))
    LOAD_GLOBAL(CreateInstance);
    #undef LOAD_GLOBAL
    if (!impl_->pCreateInstance) { release(); return false; }

    VkApplicationInfo appInfo{VK_STRUCTURE_TYPE_APPLICATION_INFO};
    appInfo.pApplicationName = "LilacAnime";
    appInfo.apiVersion = VK_API_VERSION_1_1;

    VkInstanceCreateInfo instCi{VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO};
    instCi.pApplicationInfo = &appInfo;
    if (impl_->pCreateInstance(&instCi, nullptr, &impl_->instance) != VK_SUCCESS) {
        LOGW("vkCreateInstance failed");
        release();
        return false;
    }

    #define LOAD_INST(name) impl_->p##name = reinterpret_cast<PFN_vk##name>(impl_->pGetInstanceProcAddr(impl_->instance, "vk" #name))
    LOAD_INST(DestroyInstance);
    LOAD_INST(EnumeratePhysicalDevices);
    LOAD_INST(GetPhysicalDeviceProperties);
    LOAD_INST(GetPhysicalDeviceMemoryProperties);
    LOAD_INST(GetPhysicalDeviceQueueFamilyProperties);
    LOAD_INST(EnumerateDeviceExtensionProperties);
    LOAD_INST(CreateDevice);
    LOAD_INST(GetDeviceProcAddr);
    #undef LOAD_INST

    uint32_t devCount = 0;
    if (impl_->pEnumeratePhysicalDevices(impl_->instance, &devCount, nullptr) != VK_SUCCESS || devCount == 0) {
        LOGW("No Vulkan physical devices");
        release();
        return false;
    }
    std::vector<VkPhysicalDevice> devs(devCount);
    impl_->pEnumeratePhysicalDevices(impl_->instance, &devCount, devs.data());

    // Pick first physical device that supports Vulkan 1.1+ and AHardwareBuffer external memory
    for (VkPhysicalDevice pd : devs) {
        VkPhysicalDeviceProperties props{};
        impl_->pGetPhysicalDeviceProperties(pd, &props);
        if (props.apiVersion < VK_API_VERSION_1_1) continue;

        uint32_t extCount = 0;
        impl_->pEnumerateDeviceExtensionProperties(pd, nullptr, &extCount, nullptr);
        std::vector<VkExtensionProperties> exts(extCount);
        impl_->pEnumerateDeviceExtensionProperties(pd, nullptr, &extCount, exts.data());
        bool hasAhb = false;
        for (const auto& e : exts) {
            if (std::strcmp(e.extensionName, VK_ANDROID_EXTERNAL_MEMORY_ANDROID_HARDWARE_BUFFER_EXTENSION_NAME) == 0) {
                hasAhb = true;
                break;
            }
        }
        if (!hasAhb) continue;

        impl_->physDevice = pd;
        probe_.apiMajor = VK_API_VERSION_MAJOR(props.apiVersion);
        probe_.apiMinor = VK_API_VERSION_MINOR(props.apiVersion);
        probe_.deviceName = props.deviceName;
        break;
    }
    if (impl_->physDevice == VK_NULL_HANDLE) {
        LOGW("No Vulkan 1.1+ device with AHardwareBuffer extension");
        release();
        return false;
    }

    impl_->pGetPhysicalDeviceMemoryProperties(impl_->physDevice, &impl_->memProps);

    uint32_t qfCount = 0;
    impl_->pGetPhysicalDeviceQueueFamilyProperties(impl_->physDevice, &qfCount, nullptr);
    std::vector<VkQueueFamilyProperties> qfs(qfCount);
    impl_->pGetPhysicalDeviceQueueFamilyProperties(impl_->physDevice, &qfCount, qfs.data());

    // Prefer dedicated async compute-only queue family; fallback to secondary/general compute queue
    uint32_t bestQf = UINT32_MAX;
    uint32_t bestQueueIdx = 0;
    bool dedicatedAsync = false;
    for (uint32_t i = 0; i < qfCount; i++) {
        if ((qfs[i].queueFlags & VK_QUEUE_COMPUTE_BIT) && !(qfs[i].queueFlags & VK_QUEUE_GRAPHICS_BIT)) {
            bestQf = i;
            bestQueueIdx = 0;
            dedicatedAsync = true;
            break;
        }
    }
    if (bestQf == UINT32_MAX) {
        for (uint32_t i = 0; i < qfCount; i++) {
            if (qfs[i].queueFlags & VK_QUEUE_COMPUTE_BIT) {
                bestQf = i;
                bestQueueIdx = (qfs[i].queueCount > 1) ? 1u : 0u;
                dedicatedAsync = (qfs[i].queueCount > 1);
                break;
            }
        }
    }
    if (bestQf == UINT32_MAX) {
        LOGW("No Vulkan compute queue family found");
        release();
        return false;
    }
    impl_->queueFamily = bestQf;
    probe_.asyncQueue = dedicatedAsync;

    const float prios[2] = {0.5f, 0.5f};
    VkDeviceQueueCreateInfo qCi{VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO};
    qCi.queueFamilyIndex = bestQf;
    qCi.queueCount = bestQueueIdx + 1;
    qCi.pQueuePriorities = prios;

    const char* devExts[] = {
        VK_ANDROID_EXTERNAL_MEMORY_ANDROID_HARDWARE_BUFFER_EXTENSION_NAME,
    };
    VkDeviceCreateInfo devCi{VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO};
    devCi.queueCreateInfoCount = 1;
    devCi.pQueueCreateInfos = &qCi;
    devCi.enabledExtensionCount = 1;
    devCi.ppEnabledExtensionNames = devExts;
    if (impl_->pCreateDevice(impl_->physDevice, &devCi, nullptr, &impl_->device) != VK_SUCCESS) {
        LOGW("vkCreateDevice failed");
        release();
        return false;
    }

    #define LOAD_DEV(name) impl_->p##name = reinterpret_cast<PFN_vk##name>(impl_->pGetDeviceProcAddr(impl_->device, "vk" #name))
    LOAD_DEV(DestroyDevice);
    LOAD_DEV(GetDeviceQueue);
    LOAD_DEV(CreateCommandPool);
    LOAD_DEV(DestroyCommandPool);
    LOAD_DEV(AllocateCommandBuffers);
    LOAD_DEV(BeginCommandBuffer);
    LOAD_DEV(EndCommandBuffer);
    LOAD_DEV(ResetCommandBuffer);
    LOAD_DEV(QueueSubmit);
    LOAD_DEV(QueueWaitIdle);
    LOAD_DEV(CreateFence);
    LOAD_DEV(DestroyFence);
    LOAD_DEV(WaitForFences);
    LOAD_DEV(ResetFences);
    LOAD_DEV(CreateShaderModule);
    LOAD_DEV(DestroyShaderModule);
    LOAD_DEV(CreateDescriptorSetLayout);
    LOAD_DEV(DestroyDescriptorSetLayout);
    LOAD_DEV(CreatePipelineLayout);
    LOAD_DEV(DestroyPipelineLayout);
    LOAD_DEV(CreateComputePipelines);
    LOAD_DEV(DestroyPipeline);
    LOAD_DEV(CreateDescriptorPool);
    LOAD_DEV(DestroyDescriptorPool);
    LOAD_DEV(AllocateDescriptorSets);
    LOAD_DEV(UpdateDescriptorSets);
    LOAD_DEV(CreateSampler);
    LOAD_DEV(DestroySampler);
    LOAD_DEV(CreateImage);
    LOAD_DEV(DestroyImage);
    LOAD_DEV(GetImageMemoryRequirements);
    LOAD_DEV(BindImageMemory);
    LOAD_DEV(CreateImageView);
    LOAD_DEV(DestroyImageView);
    LOAD_DEV(CreateBuffer);
    LOAD_DEV(DestroyBuffer);
    LOAD_DEV(GetBufferMemoryRequirements);
    LOAD_DEV(BindBufferMemory);
    LOAD_DEV(AllocateMemory);
    LOAD_DEV(FreeMemory);
    LOAD_DEV(CmdBindPipeline);
    LOAD_DEV(CmdBindDescriptorSets);
    LOAD_DEV(CmdPushConstants);
    LOAD_DEV(CmdDispatch);
    LOAD_DEV(CmdPipelineBarrier);
    #undef LOAD_DEV
    impl_->pGetAhbProps = reinterpret_cast<PFN_vkGetAndroidHardwareBufferPropertiesANDROID>(
        impl_->pGetDeviceProcAddr(impl_->device, "vkGetAndroidHardwareBufferPropertiesANDROID"));
    if (!impl_->pGetAhbProps) {
        LOGW("vkGetAndroidHardwareBufferPropertiesANDROID missing");
        release();
        return false;
    }

    impl_->pGetDeviceQueue(impl_->device, bestQf, bestQueueIdx, &impl_->queue);

    VkCommandPoolCreateInfo cpCi{VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO};
    cpCi.flags = VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT;
    cpCi.queueFamilyIndex = bestQf;
    if (impl_->pCreateCommandPool(impl_->device, &cpCi, nullptr, &impl_->cmdPool) != VK_SUCCESS) {
        release();
        return false;
    }

    VkCommandBufferAllocateInfo cbAi{VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO};
    cbAi.commandPool = impl_->cmdPool;
    cbAi.level = VK_COMMAND_BUFFER_LEVEL_PRIMARY;
    cbAi.commandBufferCount = 1;
    if (impl_->pAllocateCommandBuffers(impl_->device, &cbAi, &impl_->cmdBuf) != VK_SUCCESS) {
        release();
        return false;
    }

    VkFenceCreateInfo fCi{VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
    if (impl_->pCreateFence(impl_->device, &fCi, nullptr, &impl_->fence) != VK_SUCCESS) {
        release();
        return false;
    }

    auto makeSampler = [&](VkFilter filter, VkSampler& out) -> bool {
        VkSamplerCreateInfo sCi{VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO};
        sCi.magFilter = filter;
        sCi.minFilter = filter;
        sCi.mipmapMode = VK_SAMPLER_MIPMAP_MODE_NEAREST;
        sCi.addressModeU = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE;
        sCi.addressModeV = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE;
        sCi.addressModeW = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE;
        return impl_->pCreateSampler(impl_->device, &sCi, nullptr, &out) == VK_SUCCESS;
    };
    if (!makeSampler(VK_FILTER_LINEAR, impl_->samplerLinear) ||
        !makeSampler(VK_FILTER_NEAREST, impl_->samplerNearest)) {
        release();
        return false;
    }

    // 8-byte device-local SSBO for diff_reduce
    VkBufferCreateInfo bCi{VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO};
    bCi.size = 16;
    bCi.usage = VK_BUFFER_USAGE_STORAGE_BUFFER_BIT;
    bCi.sharingMode = VK_SHARING_MODE_EXCLUSIVE;
    if (impl_->pCreateBuffer(impl_->device, &bCi, nullptr, &impl_->diffBuf) != VK_SUCCESS) {
        release();
        return false;
    }
    VkMemoryRequirements bMr{};
    impl_->pGetBufferMemoryRequirements(impl_->device, impl_->diffBuf, &bMr);
    VkMemoryAllocateInfo bMai{VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO};
    bMai.allocationSize = bMr.size;
    bMai.memoryTypeIndex = impl_->findMemType(bMr.memoryTypeBits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT);
    if (bMai.memoryTypeIndex == UINT32_MAX ||
        impl_->pAllocateMemory(impl_->device, &bMai, nullptr, &impl_->diffMem) != VK_SUCCESS ||
        impl_->pBindBufferMemory(impl_->device, impl_->diffBuf, impl_->diffMem, 0) != VK_SUCCESS) {
        release();
        return false;
    }

    // Build all 7 SPIR-V compute pipelines
    auto bnd = [](uint32_t b, VkDescriptorType t) {
        return VkDescriptorSetLayoutBinding{b, t, 1, VK_SHADER_STAGE_COMPUTE_BIT, nullptr};
    };
    const auto S = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER;
    const auto I = VK_DESCRIPTOR_TYPE_STORAGE_IMAGE;
    const auto B = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER;

    bool pipesOk =
        impl_->buildPipe(impl_->pipeDiff, vkspv::kSpv_diff_reduce, sizeof(vkspv::kSpv_diff_reduce),
                         {bnd(0, S), bnd(1, S), bnd(2, B)}, 0) &&
        impl_->buildPipe(impl_->pipeCoarse, vkspv::kSpv_coarse, sizeof(vkspv::kSpv_coarse),
                         {bnd(0, S), bnd(1, S), bnd(2, S), bnd(3, B), bnd(4, I)}, sizeof(PcCoarse)) &&
        impl_->buildPipe(impl_->pipeFine, vkspv::kSpv_fine, sizeof(vkspv::kSpv_fine),
                         {bnd(0, S), bnd(1, S), bnd(2, S), bnd(3, S), bnd(4, B), bnd(5, I)}, sizeof(PcFine)) &&
        impl_->buildPipe(impl_->pipeMedian, vkspv::kSpv_median, sizeof(vkspv::kSpv_median),
                         {bnd(0, S), bnd(1, I)}, sizeof(PcMedian)) &&
        impl_->buildPipe(impl_->pipeRefine, vkspv::kSpv_refine, sizeof(vkspv::kSpv_refine),
                         {bnd(0, S), bnd(1, S), bnd(2, S), bnd(3, B), bnd(4, I)}, sizeof(PcRefine)) &&
        impl_->buildPipe(impl_->pipeConf, vkspv::kSpv_confidence, sizeof(vkspv::kSpv_confidence),
                         {bnd(0, S), bnd(1, S), bnd(2, B), bnd(3, I)}, sizeof(PcConf)) &&
        impl_->buildPipe(impl_->pipeJbu, vkspv::kSpv_flow_jbu, sizeof(vkspv::kSpv_flow_jbu),
                         {bnd(0, S), bnd(1, S), bnd(2, I)}, sizeof(PcJbu));
    if (!pipesOk) {
        LOGE("Failed to build Vulkan compute pipelines");
        release();
        return false;
    }

    VkDescriptorPoolSize poolSizes[] = {
        {S, 40},
        {I, 20},
        {B, 16},
    };
    VkDescriptorPoolCreateInfo dpCi{VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO};
    dpCi.maxSets = kPassCount;
    dpCi.poolSizeCount = 3;
    dpCi.pPoolSizes = poolSizes;
    if (impl_->pCreateDescriptorPool(impl_->device, &dpCi, nullptr, &impl_->descPool) != VK_SUCCESS) {
        release();
        return false;
    }

    VkDescriptorSetLayout layouts[kPassCount] = {
        impl_->pipeDiff.dsl,
        impl_->pipeCoarse.dsl, impl_->pipeFine.dsl, impl_->pipeMedian.dsl, impl_->pipeRefine.dsl, impl_->pipeMedian.dsl,
        impl_->pipeCoarse.dsl, impl_->pipeFine.dsl, impl_->pipeMedian.dsl, impl_->pipeRefine.dsl, impl_->pipeMedian.dsl,
        impl_->pipeConf.dsl, impl_->pipeJbu.dsl,
        impl_->pipeConf.dsl, impl_->pipeJbu.dsl,
    };
    VkDescriptorSetAllocateInfo dsAi{VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO};
    dsAi.descriptorPool = impl_->descPool;
    dsAi.descriptorSetCount = kPassCount;
    dsAi.pSetLayouts = layouts;
    if (impl_->pAllocateDescriptorSets(impl_->device, &dsAi, impl_->descSets) != VK_SUCCESS) {
        release();
        return false;
    }

    probe_.available = true;
    ready_ = true;
    stopWorker_ = false;
    worker_ = std::thread(&VkComputeMe::workerLoop, this);
    LOGI("Vulkan Async Compute ME ready: %s (Vulkan %u.%u, qf=%u, dedicatedAsync=%d)",
         probe_.deviceName.c_str(), probe_.apiMajor, probe_.apiMinor, bestQf, dedicatedAsync ? 1 : 0);
    return true;
}

bool VkComputeMe::configureTargets(const VkSharedHandles& h) {
    if (!ready_ || !impl_) return false;
    flushAndWait();
    impl_->clearTargetImages();
    targetsReady_ = false;

    impl_->videoW = h.videoW; impl_->videoH = h.videoH;
    impl_->hw = h.hw; impl_->hh = h.hh;
    impl_->qw = h.qw; impl_->qh = h.qh;
    impl_->sw = h.sw; impl_->sh = h.sh;
    impl_->bw = h.bw; impl_->bh = h.bh;

    bool ok = true;
    for (int i = 0; i < 2 && ok; i++) {
        ok = impl_->importAhbImg(impl_->lumaH[i], h.lumaH[i], h.hw, h.hh, VK_FORMAT_R8G8B8A8_UNORM, VK_IMAGE_USAGE_SAMPLED_BIT) &&
             impl_->importAhbImg(impl_->lumaQ[i], h.lumaQ[i], h.qw, h.qh, VK_FORMAT_R8G8B8A8_UNORM, VK_IMAGE_USAGE_SAMPLED_BIT) &&
             impl_->importAhbImg(impl_->lumaS[i], h.lumaS[i], h.sw, h.sh, VK_FORMAT_R8G8B8A8_UNORM, VK_IMAGE_USAGE_SAMPLED_BIT);
    }
    for (int i = 0; i < 4 && ok; i++) {
        ok = impl_->importAhbImg(impl_->slotColor[i], h.slotColor[i], h.videoW, h.videoH, VK_FORMAT_R8G8B8A8_UNORM, VK_IMAGE_USAGE_SAMPLED_BIT) &&
             impl_->importAhbImg(impl_->slotFlowUp[i], h.slotFlowUp[i], h.qw, h.qh, VK_FORMAT_R16G16B16A16_SFLOAT, VK_IMAGE_USAGE_STORAGE_BIT | VK_IMAGE_USAGE_SAMPLED_BIT) &&
             impl_->importAhbImg(impl_->slotFlowFwdUp[i], h.slotFlowFwdUp[i], h.qw, h.qh, VK_FORMAT_R16G16B16A16_SFLOAT, VK_IMAGE_USAGE_STORAGE_BIT | VK_IMAGE_USAGE_SAMPLED_BIT) &&
             impl_->createLocalImg(impl_->fieldBwd[i], h.bw, h.bh, VK_FORMAT_R16G16B16A16_SFLOAT, VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_STORAGE_BIT) &&
             impl_->createLocalImg(impl_->fieldFwd[i], h.bw, h.bh, VK_FORMAT_R16G16B16A16_SFLOAT, VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_STORAGE_BIT);
    }
    if (ok) {
        ok = impl_->createLocalImg(impl_->coarseImg, h.sw, h.sh, VK_FORMAT_R16G16B16A16_SFLOAT, VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_STORAGE_BIT) &&
             impl_->createLocalImg(impl_->rawImg, h.bw, h.bh, VK_FORMAT_R16G16B16A16_SFLOAT, VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_STORAGE_BIT) &&
             impl_->createLocalImg(impl_->smoothImg, h.bw, h.bh, VK_FORMAT_R16G16B16A16_SFLOAT, VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_STORAGE_BIT);
    }
    if (!ok) {
        LOGE("Failed to import AHB / create Vulkan ME targets for %dx%d", h.videoW, h.videoH);
        impl_->clearTargetImages();
        return false;
    }
    targetsReady_ = true;
    LOGI("Vulkan ME targets configured: %dx%d (blocks=%dx%d, jbu=%dx%d)", h.videoW, h.videoH, h.bw, h.bh, h.qw, h.qh);
    return true;
}

void VkComputeMe::clearTargets() {
    flushAndWait();
    targetsReady_ = false;
    if (impl_) impl_->clearTargetImages();
}

bool VkComputeMe::submitJob(const VkMeJob& job) {
    if (!ready_ || !targetsReady_) {
        if (job.glFenceFd >= 0) close(job.glFenceFd);
        return false;
    }
    {
        std::lock_guard<std::mutex> lk(mutex_);
        queue_.push_back(job);
    }
    cv_.notify_one();
    return true;
}

void VkComputeMe::flushAndWait() {
    std::unique_lock<std::mutex> lk(mutex_);
    while (!queue_.empty()) {
        if (queue_.front().glFenceFd >= 0) close(queue_.front().glFenceFd);
        queue_.pop_front();
    }
    idleCv_.wait(lk, [this] { return !busy_ && queue_.empty(); });
}

void VkComputeMe::consumeTiming(int& outJobs, int64_t& outTotalNs) {
    outJobs = statJobs_.exchange(0, std::memory_order_relaxed);
    outTotalNs = statTotalNs_.exchange(0, std::memory_order_relaxed);
}

void VkComputeMe::workerLoop() {
    while (true) {
        VkMeJob job{};
        {
            std::unique_lock<std::mutex> lk(mutex_);
            cv_.wait(lk, [this] { return stopWorker_ || !queue_.empty(); });
            if (stopWorker_ && queue_.empty()) break;
            job = queue_.front();
            queue_.pop_front();
            busy_ = true;
        }
        executeJob(job);
        {
            std::lock_guard<std::mutex> lk(mutex_);
            busy_ = false;
            if (queue_.empty()) idleCv_.notify_all();
        }
    }
}

void VkComputeMe::executeJob(const VkMeJob& job) {
    if (job.glFenceFd >= 0) {
        pollfd pfd{job.glFenceFd, POLLIN, 0};
        poll(&pfd, 1, 50);
        close(job.glFenceFd);
    }
    if (!impl_ || !targetsReady_) return;

    const int64_t tStart = steadyNowNs();
    auto* d = impl_;
    const int pL = job.prevLumaIdx;
    const int cL = job.currLumaIdx;
    const int pS = job.prevSlotId;
    const int cS = job.currSlotId;

    const VkImageLayout GEN = VK_IMAGE_LAYOUT_GENERAL;
    const VkDescriptorType S = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER;
    const VkDescriptorType I = VK_DESCRIPTOR_TYPE_STORAGE_IMAGE;

    // Update descriptor sets for all 15 dispatches in one batch
    VkDescriptorBufferInfo bufInfo{d->diffBuf, 0, VK_WHOLE_SIZE};
    VkDescriptorImageInfo imgs[64];
    VkWriteDescriptorSet writes[64];
    uint32_t ic = 0, wc = 0;

    auto addImg = [&](VkDescriptorSet set, uint32_t binding, VkDescriptorType type,
                      VkSampler samp, VkImageView view) {
        imgs[ic] = {samp, view, GEN};
        d->writeImgDesc(writes[wc++], set, binding, type, &imgs[ic++]);
    };
    auto addBuf = [&](VkDescriptorSet set, uint32_t binding) {
        d->writeBufDesc(writes[wc++], set, binding, &bufInfo);
    };

    // 0: diff_reduce
    addImg(d->descSets[kPassDiff], 0, S, d->samplerLinear, d->lumaS[pL].view);
    addImg(d->descSets[kPassDiff], 1, S, d->samplerLinear, d->lumaS[cL].view);
    addBuf(d->descSets[kPassDiff], 2);

    auto bindMeDir = [&](int basePass, int srcPrevL, int srcCurrL, VkImageView tempView, VkImageView outFieldView) {
        // coarse
        addImg(d->descSets[basePass + 0], 0, S, d->samplerLinear, d->lumaS[srcPrevL].view);
        addImg(d->descSets[basePass + 0], 1, S, d->samplerLinear, d->lumaS[srcCurrL].view);
        addImg(d->descSets[basePass + 0], 2, S, d->samplerNearest, tempView);
        addBuf(d->descSets[basePass + 0], 3);
        addImg(d->descSets[basePass + 0], 4, I, VK_NULL_HANDLE, d->coarseImg.view);
        // fine
        addImg(d->descSets[basePass + 1], 0, S, d->samplerLinear, d->lumaQ[srcPrevL].view);
        addImg(d->descSets[basePass + 1], 1, S, d->samplerLinear, d->lumaQ[srcCurrL].view);
        addImg(d->descSets[basePass + 1], 2, S, d->samplerNearest, d->coarseImg.view);
        addImg(d->descSets[basePass + 1], 3, S, d->samplerNearest, tempView);
        addBuf(d->descSets[basePass + 1], 4);
        addImg(d->descSets[basePass + 1], 5, I, VK_NULL_HANDLE, d->rawImg.view);
        // med1
        addImg(d->descSets[basePass + 2], 0, S, d->samplerNearest, d->rawImg.view);
        addImg(d->descSets[basePass + 2], 1, I, VK_NULL_HANDLE, d->smoothImg.view);
        // refine
        addImg(d->descSets[basePass + 3], 0, S, d->samplerLinear, d->lumaH[srcPrevL].view);
        addImg(d->descSets[basePass + 3], 1, S, d->samplerLinear, d->lumaH[srcCurrL].view);
        addImg(d->descSets[basePass + 3], 2, S, d->samplerNearest, d->smoothImg.view);
        addBuf(d->descSets[basePass + 3], 3);
        addImg(d->descSets[basePass + 3], 4, I, VK_NULL_HANDLE, d->rawImg.view);
        // med2
        addImg(d->descSets[basePass + 4], 0, S, d->samplerNearest, d->rawImg.view);
        addImg(d->descSets[basePass + 4], 1, I, VK_NULL_HANDLE, outFieldView);
    };

    bindMeDir(kPassBwdCoarse, pL, cL, d->fieldBwd[pS].view, d->fieldBwd[cS].view);
    bindMeDir(kPassFwdCoarse, cL, pL, d->fieldFwd[pS].view, d->fieldFwd[cS].view);

    // conf + jbu (Bwd: t=1 grid)
    addImg(d->descSets[kPassConfBwd], 0, S, d->samplerNearest, d->fieldBwd[cS].view);
    addImg(d->descSets[kPassConfBwd], 1, S, d->samplerNearest, d->fieldFwd[cS].view);
    addBuf(d->descSets[kPassConfBwd], 2);
    addImg(d->descSets[kPassConfBwd], 3, I, VK_NULL_HANDLE, d->smoothImg.view);

    addImg(d->descSets[kPassJbuBwd], 0, S, d->samplerNearest, d->smoothImg.view);
    addImg(d->descSets[kPassJbuBwd], 1, S, d->samplerLinear, d->slotColor[cS].view);
    addImg(d->descSets[kPassJbuBwd], 2, I, VK_NULL_HANDLE, d->slotFlowUp[cS].view);

    // conf + jbu (Fwd: t=0 grid)
    addImg(d->descSets[kPassConfFwd], 0, S, d->samplerNearest, d->fieldFwd[cS].view);
    addImg(d->descSets[kPassConfFwd], 1, S, d->samplerNearest, d->fieldBwd[cS].view);
    addBuf(d->descSets[kPassConfFwd], 2);
    addImg(d->descSets[kPassConfFwd], 3, I, VK_NULL_HANDLE, d->smoothImg.view);

    addImg(d->descSets[kPassJbuFwd], 0, S, d->samplerNearest, d->smoothImg.view);
    addImg(d->descSets[kPassJbuFwd], 1, S, d->samplerLinear, d->slotColor[pS].view);
    addImg(d->descSets[kPassJbuFwd], 2, I, VK_NULL_HANDLE, d->slotFlowFwdUp[cS].view);

    d->pUpdateDescriptorSets(d->device, wc, writes, 0, nullptr);

    // Record command buffer
    d->pResetCommandBuffer(d->cmdBuf, 0);
    VkCommandBufferBeginInfo bi{VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
    bi.flags = VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT;
    d->pBeginCommandBuffer(d->cmdBuf, &bi);

    const VkPipelineStageFlags CS = VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT;
    const VkPipelineStageFlags TOP = VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT;
    const VkPipelineStageFlags BOT = VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT;

    // Make external GLES-written AHB images visible to Vulkan Compute (GENERAL -> GENERAL preserves contents)
    auto acquireExtRead = [&](VkImg& img) {
        d->barrierImg(img.image, GEN, GEN, 0, VK_ACCESS_SHADER_READ_BIT, TOP, CS);
    };
    acquireExtRead(d->lumaH[pL]); acquireExtRead(d->lumaH[cL]);
    acquireExtRead(d->lumaQ[pL]); acquireExtRead(d->lumaQ[cL]);
    acquireExtRead(d->lumaS[pL]); acquireExtRead(d->lumaS[cL]);
    acquireExtRead(d->slotColor[pS]); acquireExtRead(d->slotColor[cS]);

    // Ensure local images are in GENERAL layout
    auto ensureLocal = [&](VkImg& img) {
        if (!img.initialized) {
            d->barrierImg(img.image, VK_IMAGE_LAYOUT_UNDEFINED, GEN, 0, VK_ACCESS_SHADER_WRITE_BIT | VK_ACCESS_SHADER_READ_BIT, TOP, CS);
            img.initialized = true;
        }
    };
    ensureLocal(d->coarseImg); ensureLocal(d->rawImg); ensureLocal(d->smoothImg);
    ensureLocal(d->fieldBwd[pS]); ensureLocal(d->fieldBwd[cS]);
    ensureLocal(d->fieldFwd[pS]); ensureLocal(d->fieldFwd[cS]);

    // Prepare output flow AHBs for write
    d->barrierImg(d->slotFlowUp[cS].image, VK_IMAGE_LAYOUT_UNDEFINED, GEN, 0, VK_ACCESS_SHADER_WRITE_BIT, TOP, CS);
    d->barrierImg(d->slotFlowFwdUp[cS].image, VK_IMAGE_LAYOUT_UNDEFINED, GEN, 0, VK_ACCESS_SHADER_WRITE_BIT, TOP, CS);

    // 0. Diff reduce
    d->pCmdBindPipeline(d->cmdBuf, VK_PIPELINE_BIND_POINT_COMPUTE, d->pipeDiff.pipeline);
    d->pCmdBindDescriptorSets(d->cmdBuf, VK_PIPELINE_BIND_POINT_COMPUTE, d->pipeDiff.layout, 0, 1, &d->descSets[kPassDiff], 0, nullptr);
    d->pCmdDispatch(d->cmdBuf, 1, 1, 1);
    d->barrierBuf(d->diffBuf, VK_ACCESS_SHADER_WRITE_BIT, VK_ACCESS_SHADER_READ_BIT);

    auto dispatchMeDir = [&](int basePass, VkImage outFieldImg) {
        PcCoarse pcC{1.0f / d->sw, 1.0f / d->sh, d->sw, d->sh, d->bw - 1, d->bh - 1, job.useTemporal ? 1 : 0, 0};
        d->pCmdBindPipeline(d->cmdBuf, VK_PIPELINE_BIND_POINT_COMPUTE, d->pipeCoarse.pipeline);
        d->pCmdBindDescriptorSets(d->cmdBuf, VK_PIPELINE_BIND_POINT_COMPUTE, d->pipeCoarse.layout, 0, 1, &d->descSets[basePass + 0], 0, nullptr);
        d->pCmdPushConstants(d->cmdBuf, d->pipeCoarse.layout, VK_SHADER_STAGE_COMPUTE_BIT, 0, sizeof(pcC), &pcC);
        d->pCmdDispatch(d->cmdBuf, divUp(d->sw, 8), divUp(d->sh, 8), 1);
        d->barrierImg(d->coarseImg.image, GEN, GEN, VK_ACCESS_SHADER_WRITE_BIT, VK_ACCESS_SHADER_READ_BIT, CS, CS);

        PcFine pcF{1.0f / d->qw, 1.0f / d->qh, d->qw - 1, d->qh - 1, d->bw, d->bh, d->sw - 1, d->sh - 1, d->bw - 1, d->bh - 1, job.useTemporal ? 1 : 0, 0};
        d->pCmdBindPipeline(d->cmdBuf, VK_PIPELINE_BIND_POINT_COMPUTE, d->pipeFine.pipeline);
        d->pCmdBindDescriptorSets(d->cmdBuf, VK_PIPELINE_BIND_POINT_COMPUTE, d->pipeFine.layout, 0, 1, &d->descSets[basePass + 1], 0, nullptr);
        d->pCmdPushConstants(d->cmdBuf, d->pipeFine.layout, VK_SHADER_STAGE_COMPUTE_BIT, 0, sizeof(pcF), &pcF);
        d->pCmdDispatch(d->cmdBuf, divUp(d->bw, 8), divUp(d->bh, 8), 1);
        d->barrierImg(d->rawImg.image, GEN, GEN, VK_ACCESS_SHADER_WRITE_BIT, VK_ACCESS_SHADER_READ_BIT, CS, CS);

        PcMedian pcM{d->bw - 1, d->bh - 1};
        d->pCmdBindPipeline(d->cmdBuf, VK_PIPELINE_BIND_POINT_COMPUTE, d->pipeMedian.pipeline);
        d->pCmdBindDescriptorSets(d->cmdBuf, VK_PIPELINE_BIND_POINT_COMPUTE, d->pipeMedian.layout, 0, 1, &d->descSets[basePass + 2], 0, nullptr);
        d->pCmdPushConstants(d->cmdBuf, d->pipeMedian.layout, VK_SHADER_STAGE_COMPUTE_BIT, 0, sizeof(pcM), &pcM);
        d->pCmdDispatch(d->cmdBuf, divUp(d->bw, 8), divUp(d->bh, 8), 1);
        d->barrierImg(d->smoothImg.image, GEN, GEN, VK_ACCESS_SHADER_WRITE_BIT, VK_ACCESS_SHADER_READ_BIT, CS, CS);

        PcRefine pcR{1.0f / d->hw, 1.0f / d->hh, d->bw, d->bh};
        d->pCmdBindPipeline(d->cmdBuf, VK_PIPELINE_BIND_POINT_COMPUTE, d->pipeRefine.pipeline);
        d->pCmdBindDescriptorSets(d->cmdBuf, VK_PIPELINE_BIND_POINT_COMPUTE, d->pipeRefine.layout, 0, 1, &d->descSets[basePass + 3], 0, nullptr);
        d->pCmdPushConstants(d->cmdBuf, d->pipeRefine.layout, VK_SHADER_STAGE_COMPUTE_BIT, 0, sizeof(pcR), &pcR);
        d->pCmdDispatch(d->cmdBuf, divUp(d->bw, 8), divUp(d->bh, 8), 1);
        d->barrierImg(d->rawImg.image, GEN, GEN, VK_ACCESS_SHADER_WRITE_BIT, VK_ACCESS_SHADER_READ_BIT, CS, CS);

        d->pCmdBindPipeline(d->cmdBuf, VK_PIPELINE_BIND_POINT_COMPUTE, d->pipeMedian.pipeline);
        d->pCmdBindDescriptorSets(d->cmdBuf, VK_PIPELINE_BIND_POINT_COMPUTE, d->pipeMedian.layout, 0, 1, &d->descSets[basePass + 4], 0, nullptr);
        d->pCmdPushConstants(d->cmdBuf, d->pipeMedian.layout, VK_SHADER_STAGE_COMPUTE_BIT, 0, sizeof(pcM), &pcM);
        d->pCmdDispatch(d->cmdBuf, divUp(d->bw, 8), divUp(d->bh, 8), 1);
        d->barrierImg(outFieldImg, GEN, GEN, VK_ACCESS_SHADER_WRITE_BIT, VK_ACCESS_SHADER_READ_BIT, CS, CS);
    };

    dispatchMeDir(kPassBwdCoarse, d->fieldBwd[cS].image);
    dispatchMeDir(kPassFwdCoarse, d->fieldFwd[cS].image);

    PcConf pcConf{};
    pcConf.outW = d->bw;
    pcConf.outH = d->bh;
    switch (job.maskLevel) {
        case 0:
            pcConf.p1[0]=0.090f; pcConf.p1[1]=0.220f; pcConf.p1[2]=6.0f; pcConf.p1[3]=18.0f;
            pcConf.p2[0]=10.0f; pcConf.p2[1]=28.0f; pcConf.p2[2]=0.78f; pcConf.p2[3]=0.82f;
            break;
        case 1:
            pcConf.p1[0]=0.040f; pcConf.p1[1]=0.130f; pcConf.p1[2]=3.0f; pcConf.p1[3]=10.0f;
            pcConf.p2[0]=6.0f; pcConf.p2[1]=18.0f; pcConf.p2[2]=0.45f; pcConf.p2[3]=0.55f;
            break;
        case 3:
            pcConf.p1[0]=0.014f; pcConf.p1[1]=0.055f; pcConf.p1[2]=1.0f; pcConf.p1[3]=4.0f;
            pcConf.p2[0]=2.0f; pcConf.p2[1]=7.5f; pcConf.p2[2]=0.05f; pcConf.p2[3]=0.15f;
            break;
        default:
            pcConf.p1[0]=0.022f; pcConf.p1[1]=0.085f; pcConf.p1[2]=1.5f; pcConf.p1[3]=6.5f;
            pcConf.p2[0]=3.5f; pcConf.p2[1]=12.0f; pcConf.p2[2]=0.20f; pcConf.p2[3]=0.35f;
            break;
    }
    PcJbu pcJbu{1.0f / d->qw, 1.0f / d->qh, d->qw, d->qh, d->bw - 1, d->bh - 1};

    auto dispatchConfJbu = [&](int confPass, int jbuPass, int isFwd, VkImage outFlowImg) {
        pcConf.isForward = isFwd;
        d->pCmdBindPipeline(d->cmdBuf, VK_PIPELINE_BIND_POINT_COMPUTE, d->pipeConf.pipeline);
        d->pCmdBindDescriptorSets(d->cmdBuf, VK_PIPELINE_BIND_POINT_COMPUTE, d->pipeConf.layout, 0, 1, &d->descSets[confPass], 0, nullptr);
        d->pCmdPushConstants(d->cmdBuf, d->pipeConf.layout, VK_SHADER_STAGE_COMPUTE_BIT, 0, sizeof(pcConf), &pcConf);
        d->pCmdDispatch(d->cmdBuf, divUp(d->bw, 8), divUp(d->bh, 8), 1);
        d->barrierImg(d->smoothImg.image, GEN, GEN, VK_ACCESS_SHADER_WRITE_BIT, VK_ACCESS_SHADER_READ_BIT, CS, CS);

        d->pCmdBindPipeline(d->cmdBuf, VK_PIPELINE_BIND_POINT_COMPUTE, d->pipeJbu.pipeline);
        d->pCmdBindDescriptorSets(d->cmdBuf, VK_PIPELINE_BIND_POINT_COMPUTE, d->pipeJbu.layout, 0, 1, &d->descSets[jbuPass], 0, nullptr);
        d->pCmdPushConstants(d->cmdBuf, d->pipeJbu.layout, VK_SHADER_STAGE_COMPUTE_BIT, 0, sizeof(pcJbu), &pcJbu);
        d->pCmdDispatch(d->cmdBuf, divUp(d->qw, 8), divUp(d->qh, 8), 1);
        // Flush caches to AHB external memory before signaling completion to GLES
        d->barrierImg(outFlowImg, GEN, GEN, VK_ACCESS_SHADER_WRITE_BIT, VK_ACCESS_MEMORY_READ_BIT, CS, BOT);
    };

    dispatchConfJbu(kPassConfBwd, kPassJbuBwd, 0, d->slotFlowUp[cS].image);
    dispatchConfJbu(kPassConfFwd, kPassJbuFwd, 1, d->slotFlowFwdUp[cS].image);

    d->pEndCommandBuffer(d->cmdBuf);

    d->pResetFences(d->device, 1, &d->fence);
    VkSubmitInfo si{VK_STRUCTURE_TYPE_SUBMIT_INFO};
    si.commandBufferCount = 1;
    si.pCommandBuffers = &d->cmdBuf;
    if (d->pQueueSubmit(d->queue, 1, &si, d->fence) == VK_SUCCESS) {
        d->pWaitForFences(d->device, 1, &d->fence, VK_TRUE, 200000000ULL);
        if (job.completedGen) {
            job.completedGen->store(job.generation, std::memory_order_release);
        }
        statJobs_.fetch_add(1, std::memory_order_relaxed);
        statTotalNs_.fetch_add(steadyNowNs() - tStart, std::memory_order_relaxed);
    } else {
        LOGW("vkQueueSubmit failed");
    }
}

void VkComputeMe::release() {
    if (worker_.joinable()) {
        {
            std::lock_guard<std::mutex> lk(mutex_);
            stopWorker_ = true;
            while (!queue_.empty()) {
                if (queue_.front().glFenceFd >= 0) close(queue_.front().glFenceFd);
                queue_.pop_front();
            }
        }
        cv_.notify_all();
        worker_.join();
    }
    ready_ = false;
    targetsReady_ = false;
    if (!impl_) return;

    if (impl_->device) {
        if (impl_->queue && impl_->pQueueWaitIdle) impl_->pQueueWaitIdle(impl_->queue);
        impl_->clearTargetImages();
        if (impl_->descPool) impl_->pDestroyDescriptorPool(impl_->device, impl_->descPool, nullptr);
        impl_->destroyPipe(impl_->pipeDiff);
        impl_->destroyPipe(impl_->pipeCoarse);
        impl_->destroyPipe(impl_->pipeFine);
        impl_->destroyPipe(impl_->pipeMedian);
        impl_->destroyPipe(impl_->pipeRefine);
        impl_->destroyPipe(impl_->pipeConf);
        impl_->destroyPipe(impl_->pipeJbu);
        if (impl_->diffBuf) impl_->pDestroyBuffer(impl_->device, impl_->diffBuf, nullptr);
        if (impl_->diffMem) impl_->pFreeMemory(impl_->device, impl_->diffMem, nullptr);
        if (impl_->samplerLinear) impl_->pDestroySampler(impl_->device, impl_->samplerLinear, nullptr);
        if (impl_->samplerNearest) impl_->pDestroySampler(impl_->device, impl_->samplerNearest, nullptr);
        if (impl_->fence) impl_->pDestroyFence(impl_->device, impl_->fence, nullptr);
        if (impl_->cmdPool) impl_->pDestroyCommandPool(impl_->device, impl_->cmdPool, nullptr);
        impl_->pDestroyDevice(impl_->device, nullptr);
    }
    if (impl_->instance && impl_->pDestroyInstance) {
        impl_->pDestroyInstance(impl_->instance, nullptr);
    }
    if (impl_->lib) {
        dlclose(impl_->lib);
    }
    delete impl_;
    impl_ = nullptr;
}

} // namespace lilac
