// SPDX-License-Identifier: Apache-2.0
// From crisazas/OneOS ios/crosvm/build.sh (732c97e), by Cris (crisazas). oneios-tool build gunyah crosvm.
#include <errno.h>
#include <sys/ioctl.h>
#include "xf86drm.h"
int drmIoctl(int fd, unsigned long request, void *arg) {
    int ret;
    do { ret = ioctl(fd, request, arg); } while (ret == -1 && (errno == EINTR || errno == EAGAIN));
    return ret;
}
int drmOpenWithType(const char *name, const char *busid, int type) {
    (void)name; (void)busid; (void)type;
    errno = ENOENT;
    return -1;
}
drmVersionPtr drmGetVersion(int fd) { (void)fd; return NULL; }
void drmFreeVersion(drmVersionPtr v) { (void)v; }
