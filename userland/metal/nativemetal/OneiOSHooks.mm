// SPDX-License-Identifier: MIT
//
// OneiOS runtime-independent iOS 27 hooks compiled alongside UniXNU/NativeMetal
// (NativeAdrenoMetalV2) into NativeAdrenoMetal.bundle. Each .inc installs its own
// __attribute__((constructor)) for backboardd / SpringBoard / UIKit clients without
// patching upstream NativeAdrenoMetalV2.mm.
#import <Foundation/Foundation.h>
#include <dlfcn.h>
#include <mach/mach.h>
#include <ptrauth.h>
#include <stdlib.h>
#include <string.h>
#include <sys/sysctl.h>
#include "OneiOSHooksTarget.h"
#include "drivers/brightness/BacklightMode.inc"
#include "userland/metal/DisplayWide.inc"
#include "userland/metal/ScreenRecord.inc"
#include "userland/metal/DisplayLinks.inc"
#include "userland/metal/SnapshotFormat.inc"
