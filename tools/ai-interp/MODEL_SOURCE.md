# AI Interpolation Model Source (NCNN Vulkan)

- **Model**: RIFE 4.25 Lite (`rife-v4.25-lite` NCNN format)
- **Source Repository**: https://github.com/TNTwise/RIFE-NCNN-Vulkan (MIT License, based on `nihui/rife-ncnn-vulkan` & `hzwer/Practical-RIFE`)
- **Direct Download URLs**:
  - `flownet.param`: `https://raw.githubusercontent.com/TNTwise/RIFE-NCNN-Vulkan/master/models/rife-v4.25-lite/flownet.param` (35,830 bytes, SHA-256: `e55b76f197b89637dc824ce89e64878df419214d3cf6a10aea0283c61b93a908`)
  - `flownet.bin`: `https://raw.githubusercontent.com/TNTwise/RIFE-NCNN-Vulkan/master/models/rife-v4.25-lite/flownet.bin` (11,276,252 bytes, SHA-256: `350a15e464bea5ad378e06c0fb43996e90a0d35653d5a6ef6bc980d832538fb7`)
- **Inference Engine**: Tencent `ncnn` 20261020 Android Vulkan (`arm64-v8a`, FP16 storage/packed/arithmetic + native Vulkan `rife.Warp` compute shader)
- **Supported Resolutions**: `540p` (`896×512`) and `720p` (`1280×768`) dynamically using the same 10.75 MB model.
