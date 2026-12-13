// A real v8::PageAllocator that puts V8's pages where sarko wants them (the tab's arena
// slot, or the process's pinned world region). All decisions and all state live on the
// Rust side (src/pages.rs); this class is only the C++ vtable V8 calls through.
//
// Compiled with MSVC against the headers of the prebuilt rusty_v8 (clang-cl, MSVC ABI).
// v8::PageAllocator has no standard-library types in the methods we implement, so the
// libc++ (rusty_v8) vs MSVC STL difference does not matter here.
#include "v8-platform.h"
#include "cppgc/platform.h"

namespace v8::internal {
// src/utils/allocation.h (V8_EXPORT_PRIVATE). The only way to replace the page allocator
// of the prebuilt V8 without subclassing DefaultPlatform, which would need libc++ ABI.
v8::PageAllocator* SetPlatformPageAllocatorForTesting(v8::PageAllocator* allocator);
}  // namespace v8::internal

extern "C" {
void* sarko_pages_allocate(void* hint, size_t length, size_t alignment, int permission);
bool sarko_pages_free(void* address, size_t length);
bool sarko_pages_release(void* address, size_t length, size_t new_length);
bool sarko_pages_set_permissions(void* address, size_t length, int permission);
bool sarko_pages_decommit(void* address, size_t length);
}

namespace {

class ArenaPageAllocator final : public v8::PageAllocator {
 public:
  size_t AllocatePageSize() override { return 64 * 1024; }
  size_t CommitPageSize() override { return 4096; }
  void SetRandomMmapSeed(int64_t) override {}
  // Placement is decided by sarko, not by address-space randomisation.
  void* GetRandomMmapAddr() override { return nullptr; }

  void* AllocatePages(void* hint, size_t length, size_t alignment,
                      Permission permission) override {
    return sarko_pages_allocate(hint, length, alignment, permission);
  }
  bool FreePages(void* address, size_t length) override {
    return sarko_pages_free(address, length);
  }
  bool ReleasePages(void* address, size_t length, size_t new_length) override {
    return sarko_pages_release(address, length, new_length);
  }
  bool SetPermissions(void* address, size_t length,
                      Permission permission) override {
    return sarko_pages_set_permissions(address, length, permission);
  }
  bool RecommitPages(void* address, size_t length,
                     Permission permission) override {
    return sarko_pages_set_permissions(address, length, permission);
  }
  // Windows V8 does not promise zeroed pages after a discard; keeping them is allowed.
  bool DiscardSystemPages(void*, size_t) override { return true; }
  bool DecommitPages(void* address, size_t length) override {
    return sarko_pages_decommit(address, length);
  }
};

// Stateless, in the exe's .data: its address and vtable are the same in every process
// running this binary, so V8 statics that point at it stay valid after a revive.
ArenaPageAllocator g_allocator;

}  // namespace

// Call after v8::V8::InitializePlatform and before v8::V8::Initialize. Both V8's platform
// page allocator and the cppgc process allocator (which reserves the Oilpan cage) then go
// through sarko; V8::Initialize sees cppgc as initialised and skips its own call.
extern "C" void sarko_install_page_allocator() {
  v8::internal::SetPlatformPageAllocatorForTesting(&g_allocator);
  cppgc::InitializeProcess(&g_allocator);
}
