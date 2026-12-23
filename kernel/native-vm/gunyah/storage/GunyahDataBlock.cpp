// SPDX-License-Identifier: BSD-2-Clause-Patent
//
// GunyahDataBlock: Native-EL1 VirtIO 1.2 MMIO block driver for the writable iOS Data volume
// (/arm-io/data-store, compatible "droidvm,data-store") and the read-only Data seed tar
// (/arm-io/virtio-mmio-N fallback when NativeVirtioBlock declines a non-policy raw tar disk).
//
// Based on OneiOS's OneiOSHostedDisk.cpp (https://github.com/akshaynexus/OneiOS) and UniXNU's
// NativeVirtioBlock.cpp (https://github.com/UniXNU/VirtioMmioBlock, BSD-2-Clause-Patent).
// Unlike OneiOSHostedDisk, registers are mapped directly with mapDeviceMemoryWithIndex() for
// real hardware EL1/EL0 execution under Qualcomm's Gunyah hypervisor (crosvm --virtio-mmio-block).

#include <IOKit/IOBufferMemoryDescriptor.h>
#include <IOKit/IODeviceMemory.h>
#include <IOKit/IOLib.h>
#include <IOKit/IOBSD.h>
#include <IOKit/IOService.h>
#include <IOKit/storage/IOBlockStorageDevice.h>
#include <libkern/c++/OSData.h>
#include <libkern/c++/OSDictionary.h>
#include <libkern/c++/OSIterator.h>
#include <libkern/c++/OSNumber.h>
#include <libkern/c++/OSString.h>
#include <kern/clock.h>
#include <pexpert/pexpert.h>
#include <sys/types.h>
#include <sys/param.h>
#include <string.h>

extern "C" {
int oneios_hosted_volume_uuid(const char *role, char uuid[37]);
int oneios_hosted_disk_device(const char *role, dev_t *device, char *name, size_t size, uint64_t *bytes, char sha256[65]);
int oneios_hosted_data_volume(dev_t *device, char *path, size_t size);
int oneios_hosted_disk_zero(const char *role, uint64_t bytes);
}

namespace {
constexpr unsigned kQueueSize = 8;
constexpr unsigned kTransferSize = 1U << 20;
constexpr unsigned kMaxDisks = 8;
enum : uint32_t { kOpRead = 0, kOpWrite = 1, kOpFlush = 4 };
enum : uint32_t { kFeatureReadOnly = 1U << 5, kFeatureFlush = 1U << 9 };
struct Descriptor { uint64_t address; uint32_t length; uint16_t flags; uint16_t next; };
struct Request { uint32_t operation; uint32_t reserved; uint64_t sector; };
struct Used { uint32_t id; uint32_t length; };
static_assert(sizeof(Descriptor) == 16 && sizeof(Request) == 16 && sizeof(Used) == 8, "VirtIO wire layout");

inline void dmaBarrier() { __asm__ volatile("dmb osh" ::: "memory"); }
const char kApfsVolumeContent[] = "41504653-0000-11AA-AA11-00306543ECAC";
}

class GunyahDataBlock : public IOBlockStorageDevice {
  OSDeclareDefaultStructors(GunyahDataBlock)
  IOMemoryMap *mapping = nullptr;
  IOBufferMemoryDescriptor *queueMemory = nullptr;
  IOBufferMemoryDescriptor *transferMemory = nullptr;
  IOLock *gate = nullptr;
  uintptr_t registers = 0;
  uint64_t queuePhysical = 0;
  uint64_t transferPhysical = 0;
  uint64_t capacity = 0;
  uint16_t availableIndex = 0;
  uint16_t usedIndex = 0;
  bool ownsDevice = false;
  bool online = false;
  bool writable = false;
  bool flushes = false;
  char role[16] = {};

  uint32_t read32(unsigned offset) const {
    uint32_t value;
    __asm__ volatile("ldr %w0, [%1]" : "=r"(value) : "r"(registers + offset) : "memory");
    return value;
  }
  void write32(unsigned offset, uint32_t value) {
    __asm__ volatile("str %w0, [%1]\n\tdsb oshst" :: "r"(value), "r"(registers + offset) : "memory");
  }
  void writeAddress(unsigned offset, uint64_t value) {
    write32(offset, static_cast<uint32_t>(value));
    write32(offset + 4, static_cast<uint32_t>(value >> 32));
  }
  bool reset();
  bool configureQueue();
  IOReturn transfer(uint32_t operation, uint64_t sector, uint32_t bytes);

public:
  static GunyahDataBlock *disks[kMaxDisks];
  static volatile uint32_t diskCount;
  static GunyahDataBlock *withRole(const char *wanted);
  static GunyahDataBlock *ofMedia(IOService *media, unsigned *depth = nullptr);
  uint64_t diskBytes() const { return capacity * 512ULL; }
  IOReturn zero(uint64_t bytes);

  IOService *probe(IOService *provider, SInt32 *score) override;
  bool start(IOService *provider) override;
  void stop(IOService *provider) override;
  void free() override;
  IOReturn doEjectMedia() override { return kIOReturnUnsupported; }
  IOReturn doFormatMedia(UInt64) override { return kIOReturnUnsupported; }
  UInt32 doGetFormatCapacities(UInt64 *, UInt32) const override { return 0; }
  IOReturn doSynchronizeCache() override;
  IOReturn doSynchronize(UInt64, UInt64, IOOptionBits) override { return doSynchronizeCache(); }
  char *getVendorString() override { return const_cast<char *>("OneOS-Gunyah"); }
  char *getProductString() override { return const_cast<char *>(writable ? "VirtIO Data Block" : "VirtIO Seed Block"); }
  char *getRevisionString() override { return const_cast<char *>("1.0"); }
  char *getAdditionalDeviceInfoString() override { return const_cast<char *>("native EL1 virtio-mmio"); }
  IOReturn reportBlockSize(UInt64 *value) override { *value = 512; return kIOReturnSuccess; }
  IOReturn reportEjectability(bool *value) override { *value = false; return kIOReturnSuccess; }
  IOReturn reportMaxValidBlock(UInt64 *value) override { *value = capacity - 1; return kIOReturnSuccess; }
  IOReturn reportMediaState(bool *present, bool *changed) override {
    *present = online;
    if (changed) *changed = false;
    return kIOReturnSuccess;
  }
  IOReturn reportRemovability(bool *value) override { *value = false; return kIOReturnSuccess; }
  IOReturn reportWriteProtection(bool *value) override { *value = !writable; return kIOReturnSuccess; }
  IOReturn getWriteCacheState(bool *value) override { *value = flushes; return kIOReturnSuccess; }
  IOReturn setWriteCacheState(bool) override { return kIOReturnUnsupported; }
  IOReturn doAsyncReadWrite(IOMemoryDescriptor *buffer, UInt64 block, UInt64 count,
                            IOStorageAttributes *attributes, IOStorageCompletion *completion) override;
};

OSDefineMetaClassAndStructors(GunyahDataBlock, IOBlockStorageDevice)
GunyahDataBlock *GunyahDataBlock::disks[kMaxDisks];
volatile uint32_t GunyahDataBlock::diskCount = 0;

static bool isCompatible(IOService *provider, const char *wanted)
{
  OSData *compat = OSDynamicCast(OSData, provider->getProperty("compatible"));
  size_t len = strlen(wanted) + 1;
  return compat && compat->getLength() == len && memcmp(compat->getBytesNoCopy(), wanted, len) == 0;
}

IOService *GunyahDataBlock::probe(IOService *provider, SInt32 *score)
{
  if (!isCompatible(provider, "droidvm,data-store") && !isCompatible(provider, "virtio,mmio")) {
    return nullptr;
  }
  return IOBlockStorageDevice::probe(provider, score);
}

bool GunyahDataBlock::reset()
{
  if (!registers || !ownsDevice) return true;
  online = false;
  write32(0x70, 0);
  uint64_t deadline;
  clock_interval_to_deadline(1000, kMillisecondScale, &deadline);
  while (read32(0x70)) {
    if (mach_absolute_time() >= deadline) return false;
    IODelay(1);
  }
  return true;
}

bool GunyahDataBlock::configureQueue()
{
  if (!reset()) return false;
  write32(0x70, 1);
  write32(0x70, 3);
  write32(0x14, 0);
  uint32_t low = read32(0x10);
  write32(0x14, 1);
  uint32_t high = read32(0x10);
  if (!(high & 1)) return false;
  writable = (low & kFeatureReadOnly) == 0;
  flushes = writable && (low & kFeatureFlush) != 0;
  write32(0x24, 0);
  write32(0x20, flushes ? kFeatureFlush : 0);
  write32(0x24, 1);
  write32(0x20, 1);
  write32(0x70, 11);
  if (!(read32(0x70) & 8)) return false;
  write32(0x30, 0);
  if (read32(0x34) < kQueueSize || read32(0x44)) return false;

  if (!queueMemory) {
    queueMemory = IOBufferMemoryDescriptor::inTaskWithPhysicalMask(
        kernel_task, kIODirectionInOut | kIOMemoryPhysicallyContiguous, 4096, ~UINT64_C(4095));
    if (!queueMemory || queueMemory->prepare() != kIOReturnSuccess) return false;
    IOByteCount segLen = 0;
    queuePhysical = queueMemory->getPhysicalSegment(0, &segLen);
    if (!queuePhysical || segLen < 4096) return false;
  }
  if (!transferMemory) {
    transferMemory = IOBufferMemoryDescriptor::inTaskWithPhysicalMask(
        kernel_task, kIODirectionInOut | kIOMemoryPhysicallyContiguous, kTransferSize, ~UINT64_C(4095));
    if (!transferMemory || transferMemory->prepare() != kIOReturnSuccess) return false;
    IOByteCount segLen = 0;
    transferPhysical = transferMemory->getPhysicalSegment(0, &segLen);
    if (!transferPhysical || segLen < kTransferSize) return false;
  }
  bzero(queueMemory->getBytesNoCopy(), 4096);
  availableIndex = 0;
  usedIndex = 0;
  write32(0x38, kQueueSize);
  writeAddress(0x80, queuePhysical);
  writeAddress(0x90, queuePhysical + 128);
  writeAddress(0xa0, queuePhysical + 256);
  write32(0x44, 1);

  bool stable = false;
  for (unsigned attempt = 0; attempt < 8; ++attempt) {
    uint32_t generation = read32(0xfc);
    uint64_t capLow = read32(0x100);
    uint64_t capHigh = read32(0x104);
    if (generation == read32(0xfc)) {
      capacity = capLow | (capHigh << 32);
      stable = true;
      break;
    }
  }
  if (!stable || !capacity || capacity > UINT64_MAX / 512) return false;
  write32(0x70, 15);
  online = (read32(0x70) & 15) == 15;
  return online;
}

IOReturn GunyahDataBlock::transfer(uint32_t operation, uint64_t sector, uint32_t bytes)
{
  if (!online) return kIOReturnNotReady;
  if (operation != kOpFlush && (!bytes || bytes > kTransferSize || (bytes & 511) || sector >= capacity ||
      bytes / 512 > capacity - sector)) return kIOReturnBadArgument;

  auto *queue = static_cast<unsigned char *>(queueMemory->getBytesNoCopy());
  auto *descriptors = reinterpret_cast<Descriptor *>(queue);
  auto *request = reinterpret_cast<Request *>(queue + 512);
  volatile uint8_t *status = queue + 528;
  *request = {operation, 0, operation == kOpFlush ? 0 : sector};
  *status = 0xff;

  if (operation == kOpFlush) {
    descriptors[0] = {queuePhysical + 512, sizeof(Request), 1, 1};
    descriptors[1] = {queuePhysical + 528, 1, 2, 0};
  } else {
    descriptors[0] = {queuePhysical + 512, sizeof(Request), 1, 1};
    descriptors[1] = {transferPhysical, bytes, static_cast<uint16_t>(operation == kOpRead ? 3 : 1), 2};
    descriptors[2] = {queuePhysical + 528, 1, 2, 0};
  }
  auto *available = reinterpret_cast<volatile uint16_t *>(queue + 128);
  available[2 + availableIndex % kQueueSize] = 0;
  dmaBarrier();
  ++availableIndex;
  available[1] = availableIndex;
  dmaBarrier();
  write32(0x50, 0);

  auto *used = reinterpret_cast<volatile uint16_t *>(queue + 256);
  uint64_t spinUntil, deadline;
  clock_interval_to_deadline(1, kMillisecondScale, &spinUntil);
  clock_interval_to_deadline(operation == kOpFlush ? 60000 : 15000, kMillisecondScale, &deadline);
  while (used[1] == usedIndex) {
    uint64_t now = mach_absolute_time();
    if (now >= deadline) {
      reset();
      return kIOReturnTimeout;
    }
    dmaBarrier();
    if (now < spinUntil) IODelay(10);
    else IOSleep(1);
  }
  dmaBarrier();
  auto *element = reinterpret_cast<volatile Used *>(queue + 260) + usedIndex % kQueueSize;
  bool valid = used[1] == static_cast<uint16_t>(usedIndex + 1) && element->id == 0 && *status == 0 &&
               (operation != kOpRead || element->length >= bytes + 1);
  ++usedIndex;
  uint32_t interrupts = read32(0x60) & 3;
  if (interrupts) write32(0x64, interrupts);
  return valid ? kIOReturnSuccess : kIOReturnIOError;
}

static void waitForIOBSDMatched()
{
  static volatile uint32_t matched = 0;
  if (__atomic_load_n(&matched, __ATOMIC_ACQUIRE)) return;
  if (!gIOResourcesKey || !gIOResourceMatchedKey || !gIOBSDKey) return;
  OSDictionary *matching = IOService::serviceMatching(gIOResourcesKey);
  if (!matching) return;
  matching->setObject(gIOResourceMatchedKey, gIOBSDKey);
  if (IOService *resources = IOService::waitForMatchingService(matching, 30ULL * kSecondScale)) {
    OSSafeReleaseNULL(resources);
    __atomic_store_n(&matched, 1, __ATOMIC_RELEASE);
  }
  matching->release();
}

bool GunyahDataBlock::start(IOService *provider)
{
  if (!IOBlockStorageDevice::start(provider) || provider->getResources() != kIOReturnSuccess) return false;
  const bool isDataStore = isCompatible(provider, "droidvm,data-store");
  mapping = provider->mapDeviceMemoryWithIndex(0, kIOMapAnywhere | kIOMapInhibitCache);
  if (!mapping || mapping->getLength() < 0x108) return false;
  registers = static_cast<uintptr_t>(mapping->getVirtualAddress());
  if (read32(0x00) != 0x74726976 || read32(0x04) != 2 || read32(0x08) != 2) return false;
  ownsDevice = true;
  gate = IOLockAlloc();
  if (!gate || !configureQueue()) return false;

  if (isDataStore) {
    if (!writable) {
      printf("GunyahDataBlock: %s is read-only; refusing as Data store\n", provider->getName());
      reset();
      return false;
    }
    strlcpy(role, "data", sizeof(role));
  } else {
    if (writable) {
      reset();
      return false;
    }
    IOLockLock(gate);
    IOReturn first = transfer(kOpRead, 0, 512);
    IOLockUnlock(gate);
    if (first != kIOReturnSuccess) {
      reset();
      return false;
    }
    const auto *sec = static_cast<const uint8_t *>(transferMemory->getBytesNoCopy());
    const bool isApfs = memcmp(sec + 32, "NXSB", 4) == 0;
    const bool isTar = (memcmp(sec + 257, "ustar", 5) == 0) || sec[156] == 'x' || sec[156] == 'g' || sec[156] == '5';
    if (isApfs || !isTar) {
      reset();
      return false;
    }
    strlcpy(role, "seed", sizeof(role));
  }

  unsigned slot = __atomic_fetch_add(&diskCount, 1, __ATOMIC_RELAXED);
  if (slot < kMaxDisks) disks[slot] = this;
  setProperty("oneios,role", role);
  printf("GunyahDataBlock: %s: %llu MiB, role %s (%s)\n",
         provider->getName(), capacity >> 11, role, writable ? "writable" : "read-only");
  waitForIOBSDMatched();
  registerService();
  return true;
}

IOReturn GunyahDataBlock::doAsyncReadWrite(IOMemoryDescriptor *buffer, UInt64 block, UInt64 count,
                                           IOStorageAttributes *, IOStorageCompletion *completion)
{
  if (!buffer || !completion || !completion->action || !count || block >= capacity ||
      count > capacity - block || count > UINT64_MAX / 512 || buffer->getLength() < count * 512)
    return kIOReturnBadArgument;
  const bool reading = buffer->getDirection() == kIODirectionIn;
  if (!reading && buffer->getDirection() != kIODirectionOut) return kIOReturnBadArgument;
  if (!reading && !writable) return kIOReturnNotWritable;
  uint64_t actual = 0;
  IOReturn result = kIOReturnNotReady;
  IOLockLock(gate);
  while (online && actual < count * 512) {
    uint32_t bytes = static_cast<uint32_t>(count * 512 - actual > kTransferSize ? kTransferSize : count * 512 - actual);
    if (!reading && buffer->readBytes(actual, transferMemory->getBytesNoCopy(), bytes) != bytes) {
      result = kIOReturnIOError;
      break;
    }
    result = transfer(reading ? kOpRead : kOpWrite, block + actual / 512, bytes);
    if (result) break;
    if (reading && buffer->writeBytes(actual, transferMemory->getBytesNoCopy(), bytes) != bytes) {
      result = kIOReturnIOError;
      break;
    }
    actual += bytes;
  }
  IOLockUnlock(gate);
  completion->action(completion->target, completion->parameter, result, actual);
  return kIOReturnSuccess;
}

IOReturn GunyahDataBlock::doSynchronizeCache()
{
  if (!online) return kIOReturnNotReady;
  if (!writable || !flushes) return kIOReturnSuccess;
  IOLockLock(gate);
  IOReturn result = transfer(kOpFlush, 0, 0);
  IOLockUnlock(gate);
  return result;
}

IOReturn GunyahDataBlock::zero(uint64_t bytes)
{
  if (!writable) return kIOReturnNotWritable;
  if (bytes > capacity * 512) bytes = capacity * 512;
  bytes &= ~UINT64_C(511);
  IOReturn result = kIOReturnSuccess;
  IOLockLock(gate);
  bzero(transferMemory->getBytesNoCopy(), kTransferSize);
  for (uint64_t at = 0; at < bytes && !result;) {
    uint32_t part = static_cast<uint32_t>(bytes - at > kTransferSize ? kTransferSize : bytes - at);
    result = transfer(kOpWrite, at / 512, part);
    at += part;
  }
  if (!result && flushes) result = transfer(kOpFlush, 0, 0);
  IOLockUnlock(gate);
  return result;
}

void GunyahDataBlock::stop(IOService *provider)
{
  reset();
  IOBlockStorageDevice::stop(provider);
}

void GunyahDataBlock::free()
{
  reset();
  for (unsigned i = 0; i < kMaxDisks; ++i) if (disks[i] == this) disks[i] = nullptr;
  if (queueMemory) { queueMemory->release(); queueMemory = nullptr; }
  if (transferMemory) { transferMemory->release(); transferMemory = nullptr; }
  if (mapping) { mapping->release(); mapping = nullptr; }
  if (gate) { IOLockFree(gate); gate = nullptr; }
  IOBlockStorageDevice::free();
}

GunyahDataBlock *GunyahDataBlock::withRole(const char *wanted)
{
  if (!wanted) return nullptr;
  for (unsigned i = 0; i < kMaxDisks; ++i) {
    if (disks[i] && strcmp(disks[i]->role, wanted) == 0) return disks[i];
  }
  return nullptr;
}

GunyahDataBlock *GunyahDataBlock::ofMedia(IOService *media, unsigned *depth)
{
  unsigned level = 0;
  for (IOService *provider = media; provider && level < 64; provider = provider->getProvider(), ++level) {
    if (GunyahDataBlock *disk = OSDynamicCast(GunyahDataBlock, provider)) {
      if (depth) *depth = level;
      return disk;
    }
  }
  return nullptr;
}

static OSIterator *allMedia()
{
  OSDictionary *matching = IOService::serviceMatching("IOMedia");
  if (!matching) return nullptr;
  OSIterator *iterator = IOService::getMatchingServices(matching);
  matching->release();
  return iterator;
}

static bool mediaDevice(IOService *media, dev_t *device, char *name, size_t size)
{
  OSNumber *major = OSDynamicCast(OSNumber, media->getProperty(kIOBSDMajorKey));
  OSNumber *minor = OSDynamicCast(OSNumber, media->getProperty(kIOBSDMinorKey));
  OSString *bsdName = OSDynamicCast(OSString, media->getProperty(kIOBSDNameKey));
  if (!major || !minor || !bsdName || !bsdName->getLength()) return false;
  *device = makedev(major->unsigned32BitValue(), minor->unsigned32BitValue());
  strlcpy(name, bsdName->getCStringNoCopy(), size);
  return true;
}

extern "C" int oneios_hosted_volume_uuid(const char *role, char uuid[37])
{
  if (!role || !uuid) return 0;
  if (strcmp(role, "app") == 0) {
    char arg[64] = {};
    if (PE_parse_boot_argn("oneios-app-uuid", arg, sizeof(arg)) && strlen(arg) == 36) {
      strlcpy(uuid, arg, 37);
      return 1;
    }
    strlcpy(uuid, "27C33F9D-750F-4413-8E83-25E83EA25A6F", 37);
    return 1;
  }
  return 0;
}

extern "C" int oneios_hosted_disk_device(const char *role, dev_t *device, char *name, size_t size, uint64_t *bytes, char sha256[65])
{
  GunyahDataBlock *disk = GunyahDataBlock::withRole(role);
  if (!disk || !device || !name) return 0;
  OSIterator *iterator = allMedia();
  if (!iterator) return 0;
  int found = 0;
  unsigned best = ~0U;
  while (OSObject *object = iterator->getNextObject()) {
    IOService *media = OSDynamicCast(IOService, object);
    unsigned depth = 0;
    dev_t candidate = NODEV;
    char candidateName[32];
    if (!media || GunyahDataBlock::ofMedia(media, &depth) != disk || depth >= best ||
        !mediaDevice(media, &candidate, candidateName, sizeof(candidateName))) continue;
    best = depth;
    *device = candidate;
    strlcpy(name, candidateName, size);
    found = 1;
  }
  iterator->release();
  if (found && bytes) {
    uint64_t seedBytes = disk->diskBytes();
    if (strcmp(role, "seed") == 0) {
      uint64_t argBytes = 0;
      if (PE_parse_boot_argn("oneios-seed-bytes", &argBytes, sizeof(argBytes)) && argBytes > 0 && argBytes <= seedBytes) {
        seedBytes = argBytes;
      }
    }
    *bytes = seedBytes;
  }
  if (found && sha256) {
    sha256[0] = 0;
    if (strcmp(role, "seed") == 0) {
      char argHash[80] = {};
      if (PE_parse_boot_argn("oneios-seed-sha256", argHash, sizeof(argHash)) && strlen(argHash) == 64) {
        strlcpy(sha256, argHash, 65);
      }
    }
  }
  return found;
}

extern "C" int oneios_hosted_data_volume(dev_t *device, char *path, size_t size)
{
  GunyahDataBlock *disk = GunyahDataBlock::withRole("data");
  if (!disk || !device || !path || size < 16) return 0;
  OSIterator *iterator = allMedia();
  if (!iterator) return 0;
  int found = 0;
  char best[32] = {};
  while (OSObject *object = iterator->getNextObject()) {
    IOService *media = OSDynamicCast(IOService, object);
    OSString *content = media ? OSDynamicCast(OSString, media->getProperty("Content")) : nullptr;
    dev_t candidate = NODEV;
    char name[32];
    if (!content || strcmp(content->getCStringNoCopy(), kApfsVolumeContent) != 0 ||
        GunyahDataBlock::ofMedia(media) != disk || !mediaDevice(media, &candidate, name, sizeof(name))) continue;
    if (found && (strlen(name) > strlen(best) || (strlen(name) == strlen(best) && strcmp(name, best) >= 0))) continue;
    strlcpy(best, name, sizeof(best));
    *device = candidate;
    found = 1;
  }
  iterator->release();
  if (found) snprintf(path, size, "/dev/%s", best);
  return found;
}

extern "C" int oneios_hosted_disk_zero(const char *role, uint64_t bytes)
{
  GunyahDataBlock *disk = GunyahDataBlock::withRole(role);
  return disk && disk->zero(bytes) == kIOReturnSuccess;
}

extern "C" __attribute__((weak)) void hosted_gpu_text_flush(uint64_t) {}
extern "C" __attribute__((weak)) uint64_t hosted_processors_idle_mach(uint32_t *count)
{
  if (count) *count = 0;
  return 0;
}
extern "C" __attribute__((weak)) void oneios_disk_report(uint32_t) {}
