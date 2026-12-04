// OneiOS: the switches of the bridge on metal2vulkan-rt (userland/metal/rt, docs/switches.md), read once as the plug-in
// loads, before any device is made. Appended to the staged NativeAdrenoMetalPlugin.mm by userland/metal/build.sh `stage`
// with METAL_RUNTIME=rt only (the 624bab3 build has none of these).
//   boot-args-add=oneios-dont-care=1      Metal's DontCare stores as DONT_CARE (rt 0005 on, an A/B of the speed only: it
//                                         loses the draws before a split pass's split; the bridge reads
//                                         METAL2VULKAN_DONT_CARE_STORES=1). Without it they store, the default.
//   boot-args-add=oneios-queue-priority=0 no global queue priority (rt 0006 off; the plug-in's variable is
//                                         METAL2VULKAN_QUEUE_PRIORITY=default, which the bridge takes as none)
//   boot-args-add=oneios-sysmem=1         force Turnip system-memory rendering (TU_DEBUG=sysmem,nocb) as an A/B;
//                                         the default on 8-bit BGRA displays is TU_DEBUG=nocb (Turnip's autotuner
//                                         choosing GMEM or sysmem per pass with turnip-gmem-mutable-swap.patch,
//                                         avoiding sysmem's stale runs and garbled composited layers on Adreno 750;
//                                         sheng-tu-debug= still overrides).
#include <CoreFoundation/CoreFoundation.h>
#include <dlfcn.h>
#include <os/log.h>
#include <stdlib.h>
#include <string.h>
#include <sys/sysctl.h>
#include <unistd.h>

namespace oneios_rt {

// Whether the kernel's boot-args hold `word` as a whole word.
static bool bootWord(const char *args, const char *word) {
    const size_t length = strlen(word);
    for (const char *at = strstr(args, word); at; at = strstr(at + 1, word)) {
        const char end = at[length];
        if ((at == args || at[-1] == ' ') && (end == 0 || end == ' ')) return true;
    }
    return false;
}

// Turn off every QuartzCore compression path that lays pixels out for Apple's GPU, which Turnip cannot decode (app icons
// drawn as horizontal stripes, sliced or blocky). NativeAdrenoMetalPlugin.mm holds CADeviceIsVirtualized at 0, so
// ___CADeviceUseCompression_block_invoke (iPhone18,2 24A446 cache 77BC8C63, out/ios27-cache: 0x1845406b4) answers
// "ChipID not in its no-compression table": on, unless the CFPreferences boolean CAEnableIOSurfaceCompression (CFString
// 0x1e90252e0, read with an exists flag) says false. The answer is taken once per process, so the preference is written
// here, as the plug-in loads, and not only in clientDevice() later; only when it does not already read false (no cfprefsd
// write per launch). CAEnableFramebufferCompression (CADeviceUseFramebufferCompression) matters in the render server only.
// The debug options are a second, separate gate: CAGetDebugOptionEnvVariableName is bounds-checked (NULL above option
// 292 in 24A446; 24B156 has 300 options, hooks/iPhone18,2-24B156.json) and CASetDebugOption stores a bool byte in
// _ca_debug_options, so every CA_DISABLE_* option whose name says COMPRESS or LOSSY is set by name (both builds have
// CA_DISABLE_LOSSY_TEXTURES, CA_DISABLE_COMPRESSED_CG_IMAGES and CA_DISABLE_FRAMEBUFFER_COMPRESSION), even when
// QuartzCore's init_debug read the environment before this plug-in loaded. An option set to 0 in the environment is left
// alone (an A/B). `names` gets the options set, without their CA_DISABLE_ prefix.
static bool prefIsFalse(CFStringRef key) {
    CFPropertyListRef value = CFPreferencesCopyAppValue(key, kCFPreferencesCurrentApplication);
    const bool isFalse = value && CFGetTypeID(value) == CFBooleanGetTypeID() && !CFBooleanGetValue((CFBooleanRef)value);
    if (value) CFRelease(value);
    return isFalse;
}
static void holdPrefFalse(CFStringRef key) {
    if (!prefIsFalse(key)) CFPreferencesSetAppValue(key, kCFBooleanFalse, kCFPreferencesCurrentApplication);
}
static bool compressionOption(const char *name) {
    return !strncmp(name, "CA_DISABLE_", 11) && (strstr(name, "COMPRESS") || strstr(name, "LOSSY"));
}
static unsigned disableAppleCompression(bool renderServer, char *names, size_t size) {
    names[0] = 0;
    holdPrefFalse(CFSTR("CAEnableIOSurfaceCompression"));
    if (renderServer) holdPrefFalse(CFSTR("CAEnableFramebufferCompression"));
    static const char *const known[] = {"CA_DISABLE_LOSSY_TEXTURES", "CA_DISABLE_COMPRESSED_CG_IMAGES",
                                        "CA_DISABLE_FRAMEBUFFER_COMPRESSION"};
    for (const char *name : known) setenv(name, "1", 0);
    auto nameFn = reinterpret_cast<const char *(*)(unsigned)>(dlsym(RTLD_DEFAULT, "CAGetDebugOptionEnvVariableName"));
    auto setOption = reinterpret_cast<void (*)(unsigned, bool)>(dlsym(RTLD_DEFAULT, "CASetDebugOption"));
    if (!nameFn || !setOption) {
        strlcpy(names, "(no CASetDebugOption)", size);
        return 0;
    }
    unsigned found = 0;
    for (unsigned option = 0; option < 1024; ++option) {
        const char *text = nameFn(option);
        if (!text || !compressionOption(text)) continue;
        const char *env = getenv(text);
        if (env && !strcmp(env, "0")) continue;
        setenv(text, "1", 0);
        setOption(option, true);
        if (found++) strlcat(names, ",", size);
        strlcat(names, text + 11, size);
    }
    return found;
}

__attribute__((constructor)) static void rtSwitches() {
    const char *name = getprogname();
    const bool renderServer = name && !strcmp(name, "backboardd");
    char compression[160];
    const unsigned disabled = disableAppleCompression(renderServer, compression, sizeof compression);
    char args[1024] = {};
    size_t size = sizeof(args) - 1;
    const bool haveArgs = (sysctlbyname("kern.bootargs", args, &size, nullptr, 0) == 0);
    if (haveArgs && bootWord(args, "oneios-dont-care=1")) setenv("METAL2VULKAN_DONT_CARE_STORES", "1", 1);
    // The plug-in sets "high" later in the render server without overwriting: "default" set here first stays.
    if (haveArgs && bootWord(args, "oneios-queue-priority=0")) setenv("METAL2VULKAN_QUEUE_PRIORITY", "default", 1);
    // On 8-bit BGRA displays, default to TU_DEBUG=nocb (no concurrent binning; Turnip's autotuner selects GMEM or
    // sysmem per pass with turnip-gmem-mutable-swap.patch, matching NativeAdrenoMetalPlugin.mm). Forcing sysmem,nocb
    // left stale runs and garbled composited layers on Adreno 750 once several apps had run; keep oneios-sysmem=1 as
    // an A/B override. overwrite=0 so sheng-tu-debug= and /private/var/ngpu/tu_debug still win.
    if (!haveArgs || !strstr(args, "sheng-tu-debug=")) {
        const bool wantSysmem = haveArgs && bootWord(args, "oneios-sysmem=1");
        setenv("TU_DEBUG", wantSysmem ? "sysmem,nocb" : "nocb", 0);
    }
    // Bound backboardd's freed-BO cache (48 + 12 MiB instead of Turnip's 96 + 16 MiB default; clients already use
    // 16 + 8 MiB via NativeAdrenoMetalPlugin.mm) so host KGSL imported_mem (udmabuf) stays bounded during post-boot
    // bursts while keeping hot frame BOs cached. overwrite=0 so explicit overrides still win.
    if (renderServer) {
        setenv("TU_DARWIN_BO_CACHE_MB", "48", 0);
        setenv("TU_DARWIN_BO_CACHE_SMALL_MB", "12", 0);
    } else if (name && !strcmp(name, "SpringBoard")) {
        // SpringBoard stays resident and draws on every gesture, notification, and transition: 8 MiB units and a
        // 15 s idle reserve keep interactive pauses from freeing and re-allocating Private/Shared/Staging udmabufs
        // every 2 s, while still releasing idle blocks on a still screen.
        if (access("/private/var/ngpu/debug/block-mib", R_OK) != 0) setenv("METAL2VULKAN_BLOCK_MIB", "8", 0);
        setenv("METAL2VULKAN_FREE_RESERVE_MS", "15000", 0);
    } else {
        // A client's pooled GPU memory (rt 0019, client memory footprint): 4 MiB blocks instead of 16, and a freed block
        // given back after 5 s idle instead of kept warm. Small resident daemons/extensions (iconservicesagent) stay
        // well below jetsam limits while interactive foreground apps avoid 2-second reserve churn during short reading
        // pauses; backboardd keeps 16 MiB and the warm reserve so its frames never wait on an allocation. overwrite=0,
        // and /private/var/ngpu/debug/block-mib (the plug-in's boundPooledBlocks(), which runs later with overwrite=0
        // too) still wins when the file is there.
        if (access("/private/var/ngpu/debug/block-mib", R_OK) != 0) setenv("METAL2VULKAN_BLOCK_MIB", "4", 0);
        setenv("METAL2VULKAN_FREE_RESERVE_MS", "5000", 0);
    }
    const char *tu = getenv("TU_DEBUG");
    const char *dc = getenv("METAL2VULKAN_DONT_CARE_STORES");
    const char *qp = getenv("METAL2VULKAN_QUEUE_PRIORITY");
    const char *block = getenv("METAL2VULKAN_BLOCK_MIB");
    const char *reserve = getenv("METAL2VULKAN_FREE_RESERVE_MS");
    os_log(OS_LOG_DEFAULT,
           "OneiOS rt switches: TU_DEBUG=%{public}s dont_care=%{public}s queue_priority=%{public}s block_mib=%{public}s "
           "free_reserve_ms=%{public}s ca_disable=%u(%{public}s) iosurface_compression=%{public}s bootargs=%d",
           tu ? tu : "(unset)", dc ? dc : "0", qp ? qp : "(default)", block ? block : "(default)",
           reserve ? reserve : "(default)", disabled, compression,
           prefIsFalse(CFSTR("CAEnableIOSurfaceCompression")) ? "off" : "on?", haveArgs ? 1 : 0);
}

}  // namespace oneios_rt
