// SPDX-License-Identifier: MIT
// Run the driver's actual private-memory setup against a fallible BO allocator.
// See docs/port-handoff/turnip-scratch.md for the two source extracts.
#include <algorithm>
#include <cassert>
#include <cstdint>
#include <cstring>

enum VkResult { VK_SUCCESS, VK_ERROR_OUT_OF_DEVICE_MEMORY, VK_PIPELINE_COMPILE_REQUIRED };
constexpr int TU_BO_ALLOC_INTERNAL_RESOURCE = 1;
constexpr unsigned VK_PIPELINE_CREATE_2_FAIL_ON_PIPELINE_COMPILE_REQUIRED_BIT_KHR = 1;

struct tu_bo {
   uint64_t iova;
   unsigned refcnt;
};
struct tu_pvtmem_bo {
   bool mtx;
   tu_bo *bo;
   uint32_t per_fiber_size, per_sp_size;
};
struct tu_pvtmem_config {
   uint64_t iova;
   uint32_t per_fiber_size, per_sp_size;
   bool per_wave;
};
struct tu_shader {
   tu_bo *pvtmem_bo;
   unsigned base;
};
struct gpu_info {
   uint32_t fibers_per_sp, num_sp_cores;
   bool double_wave;
};
struct physical { gpu_info *info; };
struct tu_device {
   physical *physical_device;
   tu_pvtmem_bo fiber_pvtmem_bo, wave_pvtmem_bo;
   tu_bo buffers[12];
   unsigned made, live, vk;
   bool fail;
   uint64_t bytes;
};

#define FD_QUIRK(info, key) ((info)->double_wave)
#define MIN2(a, b) std::min((a), (b))
static void mtx_lock(bool *locked) { assert(!*locked); *locked = true; }
static void mtx_unlock(bool *locked) { assert(*locked); *locked = false; }
[[maybe_unused]] static unsigned p_atomic_read(unsigned *n) { return *n; }
static uint32_t align(uint32_t x, uint32_t a) { return (x + a - 1) & ~(a - 1); }
[[maybe_unused]] static uint64_t align64(uint64_t x, uint64_t a) { return (x + a - 1) & ~(a - 1); }
static uint32_t util_next_power_of_two(uint32_t x) {
   return x <= 1 ? 1 : 1u << (32 - __builtin_clz(x - 1));
}
static void tu_bo_finish(tu_device *dev, tu_bo *bo) {
   assert(bo && bo->refcnt);
   if (!--bo->refcnt)
      --dev->live;
}
static tu_bo *tu_bo_get_ref(tu_bo *bo) {
   assert(bo && bo->refcnt);
   ++bo->refcnt;
   return bo;
}
static VkResult tu_bo_init_new(tu_device *dev, void *, tu_bo **out, uint64_t bytes, int, const char *) {
   if (dev->fail)
      return VK_ERROR_OUT_OF_DEVICE_MEMORY;
   assert(dev->made < 12);
   *out = &dev->buffers[dev->made++];
   **out = { dev->made * 4096u, 1 };
   ++dev->live;
   dev->bytes = bytes;
   return VK_SUCCESS;
}

static VkResult
#include "tu_setup_pvtmem.inc"

[[maybe_unused]] static void vk_pipeline_cache_object_unref(unsigned *, unsigned *refs) {
   assert(*refs > 1);
   --*refs;
}

static VkResult probe(tu_device *dev, bool cache_hit, unsigned flags) {
   struct { tu_device *device; unsigned create_flags; } b{dev, flags};
   auto *builder = &b;
   tu_shader vs{nullptr, 2}, fs{nullptr, 3};
   [[maybe_unused]] tu_shader *shaders[] = {&vs, nullptr, &fs};
   auto attempt = [&]() -> VkResult {
#include "tu_cache_probe.inc"
         return VK_SUCCESS; // A regular compile accepts the acquired references.
      }
      return VK_SUCCESS; // A cache hit transfers them to the pipeline.
   };
   VkResult result = attempt();
   bool refused = result == VK_PIPELINE_COMPILE_REQUIRED;
   assert(vs.base == (refused ? 1u : 2u) && fs.base == (refused ? 2u : 3u));
   return result;
}

int main(int argc, char **) {
   gpu_info info{4096, 6, false};
   physical gpu{&info};
   tu_device dev{};
   dev.physical_device = &gpu;
   assert(probe(&dev, true, 1) == VK_SUCCESS);
   assert(probe(&dev, false, 0) == VK_SUCCESS);
   if (argc > 1)
      return probe(&dev, false, 1) == VK_PIPELINE_COMPILE_REQUIRED ? 0 : 1;

   tu_shader a{}, b{};
   tu_pvtmem_config config{};
   auto &slot = dev.fiber_pvtmem_bo;
   auto setup = [&](tu_shader &s, uint32_t bytes, bool wave = false) {
      assert(!s.pvtmem_bo);
      VkResult result = tu_setup_pvtmem(&dev, &s, &config, bytes, wave);
      assert(!slot.mtx && !dev.wave_pvtmem_bo.mtx);
      if (result == VK_SUCCESS && bytes) {
         assert(config.per_fiber_size >= bytes && config.iova == s.pvtmem_bo->iova);
         assert(config.per_wave == wave);
         return true;
      }
      assert(!s.pvtmem_bo);
      return result == VK_SUCCESS;
   };
   auto release = [&](tu_shader &s) {
      tu_bo_finish(&dev, s.pvtmem_bo);
      s.pvtmem_bo = nullptr;
   };

   assert(setup(a, 0) && !dev.made && !config.iova);
   dev.fail = true;
   assert(!setup(a, 1536) && !slot.bo && !slot.per_fiber_size && !slot.per_sp_size);
   dev.fail = false;
   assert(setup(a, 1536) && config.per_fiber_size == 2048);
   dev.fail = true;
   assert(!setup(b, 17000) && slot.bo == a.pvtmem_bo && slot.per_fiber_size == 2048);
   assert(setup(b, 1024) && b.pvtmem_bo == a.pvtmem_bo);
   release(b);
   dev.fail = false;
   assert(setup(b, 17000) && config.per_fiber_size == 17408);
   assert(dev.live == 2 && dev.bytes == 17408ull * 4096 * 6);
   release(a);
   assert(dev.live == 1);
   assert(setup(a, 18000) && config.per_fiber_size == 32768);
   release(a);
   release(b);
   dev.fail = true;
   assert(!setup(a, 65536) && !dev.live && !slot.bo && !slot.per_fiber_size && !slot.per_sp_size);
   dev.fail = false;
   assert(setup(a, 65536) && dev.live == 1);
   assert(!setup(b, 256 * 512) && slot.bo == a.pvtmem_bo);
   info.double_wave = true;
   assert(setup(b, 100 * 1024, true) && dev.bytes == 100ull * 1024 * 4096 * 2 * 6);
   assert(slot.bo != b.pvtmem_bo && dev.live == 2);
   release(b);
   info.fibers_per_sp = 8192;
   assert(!setup(b, 110 * 1024, true) && dev.live == 2);
   release(a);
   tu_bo_finish(&dev, slot.bo);
   tu_bo_finish(&dev, dev.wave_pvtmem_bo.bo);
   assert(!dev.live);
   assert(probe(&dev, false, 1) == VK_PIPELINE_COMPILE_REQUIRED);
}
