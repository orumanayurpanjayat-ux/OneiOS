// SPDX-License-Identifier: Apache-2.0
// From crisazas/OneOS ios/crosvm/build.sh (732c97e), by Cris (crisazas). oneios-tool build gunyah crosvm.
#include <dlfcn.h>
#include <stdbool.h>
#include <stddef.h>
#include <sys/types.h>

typedef bool (*pg_fn_t)(uid_t, pid_t, size_t, const char *const *);
typedef void (*log_close_fn_t)(void);

bool android_set_process_profiles(uid_t uid, pid_t pid, size_t n, const char *const *profiles) {
    static pg_fn_t real_fn = NULL;
    static bool resolved = false;
    if (!resolved) {
        resolved = true;
        void *h = dlopen("libprocessgroup.so", RTLD_LAZY);
        if (h) real_fn = (pg_fn_t)dlsym(h, "android_set_process_profiles");
    }
    if (real_fn) return real_fn(uid, pid, n, profiles);
    return true;
}

void __android_log_close(void) {
    static log_close_fn_t real_fn = NULL;
    static bool resolved = false;
    if (!resolved) {
        resolved = true;
        void *h = dlopen("liblog.so", RTLD_LAZY);
        if (h) real_fn = (log_close_fn_t)dlsym(h, "__android_log_close");
    }
    if (real_fn) real_fn();
}
