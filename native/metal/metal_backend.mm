#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <node_api.h>

#include <chrono>
#include <cstdint>
#include <cstring>
#include <mutex>
#include <string>
#include <unordered_map>
#include <vector>

namespace {

struct MetalState {
  id<MTLDevice> device = nil;
  id<MTLCommandQueue> queue = nil;
  std::mutex mu;
  uint32_t nextBufId = 1;
  std::unordered_map<uint32_t, id<MTLBuffer>> buffers;
  std::vector<id<MTLComputePipelineState>> pipelines;
};

MetalState& state() {
  static MetalState s;
  return s;
}

bool ensureDevice(napi_env env) {
  auto& s = state();
  if (s.device != nil) return true;
  @autoreleasepool {
    s.device = MTLCreateSystemDefaultDevice();
    if (s.device == nil) {
      napi_throw_error(env, "ERR_METAL_UNAVAILABLE", "No Metal GPU device available");
      return false;
    }
    s.queue = [s.device newCommandQueue];
    if (s.queue == nil) {
      s.device = nil;
      napi_throw_error(env, "ERR_METAL_QUEUE", "Failed to create Metal command queue");
      return false;
    }
  }
  return true;
}

struct SharedBufFinalizerHint {
  uint32_t id;
};

void finalizeSharedBuffer(napi_env /*env*/, void* /*data*/, void* hint) {
  auto* h = static_cast<SharedBufFinalizerHint*>(hint);
  if (!h) return;
  auto& s = state();
  {
    std::lock_guard<std::mutex> lock(s.mu);
    auto it = s.buffers.find(h->id);
    if (it != s.buffers.end()) {
      s.buffers.erase(it);
    }
  }
  delete h;
}

napi_value deviceInfo(napi_env env, napi_callback_info /*info*/) {
  if (!ensureDevice(env)) return nullptr;
  auto& s = state();
  napi_value obj = nullptr;
  napi_create_object(env, &obj);
  @autoreleasepool {
    const char* name = [[s.device name] UTF8String];
    napi_value vName, vUnified, vMaxTg, vWorkingSet, vMaxBuf;
    napi_create_string_utf8(env, name ? name : "unknown", NAPI_AUTO_LENGTH, &vName);
    napi_get_boolean(env, [s.device hasUnifiedMemory], &vUnified);
    napi_create_uint32(env, static_cast<uint32_t>([s.device maxThreadsPerThreadgroup].width), &vMaxTg);
    napi_create_double(env, static_cast<double>([s.device recommendedMaxWorkingSetSize]), &vWorkingSet);
    napi_create_double(env, static_cast<double>([s.device maxBufferLength]), &vMaxBuf);
    napi_set_named_property(env, obj, "name", vName);
    napi_set_named_property(env, obj, "hasUnifiedMemory", vUnified);
    napi_set_named_property(env, obj, "maxThreadsPerThreadgroup", vMaxTg);
    napi_set_named_property(env, obj, "recommendedMaxWorkingSetSize", vWorkingSet);
    napi_set_named_property(env, obj, "maxBufferLength", vMaxBuf);
  }
  return obj;
}

napi_value allocSharedBuffer(napi_env env, napi_callback_info info) {
  if (!ensureDevice(env)) return nullptr;
  size_t argc = 1;
  napi_value argv[1];
  napi_get_cb_info(env, info, &argc, argv, nullptr, nullptr);
  if (argc < 1) {
    napi_throw_type_error(env, nullptr, "allocSharedBuffer(byteLength) requires 1 argument");
    return nullptr;
  }
  double rawLen = 0;
  if (napi_get_value_double(env, argv[0], &rawLen) != napi_ok || rawLen <= 0) {
    napi_throw_range_error(env, nullptr, "byteLength must be a positive number");
    return nullptr;
  }
  size_t byteLength = static_cast<size_t>(rawLen);
  // Align allocation length to 16 bytes for Metal alignment safety
  size_t allocLength = (byteLength + 15) & ~static_cast<size_t>(15);

  auto& s = state();
  id<MTLBuffer> mtlBuf = nil;
  @autoreleasepool {
    mtlBuf = [s.device newBufferWithLength:allocLength options:MTLResourceStorageModeShared];
  }
  if (mtlBuf == nil) {
    napi_throw_error(env, "ERR_METAL_ALLOC", "Failed to allocate MTLBuffer");
    return nullptr;
  }
  void* ptr = [mtlBuf contents];
  std::memset(ptr, 0, allocLength);

  uint32_t id = 0;
  {
    std::lock_guard<std::mutex> lock(s.mu);
    id = s.nextBufId++;
    s.buffers.emplace(id, mtlBuf);
  }

  auto* hint = new SharedBufFinalizerHint{id};
  napi_value ab = nullptr;
  napi_status st = napi_create_external_arraybuffer(env, ptr, byteLength, finalizeSharedBuffer, hint, &ab);
  if (st != napi_ok) {
    finalizeSharedBuffer(env, ptr, hint);
    napi_throw_error(env, "ERR_NAPI_AB", "Failed to create external ArrayBuffer");
    return nullptr;
  }

  napi_value result = nullptr;
  napi_create_object(env, &result);
  napi_value vHandle, vLen;
  napi_create_uint32(env, id, &vHandle);
  napi_create_double(env, static_cast<double>(byteLength), &vLen);
  napi_set_named_property(env, result, "handle", vHandle);
  napi_set_named_property(env, result, "arrayBuffer", ab);
  napi_set_named_property(env, result, "byteLength", vLen);
  return result;
}

napi_value compileKernel(napi_env env, napi_callback_info info) {
  if (!ensureDevice(env)) return nullptr;
  size_t argc = 2;
  napi_value argv[2];
  napi_get_cb_info(env, info, &argc, argv, nullptr, nullptr);
  if (argc < 2) {
    napi_throw_type_error(env, nullptr, "compileKernel(mslSource, fnName) requires 2 arguments");
    return nullptr;
  }

  size_t srcLen = 0, fnLen = 0;
  napi_get_value_string_utf8(env, argv[0], nullptr, 0, &srcLen);
  std::string src(srcLen + 1, '\0');
  napi_get_value_string_utf8(env, argv[0], &src[0], srcLen + 1, &srcLen);
  src.resize(srcLen);

  napi_get_value_string_utf8(env, argv[1], nullptr, 0, &fnLen);
  std::string fn(fnLen + 1, '\0');
  napi_get_value_string_utf8(env, argv[1], &fn[0], fnLen + 1, &fnLen);
  fn.resize(fnLen);

  auto& s = state();
  uint32_t handle = 0;
  @autoreleasepool {
    NSError* err = nil;
    NSString* nsSrc = [NSString stringWithUTF8String:src.c_str()];
    MTLCompileOptions* opts = [[MTLCompileOptions alloc] init];
    if (@available(macOS 15.0, *)) {
      opts.mathMode = MTLMathModeFast;
    } else {
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
      opts.fastMathEnabled = YES;
#pragma clang diagnostic pop
    }
    id<MTLLibrary> lib = [s.device newLibraryWithSource:nsSrc options:opts error:&err];
    if (lib == nil) {
      std::string msg = "MSL compile error: ";
      if (err) msg += [[err localizedDescription] UTF8String];
      napi_throw_error(env, "ERR_METAL_COMPILE", msg.c_str());
      return nullptr;
    }
    NSString* nsFn = [NSString stringWithUTF8String:fn.c_str()];
    id<MTLFunction> func = [lib newFunctionWithName:nsFn];
    if (func == nil) {
      std::string msg = "MSL function not found: " + fn;
      napi_throw_error(env, "ERR_METAL_FN", msg.c_str());
      return nullptr;
    }
    id<MTLComputePipelineState> pso = [s.device newComputePipelineStateWithFunction:func error:&err];
    if (pso == nil) {
      std::string msg = "Pipeline creation error: ";
      if (err) msg += [[err localizedDescription] UTF8String];
      napi_throw_error(env, "ERR_METAL_PSO", msg.c_str());
      return nullptr;
    }
    std::lock_guard<std::mutex> lock(s.mu);
    handle = static_cast<uint32_t>(s.pipelines.size());
    s.pipelines.push_back(pso);
  }

  napi_value ret = nullptr;
  napi_create_uint32(env, handle, &ret);
  return ret;
}

bool extractBufferList(napi_env env, napi_value arrVal, std::vector<id<MTLBuffer>>& out) {
  uint32_t len = 0;
  if (napi_get_array_length(env, arrVal, &len) != napi_ok) {
    napi_throw_type_error(env, nullptr, "buffers must be an array of handles");
    return false;
  }
  out.clear();
  out.reserve(len);
  auto& s = state();
  std::lock_guard<std::mutex> lock(s.mu);
  for (uint32_t i = 0; i < len; i++) {
    napi_value el = nullptr;
    napi_get_element(env, arrVal, i, &el);
    uint32_t id = 0;
    if (napi_get_value_uint32(env, el, &id) != napi_ok) {
      napi_throw_type_error(env, nullptr, "Invalid buffer handle");
      return false;
    }
    auto it = s.buffers.find(id);
    if (it == s.buffers.end()) {
      napi_throw_range_error(env, nullptr, "Unknown or freed buffer handle");
      return false;
    }
    out.push_back(it->second);
  }
  return true;
}

bool extractUniformBytes(napi_env env, napi_value val, const void*& ptr, size_t& len) {
  ptr = nullptr;
  len = 0;
  napi_valuetype t;
  napi_typeof(env, val, &t);
  if (t == napi_null || t == napi_undefined) return true;

  bool isTyped = false;
  napi_is_typedarray(env, val, &isTyped);
  if (isTyped) {
    napi_typedarray_type taType;
    size_t taLen = 0;
    void* data = nullptr;
    napi_value ab = nullptr;
    size_t byteOffset = 0;
    napi_get_typedarray_info(env, val, &taType, &taLen, &data, &ab, &byteOffset);
    size_t elemSize = 1;
    switch (taType) {
      case napi_int16_array: case napi_uint16_array: elemSize = 2; break;
      case napi_int32_array: case napi_uint32_array: case napi_float32_array: elemSize = 4; break;
      case napi_float64_array: case napi_bigint64_array: case napi_biguint64_array: elemSize = 8; break;
      default: elemSize = 1; break;
    }
    ptr = data;
    len = taLen * elemSize;
    return true;
  }
  bool isAb = false;
  napi_is_arraybuffer(env, val, &isAb);
  if (isAb) {
    void* data = nullptr;
    napi_get_arraybuffer_info(env, val, &data, &len);
    ptr = data;
    return true;
  }
  napi_throw_type_error(env, nullptr, "uniforms must be null, TypedArray, or ArrayBuffer");
  return false;
}

napi_value dispatchInternal(napi_env env, napi_callback_info info, bool byThreadgroups) {
  if (!ensureDevice(env)) return nullptr;
  size_t argc = 5;
  napi_value argv[5];
  napi_get_cb_info(env, info, &argc, argv, nullptr, nullptr);
  if (argc < 5) {
    napi_throw_type_error(env, nullptr, "dispatch requires 5 arguments: (pso, buffers, uniforms, countX, tgSizeX)");
    return nullptr;
  }

  uint32_t psoIdx = 0;
  uint32_t countX = 0;
  uint32_t tgSizeX = 0;
  napi_get_value_uint32(env, argv[0], &psoIdx);
  napi_get_value_uint32(env, argv[3], &countX);
  napi_get_value_uint32(env, argv[4], &tgSizeX);

  auto& s = state();
  id<MTLComputePipelineState> pso = nil;
  {
    std::lock_guard<std::mutex> lock(s.mu);
    if (psoIdx >= s.pipelines.size()) {
      napi_throw_range_error(env, nullptr, "Invalid pipeline handle");
      return nullptr;
    }
    pso = s.pipelines[psoIdx];
  }

  std::vector<id<MTLBuffer>> bufs;
  if (!extractBufferList(env, argv[1], bufs)) return nullptr;

  const void* uniformPtr = nullptr;
  size_t uniformLen = 0;
  if (!extractUniformBytes(env, argv[2], uniformPtr, uniformLen)) return nullptr;

  auto wallStart = std::chrono::high_resolution_clock::now();
  double gpuMs = 0.0;

  @autoreleasepool {
    id<MTLCommandBuffer> cmd = [s.queue commandBuffer];
    id<MTLComputeCommandEncoder> enc = [cmd computeCommandEncoder];
    [enc setComputePipelineState:pso];
    for (size_t i = 0; i < bufs.size(); i++) {
      [enc setBuffer:bufs[i] offset:0 atIndex:static_cast<NSUInteger>(i)];
    }
    if (uniformPtr && uniformLen > 0) {
      [enc setBytes:uniformPtr length:uniformLen atIndex:static_cast<NSUInteger>(bufs.size())];
    }
    NSUInteger maxTg = [pso maxTotalThreadsPerThreadgroup];
    NSUInteger effTg = tgSizeX > 0 ? std::min<NSUInteger>(tgSizeX, maxTg) : std::min<NSUInteger>(256, maxTg);

    if (byThreadgroups) {
      MTLSize tgCount = MTLSizeMake(countX, 1, 1);
      MTLSize tgSize = MTLSizeMake(effTg, 1, 1);
      [enc dispatchThreadgroups:tgCount threadsPerThreadgroup:tgSize];
    } else {
      MTLSize gridSize = MTLSizeMake(countX, 1, 1);
      MTLSize tgSize = MTLSizeMake(std::min<NSUInteger>(effTg, countX > 0 ? countX : 1), 1, 1);
      [enc dispatchThreads:gridSize threadsPerThreadgroup:tgSize];
    }

    [enc endEncoding];
    [cmd commit];
    [cmd waitUntilCompleted];

    if ([cmd status] == MTLCommandBufferStatusError) {
      NSError* err = [cmd error];
      std::string msg = "Metal execution error: ";
      if (err) msg += [[err localizedDescription] UTF8String];
      napi_throw_error(env, "ERR_METAL_EXEC", msg.c_str());
      return nullptr;
    }
    double gpuStart = [cmd GPUStartTime];
    double gpuEnd = [cmd GPUEndTime];
    if (gpuEnd >= gpuStart && gpuStart > 0) {
      gpuMs = (gpuEnd - gpuStart) * 1000.0;
    }
  }

  auto wallEnd = std::chrono::high_resolution_clock::now();
  double wallMs = std::chrono::duration<double, std::milli>(wallEnd - wallStart).count();

  napi_value ret = nullptr;
  napi_create_object(env, &ret);
  napi_value vGpu, vWall;
  napi_create_double(env, gpuMs, &vGpu);
  napi_create_double(env, wallMs, &vWall);
  napi_set_named_property(env, ret, "gpuMs", vGpu);
  napi_set_named_property(env, ret, "wallMs", vWall);
  return ret;
}

napi_value dispatch1D(napi_env env, napi_callback_info info) {
  return dispatchInternal(env, info, false);
}

napi_value dispatchThreadgroups(napi_env env, napi_callback_info info) {
  return dispatchInternal(env, info, true);
}

napi_value init(napi_env env, napi_value exports) {
  napi_property_descriptor props[] = {
    {"deviceInfo", nullptr, deviceInfo, nullptr, nullptr, nullptr, napi_default, nullptr},
    {"allocSharedBuffer", nullptr, allocSharedBuffer, nullptr, nullptr, nullptr, napi_default, nullptr},
    {"compileKernel", nullptr, compileKernel, nullptr, nullptr, nullptr, napi_default, nullptr},
    {"dispatch1D", nullptr, dispatch1D, nullptr, nullptr, nullptr, napi_default, nullptr},
    {"dispatchThreadgroups", nullptr, dispatchThreadgroups, nullptr, nullptr, nullptr, napi_default, nullptr},
  };
  napi_define_properties(env, exports, sizeof(props) / sizeof(props[0]), props);
  return exports;
}

}  // namespace

NAPI_MODULE(NODE_GYP_MODULE_NAME, init)
