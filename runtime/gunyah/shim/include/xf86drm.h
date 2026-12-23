// SPDX-License-Identifier: Apache-2.0
// From crisazas/OneOS ios/crosvm/build.sh (732c97e), by Cris (crisazas). oneios-tool build gunyah crosvm.
#ifndef _ONEOS_XF86DRM_SHIM_H_
#define _ONEOS_XF86DRM_SHIM_H_
#include <stdint.h>
#include <stddef.h>
#include <drm/drm.h>
#define DRM_NODE_PRIMARY 0
#define DRM_NODE_CONTROL 1
#define DRM_NODE_RENDER  2
typedef struct _drmVersion {
    int version_major;
    int version_minor;
    int version_patchlevel;
    int name_len;
    char *name;
    int date_len;
    char *date;
    int desc_len;
    char *desc;
} drmVersion, *drmVersionPtr;
int drmIoctl(int fd, unsigned long request, void *arg);
int drmOpenWithType(const char *name, const char *busid, int type);
drmVersionPtr drmGetVersion(int fd);
void drmFreeVersion(drmVersionPtr v);
#endif
