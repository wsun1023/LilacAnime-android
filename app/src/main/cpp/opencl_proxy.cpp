// Safe runtime OpenCL proxy for Android Snapdragon (Adreno GPU).
// Loads the device's vendor libOpenCL.so via dlopen (authorized by <uses-native-library>)
// and forwards all OpenCL C calls used by libggml-opencl.so.
// If OpenCL is unavailable on a device/ROM, clGetPlatformIDs cleanly returns
// CL_PLATFORM_NOT_FOUND_KHR (-1001) instead of aborting dynamic linking, allowing
// Hexagon NPU (HTP) and ARM64 CPU backends to run seamlessly.

#include <android/log.h>
#include <dlfcn.h>
#include <stdint.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <mutex>

#define LOG_TAG "LilacOclProxy"
#define LOGI(...) __android_log_print(ANDROID_LOG_INFO, LOG_TAG, __VA_ARGS__)
#define LOGW(...) __android_log_print(ANDROID_LOG_WARN, LOG_TAG, __VA_ARGS__)

using cl_int = int32_t;
using cl_uint = uint32_t;
using cl_bool = uint32_t;
using cl_bitfield = uint64_t;
using cl_device_type = cl_bitfield;
using cl_platform_info = cl_uint;
using cl_device_info = cl_uint;
using cl_context_properties = intptr_t;
using cl_command_queue_properties = cl_bitfield;
using cl_mem_flags = cl_bitfield;
using cl_mem_properties = uint64_t;
using cl_buffer_create_type = cl_uint;
using cl_program_info = cl_uint;
using cl_program_build_info = cl_uint;
using cl_kernel_work_group_info = cl_uint;
using cl_kernel_sub_group_info = cl_uint;
using cl_map_flags = cl_bitfield;

using cl_platform_id = void*;
using cl_device_id = void*;
using cl_context = void*;
using cl_command_queue = void*;
using cl_mem = void*;
using cl_program = void*;
using cl_kernel = void*;
using cl_event = void*;

using cl_queue_properties = cl_bitfield;

static constexpr cl_int CL_PLATFORM_NOT_FOUND_KHR = -1001;
static constexpr cl_device_info CL_DEVICE_EXTENSIONS = 0x1030;
static constexpr cl_queue_properties CL_QUEUE_PROPERTIES = 0x1093;
// cl_khr_priority_hints
static constexpr cl_queue_properties CL_QUEUE_PRIORITY_KHR = 0x1096;
static constexpr cl_queue_properties CL_QUEUE_PRIORITY_LOW_KHR = 1 << 2;
static constexpr cl_int CL_INVALID_OPERATION = -59;

namespace {

std::once_flag g_init_once;
void* g_ocl_handle = nullptr;
const char* g_ocl_lib_name = "";

void init_opencl_locked() {
    static const char* const candidates[] = {
        "libOpenCL.so",
        "/vendor/lib64/libOpenCL.so",
        "/system/vendor/lib64/libOpenCL.so",
        "libOpenCL_adreno.so",
        "/vendor/lib64/libOpenCL_adreno.so",
        "libOpenCL-pixel.so",
        "libOpenCL-car.so",
    };
    for (const char* path : candidates) {
        void* h = dlopen(path, RTLD_NOW | RTLD_LOCAL);
        if (h) {
            if (dlsym(h, "clGetPlatformIDs")) {
                g_ocl_handle = h;
                g_ocl_lib_name = path;
                LOGI("Loaded OpenCL library: %s", path);
                return;
            }
            dlclose(h);
        }
    }
    LOGW("No system OpenCL library available; OpenCL backend will stay inactive");
}

void ensure_opencl() {
    std::call_once(g_init_once, init_opencl_locked);
}

template <typename Fn>
Fn resolve_sym(const char* name) {
    ensure_opencl();
    if (!g_ocl_handle) return nullptr;
    return reinterpret_cast<Fn>(dlsym(g_ocl_handle, name));
}

} // namespace

extern "C" {

int lilac_opencl_available() {
    ensure_opencl();
    return g_ocl_handle ? 1 : 0;
}

const char* lilac_opencl_library_name() {
    ensure_opencl();
    return g_ocl_lib_name;
}

cl_int clGetPlatformIDs(cl_uint num_entries, cl_platform_id* platforms, cl_uint* num_platforms) {
    using Fn = cl_int (*)(cl_uint, cl_platform_id*, cl_uint*);
    static Fn fn = resolve_sym<Fn>("clGetPlatformIDs");
    if (!fn) {
        if (num_platforms) *num_platforms = 0;
        return CL_PLATFORM_NOT_FOUND_KHR;
    }
    return fn(num_entries, platforms, num_platforms);
}

cl_int clGetPlatformInfo(cl_platform_id platform, cl_platform_info param_name, size_t param_value_size, void* param_value, size_t* param_value_size_ret) {
    using Fn = cl_int (*)(cl_platform_id, cl_platform_info, size_t, void*, size_t*);
    static Fn fn = resolve_sym<Fn>("clGetPlatformInfo");
    return fn ? fn(platform, param_name, param_value_size, param_value, param_value_size_ret) : CL_INVALID_OPERATION;
}

cl_int clGetDeviceIDs(cl_platform_id platform, cl_device_type device_type, cl_uint num_entries, cl_device_id* devices, cl_uint* num_devices) {
    using Fn = cl_int (*)(cl_platform_id, cl_device_type, cl_uint, cl_device_id*, cl_uint*);
    static Fn fn = resolve_sym<Fn>("clGetDeviceIDs");
    if (!fn) {
        if (num_devices) *num_devices = 0;
        return CL_INVALID_OPERATION;
    }
    return fn(platform, device_type, num_entries, devices, num_devices);
}

cl_int clGetDeviceInfo(cl_device_id device, cl_device_info param_name, size_t param_value_size, void* param_value, size_t* param_value_size_ret) {
    using Fn = cl_int (*)(cl_device_id, cl_device_info, size_t, void*, size_t*);
    static Fn fn = resolve_sym<Fn>("clGetDeviceInfo");
    return fn ? fn(device, param_name, param_value_size, param_value, param_value_size_ret) : CL_INVALID_OPERATION;
}

cl_context clCreateContext(const cl_context_properties* properties, cl_uint num_devices, const cl_device_id* devices, void (*pfn_notify)(const char*, const void*, size_t, void*), void* user_data, cl_int* errcode_ret) {
    using Fn = cl_context (*)(const cl_context_properties*, cl_uint, const cl_device_id*, void (*)(const char*, const void*, size_t, void*), void*, cl_int*);
    static Fn fn = resolve_sym<Fn>("clCreateContext");
    if (!fn) {
        if (errcode_ret) *errcode_ret = CL_INVALID_OPERATION;
        return nullptr;
    }
    return fn(properties, num_devices, devices, pfn_notify, user_data, errcode_ret);
}

// LILAC_OCL_QUEUE_PRIORITY=low (set by the local translation on the GPU): ggml-opencl's queue is made a low-priority
// one (cl_khr_priority_hints, which Adreno has), so the GPU work of the screen and the video player goes before the
// model's. Without the extension, or when the driver refuses it, the queue is made as asked.
cl_command_queue clCreateCommandQueue(cl_context context, cl_device_id device, cl_command_queue_properties properties, cl_int* errcode_ret) {
    using Fn = cl_command_queue (*)(cl_context, cl_device_id, cl_command_queue_properties, cl_int*);
    static Fn fn = resolve_sym<Fn>("clCreateCommandQueue");
    const char* priority = getenv("LILAC_OCL_QUEUE_PRIORITY");
    if (priority && strcmp(priority, "low") == 0) {
        using WithPropertiesFn = cl_command_queue (*)(cl_context, cl_device_id, const cl_queue_properties*, cl_int*);
        static WithPropertiesFn with_properties = resolve_sym<WithPropertiesFn>("clCreateCommandQueueWithProperties");
        char extensions[8192] = {};
        if (with_properties && clGetDeviceInfo(device, CL_DEVICE_EXTENSIONS, sizeof(extensions) - 1, extensions, nullptr) == 0 &&
            strstr(extensions, "cl_khr_priority_hints")) {
            const cl_queue_properties props[] = {
                CL_QUEUE_PROPERTIES, static_cast<cl_queue_properties>(properties),
                CL_QUEUE_PRIORITY_KHR, CL_QUEUE_PRIORITY_LOW_KHR,
                0,
            };
            cl_int err = 0;
            cl_command_queue queue = with_properties(context, device, props, &err);
            if (queue && err == 0) {
                LOGI("command queue: low priority (cl_khr_priority_hints)");
                fprintf(stderr, "I lilac: OpenCL command queue at low priority\n");
                if (errcode_ret) *errcode_ret = 0;
                return queue;
            }
            LOGW("low-priority command queue refused (%d): a normal one instead", err);
            fprintf(stderr, "W lilac: low-priority OpenCL queue refused (%d)\n", err);
        } else {
            fprintf(stderr, "W lilac: no cl_khr_priority_hints, OpenCL queue at normal priority\n");
        }
    }
    if (!fn) {
        if (errcode_ret) *errcode_ret = CL_INVALID_OPERATION;
        return nullptr;
    }
    return fn(context, device, properties, errcode_ret);
}

cl_mem clCreateBuffer(cl_context context, cl_mem_flags flags, size_t size, void* host_ptr, cl_int* errcode_ret) {
    using Fn = cl_mem (*)(cl_context, cl_mem_flags, size_t, void*, cl_int*);
    static Fn fn = resolve_sym<Fn>("clCreateBuffer");
    if (!fn) {
        if (errcode_ret) *errcode_ret = CL_INVALID_OPERATION;
        return nullptr;
    }
    return fn(context, flags, size, host_ptr, errcode_ret);
}

cl_mem clCreateBufferWithProperties(cl_context context, const cl_mem_properties* properties, cl_mem_flags flags, size_t size, void* host_ptr, cl_int* errcode_ret) {
    using Fn = cl_mem (*)(cl_context, const cl_mem_properties*, cl_mem_flags, size_t, void*, cl_int*);
    static Fn fn = resolve_sym<Fn>("clCreateBufferWithProperties");
    if (fn) return fn(context, properties, flags, size, host_ptr, errcode_ret);
    if (!properties || properties[0] == 0) {
        return clCreateBuffer(context, flags, size, host_ptr, errcode_ret);
    }
    if (errcode_ret) *errcode_ret = CL_INVALID_OPERATION;
    return nullptr;
}

cl_mem clCreateSubBuffer(cl_mem buffer, cl_mem_flags flags, cl_buffer_create_type buffer_create_type, const void* buffer_create_info, cl_int* errcode_ret) {
    using Fn = cl_mem (*)(cl_mem, cl_mem_flags, cl_buffer_create_type, const void*, cl_int*);
    static Fn fn = resolve_sym<Fn>("clCreateSubBuffer");
    if (!fn) {
        if (errcode_ret) *errcode_ret = CL_INVALID_OPERATION;
        return nullptr;
    }
    return fn(buffer, flags, buffer_create_type, buffer_create_info, errcode_ret);
}

cl_mem clCreateImage(cl_context context, cl_mem_flags flags, const void* image_format, const void* image_desc, void* host_ptr, cl_int* errcode_ret) {
    using Fn = cl_mem (*)(cl_context, cl_mem_flags, const void*, const void*, void*, cl_int*);
    static Fn fn = resolve_sym<Fn>("clCreateImage");
    if (!fn) {
        if (errcode_ret) *errcode_ret = CL_INVALID_OPERATION;
        return nullptr;
    }
    return fn(context, flags, image_format, image_desc, host_ptr, errcode_ret);
}

cl_program clCreateProgramWithSource(cl_context context, cl_uint count, const char** strings, const size_t* lengths, cl_int* errcode_ret) {
    using Fn = cl_program (*)(cl_context, cl_uint, const char**, const size_t*, cl_int*);
    static Fn fn = resolve_sym<Fn>("clCreateProgramWithSource");
    if (!fn) {
        if (errcode_ret) *errcode_ret = CL_INVALID_OPERATION;
        return nullptr;
    }
    return fn(context, count, strings, lengths, errcode_ret);
}

cl_program clCreateProgramWithBinary(cl_context context, cl_uint num_devices, const cl_device_id* device_list, const size_t* lengths, const unsigned char** binaries, cl_int* binary_status, cl_int* errcode_ret) {
    using Fn = cl_program (*)(cl_context, cl_uint, const cl_device_id*, const size_t*, const unsigned char**, cl_int*, cl_int*);
    static Fn fn = resolve_sym<Fn>("clCreateProgramWithBinary");
    if (!fn) {
        if (errcode_ret) *errcode_ret = CL_INVALID_OPERATION;
        return nullptr;
    }
    return fn(context, num_devices, device_list, lengths, binaries, binary_status, errcode_ret);
}

cl_int clBuildProgram(cl_program program, cl_uint num_devices, const cl_device_id* device_list, const char* options, void (*pfn_notify)(cl_program, void*), void* user_data) {
    using Fn = cl_int (*)(cl_program, cl_uint, const cl_device_id*, const char*, void (*)(cl_program, void*), void*);
    static Fn fn = resolve_sym<Fn>("clBuildProgram");
    return fn ? fn(program, num_devices, device_list, options, pfn_notify, user_data) : CL_INVALID_OPERATION;
}

cl_int clGetProgramInfo(cl_program program, cl_program_info param_name, size_t param_value_size, void* param_value, size_t* param_value_size_ret) {
    using Fn = cl_int (*)(cl_program, cl_program_info, size_t, void*, size_t*);
    static Fn fn = resolve_sym<Fn>("clGetProgramInfo");
    return fn ? fn(program, param_name, param_value_size, param_value, param_value_size_ret) : CL_INVALID_OPERATION;
}

cl_int clGetProgramBuildInfo(cl_program program, cl_device_id device, cl_program_build_info param_name, size_t param_value_size, void* param_value, size_t* param_value_size_ret) {
    using Fn = cl_int (*)(cl_program, cl_device_id, cl_program_build_info, size_t, void*, size_t*);
    static Fn fn = resolve_sym<Fn>("clGetProgramBuildInfo");
    return fn ? fn(program, device, param_name, param_value_size, param_value, param_value_size_ret) : CL_INVALID_OPERATION;
}

cl_kernel clCreateKernel(cl_program program, const char* kernel_name, cl_int* errcode_ret) {
    using Fn = cl_kernel (*)(cl_program, const char*, cl_int*);
    static Fn fn = resolve_sym<Fn>("clCreateKernel");
    if (!fn) {
        if (errcode_ret) *errcode_ret = CL_INVALID_OPERATION;
        return nullptr;
    }
    return fn(program, kernel_name, errcode_ret);
}

cl_int clSetKernelArg(cl_kernel kernel, cl_uint arg_index, size_t arg_size, const void* arg_value) {
    using Fn = cl_int (*)(cl_kernel, cl_uint, size_t, const void*);
    static Fn fn = resolve_sym<Fn>("clSetKernelArg");
    return fn ? fn(kernel, arg_index, arg_size, arg_value) : CL_INVALID_OPERATION;
}

cl_int clGetKernelWorkGroupInfo(cl_kernel kernel, cl_device_id device, cl_kernel_work_group_info param_name, size_t param_value_size, void* param_value, size_t* param_value_size_ret) {
    using Fn = cl_int (*)(cl_kernel, cl_device_id, cl_kernel_work_group_info, size_t, void*, size_t*);
    static Fn fn = resolve_sym<Fn>("clGetKernelWorkGroupInfo");
    return fn ? fn(kernel, device, param_name, param_value_size, param_value, param_value_size_ret) : CL_INVALID_OPERATION;
}

cl_int clGetKernelSubGroupInfo(cl_kernel kernel, cl_device_id device, cl_kernel_sub_group_info param_name, size_t input_value_size, const void* input_value, size_t param_value_size, void* param_value, size_t* param_value_size_ret) {
    using Fn = cl_int (*)(cl_kernel, cl_device_id, cl_kernel_sub_group_info, size_t, const void*, size_t, void*, size_t*);
    static Fn fn = resolve_sym<Fn>("clGetKernelSubGroupInfo");
    return fn ? fn(kernel, device, param_name, input_value_size, input_value, param_value_size, param_value, param_value_size_ret) : CL_INVALID_OPERATION;
}

cl_int clEnqueueNDRangeKernel(cl_command_queue command_queue, cl_kernel kernel, cl_uint work_dim, const size_t* global_work_offset, const size_t* global_work_size, const size_t* local_work_size, cl_uint num_events_in_wait_list, const cl_event* event_wait_list, cl_event* event) {
    using Fn = cl_int (*)(cl_command_queue, cl_kernel, cl_uint, const size_t*, const size_t*, const size_t*, cl_uint, const cl_event*, cl_event*);
    static Fn fn = resolve_sym<Fn>("clEnqueueNDRangeKernel");
    return fn ? fn(command_queue, kernel, work_dim, global_work_offset, global_work_size, local_work_size, num_events_in_wait_list, event_wait_list, event) : CL_INVALID_OPERATION;
}

cl_int clEnqueueReadBuffer(cl_command_queue command_queue, cl_mem buffer, cl_bool blocking_read, size_t offset, size_t size, void* ptr, cl_uint num_events_in_wait_list, const cl_event* event_wait_list, cl_event* event) {
    using Fn = cl_int (*)(cl_command_queue, cl_mem, cl_bool, size_t, size_t, void*, cl_uint, const cl_event*, cl_event*);
    static Fn fn = resolve_sym<Fn>("clEnqueueReadBuffer");
    return fn ? fn(command_queue, buffer, blocking_read, offset, size, ptr, num_events_in_wait_list, event_wait_list, event) : CL_INVALID_OPERATION;
}

cl_int clEnqueueWriteBuffer(cl_command_queue command_queue, cl_mem buffer, cl_bool blocking_write, size_t offset, size_t size, const void* ptr, cl_uint num_events_in_wait_list, const cl_event* event_wait_list, cl_event* event) {
    using Fn = cl_int (*)(cl_command_queue, cl_mem, cl_bool, size_t, size_t, const void*, cl_uint, const cl_event*, cl_event*);
    static Fn fn = resolve_sym<Fn>("clEnqueueWriteBuffer");
    return fn ? fn(command_queue, buffer, blocking_write, offset, size, ptr, num_events_in_wait_list, event_wait_list, event) : CL_INVALID_OPERATION;
}

cl_int clEnqueueCopyBuffer(cl_command_queue command_queue, cl_mem src_buffer, cl_mem dst_buffer, size_t src_offset, size_t dst_offset, size_t size, cl_uint num_events_in_wait_list, const cl_event* event_wait_list, cl_event* event) {
    using Fn = cl_int (*)(cl_command_queue, cl_mem, cl_mem, size_t, size_t, size_t, cl_uint, const cl_event*, cl_event*);
    static Fn fn = resolve_sym<Fn>("clEnqueueCopyBuffer");
    return fn ? fn(command_queue, src_buffer, dst_buffer, src_offset, dst_offset, size, num_events_in_wait_list, event_wait_list, event) : CL_INVALID_OPERATION;
}

cl_int clEnqueueFillBuffer(cl_command_queue command_queue, cl_mem buffer, const void* pattern, size_t pattern_size, size_t offset, size_t size, cl_uint num_events_in_wait_list, const cl_event* event_wait_list, cl_event* event) {
    using Fn = cl_int (*)(cl_command_queue, cl_mem, const void*, size_t, size_t, size_t, cl_uint, const cl_event*, cl_event*);
    static Fn fn = resolve_sym<Fn>("clEnqueueFillBuffer");
    return fn ? fn(command_queue, buffer, pattern, pattern_size, offset, size, num_events_in_wait_list, event_wait_list, event) : CL_INVALID_OPERATION;
}

void* clEnqueueMapBuffer(cl_command_queue command_queue, cl_mem buffer, cl_bool blocking_map, cl_map_flags map_flags, size_t offset, size_t size, cl_uint num_events_in_wait_list, const cl_event* event_wait_list, cl_event* event, cl_int* errcode_ret) {
    using Fn = void* (*)(cl_command_queue, cl_mem, cl_bool, cl_map_flags, size_t, size_t, cl_uint, const cl_event*, cl_event*, cl_int*);
    static Fn fn = resolve_sym<Fn>("clEnqueueMapBuffer");
    if (!fn) {
        if (errcode_ret) *errcode_ret = CL_INVALID_OPERATION;
        return nullptr;
    }
    return fn(command_queue, buffer, blocking_map, map_flags, offset, size, num_events_in_wait_list, event_wait_list, event, errcode_ret);
}

cl_int clEnqueueUnmapMemObject(cl_command_queue command_queue, cl_mem memobj, void* mapped_ptr, cl_uint num_events_in_wait_list, const cl_event* event_wait_list, cl_event* event) {
    using Fn = cl_int (*)(cl_command_queue, cl_mem, void*, cl_uint, const cl_event*, cl_event*);
    static Fn fn = resolve_sym<Fn>("clEnqueueUnmapMemObject");
    return fn ? fn(command_queue, memobj, mapped_ptr, num_events_in_wait_list, event_wait_list, event) : CL_INVALID_OPERATION;
}

cl_int clEnqueueBarrierWithWaitList(cl_command_queue command_queue, cl_uint num_events_in_wait_list, const cl_event* event_wait_list, cl_event* event) {
    using Fn = cl_int (*)(cl_command_queue, cl_uint, const cl_event*, cl_event*);
    static Fn fn = resolve_sym<Fn>("clEnqueueBarrierWithWaitList");
    return fn ? fn(command_queue, num_events_in_wait_list, event_wait_list, event) : CL_INVALID_OPERATION;
}

cl_int clEnqueueMarkerWithWaitList(cl_command_queue command_queue, cl_uint num_events_in_wait_list, const cl_event* event_wait_list, cl_event* event) {
    using Fn = cl_int (*)(cl_command_queue, cl_uint, const cl_event*, cl_event*);
    static Fn fn = resolve_sym<Fn>("clEnqueueMarkerWithWaitList");
    return fn ? fn(command_queue, num_events_in_wait_list, event_wait_list, event) : CL_INVALID_OPERATION;
}

cl_int clFlush(cl_command_queue command_queue) {
    using Fn = cl_int (*)(cl_command_queue);
    static Fn fn = resolve_sym<Fn>("clFlush");
    return fn ? fn(command_queue) : CL_INVALID_OPERATION;
}

cl_int clFinish(cl_command_queue command_queue) {
    using Fn = cl_int (*)(cl_command_queue);
    static Fn fn = resolve_sym<Fn>("clFinish");
    return fn ? fn(command_queue) : CL_INVALID_OPERATION;
}

cl_int clWaitForEvents(cl_uint num_events, const cl_event* event_list) {
    using Fn = cl_int (*)(cl_uint, const cl_event*);
    static Fn fn = resolve_sym<Fn>("clWaitForEvents");
    return fn ? fn(num_events, event_list) : CL_INVALID_OPERATION;
}

cl_int clReleaseEvent(cl_event event) {
    using Fn = cl_int (*)(cl_event);
    static Fn fn = resolve_sym<Fn>("clReleaseEvent");
    return fn ? fn(event) : CL_INVALID_OPERATION;
}

cl_int clReleaseKernel(cl_kernel kernel) {
    using Fn = cl_int (*)(cl_kernel);
    static Fn fn = resolve_sym<Fn>("clReleaseKernel");
    return fn ? fn(kernel) : CL_INVALID_OPERATION;
}

cl_int clReleaseMemObject(cl_mem memobj) {
    using Fn = cl_int (*)(cl_mem);
    static Fn fn = resolve_sym<Fn>("clReleaseMemObject");
    return fn ? fn(memobj) : CL_INVALID_OPERATION;
}

cl_int clReleaseProgram(cl_program program) {
    using Fn = cl_int (*)(cl_program);
    static Fn fn = resolve_sym<Fn>("clReleaseProgram");
    return fn ? fn(program) : CL_INVALID_OPERATION;
}

} // extern "C"
